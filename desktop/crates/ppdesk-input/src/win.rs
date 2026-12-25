//! Windows 键鼠注入：SendInput。
//!
//! - 鼠标移动用 ABSOLUTE | VIRTUALDESK，坐标按虚拟桌面（物理像素）归一化到 0..65535；
//!   本进程是 Per-Monitor DPI Aware（Tauri 默认清单），显示器 bounds 也是物理像素，不需要再换算。
//! - 键盘带扫描码和扩展键标志（部分游戏 / 远程软件只认扫描码）；按虚拟键码注入，输入法正常组字。
//! - UIPI：普通权限进程无法向管理员窗口和 UAC 安全桌面注入（系统静默丢弃），会话开始时应用壳会提示。

use crate::keymap::Key;
use crate::Backend;
use ppdesk_lock::Op;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

#[derive(Default)]
pub struct WinBackend {
    failed: bool,
    /// 会话锁屏时把键鼠交给锁屏代理
    lock: ppdesk_lock::InputClient,
}

impl WinBackend {
    pub fn new() -> Result<WinBackend, String> {
        Ok(WinBackend::default())
    }

    fn send(&mut self, inputs: &[INPUT]) {
        // SAFETY: inputs 是有效的 INPUT 数组
        let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if (n as usize) < inputs.len() && !self.failed {
            self.failed = true;
            log::warn!("[input] SendInput 被拒绝（前台可能是管理员程序或 UAC 安全桌面）：{}", std::io::Error::last_os_error());
        } else if n as usize == inputs.len() {
            self.failed = false;
        }
    }

    fn mouse(&mut self, dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
        let i = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        self.send(&[i]);
    }
}

/// 直接在当前线程所在桌面注入一个事件（锁屏代理用；Sas 由服务处理，这里忽略）
#[derive(Default)]
pub struct RawInjector(WinBackend);

impl RawInjector {
    pub fn inject(&mut self, op: Op) {
        self.0.raw(op);
    }
}

/// 虚拟桌面像素坐标 → SendInput 绝对坐标（0..65535）
pub fn normalize(v: f64, origin: i32, size: i32) -> i32 {
    if size <= 1 {
        return 0;
    }
    (((v - origin as f64) * 65535.0) / (size - 1) as f64).round().clamp(0.0, 65535.0) as i32
}

impl WinBackend {
    fn emit(&mut self, op: Op) {
        if !self.lock.send(op) {
            self.raw(op);
        }
    }

    fn raw(&mut self, op: Op) {
        match op {
            Op::Move { x, y } => {
                // SAFETY: 读系统指标
                let (vx, vy, vw, vh) = unsafe {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    )
                };
                let nx = normalize(x as f64, vx, vw);
                let ny = normalize(y as f64, vy, vh);
                self.mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
            }
            Op::Button { b, down } => {
                // 双击由系统按两次点击的间隔和位置识别
                let f = match (b, down) {
                    (0, true) => MOUSEEVENTF_LEFTDOWN,
                    (0, false) => MOUSEEVENTF_LEFTUP,
                    (2, true) => MOUSEEVENTF_RIGHTDOWN,
                    (2, false) => MOUSEEVENTF_RIGHTUP,
                    (_, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (_, false) => MOUSEEVENTF_MIDDLEUP,
                };
                self.mouse(0, 0, 0, f);
            }
            Op::Wheel { dx, dy } => {
                // WHEEL：正数 = 向上（远离用户），与浏览器 deltaY 相反；HWHEEL：正数 = 向右，与 deltaX 相同
                if dy != 0 {
                    self.mouse(0, 0, dy.saturating_neg(), MOUSEEVENTF_WHEEL);
                }
                if dx != 0 {
                    self.mouse(0, 0, dx, MOUSEEVENTF_HWHEEL);
                }
            }
            Op::Key { vk, ext, down } => {
                // SAFETY: 纯查询
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
                let mut flags = KEYBD_EVENT_FLAGS(0);
                if ext {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !down {
                    flags |= KEYEVENTF_KEYUP;
                }
                let i = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
                };
                self.send(&[i]);
            }
            Op::Sas => {}
        }
    }
}

impl Backend for WinBackend {
    fn check(&mut self) -> Option<String> {
        // 锁屏后代理要零点几秒才起来，给它时间；一直连不上就是没打开这个功能
        (ppdesk_lock::locked() && self.lock.unavailable()).then(|| crate::LOCKED_TOAST.into())
    }

    fn move_to(&mut self, x: f64, y: f64) {
        self.emit(Op::Move { x: x as i32, y: y as i32 });
    }

    fn button(&mut self, b: u8, down: bool, _clicks: u8) {
        self.emit(Op::Button { b: b.min(2), down });
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        self.emit(Op::Wheel { dx, dy });
    }

    fn key(&mut self, key: &Key, down: bool) {
        let Some(vk) = key.win else { return };
        self.emit(Op::Key { vk, ext: key.win_ext, down });
    }

    fn sas(&mut self) -> bool {
        self.lock.send(Op::Sas)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_virtual_desktop() {
        assert_eq!(normalize(0.0, 0, 1920), 0);
        assert_eq!(normalize(1919.0, 0, 1920), 65535);
        assert_eq!(normalize(-1920.0, -1920, 3840), 0);
        assert_eq!(normalize(0.0, -1920, 3840), 32776);
    }
}
