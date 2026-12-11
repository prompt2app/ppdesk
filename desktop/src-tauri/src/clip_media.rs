//! 剪贴板里的图片 / 文件（issue #3）的系统一侧：序号和类型、读写图片、读写文件列表。
//! 文字同步仍在 commands.rs（read_clipboard / write_clipboard）。
//!
//! - 序号：macOS 的 NSPasteboard changeCount，Windows 的剪贴板序号（GetClipboardSequenceNumber）；内容每变一次就变，很快。
//! - 类型：文件列表 > 图片；只看剪贴板里有没有这类格式，不读内容。
//! - 图片：用 arboard 读写 RGBA（macOS / Windows 都支持）。
//! - 文件列表：macOS 用 NSPasteboard 文件 URL，Windows 用 CF_HDROP（DROPFILES）。

use ppdesk_host::clip::{ClipKind, ClipMedia};
use std::path::PathBuf;

/// 剪贴板序号和类型（阻塞调用，很快）
pub fn probe() -> (u64, ClipKind) {
    platform::probe()
}

/// 读剪贴板里的图片（RGBA）或文件列表（阻塞调用）
pub fn read_media(kind: ClipKind) -> Result<ClipMedia, String> {
    match kind {
        ClipKind::Image => {
            let img = with_clipboard(|c| c.get_image()).map_err(|e| format!("读取剪贴板图片失败：{e}"))?;
            Ok(ClipMedia::Image { width: img.width, height: img.height, rgba: img.bytes.into_owned() })
        }
        ClipKind::Files => Ok(ClipMedia::Files(platform::read_files())),
        ClipKind::None => Err("剪贴板里没有图片或文件".into()),
    }
}

/// 把图片（RGBA）或文件列表放进剪贴板（阻塞调用），返回写入后的序号
pub fn write_media(m: ClipMedia) -> Result<u64, String> {
    match m {
        ClipMedia::Image { width, height, rgba } => {
            let data = arboard::ImageData { width, height, bytes: std::borrow::Cow::Owned(rgba) };
            with_clipboard(|c| c.set_image(data.clone())).map_err(|e| format!("写入剪贴板图片失败：{e}"))?;
        }
        ClipMedia::Files(paths) => platform::write_files(&paths)?,
    }
    Ok(platform::seq())
}

/// arboard 偶尔会因为别的程序正占着剪贴板而失败，重试几次（与文字读写相同）
fn with_clipboard<T>(mut f: impl FnMut(&mut arboard::Clipboard) -> Result<T, arboard::Error>) -> Result<T, arboard::Error> {
    let mut last = None;
    for _ in 0..3 {
        match arboard::Clipboard::new().and_then(|mut c| f(&mut c)) {
            Ok(v) => return Ok(v),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    Err(last.unwrap_or(arboard::Error::ClipboardNotSupported))
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSString, NSURL};

    pub fn seq() -> u64 {
        NSPasteboard::generalPasteboard().changeCount() as u64
    }

    pub fn probe() -> (u64, ClipKind) {
        let pb = NSPasteboard::generalPasteboard();
        let seq = pb.changeCount() as u64;
        let types: Vec<String> = pb.types().map(|a| a.iter().map(|t| t.to_string()).collect()).unwrap_or_default();
        let has = |names: &[&str]| types.iter().any(|t| names.contains(&t.as_str()));
        let kind = if has(&["public.file-url", "NSFilenamesPboardType"]) {
            ClipKind::Files
        } else if has(&["public.png", "public.tiff"]) {
            ClipKind::Image
        } else {
            ClipKind::None
        };
        (seq, kind)
    }

    /// Finder 复制文件时每个文件是一个 pasteboard item，带 public.file-url
    pub fn read_files() -> Vec<PathBuf> {
        let pb = NSPasteboard::generalPasteboard();
        let mut out = Vec::new();
        let Some(items) = pb.pasteboardItems() else { return out };
        for item in items.iter() {
            let Some(s) = item.stringForType(unsafe { NSPasteboardTypeFileURL }) else { continue };
            let Some(url) = NSURL::URLWithString(&s) else { continue };
            if let Some(p) = url.path() {
                out.push(PathBuf::from(p.to_string()));
            }
        }
        out
    }

    pub fn write_files(paths: &[PathBuf]) -> Result<(), String> {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        let urls: Vec<_> = paths
            .iter()
            .map(|p| {
                ProtocolObject::<dyn NSPasteboardWriting>::from_retained(NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy())))
            })
            .collect();
        if pb.writeObjects(&NSArray::from_retained_slice(&urls)) {
            Ok(())
        } else {
            Err("写入剪贴板文件列表失败".into())
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::BOOL;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, POINT};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
        SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};
    use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP};
    use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

    pub fn seq() -> u64 {
        // SAFETY: 无参数的系统调用，只读剪贴板序号
        unsafe { GetClipboardSequenceNumber() as u64 }
    }

    fn available(format: u32) -> bool {
        // SAFETY: 只查询格式是否存在，不需要打开剪贴板
        unsafe { IsClipboardFormatAvailable(format).is_ok() }
    }

    pub fn probe() -> (u64, ClipKind) {
        let s = seq();
        let kind = if available(CF_HDROP.0 as u32) {
            ClipKind::Files
        } else if [CF_DIB, CF_DIBV5, CF_BITMAP].iter().any(|f| available(f.0 as u32)) {
            ClipKind::Image
        } else {
            ClipKind::None
        };
        (s, kind)
    }

    pub fn read_files() -> Vec<PathBuf> {
        let mut out = Vec::new();
        // SAFETY: 打开剪贴板后读 CF_HDROP，句柄归系统所有（不释放）；所有路径都会关闭剪贴板
        unsafe {
            if OpenClipboard(None).is_err() {
                return out;
            }
            if let Ok(h) = GetClipboardData(CF_HDROP.0 as u32) {
                let hdrop = HDROP(h.0);
                let n = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
                for i in 0..n {
                    let len = DragQueryFileW(hdrop, i, None) as usize;
                    let mut buf = vec![0u16; len + 1];
                    let got = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                    out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got.min(buf.len())])));
                }
            }
            let _ = CloseClipboard();
        }
        out
    }

    pub fn write_files(paths: &[PathBuf]) -> Result<(), String> {
        // DROPFILES 头 + 以双 NUL 结尾的 UTF-16 路径列表
        let mut wide: Vec<u16> = Vec::new();
        for p in paths {
            wide.extend(p.as_os_str().encode_wide());
            wide.push(0);
        }
        wide.push(0);
        let header = std::mem::size_of::<DROPFILES>();
        let total = header + wide.len() * 2;
        // SAFETY: 分配一块全局内存，按 DROPFILES 布局写入；成功交给剪贴板后归系统所有，失败时自己释放
        unsafe {
            let h = GlobalAlloc(GHND, total).map_err(|e| format!("分配内存失败：{e}"))?;
            let ptr = GlobalLock(h) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(Some(h));
                return Err("锁定内存失败".into());
            }
            let df = DROPFILES { pFiles: header as u32, pt: POINT { x: 0, y: 0 }, fNC: BOOL(0), fWide: BOOL(1) };
            std::ptr::write_unaligned(ptr as *mut DROPFILES, df);
            std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr.add(header), wide.len() * 2);
            let _ = GlobalUnlock(h);
            if OpenClipboard(None).is_err() {
                let _ = GlobalFree(Some(h));
                return Err("打开剪贴板失败（可能被别的程序占用）".into());
            }
            let _ = EmptyClipboard();
            let ok = SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(h.0))).is_ok();
            let _ = CloseClipboard();
            if !ok {
                let _ = GlobalFree(Some(h));
                return Err("写入剪贴板文件列表失败".into());
            }
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::*;

    pub fn seq() -> u64 {
        0
    }

    pub fn probe() -> (u64, ClipKind) {
        (0, ClipKind::None)
    }

    pub fn read_files() -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn write_files(_: &[PathBuf]) -> Result<(), String> {
        Err("当前系统不支持剪贴板文件列表".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 会改动系统剪贴板，所以默认忽略；需要时手动跑：
    /// cargo test -p ppdesk clip_media -- --ignored --test-threads=1
    #[test]
    #[ignore = "会改动系统剪贴板，手动运行"]
    fn roundtrip_on_real_clipboard() {
        // 图片：2×2 RGBA 写进剪贴板，序号变了，类型是图片，读回来像素一致
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 255];
        let s1 = write_media(ClipMedia::Image { width: 2, height: 2, rgba: rgba.clone() }).expect("写图片");
        let (s, kind) = probe();
        assert_eq!(s, s1, "写入后序号一致");
        assert_eq!(kind, ClipKind::Image);
        match read_media(ClipKind::Image).expect("读图片") {
            ClipMedia::Image { width, height, rgba: r } => assert_eq!((width, height, r), (2, 2, rgba)),
            _ => panic!("应读到图片"),
        }

        // 文件：写一个临时文件的路径，读回来是同一个路径，类型是文件（优先于图片）
        let f = std::env::temp_dir().join(format!("ppdesk-clip-test-{}.txt", std::process::id()));
        std::fs::write(&f, b"hi").unwrap();
        let s2 = write_media(ClipMedia::Files(vec![f.clone()])).expect("写文件");
        let (s, kind) = probe();
        assert_eq!(s, s2);
        assert_eq!(kind, ClipKind::Files);
        match read_media(ClipKind::Files).expect("读文件") {
            ClipMedia::Files(paths) => assert_eq!(paths, vec![f.clone()]),
            _ => panic!("应读到文件"),
        }
        let _ = std::fs::remove_file(&f);
    }
}
