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
    flag("PPDESK_FAKE_SCREEN")
}

pub fn fake_input() -> bool {
    flag("PPDESK_FAKE_INPUT")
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
    if e2e_dir().is_some() {
        v.push("E2E_DIR");
    }
    if v.is_empty() {
        String::new()
    } else {
        format!("（测试开关：{}）", v.join(", "))
    }
}
