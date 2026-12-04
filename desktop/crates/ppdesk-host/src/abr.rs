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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Down,
    Up,
    Hold,
}

impl AbrState {
    pub fn new(ceiling: u32) -> AbrState {
        AbrState { ceiling, bitrate: ceiling, good_since: None }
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

    /// 纯函数版 abrStep：返回 (新状态, 码率是否变化, 动作)
    pub fn step(&self, loss: Option<f64>, now: u64) -> (AbrState, bool, Action) {
        let mut next = *self;
        let Some(loss) = loss.filter(|l| l.is_finite()) else { return (next, false, Action::Hold) };
        if loss > LOSS_HIGH {
            next.bitrate = floor_of(next.ceiling).max(js_round(next.bitrate as f64 * DOWN_FACTOR) as u32);
            next.good_since = None;
            let changed = next.bitrate != self.bitrate;
            return (next, changed, if changed { Action::Down } else { Action::Hold });
        }
        if loss < LOSS_LOW {
            let since = *next.good_since.get_or_insert(now);
            if next.bitrate < next.ceiling && now.saturating_sub(since) >= RECOVER_AFTER_MS {
                next.bitrate = next.ceiling.min(js_round(next.bitrate as f64 + next.ceiling as f64 * UP_STEP) as u32);
                return (next, true, Action::Up);
            }
            return (next, false, Action::Hold);
        }
        next.good_since = None;
        (next, false, Action::Hold)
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
        let mut top = AbrState { ceiling: 5_000_000, bitrate: 4_900_000, good_since: Some(0) };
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
}
