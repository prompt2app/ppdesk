//! 画质档位与弱网自适应码率：逐条移植 `src/renderer/common/rtc-common.js` 的 QUALITY / ABR / computeLossRate / abrStep，
//! 常量和规则与 Electron 版完全相同（单测用 rtc-common.js 里的同一组例子校验）。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality {
    pub level: &'static str,
    pub max_bitrate: u32,
    pub max_fps: u32,
    /// 0 表示不限
    pub max_width: u32,
}

pub const SMOOTH: Quality = Quality { level: "smooth", max_bitrate: 2_000_000, max_fps: 30, max_width: 1280 };
pub const BALANCED: Quality = Quality { level: "balanced", max_bitrate: 5_000_000, max_fps: 30, max_width: 1920 };
pub const HD: Quality = Quality { level: "hd", max_bitrate: 12_000_000, max_fps: 60, max_width: 0 };

pub fn quality(level: &str) -> Option<Quality> {
    match level {
        "smooth" => Some(SMOOTH),
        "balanced" => Some(BALANCED),
        "hd" => Some(HD),
        _ => None,
    }
}

/// 手机控制端（ctrl `{t:'client', mobile:true}`）：屏幕小、Wi-Fi 和硬件解码器都更弱，分辨率和码率封顶
pub const MOBILE_MAX_WIDTH: u32 = 1600;
pub const MOBILE_MAX_BITRATE: u32 = 3_000_000;
pub const MOBILE_MAX_FPS: u32 = 30;

/// 档位按控制端类型封顶（桌面控制端原样返回）
pub fn for_client(q: Quality, mobile: bool) -> Quality {
    if !mobile {
        return q;
    }
    Quality {
        level: q.level,
        max_bitrate: q.max_bitrate.min(MOBILE_MAX_BITRATE),
        max_fps: q.max_fps.min(MOBILE_MAX_FPS),
        max_width: if q.max_width == 0 { MOBILE_MAX_WIDTH } else { q.max_width.min(MOBILE_MAX_WIDTH) },
    }
}

/// 传输清晰度（ctrl `{t:'clarity', v}`，rtc-common.js CLARITY）：只影响编码尺寸，不改对方系统分辨率。
/// Auto = 跟随画质档宽度上限；Orig = 原画；Box = 缩到 w×h 框内（按长边 / 短边，竖屏也一样）。码率 / 帧率仍按画质档
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Clarity {
    #[default]
    Auto,
    Orig,
    Box(u32, u32),
}

pub fn clarity(v: &str) -> Option<Clarity> {
    match v {
        "auto" => Some(Clarity::Auto),
        "orig" => Some(Clarity::Orig),
        "1080" => Some(Clarity::Box(1920, 1080)),
        "720" => Some(Clarity::Box(1280, 720)),
        _ => None,
    }
}

/// 抓屏宽度上限（0 = 不限）：源尺寸 w×h、档位 q（已按控制端封顶）、清晰度 c（rtc-common.js encodeScale）。
/// 手机控制端选了原画 / 1080p 也不超过手机上限（解码器吃不消）
pub fn capture_max_width(q: &Quality, c: Clarity, mobile: bool, w: u32, h: u32) -> u32 {
    let mw = match c {
        Clarity::Auto => return q.max_width,
        Clarity::Orig => 0,
        Clarity::Box(bw, bh) => {
            if w == 0 || h == 0 {
                0
            } else {
                let s = 1f64.max(w.max(h) as f64 / bw as f64).max(w.min(h) as f64 / bh as f64);
                if s <= 1.0 {
                    0
                } else {
                    (w as f64 / s).round() as u32
                }
            }
        }
    };
    if mobile && q.max_width > 0 && (mw == 0 || mw > q.max_width) {
        q.max_width
    } else {
        mw
    }
}

/// 一个采样间隔（2s）里控制端要了这么多次关键帧（PLI/FIR）算「频繁」：说明它一直解码不了（丢包 / 帧太大 / 解码器出错），
/// 而 RTCP 里的丢包率可能并不高（NACK 补回来了、或者是解码器问题），只看丢包率的 ABR 降不下来
pub const PLI_STORM_PER_TICK: u32 = 3;
/// 连续这么多个间隔都频繁才降码率（偶尔一阵不算）
pub const PLI_STORM_TICKS: u32 = 2;

/// 采样间隔（host 每 2s 一次）
pub const INTERVAL_MS: u64 = 2000;
pub const LOSS_HIGH: f64 = 0.05;
pub const LOSS_LOW: f64 = 0.01;
pub const DOWN_FACTOR: f64 = 0.7;
pub const RECOVER_AFTER_MS: u64 = 10_000;
pub const UP_STEP: f64 = 0.1;
pub const MIN_BITRATE: u32 = 300_000;
pub const MIN_PACKETS: u64 = 20;
// 随机丢包（与 rtc-common.js ABR.RANDOM_* 相同）：跨境 / 无线链路常有与发送速率无关的丢包（win188↔gwin 原始 UDP
// 0.5–8 Mbps 各档都丢约 12%）。降了码率丢包没少、RTT 没涨 → 退回原码率，之后只在 RTT 涨（排队）或丢包 > RANDOM_MAX 时才降。
pub const RANDOM_MAX: f64 = 0.25;
pub const RANDOM_KEEP: f64 = 0.7;
pub const RANDOM_KEEP_HIGH: f64 = 0.5;
pub const QUEUE_MS: f64 = 30.0;
pub const QUEUE_RATIO: f64 = 0.3;
/// RTT 基准 = 上一个窗口的最小值（且随时被更小的值刷新）：线路改道 RTT 长期抬高时跟着走，
/// 否则会一直当成在排队、降到下限后回不来（与 rtc-common.js ABR.RTT_WINDOW 相同）
pub const RTT_WINDOW_MS: u64 = 60_000;

/// JS Math.round（.5 向正无穷）
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// 两次采样之间的丢包率；包太少或数据异常返回 None
pub fn compute_loss_rate(prev: Option<(u64, i64)>, cur: (u64, i64)) -> Option<f64> {
    let (ps, pl) = prev?;
    let sent = cur.0 as i64 - ps as i64;
    let mut lost = cur.1 - pl;
    if sent < MIN_PACKETS as i64 {
        return None;
    }
    if lost < 0 {
        lost = 0;
    }
    Some((lost as f64 / sent as f64).min(1.0))
}

pub fn floor_of(ceiling: u32) -> u32 {
    ceiling.min(MIN_BITRATE.max(js_round(ceiling as f64 * 0.1) as u32))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbrState {
    pub ceiling: u32,
    pub bitrate: u32,
    pub good_since: Option<u64>,
    /// 本次连接见过的最小 RTT（ms）
    pub rtt_base: Option<u64>,
    /// 上一步刚因丢包降过码率：(降之前的码率, 当时的丢包率)
    pub probe: Option<(u32, f64)>,
    /// 判定为随机丢包：丢包高也不降（除非 RTT 涨或丢包 > RANDOM_MAX）
    pub random: bool,
    /// 当前 RTT 窗口：(窗口内最小 RTT, 窗口开始时间)
    pub rtt_win: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Down,
    Up,
    Hold,
    /// 判为随机丢包，退回降之前的码率
    Random,
}

impl AbrState {
    pub fn new(ceiling: u32) -> AbrState {
        AbrState { ceiling, bitrate: ceiling, good_since: None, rtt_base: None, probe: None, random: false, rtt_win: None }
    }

    pub fn auto(&self) -> bool {
        self.bitrate < self.ceiling
    }

    /// 控制端频繁要关键帧时降一档（与丢包率高时同样的幅度），恢复仍走 step 的规则
    pub fn pli_down(&self) -> (AbrState, bool) {
        let mut next = *self;
        next.bitrate = floor_of(next.ceiling).max(js_round(next.bitrate as f64 * DOWN_FACTOR) as u32);
        next.good_since = None;
        (next, next.bitrate != self.bitrate)
    }

    /// 纯函数版 abrStep（没有 RTT）：返回 (新状态, 码率是否变化, 动作)
    pub fn step(&self, loss: Option<f64>, now: u64) -> (AbrState, bool, Action) {
        self.step_rtt(loss, None, now)
    }

    /// RTT 是否明显高于最小值（在排队 = 拥塞）
    pub fn queued(&self, rtt: Option<u64>) -> bool {
        match (self.rtt_base, rtt) {
            (Some(b), Some(r)) => (r as f64) > b as f64 + QUEUE_MS.max(b as f64 * QUEUE_RATIO),
            _ => false,
        }
    }

    /// 与 rtc-common.js abrStep 相同（含随机丢包判断，有 RTT 时才判断），只多一条：
    /// RTT 明显上涨（排队）时即使没丢包也降一档。IPv6 直连等缓冲大的链路发超了往往不丢包，只是排队越来越长
    /// （实测拖窗口时延迟 50ms → 1s），只看丢包永远不降。Electron 版有浏览器自带的拥塞控制，不需要这条。
    pub fn step_rtt(&self, loss: Option<f64>, rtt: Option<u64>, now: u64) -> (AbrState, bool, Action) {
        let mut next = *self;
        let Some(loss) = loss.filter(|l| l.is_finite()) else { return (next, false, Action::Hold) };
        if let Some(r) = rtt {
            next.rtt_base = Some(next.rtt_base.map_or(r, |b| b.min(r)));
            next.rtt_win = match next.rtt_win {
                None => Some((r, now)),
                Some((m, since)) => {
                    let m = m.min(r);
                    if now.saturating_sub(since) >= RTT_WINDOW_MS {
                        next.rtt_base = Some(m);
                        Some((r, now))
                    } else {
                        Some((m, since))
                    }
                }
            };
        }
        let queued = next.queued(rtt);
        if queued || loss > RANDOM_MAX {
            next.random = false;
        }
        if let Some((from, ploss)) = next.probe.take() {
            if rtt.is_some()
                && !queued
                && loss <= RANDOM_MAX
                && loss > LOSS_LOW
                && (loss >= ploss * RANDOM_KEEP || (loss > LOSS_HIGH && loss >= ploss * RANDOM_KEEP_HIGH))
            {
                next.random = true;
                next.good_since = Some(now);
                next.bitrate = next.bitrate.max(from);
                return (next, next.bitrate != self.bitrate, Action::Random);
            }
        }
        if loss > LOSS_HIGH {
            if next.random {
                return next.recover(now, self);
            }
            let from = next.bitrate;
            next.bitrate = floor_of(next.ceiling).max(js_round(next.bitrate as f64 * DOWN_FACTOR) as u32);
            next.good_since = None;
            if rtt.is_some() && !queued && loss <= RANDOM_MAX {
                if next.bitrate == from {
                    // 已在下限、降不了，丢包仍在而 RTT 没涨：按随机丢包处理（否则一直卡在下限）
                    next.random = true;
                    next.good_since = Some(now);
                    return (next, false, Action::Random);
                }
                next.probe = Some((from, loss));
            }
            let changed = next.bitrate != self.bitrate;
            return (next, changed, if changed { Action::Down } else { Action::Hold });
        }
        if queued {
            next.bitrate = floor_of(next.ceiling).max(js_round(next.bitrate as f64 * DOWN_FACTOR) as u32);
            next.good_since = None;
            let changed = next.bitrate != self.bitrate;
            return (next, changed, if changed { Action::Down } else { Action::Hold });
        }
        if loss < LOSS_LOW || (next.random && !queued) {
            return next.recover(now, self);
        }
        next.good_since = None;
        (next, false, Action::Hold)
    }

    fn recover(mut self, now: u64, prev: &AbrState) -> (AbrState, bool, Action) {
        let since = *self.good_since.get_or_insert(now);
        if self.bitrate < self.ceiling && now.saturating_sub(since) >= RECOVER_AFTER_MS {
            self.bitrate = self.ceiling.min(js_round(self.bitrate as f64 + self.ceiling as f64 * UP_STEP) as u32);
            return (self, self.bitrate != prev.bitrate, Action::Up);
        }
        (self, false, Action::Hold)
    }
}

/// 与 rtc-common.js formatBitrate 相同
pub fn format_bitrate(bps: u32) -> String {
    if bps == 0 {
        return "0 Kbps".into();
    }
    if bps >= 1_000_000 {
        if bps >= 10_000_000 {
            format!("{:.0} Mbps", bps as f64 / 1e6)
        } else {
            format!("{:.1} Mbps", bps as f64 / 1e6)
        }
    } else {
        format!("{} Kbps", js_round(bps as f64 / 1000.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_match_rtc_common() {
        assert_eq!(quality("smooth"), Some(SMOOTH));
        assert_eq!(quality("balanced").unwrap().max_bitrate, 5_000_000);
        assert_eq!(quality("hd").unwrap().max_fps, 60);
        assert_eq!(quality("hd").unwrap().max_width, 0);
        assert_eq!(quality("ultra"), None);
    }

    #[test]
    fn loss_rate() {
        assert_eq!(compute_loss_rate(None, (100, 0)), None);
        assert_eq!(compute_loss_rate(Some((100, 0)), (110, 5)), None, "少于 20 个包不判断");
        assert_eq!(compute_loss_rate(Some((100, 0)), (200, 10)), Some(0.1));
        assert_eq!(compute_loss_rate(Some((100, 10)), (200, 5)), Some(0.0), "累计丢包回退按 0 算");
        assert_eq!(compute_loss_rate(Some((0, 0)), (20, 50)), Some(1.0));
    }

    #[test]
    fn step_rules() {
        // 与 test/unit 中 abrStep 的例子一致：5M 档，丢包 10% 连降，下限 500k（ceiling 的 10%）
        let s = AbrState::new(5_000_000);
        assert_eq!(floor_of(5_000_000), 500_000);
        assert_eq!(floor_of(2_000_000), 300_000);
        assert_eq!(floor_of(200_000), 200_000);
        let (s1, ch, a) = s.step(Some(0.1), 0);
        assert!(ch && a == Action::Down && s1.bitrate == 3_500_000);
        let (s2, _, _) = s1.step(Some(0.2), 2000);
        assert_eq!(s2.bitrate, 2_450_000);
        let mut cur = s2;
        for i in 0..20 {
            cur = cur.step(Some(0.5), 4000 + i * 2000).0;
        }
        assert_eq!(cur.bitrate, 500_000, "不低于下限");
        // 1%–5% 保持并重新计时
        let (h, ch, a) = cur.step(Some(0.03), 50_000);
        assert!(!ch && a == Action::Hold && h.good_since.is_none());
        // <1% 持续 10s 后每次回升 ceiling 的 10%
        let (g1, ch, _) = h.step(Some(0.0), 60_000);
        assert!(!ch && g1.good_since == Some(60_000));
        let (g2, ch, _) = g1.step(Some(0.005), 68_000);
        assert!(!ch && g2.bitrate == 500_000);
        let (g3, ch, a) = g2.step(Some(0.0), 70_000);
        assert!(ch && a == Action::Up && g3.bitrate == 1_000_000);
        // 样本不足不变
        let (n, ch, a) = g3.step(None, 72_000);
        assert!(!ch && a == Action::Hold && n == g3);
        // 回到上限后不再变化
        let mut top = AbrState { bitrate: 4_900_000, good_since: Some(0), ..AbrState::new(5_000_000) };
        top = top.step(Some(0.0), 20_000).0;
        assert_eq!(top.bitrate, 5_000_000);
        assert!(!top.auto());
        let (t2, ch, _) = top.step(Some(0.0), 30_000);
        assert!(!ch && t2.bitrate == 5_000_000);
    }

    #[test]
    fn mobile_client_caps() {
        assert_eq!(for_client(BALANCED, false), BALANCED);
        let b = for_client(BALANCED, true);
        assert_eq!((b.level, b.max_bitrate, b.max_fps, b.max_width), ("balanced", 3_000_000, 30, 1600));
        let h = for_client(HD, true);
        assert_eq!((h.max_bitrate, h.max_fps, h.max_width), (3_000_000, 30, 1600), "高清不限宽也要封顶");
        assert_eq!(for_client(SMOOTH, true), SMOOTH, "流畅本来就在上限内");
    }

    #[test]
    fn pli_storm_steps_down_to_floor() {
        let mut s = AbrState::new(5_000_000);
        s.good_since = Some(1);
        let (n, changed) = s.pli_down();
        assert!(changed);
        assert_eq!(n.bitrate, 3_500_000);
        assert_eq!(n.good_since, None);
        let mut x = n;
        for _ in 0..30 {
            x = x.pli_down().0;
        }
        assert_eq!(x.bitrate, floor_of(5_000_000));
        assert!(!x.pli_down().1, "到底了不再变");
    }

    #[test]
    fn bitrate_text() {
        assert_eq!(format_bitrate(12_000_000), "12 Mbps");
        assert_eq!(format_bitrate(3_500_000), "3.5 Mbps");
        assert_eq!(format_bitrate(500_000), "500 Kbps");
    }

    #[test]
    fn random_loss_reverts_and_holds() {
        let (s1, _, a) = AbrState::new(5_000_000).step_rtt(Some(0.12), Some(45), 0);
        assert_eq!(a, Action::Down);
        assert_eq!(s1.bitrate, 3_500_000);
        let (s2, ch, a) = s1.step_rtt(Some(0.11), Some(46), 2000);
        assert_eq!(a, Action::Random);
        assert!(ch);
        assert_eq!(s2.bitrate, 5_000_000);
        let mut s = s2;
        for t in (4000..60_000).step_by(2000) {
            let (n, _, a) = s.step_rtt(Some(0.13), Some(47), t);
            assert_ne!(a, Action::Down, "t={t}");
            s = n;
        }
        assert_eq!(s.bitrate, 5_000_000);
        let (q, _, a) = s.step_rtt(Some(0.12), Some(120), 62_000);
        assert_eq!(a, Action::Down, "RTT 涨了：拥塞");
        assert!(!q.random);
        let (_, _, a) = s.step_rtt(Some(0.4), Some(45), 62_000);
        assert_eq!(a, Action::Down, "丢包 > 25% 一律当拥塞");
    }

    #[test]
    fn queueing_without_loss_steps_down() {
        let mut s = AbrState::new(5_000_000);
        for t in 0..5 {
            s = s.step_rtt(Some(0.0), Some(20), t * 2000).0;
        }
        let (h, ch, _) = s.step_rtt(Some(0.0), Some(45), 10_000);
        assert!(!ch && h.bitrate == 5_000_000, "涨了 25ms 不到阈值（30ms）");
        let (d, ch, a) = h.step_rtt(Some(0.0), Some(180), 12_000);
        assert!(ch && a == Action::Down && d.bitrate == 3_500_000, "没丢包但 RTT 涨到 180ms：降");
        let (d2, _, a) = d.step_rtt(Some(0.0), Some(120), 14_000);
        assert_eq!((a, d2.bitrate), (Action::Down, 2_450_000), "还在排队：继续降");
        let (r, ch, _) = d2.step_rtt(Some(0.0), Some(22), 16_000);
        assert!(!ch && r.good_since == Some(16_000), "排队消了：开始计时回升");
        let (_, _, a) = AbrState::new(5_000_000).step_rtt(Some(0.0), Some(500), 0);
        assert_eq!(a, Action::Hold, "第一次测量就是基准，不算排队");
    }

    #[test]
    fn congestive_loss_keeps_going_down() {
        let (s1, _, _) = AbrState::new(5_000_000).step_rtt(Some(0.15), Some(50), 0);
        let (s2, _, a) = s1.step_rtt(Some(0.06), Some(52), 2000);
        assert_eq!(a, Action::Down);
        assert_eq!(s2.bitrate, 2_450_000);
        assert!(!s2.random);
        let (_, _, a) = AbrState::new(5_000_000).step_rtt(Some(0.14), Some(50), 0).0.step_rtt(Some(0.07), Some(51), 2000);
        assert_eq!(a, Action::Random, "降后 7%（≥ 一半且 > 5%）：随机丢包");
    }

    #[test]
    fn rtt_shift_moves_baseline() {
        let mut s = AbrState::new(5_000_000);
        let mut t = 0;
        while t < 30_000 {
            s = s.step_rtt(Some(0.0), Some(43), t).0;
            t += 2000;
        }
        let (n, _, a) = s.step_rtt(Some(0.06), Some(89), t);
        assert_eq!(a, Action::Down);
        s = n;
        t += 2000;
        while t < 200_000 {
            s = s.step_rtt(Some(0.12), Some(89), t).0;
            t += 2000;
        }
        assert_eq!(s.rtt_base, Some(89));
        assert!(s.random);
        assert_eq!(s.bitrate, 5_000_000);
    }

    #[test]
    fn floor_with_random_loss_recovers() {
        let base = AbrState { bitrate: 500_000, rtt_base: Some(43), rtt_win: Some((43, 0)), ..AbrState::new(5_000_000) };
        let (mut s, ch, a) = base.step_rtt(Some(0.12), Some(44), 1000);
        assert_eq!(a, Action::Random);
        assert!(!ch);
        let mut t = 3000;
        while t < 40_000 {
            s = s.step_rtt(Some(0.12), Some(44), t).0;
            t += 2000;
        }
        assert!(s.bitrate > 500_000);
        let (q, _, a) = base.step_rtt(Some(0.12), Some(130), 1000);
        assert_eq!(a, Action::Hold);
        assert!(!q.random);
    }

    #[test]
    fn clarity_box() {
        assert_eq!(clarity("x"), None);
        assert_eq!(capture_max_width(&HD, Clarity::Auto, false, 2560, 1440), 0);
        assert_eq!(capture_max_width(&BALANCED, Clarity::Auto, false, 2560, 1440), 1920);
        assert_eq!(capture_max_width(&BALANCED, Clarity::Orig, false, 2560, 1440), 0, "选了原画不受档位宽度限制");
        assert_eq!(capture_max_width(&SMOOTH, clarity("1080").unwrap(), false, 2560, 1440), 1920);
        assert_eq!(capture_max_width(&HD, clarity("720").unwrap(), false, 2560, 1440), 1280);
        assert_eq!(capture_max_width(&HD, clarity("720").unwrap(), false, 1440, 2560), 720, "竖屏按长边");
        assert_eq!(capture_max_width(&HD, clarity("1080").unwrap(), false, 1680, 1050), 0, "放得下就不缩");
        assert_eq!(capture_max_width(&HD, clarity("1080").unwrap(), false, 2560, 1600), 1728, "16:10 按高度放进框");
        let m = for_client(HD, true);
        assert_eq!(capture_max_width(&m, Clarity::Orig, true, 2560, 1440), MOBILE_MAX_WIDTH);
    }
}
