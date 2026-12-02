//! PP远程原生控制端（SPEC-RS §18）：控制端不再用 WebView 的 WebRTC 播放画面，改由 Rust 收流（webrtc-rs answerer）、
//! 自己组帧与丢包处理（立即显示、NACK / PLI）、硬件解码、Metal 直接呈现；工具栏等界面仍是 WebView（透明，叠在画面上面）。

pub mod assembler;
pub mod decode;
pub mod depack;
#[cfg(target_os = "macos")]
pub mod mac;
pub mod pipeline;
pub mod present;
pub mod session;
pub mod vpx;

use std::sync::OnceLock;

static FAKE_FAIL: OnceLock<String> = OnceLock::new();

/// 测试开关（只由 src-tauri 的 dev-flags 构建设置）：`init` | `decoder` | `decode`，模拟原生控制端各阶段失败，验证回退
pub fn set_fake_fail(what: &str) {
    let _ = FAKE_FAIL.set(what.to_string());
}

pub fn fake_fail() -> Option<&'static str> {
    FAKE_FAIL.get().map(String::as_str).filter(|s| !s.is_empty())
}

/// 本机能否用原生控制端（能力检测，SPEC-RS §18.13）：mac 有 Metal 设备；其它平台暂不支持（C 段）
pub fn native_capable() -> Result<(), String> {
    if fake_fail() == Some("init") {
        return Err("测试开关 PPDESK_FAKE_NATIVE_FAIL=init".into());
    }
    #[cfg(target_os = "macos")]
    {
        if !mac::render::metal_available() {
            return Err("没有 Metal 设备".into());
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("本平台的原生控制端尚未实现（SPEC-RS §18.15 C 段）".into())
    }
}
