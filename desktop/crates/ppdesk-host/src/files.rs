//! 文件接收（SPEC-RS §9）：移植 host.js 的 file 通道接收 + session-manager.js 的 hostSaveFile*。
//!
//! 协议：`{t:'file-start', id, name, size}` → 若干二进制分片 → `{t:'file-end', id}`；
//! 回复 `{t:'file-done', id, path}` 或 `{t:'file-done', id, path:'', error}`。
//! 背压：分片攒到约 1MB 交给写盘线程；「已收到、还没落盘」的字节（含 webrtc-rs 数据通道事件里排队、会话还没处理的，
//! 见 [`FileRx::queued`]）超过 8MB 发 `file-pause`，降到 2MB 以下发 `file-resume`；控制端不理会暂停、
//! 积压超过 [`RX_HARD_MAX`] 时本文件以失败结束，内存有上限。
//! 文件存到「下载」目录（测试时 PPDESK_DOWNLOAD_DIR），文件名清理规则与 filename.js 相同，重名加「 (n)」；
//! 另按 UTF-8 字节截断超长文件名（macOS / Linux 单个文件名最多 255 字节，filename.js 按字符数截断，中文长名会超）。
//! 写盘线程逐个操作捕获 panic：出错的文件以失败结束，线程继续服务。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

/// 与 host.js 相同：16KB 分片攒成约 1MB 再写盘
pub const CHUNK_SIZE: usize = 16 * 1024;
pub const RX_BATCH: usize = 1024 * 1024 - CHUNK_SIZE;
pub const RX_HIGH: usize = 8 * 1024 * 1024;
pub const RX_LOW: usize = 2 * 1024 * 1024;
pub const MAX_FILE_SIZE: u64 = 100 * 1024 * 1024 * 1024;
/// 单个二进制消息上限（与 main.js 的分片上限相同）
pub const MAX_CHUNK: usize = 1024 * 1024;
/// 已收未落盘的硬上限：控制端发了 file-pause 仍继续发时，超过这么多本文件以失败结束
pub const RX_HARD_MAX: usize = 32 * 1024 * 1024;
/// 文件名上限（UTF-8 字节）：系统上限 255，给重名后缀「 (999)」留 6 字节
pub const NAME_MAX_BYTES: usize = 255 - 6;
/// 截断长文件名时扩展名最多保留的字节数
pub const EXT_MAX_BYTES: usize = 32;

pub const ERR_TOO_LONG: &str = "数据长度超出声明大小";
pub const ERR_INCOMPLETE: &str = "文件不完整";
pub const ERR_CREATE: &str = "被控端无法创建文件";
pub const ERR_ABORTED: &str = "传输中断";
pub const ERR_OVERFLOW: &str = "接收方来不及写盘，传输中止";
pub const ERR_WRITE: &str = "被控端写入文件出错";

/// file-done 失败时的稳定代码（英文版按代码显示）。`error` 仍是中文原句，旧版控制端直接显示。
/// 返回 (code, args)：没有变量时 args 为 Null；带 detail 的是写盘 / 保存时的系统错误原文
pub fn error_code(e: &str) -> (&'static str, Value) {
    match e {
        ERR_TOO_LONG => ("file-too-long", Value::Null),
        ERR_INCOMPLETE => ("file-incomplete", Value::Null),
        ERR_CREATE => ("file-create-failed", Value::Null),
        ERR_ABORTED => ("file-aborted", Value::Null),
        ERR_OVERFLOW => ("file-overflow", Value::Null),
        ERR_WRITE => ("file-write-error", Value::Null),
        _ => match (e.strip_prefix("写入失败："), e.strip_prefix("保存失败：")) {
            (Some(d), _) => ("file-write-failed", json!({"detail": d})),
            (_, Some(d)) => ("file-save-failed", json!({"detail": d})),
            _ => ("file-failed", json!({"detail": e})),
        },
    }
}

/// 失败的 file-done：`error` 中文原句，另带 code / args
pub fn file_done_error(id: &str, e: &str) -> Value {
    let (code, args) = error_code(e);
    let mut m = json!({"t": "file-done", "id": id, "path": "", "error": e, "code": code});
    if !args.is_null() {
        m["args"] = args;
    }
    m
}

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
        // 与 filename.js 相同：Buffer.byteLength > 200 时取前 80 个 UTF-16 单元 + 扩展名前 20 个
        let ext = take_utf16(extname(&n), 20);
        let head = take_utf16(&n, 80);
        n = head + &ext;
    }
    truncate_name_bytes(&n)
}

/// 取前 `units` 个 UTF-16 单元（不拆开代理对，与 JS slice 只在代理对处有差别）
fn take_utf16(s: &str, units: usize) -> String {
    let mut n = 0;
    s.chars()
        .take_while(|c| {
            n += c.len_utf16();
            n <= units
        })
        .collect()
}

/// 前缀截到不超过 `max` 字节（落在字符边界上）
fn take_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 文件名超过 [`NAME_MAX_BYTES`] 时按 UTF-8 字节截断：扩展名最多留 [`EXT_MAX_BYTES`]，主名截到放得下为止
pub fn truncate_name_bytes(n: &str) -> String {
    if n.len() <= NAME_MAX_BYTES {
        return n.to_string();
    }
    let ext = extname(n);
    let ext = if ext.len() <= EXT_MAX_BYTES { ext } else { "" };
    let stem = &n[..n.len() - extname(n).len()];
    let stem = take_bytes(stem, NAME_MAX_BYTES - ext.len());
    let out = format!("{}{ext}", stem.trim_end_matches(|c: char| c == '.' || c.is_whitespace()));
    if out.is_empty() || out == ext {
        take_bytes(n, NAME_MAX_BYTES).to_string()
    } else {
        out
    }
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
    /// `fallback`：在 `dir` 建不了文件时改存这里（拖到对方某个文件夹，但那里没有写权限时退回「下载」）
    Start {
        id: String,
        name: String,
        dir: PathBuf,
        fallback: Option<PathBuf>,
    },
    Chunk {
        id: String,
        data: Vec<u8>,
    },
    End {
        id: String,
    },
    Abort {
        id: String,
    },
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

/// 写盘线程：按顺序执行；会话结束（发送端被丢弃）时删除没写完的文件。
/// `fake_panic`（PPDESK_FAKE_PANIC=file）：写第一批数据时故意 panic，验证出错只让这个文件失败
pub fn spawn_writer(conn_id: String, fake_panic: bool, done: impl Fn(WriteResult) + Send + 'static) -> mpsc::Sender<WriteOp> {
    let (tx, rx) = mpsc::channel::<WriteOp>();
    let _ = std::thread::Builder::new().name("ppdesk-file-rx".into()).spawn(move || {
        let mut open: HashMap<String, Open> = HashMap::new();
        let mut panicked = false;
        while let Ok(op) = rx.recv() {
            // 记下这一步涉及的文件和数据量：出错时让该文件失败，并照样回报 Written（否则背压计数永远降不下来）
            let (op_id, op_len) = match &op {
                WriteOp::Start { id, .. } | WriteOp::End { id } | WriteOp::Abort { id } => (id.clone(), 0),
                WriteOp::Chunk { id, data } => (id.clone(), data.len()),
            };
            let is_end = matches!(op, WriteOp::End { .. });
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match op {
                WriteOp::Start { id, name, dir, fallback } => {
                    let safe = sanitize_file_name(&name);
                    let created = match (create_unique(&dir, &safe), fallback) {
                        (Err(e), Some(fb)) => {
                            log::warn!("[host] 拖放目录建不了文件 {} {e}，改存 {}", dir.display(), fb.display());
                            create_unique(&fb, &safe)
                        }
                        (r, _) => r,
                    };
                    let o = match created {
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
                    if fake_panic && !panicked {
                        panicked = true;
                        panic!("PPDESK_FAKE_PANIC=file：模拟写盘出错");
                    }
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
            }));
            if let Err(p) = r {
                log::error!("[host] 写盘出错 {op_id}：{}", crate::panic_message(p.as_ref()));
                if is_end {
                    // 收尾时出错：删掉文件并回报失败（不回报的话控制端一直等 file-done）
                    if let Some(mut o) = open.remove(&op_id) {
                        drop(o.file.take());
                        if let Some(p) = o.path {
                            let _ = std::fs::remove_file(p);
                        }
                    }
                    done(WriteResult::Done { id: op_id, result: Err(ERR_WRITE.into()) });
                    continue;
                }
                match open.get_mut(&op_id) {
                    Some(o) => o.failed = Some(ERR_WRITE.into()),
                    None => {
                        open.insert(op_id, Open { file: None, path: None, failed: Some(ERR_WRITE.into()) });
                    }
                }
                if op_len > 0 {
                    done(WriteResult::Written(op_len));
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
    /// 剪贴板同步文件的暂存根目录（`<用户数据>/clip-staging`）
    clip_root: PathBuf,
    /// 最近一批剪贴板同步的 bid（换批时清理旧批次）
    clip_bid: Option<String>,
    /// 正在接收的剪贴板文件：文件 id → 元信息
    clip_ids: HashMap<String, crate::clip::Meta>,
    /// 剪贴板同步文件的结果（会话里取走，攒齐一批后放进剪贴板）
    pub clip_done: Vec<(crate::clip::Meta, Result<PathBuf, String>)>,
    cur: Option<Cur>,
    /// 已交给 FileRx、还没落盘的字节（攒批中 + 写盘线程队列里）
    inflight: usize,
    /// 数据通道事件里排队、会话还没处理的二进制字节（收包任务加、[`FileRx::on_binary`] 前由会话减）
    queued: Arc<AtomicUsize>,
    paused: bool,
    /// 积压的峰值（日志 / 测试用）
    pub peak: usize,
    pub out: Vec<Value>,
}

impl FileRx {
    pub fn new(writer: mpsc::Sender<WriteOp>, dir: PathBuf) -> FileRx {
        let clip_root = dir.join(crate::clip::STAGING_DIR);
        FileRx {
            writer,
            dir,
            clip_root,
            clip_bid: None,
            clip_ids: HashMap::new(),
            clip_done: vec![],
            cur: None,
            inflight: 0,
            queued: Arc::default(),
            paused: false,
            peak: 0,
            out: vec![],
        }
    }

    /// 剪贴板同步文件的暂存根目录（默认 `<下载>/clip-staging`；会话里改成用户数据目录下的）
    pub fn with_clip_root(mut self, root: PathBuf) -> FileRx {
        self.clip_root = root;
        self
    }

    /// 收包任务用的计数器：收到 file 通道二进制消息时加上长度，会话处理时减掉
    pub fn queued(&self) -> Arc<AtomicUsize> {
        self.queued.clone()
    }

    fn send(&self, op: WriteOp) {
        let _ = self.writer.send(op);
    }

    /// 已收到、还没落盘的总字节
    pub fn backlog(&self) -> usize {
        self.inflight + self.queued.load(Ordering::SeqCst)
    }

    fn check_pressure(&mut self) {
        let b = self.backlog();
        self.peak = self.peak.max(b);
        if !self.paused && b > RX_HIGH {
            self.paused = true;
            log::info!("[host] 待写盘 {b} 字节，file-pause");
            self.out.push(json!({"t": "file-pause"}));
        } else if self.paused && b < RX_LOW {
            self.paused = false;
            log::info!("[host] 待写盘 {b} 字节，file-resume");
            self.out.push(json!({"t": "file-resume"}));
        }
    }

    /// file 通道的文本消息
    pub fn on_text(&mut self, msg: &Value) {
        self.on_text_in(msg, None);
    }

    /// 同 [`FileRx::on_text`]；`drop_dir` 是控制端拖放落点处的文件夹（会话按 file-start 的 drop 坐标查出来的），
    /// 普通文件存到那里，建不了文件时退回默认目录；剪贴板同步的文件不受影响
    pub fn on_text_in(&mut self, msg: &Value, drop_dir: Option<PathBuf>) {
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
                // 剪贴板同步的文件带 clip 字段：字段不合法就拒收，绝不能当普通文件存进「下载」
                let clip_raw = msg.get("clip");
                let clip = clip_raw.and_then(crate::clip::parse_meta);
                let bad_clip = clip_raw.is_some() && clip.is_none();
                log::info!("[host] 开始接收文件 {name} {size} 字节{}", if clip.is_some() { "（剪贴板）" } else { "" });
                let mut cur = Cur { id: id.into(), name: name.into(), size, received: 0, failed: None, batch: vec![] };
                if size > MAX_FILE_SIZE || bad_clip {
                    cur.failed = Some(ERR_CREATE.into());
                } else {
                    let mut fallback = None;
                    let dir = match &clip {
                        Some(m) => {
                            if self.clip_bid.as_deref() != Some(m.bid.as_str()) {
                                crate::clip::clean_stale(&self.clip_root, &m.bid);
                                self.clip_bid = Some(m.bid.clone());
                            }
                            self.clip_ids.insert(id.into(), m.clone());
                            crate::clip::stage_dir(&self.clip_root, &m.bid)
                        }
                        None => match drop_dir {
                            Some(d) => {
                                log::info!("[host] 拖放到文件夹 {}", d.display());
                                fallback = Some(self.dir.clone());
                                d
                            }
                            None => self.dir.clone(),
                        },
                    };
                    self.send(WriteOp::Start { id: id.into(), name: name.into(), dir, fallback });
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
                        if let Some(m) = self.clip_ids.remove(&c.id) {
                            self.clip_done.push((m, Err(e.clone())));
                        }
                        self.out.push(file_done_error(&c.id, &e));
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
        let overflow = self.inflight + self.queued.load(Ordering::SeqCst) + data.len() > RX_HARD_MAX;
        if data.len() > MAX_CHUNK || c.received + data.len() as u64 > c.size || overflow {
            if overflow {
                log::warn!("[host] 待写盘超过 {} 字节（控制端没有按 file-pause 暂停），{} 接收失败", RX_HARD_MAX, c.name);
            }
            c.failed = Some(if overflow { ERR_OVERFLOW } else { ERR_TOO_LONG }.into());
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
            WriteResult::Done { id, result } => {
                if let Some(m) = self.clip_ids.remove(&id) {
                    self.clip_done.push((m, result.clone().map(PathBuf::from)));
                }
                match result {
                    Ok(path) => self.out.push(json!({"t": "file-done", "id": id, "path": path})),
                    Err(e) => self.out.push(file_done_error(&id, &e)),
                }
            }
        }
    }

    /// 传输中断（file 通道关闭 / 新文件开始 / 会话结束）：删除没写完的文件
    pub fn abort(&mut self) {
        let Some(c) = self.cur.take() else { return };
        log::info!("[host] {ERR_ABORTED} {}", c.name);
        if let Some(m) = self.clip_ids.remove(&c.id) {
            // 剪贴板的一批因此不完整：告诉会话（不然会一直等下去）
            self.clip_done.push((m, Err(ERR_ABORTED.into())));
        }
        self.inflight = self.inflight.saturating_sub(c.batch.len());
        self.check_pressure();
        self.send(WriteOp::Abort { id: c.id });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_done_错误_带中文原句和code() {
        let m = file_done_error("f1", ERR_OVERFLOW);
        assert_eq!(m["t"], "file-done");
        assert_eq!(m["error"], ERR_OVERFLOW, "旧版控制端只看 error，必须是中文原句");
        assert_eq!(m["code"], "file-overflow");
        assert!(m.get("args").is_none(), "没有变量时不带 args");
        let w = file_done_error("f2", "写入失败：磁盘已满");
        assert_eq!(w["code"], "file-write-failed");
        assert_eq!(w["args"]["detail"], "磁盘已满");
        assert_eq!(file_done_error("f3", ERR_CREATE)["code"], "file-create-failed");
    }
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
        // filename.js 截成 80 个字 + 扩展名（258 字节），再按字节截到 249 以内：77 个字 + 扩展名
        assert_eq!(s.chars().count(), 77 + ".verylongextension".len());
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

    /// 剪贴板同步的文件（带 clip）存到暂存目录、不进普通目录；换批时删掉旧批次；字段不合法的拒收
    #[test]
    fn clip_files_go_to_staging() {
        let d = tmpdir("clip");
        let root = d.join("staging");
        let dl = d.join("downloads");
        let results: Arc<Mutex<Vec<WriteResult>>> = Arc::default();
        let r2 = results.clone();
        let w = spawn_writer("c".into(), false, move |r| r2.lock().unwrap().push(r));
        let mut rx = FileRx::new(w, dl.clone()).with_clip_root(root.clone());
        let clip = |bid: &str, index: usize| json!({"bid": bid, "kind": "files", "index": index, "count": 2});

        std::fs::create_dir_all(root.join("old")).unwrap();
        rx.on_text(&json!({"t":"file-start","id":"c1","name":"a.txt","size":3,"clip":clip("new1", 0)}));
        rx.on_binary(b"abc");
        rx.on_text(&json!({"t":"file-end","id":"c1"}));
        rx.on_text(&json!({"t":"file-start","id":"c2","name":"b.txt","size":2,"clip":clip("new1", 1)}));
        rx.on_binary(b"xy");
        rx.on_text(&json!({"t":"file-end","id":"c2"}));
        // 字段不合法（序号越界）：拒收，不能存到下载目录
        rx.on_text(&json!({"t":"file-start","id":"c3","name":"c.txt","size":1,"clip":{"bid":"new1","kind":"files","index":5,"count":2}}));
        rx.on_binary(b"z");
        rx.on_text(&json!({"t":"file-end","id":"c3"}));
        run(&mut rx, &results, 3);

        assert_eq!(std::fs::read(root.join("new1").join("a.txt")).unwrap(), b"abc");
        assert_eq!(std::fs::read(root.join("new1").join("b.txt")).unwrap(), b"xy");
        assert!(!root.join("old").exists(), "换批时删掉旧批次");
        assert!(!dl.exists() || std::fs::read_dir(&dl).unwrap().next().is_none(), "剪贴板文件不进下载目录");
        // 拒收的那个没有可用的批次信息，只回报 file-done 失败，不进 clip_done
        let done = std::mem::take(&mut rx.clip_done);
        assert_eq!(done.len(), 2);
        assert_eq!(done[0].0.index, 0);
        assert_eq!(done[0].1.as_ref().unwrap(), &root.join("new1").join("a.txt"));
        assert_eq!(done[1].1.as_ref().unwrap(), &root.join("new1").join("b.txt"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 拖进远程画面的文件存到落点处的文件夹；那里建不了文件时回退到下载目录；剪贴板文件不受落点影响
    #[test]
    fn drop_dir_and_fallback() {
        let d = tmpdir("drop");
        let dl = d.join("downloads");
        let abc = d.join("abc");
        std::fs::create_dir_all(&abc).unwrap();
        // 一个普通文件当目录用：在它下面建文件必然失败
        let bad = d.join("not-a-dir");
        std::fs::write(&bad, b"x").unwrap();
        let results: Arc<Mutex<Vec<WriteResult>>> = Arc::default();
        let r2 = results.clone();
        let w = spawn_writer("c".into(), false, move |r| r2.lock().unwrap().push(r));
        let mut rx = FileRx::new(w, dl.clone()).with_clip_root(d.join("staging"));

        rx.on_text_in(&json!({"t":"file-start","id":"d1","name":"a.png","size":3}), Some(abc.clone()));
        rx.on_binary(b"abc");
        rx.on_text(&json!({"t":"file-end","id":"d1"}));
        rx.on_text_in(&json!({"t":"file-start","id":"d2","name":"b.png","size":2}), Some(bad.clone()));
        rx.on_binary(b"xy");
        rx.on_text(&json!({"t":"file-end","id":"d2"}));
        let clip = json!({"bid": "b1", "kind": "files", "index": 0, "count": 1});
        rx.on_text_in(&json!({"t":"file-start","id":"d3","name":"c.txt","size":1,"clip":clip}), Some(abc.clone()));
        rx.on_binary(b"z");
        rx.on_text(&json!({"t":"file-end","id":"d3"}));
        let out = run(&mut rx, &results, 3);

        let path = |id: &str| PathBuf::from(out.iter().find(|m| m["t"] == "file-done" && m["id"] == id).unwrap()["path"].as_str().unwrap());
        assert_eq!(path("d1"), abc.join("a.png"));
        assert_eq!(std::fs::read(abc.join("a.png")).unwrap(), b"abc");
        assert_eq!(path("d2"), dl.join("b.png"), "落点目录建不了文件时回退到下载目录");
        assert_eq!(std::fs::read(dl.join("b.png")).unwrap(), b"xy");
        assert_eq!(path("d3"), d.join("staging").join("b1").join("c.txt"), "剪贴板文件仍进暂存目录");
        assert!(!abc.join("c.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn receive_files() {
        let d = tmpdir("rx");
        let results: Arc<Mutex<Vec<WriteResult>>> = Arc::default();
        let r2 = results.clone();
        let w = spawn_writer("c".into(), false, move |r| r2.lock().unwrap().push(r));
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

    #[test]
    fn long_names_fit_255_bytes() {
        // 普通情况与 filename.js 相同（node -e 'console.log(require("./src/main/filename").sanitizeFileName(x))' 得到的结果）
        let ascii = format!("{}.txt", "a".repeat(250));
        assert_eq!(sanitize_file_name(&ascii), format!("{}.txt", "a".repeat(80)));
        let mid = format!("{}.pdf", "报告".repeat(30)); // 183 字节：不截
        assert_eq!(sanitize_file_name(&mid), mid);
        // filename.js 对中文长名截成 80 个字 + 扩展名，仍有 240+ 字节；这里再按字节截到 249 以内
        let zh = format!("{}.文档扩展名", "长".repeat(150));
        let s = sanitize_file_name(&zh);
        assert!(s.len() <= NAME_MAX_BYTES, "{} 字节", s.len());
        assert!(s.ends_with(".文档扩展名") && s.starts_with("长长长"), "{s}");
        // 扩展名本身超过 32 字节：截断时不保留扩展名
        let long_ext = format!("{}.{}", "名".repeat(60), "扩".repeat(30));
        let s = sanitize_file_name(&long_ext);
        assert!(s.len() <= NAME_MAX_BYTES && s.starts_with("名名"), "{s}");
        assert_eq!(truncate_name_bytes(&format!("{}.{}", "名".repeat(90), "扩".repeat(20))), "名".repeat(83));
        // emoji（代理对）不被拆开
        let emoji = format!("{}.png", "😀".repeat(90));
        let s = sanitize_file_name(&emoji);
        assert!(s.len() <= NAME_MAX_BYTES && s.ends_with(".png") && s.chars().all(|c| c == '😀' || ".png".contains(c)), "{s}");
        // 真的能在磁盘上创建（含重名后缀）
        let d = tmpdir("longname");
        let name = sanitize_file_name(&format!("{}.文档扩展名", "很长的中文文件名".repeat(40)));
        let (_, p0) = create_unique(&d, &name).unwrap();
        let (_, p1) = create_unique(&d, &name).unwrap();
        assert!(p0.exists() && p1.exists());
        assert!(p1.file_name().unwrap().to_string_lossy().len() <= 255);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn writer_panic_fails_only_that_file() {
        let d = tmpdir("panic");
        let results: Arc<Mutex<Vec<WriteResult>>> = Arc::default();
        let r2 = results.clone();
        let w = spawn_writer("c".into(), true, move |r| r2.lock().unwrap().push(r));
        let mut rx = FileRx::new(w, d.clone());
        rx.on_text(&json!({"t":"file-start","id":"a","name":"a.bin","size": 10}));
        rx.on_binary(&[1u8; 10]);
        rx.on_text(&json!({"t":"file-end","id":"a"}));
        let out = run(&mut rx, &results, 1);
        assert_eq!(out.iter().find(|m| m["t"] == "file-done").unwrap()["error"], ERR_WRITE);
        assert_eq!(rx.inflight, 0, "出错的那批数据也要从待写计数里扣掉");
        // 写盘线程还活着，下一个文件正常
        rx.on_text(&json!({"t":"file-start","id":"b","name":"b.bin","size": 3}));
        rx.on_binary(b"xyz");
        rx.on_text(&json!({"t":"file-end","id":"b"}));
        let out = run(&mut rx, &results, 1);
        let done = out.iter().find(|m| m["t"] == "file-done").unwrap();
        assert_eq!(std::fs::read(done["path"].as_str().unwrap()).unwrap(), b"xyz");
        assert!(!d.join("a.bin").exists(), "失败的文件被删除");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn backlog_counts_queued_events_and_is_capped() {
        let d = tmpdir("cap");
        // 写盘线程不回报（模拟磁盘很慢）：积压只增不减
        let w = spawn_writer("c".into(), false, |_| {});
        let mut rx = FileRx::new(w, d.clone());
        let q = rx.queued();
        rx.on_text(&json!({"t":"file-start","id":"a","name":"a.bin","size": 1u64 << 30}));
        // 数据通道里还排着 6MB 没处理：再收 3MB 就超过 8MB，应 file-pause
        q.store(6 * 1024 * 1024, Ordering::SeqCst);
        for _ in 0..(3 * 64) {
            rx.on_binary(&[0u8; CHUNK_SIZE]);
        }
        assert!(rx.out.iter().any(|m| m["t"] == "file-pause"), "排队中的数据也计入积压");
        // 控制端不理会暂停：超过硬上限后本文件失败，不再攒内存
        q.store(0, Ordering::SeqCst);
        for _ in 0..(40 * 64) {
            rx.on_binary(&[0u8; CHUNK_SIZE]);
        }
        assert!(rx.backlog() <= RX_HARD_MAX, "积压 {} 超过上限", rx.backlog());
        rx.on_text(&json!({"t":"file-end","id":"a"}));
        assert_eq!(rx.out.iter().find(|m| m["t"] == "file-done").unwrap()["error"], ERR_OVERFLOW);
        drop(rx);
        let _ = std::fs::remove_dir_all(&d);
    }
}
