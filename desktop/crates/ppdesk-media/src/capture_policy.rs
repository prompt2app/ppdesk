//! Windows 抓屏路径选择（DXGI / GDI）的状态机，与平台无关，方便在任何平台上做单元测试。
//!
//! 0.2.0 的做法是「DXGI 建好 1 秒内没帧就本次永久改用 GDI」，在**有显示器的正常机器**上会误判：
//! 画面静止时 AcquireNextFrame 本来就会超时（没有更新就不给帧，部分驱动连建好后的首帧也要等到下一次画面变化），
//! 结果被当成「没显示器」永久切到 GDI，帧率被 GDI 的 BitBlt 拖到约 10fps（用户实测 8–11fps，SPEC-RS §18.17 #17）。
//!
//! 现在的规则：
//! - DXGI 建好但还没给过画面时（[`Path::DxgiPending`]）**同时**用 GDI 出画面（控制端不会黑屏），并继续等 DXGI；
//!   DXGI 一给出画面更新就只用 DXGI（[`Path::Dxgi`]）。画面静止导致的超时不算失败。
//! - 只有 GDI 看到画面确实在变（连续 [`GDI_CHANGES_TO_GIVE_UP`] 次比对不同、且至少过了 [`PENDING_MIN`]），DXGI 仍一帧不给，
//!   才判定 DXGI 不可用（win188：没接显示器 + 虚拟显卡）改用 GDI（[`Path::GdiFallback`]），每 [`FALLBACK_RETRY`] 重建 DXGI 再试。
//! - DXGI 建不起来（远程桌面会话、ACCESS_LOST 后重建失败）用 GDI，每 [`CREATE_RETRY`] 再试。

use std::time::{Duration, Instant};

/// DXGI 建不起来时的重试间隔
pub const CREATE_RETRY: Duration = Duration::from_secs(2);
/// 判定「DXGI 有画面变化却不给帧」后，多久重建 DXGI 再试一次
pub const FALLBACK_RETRY: Duration = Duration::from_secs(30);
/// DXGI 等待首帧期间，GDI 至少看到几次画面变化才判定 DXGI 不可用
pub const GDI_CHANGES_TO_GIVE_UP: u32 = 3;
/// DXGI 建好后至少等这么久才可能判定不可用
pub const PENDING_MIN: Duration = Duration::from_secs(2);
/// DXGI 至少给出这么多次画面更新才只用它。没接显示器时 DXGI 偶尔也会吐一两帧（启动 WGC 时 DWM 刷新一下），
/// 0.2.3 测试包「给过一帧就只用 DXGI」→ 之后 0 帧，画面整场冻住（2026-12-10 win188：456 秒只抓到 2 帧）
pub const DXGI_FRAMES_TO_TRUST: u32 = 5;

/// 当前抓屏路径
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// DXGI 已经给过画面：只用 DXGI
    Dxgi,
    /// DXGI 已建好、还没给过画面：GDI 出画面，同时等 DXGI
    DxgiPending,
    /// DXGI 建不起来（或刚丢失）：GDI，每 [`CREATE_RETRY`] 重试
    Gdi,
    /// DXGI 建得起来但画面在变时也不给帧：GDI，每 [`FALLBACK_RETRY`] 重试
    GdiFallback,
}

impl Path {
    /// 日志 / 控制端统计里显示的名字
    pub fn label(self) -> &'static str {
        match self {
            Path::Dxgi => "DXGI",
            Path::DxgiPending => "GDI(等DXGI)",
            Path::Gdi => "GDI",
            Path::GdiFallback => "GDI(DXGI无帧)",
        }
    }

    /// 这一轮要不要用 GDI 出画面
    pub fn uses_gdi(self) -> bool {
        self != Path::Dxgi
    }

    /// 这一轮能不能用 WGC 代替 GDI：只在已判定 DXGI 不可用 / 建不起来时。
    /// 等 DXGI 首帧期间不能开：没接显示器时 WGC 开着 DXGI 也会出帧，关掉又 0 帧，会被误判成 DXGI 可用（见 win/dxgi.rs 文件头）
    pub fn uses_wgc(self) -> bool {
        matches!(self, Path::Gdi | Path::GdiFallback)
    }
}

/// 状态机要求调用方做的事
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    /// 丢掉当前 DXGI 对象（判定不可用）
    DropDxgi,
}

#[derive(Debug)]
pub struct CapturePolicy {
    path: Path,
    /// Pending：DXGI 建好的时刻；Gdi / GdiFallback：上次尝试建 DXGI 的时刻
    since: Option<Instant>,
    gdi_changes: u32,
    /// 本次 DXGI 建好后给出的画面更新次数
    dxgi_frames: u32,
}

impl Default for CapturePolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl CapturePolicy {
    pub fn new() -> CapturePolicy {
        CapturePolicy { path: Path::Gdi, since: None, gdi_changes: 0, dxgi_frames: 0 }
    }

    pub fn path(&self) -> Path {
        self.path
    }

    /// 现在该不该（重新）建 DXGI（调用方手上没有 DXGI 对象时才问）
    pub fn should_try_dxgi(&self, now: Instant) -> bool {
        let gap = match self.path {
            Path::Dxgi | Path::DxgiPending => return true,
            Path::Gdi => CREATE_RETRY,
            Path::GdiFallback => FALLBACK_RETRY,
        };
        self.since.is_none_or(|t| now.saturating_duration_since(t) >= gap)
    }

    /// DXGI 建好了：进入等待首帧
    pub fn dxgi_created(&mut self, now: Instant) {
        self.path = Path::DxgiPending;
        self.since = Some(now);
        self.gdi_changes = 0;
        self.dxgi_frames = 0;
    }

    /// DXGI 建不起来
    pub fn dxgi_create_failed(&mut self, now: Instant) {
        if self.path != Path::GdiFallback {
            self.path = Path::Gdi;
        }
        self.since = Some(now);
    }

    /// DXGI 需要重建（ACCESS_LOST 等）：立刻可以重建；重建前这一轮用 GDI
    pub fn dxgi_lost(&mut self) {
        self.path = Path::Gdi;
        self.since = None;
    }

    /// DXGI 给出了一次画面更新
    pub fn dxgi_frame(&mut self, now: Instant) -> Action {
        if self.path == Path::DxgiPending && self.counting(now) {
            self.dxgi_frames = self.dxgi_frames.saturating_add(1);
        }
        self.decide(now)
    }

    /// GDI / WGC 抓了一帧；`changed` = 画面有变化（GDI：与上一帧不同；WGC：有新帧。第一帧传 false）
    pub fn gdi_frame(&mut self, changed: bool, now: Instant) -> Action {
        if self.path == Path::DxgiPending && changed && self.counting(now) {
            self.gdi_changes = self.gdi_changes.saturating_add(1);
        }
        self.decide(now)
    }

    /// DXGI 建好 [`PENDING_MIN`] 之后才开始比（启动时 DXGI / WGC 都会吐几帧，不算数）
    fn counting(&self, now: Instant) -> bool {
        self.since.is_some_and(|t| now.saturating_duration_since(t) >= PENDING_MIN)
    }

    /// 比较 DXGI 与 GDI / WGC 看到的画面变化：
    /// - DXGI 给了至少 [`DXGI_FRAMES_TO_TRUST`] 次、且不少于另一边的一半 → 只用 DXGI；
    /// - 另一边看到至少 [`GDI_CHANGES_TO_GIVE_UP`] 次变化、DXGI 不到一半 → DXGI 不可用，[`FALLBACK_RETRY`] 后再试。
    ///   画面静止（两边都没有变化）时一直等，期间 GDI / WGC 出画面。
    fn decide(&mut self, now: Instant) -> Action {
        if self.path != Path::DxgiPending {
            return Action::None;
        }
        let (d, c) = (self.dxgi_frames, self.gdi_changes);
        if d >= DXGI_FRAMES_TO_TRUST && d.saturating_mul(2) >= c {
            self.path = Path::Dxgi;
            return Action::None;
        }
        if c >= GDI_CHANGES_TO_GIVE_UP && d.saturating_mul(2) < c {
            self.path = Path::GdiFallback;
            self.since = Some(now);
            self.gdi_changes = 0;
            self.dxgi_frames = 0;
            return Action::DropDxgi;
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn static_screen_never_gives_up_dxgi() {
        // 正常机器、画面静止：DXGI 一直超时，GDI 比对也一直相同 → 永远不判定 DXGI 不可用
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        assert!(p.should_try_dxgi(t0));
        p.dxgi_created(t0);
        assert_eq!(p.path(), Path::DxgiPending);
        assert!(p.path().uses_gdi(), "等首帧期间用 GDI / WGC 出画面，控制端不黑屏");
        for i in 0..600 {
            assert_eq!(p.gdi_frame(false, t0 + ms(33 * i)), Action::None);
        }
        assert_eq!(p.path(), Path::DxgiPending);
        // 用户一动，两边都看到变化、DXGI 跟得上 → 只用 DXGI
        let t1 = t0 + ms(20_000);
        for i in 0..DXGI_FRAMES_TO_TRUST as u64 {
            p.gdi_frame(true, t1 + ms(33 * i));
            p.dxgi_frame(t1 + ms(33 * i + 1));
        }
        assert_eq!(p.path(), Path::Dxgi);
        assert!(!p.path().uses_gdi());
        assert_eq!(p.path().label(), "DXGI");
        // 之后即使误调用也不会降级
        assert_eq!(p.gdi_frame(true, t1 + ms(5000)), Action::None);
        assert_eq!(p.path(), Path::Dxgi);
    }

    #[test]
    fn startup_burst_does_not_count() {
        // 2026-12-10 win188（没接显示器）：WGC 启动后 1 秒内 DXGI 吐了 5 帧，之后 0 帧 → 不能因此只用 DXGI（画面会冻住）
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_created(t0);
        for i in 0..6 {
            p.dxgi_frame(t0 + ms(150 * i));
            p.gdi_frame(true, t0 + ms(150 * i + 1));
        }
        assert_eq!(p.path(), Path::DxgiPending);
        // 之后只有 WGC 有新帧
        let mut act = Action::None;
        for i in 0..GDI_CHANGES_TO_GIVE_UP as u64 {
            act = p.gdi_frame(true, t0 + PENDING_MIN + ms(40 * i));
        }
        assert_eq!(act, Action::DropDxgi);
        assert_eq!(p.path(), Path::GdiFallback);
    }

    #[test]
    fn sparse_dxgi_frames_lose() {
        // DXGI 偶尔给一帧、WGC 一直有新帧：DXGI 不到一半 → 不可用
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_created(t0);
        let t1 = t0 + PENDING_MIN;
        p.dxgi_frame(t1);
        p.gdi_frame(true, t1 + ms(10));
        p.gdi_frame(true, t1 + ms(20));
        assert_eq!(p.path(), Path::DxgiPending, "1 帧对 2 次变化：还在一半以内，继续看");
        assert_eq!(p.gdi_frame(true, t1 + ms(30)), Action::DropDxgi);
    }

    #[test]
    fn changes_without_dxgi_frames_fall_back_and_retry() {
        // win188：画面在变（GDI 比对不同），DXGI 一帧不给
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_created(t0);
        // 没等够 PENDING_MIN 的变化不算
        for i in 1..=5 {
            assert_eq!(p.gdi_frame(true, t0 + ms(100 * i)), Action::None);
        }
        let mut act = Action::None;
        for i in 0..GDI_CHANGES_TO_GIVE_UP as u64 {
            act = p.gdi_frame(true, t0 + PENDING_MIN + ms(i));
        }
        assert_eq!(act, Action::DropDxgi);
        assert_eq!(p.path(), Path::GdiFallback);
        assert!(p.path().uses_gdi());
        let t1 = t0 + PENDING_MIN + ms(2);
        assert!(!p.should_try_dxgi(t1 + CREATE_RETRY));
        assert!(!p.should_try_dxgi(t1 + FALLBACK_RETRY - ms(1)));
        assert!(p.should_try_dxgi(t1 + FALLBACK_RETRY));
        // 重试：建好后重新比较
        p.dxgi_created(t1 + FALLBACK_RETRY);
        assert_eq!(p.path(), Path::DxgiPending);
    }

    #[test]
    fn create_failure_retries_every_two_seconds() {
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_create_failed(t0);
        assert_eq!(p.path(), Path::Gdi);
        assert!(!p.should_try_dxgi(t0 + ms(1999)));
        assert!(p.should_try_dxgi(t0 + CREATE_RETRY));
        // 降级后再重试建不起来，仍按 30 秒重试
        let mut q = CapturePolicy::new();
        q.dxgi_created(t0);
        for i in 0..GDI_CHANGES_TO_GIVE_UP as u64 {
            q.gdi_frame(true, t0 + PENDING_MIN + ms(i));
        }
        assert_eq!(q.path(), Path::GdiFallback);
        let t2 = t0 + PENDING_MIN + FALLBACK_RETRY + ms(10);
        q.dxgi_create_failed(t2);
        assert_eq!(q.path(), Path::GdiFallback);
        assert!(!q.should_try_dxgi(t2 + CREATE_RETRY));
    }

    #[test]
    fn access_lost_rebuilds_immediately() {
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_created(t0);
        p.dxgi_lost();
        assert_eq!(p.path(), Path::Gdi);
        assert!(p.should_try_dxgi(t0));
        p.dxgi_created(t0);
        assert_eq!(p.path(), Path::DxgiPending, "重建后同样要先比较，期间 GDI / WGC 顶上");
    }

    #[test]
    fn wgc_only_after_dxgi_given_up() {
        // 等 DXGI 首帧时只能用 GDI 比对（WGC 开着会让 DXGI 假装有帧）；判定不可用 / 建不起来后才用 WGC
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        assert!(p.path().uses_wgc(), "DXGI 还没建：可以用 WGC");
        p.dxgi_created(t0);
        assert!(!p.path().uses_wgc());
        for i in 0..GDI_CHANGES_TO_GIVE_UP as u64 {
            p.gdi_frame(true, t0 + PENDING_MIN + ms(33 * i));
        }
        assert_eq!(p.path(), Path::GdiFallback);
        assert!(p.path().uses_wgc());
        p.dxgi_created(t0 + ms(60_000));
        p.dxgi_frame(t0 + ms(60_000) + PENDING_MIN);
        assert!(!p.path().uses_wgc());
    }
}
