//! 被控端悬浮条的形态与位置（纯函数，不依赖 Tauri，单元测试见文末）。行为与 Electron 版
//! `src/main/overlay-logic.js`（0.1.10，提交 94634f2 / 4d0a33f）一致；窗口操作在 [`crate::overlay`] 里按这里的结果执行。
//!
//! 形态：
//! - Intro  刚开始被控 / 新会话接入 / 托盘点「显示提示条」：完整条显示 [`INTRO_MS`]，让本机用户看清是谁在控制
//! - Full   点一下小标签展开的完整条（可拖动、断开、隐藏），鼠标离开 [`LEAVE_MS`] 缩回
//! - Mini   平时的小标签「● 00:12:34」：默认在屏幕底部正中，半透明；鼠标经过不展开（不挡本机操作），点一下才展开，按住可拖动
//! - Hidden 用户点了「隐藏」：不显示，只靠托盘 / 菜单栏提示「远控中」
//!
//! 坐标单位：调用方传入的物理像素；尺寸常量是逻辑像素，按显示器缩放 `s` 换算。

/// 小标签「● 00:12:34」
pub const MINI_W: f64 = 132.0;
/// 多个会话时多一个数量角标
pub const MINI_W_MULTI: f64 = 160.0;
pub const MINI_H: f64 = 28.0;
/// 完整条量不出宽度时的兜底宽度
pub const FULL_W: f64 = 520.0;
pub const FULL_MIN_W: f64 = 240.0;
pub const FULL_MAX_W: f64 = 760.0;
/// 完整条 34 + 上下各 4 留白
pub const FULL_H: f64 = 42.0;
pub const TOP_GAP: f64 = 4.0;
pub const INTRO_MS: u64 = 3000;
pub const LEAVE_MS: u64 = 1500;
/// 拖到离屏幕左/右边缘这么近就贴边
pub const SNAP_PX: f64 = 40.0;
/// 默认位置：屏幕底部正中（任务栏 / Dock 上方），小标签下边离工作区下边缘这么远。
/// 以前放顶部偏右，总挡住浏览器的标签页和地址栏
pub const BOTTOM_GAP: f64 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Intro,
    Full,
    Mini,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub mode: Mode,
    pub intro_until: u64,
    pub hover_since: u64,
    pub leave_since: u64,
    /// Intro / Full 结束后回到 Hidden 而不是 Mini（用户隐藏过）
    pub stay_hidden: bool,
}

pub fn initial_state(now: u64) -> State {
    State { mode: Mode::Intro, intro_until: now + INTRO_MS, hover_since: 0, leave_since: 0, stay_hidden: false }
}

/// 新会话接入：不管是否隐藏都重新完整显示 3 秒，之后回到原来的状态
pub fn on_new_session(st: State, now: u64) -> State {
    State { mode: Mode::Intro, intro_until: now + INTRO_MS, hover_since: 0, leave_since: 0, ..st }
}

/// 用户点「隐藏」：本次远控期间不再显示（新会话接入时仍完整显示 3 秒）
pub fn hide(st: State) -> State {
    State { mode: Mode::Hidden, hover_since: 0, leave_since: 0, stay_hidden: true, ..st }
}

/// 点小标签：展开成完整条（隐藏状态下不处理）
pub fn expand(st: State) -> State {
    match st.mode {
        Mode::Mini => State { mode: Mode::Full, hover_since: 0, leave_since: 0, ..st },
        _ => st,
    }
}

/// 托盘 / 菜单栏点「显示提示条」：完整显示 3 秒方便找到，之后缩成小标签
pub fn show(now: u64) -> State {
    initial_state(now)
}

/// 定时轮询一次：`inside` = 鼠标是否在悬浮条窗口内
pub fn tick(st: State, now: u64, inside: bool) -> State {
    let back = if st.stay_hidden { Mode::Hidden } else { Mode::Mini };
    match st.mode {
        Mode::Intro => {
            if now < st.intro_until {
                st
            } else if inside {
                State { mode: Mode::Full, leave_since: 0, ..st }
            } else {
                State { mode: back, hover_since: 0, leave_since: 0, ..st }
            }
        }
        // 鼠标经过只是变不透明（hover_since 记下），不展开；展开靠点击（[`expand`]）
        Mode::Mini => {
            if !inside {
                State { hover_since: 0, ..st }
            } else if st.hover_since == 0 {
                State { hover_since: now.max(1), ..st }
            } else {
                st
            }
        }
        Mode::Full => {
            if inside {
                State { leave_since: 0, ..st }
            } else if st.leave_since == 0 {
                State { leave_since: now.max(1), ..st }
            } else if now.saturating_sub(st.leave_since) >= LEAVE_MS {
                State { mode: back, hover_since: 0, leave_since: 0, ..st }
            } else {
                st
            }
        }
        Mode::Hidden => st,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub visible: bool,
    pub expanded: bool,
    /// 小标签未悬停时半透明
    pub dim: bool,
    /// 隐藏时为 true；小标签要能点击展开、按住拖动，不再点击穿透（只占 96×22）
    pub click_through: bool,
}

pub fn view(st: &State) -> View {
    match st.mode {
        Mode::Hidden => View { visible: false, expanded: false, dim: false, click_through: true },
        Mode::Mini => View { visible: true, expanded: false, dim: st.hover_since == 0, click_through: false },
        _ => View { visible: true, expanded: true, dim: false, click_through: false },
    }
}

// ---------------------------------------------------------------- 位置

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Center,
}

/// 锚点：cx 是小标签的水平中心，side 为 Left/Right 表示贴边（物理像素）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    pub cx: f64,
    pub y: f64,
    pub side: Side,
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    v.min(hi).max(lo)
}

pub fn default_anchor(wa: Rect, s: f64) -> Anchor {
    let y = (wa.y + wa.h - (MINI_H + BOTTOM_GAP) * s).max(wa.y);
    Anchor { cx: (wa.x + wa.w / 2.0).round(), y: y.round(), side: Side::Center }
}

pub fn mini_width(count: usize) -> f64 {
    if count > 1 {
        MINI_W_MULTI
    } else {
        MINI_W
    }
}

/// 完整条宽度（逻辑像素）：页面量出的宽度 + 留白，夹在上下限之间
pub fn full_width(measured: Option<f64>, wa_w_logical: f64) -> f64 {
    let w = match measured {
        Some(m) if m > 0.0 => m.ceil() + TOP_GAP * 2.0 + 2.0,
        _ => FULL_W,
    };
    clamp(w.min(FULL_MAX_W).min(wa_w_logical), FULL_MIN_W.min(wa_w_logical), FULL_MAX_W)
}

/// 展开方向：贴边时靠边；否则小标签在屏幕右三分之一往左展开、左三分之一往右展开、中间居中
pub fn expand_align(a: &Anchor, wa: Rect) -> Side {
    if a.side != Side::Center {
        return a.side;
    }
    let rel = (a.cx - wa.x) / wa.w;
    if rel > 2.0 / 3.0 {
        Side::Right
    } else if rel < 1.0 / 3.0 {
        Side::Left
    } else {
        Side::Center
    }
}

/// 按锚点算窗口位置（物理像素；width/height 已按缩放换算）
pub fn bounds_for(a: &Anchor, wa: Rect, width: f64, height: f64, s: f64) -> Rect {
    let width = width.min(wa.w);
    let height = height.min(wa.h);
    let x = match (a.side, expand_align(a, wa)) {
        (Side::Left, _) => wa.x,
        (Side::Right, _) => wa.x + wa.w - width,
        (_, Side::Right) => a.cx + MINI_W * s / 2.0 - width,
        (_, Side::Left) => a.cx - MINI_W * s / 2.0,
        _ => a.cx - width / 2.0,
    };
    let x = clamp(x.round(), wa.x, wa.x + wa.w - width);
    // 小标签在屏幕下半部分时，完整条和小标签下边对齐往上展开（不压到任务栏 / Dock 上）
    let y = if a.y - wa.y > wa.h / 2.0 { a.y + MINI_H * s - height } else { a.y };
    let y = clamp(y.round(), wa.y, wa.y + wa.h - height);
    Rect { x, y, w: width, h: height }
}

/// 拖动停下后：窗口位置换算成锚点；离左/右边缘 SNAP_PX 以内就贴边；锚点限制在这块屏幕里
pub fn anchor_from_bounds(b: Rect, wa: Rect, expanded: bool, s: f64) -> Anchor {
    let side = if b.x - wa.x <= SNAP_PX * s {
        Side::Left
    } else if wa.x + wa.w - (b.x + b.w) <= SNAP_PX * s {
        Side::Right
    } else {
        Side::Center
    };
    let half = MINI_W * s / 2.0;
    let cx = if !expanded {
        b.x + b.w / 2.0
    } else {
        let rel = (b.x + b.w / 2.0 - wa.x) / wa.w;
        if rel > 2.0 / 3.0 {
            b.x + b.w - half
        } else if rel < 1.0 / 3.0 {
            b.x + half
        } else {
            b.x + b.w / 2.0
        }
    };
    let lim = half.min(wa.w / 2.0);
    let cx = clamp(cx, wa.x + lim, wa.x + wa.w - lim);
    // 完整条在屏幕下半部分拖动：小标签和它下边对齐（与 bounds_for 相反）
    let y = if expanded && b.y - wa.y > wa.h / 2.0 { b.y + b.h - MINI_H * s } else { b.y };
    let y = clamp(y, wa.y, wa.y.max(wa.y + wa.h - MINI_H * s));
    Anchor { cx: cx.round(), y: y.round(), side }
}

/// 存到 `<userData>/overlay-pos.json` 的位置：锚点 + 当时所在显示器的范围（换了显示器 / 分辨率就作废）。
/// `v` 是位置版本：默认位置从顶部改到底部后 +1，老版本的存档（含旧默认位置）作废、回到新默认位置
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Saved {
    pub v: u32,
    pub cx: f64,
    pub y: f64,
    pub side: Side,
    pub display: [f64; 4],
}

/// 位置版本：改默认位置 / 锚点算法时 +1
pub const SAVED_V: u32 = 2;

pub fn to_saved(a: &Anchor, display: Rect) -> Saved {
    Saved { v: SAVED_V, cx: a.cx.round(), y: a.y.round(), side: a.side, display: [display.x, display.y, display.w, display.h] }
}

/// 下次会话恢复位置：找范围完全相同的显示器，且位置仍在它里面才沿用；否则用主显示器的默认位置。
/// `displays` 为 (显示器范围, 工作区, 缩放)，第一个是主显示器。返回 (锚点, 是否沿用, 显示器下标)
pub fn restore_anchor(saved: Option<&Saved>, displays: &[(Rect, Rect, f64)]) -> Option<(Anchor, bool, usize)> {
    if let Some(s) = saved.filter(|s| s.cx.is_finite() && s.y.is_finite() && s.display.iter().all(|v| v.is_finite())) {
        let hit = displays.iter().position(|(b, _, _)| s.v == SAVED_V && [b.x, b.y, b.w, b.h] == s.display && b.contains(s.cx, s.y));
        if let Some(i) = hit {
            return Some((Anchor { cx: s.cx, y: s.y, side: s.side }, true, i));
        }
    }
    let (_, wa, sc) = displays.first()?;
    Some((default_anchor(*wa, *sc), false, 0))
}

/// 右键提示条的菜单项（与 Electron 版 overlay-logic.contextMenuItems 一致）
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    /// 隐藏提示条（仍走 [`crate::overlay::OverlayMgr::hide`]：远程输入刚发生时拒绝，控制端不能借右键替本机用户隐藏）
    Hide,
    /// 断开某个会话（connId）或全部（"all"）
    Disconnect(String),
}

/// 菜单项 id 的前缀（app.on_menu_event 里按它分派）
pub const MENU_PREFIX: &str = "ovm:";

impl MenuAction {
    pub fn id(&self) -> String {
        match self {
            MenuAction::Hide => format!("{MENU_PREFIX}hide"),
            MenuAction::Disconnect(t) => format!("{MENU_PREFIX}disconnect:{t}"),
        }
    }

    pub fn parse(id: &str) -> Option<MenuAction> {
        let rest = id.strip_prefix(MENU_PREFIX)?;
        if rest == "hide" {
            return Some(MenuAction::Hide);
        }
        let t = rest.strip_prefix("disconnect:")?;
        (!t.is_empty()).then(|| MenuAction::Disconnect(t.to_string()))
    }
}

/// 右键菜单：
/// - 托盘图标不在时不给「隐藏」：隐藏后本机用户得能从托盘找回来
/// - 当前展开的会话有 connId 才给「断开此远程控制」
/// - 同时有多个会话才给「全部断开」
pub fn context_menu_items(can_hide: bool, conn_id: Option<&str>, session_count: usize) -> Vec<(MenuAction, &'static str)> {
    let mut items = vec![];
    if can_hide {
        items.push((MenuAction::Hide, "隐藏提示条（本次远控期间）"));
    }
    if let Some(c) = conn_id.filter(|c| !c.is_empty()) {
        items.push((MenuAction::Disconnect(c.to_string()), "断开此远程控制"));
    }
    if session_count > 1 {
        items.push((MenuAction::Disconnect("all".into()), "全部断开"));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    const WA: Rect = Rect { x: 0.0, y: 25.0, w: 1920.0, h: 1055.0 };

    #[test]
    fn intro_then_mini_then_click_expands() {
        let st = initial_state(1000);
        assert_eq!(view(&st), View { visible: true, expanded: true, dim: false, click_through: false });
        let st = tick(st, 3999, false);
        assert_eq!(st.mode, Mode::Intro);
        let st = tick(st, 4000, false);
        assert_eq!(st.mode, Mode::Mini);
        let v = view(&st);
        assert!(v.visible && !v.expanded && v.dim && !v.click_through, "小标签半透明、可点击");
        // 鼠标停多久都不展开，只是不透明
        let st = tick(st, 4100, true);
        let st = tick(st, 60_000, true);
        assert_eq!(st.mode, Mode::Mini);
        assert!(!view(&st).dim, "鼠标在上面时不透明");
        // 点一下展开
        let st = expand(st);
        assert_eq!(st.mode, Mode::Full);
        let st = tick(st, 60_100, true);
        assert_eq!(st.mode, Mode::Full);
        // 离开 1.5 秒缩回
        let st = tick(st, 61_000, false);
        let st = tick(st, 62_499, false);
        assert_eq!(st.mode, Mode::Full);
        let st = tick(st, 62_500, false);
        assert_eq!(st.mode, Mode::Mini);
        // 隐藏时点击无效
        assert_eq!(expand(hide(st)).mode, Mode::Hidden);
    }

    #[test]
    fn intro_with_mouse_inside_stays_full() {
        let st = tick(initial_state(0), INTRO_MS, true);
        assert_eq!(st.mode, Mode::Full);
    }

    #[test]
    fn hide_and_new_session_and_show() {
        let st = tick(initial_state(0), INTRO_MS, false);
        let st = hide(st);
        assert_eq!(st.mode, Mode::Hidden);
        assert!(!view(&st).visible);
        assert_eq!(tick(st, 99_999, true).mode, Mode::Hidden);
        // 新会话：完整显示 3 秒后回到隐藏
        let st = on_new_session(st, 10_000);
        assert_eq!(st.mode, Mode::Intro);
        let st = tick(st, 13_000, false);
        assert_eq!(st.mode, Mode::Hidden);
        // 托盘「显示提示条」：3 秒后缩成小标签
        let st = show(20_000);
        assert_eq!(tick(st, 23_000, false).mode, Mode::Mini);
    }

    #[test]
    fn default_position_is_bottom_center() {
        // WA：y 25..1080（顶部菜单栏 25），底部无任务栏
        let a = default_anchor(WA, 1.0);
        assert_eq!(a.cx, 960.0);
        assert_eq!(a.y, 1080.0 - MINI_H - 6.0);
        let b = bounds_for(&a, WA, MINI_W, MINI_H, 1.0);
        assert_eq!(b, Rect { x: 960.0 - MINI_W / 2.0, y: 1080.0 - MINI_H - 6.0, w: MINI_W, h: MINI_H });
        // 完整条居中、和小标签下边对齐往上展开
        assert_eq!(expand_align(&a, WA), Side::Center);
        let f = bounds_for(&a, WA, 520.0, FULL_H, 1.0);
        assert_eq!(f, Rect { x: 700.0, y: 1080.0 - MINI_H - 6.0 + MINI_H - FULL_H, w: 520.0, h: FULL_H });
        // 拖动完整条后换算回来的锚点不变
        assert_eq!(anchor_from_bounds(f, WA, true, 1.0), a);
        // 2 倍缩放
        let wa2 = Rect { x: 0.0, y: 50.0, w: 3840.0, h: 2110.0 };
        let a2 = default_anchor(wa2, 2.0);
        let b2 = bounds_for(&a2, wa2, MINI_W * 2.0, MINI_H * 2.0, 2.0);
        assert_eq!((b2.x, b2.y, b2.w, b2.h), (wa2.x + wa2.w / 2.0 - MINI_W, wa2.y + wa2.h - MINI_H * 2.0 - 12.0, MINI_W * 2.0, MINI_H * 2.0));
        // 屏幕上半部分：完整条从小标签上边往下展开（与以前一样）
        let top = Anchor { cx: 960.0, y: 29.0, side: Side::Center };
        assert_eq!(bounds_for(&top, WA, 520.0, FULL_H, 1.0).y, 29.0);
    }

    #[test]
    fn full_width_bounds() {
        assert_eq!(full_width(None, 1920.0), FULL_W);
        assert_eq!(full_width(Some(300.0), 1920.0), 310.0);
        assert_eq!(full_width(Some(100.0), 1920.0), FULL_MIN_W);
        assert_eq!(full_width(Some(2000.0), 1920.0), FULL_MAX_W);
        assert_eq!(full_width(Some(500.0), 400.0), 400.0);
    }

    #[test]
    fn context_menu_items_like_electron() {
        let labels = |v: Vec<(MenuAction, &str)>| v.into_iter().map(|(_, l)| l.to_string()).collect::<Vec<_>>();
        assert_eq!(labels(context_menu_items(true, Some("c1"), 1)), ["隐藏提示条（本次远控期间）", "断开此远程控制"]);
        assert_eq!(labels(context_menu_items(false, Some("c1"), 1)), ["断开此远程控制"], "没有托盘不给隐藏");
        assert_eq!(labels(context_menu_items(true, None, 1)), ["隐藏提示条（本次远控期间）"]);
        assert_eq!(labels(context_menu_items(true, Some(""), 1)), ["隐藏提示条（本次远控期间）"], "空 connId 不给断开");
        let v = context_menu_items(true, Some("c2"), 2);
        assert_eq!(v[1].0, MenuAction::Disconnect("c2".into()));
        assert_eq!(v[2], (MenuAction::Disconnect("all".into()), "全部断开"));
        assert!(context_menu_items(false, None, 1).is_empty());
        // id 往返
        for (a, _) in v {
            assert_eq!(MenuAction::parse(&a.id()), Some(a));
        }
        assert_eq!(MenuAction::parse("tray-quit"), None);
        assert_eq!(MenuAction::parse("ovm:disconnect:"), None);
        assert_eq!(MenuAction::parse("ovm:other"), None);
    }

    #[test]
    fn drag_snaps_and_restores() {
        let a = anchor_from_bounds(Rect { x: 10.0, y: 300.0, w: 96.0, h: 22.0 }, WA, false, 1.0);
        assert_eq!(a.side, Side::Left);
        assert_eq!(bounds_for(&a, WA, 520.0, FULL_H, 1.0).x, 0.0, "贴左边从左边缘展开");
        let a = anchor_from_bounds(Rect { x: 1900.0, y: 0.0, w: 96.0, h: 22.0 }, WA, false, 1.0);
        assert_eq!(a.side, Side::Right);
        assert_eq!(a.y, 25.0, "不越出工作区");
        let mid = anchor_from_bounds(Rect { x: 700.0, y: 400.0, w: 520.0, h: 42.0 }, WA, true, 1.0);
        assert_eq!((mid.side, mid.cx), (Side::Center, 960.0));
        let disp = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let saved = to_saved(&mid, disp);
        let ds = [(disp, WA, 1.0)];
        assert_eq!(restore_anchor(Some(&saved), &ds), Some((mid, true, 0)));
        // 显示器范围变了：回到默认位置
        let ds2 = [(Rect { w: 2560.0, h: 1440.0, ..disp }, Rect { w: 2560.0, h: 1415.0, ..WA }, 1.0)];
        let (a, restored, _) = restore_anchor(Some(&saved), &ds2).unwrap();
        assert!(!restored);
        assert_eq!(a, default_anchor(ds2[0].1, 1.0));
        assert_eq!(restore_anchor(None, &[]), None);
        // 序列化格式
        let j = serde_json::to_string(&saved).unwrap();
        assert!(j.contains("\"side\":\"center\""), "{j}");
        assert!(j.contains("\"v\":2"), "{j}");
        assert_eq!(serde_json::from_str::<Saved>(&j).unwrap(), saved);
        // 旧版本存档（v1，顶部默认位置）：作废，回到新默认位置
        let old = serde_json::json!({"v":1,"cx":960.0,"y":29.0,"side":"center","display":[0.0,0.0,1920.0,1080.0]});
        let old: Saved = serde_json::from_value(old).unwrap();
        let (a, restored, _) = restore_anchor(Some(&old), &ds).unwrap();
        assert!(!restored, "旧存档应作废");
        assert_eq!(a, default_anchor(ds[0].1, 1.0));
    }
}
