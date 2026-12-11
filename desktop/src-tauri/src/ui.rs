//! 窗口、托盘、菜单、对话框：把 SessionManager 的副作用落到 Tauri 上（对应 Electron 版 main.js / session-manager.js 的窗口部分）。

use ppdesk_core::session::{fmt_id, Effect};
use ppdesk_core::Core;
use serde_json::{json, Value};
use std::sync::Mutex;
#[cfg(target_os = "macos")]
use tauri::menu::Submenu;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::webview::{PageLoadEvent, PageLoadPayload};
use tauri::{AppHandle, Emitter, Manager, Webview, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

pub const MAIN: &str = "main";
pub use crate::overlay::OVERLAY;

/// 页面脚本执行前注入：窗口类型与平台（bridge 据此组装 window.ppdesk）
pub(crate) fn boot_script(kind: &str) -> String {
    let boot = json!({"kind": kind, "platform": ppdesk_core::platform_name(), "appName": crate::brand::DISPLAY_NAME});
    format!("Object.defineProperty(window,'__PPDESK_BOOT__',{{value:Object.freeze({boot}),writable:false,configurable:false}});")
}

/// 本应用自己的页面：mac/Linux `tauri://localhost/...`，Windows `http(s)://tauri.localhost/...`
pub fn is_app_url(url: &tauri::Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        _ => false,
    }
}

/// 所有窗口共用：WebView 数据目录放 <userData>/webview/（不和 Electron 的 Chromium 数据混在一起，Windows WebView2 用）；
/// 与 Electron 版 setupSecurity 相同，只允许在本应用页面之间导航（含「重新连接」的自我刷新），禁止 window.open 开新窗口，
/// 防止页面被带到外部网址后继续拿着 window.__TAURI__ 调本地命令。外部链接一律走 app_open_external（系统浏览器）。
pub(crate) fn with_data_dir<'a>(
    b: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
    app: &AppHandle,
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    let dir = app.state::<Core>().user_data().join("webview");
    // 测试：WebView2 远程调试端口（dev-flags 构建 + PPDESK_WEBVIEW_DEBUG_PORT）；Tauri 默认参数要保留，同一数据目录的窗口参数必须一致
    #[cfg(windows)]
    let b = match crate::devflags::webview_debug_port() {
        Some(port) => b.additional_browser_args(&format!(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --remote-debugging-port={port}"
        )),
        None => b,
    };
    b.data_directory(dir)
        .on_navigation(|url| {
            let ok = is_app_url(url);
            if !ok {
                log::warn!("[main] 已阻止页面导航到 {}://{}", url.scheme(), url.host_str().unwrap_or(""));
            }
            ok
        })
        .on_new_window(|url, _| {
            log::warn!("[main] 已阻止打开新窗口 {}://{}", url.scheme(), url.host_str().unwrap_or(""));
            tauri::webview::NewWindowResponse::Deny
        })
}

pub fn create_main_window(app: &AppHandle, show: bool) -> tauri::Result<WebviewWindow> {
    let b = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("app/index.html".into()))
        .title(crate::brand::DISPLAY_NAME)
        .inner_size(1000.0, 720.0)
        .min_inner_size(860.0, 600.0)
        .visible(show)
        .initialization_script(boot_script("app"));
    #[cfg(target_os = "macos")]
    let b = b.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
    with_data_dir(b, app).build()
}

pub fn show_main(app: &AppHandle) {
    match app.get_webview_window(MAIN) {
        Some(w) => {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
        None => {
            if let Err(e) = create_main_window(app, true) {
                log::error!("[main] 创建主窗口失败 {e}");
            }
        }
    }
}

// ---------------------------------------------------------------- 菜单与托盘

pub fn setup_menu(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let sep = || PredefinedMenuItem::separator(app);
        let app_menu = Submenu::with_items(
            app,
            crate::brand::DISPLAY_NAME,
            true,
            &[
                &PredefinedMenuItem::about(app, Some(&format!("关于{}", crate::brand::DISPLAY_NAME)), None)?,
                &MenuItem::with_id(app, "check-update", "检查更新…", true, None::<&str>)?,
                &MenuItem::with_id(app, "feedback", "反馈问题…", true, None::<&str>)?,
                &sep()?,
                &PredefinedMenuItem::hide(app, Some(&format!("隐藏{}", crate::brand::DISPLAY_NAME)))?,
                &PredefinedMenuItem::hide_others(app, Some("隐藏其他"))?,
                &PredefinedMenuItem::show_all(app, Some("全部显示"))?,
                &sep()?,
                &MenuItem::with_id(app, "quit", format!("退出{}", crate::brand::DISPLAY_NAME), true, Some("Cmd+Q"))?,
            ],
        )?;
        // 「编辑」菜单不能少：WKWebView 里 ⌘C / ⌘V 依赖它（验证码框粘贴）
        let edit = Submenu::with_items(
            app,
            "编辑",
            true,
            &[
                &PredefinedMenuItem::undo(app, Some("撤销"))?,
                &PredefinedMenuItem::redo(app, Some("重做"))?,
                &sep()?,
                &PredefinedMenuItem::cut(app, Some("剪切"))?,
                &PredefinedMenuItem::copy(app, Some("复制"))?,
                &PredefinedMenuItem::paste(app, Some("粘贴"))?,
                &PredefinedMenuItem::select_all(app, Some("全选"))?,
            ],
        )?;
        let win = Submenu::with_items(
            app,
            "窗口",
            true,
            &[
                &PredefinedMenuItem::minimize(app, Some("最小化"))?,
                &PredefinedMenuItem::close_window(app, Some("关闭窗口"))?,
                &sep()?,
                &MenuItem::with_id(app, "show-main", "显示主窗口", true, None::<&str>)?,
            ],
        )?;
        let menu = Menu::with_items(app, &[&app_menu, &edit, &win])?;
        app.set_menu(menu)?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app.remove_menu();
    }
    app.on_menu_event(|app, ev| match ev.id().as_ref() {
        "quit" | "tray-quit" => crate::quit_app(app),
        "show-main" | "tray-show" => show_main(app),
        "check-update" => crate::update::check_from_menu(app),
        // 菜单栏「反馈问题…」：打开主窗口并让页面弹出反馈弹窗（页面常驻，关闭只是隐藏）
        "feedback" => {
            show_main(app);
            let _ = app.emit_to(MAIN, "app:feedback", json!({}));
        }
        "tray-overlay" => app.state::<crate::overlay::OverlayMgr>().show(app),
        // 提示条右键菜单（overlay.rs context_menu）
        id if id.starts_with(crate::overlay_logic::MENU_PREFIX) => match crate::overlay_logic::MenuAction::parse(id) {
            Some(crate::overlay_logic::MenuAction::Hide) => app.state::<crate::overlay::OverlayMgr>().hide(app),
            Some(crate::overlay_logic::MenuAction::Disconnect(t)) => {
                log::info!("[overlay] 右键菜单：断开 {t}");
                app.state::<Core>().with(|a| a.sm.overlay_disconnect(&t));
            }
            None => {}
        },
        "tray-id" => {
            let id = app.state::<Core>().with(|a| a.sm.store.data.device_id.clone());
            if let Some(id) = id {
                crate::commands::write_clipboard(&fmt_id(&id));
            }
        }
        "tray-allow" => {
            let core = app.state::<Core>().inner().clone();
            let cur = core.with(|a| a.sm.store.data.allow_remote);
            let _ = core.with(|a| a.set_allow_remote(&json!(!cur)));
            core.push_state();
        }
        _ => {}
    });
    Ok(())
}

pub struct TrayItems {
    tray: TrayIcon,
    id: MenuItem<tauri::Wry>,
    allow: CheckMenuItem<tauri::Wry>,
    /// 「显示提示条」：被控期间提示条被隐藏时可用
    overlay: MenuItem<tauri::Wry>,
}

pub fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "tray-show", "显示主窗口", true, None::<&str>)?;
    let id = MenuItem::with_id(app, "tray-id", "本机 ID：未连接", true, None::<&str>)?;
    let allow = CheckMenuItem::with_id(app, "tray-allow", "允许远程协助", true, false, None::<&str>)?;
    let overlay = MenuItem::with_id(app, "tray-overlay", "显示提示条（远控中）", false, None::<&str>)?;
    let quit = MenuItem::with_id(app, "tray-quit", format!("退出{}", crate::brand::DISPLAY_NAME), true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&show, &overlay, &PredefinedMenuItem::separator(app)?, &id, &allow, &PredefinedMenuItem::separator(app)?, &quit],
    )?;
    let mut b = TrayIconBuilder::with_id("main").menu(&menu).tooltip(crate::brand::DISPLAY_NAME).show_menu_on_left_click(false);
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    let tray = b
        .on_tray_icon_event(|t, ev| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                show_main(t.app_handle());
            }
        })
        .build(app)?;
    app.manage(Mutex::new(TrayItems { tray, id, allow, overlay }));
    Ok(())
}

/// 提示条被本机用户隐藏（仍在被控）时：托盘提示「远控中」并可「显示提示条」；结束或重新显示后恢复
pub fn set_tray_overlay_hidden(app: &AppHandle, hidden: bool) {
    let Some(t) = app.try_state::<Mutex<TrayItems>>() else { return };
    let t = t.lock().unwrap_or_else(|p| p.into_inner());
    let _ = t.overlay.set_enabled(hidden);
    let tip = if hidden {
        format!("{}：远控中（有人正在控制本机）", crate::brand::DISPLAY_NAME)
    } else {
        crate::brand::DISPLAY_NAME.to_string()
    };
    let _ = t.tray.set_tooltip(Some(tip));
    #[cfg(target_os = "macos")]
    let _ = t.tray.set_title(if hidden { Some("远控中") } else { None });
}

fn update_tray(app: &AppHandle, st: &Value) {
    let Some(t) = app.try_state::<Mutex<TrayItems>>() else { return };
    let t = t.lock().unwrap_or_else(|p| p.into_inner());
    let id = st["deviceId"].as_str().map(fmt_id).unwrap_or_else(|| "未连接".into());
    let _ = t.id.set_text(format!("本机 ID：{id}（点击复制）"));
    let _ = t.allow.set_checked(st["allowRemote"].as_bool().unwrap_or(false));
}

// ---------------------------------------------------------------- 副作用落地

pub struct TauriUi {
    app: AppHandle,
}

impl TauriUi {
    pub fn new(app: AppHandle) -> TauriUi {
        TauriUi { app }
    }

    fn open_viewer(&self, label: &str, title: &str) {
        let b = WebviewWindowBuilder::new(&self.app, label, WebviewUrl::App("viewer/viewer.html".into()))
            .title(title)
            .inner_size(1280.0, 800.0)
            .min_inner_size(480.0, 320.0)
            .background_color(tauri::window::Color(0, 0, 0, 255))
            .initialization_script(boot_script("viewer"))
            // 让 HTML5 drop 拿到 File 对象（文件传输）
            .disable_drag_drop_handler();
        if let Err(e) = with_data_dir(b, &self.app).build() {
            log::error!("[session] 创建控制端窗口失败 {e}");
        }
    }
}

impl ppdesk_core::Ui for TauriUi {
    fn push_state(&self, _core: &Core, state: Value) {
        update_tray(&self.app, &state);
        if self.app.get_webview_window(MAIN).is_some() {
            let _ = self.app.emit_to(MAIN, "app:state", state);
        }
    }

    fn apply(&self, core: &Core, effect: Effect) {
        match effect {
            Effect::ViewerSignal { label, data } => {
                let _ = self.app.emit_to(label.as_str(), "session:signal", data);
            }
            Effect::OpenViewer { label, title, .. } => self.open_viewer(&label, &title),
            Effect::FocusViewer { label } => {
                if let Some(w) = self.app.get_webview_window(&label) {
                    let _ = w.unminimize();
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            Effect::ReloadViewer { label } => {
                if let Some(w) = self.app.get_webview_window(&label) {
                    // 与页面里「重新连接」按钮相同：location.reload()
                    if let Err(e) = w.eval("window.location.reload()") {
                        log::warn!("[session] 重新加载控制端窗口失败 {e}");
                    }
                }
            }
            Effect::CloseViewerWindow { label } => {
                if let Some(w) = self.app.get_webview_window(&label) {
                    let _ = w.close();
                }
            }
            Effect::AskViewerClose { label, message, detail } => {
                let core = core.clone();
                let mut d = self
                    .app
                    .dialog()
                    .message(if detail.is_empty() { message } else { format!("{message}\n\n{detail}") })
                    .title("断开远程控制")
                    .kind(MessageDialogKind::Info)
                    .buttons(MessageDialogButtons::OkCancelCustom("断开".into(), "取消".into()));
                if let Some(w) = self.app.get_webview_window(&label) {
                    d = d.parent(&w);
                }
                d.show(move |disconnect| core.with(|a| a.sm.viewer_close_prompt_result(&label, disconnect)));
            }
            Effect::AskConfirm { conn_id, seq, title, message, detail } => {
                // M1：系统对话框，30 秒超时由 SessionManager 计时器按拒绝处理（对话框留着，之后的点击被忽略）。
                // M3 换成自带倒计时、超时自动关闭的 confirm-<connId> 小窗口。
                let core = core.clone();
                #[cfg(target_os = "macos")]
                let _ = self.app.show();
                self.app
                    .dialog()
                    .message(format!("{message}\n\n{detail}"))
                    .title(title)
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom("允许".into(), "拒绝".into()))
                    .show(move |allowed| core.with(|a| a.sm.confirm_result(&conn_id, seq, allowed)));
            }
            Effect::CancelConfirm { conn_id } => log::info!("[session] 确认已取消 {conn_id}"),
            Effect::HostStart { conn_id, peer_id, peer_platform, ice_servers, quality } => {
                // 认证通过：启动原生被控端会话（抓屏 → 编码 → webrtc-rs，发 offer）
                self.app.state::<crate::host::HostManager>().start(core, conn_id, peer_id, peer_platform, ice_servers, quality);
            }
            Effect::HostSignal { conn_id, data } => self.app.state::<crate::host::HostManager>().signal(&conn_id, data),
            Effect::HostStop { conn_id } => {
                log::info!("[host] 停止会话 {conn_id}");
                self.app.state::<crate::host::HostManager>().stop(&conn_id);
            }
            Effect::Overlay(list) => self.app.state::<crate::overlay::OverlayMgr>().sessions(&self.app, list),
            Effect::NativeOffer { label, conn_id, sdp, ice_servers } => {
                self.app.state::<crate::native::NativeManager>().start(&self.app, core, label, conn_id, sdp, ice_servers);
            }
            Effect::NativeSignal { label, data } => self.app.state::<crate::native::NativeManager>().signal(&label, data),
            Effect::NativeStop { label, conn_id } => self.app.state::<crate::native::NativeManager>().stop(&label, Some(&conn_id)),
            Effect::Schedule(..) | Effect::Changed | Effect::Devices => {}
        }
    }
}

// ---------------------------------------------------------------- 窗口事件

pub fn on_page_load(webview: &Webview, payload: &PageLoadPayload<'_>) {
    let label = webview.label().to_string();
    let app = webview.app_handle();
    let core = app.state::<Core>().inner().clone();
    if label.starts_with("viewer-") {
        match payload.event() {
            PageLoadEvent::Started => core.with(|a| a.sm.viewer_page_load_started(&label)),
            PageLoadEvent::Finished => core.with(|a| a.sm.viewer_page_loaded(&label)),
        }
    } else if label == OVERLAY && payload.event() == PageLoadEvent::Finished {
        let list = core.with(|a| a.sm.get_overlay_sessions());
        let _ = app.emit_to(OVERLAY, "overlay:sessions", list);
        app.state::<crate::overlay::OverlayMgr>().ready(app);
    }
}

pub fn on_window_event(window: &Window, ev: &WindowEvent) {
    let label = window.label().to_string();
    let app = window.app_handle();
    match ev {
        WindowEvent::CloseRequested { api, .. } => {
            if label == MAIN {
                // 关闭主窗口只是隐藏到托盘（M5 改为销毁 WebView 以降低待机内存）
                api.prevent_close();
                let _ = window.hide();
            } else if label.starts_with("viewer-") {
                let core = app.state::<Core>().inner().clone();
                if core.with(|a| a.sm.viewer_close_requested(&label)) {
                    api.prevent_close();
                }
            } else if label == OVERLAY {
                // 被控期间提示条不能被 Alt+F4 / Cmd+W 关掉（会话结束时程序自己 destroy，不经过这里）
                api.prevent_close();
            }
        }
        WindowEvent::Moved(_) if label == OVERLAY => app.state::<crate::overlay::OverlayMgr>().moved(app),
        WindowEvent::Destroyed if label.starts_with("viewer-") => {
            let core = app.state::<Core>().inner().clone();
            core.with(|a| a.sm.viewer_window_closed(&label));
            window.app_handle().state::<crate::native::NativeManager>().window_closed(&label);
        }
        WindowEvent::Focused(f) if label.starts_with("viewer-") => {
            let _ = app.emit_to(label.as_str(), "viewer:focus", *f);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::is_app_url;

    #[test]
    fn app_url_rules() {
        let ok = |u: &str| is_app_url(&tauri::Url::parse(u).unwrap());
        assert!(ok("tauri://localhost/viewer/viewer.html"));
        assert!(ok("http://tauri.localhost/app/index.html"));
        assert!(ok("https://tauri.localhost/app/index.html"));
        assert!(!ok("https://desk.prompt2app.dev/"));
        assert!(!ok("http://localhost:8877/"));
        assert!(!ok("https://tauri.localhost.evil.com/"));
        assert!(!ok("file:///etc/passwd"));
        assert!(!ok("about:blank"));
        assert!(!ok("javascript:alert(1)"));
    }
}
