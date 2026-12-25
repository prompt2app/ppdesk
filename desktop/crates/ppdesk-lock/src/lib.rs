//! Windows 锁屏控制的管道协议（主程序 ↔ 锁屏代理）。
//!
//! 锁屏后系统切到 Winlogon 安全桌面，普通权限的主程序既抓不到也输入不了。用户在设置里打开「锁屏后也能远程控制」时，
//! 装一个 SYSTEM 服务；会话锁屏期间它在该会话里启动锁屏代理，主程序经命名管道把键鼠交给代理、从代理取画面。
//!
//! 安全边界：
//! - 代理**只在会话确实锁屏时**存在，注入每个事件前再查一次。解锁后（含 UAC 授权框）一律不注入，
//!   否则同一用户的恶意程序可以借它点 UAC 的「是」拿到管理员权限。
//! - 管道只允许 SYSTEM 和该会话的登录用户打开，拒绝网络连接；用户没有「再建一个实例」的权限。
//! - 主程序连上后核对管道所有者是 SYSTEM：普通程序设不了这个所有者，冒充不了代理来骗锁屏密码。
//! - 按键内容不写日志。

/// 协议版本：改了管道格式就加 1，已装的服务版本不同时提示用户更新
pub const PROTO: u32 = 1;
pub const HELLO_LEN: usize = 36;
pub const OP_LEN: usize = 12;
/// 单边像素上限
const MAX_SIDE: u32 = 16384;

/// 连上后主程序发的第一段：用途
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hello {
    Input,
    /// 抓虚拟桌面里的一块（物理像素），缩小到 out_w × out_h（偶数）
    Video {
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        out_w: u32,
        out_h: u32,
    },
}

impl Hello {
    pub fn encode(&self) -> [u8; HELLO_LEN] {
        let v: [u32; 9] = match *self {
            Hello::Input => [PROTO, 1, 0, 0, 0, 0, 0, 0, 0],
            Hello::Video { x, y, w, h, out_w, out_h } => [PROTO, 2, x as u32, y as u32, w, h, out_w, out_h, 0],
        };
        let mut b = [0; HELLO_LEN];
        for (i, n) in v.iter().enumerate() {
            b[i * 4..i * 4 + 4].copy_from_slice(&n.to_le_bytes());
        }
        b
    }

    /// 对端数据不可信：版本、用途、尺寸不对都返回 None
    pub fn decode(b: &[u8; HELLO_LEN]) -> Option<Hello> {
        let n = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        if n(0) != PROTO {
            return None;
        }
        match n(1) {
            1 => Some(Hello::Input),
            2 => {
                let (w, h, out_w, out_h) = (n(4), n(5), n(6), n(7));
                let ok = |v: u32| (2..=MAX_SIDE).contains(&v);
                // out 可比 w 略大：缩放时高度取 16 的倍数
                if ![w, h, out_w, out_h].into_iter().all(ok) || out_w % 2 != 0 || out_h % 2 != 0 || out_w > w || out_h > h + 16 {
                    return None;
                }
                Some(Hello::Video { x: n(2) as i32, y: n(3) as i32, w, h, out_w, out_h })
            }
            _ => None,
        }
    }
}

/// 一次输入
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// 虚拟桌面物理像素
    Move {
        x: i32,
        y: i32,
    },
    /// 0 左 1 中 2 右
    Button {
        b: u8,
        down: bool,
    },
    Wheel {
        dx: i32,
        dy: i32,
    },
    Key {
        vk: u16,
        ext: bool,
        down: bool,
    },
    /// Ctrl+Alt+Del
    Sas,
}

impl Op {
    pub fn encode(&self) -> [u8; OP_LEN] {
        let (kind, p, q, r, a, c) = match *self {
            Op::Move { x, y } => (1u8, 0u8, 0u8, 0u8, x, y),
            Op::Button { b, down } => (2, b, down as u8, 0, 0, 0),
            Op::Wheel { dx, dy } => (3, 0, 0, 0, dx, dy),
            Op::Key { vk, ext, down } => (4, ext as u8, down as u8, 0, vk as i32, 0),
            Op::Sas => (5, 0, 0, 0, 0, 0),
        };
        let mut o = [0; OP_LEN];
        o[..4].copy_from_slice(&[kind, p, q, r]);
        o[4..8].copy_from_slice(&a.to_le_bytes());
        o[8..].copy_from_slice(&c.to_le_bytes());
        o
    }

    pub fn decode(o: &[u8; OP_LEN]) -> Option<Op> {
        let a = i32::from_le_bytes([o[4], o[5], o[6], o[7]]);
        let c = i32::from_le_bytes([o[8], o[9], o[10], o[11]]);
        Some(match o[0] {
            1 => Op::Move { x: a, y: c },
            2 if o[1] <= 2 => Op::Button { b: o[1], down: o[2] != 0 },
            3 => Op::Wheel { dx: a, dy: c },
            4 => Op::Key { vk: u16::try_from(a).ok().filter(|v| (1..=254).contains(v))?, ext: o[1] != 0, down: o[2] != 0 },
            5 => Op::Sas,
            _ => return None,
        })
    }
}

/// 每个会话一个管道
pub fn pipe_name(session: u32) -> String {
    format!(r"\\.\pipe\ppdesk-lock-{session}")
}

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;

/// 非 Windows 没有这个功能
#[cfg(not(windows))]
pub fn locked() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_roundtrip() {
        for op in [
            Op::Move { x: -1920, y: 1079 },
            Op::Button { b: 2, down: true },
            Op::Wheel { dx: 0, dy: -120 },
            Op::Key { vk: 0x41, ext: false, down: true },
            Op::Key { vk: 0x2E, ext: true, down: false },
            Op::Sas,
        ] {
            assert_eq!(Op::decode(&op.encode()), Some(op));
        }
    }

    #[test]
    fn bad_input_is_rejected() {
        assert_eq!(Op::decode(&[0; OP_LEN]), None);
        assert_eq!(Op::decode(&[9; OP_LEN]), None);
        assert_eq!(Op::decode(&[2, 3, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None, "没有第 4 个鼠标键");
        assert_eq!(Op::decode(&[4, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]), None, "虚拟键码超过 254");
    }

    #[test]
    fn hello_checks_version_and_size() {
        let v = Hello::Video { x: -10, y: 0, w: 2560, h: 1440, out_w: 1920, out_h: 1088 };
        assert_eq!(Hello::decode(&v.encode()), Some(v));
        assert_eq!(Hello::decode(&Hello::Input.encode()), Some(Hello::Input));
        let mut b = v.encode();
        b[0] = PROTO as u8 + 1;
        assert_eq!(Hello::decode(&b), None);
        for (w, h, out_w, out_h) in [(0, 0, 2, 2), (99999, 2, 2, 2), (100, 100, 101, 100), (100, 100, 200, 100), (100, 100, 50, 400)] {
            assert_eq!(Hello::decode(&Hello::Video { x: 0, y: 0, w, h, out_w, out_h }.encode()), None, "{w}x{h} → {out_w}x{out_h}");
        }
    }
}
