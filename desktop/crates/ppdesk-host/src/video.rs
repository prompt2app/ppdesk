//! 被控端视频管线（SPEC-RS §3、§4）：抓屏 → [最新帧槽] → 编码线程 → mpsc → RTP 打包发送。
//!
//! - 帧传递「最新帧优先」：抓屏回调只覆盖槽里的帧，编码跟不上就丢旧帧，不排队累积延迟。
//! - **静止 / 只动鼠标时不掉到 0fps**：画面没有新帧时按 [`IDLE_FPS`] 重复编码上一帧（P 帧几乎为空，代价很小）；
//!   mac SCK 打开了 showsCursor，光标移动本身就会产生新帧（光标画在画面里）。
//! - 关键帧：会话开始、PLI/FIR、显示器切换、分辨率变化时出 IDR；重复请求 500ms 内合并。
//! - RTP 时间戳取抓屏时刻（90kHz），自己打包（rtc 的 H.264 payloader，SPS/PPS 合成 STAP-A），
//!   不用 TrackLocalStaticSample（它的时间戳按样本时长累加，和抓屏时刻对不上）。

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
/// RTP 包负载上限（与 webrtc-rs 的 RTP_OUTBOUND_MTU 1200 一致，留出 RTP 头）
pub const RTP_MTU: usize = 1200 - 12;

struct Shared {
    slot: Mutex<Option<Frame>>,
    cv: Condvar,
    stop: AtomicBool,
    force_idr: AtomicBool,
    /// 目标码率（bps）与帧率；rate_dirty 置位后编码线程下一帧前应用
    bitrate: AtomicU32,
    fps: AtomicU32,
    rate_dirty: AtomicBool,
    frames_encoded: AtomicU64,
    frames_captured: AtomicU64,
    keyframes: AtomicU64,
    encoder_name: Mutex<String>,
    error: Mutex<Option<String>>,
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
}

impl VideoPipeline {
    /// 启动编码线程；输出送进 `tx`（满了丢帧并请求 IDR）
    pub fn new(bitrate: u32, fps: u32, tx: mpsc::Sender<EncodedFrame>) -> VideoPipeline {
        let shared = Arc::new(Shared {
            slot: Mutex::new(None),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            force_idr: AtomicBool::new(true),
            bitrate: AtomicU32::new(bitrate),
            fps: AtomicU32::new(fps),
            rate_dirty: AtomicBool::new(false),
            frames_encoded: AtomicU64::new(0),
            frames_captured: AtomicU64::new(0),
            keyframes: AtomicU64::new(0),
            encoder_name: Mutex::new(String::new()),
            error: Mutex::new(None),
        });
        let sh = shared.clone();
        let thread = std::thread::Builder::new().name("ppdesk-encoder".into()).spawn(move || encode_loop(sh, tx)).ok();
        VideoPipeline { shared, thread, capture: None }
    }

    /// （重新）开始抓某个显示器；旧的抓屏先停止
    pub fn capture(&mut self, display: &DisplayInfo, params: CaptureParams) -> Result<(u32, u32), String> {
        self.capture = None;
        let sh = self.shared.clone();
        let sink: ppdesk_media::FrameSink = Arc::new(move |f: Frame| {
            sh.frames_captured.fetch_add(1, Ordering::Relaxed);
            *sh.slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(f);
            sh.cv.notify_one();
        });
        let c = ppdesk_media::start_capture(display, params, sink)?;
        let size = c.size();
        self.capture = Some(c);
        self.request_idr();
        Ok(size)
    }

    pub fn request_idr(&self) {
        self.shared.force_idr.store(true, Ordering::SeqCst);
        self.shared.cv.notify_one();
    }

    pub fn set_rate(&self, bitrate: u32, fps: u32) {
        self.shared.bitrate.store(bitrate, Ordering::SeqCst);
        self.shared.fps.store(fps, Ordering::SeqCst);
        self.shared.rate_dirty.store(true, Ordering::SeqCst);
    }

    pub fn stats(&self) -> VideoStats {
        let s = &self.shared;
        VideoStats {
            frames_encoded: s.frames_encoded.load(Ordering::Relaxed),
            frames_captured: s.frames_captured.load(Ordering::Relaxed),
            keyframes: s.keyframes.load(Ordering::Relaxed),
            encoder: s.encoder_name.lock().map(|n| n.clone()).unwrap_or_default(),
        }
    }

    /// 抓屏被系统意外停止（对应 host.js 采集轨道 onended）
    pub fn capture_ended(&self) -> Option<String> {
        self.capture.as_ref().and_then(|c| c.ended())
    }

    /// 编码器无法创建等致命错误
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().ok().and_then(|e| e.clone())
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
        }
        if tx.try_send(f).is_err() {
            // 发送跟不上：丢掉这帧，之后的 P 帧会参考缺失的帧，所以请求一个 IDR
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
                let force = sh.force_idr.load(Ordering::SeqCst) && last.is_some();
                if force && last_idr.is_none_or(|t| t.elapsed() >= IDR_MIN_INTERVAL) {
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
        let mut force = need_new || size_changed;
        if sh.force_idr.load(Ordering::SeqCst) && last_idr.is_none_or(|t| t.elapsed() >= IDR_MIN_INTERVAL) {
            force = true;
        }
        if force {
            sh.force_idr.store(false, Ordering::SeqCst);
            last_idr = Some(Instant::now());
        }
        if let Err(err) = e.encode(&frame, force) {
            log::warn!("[video] 编码失败 {err}");
            continue;
        }
        sh.frames_encoded.fetch_add(1, Ordering::Relaxed);
        last_encode = Some(Instant::now());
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
