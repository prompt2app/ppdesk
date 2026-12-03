//! 被控端光标的位置与形状（SPEC-RS §18.9）。
//!
//! 抓屏不再把光标画进画面（SCK `showsCursor = false`，DXGI / GDI 不合成），控制端用本机系统光标当「对方的指针」：
//! 被控端每 16ms 取一次光标位置和形状，经 ctrl 通道的 `{t:'cur', x, y, s?}` 发过去（字段与 Electron 版 host.js 相同），
//! 控制端按 `s` 设置 CSS cursor。形状名与 `src/renderer/common/rtc-common.js` 的 CURSOR_CSS 键一致。
//!
//! - Windows：`GetCursorInfo`（任意线程可用）取位置和句柄，句柄与 `LoadCursor(IDC_*)` 比对得到形状名
//!   （与 `src/main/cursor-shape.js` 同一张表，每 3 秒刷新一次句柄），没有 `CURSOR_SHOWING` 时为 `none`。
//! - mac：位置用 `CGEventGetLocation(CGEventCreate(NULL))`（任意线程可用，全局逻辑点）；形状用
//!   `NSCursor.currentSystemCursor` 与标准光标的热点、尺寸、图像比对，认不出按 `arrow`。
//! - 测试画面（fake）：位置跟随注入的鼠标移动（[`fake_move`]），形状按模拟窗口区域给出（[`fake_shape`]）。

use crate::{DisplayInfo, Rect};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// 控制端认识的形状名（rtc-common.js CURSOR_CSS 的键）
pub const SHAPES: &[&str] = &[
    "arrow",
    "text",
    "vtext",
    "hand",
    "wait",
    "progress",
    "crosshair",
    "move",
    "ew-resize",
    "ns-resize",
    "nwse-resize",
    "nesw-resize",
    "not-allowed",
    "help",
    "none",
];

/// 一次采样：`pos` 为相对当前显示器的位置（0..1，光标不在这块显示器上为 None），`shape` 取不到时为 None
#[derive(Clone, Debug, PartialEq)]
pub struct CursorSample {
    pub pos: Option<(f64, f64)>,
    pub shape: Option<&'static str>,
}

/// 显示器坐标 → 相对位置（0..1）；不在显示器矩形内返回 None
pub fn relative(b: &Rect, x: f64, y: f64) -> Option<(f64, f64)> {
    if b.width <= 0.0 || b.height <= 0.0 || x < b.x || y < b.y || x >= b.x + b.width || y >= b.y + b.height {
        return None;
    }
    Some(((x - b.x) / b.width, (y - b.y) / b.height))
}

/// 光标采样器（每个被控会话一个，在 ppdesk-cursor 线程里用）
pub struct CursorProbe {
    tick: u32,
    #[cfg(target_os = "macos")]
    last_shape: Option<&'static str>,
    #[cfg(windows)]
    win: win::Probe,
    #[cfg(target_os = "macos")]
    mac: mac::Probe,
}

impl Default for CursorProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorProbe {
    pub fn new() -> CursorProbe {
        CursorProbe {
            tick: 0,
            #[cfg(target_os = "macos")]
            last_shape: None,
            #[cfg(windows)]
            win: win::Probe::default(),
            #[cfg(target_os = "macos")]
            mac: mac::Probe::default(),
        }
    }

    /// 取一次位置和形状。mac 的形状比对稍贵，每 3 次（约 50ms）取一次，其间沿用上次的结果
    pub fn sample(&mut self, d: &DisplayInfo) -> CursorSample {
        self.tick = self.tick.wrapping_add(1);
        if d.fake {
            return fake_sample(d);
        }
        #[cfg(windows)]
        {
            self.win.sample(d, self.tick)
        }
        #[cfg(target_os = "macos")]
        {
            let pos = mac::position().and_then(|(x, y)| relative(&d.bounds, x, y));
            if self.tick % 3 == 1 || self.last_shape.is_none() {
                if let Some(s) = self.mac.shape() {
                    self.last_shape = Some(s);
                }
            }
            CursorSample { pos, shape: self.last_shape }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            CursorSample { pos: None, shape: None }
        }
    }
}

// ------------------------------------------------------------------ 测试画面

struct Fake {
    display: String,
    x: f64,
    y: f64,
}

static FAKE: Mutex<Option<Fake>> = Mutex::new(None);
static FAKE_IN_FRAME: AtomicBool = AtomicBool::new(false);
static FAKE_PROBE: AtomicBool = AtomicBool::new(false);

/// 测试画面：注入的鼠标移动（FakeInput 不动真实光标，由会话把相对坐标记到这里）
pub fn fake_move(display_id: &str, x: f64, y: f64) {
    *FAKE.lock().unwrap_or_else(|p| p.into_inner()) = Some(Fake { display: display_id.to_string(), x, y });
}

/// 测试画面里是否把光标画进画面（`PPDESK_FAKE_SCREEN_MODE=cursor`，覆盖 cur-caps inFrame:true 的分支）
pub fn set_fake_in_frame(v: bool) {
    FAKE_IN_FRAME.store(v, Ordering::SeqCst);
}

pub fn fake_in_frame() -> bool {
    FAKE_IN_FRAME.load(Ordering::SeqCst)
}

/// 测试画面里画延迟探针块（`PPDESK_FAKE_SCREEN_MODE=probe`，与 test/latency/probe.ps1 同样的规则）
pub fn set_fake_probe(v: bool) {
    FAKE_PROBE.store(v, Ordering::SeqCst);
}

pub fn fake_probe() -> bool {
    FAKE_PROBE.load(Ordering::SeqCst)
}

/// 测试画面里模拟的一个窗口（相对坐标 0.25..0.75），与 Electron 版假桌面同样的规则：
/// 标题栏（顶部 0.06）为 `move`，窗口内为 `text`，其它为 `arrow`
pub fn fake_shape(x: f64, y: f64) -> &'static str {
    let inside = (0.25..=0.75).contains(&x) && (0.25..=0.75).contains(&y);
    if !inside {
        "arrow"
    } else if y <= 0.31 {
        "move"
    } else {
        "text"
    }
}

/// 测试画面上光标当前的相对位置（还没移动过时在画面中央）
pub fn fake_position(display_id: &str) -> Option<(f64, f64)> {
    match FAKE.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        Some(f) if f.display == display_id => Some((f.x, f.y)),
        Some(_) => None,
        None => Some((0.5, 0.5)),
    }
}

fn fake_sample(d: &DisplayInfo) -> CursorSample {
    let pos = fake_position(&d.id);
    CursorSample { pos, shape: Some(pos.map(|(x, y)| fake_shape(x, y)).unwrap_or("arrow")) }
}

// ------------------------------------------------------------------ Windows

#[cfg(windows)]
mod win {
    use super::{relative, CursorSample};
    use crate::DisplayInfo;
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR};

    /// IDC_* → 形状名（与 src/main/cursor-shape.js 相同）
    const IDS: [(u16, &str); 14] = [
        (32512, "arrow"),
        (32513, "text"),
        (32514, "wait"),
        (32515, "crosshair"),
        (32516, "arrow"),
        (32642, "nwse-resize"),
        (32643, "nesw-resize"),
        (32644, "ew-resize"),
        (32645, "ns-resize"),
        (32646, "move"),
        (32648, "not-allowed"),
        (32649, "hand"),
        (32650, "progress"),
        (32651, "help"),
    ];

    #[derive(Default)]
    pub struct Probe {
        handles: Vec<(isize, &'static str)>,
    }

    impl Probe {
        fn refresh(&mut self) {
            self.handles.clear();
            for (id, name) in IDS {
                // SAFETY: 加载系统共享光标（MAKEINTRESOURCE），返回的句柄不需要释放
                if let Ok(h) = unsafe { LoadCursorW(None, PCWSTR(id as usize as *const u16)) } {
                    self.handles.push((h.0 as isize, name));
                }
            }
        }

        pub fn sample(&mut self, d: &DisplayInfo, tick: u32) -> CursorSample {
            // 每 3 秒左右重新取一次系统光标句柄（用户换了指针方案时句柄会变）
            if self.handles.is_empty() || tick.is_multiple_of(190) {
                self.refresh();
            }
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            // SAFETY: ci.cbSize 已设置
            if unsafe { GetCursorInfo(&mut ci) }.is_err() {
                return CursorSample { pos: None, shape: None };
            }
            let pos = relative(&d.bounds, ci.ptScreenPos.x as f64, ci.ptScreenPos.y as f64);
            let shape = if ci.flags.0 & CURSOR_SHOWING.0 == 0 {
                "none"
            } else {
                let h: HCURSOR = ci.hCursor;
                self.handles.iter().find(|(x, _)| *x == h.0 as isize).map(|(_, n)| *n).unwrap_or("arrow")
            };
            CursorSample { pos, shape: Some(shape) }
        }
    }
}

// ------------------------------------------------------------------ mac

// 老的调整大小光标与 currentSystemCursor 在新系统上标为过时，但最低支持 macOS 12.3，仍要用它们
#[cfg(target_os = "macos")]
#[allow(deprecated)]
mod mac {
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::{msg_send, ClassType};
    use objc2_app_kit::{NSCursor, NSCursorFrameResizeDirections, NSCursorFrameResizePosition};
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *mut c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    /// 光标的全局位置（逻辑点，左上角为原点，与 CGDisplayBounds 同一坐标系）；任意线程可调用
    pub fn position() -> Option<(f64, f64)> {
        // SAFETY: CGEventCreate(NULL) 返回 +1 的事件（可能为空），用完 CFRelease
        unsafe {
            let e = CGEventCreate(std::ptr::null_mut());
            if e.is_null() {
                return None;
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            Some((p.x, p.y))
        }
    }

    /// 调用 NSCursor 的无参类方法（返回 nil 时为 None）
    fn class_cursor(sel: &str) -> Option<Retained<NSCursor>> {
        let sel = objc2::runtime::Sel::register(&std::ffi::CString::new(sel).ok()?);
        // SAFETY: 只用于上面列出的、返回 NSCursor* 的无参类方法
        unsafe { msg_send![NSCursor::class(), performSelector: sel] }
    }

    /// 光标的特征：热点、图像尺寸（点），以及图像 TIFF 数据的摘要
    #[derive(Clone, Copy, PartialEq, Debug)]
    struct Sig {
        hx: f64,
        hy: f64,
        w: f64,
        h: f64,
        img: u64,
    }

    fn sig(c: &NSCursor) -> Sig {
        use std::hash::{Hash, Hasher};
        let hs = c.hotSpot();
        let image = c.image();
        let size = image.size();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        if let Some(d) = image.TIFFRepresentation() {
            d.to_vec().hash(&mut hasher);
        }
        Sig { hx: hs.x, hy: hs.y, w: size.width, h: size.height, img: hasher.finish() }
    }

    /// 调试：打印标准光标的特征和当前系统光标认出的形状（examples/cursor.rs）
    pub fn dump() {
        let mut p = Probe::default();
        autoreleasepool(|_| p.build());
        for (s, n) in &p.table {
            println!("{n:12} hot=({},{}) size={}x{} img={:016x}", s.hx, s.hy, s.w, s.h, s.img);
        }
        let cur = autoreleasepool(|_| class_cursor("currentSystemCursor").map(|c| sig(&c)));
        println!("current {:?} → {:?}", cur, p.shape());
    }

    #[derive(Default)]
    pub struct Probe {
        table: Vec<(Sig, &'static str)>,
        failed: bool,
    }

    impl Probe {
        fn build(&mut self) {
            // 用 msg_send 取（返回 Option）：没有 NSApplication 的进程里这些类方法可能返回 nil，生成的绑定遇到 nil 会 panic
            let list: [(&str, &'static str); 13] = [
                ("arrowCursor", "arrow"),
                ("IBeamCursor", "text"),
                ("IBeamCursorForVerticalLayout", "vtext"),
                ("pointingHandCursor", "hand"),
                ("crosshairCursor", "crosshair"),
                ("closedHandCursor", "move"),
                ("openHandCursor", "move"),
                ("resizeLeftRightCursor", "ew-resize"),
                ("resizeLeftCursor", "ew-resize"),
                ("resizeRightCursor", "ew-resize"),
                ("resizeUpDownCursor", "ns-resize"),
                ("resizeUpCursor", "ns-resize"),
                ("operationNotAllowedCursor", "not-allowed"),
            ];
            for (sel, name) in list {
                if let Some(c) = class_cursor(sel) {
                    self.table.push((sig(&c), name));
                }
            }
            // macOS 15 起窗口边框用新的调整大小光标
            if objc2::available!(macos = 15.0) {
                use NSCursorFrameResizePosition as P;
                for (pos, name) in [
                    (P::Left, "ew-resize"),
                    (P::Right, "ew-resize"),
                    (P::Top, "ns-resize"),
                    (P::Bottom, "ns-resize"),
                    (P::TopLeft, "nwse-resize"),
                    (P::BottomRight, "nwse-resize"),
                    (P::TopRight, "nesw-resize"),
                    (P::BottomLeft, "nesw-resize"),
                ] {
                    for dir in
                        [NSCursorFrameResizeDirections::All, NSCursorFrameResizeDirections::Inward, NSCursorFrameResizeDirections::Outward]
                    {
                        // SAFETY: macOS 15+ 才有的类方法（上面已判断系统版本），参数是 NSUInteger 枚举
                        let c: Option<Retained<NSCursor>> =
                            unsafe { msg_send![NSCursor::class(), frameResizeCursorFromPosition: pos, inDirections: dir] };
                        if let Some(c) = c {
                            self.table.push((sig(&c), name));
                        }
                    }
                }
            }
        }

        /// 当前系统光标的形状名；认不出的按 `arrow`。出错（ObjC 异常）后本会话不再尝试
        pub fn shape(&mut self) -> Option<&'static str> {
            if self.failed {
                return None;
            }
            let r = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
                autoreleasepool(|_| {
                    if self.table.is_empty() {
                        self.build();
                        if !self.table.iter().any(|(_, n)| *n == "arrow") {
                            // 没有 NSApplication 的进程（命令行、单测）里标准光标类方法返回 nil，无法可靠比对
                            log::warn!("[cursor] 取不到标准光标，本会话不同步光标形状");
                            self.failed = true;
                            return None;
                        }
                    }
                    let cur = class_cursor("currentSystemCursor")?;
                    let s = sig(&cur);
                    // 热点和尺寸能唯一确定的直接认；否则再比图像
                    let same_geom: Vec<&(Sig, &str)> =
                        self.table.iter().filter(|(t, _)| t.hx == s.hx && t.hy == s.hy && t.w == s.w && t.h == s.h).collect();
                    // 图像相同的优先；只有尺寸热点相同时取表里靠前的（箭头排第一，「禁止」与箭头同尺寸同热点）
                    let name = same_geom.iter().find(|(t, _)| t.img == s.img).or(same_geom.first()).map(|(_, n)| *n).unwrap_or("arrow");
                    Some(name)
                })
            }));
            match r {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("[cursor] 取光标形状失败（ObjC 异常）{e:?}，本会话不再同步形状");
                    self.failed = true;
                    None
                }
            }
        }
    }
}

/// 调试：打印 mac 标准光标特征与当前形状
#[cfg(target_os = "macos")]
pub fn debug_dump() {
    mac::dump();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_position() {
        let b = Rect { x: 100.0, y: 50.0, width: 200.0, height: 100.0 };
        assert_eq!(relative(&b, 100.0, 50.0), Some((0.0, 0.0)));
        assert_eq!(relative(&b, 200.0, 100.0), Some((0.5, 0.5)));
        assert_eq!(relative(&b, 300.0, 100.0), None, "右边界属于相邻显示器");
        assert_eq!(relative(&b, 99.0, 60.0), None);
        assert_eq!(relative(&Rect::default(), 0.0, 0.0), None);
    }

    #[test]
    fn fake_shapes_and_position() {
        assert_eq!(fake_shape(0.1, 0.1), "arrow");
        assert_eq!(fake_shape(0.5, 0.27), "move");
        assert_eq!(fake_shape(0.5, 0.5), "text");
        assert!(SHAPES.contains(&fake_shape(0.9, 0.9)));
        let d = crate::fake::fake_display();
        fake_move("fake-1", 0.5, 0.5);
        let s = CursorProbe::new().sample(&d);
        assert_eq!(s, CursorSample { pos: Some((0.5, 0.5)), shape: Some("text") });
        fake_move("fake-2", 0.1, 0.1);
        assert_eq!(CursorProbe::new().sample(&d).pos, None, "光标在另一块显示器上");
        fake_move("fake-1", 0.5, 0.5);
    }

    /// 真实系统光标：能取到位置（CI 虚拟机上可能没有显示器，只打印）
    #[test]
    fn real_cursor_sample() {
        let Some(d) = crate::list_displays(false).into_iter().next() else {
            println!("没有显示器");
            return;
        };
        let mut p = CursorProbe::new();
        let s = p.sample(&d);
        println!("光标 {:?} 显示器 {} {:?}", s, d.id, d.bounds);
        if let Some(sh) = s.shape {
            assert!(SHAPES.contains(&sh), "{sh}");
        }
    }
}
