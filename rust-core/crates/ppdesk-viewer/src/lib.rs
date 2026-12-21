//! PP远程原生控制端（SPEC-RS §18）：控制端不再用 WebView 的 WebRTC 播放画面，改由 Rust 收流（webrtc-rs answerer）、
//! 自己组帧与丢包处理（立即显示、NACK / PLI）、硬件解码、直接呈现（mac Metal / Windows D3D11 + DirectComposition）；
//! 工具栏等界面仍是 WebView（透明，叠在画面上面）。

pub mod assembler;
pub mod decode;
pub mod depack;
#[cfg(target_os = "macos")]
pub mod mac;
pub mod pipeline;
pub mod present;
pub mod session;
pub mod vpx;
#[cfg(windows)]
pub mod win;

use std::sync::OnceLock;

static FAKE_FAIL: OnceLock<String> = OnceLock::new();

/// 测试开关（只由 src-tauri 的 dev-flags 构建设置）：`init` | `decoder` | `decode`，模拟原生控制端各阶段失败，验证回退；
/// `no-h264` 模拟没有 H.264 解码器的 Windows N（只接受 VP8）
pub fn set_fake_fail(what: &str) {
    let _ = FAKE_FAIL.set(what.to_string());
}

pub fn fake_fail() -> Option<&'static str> {
    FAKE_FAIL.get().map(String::as_str).filter(|s| !s.is_empty())
}

/// 本机能否用原生控制端（能力检测，SPEC-RS §18.13）：mac 有 Metal 设备；Windows 能建 D3D11 设备（硬件或 WARP）且
/// 至少能解一种编码（H.264 MFT 或 libvpx）；其它平台不支持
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
    #[cfg(windows)]
    {
        win::capable()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Err("本平台没有原生控制端".into())
    }
}
