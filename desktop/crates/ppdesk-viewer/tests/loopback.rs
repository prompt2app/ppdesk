//! 进程内回环（无窗口）：ppdesk-host 被控端（测试画面 + VideoToolbox / Media Foundation 编码）↔ 原生控制端会话
//! （webrtc-rs answerer + 组帧 + VT / MF 解码），呈现用 NullPresenter。验证协商、出帧、DataChannel、ctrl 往返、丢包下的 NACK 恢复和延迟测量钩子。
//! Windows 上没有 Media Foundation（Server 未装媒体基础）时编码器建不起来，测试只打印原因后跳过。
#![cfg(any(target_os = "macos", windows))]

use ppdesk_host::{FakePanic, HostConfig, HostEnv, HostSession};
use ppdesk_viewer::pipeline::NullPresenter;
use ppdesk_viewer::present::Layout;
use ppdesk_viewer::session::{ViewerConfig, ViewerEnv, ViewerSession};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

struct HEnv(mpsc::UnboundedSender<Value>);

impl HostEnv for HEnv {
    fn send_signal(&self, _conn_id: &str, data: Value) {
        let _ = self.0.send(data);
    }
    fn session_ready(&self, _conn_id: &str) {}
    fn close(&self, conn_id: &str, reason: &str) {
        eprintln!("host close {conn_id} {reason}");
    }
    fn read_clipboard(&self) -> String {
        String::new()
    }
    fn write_clipboard(&self, _text: &str) {}
    fn download_dir(&self) -> std::path::PathBuf {
        std::env::temp_dir()
    }
}

#[derive(Default)]
struct VEnv {
    to_host: Mutex<Option<mpsc::UnboundedSender<Value>>>,
    events: Mutex<Vec<(String, Value)>>,
    fatal: Mutex<Option<String>>,
}

impl ViewerEnv for VEnv {
    fn send_signal(&self, data: Value) {
        if let Some(tx) = self.to_host.lock().unwrap().as_ref() {
            let _ = tx.send(data);
        }
    }
    fn emit(&self, event: &str, payload: Value) {
        self.events.lock().unwrap().push((event.to_string(), payload));
    }
    fn fatal(&self, detail: &str) {
        *self.fatal.lock().unwrap() = Some(detail.to_string());
    }
}

struct Pair {
    viewer: ViewerSession,
    env: Arc<VEnv>,
    pump: tokio::task::JoinHandle<()>,
}

/// Windows：没有 H.264 编码 / 解码 MFT 时跳过（只打印原因）
fn skip() -> bool {
    #[cfg(windows)]
    {
        if !ppdesk_viewer::win::h264_available() {
            eprintln!("[loopback] 没有 H.264 解码 MFT：跳过");
            return true;
        }
    }
    false
}

async fn connect(loss: f64) -> Pair {
    let dir = std::env::temp_dir().join(format!("ppdesk-loopback-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let cfg = HostConfig {
        conn_id: "loop".into(),
        peer_id: "123456789".into(),
        peer_platform: "mac".into(),
        ice_servers: json!([]),
        quality: "balanced".into(),
        host_platform: if cfg!(windows) { "win" } else { "mac" }.into(),
        fake_screens: 1,
        fake_input: true,
        fake_loss: 0.0,
        fake_net_loss: loss,
        fake_panic: FakePanic::None,
        fake_cursor_in_frame: false,
        user_data: dir,
    };
    let (htx, mut hrx) = mpsc::unbounded_channel::<Value>();
    let host = HostSession::start(cfg, Arc::new(HEnv(htx)));
    // 等 offer（之前的 ice 先存着）
    let mut early = vec![];
    let offer = loop {
        let m = tokio::time::timeout(Duration::from_secs(20), hrx.recv()).await.expect("等 offer 超时").expect("host 通道关闭");
        if m["kind"] == "offer" {
            break m["sdp"].as_str().unwrap().to_string();
        }
        early.push(m);
    };
    let env = Arc::new(VEnv::default());
    let (vtx, mut vrx) = mpsc::unbounded_channel::<Value>();
    *env.to_host.lock().unwrap() = Some(vtx);
    let viewer = ViewerSession::start(
        ViewerConfig { conn_id: "loop".into(), ice_servers: json!([]), offer_sdp: offer, relay_only: false },
        env.clone(),
        Box::new(NullPresenter),
    )
    .await
    .expect("原生控制端启动");
    viewer.set_layout(Layout { view_w: 1280.0, view_h: 720.0, dpr: 1.0, visible: true, ..Default::default() });
    for m in early {
        viewer.signal(m);
    }
    let (itx, mut irx) = mpsc::unbounded_channel::<Value>();
    // 中转：viewer → host 的 answer / ice；host → viewer 的 ice（交给测试主体转给 viewer）
    let pump = tokio::spawn(async move {
        loop {
            tokio::select! {
                m = vrx.recv() => match m { Some(m) => host.signal(m), None => break },
                m = hrx.recv() => match m { Some(m) => { let _ = itx.send(m); } None => break },
            }
        }
        host.stop();
    });
    let v = &viewer;
    // host 的 ice 很快就发完；先转一会儿
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), irx.recv()).await {
            Ok(Some(m)) => v.signal(m),
            Ok(None) => break,
            Err(_) => {
                if v.pipe_stats().frames_decoded > 0 {
                    break;
                }
            }
        }
    }
    tokio::spawn(async move { while irx.recv().await.is_some() {} });
    Pair { viewer, env, pump }
}

async fn wait<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "等待超时：{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
}

fn events(env: &VEnv, name: &str) -> Vec<Value> {
    env.events.lock().unwrap().iter().filter(|(e, _)| e == name).map(|(_, d)| d.clone()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_viewer_loopback() {
    if skip() {
        return;
    }
    let p = connect(0.0).await;
    let s = wait("解码并呈现 60 帧", 30, || {
        let s = p.viewer.pipe_stats();
        (s.frames_decoded >= 60 && s.frames_presented >= 60).then_some(s)
    })
    .await;
    assert_eq!((s.width, s.height), (1280, 720));
    let want = if cfg!(windows) { "MediaFoundation" } else { "VideoToolbox" };
    assert!(s.decoder.starts_with(want), "{}", s.decoder);
    eprintln!("[loopback] 解码器 {}", s.decoder);
    assert_eq!(s.decode_errors, 0);
    let q = p.viewer.attach();
    let labels: Vec<String> =
        q.iter().filter(|e| e["e"] == "native:dc-open").map(|e| e["d"]["label"].as_str().unwrap().to_string()).collect();
    for l in ["ctrl", "file", "input"] {
        assert!(labels.iter().any(|x| x == l), "缺通道 {l}：{labels:?}");
    }
    assert!(q.iter().any(|e| e["e"] == "native:video" && e["d"]["width"] == 1280));
    assert!(q.iter().any(|e| e["e"] == "native:dc-msg" && e["d"]["text"].as_str().unwrap_or("").contains("\"displays\"")));
    // ctrl 往返：ping → pong（接上之后事件直接 emit）
    p.viewer.send_text("ctrl", &json!({"t": "ping", "ts": 42}).to_string()).await.expect("发 ping");
    wait("收到 pong", 10, || events(&p.env, "native:dc-msg").into_iter().find(|d| d["text"].as_str().unwrap_or("").contains("\"pong\"")))
        .await;
    // 二进制发送（文件分片）
    let file = json!({"t": "file-start", "id": "f1", "name": "loop.bin", "size": 40000}).to_string();
    p.viewer.send_text("file", &file).await.unwrap();
    p.viewer.send_binary("file", &vec![7u8; 40000]).await.unwrap();
    p.viewer.send_text("file", &json!({"t": "file-end", "id": "f1"}).to_string()).await.unwrap();
    let done = wait("文件保存完成", 10, || {
        events(&p.env, "native:dc-msg").into_iter().find(|d| d["text"].as_str().unwrap_or("").contains("file-done"))
    })
    .await;
    let msg: Value = serde_json::from_str(done["text"].as_str().unwrap()).unwrap();
    let path = msg["path"].as_str().expect("保存路径");
    assert_eq!(std::fs::metadata(path).unwrap().len(), 40000);
    let _ = std::fs::remove_file(path);
    // 统计
    let st = p.viewer.stats().await;
    if std::env::var("LOOPBACK_DUMP").is_ok() {
        eprintln!("{}", serde_json::to_string_pretty(&st).unwrap());
    }
    let inbound = st.as_array().unwrap().iter().find(|v| v["type"] == "inbound-rtp").cloned().expect("inbound-rtp");
    assert!(inbound["framesDecoded"].as_u64().unwrap() >= 60);
    assert!(inbound["bytesReceived"].as_u64().unwrap() > 0);
    assert!(st.as_array().unwrap().iter().any(|v| v["type"] == "candidate-pair"));
    // 延迟测量钩子：读测试画面条码
    p.viewer.measure(true);
    let lat = wait("延迟样本", 15, || {
        let l = p.viewer.lat_samples();
        (l.len() >= 60).then_some(l)
    })
    .await;
    let total = median(lat.iter().map(|s| s.presented as f64 - s.capture as f64).collect());
    let net = median(lat.iter().map(|s| s.recv as f64 - s.capture as f64).collect());
    let dec = median(lat.iter().map(|s| s.decoded as f64 - s.assembled as f64).collect());
    eprintln!("[loopback] 抓屏→上屏中位 {total}ms（抓屏→首包 {net}ms，解码 {dec}ms），样本 {}", lat.len());
    assert!((0.0..500.0).contains(&total), "{total}");
    assert!(p.env.fatal.lock().unwrap().is_none());
    p.viewer.close().await;
    p.pump.abort();
}

async fn loss_case(loss: f64, min_frames: u64) {
    if skip() {
        return;
    }
    let p = connect(loss).await;
    let before = wait("丢包 5% 下出帧", 30, || {
        let s = p.viewer.pipe_stats();
        (s.frames_decoded >= 30).then_some(s)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let s = p.viewer.pipe_stats();
    eprintln!(
        "[loopback] 丢包 {}%：4 秒内解码 {} 帧，缺包 {}，NACK {} 次，恢复 {}，放弃 {}，PLI {}，冻结 {}",
        loss * 100.0,
        s.frames_decoded - before.frames_decoded,
        s.asm.missing,
        s.asm.nack_count,
        s.asm.recovered,
        s.asm.giveups,
        s.asm.pli_count,
        s.freeze_count
    );
    // 两端都是 Rust：offer 带 FlexFEC，answer 应协商上（PPDESK_FLEXFEC=0 时两端都不开）
    let fec_off = std::env::var("PPDESK_FLEXFEC").is_ok_and(|v| v.trim() == "0");
    let st = p.viewer.stats().await;
    let fec = st.as_array().unwrap().iter().find_map(|v| v.pointer("/ppdeskNative/flexfec").and_then(|f| f.as_bool()));
    eprintln!("[loopback] FlexFEC {:?}", fec);
    assert_eq!(fec, Some(!fec_off), "FlexFEC 协商状态");
    assert!(s.frames_decoded - before.frames_decoded >= min_frames, "丢包下应持续出帧");
    assert!(s.asm.nack_count > 0 && s.asm.recovered > 0, "应发 NACK 并恢复");
    assert!(p.env.fatal.lock().unwrap().is_none());
    p.viewer.close().await;
    p.pump.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_viewer_recovers_from_5pct_loss() {
    loss_case(0.05, 20).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_viewer_survives_20pct_loss() {
    loss_case(0.20, 10).await;
}

/// 诊断（手动跑）：LOOPBACK_DIAG_LOSS=0.12 cargo test -p ppdesk-viewer --test loopback diag_loss -- --ignored --nocapture
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn diag_loss() {
    if skip() {
        return;
    }
    let loss: f64 = std::env::var("LOOPBACK_DIAG_LOSS").ok().and_then(|v| v.parse().ok()).unwrap_or(0.12);
    let secs: u64 = std::env::var("LOOPBACK_DIAG_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let p = connect(loss).await;
    wait("出帧", 30, || (p.viewer.pipe_stats().frames_decoded >= 10).then_some(())).await;
    let a = p.viewer.pipe_stats();
    tokio::time::sleep(Duration::from_secs(secs)).await;
    let s = p.viewer.pipe_stats();
    let d = |x: u64, y: u64| x - y;
    eprintln!(
        "[diag] loss {:.0}% {}s: 解码 {} 关键帧 {} 解码错误 {} 积压重同步 {} 冻结 {} ({:.0}ms) | 包 {} 重复 {} 迟到 {} 缺 {} NACK次 {} NACK包 {} 恢复 {} 放弃 {} PLI {} 跳帧 {} 解包错 {} 组帧 {}",
        loss * 100.0,
        secs,
        d(s.frames_decoded, a.frames_decoded),
        d(s.key_frames_decoded, a.key_frames_decoded),
        d(s.decode_errors, a.decode_errors),
        d(s.backlog_resyncs, a.backlog_resyncs),
        d(s.freeze_count, a.freeze_count),
        s.total_freezes_ms - a.total_freezes_ms,
        d(s.asm.packets, a.asm.packets),
        d(s.asm.duplicates, a.asm.duplicates),
        d(s.asm.late, a.asm.late),
        d(s.asm.missing, a.asm.missing),
        d(s.asm.nack_count, a.asm.nack_count),
        d(s.asm.nack_packets, a.asm.nack_packets),
        d(s.asm.recovered, a.asm.recovered),
        d(s.asm.giveups, a.asm.giveups),
        d(s.asm.pli_count, a.asm.pli_count),
        d(s.asm.skipped_frames, a.asm.skipped_frames),
        d(s.asm.depack_errors, a.asm.depack_errors),
        d(s.asm.frames, a.asm.frames),
    );
    p.viewer.close().await;
    p.pump.abort();
}
