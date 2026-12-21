//! 运行时：把 SessionManager（同步状态机）接到 tokio、信令客户端和界面。
//!
//! - 所有状态在一把锁里（[`Core::with`]），锁内只做同步计算；副作用在锁内按顺序放进通道，
//!   由唯一的「副作用任务」按顺序执行（创建窗口、投递 session:signal、计时器等），
//!   保证投递给同一窗口的消息不乱序，也不会在持锁时等待主线程（避免与窗口事件回调死锁）。
//! - 信令事件由「信令事件任务」按顺序交给 SessionManager，等价于 Electron 主进程的事件循环。

use crate::app::{AppCore, AppInfo, SignalStatus};
use crate::session::{Clock, Effect, Options, SessionManager, SystemClock, Timer, Transport, PRESENCE_INTERVAL_MS};
use crate::store::Store;
use ppdesk_signal::{RegisterInfo, SignalClient, SignalEvent};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

/// 界面一侧要执行的动作（由 Tauri 壳实现）
pub trait Ui: Send + Sync + 'static {
    /// AppState 推送（已去抖）
    fn push_state(&self, core: &Core, state: Value);
    /// SessionManager 产生的副作用（Schedule / Changed / Devices 已在运行时处理）
    fn apply(&self, core: &Core, effect: Effect);
}

struct SignalTransport(OnceLock<SignalClient>);

impl Transport for SignalTransport {
    fn send(&self, msg: &Value) -> bool {
        self.0.get().map(|s| s.send(msg)).unwrap_or(false)
    }
    fn online(&self) -> bool {
        self.0.get().map(|s| s.online()).unwrap_or(false)
    }
    fn ice_servers(&self) -> Value {
        self.0.get().map(|s| s.ice_servers()).unwrap_or(Value::Array(vec![]))
    }
}

impl SignalStatus for SignalClient {
    fn online(&self) -> bool {
        SignalClient::online(self)
    }
    fn error(&self) -> Option<String> {
        SignalClient::error(self)
    }
}

pub struct CoreConfig {
    pub user_data: PathBuf,
    pub info: AppInfo,
    pub auto_accept: bool,
    /// 测试钩子目录（dev-flags）：AppState 变化时原子写 state.json
    pub e2e_dir: Option<PathBuf>,
    /// 「记住密码」的系统加密（[`crate::vault::platform`]；测试用 FakeVault）
    pub vault: Arc<dyn crate::vault::Vault>,
}

struct Inner {
    app: Mutex<AppCore>,
    fx_tx: mpsc::UnboundedSender<Vec<Effect>>,
    signal: SignalClient,
    presence: Notify,
    push_pending: AtomicBool,
    ui: OnceLock<Arc<dyn Ui>>,
    e2e_dir: Option<PathBuf>,
    user_data: PathBuf,
    /// 创建时所在的 tokio 运行时（窗口事件等回调在主线程，没有运行时上下文）
    rt: tokio::runtime::Handle,
}

/// 核心句柄（可克隆，线程安全）
#[derive(Clone)]
pub struct Core(Arc<Inner>);

impl Core {
    /// 在当前 tokio 运行时里创建核心（需在运行时上下文内调用）；`ui` 稍后用 [`Core::start`] 提供
    pub fn new(cfg: CoreConfig) -> Core {
        let mut store = Store::open(&cfg.user_data);
        store.set_vault(cfg.vault.clone());
        let lang = crate::i18n::apply(&store.data.language);
        log::info!(
            "[main] 界面语言 {}（设置「{}」，系统 {}）",
            lang.code(),
            store.data.language,
            crate::i18n::system_locale().unwrap_or_default()
        );
        let transport = Arc::new(SignalTransport(OnceLock::new()));
        let sm = SessionManager::new(
            store,
            transport.clone(),
            Arc::new(SystemClock) as Arc<dyn Clock>,
            Options { platform: cfg.info.platform.clone(), auto_accept: cfg.auto_accept },
        );
        let env_server = cfg.info.env_server.clone();
        let app = AppCore { sm, info: cfg.info };
        let (fx_tx, fx_rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();

        // 信令客户端的 URL / register 信息要读 store，通过弱引用回到核心
        let weak: Arc<OnceLock<std::sync::Weak<Inner>>> = Arc::new(OnceLock::new());
        let w1 = weak.clone();
        let w2 = weak.clone();
        let default_url = app.sm.store.data.server_url.clone();
        let signal = SignalClient::spawn(
            Box::new(move || {
                if let Some(u) = &env_server {
                    return u.clone();
                }
                w1.get()
                    .and_then(|w| w.upgrade())
                    .map(|i| i.app.lock().unwrap_or_else(|p| p.into_inner()).sm.store.data.server_url.clone())
                    .unwrap_or_else(|| default_url.clone())
            }),
            Box::new(move || {
                let Some(i) = w2.get().and_then(|w| w.upgrade()) else { return RegisterInfo::default() };
                let a = i.app.lock().unwrap_or_else(|p| p.into_inner());
                let d = &a.sm.store.data;
                RegisterInfo {
                    device_id: d.device_id.clone(),
                    device_key: d.device_key.clone(),
                    name: d.device_name.clone(),
                    platform: a.info.platform.clone(),
                    version: a.info.version.clone(),
                }
            }),
            ev_tx,
        );
        let _ = transport.0.set(signal.clone());
        let inner = Arc::new(Inner {
            app: Mutex::new(app),
            fx_tx,
            signal,
            presence: Notify::new(),
            push_pending: AtomicBool::new(false),
            ui: OnceLock::new(),
            e2e_dir: cfg.e2e_dir,
            user_data: cfg.user_data,
            rt: tokio::runtime::Handle::current(),
        });
        let _ = weak.set(Arc::downgrade(&inner));
        let core = Core(inner);
        tokio::spawn(effect_loop(core.clone(), fx_rx));
        tokio::spawn(signal_loop(core.clone(), ev_rx));
        let c = core.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(PRESENCE_INTERVAL_MS));
            iv.tick().await;
            loop {
                iv.tick().await;
                c.with(|a| {
                    a.sm.poll_presence();
                });
            }
        });
        core
    }

    /// 提供界面实现并开始连接信令
    pub fn start(&self, ui: Arc<dyn Ui>) {
        let _ = self.0.ui.set(ui);
        self.push_state();
        self.0.signal.start();
    }

    pub fn signal(&self) -> &SignalClient {
        &self.0.signal
    }

    /// 核心所在的 tokio 运行时
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.0.rt
    }

    pub fn user_data(&self) -> &PathBuf {
        &self.0.user_data
    }

    /// 在锁内执行；产生的副作用按顺序交给副作用任务
    pub fn with<R>(&self, f: impl FnOnce(&mut AppCore) -> R) -> R {
        let mut g = self.0.app.lock().unwrap_or_else(|p| p.into_inner());
        let r = f(&mut g);
        let fx = g.sm.take_effects();
        if !fx.is_empty() {
            let _ = self.0.fx_tx.send(fx);
        }
        r
    }

    pub fn build_state(&self) -> Value {
        let sig = self.0.signal.clone();
        self.with(|a| a.build_state(&sig))
    }

    /// 合并 16ms 内的多次变化，推送一次 AppState
    pub fn push_state(&self) {
        if self.0.push_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let c = self.clone();
        self.0.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(16)).await;
            c.0.push_pending.store(false, Ordering::SeqCst);
            let st = c.build_state();
            if let Some(dir) = &c.0.e2e_dir {
                write_atomic(&dir.join("state.json"), st.to_string().as_bytes());
            }
            if let Some(ui) = c.0.ui.get() {
                ui.push_state(&c, st);
            }
        });
    }

    /// app:getDevices：先发 presence，最多等 1.5s
    pub async fn get_devices(&self) -> Value {
        let notified = self.0.presence.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.with(|a| a.sm.poll_presence()) {
            let _ = tokio::time::timeout(Duration::from_millis(1500), notified).await;
        }
        Value::Array(self.with(|a| a.sm.devices_with_presence()))
    }

    /// 退出前：结束全部会话（发 bye）并停止信令
    pub fn shutdown(&self) {
        self.with(|a| a.sm.end_all("app-quit", true));
        self.0.signal.stop();
    }
}

fn write_atomic(path: &std::path::Path, data: &[u8]) {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if std::fs::write(&tmp, data).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

async fn effect_loop(core: Core, mut rx: mpsc::UnboundedReceiver<Vec<Effect>>) {
    while let Some(list) = rx.recv().await {
        for e in list {
            match e {
                Effect::Schedule(ms, t) => schedule(&core, ms, t),
                Effect::Changed => core.push_state(),
                Effect::Devices => {
                    core.0.presence.notify_waiters();
                    core.push_state();
                }
                other => {
                    if let Some(ui) = core.0.ui.get() {
                        ui.apply(&core, other);
                    }
                }
            }
        }
    }
}

fn schedule(core: &Core, ms: u64, t: Timer) {
    let c = core.clone();
    core.0.rt.spawn(async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        c.with(|a| a.sm.on_timer(&t));
    });
}

async fn signal_loop(core: Core, mut rx: mpsc::UnboundedReceiver<SignalEvent>) {
    let mut was_online = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            SignalEvent::Registered { device_id, device_key } => {
                core.with(|a| {
                    let d = &mut a.sm.store.data;
                    if d.device_id.as_deref() != Some(&device_id) || d.device_key.as_deref() != Some(&device_key) {
                        d.device_id = Some(device_id.clone());
                        d.device_key = Some(device_key);
                        a.sm.store.save();
                    }
                    log::info!("[main] 已注册，设备 ID {device_id}");
                    a.sm.on_signaling_online();
                    a.sm.poll_presence();
                });
                core.push_state();
            }
            SignalEvent::State { online, error } => {
                if was_online && !online {
                    log::info!("[main] 信令离线 {}", error.clone().unwrap_or_default());
                    core.with(|a| a.sm.on_signaling_offline());
                }
                was_online = online;
                core.push_state();
            }
            SignalEvent::Message(msg) => core.with(|a| a.sm.on_server_message(&msg)),
        }
    }
}
