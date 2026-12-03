//! 平台相关的小功能：系统权限查询、打开系统设置、打开外部链接。

use serde_json::{json, Value};

#[cfg(target_os = "macos")]
mod mac {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        pub fn CGPreflightScreenCaptureAccess() -> bool;
        pub fn CGRequestScreenCaptureAccess() -> bool;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        pub fn AXIsProcessTrusted() -> u8;
    }
}

/// app:checkPermissions。mac：`{screen, accessibility}`；Windows：`{screen, accessibility:true, captureOk}`
pub fn check_permissions(fake_screen: bool, fake_input: bool) -> Value {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: 两个系统函数都无参数、线程安全，只查询当前进程的 TCC 状态
        let screen = fake_screen || unsafe { mac::CGPreflightScreenCaptureAccess() };
        let ax = fake_input || unsafe { mac::AXIsProcessTrusted() } != 0;
        json!({"screen": if screen { "granted" } else { "denied" }, "accessibility": ax})
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (fake_screen, fake_input);
        // Windows 真抓一帧的自检在 M4 做（DXGI / GDI）；M1 先如实标明
        json!({"screen": "granted", "accessibility": true, "captureOk": true, "unimplemented": "抓屏自检尚未实现（M4）"})
    }
}

pub fn open_permission_settings(kind: &str) {
    #[cfg(target_os = "macos")]
    {
        let pane = if kind == "accessibility" {
            "Privacy_Accessibility"
        } else if kind == "localNetwork" {
            "Privacy_LocalNetwork"
        } else {
            // 调用一次申请接口，让系统把本应用加入「屏幕录制」列表
            // SAFETY: 无参数系统调用
            unsafe {
                mac::CGRequestScreenCaptureAccess();
            }
            "Privacy_ScreenCapture"
        };
        open_url(&format!("x-apple.systempreferences:com.apple.preference.security?{pane}"));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = kind;
    }
}

/// 用系统默认程序打开链接（调用方已校验只允许 https / 系统设置链接）
pub fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    #[cfg(windows)]
    let r = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn()
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = r {
        log::warn!("[main] 打开链接失败 {e}");
    }
}
