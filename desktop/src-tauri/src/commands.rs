//! window.ppdesk 桥接命令（对应 Electron 版 main.js 的 ipcMain 处理）。
//! 每个命令先按调用窗口的 label 校验角色：main 只能调 app_*，viewer-* 只能调 viewer_*/session_*/clip_*，
//! overlay 只能调 overlay_*；参数校验规则与 Electron 版相同。暂未实现的能力返回明确的「尚未实现」。

use crate::platform;
use crate::ui::{MAIN, OVERLAY};
use ppdesk_core::i18n::{pick, tr};
use ppdesk_core::store::js_len;
use ppdesk_core::Core;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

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
        Err(pick("禁止访问", "Access denied").into())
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
        match crate::clip_media::guarded(|| arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string())))
            .unwrap_or_else(|| Err(crate::clip_media::abnormal()))
        {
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
    // 剪贴板里是文件列表时不当作文字（Finder 复制文件时，剪贴板上可能还带着文件名文字）：返回空，让图片 / 文件同步去处理
    if crate::clip_media::probe().1 == ppdesk_host::clip::ClipKind::Files {
        return String::new();
    }
    for _ in 0..3 {
        match crate::clip_media::guarded(|| arboard::Clipboard::new().and_then(|mut c| c.get_text()))
            .unwrap_or_else(|| Err(crate::clip_media::abnormal()))
        {
            Ok(t) => return t,
            Err(arboard::Error::ContentNotAvailable) => return String::new(),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    String::new()
}

// ================================================================ 主窗口

#[tauri::command]
async fn app_mac_ssh(w: WebviewWindow, core: State<'_, Core>, action: String) -> R {
    need(&w, Role::App)?;
    #[cfg(target_os = "macos")]
    {
        use ppdesk_core::session::HState;
        if action == "connections" {
            return tauri::async_runtime::spawn_blocking(crate::mac_ssh::connections)
                .await
                .map_err(|_| pick("读取连接方式失败", "Failed to read the connection methods").to_string())?
                .map(|v| json!(v));
        }
        if action == "settings" {
            platform::open_url("x-apple.systempreferences:com.apple.Sharing-Settings.extension");
            return Ok(Value::Null);
        }
        let core = core.inner().clone();
        tauri::async_runtime::spawn_blocking(move || {
            let controlled = core.with(|a| a.sm.host_count(&[HState::Active, HState::Confirming]) > 0);
            crate::mac_ssh::run(&action, controlled).map(|state| json!(state))
        })
        .await
        .map_err(|_| pick("无法查询远程登录状态", "Could not check the Remote Login status").to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (core, action);
        Err(pick("仅适用于 macOS", "Only available on macOS").into())
    }
}

#[tauri::command]
async fn app_windows_ssh(w: WebviewWindow, core: State<'_, Core>, action: String) -> R {
    need(&w, Role::App)?;
    #[cfg(windows)]
    {
        use crate::windows_ssh::native;
        use ppdesk_core::session::HState;
        if action == "connections" {
            return tauri::async_runtime::spawn_blocking(native::connections)
                .await
                .map_err(|_| pick("读取连接方式失败", "Failed to read the connection methods").to_string())?
                .map(|v| json!(v));
        }
        let core = core.inner().clone();
        tauri::async_runtime::spawn_blocking(move || {
            let state = if action == "status" {
                native::status()?
            } else {
                let controlled = core.with(|a| a.sm.host_count(&[HState::Active, HState::Confirming]) > 0);
                native::change(&action, controlled)?
            };
            Ok(json!(state))
        })
        .await
        .map_err(|_| pick("无法执行系统操作", "Could not perform the system action").to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = (core, action);
        Err(pick("仅适用于 Windows", "Only available on Windows").into())
    }
}

/// 「锁屏后也能远程控制」：status / install / uninstall，返回 missing / stopped / running / outdated
#[tauri::command]
async fn app_lock_control(w: WebviewWindow, core: State<'_, Core>, action: String) -> R {
    need(&w, Role::App)?;
    #[cfg(windows)]
    {
        use ppdesk_core::session::HState;
        let core = core.inner().clone();
        tauri::async_runtime::spawn_blocking(move || {
            if action != "status" {
                // 要装 SYSTEM 服务，只能由坐在电脑前的人决定
                if core.with(|a| a.sm.host_count(&[HState::Active, HState::Confirming]) > 0) {
                    return Err(pick("请结束远程控制后，在本机操作", "End the remote control first, then do this on this computer").into());
                }
                crate::lock_helper::change(&action)?;
            }
            Ok(json!(crate::lock_helper::status()))
        })
        .await
        .map_err(|_| pick("无法执行系统操作", "Could not perform the system action").to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = (core, action);
        Err(pick("仅适用于 Windows", "Only available on Windows").into())
    }
}

#[tauri::command]
fn app_ssh_devices(w: WebviewWindow, core: State<Core>) -> R<Vec<Value>> {
    need(&w, Role::App)?;
    let store = ppdesk_sshd::trust::TrustStore::open(&core.user_data().join("ssh/trust.json"))?;
    store.list().iter().map(|e| e.summary()).collect()
}

#[tauri::command]
async fn app_ssh_revoke(w: WebviewWindow, core: State<'_, Core>, fingerprint: String) -> R<bool> {
    need(&w, Role::App)?;
    let mut store = ppdesk_sshd::trust::TrustStore::open(&core.user_data().join("ssh/trust.json"))?;
    let removed = store.remove(&fingerprint)?;
    if removed {
        // 同步到系统授权文件（Windows 管理员账户会弹 UAC）
        let core = core.inner().clone();
        tauri::async_runtime::spawn_blocking(move || crate::ssh_pair::sync(&core, true))
            .await
            .map_err(|_| pick("同步授权失败", "Failed to sync authorization").to_string())??;
    }
    Ok(removed)
}

/// 本机用户答复 SSH 配对请求：deny / temp（24 小时）/ always
#[tauri::command]
async fn app_ssh_pair_reply(w: WebviewWindow, app: AppHandle, core: State<'_, Core>, conn_id: String, decision: String) -> R {
    need(&w, Role::App)?;
    let Some(p) = crate::ssh_pair::take_pending(&conn_id) else {
        return Err(pick("配对请求已失效", "The pairing request has expired").into());
    };
    let result = if decision == "temp" || decision == "always" {
        let core = core.inner().clone();
        let always = decision == "always";
        log::info!("[ssh] 允许配对 {conn_id}（设备 {}，{}）", p.peer_id, if always { "一直允许" } else { "24 小时" });
        tauri::async_runtime::spawn_blocking(move || crate::ssh_pair::authorize(&core, &p, always))
            .await
            .map_err(|_| pick("配对失败", "Pairing failed").to_string())?
    } else {
        log::info!("[ssh] 拒绝配对 {conn_id}");
        json!({"ok": false, "reason": "denied", "code": "ssh-denied"})
    };
    app.state::<crate::host::HostManager>().signal(&conn_id, json!({"kind": "ssh-pair-result", "result": result.clone()}));
    Ok(result)
}

/// 协助方：给正在控制的这台电脑准备 SSH 密钥（第一次生成，之后复用），返回公钥和私钥路径
#[tauri::command]
async fn viewer_ssh_key(w: WebviewWindow, core: State<'_, Core>, peer_id: String) -> R {
    need(&w, Role::Viewer)?;
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || crate::ssh_pair::supporter_key(&core, &peer_id))
        .await
        .map_err(|_| pick("生成密钥失败", "Failed to generate the key").to_string())?
}

#[tauri::command]
fn app_ssh_fingerprint(w: WebviewWindow, key: String) -> R<String> {
    need(&w, Role::App)?;
    ppdesk_sshd::trust::public_fingerprint(&key)
}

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
fn app_set_settings(w: WebviewWindow, app: AppHandle, core: State<Core>, v: Option<Value>) -> R<()> {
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
        crate::autostart::on_setting(on);
    }
    if out.language_changed {
        log::info!("[main] 界面语言切换为 {}", ppdesk_core::i18n::current().code());
        crate::ui::relocalize(&app);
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

/// 设备列表「更多」→「清除保存的密码」
#[tauri::command]
fn app_clear_device_password(w: WebviewWindow, core: State<Core>, id: Option<Value>) -> R<bool> {
    need(&w, Role::App)?;
    core.with(|a| a.clear_device_password(&arg(id)))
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
        return Err(if lower.contains("://") {
            pick("只允许打开 https 链接", "Only https links can be opened")
        } else {
            pick("链接无效", "Invalid link")
        }
        .into());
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
    let k = v.as_str().filter(|k| ["screen", "accessibility", "localNetwork"].contains(k)).ok_or("参数错误")?;
    platform::open_permission_settings(k);
    Ok(())
}

// ---------------------------------------------------------------- 新版本提醒（update.rs）

#[tauri::command]
fn app_get_update(w: WebviewWindow, mgr: State<crate::update::UpdateMgr>) -> R {
    need(&w, Role::App)?;
    Ok(mgr.shown_json())
}

/// 手动检查：结果同时经 app:update 推送（界面按推送显示）
#[tauri::command]
async fn app_check_update(w: WebviewWindow, app: AppHandle) -> R {
    need(&w, Role::App)?;
    Ok(crate::update::check(&app, true).await)
}

#[tauri::command]
fn app_skip_update(w: WebviewWindow, core: State<Core>, mgr: State<crate::update::UpdateMgr>, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    let v = arg(v);
    let ver = v
        .as_str()
        .filter(|s| s.len() <= 32 && ppdesk_core::update::parse_version(s).is_some())
        .ok_or(pick("版本号无效", "Invalid version number"))?;
    core.with(|a| {
        a.sm.store.data.update_skip_version = ver.to_string();
        a.sm.store.save();
    });
    mgr.skipped(ver);
    log::info!("[update] 跳过版本 {ver}");
    Ok(())
}

/// 打开下载 / 介绍页：地址取检查结果（已按白名单校验），不接受页面传来的链接
#[tauri::command]
fn app_open_update(w: WebviewWindow, mgr: State<crate::update::UpdateMgr>, v: Option<Value>) -> R<()> {
    need(&w, Role::App)?;
    let download = match arg(v).as_str() {
        Some("download") => true,
        Some("page") => false,
        _ => return Err("参数错误".into()),
    };
    let url = mgr.open_url(download);
    log::info!("[update] 打开{} {url}", if download { "下载" } else { "更新内容" });
    platform::open_url(&url);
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
    let mut v = core.with(|a| a.sm.viewer_get_session(w.label())).ok_or_else(|| pick("会话不存在", "Session not found").to_string())?;
    // 测试开关 PPDESK_RELAY_ONLY：WebView 播放时也只用中转候选（正式包恒为 false）
    if crate::devflags::relay_only() {
        v["iceTransportPolicy"] = serde_json::json!("relay");
    }
    Ok(v)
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
fn viewer_submit_code(w: WebviewWindow, core: State<Core>, v: Option<Value>, remember: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let v = arg(v);
    let Some(code) = v.as_str().filter(|s| js_len(s) <= 64 && !s.trim_matches(ppdesk_core::auth::is_js_space).is_empty()) else {
        return Ok(());
    };
    // remember：验证框里勾了「记住密码」（只有对方确认匹配的是固定密码时才保存，见 SessionManager::remember_password）
    let remember = arg(remember) == Value::Bool(true);
    core.with(|a| a.sm.viewer_submit_code(w.label(), code, remember));
    Ok(())
}

fn reason_arg(v: Option<Value>) -> String {
    match v {
        Some(Value::String(s)) if js_len(&s) <= 64 => s,
        _ => "closed".into(),
    }
}

#[tauri::command]
fn viewer_close(w: WebviewWindow, app: AppHandle, core: State<Core>, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let r = reason_arg(v);
    // 原因码写进日志：排查「对方已结束」到底是对方关的、网络断了还是本机关的
    log::info!("[viewer] 查看窗口关闭 {} 原因 {r}", w.label());
    let who = core.with(|a| {
        a.sm.controller_by_label(w.label()).map(|c| {
            let id = ppdesk_core::session::fmt_id(&c.peer_id);
            if c.peer_name.is_empty() {
                tr("设备 {id}", "Device {id}", &[("id", id.as_str())])
            } else {
                tr("设备 {id}（{name}）", "Device {id} ({name})", &[("id", id.as_str()), ("name", c.peer_name.as_str())])
            }
        })
    });
    core.with(|a| a.sm.viewer_close(w.label(), &r));
    // 断开后统一回到主界面并提示（跨机 / 本机回环、自己断开 / 对方结束都一样，SPEC-RS §18.17 #19）
    if let Some(text) = who.as_deref().and_then(|who| close_notice(&r, who)) {
        log::info!("[viewer] 查看窗口已关闭，回到主界面：{text}");
        crate::ui::show_main(&app);
        let _ = app.emit_to(MAIN, "app:toast", json!({"text": text, "type": "info"}));
    }
    Ok(())
}

/// 查看窗口关掉后主界面的提示；从「已断开」页点关闭（ended）不再重复提示
pub fn close_notice(reason: &str, who: &str) -> Option<String> {
    match reason {
        "ended" => None,
        "user-cancel" => Some(tr("已取消连接{who}", "Canceled connecting to {who}", &[("who", who)])),
        "user" | "closed" => Some(tr("已断开与{who}的远程控制", "Disconnected remote control with {who}", &[("who", who)])),
        "peer-closed" | "host-closed" | "host-disconnected" => {
            Some(tr("{who}已结束远程控制", "{who} ended remote control", &[("who", who)]))
        }
        _ => Some(tr("与{who}的远程控制已断开", "Remote control with {who} has disconnected", &[("who", who)])),
    }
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

// ================================================================ 剪贴板图片 / 文件（issue #3，控制端一侧）
// viewer.js 的流程：clip_probe 看序号和类型，变了就 clip_prepare 准备一批（图片编码成 PNG、检查大小，结果存在 CLIP_OUT，只留一批），
// 再 clip_read_range 分段取字节经 file 通道发出去；收到的字节 clip_put 存进暂存目录，攒齐后 clip_apply 放进剪贴板。

/// 控制端准备好、还没发完的几批（排队中的可能不止一批，只留最近 4 批，图片最多各 10 MB）
static CLIP_OUT: Mutex<Vec<ppdesk_host::clip::OutBatch>> = Mutex::new(Vec::new());
const CLIP_OUT_KEEP: usize = 4;
/// 收到的图片 / 文件暂存在用户数据目录下（与被控端的 clip-staging 分开，互不清理）
const CLIP_STAGING_VIEWER: &str = "clip-staging-viewer";
/// 单次 clip_put 的上限（JS 按这个切块发）
const CLIP_PUT_MAX: usize = 4 * 1024 * 1024;

fn clip_staging(core: &Core) -> std::path::PathBuf {
    core.user_data().join(CLIP_STAGING_VIEWER)
}

#[tauri::command]
async fn clip_probe(w: WebviewWindow) -> R {
    need(&w, Role::Viewer)?;
    let (seq, kind) =
        tauri::async_runtime::spawn_blocking(crate::clip_media::probe).await.unwrap_or((0, ppdesk_host::clip::ClipKind::None));
    Ok(json!({"seq": seq, "kind": kind.wire()}))
}

#[tauri::command]
async fn clip_prepare(w: WebviewWindow) -> R {
    need(&w, Role::Viewer)?;
    let planned = tauri::async_runtime::spawn_blocking(|| {
        let (_, kind) = crate::clip_media::probe();
        let m = crate::clip_media::read_media(kind)?;
        // 本机页面要的是本机语言的文字，只取 msg
        ppdesk_host::clip::plan_media(m).map_err(|n| n.msg)
    })
    .await
    .map_err(|e| e.to_string())?;
    let (batch, skipped) = planned?;
    let items: Vec<Value> = batch.items.iter().map(|i| json!({"name": i.name, "size": i.size})).collect();
    let out = json!({"bid": batch.bid, "kind": batch.kind.wire(), "items": items, "skipped": skipped});
    let mut g = CLIP_OUT.lock().unwrap_or_else(|p| p.into_inner());
    g.push(batch);
    let excess = g.len().saturating_sub(CLIP_OUT_KEEP);
    g.drain(..excess);
    Ok(out)
}

#[tauri::command]
async fn clip_read_range(w: WebviewWindow, bid: String, index: usize, offset: u64, len: usize) -> R<tauri::ipc::Response> {
    need(&w, Role::Viewer)?;
    let item = {
        let g = CLIP_OUT.lock().unwrap_or_else(|p| p.into_inner());
        let b = g
            .iter()
            .find(|b| b.bid == bid)
            .ok_or(pick("剪贴板内容已过期，请重新复制", "The clipboard content has expired. Copy again."))?;
        b.items.get(index).cloned().ok_or("参数错误")?
    };
    let len = len.min(1024 * 1024);
    let data = tauri::async_runtime::spawn_blocking(move || ppdesk_host::clip::read_range(&item, offset, len))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{}{e}", pick("读取文件失败：", "Failed to read the file: ")))?;
    Ok(tauri::ipc::Response::new(data))
}

/// 收到的一段文件字节（请求体；批次号、序号、偏移在请求头 ppdesk-clip-bid / -index / -offset）
#[tauri::command]
async fn clip_put(w: WebviewWindow, core: State<'_, Core>, request: tauri::ipc::Request<'_>) -> R<()> {
    need(&w, Role::Viewer)?;
    let hdr = |k: &str| request.headers().get(k).and_then(|v| v.to_str().ok()).map(|s| s.to_string());
    let bid = hdr("ppdesk-clip-bid").filter(|b| ppdesk_host::clip::valid_bid(b)).ok_or("参数错误")?;
    let index: usize = hdr("ppdesk-clip-index").and_then(|s| s.parse().ok()).ok_or("参数错误")?;
    let offset: u64 = hdr("ppdesk-clip-offset").and_then(|s| s.parse().ok()).ok_or("参数错误")?;
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else { return Err("需要二进制请求体".into()) };
    if data.len() > CLIP_PUT_MAX || index > ppdesk_host::clip::FILES_COUNT_MAX {
        return Err("参数错误".into());
    }
    let root = clip_staging(&core);
    let dir = root.join(&bid);
    if !dir.exists() {
        // 新的一批：删掉旧批次（只保留最新一批）
        ppdesk_host::clip::clean_stale(&root, &bid);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}{e}", pick("创建暂存目录失败：", "Failed to create the staging folder: ")))?;
    }
    use std::io::{Seek, SeekFrom, Write};
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .open(dir.join(format!("{index}.bin")))
        .map_err(|e| format!("{}{e}", pick("写入暂存文件失败：", "Failed to write the staging file: ")))?;
    f.seek(SeekFrom::Start(offset))
        .and_then(|_| f.write_all(data))
        .map_err(|e| format!("{}{e}", pick("写入暂存文件失败：", "Failed to write the staging file: ")))?;
    Ok(())
}

/// 一批收完：按序号把暂存文件改成原名，图片解码后放进剪贴板，文件列表放进剪贴板。返回写入后的剪贴板序号
#[tauri::command]
async fn clip_apply(w: WebviewWindow, core: State<'_, Core>, bid: String, kind: String, names: Vec<String>) -> R<u64> {
    need(&w, Role::Viewer)?;
    if !ppdesk_host::clip::valid_bid(&bid) || names.is_empty() || names.len() > ppdesk_host::clip::FILES_COUNT_MAX {
        return Err("参数错误".into());
    }
    let kind = ppdesk_host::clip::ClipKind::from_wire(&kind).ok_or("参数错误")?;
    let dir = clip_staging(&core).join(&bid);
    tauri::async_runtime::spawn_blocking(move || -> Result<u64, String> {
        let mut paths = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let src = dir.join(format!("{i}.bin"));
            if !src.is_file() {
                return Err(pick("文件不完整", "The file is incomplete").into());
            }
            let safe = ppdesk_host::files::sanitize_file_name(name);
            let (f, dst) = ppdesk_host::files::create_unique(&dir, &safe)
                .map_err(|e| format!("{}{e}", pick("创建文件失败：", "Failed to create the file: ")))?;
            drop(f);
            std::fs::rename(&src, &dst).map_err(|e| format!("{}{e}", pick("保存文件失败：", "Failed to save the file: ")))?;
            paths.push(dst);
        }
        let m = ppdesk_host::clip::inbox_media(kind, &paths)?;
        crate::clip_media::write_media(m)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// mac 同一局域网却走了中转：弹系统提示框，「打开系统设置」直接到「隐私与安全性 › 本地网络」。每次运行只弹一次（不反复打扰）
#[tauri::command]
fn viewer_local_network_prompt(w: WebviewWindow, app: AppHandle, v: Option<Value>) -> R<()> {
    need(&w, Role::Viewer)?;
    let v = arg(v);
    let text = |k: &str| v[k].as_str().filter(|s| js_len(s) <= 1000).map(String::from);
    let (Some(title), Some(message)) = (text("title"), text("message")) else { return Err("参数错误".into()) };
    if !cfg!(target_os = "macos") || LOCAL_NET_PROMPTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Ok(());
    }
    log::info!("[viewer] 同一局域网却走了中转：提示检查本地网络权限");
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    app.dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .parent(&w)
        .buttons(MessageDialogButtons::OkCancelCustom(pick("打开系统设置", "Open System Settings").into(), pick("稍后", "Later").into()))
        .show(|open| {
            if open {
                log::info!("[viewer] 打开系统设置 › 本地网络");
                platform::open_permission_settings("localNetwork");
            }
        });
    Ok(())
}

static LOCAL_NET_PROMPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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

/// 条上的「隐藏」（只有本机用户能隐藏，见 overlay.rs）
#[tauri::command]
fn overlay_hide(w: WebviewWindow, app: AppHandle) -> R<()> {
    need(&w, Role::Overlay)?;
    app.state::<crate::overlay::OverlayMgr>().hide(&app);
    Ok(())
}

/// 点小标签：展开成完整条
#[tauri::command]
fn overlay_expand(w: WebviewWindow, app: AppHandle) -> R<()> {
    need(&w, Role::Overlay)?;
    app.state::<crate::overlay::OverlayMgr>().expand(&app);
    Ok(())
}

/// 右键提示条：弹「隐藏 / 断开」菜单（v = 当前展开的会话 connId，可为空）
#[tauri::command]
fn overlay_context_menu(w: WebviewWindow, app: AppHandle, v: Option<Value>) -> R<()> {
    need(&w, Role::Overlay)?;
    let v = arg(v);
    let conn = v.as_str().filter(|s| !s.is_empty() && js_len(s) <= 128);
    app.state::<crate::overlay::OverlayMgr>().context_menu(&app, conn);
    Ok(())
}

/// 页面量出的完整条宽度（CSS 像素）
#[tauri::command]
fn overlay_width(w: WebviewWindow, app: AppHandle, v: Option<Value>) -> R<()> {
    need(&w, Role::Overlay)?;
    if let Some(x) = arg(v).as_f64() {
        app.state::<crate::overlay::OverlayMgr>().set_width(&app, x);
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
        app_mac_ssh,
        app_windows_ssh,
        app_lock_control,
        app_ssh_devices,
        app_ssh_revoke,
        app_ssh_pair_reply,
        viewer_ssh_key,
        app_ssh_fingerprint,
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
        app_clear_device_password,
        app_copy_text,
        app_open_external,
        app_check_permissions,
        app_open_permission_settings,
        app_quit,
        app_get_update,
        app_check_update,
        app_skip_update,
        app_open_update,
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
        clip_probe,
        clip_prepare,
        clip_read_range,
        clip_put,
        clip_apply,
        viewer_local_network_prompt,
        overlay_get_sessions,
        overlay_disconnect,
        overlay_hide,
        overlay_context_menu,
        overlay_expand,
        overlay_width,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_notice_texts() {
        let w = "设备 123 456 789（DESKTOP-77REJM0）";
        assert_eq!(close_notice("user", w).unwrap(), "已断开与设备 123 456 789（DESKTOP-77REJM0）的远程控制");
        assert_eq!(close_notice("host-disconnected", w).unwrap(), "设备 123 456 789（DESKTOP-77REJM0）已结束远程控制");
        assert!(close_notice("user-cancel", w).unwrap().starts_with("已取消连接"));
        assert_eq!(close_notice("ended", w), None, "从已断开页关闭不重复提示");
        assert!(close_notice("network-lost", w).unwrap().contains("已断开"));
    }
}
