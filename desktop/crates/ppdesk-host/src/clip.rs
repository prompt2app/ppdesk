//! 剪贴板图片 / 文件同步（issue #3）。文字同步仍在 session.rs 里（rtc-common.js 的 clip 消息），这里只管图片和文件。
//!
//! - 图片：一端剪贴板是图片（截图、复制网页图片…）→ 编码成 PNG（不超过 [`IMG_MAX`]）→ 经 file 通道发给对方，
//!   对方放进剪贴板（Ctrl/Cmd+V 直接粘贴成图片）。
//! - 文件：Finder / 资源管理器里 Ctrl/Cmd+C 复制的文件（不含文件夹，总大小不超过 [`FILES_MAX`]）→ 发给对方，
//!   对方放进剪贴板的文件列表（Ctrl/Cmd+V 直接粘贴成文件）。
//!
//! 协议（与 `ui/viewer/viewer.js` 一致）：
//! - 能力：两端在 ctrl 通道互报 `{t:'clip-caps', img:true, files:true}`；没报过的一方只同步文字（旧版本不受影响）。
//! - 控制端的剪贴板同步开关：`{t:'clip-sync', on:bool}`，关着就不发图片 / 文件。
//! - 传输：普通 file 通道，`file-start` 多带 `clip:{bid, kind:'img'|'files', index, count}`，`file-end` 结束一个文件；
//!   接收端按 bid 攒齐一批再放进剪贴板。带 clip 的文件存到暂存目录 `<用户数据>/clip-staging/<bid>/`，不进「下载」。
//!   只保留最新一批，更早的批次目录会被删掉（剪贴板里的文件路径要一直有效，所以不在粘贴前删）。

use crate::files::{sanitize_file_name, CHUNK_SIZE};
use bytes::BytesMut;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use webrtc::data_channel::DataChannel;

/// 图片（PNG 字节）上限
pub const IMG_MAX: usize = 10 * 1024 * 1024;
/// 一次同步的文件总大小上限
pub const FILES_MAX: u64 = 100 * 1024 * 1024;
/// 一次同步最多几个文件
pub const FILES_COUNT_MAX: usize = 500;
/// 暂存目录名（用户数据目录下）
pub const STAGING_DIR: &str = "clip-staging";
/// 发送时一次从磁盘读取的块大小（再切成 [`CHUNK_SIZE`] 的分片发）
const READ_BLOCK: usize = 1024 * 1024;
/// 数据通道里还没送出去的字节超过这个就等一等（不让内存里堆太多）
const SEND_HIGH: usize = 4 * 1024 * 1024;

pub const MSG_TOO_BIG_IMG: &str = "剪贴板图片过大（超过 10 MB），未同步";
pub const MSG_TOO_BIG_FILES: &str = "剪贴板文件总大小超过 100 MB，未同步";

/// 发给控制端的提示（toast）：`msg` 是中文原句（旧版 / Electron 控制端直接显示），`code` 是稳定的英文代码，
/// `args` 是英文版要填的参数（键名与英文模板的占位符一致；没有参数时为 Null，发送时不带 args）
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub msg: String,
    pub code: &'static str,
    pub args: Value,
}

impl Notice {
    pub fn new(msg: impl Into<String>, code: &'static str, args: Value) -> Notice {
        Notice { msg: msg.into(), code, args }
    }
}

/// 读本机剪贴板失败（应用壳的错误原文只放进 detail；msg 固定中文，旧版控制端照常显示）
pub fn read_failed(kind: ClipKind, detail: String) -> Notice {
    let (zh, what) = match kind {
        ClipKind::Image => ("图片", "image"),
        _ => ("文件", "files"),
    };
    Notice::new(format!("读取剪贴板{zh}失败：{detail}"), "clip-read-failed", json!({"kind": what, "detail": detail}))
}

/// 剪贴板里是什么（只看类型，不读内容）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    None,
    Image,
    Files,
}

impl ClipKind {
    /// 协议里的字段值
    pub fn wire(self) -> &'static str {
        match self {
            ClipKind::None => "",
            ClipKind::Image => "img",
            ClipKind::Files => "files",
        }
    }

    pub fn from_wire(s: &str) -> Option<ClipKind> {
        match s {
            "img" => Some(ClipKind::Image),
            "files" => Some(ClipKind::Files),
            _ => None,
        }
    }
}

/// 从剪贴板读出来（或要写进剪贴板）的图片 / 文件
pub enum ClipMedia {
    /// RGBA 像素（宽、高、字节）
    Image { width: usize, height: usize, rgba: Vec<u8> },
    /// 本机文件路径
    Files(Vec<PathBuf>),
}

/// 剪贴板内容的指纹（图片按尺寸和像素，文件按路径、大小、修改时间）：
/// 序号变了但内容没变（截图工具反复写、其他远程软件把同一张图写回来）时不重复发送
pub fn media_digest(m: &ClipMedia) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match m {
        ClipMedia::Image { width, height, rgba } => {
            0u8.hash(&mut h);
            (width, height).hash(&mut h);
            rgba.hash(&mut h);
        }
        ClipMedia::Files(paths) => {
            1u8.hash(&mut h);
            for p in paths {
                p.hash(&mut h);
                if let Ok(md) = std::fs::metadata(p) {
                    md.len().hash(&mut h);
                    md.modified().ok().hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

/// 要发送的一批：图片是一个 PNG，文件是若干个
#[derive(Clone)]
pub struct OutBatch {
    pub bid: String,
    pub kind: ClipKind,
    pub items: Vec<OutItem>,
}

#[derive(Clone)]
pub struct OutItem {
    pub name: String,
    pub size: u64,
    pub src: ItemSrc,
}

#[derive(Clone)]
pub enum ItemSrc {
    Mem(Arc<Vec<u8>>),
    Path(PathBuf),
}

/// 收到的一批里一个文件的元信息（file-start 的 clip 字段）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub bid: String,
    pub kind: ClipKind,
    pub index: usize,
    pub count: usize,
}

/// 解析 file-start 里的 clip 字段；字段不合法返回 None（调用方应拒收这个文件，不能当普通文件存到「下载」）
pub fn parse_meta(v: &Value) -> Option<Meta> {
    let bid = v.get("bid")?.as_str()?;
    if !valid_bid(bid) {
        return None;
    }
    let kind = ClipKind::from_wire(v.get("kind")?.as_str()?)?;
    let index = v.get("index")?.as_u64()? as usize;
    let count = v.get("count")?.as_u64()? as usize;
    let max = if kind == ClipKind::Image { 1 } else { FILES_COUNT_MAX };
    if count == 0 || count > max || index >= count {
        return None;
    }
    Some(Meta { bid: bid.into(), kind, index, count })
}

/// 批次号只允许字母数字和 `-`（它会变成目录名，不能含路径字符）
pub fn valid_bid(bid: &str) -> bool {
    !bid.is_empty() && bid.len() <= 64 && bid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// 暂存目录：`<root>/<bid>`
pub fn stage_dir(root: &Path, bid: &str) -> PathBuf {
    root.join(bid)
}

/// 删掉暂存目录里除 keep 以外的批次（只保留最新一批）
pub fn clean_stale(root: &Path, keep: &str) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        if e.file_name().to_string_lossy() != keep {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// 编码 RGBA 为 PNG（失败只可能是尺寸对不上）
pub fn encode_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 || rgba.len() != width.saturating_mul(height).saturating_mul(4) {
        return Err("图片数据无效".into());
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, width as u32, height as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut w = enc.write_header().map_err(|e| format!("图片编码失败：{e}"))?;
    w.write_image_data(rgba).map_err(|e| format!("图片编码失败：{e}"))?;
    w.finish().map_err(|e| format!("图片编码失败：{e}"))?;
    Ok(out)
}

/// 解码本模块编码的 PNG（8 位 RGBA），返回 (宽, 高, RGBA)
pub fn decode_png(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(|e| format!("图片解码失败：{e}"))?;
    let size = r.output_buffer_size().ok_or("图片太大")?;
    let mut buf = vec![0u8; size];
    let info = r.next_frame(&mut buf).map_err(|e| format!("图片解码失败：{e}"))?;
    buf.truncate(info.buffer_size());
    if info.color_type != png::ColorType::Rgba {
        // 本模块只会收到自己编码的 RGBA；其它格式补成 RGBA 不值得（会话里会报错）
        return Err("图片格式不支持".into());
    }
    Ok((info.width as usize, info.height as usize, buf))
}

/// 图片 → 一批（PNG 超过 [`IMG_MAX`] 返回 Err，提示语与控制端一致）
pub fn plan_image(width: usize, height: usize, rgba: &[u8]) -> Result<OutBatch, Notice> {
    let png = encode_png(width, height, rgba).map_err(|e| Notice::new(e.clone(), "clip-encode-failed", json!({"detail": e})))?;
    if png.len() > IMG_MAX {
        return Err(Notice::new(MSG_TOO_BIG_IMG, "clip-image-too-big", json!({"size": "10 MB"})));
    }
    Ok(OutBatch {
        bid: new_bid(),
        kind: ClipKind::Image,
        items: vec![OutItem { name: "image.png".into(), size: png.len() as u64, src: ItemSrc::Mem(Arc::new(png)) }],
    })
}

/// 读到的剪贴板图片 / 文件 → 准备发的一批（阻塞：图片要编码 PNG）。返回 (批次, 跳过的文件夹数)；只有文件夹时 Err
pub fn plan_media(m: ClipMedia) -> Result<(OutBatch, usize), Notice> {
    match m {
        ClipMedia::Image { width, height, rgba } => plan_image(width, height, &rgba).map(|b| (b, 0)),
        ClipMedia::Files(paths) => {
            let (b, skipped) = plan_files(&paths)?;
            if b.items.is_empty() {
                return Err(Notice::new("剪贴板里只有文件夹，暂不支持同步文件夹", "clip-only-folders", Value::Null));
            }
            Ok((b, skipped))
        }
    }
}

/// 文件列表 → 一批：跳过文件夹（返回跳过个数）；总大小超过 [`FILES_MAX`] 或个数超过 [`FILES_COUNT_MAX`] 返回 Err。
/// 没有任何可发的文件时返回的批次 items 为空（调用方当作没有内容）。
pub fn plan_files(paths: &[PathBuf]) -> Result<(OutBatch, usize), Notice> {
    let mut items = Vec::new();
    let mut skipped = 0usize;
    let mut total: u64 = 0;
    for p in paths {
        let Ok(md) = std::fs::metadata(p) else {
            skipped += 1;
            continue;
        };
        if !md.is_file() {
            skipped += 1;
            continue;
        }
        total = total.saturating_add(md.len());
        if total > FILES_MAX {
            return Err(Notice::new(MSG_TOO_BIG_FILES, "clip-files-too-big", json!({"size": "100 MB"})));
        }
        if items.len() >= FILES_COUNT_MAX {
            return Err(Notice::new(
                format!("一次最多同步 {FILES_COUNT_MAX} 个文件，未同步"),
                "clip-too-many-files",
                json!({"max": FILES_COUNT_MAX}),
            ));
        }
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        items.push(OutItem { name: sanitize_file_name(&name), size: md.len(), src: ItemSrc::Path(p.clone()) });
    }
    let kind = ClipKind::Files;
    Ok((OutBatch { bid: new_bid(), kind, items }, skipped))
}

/// 读一个文件的一段（阻塞调用）
pub fn read_range(item: &OutItem, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    match &item.src {
        ItemSrc::Mem(v) => {
            let s = (offset as usize).min(v.len());
            let e = s.saturating_add(len).min(v.len());
            Ok(v[s..e].to_vec())
        }
        ItemSrc::Path(p) => {
            let mut f = std::fs::File::open(p)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; len];
            let mut n = 0;
            while n < len {
                let k = f.read(&mut buf[n..])?;
                if k == 0 {
                    break;
                }
                n += k;
            }
            buf.truncate(n);
            Ok(buf)
        }
    }
}

pub fn new_bid() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// 把一批经 file 通道发出去：每个文件 file-start（带 clip）→ 16KB 分片 → file-end。
/// `paused`：控制端发了 file-pause 时暂停（file-resume 后继续）；数据通道里积压超过 [`SEND_HIGH`] 时也等。
/// 通道关闭返回 Err。
pub async fn send_batch(dc: Arc<dyn DataChannel>, batch: OutBatch, paused: Arc<AtomicBool>) -> Result<(), String> {
    let count = batch.items.len();
    for (index, item) in batch.items.iter().enumerate() {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let start = json!({
            "t": "file-start",
            "id": id,
            "name": item.name,
            "size": item.size,
            "clip": {"bid": batch.bid, "kind": batch.kind.wire(), "index": index, "count": count},
        });
        dc.send_text(&start.to_string()).await.map_err(|e| format!("发送失败：{e}"))?;
        let mut off: u64 = 0;
        while off < item.size {
            wait_ready(&dc, &paused).await?;
            let block = {
                let it = item.clone();
                let o = off;
                tokio::task::spawn_blocking(move || read_range(&it, o, READ_BLOCK))
                    .await
                    .map_err(|e| format!("读取失败：{e}"))?
                    .map_err(|e| format!("读取文件失败：{e}"))?
            };
            if block.is_empty() {
                return Err("文件在发送过程中变小了".into());
            }
            for piece in block.chunks(CHUNK_SIZE) {
                wait_ready(&dc, &paused).await?;
                dc.send(BytesMut::from(piece)).await.map_err(|e| format!("发送失败：{e}"))?;
            }
            off += block.len() as u64;
        }
        dc.send_text(&json!({"t": "file-end", "id": id}).to_string()).await.map_err(|e| format!("发送失败：{e}"))?;
    }
    Ok(())
}

/// 等到能继续发：没被暂停、积压不太多（通道关闭返回 Err）
async fn wait_ready(dc: &Arc<dyn DataChannel>, paused: &AtomicBool) -> Result<(), String> {
    loop {
        let busy = paused.load(Ordering::SeqCst) || dc.outstanding_bytes().await.map_err(|e| format!("发送失败：{e}"))? > SEND_HIGH;
        if !busy {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 收到的一批：按序号攒齐（图片 1 个，文件若干个）。只在这一批结束（齐了或第一次失败）时通过 `put` 返回一次结果
pub struct Inbox {
    pub bid: String,
    pub kind: ClipKind,
    got: Vec<Option<PathBuf>>,
    reported: bool,
}

impl Inbox {
    pub fn new(meta: &Meta) -> Inbox {
        Inbox { bid: meta.bid.clone(), kind: meta.kind, got: vec![None; meta.count], reported: false }
    }

    pub fn is_for(&self, bid: &str) -> bool {
        self.bid == bid
    }

    /// 一个文件收完（Ok 路径）或失败（Err 原因）。全部齐了返回 Some(Ok(路径列表))，第一次失败返回 Some(Err(原因))，其余返回 None
    pub fn put(&mut self, index: usize, r: Result<PathBuf, String>) -> Option<Result<Vec<PathBuf>, String>> {
        if self.reported {
            return None;
        }
        match r {
            Ok(p) => {
                if let Some(slot) = self.got.get_mut(index) {
                    *slot = Some(p);
                }
            }
            Err(e) => {
                self.reported = true;
                return Some(Err(e));
            }
        }
        if self.got.iter().all(|g| g.is_some()) {
            self.reported = true;
            return Some(Ok(self.got.iter().flatten().cloned().collect()));
        }
        None
    }
}

/// 把收到的文件放进剪贴板需要的 ClipMedia（阻塞：图片要读 PNG 解码）
pub fn inbox_media(kind: ClipKind, paths: &[PathBuf]) -> Result<ClipMedia, String> {
    match kind {
        ClipKind::Files => Ok(ClipMedia::Files(paths.to_vec())),
        ClipKind::Image => {
            let p = paths.first().ok_or("图片为空")?;
            let bytes = std::fs::read(p).map_err(|e| format!("读取图片失败：{e}"))?;
            let (width, height, rgba) = decode_png(&bytes)?;
            Ok(ClipMedia::Image { width, height, rgba })
        }
        ClipKind::None => Err("没有内容".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_same_content_same_value() {
        let img = |px: u8| ClipMedia::Image { width: 2, height: 1, rgba: vec![px; 8] };
        assert_eq!(media_digest(&img(1)), media_digest(&img(1)));
        assert_ne!(media_digest(&img(1)), media_digest(&img(2)));
        let a = ClipMedia::Image { width: 2, height: 1, rgba: vec![0; 8] };
        let b = ClipMedia::Image { width: 1, height: 2, rgba: vec![0; 8] };
        assert_ne!(media_digest(&a), media_digest(&b));
        let d = tmpdir("digest");
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        let files = || ClipMedia::Files(vec![f.clone()]);
        assert_eq!(media_digest(&files()), media_digest(&files()));
        std::fs::write(&f, b"xy").unwrap();
        let before = media_digest(&ClipMedia::Files(vec![d.join("none")]));
        assert_ne!(media_digest(&files()), before);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ppdesk-clip-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn png_roundtrip() {
        let (w, h) = (3usize, 2usize);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i * 7) as u8).collect();
        let png = encode_png(w, h, &rgba).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (dw, dh, dr) = decode_png(&png).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(dr, rgba);
    }

    #[test]
    fn png_rejects_bad_size() {
        assert!(encode_png(2, 2, &[0u8; 15]).is_err());
        assert!(encode_png(0, 2, &[]).is_err());
    }

    #[test]
    fn image_over_limit_is_refused() {
        // 纯色图压缩得很小，用随机数据撑大到超过上限
        let (w, h) = (2000usize, 1400usize);
        let mut x: u32 = 1;
        let rgba: Vec<u8> = (0..w * h * 4)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        assert_eq!(plan_image(w, h, &rgba).err().map(|n| n.msg).as_deref(), Some(MSG_TOO_BIG_IMG));
        let small = vec![255u8; 4 * 4 * 4];
        let b = plan_image(4, 4, &small).unwrap();
        assert_eq!(b.kind, ClipKind::Image);
        assert_eq!(b.items.len(), 1);
    }

    #[test]
    fn files_skip_dirs_and_cap_total() {
        let d = tmpdir("plan");
        let f1 = d.join("a.txt");
        std::fs::write(&f1, b"hello").unwrap();
        let sub = d.join("dir");
        std::fs::create_dir_all(&sub).unwrap();
        let (b, skipped) = plan_files(&[f1.clone(), sub.clone(), d.join("missing")]).unwrap();
        assert_eq!(skipped, 2);
        assert_eq!(b.items.len(), 1);
        assert_eq!(b.items[0].name, "a.txt");
        assert_eq!(b.items[0].size, 5);
        assert_eq!(read_range(&b.items[0], 1, 3).unwrap(), b"ell");
        assert_eq!(read_range(&b.items[0], 4, 100).unwrap(), b"o");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn meta_parsing_rejects_bad_fields() {
        let ok = json!({"bid": "abc-1", "kind": "files", "index": 1, "count": 2});
        assert_eq!(parse_meta(&ok), Some(Meta { bid: "abc-1".into(), kind: ClipKind::Files, index: 1, count: 2 }));
        assert!(parse_meta(&json!({"bid": "../x", "kind": "files", "index": 0, "count": 1})).is_none(), "bid 不能含路径字符");
        assert!(parse_meta(&json!({"bid": "a", "kind": "img", "index": 0, "count": 2})).is_none(), "图片只能 1 个");
        assert!(parse_meta(&json!({"bid": "a", "kind": "files", "index": 2, "count": 2})).is_none(), "序号越界");
        assert!(parse_meta(&json!({"bid": "a", "kind": "video", "index": 0, "count": 1})).is_none());
        assert!(parse_meta(&json!({"bid": "a", "kind": "files", "index": 0, "count": 0})).is_none());
    }

    #[test]
    fn inbox_completes_and_fails() {
        let m = |i, c| Meta { bid: "b".into(), kind: ClipKind::Files, index: i, count: c };
        let mut ib = Inbox::new(&m(0, 2));
        assert!(ib.put(1, Ok("/x/2".into())).is_none());
        let done = ib.put(0, Ok("/x/1".into())).unwrap().unwrap();
        assert_eq!(done, vec![PathBuf::from("/x/1"), PathBuf::from("/x/2")]);
        assert!(ib.put(0, Ok("/x/1".into())).is_none(), "结果只回报一次");
        let mut bad = Inbox::new(&m(0, 2));
        assert_eq!(bad.put(0, Err("写盘失败".into())), Some(Err("写盘失败".into())));
        assert!(bad.put(1, Ok("/x/2".into())).is_none(), "失败后的文件不再重复回报");
        assert!(bad.is_for("b") && !bad.is_for("c"));
    }

    #[test]
    fn clean_stale_keeps_latest_batch() {
        let root = tmpdir("stale");
        std::fs::create_dir_all(root.join("old")).unwrap();
        std::fs::create_dir_all(root.join("new")).unwrap();
        clean_stale(&root, "new");
        assert!(!root.join("old").exists());
        assert!(root.join("new").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
