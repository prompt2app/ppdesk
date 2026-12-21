//! Dart 调用的接口。参数、返回值大多是 JSON 字符串，和桌面端页面协议保持一致，Dart 侧照搬页面逻辑。
//! 事件统一从 event_stream 推出：{"t":"state"|"effect"|"native"|"frame", ...}
use crate::frb_generated::StreamSink;
use crate::native::NativeManager;
use crate::{bus, h264, presenter, vault};
use flutter_rust_bridge::frb;
use ppdesk_core::{AppInfo, Core, CoreConfig, Effect, Ui};
use ppdesk_viewer::present::Layout;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

struct G {
    _rt: tokio::runtime::Runtime,
    core: Core,
    native: NativeManager,
}

static G: OnceLock<G> = OnceLock::new();

fn g() -> anyhow::Result<&'static G> {
    G.get().ok_or_else(|| anyhow::anyhow!("not initialized"))
}

fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

fn err(e: String) -> anyhow::Error {
    anyhow::anyhow!(e)
}

struct MobileUi;

impl Ui for MobileUi {
    fn push_state(&self, _core: &Core, state: Value) {
        bus::send(json!({ "t": "state", "state": state }));
    }

    fn apply(&self, core: &Core, effect: Effect) {
        let Some(g) = G.get() else { return };
        match effect {
            Effect::ViewerSignal { label, data } => bus::send(json!({ "t": "effect", "kind": "signal", "label": label, "data": data })),
            Effect::OpenViewer { label, conn_id, peer_id, title } => bus::send(
                json!({ "t": "effect", "kind": "open", "label": label, "connId": conn_id, "peerId": peer_id, "title": title }),
            ),
            Effect::FocusViewer { label } => bus::send(json!({ "t": "effect", "kind": "focus", "label": label })),
            Effect::ReloadViewer { label } => bus::send(json!({ "t": "effect", "kind": "reload", "label": label })),
            Effect::CloseViewerWindow { label } => bus::send(json!({ "t": "effect", "kind": "close", "label": label })),
            Effect::AskViewerClose { label, message, detail } => {
                bus::send(json!({ "t": "effect", "kind": "ask-close", "label": label, "message": message, "detail": detail }))
            }
            Effect::NativeOffer { label, conn_id, sdp, ice_servers } => g.native.start(core, label, conn_id, sdp, ice_servers),
            Effect::NativeSignal { label, data } => g.native.signal(&label, data),
            Effect::NativeStop { label, conn_id } => g.native.stop(&label, Some(&conn_id)),
            _ => {}
        }
    }
}

#[frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}

/// 启动核心（只第一次生效）。platform 传 "ios" / "android"
#[frb(sync)]
pub fn init(user_data: String, version: String, platform: String) -> anyhow::Result<()> {
    if G.get().is_some() {
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().thread_name("ppdesk").build()?;
    let core = {
        let _e = rt.enter();
        Core::new(CoreConfig {
            user_data: PathBuf::from(user_data),
            info: AppInfo { version, platform, env_server: None },
            auto_accept: false,
            e2e_dir: None,
            vault: vault::platform(),
        })
    };
    ppdesk_viewer::decode::set_h264_decoder(h264::create);
    core.with(|a| a.sm.native_viewer = true);
    if G.set(G { _rt: rt, core: core.clone(), native: NativeManager::default() }).is_err() {
        return Ok(());
    }
    core.start(Arc::new(MobileUi));
    Ok(())
}

/// 事件流：Dart 订阅一次
pub fn event_stream(sink: StreamSink<String>) {
    bus::set_sink(sink);
}

#[frb(sync)]
pub fn state() -> anyhow::Result<String> {
    Ok(g()?.core.build_state().to_string())
}

#[frb(sync)]
pub fn connect(target: String) -> anyhow::Result<String> {
    let g = g()?;
    let v = parse(&target);
    Ok(g.core.with(|a| a.connect(&v)).to_string())
}

pub async fn get_devices() -> anyhow::Result<String> {
    let g = g()?;
    let core = g.core.clone();
    let v = core.runtime().clone().spawn(async move { core.get_devices().await }).await?;
    Ok(v.to_string())
}

#[frb(sync)]
pub fn set_favorite(id: String, fav: bool) -> anyhow::Result<()> {
    let g = g()?;
    g.core.with(|a| a.set_device_favorite(&json!(id), &json!(fav))).map_err(err)?;
    g.core.push_state();
    Ok(())
}

#[frb(sync)]
pub fn set_remark(id: String, remark: String) -> anyhow::Result<()> {
    let g = g()?;
    g.core.with(|a| a.set_device_remark(&json!(id), &json!(remark))).map_err(err)?;
    g.core.push_state();
    Ok(())
}

#[frb(sync)]
pub fn remove_device(id: String) -> anyhow::Result<()> {
    let g = g()?;
    g.core.with(|a| a.remove_device(&json!(id))).map_err(err)?;
    g.core.push_state();
    Ok(())
}

#[frb(sync)]
pub fn clear_password(id: String) -> anyhow::Result<bool> {
    let g = g()?;
    let r = g.core.with(|a| a.clear_device_password(&json!(id))).map_err(err)?;
    g.core.push_state();
    Ok(r)
}

#[frb(sync)]
pub fn set_settings(partial: String) -> anyhow::Result<()> {
    let g = g()?;
    let online = g.core.signal().online();
    let v = parse(&partial);
    let out = g.core.with(|a| a.set_settings(&v, online)).map_err(err)?;
    if let Some(name) = out.rename {
        g.core.signal().send(&json!({"type": "rename", "name": name}));
    }
    if out.restart_signaling {
        g.core.signal().restart();
    }
    g.core.push_state();
    Ok(())
}

// ---------------------------------------------------------------- 控制端会话（label 对应桌面的 viewer 窗口）

#[frb(sync)]
pub fn viewer_get_session(label: String) -> anyhow::Result<Option<String>> {
    Ok(g()?.core.with(|a| a.sm.viewer_get_session(&label)).map(|v| v.to_string()))
}

#[frb(sync)]
pub fn viewer_subscribe(label: String) -> anyhow::Result<()> {
    g()?.core.with(|a| a.sm.viewer_subscribe(&label));
    Ok(())
}

#[frb(sync)]
pub fn viewer_page_load_started(label: String) -> anyhow::Result<()> {
    g()?.core.with(|a| a.sm.viewer_page_load_started(&label));
    Ok(())
}

#[frb(sync)]
pub fn viewer_page_loaded(label: String) -> anyhow::Result<()> {
    g()?.core.with(|a| a.sm.viewer_page_loaded(&label));
    Ok(())
}

#[frb(sync)]
pub fn viewer_submit_code(label: String, code: String, remember: bool) -> anyhow::Result<()> {
    g()?.core.with(|a| a.sm.viewer_submit_code(&label, &code, remember));
    Ok(())
}

#[frb(sync)]
pub fn viewer_send_signal(label: String, data: String) -> anyhow::Result<()> {
    let v = parse(&data);
    g()?.core.with(|a| a.sm.viewer_send_signal(&label, &v));
    Ok(())
}

#[frb(sync)]
pub fn viewer_ended(label: String, reason: String) -> anyhow::Result<()> {
    g()?.core.with(|a| a.sm.viewer_ended(&label, &reason));
    Ok(())
}

#[frb(sync)]
pub fn viewer_close(label: String, reason: String) -> anyhow::Result<()> {
    g()?.core.with(|a| a.sm.viewer_close(&label, &reason));
    Ok(())
}

#[frb(sync)]
pub fn viewer_remember(label: String, dev: String) -> anyhow::Result<()> {
    let v = parse(&dev);
    g()?.core.with(|a| a.sm.viewer_remember(&label, &v));
    Ok(())
}

/// 用户要离开控制页：false = 可以直接关；true = 已发 ask-close 事件，等 viewer_close_prompt_result
#[frb(sync)]
pub fn viewer_close_requested(label: String) -> anyhow::Result<bool> {
    Ok(g()?.core.with(|a| a.sm.viewer_close_requested(&label)))
}

#[frb(sync)]
pub fn viewer_close_prompt_result(label: String, disconnect: bool) -> anyhow::Result<()> {
    g()?.core.with(|a| a.sm.viewer_close_prompt_result(&label, disconnect));
    Ok(())
}

/// 控制页已销毁
#[frb(sync)]
pub fn viewer_window_closed(label: String) -> anyhow::Result<()> {
    let g = g()?;
    g.native.window_closed(&label);
    g.core.with(|a| a.sm.viewer_window_closed(&label));
    Ok(())
}

// ---------------------------------------------------------------- 原生媒体会话

fn session(label: &str) -> anyhow::Result<Arc<ppdesk_viewer::session::ViewerSession>> {
    g()?.native.get(label).ok_or_else(|| anyhow::anyhow!("native session not found"))
}

/// 控制页接上：返回之前排队的事件（JSON 数组）
#[frb(sync)]
pub fn native_attach(label: String) -> anyhow::Result<String> {
    Ok(Value::Array(session(&label)?.attach()).to_string())
}

pub async fn native_dc_send(label: String, ch: String, text: String) -> anyhow::Result<u64> {
    if text.len() > ppdesk_rtc::MAX_MESSAGE_SIZE as usize {
        anyhow::bail!("message too large");
    }
    let s = session(&label)?;
    let rt = g()?.core.runtime().clone();
    Ok(rt.spawn(async move { s.send_text(&ch, &text).await }).await?.map_err(err)? as u64)
}

pub async fn native_dc_send_bin(label: String, ch: String, data: Vec<u8>) -> anyhow::Result<u64> {
    if data.len() > 4 * 1024 * 1024 {
        anyhow::bail!("data too large");
    }
    let s = session(&label)?;
    let rt = g()?.core.runtime().clone();
    Ok(rt.spawn(async move { s.send_binary(&ch, &data).await }).await?.map_err(err)? as u64)
}

pub async fn native_buffered(label: String, ch: String) -> anyhow::Result<u64> {
    let s = session(&label)?;
    let rt = g()?.core.runtime().clone();
    Ok(rt.spawn(async move { s.buffered(&ch).await }).await? as u64)
}

pub async fn native_stats(label: String) -> anyhow::Result<String> {
    let s = session(&label)?;
    let rt = g()?.core.runtime().clone();
    Ok(rt.spawn(async move { s.stats().await }).await?.to_string())
}

/// 画面在控制页里的布局（逻辑像素）：{x,y,w,h,vw,vh,dpr,visible,original}
#[frb(sync)]
pub fn native_layout(label: String, layout: String) -> anyhow::Result<()> {
    let l = Layout::from_json(&parse(&layout)).ok_or_else(|| anyhow::anyhow!("invalid layout"))?;
    session(&label)?.set_layout(l);
    Ok(())
}

pub struct FrameData {
    pub width: u32,
    pub height: u32,
    /// RGBA8，紧凑排列
    pub rgba: Vec<u8>,
}

/// 取最新一帧（收到 {"t":"frame"} 后调用；没有新帧返回 None）
#[frb(sync)]
pub fn take_frame(label: String) -> Option<FrameData> {
    presenter::take(&label).map(|f| FrameData { width: f.width, height: f.height, rgba: f.rgba })
}

/// 退出前：结束全部会话
#[frb(sync)]
pub fn shutdown() -> anyhow::Result<()> {
    g()?.core.shutdown();
    Ok(())
}
