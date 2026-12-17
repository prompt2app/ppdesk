//! 被控端视频管线（SPEC-RS §3、§4）：抓屏 → [最新帧槽] → 编码线程 → mpsc → RTP 打包发送。
//!
//! - 帧传递「最新帧优先」：抓屏回调只覆盖槽里的帧，编码跟不上就丢旧帧，不排队累积延迟。
//! - **静止时不掉到 0fps**：画面没有新帧时按 [`IDLE_FPS`] 重复编码上一帧（P 帧几乎为空，代价很小）。
//!   画面里不带光标（光标经 ctrl 的 cur 消息同步、控制端本地显示），只动鼠标不产生新帧。
//! - 关键帧：会话开始、PLI/FIR、显示器切换、分辨率变化时出 IDR；重复请求 500ms 内合并。
//!   PLI/FIR 引起的 IDR 另按上一个 IDR 的大小限流（[`idr_throttle_gap`]）：VideoToolbox 低延迟码控下
//!   IDR 大小几乎不随目标码率变化（实测 720p 文字画面 300kbps 时仍有 107KB），弱网下每 500ms 一个 IDR 会让实际码率
//!   达到目标的 6 倍，自适应降码率形同虚设。
//! - RTP 时间戳取抓屏时刻（90kHz），自己打包（rtc 的 H.264 payloader，SPS/PPS 合成 STAP-A），
//!   不用 TrackLocalStaticSample（它的时间戳按样本时长累加，和抓屏时刻对不上）。
//! - 发送按包限速（[`Pacer`]），在单独的发送任务里做，不阻塞会话 actor（键鼠、ctrl 消息不会排在视频后面）。
//!   速率 = max(链路估计, 2.5×目标码率, 2Mbps)，允许 10ms 的突发。链路估计（[`next_pace`]，会话每 2 秒按 RTCP RR 的丢包更新）
//!   从 2.5×目标码率起步，没有丢包就每次 ×1.5 直到 [`PACE_MAX_BPS`]，一有丢包（≥ 1%）或 RTT 明显上涨（排队）退回 2.5×目标码率：
//!   弱网下一个上百 KB 的 IDR 不会一次性灌进瓶颈链路造成成片丢包；带宽充足（局域网）时大帧不再被人为拉长（审查问题：
//!   5Mbps 档下 100KB 的帧要 64ms 才发完、后续帧排队）。
//! - 编码线程、抓屏回调出错（panic）只让本会话以 `host-crashed` 结束（[`VideoPipeline::error`]）。

use crate::FakePanic;
use bytes::Bytes;
use ppdesk_media::{CaptureParams, CaptureStream, DisplayInfo, EncodedFrame, Encoder, EncoderConfig, Frame};
use rtc::rtp::codec::h264::H264Payloader;
use rtc::rtp::packetizer::Payloader;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// 画面静止时的最低帧率
pub const IDLE_FPS: u32 = 5;
/// IDR 最短间隔
pub const IDR_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// PLI/FIR 引起的 IDR 限流间隔上限（再长控制端花屏 / 卡住的时间就太久了）
pub const IDR_THROTTLE_MAX: Duration = Duration::from_secs(3);

/// PLI/FIR 等「可以等一等」的关键帧请求：距上一个 IDR 至少要过「上一个 IDR 按目标码率发完所需的时间」，
/// 即关键帧最多占满目标码率，夹在 [`IDR_MIN_INTERVAL`]..[`IDR_THROTTLE_MAX`] 之间
pub fn idr_throttle_gap(last_key_bytes: u64, bitrate: u32) -> Duration {
    let secs = last_key_bytes as f64 * 8.0 / bitrate.max(1) as f64;
    Duration::from_secs_f64(secs.min(IDR_THROTTLE_MAX.as_secs_f64())).max(IDR_MIN_INTERVAL)
}
/// RTP 包负载上限（与 webrtc-rs 的 RTP_OUTBOUND_MTU 1200 一致，留出 RTP 头）
pub const RTP_MTU: usize = 1200 - 12;

struct Shared {
    slot: Mutex<Option<Frame>>,
    cv: Condvar,
    stop: AtomicBool,
    /// 必须尽快出的 IDR（会话开始、连上、切换抓屏、本地丢了编码帧）：只受 IDR_MIN_INTERVAL 限制
    force_idr: AtomicBool,
    /// 控制端的 PLI/FIR：另按上一个 IDR 的大小限流
    want_idr: AtomicBool,
    /// 上一个 IDR 的字节数（编码回调里写）
    last_key_bytes: AtomicU64,
    /// 目标码率（bps）与帧率；rate_dirty 置位后编码线程下一帧前应用
    bitrate: AtomicU32,
    fps: AtomicU32,
    rate_dirty: AtomicBool,
    frames_encoded: AtomicU64,
    frames_captured: AtomicU64,
    keyframes: AtomicU64,
    encoder_name: Mutex<String>,
    error: Mutex<Option<String>>,
    fake_panic: FakePanic,
}

/// 编码线程 + 抓屏句柄
pub struct VideoPipeline {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    capture: Option<Box<dyn CaptureStream>>,
}

pub struct VideoStats {
    pub frames_encoded: u64,
    pub frames_captured: u64,
    pub keyframes: u64,
    pub encoder: String,
    /// 当前抓屏路径（DXGI / GDI / SCK…），见 [`ppdesk_media::CaptureStream::path`]
    pub capture_path: String,
}

impl VideoPipeline {
    /// 启动编码线程；输出送进 `tx`（满了丢帧并请求 IDR）
    pub fn new(bitrate: u32, fps: u32, tx: mpsc::Sender<EncodedFrame>) -> VideoPipeline {
        Self::with_fake_panic(bitrate, fps, tx, FakePanic::None)
    }

    /// 同 [`VideoPipeline::new`]；`fake_panic` 为 Capture / Encode 时在第 30 帧故意 panic（测试出错处理）
    pub fn with_fake_panic(bitrate: u32, fps: u32, tx: mpsc::Sender<EncodedFrame>, fake_panic: FakePanic) -> VideoPipeline {
        let shared = Arc::new(Shared {
            slot: Mutex::new(None),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            force_idr: AtomicBool::new(true),
            want_idr: AtomicBool::new(false),
            last_key_bytes: AtomicU64::new(0),
            bitrate: AtomicU32::new(bitrate),
            fps: AtomicU32::new(fps),
            rate_dirty: AtomicBool::new(false),
            frames_encoded: AtomicU64::new(0),
            frames_captured: AtomicU64::new(0),
            keyframes: AtomicU64::new(0),
            encoder_name: Mutex::new(String::new()),
            error: Mutex::new(None),
            fake_panic,
        });
        let sh = shared.clone();
        let thread = std::thread::Builder::new()
            .name("ppdesk-encoder".into())
            .spawn(move || {
                let sh2 = sh.clone();
                if let Err(e) = ppdesk_media::catch_panic("编码线程", move || encode_loop(sh2, tx)) {
                    *sh.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                }
            })
            .ok();
        VideoPipeline { shared, thread, capture: None }
    }

    /// （重新）开始抓某个显示器；旧的抓屏先停止
    pub fn capture(&mut self, display: &DisplayInfo, params: CaptureParams) -> Result<(u32, u32), String> {
        self.capture = None;
        let sh = self.shared.clone();
        let sink: ppdesk_media::FrameSink = Arc::new(move |f: Frame| {
            let n = sh.frames_captured.fetch_add(1, Ordering::Relaxed);
            if sh.fake_panic == FakePanic::Capture && n == 30 {
                panic!("PPDESK_FAKE_PANIC=capture：模拟抓屏回调出错");
            }
            *sh.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
            sh.cv.notify_one();
        });
        let c = ppdesk_media::start_capture(display, params, sink)?;
        let size = c.size();
        self.capture = Some(c);
        self.request_idr();
        Ok(size)
    }

    /// 必须尽快出的 IDR（连上、切换抓屏）
    pub fn request_idr(&self) {
        self.shared.force_idr.store(true, Ordering::SeqCst);
        self.shared.cv.notify_one();
    }

    /// 控制端的 PLI/FIR：按上一个 IDR 的大小限流（见 [`idr_throttle_gap`]）
    pub fn request_idr_throttled(&self) {
        self.shared.want_idr.store(true, Ordering::SeqCst);
        self.shared.cv.notify_one();
    }

    pub fn set_rate(&self, bitrate: u32, fps: u32) {
        self.shared.bitrate.store(bitrate, Ordering::SeqCst);
        self.shared.fps.store(fps, Ordering::SeqCst);
        self.shared.rate_dirty.store(true, Ordering::SeqCst);
    }

    /// 测试用：不经抓屏直接塞一帧（用到它的测试只在有编码器的 mac 上跑）
    #[cfg(all(test, target_os = "macos"))]
    fn push_frame(&self, f: Frame) {
        self.shared.frames_captured.fetch_add(1, Ordering::Relaxed);
        *self.shared.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
        self.shared.cv.notify_one();
    }

    pub fn stats(&self) -> VideoStats {
        let s = &self.shared;
        VideoStats {
            frames_encoded: s.frames_encoded.load(Ordering::Relaxed),
            frames_captured: s.frames_captured.load(Ordering::Relaxed),
            keyframes: s.keyframes.load(Ordering::Relaxed),
            encoder: s.encoder_name.lock().map(|n| n.clone()).unwrap_or_default(),
            capture_path: self.capture.as_ref().map(|c| c.path()).unwrap_or_default(),
        }
    }

    /// 抓屏被系统意外停止（对应 host.js 采集轨道 onended）
    pub fn capture_ended(&self) -> Option<String> {
        self.capture.as_ref().and_then(|c| c.ended())
    }

    /// 编码器无法创建、编码线程或抓屏线程 / 回调出错等致命错误
    pub fn error(&self) -> Option<String> {
        let e = self.shared.error.lock().unwrap_or_else(|p| p.into_inner()).clone();
        e.or_else(|| self.capture.as_ref().and_then(|c| c.failed()))
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.capture = None;
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 现在能不能出 IDR：没有待出的请求返回 false
fn idr_due(sh: &Shared, last_idr: Option<Instant>) -> bool {
    let force = sh.force_idr.load(Ordering::SeqCst);
    let want = sh.want_idr.load(Ordering::SeqCst);
    let Some(t) = last_idr else { return force || want };
    let el = t.elapsed();
    if el < IDR_MIN_INTERVAL {
        return false;
    }
    force || (want && el >= idr_throttle_gap(sh.last_key_bytes.load(Ordering::Relaxed), sh.bitrate.load(Ordering::Relaxed)))
}

fn encode_loop(sh: Arc<Shared>, tx: mpsc::Sender<EncodedFrame>) {
    let idle = Duration::from_millis(1000 / IDLE_FPS as u64);
    let mut enc: Option<Box<dyn Encoder>> = None;
    let mut last: Option<Frame> = None;
    let mut last_encode: Option<Instant> = None;
    let mut last_idr: Option<Instant> = None;
    let sh_out = sh.clone();
    let sink: ppdesk_media::EncodedSink = Arc::new(move |f: EncodedFrame| {
        if f.key {
            sh_out.keyframes.fetch_add(1, Ordering::Relaxed);
            sh_out.last_key_bytes.store(f.data.len() as u64, Ordering::Relaxed);
        }
        if tx.try_send(f).is_err() {
            // 发送跟不上：丢掉这帧，之后的 P 帧会参考缺失的帧，所以请求一个 IDR。
            // 不限流：RTP 序号是打包时才分配的，控制端看不出少了一帧、不会发 PLI，只能靠这里尽快补 IDR
            sh_out.force_idr.store(true, Ordering::SeqCst);
        }
    });
    loop {
        // 等新帧；没有新帧时最多等到「该重复上一帧」的时刻
        let fresh = {
            let mut g = sh.slot.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if sh.stop.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(f) = g.take() {
                    break Some(f);
                }
                let wait = match (last.as_ref(), last_encode) {
                    (Some(_), Some(t)) => idle.saturating_sub(t.elapsed()),
                    _ => idle,
                };
                if wait.is_zero() && last.is_some() {
                    break None;
                }
                if last.is_some() && idr_due(&sh, last_idr) {
                    break None;
                }
                g = sh.cv.wait_timeout(g, wait.max(Duration::from_millis(1))).map(|r| r.0).unwrap_or_else(|p| p.into_inner().0);
            }
        };
        let frame = match fresh {
            Some(f) => {
                last = Some(f.clone());
                f
            }
            None => match &last {
                // 重复上一帧：时间戳用现在，保证 RTP 时间戳递增
                Some(f) => Frame { ts: Instant::now(), ..f.clone() },
                None => continue,
            },
        };
        let need_new = enc.is_none();
        if need_new {
            let cfg = EncoderConfig {
                width: frame.width,
                height: frame.height,
                bitrate: sh.bitrate.load(Ordering::SeqCst),
                fps: sh.fps.load(Ordering::SeqCst),
            };
            match ppdesk_media::create_encoder(cfg, sink.clone()) {
                Ok(e) => {
                    log::info!("[video] 编码器 {} {}x{} {}bps {}fps", e.name(), cfg.width, cfg.height, cfg.bitrate, cfg.fps);
                    *sh.encoder_name.lock().unwrap_or_else(|p| p.into_inner()) = e.name();
                    enc = Some(e);
                }
                Err(e) => {
                    log::error!("[video] 创建编码器失败 {e}");
                    *sh.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                    return;
                }
            }
        }
        let Some(e) = enc.as_mut() else { continue };
        if sh.rate_dirty.swap(false, Ordering::SeqCst) {
            e.set_rate(sh.bitrate.load(Ordering::SeqCst), sh.fps.load(Ordering::SeqCst));
        }
        let size_changed = e.config().width != frame.width || e.config().height != frame.height;
        let force = need_new || size_changed || idr_due(&sh, last_idr);
        if force {
            sh.force_idr.store(false, Ordering::SeqCst);
            sh.want_idr.store(false, Ordering::SeqCst);
            last_idr = Some(Instant::now());
        }
        if let Err(err) = e.encode(&frame, force) {
            log::warn!("[video] 编码失败 {err}");
            continue;
        }
        if sh.frames_encoded.fetch_add(1, Ordering::Relaxed) == 30 && sh.fake_panic == FakePanic::Encode {
            panic!("PPDESK_FAKE_PANIC=encode：模拟编码线程出错");
        }
        last_encode = Some(Instant::now());
    }
}

/// 发送限速（令牌桶）：速率 = max(2.5×目标码率, [`PACE_MIN_BPS`])，桶容量 = 速率 × [`PACE_BURST`]
pub struct Pacer {
    tokens: f64,
    last: Instant,
}

pub const PACE_MIN_BPS: u32 = 2_000_000;
pub const PACE_FACTOR: f64 = 2.5;
pub const PACE_BURST: Duration = Duration::from_millis(10);
/// 链路估计的上限（没有丢包时限速放宽到这里）
pub const PACE_MAX_BPS: u32 = 50_000_000;
/// 没有丢包时链路估计每次（2 秒）放大的倍数
pub const PACE_GROW: f64 = 1.5;

/// 保守的限速（bps）：max(2.5×目标码率, 2Mbps)
pub fn base_pace(bitrate: u32) -> u32 {
    ((bitrate as f64 * PACE_FACTOR) as u32).max(PACE_MIN_BPS)
}

/// 下一次的链路估计（bps）：`loss` 是最近 2 秒 RTCP RR 的丢包率（None = 没有数据，保持）；
/// `queued` = RTT 明显高于基准（瓶颈在排队，没丢包也说明发得比链路快），同样退回保守值
pub fn next_pace(cur: u32, bitrate: u32, loss: Option<f64>, queued: bool) -> u32 {
    let base = base_pace(bitrate);
    let cur = cur.max(base);
    if queued {
        return base;
    }
    match loss {
        Some(l) if l >= crate::abr::LOSS_LOW => base,
        Some(_) => ((cur as f64 * PACE_GROW) as u32).clamp(base, PACE_MAX_BPS.max(base)),
        None => cur,
    }
}

impl Pacer {
    pub fn new(now: Instant) -> Pacer {
        Pacer { tokens: 0.0, last: now }
    }

    /// 发送速率（字节/秒）：`pace_bps` 是链路估计（0 = 还没有，按保守值）
    pub fn rate(bitrate: u32, pace_bps: u32) -> f64 {
        pace_bps.max(base_pace(bitrate)) as f64 / 8.0
    }

    /// 要发 `bytes` 字节：返回发之前该等多久（0 = 立刻发）。令牌可以透支，透支部分按速率还清后才能再发
    pub fn reserve(&mut self, bytes: usize, bitrate: u32, pace_bps: u32, now: Instant) -> Duration {
        let rate = Self::rate(bitrate, pace_bps);
        let burst = (rate * PACE_BURST.as_secs_f64()).max(2.0 * 1200.0);
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + dt * rate).min(burst);
        self.tokens -= bytes as f64;
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-self.tokens / rate)
        }
    }
}

/// 视频发送任务的共享状态（会话 actor 改，发送任务读）
#[derive(Default)]
pub struct SendState {
    /// ICE 已连上（连上之前的帧丢掉，连上时 actor 会请求 IDR）
    pub connected: AtomicBool,
    /// 目标码率（限速用）
    pub bitrate: AtomicU32,
    /// 链路估计（bps，限速用；0 = 还没有）
    pub pace_bps: AtomicU32,
    /// 测试丢包比例（千分比）
    pub fake_loss_permille: AtomicU32,
    pub sent_frames: AtomicU64,
    /// 发送延迟统计（抓屏 → 最后一个包写进轨道，含编码、排队、限速），由会话定期取走：(累计 µs, 帧数, 最大 µs)
    pub lat_sum_us: AtomicU64,
    pub lat_n: AtomicU64,
    pub lat_max_us: AtomicU64,
}

impl SendState {
    fn note_latency(&self, d: Duration) {
        let us = d.as_micros().min(u64::MAX as u128) as u64;
        self.lat_sum_us.fetch_add(us, Ordering::Relaxed);
        self.lat_n.fetch_add(1, Ordering::Relaxed);
        self.lat_max_us.fetch_max(us, Ordering::Relaxed);
    }

    /// 取走并清零发送延迟统计：(平均 ms, 最大 ms)，这段时间没发帧返回 None
    pub fn take_latency(&self) -> Option<(u64, u64)> {
        let n = self.lat_n.swap(0, Ordering::Relaxed);
        let sum = self.lat_sum_us.swap(0, Ordering::Relaxed);
        let max = self.lat_max_us.swap(0, Ordering::Relaxed);
        (n > 0).then(|| ((sum / n + 500) / 1000, (max + 500) / 1000))
    }
}

/// 视频发送任务：编码输出 → RTP 打包 → 限速 → 写进轨道（webrtc-rs 负责加密发送和 NACK 重传缓冲）
pub async fn send_loop(
    mut rx: mpsc::Receiver<EncodedFrame>,
    track: Arc<webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP>,
    mut packetizer: RtpPacketizer,
    st: Arc<SendState>,
    conn_id: String,
) {
    use webrtc::media_stream::track_local::TrackLocal;
    let mut pacer = Pacer::new(Instant::now());
    let mut rng = (uuid::Uuid::new_v4().as_u128() as u64) | 1;
    while let Some(f) = rx.recv().await {
        if !st.connected.load(Ordering::SeqCst) {
            continue;
        }
        let loss = st.fake_loss_permille.load(Ordering::Relaxed);
        for p in packetizer.packetize(&f) {
            if loss > 0 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                if (rng % 1000) < loss as u64 {
                    continue;
                }
            }
            let wait = pacer.reserve(
                p.payload.len() + 12,
                st.bitrate.load(Ordering::Relaxed),
                st.pace_bps.load(Ordering::Relaxed),
                Instant::now(),
            );
            if wait >= Duration::from_millis(1) {
                tokio::time::sleep(wait).await;
            }
            if let Err(e) = track.write_rtp(p).await {
                log::debug!("[host] 写 RTP 失败 {e}");
                break;
            }
        }
        st.note_latency(f.ts.elapsed());
        if st.sent_frames.fetch_add(1, Ordering::Relaxed) == 0 {
            log::info!("[host] 开始发送画面 {}x{} {conn_id}", f.width, f.height);
        }
    }
}

/// H.264 RTP 打包：RTP 时间戳 = 抓屏时刻（90kHz），SPS/PPS 由 payloader 合成 STAP-A
pub struct RtpPacketizer {
    payloader: H264Payloader,
    seq: u16,
    ts_base: u32,
    t0: Instant,
    pub ssrc: u32,
    pub payload_type: u8,
}

impl RtpPacketizer {
    pub fn new(ssrc: u32, payload_type: u8, t0: Instant) -> RtpPacketizer {
        let r = uuid::Uuid::new_v4();
        let b = r.as_bytes();
        RtpPacketizer {
            payloader: H264Payloader::default(),
            seq: u16::from_be_bytes([b[0], b[1]]),
            ts_base: u32::from_be_bytes([b[2], b[3], b[4], b[5]]),
            t0,
            ssrc,
            payload_type,
        }
    }

    pub fn rtp_timestamp(&self, ts: Instant) -> u32 {
        let us = ts.saturating_duration_since(self.t0).as_micros() as u64;
        self.ts_base.wrapping_add((us * 9 / 100) as u32)
    }

    pub fn packetize(&mut self, f: &EncodedFrame) -> Vec<rtc::rtp::Packet> {
        let payloads = match self.payloader.payload(RTP_MTU, &Bytes::copy_from_slice(&f.data)) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("[video] RTP 打包失败 {e}");
                return vec![];
            }
        };
        let ts = self.rtp_timestamp(f.ts);
        let n = payloads.len();
        payloads
            .into_iter()
            .enumerate()
            .map(|(i, payload)| {
                let seq = self.seq;
                self.seq = self.seq.wrapping_add(1);
                rtc::rtp::Packet {
                    header: rtc::rtp::header::Header {
                        version: 2,
                        marker: i + 1 == n,
                        payload_type: self.payload_type,
                        sequence_number: seq,
                        timestamp: ts,
                        ssrc: self.ssrc,
                        ..Default::default()
                    },
                    payload,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packetizer_timestamps_follow_capture_time() {
        let t0 = Instant::now();
        let mut p = RtpPacketizer::new(1234, 102, t0);
        let base = p.rtp_timestamp(t0);
        assert_eq!(p.rtp_timestamp(t0 + Duration::from_millis(1000)), base.wrapping_add(90_000));
        assert_eq!(p.rtp_timestamp(t0 + Duration::from_micros(33_333)), base.wrapping_add(2999));
        // SPS + PPS + 大 IDR：STAP-A + 多个 FU-A，同一时间戳，最后一个带 marker
        let mut data = vec![0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65];
        data.extend(std::iter::repeat_n(0xab, 5000));
        let f = EncodedFrame { data, key: true, ts: t0 + Duration::from_millis(10), width: 1280, height: 720 };
        let pkts = p.packetize(&f);
        assert!(pkts.len() >= 5, "{}", pkts.len());
        assert_eq!(pkts[0].payload[0] & 0x1f, 24, "第一个包是 STAP-A（SPS+PPS）");
        assert!(pkts.iter().all(|k| k.header.timestamp == base.wrapping_add(900) && k.header.ssrc == 1234 && k.header.payload_type == 102));
        assert!(pkts.last().unwrap().header.marker && !pkts[0].header.marker);
        assert!(pkts.windows(2).all(|w| w[1].header.sequence_number == w[0].header.sequence_number.wrapping_add(1)));
        assert!(pkts.iter().all(|k| k.payload.len() <= RTP_MTU));
    }

    #[test]
    fn pacer_spreads_large_frames() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0);
        // 300kbps 目标 → 按 2Mbps（250KB/s）发：107KB 的 IDR 约 0.43s 发完
        let mut t = t0;
        let mut total = Duration::ZERO;
        for _ in 0..90 {
            let w = p.reserve(1200, 300_000, 0, t);
            t += w;
            total += w;
        }
        let want = 90.0 * 1200.0 / 250_000.0;
        assert!((total.as_secs_f64() - want).abs() < 0.02, "{total:?} vs {want}");
        // 5Mbps 目标 → 12.5Mbps：一个 6KB 的 P 帧在突发额度（约 15.6KB）内，立刻发出
        let mut p = Pacer::new(t0);
        let later = t0 + Duration::from_millis(50);
        let w: Duration = (0..5).map(|_| p.reserve(1200, 5_000_000, 0, later)).sum();
        assert_eq!(w, Duration::ZERO);
        // 空闲很久不会攒出超过突发额度的令牌
        let mut p = Pacer::new(t0);
        let much_later = t0 + Duration::from_secs(10);
        let n_free = (0..100).take_while(|_| p.reserve(1200, 5_000_000, 0, much_later).is_zero()).count();
        assert!((12..=14).contains(&n_free), "{n_free}");
        // 链路估计放宽到 50Mbps：100KB 的帧 16ms 发完（保守的 12.5Mbps 要 64ms）
        let mut p = Pacer::new(t0);
        let mut t = t0;
        let mut total = Duration::ZERO;
        for _ in 0..84 {
            let w = p.reserve(1200, 5_000_000, PACE_MAX_BPS, t);
            t += w;
            total += w;
        }
        assert!(total < Duration::from_millis(18), "{total:?}");
    }

    #[test]
    fn pace_estimate_grows_without_loss_and_backs_off() {
        let b = 5_000_000;
        assert_eq!(base_pace(b), 12_500_000);
        assert_eq!(base_pace(300_000), PACE_MIN_BPS);
        let mut p = 0;
        let mut steps = 0;
        while p < PACE_MAX_BPS {
            p = next_pace(p, b, Some(0.0), false);
            steps += 1;
        }
        assert_eq!(p, PACE_MAX_BPS);
        assert!(steps <= 5, "约 10 秒内放到上限：{steps} 次");
        assert_eq!(next_pace(p, b, None, false), p, "没有数据保持");
        assert_eq!(next_pace(p, b, Some(0.005), false), PACE_MAX_BPS, "丢包 < 1% 不退");
        assert_eq!(next_pace(p, b, Some(0.02), false), base_pace(b), "丢包就退回保守值");
        // hd 档 12Mbps：保守值 30Mbps，放宽到 50Mbps
        assert_eq!(next_pace(0, 12_000_000, Some(0.0), false), 45_000_000);
        assert_eq!(next_pace(45_000_000, 12_000_000, Some(0.0), false), PACE_MAX_BPS);
        assert_eq!(next_pace(PACE_MAX_BPS, b, Some(0.0), true), base_pace(b), "RTT 在涨（排队）也退回保守值");
    }

    #[test]
    fn send_latency_stats() {
        let st = SendState::default();
        assert_eq!(st.take_latency(), None);
        st.note_latency(Duration::from_millis(20));
        st.note_latency(Duration::from_millis(60));
        assert_eq!(st.take_latency(), Some((40, 60)));
        assert_eq!(st.take_latency(), None, "取走后清零");
    }

    #[test]
    fn idr_throttle_gap_rules() {
        // 107KB 的 IDR、300kbps：要 2.9s 才发得完
        assert_eq!(idr_throttle_gap(107 * 1024, 300_000).as_millis(), 2921);
        assert_eq!(idr_throttle_gap(150_000, 2_000_000).as_millis(), 600);
        assert_eq!(idr_throttle_gap(10_000, 5_000_000), IDR_MIN_INTERVAL, "小 IDR 仍按最短间隔");
        assert_eq!(idr_throttle_gap(10_000_000, 300_000), IDR_THROTTLE_MAX, "封顶");
        assert_eq!(idr_throttle_gap(1000, 0), IDR_THROTTLE_MAX, "码率异常为 0 时按上限");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pli_storm_is_throttled_by_keyframe_size() {
        // 弱网下控制端每 50ms 一个 PLI，码率已降到 300kbps：IDR 间隔要按上一个 IDR 的大小拉开，
        // 否则 VT 低延迟码控下每 500ms 一个上百 KB 的 IDR，实际码率是目标的好几倍
        let (tx, mut rx) = mpsc::channel(1024);
        let v = VideoPipeline::new(300_000, 30, tx);
        let (w, h) = (1280u32, 720u32);
        let mut s = 0x9e37_79b9u32;
        let mut data = vec![128u8; (w * h * 3 / 2) as usize];
        for y in data[..(w * h) as usize].iter_mut() {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            *y = 16 + (s % 220) as u8;
        }
        let data = Arc::new(data);
        let push = |v: &VideoPipeline| {
            v.push_frame(Frame { width: w, height: h, ts: Instant::now(), data: ppdesk_media::FrameData::Nv12(data.clone()) })
        };
        // 等第一个 IDR 出来（CI 上 VT 软件编码器创建较慢）
        let t0 = Instant::now();
        while v.stats().keyframes == 0 && t0.elapsed() < Duration::from_secs(15) {
            push(&v);
            std::thread::sleep(Duration::from_millis(33));
        }
        assert!(v.stats().keyframes >= 1, "15s 内没有出第一个 IDR");
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(4000) {
            push(&v);
            v.request_idr_throttled();
            std::thread::sleep(Duration::from_millis(33));
            v.request_idr_throttled();
            std::thread::sleep(Duration::from_millis(17));
        }
        drop(v);
        let mut keys = vec![];
        while let Ok(f) = rx.try_recv() {
            if f.key {
                keys.push((f.ts, f.data.len() as u64));
            }
        }
        assert!(keys.len() >= 2, "持续 PLI 时仍应出 IDR：{}", keys.len());
        for k in keys.windows(2) {
            let gap = k[1].0.saturating_duration_since(k[0].0);
            let want = idr_throttle_gap(k[0].1, 300_000);
            // 帧到达有 50ms 粒度
            assert!(gap + Duration::from_millis(60) >= want, "IDR 间隔 {gap:?} < 应有的 {want:?}（上一个 IDR {} 字节）", k[0].1);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pipeline_repeats_last_frame_when_idle() {
        // 测试画面开 1fps 抓屏：编码仍应接近 IDLE_FPS（静止时不掉到 0~1fps）。
        // CI 虚拟机没有硬件编码器，VT 软件编码器创建可能要一两秒，所以从第一帧编码完成开始计时
        let (tx, mut rx) = mpsc::channel(256);
        let mut v = VideoPipeline::new(2_000_000, 30, tx);
        v.capture(&ppdesk_media::fake::fake_display(), CaptureParams { max_width: 0, fps: 1 }).unwrap();
        let t0 = Instant::now();
        while v.stats().frames_encoded == 0 && t0.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let start = v.stats();
        assert!(start.frames_encoded >= 1, "15s 内没有编码出第一帧");
        std::thread::sleep(Duration::from_millis(1200));
        let end = v.stats();
        drop(v);
        let mut n = 0;
        let mut keys = 0;
        while let Ok(f) = rx.try_recv() {
            n += 1;
            keys += f.key as u32;
        }
        let captured = end.frames_captured - start.frames_captured;
        let encoded = end.frames_encoded - start.frames_encoded;
        assert!(captured <= 2, "抓屏 1fps：{captured}");
        assert!(encoded >= 4, "1.2s 内应至少重复编码 4 帧，实际 {encoded}");
        assert!(n >= 3 && keys >= 1, "编码输出 {n} 帧（关键帧 {keys}）");
    }
}
