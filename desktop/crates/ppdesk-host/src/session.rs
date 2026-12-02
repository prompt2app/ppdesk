//! 被控端会话 actor：逐段对照 `src/renderer/host/host.js` 移植（顺序、计时器、结束原因、ctrl 消息字段都与之相同）。

use crate::abr::{self, AbrState, Quality};
use crate::files::{FileRx, WriteResult};
use crate::rtc_conn::{self, PcEvent};
use crate::video::{RtpPacketizer, VideoPipeline};
use crate::{Cmd, HostConfig, HostEnv};
use ppdesk_input::{InputConfig, InputEvent, InputSession, Target};
use ppdesk_media::{CaptureParams, DisplayInfo, EncodedFrame};
use rtc::data_channel::RTCDataChannelInit;
use rtc::media_stream::{MediaStreamId, MediaStreamTrack, MediaStreamTrackId};
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind};
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use rtc::statistics::report::RTCStatsReportEntry;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::{PeerConnection, RTCIceCandidateInit, RTCPeerConnectionState, RTCSessionDescription, StatsSelector};

/// 迟迟连不上（ICE 失败）时放弃
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(45);
/// disconnected 持续多久算断开
pub const DISCONNECT_GRACE: Duration = Duration::from_secs(10);
pub const PING_INTERVAL: Duration = Duration::from_secs(2);
const MAX_ICE_QUEUE: usize = 100;

pub(crate) enum DcEvent {
    Ctrl(DataChannelEvent),
    File(DataChannelEvent),
    KeyframeRequest,
    /// 输入线程要提示控制端的话
    Toast(String),
    /// 写盘线程的回报
    FileWritten(WriteResult),
    /// 读到的剪贴板（baseline = 会话开始时记下的初值，不同步）
    ClipRead {
        text: String,
        baseline: bool,
    },
}

/// 剪贴板轮询间隔（与 host.js CLIP_POLL 相同）
pub const CLIP_POLL: Duration = Duration::from_secs(1);
/// 剪贴板消息上限（rtc-common.js CLIP_MAX）
pub const CLIP_MAX: usize = 200 * 1024;

#[derive(Default)]
struct ClipState {
    /// 上次同步过的内容（None = 还没读到初值）
    last: Option<String>,
    too_big: Option<String>,
    busy: bool,
    next_poll: Option<Instant>,
}

/// 与 rtc-common.js clipFits 相同：字符数（UTF-16）和整条 JSON 的字节数都不超过 CLIP_MAX
pub fn clip_fits(text: &str) -> bool {
    text.encode_utf16().count() <= CLIP_MAX && json!({"t": "clip", "text": text}).to_string().len() <= CLIP_MAX
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

struct Session {
    cfg: HostConfig,
    env: Arc<dyn HostEnv>,
    displays: Vec<DisplayInfo>,
    current: DisplayInfo,
    quality: Quality,
    abr: AbrState,
    abr_prev: Option<(u64, i64)>,
    capture_params: CaptureParams,
    video: VideoPipeline,
    pc: Arc<dyn PeerConnection>,
    track: Arc<TrackLocalStaticRTP>,
    packetizer: RtpPacketizer,
    ctrl: Arc<dyn DataChannel>,
    input: InputSession,
    file: Arc<dyn DataChannel>,
    files: FileRx,
    clip: ClipState,
    tasks: Vec<JoinHandle<()>>,
    dc_tx: mpsc::UnboundedSender<DcEvent>,
    remote_set: bool,
    ice_queue: Vec<Value>,
    connected: bool,
    connect_deadline: Option<Instant>,
    disconnect_deadline: Option<Instant>,
    ctrl_open: bool,
    ready: bool,
    closing: bool,
    next_ping: Option<Instant>,
    next_abr: Option<Instant>,
    pli_task: bool,
    got_pong: bool,
    rng: XorShift,
    sent_frames: u64,
    started: Instant,
}

pub(crate) async fn run(cfg: HostConfig, env: Arc<dyn HostEnv>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let conn_id = cfg.conn_id.clone();
    let (pc_tx, mut pc_rx) = mpsc::unbounded_channel();
    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel();
    let (enc_tx, mut enc_rx) = mpsc::channel::<EncodedFrame>(4);
    let mut s = match Session::start(cfg, env.clone(), pc_tx, dc_tx, enc_tx).await {
        Ok(s) => s,
        Err((reason, msg)) => {
            log::warn!("[host] 会话启动失败 {conn_id} {reason}：{msg}");
            env.close(&conn_id, reason);
            return;
        }
    };
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    while !s.closing {
        tokio::select! {
            cmd = rx.recv() => match cmd {
                Some(Cmd::Signal(v)) => s.on_signal(v).await,
                Some(Cmd::Stop) | None => s.closing = true,
            },
            Some(ev) = pc_rx.recv() => s.on_pc_event(ev).await,
            Some(ev) = dc_rx.recv() => s.on_dc_event(ev).await,
            Some(f) = enc_rx.recv() => s.send_frame(f).await,
            _ = tick.tick() => s.on_tick().await,
        }
    }
    s.cleanup().await;
}

impl Session {
    async fn start(
        cfg: HostConfig,
        env: Arc<dyn HostEnv>,
        pc_tx: mpsc::UnboundedSender<PcEvent>,
        dc_tx: mpsc::UnboundedSender<DcEvent>,
        enc_tx: mpsc::Sender<EncodedFrame>,
    ) -> Result<Session, (&'static str, String)> {
        let displays = list_displays(&cfg);
        // 没有可抓的屏幕：mac 未授权屏幕录制，或 Windows 远程桌面会话已断开 / 最小化
        let current =
            displays.iter().find(|d| d.primary).or(displays.first()).cloned().ok_or(("capture-failed", "没有可用的显示器".into()))?;
        let quality = abr::quality(&cfg.quality).unwrap_or(abr::BALANCED);
        let ab = AbrState::new(quality.max_bitrate);
        let params = capture_params(&quality, &current);
        let mut video = VideoPipeline::new(ab.bitrate, quality.max_fps, enc_tx);
        let size = video.capture(&current, params).map_err(|e| ("capture-failed", e))?;
        log::info!(
            "[host] 会话 {} 控制端 {} 抓屏 {} {}x{} → {}x{} 画质 {}",
            cfg.conn_id,
            cfg.peer_id,
            current.id,
            current.width,
            current.height,
            size.0,
            size.1,
            quality.level
        );

        let pc = rtc_conn::build(&cfg.ice_servers, pc_tx).await.map_err(|e| ("host-error", e))?;
        let ssrc = rand_u32();
        let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            // 浏览器要求 msid / cname 非空
            MediaStreamId::from(format!("ppdesk-{}", uuid::Uuid::new_v4().simple())),
            MediaStreamTrackId::from(format!("screen-{}", uuid::Uuid::new_v4().simple())),
            "screen".into(),
            RtpCodecKind::Video,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(ssrc), ..Default::default() },
                codec: rtc_conn::h264_codec(),
                ..Default::default()
            }],
        )));
        // sendonly：浏览器作为应答方不需要回传媒体
        pc.add_transceiver_from_track(
            track.clone() as Arc<dyn TrackLocal>,
            Some(RTCRtpTransceiverInit { direction: RTCRtpTransceiverDirection::Sendonly, streams: vec![], send_encodings: vec![] }),
        )
        .await
        .map_err(|e| ("host-error", format!("添加视频轨失败：{e}")))?;
        let ordered = || Some(RTCDataChannelInit { ordered: true, ..Default::default() });
        let ctrl = pc.create_data_channel("ctrl", ordered()).await.map_err(|e| ("host-error", format!("创建 ctrl 通道失败：{e}")))?;
        let file = pc.create_data_channel("file", ordered()).await.map_err(|e| ("host-error", format!("创建 file 通道失败：{e}")))?;
        let files = {
            let tx = dc_tx.clone();
            let writer = crate::files::spawn_writer(cfg.conn_id.clone(), move |r| {
                let _ = tx.send(DcEvent::FileWritten(r));
            });
            FileRx::new(writer, env.download_dir())
        };
        let input = {
            let tx = dc_tx.clone();
            InputSession::new(
                InputConfig {
                    conn_id: cfg.conn_id.clone(),
                    host_platform: cfg.host_platform.clone(),
                    fake_log: cfg.fake_input.then(|| cfg.user_data.join("input-log.jsonl")),
                },
                Arc::new(move |m| {
                    let _ = tx.send(DcEvent::Toast(m));
                }),
            )
        };
        let mut tasks = vec![];
        for (dc, is_ctrl) in [(ctrl.clone(), true), (file.clone(), false)] {
            let tx = dc_tx.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(ev) = dc.poll().await {
                    let closed = matches!(ev, DataChannelEvent::OnClose);
                    if tx.send(if is_ctrl { DcEvent::Ctrl(ev) } else { DcEvent::File(ev) }).is_err() || closed {
                        break;
                    }
                }
            }));
        }
        let offer = pc.create_offer(None).await.map_err(|e| ("host-error", format!("createOffer 失败：{e}")))?;
        pc.set_local_description(offer).await.map_err(|e| ("host-error", format!("setLocalDescription 失败：{e}")))?;
        let sdp = pc.local_description().await.map(|d| d.sdp).unwrap_or_default();
        log::info!("[host] 已发送 offer {}", rtc_conn::sdp_summary(&sdp));
        env.send_signal(&cfg.conn_id, json!({"kind": "offer", "sdp": sdp}));

        Ok(Session {
            packetizer: RtpPacketizer::new(ssrc, rtc_conn::H264_PT, Instant::now()),
            cfg,
            env,
            displays,
            current,
            quality,
            abr: ab,
            abr_prev: None,
            capture_params: params,
            video,
            pc,
            track,
            ctrl,
            input,
            files,
            clip: ClipState::default(),
            file,
            tasks,
            dc_tx,
            remote_set: false,
            ice_queue: vec![],
            connected: false,
            connect_deadline: Some(Instant::now() + CONNECT_TIMEOUT),
            disconnect_deadline: None,
            ctrl_open: false,
            ready: false,
            closing: false,
            next_ping: None,
            next_abr: None,
            pli_task: false,
            got_pong: false,
            rng: XorShift(rand_u32() as u64 | 1),
            sent_frames: 0,
            started: Instant::now(),
        })
    }

    fn close(&mut self, reason: &str) {
        if self.closing {
            return;
        }
        self.closing = true;
        log::info!("[host] 结束会话 {} {reason}", self.cfg.conn_id);
        self.env.close(&self.cfg.conn_id, reason);
    }

    async fn cleanup(&mut self) {
        // 先停掉持有 DataChannel / 轨道事件锁的任务，再关连接（否则 close 里的 unbind 可能等锁）
        for t in self.tasks.drain(..) {
            t.abort();
        }
        // 没收完的文件删掉（写盘线程在 FileRx 释放后也会清理）
        self.files.abort();
        let st = self.video.stats();
        log::info!(
            "[host] 会话清理 {}：抓屏 {} 帧，编码 {} 帧（关键帧 {}），发送 {} 帧，{:.0}s，编码器 {}",
            self.cfg.conn_id,
            st.frames_captured,
            st.frames_encoded,
            st.keyframes,
            self.sent_frames,
            self.started.elapsed().as_secs_f64(),
            st.encoder
        );
        let pc = self.pc.clone();
        if tokio::time::timeout(Duration::from_secs(3), pc.close()).await.is_err() {
            log::warn!("[host] 关闭 PeerConnection 超时");
        }
    }

    // ------------------------------------------------------------ 信令

    async fn on_signal(&mut self, data: Value) {
        match data.get("kind").and_then(|k| k.as_str()).unwrap_or("") {
            "answer" => {
                if self.remote_set {
                    return;
                }
                let sdp = match data.get("sdp") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Object(o)) => o.get("sdp").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                    _ => String::new(),
                };
                let desc = match RTCSessionDescription::answer(sdp) {
                    Ok(d) => d,
                    Err(e) => {
                        log::warn!("[host] answer 无效 {e}");
                        return self.close("host-error");
                    }
                };
                // fmac 已由 SessionManager 校验；再确认 webrtc-rs 实际使用的指纹都在 fmac 覆盖范围内（两个 SDP 解析器的差异）
                if let Err(e) = rtc_conn::check_answer_fingerprints(&desc) {
                    log::warn!("[host] {e}，可能遭到中间人攻击 {}", self.cfg.conn_id);
                    return self.close("insecure");
                }
                if let Err(e) = self.pc.set_remote_description(desc).await {
                    log::warn!("[host] setRemoteDescription 失败 {e}");
                    return self.close("host-error");
                }
                self.remote_set = true;
                for c in std::mem::take(&mut self.ice_queue) {
                    self.add_ice(&c).await;
                }
                log::info!("[host] 已设置 answer {}", self.cfg.conn_id);
            }
            "ice" => {
                let Some(c) = data.get("candidate").filter(|c| c.is_object()).cloned() else { return };
                if self.remote_set {
                    self.add_ice(&c).await;
                } else if self.ice_queue.len() < MAX_ICE_QUEUE {
                    self.ice_queue.push(c);
                }
            }
            "toast" => {
                if let Some(m) = data.get("msg").and_then(|m| m.as_str()) {
                    self.toast(m).await;
                }
            }
            "hangup" => {
                let r = data.get("reason").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).unwrap_or("peer-closed").to_string();
                self.close(&r);
            }
            "bye" => self.closing = true,
            _ => {}
        }
    }

    async fn add_ice(&mut self, c: &Value) {
        let init = RTCIceCandidateInit {
            candidate: c.get("candidate").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            sdp_mid: c.get("sdpMid").and_then(|v| v.as_str()).map(String::from),
            sdp_mline_index: c.get("sdpMLineIndex").and_then(|v| v.as_u64()).map(|v| v as u16),
            username_fragment: c.get("usernameFragment").and_then(|v| v.as_str()).map(String::from),
            ..Default::default()
        };
        if init.candidate.is_empty() {
            return;
        }
        if let Err(e) = self.pc.add_ice_candidate(init).await {
            log::debug!("[host] addIceCandidate 失败 {e}");
        }
    }

    // ------------------------------------------------------------ 连接状态

    async fn on_pc_event(&mut self, ev: PcEvent) {
        match ev {
            PcEvent::Candidate(c) => self.env.send_signal(&self.cfg.conn_id, json!({"kind": "ice", "candidate": c})),
            PcEvent::State(s) => {
                log::info!("[host] connectionState {s} {}", self.cfg.conn_id);
                match s {
                    RTCPeerConnectionState::Connected => {
                        self.connected = true;
                        self.connect_deadline = None;
                        self.disconnect_deadline = None;
                        self.video.request_idr();
                        if !self.pli_task {
                            self.pli_task = true;
                            self.spawn_keyframe_listener();
                        }
                    }
                    RTCPeerConnectionState::Disconnected => {
                        self.disconnect_deadline = Some(Instant::now() + DISCONNECT_GRACE);
                    }
                    RTCPeerConnectionState::Failed => {
                        let r = if self.connected { "network-lost" } else { "ice-failed" };
                        self.close(r);
                    }
                    RTCPeerConnectionState::Closed => self.close("peer-closed"),
                    _ => {}
                }
            }
        }
    }

    /// 浏览器发来的 PLI / FIR（经 KeyframeRequestInterceptor 交给应用）→ 请求 IDR
    fn spawn_keyframe_listener(&mut self) {
        let track = self.track.clone();
        let tx = self.dc_tx.clone();
        self.tasks.push(tokio::spawn(async move {
            loop {
                match track.poll().await {
                    Some(TrackLocalEvent::OnRtcpPacket(p)) => {
                        if rtc_conn::has_keyframe_request(&p) && tx.send(DcEvent::KeyframeRequest).is_err() {
                            break;
                        }
                    }
                    Some(_) => {}
                    // 还没绑定到发送器：稍后再试
                    None => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        }));
    }

    async fn on_tick(&mut self) {
        let now = Instant::now();
        if let Some(e) = self.video.error() {
            log::error!("[host] 视频管线失败 {e}");
            return self.close("host-error");
        }
        if let Some(e) = self.video.capture_ended() {
            // 与 host.js watchTrack 相同：采集停止（显示器拔掉、用户在菜单栏停止共享、撤销权限）就结束会话，不留一个定格画面
            log::warn!("[host] 采集已停止 {e}");
            self.toast("被控端屏幕采集已停止").await;
            return self.close("capture-ended");
        }
        if self.connect_deadline.is_some_and(|d| now >= d) && !self.connected {
            return self.close("ice-timeout");
        }
        if self.disconnect_deadline.is_some_and(|d| now >= d) {
            return self.close("network-lost");
        }
        if self.next_ping.is_some_and(|t| now >= t) {
            self.next_ping = Some(now + PING_INTERVAL);
            self.send_ctrl(&json!({"t": "ping", "ts": now_ms()})).await;
        }
        if self.ctrl_open && !self.clip.busy && self.clip.next_poll.is_some_and(|t| now >= t) {
            self.clip.next_poll = Some(now + CLIP_POLL);
            self.clip.busy = true;
            self.read_clipboard(false);
        }
        if self.next_abr.is_some_and(|t| now >= t) {
            self.next_abr = Some(now + Duration::from_millis(abr::INTERVAL_MS));
            self.abr_tick().await;
        }
    }

    // ------------------------------------------------------------ 视频

    async fn send_frame(&mut self, f: EncodedFrame) {
        if !self.connected {
            return; // 连上之前的帧丢掉；连上时会请求 IDR
        }
        for p in self.packetizer.packetize(&f) {
            if self.cfg.fake_loss > 0.0 && self.rng.next_f64() < self.cfg.fake_loss {
                continue;
            }
            if let Err(e) = self.track.write_rtp(p).await {
                log::debug!("[host] 写 RTP 失败 {e}");
                return;
            }
        }
        self.sent_frames += 1;
        if self.sent_frames == 1 {
            log::info!("[host] 开始发送画面 {}x{} {}", f.width, f.height, self.cfg.conn_id);
        }
    }

    fn apply_rate(&self) {
        self.video.set_rate(self.abr.bitrate, self.quality.max_fps);
    }

    /// 画质档位：抓屏尺寸 / 帧率变了就重开抓屏（SCK GPU 缩放），码率交给编码器
    async fn apply_quality(&mut self, q: Quality) {
        self.quality = q;
        if self.abr.ceiling != q.max_bitrate {
            self.abr = AbrState::new(q.max_bitrate);
        }
        self.apply_rate();
        let params = capture_params(&q, &self.current);
        if params != self.capture_params {
            let cur = self.current.clone();
            match self.video.capture(&cur, params) {
                Ok(size) => {
                    self.capture_params = params;
                    log::info!(
                        "[host] 画质 {} 抓屏 {}x{} @{}fps 码率 {}",
                        q.level,
                        size.0,
                        size.1,
                        params.fps,
                        abr::format_bitrate(self.abr.bitrate)
                    );
                }
                Err(e) => {
                    log::warn!("[host] 按新画质重开抓屏失败 {e}");
                    self.close("capture-failed");
                }
            }
        } else {
            log::info!("[host] 画质 {} 码率 {}", q.level, abr::format_bitrate(self.abr.bitrate));
        }
    }

    async fn send_abr(&mut self, loss: Option<f64>, rtt: Option<u64>) {
        let a = self.abr;
        self.send_ctrl(&json!({
            "t": "abr",
            "auto": a.auto(),
            "bitrate": a.bitrate,
            "ceiling": a.ceiling,
            "loss": loss.map(|l| (l * 1000.0).round() / 1000.0),
            "rtt": rtt,
        }))
        .await;
    }

    /// 每 2s：outbound-rtp 的发送包数 + remote-inbound-rtp（RTCP RR）的累计丢包与 RTT → 丢包规则调码率
    async fn abr_tick(&mut self) {
        if !self.connected {
            return;
        }
        let report = self.pc.get_stats(Instant::now(), StatsSelector::None).await;
        let mut sent = None;
        let mut lost = None;
        let mut rtt = None;
        for e in report.iter() {
            match e {
                RTCStatsReportEntry::OutboundRtp(o) if o.sent_rtp_stream_stats.rtp_stream_stats.kind == RtpCodecKind::Video => {
                    sent = Some(o.sent_rtp_stream_stats.packets_sent);
                }
                RTCStatsReportEntry::RemoteInboundRtp(r) if r.received_rtp_stream_stats.rtp_stream_stats.kind == RtpCodecKind::Video => {
                    lost = Some(r.received_rtp_stream_stats.packets_lost);
                    if r.round_trip_time_measurements > 0 {
                        rtt = Some((r.round_trip_time * 1000.0).round() as u64);
                    }
                }
                _ => {}
            }
        }
        let (Some(sent), Some(lost)) = (sent, lost) else { return };
        let cur = (sent, lost);
        let loss = abr::compute_loss_rate(self.abr_prev, cur);
        self.abr_prev = Some(cur);
        let (next, changed, action) = self.abr.step(loss, now_ms());
        self.abr = next;
        if changed {
            self.apply_rate();
            log::info!(
                "[host] 自适应码率 {action:?} {} 丢包 {} RTT {:?}",
                abr::format_bitrate(self.abr.bitrate),
                loss.map(|l| format!("{:.1}%", l * 100.0)).unwrap_or("-".into()),
                rtt
            );
            self.send_abr(loss, rtt).await;
        }
    }

    // ------------------------------------------------------------ 显示器

    fn public_displays(&self) -> Value {
        Value::Array(
            self.displays
                .iter()
                .map(|d| json!({"id": d.id, "name": d.name, "width": d.width, "height": d.height, "primary": d.primary}))
                .collect(),
        )
    }

    async fn send_displays(&mut self) {
        let msg = json!({"t": "displays", "list": self.public_displays(), "current": self.current.id});
        self.send_ctrl(&msg).await;
    }

    async fn switch_display(&mut self, id: &str) {
        let fresh = list_displays(&self.cfg);
        if !fresh.is_empty() {
            self.displays = fresh;
        }
        let Some(target) = self.displays.iter().find(|d| d.id == id).cloned() else {
            self.toast("找不到该显示器").await;
            return self.send_displays().await;
        };
        if target.id == self.current.id {
            return self.send_displays().await;
        }
        // 切屏前释放按下的键，避免在新屏幕上「粘键」
        self.input.release_all(&self.target());
        let params = capture_params(&self.quality, &target);
        match self.video.capture(&target, params) {
            Ok(size) => {
                self.current = target;
                self.capture_params = params;
                log::info!("[host] 已切换到显示器 {} {} {}x{}", self.current.id, self.current.name, size.0, size.1);
            }
            Err(e) => {
                log::warn!("[host] 切换显示器失败 {e}");
                self.toast(&format!("切换显示器失败：{e}")).await;
                // 切换失败：恢复抓原来的显示器
                let cur = self.current.clone();
                let p = self.capture_params;
                if self.video.capture(&cur, p).is_err() {
                    return self.close("capture-failed");
                }
            }
        }
        self.send_displays().await;
    }

    // ------------------------------------------------------------ 通道

    async fn send_ctrl(&self, msg: &Value) -> bool {
        if !self.ctrl_open {
            return false;
        }
        self.ctrl.send_text(&msg.to_string()).await.is_ok()
    }

    async fn toast(&self, msg: &str) {
        self.send_ctrl(&json!({"t": "toast", "msg": msg})).await;
    }

    async fn on_dc_event(&mut self, ev: DcEvent) {
        match ev {
            DcEvent::KeyframeRequest => self.video.request_idr_throttled(),
            DcEvent::Toast(m) => self.toast(&m).await,
            DcEvent::Ctrl(e) => match e {
                DataChannelEvent::OnOpen => self.on_ctrl_open().await,
                DataChannelEvent::OnMessage(m) => {
                    if m.is_string {
                        if let Ok(v) = serde_json::from_slice::<Value>(&m.data) {
                            self.on_ctrl_message(v).await;
                        }
                    }
                }
                DataChannelEvent::OnClose => {
                    log::info!("[host] ctrl 通道关闭 {}", self.cfg.conn_id);
                    self.ctrl_open = false;
                    self.input.release_all(&self.target());
                    if self.ready {
                        self.close("peer-closed");
                    }
                }
                _ => {}
            },
            DcEvent::File(e) => match e {
                DataChannelEvent::OnOpen => log::info!("[host] file 通道已打开 {}", self.cfg.conn_id),
                DataChannelEvent::OnMessage(m) => {
                    if m.is_string {
                        if let Ok(v) = serde_json::from_slice::<Value>(&m.data) {
                            self.files.on_text(&v);
                        }
                    } else {
                        self.files.on_binary(&m.data);
                    }
                    self.flush_file_out().await;
                }
                DataChannelEvent::OnClose => {
                    self.files.abort();
                    self.flush_file_out().await;
                }
                _ => {}
            },
            DcEvent::FileWritten(r) => {
                self.files.on_written(r);
                self.flush_file_out().await;
            }
            DcEvent::ClipRead { text, baseline } => self.on_clip_read(text, baseline).await,
        }
    }

    async fn on_ctrl_open(&mut self) {
        log::info!("[host] ctrl 通道已打开 {}", self.cfg.conn_id);
        self.ctrl_open = true;
        self.send_displays().await;
        if !self.ready {
            self.ready = true;
            self.env.session_ready(&self.cfg.conn_id);
        }
        let now = Instant::now();
        self.next_ping = Some(now + PING_INTERVAL);
        self.next_abr = Some(now + Duration::from_millis(abr::INTERVAL_MS));
        // 剪贴板：先记下当前内容作为初值（不同步给对方），之后每秒检查变化
        if self.clip.next_poll.is_none() {
            self.read_clipboard(true);
            self.clip.next_poll = Some(now + CLIP_POLL);
        }
    }

    fn read_clipboard(&self, baseline: bool) {
        let env = self.env.clone();
        let tx = self.dc_tx.clone();
        tokio::task::spawn_blocking(move || {
            let text = env.read_clipboard();
            let _ = tx.send(DcEvent::ClipRead { text, baseline });
        });
    }

    async fn on_clip_read(&mut self, text: String, baseline: bool) {
        if baseline {
            if self.clip.last.is_none() {
                self.clip.last = Some(text);
            }
            return;
        }
        self.clip.busy = false;
        let Some(last) = self.clip.last.as_ref() else { return };
        if text.is_empty() || *last == text {
            return;
        }
        if !clip_fits(&text) {
            if self.clip.too_big.as_ref() != Some(&text) {
                self.toast(&format!("对方剪贴板内容过大（超过 {}），未同步", crate::files::format_bytes(CLIP_MAX as u64))).await;
            }
            self.clip.too_big = Some(text);
            return;
        }
        // 发送成功后才记为已同步，失败的下次轮询还会再试
        if self.send_ctrl(&json!({"t": "clip", "text": text})).await {
            self.clip.last = Some(text);
        }
    }

    /// 控制端发来的剪贴板
    fn write_clip(&mut self, text: &str) {
        if text.len() > CLIP_MAX {
            return;
        }
        self.clip.last = Some(text.to_string());
        let env = self.env.clone();
        let t = text.to_string();
        tokio::task::spawn_blocking(move || env.write_clipboard(&t));
    }

    async fn flush_file_out(&mut self) {
        for m in std::mem::take(&mut self.files.out) {
            if let Err(e) = self.file.send_text(&m.to_string()).await {
                log::debug!("[host] file 通道发送失败 {e}");
            }
        }
    }

    async fn on_ctrl_message(&mut self, msg: Value) {
        let Some(t) = msg.get("t").and_then(|t| t.as_str()) else { return };
        match t {
            "ping" => {
                let ts = msg.get("ts").cloned().unwrap_or(Value::Null);
                self.send_ctrl(&json!({"t": "pong", "ts": ts})).await;
            }
            "clip" => {
                if let Some(t) = msg.get("text").and_then(|t| t.as_str()) {
                    self.write_clip(t);
                }
            }
            "pong" => {
                if !self.got_pong {
                    self.got_pong = true;
                    let rtt = msg.get("ts").and_then(|t| t.as_u64()).map(|t| now_ms().saturating_sub(t));
                    log::info!("[host] 收到 pong rtt={rtt:?}ms {}", self.cfg.conn_id);
                }
            }
            "switch-display" => {
                let id = match msg.get("id") {
                    Some(Value::String(s)) => s.clone(),
                    Some(v @ Value::Number(_)) => v.to_string(),
                    _ => return,
                };
                self.switch_display(&id).await;
            }
            "quality" => {
                let Some(q) = msg.get("level").and_then(|l| l.as_str()).and_then(abr::quality) else { return };
                // 用户重新选档：从新档位上限开始自适应
                let was_auto = self.abr.auto();
                self.abr = AbrState::new(q.max_bitrate);
                self.apply_quality(q).await;
                if was_auto {
                    self.send_abr(None, None).await;
                }
            }
            _ => {
                let Some(evt) = InputEvent::parse(&msg) else { return };
                let msg_from = ppdesk_input::from_platform_of(&msg);
                let from = ppdesk_input::effective_from_platform(&evt, &self.cfg.peer_platform, msg_from.as_deref()).to_string();
                if self.cfg.host_platform == "win" {
                    if let InputEvent::Combo { keys } = &evt {
                        if ppdesk_input::is_ctrl_alt_del(keys) {
                            // 与 host.js 相同：被控端是 Windows 时直接拒绝，不交给注入层
                            self.toast("Windows 系统限制，无法远程发送 Ctrl+Alt+Del").await;
                            return;
                        }
                    }
                }
                self.input.handle(evt, &from, &self.target());
            }
        }
    }

    /// 输入注入的目标：当前显示器
    fn target(&self) -> Target {
        let b = self.current.bounds;
        Target { display_id: self.current.id.clone(), bounds: ppdesk_input::Bounds { x: b.x, y: b.y, width: b.width, height: b.height } }
    }
}

/// 档位 → 抓屏参数；测试画面固定 30fps（与 Electron 版 captureStream(30) 相同）
fn capture_params(q: &Quality, d: &DisplayInfo) -> CaptureParams {
    CaptureParams { max_width: q.max_width, fps: if d.fake { 30 } else { q.max_fps } }
}

fn list_displays(cfg: &HostConfig) -> Vec<DisplayInfo> {
    if cfg.fake_screens > 0 {
        ppdesk_media::fake::fake_displays(cfg.fake_screens)
    } else {
        ppdesk_media::list_displays(false)
    }
}

/// 测试丢包用的小随机数发生器
struct XorShift(u64);

impl XorShift {
    fn next_f64(&mut self) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn rand_u32() -> u32 {
    let u = uuid::Uuid::new_v4();
    let b = u.as_bytes();
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
