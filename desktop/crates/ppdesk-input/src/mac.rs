//! mac 键鼠注入：CGEvent 发到 kCGHIDEventTap（需要「辅助功能」权限，没有权限时系统静默丢弃）。
//!
//! - 鼠标：按着键移动时发 Dragged 事件（拖拽）；按下/抬起带 clickState，系统才能认出双击、三击。
//! - 键盘：按物理虚拟键码注入（中文输入法下字母键正常进入组字）；自己维护修饰键状态并写进每个事件的 flags，
//!   这样 ⌘+点击、⇧+方向键等组合都对。
//! - 滚轮：像素单位，方向与浏览器 deltaX/deltaY 相反（CG 正数 = 向上 / 向左）。

use crate::keymap::Key;
use crate::Backend;
use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;

const HID_SYSTEM_STATE: i32 = 1;
const HID_EVENT_TAP: u32 = 0;
const SCROLL_UNIT_PIXEL: u32 = 0;

const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOUSE_MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;

const FIELD_CLICK_STATE: u32 = 1;
const FIELD_BUTTON_NUMBER: u32 = 3;

const FLAG_CAPS: u64 = 0x0001_0000;
const FLAG_SHIFT: u64 = 0x0002_0000;
const FLAG_CONTROL: u64 = 0x0004_0000;
const FLAG_ALT: u64 = 0x0008_0000;
const FLAG_COMMAND: u64 = 0x0010_0000;
const FLAG_FN: u64 = 0x0080_0000;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state: i32) -> CGEventSourceRef;
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventCreateMouseEvent(source: CGEventSourceRef, typ: u32, pos: CGPoint, button: u32) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(source: CGEventSourceRef, key: u16, down: bool) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(source: CGEventSourceRef, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> CGEventRef;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventPost(tap: u32, event: CGEventRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
}

/// 当前进程是否有「辅助功能」权限
pub fn accessibility_trusted() -> bool {
    // SAFETY: 无参数的系统查询
    unsafe { AXIsProcessTrusted() != 0 }
}

pub struct MacBackend {
    source: CGEventSourceRef,
    pos: Option<CGPoint>,
    /// 按着的鼠标键（0 左 1 中 2 右）和它们按下时的 clickState
    down: [Option<u8>; 3],
    flags: u64,
    checked_at: Option<std::time::Instant>,
}

impl MacBackend {
    pub fn new() -> Result<MacBackend, String> {
        // SAFETY: 创建事件源；失败返回空指针（事件仍可用空源创建）
        let source = unsafe { CGEventSourceCreate(HID_SYSTEM_STATE) };
        Ok(MacBackend { source, pos: None, down: [None; 3], flags: 0, checked_at: None })
    }

    fn post(&self, ev: CGEventRef) {
        if ev.is_null() {
            return;
        }
        // SAFETY: ev 是刚创建的有效事件，post 后释放
        unsafe {
            CGEventSetFlags(ev, self.flags);
            CGEventPost(HID_EVENT_TAP, ev);
            CFRelease(ev as *const c_void);
        }
    }

    fn current_pos(&mut self) -> CGPoint {
        if let Some(p) = self.pos {
            return p;
        }
        // SAFETY: 空事件只用来读当前光标位置
        let p = unsafe {
            let ev = CGEventCreate(std::ptr::null_mut());
            if ev.is_null() {
                CGPoint { x: 0.0, y: 0.0 }
            } else {
                let p = CGEventGetLocation(ev);
                CFRelease(ev as *const c_void);
                p
            }
        };
        self.pos = Some(p);
        p
    }
}

impl Drop for MacBackend {
    fn drop(&mut self) {
        if !self.source.is_null() {
            // SAFETY: source 由 CGEventSourceCreate 创建
            unsafe { CFRelease(self.source as *const c_void) };
        }
    }
}

fn modifier_flag(key: &Key) -> u64 {
    match key.mac {
        Some(0x38) | Some(0x3C) => FLAG_SHIFT,
        Some(0x3B) | Some(0x3E) => FLAG_CONTROL,
        Some(0x3A) | Some(0x3D) => FLAG_ALT,
        Some(0x37) | Some(0x36) => FLAG_COMMAND,
        Some(0x3F) => FLAG_FN,
        _ => 0,
    }
}

impl Backend for MacBackend {
    fn check(&mut self) -> Option<String> {
        // 每 5 秒查一次（用户可能在会话中途授权）
        if self.checked_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5)) {
            return None;
        }
        self.checked_at = Some(std::time::Instant::now());
        if accessibility_trusted() {
            None
        } else {
            Some("被控端未授予「辅助功能」权限，无法控制鼠标键盘".into())
        }
    }

    fn move_to(&mut self, x: f64, y: f64) {
        let p = CGPoint { x, y };
        self.pos = Some(p);
        let (typ, btn) = if self.down[0].is_some() {
            (LEFT_DRAGGED, 0)
        } else if self.down[2].is_some() {
            (RIGHT_DRAGGED, 1)
        } else if self.down[1].is_some() {
            (OTHER_DRAGGED, 2)
        } else {
            (MOUSE_MOVED, 0)
        };
        // SAFETY: 创建事件，post 里释放
        let ev = unsafe { CGEventCreateMouseEvent(self.source, typ, p, btn) };
        self.post(ev);
    }

    fn button(&mut self, b: u8, down: bool, clicks: u8) {
        let i = (b as usize).min(2);
        let p = self.current_pos();
        let (typ, cg_btn) = match (b, down) {
            (0, true) => (LEFT_DOWN, 0),
            (0, false) => (LEFT_UP, 0),
            (2, true) => (RIGHT_DOWN, 1),
            (2, false) => (RIGHT_UP, 1),
            (_, true) => (OTHER_DOWN, 2),
            (_, false) => (OTHER_UP, 2),
        };
        // 抬起沿用按下时的 clickState（双击的第二次抬起也是 2）
        let state = if down {
            self.down[i] = Some(clicks.clamp(1, 3));
            clicks.clamp(1, 3)
        } else {
            self.down[i].take().unwrap_or(1)
        };
        // SAFETY: 创建事件并设置字段，post 里释放
        let ev = unsafe { CGEventCreateMouseEvent(self.source, typ, p, cg_btn) };
        if !ev.is_null() {
            unsafe {
                CGEventSetIntegerValueField(ev, FIELD_CLICK_STATE, state as i64);
                if cg_btn == 2 {
                    CGEventSetIntegerValueField(ev, FIELD_BUTTON_NUMBER, 2);
                }
            }
        }
        self.post(ev);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        // SAFETY: 创建事件，post 里释放
        let ev = unsafe { CGEventCreateScrollWheelEvent2(self.source, SCROLL_UNIT_PIXEL, 2, dy.saturating_neg(), dx.saturating_neg(), 0) };
        self.post(ev);
    }

    fn key(&mut self, key: &Key, down: bool) {
        let Some(code) = key.mac else { return };
        let flag = modifier_flag(key);
        if code == 0x39 {
            // CapsLock：按下切换
            if down {
                self.flags ^= FLAG_CAPS;
            }
        } else if flag != 0 {
            if down {
                self.flags |= flag;
            } else {
                self.flags &= !flag;
            }
        }
        // SAFETY: 创建事件，post 里释放
        let ev = unsafe { CGEventCreateKeyboardEvent(self.source, code, down) };
        self.post(ev);
    }
}
