//! Windows：显示器枚举、DXGI Desktop Duplication 抓屏（失败回退 GDI）、Media Foundation H.264 编码。
//!
//! 抓屏线程把画面拷回 CPU，合成光标，按画质档位缩小后转成 NV12 交给编码器（与测试画面同一条路径），
//! 编码器只需支持 NV12 输入。

pub mod display;
pub mod dxgi;
pub mod lock;
pub mod mf;
pub mod wgc;

use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

/// 当前线程进入 COM 多线程套间（重复调用无害）
pub(crate) fn ensure_com() {
    // SAFETY: 只初始化 COM；已初始化时返回 S_FALSE / RPC_E_CHANGED_MODE，忽略
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// 显示器 id（\\.\DISPLAY1）→ 设备名的 UTF-16（DXGI_OUTPUT_DESC.DeviceName 比较用）
pub(crate) fn wide_eq(a: &[u16], b: &str) -> bool {
    let end = a.iter().position(|c| *c == 0).unwrap_or(a.len());
    String::from_utf16_lossy(&a[..end]) == b
}
