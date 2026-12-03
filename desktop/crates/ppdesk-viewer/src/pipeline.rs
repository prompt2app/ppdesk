//! 视频管线（SPEC-RS §18.6–18.8）：
//! - 视频线程：收 RTP → 组帧（NACK / PLI 决策）→ 同步解码 → 放进「最新帧」单槽；
//! - 呈现线程：等单槽有新帧或布局变化 → 呈现；呈现慢于解码时旧帧被新帧覆盖（计 framesDropped），永远只显示最新的一帧；
//! - 测量钩子：打开后从解码结果读测试画面的时间条码，与上屏时刻配对，得到「抓屏 → 上屏」延迟；
//!   另可指定一块「探针区域」（相对坐标），每帧记它的平均亮度和上屏时刻，供「鼠标事件 → 画面变化」测量
//!   （与 test/latency 的探针窗口 / 测试画面的探针块同一把尺子，WebView 播放那边用 rVFC + canvas 读同一块）。
//!
//! 两个线程都不碰 UI 线程；所有回调都包了 catch_unwind，管线 panic 只结束本次会话。

use crate::assembler::{AsmStats, Assembler, RtpIn};
use crate::decode::{self, DecodedFrame};
use crate::depack::Codec;
use crate::present::{Geometry, Layout, PresentDone, Presenter};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 管线发给会话的事件
#[derive(Debug, Clone, PartialEq)]
pub enum PipeEvent {
    Nack(Vec<u16>),
    Pli,
    /// 第一帧解出或分辨率变化
    Size {
        width: u32,
        height: u32,
    },
    /// 第一帧已上屏
    FirstPresent,
    /// 不可恢复的错误（解码器建不起来、连续解不了关键帧、线程 panic）：会话应结束
    Fatal(String),
}

pub type EventSink = Arc<dyn Fn(PipeEvent) + Send + Sync>;

/// 一次延迟测量样本（毫秒，墙钟）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LatSample {
    /// 被控端抓屏时刻（测试画面条码里的时间；读不出条码时为 0）
    pub capture: u64,
    /// 本帧第一个包到达
    pub recv: u64,
    /// 组帧完成
    pub assembled: u64,
    /// 解码完成
    pub decoded: u64,
    /// 上屏
    pub presented: u64,
    /// 探针区域的平均亮度（设了探针区域时）
    pub probe: Option<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct PipeStats {
    pub decoder: String,
    pub width: u32,
    pub height: u32,
    pub frames_decoded: u64,
    pub key_frames_decoded: u64,
    pub frames_presented: u64,
    /// 解出但被更新的帧覆盖、没来得及上屏
    pub frames_dropped: u64,
    pub decode_errors: u64,
    pub total_decode_ms: f64,
    /// 解码完成 → 上屏
    pub total_present_ms: f64,
    pub freeze_count: u64,
    pub total_freezes_ms: f64,
    pub asm: AsmStats,
    pub rtt_ms: u32,
    /// 最近一次呈现的可绘制区域（像素）和画面落点（x, y, w, h 像素）
    pub drawable: [u32; 2],
    pub viewport: [f32; 4],
    pub present_diag: serde_json::Value,
}

struct Pending {
    frame: Arc<DecodedFrame>,
    capture: Option<u64>,
    probe: Option<u8>,
    recv: Instant,
    assembled: Instant,
    decoded: Instant,
}

#[derive(Default)]
struct SlotState {
    next: Option<Pending>,
    layout: Option<Layout>,
    dirty: bool,
    stop: bool,
}

struct Shared {
    slot: Mutex<SlotState>,
    cv: Condvar,
    stats: Mutex<PipeStats>,
    lat: Mutex<VecDeque<LatSample>>,
    measure: AtomicBool,
    /// 探针区域（相对坐标 x, y, w, h）
    probe: Mutex<Option<[f32; 4]>>,
    rtt_ms: AtomicU32,
    stop: AtomicBool,
    present_state: Mutex<PresentTrack>,
}

#[derive(Default)]
struct PresentTrack {
    last: Option<Instant>,
    avg_ms: f64,
    first_sent: bool,
}

pub struct Pipeline {
    tx: Option<mpsc::Sender<RtpIn>>,
    shared: Arc<Shared>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

const MAX_LAT_SAMPLES: usize = 2000;

fn wall_ms(at: Instant) -> u64 {
    let now = Instant::now();
    let sys = SystemTime::now();
    let t = if at <= now { sys.checked_sub(now - at) } else { sys.checked_add(at - now) };
    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// 读测试画面顶部的时间条码（与 ppdesk-media fake.rs 的 draw_barcode 对应）；不像时间戳就返回 None
pub fn read_barcode(f: &DecodedFrame) -> Option<u64> {
    const X: usize = 16;
    const Y: usize = 16;
    const CELL: usize = 16;
    let pts: Vec<(usize, usize)> = (0..64).map(|i| (X + i * CELL + CELL / 2, Y + CELL / 2)).collect();
    let l = f.lumas(&pts)?;
    let v = l.iter().fold(0u64, |v, &y| (v << 1) | u64::from(y > 128));
    let now = now_ms();
    (v + 60_000 > now && v <= now + 1000).then_some(v)
}

/// 探针区域（相对坐标）里 6×6 个点的平均亮度
pub fn read_probe(f: &DecodedFrame, r: [f32; 4]) -> Option<u8> {
    let (w, h) = (f.width as f32, f.height as f32);
    let mut pts = Vec::with_capacity(36);
    for j in 0..6 {
        for i in 0..6 {
            let x = (r[0] + r[2] * (i as f32 + 0.5) / 6.0) * w;
            let y = (r[1] + r[3] * (j as f32 + 0.5) / 6.0) * h;
            pts.push((x.clamp(0.0, w - 1.0) as usize, y.clamp(0.0, h - 1.0) as usize));
        }
    }
    let l = f.lumas(&pts)?;
    (!l.is_empty()).then(|| (l.iter().map(|&v| v as u32).sum::<u32>() / l.len() as u32) as u8)
}

impl Pipeline {
    /// 启动管线。`presenter` 在呈现线程里使用；`events` 可能在任意线程被调用（不要阻塞）
    pub fn start(codec: Codec, presenter: Box<dyn Presenter>, events: EventSink) -> Pipeline {
        let shared = Arc::new(Shared {
            slot: Mutex::new(SlotState::default()),
            cv: Condvar::new(),
            stats: Mutex::new(PipeStats::default()),
            lat: Mutex::new(VecDeque::new()),
            measure: AtomicBool::new(false),
            probe: Mutex::new(None),
            rtt_ms: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            present_state: Mutex::new(PresentTrack::default()),
        });
        let (tx, rx) = mpsc::channel::<RtpIn>();
        let mut threads = vec![];
        {
            let (sh, ev) = (shared.clone(), events.clone());
            if let Ok(h) = std::thread::Builder::new().name("ppdesk-video".into()).spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| video_thread(codec, rx, &sh, &ev)));
                if r.is_err() {
                    ev(PipeEvent::Fatal("视频线程异常退出".into()));
                }
            }) {
                threads.push(h);
            }
        }
        {
            let (sh, ev) = (shared.clone(), events);
            if let Ok(h) = std::thread::Builder::new().name("ppdesk-present".into()).spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| present_thread(presenter, &sh, &ev)));
                if r.is_err() {
                    ev(PipeEvent::Fatal("呈现线程异常退出".into()));
                }
            }) {
                threads.push(h);
            }
        }
        Pipeline { tx: Some(tx), shared, threads }
    }

    /// 收到一个 RTP 包（会话的收包循环调用，不阻塞）
    pub fn push(&self, p: RtpIn) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(p);
        }
    }

    /// 收包循环用的发送端（每个包不必再经过管线的锁）
    pub fn sender(&self) -> Option<mpsc::Sender<RtpIn>> {
        self.tx.clone()
    }

    pub fn set_rtt(&self, rtt: Duration) {
        self.shared.rtt_ms.store(rtt.as_millis().min(10_000) as u32, Ordering::Relaxed);
    }

    pub fn set_layout(&self, l: Layout) {
        if let Ok(mut s) = self.shared.slot.lock() {
            if s.layout != Some(l) {
                s.layout = Some(l);
                s.dirty = true;
                self.shared.cv.notify_one();
            }
        }
    }

    pub fn stats(&self) -> PipeStats {
        self.shared.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// 打开 / 关闭延迟测量（打开时清空旧样本）
    pub fn measure(&self, on: bool) {
        if on {
            if let Ok(mut l) = self.shared.lat.lock() {
                l.clear();
            }
        }
        self.shared.measure.store(on, Ordering::Relaxed);
    }

    pub fn lat_samples(&self) -> Vec<LatSample> {
        self.shared.lat.lock().map(|l| l.iter().copied().collect()).unwrap_or_default()
    }

    /// 设置 / 清除探针区域（相对坐标 x, y, w, h）
    pub fn set_probe(&self, r: Option<[f32; 4]>) {
        if let Ok(mut p) = self.shared.probe.lock() {
            *p = r;
        }
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.tx = None;
        if let Ok(mut s) = self.shared.slot.lock() {
            s.stop = true;
            self.shared.cv.notify_all();
        }
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

fn video_thread(codec: Codec, rx: mpsc::Receiver<RtpIn>, sh: &Shared, ev: &EventSink) {
    let mut dec = match decode::create(codec) {
        Ok(d) => d,
        Err(e) => {
            ev(PipeEvent::Fatal(format!("建解码器失败：{e}")));
            return;
        }
    };
    if let Ok(mut s) = sh.stats.lock() {
        s.decoder = dec.name();
    }
    let fake_decode_fail = crate::fake_fail() == Some("decode");
    let mut asm = Assembler::new(codec);
    let mut size = (0u32, 0u32);
    let mut key_fail = 0u32;
    let mut last_stats = Instant::now();
    loop {
        if sh.stop.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let wait = asm
            .next_deadline()
            .map(|d| d.saturating_duration_since(now))
            .unwrap_or(Duration::from_millis(100))
            .min(Duration::from_millis(100));
        match rx.recv_timeout(wait) {
            Ok(p) => {
                asm.push(p);
                while let Ok(p) = rx.try_recv() {
                    asm.push(p);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let rtt = sh.rtt_ms.load(Ordering::Relaxed);
        if rtt > 0 {
            asm.set_rtt(Duration::from_millis(rtt as u64));
        }
        let out = asm.poll(Instant::now());
        if !out.nack.is_empty() {
            ev(PipeEvent::Nack(out.nack));
        }
        if out.pli {
            ev(PipeEvent::Pli);
        }
        for f in out.frames {
            let t0 = Instant::now();
            let r =
                if fake_decode_fail { Err("测试开关 PPDESK_FAKE_NATIVE_FAIL=decode".to_string()) } else { dec.decode(&f.data, f.key) };
            let decoded = Instant::now();
            match r {
                Ok(Some(frame)) => {
                    key_fail = 0;
                    if (frame.width, frame.height) != size {
                        size = (frame.width, frame.height);
                        ev(PipeEvent::Size { width: size.0, height: size.1 });
                    }
                    let measuring = sh.measure.load(Ordering::Relaxed);
                    let capture = if measuring { read_barcode(&frame) } else { None };
                    let probe = if measuring { sh.probe.lock().ok().and_then(|r| *r).and_then(|r| read_probe(&frame, r)) } else { None };
                    if let Ok(mut s) = sh.stats.lock() {
                        s.frames_decoded += 1;
                        s.key_frames_decoded += u64::from(frame.key);
                        s.total_decode_ms += (decoded - t0).as_secs_f64() * 1000.0;
                        s.width = frame.width;
                        s.height = frame.height;
                        s.decoder = dec.name();
                    }
                    let p = Pending { frame: Arc::new(frame), capture, probe, recv: f.first_arrival, assembled: f.complete, decoded };
                    if let Ok(mut s) = sh.slot.lock() {
                        if s.next.replace(p).is_some() {
                            if let Ok(mut st) = sh.stats.lock() {
                                st.frames_dropped += 1;
                            }
                        }
                        s.dirty = true;
                        sh.cv.notify_one();
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    log::warn!("[viewer] 解码失败（{}）：{e}", if f.key { "关键帧" } else { "普通帧" });
                    if let Ok(mut s) = sh.stats.lock() {
                        s.decode_errors += 1;
                    }
                    asm.on_decode_error(Instant::now());
                    if f.key {
                        key_fail += 1;
                        if key_fail >= 3 {
                            ev(PipeEvent::Fatal(format!("连续 {key_fail} 个关键帧解码失败：{e}")));
                            return;
                        }
                    }
                }
            }
        }
        if last_stats.elapsed() >= Duration::from_millis(200) {
            last_stats = Instant::now();
            if let Ok(mut s) = sh.stats.lock() {
                s.asm = asm.stats;
                s.rtt_ms = asm.rtt().as_millis() as u32;
            }
        }
    }
}

fn present_thread(mut presenter: Box<dyn Presenter>, sh: &Arc<Shared>, ev: &EventSink) {
    let mut current: Option<Arc<DecodedFrame>> = None;
    loop {
        let (newp, g) = {
            let Ok(mut s) = sh.slot.lock() else { return };
            while !(s.dirty || s.stop) {
                s = match sh.cv.wait(s) {
                    Ok(s) => s,
                    Err(_) => return,
                };
            }
            if s.stop {
                return;
            }
            s.dirty = false;
            (s.next.take(), s.layout.map(|l| l.geometry()))
        };
        let Some(geom) = g else { continue }; // 页面还没报告布局：先不画
        let meta = newp.as_ref().map(|p| (p.capture, p.probe, p.recv, p.assembled, p.decoded));
        if let Some(p) = newp {
            current = Some(p.frame);
        }
        let shc = sh.clone();
        let evc = ev.clone();
        let done: PresentDone = Box::new(move |at: Instant| {
            let Some((capture, probe, recv, assembled, decoded)) = meta else { return };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                on_presented(&shc, &evc, at, (capture, probe), recv, assembled, decoded);
            }));
        });
        let placed = current.as_deref().and_then(|f| geom.place(f.width, f.height));
        let r = presenter.present(current.as_deref(), &geom, done);
        if let Ok(mut st) = sh.stats.lock() {
            st.present_diag = presenter.diag();
        }
        match r {
            Ok(true) => {
                if let Ok(mut st) = sh.stats.lock() {
                    st.drawable = [geom.drawable_w, geom.drawable_h];
                    st.viewport = placed.map(|p| [p.viewport.x, p.viewport.y, p.viewport.w, p.viewport.h]).unwrap_or_default();
                }
            }
            Ok(false) => {
                // 没拿到可绘制对象（窗口被遮住 / 最小化）：这帧没上屏；有新帧时再试
                if meta.is_some() {
                    if let Ok(mut st) = sh.stats.lock() {
                        st.frames_dropped += 1;
                    }
                }
            }
            Err(e) => {
                ev(PipeEvent::Fatal(format!("呈现失败：{e}")));
                return;
            }
        }
    }
}

fn on_presented(
    sh: &Shared,
    ev: &EventSink,
    at: Instant,
    (capture, probe): (Option<u64>, Option<u8>),
    recv: Instant,
    assembled: Instant,
    decoded: Instant,
) {
    let mut first = false;
    let mut freeze_ms = None;
    if let Ok(mut t) = sh.present_state.lock() {
        if let Some(last) = t.last {
            let d = at.saturating_duration_since(last).as_secs_f64() * 1000.0;
            // W3C freezeCount 的定义：间隔 ≥ max(3 × 平均帧间隔, 平均帧间隔 + 150ms)
            if t.avg_ms > 0.0 && d >= (3.0 * t.avg_ms).max(t.avg_ms + 150.0) {
                freeze_ms = Some(d);
            }
            t.avg_ms = if t.avg_ms == 0.0 { d } else { t.avg_ms * 0.9 + d.min(1000.0) * 0.1 };
        }
        t.last = Some(at);
        if !t.first_sent {
            t.first_sent = true;
            first = true;
        }
    }
    if let Ok(mut s) = sh.stats.lock() {
        s.frames_presented += 1;
        s.total_present_ms += at.saturating_duration_since(decoded).as_secs_f64() * 1000.0;
        if let Some(d) = freeze_ms {
            s.freeze_count += 1;
            s.total_freezes_ms += d;
        }
    }
    if capture.is_some() || probe.is_some() {
        if let Ok(mut l) = sh.lat.lock() {
            l.push_back(LatSample {
                capture: capture.unwrap_or(0),
                recv: wall_ms(recv),
                assembled: wall_ms(assembled),
                decoded: wall_ms(decoded),
                presented: wall_ms(at),
                probe,
            });
            while l.len() > MAX_LAT_SAMPLES {
                l.pop_front();
            }
        }
    }
    if first {
        ev(PipeEvent::FirstPresent);
    }
}

/// 不画任何东西的呈现器（无窗口的测试、Windows 编译占位）：立即回调「已上屏」
pub struct NullPresenter;

impl Presenter for NullPresenter {
    fn present(&mut self, _frame: Option<&DecodedFrame>, _geom: &Geometry, done: PresentDone) -> Result<bool, String> {
        done(Instant::now());
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{ColorInfo, Planes};

    #[test]
    fn barcode_from_i420() {
        let (w, h) = (1280usize, 64usize);
        let mut y = vec![0u8; w * h];
        let v = now_ms() - 5;
        for i in 0..64 {
            if (v >> (63 - i)) & 1 == 1 {
                for yy in 16..32 {
                    for xx in 16 + i * 16..16 + i * 16 + 16 {
                        y[yy * w + xx] = 235;
                    }
                }
            }
        }
        let f = DecodedFrame {
            width: w as u32,
            height: h as u32,
            planes: Planes::I420 { y, u: vec![128; w * h / 4], v: vec![128; w * h / 4] },
            color: ColorInfo::VP8,
            key: true,
        };
        assert_eq!(read_barcode(&f), Some(v));
        let blank = DecodedFrame {
            width: 8,
            height: 8,
            planes: Planes::I420 { y: vec![0; 64], u: vec![], v: vec![] },
            color: ColorInfo::VP8,
            key: false,
        };
        assert_eq!(read_barcode(&blank), None);
    }

    #[test]
    fn probe_mean_luma() {
        // 1280×720，左上 (0..320, 40..240) 为白（235），其余 16：探针区域 (140..180, 100..140) 应读出白
        let (w, h) = (1280usize, 720usize);
        let mut y = vec![16u8; w * h];
        for yy in 40..240 {
            for xx in 0..320 {
                y[yy * w + xx] = 235;
            }
        }
        let f = DecodedFrame {
            width: w as u32,
            height: h as u32,
            planes: Planes::I420 { y, u: vec![128; w * h / 4], v: vec![128; w * h / 4] },
            color: ColorInfo::VP8,
            key: true,
        };
        let r = [140.0 / 1280.0, 100.0 / 720.0, 40.0 / 1280.0, 40.0 / 720.0];
        assert_eq!(read_probe(&f, r), Some(235));
        assert_eq!(read_probe(&f, [0.5, 0.5, 0.1, 0.1]), Some(16));
    }

    #[test]
    fn wall_ms_tracks_now() {
        let a = wall_ms(Instant::now());
        assert!(a.abs_diff(now_ms()) < 50);
        let b = wall_ms(Instant::now() - Duration::from_millis(500));
        assert!((a - b) >= 450 && (a - b) <= 550);
    }
}
