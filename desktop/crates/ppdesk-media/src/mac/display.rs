//! 显示器枚举（CoreGraphics）：id 为 CGDirectDisplayID 的十进制字符串（与 Electron 的 display.id 相同），
//! 宽高为物理像素，bounds 为全局逻辑点（注入鼠标用）。没有「屏幕录制」权限时返回空列表（会话以 capture-failed 结束，
//! 与 Electron 版 desktopCapturer 没有源时一致）。

use crate::{DisplayInfo, Rect};
use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
    fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *mut c_void) -> usize;
    fn CGDisplayModeRelease(mode: *mut c_void);
    fn CGDisplayIsBuiltin(display: u32) -> u32;
}

/// 所有活动显示器（不检查权限）
pub fn list_all() -> Vec<DisplayInfo> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    // SAFETY: 缓冲区长度与 max 一致
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) } != 0 {
        return vec![];
    }
    // SAFETY: 无参数
    let main = unsafe { CGMainDisplayID() };
    let mut out: Vec<DisplayInfo> = ids[..n as usize]
        .iter()
        .enumerate()
        .map(|(i, &id)| {
            // SAFETY: id 来自系统返回的活动显示器列表；mode 用完即释放
            let (b, pw, ph, builtin) = unsafe {
                let b = CGDisplayBounds(id);
                let m = CGDisplayCopyDisplayMode(id);
                let (pw, ph) = if m.is_null() {
                    (b.size.width as usize, b.size.height as usize)
                } else {
                    let r = (CGDisplayModeGetPixelWidth(m), CGDisplayModeGetPixelHeight(m));
                    CGDisplayModeRelease(m);
                    r
                };
                (b, pw, ph, CGDisplayIsBuiltin(id) != 0)
            };
            let scale = if b.size.width > 0.0 { pw as f64 / b.size.width } else { 1.0 };
            DisplayInfo {
                id: id.to_string(),
                name: if builtin { "内建显示器".into() } else { format!("显示器 {}", i + 1) },
                width: pw as u32,
                height: ph as u32,
                primary: id == main,
                bounds: Rect { x: b.origin.x, y: b.origin.y, width: b.size.width, height: b.size.height },
                scale,
                fake: false,
            }
        })
        .collect();
    out.sort_by_key(|d| !d.primary);
    out
}

/// 可抓的显示器：没有屏幕录制权限时为空
pub fn list() -> Vec<DisplayInfo> {
    if !super::screen_capture_allowed() {
        log::warn!("[capture] 未授予「屏幕录制」权限，没有可抓的显示器");
        return vec![];
    }
    list_all()
}
