//! 被控端会话 actor：逐段对照 `src/renderer/host/host.js` 移植（顺序、计时器、结束原因、ctrl 消息字段都与之相同）。
//!
//! 资源释放：PeerConnection 与会话里的异步任务由 [`Teardown`] 持有，正常结束、启动中途出错、会话任务 panic
//! 三种情况都会关闭连接、停止任务；抓屏 / 编码 / 注入 / 光标 / 写盘线程随各自的对象 drop 停止。

use crate::abr::{self, AbrState, Clarity, Quality};
use crate::clip::{self, ClipKind, Inbox, Meta, OutBatch};
use crate::cursor::{CursorPoller, CursorSender};
use crate::files::{FileRx, WriteResult};
use crate::rtc_conn::{self, PcEvent};
use crate::video::{send_loop, RtpPacketizer, SendState, VideoPipeline};
use crate::{Cmd, FakePanic, HostConfig, HostEnv};
use ppdesk_input::{InputConfig, InputEvent, InputSession, Target};
use ppdesk_media::cursor::CursorSample;
use ppdesk_media::{CaptureParams, DisplayInfo, EncodedFrame};
use rtc::data_channel::RTCDataChannelInit;
use rtc::media_stream::{MediaStreamId, MediaStreamTrack, MediaStreamTrackId};
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind};
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use rtc::statistics::report::RTCStatsReportEntry;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
/// 连上后网络中断，最多等多久恢复（期间 ICE 重启重连，直连不通时 ICE 会选中转），超时才结束会话
pub const RECONNECT_WINDOW: Duration = Duration::from_secs(180);
/// disconnected 持续多久后主动 ICE 重启（短暂抖动 ICE 自己会恢复，不必重启）
const RESTART_AFTER_DISCONNECT: Duration = Duration::from_secs(3);
/// 重启后迟迟没恢复：按这些间隔再重启（用完后一直用最后一个）
const RESTART_RETRY: [Duration; 3] = [Duration::from_secs(8), Duration::from_secs(12), Duration::from_secs(15)];
/// 重启的 answer 迟迟不来（信令也断了）多久后不再等它、直接再发 offer
const ANSWER_WAIT: Duration = Duration::from_secs(15);
/// 控制端连着报网络变化（地址先消失再出现）时，两次重启至少隔这么久
const RENEGOTIATE_GAP: Duration = Duration::from_secs(1);
/// 走中转后隔多久试一次切回直连（每次翻倍），一段中转期间最多试几次。
/// ICE 重启会丢掉当前候选对，直连不通时要等中转候选重新连上，画面会停几秒，所以不能试得太勤
const DIRECT_PROBE_FIRST: Duration = Duration::from_secs(30);
const DIRECT_PROBE_MAX: Duration = Duration::from_secs(600);
const DIRECT_PROBE_LIMIT: u32 = 6;
/// 连上后隔多久查一次选中的候选对（统计刚连上时可能还没更新）
const PATH_CHECK_DELAY: Duration = Duration::from_secs(2);
/// 首次连上就走中转：先用这个码率起步（首个关键帧小，过中转不容易丢、第一帧出得快），
/// 过 [`RELAY_WARMUP`] 再恢复到画质档位的上限（自适应码率这期间降过就不动）
const RELAY_START_BITRATE: u32 = 1_500_000;
const RELAY_WARMUP: Duration = Duration::from_secs(4);
pub const PING_INTERVAL: Duration = Duration::from_secs(2);
const MAX_ICE_QUEUE: usize = 100;

pub(crate) enum DcEvent {
    Ctrl(DataChannelEvent),
    File(DataChannelEvent),
    /// input 通道（不排序、不重传，只传鼠标移动）
    Input(DataChannelEvent),
    /// 光标线程：位置或形状变了
    Cursor(CursorSample),
    KeyframeRequest,
    /// 输入线程要提示控制端的话
    Toast(String),
    /// 写盘线程的回报
    FileWritten(WriteResult),
    /// 读到的剪贴板（baseline = 会话开始时记下的初值，不同步）。文字为空、序号变了（图片 / 文件）时 media 是读好准备发的一批
    ClipRead {
        text: String,
        baseline: bool,
        seq: u64,
        gen: u64,
        /// 读到的图片 / 文件：(内容指纹, 准备发的一批)；与上次发过 / 写入的内容相同时为 None
        media: Option<ClipMediaRead>,
    },
    /// 一批图片 / 文件发完了（失败时带原因）
    ClipSent(Option<String>),
    /// 写入剪贴板的结果（成功时是写入后的剪贴板序号）
    ClipWritten(Result<(u64, u64), String>),
    /// 读到的分辨率列表（res-list 的字段，display = 读的是哪台显示器）
    ResList {
        display: String,
        v: Value,
    },
    /// 修改 / 恢复分辨率的结果（res-result 的字段）
    ResResult(Value),
    /// 本机 NAT 类型探测结果（发给控制端写进日志，排查为什么走了中转）
    Nat(Value),
}

/// 剪贴板轮询间隔（与 host.js CLIP_POLL 相同）
pub const CLIP_POLL: Duration = Duration::from_secs(1);
/// 剪贴板消息上限（rtc-common.js CLIP_MAX）
pub const CLIP_MAX: usize = 200 * 1024;

/// 读到的剪贴板图片 / 文件：(内容指纹（读取失败时 None）, 准备发的一批)
type ClipMediaRead = (Option<u64>, Result<(OutBatch, usize), clip::Notice>);

#[derive(Default)]
struct ClipState {
    /// 上次同步过的内容（None = 还没读到初值）
    last: Option<String>,
    too_big: Option<String>,
    /// 一次读剪贴板还没回来，或正在写剪贴板
    busy: bool,
    next_poll: Option<Instant>,
    /// 上次处理过的剪贴板序号（图片 / 文件同步用；None = 还没读到初值）
    seq: Option<u64>,
    /// 上次发出 / 写入的图片 / 文件的内容指纹：序号变了但内容相同就不再发
    digest: Option<u64>,
    /// 每次开始写剪贴板 +1：写之前开始的读取结果作废（否则会把自己写进去的内容再发回去）
    gen: u64,
    /// 控制端报过 clip-caps：能收图片 / 文件
    peer_caps: bool,
    /// 控制端关了剪贴板同步（clip-sync）：不发图片 / 文件
    peer_off: bool,
    /// 正在发一批图片 / 文件；发送中又来了新的，只留最新一批排队
    out_busy: bool,
    out_next: Option<OutBatch>,
    /// 控制端发来 file-pause 时为 true：暂停发送，file-resume 后继续
    paused: Arc<AtomicBool>,
    /// 正在收的一批（按序号攒齐后放进剪贴板）
    inbox: Option<Inbox>,
}

/// 与 rtc-common.js clipFits 相同：字符数（UTF-16）和整条 JSON 的字节数都不超过 CLIP_MAX
pub fn clip_fits(text: &str) -> bool {
    text.encode_utf16().count() <= CLIP_MAX && json!({"t": "clip", "text": text}).to_string().len() <= CLIP_MAX
}

/// 连接与异步任务的所有者：drop 时（启动失败提前返回、会话任务 panic）停止任务并在后台关闭连接；
/// 正常结束走 [`Teardown::shutdown`]（等关闭完成）
pub(crate) struct Teardown {
    pc: Option<Arc<dyn PeerConnection>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Teardown {
    fn new(pc: Arc<dyn PeerConnection>) -> Teardown {
        Teardown { pc: Some(pc), tasks: vec![] }
    }

    async fn shutdown(&mut self) {
        // 先停掉持有 DataChannel / 轨道事件锁的任务，再关连接（否则 close 里的 unbind 可能等锁）
        for t in self.tasks.drain(..) {
            t.abort();
        }
        if let Some(pc) = self.pc.take() {
            if tokio::time::timeout(Duration::from_secs(3), pc.close()).await.is_err() {
                log::warn!("[host] 关闭 PeerConnection 超时");
            }
        }
    }
}

impl Drop for Teardown {
    fn drop(&mut self) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
        if let Some(pc) = self.pc.take() {
            log::info!("[host] 会话异常结束，后台关闭连接");
            if let Ok(h) = tokio::runtime::Handle::try_current() {
                h.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(3), pc.close()).await;
                });
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

struct Session {
    cfg: HostConfig,
    env: Arc<dyn HostEnv>,
    displays: Vec<DisplayInfo>,
    current: DisplayInfo,
    /// 当前档位（已按控制端类型封顶，见 abr::for_client）
    quality: Quality,
    /// 控制端是手机（ctrl `client`）
    mobile: bool,
    /// 控制端选的传输清晰度（ctrl `clarity`）
    clarity: Clarity,
    /// 正在修改对方分辨率（res-set / res-reset 还没结果）
    res_busy: bool,
    /// 本采样间隔内收到的关键帧请求数 / 连续「频繁」的间隔数（abr::PLI_STORM_*）
    pli_count: u32,
    pli_hot: u32,
    abr: AbrState,
    abr_prev: Option<(u64, i64)>,
    capture_params: CaptureParams,
    video: VideoPipeline,
    send: Arc<SendState>,
    pc: Arc<dyn PeerConnection>,
    track: Arc<TrackLocalStaticRTP>,
    ctrl: Arc<dyn DataChannel>,
    input: InputSession,
    /// 已处理的最大鼠标移动序号（控制端发的 q）：移动经 input / ctrl 两条通道到达，更早的迟到了就丢掉
    mm_seq: f64,
    /// 鼠标移动统计：经 input 通道 / 经 ctrl / 迟到丢弃（日志与互通测试用）
    mm_count: [u64; 3],
    cursor: Option<CursorPoller>,
    cursor_tx: CursorSender,
    file: Arc<dyn DataChannel>,
    files: FileRx,
    /// file 通道里排队、还没处理的二进制字节（与 FileRx 共享）
    file_queued: Arc<AtomicUsize>,
    clip: ClipState,
    teardown: Teardown,
    dc_tx: mpsc::UnboundedSender<DcEvent>,
    remote_set: bool,
    ice_queue: Vec<Value>,
    connected: bool,
    /// 本机 ICE 的 IPv4 UDP 套接字端口（从本机候选里取），端口预测打洞从这个套接字发包
    ice_port: Option<u16>,
    /// 路由器上为 ICE 端口建的 UPnP 映射（会话结束时删除）
    upnp: Arc<std::sync::Mutex<Option<ppdesk_rtc::upnp::Mapping>>>,
    /// 本机 IPv4 host 候选（IP, 端口），UPnP 按通往路由器的网卡挑端口
    host_v4: Arc<std::sync::Mutex<Vec<(std::net::Ipv4Addr, u16)>>>,
    connect_deadline: Option<Instant>,
    net: NetRecovery,
    ctrl_open: bool,
    /// 本机 NAT 探测结果（ctrl 通道开了就发给控制端）
    nat: Option<Value>,
    /// 已把 SSH 配对请求交给本机用户，等答复
    ssh_pair_pending: bool,
    ready: bool,
    closing: bool,
    next_ping: Option<Instant>,
    next_abr: Option<Instant>,
    /// 每 [`VSTAT_INTERVAL`] 记一行被控端视频统计（抓屏路径、抓屏 / 编码帧率），并经 ctrl 的 host-stats 发给控制端
    next_vstat: Option<Instant>,
    /// 中转起步低码率的结束时间（见 [`RELAY_START_BITRATE`]）
    warmup_until: Option<Instant>,
    vstat_prev: Option<(Instant, u64, u64, u64)>,
    pli_task: bool,
    got_pong: bool,
    started: Instant,
}

/// 连上后的断网重连 / 中转切回直连状态
#[derive(Default)]
struct NetRecovery {
    /// 控制端报了 net-caps.iceRestart：能处理重启 offer（旧版本只能等 ICE 自己恢复）
    peer_restart: bool,
    /// 控制端只走中转（测试开关），不试切回直连
    peer_relay_only: bool,
    /// 已发重启 offer，等 answer（时间为发出时刻）
    answer_pending: Option<Instant>,
    /// 网络从什么时候开始中断（None = 正常）
    lost_since: Option<Instant>,
    next_restart: Option<Instant>,
    /// 本次中断已重启几次
    restarts: usize,
    /// 当前选中的候选对经过中转
    on_relay: bool,
    next_direct_probe: Option<Instant>,
    probe_backoff: Duration,
    probes: u32,
    /// 正在试切回直连（不算网络中断，失败了 ICE 会重新选中转）
    probing: bool,
    next_path_check: Option<Instant>,
    /// 本机候选的 sdpMid / sdpMLineIndex（重启后重发 UPnP 候选用）
    cand_meta: Option<(Value, Value)>,
    /// 控制端报了本机网络变化：在这之前发的重启 offer 都让控制端重新绑定套接字
    peer_rebind_until: Option<Instant>,
    /// 最近一次 RTCP 测得的往返延迟（ms）
    last_rtt: Option<u64>,
    /// 线路刚切换（直连 ↔ 中转）：记下切换前是否中转和当时的延迟，等新线路测出延迟后打一条对比日志
    rtt_cmp: Option<(bool, u64)>,
}

pub(crate) async fn run(cfg: HostConfig, env: Arc<dyn HostEnv>, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let conn_id = cfg.conn_id.clone();
    let (pc_tx, mut pc_rx) = mpsc::unbounded_channel();
    let (dc_tx, mut dc_rx) = mpsc::unbounded_channel();
    let (enc_tx, enc_rx) = mpsc::channel::<EncodedFrame>(4);
    let mut s = match Session::start(cfg, env.clone(), pc_tx, dc_tx, enc_tx, enc_rx).await {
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
        enc_rx: mpsc::Receiver<EncodedFrame>,
    ) -> Result<Session, (&'static str, String)> {
        ppdesk_media::cursor::set_fake_in_frame(cfg.fake_cursor_in_frame);
        let displays = list_displays(&cfg);
        // 没有可抓的屏幕：mac 未授权屏幕录制，或 Windows 远程桌面会话已断开 / 最小化
        let current =
            displays.iter().find(|d| d.primary).or(displays.first()).cloned().ok_or(("capture-failed", "没有可用的显示器".into()))?;
        let quality = abr::quality(&cfg.quality).unwrap_or(abr::BALANCED);
        let ab = AbrState::new(quality.max_bitrate);
        let params = capture_params(&quality, Clarity::Auto, false, &current);
        let mut video = VideoPipeline::with_fake_panic(ab.bitrate, quality.max_fps, enc_tx, cfg.fake_panic);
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

        let pc = rtc_conn::build(&cfg.ice_servers, cfg.fake_net_loss, pc_tx).await.map_err(|e| ("host-error", e))?;
        {
            let (ice, tx) = (cfg.ice_servers.clone(), dc_tx.clone());
            tokio::task::spawn_blocking(move || {
                let _ = tx.send(DcEvent::Nat(ppdesk_rtc::natprobe::probe(&ice)));
            });
        }
        // 从这里起提前返回（?）也会关闭连接、停止任务
        let mut teardown = Teardown::new(pc.clone());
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
        // 鼠标移动专用：不排序、不重传（与 host.js 相同，创建顺序 ctrl、file、input）
        let input_dc = pc
            .create_data_channel("input", Some(RTCDataChannelInit { ordered: false, max_retransmits: Some(0), ..Default::default() }))
            .await
            .map_err(|e| ("host-error", format!("创建 input 通道失败：{e}")))?;
        let files = {
            let tx = dc_tx.clone();
            let writer = crate::files::spawn_writer(cfg.conn_id.clone(), cfg.fake_panic == FakePanic::File, move |r| {
                let _ = tx.send(DcEvent::FileWritten(r));
            });
            FileRx::new(writer, env.download_dir()).with_clip_root(cfg.user_data.join(clip::STAGING_DIR))
        };
        let file_queued = files.queued();
        let input = {
            let tx = dc_tx.clone();
            InputSession::new(
                InputConfig {
                    conn_id: cfg.conn_id.clone(),
                    host_platform: cfg.host_platform.clone(),
                    fake_log: cfg.fake_input.then(|| cfg.user_data.join("input-log.jsonl")),
                    fake_panic: cfg.fake_panic == FakePanic::Input,
                },
                Arc::new(move |m| {
                    let _ = tx.send(DcEvent::Toast(m));
                }),
            )
        };
        for (dc, kind) in [(ctrl.clone(), 0u8), (file.clone(), 1), (input_dc.clone(), 2)] {
            let tx = dc_tx.clone();
            let queued = file_queued.clone();
            teardown.tasks.push(tokio::spawn(async move {
                while let Some(ev) = dc.poll().await {
                    let closed = matches!(ev, DataChannelEvent::OnClose);
                    let ev = match kind {
                        0 => DcEvent::Ctrl(ev),
                        1 => {
                            // 计入文件接收积压：事件排在会话里还没处理时也占内存
                            if let DataChannelEvent::OnMessage(m) = &ev {
                                if !m.is_string {
                                    queued.fetch_add(m.data.len(), Ordering::SeqCst);
                                }
                            }
                            DcEvent::File(ev)
                        }
                        _ => DcEvent::Input(ev),
                    };
                    if tx.send(ev).is_err() || closed {
                        break;
                    }
                }
            }));
        }
        let send = Arc::new(SendState::default());
        send.bitrate.store(ab.bitrate, Ordering::Relaxed);
        send.fake_loss_permille.store((cfg.fake_loss.clamp(0.0, 0.5) * 1000.0).round() as u32, Ordering::Relaxed);
        teardown.tasks.push(tokio::spawn(send_loop(
            enc_rx,
            track.clone(),
            RtpPacketizer::new(ssrc, rtc_conn::H264_PT, Instant::now()),
            send.clone(),
            cfg.conn_id.clone(),
        )));
        let offer = pc.create_offer(None).await.map_err(|e| ("host-error", format!("createOffer 失败：{e}")))?;
        pc.set_local_description(offer).await.map_err(|e| ("host-error", format!("setLocalDescription 失败：{e}")))?;
        let sdp = pc.local_description().await.map(|d| d.sdp).unwrap_or_default();
        log::info!("[host] 已发送 offer {}", rtc_conn::sdp_summary(&sdp));
        env.send_signal(&cfg.conn_id, json!({"kind": "offer", "sdp": sdp}));

        Ok(Session {
            cfg,
            env,
            displays,
            current,
            quality,
            mobile: false,
            clarity: Clarity::Auto,
            res_busy: false,
            pli_count: 0,
            pli_hot: 0,
            abr: ab,
            abr_prev: None,
            capture_params: params,
            video,
            send,
            pc,
            track,
            ctrl,
            input,
            mm_seq: 0.0,
            mm_count: [0; 3],
            cursor: None,
            cursor_tx: CursorSender::default(),
            files,
            file_queued,
            clip: ClipState::default(),
            file,
            teardown,
            dc_tx,
            remote_set: false,
            ice_queue: vec![],
            connected: false,
            ice_port: None,
            upnp: Arc::default(),
            host_v4: Arc::default(),
            connect_deadline: Some(Instant::now() + CONNECT_TIMEOUT),
            net: NetRecovery::default(),
            ctrl_open: false,
            nat: None,
            ssh_pair_pending: false,
            ready: false,
            closing: false,
            next_ping: None,
            next_abr: None,
            next_vstat: None,
            warmup_until: None,
            vstat_prev: None,
            pli_task: false,
            got_pong: false,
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
        // 光标线程先停（它往 dc_tx 发）；没收完的文件删掉（写盘线程在 FileRx 释放后也会清理）
        self.cursor = None;
        self.files.abort();
        let st = self.video.stats();
        log::info!(
            "[host] 会话清理 {}：抓屏 {} 帧，编码 {} 帧（关键帧 {}），发送 {} 帧，光标更新 {} 次，{:.0}s，编码器 {}",
            self.cfg.conn_id,
            st.frames_captured,
            st.frames_encoded,
            st.keyframes,
            self.send.sent_frames.load(Ordering::Relaxed),
            self.cursor_tx.count,
            self.started.elapsed().as_secs_f64(),
            st.encoder
        );
        log::info!("[host] 鼠标移动：input 通道 {} 条，ctrl {} 条，迟到丢弃 {} 条", self.mm_count[0], self.mm_count[1], self.mm_count[2]);
        self.teardown.shutdown().await;
        let upnp = self.upnp.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(m) = upnp {
            tokio::spawn(async move { m.remove().await });
        }
        // 本会话改过的分辨率：没有其它会话在用就恢复（不等它，系统切换要一两秒）
        if self.cfg.fake_screens == 0 {
            let (dir, owner) = (self.cfg.user_data.clone(), self.cfg.conn_id.clone());
            tokio::task::spawn_blocking(move || crate::resolution::release(&dir, &owner, "会话结束"));
        }
    }

    // ------------------------------------------------------------ 信令

    async fn on_signal(&mut self, data: Value) {
        match data.get("kind").and_then(|k| k.as_str()).unwrap_or("") {
            "answer" => {
                let restart = self.net.answer_pending.is_some();
                if self.remote_set && !restart {
                    return;
                }
                let sdp = match data.get("sdp") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Object(o)) => o.get("sdp").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                    _ => String::new(),
                };
                let fec = sdp.to_ascii_lowercase().contains("flexfec-03/");
                let desc = match RTCSessionDescription::answer(sdp) {
                    Ok(d) => d,
                    Err(e) if restart => return log::warn!("[host] 重启的 answer 无效 {e}"),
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
                    // 重启的 answer 设置失败（例如和更早一次重启的 answer 错位）：不结束会话，等下一次重启
                    if restart {
                        return log::warn!("[host] 设置重启的 answer 失败 {e} {}", self.cfg.conn_id);
                    }
                    log::warn!("[host] setRemoteDescription 失败 {e}");
                    return self.close("host-error");
                }
                self.remote_set = true;
                self.net.answer_pending = None;
                for c in std::mem::take(&mut self.ice_queue) {
                    self.add_ice(&c).await;
                }
                if restart {
                    log::info!("[host] 已设置重启的 answer {}", self.cfg.conn_id);
                } else {
                    log::info!("[host] 已设置 answer {}（FlexFEC {}）", self.cfg.conn_id, if fec { "开" } else { "关" });
                }
            }
            "ice" => {
                let Some(c) = data.get("candidate").filter(|c| c.is_object()).cloned() else { return };
                // 重启期间 answer 还没到：候选属于新的 ICE 会话，先排队
                if self.remote_set && self.net.answer_pending.is_none() {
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
            // 本机用户对 SSH 配对请求的答复（应用壳发来），转给控制端
            "ssh-pair-result" => {
                if self.ssh_pair_pending {
                    self.ssh_pair_pending = false;
                    let mut r = data.get("result").filter(|r| r.is_object()).cloned().unwrap_or_else(|| json!({"ok": false}));
                    r["t"] = json!("ssh-pair-result");
                    self.send_ctrl(&r).await;
                }
            }
            "hangup" => {
                let r = data.get("reason").and_then(|r| r.as_str()).filter(|r| !r.is_empty()).unwrap_or("peer-closed").to_string();
                self.close(&r);
            }
            "bye" => self.closing = true,
            // 控制端本机网络变了（换 Wi-Fi / 断网又恢复）：立刻发重启 offer，让它在新地址上重新绑定套接字，
            // 不等 ICE 自己发现断了（要好几秒）。本机网络没变，不重新绑定（免得丢掉中转分配）
            "renegotiate" => {
                if !self.connected || !self.net.peer_restart {
                    return;
                }
                let now = Instant::now();
                self.net.peer_rebind_until = Some(now + RECONNECT_WINDOW);
                if self.net.answer_pending.is_some_and(|a| now < a + RENEGOTIATE_GAP) {
                    return;
                }
                let why = data.get("reason").and_then(|r| r.as_str()).unwrap_or("").to_string();
                self.net.probing = false;
                self.net.next_path_check = Some(now + RESTART_RETRY[0]);
                if why == "video-stalled" {
                    // 控制端视频看门狗：连接还通（数据通道正常）但视频 RTP 断了，多半是切网后 ICE 重启视频没跟上新路径。
                    // 两端都重新绑定套接字再走一遍 ICE 重启，并补一个关键帧
                    log::warn!("[host] 控制端收不到视频，ICE 重启并重新绑定 {}", self.cfg.conn_id);
                    self.restart_ice("控制端收不到视频", true).await;
                    self.video.request_idr_throttled();
                } else {
                    log::info!("[host] 控制端网络变化（{why}），ICE 重启 {}", self.cfg.conn_id);
                    self.restart_ice("控制端网络变化", false).await;
                }
            }
            // 控制端在对称型 NAT 后：从 ICE 套接字往它各公网出口的端口附近发包，给本机 NAT 开口子（见 ppdesk_rtc::portpredict）
            "punch" => {
                if self.connected && self.net.lost_since.is_none() && !self.net.probing {
                    return;
                }
                let round = data.get("round").and_then(|r| r.as_u64()).unwrap_or(0);
                let targets = ppdesk_rtc::portpredict::parse_targets(data.get("targets").unwrap_or(&Value::Null));
                let sock = self.ice_port.and_then(ppdesk_rtc::ifbind::udp_socket_by_port);
                let (Some(sock), false) = (sock, targets.is_empty()) else {
                    log::info!("[host] 端口预测打洞：第 {round} 轮跳过（ICE 端口 {:?}，目标 {} 个）", self.ice_port, targets.len());
                    return;
                };
                let (below, above) = (ppdesk_rtc::portpredict::BELOW, ppdesk_rtc::portpredict::ABOVE);
                let n = targets.len() * (below as usize + above as usize + 1);
                log::info!("[host] 端口预测打洞：第 {round} 轮，向 {} 个出口约 {n} 个端口发包 {}", targets.len(), self.cfg.conn_id);
                self.teardown.tasks.push(tokio::spawn(async move {
                    ppdesk_rtc::portpredict::spray(sock, targets, below, above).await;
                }));
            }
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
            PcEvent::Candidate(c) => {
                let line = c.get("candidate").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(hp) = ipv4_host_candidate(line) {
                    let mut hosts = self.host_v4.lock().unwrap_or_else(|e| e.into_inner());
                    if !hosts.contains(&hp) {
                        hosts.push(hp);
                    }
                }
                if self.net.cand_meta.is_none() {
                    self.net.cand_meta =
                        Some((c.get("sdpMid").cloned().unwrap_or(Value::Null), c.get("sdpMLineIndex").cloned().unwrap_or(Value::Null)));
                }
                if self.ice_port.is_none() {
                    self.ice_port = ipv4_candidate_port(line);
                    if self.ice_port.is_some() {
                        self.spawn_upnp(&c);
                    }
                }
                self.env.send_signal(&self.cfg.conn_id, json!({"kind": "ice", "candidate": c}))
            }
            PcEvent::State(s) => {
                log::info!("[host] connectionState {s} {}", self.cfg.conn_id);
                match s {
                    RTCPeerConnectionState::Connected => {
                        self.connected = true;
                        self.send.connected.store(true, Ordering::SeqCst);
                        self.connect_deadline = None;
                        let net = &mut self.net;
                        if let Some(t) = net.lost_since.take() {
                            log::info!(
                                "[host] 网络已恢复，中断 {:.1}s，ICE 重启 {} 次 {}",
                                t.elapsed().as_secs_f64(),
                                net.restarts,
                                self.cfg.conn_id
                            );
                        }
                        net.next_restart = None;
                        net.restarts = 0;
                        net.probing = false;
                        net.peer_rebind_until = None;
                        net.next_path_check = Some(Instant::now() + PATH_CHECK_DELAY);
                        if !self.pli_task {
                            self.relay_warmup().await;
                        }
                        self.video.request_idr();
                        if !self.pli_task {
                            self.pli_task = true;
                            self.spawn_keyframe_listener();
                        }
                    }
                    RTCPeerConnectionState::Disconnected if self.connected => self.on_net_lost(false),
                    RTCPeerConnectionState::Failed if self.connected => self.on_net_lost(true),
                    RTCPeerConnectionState::Failed => self.close("ice-failed"),
                    RTCPeerConnectionState::Closed => self.close("peer-closed"),
                    _ => {}
                }
            }
        }
    }

    /// 连上后网络中断（disconnected / failed）：开始计时；控制端支持就安排 ICE 重启
    fn on_net_lost(&mut self, failed: bool) {
        let now = Instant::now();
        let net = &mut self.net;
        // 试切回直连时 ICE 重启本身就会让状态掉下去，失败了 ICE 会重新选中转，不算中断；
        // 但超过重连窗口还没恢复就按中断处理
        if net.probing {
            if net.lost_since.is_none() {
                net.lost_since = Some(now);
                net.next_restart = Some(now + RESTART_RETRY[0]);
            }
            return;
        }
        if net.lost_since.is_none() {
            net.lost_since = Some(now);
            log::info!(
                "[host] 网络中断（{}），{}s 内尝试重连 {}",
                if failed { "failed" } else { "disconnected" },
                RECONNECT_WINDOW.as_secs(),
                self.cfg.conn_id
            );
        }
        if !net.peer_restart {
            // 旧版控制端不会处理重启 offer：failed 后 ICE 不会再自己恢复
            if failed {
                self.close("network-lost");
            }
            return;
        }
        let at = if failed { now } else { now + RESTART_AFTER_DISCONNECT };
        if net.next_restart.is_none_or(|t| at < t) {
            net.next_restart = Some(at);
        }
    }

    /// ICE 重启：换新的 ufrag/pwd 发 offer，两端重新连通性检查（DTLS / SCTP / 数据通道都保留）。
    /// 直连不通时 ICE 会选中转候选；网络恢复后同样的方法能切回直连
    /// `rebind`：重新绑定 UDP 套接字（本机网络变了，旧套接字还绑在旧地址上）；探测直连时为 false，不动正在用的通路
    async fn restart_ice(&mut self, why: &str, rebind: bool) {
        let now = Instant::now();
        let n = self.net.restarts;
        self.net.restarts += 1;
        self.net.next_restart = self.net.lost_since.map(|_| now + RESTART_RETRY[n.min(RESTART_RETRY.len() - 1)]);
        let r = async {
            self.pc.set_rebind_on_ice_restart(rebind).await;
            self.pc.restart_ice().await?;
            let offer = self.pc.create_offer(None).await?;
            self.pc.set_local_description(offer).await?;
            Ok::<_, webrtc::error::Error>(self.pc.local_description().await.map(|d| d.sdp).unwrap_or_default())
        }
        .await;
        let sdp = match r {
            Ok(s) if !s.is_empty() => s,
            Ok(_) => return log::warn!("[host] ICE 重启（{why}）没拿到 offer {}", self.cfg.conn_id),
            Err(e) => return log::warn!("[host] ICE 重启（{why}）失败 {e} {}", self.cfg.conn_id),
        };
        log::info!("[host] ICE 重启（{why}）第 {} 次 {} {}", n + 1, rtc_conn::sdp_summary(&sdp), self.cfg.conn_id);
        self.net.answer_pending = Some(now);
        self.ice_queue.clear();
        let ufrag = sdp_ufrag(&sdp);
        let peer_rebind = rebind || self.net.peer_rebind_until.is_some_and(|t| now < t);
        self.env.send_signal(&self.cfg.conn_id, json!({"kind": "offer", "sdp": sdp, "rebind": peer_rebind}));
        // UPnP 候选不是 ICE 收集的，重启后对方清空了远端候选，要带新的 ufrag 重发
        let upnp = self.upnp.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let (Some(m), Some((mid, mline))) = (upnp, self.net.cand_meta.clone()) {
            let c = json!({"candidate": m.candidate(), "sdpMid": mid, "sdpMLineIndex": mline, "usernameFragment": ufrag});
            self.env.send_signal(&self.cfg.conn_id, json!({"kind": "ice", "candidate": c}));
        }
    }

    async fn selected_pair(&self) -> Option<rtc::peer_connection::transport::RTCIceCandidatePair> {
        let sctp = self.pc.sctp().await?;
        sctp.transport().ice_transport().get_selected_candidate_pair().await.ok().flatten()
    }

    /// 首次连上：走中转就先压低码率起步（见 [`RELAY_START_BITRATE`]），在请求首个关键帧之前调用
    async fn relay_warmup(&mut self) {
        use rtc::peer_connection::transport::RTCIceCandidateType as T;
        let Some(pair) = self.selected_pair().await else { return };
        if pair.local().typ != T::Relay && pair.remote().typ != T::Relay {
            return;
        }
        let start = RELAY_START_BITRATE.min(self.abr.ceiling);
        if start >= self.abr.bitrate {
            return;
        }
        self.abr.bitrate = start;
        self.apply_rate();
        self.warmup_until = Some(Instant::now() + RELAY_WARMUP);
        log::info!("[host] 首次连接走中转，码率先用 {} 起步 {}", abr::format_bitrate(start), self.cfg.conn_id);
    }

    /// 中转起步期结束：码率还停在起步值（自适应码率没降过）就恢复到上限
    async fn end_warmup(&mut self) {
        self.warmup_until = None;
        let start = RELAY_START_BITRATE.min(self.abr.ceiling);
        if self.abr.bitrate != start || start >= self.abr.ceiling {
            return;
        }
        self.abr.bitrate = self.abr.ceiling;
        self.apply_rate();
        log::info!("[host] 中转起步结束，码率恢复到 {} {}", abr::format_bitrate(self.abr.bitrate), self.cfg.conn_id);
        self.send_abr(None, self.net.last_rtt).await;
    }

    /// 查当前选中的候选对是否经过中转：走中转就安排稍后试切回直连
    async fn check_path(&mut self) {
        let pair = self.selected_pair().await;
        let Some(pair) = pair else {
            // 还没选出来：稍后再查
            self.net.next_path_check = Some(Instant::now() + PATH_CHECK_DELAY);
            return;
        };
        self.net.probing = false;
        use rtc::peer_connection::transport::RTCIceCandidateType as T;
        let (l, r) = (pair.local(), pair.remote());
        let relay = l.typ == T::Relay || r.typ == T::Relay;
        log::info!(
            "[host] 当前路径：{} 本机 {} {}:{} ↔ 对方 {} {}:{} {}",
            if relay { "中转" } else { "直连" },
            l.typ,
            l.address,
            l.port,
            r.typ,
            r.address,
            r.port,
            self.cfg.conn_id
        );
        let net = &mut self.net;
        if relay != net.on_relay {
            net.rtt_cmp = net.last_rtt.map(|ms| (net.on_relay, ms));
        }
        if relay && !net.on_relay {
            net.probe_backoff = DIRECT_PROBE_FIRST;
            net.probes = 0;
        }
        net.on_relay = relay;
        net.next_direct_probe = if relay && net.peer_restart && !net.peer_relay_only && net.probes < DIRECT_PROBE_LIMIT {
            Some(Instant::now() + net.probe_backoff)
        } else {
            None
        };
    }

    /// UPnP：让路由器把 ICE 端口映射到外网，成功后把外网地址作为 srflx 候选发给控制端（见 ppdesk_rtc::upnp），
    /// 会话期间按租期一半续租
    fn spawn_upnp(&mut self, sample: &Value) {
        let (env, conn_id, slot, hosts) = (self.env.clone(), self.cfg.conn_id.clone(), self.upnp.clone(), self.host_v4.clone());
        let (mid, mline, ufrag) =
            (sample.get("sdpMid").cloned(), sample.get("sdpMLineIndex").cloned(), sample.get("usernameFragment").cloned());
        self.teardown.tasks.push(tokio::spawn(async move {
            let port_of = |ip| hosts.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(a, _)| *a == ip).map(|(_, p)| *p);
            let m = match ppdesk_rtc::upnp::map_udp(port_of).await {
                Ok(m) => m,
                Err(e) => return log::info!("[host] UPnP 映射失败：{e}"),
            };
            log::info!("[host] UPnP 映射成功：外网 {} → 本机 {}，作为候选发给控制端 {conn_id}", m.external, m.local);
            let c = json!({"candidate": m.candidate(), "sdpMid": mid, "sdpMLineIndex": mline, "usernameFragment": ufrag});
            env.send_signal(&conn_id, json!({"kind": "ice", "candidate": c}));
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(m.clone());
            loop {
                tokio::time::sleep(Duration::from_secs(u64::from(ppdesk_rtc::upnp::LEASE_SECS / 2))).await;
                if let Err(e) = m.renew().await {
                    log::info!("[host] UPnP 续租失败：{e}");
                }
            }
        }));
    }

    /// 浏览器发来的 PLI / FIR（经 KeyframeRequestInterceptor 交给应用）→ 请求 IDR
    fn spawn_keyframe_listener(&mut self) {
        let track = self.track.clone();
        let tx = self.dc_tx.clone();
        self.teardown.tasks.push(tokio::spawn(async move {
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
            // 抓屏 / 编码线程出错：只结束本会话（程序和其他会话不受影响）
            log::error!("[host] 视频管线失败 {e}");
            self.toast_coded("被控端抓屏或编码出错，本次连接已结束，请重新连接", "capture-encode-failed", Value::Null).await;
            return self.close("host-crashed");
        }
        if let Some(e) = self.video.capture_ended() {
            // 与 host.js watchTrack 相同：采集停止（显示器拔掉、用户在菜单栏停止共享、撤销权限）就结束会话，不留一个定格画面
            log::warn!("[host] 采集已停止 {e}");
            self.toast_coded("被控端屏幕采集已停止", "capture-stopped", Value::Null).await;
            return self.close("capture-ended");
        }
        if self.connect_deadline.is_some_and(|d| now >= d) && !self.connected {
            return self.close("ice-timeout");
        }
        if let Some(t) = self.net.lost_since {
            if now >= t + RECONNECT_WINDOW {
                log::info!("[host] 网络中断 {}s 仍未恢复 {}", RECONNECT_WINDOW.as_secs(), self.cfg.conn_id);
                return self.close("network-lost");
            }
            // 上一次重启的 answer 还在路上就先等（信令也断了的话最多等 ANSWER_WAIT），免得 answer 和 offer 错位
            let waiting = self.net.answer_pending.is_some_and(|a| now < a + ANSWER_WAIT);
            if self.net.next_restart.is_some_and(|d| now >= d) && !waiting {
                self.restart_ice("网络中断", true).await;
            }
        } else if self.net.next_direct_probe.is_some_and(|d| now >= d) {
            let net = &mut self.net;
            net.next_direct_probe = None;
            net.probes += 1;
            net.probe_backoff = (net.probe_backoff * 2).min(DIRECT_PROBE_MAX);
            net.probing = true;
            net.restarts = 0;
            // 重启后连接状态不一定会掉（换候选对时 connectionState 可能一直是 connected），到时主动查路径
            net.next_path_check = Some(now + RESTART_RETRY[0]);
            self.restart_ice("当前走中转，尝试切回直连", false).await;
        }
        if self.net.next_path_check.is_some_and(|d| now >= d) {
            self.net.next_path_check = None;
            self.check_path().await;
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
        if self.warmup_until.is_some_and(|t| now >= t) {
            self.end_warmup().await;
        }
        if self.next_vstat.is_some_and(|t| now >= t) {
            self.next_vstat = Some(now + VSTAT_INTERVAL);
            self.vstat_tick(now).await;
        }
    }

    // ------------------------------------------------------------ 视频

    fn apply_rate(&self) {
        self.video.set_rate(self.abr.bitrate, self.quality.max_fps);
        self.send.bitrate.store(self.abr.bitrate, Ordering::Relaxed);
    }

    /// 画质档位：抓屏尺寸 / 帧率变了就重开抓屏（SCK GPU 缩放），码率交给编码器
    async fn apply_quality(&mut self, q: Quality) {
        self.quality = q;
        if self.abr.ceiling != q.max_bitrate {
            self.abr = AbrState::new(q.max_bitrate);
        }
        self.apply_rate();
        let params = capture_params(&q, self.clarity, self.mobile, &self.current);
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

    fn vstat_sample(&self, now: Instant) -> (Instant, u64, u64, u64) {
        let st = self.video.stats();
        (now, st.frames_captured, st.frames_encoded, self.send.sent_frames.load(Ordering::Relaxed))
    }

    /// 被控端视频统计：日志一行 + ctrl host-stats（控制端写进它的 [视频] 日志；Electron 版控制端忽略未知消息）
    async fn vstat_tick(&mut self, now: Instant) {
        let cur = self.vstat_sample(now);
        let Some(prev) = self.vstat_prev.replace(cur) else { return };
        let st = self.video.stats();
        let r = vstat_rates(prev, cur);
        // 发送延迟 = 抓屏 → 最后一个包写进轨道（编码 + 排队 + 限速），不含网络
        let lat = self.send.take_latency();
        log::info!(
            "[host] 视频 抓屏 {} {:.1}fps 编码 {:.1}fps（含静止补帧）发送 {:.1}fps 目标码率 {} 限速 {} 发送延迟 {} 编码器 {} {}",
            st.capture_path,
            r.0,
            r.1,
            r.2,
            abr::format_bitrate(self.abr.bitrate),
            abr::format_bitrate(self.send.pace_bps.load(Ordering::Relaxed)),
            lat.map(|(a, m)| format!("平均 {a}ms 最大 {m}ms")).unwrap_or("-".into()),
            st.encoder,
            self.cfg.conn_id
        );
        self.send_ctrl(&json!({
            "t": "host-stats",
            "cap": st.capture_path,
            "capFps": (r.0 * 10.0).round() / 10.0,
            "encFps": (r.1 * 10.0).round() / 10.0,
            "encoder": st.encoder,
            "latAvg": lat.map(|l| l.0),
            "latMax": lat.map(|l| l.1),
        }))
        .await;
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
        if self.pli_storm_tick().await {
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
        if let Some(ms) = rtt {
            self.net.last_rtt = Some(ms);
            // 线路切换后的第一次测量：打一条两条线路的延迟对比（只记日志，不据此切线路）
            if let Some((was_relay, before)) = self.net.rtt_cmp.take() {
                let name = |r: bool| if r { "中转" } else { "直连" };
                log::info!(
                    "[host] 线路延迟对比：{} {before} ms → {} {ms} ms {}",
                    name(was_relay),
                    name(self.net.on_relay),
                    self.cfg.conn_id
                );
            }
        }
        let (Some(sent), Some(lost)) = (sent, lost) else { return };
        let cur = (sent, lost);
        let loss = abr::compute_loss_rate(self.abr_prev, cur);
        self.abr_prev = Some(cur);
        // 发送限速的链路估计：没有丢包就放宽，有丢包退回保守值（video::next_pace）
        let queued = self.abr.queued(rtt);
        let pace = crate::video::next_pace(self.send.pace_bps.load(Ordering::Relaxed), self.abr.bitrate, loss, queued);
        if self.send.pace_bps.swap(pace, Ordering::Relaxed) != pace {
            log::debug!("[host] 发送限速 {}", abr::format_bitrate(pace));
        }
        let (next, changed, action) = self.abr.step_rtt(loss, rtt, now_ms());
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

    /// 控制端连续频繁要关键帧（解码不了）：降一档码率，返回是否降了（降了本次就不再按丢包率调整）
    async fn pli_storm_tick(&mut self) -> bool {
        let n = std::mem::take(&mut self.pli_count);
        if n < abr::PLI_STORM_PER_TICK {
            self.pli_hot = 0;
            return false;
        }
        self.pli_hot += 1;
        if self.pli_hot < abr::PLI_STORM_TICKS {
            return false;
        }
        self.pli_hot = 0;
        let (next, changed) = self.abr.pli_down();
        self.abr = next;
        if !changed {
            log::info!(
                "[host] 控制端频繁请求关键帧（{n} 次/{}ms），码率已到下限 {}",
                abr::INTERVAL_MS,
                abr::format_bitrate(self.abr.bitrate)
            );
            return false;
        }
        self.apply_rate();
        log::info!("[host] 控制端频繁请求关键帧（{n} 次/{}ms），降码率到 {}", abr::INTERVAL_MS, abr::format_bitrate(self.abr.bitrate));
        self.send_abr(None, None).await;
        true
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
            self.toast_coded("找不到该显示器", "display-not-found", Value::Null).await;
            return self.send_displays().await;
        };
        if target.id == self.current.id {
            return self.send_displays().await;
        }
        // 切屏前释放按下的键，避免在新屏幕上「粘键」
        self.input.release_all(&self.target());
        let params = capture_params(&self.quality, self.clarity, self.mobile, &target);
        match self.video.capture(&target, params) {
            Ok(size) => {
                self.current = target;
                self.capture_params = params;
                if let Some(c) = &self.cursor {
                    c.set_display(self.current.clone());
                }
                log::info!("[host] 已切换到显示器 {} {} {}x{}", self.current.id, self.current.name, size.0, size.1);
                self.spawn_res_list();
            }
            Err(e) => {
                log::warn!("[host] 切换显示器失败 {e}");
                self.toast_coded(&format!("切换显示器失败：{e}"), "display-switch-failed", json!({"detail": e})).await;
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
        self.send_ctrl(&toast_json(msg, None, Value::Null)).await;
    }

    /// 带 code / args 的提示：旧版控制端只显示 msg（中文原句），英文版按 code 显示
    async fn toast_coded(&self, msg: &str, code: &str, args: Value) {
        self.send_ctrl(&toast_json(msg, Some(code), args)).await;
    }

    async fn toast_notice(&self, n: clip::Notice) {
        self.toast_coded(&n.msg, n.code, n.args).await;
    }

    async fn on_dc_event(&mut self, ev: DcEvent) {
        match ev {
            DcEvent::KeyframeRequest => {
                self.pli_count = self.pli_count.saturating_add(1);
                self.video.request_idr_throttled();
            }
            DcEvent::Toast(m) => self.toast(&m).await,
            DcEvent::Cursor(c) => self.send_cursor(&c).await,
            DcEvent::Input(e) => {
                if let DataChannelEvent::OnMessage(m) = e {
                    if m.is_string {
                        // input 通道只处理鼠标移动（与 host.js 相同）
                        if let Ok(v) = serde_json::from_slice::<Value>(&m.data) {
                            if v.get("t").and_then(|t| t.as_str()) == Some("mm") {
                                self.on_input(v, true).await;
                            }
                        }
                    }
                }
            }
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
                            // 控制端收不过来时暂停我们发的图片 / 文件（不影响下面的文件接收）
                            match v.get("t").and_then(|t| t.as_str()) {
                                Some("file-pause") => self.clip.paused.store(true, Ordering::SeqCst),
                                Some("file-resume") => self.clip.paused.store(false, Ordering::SeqCst),
                                _ => {}
                            }
                            let drop_dir = self.drop_dir(&v).await;
                            self.files.on_text_in(&v, drop_dir);
                        }
                    } else {
                        let n = m.data.len();
                        // 收包任务先加后发事件，这里减不会下溢
                        self.file_queued.fetch_sub(n, Ordering::SeqCst);
                        self.files.on_binary(&m.data);
                    }
                    self.flush_file_out().await;
                    self.drain_clip_files().await;
                }
                DataChannelEvent::OnClose => {
                    self.files.abort();
                    self.flush_file_out().await;
                    self.drain_clip_files().await;
                }
                _ => {}
            },
            DcEvent::FileWritten(r) => {
                self.files.on_written(r);
                self.flush_file_out().await;
                self.drain_clip_files().await;
            }
            DcEvent::ClipRead { text, baseline, seq, gen, media } => self.on_clip_read(text, baseline, seq, gen, media).await,
            DcEvent::ClipSent(err) => self.on_clip_sent(err).await,
            DcEvent::ClipWritten(r) => self.on_clip_written(r).await,
            DcEvent::ResList { display, v } => self.on_res_list(display, v).await,
            DcEvent::ResResult(v) => self.on_res_result(v).await,
            DcEvent::Nat(v) => {
                log::info!("[host] 本机网络：{} {}", ppdesk_rtc::natprobe::summary(&v), self.cfg.conn_id);
                if self.ctrl_open {
                    self.send_ctrl(&json!({"t": "nat", "nat": v})).await;
                }
                self.nat = Some(v);
            }
        }
    }

    // ------------------------------------------------------------ 分辨率（改对方系统分辨率，host.js sendResList / setResolution）

    /// 在后台读当前显示器支持的分辨率，读完经 DcEvent::ResList 回来
    fn spawn_res_list(&self) {
        let display = self.current.id.clone();
        let tx = self.dc_tx.clone();
        if self.current.fake {
            // 测试画面不对应真实显示器
            let _ = tx.send(DcEvent::ResList { display, v: json!({"supported": false, "reason": "unsupported"}) });
            return;
        }
        let dir = self.cfg.user_data.clone();
        tokio::task::spawn_blocking(move || {
            let v = crate::resolution::list(&dir, &display);
            let _ = tx.send(DcEvent::ResList { display, v });
        });
    }

    async fn on_res_list(&mut self, display: String, mut v: Value) {
        if display != self.current.id {
            return; // 期间切换了显示器，切换后会再发
        }
        v["t"] = json!("res-list");
        v["displayId"] = json!(display);
        v["busy"] = json!(self.res_busy);
        self.send_ctrl(&v).await;
    }

    fn set_resolution(&mut self, msg: &Value, reset: bool) -> Option<Value> {
        if self.res_busy {
            return Some(json!({"t": "res-result", "ok": false, "reason": "busy"}));
        }
        let dim =
            |k: &str| msg.get(k).and_then(|v| v.as_f64()).filter(|v| v.is_finite() && *v > 0.0 && *v <= 16384.0).map(|v| v.round() as u32);
        let (w, h) = (dim("w").unwrap_or(0), dim("h").unwrap_or(0));
        if !reset && (w == 0 || h == 0) {
            return None;
        }
        if self.current.fake {
            return Some(json!({"t": "res-result", "ok": false, "reset": reset, "w": w, "h": h, "reason": "unsupported"}));
        }
        self.res_busy = true;
        log::info!("[host] {}", if reset { "控制端要求恢复原分辨率".to_string() } else { format!("控制端要求修改分辨率为 {w}×{h}") });
        let (dir, owner, display, tx) = (self.cfg.user_data.clone(), self.cfg.conn_id.clone(), self.current.id.clone(), self.dc_tx.clone());
        let old = (self.current.width, self.current.height);
        tokio::task::spawn_blocking(move || {
            let mut r = if reset { crate::resolution::reset(&dir, &display) } else { crate::resolution::set(&dir, &owner, &display, w, h) };
            // 系统切换分辨率后，显示器列表要过一会儿才报新尺寸（2026-12-10 win188：改完立刻读还是旧的，没重开抓屏、鼠标映射也没更新）。
            // 等到尺寸变了（最多 3 秒）再交给会话处理
            if r["ok"] == true && r.get("same").is_none() {
                wait_display_changed(&display, old, Duration::from_secs(3));
            }
            r["reset"] = json!(reset);
            if r.get("w").is_none() {
                r["w"] = json!(w);
                r["h"] = json!(h);
            }
            let _ = tx.send(DcEvent::ResResult(r));
        });
        None
    }

    async fn on_res_result(&mut self, mut r: Value) {
        self.res_busy = false;
        log::info!("[host] 分辨率{} {r}", if r["reset"] == true { "恢复" } else { "修改" });
        // 分辨率变了：按新尺寸重开抓屏（不然画面被拉伸 / 鼠标位置对不上）
        self.refresh_current_display().await;
        r["t"] = json!("res-result");
        if let Some(m) = r.get("msg").and_then(|m| m.as_str()) {
            let m: String = m.chars().take(200).collect();
            r["msg"] = json!(m);
        }
        self.send_ctrl(&r).await;
        self.spawn_res_list();
    }

    /// 重新读显示器列表；当前显示器的尺寸 / 位置变了就按新尺寸重开抓屏
    async fn refresh_current_display(&mut self) {
        let fresh = list_displays(&self.cfg);
        if fresh.is_empty() {
            return;
        }
        self.displays = fresh;
        let Some(now) = self.displays.iter().find(|d| d.id == self.current.id).cloned() else { return };
        if now.width == self.current.width && now.height == self.current.height && now.bounds == self.current.bounds {
            return self.send_displays().await;
        }
        let params = capture_params(&self.quality, self.clarity, self.mobile, &now);
        match self.video.capture(&now, params) {
            Ok(size) => {
                log::info!(
                    "[host] 显示器 {} 尺寸 {}x{} → {}x{}，重开抓屏 {}x{}",
                    now.id,
                    self.current.width,
                    self.current.height,
                    now.width,
                    now.height,
                    size.0,
                    size.1
                );
                self.current = now;
                self.capture_params = params;
                if let Some(c) = &self.cursor {
                    c.set_display(self.current.clone());
                }
            }
            Err(e) => {
                log::warn!("[host] 分辨率变化后重开抓屏失败 {e}");
                return self.close("capture-failed");
            }
        }
        self.send_displays().await;
    }

    /// 控制端选的传输清晰度：只改抓屏（编码）尺寸
    async fn set_clarity(&mut self, c: Clarity) {
        if c == self.clarity {
            return;
        }
        self.clarity = c;
        log::info!("[host] 控制端选择清晰度 {c:?}");
        let q = self.quality;
        self.apply_quality(q).await;
    }

    async fn on_ctrl_open(&mut self) {
        log::info!("[host] ctrl 通道已打开 {}", self.cfg.conn_id);
        self.ctrl_open = true;
        // 先告诉控制端画面里有没有光标（真实抓屏不带光标，控制端据此显示本机指针 + 被控端光标形状）
        let in_frame = self.current.fake && self.cfg.fake_cursor_in_frame;
        self.send_ctrl(&json!({"t": "cur-caps", "inFrame": in_frame})).await;
        // 剪贴板图片 / 文件能力：旧版控制端不认识，忽略；它报了 clip-caps 我们才会发图片 / 文件
        self.send_ctrl(&json!({"t": "clip-caps", "img": true, "files": true})).await;
        if let Some(v) = self.nat.clone() {
            self.send_ctrl(&json!({"t": "nat", "nat": v})).await;
        }
        self.send_displays().await;
        // 先告诉控制端「支持分辨率功能、正在读取」（旧版被控端不发 res-list，控制端 4 秒没收到就显示「对方版本过旧」），再读列表
        self.send_ctrl(&json!({"t": "res-list", "loading": true})).await;
        self.spawn_res_list();
        if self.cursor.is_none() {
            let tx = self.dc_tx.clone();
            self.cursor = Some(CursorPoller::start(self.current.clone(), move |c| {
                let _ = tx.send(DcEvent::Cursor(c));
            }));
        }
        if !self.ready {
            self.ready = true;
            self.env.session_ready(&self.cfg.conn_id);
        }
        let now = Instant::now();
        self.next_ping = Some(now + PING_INTERVAL);
        self.next_abr = Some(now + Duration::from_millis(abr::INTERVAL_MS));
        if self.next_vstat.is_none() {
            self.next_vstat = Some(now + VSTAT_INTERVAL);
            self.vstat_prev = Some(self.vstat_sample(now));
        }
        // 剪贴板：先记下当前内容作为初值（不同步给对方），之后每秒检查变化
        if self.clip.next_poll.is_none() {
            self.read_clipboard(true);
            self.clip.next_poll = Some(now + CLIP_POLL);
        }
    }

    /// 在后台读剪贴板：文字每秒读一次（同原来）；文字为空时再看序号，序号变了就读图片 / 文件，准备好要发的一批
    fn read_clipboard(&self, baseline: bool) {
        let env = self.env.clone();
        let tx = self.dc_tx.clone();
        let gen = self.clip.gen;
        let last_seq = self.clip.seq;
        let last_digest = self.clip.digest;
        let want_media = !baseline && self.clip.peer_caps && !self.clip.peer_off;
        tokio::task::spawn_blocking(move || {
            let text = env.read_clipboard();
            let (seq, kind) = env.clip_probe();
            let media = (want_media && text.is_empty() && kind != ClipKind::None && Some(seq) != last_seq)
                .then(|| match env.read_clip_media(kind) {
                    Err(e) => Some((None, Err(clip::read_failed(kind, e)))),
                    Ok(m) => {
                        let d = clip::media_digest(&m);
                        (Some(d) != last_digest).then(|| (Some(d), clip::plan_media(m)))
                    }
                })
                .flatten();
            let _ = tx.send(DcEvent::ClipRead { text, baseline, seq, gen, media });
        });
    }

    async fn on_clip_read(&mut self, text: String, baseline: bool, seq: u64, gen: u64, media: Option<ClipMediaRead>) {
        if baseline {
            if self.clip.last.is_none() {
                self.clip.last = Some(text);
            }
            if self.clip.seq.is_none() {
                self.clip.seq = Some(seq);
            }
            return;
        }
        if gen != self.clip.gen {
            // 读的时候正在写剪贴板：这次的结果作废（写完会再读）；busy 由写入的回报清
            return;
        }
        self.clip.busy = false;
        self.clip.seq = Some(seq);
        if !text.is_empty() {
            // 剪贴板换成了文字：之后再复制同一张图也要发
            self.clip.digest = None;
            self.send_clip_text(text).await;
            return;
        }
        let Some((digest, r)) = media else { return };
        if digest.is_some() {
            self.clip.digest = digest;
        }
        match r {
            Err(n) => self.toast_notice(n).await,
            Ok((batch, skipped)) => {
                if skipped > 0 {
                    self.toast_coded(
                        &format!("剪贴板里的 {skipped} 个文件夹暂不支持同步，已跳过"),
                        "clip-folders-skipped",
                        json!({"count": skipped}),
                    )
                    .await;
                }
                self.start_media_send(batch).await;
            }
        }
    }

    /// 文字同步（同原来）：与上次不同才发；过大只提示一次
    async fn send_clip_text(&mut self, text: String) {
        let Some(last) = self.clip.last.as_ref() else { return };
        if *last == text {
            return;
        }
        if !clip_fits(&text) {
            if self.clip.too_big.as_ref() != Some(&text) {
                let size = crate::files::format_bytes(CLIP_MAX as u64);
                self.toast_coded(&format!("对方剪贴板内容过大（超过 {size}），未同步"), "clip-text-too-big", json!({"size": size})).await;
            }
            self.clip.too_big = Some(text);
            return;
        }
        // 发送成功后才记为已同步，失败的下次轮询还会再试
        if self.send_ctrl(&json!({"t": "clip", "text": text})).await {
            self.clip.last = Some(text);
        }
    }

    /// 控制端发来的剪贴板文字
    fn write_clip(&mut self, text: &str) {
        if text.len() > CLIP_MAX {
            return;
        }
        self.clip.last = Some(text.to_string());
        self.clip.digest = None;
        let env = self.env.clone();
        let t = text.to_string();
        tokio::task::spawn_blocking(move || env.write_clipboard(&t));
    }

    /// 发一批图片 / 文件（控制端不支持或关了同步时不发）。正在发就排队，只留最新一批
    async fn start_media_send(&mut self, batch: OutBatch) {
        if !self.ctrl_open || self.clip.peer_off || !self.clip.peer_caps {
            return;
        }
        if self.clip.out_busy {
            self.clip.out_next = Some(batch);
            return;
        }
        self.clip.out_busy = true;
        let dc = self.file.clone();
        let paused = self.clip.paused.clone();
        let tx = self.dc_tx.clone();
        let kind = batch.kind;
        log::info!("[host] 发送剪贴板{}（{} 个）", if kind == ClipKind::Image { "图片" } else { "文件" }, batch.items.len());
        let h = tokio::spawn(async move {
            let r = clip::send_batch(dc, batch, paused).await;
            let _ = tx.send(DcEvent::ClipSent(r.err()));
        });
        self.teardown.tasks.push(h);
    }

    async fn on_clip_sent(&mut self, err: Option<String>) {
        self.clip.out_busy = false;
        if let Some(e) = err {
            // 没发出去：再复制同样的内容时要能重发
            self.clip.digest = None;
            log::warn!("[host] 剪贴板图片 / 文件发送失败 {e}");
            self.toast_coded(&format!("剪贴板内容发送失败：{e}"), "clip-send-failed", json!({"detail": e})).await;
        }
        if let Some(b) = self.clip.out_next.take() {
            self.start_media_send(b).await;
        }
    }

    /// 收到的图片 / 文件放进剪贴板：写之前先 gen+1、busy，写完由 ClipWritten 清掉（写的过程中不读剪贴板，避免把自己写的又发回去）。
    /// 写完后 ClipWritten 带回新的序号，记为已处理
    async fn on_clip_written(&mut self, r: Result<(u64, u64), String>) {
        self.clip.busy = false;
        match r {
            Ok((seq, digest)) => {
                self.clip.seq = Some(seq);
                // 记下写入的内容：被其他程序（如同时开着的其他远程软件）原样写回来时不再发回控制端
                self.clip.digest = Some(digest);
            }
            Err(e) => {
                log::warn!("[host] 写入剪贴板失败 {e}");
                self.toast_coded(&format!("写入剪贴板失败：{e}"), "clip-write-failed", json!({"detail": e})).await;
            }
        }
    }

    /// 取出 file 接收结果里剪贴板的部分（每个文件一条），处理
    async fn drain_clip_files(&mut self) {
        for (meta, r) in std::mem::take(&mut self.files.clip_done) {
            self.on_clip_file_done(meta, r).await;
        }
    }

    /// 剪贴板的一个文件收完（或失败）：按批攒齐，齐了就放进剪贴板
    async fn on_clip_file_done(&mut self, meta: Meta, r: Result<std::path::PathBuf, String>) {
        if self.clip.inbox.as_ref().is_none_or(|ib| !ib.is_for(&meta.bid)) {
            self.clip.inbox = Some(Inbox::new(&meta));
        }
        let Some(ib) = self.clip.inbox.as_mut() else { return };
        let kind = ib.kind;
        match ib.put(meta.index, r) {
            None => {}
            Some(Err(e)) => {
                log::warn!("[host] 剪贴板内容接收失败 {e}");
                self.toast_coded(&format!("对方的剪贴板内容接收失败：{e}"), "clip-recv-failed", json!({"detail": e})).await;
            }
            Some(Ok(paths)) => {
                let env = self.env.clone();
                let tx = self.dc_tx.clone();
                self.clip.gen += 1;
                self.clip.busy = true;
                log::info!("[host] 剪贴板{}接收完成（{} 个）", if kind == ClipKind::Image { "图片" } else { "文件" }, paths.len());
                tokio::task::spawn_blocking(move || {
                    let r = clip::inbox_media(kind, &paths).and_then(|m| {
                        let d = clip::media_digest(&m);
                        env.write_clip_media(m).map(|seq| (seq, d))
                    });
                    let _ = tx.send(DcEvent::ClipWritten(r));
                });
            }
        }
    }

    /// host.js sendCursor：位置或形状变了才发，发送成功才记为已发
    async fn send_cursor(&mut self, c: &CursorSample) {
        let Some(msg) = self.cursor_tx.next(c) else { return };
        if self.send_ctrl(&msg).await {
            self.cursor_tx.commit(&msg);
        }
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
            // 控制端请求 SSH 配对：同一会话同时只处理一个，交给应用弹窗问本机用户
            "ssh-pair" => {
                let name = msg.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().chars().take(64).collect::<String>();
                let key = msg.get("key").and_then(|v| v.as_str()).unwrap_or("");
                if self.ssh_pair_pending {
                    return;
                }
                if key.is_empty() || key.len() > 1024 {
                    self.send_ctrl(&json!({"t": "ssh-pair-result", "ok": false, "reason": "invalid"})).await;
                    return;
                }
                match self.env.ssh_pair_request(&self.cfg.conn_id, &self.cfg.peer_id, &name, key) {
                    Ok(()) => self.ssh_pair_pending = true,
                    Err(e) => {
                        self.send_ctrl(&json!({"t": "ssh-pair-result", "ok": false, "reason": e})).await;
                    }
                }
            }
            "clip" => {
                if let Some(t) = msg.get("text").and_then(|t| t.as_str()) {
                    self.write_clip(t);
                }
            }
            // 控制端能处理 ICE 重启（断网重连、中转切回直连）
            "net-caps" => {
                let restart = msg.get("iceRestart").and_then(|v| v.as_bool()).unwrap_or(false);
                if restart && !self.net.peer_restart {
                    log::info!("[host] 控制端支持 ICE 重启 {}", self.cfg.conn_id);
                }
                self.net.peer_restart = restart;
                self.net.peer_relay_only = msg.get("relayOnly").and_then(|v| v.as_bool()).unwrap_or(false);
            }
            "clip-caps" => {
                if !self.clip.peer_caps {
                    log::info!("[host] 控制端支持剪贴板图片 / 文件 {}", self.cfg.conn_id);
                }
                self.clip.peer_caps = true;
            }
            "clip-sync" => self.clip.peer_off = msg.get("on").and_then(|v| v.as_bool()) == Some(false),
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
            "client" => {
                // 手机控制端（新版控制端在 quality 之前发）：分辨率 / 码率封顶
                if msg.get("mobile").and_then(|m| m.as_bool()) == Some(true) && !self.mobile {
                    self.mobile = true;
                    let q = abr::for_client(self.quality, true);
                    log::info!("[host] 控制端是手机：上限 {}px {} {}fps", q.max_width, abr::format_bitrate(q.max_bitrate), q.max_fps);
                    if q != self.quality {
                        self.abr = AbrState::new(q.max_bitrate);
                        self.apply_quality(q).await;
                    }
                }
            }
            "vdiag" => {
                // 控制端的视频统计行（手机上的日志不好取，记在被控端这边）
                if let Some(line) = msg.get("line").and_then(|l| l.as_str()) {
                    let line: String = line.chars().filter(|c| !c.is_control()).take(400).collect();
                    log::info!("[host] 控制端视频 {line}");
                }
            }
            "res-get" => self.spawn_res_list(),
            "res-set" | "res-reset" => {
                if let Some(r) = self.set_resolution(&msg, t == "res-reset") {
                    self.send_ctrl(&r).await;
                }
            }
            "clarity" => {
                if let Some(c) = msg.get("v").and_then(|v| v.as_str()).and_then(abr::clarity) {
                    self.set_clarity(c).await;
                }
            }
            "quality" => {
                let Some(q) = msg.get("level").and_then(|l| l.as_str()).and_then(abr::quality) else { return };
                let q = abr::for_client(q, self.mobile);
                // 用户重新选档：从新档位上限开始自适应
                let was_auto = self.abr.auto();
                self.abr = AbrState::new(q.max_bitrate);
                self.apply_quality(q).await;
                if was_auto {
                    self.send_abr(None, None).await;
                }
            }
            _ => self.on_input(msg, false).await,
        }
    }

    /// 键鼠事件（ctrl 通道全部类型、input 通道只有 mm）
    async fn on_input(&mut self, msg: Value, via_input: bool) {
        if msg.get("t").and_then(|t| t.as_str()) == Some("mm") {
            self.mm_count[if via_input { 0 } else { 1 }] += 1;
            if !accept_move_seq(&mut self.mm_seq, &msg) {
                self.mm_count[2] += 1;
                return; // 迟到的旧位置
            }
        }
        let Some(evt) = InputEvent::parse(&msg) else { return };
        if self.current.fake {
            // 测试画面：注入层不动真鼠标，由这里移动测试光标（光标线程据此上报位置和形状）
            if let InputEvent::Move { x, y } = &evt {
                ppdesk_media::cursor::fake_move(&self.current.id, *x, *y);
            }
        }
        let msg_from = ppdesk_input::from_platform_of(&msg);
        let from = ppdesk_input::effective_from_platform(&evt, &self.cfg.peer_platform, msg_from.as_deref()).to_string();
        if self.cfg.host_platform == "win" {
            if let InputEvent::Combo { keys } = &evt {
                if ppdesk_input::is_ctrl_alt_del(keys) && !ppdesk_lock::locked() {
                    // 与 host.js 相同：被控端是 Windows 时直接拒绝，不交给注入层；锁屏时注入层可以经锁屏代理发
                    self.toast_coded("Windows 系统限制，无法远程发送 Ctrl+Alt+Del", "ctrl-alt-del-blocked", Value::Null).await;
                    return;
                }
            }
        }
        self.input.handle(evt, &from, &self.target());
    }

    /// 拖进远程画面的文件（file-start 带 drop:{x,y}，当前显示器上 0..1 的落点）：查落点处的文件夹；
    /// 剪贴板同步的文件、没有落点、查不到时返回 None（存默认的「下载」）
    async fn drop_dir(&self, msg: &Value) -> Option<std::path::PathBuf> {
        if msg.get("t").and_then(|t| t.as_str()) != Some("file-start") || msg.get("clip").is_some() {
            return None;
        }
        let d = msg.get("drop")?;
        let (x, y) = (d.get("x")?.as_f64()?, d.get("y")?.as_f64()?);
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return None;
        }
        let (px, py) = ppdesk_input::map_point(&self.target().bounds, x, y);
        // Windows 上要走 COM 查资源管理器窗口，放到阻塞线程里
        tokio::task::spawn_blocking(move || crate::drop_dir::folder_at(px as i32, py as i32)).await.ok().flatten()
    }

    /// 输入注入的目标：当前显示器
    fn target(&self) -> Target {
        let b = self.current.bounds;
        Target { display_id: self.current.id.clone(), bounds: ppdesk_input::Bounds { x: b.x, y: b.y, width: b.width, height: b.height } }
    }
}

/// host.js handleInput 的 q 规则：移动经 input（不排序）和 ctrl（补发最后位置）两条通道到达，
/// 序号比已处理的小就是迟到的旧位置，丢掉；没有 q（旧版控制端）的照常处理
/// 被控端发给控制端的 toast：`msg` 是中文原句（旧版 / Electron 控制端只认它）；有 code 时同时带上 code，
/// 有 args（键名与英文模板占位符一致）时带上 args。code 是稳定的英文代码，不依赖本机语言
pub fn toast_json(msg: &str, code: Option<&str>, args: Value) -> Value {
    let mut m = json!({"t": "toast", "msg": msg});
    if let Some(c) = code {
        m["code"] = json!(c);
        if !args.is_null() {
            m["args"] = args;
        }
    }
    m
}

fn accept_move_seq(seq: &mut f64, msg: &Value) -> bool {
    let Some(q) = msg.get("q").and_then(|q| q.as_f64()).filter(|q| q.is_finite()) else { return true };
    if q < *seq {
        return false;
    }
    *seq = q;
    true
}

/// 被控端视频统计的间隔（与控制端 [视频] 日志一致）
pub const VSTAT_INTERVAL: Duration = Duration::from_secs(10);

/// 等显示器 id 的像素尺寸不再是 old（分辨率切换生效），超时就算了（阻塞调用）
fn wait_display_changed(id: &str, old: (u32, u32), timeout: Duration) {
    let t0 = Instant::now();
    loop {
        let now = ppdesk_media::list_displays(false).into_iter().find(|d| d.id == id).map(|d| (d.width, d.height));
        if now.is_some_and(|n| n != old) {
            log::info!("[host] 显示器 {id} 尺寸已更新 {old:?} → {now:?}（{} ms）", t0.elapsed().as_millis());
            return;
        }
        if t0.elapsed() >= timeout {
            log::warn!("[host] 显示器 {id} 改分辨率后 {} ms 仍报旧尺寸 {old:?}", t0.elapsed().as_millis());
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 两次采样 (时刻, 抓屏帧数, 编码帧数, 发送帧数) → (抓屏, 编码, 发送) 帧率
pub fn vstat_rates(prev: (Instant, u64, u64, u64), cur: (Instant, u64, u64, u64)) -> (f64, f64, f64) {
    let secs = cur.0.saturating_duration_since(prev.0).as_secs_f64();
    if secs <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let r = |a: u64, b: u64| b.saturating_sub(a) as f64 / secs;
    (r(prev.1, cur.1), r(prev.2, cur.2), r(prev.3, cur.3))
}

/// 档位 → 抓屏参数；测试画面固定 30fps（与 Electron 版 captureStream(30) 相同）
fn capture_params(q: &Quality, clarity: Clarity, mobile: bool, d: &DisplayInfo) -> CaptureParams {
    let max_width = abr::capture_max_width(q, clarity, mobile, d.width, d.height);
    CaptureParams { max_width, fps: if d.fake { 30 } else { q.max_fps } }
}

fn list_displays(cfg: &HostConfig) -> Vec<DisplayInfo> {
    if cfg.fake_screens > 0 {
        ppdesk_media::fake::fake_displays(cfg.fake_screens)
    } else {
        ppdesk_media::list_displays(false)
    }
}

fn rand_u32() -> u32 {
    let u = uuid::Uuid::new_v4();
    let b = u.as_bytes();
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// 本机候选里 ICE IPv4 套接字的端口：srflx 取 rport，IPv4 host 候选取端口本身
/// SDP 里的 a=ice-ufrag（ICE 重启后会换新的）
fn sdp_ufrag(sdp: &str) -> Option<String> {
    sdp.lines().find_map(|l| l.trim().strip_prefix("a=ice-ufrag:")).map(|u| u.trim().to_string())
}

fn ipv4_candidate_port(cand: &str) -> Option<u16> {
    let f: Vec<&str> = cand.split_whitespace().collect();
    let typ = f.iter().position(|x| *x == "typ").and_then(|i| f.get(i + 1)).copied()?;
    match typ {
        "srflx" => f.iter().position(|x| *x == "rport").and_then(|i| f.get(i + 1)).and_then(|p| p.parse().ok()),
        "host" if f.get(4).is_some_and(|ip| !ip.contains(':') && !ip.ends_with(".local")) => f.get(5).and_then(|p| p.parse().ok()),
        _ => None,
    }
}

/// IPv4 host 候选的（IP, 端口）
fn ipv4_host_candidate(cand: &str) -> Option<(std::net::Ipv4Addr, u16)> {
    let f: Vec<&str> = cand.split_whitespace().collect();
    if f.get(6) != Some(&"typ") || f.get(7) != Some(&"host") {
        return None;
    }
    Some((f.get(4)?.parse().ok()?, f.get(5)?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_候选解析() {
        assert_eq!(
            ipv4_host_candidate("candidate:1 1 udp 2130706431 192.168.1.5 51234 typ host"),
            Some(("192.168.1.5".parse().unwrap(), 51234))
        );
        assert_eq!(ipv4_host_candidate("candidate:1 1 udp 2130706431 fe80::1 51234 typ host"), None);
        assert_eq!(ipv4_host_candidate("candidate:2 1 udp 1694498815 1.2.3.4 5 typ srflx raddr 0.0.0.0 rport 0"), None);
    }

    #[test]
    fn 候选端口解析() {
        assert_eq!(ipv4_candidate_port("candidate:1 1 udp 2130706431 192.168.1.5 51234 typ host"), Some(51234));
        assert_eq!(
            ipv4_candidate_port("candidate:2 1 udp 1694498815 115.171.169.172 40001 typ srflx raddr 0.0.0.0 rport 51234"),
            Some(51234)
        );
        assert_eq!(ipv4_candidate_port("candidate:3 1 udp 2130706431 240e::1 51234 typ host"), None);
        assert_eq!(ipv4_candidate_port("candidate:4 1 udp 16777215 1.2.3.4 3478 typ relay raddr 0.0.0.0 rport 9"), None);
    }

    #[test]
    fn toast_带中文原句和code() {
        let m = toast_json("对方剪贴板内容过大（超过 200 KB），未同步", Some("clip-text-too-big"), json!({"size": "200 KB"}));
        assert_eq!(m["t"], "toast");
        assert_eq!(m["msg"], "对方剪贴板内容过大（超过 200 KB），未同步", "旧版控制端只看 msg，必须是中文原句");
        assert_eq!(m["code"], "clip-text-too-big");
        assert_eq!(m["args"]["size"], "200 KB");
        let plain = toast_json("找不到该显示器", None, Value::Null);
        assert_eq!(plain, json!({"t": "toast", "msg": "找不到该显示器"}), "没有 code 时与旧格式完全一致");
        let no_args = toast_json("Windows 系统限制，无法远程发送 Ctrl+Alt+Del", Some("ctrl-alt-del-blocked"), Value::Null);
        assert!(no_args.get("args").is_none(), "没有参数时不带 args");
    }

    #[test]
    fn move_seq_drops_late_moves() {
        let mut seq = 0.0;
        let mm = |q: Value| json!({"t": "mm", "x": 0.5, "y": 0.5, "q": q});
        assert!(accept_move_seq(&mut seq, &mm(json!(1))));
        assert!(accept_move_seq(&mut seq, &mm(json!(3)))); // input 通道上 2 丢了 / 晚到
        assert!(!accept_move_seq(&mut seq, &mm(json!(2))), "迟到的 2 被丢掉");
        assert!(accept_move_seq(&mut seq, &mm(json!(3))), "ctrl 补发同一个序号照常处理（与 host.js 的 < 比较相同）");
        assert!(accept_move_seq(&mut seq, &json!({"t": "mm", "x": 0.1, "y": 0.1})), "旧版控制端不带 q");
        assert!(accept_move_seq(&mut seq, &mm(json!("x"))), "q 不是数字时忽略");
        assert_eq!(seq, 3.0);
    }

    #[test]
    fn vstat_rates_per_second() {
        let t0 = Instant::now();
        let r = vstat_rates((t0, 100, 90, 80), (t0 + VSTAT_INTERVAL, 400, 390, 380));
        assert_eq!(r, (30.0, 30.0, 30.0));
        assert_eq!(vstat_rates((t0, 5, 5, 5), (t0, 9, 9, 9)), (0.0, 0.0, 0.0), "零间隔不除零");
        assert_eq!(vstat_rates((t0, 9, 9, 9), (t0 + VSTAT_INTERVAL, 5, 5, 5)).0, 0.0, "计数回退时按 0");
    }
}
