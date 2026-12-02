//! 文件接收（SPEC-RS §9）：移植 host.js 的 file 通道接收 + session-manager.js 的 hostSaveFile*。
//!
//! 协议：`{t:'file-start', id, name, size}` → 若干二进制分片 → `{t:'file-end', id}`；
//! 回复 `{t:'file-done', id, path}` 或 `{t:'file-done', id, path:'', error}`。
//! 背压：分片攒到约 1MB 交给写盘线程；待写入超过 8MB 发 `file-pause`，降到 2MB 以下发 `file-resume`。
//! 文件存到「下载」目录（测试时 PPDESK_DOWNLOAD_DIR），文件名清理规则与 filename.js 相同，重名加「 (n)」。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// 与 host.js 相同：16KB 分片攒成约 1MB 再写盘
pub const CHUNK_SIZE: usize = 16 * 1024;
pub const RX_BATCH: usize = 1024 * 1024 - CHUNK_SIZE;
pub const RX_HIGH: usize = 8 * 1024 * 1024;
pub const RX_LOW: usize = 2 * 1024 * 1024;
pub const MAX_FILE_SIZE: u64 = 100 * 1024 * 1024 * 1024;
/// 单个二进制消息上限（与 main.js 的分片上限相同）
pub const MAX_CHUNK: usize = 1024 * 1024;

pub const ERR_TOO_LONG: &str = "数据长度超出声明大小";
pub const ERR_INCOMPLETE: &str = "文件不完整";
pub const ERR_CREATE: &str = "被控端无法创建文件";
pub const ERR_ABORTED: &str = "传输中断";

/// 接收文件的文件名清理（与 src/main/filename.js sanitizeFileName 相同）：去掉路径、控制字符和 Windows 保留名
pub fn sanitize_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let replaced: String = last.chars().map(|c| if (c as u32) < 0x20 || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    // JS 的 \s 含各种 Unicode 空白，这里用 char::is_whitespace 近似
    let trimmed =
        replaced.trim_start_matches(|c: char| c == '.' || c.is_whitespace()).trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let mut n = trimmed.to_string();
    let lower = n.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or("");
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        n = format!("_{n}");
    }
    if n.is_empty() {
        n = "未命名文件".into();
    }
    if n.len() > 200 {
        let ext: String = extname(&n).chars().take(20).collect();
        // JS slice(0, 80) 按 UTF-16 单元截；这里按字符截，结果同样不超过 200 字节以内的合理长度
        let head: String = n.chars().take(80).collect();
        n = head + &ext;
    }
    n
}

/// 与 Node path.extname 相同：最后一个 '.' 起（不含开头的 '.'）
pub fn extname(name: &str) -> &str {
    match name.rfind('.') {
        Some(0) | None => "",
        Some(i) => &name[i..],
    }
}

/// 在 dir 里以「不覆盖」方式创建文件：name、name (1)、name (2)…
pub fn create_unique(dir: &Path, name: &str) -> std::io::Result<(File, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let ext = extname(name);
    let base = &name[..name.len() - ext.len()];
    for i in 0..1000 {
        let p = if i == 0 { dir.join(name) } else { dir.join(format!("{base} ({i}){ext}")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(f) => return Ok((f, p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("无法生成文件名"))
}

/// 与 rtc-common.js formatBytes 相同
pub fn format_bytes(n: u64) -> String {
    let f = n as f64;
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", f / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", f / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", f / 1024.0 / 1024.0 / 1024.0)
    }
}

// ------------------------------------------------------------------ 写盘线程

pub enum WriteOp {
    Start { id: String, name: String, dir: PathBuf },
    Chunk { id: String, data: Vec<u8> },
    End { id: String },
    Abort { id: String },
}

pub enum WriteResult {
    /// 一批数据写完（不论成功与否），用于背压计数
    Written(usize),
    Done {
        id: String,
        result: Result<String, String>,
    },
}

struct Open {
    file: Option<File>,
    path: Option<PathBuf>,
    failed: Option<String>,
}

/// 写盘线程：按顺序执行；会话结束（发送端被丢弃）时删除没写完的文件
pub fn spawn_writer(conn_id: String, done: impl Fn(WriteResult) + Send + 'static) -> mpsc::Sender<WriteOp> {
    let (tx, rx) = mpsc::channel::<WriteOp>();
    let _ = std::thread::Builder::new().name("ppdesk-file-rx".into()).spawn(move || {
        let mut open: HashMap<String, Open> = HashMap::new();
        while let Ok(op) = rx.recv() {
            match op {
                WriteOp::Start { id, name, dir } => {
                    let safe = sanitize_file_name(&name);
                    let o = match create_unique(&dir, &safe) {
                        Ok((f, p)) => {
                            log::info!("[host] 开始接收文件 {} {conn_id}", p.display());
                            Open { file: Some(f), path: Some(p), failed: None }
                        }
                        Err(e) => {
                            log::warn!("[host] 创建文件失败 {} {e}", dir.display());
                            Open { file: None, path: None, failed: Some(ERR_CREATE.into()) }
                        }
                    };
                    open.insert(id, o);
                }
                WriteOp::Chunk { id, data } => {
                    if let Some(o) = open.get_mut(&id) {
                        if o.failed.is_none() {
                            if let Some(f) = o.file.as_mut() {
                                if let Err(e) = f.write_all(&data) {
                                    o.failed = Some(format!("写入失败：{e}"));
                                }
                            }
                        }
                    }
                    done(WriteResult::Written(data.len()));
                }
                WriteOp::End { id } => {
                    let result = match open.remove(&id) {
                        None => Err(ERR_CREATE.to_string()),
                        Some(mut o) => {
                            let flushed = o.file.take().map(|f| f.sync_all()).transpose();
                            match (o.failed, o.path, flushed) {
                                (None, Some(p), Ok(_)) => {
                                    log::info!("[host] 文件已保存 {}", p.display());
                                    Ok(p.to_string_lossy().into_owned())
                                }
                                (failed, path, flushed) => {
                                    if let Some(p) = path {
                                        let _ = std::fs::remove_file(p);
                                    }
                                    Err(failed.unwrap_or_else(|| {
                                        format!("保存失败：{}", flushed.err().map(|e| e.to_string()).unwrap_or_default())
                                    }))
                                }
                            }
                        }
                    };
                    done(WriteResult::Done { id, result });
                }
                WriteOp::Abort { id } => {
                    if let Some(mut o) = open.remove(&id) {
                        drop(o.file.take());
                        if let Some(p) = o.path {
                            log::info!("[host] 文件接收中断，删除 {}", p.display());
                            let _ = std::fs::remove_file(p);
                        }
                    }
                }
            }
        }
        for (_, mut o) in open.drain() {
            drop(o.file.take());
            if let Some(p) = o.path {
                let _ = std::fs::remove_file(p);
            }
        }
    });
    tx
}

// ------------------------------------------------------------------ 接收状态（会话 actor 里用）

struct Cur {
    id: String,
    name: String,
    size: u64,
    received: u64,
    failed: Option<String>,
    batch: Vec<u8>,
}

/// 会话里的文件接收状态；`out` 收集要发给控制端的 file 通道消息
pub struct FileRx {
    writer: mpsc::Sender<WriteOp>,
    dir: PathBuf,
    cur: Option<Cur>,
    inflight: usize,
    paused: bool,
    pub out: Vec<Value>,
}

impl FileRx {
    pub fn new(writer: mpsc::Sender<WriteOp>, dir: PathBuf) -> FileRx {
        FileRx { writer, dir, cur: None, inflight: 0, paused: false, out: vec![] }
    }

    fn send(&self, op: WriteOp) {
        let _ = self.writer.send(op);
    }

    fn check_pressure(&mut self) {
        if !self.paused && self.inflight > RX_HIGH {
            self.paused = true;
            log::info!("[host] 待写盘 {} 字节，file-pause", self.inflight);
            self.out.push(json!({"t": "file-pause"}));
        } else if self.paused && self.inflight < RX_LOW {
            self.paused = false;
            log::info!("[host] 待写盘 {} 字节，file-resume", self.inflight);
            self.out.push(json!({"t": "file-resume"}));
        }
    }

    /// file 通道的文本消息
    pub fn on_text(&mut self, msg: &Value) {
        match msg.get("t").and_then(|t| t.as_str()) {
            Some("file-start") => {
                let (Some(id), Some(name), Some(size)) = (
                    msg.get("id").and_then(|v| v.as_str()),
                    msg.get("name").and_then(|v| v.as_str()),
                    msg.get("size").and_then(|v| v.as_f64()),
                ) else {
                    return;
                };
                if !size.is_finite() || size < 0.0 || id.is_empty() || id.chars().count() > 64 || name.chars().count() > 1024 {
                    return;
                }
                if self.cur.is_some() {
                    self.abort();
                }
                let size = size.floor() as u64;
                log::info!("[host] 开始接收文件 {name} {size} 字节");
                let mut cur = Cur { id: id.into(), name: name.into(), size, received: 0, failed: None, batch: vec![] };
                if size > MAX_FILE_SIZE {
                    cur.failed = Some(ERR_CREATE.into());
                } else {
                    self.send(WriteOp::Start { id: id.into(), name: name.into(), dir: self.dir.clone() });
                }
                self.cur = Some(cur);
            }
            Some("file-end") => {
                let Some(id) = msg.get("id").and_then(|v| v.as_str()) else { return };
                if self.cur.as_ref().is_none_or(|c| c.id != id) {
                    return;
                }
                self.flush();
                let Some(c) = self.cur.take() else { return };
                let failed = c.failed.or_else(|| (c.received != c.size).then(|| ERR_INCOMPLETE.to_string()));
                match failed {
                    Some(e) => {
                        self.send(WriteOp::Abort { id: c.id.clone() });
                        log::info!("[host] 文件接收失败 {} {e}", c.name);
                        self.out.push(json!({"t": "file-done", "id": c.id, "path": "", "error": e}));
                    }
                    // 写盘线程按顺序处理，End 的结果里带着创建 / 写入失败
                    None => self.send(WriteOp::End { id: c.id }),
                }
            }
            _ => {}
        }
    }

    /// file 通道的二进制分片
    pub fn on_binary(&mut self, data: &[u8]) {
        let Some(c) = self.cur.as_mut() else { return };
        if c.failed.is_some() {
            return;
        }
        if data.len() > MAX_CHUNK || c.received + data.len() as u64 > c.size {
            c.failed = Some(ERR_TOO_LONG.into());
            // 攒着没交给写盘线程的数据不会再有 Written 回报：从待写计数里扣掉，否则之后的文件可能一直停在 file-pause
            self.inflight = self.inflight.saturating_sub(c.batch.len());
            c.batch.clear();
            self.check_pressure();
            return;
        }
        c.received += data.len() as u64;
        c.batch.extend_from_slice(data);
        self.inflight += data.len();
        if c.batch.len() >= RX_BATCH {
            self.flush();
        }
        self.check_pressure();
    }

    fn flush(&mut self) {
        let Some(c) = self.cur.as_mut() else { return };
        if c.batch.is_empty() {
            return;
        }
        let data = std::mem::take(&mut c.batch);
        let id = c.id.clone();
        self.send(WriteOp::Chunk { id, data });
    }

    /// 写盘线程的回报
    pub fn on_written(&mut self, r: WriteResult) {
        match r {
            WriteResult::Written(n) => {
                self.inflight = self.inflight.saturating_sub(n);
                self.check_pressure();
            }
            WriteResult::Done { id, result } => match result {
                Ok(path) => self.out.push(json!({"t": "file-done", "id": id, "path": path})),
                Err(e) => self.out.push(json!({"t": "file-done", "id": id, "path": "", "error": e})),
            },
        }
    }

    /// 传输中断（file 通道关闭 / 新文件开始 / 会话结束）：删除没写完的文件
    pub fn abort(&mut self) {
        let Some(c) = self.cur.take() else { return };
        log::info!("[host] {ERR_ABORTED} {}", c.name);
        self.inflight = self.inflight.saturating_sub(c.batch.len());
        self.check_pressure();
        self.send(WriteOp::Abort { id: c.id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn sanitize_like_filename_js() {
        assert_eq!(sanitize_file_name("a/b/c.txt"), "c.txt");
        assert_eq!(sanitize_file_name("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_file_name("a<b>c:d\"e|f?g*h.txt"), "a_b_c_d_e_f_g_h.txt");
        assert_eq!(sanitize_file_name("bad\u{1}name\n.txt"), "bad_name_.txt");
        assert_eq!(sanitize_file_name("  ..hidden. "), "hidden");
        assert_eq!(sanitize_file_name("CON"), "_CON");
        assert_eq!(sanitize_file_name("com1.txt"), "_com1.txt");
        assert_eq!(sanitize_file_name("lpt9"), "_lpt9");
        assert_eq!(sanitize_file_name("console.txt"), "console.txt");
        assert_eq!(sanitize_file_name(""), "未命名文件");
        assert_eq!(sanitize_file_name("/"), "未命名文件");
        assert_eq!(sanitize_file_name("中文 文件.docx"), "中文 文件.docx");
        let long = format!("{}.verylongextension", "长".repeat(100));
        let s = sanitize_file_name(&long);
        assert_eq!(s.chars().count(), 80 + ".verylongextension".len());
        assert!(s.ends_with(".verylongextension"));
        assert_eq!(extname("a.tar.gz"), ".gz");
        assert_eq!(extname(".bashrc"), "");
        assert_eq!(extname("noext"), "");
        assert_eq!(format_bytes(204800), "200.0 KB");
        assert_eq!(format_bytes(5), "5 B");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ppdesk-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn unique_names() {
        let d = tmpdir("uniq");
        let (_, p0) = create_unique(&d, "a.txt").unwrap();
        let (_, p1) = create_unique(&d, "a.txt").unwrap();
        let (_, p2) = create_unique(&d, "a.txt").unwrap();
        let (_, q1) = create_unique(&d, "noext").unwrap();
        let (_, q2) = create_unique(&d, "noext").unwrap();
        let names: Vec<String> = [p0, p1, p2, q1, q2].iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["a.txt", "a (1).txt", "a (2).txt", "noext", "noext (1)"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 同步驱动：把写盘线程的回报喂回 FileRx，直到收到 file-done
    fn run(rx: &mut FileRx, results: &Arc<Mutex<Vec<WriteResult>>>, want_done: usize) -> Vec<Value> {
        let t0 = std::time::Instant::now();
        let mut out = vec![];
        loop {
            let rs: Vec<WriteResult> = results.lock().unwrap().drain(..).collect();
            for r in rs {
                rx.on_written(r);
            }
            out.append(&mut rx.out);
            if out.iter().filter(|m| m["t"] == "file-done").count() >= want_done || t0.elapsed().as_secs() > 10 {
                return out;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn receive_files() {
        let d = tmpdir("rx");
        let results: Arc<Mutex<Vec<WriteResult>>> = Arc::default();
        let r2 = results.clone();
        let w = spawn_writer("c".into(), move |r| r2.lock().unwrap().push(r));
        let mut rx = FileRx::new(w, d.clone());

        // 正常文件：20MB，16KB 分片；写盘前积压超过 8MB 时应 pause，消化后 resume
        let n = 20 * 1024 * 1024 + 123;
        let payload: Vec<u8> = (0..n).map(|i| (i * 31 % 251) as u8).collect();
        rx.on_text(&json!({"t":"file-start","id":"f1","name":"../测试 文件.bin","size": n}));
        for c in payload.chunks(CHUNK_SIZE) {
            rx.on_binary(c);
        }
        rx.on_text(&json!({"t":"file-end","id":"f1"}));
        let out = run(&mut rx, &results, 1);
        let done = out.iter().find(|m| m["t"] == "file-done").unwrap();
        let path = PathBuf::from(done["path"].as_str().unwrap());
        assert_eq!(path, d.join("测试 文件.bin"));
        assert_eq!(std::fs::read(&path).unwrap(), payload);
        assert!(out.iter().any(|m| m["t"] == "file-pause"), "一次性收到 20MB，应发过 file-pause");
        assert_eq!(out.iter().rev().find(|m| m["t"] == "file-pause" || m["t"] == "file-resume").unwrap()["t"], "file-resume");

        // 超出声明大小
        rx.on_text(&json!({"t":"file-start","id":"f2","name":"x.bin","size": 10}));
        rx.on_binary(&[0u8; 11]);
        rx.on_text(&json!({"t":"file-end","id":"f2"}));
        let out = run(&mut rx, &results, 1);
        assert_eq!(out.iter().find(|m| m["t"] == "file-done").unwrap()["error"], ERR_TOO_LONG);

        // 已攒了一批（还没交给写盘线程）之后才超长：待写计数要归零，否则之后的文件会卡在 file-pause
        rx.on_text(&json!({"t":"file-start","id":"f2b","name":"x2.bin","size": 100_000}));
        rx.on_binary(&[0u8; 64 * 1024]);
        rx.on_binary(&[0u8; 64 * 1024]);
        rx.on_text(&json!({"t":"file-end","id":"f2b"}));
        let out = run(&mut rx, &results, 1);
        assert_eq!(out.iter().find(|m| m["t"] == "file-done").unwrap()["error"], ERR_TOO_LONG);
        assert_eq!(rx.inflight, 0, "失败文件攒着的数据应从待写计数里扣掉");

        // 不完整
        rx.on_text(&json!({"t":"file-start","id":"f3","name":"y.bin","size": 10}));
        rx.on_binary(&[0u8; 4]);
        rx.on_text(&json!({"t":"file-end","id":"f3"}));
        let out = run(&mut rx, &results, 1);
        assert_eq!(out.iter().find(|m| m["t"] == "file-done").unwrap()["error"], ERR_INCOMPLETE);

        // 同名再收一次：x (1).bin
        rx.on_text(&json!({"t":"file-start","id":"f4","name":"测试 文件.bin","size": 3}));
        rx.on_binary(b"abc");
        rx.on_text(&json!({"t":"file-end","id":"f4"}));
        let out = run(&mut rx, &results, 1);
        assert_eq!(
            PathBuf::from(out.iter().find(|m| m["t"] == "file-done").unwrap()["path"].as_str().unwrap()),
            d.join("测试 文件 (1).bin")
        );

        // 中断：没写完的文件被删除
        rx.on_text(&json!({"t":"file-start","id":"f5","name":"z.bin","size": 100}));
        rx.on_binary(&[1u8; 10]);
        rx.abort();
        drop(rx);
        std::thread::sleep(std::time::Duration::from_millis(200));
        let mut names: Vec<String> =
            std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["测试 文件 (1).bin", "测试 文件.bin"], "失败 / 中断的文件不留在下载目录");
        let _ = std::fs::remove_dir_all(&d);
    }
}
