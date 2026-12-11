//! 原生控制端的应用壳一侧（SPEC-RS §18）：把 SessionManager 的 NativeOffer / NativeSignal / NativeStop 接到 ppdesk-viewer，
//! 并提供页面里 NativePeer 垫片用的命令（native_*）。
//!
//! 模式选择：mac / Windows 且未设 `PPDESK_VIEWER=webview`（正式版也认这个变量，便于用户自行回退）时尝试原生；
//! 建立前任一步失败（能力检测、插入画面视图、建解码器、协商）都在发 answer 之前，offer 改交页面走 WebView 播放，用户无感。

use crate::commands::{need, Role};
use ppdesk_core::Core;
use ppdesk_viewer::present::Layout;
use ppdesk_viewer::session::{ViewerConfig, ViewerEnv, ViewerSession};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

type R<T = Value> = Result<T, String>;

/// 是否尝试原生控制端
pub fn enabled() -> bool {
    if std::env::var("PPDESK_VIEWER").map(|v| v.eq_ignore_ascii_case("webview")).unwrap_or(false) {
        log::info!("[native] PPDESK_VIEWER=webview：控制端用 WebView 播放");
        return false;
    }
    match ppdesk_viewer::native_capable() {
        Ok(()) => true,
        Err(e) => {
            log::info!("[native] 原生控制端不可用（{e}），用 WebView 播放");
            false
        }
    }
}

struct Entry {
    conn_id: String,
    session: Arc<ViewerSession>,
}

#[cfg(target_os = "macos")]
type Surface = ppdesk_viewer::mac::render::VideoSurface;
#[cfg(windows)]
type Surface = ppdesk_viewer::win::render::VideoSurface;

#[derive(Default)]
pub struct NativeManager {
    sessions: Mutex<HashMap<String, Entry>>,
    /// 每个 viewer 窗口的画面层（窗口存在期间复用，重新连接不重建）
    #[cfg(any(target_os = "macos", windows))]
    surfaces: Mutex<HashMap<String, Arc<Surface>>>,
    /// 页面上次报告的缩放比例（变化时更新画面层的 contentsScale）
    dpr: Mutex<HashMap<String, f32>>,
}

struct Env {
    app: AppHandle,
    core: Core,
    label: String,
    conn_id: String,
}

impl ViewerEnv for Env {
    fn send_signal(&self, data: Value) {
        self.core.with(|a| a.sm.native_send_signal(&self.label, &self.conn_id, &data));
    }

    fn emit(&self, event: &str, payload: Value) {
        let _ = self.app.emit_to(self.label.as_str(), event, payload);
    }

    fn fatal(&self, detail: &str) {
        let (core, label, conn_id, detail) = (self.core.clone(), self.label.clone(), self.conn_id.clone(), detail.to_string());
        // 不在会话自己的任务里同步结束会话（NativeStop 会回头关闭它）
        tauri::async_runtime::spawn(async move { core.with(|a| a.sm.native_failed(&label, &conn_id, &detail)) });
    }
}

impl NativeManager {
    fn get(&self, label: &str) -> Option<Arc<ViewerSession>> {
        self.sessions.lock().unwrap_or_else(|p| p.into_inner()).get(label).map(|e| e.session.clone())
    }

    /// NativeOffer：在后台建原生会话，结果交回 SessionManager
    pub fn start(&self, app: &AppHandle, core: &Core, label: String, conn_id: String, sdp: String, ice_servers: Value) {
        let (app, core) = (app.clone(), core.clone());
        tauri::async_runtime::spawn(async move {
            let t0 = std::time::Instant::now();
            let r = start_session(&app, &core, &label, &conn_id, sdp, ice_servers).await;
            let mgr = app.state::<NativeManager>();
            match r {
                Ok(s) => {
                    log::info!("[native] 原生控制端已建立 {conn_id}（{}，{}ms）", s.codec().name(), t0.elapsed().as_millis());
                    // 建立期间窗口可能已经「重新连接」（新连接也许已建好、在用）：不是当前连接就不放进表里，直接关掉
                    if !core.with(|a| a.sm.native_pending(&label, &conn_id)) {
                        log::info!("[native] 原生会话建好时连接已更换，关闭 {conn_id}");
                        drop(s);
                        return;
                    }
                    let old = mgr
                        .sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(label.clone(), Entry { conn_id: conn_id.clone(), session: Arc::new(s) });
                    drop(old);
                    core.with(|a| a.sm.native_result(&label, &conn_id, true, ""));
                }
                Err(e) => {
                    log::warn!("[native] 原生控制端建立失败，改用 WebView 播放 {conn_id}：{e}");
                    core.with(|a| a.sm.native_result(&label, &conn_id, false, &e));
                }
            }
        });
    }

    pub fn signal(&self, label: &str, data: Value) {
        if let Some(s) = self.get(label) {
            s.signal(data);
        }
    }

    /// 停掉窗口的原生会话；给了 conn_id 时只停这个连接的（同一窗口的新连接不受影响）
    pub fn stop(&self, label: &str, conn_id: Option<&str>) {
        let e = {
            let mut m = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            if conn_id.is_some_and(|c| m.get(label).is_some_and(|e| e.conn_id != c)) {
                None
            } else {
                m.remove(label)
            }
        };
        if let Some(e) = e {
            log::info!("[native] 停止原生控制端 {}", e.conn_id);
            // 最后一个引用释放时会话自行关闭（关 PC、停管线线程）
            drop(e);
        }
    }

    /// 窗口销毁：停会话、丢掉画面层
    pub fn window_closed(&self, label: &str) {
        self.stop(label, None);
        #[cfg(any(target_os = "macos", windows))]
        self.surfaces.lock().unwrap_or_else(|p| p.into_inner()).remove(label);
        self.dpr.lock().unwrap_or_else(|p| p.into_inner()).remove(label);
    }
}

async fn start_session(app: &AppHandle, core: &Core, label: &str, conn_id: &str, sdp: String, ice_servers: Value) -> R<ViewerSession> {
    ppdesk_viewer::native_capable()?;
    let presenter = presenter_for(app, label).await?;
    let env = Arc::new(Env { app: app.clone(), core: core.clone(), label: label.to_string(), conn_id: conn_id.to_string() });
    let cfg = ViewerConfig { conn_id: conn_id.to_string(), ice_servers, offer_sdp: sdp, relay_only: crate::devflags::relay_only() };
    ViewerSession::start(cfg, env, presenter).await
}

#[cfg(target_os = "macos")]
async fn presenter_for(app: &AppHandle, label: &str) -> R<Box<dyn ppdesk_viewer::present::Presenter>> {
    use ppdesk_viewer::mac::render::{MetalPresenter, VideoSurface};
    let mgr = app.state::<NativeManager>();
    let existing = mgr.surfaces.lock().unwrap_or_else(|p| p.into_inner()).get(label).cloned();
    let surface = match existing {
        Some(s) => s,
        None => {
            let w = app.get_webview_window(label).ok_or("控制端窗口不存在")?;
            let (tx, rx) = tokio::sync::oneshot::channel::<R<VideoSurface>>();
            // 插入画面视图必须在主线程（with_webview 的回调就在主线程执行）
            w.with_webview(move |pw| {
                // SAFETY: pw.inner() 是本窗口有效的 WKWebView
                let r = unsafe { VideoSurface::attach_below(pw.inner()) };
                let _ = tx.send(r);
            })
            .map_err(|e| format!("访问 WebView 失败：{e}"))?;
            let s = Arc::new(
                tokio::time::timeout(std::time::Duration::from_secs(5), rx)
                    .await
                    .map_err(|_| "插入画面视图超时")?
                    .map_err(|_| "插入画面视图失败")??,
            );
            mgr.surfaces.lock().unwrap_or_else(|p| p.into_inner()).insert(label.to_string(), s.clone());
            s
        }
    };
    Ok(Box::new(MetalPresenter::new(surface)?))
}

/// Windows：画面层（D3D11 交换链 + DirectComposition）挂在 viewer 窗口上、WebView2 下面；WebView2 背景设透明
#[cfg(windows)]
async fn presenter_for(app: &AppHandle, label: &str) -> R<Box<dyn ppdesk_viewer::present::Presenter>> {
    use ppdesk_viewer::win::render::{D3dPresenter, VideoSurface};
    let mgr = app.state::<NativeManager>();
    // 显卡重置过（设备失效）的画面层不能再用：重建
    let existing = mgr.surfaces.lock().unwrap_or_else(|p| p.into_inner()).get(label).cloned().filter(|s| s.alive());
    let surface = match existing {
        Some(s) => s,
        None => {
            let w = app.get_webview_window(label).ok_or("控制端窗口不存在")?;
            let hwnd = w.hwnd().map_err(|e| format!("取窗口句柄失败：{e}"))?.0 as isize;
            let webview: &tauri::Webview = w.as_ref();
            webview.set_background_color(Some(tauri::window::Color(0, 0, 0, 0))).map_err(|e| format!("设置 WebView2 透明背景失败：{e}"))?;
            let (tx, rx) = tokio::sync::oneshot::channel::<R<VideoSurface>>();
            // DirectComposition 目标与窗口透明在主线程设置（窗口属于主线程）
            w.run_on_main_thread(move || {
                // SAFETY: hwnd 是本进程 viewer 窗口的句柄，窗口在主线程上，回调执行时仍存在（窗口销毁前不会处理到这里之后）
                let r = std::panic::catch_unwind(|| unsafe { VideoSurface::attach(hwnd) }).unwrap_or_else(|_| Err("挂画面层时异常".into()));
                let _ = tx.send(r);
            })
            .map_err(|e| format!("访问主线程失败：{e}"))?;
            let s = Arc::new(
                tokio::time::timeout(std::time::Duration::from_secs(5), rx)
                    .await
                    .map_err(|_| "挂画面层超时")?
                    .map_err(|_| "挂画面层失败")??,
            );
            mgr.surfaces.lock().unwrap_or_else(|p| p.into_inner()).insert(label.to_string(), s.clone());
            s
        }
    };
    Ok(Box::new(D3dPresenter::new(surface)?))
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn presenter_for(_app: &AppHandle, _label: &str) -> R<Box<dyn ppdesk_viewer::present::Presenter>> {
    Err("本平台没有原生控制端".into())
}

fn session(w: &WebviewWindow, mgr: &NativeManager) -> R<Arc<ViewerSession>> {
    need(w, Role::Viewer)?;
    mgr.get(w.label()).ok_or_else(|| "原生会话不存在".into())
}

// ---------------------------------------------------------------- 页面垫片的命令

/// 页面接上：返回之前排队的事件（之后的事件直接发给页面）
#[tauri::command]
pub fn native_attach(w: WebviewWindow, mgr: State<NativeManager>) -> R<Vec<Value>> {
    Ok(session(&w, &mgr)?.attach())
}

#[tauri::command]
pub async fn native_dc_send(w: WebviewWindow, mgr: State<'_, NativeManager>, ch: String, text: String) -> R<usize> {
    if text.len() > ppdesk_rtc::MAX_MESSAGE_SIZE as usize {
        return Err("消息过大".into());
    }
    let s = session(&w, &mgr)?;
    s.send_text(&ch, &text).await
}

/// 二进制：请求体是若干文件分片拼接的原始字节，通道名在请求头 `ppdesk-ch`
#[tauri::command]
pub async fn native_dc_send_bin(w: WebviewWindow, mgr: State<'_, NativeManager>, request: tauri::ipc::Request<'_>) -> R<usize> {
    let s = session(&w, &mgr)?;
    let ch = request.headers().get("ppdesk-ch").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else { return Err("需要二进制请求体".into()) };
    if data.len() > 4 * 1024 * 1024 {
        return Err("一次发送的数据过大".into());
    }
    s.send_binary(&ch, data).await
}

#[tauri::command]
pub async fn native_dc_buffered(w: WebviewWindow, mgr: State<'_, NativeManager>, ch: String) -> R<usize> {
    let s = session(&w, &mgr)?;
    Ok(s.buffered(&ch).await)
}

#[tauri::command]
pub async fn native_stats(w: WebviewWindow, mgr: State<'_, NativeManager>) -> R {
    let s = session(&w, &mgr)?;
    Ok(s.stats().await)
}

/// 页面报告 `#video` 的位置（CSS 像素）、视口大小、缩放比例、是否在出画面状态、是否原始大小
#[tauri::command]
pub fn native_layout(w: WebviewWindow, mgr: State<NativeManager>, v: Value) -> R<()> {
    let s = session(&w, &mgr)?;
    let l = Layout::from_json(&v).ok_or("布局参数无效")?;
    let changed = mgr.dpr.lock().unwrap_or_else(|p| p.into_inner()).insert(w.label().to_string(), l.dpr) != Some(l.dpr);
    // 每次布局变化都让画面视图与页面视口重新对齐（窗口缩放、全屏切换后视口和 WebView 的 frame 都会变）
    #[cfg(target_os = "macos")]
    if let Some(surface) = mgr.surfaces.lock().unwrap_or_else(|p| p.into_inner()).get(w.label()).cloned() {
        let (dpr, vw, vh) = (l.dpr as f64, l.view_w as f64, l.view_h as f64);
        let _ = w.run_on_main_thread(move || {
            surface.sync_frame(vw, vh);
            if changed {
                surface.set_scale(dpr);
            }
        });
    }
    let _ = changed;
    s.set_layout(l);
    Ok(())
}

#[tauri::command]
pub fn native_close(w: WebviewWindow, mgr: State<NativeManager>) -> R<()> {
    need(&w, Role::Viewer)?;
    mgr.stop(w.label(), None);
    Ok(())
}

/// 测量钩子：on=true 开始（清空样本），on=false 停止；返回目前的样本（抓屏 / 首包 / 组帧 / 解码 / 上屏，毫秒墙钟）。
/// probe=[x, y, w, h]（画面相对坐标）时每帧另记这块的平均亮度（「鼠标事件 → 画面变化」测量，desktop/tests/latency-rs.mjs）；
/// probe=[] 清除。
#[tauri::command]
pub fn native_lat(w: WebviewWindow, mgr: State<NativeManager>, on: Option<bool>, probe: Option<Vec<f32>>) -> R {
    let s = session(&w, &mgr)?;
    if let Some(r) = probe {
        s.set_probe(<[f32; 4]>::try_from(r.as_slice()).ok());
    }
    if let Some(on) = on {
        s.measure(on);
    }
    let samples: Vec<Value> = s
        .lat_samples()
        .iter()
        .map(|x| {
            json!({"capture": x.capture, "recv": x.recv, "assembled": x.assembled, "decoded": x.decoded, "presented": x.presented,
                   "probe": x.probe, "est": x.est})
        })
        .collect();
    Ok(Value::Array(samples))
}
