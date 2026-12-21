//! 控制端会话（照桌面端 src-tauri/src/native.rs）：SessionManager 的 NativeOffer / NativeSignal / NativeStop 接到 ppdesk-viewer，
//! 会话事件（state、ice、dc-*、video、first-frame…）推给 Dart。移动端没有 WebView 回退，建立失败就是连接失败。
use crate::{bus, presenter};
use ppdesk_core::Core;
use ppdesk_viewer::session::{ViewerConfig, ViewerEnv, ViewerSession};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

type R<T = Value> = Result<T, String>;

struct Entry {
    conn_id: String,
    session: Arc<ViewerSession>,
}

#[derive(Default)]
pub struct NativeManager {
    sessions: Mutex<HashMap<String, Entry>>,
}

struct Env {
    core: Core,
    label: String,
    conn_id: String,
}

impl ViewerEnv for Env {
    fn send_signal(&self, data: Value) {
        self.core.with(|a| a.sm.native_send_signal(&self.label, &self.conn_id, &data));
    }

    fn emit(&self, event: &str, payload: Value) {
        bus::send(json!({ "t": "native", "label": self.label, "event": event, "payload": payload }));
    }

    fn fatal(&self, detail: &str) {
        let (core, label, conn_id, detail) = (self.core.clone(), self.label.clone(), self.conn_id.clone(), detail.to_string());
        core.runtime().clone().spawn(async move { core.with(|a| a.sm.native_failed(&label, &conn_id, &detail)) });
    }
}

impl NativeManager {
    pub fn get(&self, label: &str) -> Option<Arc<ViewerSession>> {
        self.sessions.lock().unwrap_or_else(|p| p.into_inner()).get(label).map(|e| e.session.clone())
    }

    pub fn start(&'static self, core: &Core, label: String, conn_id: String, sdp: String, ice_servers: Value) {
        let core = core.clone();
        core.runtime().clone().spawn(async move {
            let t0 = std::time::Instant::now();
            match start_session(&core, &label, &conn_id, sdp, ice_servers).await {
                Ok(s) => {
                    log::info!("[native] 控制端已建立 {conn_id}（{}，{}ms）", s.codec().name(), t0.elapsed().as_millis());
                    if !core.with(|a| a.sm.native_pending(&label, &conn_id)) {
                        log::info!("[native] 会话建好时连接已更换，关闭 {conn_id}");
                        return;
                    }
                    let old = self
                        .sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(label.clone(), Entry { conn_id: conn_id.clone(), session: Arc::new(s) });
                    drop(old);
                    core.with(|a| a.sm.native_result(&label, &conn_id, true, ""));
                }
                Err(e) => {
                    log::warn!("[native] 控制端建立失败 {conn_id}：{e}");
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
            log::info!("[native] 停止控制端 {}", e.conn_id);
            drop(e);
        }
    }

    pub fn window_closed(&self, label: &str) {
        self.stop(label, None);
        presenter::remove(label);
    }
}

async fn start_session(core: &Core, label: &str, conn_id: &str, sdp: String, ice_servers: Value) -> R<ViewerSession> {
    let notify: Box<dyn Fn(&str) + Send> = Box::new(|label: &str| bus::send(json!({ "t": "frame", "label": label })));
    let presenter = Box::new(presenter::SoftPresenter::new(label, notify));
    let env = Arc::new(Env { core: core.clone(), label: label.to_string(), conn_id: conn_id.to_string() });
    let cfg = ViewerConfig { conn_id: conn_id.to_string(), ice_servers, offer_sdp: sdp, relay_only: false };
    ViewerSession::start(cfg, env, presenter).await
}
