//! macOS：CoreGraphics 显示器枚举、ScreenCaptureKit 抓屏、VideoToolbox 编码。

pub mod display;
pub mod sck;
pub mod vt;

use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use std::ptr::NonNull;

/// 持有一个 CVPixelBuffer 的引用计数（可跨线程传递）。
///
/// 安全前提：CVPixelBuffer 的 retain/release 是线程安全的；抓屏回调之后我们只读它（交给 VT 编码），
/// 不会在多个线程里同时锁定写入。
#[derive(Clone)]
pub struct PixelBuffer(CFRetained<CVPixelBuffer>);

// SAFETY: 见上方说明——只做引用计数和只读访问
unsafe impl Send for PixelBuffer {}
// SAFETY: 同上
unsafe impl Sync for PixelBuffer {}

impl PixelBuffer {
    /// 对一个借用（+0）的 CVPixelBufferRef 做 retain 后持有
    ///
    /// # Safety
    /// `ptr` 必须为空或指向有效的 CVPixelBuffer。
    pub unsafe fn retain_raw(ptr: *mut std::ffi::c_void) -> Option<PixelBuffer> {
        let p = NonNull::new(ptr as *mut CVPixelBuffer)?;
        // SAFETY: 调用方保证指针有效
        Some(PixelBuffer(unsafe { CFRetained::retain(p) }))
    }

    pub fn from_retained(pb: CFRetained<CVPixelBuffer>) -> PixelBuffer {
        PixelBuffer(pb)
    }

    pub fn buffer(&self) -> &CVPixelBuffer {
        &self.0
    }

    pub fn size(&self) -> (u32, u32) {
        (CVPixelBufferGetWidth(&self.0) as u32, CVPixelBufferGetHeight(&self.0) as u32)
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

/// 是否已授予「屏幕录制」权限（不弹窗）
pub fn screen_capture_allowed() -> bool {
    // SAFETY: 无参数系统调用，只查询本进程 TCC 状态
    unsafe { CGPreflightScreenCaptureAccess() }
}
