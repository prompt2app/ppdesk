//! 信令客户端：逐条移植 Electron 版 `src/main/signaling.js`。
//!
//! - 只发 JSON 文本帧，序列化后 UTF-8 > 64KB 丢弃；连接超时 15s。
//! - 自动重连：指数退避 1s → 10s（带 ±20% 抖动）；`registered` 后退避重置为 1s。
//!   （Electron 版上限 30s；Rust 版用户实测「tls handshake eof」后要等很久才重新上线，0.2.1 起缩短）
//! - 心跳：10s 发一次 `{type:'ping'}`；25s 内没收到任何消息就断开重连（Electron 版 25s / 60s；0.2.14 起再缩短，切换网络后更快重连）。
//! - 建连（[`net`]）：与 Electron（Chromium）一样**走系统 / 环境变量 HTTP 代理**（CONNECT），经代理失败的下一次直连、
//!   反之亦然，通了的那条下次优先；有代理时两条路同时试（另一条晚 500ms），谁先通用谁；直连时 IPv4 优先逐个地址尝试。TLS 带 ALPN http/1.1（与浏览器一致）。
//!   失败日志写明走的哪条路、连到哪个地址、错误原因链。
//! - `kicked`：不再重连，状态「本机 ID 已在其他地方登录」。
//! - `ice-servers` / `registered` 带 `iceTtl` 时，过半（至少 60s）发 `ice-refresh` 续期 TURN 凭证。
//!
//! 事件经 `mpsc::UnboundedSender<SignalEvent>` 投递给上层（会话管理），上层按顺序处理，
//! 与 Electron 主进程单线程事件循环语义一致。

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub mod fakeip;
pub mod http;
pub mod net;

pub const PING_INTERVAL: Duration = Duration::from_secs(10);
pub const PONG_TIMEOUT: Duration = Duration::from_secs(25);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_MSG: usize = 64 * 1024;
pub const MIN_ICE_REFRESH_MS: u64 = 60 * 1000;
pub const MAX_BACKOFF_MS: u64 = 10_000;
/// 有代理时第二条路晚多久开始（首选通常够快，避免每次都建两条连接）
pub const HEDGE_DELAY: Duration = Duration::from_millis(500);

/// 退避时长加 ±20% 抖动（`r` 取 0..1 的随机数），避免一批客户端同时重连
pub fn jittered(ms: u64, r: f64) -> u64 {
    let f = 0.8 + 0.4 * r.clamp(0.0, 1.0);
    (ms as f64 * f).round() as u64
}

fn rand01() -> f64 {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (n % 1000) as f64 / 999.0
}
pub const KICKED_ERROR: &str = "本机 ID 已在其他地方登录";
/// 服务器地址不是 ws:// / wss://
pub const ERR_BAD_URL: &str = "服务器地址无效";
/// 连不上信令服务器（超时、被拒、代理不通等）
pub const ERR_CONNECT: &str = "无法连接信令服务器";

/// TURN 临时凭证（iceTtl 秒）过半时续期；返回多少毫秒后续期，无需续期返回 None
pub fn ice_refresh_delay(ice_ttl: &Value) -> Option<u64> {
    // 等价于 JS Number(iceTtl)：数字或数字字符串
    let ttl = match ice_ttl {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if !ttl.is_finite() || ttl <= 0.0 {
        return None;
    }
    Some(MIN_ICE_REFRESH_MS.max((ttl * 1000.0 / 2.0).floor() as u64))
}

/// register 需要的本机信息
#[derive(Clone, Debug, Default)]
pub struct RegisterInfo {
    pub device_id: Option<String>,
    pub device_key: Option<String>,
    pub name: String,
    pub platform: String,
    pub version: String,
}

/// register 消息：deviceId 和 deviceKey 都有时才带
pub fn register_message(info: &RegisterInfo) -> Value {
    let mut reg = json!({ "type": "register", "name": info.name, "platform": info.platform, "version": info.version });
    if let (Some(id), Some(key)) = (&info.device_id, &info.device_key) {
        if !id.is_empty() && !key.is_empty() {
            reg["deviceId"] = json!(id);
            reg["deviceKey"] = json!(key);
        }
    }
    reg
}

#[derive(Clone, Debug)]
pub enum SignalEvent {
    /// 连接状态变化（online 只在 registered 后为 true）
    State {
        online: bool,
        error: Option<String>,
    },
    Registered {
        device_id: String,
        device_key: String,
    },
    /// 除 registered / pong / ice-servers 外的服务器消息（kicked 也会投递）
    Message(Value),
}

pub type UrlFn = Box<dyn Fn() -> String + Send + Sync>;
pub type InfoFn = Box<dyn Fn() -> RegisterInfo + Send + Sync>;

enum Cmd {
    Start,
    Stop,
    Restart,
}

struct Shared {
    online: AtomicBool,
    error: Mutex<Option<String>>,
    ice_servers: Mutex<Value>,
    /// WebSocket 已打开时的发送通道（等价于 ws.readyState === OPEN）
    tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    events: mpsc::UnboundedSender<SignalEvent>,
    get_url: UrlFn,
    get_info: InfoFn,
}

impl Shared {
    fn set_online(&self, online: bool, error: Option<String>) {
        let mut e = self.error.lock().unwrap_or_else(|p| p.into_inner());
        let changed = self.online.load(Ordering::SeqCst) != online || *e != error;
        self.online.store(online, Ordering::SeqCst);
        *e = error.clone();
        drop(e);
        if changed {
            let _ = self.events.send(SignalEvent::State { online, error });
        }
    }

    fn send(&self, msg: &Value) -> bool {
        let guard = self.tx.lock().unwrap_or_else(|p| p.into_inner());
        let Some(tx) = guard.as_ref() else { return false };
        let text = msg.to_string();
        if text.len() > MAX_MSG {
            log::warn!("[signaling] 消息过大，已丢弃 {}", msg.get("type").and_then(|t| t.as_str()).unwrap_or(""));
            return false;
        }
        tx.send(text).is_ok()
    }
}

/// 信令客户端句柄（可克隆）
#[derive(Clone)]
pub struct SignalClient {
    shared: Arc<Shared>,
    cmd: mpsc::UnboundedSender<Cmd>,
}

impl SignalClient {
    /// 创建客户端并在当前 tokio 运行时里启动后台任务（尚未连接，调用 start 后才连）
    pub fn spawn(get_url: UrlFn, get_info: InfoFn, events: mpsc::UnboundedSender<SignalEvent>) -> SignalClient {
        let shared = Arc::new(Shared {
            online: AtomicBool::new(false),
            error: Mutex::new(None),
            ice_servers: Mutex::new(json!([])),
            tx: Mutex::new(None),
            events,
            get_url,
            get_info,
        });
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        tokio::spawn(run(shared.clone(), cmd_rx));
        SignalClient { shared, cmd: cmd_tx }
    }

    pub fn start(&self) {
        let _ = self.cmd.send(Cmd::Start);
    }

    pub fn stop(&self) {
        let _ = self.cmd.send(Cmd::Stop);
    }

    /// 服务器地址变化时立即重连（退避重置、清除 kicked）
    pub fn restart(&self) {
        let _ = self.cmd.send(Cmd::Restart);
    }

    /// 发送 JSON 消息；未连接或过大返回 false
    pub fn send(&self, msg: &Value) -> bool {
        self.shared.send(msg)
    }

    pub fn online(&self) -> bool {
        self.shared.online.load(Ordering::SeqCst)
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn ice_servers(&self) -> Value {
        self.shared.ice_servers.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

fn tls_connector() -> Option<tokio_tungstenite::Connector> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .with_platform_verifier()
        .ok()?
        .with_no_client_auth();
    let mut cfg = cfg;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Some(tokio_tungstenite::Connector::Rustls(Arc::new(cfg)))
}

enum Outcome {
    /// 连接结束，按退避重连
    Reconnect,
    /// 收到 stop：停止，等待 start/restart
    Stopped,
    /// 收到 restart：立即重连
    Restart,
    /// 被踢：不再重连
    Kicked,
}

async fn run(shared: Arc<Shared>, mut cmd_rx: mpsc::UnboundedReceiver<Cmd>) {
    let mut backoff_ms: u64 = 1000;
    let mut active = false;
    let mut ice_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut route = net::RoutePicker::default();
    loop {
        if !active {
            match cmd_rx.recv().await {
                None => return,
                Some(Cmd::Stop) => continue,
                Some(Cmd::Start) | Some(Cmd::Restart) => {
                    active = true;
                    backoff_ms = 1000;
                }
            }
        }
        let outcome = connect_once(&shared, &mut cmd_rx, &mut backoff_ms, &mut ice_task, &mut route).await;
        *shared.tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
        if let Some(t) = ice_task.take() {
            t.abort();
        }
        match outcome {
            Outcome::Stopped => {
                shared.set_online(false, None);
                active = false;
                continue;
            }
            Outcome::Kicked => {
                shared.set_online(false, Some(KICKED_ERROR.into()));
                active = false;
                continue;
            }
            Outcome::Restart => {
                backoff_ms = 1000;
                shared.set_online(false, None);
                continue;
            }
            Outcome::Reconnect => {
                let err = shared.error.lock().unwrap_or_else(|p| p.into_inner()).clone();
                shared.set_online(false, err);
            }
        }
        // 退避等待，期间可被 stop / restart 打断
        let delay = jittered(backoff_ms, rand01());
        backoff_ms = (backoff_ms * 2).min(MAX_BACKOFF_MS);
        let sleep = tokio::time::sleep(Duration::from_millis(delay));
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                c = cmd_rx.recv() => match c {
                    None => return,
                    Some(Cmd::Stop) => { shared.set_online(false, None); active = false; break; }
                    Some(Cmd::Restart) => { backoff_ms = 1000; shared.set_online(false, None); break; }
                    Some(Cmd::Start) => {}
                }
            }
        }
    }
}

async fn connect_once(
    shared: &Arc<Shared>,
    cmd_rx: &mut mpsc::UnboundedReceiver<Cmd>,
    backoff_ms: &mut u64,
    ice_task: &mut Option<tokio::task::JoinHandle<()>>,
    picker: &mut net::RoutePicker,
) -> Outcome {
    let url = (shared.get_url)();
    let Some((target, tls)) = net::parse_ws_url(&url) else {
        log::warn!("[signaling] 服务器地址无效 {url}");
        *shared.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(ERR_BAD_URL.into());
        return Outcome::Reconnect;
    };
    let host = target.host.clone();
    let proxy = tokio::task::spawn_blocking(move || net::system_proxy(&host)).await.ok().flatten();
    let first = picker.pick(proxy.is_some());
    // 有代理时两条路一起试（首选先走，另一条稍后跟上），谁先连上用谁：
    // 切换网络后代理常常一时不通（TLS 握手失败），不必等它超时再换直连
    let second = proxy.as_ref().map(|_| if first == net::Route::Proxy { net::Route::Direct } else { net::Route::Proxy });
    let dial_route = |r: net::Route| {
        let (url, target, proxy) = (url.clone(), target.clone(), proxy.clone());
        async move {
            let p = if r == net::Route::Proxy { proxy.as_ref() } else { None };
            let connector = if tls { tls_connector() } else { None };
            match tokio::time::timeout(CONNECT_TIMEOUT, dial(&url, &target, p, connector)).await {
                Ok(r) => r,
                Err(_) => Err((io_err(std::io::ErrorKind::TimedOut, "连接超时"), None)),
            }
        }
    };
    let race = async {
        let a = dial_route(first);
        let Some(second) = second else { return (first, a.await, None) };
        let b = async {
            tokio::time::sleep(HEDGE_DELAY).await;
            dial_route(second).await
        };
        tokio::pin!(a);
        tokio::pin!(b);
        let (mut ea, mut eb) = (None, None);
        loop {
            tokio::select! {
                r = &mut a, if ea.is_none() => match r {
                    Ok(ws) => return (first, Ok(ws), eb.map(|e| (second, e))),
                    Err(e) => ea = Some(e),
                },
                r = &mut b, if eb.is_none() => match r {
                    Ok(ws) => return (second, Ok(ws), ea.map(|e| (first, e))),
                    Err(e) => eb = Some(e),
                },
            }
            if let (Some(_), Some(_)) = (&ea, &eb) {
                let (Some(e1), Some(e2)) = (ea, eb) else { unreachable!() };
                return (second, Err(e2), Some((first, e1)));
            }
        }
    };
    let (route, res, other) = tokio::select! {
        r = race => r,
        c = cmd_rx.recv() => {
            return match c {
                None | Some(Cmd::Stop) => Outcome::Stopped,
                Some(Cmd::Restart) | Some(Cmd::Start) => Outcome::Restart,
            };
        }
    };
    let via_of = |r: net::Route| match (r, &proxy) {
        (net::Route::Proxy, Some(p)) => format!("经系统代理 {}:{}", p.host, p.port),
        _ if proxy.is_some() => "直连（不经系统代理）".to_string(),
        _ => "直连".to_string(),
    };
    let log_fail = |r: net::Route, (e, peer): &ConnErr| {
        let at = peer.map(|a| format!(" {a}")).unwrap_or_default();
        log::warn!("[signaling] 连接失败 {url}（{}{at}）{}", via_of(r), error_chain(e));
    };
    if let Some((r, e)) = &other {
        log_fail(*r, e);
    }
    let ws = match res {
        Err(e) => {
            log_fail(route, &e);
            picker.failed();
            let invalid = matches!(e.0, tokio_tungstenite::tungstenite::Error::Url(_));
            if invalid || !shared.online.load(Ordering::SeqCst) {
                *shared.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(if invalid { ERR_BAD_URL } else { ERR_CONNECT }.into());
            }
            return Outcome::Reconnect;
        }
        Ok((ws, _)) => ws,
    };
    picker.ok(route);
    log::info!("[signaling] 已连接 {url}（{}）", via_of(route));
    let (mut sink, mut stream) = ws.split();
    let (tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    *shared.tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    let mut last_msg = Instant::now();
    shared.send(&register_message(&(shared.get_info)()));
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
    let was_online = || shared.online.load(Ordering::SeqCst);
    loop {
        tokio::select! {
            m = stream.next() => {
                let text = match m {
                    None | Some(Err(_)) => {
                        if was_online() { log::info!("[signaling] 连接断开"); }
                        let _ = sink.close().await;
                        return Outcome::Reconnect;
                    }
                    Some(Ok(Message::Text(t))) => t.to_string(),
                    Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                    Some(Ok(Message::Close(_))) => {
                        if was_online() { log::info!("[signaling] 连接断开"); }
                        return Outcome::Reconnect;
                    }
                    Some(Ok(_)) => continue,
                };
                if text.len() > MAX_MSG * 2 { continue; }
                let Ok(msg) = serde_json::from_str::<Value>(&text) else { continue };
                if !msg.get("type").map(|t| t.is_string()).unwrap_or(false) { continue; }
                last_msg = Instant::now();
                match msg["type"].as_str().unwrap_or("") {
                    "registered" => {
                        let (Some(id), Some(key)) = (msg["deviceId"].as_str(), msg["deviceKey"].as_str()) else { continue };
                        set_ice(shared, &msg, ice_task);
                        *backoff_ms = 1000;
                        let _ = shared.events.send(SignalEvent::Registered { device_id: id.into(), device_key: key.into() });
                        shared.set_online(true, None);
                    }
                    "pong" => {}
                    "ice-servers" => set_ice(shared, &msg, ice_task),
                    "kicked" => {
                        log::warn!("[signaling] 被踢下线：同一 ID 在其他地方上线");
                        let _ = shared.events.send(SignalEvent::Message(msg));
                        let _ = sink.close().await;
                        return Outcome::Kicked;
                    }
                    _ => { let _ = shared.events.send(SignalEvent::Message(msg)); }
                }
            }
            out = out_rx.recv() => {
                let Some(text) = out else { continue };
                if let Err(e) = sink.send(Message::Text(text.into())).await {
                    log::warn!("[signaling] 发送失败 {e}");
                }
            }
            _ = ping.tick() => {
                if last_msg.elapsed() > PONG_TIMEOUT {
                    log::warn!("[signaling] 心跳超时，重连");
                    *shared.tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    shared.set_online(false, None);
                    let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                    return Outcome::Reconnect;
                }
                shared.send(&json!({ "type": "ping" }));
            }
            c = cmd_rx.recv() => {
                // 先把已排队的消息（例如退出前的 bye）发完再关闭
                while let Ok(text) = out_rx.try_recv() {
                    let _ = tokio::time::timeout(Duration::from_secs(1), sink.send(Message::Text(text.into()))).await;
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                return match c {
                    None | Some(Cmd::Stop) => Outcome::Stopped,
                    Some(Cmd::Restart) | Some(Cmd::Start) => Outcome::Restart,
                };
            }
        }
    }
}

/// 只建连（TCP + TLS + WebSocket 握手）不注册，返回走的路与耗时；排障用（examples/probe.rs）
pub async fn probe(url: &str, use_proxy: bool) -> Result<String, String> {
    let (target, tls) = net::parse_ws_url(url).ok_or("服务器地址无效")?;
    let proxy = if use_proxy { net::system_proxy(&target.host) } else { None };
    let t0 = Instant::now();
    let (tcp, via) = match &proxy {
        Some(p) => (net::connect_via_proxy(p, &target).await.map_err(|e| e.to_string())?, format!("经系统代理 {}:{}", p.host, p.port)),
        None => {
            let (s, a) = net::connect_direct(&target).await.map_err(|e| e.to_string())?;
            (s, format!("直连 {a}"))
        }
    };
    let connector = if tls { tls_connector() } else { None };
    let (mut ws, _) = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::client_async_tls_with_config(url, tcp, None, connector))
        .await
        .map_err(|_| format!("{via}：握手超时"))?
        .map_err(|e| format!("{via}：{}", error_chain(&e)))?;
    let _ = ws.close(None).await;
    Ok(format!("{via}，{}ms", t0.elapsed().as_millis()))
}

/// 建连错误 + 直连时连到的地址
type ConnErr = (tokio_tungstenite::tungstenite::Error, Option<std::net::SocketAddr>);

fn io_err(kind: std::io::ErrorKind, msg: &str) -> tokio_tungstenite::tungstenite::Error {
    tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(kind, msg.to_string()))
}

/// 走一条路建一次 WebSocket 连接（proxy 为 None 即直连）
async fn dial(
    url: &str,
    target: &net::HostPort,
    proxy: Option<&net::HostPort>,
    connector: Option<tokio_tungstenite::Connector>,
) -> Result<(WsStream, Option<std::net::SocketAddr>), ConnErr> {
    let io = |e: std::io::Error| (tokio_tungstenite::tungstenite::Error::Io(e), None);
    let (tcp, peer) = match proxy {
        Some(p) => (net::connect_via_proxy(p, target).await.map_err(io)?, None),
        None => {
            let (s, a) = net::connect_direct(target).await.map_err(io)?;
            (s, Some(a))
        }
    };
    let _ = tcp.set_nodelay(true);
    let (ws, _) = tokio_tungstenite::client_async_tls_with_config(url, tcp, None, connector).await.map_err(|e| (e, peer))?;
    Ok((ws, peer))
}

type WsStream = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 错误及其 source 链（「IO error: tls handshake eof」之类只有最外层看不出原因）
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        let t = c.to_string();
        if !s.contains(&t) {
            s.push_str(" ← ");
            s.push_str(&t);
        }
        cur = c.source();
    }
    s
}

/// 保存服务器下发的 iceServers（最多 16 条）；带 iceTtl 时在过半时续期
fn set_ice(shared: &Arc<Shared>, msg: &Value, ice_task: &mut Option<tokio::task::JoinHandle<()>>) {
    let Some(list) = msg["iceServers"].as_array() else { return };
    let original = Value::Array(list.iter().take(16).cloned().collect());
    // 代理软件的假 IP（198.18.x）会让 STUN 超时、拿不到公网地址：已查过真实地址的先同步换上，其余后台查（fakeip.rs）
    let mut list = original.clone();
    fakeip::rewrite_cached(&mut list);
    *shared.ice_servers.lock().unwrap_or_else(|p| p.into_inner()) = list;
    {
        let s = shared.clone();
        tokio::spawn(async move {
            let Some(fixed) = fakeip::rewrite(&original).await else { return };
            let mut cur = s.ice_servers.lock().unwrap_or_else(|p| p.into_inner());
            // 期间又收到新的 iceServers（续期）就不覆盖：新列表会自己再查一次
            let mut expect = original.clone();
            fakeip::rewrite_cached(&mut expect);
            if *cur == original || *cur == expect {
                *cur = fixed;
            }
        });
    }
    if let Some(t) = ice_task.take() {
        t.abort();
    }
    if let Some(delay) = ice_refresh_delay(&msg["iceTtl"]) {
        let s = shared.clone();
        *ice_task = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            if !s.send(&json!({ "type": "ice-refresh" })) {
                log::warn!("[signaling] 续期 TURN 凭证失败：未连接（重连注册后会自动刷新）");
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_jitter_and_chain() {
        assert_eq!(jittered(10_000, 0.0), 8_000);
        assert_eq!(jittered(10_000, 1.0), 12_000);
        assert_eq!(jittered(1_000, 0.5), 1_000);
        assert!(MAX_BACKOFF_MS <= 10_000 && PONG_TIMEOUT > PING_INTERVAL * 2);
        let inner = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "tls handshake eof");
        let e = tokio_tungstenite::tungstenite::Error::Io(inner);
        assert!(error_chain(&e).contains("tls handshake eof"), "{}", error_chain(&e));
    }

    #[test]
    fn ice_refresh_rules() {
        assert_eq!(ice_refresh_delay(&json!(null)), None);
        assert_eq!(ice_refresh_delay(&json!(0)), None);
        assert_eq!(ice_refresh_delay(&json!(-5)), None);
        assert_eq!(ice_refresh_delay(&json!("100")), Some(60_000));
        assert_eq!(ice_refresh_delay(&json!("x")), None);
        assert_eq!(ice_refresh_delay(&json!(60)), Some(60_000));
        assert_eq!(ice_refresh_delay(&json!(86400)), Some(43_200_000));
        assert_eq!(ice_refresh_delay(&json!(121.5)), Some(60_750));
    }

    #[test]
    fn register_only_with_both_id_and_key() {
        let mut info = RegisterInfo { name: "n".into(), platform: "mac".into(), version: "0.2.0".into(), ..Default::default() };
        let m = register_message(&info);
        assert_eq!(m.to_string(), r#"{"type":"register","name":"n","platform":"mac","version":"0.2.0"}"#);
        info.device_id = Some("123456789".into());
        assert!(register_message(&info).get("deviceId").is_none());
        info.device_key = Some("ab".repeat(16));
        let m = register_message(&info);
        assert_eq!(m["deviceId"], "123456789");
        assert_eq!(m["deviceKey"], "ab".repeat(16));
    }
}
