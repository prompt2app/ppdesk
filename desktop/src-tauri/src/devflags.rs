//! 测试 / 调试用环境变量开关：只在 `dev-flags` 特性下生效，正式安装包里一律忽略，
//! 防止本机其它程序通过环境变量静默绕过「需要本机确认」、替换屏幕或输入等（与 Electron 版 devflags.js 同义）。
use std::path::PathBuf;

#[cfg(feature = "dev-flags")]
fn flag(name: &str) -> bool {
    std::env::var(name).map(|v| v == "1").unwrap_or(false)
}

#[cfg(not(feature = "dev-flags"))]
fn flag(_name: &str) -> bool {
    false
}

pub fn auto_accept() -> bool {
    flag("PPDESK_AUTO_ACCEPT")
}

pub fn fake_screen() -> bool {
    fake_screen_count() > 0
}

/// PPDESK_FAKE_SCREEN=1 与 Electron 版相同（一个 1280×720 假显示器）；Rust 版另支持 =2（再加一个 1920×1080，测显示器切换）
pub fn fake_screen_count() -> u32 {
    if !cfg!(feature = "dev-flags") {
        return 0;
    }
    std::env::var("PPDESK_FAKE_SCREEN").ok().and_then(|v| v.parse::<u32>().ok()).map(|n| n.min(2)).unwrap_or(0)
}

/// PPDESK_FAKE_SAFESTORAGE=1（与 Electron 版同名）：「记住密码」用假的加密，不碰系统钥匙串 / DPAPI（e2e）
pub fn fake_safe_storage() -> bool {
    flag("PPDESK_FAKE_SAFESTORAGE")
}

/// PPDESK_RELAY_ONLY=1：原生控制端只走 TURN 中转（本机没有「本地网络」权限、局域网直连发不出包时测试用）
pub fn relay_only() -> bool {
    flag("PPDESK_RELAY_ONLY")
}

pub fn fake_input() -> bool {
    flag("PPDESK_FAKE_INPUT")
}

/// PPDESK_FAKE_LOSS=<百分比>：被控端随机丢弃这么多比例的视频 RTP 包（不经 NACK 重传），测弱网自适应码率；最多 50
pub fn fake_loss() -> f64 {
    if !cfg!(feature = "dev-flags") {
        return 0.0;
    }
    std::env::var("PPDESK_FAKE_LOSS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 50.0) / 100.0)
        .unwrap_or(0.0)
}

/// PPDESK_FAKE_NET_LOSS=<百分比>：被控端在网络出口处随机丢弃这么多比例的 RTP（已进 NACK 缓冲，可重传恢复），测原生控制端的 NACK / PLI；最多 50
pub fn fake_net_loss() -> f64 {
    if !cfg!(feature = "dev-flags") {
        return 0.0;
    }
    std::env::var("PPDESK_FAKE_NET_LOSS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 50.0) / 100.0)
        .unwrap_or(0.0)
}

/// PPDESK_FAKE_NATIVE_FAIL=init|decoder|decode：模拟原生控制端在能力检测 / 建解码器 / 解码时失败，验证回退到 WebView 播放；
/// no-h264：模拟没有 H.264 解码器（Windows N），原生控制端只接受 VP8
pub fn fake_native_fail() -> String {
    if !cfg!(feature = "dev-flags") {
        return String::new();
    }
    std::env::var("PPDESK_FAKE_NATIVE_FAIL")
        .ok()
        .filter(|v| matches!(v.as_str(), "init" | "decoder" | "decode" | "no-h264"))
        .unwrap_or_default()
}

/// PPDESK_FAKE_PANIC=capture|encode|input|file：在对应工作线程里故意 panic 一次，验证出错只影响本会话、程序不退出
pub fn fake_panic() -> ppdesk_host::FakePanic {
    if !cfg!(feature = "dev-flags") {
        return ppdesk_host::FakePanic::None;
    }
    ppdesk_host::FakePanic::parse(&std::env::var("PPDESK_FAKE_PANIC").unwrap_or_default())
}

/// PPDESK_FAKE_SCREEN_MODE=cursor：测试画面里画出光标（cur-caps inFrame:true）；默认不画，与真实抓屏一样经 cur 消息同步光标
pub fn fake_cursor_in_frame() -> bool {
    cfg!(feature = "dev-flags") && std::env::var("PPDESK_FAKE_SCREEN_MODE").map(|v| v == "cursor").unwrap_or(false)
}

/// PPDESK_FAKE_SCREEN_MODE=probe：测试画面左上角画延迟探针块（鼠标在左半边黑、右半边白，desktop/tests/latency-rs.mjs）
pub fn fake_probe() -> bool {
    cfg!(feature = "dev-flags") && std::env::var("PPDESK_FAKE_SCREEN_MODE").map(|v| v == "probe").unwrap_or(false)
}

/// PPDESK_DOWNLOAD_DIR：接收文件存到这里（测试用，不往用户的「下载」里写）
pub fn download_dir() -> Option<PathBuf> {
    if !cfg!(feature = "dev-flags") {
        return None;
    }
    std::env::var_os("PPDESK_DOWNLOAD_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// PPDESK_WEBVIEW_DEBUG_PORT=<端口>：Windows WebView2 打开远程调试端口（测试脚本经 CDP 操作页面，真机稳定性测试用）；
/// 返回要加到 WebView2 启动参数里的内容。正式安装包没有
#[cfg_attr(not(windows), allow(dead_code))]
pub fn webview_debug_port() -> Option<u16> {
    if !cfg!(feature = "dev-flags") {
        return None;
    }
    std::env::var("PPDESK_WEBVIEW_DEBUG_PORT").ok().and_then(|v| v.trim().parse::<u16>().ok()).filter(|p| *p >= 1024)
}

/// PPDESK_E2E_DIR：AppState 变化时写 state.json，供互通测试读取设备 ID 和验证码
pub fn e2e_dir() -> Option<PathBuf> {
    if !cfg!(feature = "dev-flags") {
        return None;
    }
    let d = std::env::var_os("PPDESK_E2E_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)?;
    let _ = std::fs::create_dir_all(&d);
    Some(d)
}

pub fn describe() -> String {
    let mut v = vec![];
    if auto_accept() {
        v.push("AUTO_ACCEPT");
    }
    if fake_screen() {
        v.push("FAKE_SCREEN");
    }
    if fake_input() {
        v.push("FAKE_INPUT");
    }
    if fake_safe_storage() {
        v.push("FAKE_SAFESTORAGE");
    }
    if fake_loss() > 0.0 {
        v.push("FAKE_LOSS");
    }
    if fake_net_loss() > 0.0 {
        v.push("FAKE_NET_LOSS");
    }
    if !fake_native_fail().is_empty() {
        v.push("FAKE_NATIVE_FAIL");
    }
    if fake_panic() != ppdesk_host::FakePanic::None {
        v.push("FAKE_PANIC");
    }
    if fake_cursor_in_frame() || fake_probe() {
        v.push("FAKE_SCREEN_MODE");
    }
    if download_dir().is_some() {
        v.push("DOWNLOAD_DIR");
    }
    if e2e_dir().is_some() {
        v.push("E2E_DIR");
    }
    if v.is_empty() {
        String::new()
    } else {
        format!("（测试开关：{}）", v.join(", "))
    }
}
