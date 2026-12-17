//! 会话状态机规则测试：两个 Rust SessionManager 经一个模拟信令服务器互连（转发规则与 server/ 相同），
//! 时钟可快进。覆盖认证、名额、尝试次数、锁定、disabled、busy、requireConfirm、kicked、pendingByes、fmac。
use ppdesk_core::session::*;
use ppdesk_core::store::Store;
use ppdesk_core::vault::FakeVault;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct FakeClock(AtomicU64);
impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct FakeTransport {
    online: AtomicBool,
    out: Mutex<Vec<Value>>,
}
impl Transport for FakeTransport {
    fn send(&self, msg: &Value) -> bool {
        if !self.online.load(Ordering::SeqCst) {
            return false;
        }
        self.out.lock().unwrap().push(msg.clone());
        true
    }
    fn online(&self) -> bool {
        self.online.load(Ordering::SeqCst)
    }
    fn ice_servers(&self) -> Value {
        json!([{"urls": "stun:s.example:3478"}, {"urls": ["turn:s.example:3478?transport=udp", "turns:s.example:5349"], "username": "u", "credential": "p"}])
    }
}

struct Node {
    id: String,
    sm: SessionManager,
    tr: Arc<FakeTransport>,
    fx: Vec<Effect>,
    dir: std::path::PathBuf,
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn node(id: &str, name: &str, clock: &Arc<FakeClock>) -> Node {
    let dir = std::env::temp_dir().join(format!("ppdesk-sm-{}-{}-{}", id, std::process::id(), uuid_like()));
    let mut store = Store::open(&dir);
    store.data.device_id = Some(id.into());
    store.data.device_name = name.into();
    store.data.allow_remote = true;
    store.data.temp_code = "LR7BWUPQ".into();
    let tr = Arc::new(FakeTransport { online: AtomicBool::new(true), out: Mutex::new(vec![]) });
    let sm = SessionManager::new(store, tr.clone(), clock.clone(), Options { platform: "mac".into(), auto_accept: false });
    Node { id: id.into(), sm, tr, fx: vec![], dir }
}

fn uuid_like() -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// 模拟信令服务器：connId → (控制端, 被控端)
#[derive(Default)]
struct Server {
    pairs: Vec<(String, String, String)>,
    log: Vec<(String, Value)>,
    /// 模拟服务器中转已满：新连接给控制端发 relay-full、incoming 带 relayFull
    relay_full: bool,
}

impl Server {
    /// 转发所有待发消息直到安静
    fn pump(&mut self, nodes: &mut [&mut Node]) {
        loop {
            let mut moved = false;
            for i in 0..nodes.len() {
                let out: Vec<Value> = std::mem::take(&mut *nodes[i].tr.out.lock().unwrap());
                let from = nodes[i].id.clone();
                for m in out {
                    moved = true;
                    self.log.push((from.clone(), m.clone()));
                    self.route(nodes, &from, &m);
                }
                let fx = nodes[i].sm.take_effects();
                nodes[i].fx.extend(fx);
            }
            if !moved {
                break;
            }
        }
    }

    fn deliver(&self, nodes: &mut [&mut Node], to: &str, msg: Value) {
        if let Some(n) = nodes.iter_mut().find(|n| n.id == to) {
            n.sm.on_server_message(&msg);
        }
    }

    fn route(&mut self, nodes: &mut [&mut Node], from: &str, m: &Value) {
        let conn = m["connId"].as_str().unwrap_or("").to_string();
        match m["type"].as_str().unwrap_or("") {
            "connect" => {
                let target = m["targetId"].as_str().unwrap().to_string();
                if !nodes.iter().any(|n| n.id == target) {
                    self.deliver(nodes, from, json!({"type": "connect-error", "connId": conn, "reason": "offline"}));
                    return;
                }
                self.pairs.push((conn.clone(), from.into(), target.clone()));
                let fname = nodes.iter().find(|n| n.id == from).unwrap().sm.store.data.device_name.clone();
                let mut inc = json!({"type": "incoming", "connId": conn, "from": from, "fromName": fname, "fromPlatform": "mac"});
                if self.relay_full {
                    self.deliver(nodes, from, json!({"type": "relay-full", "connId": conn}));
                    inc["relayFull"] = json!(true);
                }
                self.deliver(nodes, &target, inc);
            }
            "signal" => {
                if let Some(other) = self.other(&conn, from) {
                    self.deliver(nodes, &other, json!({"type": "signal", "connId": conn, "from": from, "data": m["data"]}));
                }
            }
            "bye" => {
                if let Some(other) = self.other(&conn, from) {
                    self.deliver(nodes, &other, json!({"type": "bye", "connId": conn, "from": from, "reason": m["reason"]}));
                }
                self.pairs.retain(|p| p.0 != conn);
            }
            _ => {}
        }
    }

    fn other(&self, conn: &str, from: &str) -> Option<String> {
        let p = self.pairs.iter().find(|p| p.0 == conn)?;
        Some(if p.1 == from { p.2.clone() } else { p.1.clone() })
    }

    fn sent_by(&self, id: &str, pred: impl Fn(&Value) -> bool) -> Vec<Value> {
        self.log.iter().filter(|(f, m)| f == id && pred(m)).map(|(_, m)| m.clone()).collect()
    }
}

fn viewer_label(n: &Node) -> String {
    n.fx.iter()
        .rev()
        .find_map(|e| match e {
            Effect::OpenViewer { label, .. } => Some(label.clone()),
            _ => None,
        })
        .expect("应打开 viewer 窗口")
}

fn viewer_msgs(n: &Node, label: &str) -> Vec<Value> {
    n.fx.iter()
        .filter_map(|e| match e {
            Effect::ViewerSignal { label: l, data } if l == label => Some(data.clone()),
            _ => None,
        })
        .collect()
}

fn host_started(n: &Node) -> Vec<String> {
    n.fx.iter()
        .filter_map(|e| match e {
            Effect::HostStart { conn_id, .. } => Some(conn_id.clone()),
            _ => None,
        })
        .collect()
}

const SDP_HOST: &str = "v=0\r\na=fingerprint:sha-256 AA:BB:CC\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\n";
const SDP_VIEWER: &str = "v=0\r\na=fingerprint:sha-256 11:22:33\r\n";

/// B 连 A，打开窗口并订阅，返回 label
fn open(srv: &mut Server, a: &mut Node, b: &mut Node) -> String {
    let r = b.sm.connect(&a.id);
    assert_eq!(r["ok"], true, "{r}");
    srv.pump(&mut [a, b]);
    let label = viewer_label(b);
    b.sm.viewer_page_load_started(&label);
    b.sm.viewer_page_loaded(&label);
    b.sm.viewer_subscribe(&label);
    srv.pump(&mut [a, b]);
    label
}

#[test]
fn rs_to_rs_full_auth_and_fmac() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    let msgs = viewer_msgs(&b, &label);
    let ch = msgs.iter().find(|m| m["kind"] == "challenge").expect("viewer 收到 challenge");
    assert!(ch.get("ys").is_none(), "交给 viewer 的 challenge 去掉 ys");
    assert_eq!(ch["hostName"], "主机A");
    assert_eq!(ch["hostPlatform"], "mac");

    // 错误验证码
    b.sm.viewer_submit_code(&label, "WRONG234", false);
    srv.pump(&mut [&mut a, &mut b]);
    let res: Vec<Value> = viewer_msgs(&b, &label).into_iter().filter(|m| m["kind"] == "auth-result").collect();
    assert_eq!(res.last().unwrap(), &json!({"kind": "auth-result", "ok": false, "reason": "bad-code", "remaining": 4}));
    assert_eq!(viewer_msgs(&b, &label).iter().filter(|m| m["kind"] == "challenge").count(), 2, "失败后发新 challenge");

    // 正确（小写、带空格）
    b.sm.viewer_submit_code(&label, " lr7b wupq ", false);
    srv.pump(&mut [&mut a, &mut b]);
    let res = viewer_msgs(&b, &label).into_iter().rfind(|m| m["kind"] == "auth-result").unwrap();
    assert_eq!(res, json!({"kind": "auth-result", "ok": true, "pwSaved": false, "autoAuth": false}), "via/confirm 不交给 viewer");
    let started = host_started(&a);
    assert_eq!(started.len(), 1);
    let conn = started[0].clone();
    assert_eq!(a.sm.get_active_sessions().len(), 1);
    assert_eq!(b.sm.get_active_sessions()[0]["role"], "controller");
    assert!(!srv.sent_by("111111111", |m| m["type"] == "session-active").is_empty());
    let ok = srv.sent_by("111111111", |m| m["data"]["kind"] == "auth-result" && m["data"]["ok"] == true);
    assert_eq!(ok[0]["data"]["via"], "temp");
    assert_eq!(ok[0]["data"]["matched"], "temp", "0.1.10 起被控端带 matched（同 via），见 docs/protocol.md");
    assert_eq!(ok[0]["data"]["confirm"].as_str().unwrap().len(), 64);

    // 被控端发 offer（附 fmac），控制端校验后交给 viewer
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_HOST}));
    srv.pump(&mut [&mut a, &mut b]);
    let offer = srv.sent_by("111111111", |m| m["data"]["kind"] == "offer")[0].clone();
    assert_eq!(offer["data"]["fmac"].as_str().unwrap().len(), 64);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "offer", "sdp": SDP_HOST})));

    // viewer 的 answer 由 Rust 附 fmac，被控端校验后交给管线
    b.sm.viewer_send_signal(&label, &json!({"kind": "answer", "sdp": SDP_VIEWER}));
    b.sm.viewer_send_signal(
        &label,
        &json!({"kind": "ice", "candidate": {"candidate": "candidate:1 1 udp 1 127.0.0.1 9 typ host", "sdpMid": "0", "sdpMLineIndex": 0}}),
    );
    srv.pump(&mut [&mut a, &mut b]);
    let host_sig: Vec<Value> =
        a.fx.iter()
            .filter_map(|e| match e {
                Effect::HostSignal { data, .. } => Some(data.clone()),
                _ => None,
            })
            .collect();
    assert_eq!(host_sig[0], json!({"kind": "answer", "sdp": SDP_VIEWER}));
    assert_eq!(host_sig[1]["kind"], "ice");

    // 篡改 answer 的 fmac → 被控端 insecure
    let mut forged = srv.sent_by("222222222", |m| m["data"]["kind"] == "answer")[0].clone();
    forged["data"]["fmac"] = json!("0".repeat(64));
    a.sm.on_server_message(&json!({"type": "signal", "connId": conn, "from": "222222222", "data": forged["data"]}));
    srv.pump(&mut [&mut a, &mut b]);
    assert!(a.sm.host(&conn).is_none());
    assert!(srv.sent_by("111111111", |m| m["type"] == "bye" && m["reason"] == "insecure").len() == 1);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "bye", "reason": "insecure"})));
    // 结束后刷新了临时验证码
    assert_ne!(a.sm.store.data.temp_code, "LR7BWUPQ");
}

#[test]
fn five_wrong_attempts_end_session() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    for i in 1..=5 {
        b.sm.viewer_submit_code(&label, "WRONG234", false);
        srv.pump(&mut [&mut a, &mut b]);
        let res = viewer_msgs(&b, &label).into_iter().rfind(|m| m["kind"] == "auth-result").unwrap();
        assert_eq!(res["remaining"], 5 - i);
    }
    assert!(srv.sent_by("111111111", |m| m["type"] == "bye" && m["reason"] == "too-many").len() == 1);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "bye", "reason": "too-many"})));
    assert_eq!(a.sm.host_count(&[HState::Challenge]), 0);
}

#[test]
fn peer_lock_after_ten_failures_and_global_lock() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    // 两个连接各错 5 次 = 10 次 → 锁定该控制端
    for _ in 0..2 {
        let label = open(&mut srv, &mut a, &mut b);
        for _ in 0..5 {
            b.sm.viewer_submit_code(&label, "WRONG234", false);
            srv.pump(&mut [&mut a, &mut b]);
        }
        b.sm.viewer_window_closed(&label);
        srv.pump(&mut [&mut a, &mut b]);
    }
    let r = b.sm.connect(&a.id);
    assert_eq!(r["ok"], true);
    srv.pump(&mut [&mut a, &mut b]);
    let locked = srv.sent_by("111111111", |m| m["data"]["reason"] == "locked");
    assert!(!locked.is_empty(), "第 11 次连接应被拒绝 locked");
    // 10 分钟后解锁
    clock.0.fetch_add(LOCK_MS + 1, Ordering::SeqCst);
    let label = viewer_label(&b);
    b.sm.viewer_window_closed(&label);
    let label = open(&mut srv, &mut a, &mut b);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m["kind"] == "challenge"), "解锁后可以再连");

    // 全局：不同控制端累计 20 次失败 → hostLockedUntil
    let mut others: Vec<Node> = (0..4).map(|i| node(&format!("30000000{i}"), "X", &clock)).collect();
    for o in others.iter_mut() {
        let label = open(&mut srv, &mut a, o);
        for _ in 0..5 {
            o.sm.viewer_submit_code(&label, "WRONG234", false);
            srv.pump(&mut [&mut a, o]);
        }
    }
    assert!(a.sm.host_locked_until() > clock.now_ms());
    let label = viewer_label(&b);
    b.sm.viewer_window_closed(&label);
    b.sm.connect(&a.id);
    srv.pump(&mut [&mut a, &mut b]);
    assert!(srv.log.last().unwrap().1["reason"] == "locked");
}

#[test]
fn clock_moving_backwards_keeps_failure_count() {
    // 系统时间被往回调（NTP 校时、手动改时间）：之前的失败记录时间戳在「未来」，不能 panic，也不能被当成过期清掉
    let clock = Arc::new(FakeClock(AtomicU64::new(10_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    for _ in 0..5 {
        b.sm.viewer_submit_code(&label, "WRONG234", false);
        srv.pump(&mut [&mut a, &mut b]);
    }
    b.sm.viewer_window_closed(&label);
    srv.pump(&mut [&mut a, &mut b]);
    clock.0.store(5_000_000, Ordering::SeqCst);
    let label = open(&mut srv, &mut a, &mut b);
    for _ in 0..5 {
        b.sm.viewer_submit_code(&label, "WRONG234", false);
        srv.pump(&mut [&mut a, &mut b]);
    }
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "bye", "reason": "locked"})), "累计 10 次仍应锁定");
}

#[test]
fn disabled_busy_and_pending_limits() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    a.sm.store.data.allow_remote = false;
    let label = open(&mut srv, &mut a, &mut b);
    let msgs = viewer_msgs(&b, &label);
    // disabled：auth-result 在认证前不交给 viewer 也是 ok=false 的提示 → 交给 viewer；随后 bye
    assert!(msgs.iter().any(|m| m == &json!({"kind": "auth-result", "ok": false, "reason": "disabled"})));
    assert!(msgs.iter().any(|m| m == &json!({"kind": "bye", "reason": "disabled"})));

    // busy：3 个活动会话后第 4 个拒绝
    a.sm.store.data.allow_remote = true;
    let mut vs: Vec<Node> = (0..4).map(|i| node(&format!("40000000{i}"), "V", &clock)).collect();
    for (i, v) in vs.iter_mut().enumerate() {
        let label = open(&mut srv, &mut a, v);
        v.sm.viewer_submit_code(&label, &a.sm.store.data.temp_code.clone(), false);
        srv.pump(&mut [&mut a, v]);
        let res = viewer_msgs(v, &label).into_iter().rfind(|m| m["kind"] == "auth-result");
        if i < 3 {
            assert_eq!(res.unwrap()["ok"], true);
        } else {
            assert_eq!(res.unwrap(), json!({"kind": "auth-result", "ok": false, "reason": "busy"}), "第 4 个在 incoming 时就被拒绝");
            assert!(viewer_msgs(v, &label).iter().any(|m| m == &json!({"kind": "bye", "reason": "busy"})));
        }
    }
    assert_eq!(a.sm.host_count(&[HState::Active]), 3);
    // 关掉「允许远程」：活动会话以 host-disabled 结束
    a.sm.on_allow_remote_disabled();
    assert_eq!(a.sm.host_count(&[HState::Active]), 0);
}

#[test]
fn same_peer_pending_eviction_and_auth_timeout() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    for i in 0..3 {
        a.sm.on_server_message(&json!({"type": "incoming", "connId": format!("c{i}"), "from": "222222222"}));
    }
    // 同一控制端最多 2 个待验证：第 3 个来时淘汰最早的 c0
    assert!(a.sm.host("c0").is_none());
    assert!(a.sm.host("c1").is_some() && a.sm.host("c2").is_some());
    // 2 分钟认证超时
    a.sm.on_timer(&Timer::HostAuth("c1".into()));
    assert!(a.sm.host("c1").is_none());
    let out = a.tr.out.lock().unwrap().clone();
    assert!(out.iter().any(|m| m["type"] == "bye" && m["connId"] == "c1" && m["reason"] == "timeout"));
    assert!(out.iter().any(|m| m["type"] == "bye" && m["connId"] == "c0" && m["reason"] == "busy"));
    // 非法 incoming 忽略
    a.sm.on_server_message(&json!({"type": "incoming", "connId": "x", "from": "12"}));
    assert!(a.sm.host("x").is_none());
}

#[test]
fn require_confirm_timeout_and_allow() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    a.sm.store.data.require_confirm = true;
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", false);
    srv.pump(&mut [&mut a, &mut b]);
    let (conn, seq) =
        a.fx.iter()
            .find_map(|e| match e {
                Effect::AskConfirm { conn_id, seq, message, .. } => {
                    assert!(message.contains("222 222 222") && message.contains("请求远程控制本机"));
                    Some((conn_id.clone(), *seq))
                }
                _ => None,
            })
            .expect("应弹出确认");
    assert_eq!(a.sm.host(&conn).unwrap().state, HState::Confirming);
    // 30 秒超时 → rejected
    a.sm.on_timer(&Timer::Confirm(conn.clone(), seq));
    srv.pump(&mut [&mut a, &mut b]);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "auth-result", "ok": false, "reason": "rejected"})));
    // 再来一次，用户允许
    b.sm.viewer_window_closed(&label);
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", false);
    srv.pump(&mut [&mut a, &mut b]);
    let (conn, seq) =
        a.fx.iter()
            .rev()
            .find_map(|e| match e {
                Effect::AskConfirm { conn_id, seq, .. } => Some((conn_id.clone(), *seq)),
                _ => None,
            })
            .unwrap();
    a.sm.confirm_result(&conn, seq, true);
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(a.sm.host(&conn).unwrap().state, HState::Active);
    // 过期的确认结果被忽略
    a.sm.confirm_result(&conn, seq, false);
    assert_eq!(a.sm.host(&conn).unwrap().state, HState::Active);
}

#[test]
fn kicked_pending_byes_and_offline() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", false);
    srv.pump(&mut [&mut a, &mut b]);
    // B 信令离线，期间关闭窗口：bye 进 pendingByes，重新上线后补发
    b.tr.online.store(false, Ordering::SeqCst);
    b.sm.on_signaling_offline();
    assert_eq!(b.sm.get_active_sessions().len(), 1, "已建立的会话保留");
    b.sm.viewer_close(&label, "user");
    assert_eq!(b.sm.pending_byes(), 1);
    b.tr.online.store(true, Ordering::SeqCst);
    b.sm.on_signaling_online();
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(b.sm.pending_byes(), 0);
    assert_eq!(a.sm.host_count(&[HState::Active]), 0, "被控端收到补发的 bye");

    // 离线时未建立的控制端会话：connect-error server-offline
    let r = b.sm.connect(&a.id);
    assert_eq!(r["ok"], true);
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    let label = viewer_label(&b);
    b.sm.viewer_subscribe(&label);
    b.tr.online.store(false, Ordering::SeqCst);
    b.sm.on_signaling_offline();
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "connect-error", "reason": "server-offline"})));
    assert_eq!(b.sm.connect(&a.id)["error"], "尚未连接到服务器，请稍后再试");

    // kicked：全部结束，不发 bye
    b.tr.online.store(true, Ordering::SeqCst);
    a.sm.on_server_message(&json!({"type": "incoming", "connId": "k1", "from": "222222222"}));
    a.tr.out.lock().unwrap().clear();
    a.sm.on_server_message(&json!({"type": "kicked"}));
    assert!(a.sm.host("k1").is_none());
    assert!(a.tr.out.lock().unwrap().iter().all(|m| m["type"] != "bye"));
}

#[test]
fn connect_validation_and_signal_from_check() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut b = node("222222222", "B", &clock);
    assert_eq!(b.sm.connect("12345")["error"], "设备 ID 应为 9 位数字");
    assert_eq!(b.sm.connect("222 222 222")["error"], "不能远程控制本机");
    assert_eq!(b.sm.connect("111 111\t111")["ok"], true);
    let fx = b.sm.take_effects();
    let label = fx
        .iter()
        .find_map(|e| match e {
            Effect::OpenViewer { label, title, .. } => {
                assert_eq!(title, "远程控制 111 111 111");
                Some(label.clone())
            }
            _ => None,
        })
        .unwrap();
    // 同一设备再连只聚焦
    assert_eq!(b.sm.connect("111111111")["ok"], true);
    assert!(b.sm.take_effects().iter().any(|e| matches!(e, Effect::FocusViewer { .. })));
    let conn = b.sm.controller_by_label(&label).unwrap().conn_id.clone();
    // from 不对的 challenge 丢弃
    b.sm.on_server_message(&json!({"type": "signal", "connId": conn, "from": "333333333", "data": {"kind": "challenge", "nonce": "00112233445566778899aabbccddeeff", "ys": {}}}));
    assert_eq!(b.sm.controller_by_label(&label).unwrap().state, CState::Connecting);
    // 非法 nonce 丢弃
    b.sm.on_server_message(&json!({"type": "signal", "connId": conn, "from": "111111111", "data": {"kind": "challenge", "nonce": "xyz"}}));
    assert_eq!(b.sm.controller_by_label(&label).unwrap().state, CState::Connecting);
    b.sm.on_server_message(&json!({"type": "signal", "connId": conn, "from": "111111111", "data": {"kind": "challenge", "nonce": "00112233445566778899aabbccddeeff", "ys": {}, "hostName": "对方", "hostPlatform": "win"}}));
    let c = b.sm.controller_by_label(&label).unwrap();
    assert_eq!(c.state, CState::Auth);
    assert_eq!(c.peer_platform, "win");
    // 认证前的 offer / ice 不交给 viewer
    b.sm.viewer_subscribe(&label);
    b.sm.take_effects();
    b.sm.on_server_message(&json!({"type": "signal", "connId": conn, "from": "111111111", "data": {"kind": "ice", "candidate": {}}}));
    assert!(b.sm.take_effects().is_empty());
    // 对方没有任何验证方式（ys 空）：仍发空 auth
    b.sm.viewer_submit_code(&label, "abc", false);
    let out = b.tr.out.lock().unwrap().last().cloned().unwrap();
    assert_eq!(out["data"], json!({"kind": "auth", "xs": {}, "tags": {}}));
    // 连接超时 30s：connecting 状态才生效（这里已是 auth，不应结束）
    b.sm.on_timer(&Timer::ControllerConnect(conn.clone()));
    assert_eq!(b.sm.controller_by_label(&label).unwrap().state, CState::Auth);
    // 非法的 viewer 发出：保留类型、超长
    b.tr.out.lock().unwrap().clear();
    b.sm.viewer_send_signal(&label, &json!({"kind": "auth", "xs": {}}));
    b.sm.viewer_send_signal(&label, &json!({"kind": "hangup", "pad": "x".repeat(70 * 1024)}));
    assert!(b.tr.out.lock().unwrap().is_empty());
    b.sm.viewer_send_signal(&label, &json!({"kind": "hangup"}));
    assert_eq!(b.tr.out.lock().unwrap().len(), 1, "认证前也允许 hangup");
}

#[test]
fn reconnect_on_reload_uses_new_conn_id() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    let old = b.sm.controller_by_label(&label).unwrap().conn_id.clone();
    b.sm.viewer_page_load_started(&label);
    b.sm.viewer_page_loaded(&label);
    srv.pump(&mut [&mut a, &mut b]);
    let new = b.sm.controller_by_label(&label).unwrap().conn_id.clone();
    assert_ne!(old, new);
    assert!(srv.sent_by("222222222", |m| m["type"] == "bye" && m["reason"] == "reconnect" && m["connId"] == old.as_str()).len() == 1);
    assert!(srv.sent_by("222222222", |m| m["type"] == "connect" && m["connId"] == new.as_str()).len() == 1);
}

fn native_fx(n: &Node) -> Vec<Effect> {
    n.fx.iter()
        .filter(|e| matches!(e, Effect::NativeOffer { .. } | Effect::NativeSignal { .. } | Effect::NativeStop { .. }))
        .cloned()
        .collect()
}

/// B 连 A 并认证通过，A 发 offer + ice，返回 (label, connId)
fn native_setup(srv: &mut Server, a: &mut Node, b: &mut Node) -> (String, String) {
    b.sm.native_viewer = true;
    let label = open(srv, a, b);
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", false);
    srv.pump(&mut [a, b]);
    let conn = host_started(a)[0].clone();
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_HOST}));
    a.sm.host_send_signal(
        &conn,
        &json!({"kind": "ice", "candidate": {"candidate": "candidate:1 1 udp 1 10.0.0.1 9 typ host", "sdpMid": "0"}}),
    );
    srv.pump(&mut [a, b]);
    (label, conn)
}

#[test]
fn native_viewer_routes_offer_and_ice_to_rust() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let (label, conn) = native_setup(&mut srv, &mut a, &mut b);
    // offer 交给 Rust，不交给页面；对方的 ice 在结果出来前先存着
    let fx = native_fx(&b);
    assert!(matches!(&fx[0], Effect::NativeOffer { label: l, sdp, .. } if l == &label && sdp == SDP_HOST), "{fx:?}");
    assert_eq!(fx.len(), 1);
    assert!(!viewer_msgs(&b, &label).iter().any(|m| m["kind"] == "offer" || m["kind"] == "ice"));
    // Rust 发 answer（附 fmac）；页面的 answer / ice 被忽略
    b.sm.viewer_send_signal(&label, &json!({"kind": "answer", "sdp": "v=0\r\n"}));
    b.sm.native_send_signal(&label, &conn, &json!({"kind": "answer", "sdp": SDP_VIEWER}));
    srv.pump(&mut [&mut a, &mut b]);
    let answers = srv.sent_by("222222222", |m| m["data"]["kind"] == "answer");
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0]["data"]["sdp"], SDP_VIEWER);
    assert_eq!(answers[0]["data"]["fmac"].as_str().unwrap().len(), 64);
    // 成功：页面拿到不含 SDP 的 offer，存着的 ice 交给 Rust；之后的 ice 直接给 Rust
    b.sm.native_result(&label, &conn, true, "");
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "offer", "native": true})));
    assert_eq!(native_fx(&b).iter().filter(|e| matches!(e, Effect::NativeSignal { .. })).count(), 1);
    a.sm.host_send_signal(
        &conn,
        &json!({"kind": "ice", "candidate": {"candidate": "candidate:2 1 udp 1 10.0.0.2 9 typ host", "sdpMid": "0"}}),
    );
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(native_fx(&b).iter().filter(|e| matches!(e, Effect::NativeSignal { .. })).count(), 2);
    assert!(!viewer_msgs(&b, &label).iter().any(|m| m["kind"] == "ice"));
    // 运行中出错：结束连接、本窗口以后不再用原生
    b.sm.native_failed(&label, &conn, "decode");
    srv.pump(&mut [&mut a, &mut b]);
    assert!(native_fx(&b).iter().any(|e| matches!(e, Effect::NativeStop { .. })));
    assert!(viewer_msgs(&b, &label).iter().any(|m| m["kind"] == "bye" && m["reason"].as_str().unwrap().contains("重新连接")));
    assert!(b.sm.controller_by_label(&label).unwrap().no_native);
}

#[test]
fn native_viewer_falls_back_before_answer() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let (label, conn) = native_setup(&mut srv, &mut a, &mut b);
    b.sm.native_result(&label, &conn, false, "没有 Metal 设备");
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    // 原 offer 和存着的 ice 按顺序交给页面，走 WebView 播放
    let msgs: Vec<Value> = viewer_msgs(&b, &label).into_iter().filter(|m| m["kind"] == "offer" || m["kind"] == "ice").collect();
    assert_eq!(msgs[0], json!({"kind": "offer", "sdp": SDP_HOST}));
    assert_eq!(msgs[1]["kind"], "ice");
    // 页面的 answer 照常发出
    b.sm.viewer_send_signal(&label, &json!({"kind": "answer", "sdp": SDP_VIEWER}));
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(srv.sent_by("222222222", |m| m["data"]["kind"] == "answer").len(), 1);
    // 过期的结果被忽略
    b.sm.native_result(&label, "stale", true, "");
    assert!(b.sm.take_effects().iter().all(|e| !matches!(e, Effect::ViewerSignal { .. })));
}

/// 被控端 ICE 重启（断网重连 / 中转切回直连）：重复的 offer 按原生会话的状态转交
#[test]
fn host_restart_offer_routes_by_native_state() {
    const SDP_RESTART: &str = "v=0\r\na=fingerprint:sha-256 AA:BB:CC\r\na=ice-ufrag:new\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\n";
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    // 原生会话已建好：重启 offer 交给 Rust
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let (label, conn) = native_setup(&mut srv, &mut a, &mut b);
    b.sm.native_send_signal(&label, &conn, &json!({"kind": "answer", "sdp": SDP_VIEWER}));
    b.sm.native_result(&label, &conn, true, "");
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    b.fx.clear();
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_RESTART}));
    srv.pump(&mut [&mut a, &mut b]);
    let fx = native_fx(&b);
    assert!(
        matches!(&fx[..], [Effect::NativeSignal { label: l, data }] if l == &label && data == &json!({"kind": "offer", "sdp": SDP_RESTART})),
        "{fx:?}"
    );
    assert!(!viewer_msgs(&b, &label).iter().any(|m| m["kind"] == "offer"));
    // Rust 回的第二个 answer 照常附 fmac 发出，被控端校验通过
    b.sm.native_send_signal(&label, &conn, &json!({"kind": "answer", "sdp": SDP_VIEWER}));
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(srv.sent_by("222222222", |m| m["data"]["kind"] == "answer").len(), 2);
    assert!(srv.sent_by("111111111", |m| m["type"] == "bye").is_empty(), "重启的 answer 不能被当成攻击");

    // 原生会话还在建：换成新 offer、丢掉旧 ice，回退到页面时用新 offer
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let (label, conn) = native_setup(&mut srv, &mut a, &mut b);
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_RESTART}));
    srv.pump(&mut [&mut a, &mut b]);
    b.sm.native_result(&label, &conn, false, "没有 Metal 设备");
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    let msgs: Vec<Value> = viewer_msgs(&b, &label).into_iter().filter(|m| m["kind"] == "offer" || m["kind"] == "ice").collect();
    assert_eq!(msgs, vec![json!({"kind": "offer", "sdp": SDP_RESTART})]);

    // 页面（WebView）播放：重启 offer 交给页面
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", false);
    srv.pump(&mut [&mut a, &mut b]);
    let conn = host_started(&a)[0].clone();
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_HOST}));
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_RESTART}));
    srv.pump(&mut [&mut a, &mut b]);
    let offers: Vec<Value> = viewer_msgs(&b, &label).into_iter().filter(|m| m["kind"] == "offer").collect();
    assert_eq!(offers, vec![json!({"kind": "offer", "sdp": SDP_HOST}), json!({"kind": "offer", "sdp": SDP_RESTART})]);
    assert!(native_fx(&b).is_empty());
}

/// 审查问题：旧连接的原生结果晚到时，不能把新连接 Pending 状态里的 offer / ice 丢掉；NativeStop 只停旧连接
#[test]
fn stale_native_result_keeps_current_pending() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let (label, conn) = native_setup(&mut srv, &mut a, &mut b);
    let _ = b.sm.take_effects();
    assert!(b.sm.native_pending(&label, &conn));
    // 旧连接（已被「重新连接」替换）的会话建好了
    b.sm.native_result(&label, "old-conn", true, "");
    let fx = b.sm.take_effects();
    assert!(
        fx.iter().any(|e| matches!(e, Effect::NativeStop { label: l, conn_id } if l == &label && conn_id == "old-conn")),
        "只停旧连接：{fx:?}"
    );
    assert!(b.sm.native_pending(&label, &conn), "当前连接仍在等结果");
    assert!(!b.sm.native_pending(&label, "old-conn"));
    // 当前连接的结果照常生效：页面拿到原生 offer，存着的 ice 交给 Rust
    b.sm.native_result(&label, &conn, true, "");
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m == &json!({"kind": "offer", "native": true})));
    assert_eq!(native_fx(&b).iter().filter(|e| matches!(e, Effect::NativeSignal { .. })).count(), 1);
    assert!(!native_fx(&b).iter().any(|e| matches!(e, Effect::NativeStop { .. })));
}

// ---------------------------------------------------------------- 控制端「记住密码」（docs/protocol.md）

const FIXED: &str = "Fixed#123";

fn fixed_host(id: &str, clock: &Arc<FakeClock>) -> Node {
    let mut a = node(id, "被控端", clock);
    a.sm.store.data.verify_mode = "both".into();
    a.sm.store.set_fixed_password(FIXED);
    a
}

fn viewer_node(clock: &Arc<FakeClock>) -> Node {
    let mut b = node("222222222", "控制端", clock);
    b.sm.store.set_vault(Arc::new(FakeVault));
    b
}

fn last_kind(n: &Node, label: &str, kind: &str) -> Value {
    viewer_msgs(n, label).into_iter().rfind(|m| m["kind"] == kind).unwrap_or(Value::Null)
}

/// 结束这个控制会话并关窗
fn close(srv: &mut Server, a: &mut Node, b: &mut Node, label: &str) {
    b.sm.viewer_close(label, "closed");
    b.sm.viewer_window_closed(label);
    srv.pump(&mut [a, b]);
}

#[test]
fn remember_fixed_password_then_auto_auth() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = fixed_host("111111111", &clock);
    let mut b = viewer_node(&clock);
    let mut srv = Server::default();

    // 第一次：手动输入固定密码、勾记住 → 保存（设备还不在历史里也先记上），不明文落盘
    let label = open(&mut srv, &mut a, &mut b);
    assert_eq!(last_kind(&b, &label, "challenge")["autoAuth"], false);
    b.sm.viewer_submit_code(&label, FIXED, true);
    srv.pump(&mut [&mut a, &mut b]);
    let res = last_kind(&b, &label, "auth-result");
    assert_eq!(res["ok"], true);
    assert_eq!(res["pwSaved"], true);
    assert!(b.sm.store.has_device_password("111111111"));
    let cfg = std::fs::read_to_string(b.sm.store.file()).unwrap();
    assert!(!cfg.contains(FIXED), "密码不明文落盘");
    let dev = b.sm.devices_with_presence();
    assert_eq!(dev[0]["savedPassword"], true);
    assert!(dev[0].get("savedPw").is_none(), "界面只拿到布尔值");
    close(&mut srv, &mut a, &mut b, &label);

    // 第二次：不弹框，只用 fixed 份额自动认证
    let label = open(&mut srv, &mut a, &mut b);
    assert_eq!(last_kind(&b, &label, "challenge")["autoAuth"], true);
    let auth = srv.sent_by("222222222", |m| m["data"]["kind"] == "auth").pop().unwrap();
    let xs = auth["data"]["xs"].as_object().unwrap();
    assert_eq!(xs.keys().collect::<Vec<_>>(), ["fixed"], "保存的密码只回应 fixed 份额，不拿它去碰临时码");
    let res = last_kind(&b, &label, "auth-result");
    assert_eq!(res["ok"], true);
    assert_eq!(res["autoAuth"], true);
    assert_eq!(a.sm.get_active_sessions().len(), 1);
    close(&mut srv, &mut a, &mut b, &label);

    // 对方改了密码：自动认证失败 → 清除、提示「已失效」、新 challenge 照常弹框（不再自动试）
    a.sm.store.set_fixed_password("New#4567");
    let label = open(&mut srv, &mut a, &mut b);
    let res = last_kind(&b, &label, "auth-result");
    assert_eq!(res["ok"], false);
    assert_eq!(res["reason"], "bad-code");
    assert_eq!(res["savedInvalid"], true);
    assert!(!b.sm.store.has_device_password("111111111"), "失效的密码已清除");
    assert!(b.fx.iter().any(|e| matches!(e, Effect::Devices)));
    let ch: Vec<Value> = viewer_msgs(&b, &label).into_iter().filter(|m| m["kind"] == "challenge").collect();
    assert_eq!(ch.len(), 2);
    assert_eq!(ch[1]["autoAuth"], false, "每个会话只自动试一次");
    // 手动输入新密码、不勾记住 → 不保存
    b.sm.viewer_submit_code(&label, "New#4567", false);
    srv.pump(&mut [&mut a, &mut b]);
    let res = last_kind(&b, &label, "auth-result");
    assert_eq!((res["ok"].clone(), res["pwSaved"].clone()), (json!(true), json!(false)));
    assert!(!b.sm.store.has_device_password("111111111"));
}

#[test]
fn temp_code_never_saved_and_unchecked_clears() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = fixed_host("111111111", &clock);
    let mut b = viewer_node(&clock);
    let mut srv = Server::default();
    // 临时验证码 + 勾记住：不保存
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", true);
    srv.pump(&mut [&mut a, &mut b]);
    let res = last_kind(&b, &label, "auth-result");
    assert_eq!((res["ok"].clone(), res["pwSaved"].clone()), (json!(true), json!(false)));
    assert!(!b.sm.store.has_device_password("111111111"), "临时验证码每次会变，不保存");
    close(&mut srv, &mut a, &mut b, &label);
    // 临时码在结束后刷新了，下次用固定密码保存
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_submit_code(&label, FIXED, true);
    srv.pump(&mut [&mut a, &mut b]);
    assert!(b.sm.store.has_device_password("111111111"));
    close(&mut srv, &mut a, &mut b, &label);
    // 对方关了固定密码（ys 里没有 fixed）：不自动试（不消耗对方的失败次数），保存的密码保留
    a.sm.store.data.verify_mode = "temp".into();
    let label = open(&mut srv, &mut a, &mut b);
    assert_eq!(last_kind(&b, &label, "challenge")["autoAuth"], false);
    assert!(srv
        .sent_by("222222222", |m| m["data"]["kind"] == "auth" && m["connId"] == b.sm.controller_by_label(&label).unwrap().conn_id.as_str())
        .is_empty());
    assert!(b.sm.store.has_device_password("111111111"));
    // 手动输入临时码、没勾记住 → 清除以前保存的
    let code = a.sm.store.data.temp_code.clone();
    b.sm.viewer_submit_code(&label, &code, false);
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(last_kind(&b, &label, "auth-result")["ok"], true);
    assert!(!b.sm.store.has_device_password("111111111"), "没勾记住密码：清除以前保存的");
}

#[test]
fn old_host_without_matched_still_saves_fixed() {
    // 0.1.9 及更早的被控端 auth-result 没有 matched：via 已被 confirm 认证，照样保存；matched 与 via 不一致则不保存
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    for (matched, want) in [(None, true), (Some(json!("temp")), false)] {
        let mut a = fixed_host("111111111", &clock);
        let mut b = viewer_node(&clock);
        let mut srv = Server::default();
        let label = open(&mut srv, &mut a, &mut b);
        b.sm.viewer_submit_code(&label, FIXED, true);
        // 被控端回包在路由前改写：去掉 / 篡改 matched
        let out: Vec<Value> = std::mem::take(&mut *b.tr.out.lock().unwrap());
        for m in out {
            srv.route(&mut [&mut a, &mut b], "222222222", &m);
        }
        let mut host_out: Vec<Value> = std::mem::take(&mut *a.tr.out.lock().unwrap());
        for m in host_out.iter_mut() {
            if m["data"]["kind"] == "auth-result" {
                let o = m["data"].as_object_mut().unwrap();
                o.remove("matched");
                if let Some(v) = &matched {
                    o.insert("matched".into(), v.clone());
                }
            }
        }
        for m in host_out {
            srv.route(&mut [&mut a, &mut b], "111111111", &m);
        }
        srv.pump(&mut [&mut a, &mut b]);
        assert_eq!(last_kind(&b, &label, "auth-result")["ok"], true);
        assert_eq!(b.sm.store.has_device_password("111111111"), want, "matched = {matched:?}");
    }
}

/// TB-3522：同一设备断开后（窗口停在「已断开」页）再从主界面连接，复用原窗口，不再多开一个
#[test]
fn connect_again_after_ended_reuses_window() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    let old = b.sm.controller_by_label(&label).unwrap().conn_id.clone();
    // 网络中断等：viewer 判定会话结束，窗口保留
    b.sm.viewer_ended(&label, "ice-failed");
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(b.sm.controller_by_label(&label).unwrap().state, CState::Ended);
    b.sm.take_effects();
    b.fx.clear();
    // 主界面再点连接同一设备
    assert_eq!(b.sm.connect("111111111")["ok"], true);
    let fx = b.sm.take_effects();
    assert!(!fx.iter().any(|e| matches!(e, Effect::OpenViewer { .. })), "不应再开新窗口: {fx:?}");
    assert!(fx.iter().any(|e| matches!(e, Effect::ReloadViewer { label: l } if *l == label)));
    assert!(fx.iter().any(|e| matches!(e, Effect::FocusViewer { label: l } if *l == label)));
    // 窗口重载完成 → 用新 connId 重新发起
    b.sm.viewer_page_load_started(&label);
    b.sm.viewer_page_loaded(&label);
    srv.pump(&mut [&mut a, &mut b]);
    let new = b.sm.controller_by_label(&label).unwrap().conn_id.clone();
    assert_ne!(old, new);
    assert!(srv.sent_by("222222222", |m| m["type"] == "connect" && m["connId"] == new.as_str()).len() == 1);
}

/// 已在关闭中的断开窗口不复用，照常开新窗口
#[test]
fn connect_after_closing_window_opens_new() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "A", &clock);
    let mut b = node("222222222", "B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_close(&label, "user");
    srv.pump(&mut [&mut a, &mut b]);
    b.sm.take_effects();
    assert_eq!(b.sm.connect("111111111")["ok"], true);
    let fx = b.sm.take_effects();
    assert!(fx.iter().any(|e| matches!(e, Effect::OpenViewer { label: l, .. } if *l != label)));
    assert!(!fx.iter().any(|e| matches!(e, Effect::ReloadViewer { .. })));
}

/// 服务器中转已满：两端这次都只用 STUN；连上后两端报告是否走中转（转告服务器，不发给对方）
#[test]
fn relay_full_strips_turn_and_reports_relay() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server { relay_full: true, ..Default::default() };
    let label = open(&mut srv, &mut a, &mut b);
    assert!(viewer_msgs(&b, &label).iter().any(|m| m["kind"] == "relay-full"), "页面收到 relay-full");
    let vs = b.sm.viewer_get_session(&label).unwrap();
    assert_eq!(vs["relayFull"], true);
    assert_eq!(vs["iceServers"], json!([{"urls": "stun:s.example:3478"}]), "控制端去掉 TURN");
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", false);
    srv.pump(&mut [&mut a, &mut b]);
    let ice = a.fx.iter().find_map(|e| match e {
        Effect::HostStart { ice_servers, .. } => Some(ice_servers.clone()),
        _ => None,
    });
    assert_eq!(ice, Some(json!([{"urls": "stun:s.example:3478"}])), "被控端也去掉 TURN");
    let conn = host_started(&a)[0].clone();

    // 报告是否走中转：发给服务器 session-relay，不转给对方
    b.sm.viewer_send_signal(&label, &json!({"kind": "relay", "on": true}));
    a.sm.host_send_signal(&conn, &json!({"kind": "relay", "on": false}));
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(
        srv.sent_by("222222222", |m| m["type"] == "session-relay"),
        vec![json!({"type": "session-relay", "connId": conn, "on": true})]
    );
    assert_eq!(
        srv.sent_by("111111111", |m| m["type"] == "session-relay"),
        vec![json!({"type": "session-relay", "connId": conn, "on": false})]
    );
    assert!(srv.sent_by("222222222", |m| m["data"]["kind"] == "relay").is_empty(), "不发给对方");
    assert!(srv.sent_by("111111111", |m| m["data"]["kind"] == "relay").is_empty(), "不发给对方");
}

/// 中转没满：照常带 TURN
#[test]
fn relay_not_full_keeps_turn() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    let vs = b.sm.viewer_get_session(&label).unwrap();
    assert_eq!(vs["relayFull"], false);
    assert_eq!(vs["iceServers"].as_array().unwrap().len(), 2);
}

/// 信令离线期间（如切换网络）发的 signal 先暂存，上线后补发；过期的丢弃
#[test]
fn offline_signals_flushed_on_online() {
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let label = open(&mut srv, &mut a, &mut b);
    b.sm.viewer_submit_code(&label, "LR7BWUPQ", false);
    srv.pump(&mut [&mut a, &mut b]);
    let conn = host_started(&a)[0].clone();
    a.tr.online.store(false, Ordering::SeqCst);
    a.sm.on_signaling_offline();
    a.sm.host_send_signal(&conn, &json!({"kind": "ice", "candidate": "old"}));
    clock.0.fetch_add(25_000, Ordering::SeqCst);
    a.sm.host_send_signal(&conn, &json!({"kind": "ice", "candidate": "new"}));
    assert_eq!(a.sm.pending_signals(), 2);
    a.tr.online.store(true, Ordering::SeqCst);
    a.sm.on_signaling_online();
    srv.pump(&mut [&mut a, &mut b]);
    assert_eq!(a.sm.pending_signals(), 0);
    let ice: Vec<Value> = viewer_msgs(&b, &label).into_iter().filter(|m| m["kind"] == "ice").collect();
    assert_eq!(ice, vec![json!({"kind": "ice", "candidate": "new"})]);
}

/// 被控端判断是网络中断时，重启 offer 带 rebind:true，要原样转给原生控制端（让它重新绑定网卡）；为假时不带这个字段
#[test]
fn host_restart_offer_keeps_rebind() {
    const SDP_RESTART: &str = "v=0\r\na=fingerprint:sha-256 AA:BB:CC\r\na=ice-ufrag:new\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\n";
    let clock = Arc::new(FakeClock(AtomicU64::new(1_000_000)));
    let mut a = node("111111111", "主机A", &clock);
    let mut b = node("222222222", "主机B", &clock);
    let mut srv = Server::default();
    let (label, conn) = native_setup(&mut srv, &mut a, &mut b);
    b.sm.native_send_signal(&label, &conn, &json!({"kind": "answer", "sdp": SDP_VIEWER}));
    b.sm.native_result(&label, &conn, true, "");
    let fx = b.sm.take_effects();
    b.fx.extend(fx);
    b.fx.clear();
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_RESTART, "rebind": true}));
    srv.pump(&mut [&mut a, &mut b]);
    let fx = native_fx(&b);
    assert!(
        matches!(&fx[..], [Effect::NativeSignal { label: l, data }] if l == &label && data == &json!({"kind": "offer", "sdp": SDP_RESTART, "rebind": true})),
        "{fx:?}"
    );
    b.fx.clear();
    a.sm.host_send_signal(&conn, &json!({"kind": "offer", "sdp": SDP_RESTART, "rebind": false}));
    srv.pump(&mut [&mut a, &mut b]);
    let fx = native_fx(&b);
    assert!(
        matches!(&fx[..], [Effect::NativeSignal { data, .. }] if data == &json!({"kind": "offer", "sdp": SDP_RESTART})),
        "{fx:?}"
    );
}
