//! 原生控制端会话（SPEC-RS §18.3–18.5）：webrtc-rs 作为 answerer。
//! - answer 只含一个编码：按 offer 里的顺序选第一个本机能解的（Electron 被控端 → VP8，Rust 被控端 → H.264），
//!   用 offer 的 PT 和 fmtp 注册，保证双方对得上；反馈声明 nack / nack pli / ccm fir / transport-cc；
//! - 不用 webrtc-rs 的 NACK 生成器和抖动缓冲：RTP 直接交给 [`crate::pipeline`]，由组帧器决定 NACK / PLI，本模块只负责写 RTCP；
//! - SDP 与 DTLS 指纹不经过页面；offer 的指纹先由 SessionManager 用 fmac 校验，这里再确认 webrtc-rs 用到的指纹都在其中；
//! - DataChannel、连接状态、画面尺寸以事件交给页面里的 NativePeer 垫片（[`ViewerEnv::emit`]）；
//!   页面接上之前产生的事件按顺序排队，接上时一次交出（[`ViewerSession::attach`]）。

use crate::depack::Codec;
use crate::pipeline::{LatSample, PipeEvent, PipeStats, Pipeline};
use crate::present::{Layout, Presenter};
use crate::{assembler::RtpIn, decode};
use rtc::peer_connection::configuration::setting_engine::SctpMaxMessageSize;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceCandidate;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtcp::transport_feedbacks::transport_layer_nack::{nack_pairs_from_sequence_numbers, TransportLayerNack};
use rtc::rtp_transceiver::rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::statistics::report::RTCStatsReportEntry;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    configure_rtcp_reports, configure_twcc_receiver_only, MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfigurationBuilder, RTCIceConnectionState, RTCPeerConnectionIceEvent, RTCPeerConnectionState, SettingEngineBuilder, StatsSelector,
};

/// 页面接上之前最多排队的事件数（超过后丢最早的 dc 消息之外的事件也没有意义：直接结束排队）
const MAX_PAGE_QUEUE: usize = 4000;
/// 页面一次发来的二进制数据按这个大小切成 DataChannel 消息（与 rtc-common.js 的文件分片相同）
/// 视频看门狗：连接已通、但连续这么久一个视频 RTP 包都没收到，就认为视频断了。
/// 被控端画面静止时也按 IDLE_FPS（5fps）补帧，正常情况下不会有这么长的空档
const VIDEO_STALL_MS: u64 = 5_000;
/// 连接刚恢复（connected）后先等这么久，给 ICE 重启后的视频留出恢复时间，再判断是否断流
const VIDEO_STALL_GRACE_MS: u64 = 3_000;
/// 看门狗第 n 次请求恢复后，至少隔多久才能发下一次（最后一档一直重复）
const VIDEO_STALL_BACKOFF_MS: [u64; 3] = [10_000, 20_000, 30_000];

pub const BIN_CHUNK: usize = 16 * 1024;

pub struct ViewerConfig {
    pub conn_id: String,
    pub ice_servers: Value,
    pub offer_sdp: String,
    /// 只用 TURN 中转候选（测试开关 PPDESK_RELAY_ONLY，正式包恒为 false）
    pub relay_only: bool,
}

pub trait ViewerEnv: Send + Sync + 'static {
    /// 发信令给对方（answer / ice），由 SessionManager 加 fmac 后经服务器转发
    fn send_signal(&self, data: Value);
    /// 发给页面的事件（`native:*`）
    fn emit(&self, event: &str, payload: Value);
    /// 原生管线出现不可恢复的错误（只调用一次）：外层结束会话、下次连接改用 WebView 播放
    fn fatal(&self, detail: &str);
}

/// offer 里 FlexFEC-03 修复流的 (PT, fmtp)：有就一起注册，answer 里带上它对方才会发修复包
pub fn flexfec_in_offer(sdp: &str) -> Option<(u8, String)> {
    let mut pt = None;
    for line in sdp.lines().map(|l| l.trim_end_matches('\r')) {
        if let Some((p, name)) = line.strip_prefix("a=rtpmap:").and_then(|r| r.split_once(' ')) {
            if pt.is_none() && name.to_ascii_lowercase().starts_with("flexfec-03/") {
                pt = p.parse::<u8>().ok();
            }
        }
    }
    let pt = pt?;
    let prefix = format!("a=fmtp:{pt} ");
    let fmtp = sdp.lines().find_map(|l| l.trim_end_matches('\r').strip_prefix(prefix.as_str()).map(str::to_string)).unwrap_or_default();
    Some((pt, fmtp))
}

/// offer 里本机能解的第一个视频编码：(编码, PT, rtpmap 名, fmtp)
pub fn choose_codec(sdp: &str) -> Option<(Codec, u8, String, String)> {
    let mut order: Vec<u8> = vec![];
    let mut in_video = false;
    let mut rtpmap: HashMap<u8, String> = HashMap::new();
    let mut fmtp: HashMap<u8, String> = HashMap::new();
    for line in sdp.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(m) = line.strip_prefix("m=") {
            in_video = m.starts_with("video ");
            if in_video && order.is_empty() {
                order = m.split_whitespace().skip(3).filter_map(|p| p.parse().ok()).collect();
            }
            continue;
        }
        if !in_video {
            continue;
        }
        if let Some(r) = line.strip_prefix("a=rtpmap:") {
            if let Some((pt, name)) = r.split_once(' ') {
                if let Ok(pt) = pt.parse() {
                    rtpmap.entry(pt).or_insert_with(|| name.to_string());
                }
            }
        } else if let Some(r) = line.strip_prefix("a=fmtp:") {
            if let Some((pt, p)) = r.split_once(' ') {
                if let Ok(pt) = pt.parse() {
                    fmtp.entry(pt).or_insert_with(|| p.to_string());
                }
            }
        }
    }
    for pt in order {
        let Some(name) = rtpmap.get(&pt) else { continue };
        let lname = name.to_ascii_lowercase();
        let f = fmtp.get(&pt).cloned().unwrap_or_default();
        let codec = if lname.starts_with("vp8/") {
            Codec::Vp8
        } else if lname.starts_with("h264/") {
            // 只支持 packetization-mode=1（单 NAL、STAP-A、FU-A）
            let pm1 = f.split(';').any(|kv| kv.trim() == "packetization-mode=1");
            if !pm1 {
                continue;
            }
            Codec::H264
        } else {
            continue;
        };
        if decode::supported(codec) {
            return Some((codec, pt, name.clone(), f));
        }
    }
    None
}

enum Ev {
    State(RTCPeerConnectionState),
    Ice(RTCIceConnectionState),
    Candidate(Value),
    Dc(Arc<dyn DataChannel>),
    Track(Arc<dyn TrackRemote>),
    DcEvent(String, DataChannelEvent),
    Pipe(PipeEvent),
    Signal(Value),
    Close,
}

struct Handler(mpsc::UnboundedSender<Ev>);

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, ev: RTCPeerConnectionIceEvent) {
        if let Some(c) = ppdesk_rtc::candidate_json(&ev) {
            let _ = self.0.send(Ev::Candidate(c));
        }
    }
    async fn on_ice_connection_state_change(&self, s: RTCIceConnectionState) {
        let _ = self.0.send(Ev::Ice(s));
    }
    async fn on_connection_state_change(&self, s: RTCPeerConnectionState) {
        let _ = self.0.send(Ev::State(s));
    }
    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let _ = self.0.send(Ev::Dc(dc));
    }
    async fn on_track(&self, t: Arc<dyn TrackRemote>) {
        let _ = self.0.send(Ev::Track(t));
    }
}

#[derive(Default)]
struct PageQueue {
    attached: bool,
    queue: Vec<Value>,
}

struct Shared {
    pc: Arc<dyn PeerConnection>,
    dcs: tokio::sync::Mutex<HashMap<String, Arc<dyn DataChannel>>>,
    pipeline: Mutex<Option<Pipeline>>,
    page: Mutex<PageQueue>,
    env: Arc<dyn ViewerEnv>,
    codec: Codec,
    fatal_sent: AtomicBool,
    closed: AtomicBool,
    rtt_ms: AtomicU32,
    /// 采用的 RTT 来自哪里（统计里的 rttSource）：0 默认、1 ICE 候选对、2 ctrl ping/pong
    rtt_src: AtomicU32,
    /// 对方视频流的 SSRC（NACK / PLI 的 media_ssrc）
    ssrc: AtomicU32,
    /// 最近一次收到视频 RTP 包的时间（now_ms，0 = 还没收到过），视频看门狗用
    last_rtp_ms: AtomicU64,
    conn_id: String,
    /// answer 里协商了 FlexFEC（统计 ppdeskNative.flexfec）
    fec: bool,
    /// ICE 服务器与是否只走中转：被控端重启 ICE 后再做一次端口预测打洞要用
    ice_servers: Value,
    relay_only: bool,
}

impl Shared {
    /// 发给页面；页面还没接上时排队（保证顺序）
    fn page(&self, event: &str, payload: Value) {
        let Ok(mut q) = self.page.lock() else { return };
        if q.attached {
            drop(q);
            self.env.emit(event, payload);
        } else if q.queue.len() < MAX_PAGE_QUEUE {
            q.queue.push(json!({"e": event, "d": payload}));
        }
    }

    fn fatal(&self, detail: &str) {
        if self.closed.load(Ordering::Relaxed) || self.fatal_sent.swap(true, Ordering::SeqCst) {
            return;
        }
        log::error!("[viewer] 原生控制端出错，结束会话 {}：{detail}", self.conn_id);
        self.env.fatal(detail);
    }
}

pub struct ViewerSession {
    tx: mpsc::UnboundedSender<Ev>,
    shared: Arc<Shared>,
    task: Option<JoinHandle<()>>,
}

impl ViewerSession {
    /// 建连接并发出 answer。返回 Err 时还没有发 answer，外层可以把 offer 交给页面走 WebView 播放（SPEC-RS §18.13）
    pub async fn start(cfg: ViewerConfig, env: Arc<dyn ViewerEnv>, presenter: Box<dyn Presenter>) -> Result<ViewerSession, String> {
        let (codec, pt, name, fmtp) = choose_codec(&cfg.offer_sdp).ok_or("offer 里没有本机能解码的视频编码")?;
        // 探测解码器能否建立（测试开关 decoder 在这里生效）
        drop(decode::create(codec)?);
        let desc = RTCSessionDescription::offer(cfg.offer_sdp.clone()).map_err(|e| format!("offer 无效：{e}"))?;
        ppdesk_rtc::check_fingerprints(&desc)?;

        let mut me = MediaEngine::default();
        let mime = format!("video/{}", name.split('/').next().unwrap_or("VP8"));
        me.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec { mime_type: mime, clock_rate: 90000, channels: 0, sdp_fmtp_line: fmtp, rtcp_feedback: vec![] },
                payload_type: pt,
            },
            RtpCodecKind::Video,
        )
        .map_err(|e| format!("注册编码失败：{e}"))?;
        // FlexFEC：随机丢包时当场恢复，不用等 NACK 重传多一个 RTT（PPDESK_FLEXFEC=0 不协商）
        let fec = flexfec_in_offer(&cfg.offer_sdp).filter(|_| std::env::var("PPDESK_FLEXFEC").map_or(true, |v| v.trim() != "0"));
        if let Some((fpt, ffmtp)) = &fec {
            me.register_codec(
                RTCRtpCodecParameters {
                    rtp_codec: RTCRtpCodec {
                        mime_type: "video/flexfec-03".into(),
                        clock_rate: 90000,
                        channels: 0,
                        sdp_fmtp_line: ffmtp.clone(),
                        rtcp_feedback: vec![],
                    },
                    payload_type: *fpt,
                },
                RtpCodecKind::Video,
            )
            .map_err(|e| format!("注册 FlexFEC 失败：{e}"))?;
        }
        for (typ, parameter) in [("nack", ""), ("nack", "pli"), ("ccm", "fir")] {
            me.register_feedback(RTCPFeedback { typ: typ.into(), parameter: parameter.into() }, RtpCodecKind::Video);
        }
        let reg = rtc::interceptor::Registry::new();
        let reg = if fec.is_some() {
            reg.with(rtc::interceptor::Slot::FecDecoder, rtc::interceptor::FlexFec03ReceiveBuilder::new().build())
        } else {
            reg
        };
        let reg = configure_twcc_receiver_only(reg, &mut me).map_err(|e| format!("注册 TWCC 失败：{e}"))?;
        let reg = configure_rtcp_reports(reg);
        let (tx, mut rx) = mpsc::unbounded_channel::<Ev>();
        let mut rb = RTCConfigurationBuilder::new().with_ice_servers(ppdesk_rtc::ice_servers(&cfg.ice_servers));
        if cfg.relay_only {
            log::info!("[viewer] 测试开关：只走 TURN 中转");
            rb = rb.with_ice_transport_policy(webrtc::peer_connection::RTCIceTransportPolicy::Relay);
        }
        let rcfg = rb.build();
        let se = SettingEngineBuilder::new()
            .with_sctp_max_message_size(SctpMaxMessageSize::Bounded(ppdesk_rtc::MAX_MESSAGE_SIZE))
            // 每个候选对多试一会儿（默认 7 次 × 200ms ≈ 1.4 秒就放弃）：端口预测打洞要等被控端先往这边发包，
            // 被控端 NAT 开口子之前发的检查都会丢
            .with_ice_connection_attempts(None, Some(40))
            .build();
        let pc = PeerConnectionBuilder::new()
            .with_configuration(rcfg)
            .with_setting_engine(se)
            .with_media_engine(me)
            .with_interceptor_registry(reg)
            .with_handler(Arc::new(Handler(tx.clone())))
            // 套接字固定走各自的网卡，绕开代理软件的 TUN（否则 STUN 探到的是代理服务器地址、无法打洞）
            .with_runtime(ppdesk_rtc::ifbind::runtime())
            // IPv4 + IPv6 都收集：两边都有公网 IPv6 时不经过 NAT 直接连通（同城家宽常见），不用打洞也不绕中转
            .with_udp_addrs(vec!["0.0.0.0:0".to_string(), "[::]:0".to_string()])
            .build()
            .await
            .map_err(|e| format!("创建 PeerConnection 失败：{e}"))?;
        let pc: Arc<dyn PeerConnection> = Arc::new(pc);
        {
            let ice = cfg.ice_servers.clone();
            tokio::task::spawn_blocking(move || {
                log::info!("[viewer] 本机网络：{}", ppdesk_rtc::natprobe::summary(&ppdesk_rtc::natprobe::probe(&ice)))
            });
        }
        let negotiate = async {
            pc.set_remote_description(desc).await.map_err(|e| format!("setRemoteDescription 失败：{e}"))?;
            let answer = pc.create_answer(None).await.map_err(|e| format!("createAnswer 失败：{e}"))?;
            pc.set_local_description(answer).await.map_err(|e| format!("setLocalDescription 失败：{e}"))?;
            pc.local_description().await.map(|d| d.sdp).ok_or_else(|| "没有本地描述".to_string())
        };
        let sdp = match negotiate.await {
            Ok(s) => s,
            Err(e) => {
                let _ = tokio::time::timeout(Duration::from_secs(3), pc.close()).await;
                return Err(e);
            }
        };
        let fec_on = fec.as_ref().is_some_and(|(fpt, _)| sdp.contains(&format!("a=rtpmap:{fpt} flexfec-03/")));
        let tx2 = tx.clone();
        let pipeline = Pipeline::start(
            codec,
            presenter,
            Arc::new(move |e| {
                let _ = tx2.send(Ev::Pipe(e));
            }),
        );
        let shared = Arc::new(Shared {
            pc,
            dcs: tokio::sync::Mutex::new(HashMap::new()),
            pipeline: Mutex::new(Some(pipeline)),
            page: Mutex::new(PageQueue::default()),
            env: env.clone(),
            codec,
            fatal_sent: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            rtt_ms: AtomicU32::new(0),
            rtt_src: AtomicU32::new(0),
            last_rtp_ms: AtomicU64::new(0),
            ssrc: AtomicU32::new(0),
            conn_id: cfg.conn_id.clone(),
            fec: fec_on,
            ice_servers: cfg.ice_servers.clone(),
            relay_only: cfg.relay_only,
        });
        env.send_signal(json!({"kind": "answer", "sdp": sdp}));
        log::info!(
            "[viewer] 原生控制端已发送 answer {}（{} PT {pt}，FlexFEC {}）",
            cfg.conn_id,
            codec.name(),
            if fec_on { "开" } else { "关" }
        );
        if !cfg.relay_only {
            spawn_punch(Arc::downgrade(&shared), cfg.ice_servers.clone());
        }
        let sh = shared.clone();
        let tx_out = tx.clone();
        let task = tokio::spawn(async move {
            let mut actor = Actor {
                sh,
                tx: tx.clone(),
                track: None,
                tasks: vec![],
                rtt: RttTrack::default(),
                local_ips: ppdesk_rtc::ifbind::local_ips(),
                connected_at: None,
                stall: VideoStall::default(),
            };
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    ev = rx.recv() => match ev {
                        Some(Ev::Close) | None => break,
                        Some(ev) => actor.on_event(ev).await,
                    },
                    _ = tick.tick() => actor.on_tick().await,
                }
            }
            actor.shutdown().await;
        });
        Ok(ViewerSession { tx: tx_out, shared, task: Some(task) })
    }

    pub fn codec(&self) -> Codec {
        self.shared.codec
    }

    /// 对方发来的信令（ice；被控端重启 ICE 时还有 offer）
    pub fn signal(&self, data: Value) {
        let _ = self.tx.send(Ev::Signal(data));
    }

    /// 页面接上：交出排队的事件，之后的事件直接发给页面
    pub fn attach(&self) -> Vec<Value> {
        let Ok(mut q) = self.shared.page.lock() else { return vec![] };
        q.attached = true;
        std::mem::take(&mut q.queue)
    }

    async fn dc(&self, label: &str) -> Result<Arc<dyn DataChannel>, String> {
        self.shared.dcs.lock().await.get(label).cloned().ok_or_else(|| format!("通道 {label} 不存在"))
    }

    /// 发文本消息；返回发送后的缓冲字节数
    pub async fn send_text(&self, label: &str, text: &str) -> Result<usize, String> {
        let dc = self.dc(label).await?;
        dc.send_text(text).await.map_err(|e| format!("发送失败：{e}"))?;
        Ok(dc.outstanding_bytes().await.unwrap_or(0))
    }

    /// 发二进制（页面合并发来的若干片，按 [`BIN_CHUNK`] 切成消息）；返回发送后的缓冲字节数
    pub async fn send_binary(&self, label: &str, data: &[u8]) -> Result<usize, String> {
        let dc = self.dc(label).await?;
        for piece in data.chunks(BIN_CHUNK) {
            dc.send(bytes::BytesMut::from(piece)).await.map_err(|e| format!("发送失败：{e}"))?;
        }
        Ok(dc.outstanding_bytes().await.unwrap_or(0))
    }

    pub async fn buffered(&self, label: &str) -> usize {
        match self.dc(label).await {
            Ok(dc) => dc.outstanding_bytes().await.unwrap_or(0),
            Err(_) => 0,
        }
    }

    pub fn set_layout(&self, l: Layout) {
        if let Ok(p) = self.shared.pipeline.lock() {
            if let Some(p) = p.as_ref() {
                p.set_layout(l);
            }
        }
    }

    pub fn pipe_stats(&self) -> PipeStats {
        self.shared.pipeline.lock().ok().and_then(|p| p.as_ref().map(Pipeline::stats)).unwrap_or_default()
    }

    pub fn measure(&self, on: bool) {
        if let Ok(p) = self.shared.pipeline.lock() {
            if let Some(p) = p.as_ref() {
                p.measure(on);
            }
        }
    }

    /// 测量钩子的探针区域（相对坐标 x, y, w, h），None 清除
    pub fn set_probe(&self, r: Option<[f32; 4]>) {
        if let Ok(p) = self.shared.pipeline.lock() {
            if let Some(p) = p.as_ref() {
                p.set_probe(r);
            }
        }
    }

    pub fn lat_samples(&self) -> Vec<LatSample> {
        self.shared.pipeline.lock().ok().and_then(|p| p.as_ref().map(Pipeline::lat_samples)).unwrap_or_default()
    }

    /// W3C 风格的统计（页面的 getStats 垫片用）：transport、candidate-pair、local/remote-candidate 来自 webrtc-rs，
    /// inbound-rtp 用 webrtc-rs 的收包统计加上本地组帧、解码、呈现的数字
    pub async fn stats(&self) -> Value {
        stats_json(&self.shared).await
    }

    /// 结束会话（关 PC、停管线）；可重复调用
    pub async fn close(mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Ev::Close);
        if let Some(t) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), t).await;
        }
    }
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Ev::Close);
    }
}

struct Actor {
    sh: Arc<Shared>,
    tx: mpsc::UnboundedSender<Ev>,
    track: Option<Arc<dyn TrackRemote>>,
    tasks: Vec<JoinHandle<()>>,
    rtt: RttTrack,
    /// 本机可用地址（每秒查一次网卡）：变了说明换了网络（换 Wi-Fi、手机热点），旧套接字已失效，要请被控端马上重新协商
    local_ips: Option<Vec<std::net::IpAddr>>,
    /// 连接进入 connected 的时间（now_ms）；不是 connected 时为 None
    connected_at: Option<u64>,
    stall: VideoStall,
}

/// 视频看门狗状态：连接通着（数据通道、光标都正常）但视频 RTP 断了——
/// 切网后 ICE 重启，数据通道跟着恢复了，视频却没恢复，画面冻住只剩光标在动。
/// 这时请被控端带重新绑定做一次 ICE 重启，并按退避间隔重试，直到视频恢复
#[derive(Default)]
struct VideoStall {
    /// 本次断流已请求恢复的次数（视频恢复后清零）
    kicks: u32,
    /// 下一次允许请求恢复的时间（now_ms）
    next_at: u64,
    /// 本次断流已经记过日志
    logged: bool,
}

/// RTT 来源（SPEC-RS §18.6）：ICE 候选对的 currentRoundTripTime（webrtc-rs 目前常报 0）与页面 ctrl ping/pong 的往返时间，
/// 取两者中有效值的较小者；ping/pong 走 SCTP、可能被文件传输等排队拉长，所以取最近 4 次（约 8 秒）里的最小值
#[derive(Default)]
struct RttTrack {
    ice_ms: Option<u32>,
    ctrl: std::collections::VecDeque<u32>,
}

impl RttTrack {
    const WINDOW: usize = 4;

    /// 页面收到的 pong（`{"t":"pong","ts":发 ping 时的 Date.now()}`）：返回这次的往返毫秒
    fn on_ctrl_text(&mut self, text: &str, now_ms: u64) -> Option<u32> {
        if !text.contains("\"pong\"") {
            return None;
        }
        let v: Value = serde_json::from_str(text).ok()?;
        if v.get("t").and_then(Value::as_str) != Some("pong") {
            return None;
        }
        let ts = v.get("ts").and_then(Value::as_f64)? as u64;
        let rtt = now_ms.checked_sub(ts).filter(|r| *r < 10_000)? as u32;
        self.ctrl.push_back(rtt);
        while self.ctrl.len() > Self::WINDOW {
            self.ctrl.pop_front();
        }
        Some(rtt)
    }

    /// (采用的 RTT, 来源 1 = ICE、2 = ctrl)
    fn pick(&self) -> Option<(u32, u32)> {
        let ctrl = self.ctrl.iter().copied().min();
        match (self.ice_ms, ctrl) {
            (Some(i), Some(c)) if c < i => Some((c, 2)),
            (Some(i), _) => Some((i, 1)),
            (None, Some(c)) => Some((c, 2)),
            (None, None) => None,
        }
    }
}

impl Actor {
    /// 被控端重启 ICE（网络断了重连、从中转切回直连）发来的新 offer：只换 ICE 凭据和候选，
    /// DTLS / 数据通道 / 视频轨都不变，所以照常回 answer 即可（指纹在 core 已核对过 fmac，这里再核对一遍与 SDP 一致）
    async fn on_restart_offer(&mut self, data: &Value) {
        let Some(sdp) = data.get("sdp").and_then(Value::as_str) else { return };
        // 被控端判断是否要重新绑定套接字（网络中断 / 控制端换了网络），探测直连的重启不动正在用的通路
        let rebind = data.get("rebind").and_then(Value::as_bool).unwrap_or(false);
        self.sh.pc.set_rebind_on_ice_restart(rebind).await;
        let res = async {
            let desc = RTCSessionDescription::offer(sdp.to_string()).map_err(|e| format!("offer 无效：{e}"))?;
            ppdesk_rtc::check_fingerprints(&desc)?;
            self.sh.pc.set_remote_description(desc).await.map_err(|e| format!("setRemoteDescription 失败：{e}"))?;
            let answer = self.sh.pc.create_answer(None).await.map_err(|e| format!("createAnswer 失败：{e}"))?;
            self.sh.pc.set_local_description(answer).await.map_err(|e| format!("setLocalDescription 失败：{e}"))?;
            self.sh.pc.local_description().await.map(|d| d.sdp).ok_or_else(|| "没有本地描述".to_string())
        }
        .await;
        match res {
            Ok(sdp) => {
                self.sh.env.send_signal(json!({"kind": "answer", "sdp": sdp}));
                log::info!("[viewer] 被控端重启 ICE，已回 answer {}", self.sh.conn_id);
                if !self.sh.relay_only {
                    spawn_punch(Arc::downgrade(&self.sh), self.sh.ice_servers.clone());
                }
            }
            // 回不了 answer 被控端会一直等，到重连时限后结束会话；这里只记日志
            Err(e) => log::warn!("[viewer] 处理 ICE 重启的 offer 失败 {}：{e}", self.sh.conn_id),
        }
    }

    async fn on_event(&mut self, ev: Ev) {
        match ev {
            Ev::State(s) => {
                if s == RTCPeerConnectionState::Connected {
                    self.connected_at.get_or_insert_with(now_ms);
                } else {
                    self.connected_at = None;
                }
                log::info!("[viewer] 原生连接状态 {s} {}", self.sh.conn_id);
                self.sh.page("native:state", json!({"connectionState": s.to_string()}));
            }
            Ev::Ice(s) => self.sh.page("native:ice", json!({"iceConnectionState": s.to_string()})),
            Ev::Candidate(c) => self.sh.env.send_signal(json!({"kind": "ice", "candidate": c})),
            Ev::Signal(data) => match data.get("kind").and_then(Value::as_str) {
                Some("ice") => {
                    if let Some(init) = data.get("candidate").and_then(ppdesk_rtc::candidate_init) {
                        if let Err(e) = self.sh.pc.add_ice_candidate(init).await {
                            log::debug!("[viewer] addIceCandidate 失败 {e}");
                        }
                    }
                }
                Some("offer") => self.on_restart_offer(&data).await,
                _ => {}
            },
            Ev::Dc(dc) => self.on_dc(dc).await,
            Ev::DcEvent(label, e) => match e {
                DataChannelEvent::OnMessage(m) => {
                    if m.is_string {
                        let text = String::from_utf8_lossy(&m.data).into_owned();
                        if label == "ctrl" && self.rtt.on_ctrl_text(&text, now_ms()).is_some() {
                            self.apply_rtt();
                        }
                        self.sh.page("native:dc-msg", json!({"label": label, "text": text}));
                    } else {
                        // 控制端页面不收二进制（文件只从控制端发往被控端）；按 base64 交给页面以免丢失
                        self.sh.page("native:dc-msg", json!({"label": label, "b64": b64(&m.data)}));
                    }
                }
                DataChannelEvent::OnClose => {
                    self.sh.dcs.lock().await.remove(&label);
                    self.sh.page("native:dc-close", json!({"label": label}));
                }
                _ => {}
            },
            Ev::Track(t) => self.on_track(t),
            Ev::Pipe(p) => self.on_pipe(p).await,
            Ev::Close => {}
        }
    }

    async fn on_dc(&mut self, dc: Arc<dyn DataChannel>) {
        let label = dc.label().await.unwrap_or_default();
        let ordered = dc.ordered().await.unwrap_or(true);
        let max_retransmits = dc.max_retransmits().await.ok().flatten();
        let id = dc.id();
        self.sh.dcs.lock().await.insert(label.clone(), dc.clone());
        log::info!("[viewer] 通道 {label} 已打开 {}", self.sh.conn_id);
        self.sh.page("native:dc-open", json!({"label": label, "id": id, "ordered": ordered, "maxRetransmits": max_retransmits}));
        let tx = self.tx.clone();
        self.tasks.push(tokio::spawn(async move {
            while let Some(ev) = dc.poll().await {
                let closed = matches!(ev, DataChannelEvent::OnClose);
                if tx.send(Ev::DcEvent(label.clone(), ev)).is_err() || closed {
                    break;
                }
            }
        }));
    }

    fn on_track(&mut self, t: Arc<dyn TrackRemote>) {
        if self.track.is_some() {
            return;
        }
        log::info!("[viewer] 收到视频轨道 {}", self.sh.conn_id);
        self.track = Some(t.clone());
        let sh = self.sh.clone();
        self.tasks.push(tokio::spawn(async move {
            let tx = sh.pipeline.lock().ok().and_then(|p| p.as_ref().map(Pipeline::sender)).flatten();
            let Some(tx) = tx else { return };
            while let Some(ev) = t.poll().await {
                if let TrackRemoteEvent::OnRtpPacket(p) = ev {
                    sh.ssrc.store(p.header.ssrc, Ordering::Relaxed);
                    sh.last_rtp_ms.store(now_ms(), Ordering::Relaxed);
                    let pkt = RtpIn {
                        seq: p.header.sequence_number,
                        ts: p.header.timestamp,
                        marker: p.header.marker,
                        payload: p.payload,
                        arrival: Instant::now(),
                    };
                    if !tx.push(pkt) {
                        break;
                    }
                }
            }
        }));
    }

    async fn on_pipe(&mut self, e: PipeEvent) {
        match e {
            PipeEvent::Nack(seqs) => {
                if let Some(t) = &self.track {
                    let nack = TransportLayerNack {
                        sender_ssrc: 1,
                        media_ssrc: self.sh.ssrc.load(Ordering::Relaxed),
                        nacks: nack_pairs_from_sequence_numbers(&seqs),
                    };
                    if let Err(e) = t.write_rtcp(vec![Box::new(nack)]).await {
                        log::debug!("[viewer] 发 NACK 失败 {e}");
                    }
                }
            }
            PipeEvent::Pli => {
                if let Some(t) = &self.track {
                    let pli = PictureLossIndication { sender_ssrc: 1, media_ssrc: self.sh.ssrc.load(Ordering::Relaxed) };
                    if let Err(e) = t.write_rtcp(vec![Box::new(pli)]).await {
                        log::debug!("[viewer] 发 PLI 失败 {e}");
                    }
                }
            }
            PipeEvent::Size { width, height } => {
                log::info!("[viewer] 画面尺寸 {width}×{height} {}", self.sh.conn_id);
                self.sh.page("native:video", json!({"width": width, "height": height}));
            }
            PipeEvent::FirstPresent => {
                log::info!("[viewer] 第一帧已上屏 {}", self.sh.conn_id);
                self.sh.page("native:first-frame", json!({}));
            }
            PipeEvent::Fatal(d) => self.sh.fatal(&d),
        }
    }

    async fn on_tick(&mut self) {
        self.check_local_net();
        self.check_video_stall(now_ms());
        let report = self.sh.pc.get_stats(Instant::now(), StatsSelector::None).await;
        let Some(selected) = selected_pair_id(&self.sh).await else { return self.apply_rtt() };
        for e in report.iter() {
            if let RTCStatsReportEntry::IceCandidatePair(p) = e {
                if p.stats.id == selected && p.current_round_trip_time > 0.0 {
                    self.rtt.ice_ms = Some((p.current_round_trip_time * 1000.0).round().max(1.0) as u32);
                }
            }
        }
        self.apply_rtt();
    }

    /// 本机地址变了：请被控端立即重启 ICE 并重新绑定套接字（被控端始终是 offer 方），页面显示「本机网络已切换」
    fn check_local_net(&mut self) {
        let Some(now) = ppdesk_rtc::ifbind::local_ips() else { return };
        let Some(prev) = self.local_ips.replace(now.clone()) else { return };
        if prev == now {
            return;
        }
        let fmt = |v: &[std::net::IpAddr]| v.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        log::info!("[viewer] 本机网络变化：[{}] → [{}]，请被控端重新协商 {}", fmt(&prev), fmt(&now), self.sh.conn_id);
        // 地址只少不多（网线拔了、Wi-Fi 断了还没连上新的）时也发：被控端会等新 answer，新地址出现时会再发一次
        self.sh.env.send_signal(json!({"kind": "renegotiate", "reason": "local-network-changed"}));
        self.sh.page("native:net-changed", json!({"online": !now.is_empty()}));
    }

    /// 视频看门狗（见 [`VideoStall`]）：连接已通满 VIDEO_STALL_GRACE_MS、收到过视频、但已 VIDEO_STALL_MS 没收到 RTP 时，
    /// 请被控端重新协商（reason = video-stalled，被控端会两端都重新绑定套接字并发关键帧）
    fn check_video_stall(&mut self, now: u64) {
        let last = self.sh.last_rtp_ms.load(Ordering::Relaxed);
        let gap = now.saturating_sub(last);
        if last == 0 || gap < VIDEO_STALL_MS {
            if self.stall.kicks > 0 || self.stall.logged {
                log::info!("[viewer] 视频已恢复（看门狗请求过 {} 次） {}", self.stall.kicks, self.sh.conn_id);
            }
            self.stall = VideoStall::default();
            return;
        }
        // 连接没通由被控端的 ICE 重启负责；刚通时给视频一点恢复时间
        let Some(since) = self.connected_at else { return };
        if now.saturating_sub(since) < VIDEO_STALL_GRACE_MS || now < self.stall.next_at {
            return;
        }
        let n = self.stall.kicks as usize;
        self.stall.kicks += 1;
        self.stall.logged = true;
        self.stall.next_at = now + VIDEO_STALL_BACKOFF_MS[n.min(VIDEO_STALL_BACKOFF_MS.len() - 1)];
        log::warn!(
            "[viewer] 连接正常但已 {:.1} 秒没收到视频，请被控端重新协商（第 {} 次） {}",
            gap as f64 / 1000.0,
            self.stall.kicks,
            self.sh.conn_id
        );
        self.sh.env.send_signal(json!({"kind": "renegotiate", "reason": "video-stalled"}));
    }

    fn apply_rtt(&mut self) {
        let Some((ms, src)) = self.rtt.pick() else { return };
        let ms = ms.max(1);
        let prev = self.sh.rtt_ms.swap(ms, Ordering::Relaxed);
        if self.sh.rtt_src.swap(src, Ordering::Relaxed) != src || prev == 0 {
            log::info!("[viewer] 组帧器 RTT {ms}ms（来源 {}）{}", if src == 1 { "ICE" } else { "ctrl ping/pong" }, self.sh.conn_id);
        }
        if let Ok(pl) = self.sh.pipeline.lock() {
            if let Some(pl) = pl.as_ref() {
                pl.set_rtt(Duration::from_millis(ms as u64));
            }
        }
    }

    async fn shutdown(&mut self) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), self.sh.pc.close()).await;
        let p = self.sh.pipeline.lock().ok().and_then(|mut p| p.take());
        if let Some(p) = p {
            // 停管线要等两个线程退出（最多一帧的解码 / 呈现时间），不要卡住异步运行时
            let _ = tokio::task::spawn_blocking(move || drop(p)).await;
        }
        log::info!("[viewer] 原生控制端会话已结束 {}", self.sh.conn_id);
    }
}

/// 端口预测打洞（见 ppdesk_rtc::portpredict）：查本机各公网出口当前的端口，分两轮发给被控端
/// （发完 answer 立刻一轮、0.5 秒后再一轮：被控端只等 1.5 秒就接受中转，见 ppdesk-host rtc_conn）。
/// 被控端已经直连（IPv6 / 普通打洞成功）时会忽略；会话结束了就不再发
fn spawn_punch(sh: std::sync::Weak<Shared>, ice: Value) {
    tokio::spawn(async move {
        for (round, wait_ms) in [(1u32, 0u64), (2, 500)] {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            let ice2 = ice.clone();
            let Ok(exits) = tokio::task::spawn_blocking(move || ppdesk_rtc::portpredict::probe_exits(&ice2)).await else { return };
            let Some(sh) = sh.upgrade().filter(|s| !s.closed.load(Ordering::SeqCst)) else { return };
            if exits.is_empty() {
                log::info!("[viewer] 端口预测：第 {round} 轮没有查到公网出口，跳过");
                continue;
            }
            let list: Vec<String> = exits.iter().map(|a| a.to_string()).collect();
            log::info!("[viewer] 端口预测：第 {round} 轮，出口 {}", list.join(" / "));
            let targets: Vec<Value> = exits.iter().map(|a| json!({"ip": a.ip().to_string(), "port": a.port()})).collect();
            sh.env.send_signal(json!({"kind": "punch", "targets": targets, "round": round}));
        }
    });
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// ICE 当前真正在用的候选对在统计里的 id。webrtc-rs 的统计只增不删：ICE 重启（切网、探测直连）后，
/// 旧网络的候选对和候选还留着、nominated 也还是 true，transport 的 selectedCandidatePairId 也可能停在旧的上，
/// 页面会把已经不通的旧直连当成当前线路（实际走着中转却显示「直连 · IPv6」）。以 ICE agent 的选中对为准
async fn selected_pair_id(sh: &Shared) -> Option<String> {
    selected_pair(sh).await.map(|p| p.id)
}

/// ICE agent 当前真正在用的候选对（stats 里的 id 格式）及两端候选
struct SelectedPair {
    id: String,
    local: Value,
    remote: Value,
}

async fn selected_pair(sh: &Shared) -> Option<SelectedPair> {
    let sctp = sh.pc.sctp().await?;
    let pair = sctp.transport().ice_transport().get_selected_candidate_pair().await.ok().flatten()?;
    let cand = |c: &RTCIceCandidate, typ: &str| {
        json!({
            "type": typ, "id": c.id, "address": c.address, "port": c.port,
            "protocol": c.protocol.to_string(), "candidateType": c.typ.to_string(),
        })
    };
    Some(SelectedPair {
        id: format!("RTCIceCandidatePair_{}_{}", pair.local().id, pair.remote().id),
        local: cand(pair.local(), "local-candidate"),
        remote: cand(pair.remote(), "remote-candidate"),
    })
}

/// 统计里只留当前选中的候选对（标 selected / nominated），transport 的 selectedCandidatePairId 指向它；
/// ICE 还没选中（正在重启 / 重连）时去掉全部候选对，页面就不会显示旧线路。
/// 候选本身全部保留（页面靠各 relay 候选的地址认出「经中转来的 prflx」）；选中对的某一端不在统计里
/// （对方的检查先于它的候选到达、agent 临时建的 prflx，webrtc-rs 不登记进统计）就用 agent 给的补上
fn keep_selected_pair(out: &mut Vec<Value>, sel: Option<&SelectedPair>) {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let has = |out: &Vec<Value>, typ: &str, id: &str| {
        out.iter().any(|v| s(v, "type").as_deref() == Some(typ) && s(v, "id").as_deref() == Some(id))
    };
    let pair_id = sel.filter(|p| has(out, "candidate-pair", &p.id)).map(|p| p.id.clone()).unwrap_or_default();
    out.retain(|v| {
        s(v, "type").as_deref() != Some("candidate-pair") || (!pair_id.is_empty() && s(v, "id").as_deref() == Some(pair_id.as_str()))
    });
    if let Some(p) = sel.filter(|_| !pair_id.is_empty()) {
        for c in [&p.local, &p.remote] {
            let (typ, id) = (s(c, "type").unwrap_or_default(), s(c, "id").unwrap_or_default());
            if !has(out, &typ, &id) {
                out.push(c.clone());
            }
        }
    }
    for v in out.iter_mut() {
        let Some(o) = v.as_object_mut() else { continue };
        match o.get("type").and_then(Value::as_str) {
            Some("transport") => {
                o.insert("selectedCandidatePairId".into(), json!(pair_id));
            }
            Some("candidate-pair") => {
                o.insert("selected".into(), json!(true));
                o.insert("nominated".into(), json!(true));
            }
            _ => {}
        }
    }
}

async fn stats_json(sh: &Shared) -> Value {
    let report = sh.pc.get_stats(Instant::now(), StatsSelector::None).await;
    let selected = selected_pair(sh).await;
    let ps = sh.pipeline.lock().ok().and_then(|p| p.as_ref().map(Pipeline::stats)).unwrap_or_default();
    let rtt_src = match sh.rtt_src.load(Ordering::Relaxed) {
        1 => "ice",
        2 => "ctrl",
        _ => "default",
    };
    let mut out = vec![];
    let mut have_inbound = false;
    for e in report.iter() {
        let v = match e {
            RTCStatsReportEntry::Transport(t) => serde_json::to_value(t).ok(),
            RTCStatsReportEntry::IceCandidatePair(t) => serde_json::to_value(t).ok(),
            RTCStatsReportEntry::LocalCandidate(t) => serde_json::to_value(t).ok(),
            RTCStatsReportEntry::RemoteCandidate(t) => serde_json::to_value(t).ok(),
            RTCStatsReportEntry::Codec(t) => serde_json::to_value(t).ok(),
            RTCStatsReportEntry::InboundRtp(t) => {
                let v = serde_json::to_value(t).ok();
                if v.as_ref().and_then(|v| v.get("kind")).and_then(Value::as_str).is_some_and(|k| k != "video") {
                    None
                } else {
                    have_inbound = true;
                    v.map(|v| merge_inbound(v, &ps, sh.codec, rtt_src))
                }
            }
            _ => None,
        };
        if let Some(mut v) = v {
            if let Some(n) = v.get_mut("ppdeskNative").and_then(Value::as_object_mut) {
                n.insert("flexfec".into(), json!(sh.fec));
            }
            out.push(normalize_stats(v));
        }
    }
    if !have_inbound {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        out.push(merge_inbound(json!({"id": "IT-native", "type": "inbound-rtp", "timestamp": now}), &ps, sh.codec, rtt_src));
    }
    keep_selected_pair(&mut out, selected.as_ref());
    Value::Array(out)
}

/// webrtc-rs 的统计与浏览器的差异，按 W3C 改过来（页面的 rtc-common.js 按浏览器的格式读）：
/// timestamp 是秒 → 毫秒；候选的 id 带前缀、与候选对里的 localCandidateId / remoteCandidateId 对不上 → 去掉前缀；
/// jitter 是 RTP 时间戳单位 → 秒；relayProtocol / tcpType 的 "Unspecified" → 去掉
fn normalize_stats(mut v: Value) -> Value {
    let Some(o) = v.as_object_mut() else { return v };
    if let Some(t) = o.get("timestamp").and_then(Value::as_f64) {
        o.insert("timestamp".into(), json!((t * 1000.0).round()));
    }
    let typ = o.get("type").and_then(Value::as_str).unwrap_or("").to_string();
    if typ == "local-candidate" || typ == "remote-candidate" {
        if let Some(id) = o.get("id").and_then(Value::as_str) {
            let id = id.trim_start_matches("RTCLocalIceCandidate_").trim_start_matches("RTCRemoteIceCandidate_").to_string();
            o.insert("id".into(), json!(id));
        }
        for k in ["relayProtocol", "tcpType"] {
            if o.get(k).and_then(Value::as_str).is_some_and(|x| x.eq_ignore_ascii_case("unspecified")) {
                o.remove(k);
            }
        }
    }
    if typ == "inbound-rtp" {
        if let Some(j) = o.get("jitter").and_then(Value::as_f64) {
            o.insert("jitter".into(), json!(j / 90_000.0));
        }
    }
    v
}

fn merge_inbound(mut v: Value, ps: &PipeStats, codec: Codec, rtt_src: &str) -> Value {
    if let Some(o) = v.as_object_mut() {
        let a = &ps.asm;
        o.insert("kind".into(), json!("video"));
        o.insert("mediaType".into(), json!("video"));
        o.insert("framesDecoded".into(), json!(ps.frames_decoded));
        o.insert("keyFramesDecoded".into(), json!(ps.key_frames_decoded));
        o.insert("framesReceived".into(), json!(a.frames));
        o.insert("framesDropped".into(), json!(ps.frames_dropped + a.skipped_frames));
        o.insert("framesRendered".into(), json!(ps.frames_presented));
        o.insert("frameWidth".into(), json!(ps.width));
        o.insert("frameHeight".into(), json!(ps.height));
        o.insert("freezeCount".into(), json!(ps.freeze_count));
        o.insert("totalFreezesDuration".into(), json!(ps.total_freezes_ms / 1000.0));
        o.insert("totalDecodeTime".into(), json!(ps.total_decode_ms / 1000.0));
        o.insert("decoderImplementation".into(), json!(ps.decoder));
        o.insert("nackCount".into(), json!(a.nack_count));
        o.insert("pliCount".into(), json!(a.pli_count));
        if o.get("bytesReceived").and_then(Value::as_u64).unwrap_or(0) == 0 {
            o.insert("bytesReceived".into(), json!(a.bytes));
            o.insert("packetsReceived".into(), json!(a.packets));
        }
        // 原生管线自己的数字（统计栏 / 测试用）
        o.insert(
            "ppdeskNative".into(),
            json!({
                "codec": codec.name(),
                "decodeErrors": ps.decode_errors,
                "avgDecodeMs": if ps.frames_decoded > 0 { ps.total_decode_ms / ps.frames_decoded as f64 } else { 0.0 },
                "avgPresentMs": if ps.frames_presented > 0 { ps.total_present_ms / ps.frames_presented as f64 } else { 0.0 },
                "missing": a.missing,
                "nackPackets": a.nack_packets,
                "recovered": a.recovered,
                "avgRecoverMs": if a.recovered > 0 { a.recover_ms_total as f64 / a.recovered as f64 } else { 0.0 },
                "giveups": a.giveups,
                "giveupTimer": a.giveup_timer,
                "giveupExhausted": a.giveup_exhausted,
                "giveupGap": a.giveup_gap,
                "recoverTries": a.recover_tries,
                "late": a.late,
                "duplicates": a.duplicates,
                "depackErrors": a.depack_errors,
                "backlogResyncs": ps.backlog_resyncs,
                "backlogSkipped": ps.backlog_skipped,
                "queueDrops": ps.queue_drops,
                "oversize": ps.oversize,
                "rttMs": ps.rtt_ms,
                "rttSource": rtt_src,
                "drawable": ps.drawable,
                "viewport": ps.viewport,
                "presentDiag": ps.present_diag,
            }),
        );
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stale_stats() -> Vec<Value> {
        vec![
            json!({"type": "transport", "id": "T", "selectedCandidatePairId": "RTCIceCandidatePair_v6_pv6"}),
            json!({"type": "candidate-pair", "id": "RTCIceCandidatePair_v6_pv6", "localCandidateId": "v6", "remoteCandidateId": "pv6", "nominated": true}),
            json!({"type": "candidate-pair", "id": "RTCIceCandidatePair_relay_srflx", "localCandidateId": "relay", "remoteCandidateId": "srflx", "nominated": true}),
            json!({"type": "local-candidate", "id": "v6"}),
            json!({"type": "local-candidate", "id": "relay"}),
            json!({"type": "remote-candidate", "id": "pv6"}),
            json!({"type": "remote-candidate", "id": "srflx"}),
            json!({"type": "inbound-rtp", "id": "IT"}),
        ]
    }

    fn sel(id: &str, local: Value, remote: Value) -> SelectedPair {
        SelectedPair { id: id.into(), local, remote }
    }

    #[test]
    fn stats_keep_only_agent_selected_pair() {
        let mut out = stale_stats();
        let p = sel(
            "RTCIceCandidatePair_relay_srflx",
            json!({"type": "local-candidate", "id": "relay"}),
            json!({"type": "remote-candidate", "id": "srflx"}),
        );
        keep_selected_pair(&mut out, Some(&p));
        let ids: Vec<&str> = out.iter().filter_map(|v| v["id"].as_str()).collect();
        assert_eq!(ids, ["T", "RTCIceCandidatePair_relay_srflx", "v6", "relay", "pv6", "srflx", "IT"]);
        assert_eq!(out[0]["selectedCandidatePairId"], "RTCIceCandidatePair_relay_srflx");
        assert_eq!(out[1]["selected"], true);

        // ICE 还没选中（重启中）：旧候选对全部去掉，transport 不指向任何候选对
        let mut out = stale_stats();
        keep_selected_pair(&mut out, None);
        let ids: Vec<&str> = out.iter().filter_map(|v| v["id"].as_str()).collect();
        assert_eq!(ids, ["T", "v6", "relay", "pv6", "srflx", "IT"]);
        assert_eq!(out[0]["selectedCandidatePairId"], "");
    }

    #[test]
    fn stats_fill_unregistered_prflx_end() {
        let mut out = stale_stats();
        out.push(
            json!({"type": "candidate-pair", "id": "RTCIceCandidatePair_relay_px", "localCandidateId": "relay", "remoteCandidateId": "px"}),
        );
        let remote = json!({"type": "remote-candidate", "id": "px", "address": "1.2.3.4", "candidateType": "prflx"});
        let p = sel("RTCIceCandidatePair_relay_px", json!({"type": "local-candidate", "id": "relay"}), remote.clone());
        keep_selected_pair(&mut out, Some(&p));
        assert_eq!(out.iter().filter(|v| v["type"] == "candidate-pair").count(), 1);
        assert_eq!(out.iter().filter(|v| v["id"] == "relay").count(), 1);
        assert!(out.contains(&remote));
    }

    const CHROME_OFFER: &str = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 96 97 102 103 45\r\na=rtpmap:96 VP8/90000\r\na=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\n\
a=rtpmap:102 H264/90000\r\na=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f\r\n\
a=rtpmap:103 H264/90000\r\na=fmtp:103 level-asymmetry-allowed=1;packetization-mode=0;profile-level-id=42001f\r\na=rtpmap:45 AV1/90000\r\n\
m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";

    const RUST_OFFER: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=rtpmap:102 H264/90000\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n";

    #[test]
    fn picks_first_decodable_in_offer_order() {
        let c = choose_codec(CHROME_OFFER);
        if crate::vpx::available() {
            let (codec, pt, name, _) = c.unwrap();
            assert_eq!((codec, pt, name.as_str()), (Codec::Vp8, 96, "VP8/90000"));
        } else if cfg!(target_os = "macos") {
            let (codec, pt, _, f) = c.unwrap();
            assert_eq!((codec, pt), (Codec::H264, 102));
            assert!(f.contains("packetization-mode=1"));
        } else {
            assert!(c.is_none());
        }
        let r = choose_codec(RUST_OFFER);
        if cfg!(target_os = "macos") {
            let (codec, pt, _, f) = r.unwrap();
            assert_eq!((codec, pt), (Codec::H264, 102));
            assert!(f.contains("42e01f"));
        }
    }

    #[test]
    fn rejects_mode0_only_and_unknown() {
        let only_mode0 = "m=video 9 X 103\r\na=rtpmap:103 H264/90000\r\na=fmtp:103 packetization-mode=0\r\n";
        assert!(choose_codec(only_mode0).is_none());
        assert!(choose_codec("m=video 9 X 45\r\na=rtpmap:45 AV1/90000\r\n").is_none());
        assert!(choose_codec("").is_none());
        let fec =
            "m=video 9 X 102 118\r\na=rtpmap:102 H264/90000\r\na=rtpmap:118 flexfec-03/90000\r\na=fmtp:118 repair-window=10000000\r\n";
        assert_eq!(flexfec_in_offer(fec), Some((118, "repair-window=10000000".to_string())));
        assert_eq!(flexfec_in_offer(CHROME_OFFER), None);
    }

    #[test]
    fn base64() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn stats_normalized_like_browser() {
        let c = normalize_stats(
            json!({"type": "local-candidate", "id": "RTCLocalIceCandidate_candidate:abc", "timestamp": 1.5, "relayProtocol": "Unspecified"}),
        );
        assert_eq!(c["id"], "candidate:abc");
        assert_eq!(c["timestamp"], 1500.0);
        assert!(c.get("relayProtocol").is_none());
        let r = normalize_stats(json!({"type": "inbound-rtp", "jitter": 900.0}));
        assert!((r["jitter"].as_f64().unwrap() - 0.01).abs() < 1e-9);
    }

    #[test]
    fn inbound_merge_has_page_fields() {
        let ps = PipeStats { frames_decoded: 10, width: 1280, height: 720, decoder: "x".into(), ..Default::default() };
        let v = merge_inbound(json!({"id": "a", "type": "inbound-rtp"}), &ps, Codec::H264, "ctrl");
        for k in [
            "framesDecoded",
            "framesReceived",
            "framesDropped",
            "frameWidth",
            "frameHeight",
            "freezeCount",
            "totalFreezesDuration",
            "decoderImplementation",
            "bytesReceived",
        ] {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert_eq!(v["kind"], "video");
    }

    #[test]
    fn rtt_from_ctrl_pong_and_ice() {
        let mut r = RttTrack::default();
        assert_eq!(r.pick(), None);
        assert_eq!(r.on_ctrl_text(r#"{"t":"ping","ts":1000}"#, 1010), None);
        assert_eq!(r.on_ctrl_text(r#"{"t":"pong","ts":1000}"#, 1012), Some(12));
        assert_eq!(r.pick(), Some((12, 2)));
        // 被文件传输排队拉长的一次不影响（取窗口最小值）
        r.on_ctrl_text(r#"{"t":"pong","ts":2000}"#, 2300);
        assert_eq!(r.pick(), Some((12, 2)));
        // ICE 报出更小的值时用 ICE
        r.ice_ms = Some(5);
        assert_eq!(r.pick(), Some((5, 1)));
        r.ice_ms = Some(40);
        assert_eq!(r.pick(), Some((12, 2)));
        // 窗口只留最近 4 次
        for i in 0..4 {
            r.on_ctrl_text(&format!(r#"{{"t":"pong","ts":{}}}"#, 3000 + i * 10), 3000 + i * 10 + 30);
        }
        assert_eq!(r.pick(), Some((30, 2)));
        // 时钟回拨、离谱的值不算
        assert_eq!(r.on_ctrl_text(r#"{"t":"pong","ts":9000}"#, 8000), None);
        assert_eq!(r.on_ctrl_text(r#"{"t":"pong","ts":"x"}"#, 8000), None);
    }
}
