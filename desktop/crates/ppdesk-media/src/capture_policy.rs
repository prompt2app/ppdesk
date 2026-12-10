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

    /// DXGI 给出了一次画面更新：攒够 [`DXGI_FRAMES_TO_TRUST`] 次才只用 DXGI
    pub fn dxgi_frame(&mut self) {
        self.dxgi_frames = self.dxgi_frames.saturating_add(1);
        if self.path == Path::DxgiPending && self.dxgi_frames >= DXGI_FRAMES_TO_TRUST {
            self.path = Path::Dxgi;
            self.gdi_changes = 0;
        }
    }

    /// GDI 抓了一帧；`changed` = 与上一帧 GDI 画面不同（第一帧传 false）
    pub fn gdi_frame(&mut self, changed: bool, now: Instant) -> Action {
        if self.path != Path::DxgiPending || !changed {
            return Action::None;
        }
        self.gdi_changes += 1;
        let waited = self.since.is_some_and(|t| now.saturating_duration_since(t) >= PENDING_MIN);
        if self.gdi_changes >= GDI_CHANGES_TO_GIVE_UP && waited {
            self.path = Path::GdiFallback;
            self.since = Some(now);
            self.gdi_changes = 0;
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

    fn trust(p: &mut CapturePolicy) {
        for _ in 0..DXGI_FRAMES_TO_TRUST {
            p.dxgi_frame();
        }
    }

    #[test]
    fn few_dxgi_frames_do_not_win() {
        // win188：WGC 启动时 DXGI 吐了 2 帧，之后再也不给；画面在变 → 仍判定 DXGI 不可用，不能冻住
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_created(t0);
        p.dxgi_frame();
        p.dxgi_frame();
        assert_eq!(p.path(), Path::DxgiPending);
        assert!(p.path().uses_gdi());
        for i in 0..GDI_CHANGES_TO_GIVE_UP as u64 {
            p.gdi_frame(true, t0 + PENDING_MIN + ms(i));
        }
        assert_eq!(p.path(), Path::GdiFallback);
    }

    #[test]
    fn static_screen_never_gives_up_dxgi() {
        // 正常机器、画面静止：DXGI 一直超时，GDI 比对也一直相同 → 永远不判定 DXGI 不可用
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        assert!(p.should_try_dxgi(t0));
        p.dxgi_created(t0);
        assert_eq!(p.path(), Path::DxgiPending);
        assert!(p.path().uses_gdi(), "等首帧期间用 GDI 出画面，控制端不黑屏");
        for i in 0..600 {
            assert_eq!(p.gdi_frame(false, t0 + ms(33 * i)), Action::None);
        }
        assert_eq!(p.path(), Path::DxgiPending);
        // 用户一动，DXGI 连续给出画面 → 只用 DXGI
        trust(&mut p);
        assert_eq!(p.path(), Path::Dxgi);
        assert!(!p.path().uses_gdi());
        assert_eq!(p.path().label(), "DXGI");
    }

    #[test]
    fn dxgi_frame_soon_after_changes_wins() {
        // 画面开始变化，DXGI 在判定前给出画面
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_created(t0);
        assert_eq!(p.gdi_frame(true, t0 + ms(100)), Action::None);
        assert_eq!(p.gdi_frame(true, t0 + ms(200)), Action::None);
        trust(&mut p);
        assert_eq!(p.path(), Path::Dxgi);
        // 之后 GDI 不再被调用；即使误调用也不会降级
        assert_eq!(p.gdi_frame(true, t0 + ms(5000)), Action::None);
        assert_eq!(p.path(), Path::Dxgi);
    }

    #[test]
    fn changes_without_dxgi_frames_fall_back_and_retry() {
        // win188：画面在变（GDI 比对不同），DXGI 一帧不给
        let t0 = Instant::now();
        let mut p = CapturePolicy::new();
        p.dxgi_created(t0);
        // 变化够多但还没等够 PENDING_MIN：不降级
        for i in 1..=5 {
            assert_eq!(p.gdi_frame(true, t0 + ms(100 * i)), Action::None);
        }
        assert_eq!(p.gdi_frame(true, t0 + PENDING_MIN), Action::DropDxgi);
        assert_eq!(p.path(), Path::GdiFallback);
        assert!(p.path().uses_gdi());
        let t1 = t0 + PENDING_MIN;
        assert!(!p.should_try_dxgi(t1 + CREATE_RETRY));
        assert!(!p.should_try_dxgi(t1 + FALLBACK_RETRY - ms(1)));
        assert!(p.should_try_dxgi(t1 + FALLBACK_RETRY));
        // 重试：建好后重新进入等待首帧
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
        trust(&mut p);
        p.dxgi_lost();
        assert_eq!(p.path(), Path::Gdi);
        assert!(p.should_try_dxgi(t0));
        p.dxgi_created(t0);
        assert_eq!(p.path(), Path::DxgiPending, "重建后同样要等首帧，期间 GDI 顶上");
    }
}
