//! macOS：VideoToolbox 同步解码（[`vt`]）、Metal 呈现与画面视图（[`render`]）。

pub mod render;
pub mod vt;

use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};

/// 持有一个解码输出的 CVPixelBuffer（NV12，IOSurface）。
///
/// 安全前提：CVPixelBuffer 的 retain/release 线程安全；解码器交出后只读（呈现线程映射成纹理、测量钩子只读锁）。
#[derive(Clone)]
pub struct CvBuf(pub(crate) CFRetained<CVPixelBuffer>);

// SAFETY: 见上方说明
unsafe impl Send for CvBuf {}
// SAFETY: 同上
unsafe impl Sync for CvBuf {}

impl CvBuf {
    pub fn buffer(&self) -> &CVPixelBuffer {
        &self.0
    }

    pub fn luma(&self, x: usize, y: usize) -> Option<u8> {
        self.lumas(&[(x, y)], usize::MAX, usize::MAX).and_then(|v| v.first().copied())
    }

    /// 只读锁定后读 Y 平面上若干点（几十微秒）
    pub fn lumas(&self, pts: &[(usize, usize)], w: usize, h: usize) -> Option<Vec<u8>> {
        let ro = CVPixelBufferLockFlags::ReadOnly;
        // SAFETY: 只读锁定期间按行宽读取，坐标已检查在画面内
        unsafe {
            if CVPixelBufferLockBaseAddress(&self.0, ro) != 0 {
                return None;
            }
            let base = CVPixelBufferGetBaseAddressOfPlane(&self.0, 0) as *const u8;
            let stride = CVPixelBufferGetBytesPerRowOfPlane(&self.0, 0);
            let out = if base.is_null() {
                None
            } else {
                pts.iter().map(|&(x, y)| (x < w && y < h && x < stride).then(|| *base.add(y * stride + x))).collect()
            };
            CVPixelBufferUnlockBaseAddress(&self.0, ro);
            out
        }
    }
}

/// 测试用（e2e `onTop`，延迟测量）：把窗口浮在所有桌面和全屏应用之上，不激活本程序、不抢焦点。
/// 用户在用电脑（全屏应用、别的桌面）时测试窗口仍可见，Metal 照常上屏、rAF 不暂停。
///
/// # Safety
/// `ns_window` 必须是有效的 NSWindow 指针；只能在主线程调用。
pub unsafe fn float_window(ns_window: *mut std::ffi::c_void, on: bool) {
    use objc2_app_kit::{NSWindow, NSWindowCollectionBehavior};
    let Some(w) = (unsafe { (ns_window as *const NSWindow).as_ref() }) else { return };
    let b = NSWindowCollectionBehavior::CanJoinAllSpaces
        | NSWindowCollectionBehavior::FullScreenAuxiliary
        | NSWindowCollectionBehavior::Stationary;
    if on {
        w.setCollectionBehavior(w.collectionBehavior() | b);
        // NSStatusWindowLevel
        w.setLevel(25);
        w.orderFrontRegardless();
    } else {
        w.setCollectionBehavior(w.collectionBehavior() & !b);
        w.setLevel(0);
    }
}
