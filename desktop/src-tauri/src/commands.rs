//! window.ppdesk 桥接命令（对应 Electron 版 main.js 的 ipcMain 处理）。
//! 每个命令先按调用窗口的 label 校验角色：main 只能调 app_*，viewer-* 只能调 viewer_*/session_*/clip_*，
//! overlay 只能调 overlay_*；参数校验规则与 Electron 版相同。暂未实现的能力返回明确的「尚未实现」。

use crate::platform;
use crate::ui::{MAIN, OVERLAY};
use ppdesk_core::store::js_len;
use ppdesk_core::Core;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{AppHandle, State, WebviewWindow};

const MAX_CLIP: usize = 4 * 1024 * 1024;

type R<T = Value> = Result<T, String>;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Role {
    App,
    Viewer,
    Overlay,
}

fn role(w: &WebviewWindow) -> Option<Role> {
    let l = w.label();
    if l == MAIN {
        Some(Role::App)
    } else if l.starts_with("viewer-") {
        Some(Role::Viewer)
    } else if l == OVERLAY {
        Some(Role::Overlay)
    } else {
        None
    }
}

pub(crate) fn need(w: &WebviewWindow, r: Role) -> R<()> {
    if role(w) == Some(r) {
        Ok(())
    } else {
        Err("禁止访问".into())
    }
}

fn arg(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Null)
}

fn not_implemented(what: &str) -> String {
    format!("{what}尚未实现（Rust 版 M1）")
}

pub fn write_clipboard(text: &str) -> bool {
    if crate::e2e::clipboard_write(text) {
        return true;
    }
    for i in 0..3 {
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string())) {
            Ok(()) => return true,
            Err(e) => {
                if i == 2 {
                    log::warn!("[main] 写剪贴板失败 {e}");
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    false
}

pub fn read_clipboard() -> String {
    if let Some(t) = crate::e2e::clipboard_read() {
        return t;
    }
    for _ in 0..3 {
        match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(t) => return t,
            Err(arboard::Error::ContentNotAvailable) => return String::new(),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    String::new()
}

// ================================================================ 主窗口

#[tauri::command]
fn app_get_state(w: WebviewWindow, core: State<Core>) -> R {
    need(&w, Role::App)?;
    Ok(core.build_state())
}

#[tauri::command]
fn app_set_allow_remote(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    core.with(|a| a.set_allow_remote(&arg(v)))?;
    core.push_state();
    Ok(())
}

#[tauri::command]
fn app_set_verify_mode(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    core.with(|a| a.set_verify_mode(&arg(v)))?;
    core.push_state();
    Ok(())
}

#[tauri::command]
fn app_refresh_temp_code(w: WebviewWindow, core: State<Core>) -> R<()> {
    need(&w, Role::App)?;
    core.with(|a| a.refresh_temp_code());
    core.push_state();
    Ok(())
}

#[tauri::command]
fn app_set_fixed_password(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R {
    need(&w, Role::App)?;
    let r = core.with(|a| a.set_fixed_password(&arg(v)));
    core.push_state();
    Ok(r)
}

#[tauri::command]
fn app_set_settings(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    let online = core.signal().online();
    let out = core.with(|a| a.set_settings(&arg(v), online))?;
    if let Some(name) = out.rename {
        core.signal().send(&json!({"type": "rename", "name": name}));
    }
    if out.restart_signaling {
        core.signal().restart();
    }
    if let Some(on) = out.launch_at_login {
        log::info!("[main] 开机启动设置为 {on}：{}", not_implemented("开机启动"));
    }
    core.push_state();
    Ok(())
}

#[tauri::command]
fn app_connect(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R {
    need(&w, Role::App)?;
    Ok(core.with(|a| a.connect(&arg(v))))
}

#[tauri::command]
async fn app_get_devices(w: WebviewWindow, core: State<'_, Core>) -> R {
    need(&w, Role::App)?;
    Ok(core.get_devices().await)
}

#[tauri::command]
fn app_set_device_favorite(w: WebviewWindow, core: State<Core>, id: Option<Value>, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    core.with(|a| a.set_device_favorite(&arg(id), &arg(v)))
}

#[tauri::command]
fn app_set_device_remark(w: WebviewWindow, core: State<Core>, id: Option<Value>, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    core.with(|a| a.set_device_remark(&arg(id), &arg(v)))
}

#[tauri::command]
fn app_remove_device(w: WebviewWindow, core: State<Core>, id: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    core.with(|a| a.remove_device(&arg(id)))
}

#[tauri::command]
fn app_copy_text(w: WebviewWindow, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    let v = arg(v);
    let t = v.as_str().filter(|s| js_len(s) <= MAX_CLIP).ok_or("参数错误")?;
    write_clipboard(t);
    Ok(())
}

#[tauri::command]
fn app_open_external(w: WebviewWindow, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    let v = arg(v);
    let url = v.as_str().filter(|s| js_len(s) <= 2048).ok_or("参数错误")?;
    let lower = url.trim().to_ascii_lowercase();
    if !lower.starts_with("https://") || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(if lower.contains("://") { "只允许打开 https 链接" } else { "链接无效" }.into());
    }
    platform::open_url(url.trim());
    Ok(())
}

#[tauri::command]
fn app_check_permissions(w: WebviewWindow) -> R {
    need(&w, Role::App)?;
    Ok(platform::check_permissions(crate::devflags::fake_screen(), crate::devflags::fake_input()))
}

#[tauri::command]
fn app_open_permission_settings(w: WebviewWindow, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    let v = arg(v);
    let k = v.as_str().filter(|k| *k == "screen" || *k == "accessibility").ok_or("参数错误")?;
    platform::open_permission_settings(k);
    Ok(())
}

#[tauri::command]
fn app_quit(w: WebviewWindow, app: AppHandle) -> R<()> {
    need(&w, Role::App)?;
    crate::quit_app(&app);
    Ok(())
}

// ================================================================ 控制端窗口

#[tauri::command]
fn viewer_get_session(w: WebviewWindow, core: State<Core>) -> R {
    need(&w, Role::Viewer)?;
    core.with(|a| a.sm.viewer_get_session(w.label())).ok_or_else(|| "会话不存在".into())
}

#[tauri::command]
fn session_subscribe(w: WebviewWindow, core: State<Core>) -> R<()> {
    need(&w, Role::Viewer)?;
    core.with(|a| a.sm.viewer_subscribe(w.label()));
    Ok(())
}

#[tauri::command]
fn session_send_signal(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    core.with(|a| a.sm.viewer_send_signal(w.label(), &arg(v)));
    Ok(())
}

#[tauri::command]
fn viewer_submit_code(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let v = arg(v);
    let Some(code) = v.as_str().filter(|s| js_len(s) <= 64 && !s.trim_matches(ppdesk_core::auth::is_js_space).is_empty()) else {
        return Ok(());
    };
    core.with(|a| a.sm.viewer_submit_code(w.label(), code));
    Ok(())
}

fn reason_arg(v: Option<Value>) -> String {
    match v {
        Some(Value::String(s)) if js_len(&s) <= 64 => s,
        _ => "closed".into(),
    }
}

#[tauri::command]
fn viewer_close(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let r = reason_arg(v);
    core.with(|a| a.sm.viewer_close(w.label(), &r));
    Ok(())
}

#[tauri::command]
fn viewer_ended(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let r = reason_arg(v);
    core.with(|a| a.sm.viewer_ended(w.label(), &r));
    Ok(())
}

#[tauri::command]
fn viewer_set_capture_keys(w: WebviewWindow, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    // M3：进入远程画面时重建 mac 应用菜单、去掉 ⌘Q/⌘W/⌘H 等加速键，让按键进到页面
    log::debug!("[viewer] setCaptureKeys({}) {}", arg(v), not_implemented("快捷键转发"));
    Ok(())
}

#[tauri::command]
fn viewer_set_title(w: WebviewWindow, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    if let Some(t) = arg(v).as_str().filter(|s| js_len(s) <= 200) {
        let _ = w.set_title(t);
    }
    Ok(())
}

#[tauri::command]
fn viewer_set_full_screen(w: WebviewWindow, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    if let Some(b) = arg(v).as_bool() {
        let _ = w.set_fullscreen(b);
    }
    Ok(())
}

#[tauri::command]
fn viewer_is_full_screen(w: WebviewWindow) -> R<bool> {
    need(&w, Role::Viewer)?;
    Ok(w.is_fullscreen().unwrap_or(false))
}

#[tauri::command]
fn viewer_remember(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let v = arg(v);
    let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
    if !ppdesk_core::store::is_device_id(id) {
        return Ok(());
    }
    let s = |k: &str, n: usize| v.get(k).and_then(|x| x.as_str()).filter(|x| js_len(x) <= n).unwrap_or("").to_string();
    let dev = json!({"id": id, "name": s("name", 200), "platform": s("platform", 16)});
    core.with(|a| a.sm.viewer_remember(w.label(), &dev));
    Ok(())
}

#[tauri::command]
async fn clip_read(w: WebviewWindow) -> R<String> {
    need(&w, Role::Viewer)?;
    let t = tauri::async_runtime::spawn_blocking(read_clipboard).await.unwrap_or_default();
    Ok(if js_len(&t) > MAX_CLIP { String::new() } else { t })
}

#[tauri::command]
async fn clip_write(w: WebviewWindow, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let t = arg(v).as_str().filter(|s| js_len(s) <= MAX_CLIP).ok_or("参数错误")?.to_string();
    let _ = tauri::async_runtime::spawn_blocking(move || write_clipboard(&t)).await;
    Ok(())
}

// ================================================================ 悬浮条

#[tauri::command]
fn overlay_get_sessions(w: WebviewWindow, core: State<Core>) -> R {
    need(&w, Role::Overlay)?;
    Ok(Value::Array(core.with(|a| a.sm.get_overlay_sessions())))
}

#[tauri::command]
fn overlay_disconnect(w: WebviewWindow, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::Overlay)?;
    let v = arg(v);
    if let Some(t) = v.as_str().filter(|s| *s == "all" || js_len(s) <= 128) {
        core.with(|a| a.sm.overlay_disconnect(t));
    }
    Ok(())
}

// ================================================================ 页面日志

/// 每窗口每秒最多 50 条页面日志
#[derive(Default)]
pub struct PageLogLimiter(Mutex<HashMap<String, (u64, u32)>>);

#[tauri::command]
fn log_page(w: WebviewWindow, lim: State<PageLogLimiter>, level: Option<Value>, msg: Option<Value>) {
    let Some(r) = role(&w) else { return };
    let sec = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    {
        let mut m = lim.0.lock().unwrap_or_else(|p| p.into_inner());
        let e = m.entry(w.label().to_string()).or_insert((sec, 0));
        if e.0 != sec {
            *e = (sec, 0);
        }
        e.1 += 1;
        if e.1 > 50 {
            return;
        }
    }
    let tag = match r {
        Role::App => "app",
        Role::Viewer => "viewer",
        Role::Overlay => "overlay",
    };
    let level = arg(level).as_str().unwrap_or("log").chars().take(8).collect::<String>();
    let msg = arg(msg).as_str().unwrap_or("").chars().take(4000).collect::<String>();
    ppdesk_core::filelog::write_line("PAGE", &format!("[{tag}] {level} {msg}"));
}

pub fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        app_get_state,
        app_set_allow_remote,
        app_set_verify_mode,
        app_refresh_temp_code,
        app_set_fixed_password,
        app_set_settings,
        app_connect,
        app_get_devices,
        app_set_device_favorite,
        app_set_device_remark,
        app_remove_device,
        app_copy_text,
        app_open_external,
        app_check_permissions,
        app_open_permission_settings,
        app_quit,
        viewer_get_session,
        session_subscribe,
        session_send_signal,
        viewer_submit_code,
        viewer_close,
        viewer_ended,
        viewer_set_capture_keys,
        viewer_set_title,
        viewer_set_full_screen,
        viewer_is_full_screen,
        viewer_remember,
        clip_read,
        clip_write,
        overlay_get_sessions,
        overlay_disconnect,
        log_page,
        crate::e2e::e2e_result,
        crate::native::native_attach,
        crate::native::native_dc_send,
        crate::native::native_dc_send_bin,
        crate::native::native_dc_buffered,
        crate::native::native_stats,
        crate::native::native_layout,
        crate::native::native_close,
        crate::native::native_lat,
    ]
}
