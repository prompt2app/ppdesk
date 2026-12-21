//! 视频管线（SPEC-RS §18.6–18.8）：
//! - 视频线程：收 RTP（有界队列，满了丢包、由组帧器 NACK）→ 组帧（NACK / PLI 决策）→ 同步解码 → 放进「最新帧」单槽；
//!   解码跟不上（取包时最老的包已等了 [`BEHIND`] 以上、手里还有多帧）就跳到下一个关键帧（Parsec 的做法：落后不追，直接要关键帧），
//!   一批里有关键帧时之前的帧不解；画面尺寸超过 [`decode::MAX_DIM`] / [`decode::MAX_AREA`] 按解码失败处理（VP8 在解码前看帧头）；
//! - 呈现线程：等单槽有新帧或布局变化 → **先拿到可绘制对象**（[`Presenter::prepare`]，可能等一个刷新周期）→ 再取槽里最新的帧 → 呈现；
//!   呈现慢于解码时旧帧被新帧覆盖（计 framesDropped），永远只显示最新的一帧；拿不到可绘制对象时帧留在槽里；
//! - 测量钩子：打开后从解码结果读测试画面的时间条码，与上屏时刻配对，得到「抓屏 → 上屏」延迟；
//!   另可指定一块「探针区域」（相对坐标），每帧记它的平均亮度和上屏时刻，供「鼠标事件 → 画面变化」测量
//!   （与 test/latency 的探针窗口 / 测试画面的探针块同一把尺子，WebView 播放那边用 rVFC + canvas 读同一块）。
//!   读像素放在呈现线程、这一帧交出去之后做，不拖慢被测的解码 → 上屏路径。
//!
//! 两个线程都不碰 UI 线程；所有回调都包了 catch_unwind，管线 panic 只结束本次会话。

use crate::assembler::{AsmStats, AssembledFrame, Assembler, RtpIn};
use crate::decode::{self, DecodedFrame};
use crate::depack::{self, Codec};
use crate::present::{Geometry, Layout, PresentDone, Presenter};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 收包 → 视频线程的队列容量（包）：约 5MB，满了就丢包（组帧器看到缺口会 NACK / PLI），内存有上界
pub const RTP_QUEUE: usize = 4096;
/// 视频线程落后多少就不追了：取出的最老的包已排队这么久、手里还有不止一帧时，跳到下一个关键帧
pub const BEHIND: Duration = Duration::from_millis(150);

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
    /// 上屏时刻是估计值（机器不报告上屏时刻时的命令缓冲完成 / 可等待对象置位时刻，偏早），统计时单独看
    pub est: bool,
}

/// 测量钩子在呈现线程里读出的像素（这一帧交给呈现器之后才读，上屏回调可能先到）
type Meas = Arc<OnceLock<(Option<u64>, Option<u8>)>>;

struct RawSample {
    meas: Meas,
    recv: u64,
    assembled: u64,
    decoded: u64,
    presented: u64,
    est: bool,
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
    /// 解码跟不上而跳到关键帧的次数、跳过的帧数
    pub backlog_resyncs: u64,
    pub backlog_skipped: u64,
    /// 收包队列满了丢掉的包
    pub queue_drops: u64,
    /// 尺寸超限的帧
    pub oversize: u64,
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
    lat: Mutex<VecDeque<RawSample>>,
    queue_drops: Arc<AtomicU64>,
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

/// 收包循环用的发送端：有界，满了丢包（不阻塞异步运行时）
#[derive(Clone)]
pub struct RtpSender {
    tx: mpsc::SyncSender<RtpIn>,
    drops: Arc<AtomicU64>,
}

impl RtpSender {
    /// 交一个包给视频线程；返回 false 表示管线已停（收包循环该退出了）
    pub fn push(&self, p: RtpIn) -> bool {
        match self.tx.try_send(p) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                if self.drops.fetch_add(1, Ordering::Relaxed).is_multiple_of(1000) {
                    log::warn!("[viewer] 收包队列满（视频线程跟不上），丢包");
                }
                true
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }
}

pub struct Pipeline {
    tx: Option<RtpSender>,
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
            queue_drops: Arc::new(AtomicU64::new(0)),
            measure: AtomicBool::new(false),
            probe: Mutex::new(None),
            rtt_ms: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            present_state: Mutex::new(PresentTrack::default()),
        });
        let (tx, rx) = mpsc::sync_channel::<RtpIn>(RTP_QUEUE);
        let tx = RtpSender { tx, drops: shared.queue_drops.clone() };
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
            tx.push(p);
        }
    }

    /// 收包循环用的发送端（每个包不必再经过管线的锁）
    pub fn sender(&self) -> Option<RtpSender> {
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
        let mut s = self.shared.stats.lock().map(|s| s.clone()).unwrap_or_default();
        s.queue_drops = self.shared.queue_drops.load(Ordering::Relaxed);
        s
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

    /// 已读出像素的样本（条码或探针至少有一个）
    pub fn lat_samples(&self) -> Vec<LatSample> {
        let Ok(l) = self.shared.lat.lock() else { return vec![] };
        l.iter()
            .filter_map(|r| {
                let &(capture, probe) = r.meas.get()?;
                (capture.is_some() || probe.is_some()).then_some(LatSample {
                    capture: capture.unwrap_or(0),
                    recv: r.recv,
                    assembled: r.assembled,
                    decoded: r.decoded,
                    presented: r.presented,
                    probe,
                    est: r.est,
                })
            })
            .collect()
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
    let mut guard = DecodeGuard::new(codec);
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
        // 这一批里最早到达的包排队了多久（视频线程上一轮忙于解码时会变大）
        let mut oldest: Option<Instant> = None;
        match rx.recv_timeout(wait) {
            Ok(p) => {
                oldest = Some(p.arrival);
                asm.push(p);
                while let Ok(p) = rx.try_recv() {
                    oldest = Some(oldest.map_or(p.arrival, |o| o.min(p.arrival)));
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
        let now = Instant::now();
        let mut out = asm.poll(now);
        let lag = oldest.map(|o| now.saturating_duration_since(o)).unwrap_or_default();
        let (frames, skipped, resync) = plan_decode(std::mem::take(&mut out.frames), lag);
        if resync {
            asm.resync(now);
            out.pli |= asm.take_pli();
        }
        if skipped > 0 {
            log::debug!("[viewer] 解码落后 {}ms，跳过 {skipped} 帧{}", lag.as_millis(), if resync { "、请求关键帧" } else { "" });
            if let Ok(mut s) = sh.stats.lock() {
                s.backlog_skipped += skipped as u64;
                s.backlog_resyncs += u64::from(resync);
            }
        }
        if !out.nack.is_empty() {
            ev(PipeEvent::Nack(out.nack));
        }
        if out.pli {
            ev(PipeEvent::Pli);
        }
        for f in frames {
            if let Err(e) = guard.before(&f) {
                log::warn!("[viewer] {e}，请求关键帧");
                asm.on_decode_error(Instant::now());
                if asm.take_pli() {
                    ev(PipeEvent::Pli);
                }
                break;
            }
            let t0 = Instant::now();
            let r = decode_checked(dec.as_mut(), &f, fake_decode_fail);
            let decoded = Instant::now();
            if r.is_ok() && guard.after(matches!(r, Ok(Some(_)))) {
                log::warn!("[viewer] 连续 {STARVE_FRAMES} 帧解码器没有输出，请求关键帧");
                asm.on_decode_error(Instant::now());
                if asm.take_pli() {
                    ev(PipeEvent::Pli);
                }
                break;
            }
            match r {
                Ok(Some(frame)) => {
                    key_fail = 0;
                    if (frame.width, frame.height) != size {
                        size = (frame.width, frame.height);
                        ev(PipeEvent::Size { width: size.0, height: size.1 });
                    }
                    if let Ok(mut s) = sh.stats.lock() {
                        s.frames_decoded += 1;
                        s.key_frames_decoded += u64::from(frame.key);
                        s.total_decode_ms += (decoded - t0).as_secs_f64() * 1000.0;
                        s.width = frame.width;
                        s.height = frame.height;
                        s.decoder = dec.name();
                    }
                    let p = Pending { frame: Arc::new(frame), recv: f.first_arrival, assembled: f.complete, decoded };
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
                        s.oversize += u64::from(e.starts_with(OVERSIZE));
                    }
                    asm.on_decode_error(Instant::now());
                    if asm.take_pli() {
                        ev(PipeEvent::Pli);
                    }
                    // 这条参考链断了：本批后面的帧也解不了（后面若有关键帧，plan_decode 已把它排在最前）
                    if f.key {
                        key_fail += 1;
                        if key_fail >= 3 {
                            ev(PipeEvent::Fatal(format!("连续 {key_fail} 个关键帧解码失败：{e}")));
                            return;
                        }
                    }
                    break;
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

const OVERSIZE: &str = "画面尺寸超限";

/// 连续这么多帧交给解码器都没有输出（约 1 秒）：当作解码器卡住，请求关键帧
const STARVE_FRAMES: u32 = 30;

/// 解码前后的兜底检查（组帧器只保证包齐，保证不了解码器真能出帧）：
/// - H.264：关键帧的第一个包（SPS/PPS）丢了、等重传时放弃了，组帧器会从 IDR slice 开始组出一个没有参数集的关键帧；
///   解码器从没见过参数集时（新建的 MF 解码器）只会一直要更多输入、不报错，画面就永远不出来——这时直接按解码失败请求关键帧；
/// - 任何解码器连续 [`STARVE_FRAMES`] 帧没有输出：同样请求关键帧（不计入关键帧连续失败次数）
struct DecodeGuard {
    codec: Codec,
    have_params: bool,
    starved: u32,
}

impl DecodeGuard {
    fn new(codec: Codec) -> Self {
        Self { codec, have_params: false, starved: 0 }
    }

    /// 能不能交给解码器
    fn before(&mut self, f: &AssembledFrame) -> Result<(), String> {
        if self.codec != Codec::H264 || !f.key {
            return Ok(());
        }
        let nals = depack::annexb_nals(&f.data);
        let has = |t: u8| nals.iter().any(|n| n[0] & 0x1f == t);
        if has(depack::NAL_SPS) && has(depack::NAL_PPS) {
            self.have_params = true;
        } else if !self.have_params {
            return Err("关键帧缺 SPS/PPS（参数集的包丢了），解码器还没见过参数集".into());
        }
        Ok(())
    }

    /// 解完一帧：有没有输出。返回 true 表示解码器卡住了
    fn after(&mut self, got: bool) -> bool {
        if got {
            self.starved = 0;
            return false;
        }
        self.starved += 1;
        if self.starved >= STARVE_FRAMES {
            self.starved = 0;
            return true;
        }
        false
    }
}

/// 解一帧，前后检查尺寸：VP8 关键帧先看帧头（不让 libvpx 按超大尺寸分配），解出来的帧再统一检查一次
fn decode_checked(dec: &mut dyn decode::Decoder, f: &AssembledFrame, fake_fail: bool) -> Result<Option<DecodedFrame>, String> {
    if fake_fail {
        return Err("测试开关 PPDESK_FAKE_NATIVE_FAIL=decode".to_string());
    }
    if f.codec == Codec::Vp8 {
        if let Some((w, h)) = depack::vp8_key_size(&f.data) {
            if !decode::size_ok(w, h) {
                return Err(format!("{OVERSIZE}：VP8 关键帧 {w}×{h}"));
            }
        }
    }
    let r = dec.decode(&f.data, f.key)?;
    if let Some(d) = &r {
        if !decode::size_ok(d.width, d.height) {
            return Err(format!("{OVERSIZE}：{}×{}", d.width, d.height));
        }
    }
    Ok(r)
}

/// 决定这一批组好的帧解哪些：(要解的帧, 跳过的帧数, 是否要请求关键帧)
/// - 一批里有关键帧：之前的帧不必解（关键帧会重置参考链）；
/// - 视频线程落后（这批最早的包已排队 ≥ [`BEHIND`]）且手里还有不止一帧：不追了，非关键帧全部跳过、请求关键帧。
///   只有一帧时照常解（解完就追平了）；靠重传补齐一次放出的多帧不算落后（它们的包是刚到的）
fn plan_decode(mut frames: Vec<AssembledFrame>, lag: Duration) -> (Vec<AssembledFrame>, usize, bool) {
    let mut skipped = 0;
    if let Some(k) = frames.iter().rposition(|f| f.key) {
        if k > 0 {
            frames.drain(..k);
            skipped += k;
        }
    }
    if lag >= BEHIND && frames.len() >= 2 {
        if frames[0].key {
            // 关键帧解，后面的非关键帧不追
            skipped += frames.len() - 1;
            frames.truncate(1);
            return (frames, skipped, false);
        }
        skipped += frames.len();
        return (vec![], skipped, true);
    }
    (frames, skipped, false)
}

fn present_thread(mut presenter: Box<dyn Presenter>, sh: &Arc<Shared>, ev: &EventSink) {
    let mut current: Option<Arc<DecodedFrame>> = None;
    loop {
        // 1. 等有事可做（新帧或布局变化）
        let geom = {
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
            match s.layout.map(|l| l.geometry()) {
                Some(g) => g,
                None => {
                    s.dirty = false; // 页面还没报告布局：先不画（布局到了会再置 dirty）
                    continue;
                }
            }
        };
        // 2. 先拿可绘制对象（可能等到下一个刷新周期），帧还留在槽里
        let tp = Instant::now();
        match presenter.prepare(&geom) {
            Ok(true) => {}
            Ok(false) => {
                // 窗口不可见 / 超时：帧留在槽里，稍后再试（prepare 本身通常已阻塞过一段时间，这里只防空转）
                if tp.elapsed() < Duration::from_millis(2) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                continue;
            }
            Err(e) => {
                ev(PipeEvent::Fatal(format!("呈现失败：{e}")));
                return;
            }
        }
        // 3. 再取最新的帧：等待期间到达的新帧这一轮就能画上
        let newp = {
            let Ok(mut s) = sh.slot.lock() else { return };
            if s.stop {
                return;
            }
            s.dirty = false;
            if s.layout.map(|l| l.geometry()) != Some(geom) {
                s.dirty = true; // 布局在等待期间变了：这一帧按准备时的尺寸画，下一轮按新布局重画
            }
            s.next.take()
        };
        let measuring = sh.measure.load(Ordering::Relaxed);
        let meta = newp.as_ref().map(|p| (p.recv, p.assembled, p.decoded));
        let meas: Option<Meas> = (measuring && newp.is_some()).then(|| Arc::new(OnceLock::new()));
        if let Some(p) = newp {
            current = Some(p.frame);
        }
        let (shc, evc, measc) = (sh.clone(), ev.clone(), meas.clone());
        let done: PresentDone = Box::new(move |at: Instant, est: bool| {
            let Some((recv, assembled, decoded)) = meta else { return };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                on_presented(&shc, &evc, at, est, measc.clone(), recv, assembled, decoded);
            }));
        });
        let placed = current.as_deref().and_then(|f| geom.place(f.width, f.height));
        let r = presenter.present(current.as_deref(), &geom, done);
        if let Ok(mut st) = sh.stats.lock() {
            st.present_diag = presenter.diag();
        }
        // 测量钩子：这一帧交出去之后再读像素（不拖慢被测路径）
        if let (Some(m), Some(f)) = (&meas, current.as_deref()) {
            let capture = read_barcode(f);
            let probe = sh.probe.lock().ok().and_then(|r| *r).and_then(|r| read_probe(f, r));
            let _ = m.set((capture, probe));
        }
        match r {
            Ok(true) => {
                if let Ok(mut st) = sh.stats.lock() {
                    st.drawable = [geom.drawable_w, geom.drawable_h];
                    st.viewport = placed.map(|p| [p.viewport.x, p.viewport.y, p.viewport.w, p.viewport.h]).unwrap_or_default();
                }
            }
            Ok(false) => {
                // prepare 之后仍没画出去（少见）：这帧没上屏，有新帧时再试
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

#[allow(clippy::too_many_arguments)]
fn on_presented(
    sh: &Shared,
    ev: &EventSink,
    at: Instant,
    est: bool,
    meas: Option<Meas>,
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
    if let Some(meas) = meas {
        if let Ok(mut l) = sh.lat.lock() {
            l.push_back(RawSample {
                meas,
                recv: wall_ms(recv),
                assembled: wall_ms(assembled),
                decoded: wall_ms(decoded),
                presented: wall_ms(at),
                est,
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
        done(Instant::now(), false);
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

    fn af(key: bool, ts: u32) -> AssembledFrame {
        let t = Instant::now();
        AssembledFrame {
            codec: Codec::Vp8,
            data: vec![],
            key,
            rtp_ts: ts,
            first_arrival: t,
            last_arrival: t,
            complete: t,
            wait: Duration::ZERO,
            recovered: false,
        }
    }

    /// 关键帧的 SPS/PPS 包丢了：解码器没见过参数集时不交给它（否则 MF 一直要输入、画面永远不出来），见过之后照常解；
    /// 解码器长时间没有输出也要请求关键帧
    #[test]
    fn decode_guard_needs_params_and_output() {
        let h = |key: bool, nals: &[u8]| {
            let mut f = af(key, 1);
            f.codec = Codec::H264;
            for &t in nals {
                f.data.extend_from_slice(&[0, 0, 0, 1, 0x60 | t, 0x88, 0x84]);
            }
            f
        };
        let mut g = DecodeGuard::new(Codec::H264);
        assert!(g.before(&h(true, &[5])).is_err(), "没见过参数集、关键帧只有 IDR");
        assert!(g.before(&h(true, &[7, 5])).is_err(), "只有 SPS 没有 PPS");
        assert!(g.before(&h(true, &[7, 8, 5])).is_ok());
        assert!(g.before(&h(true, &[5])).is_ok(), "见过参数集之后单独的 IDR 可以解");
        assert!(g.before(&h(false, &[1])).is_ok());
        assert!(DecodeGuard::new(Codec::Vp8).before(&af(true, 1)).is_ok());
        let stuck = (0..STARVE_FRAMES).map(|_| g.after(false)).filter(|&x| x).count();
        assert_eq!(stuck, 1);
        assert!(!g.after(true));
        assert!(!g.after(false), "有输出后重新计数");
    }

    #[test]
    fn plan_decode_skips_backlog() {
        let ms = Duration::from_millis;
        // 不落后：全解
        let (f, sk, rs) = plan_decode(vec![af(false, 1), af(false, 2), af(false, 3)], ms(20));
        assert_eq!((f.len(), sk, rs), (3, 0, false));
        // 一批里有关键帧：之前的不解
        let (f, sk, rs) = plan_decode(vec![af(false, 1), af(true, 2), af(false, 3)], ms(20));
        assert_eq!((f.len(), sk, rs), (2, 1, false));
        assert!(f[0].key);
        // 落后且有多帧、没有关键帧：全跳、要关键帧
        let (f, sk, rs) = plan_decode(vec![af(false, 1), af(false, 2), af(false, 3)], ms(400));
        assert_eq!((f.len(), sk, rs), (0, 3, true));
        // 落后但只有一帧：照常解
        let (f, sk, rs) = plan_decode(vec![af(false, 1)], ms(400));
        assert_eq!((f.len(), sk, rs), (1, 0, false));
        // 落后、有关键帧：只解关键帧
        let (f, sk, rs) = plan_decode(vec![af(false, 1), af(true, 2), af(false, 3), af(false, 4)], ms(400));
        assert_eq!((f.len(), sk, rs), (1, 3, false));
    }

    /// 恶意对端发超大 VP8 关键帧：解码前按帧头拒绝，不交给 libvpx
    #[test]
    fn oversize_vp8_rejected_before_decoder() {
        struct Panicky;
        impl decode::Decoder for Panicky {
            fn decode(&mut self, _: &[u8], _: bool) -> Result<Option<DecodedFrame>, String> {
                panic!("不应交给解码器");
            }
            fn name(&self) -> String {
                "x".into()
            }
        }
        let mut f = af(true, 1);
        f.data = vec![0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a, 0xff, 0x3f, 0xff, 0x3f, 0, 0, 0, 0];
        let e = decode_checked(&mut Panicky, &f, false).err().unwrap();
        assert!(e.starts_with(OVERSIZE), "{e}");
    }

    #[test]
    fn wall_ms_tracks_now() {
        let a = wall_ms(Instant::now());
        assert!(a.abs_diff(now_ms()) < 50);
        let b = wall_ms(Instant::now() - Duration::from_millis(500));
        assert!((a - b) >= 450 && (a - b) <= 550);
    }
}
