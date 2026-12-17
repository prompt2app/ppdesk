//! 会话管理：逐条移植 Electron 版 `src/main/session-manager.js` 的规则。
//!
//! 控制端（viewer）与被控端（host）会话表、挑战-应答（SPAKE2）、失败计数与锁定、requireConfirm、
//! signal 路由、presence、历史设备。
//!
//! 与 Electron 版的差别只在「副作用怎么落地」：这里的方法都是同步的，窗口、计时器、对话框、
//! 被控端媒体管线等副作用记成 [`Effect`]，由外层（Tauri 壳 / 测试）按顺序执行。
//! 信令发送需要返回值（是否发出），所以通过 [`Transport`] 同步调用。

use crate::i18n::{is_en, pick, tr};
use crate::store::{js_len, js_slice, Store};
use ppdesk_auth as auth;
use ppdesk_auth::{HostSecret, SessionKey, VerifyType};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const MAX_HOST_SESSIONS: usize = 3;
pub const MAX_HOST_PENDING: usize = 10;
pub const MAX_PENDING_PER_PEER: usize = 2;
pub const MAX_CONTROLLER_PENDING: usize = 5;
pub const MAX_ATTEMPTS_PER_CONN: u32 = 5;
/// 信令离线时最多暂存多少条 signal、多久之内的才补发（服务器对断线会话只保留 30 秒）
const PENDING_SIGNAL_MAX: usize = 200;
const PENDING_SIGNAL_TTL_MS: u64 = 20_000;
pub const FAIL_WINDOW_MS: u64 = 10 * 60 * 1000;
pub const FAIL_LIMIT: usize = 10;
pub const LOCK_MS: u64 = 10 * 60 * 1000;
pub const GLOBAL_FAIL_LIMIT: usize = 20;
pub const GLOBAL_LOCK_MS: u64 = 10 * 60 * 1000;
pub const CONFIRM_TIMEOUT_MS: u64 = 30 * 1000;
pub const AUTH_TIMEOUT_MS: u64 = 2 * 60 * 1000;
pub const CONNECT_TIMEOUT_MS: u64 = 30 * 1000;
pub const PRESENCE_INTERVAL_MS: u64 = 30 * 1000;
pub const MAX_QUEUE: usize = 500;
pub const MAX_SIGNAL_BYTES: usize = 60 * 1024;

const RESERVED_KINDS: [&str; 3] = ["challenge", "auth", "auth-result"];
/// punch：端口预测打洞的目标（控制端公网出口），见 ppdesk-rtc 的 portpredict
pub const VIEWER_KINDS: [&str; 5] = ["answer", "ice", "hangup", "punch", "renegotiate"];
pub const HOST_KINDS: [&str; 3] = ["offer", "ice", "hangup"];
/// 原生控制端出错结束时交给页面的原因（页面没有对应的代码，按「原因：…」原样显示）
pub fn native_failed_reason() -> &'static str {
    pick(
        "本机画面解码出错，已改用兼容播放模式，请点击「重新连接」",
        "This computer failed to decode the picture, so compatible playback is used. Click \"Reconnect\".",
    )
}

/// 提示框里的对方：有名字时「名字（ID）」（英文「名字 (ID)」），没有名字只写 ID
pub fn peer_label(name: &str, id: &str) -> String {
    match (name.is_empty(), is_en()) {
        (true, _) => id.to_string(),
        (false, false) => format!("{name}（{id}）"),
        (false, true) => format!("{name} ({id})"),
    }
}

/// 信令发送（同步：返回是否已交给已打开的 WebSocket）
pub trait Transport: Send + Sync {
    fn send(&self, msg: &Value) -> bool;
    fn online(&self) -> bool;
    fn ice_servers(&self) -> Value;
}

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    }
}

/// 计时器到期后由外层调用 [`SessionManager::on_timer`]；到期时按状态判断是否仍然有效（等价于 clearTimeout）
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Timer {
    ControllerConnect(String),
    HostAuth(String),
    Confirm(String, u64),
    GlobalLock,
}

/// 由外层执行的副作用
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Schedule(u64, Timer),
    /// AppState 变化（主界面、托盘刷新）
    Changed,
    /// 历史设备 / 在线状态变化
    Devices,
    /// 投递给控制端窗口的 `session:signal`
    ViewerSignal {
        label: String,
        data: Value,
    },
    OpenViewer {
        label: String,
        conn_id: String,
        peer_id: String,
        title: String,
    },
    FocusViewer {
        label: String,
    },
    /// 重新加载 viewer 窗口（等同窗口里点「重新连接」：页面再次加载后 viewer_page_loaded 用新 connId 重新发起）
    ReloadViewer {
        label: String,
    },
    CloseViewerWindow {
        label: String,
    },
    /// 远控进行中关闭窗口：询问是否断开，结果交给 viewer_close_prompt_result
    AskViewerClose {
        label: String,
        message: String,
        detail: String,
    },
    /// 被控端会话认证通过：启动原生媒体管线（M2 起出画面）
    HostStart {
        conn_id: String,
        peer_id: String,
        peer_platform: String,
        ice_servers: Value,
        quality: String,
    },
    /// 投递给被控端管线（answer / ice / hangup / toast）
    HostSignal {
        conn_id: String,
        data: Value,
    },
    HostStop {
        conn_id: String,
    },
    /// requireConfirm：询问本机用户，结果交给 confirm_result
    AskConfirm {
        conn_id: String,
        seq: u64,
        title: String,
        message: String,
        detail: String,
    },
    CancelConfirm {
        conn_id: String,
    },
    /// 悬浮条会话列表（空表示关闭悬浮条）
    Overlay(Vec<Value>),
    /// 原生控制端（SPEC-RS §18）：offer 已通过 fmac 校验，交给 Rust 收流；外层建好后调用
    /// [`SessionManager::native_result`]（失败则 offer 改交页面，走 WebView 播放）
    NativeOffer {
        label: String,
        conn_id: String,
        sdp: String,
        ice_servers: Value,
    },
    /// 投递给原生控制端会话的信令（对方的 ice）
    NativeSignal {
        label: String,
        data: Value,
    },
    /// 结束原生控制端会话（只停这个 conn_id 的：同一窗口可能已经开始了新的连接）
    NativeStop {
        label: String,
        conn_id: String,
    },
}

/// 控制端的媒体走哪条路（SPEC-RS §18.3）
#[derive(Clone, Debug, PartialEq)]
pub enum NativeState {
    /// WebView 播放（页面自己的 RTCPeerConnection）
    Off,
    /// offer 已交给原生会话、还没有结果：对方的 ice 先存着
    Pending { offer: Value, ice: Vec<Value> },
    /// 原生控制端在收流：ice 直接给 Rust，页面只拿到不含 SDP 的 {kind:'offer', native:true}
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CState {
    Connecting,
    Auth,
    Active,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HState {
    Challenge,
    Confirming,
    Active,
    Ended,
}

pub struct Controller {
    pub conn_id: String,
    /// 窗口 label（重连换 connId 时不变）
    pub label: String,
    pub peer_id: String,
    pub peer_name: String,
    pub peer_platform: String,
    pub state: CState,
    nonce: Option<String>,
    ys: Option<Value>,
    pake_keys: Option<Vec<(VerifyType, SessionKey)>>,
    key: Option<SessionKey>,
    /// 「记住密码」（docs/protocol.md）：这个会话已经用保存的密码自动试过（只试一次；「重新连接」算新会话）
    auto_tried: bool,
    /// 当前这次认证用的是保存的密码
    auto_auth: bool,
    /// 手动输入时勾了「记住密码」
    remember_pw: bool,
    /// 勾了记住时，等认证结果期间暂存的密码（只在内存里，不进日志）
    pending_pw: Option<String>,
    pub started_at: u64,
    queue: Vec<Value>,
    subscribed: bool,
    loads: u32,
    allow_close: bool,
    close_prompt: bool,
    pub native: NativeState,
    /// 本窗口的原生控制端出过错：之后（含「重新连接」）一律用 WebView 播放
    pub no_native: bool,
    /// 服务器告知中转会话已满（relay-full）：这次只试直连（去掉 TURN），直连失败时页面提示人数已满
    pub relay_full: bool,
}

pub struct Host {
    pub conn_id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub peer_platform: String,
    pub state: HState,
    nonce: Option<String>,
    pake: Option<Vec<HostSecret>>,
    key: Option<SessionKey>,
    pub attempts: u32,
    pub started_at: u64,
    pub ready: bool,
    confirm_seq: u64,
    pending: Option<auth::HostVerified>,
    /// incoming 带 relayFull：服务器中转会话已满，这次只试直连
    relay_full: bool,
}

pub struct Options {
    /// 'mac' | 'win' | 'linux'
    pub platform: String,
    /// 测试模式：requireConfirm 自动同意（仅 dev-flags 构建）
    pub auto_accept: bool,
}

pub struct SessionManager {
    pub store: Store,
    transport: Arc<dyn Transport>,
    clock: Arc<dyn Clock>,
    opts: Options,
    controllers: Vec<Controller>,
    hosts: Vec<Host>,
    failures: HashMap<String, Vec<u64>>,
    locks: HashMap<String, u64>,
    global_failures: Vec<u64>,
    pub global_lock_until: u64,
    pending_byes: Vec<Value>,
    /// 信令离线期间发不出去的 signal（发出时刻 ms, 消息）：重新上线后补发还没过期的
    pending_signals: std::sync::Mutex<Vec<(u64, Value)>>,
    presence: HashMap<String, bool>,
    effects: Vec<Effect>,
    /// 是否尝试原生控制端（外层按平台能力和 PPDESK_VIEWER 设置）
    pub native_viewer: bool,
}

pub fn fmt_id(id: &str) -> String {
    if id.len() == 9 && id.bytes().all(|b| b.is_ascii_digit()) {
        format!("{} {} {}", &id[0..3], &id[3..6], &id[6..9])
    } else {
        id.to_string()
    }
}

fn valid_peer_platform(p: Option<&Value>) -> String {
    match p.and_then(|v| v.as_str()) {
        Some(s @ ("mac" | "win" | "linux")) => s.to_string(),
        _ => String::new(),
    }
}

/// JS strOr(v, max, def)
fn str_or(v: Option<&Value>, max: usize, def: &str) -> String {
    match v.and_then(|v| v.as_str()) {
        Some(s) => js_slice(s, max),
        None => def.to_string(),
    }
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// signal.data 里的 sdp：字符串，或 `{sdp: 字符串}`（与 auth.js sdpFingerprints 的入参规则相同）
fn sdp_text(v: Option<&Value>) -> &str {
    match v {
        Some(Value::String(s)) => s,
        Some(Value::Object(o)) => o.get("sdp").and_then(|s| s.as_str()).unwrap_or(""),
        _ => "",
    }
}

/// 发出的 signal.data 是否合法：普通对象、kind ≤32、非保留类型、在允许列表内、序列化 ≤60KB
pub fn valid_outgoing(data: &Value, allowed: &[&str]) -> bool {
    let Some(o) = data.as_object() else { return false };
    let Some(kind) = o.get("kind").and_then(|k| k.as_str()) else { return false };
    if js_len(kind) > 32 || RESERVED_KINDS.contains(&kind) || !allowed.contains(&kind) {
        return false;
    }
    data.to_string().len() <= MAX_SIGNAL_BYTES
}

fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl SessionManager {
    pub fn new(store: Store, transport: Arc<dyn Transport>, clock: Arc<dyn Clock>, opts: Options) -> SessionManager {
        SessionManager {
            store,
            transport,
            clock,
            opts,
            controllers: vec![],
            hosts: vec![],
            failures: HashMap::new(),
            locks: HashMap::new(),
            global_failures: vec![],
            global_lock_until: 0,
            pending_byes: vec![],
            pending_signals: Default::default(),
            presence: HashMap::new(),
            effects: vec![],
            native_viewer: false,
        }
    }

    /// 取走累积的副作用（外层在释放锁之前取走，按顺序执行）
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    fn now(&self) -> u64 {
        self.clock.now_ms()
    }

    fn fx(&mut self, e: Effect) {
        self.effects.push(e);
    }

    fn changed(&mut self) {
        self.fx(Effect::Changed);
    }

    fn device_id(&self) -> String {
        self.store.data.device_id.clone().unwrap_or_default()
    }

    // =================== 公共：状态 ===================

    pub fn get_active_sessions(&self) -> Vec<Value> {
        let mut list = vec![];
        for h in self.hosts.iter().filter(|h| h.state == HState::Active) {
            list.push(
                json!({"connId": h.conn_id, "role": "host", "peerId": h.peer_id, "peerName": h.peer_name, "startedAt": h.started_at}),
            );
        }
        for c in self.controllers.iter().filter(|c| c.state == CState::Active) {
            list.push(
                json!({"connId": c.conn_id, "role": "controller", "peerId": c.peer_id, "peerName": c.peer_name, "startedAt": c.started_at}),
            );
        }
        list
    }

    /// 被控端全局锁定截止时间（未锁定为 0）
    pub fn host_locked_until(&self) -> u64 {
        if self.global_lock_until > self.now() {
            self.global_lock_until
        } else {
            0
        }
    }

    pub fn host_count(&self, states: &[HState]) -> usize {
        self.hosts.iter().filter(|h| states.contains(&h.state)).count()
    }

    pub fn host(&self, conn_id: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.conn_id == conn_id)
    }

    pub fn controller_by_label(&self, label: &str) -> Option<&Controller> {
        self.controllers.iter().find(|c| c.label == label)
    }

    fn send_signal(&self, conn_id: &str, data: Value) -> bool {
        let msg = json!({"type": "signal", "connId": conn_id, "data": data});
        if self.transport.send(&msg) {
            return true;
        }
        // 信令正在重连（如切换网络）：先存着，上线后补发；服务器对已建立的会话保留 30 秒
        let mut q = self.pending_signals.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() < PENDING_SIGNAL_MAX {
            q.push((self.now(), msg));
        }
        false
    }

    pub fn pending_signals(&self) -> usize {
        self.pending_signals.lock().map(|q| q.len()).unwrap_or(0)
    }

    fn send_bye(&mut self, conn_id: &str, reason: &str) -> bool {
        let reason = if reason.is_empty() { "closed" } else { reason };
        let msg = json!({"type": "bye", "connId": conn_id, "reason": reason});
        if self.transport.send(&msg) {
            return true;
        }
        // 信令暂时离线：记下来，重新上线后补发，避免服务器和对端残留会话
        if self.pending_byes.len() < 100 {
            self.pending_byes.push(msg);
        }
        false
    }

    pub fn pending_byes(&self) -> usize {
        self.pending_byes.len()
    }

    // =================== 服务器消息入口 ===================

    pub fn on_server_message(&mut self, msg: &Value) {
        match msg.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "incoming" => self.on_incoming(msg),
            "connect-error" => self.on_connect_error(msg),
            "relay-full" => self.on_relay_full(msg),
            "signal" => self.on_signal(msg),
            "bye" => self.on_bye(msg),
            "presence" => self.on_presence(msg),
            "kicked" => self.end_all("kicked", false),
            "error" => log::warn!("[session] 服务器错误：{}", msg.get("message").map(|m| m.to_string()).unwrap_or_default()),
            _ => {}
        }
    }

    /// 服务器中转会话已满：这个连接只试直连（建 PeerConnection 前生效）；告诉页面，直连失败时提示人数已满
    fn on_relay_full(&mut self, msg: &Value) {
        let Some(conn_id) = msg.get("connId").and_then(|v| v.as_str()) else { return };
        let Some(i) = self.ctl_idx(conn_id) else { return };
        if self.controllers[i].relay_full {
            return;
        }
        self.controllers[i].relay_full = true;
        log::info!("[session] 服务器中转名额已满，本次只试直连 {conn_id}");
        self.deliver_viewer(conn_id, json!({"kind": "relay-full"}));
    }

    /// 这个会话用的 ICE 服务器：中转已满时去掉 TURN 只留 STUN
    fn ice_for(&self, relay_full: bool) -> Value {
        let list = self.transport.ice_servers();
        if relay_full {
            without_turn(&list)
        } else {
            list
        }
    }

    /// 信令断开：还没建立的会话直接结束；已建立的会话走 P2P，保留
    pub fn on_signaling_offline(&mut self) {
        let ids: Vec<String> =
            self.controllers.iter().filter(|c| c.state != CState::Ended && c.state != CState::Active).map(|c| c.conn_id.clone()).collect();
        for id in ids {
            self.deliver_viewer(&id, json!({"kind": "connect-error", "reason": "server-offline"}));
            self.end_controller(&id, "server-offline", false);
        }
        let ids: Vec<String> = self.hosts.iter().filter(|h| h.state != HState::Active).map(|h| h.conn_id.clone()).collect();
        for id in ids {
            self.end_host(&id, "server-offline", false);
        }
    }

    /// 信令重新上线（已注册）：补发离线期间的 bye，并告诉服务器哪些会话仍然有效
    pub fn on_signaling_online(&mut self) {
        let byes = std::mem::take(&mut self.pending_byes);
        for m in byes {
            self.transport.send(&m);
        }
        let sigs = std::mem::take(&mut *self.pending_signals.lock().unwrap_or_else(|e| e.into_inner()));
        let now = self.now();
        for (t, m) in sigs {
            if now.saturating_sub(t) <= PENDING_SIGNAL_TTL_MS {
                self.transport.send(&m);
            }
        }
        for h in self.hosts.iter().filter(|h| h.state == HState::Active) {
            self.transport.send(&json!({"type": "session-active", "connId": h.conn_id}));
        }
    }

    /// 关闭「允许他人远程协助」：立即结束所有被控会话
    pub fn on_allow_remote_disabled(&mut self) {
        let list: Vec<(String, HState)> = self.hosts.iter().map(|h| (h.conn_id.clone(), h.state)).collect();
        for (id, st) in list {
            if st == HState::Active {
                self.end_host(&id, "host-disabled", true);
            } else {
                self.send_signal(&id, json!({"kind": "auth-result", "ok": false, "reason": "disabled"}));
                self.end_host(&id, "disabled", true);
            }
        }
    }

    pub fn end_all(&mut self, reason: &str, send_bye: bool) {
        let ids: Vec<String> = self.controllers.iter().filter(|c| c.state != CState::Ended).map(|c| c.conn_id.clone()).collect();
        for id in ids {
            if send_bye {
                self.send_bye(&id, reason);
            }
            self.end_controller(&id, reason, true);
        }
        let ids: Vec<String> = self.hosts.iter().map(|h| h.conn_id.clone()).collect();
        for id in ids {
            self.end_host(&id, reason, send_bye);
        }
    }

    // =================== 控制端（viewer） ===================

    fn ctl_idx(&self, conn_id: &str) -> Option<usize> {
        self.controllers.iter().position(|c| c.conn_id == conn_id)
    }

    fn ctl_idx_label(&self, label: &str) -> Option<usize> {
        self.controllers.iter().position(|c| c.label == label)
    }

    /// 主窗口发起连接：生成 connId、创建 viewer 窗口、发 connect。返回 {ok, error?}
    pub fn connect(&mut self, target_id: &str) -> Value {
        let id: String = target_id.chars().filter(|c| !auth::is_js_space(*c)).collect();
        if !crate::store::is_device_id(&id) {
            return json!({"ok": false, "error": pick("设备 ID 应为 9 位数字", "Device ID must be 9 digits")});
        }
        if Some(&id) == self.store.data.device_id.as_ref() {
            return json!({"ok": false, "error": pick("不能远程控制本机", "Cannot remote control this computer")});
        }
        if !self.transport.online() {
            return json!({"ok": false, "error": pick("尚未连接到服务器，请稍后再试", "Not connected to the server yet. Try again later.")});
        }
        if let Some(c) = self.controllers.iter().find(|c| c.peer_id == id && c.state != CState::Ended) {
            let label = c.label.clone();
            self.fx(Effect::FocusViewer { label });
            return json!({"ok": true});
        }
        // 同一设备的会话已断开、窗口还开着（停在「已断开」页）：复用这个窗口重新连接，不再多开一个（TB-3522）
        if let Some(i) = self.controllers.iter().rposition(|c| c.peer_id == id && c.state == CState::Ended && !c.allow_close) {
            let label = self.controllers[i].label.clone();
            if self.controllers[i].loads > 0 {
                // 和「重新连接」一样重载页面，页面加载完由 viewer_page_loaded 换新 connId 发起连接
                self.fx(Effect::ReloadViewer { label: label.clone() });
            } else {
                // 页面还没加载完：直接用新 connId 重新发起，页面加载后照常订阅
                self.restart_controller(i);
            }
            self.fx(Effect::FocusViewer { label });
            return json!({"ok": true});
        }
        let pending = self.controllers.iter().filter(|c| matches!(c.state, CState::Connecting | CState::Auth)).count();
        if pending >= MAX_CONTROLLER_PENDING {
            return json!({"ok": false, "error": pick("同时发起的连接过多，请稍后再试", "Too many connections in progress. Try again later.")});
        }
        let known = self.store.find_device(&id).cloned();
        let conn_id = new_uuid();
        let label = format!("viewer-{conn_id}");
        self.controllers.push(Controller {
            conn_id: conn_id.clone(),
            label: label.clone(),
            peer_id: id.clone(),
            peer_name: known.as_ref().map(|d| d.name.clone()).unwrap_or_default(),
            peer_platform: known.as_ref().map(|d| d.platform.clone()).unwrap_or_default(),
            state: CState::Connecting,
            nonce: None,
            ys: None,
            pake_keys: None,
            key: None,
            auto_tried: false,
            auto_auth: false,
            remember_pw: false,
            pending_pw: None,
            started_at: 0,
            queue: vec![],
            subscribed: false,
            loads: 0,
            allow_close: false,
            close_prompt: false,
            native: NativeState::Off,
            no_native: false,
            relay_full: false,
        });
        self.fx(Effect::OpenViewer {
            label,
            conn_id: conn_id.clone(),
            peer_id: id.clone(),
            title: tr("远程控制 {id}", "Remote control {id}", &[("id", fmt_id(&id).as_str())]),
        });
        self.start_controller_connect(&conn_id);
        json!({"ok": true})
    }

    fn start_controller_connect(&mut self, conn_id: &str) {
        let Some(i) = self.ctl_idx(conn_id) else { return };
        let c = &mut self.controllers[i];
        c.state = CState::Connecting;
        c.nonce = None;
        c.ys = None;
        c.pake_keys = None;
        c.key = None;
        c.auto_tried = false; // 「重新连接」时照样先用保存的密码
        c.auto_auth = false;
        c.pending_pw = None;
        c.started_at = 0;
        let peer = c.peer_id.clone();
        self.fx(Effect::Schedule(CONNECT_TIMEOUT_MS, Timer::ControllerConnect(conn_id.into())));
        if !self.transport.send(&json!({"type": "connect", "targetId": peer, "connId": conn_id})) {
            self.deliver_viewer(conn_id, json!({"kind": "connect-error", "reason": "server-offline"}));
            self.end_controller(conn_id, "server-offline", false);
        }
    }

    /// viewer 页面重新加载（「重新连接」）→ 用新 connId 重新发起
    fn restart_controller(&mut self, i: usize) {
        let old = self.controllers[i].conn_id.clone();
        if self.controllers[i].state != CState::Ended {
            self.send_bye(&old, "reconnect");
        }
        let mut c = self.controllers.remove(i);
        if c.native != NativeState::Off {
            c.native = NativeState::Off;
            self.fx(Effect::NativeStop { label: c.label.clone(), conn_id: old.clone() });
        }
        c.conn_id = new_uuid();
        c.relay_full = false;
        let conn_id = c.conn_id.clone();
        self.controllers.push(c);
        if !self.transport.online() {
            let i = self.controllers.len() - 1;
            self.controllers[i].state = CState::Ended;
            self.deliver_viewer(&conn_id, json!({"kind": "connect-error", "reason": "server-offline"}));
            self.changed();
            return;
        }
        self.start_controller_connect(&conn_id);
        self.changed();
    }

    fn deliver_viewer(&mut self, conn_id: &str, data: Value) {
        let Some(i) = self.ctl_idx(conn_id) else { return };
        let c = &mut self.controllers[i];
        if c.subscribed {
            let label = c.label.clone();
            self.fx(Effect::ViewerSignal { label, data });
        } else if c.queue.len() < MAX_QUEUE {
            c.queue.push(data);
        }
    }

    fn end_controller(&mut self, conn_id: &str, reason: &str, notify: bool) {
        let Some(i) = self.ctl_idx(conn_id) else { return };
        if self.controllers[i].state == CState::Ended {
            return;
        }
        self.controllers[i].state = CState::Ended;
        self.stop_native(i);
        if notify {
            let r = if reason.is_empty() { "closed" } else { reason };
            self.deliver_viewer(conn_id, json!({"kind": "bye", "reason": r}));
        }
        self.changed();
    }

    fn on_connect_error(&mut self, msg: &Value) {
        let conn_id = msg.get("connId").and_then(|v| v.as_str()).unwrap_or("");
        let Some(i) = self.ctl_idx(conn_id) else { return };
        if self.controllers[i].state == CState::Ended {
            return;
        }
        let reason = str_or(msg.get("reason"), 32, "invalid");
        self.deliver_viewer(conn_id, json!({"kind": "connect-error", "reason": reason}));
        self.end_controller(conn_id, &reason, false);
    }

    fn on_controller_signal(&mut self, i: usize, data: &Value) {
        let conn_id = self.controllers[i].conn_id.clone();
        if self.controllers[i].state == CState::Ended {
            return;
        }
        let kind = data.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        match kind {
            "challenge" => {
                let Some(nonce) = data.get("nonce").and_then(|n| n.as_str()) else { return };
                if !(16..=128).contains(&nonce.len()) || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return;
                }
                let c = &mut self.controllers[i];
                if c.state != CState::Connecting && c.state != CState::Auth {
                    return;
                }
                c.nonce = Some(nonce.to_string());
                c.ys = data.get("ys").filter(|v| v.is_object()).cloned();
                c.pake_keys = None;
                if let Some(n) = data.get("hostName").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    c.peer_name = js_slice(n, 64);
                }
                let pf = valid_peer_platform(data.get("hostPlatform"));
                if !pf.is_empty() {
                    c.peer_platform = pf;
                }
                if c.state == CState::Connecting {
                    c.state = CState::Auth;
                }
                // 记住了这台设备的固定密码：第一个 challenge 自动用它认证（每个会话只试一次），viewer 不弹输入框。
                // 对方没开固定密码（ys 里没有 fixed）时不试，免得白白消耗对方的失败次数；保存的密码保留
                let has_fixed = c.ys.as_ref().and_then(|y| y.get("fixed")).is_some_and(|v| v.is_string());
                let try_auto = !c.auto_tried && has_fixed;
                let peer = c.peer_id.clone();
                let auto_pw = if try_auto { self.store.get_device_password(&peer) } else { None };
                let c = &mut self.controllers[i];
                c.auto_auth = auto_pw.is_some();
                if auto_pw.is_some() {
                    c.auto_tried = true;
                }
                let out = json!({
                    "kind": "challenge", "nonce": nonce, "hostName": c.peer_name, "hostPlatform": c.peer_platform,
                    "autoAuth": c.auto_auth,
                });
                self.deliver_viewer(&conn_id, out);
                if let Some(pw) = auto_pw {
                    log::info!("[session] 使用保存的密码自动认证 {conn_id}");
                    self.respond_code(i, &pw, true);
                }
            }
            "auth-result" => {
                let ok = data.get("ok") == Some(&Value::Bool(true));
                let mut out = Map::new();
                out.insert("kind".into(), json!("auth-result"));
                out.insert("ok".into(), json!(ok));
                if !ok {
                    out.insert("reason".into(), json!(str_or(data.get("reason"), 32, "bad-code")));
                    if let Some(r) = data.get("remaining").filter(|r| r.is_number()) {
                        out.insert("remaining".into(), r.clone());
                    }
                    let c = &mut self.controllers[i];
                    c.pake_keys = None;
                    c.pending_pw = None;
                    // 保存的密码不对了（对方改了密码 / 关了固定密码）：清除，viewer 照常弹验证框并提示
                    let was_auto = std::mem::take(&mut c.auto_auth);
                    if was_auto && out.get("reason").and_then(|r| r.as_str()) == Some("bad-code") {
                        let peer = c.peer_id.clone();
                        log::info!("[session] 保存的密码已失效，已清除 {conn_id}");
                        if self.store.clear_device_password(&peer) {
                            self.fx(Effect::Devices);
                        }
                        out.insert("savedInvalid".into(), json!(true));
                    }
                } else {
                    if self.controllers[i].state != CState::Auth {
                        return;
                    }
                    // 被控端必须证明自己也知道验证码（SPAKE2 确认值），否则可能是冒充的被控端
                    let keys = self.controllers[i].pake_keys.take().unwrap_or_default();
                    let via = data.get("via").and_then(|v| v.as_str()).unwrap_or("");
                    let confirm = data.get("confirm").and_then(|v| v.as_str()).unwrap_or("");
                    let Some(key) = auth::viewer_finish(&keys, via, confirm) else {
                        log::warn!("[session] 被控端确认值校验失败，可能遭到中间人攻击 {conn_id}");
                        self.send_bye(&conn_id, "insecure");
                        self.end_controller(&conn_id, "insecure", true);
                        return;
                    };
                    let now = self.now();
                    let c = &mut self.controllers[i];
                    c.key = Some(key);
                    c.state = CState::Active;
                    c.started_at = now;
                    let auto = c.auto_auth;
                    log::info!("[session] 控制端认证通过 {conn_id} via {via}{}", if auto { "（保存的密码）" } else { "" });
                    if !auto {
                        let matched = data.get("matched").map(|m| m.as_str().unwrap_or("?"));
                        let saved = self.remember_password(i, via, matched);
                        out.insert("pwSaved".into(), json!(saved));
                    }
                    out.insert("autoAuth".into(), json!(auto));
                    self.controllers[i].pending_pw = None;
                    self.changed();
                }
                self.deliver_viewer(&conn_id, Value::Object(out));
            }
            "offer" => {
                let c = &self.controllers[i];
                let (CState::Active, Some(key)) = (c.state, c.key) else { return };
                let fmac = data.get("fmac").and_then(|v| v.as_str()).unwrap_or("");
                if !auth::verify_fingerprint_mac(&key, "offer", sdp_text(data.get("sdp")), fmac) {
                    log::warn!("[session] offer 的 DTLS 指纹校验失败，可能遭到中间人攻击 {conn_id}");
                    self.send_bye(&conn_id, "insecure");
                    self.end_controller(&conn_id, "insecure", true);
                    return;
                }
                let sdp = data.get("sdp").cloned().unwrap_or(Value::Null);
                // rebind：被控端判断是网络中断，要求控制端 ICE 重启时重新绑定网卡（切网后旧网卡的套接字已失效）；
                // 只在为真时带上，老格式不变
                let mut msg = json!({"kind": "offer", "sdp": sdp.clone()});
                if data.get("rebind").and_then(|v| v.as_bool()) == Some(true) {
                    msg["rebind"] = json!(true);
                }
                let c = &mut self.controllers[i];
                if self.native_viewer && !c.no_native && c.native == NativeState::Off {
                    c.native = NativeState::Pending { offer: sdp.clone(), ice: vec![] };
                    let label = c.label.clone();
                    let relay_full = c.relay_full;
                    let ice_servers = self.ice_for(relay_full);
                    self.fx(Effect::NativeOffer { label, conn_id, sdp: sdp_text(Some(&sdp)).to_string(), ice_servers });
                    return;
                }
                // 连接中途被控端重启 ICE（网络断了重连、从中转切回直连）会再发 offer：原生控制端在跑就交给它回 answer；
                // 还在等原生结果时换掉存着的 offer（之前的候选属于旧的 ICE 凭据，一并丢掉）
                match &mut c.native {
                    NativeState::Active => {
                        let label = c.label.clone();
                        log::info!("[session] 被控端重新协商网络（ICE 重启） {conn_id}");
                        self.fx(Effect::NativeSignal { label, data: msg });
                        return;
                    }
                    NativeState::Pending { offer, ice } => {
                        *offer = sdp;
                        ice.clear();
                        return;
                    }
                    NativeState::Off => {}
                }
                self.deliver_viewer(&conn_id, msg);
            }
            _ => {
                // 其余消息（ice / hangup / toast 等）只在认证通过后转给 viewer
                if self.controllers[i].state != CState::Active {
                    return;
                }
                // 原生控制端：对方的 ice 给 Rust（结果出来之前先存着）；其余照常给页面
                if kind == "ice" {
                    match &mut self.controllers[i].native {
                        NativeState::Pending { ice, .. } => {
                            if ice.len() < MAX_QUEUE {
                                ice.push(data.clone());
                            }
                            return;
                        }
                        NativeState::Active => {
                            let label = self.controllers[i].label.clone();
                            self.fx(Effect::NativeSignal { label, data: data.clone() });
                            return;
                        }
                        NativeState::Off => {}
                    }
                }
                self.deliver_viewer(&conn_id, data.clone());
            }
        }
    }

    // ---- viewer 窗口 / IPC（按窗口 label 找会话） ----

    pub fn viewer_get_session(&self, label: &str) -> Option<Value> {
        let c = self.controller_by_label(label)?;
        Some(json!({
            "connId": c.conn_id,
            "peerId": c.peer_id,
            "peerName": c.peer_name,
            "peerPlatform": c.peer_platform,
            "iceServers": self.ice_for(c.relay_full),
            "relayFull": c.relay_full,
            "defaultQuality": self.store.data.default_quality,
        }))
    }

    pub fn viewer_subscribe(&mut self, label: &str) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        let c = &mut self.controllers[i];
        c.subscribed = true;
        let q = std::mem::take(&mut c.queue);
        let conn_id = c.conn_id.clone();
        for d in q {
            self.deliver_viewer(&conn_id, d);
        }
    }

    /// 手动提交验证码；remember = 勾了「记住密码」（认证成功且对方确认是固定密码时才保存）
    pub fn viewer_submit_code(&mut self, label: &str, code: &str, remember: bool) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        let c = &mut self.controllers[i];
        if c.state != CState::Auth || c.nonce.is_none() {
            return;
        }
        c.auto_auth = false;
        c.remember_pw = remember;
        c.pending_pw = remember.then(|| code.to_string());
        self.respond_code(i, code, false);
    }

    /// 手动输入验证码认证成功后：勾了「记住密码」且这次匹配的是固定密码 → 加密保存；没勾 → 清除以前保存的。返回是否保存了
    fn remember_password(&mut self, i: usize, via: &str, matched: Option<&str>) -> bool {
        let c = &mut self.controllers[i];
        let pending = c.pending_pw.take();
        let peer = c.peer_id.clone();
        let (name, platform) = (c.peer_name.clone(), c.peer_platform.clone());
        let conn_id = c.conn_id.clone();
        match auth::remember_decision(c.remember_pw, via, matched) {
            auth::Remember::Clear => {
                if self.store.clear_device_password(&peer) {
                    self.fx(Effect::Devices);
                }
                false
            }
            auth::Remember::Keep => false,
            auth::Remember::Save => {
                let Some(pw) = pending else { return false };
                // 第一次连接时设备还不在历史里（viewer 收到 ok 后才 remember），先记上
                if self.store.find_device(&peer).is_none() {
                    let now = self.now() as f64;
                    self.store.upsert_device(&peer, &name, &platform, now);
                }
                let ok = self.store.set_device_password(&peer, &pw);
                log::info!("[session] {} {conn_id}", if ok { "已保存对方的固定密码（系统加密）" } else { "系统加密不可用，不保存密码" });
                if ok {
                    self.fx(Effect::Devices);
                }
                ok
            }
        }
    }

    /// 用 code 回应当前 challenge；fixed_only = 用保存的密码自动认证（只回应 fixed 份额，不拿它去碰临时码）
    fn respond_code(&mut self, i: usize, code: &str, fixed_only: bool) {
        let c = &self.controllers[i];
        let (CState::Auth, Some(nonce)) = (c.state, c.nonce.clone()) else { return };
        let ctx = auth::Ctx { nonce, host_id: c.peer_id.clone(), viewer_id: self.device_id() };
        let ys = c.ys.clone().unwrap_or(Value::Null);
        let r = auth::viewer_respond(
            |t| if fixed_only && t != VerifyType::Fixed { None } else { ys.get(t.as_str()).and_then(|v| v.as_str()) },
            code,
            &ctx,
        );
        let conn_id = c.conn_id.clone();
        let c = &mut self.controllers[i];
        c.nonce = None; // 每个 challenge 只提交一次，失败后被控端会发新的
        let (mut xs, mut tags) = (Map::new(), Map::new());
        if let Some(r) = &r {
            for (t, v) in &r.xs {
                xs.insert(t.as_str().into(), json!(v));
            }
            for (t, v) in &r.tags {
                tags.insert(t.as_str().into(), json!(v));
            }
        }
        // 对方没有可用的验证方式时也发一次空的 auth，让对方按失败处理并提示
        c.pake_keys = r.map(|r| r.keys);
        self.send_signal(&conn_id, json!({"kind": "auth", "xs": xs, "tags": tags}));
    }

    pub fn viewer_send_signal(&mut self, label: &str, data: &Value) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        let kind = data.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        // 连上后报告是否走中转：不发给对方，转告服务器（服务器只统计走中转的会话，满了以后新连接只试直连）
        if kind == "relay" {
            if self.controllers[i].state == CState::Active {
                let on = data.get("on") == Some(&Value::Bool(true));
                self.transport.send(&json!({"type": "session-relay", "connId": self.controllers[i].conn_id, "on": on}));
            }
            return;
        }
        // 原生控制端时 answer / ice 只能由 Rust 发（页面里的 NativePeer 垫片不产生真实 SDP）
        if self.controllers[i].native != NativeState::Off && (kind == "answer" || kind == "ice") {
            return;
        }
        self.send_from_viewer(i, data);
    }

    /// 这个窗口当前的连接是不是 conn_id、而且正等着原生会话的结果
    pub fn native_pending(&self, label: &str, conn_id: &str) -> bool {
        self.ctl_idx_label(label)
            .is_some_and(|i| self.controllers[i].conn_id == conn_id && matches!(self.controllers[i].native, NativeState::Pending { .. }))
    }

    /// 原生控制端会话发出的信令（answer / ice）：与页面发出的一样加 fmac、只在认证通过后发送
    pub fn native_send_signal(&mut self, label: &str, conn_id: &str, data: &Value) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        if self.controllers[i].conn_id != conn_id || self.controllers[i].native == NativeState::Off {
            return;
        }
        self.send_from_viewer(i, data);
    }

    /// 原生控制端建立的结果：成功则告诉页面用 NativePeer 垫片（不含 SDP 的 offer），失败则把原 offer 交给页面走 WebView 播放
    pub fn native_result(&mut self, label: &str, conn_id: &str, ok: bool, reason: &str) {
        let stop = Effect::NativeStop { label: label.to_string(), conn_id: conn_id.to_string() };
        let Some(i) = self.ctl_idx_label(label) else {
            if ok {
                self.fx(stop);
            }
            return;
        };
        // 先核对是不是这个窗口当前的连接：旧连接的结果晚到时不能动新连接的状态（新连接可能正 Pending，offer 和 ice 都在里面）
        let c = &mut self.controllers[i];
        if c.conn_id != conn_id || !matches!(c.native, NativeState::Pending { .. }) {
            if ok {
                self.fx(stop);
            }
            return;
        }
        let NativeState::Pending { offer, ice } = std::mem::replace(&mut c.native, NativeState::Off) else { return };
        if c.state != CState::Active {
            if ok {
                self.fx(stop);
            }
            return;
        }
        let conn_id = c.conn_id.clone();
        if ok {
            c.native = NativeState::Active;
            log::info!("[session] 原生控制端已接管画面 {conn_id}");
            self.deliver_viewer(&conn_id, json!({"kind": "offer", "native": true}));
            for data in ice {
                self.fx(Effect::NativeSignal { label: label.to_string(), data });
            }
        } else {
            log::warn!("[session] 原生控制端不可用（{reason}），改用 WebView 播放 {conn_id}");
            self.deliver_viewer(&conn_id, json!({"kind": "offer", "sdp": offer}));
            for data in ice {
                self.deliver_viewer(&conn_id, data);
            }
        }
    }

    /// 原生控制端运行中出错（解码器反复失败等）：结束本次连接，本窗口之后的连接改用 WebView 播放。
    /// 连接已建立后没法无缝切换（页面需要重新协商，而重新连接要重新输入验证码），所以如实告诉用户并请他重新连接。
    pub fn native_failed(&mut self, label: &str, conn_id: &str, detail: &str) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        if self.controllers[i].conn_id != conn_id {
            return;
        }
        self.controllers[i].no_native = true;
        if self.controllers[i].state == CState::Ended {
            self.stop_native(i);
            return;
        }
        log::error!("[session] 原生控制端出错，结束连接 {conn_id}：{detail}");
        self.send_bye(conn_id, "viewer-error");
        self.end_controller(conn_id, native_failed_reason(), true);
    }

    fn stop_native(&mut self, i: usize) {
        if self.controllers[i].native != NativeState::Off {
            self.controllers[i].native = NativeState::Off;
            let label = self.controllers[i].label.clone();
            let conn_id = self.controllers[i].conn_id.clone();
            self.fx(Effect::NativeStop { label, conn_id });
        }
    }

    fn send_from_viewer(&mut self, i: usize, data: &Value) {
        let c = &self.controllers[i];
        if c.state == CState::Ended || !valid_outgoing(data, &VIEWER_KINDS) {
            return;
        }
        let kind = data["kind"].as_str().unwrap_or("");
        let out = if kind == "answer" {
            let (CState::Active, Some(key)) = (c.state, c.key) else { return };
            let Some(fmac) = auth::fingerprint_mac(&key, "answer", sdp_text(data.get("sdp"))) else { return };
            json!({"kind": "answer", "sdp": data.get("sdp").cloned().unwrap_or(Value::Null), "fmac": fmac})
        } else if kind != "hangup" && c.state != CState::Active {
            return;
        } else {
            data.clone()
        };
        let conn_id = c.conn_id.clone();
        self.send_signal(&conn_id, out);
    }

    /// viewer 自己判定会话结束（ICE 失败、超时等）：通知对方并结束，窗口保留以便「重新连接」
    pub fn viewer_ended(&mut self, label: &str, reason: &str) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        if self.controllers[i].state == CState::Ended {
            return;
        }
        let conn_id = self.controllers[i].conn_id.clone();
        self.send_bye(&conn_id, reason);
        self.end_controller(&conn_id, reason, false);
    }

    pub fn viewer_close(&mut self, label: &str, reason: &str) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        self.controllers[i].allow_close = true;
        if self.controllers[i].state != CState::Ended {
            let conn_id = self.controllers[i].conn_id.clone();
            self.send_bye(&conn_id, reason);
            self.end_controller(&conn_id, reason, false);
        }
        self.fx(Effect::CloseViewerWindow { label: label.into() });
    }

    pub fn viewer_remember(&mut self, label: &str, dev: &Value) {
        let Some(c) = self.controller_by_label(label) else { return };
        let id = dev.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id != c.peer_id {
            return;
        }
        let name = dev.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or(c.peer_name.clone());
        let mut platform = valid_peer_platform(dev.get("platform"));
        if platform.is_empty() {
            platform = c.peer_platform.clone();
        }
        let now = self.now() as f64;
        self.store.upsert_device(id, &name, &platform, now);
        self.fx(Effect::Devices);
    }

    /// 窗口开始加载（首次加载保留排队消息，重载时丢弃旧会话消息）
    pub fn viewer_page_load_started(&mut self, label: &str) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        let c = &mut self.controllers[i];
        c.subscribed = false;
        if c.loads > 0 {
            c.queue.clear();
        }
    }

    /// 页面加载完成：第二次及以后视为「重新连接」
    pub fn viewer_page_loaded(&mut self, label: &str) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        self.controllers[i].loads += 1;
        if self.controllers[i].loads > 1 {
            self.restart_controller(i);
        }
    }

    /// 用户点窗口关闭按钮：返回 true 表示阻止关闭（远控进行中先确认）
    pub fn viewer_close_requested(&mut self, label: &str) -> bool {
        let Some(i) = self.ctl_idx_label(label) else { return false };
        let c = &mut self.controllers[i];
        if c.state != CState::Active || c.allow_close {
            return false;
        }
        if !c.close_prompt {
            c.close_prompt = true;
            let who = peer_label(&c.peer_name, &fmt_id(&c.peer_id));
            let detail = if self.opts.platform == "win" {
                pick(
                    "Alt+F4 等系统快捷键会作用在本机窗口；要关闭对方的窗口，请用工具栏「快捷键」菜单发送。",
                    "System shortcuts such as Alt+F4 act on this computer's windows. To close a window on the other side, use the Shortcuts menu on the toolbar.",
                )
                .to_string()
            } else {
                String::new()
            };
            let message = tr("要断开与 {who} 的远程控制吗？", "Disconnect remote control with {who}?", &[("who", who.as_str())]);
            self.fx(Effect::AskViewerClose { label: label.into(), message, detail });
        }
        true
    }

    pub fn viewer_close_prompt_result(&mut self, label: &str, disconnect: bool) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        self.controllers[i].close_prompt = false;
        if disconnect {
            self.viewer_close(label, "user");
        }
    }

    /// 窗口已销毁
    pub fn viewer_window_closed(&mut self, label: &str) {
        let Some(i) = self.ctl_idx_label(label) else { return };
        let conn_id = self.controllers[i].conn_id.clone();
        if self.controllers[i].state != CState::Ended {
            self.send_bye(&conn_id, "closed");
        }
        self.stop_native(i);
        self.controllers.remove(i);
        self.changed();
    }

    // =================== 被控端（host） ===================

    fn host_idx(&self, conn_id: &str) -> Option<usize> {
        self.hosts.iter().position(|h| h.conn_id == conn_id)
    }

    fn reject_incoming(&mut self, conn_id: &str, reason: &str) {
        self.send_signal(conn_id, json!({"kind": "auth-result", "ok": false, "reason": reason}));
        self.send_bye(conn_id, reason);
    }

    fn on_incoming(&mut self, msg: &Value) {
        let Some(conn_id) = msg.get("connId").and_then(|v| v.as_str()) else { return };
        if conn_id.is_empty() || js_len(conn_id) > 128 {
            return;
        }
        let Some(from) = msg.get("from").and_then(|v| v.as_str()) else { return };
        if !crate::store::is_device_id(from) {
            return;
        }
        if self.host_idx(conn_id).is_some() || self.ctl_idx(conn_id).is_some() {
            return;
        }
        if !self.store.data.allow_remote {
            self.reject_incoming(conn_id, "disabled");
            return;
        }
        if self.is_locked(from) {
            self.reject_incoming(conn_id, "locked");
            return;
        }
        if self.host_count(&[HState::Active]) >= MAX_HOST_SESSIONS {
            self.reject_incoming(conn_id, "busy");
            return;
        }
        // 同一控制端最多 MAX_PENDING_PER_PEER 个待验证会话：再来新的就结束它最早的那个
        let same: Vec<String> =
            self.hosts.iter().filter(|x| x.peer_id == from && x.state == HState::Challenge).map(|x| x.conn_id.clone()).collect();
        if same.len() >= MAX_PENDING_PER_PEER {
            self.evict_pending(&same[0]);
        }
        // 总名额满时淘汰最早的、还没提交过验证码的会话，而不是拒绝新来的
        if self.host_count(&[HState::Challenge, HState::Confirming]) >= MAX_HOST_PENDING {
            let victim = self.hosts.iter().find(|x| x.state == HState::Challenge && x.attempts == 0).map(|x| x.conn_id.clone());
            match victim {
                None => {
                    self.reject_incoming(conn_id, "busy");
                    return;
                }
                Some(v) => self.evict_pending(&v),
            }
        }
        self.hosts.push(Host {
            conn_id: conn_id.into(),
            peer_id: from.into(),
            peer_name: str_or(msg.get("fromName"), 64, ""),
            peer_platform: valid_peer_platform(msg.get("fromPlatform")),
            state: HState::Challenge,
            nonce: None,
            pake: None,
            key: None,
            attempts: 0,
            started_at: 0,
            ready: false,
            confirm_seq: 0,
            pending: None,
            relay_full: msg.get("relayFull") == Some(&Value::Bool(true)),
        });
        log::info!("[session] 收到连接请求 {conn_id} 来自 {}", fmt_id(from));
        self.fx(Effect::Schedule(AUTH_TIMEOUT_MS, Timer::HostAuth(conn_id.into())));
        self.send_challenge(conn_id);
    }

    fn evict_pending(&mut self, conn_id: &str) {
        self.send_signal(conn_id, json!({"kind": "auth-result", "ok": false, "reason": "busy"}));
        self.end_host(conn_id, "busy", true);
    }

    /// 当前可用的验证码
    fn candidate_codes(&self) -> Vec<(VerifyType, String)> {
        let mode = self.store.data.verify_mode.as_str();
        let mut list = vec![];
        if mode == "temp" || mode == "both" {
            let t = &self.store.data.temp_code;
            if !t.is_empty() {
                list.push((VerifyType::Temp, t.clone()));
            }
        }
        if mode == "fixed" || mode == "both" {
            let pw = self.store.get_fixed_password();
            if !pw.is_empty() {
                list.push((VerifyType::Fixed, pw));
            }
        }
        list
    }

    fn send_challenge(&mut self, conn_id: &str) {
        let Some(i) = self.host_idx(conn_id) else { return };
        let nonce = auth::new_nonce();
        let hs = auth::host_start(&self.candidate_codes());
        let h = &mut self.hosts[i];
        h.nonce = Some(nonce.clone());
        h.pake = Some(hs.secrets);
        let mut ys = Map::new();
        for (t, y) in hs.ys {
            ys.insert(t.as_str().into(), json!(y));
        }
        let msg = json!({
            "kind": "challenge",
            "nonce": nonce,
            "ys": ys,
            "hostName": self.store.data.device_name,
            "hostPlatform": self.opts.platform,
        });
        self.send_signal(conn_id, msg);
    }

    fn is_locked(&mut self, peer_id: &str) -> bool {
        let now = self.now();
        if self.global_lock_until > now {
            return true;
        }
        match self.locks.get(peer_id).copied() {
            Some(until) if until > now => true,
            Some(_) => {
                self.locks.remove(peer_id);
                false
            }
            None => false,
        }
    }

    /// 记录一次失败；返回 Some("peer" | "global") 表示触发了锁定
    fn record_failure(&mut self, peer_id: &str) -> Option<&'static str> {
        let now = self.now();
        let mut list: Vec<u64> = self.failures.get(peer_id).cloned().unwrap_or_default();
        // 系统时间被往回调时 t 可能大于 now：saturating_sub 视为「刚刚失败」，不会因减法溢出 panic 或提前清掉计数
        list.retain(|t| now.saturating_sub(*t) < FAIL_WINDOW_MS);
        list.push(now);
        let n = list.len();
        self.failures.insert(peer_id.into(), list);
        self.global_failures.retain(|t| now.saturating_sub(*t) < FAIL_WINDOW_MS);
        self.global_failures.push(now);
        if self.global_failures.len() >= GLOBAL_FAIL_LIMIT {
            self.global_failures.clear();
            self.global_lock_until = now + GLOBAL_LOCK_MS;
            log::warn!("[session] 验证失败次数过多，暂停接受远程连接 10 分钟");
            self.fx(Effect::Schedule(GLOBAL_LOCK_MS + 500, Timer::GlobalLock));
            self.lock_out(None);
            self.changed();
            return Some("global");
        }
        if n >= FAIL_LIMIT {
            self.locks.insert(peer_id.into(), now + LOCK_MS);
            self.failures.remove(peer_id);
            self.lock_out(Some(peer_id));
            return Some("peer");
        }
        None
    }

    /// 锁定后结束对应（None 为全部）还在验证中的会话
    fn lock_out(&mut self, peer_id: Option<&str>) {
        let ids: Vec<String> = self
            .hosts
            .iter()
            .filter(|x| matches!(x.state, HState::Challenge | HState::Confirming))
            .filter(|x| peer_id.map(|p| x.peer_id == p).unwrap_or(true))
            .map(|x| x.conn_id.clone())
            .collect();
        for id in ids {
            self.send_signal(&id, json!({"kind": "auth-result", "ok": false, "reason": "locked"}));
            self.end_host(&id, "locked", true);
        }
    }

    fn host_fail(&mut self, conn_id: &str, reason: &'static str) {
        self.send_signal(conn_id, json!({"kind": "auth-result", "ok": false, "reason": reason}));
        self.end_host(conn_id, reason, true);
    }

    fn on_host_auth(&mut self, conn_id: &str, data: &Value) {
        let Some(i) = self.host_idx(conn_id) else { return };
        if self.hosts[i].state != HState::Challenge {
            return;
        }
        let (Some(xs), Some(tags)) = (data.get("xs").filter(|v| v.is_object()), data.get("tags").filter(|v| v.is_object())) else {
            return;
        };
        let h = &mut self.hosts[i];
        let (Some(nonce), Some(pake)) = (h.nonce.take(), h.pake.take()) else { return };
        h.attempts += 1;
        let attempts = h.attempts;
        let peer_id = h.peer_id.clone();

        if !self.store.data.allow_remote {
            return self.host_fail(conn_id, "disabled");
        }
        if self.is_locked(&peer_id) {
            return self.host_fail(conn_id, "locked");
        }
        let ctx = auth::Ctx { nonce, host_id: self.device_id(), viewer_id: peer_id.clone() };
        let mut result = auth::host_verify(
            &pake,
            |t| xs.get(t.as_str()).and_then(|v| v.as_str()),
            |t| tags.get(t.as_str()).and_then(|v| v.as_str()),
            &ctx,
        );
        // 发出 challenge 之后验证码被刷新或验证方式被修改：旧码作废
        if let Some(r) = &result {
            if !self.candidate_codes().iter().any(|(t, c)| *t == r.t && *c == r.code) {
                result = None;
            }
        }
        let Some(result) = result else {
            if self.record_failure(&peer_id).is_some() {
                if let Some(i) = self.host_idx(conn_id) {
                    if self.hosts[i].state != HState::Ended {
                        self.host_fail(conn_id, "locked");
                    }
                }
                return;
            }
            let remaining = MAX_ATTEMPTS_PER_CONN.saturating_sub(attempts);
            log::info!("[session] 验证码错误 {conn_id} 剩余 {remaining} 次");
            self.send_signal(conn_id, json!({"kind": "auth-result", "ok": false, "reason": "bad-code", "remaining": remaining}));
            if remaining == 0 {
                self.end_host(conn_id, "too-many", true);
                return;
            }
            self.send_challenge(conn_id);
            return;
        };

        self.failures.remove(&peer_id);
        if self.host_count(&[HState::Active]) >= MAX_HOST_SESSIONS {
            return self.host_fail(conn_id, "busy");
        }
        if self.store.data.require_confirm && !self.opts.auto_accept {
            let Some(i) = self.host_idx(conn_id) else { return };
            let h = &mut self.hosts[i];
            h.state = HState::Confirming;
            h.confirm_seq += 1;
            h.pending = Some(result);
            let seq = h.confirm_seq;
            let who = if h.peer_name.is_empty() {
                tr("设备 {id}", "Device {id}", &[("id", fmt_id(&h.peer_id).as_str())])
            } else {
                tr("设备 {id}（{name}）", "Device {id} ({name})", &[("id", fmt_id(&h.peer_id).as_str()), ("name", h.peer_name.as_str())])
            };
            self.fx(Effect::AskConfirm {
                conn_id: conn_id.into(),
                seq,
                title: pick("远程控制请求", "Remote control request").into(),
                message: tr(
                    "{who} 请求远程控制本机，是否允许？",
                    "{who} wants to remote control this computer. Allow?",
                    &[("who", who.as_str())],
                ),
                detail: pick("30 秒内未响应将自动拒绝。", "No response within 30 seconds will be denied automatically.").into(),
            });
            self.fx(Effect::Schedule(CONFIRM_TIMEOUT_MS, Timer::Confirm(conn_id.into(), seq)));
            return;
        }
        self.activate_host(conn_id, result);
    }

    /// requireConfirm 的结果（用户点击或 30 秒超时）
    pub fn confirm_result(&mut self, conn_id: &str, seq: u64, allowed: bool) {
        let Some(i) = self.host_idx(conn_id) else { return };
        let h = &mut self.hosts[i];
        if h.state != HState::Confirming || h.confirm_seq != seq {
            return; // 等待期间会话已结束
        }
        let pending = h.pending.take();
        if !allowed {
            h.state = HState::Challenge;
            return self.host_fail(conn_id, "rejected");
        }
        if !self.store.data.allow_remote {
            return self.host_fail(conn_id, "disabled");
        }
        if self.host_count(&[HState::Active]) >= MAX_HOST_SESSIONS {
            return self.host_fail(conn_id, "busy");
        }
        if let Some(r) = pending {
            self.activate_host(conn_id, r);
        }
    }

    fn activate_host(&mut self, conn_id: &str, result: auth::HostVerified) {
        let Some(i) = self.host_idx(conn_id) else { return };
        let now = self.now();
        let h = &mut self.hosts[i];
        h.state = HState::Active;
        h.key = Some(result.key);
        h.started_at = now;
        let (peer_id, peer_platform, relay_full) = (h.peer_id.clone(), h.peer_platform.clone(), h.relay_full);
        self.send_signal(
            conn_id,
            // matched：这次匹配的是固定密码还是临时验证码（控制端只记住固定密码，见 docs/protocol.md）；与 via 相同
            json!({"kind": "auth-result", "ok": true, "via": result.t.as_str(), "matched": result.t.as_str(), "confirm": auth::host_confirm(&result.key)}),
        );
        // 告诉服务器会话已建立（不再计入控制端「未完成会话」上限；信令短暂掉线时保留）
        self.transport.send(&json!({"type": "session-active", "connId": conn_id}));
        log::info!("[session] 被控会话已建立 {conn_id} 来自 {} via {}", fmt_id(&peer_id), result.t.as_str());
        self.fx(Effect::HostStart {
            conn_id: conn_id.into(),
            peer_id,
            peer_platform,
            ice_servers: self.ice_for(relay_full),
            quality: self.store.data.default_quality.clone(),
        });
        self.changed();
    }

    fn deliver_host(&mut self, conn_id: &str, data: Value) {
        self.fx(Effect::HostSignal { conn_id: conn_id.into(), data });
    }

    fn on_host_signal(&mut self, i: usize, data: &Value) {
        let conn_id = self.hosts[i].conn_id.clone();
        let kind = data.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        if kind == "auth" {
            self.on_host_auth(&conn_id, data);
            return;
        }
        let st = self.hosts[i].state;
        if kind == "hangup" && st != HState::Active {
            // 控制端在验证阶段放弃：立即释放待验证名额
            let mut r = str_or(data.get("reason"), 64, "peer-closed");
            if r.is_empty() {
                r = "peer-closed".into();
            }
            self.end_host(&conn_id, &r, true);
            return;
        }
        if st != HState::Active || RESERVED_KINDS.contains(&kind) {
            return;
        }
        let out = if kind == "answer" {
            let fmac = data.get("fmac").and_then(|v| v.as_str()).unwrap_or("");
            let ok =
                self.hosts[i].key.map(|k| auth::verify_fingerprint_mac(&k, "answer", sdp_text(data.get("sdp")), fmac)).unwrap_or(false);
            if !ok {
                log::warn!("[session] answer 的 DTLS 指纹校验失败，可能遭到中间人攻击 {conn_id}");
                self.end_host(&conn_id, "insecure", true);
                return;
            }
            json!({"kind": "answer", "sdp": data.get("sdp").cloned().unwrap_or(Value::Null)})
        } else if kind == "offer" {
            return; // 被控端不接受 offer
        } else {
            data.clone()
        };
        self.deliver_host(&conn_id, out);
    }

    pub fn end_host(&mut self, conn_id: &str, reason: &str, send_bye: bool) {
        let Some(i) = self.host_idx(conn_id) else { return };
        if self.hosts[i].state == HState::Ended {
            return;
        }
        let was_active = self.hosts[i].state == HState::Active;
        let confirming = self.hosts[i].state == HState::Confirming;
        self.hosts[i].state = HState::Ended;
        if confirming {
            self.fx(Effect::CancelConfirm { conn_id: conn_id.into() });
        }
        if send_bye {
            self.send_bye(conn_id, reason);
        }
        if was_active {
            self.fx(Effect::HostStop { conn_id: conn_id.into() });
        }
        self.hosts.remove(i);
        if was_active && self.store.data.refresh_after_session {
            self.store.refresh_temp_code();
        }
        self.update_overlay();
        self.changed();
        log::info!("[session] 被控会话结束 {conn_id} {reason}");
    }

    // ---- 被控端原生管线回调 ----

    pub fn host_get_session(&self, conn_id: &str) -> Option<Value> {
        let h = self.host(conn_id)?;
        Some(json!({
            "connId": h.conn_id,
            "peerId": h.peer_id,
            "peerName": h.peer_name,
            "peerPlatform": h.peer_platform,
            "iceServers": self.ice_for(h.relay_full),
            "quality": self.store.data.default_quality,
        }))
    }

    /// 管线发出的 signal（offer 由这里附 fmac）
    pub fn host_send_signal(&mut self, conn_id: &str, data: &Value) {
        let Some(i) = self.host_idx(conn_id) else { return };
        // 被控端也报告是否走中转（对方是旧版控制端时服务器也能统计到）
        if data.get("kind").and_then(|k| k.as_str()) == Some("relay") {
            if self.hosts[i].state == HState::Active {
                let on = data.get("on") == Some(&Value::Bool(true));
                self.transport.send(&json!({"type": "session-relay", "connId": conn_id, "on": on}));
            }
            return;
        }
        if self.hosts[i].state != HState::Active || !valid_outgoing(data, &HOST_KINDS) {
            return;
        }
        let out = if data["kind"] == "offer" {
            // 用会话密钥给本端 DTLS 指纹做 MAC，控制端校验后才会接受这个 offer
            let fmac = self.hosts[i].key.and_then(|k| auth::fingerprint_mac(&k, "offer", sdp_text(data.get("sdp"))));
            let Some(fmac) = fmac else {
                log::warn!("[session] offer 缺少 DTLS 指纹，已拒绝发送 {conn_id}");
                self.end_host(conn_id, "insecure", true);
                return;
            };
            let mut out = json!({"kind": "offer", "sdp": data.get("sdp").cloned().unwrap_or(Value::Null), "fmac": fmac});
            // ICE 重启时要求控制端重新绑定网卡（见 ppdesk-host 的 restart_ice）
            if data.get("rebind") == Some(&Value::Bool(true)) {
                out["rebind"] = json!(true);
            }
            out
        } else {
            data.clone()
        };
        self.send_signal(conn_id, out);
    }

    pub fn host_session_ready(&mut self, conn_id: &str) {
        let Some(i) = self.host_idx(conn_id) else { return };
        if self.hosts[i].state != HState::Active {
            return;
        }
        self.hosts[i].ready = true;
        self.update_overlay();
    }

    pub fn host_close(&mut self, conn_id: &str, reason: &str) {
        self.end_host(conn_id, if reason.is_empty() { "host-closed" } else { reason }, true);
    }

    // =================== 悬浮条 ===================

    pub fn get_overlay_sessions(&self) -> Vec<Value> {
        self.hosts
            .iter()
            .filter(|h| h.state == HState::Active && h.ready)
            .map(|h| json!({"connId": h.conn_id, "peerId": h.peer_id, "peerName": h.peer_name, "peerPlatform": h.peer_platform, "startedAt": h.started_at}))
            .collect()
    }

    pub fn overlay_disconnect(&mut self, target: &str) {
        if target == "all" {
            let ids: Vec<String> = self.hosts.iter().filter(|h| h.state == HState::Active).map(|h| h.conn_id.clone()).collect();
            for id in ids {
                self.end_host(&id, "host-disconnected", true);
            }
            return;
        }
        self.end_host(target, "host-disconnected", true);
    }

    fn update_overlay(&mut self) {
        let list = self.get_overlay_sessions();
        self.fx(Effect::Overlay(list));
    }

    // =================== 计时器 ===================

    pub fn on_timer(&mut self, t: &Timer) {
        match t {
            Timer::ControllerConnect(id) => {
                if self.ctl_idx(id).map(|i| self.controllers[i].state == CState::Connecting).unwrap_or(false) {
                    self.send_bye(id, "timeout");
                    self.deliver_viewer(id, json!({"kind": "connect-error", "reason": "timeout"}));
                    self.end_controller(id, "timeout", false);
                }
            }
            Timer::HostAuth(id) => {
                if self.host(id).map(|h| matches!(h.state, HState::Challenge | HState::Confirming)).unwrap_or(false) {
                    self.end_host(id, "timeout", true);
                }
            }
            Timer::Confirm(id, seq) => self.confirm_result(id, *seq, false),
            Timer::GlobalLock => self.changed(),
        }
    }

    // =================== 路由 ===================

    fn on_signal(&mut self, msg: &Value) {
        let Some(data) = msg.get("data").filter(|d| d.is_object()) else { return };
        if !data.get("kind").map(|k| k.is_string()).unwrap_or(false) {
            return;
        }
        let conn_id = msg.get("connId").and_then(|v| v.as_str()).unwrap_or("");
        let from = msg.get("from").cloned().unwrap_or(Value::Null);
        let from_ok = |peer: &str| !is_truthy(&from) || from.as_str() == Some(peer);
        if let Some(i) = self.ctl_idx(conn_id) {
            if from_ok(&self.controllers[i].peer_id) {
                self.on_controller_signal(i, data);
            }
            return;
        }
        if let Some(i) = self.host_idx(conn_id) {
            if from_ok(&self.hosts[i].peer_id) {
                self.on_host_signal(i, data);
            }
        }
    }

    fn on_bye(&mut self, msg: &Value) {
        let mut reason = str_or(msg.get("reason"), 64, "peer-closed");
        if reason.is_empty() {
            reason = "peer-closed".into();
        }
        let conn_id = msg.get("connId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if self.ctl_idx(&conn_id).is_some() {
            self.end_controller(&conn_id, &reason, true);
            return;
        }
        if self.host_idx(&conn_id).is_some() {
            self.end_host(&conn_id, &reason, false);
        }
    }

    // =================== 历史设备 / presence ===================

    /// 发一次 presence 查询；没有历史设备或离线时返回 false
    pub fn poll_presence(&mut self) -> bool {
        let ids: Vec<&String> = self.store.data.devices.iter().map(|d| &d.id).take(200).collect();
        if ids.is_empty() || !self.transport.online() {
            return false;
        }
        self.transport.send(&json!({"type": "presence", "ids": ids}))
    }

    fn on_presence(&mut self, msg: &Value) {
        let Some(online) = msg.get("online").and_then(|v| v.as_object()) else { return };
        for (id, v) in online {
            if crate::store::is_device_id(id) {
                self.presence.insert(id.clone(), *v == Value::Bool(true));
            }
        }
        self.fx(Effect::Devices);
    }

    pub fn devices_with_presence(&self) -> Vec<Value> {
        let online = self.transport.online();
        self.store
            .data
            .devices
            .iter()
            .map(|d| {
                let mut v = d.to_ui_json();
                let p = if online { self.presence.get(&d.id).map(|b| json!(b)).unwrap_or(Value::Null) } else { Value::Null };
                v["online"] = p;
                v
            })
            .collect()
    }
}

/// 去掉 TURN（中转）服务器只留 STUN（与 rtc-common.js withoutTurn 相同）：服务器中转会话已满时这次连接只试直连
pub fn without_turn(list: &Value) -> Value {
    let Some(arr) = list.as_array() else { return list.clone() };
    let is_turn = |u: &Value| {
        u.as_str().is_some_and(|u| {
            let l = u.to_ascii_lowercase();
            l.starts_with("turn:") || l.starts_with("turns:")
        })
    };
    let mut out = vec![];
    for s in arr {
        let urls = match s.get("urls") {
            Some(Value::Array(a)) => {
                let a: Vec<Value> = a.iter().filter(|u| !is_turn(u)).cloned().collect();
                if a.is_empty() {
                    continue;
                }
                Value::Array(a)
            }
            Some(u @ Value::String(_)) if !is_turn(u) => u.clone(),
            _ => continue,
        };
        out.push(json!({"urls": urls}));
    }
    Value::Array(out)
}
