//! KeyboardEvent.code → 各平台键码（SPEC-RS §8.2）。
//!
//! 键名（`name`）与 Electron 版 `src/main/keymap.js` 的第一个候选名完全相同（测试日志里的 `mapped` 字段要一致）；
//! mac 用 Carbon 虚拟键码（kVK_*，与键盘布局 / 输入法无关，按物理位置），Windows 用虚拟键码 + 是否扩展键。
//! 按物理键码注入，中文输入法下字母键会正常进入输入法组字。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// nut-js Key 枚举名（与 keymap.js 的第一个候选名相同）
    pub name: &'static str,
    /// mac 虚拟键码（kVK_*）；None 表示 mac 上没有对应键
    pub mac: Option<u16>,
    /// Windows 虚拟键码（VK_*）；None 表示 Windows 上没有对应键
    pub win: Option<u16>,
    /// Windows 扩展键（需要 KEYEVENTF_EXTENDEDKEY）
    pub win_ext: bool,
}

const fn k(name: &'static str, mac: Option<u16>, win: Option<u16>, win_ext: bool) -> Key {
    Key { name, mac, win, win_ext }
}

const LETTERS_MAC: [u16; 26] = [
    0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09,
    0x0D, 0x07, 0x10, 0x06,
];
const LETTER_NAMES: [&str; 26] =
    ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z"];
const DIGITS_MAC: [u16; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
const DIGIT_NAMES: [&str; 10] = ["Num0", "Num1", "Num2", "Num3", "Num4", "Num5", "Num6", "Num7", "Num8", "Num9"];
const NUMPAD_MAC: [u16; 10] = [0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C];
const NUMPAD_NAMES: [&str; 10] =
    ["NumPad0", "NumPad1", "NumPad2", "NumPad3", "NumPad4", "NumPad5", "NumPad6", "NumPad7", "NumPad8", "NumPad9"];
/// F1..F20（mac 没有 F21–F24）
const FKEYS_MAC: [u16; 20] =
    [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A];
const FKEY_NAMES: [&str; 24] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20",
    "F21", "F22", "F23", "F24",
];

/// 查表：未知 code 返回 None（与 keymap.js candidates() 一致）
pub fn lookup(code: &str) -> Option<Key> {
    if let Some(c) = code.strip_prefix("Key") {
        let b = c.as_bytes();
        if b.len() == 1 && b[0].is_ascii_uppercase() {
            let i = (b[0] - b'A') as usize;
            return Some(k(LETTER_NAMES[i], Some(LETTERS_MAC[i]), Some(b[0] as u16), false));
        }
        return None;
    }
    if let Some(c) = code.strip_prefix("Digit") {
        let b = c.as_bytes();
        if b.len() == 1 && b[0].is_ascii_digit() {
            let i = (b[0] - b'0') as usize;
            return Some(k(DIGIT_NAMES[i], Some(DIGITS_MAC[i]), Some(b[0] as u16), false));
        }
        return None;
    }
    if let Some(c) = code.strip_prefix("Numpad") {
        let b = c.as_bytes();
        if b.len() == 1 && b[0].is_ascii_digit() {
            let i = (b[0] - b'0') as usize;
            return Some(k(NUMPAD_NAMES[i], Some(NUMPAD_MAC[i]), Some(0x60 + i as u16), false));
        }
    }
    if let Some(c) = code.strip_prefix('F') {
        if let Ok(n) = c.parse::<usize>() {
            if (1..=24).contains(&n) && c == n.to_string() {
                return Some(k(FKEY_NAMES[n - 1], FKEYS_MAC.get(n - 1).copied(), Some(0x6F + n as u16), false));
            }
        }
    }
    let key = match code {
        // 方向
        "ArrowUp" => k("Up", Some(0x7E), Some(0x26), true),
        "ArrowDown" => k("Down", Some(0x7D), Some(0x28), true),
        "ArrowLeft" => k("Left", Some(0x7B), Some(0x25), true),
        "ArrowRight" => k("Right", Some(0x7C), Some(0x27), true),
        // 修饰键
        "ShiftLeft" => k("LeftShift", Some(0x38), Some(0xA0), false),
        "ShiftRight" => k("RightShift", Some(0x3C), Some(0xA1), false),
        "ControlLeft" => k("LeftControl", Some(0x3B), Some(0xA2), false),
        "ControlRight" => k("RightControl", Some(0x3E), Some(0xA3), true),
        "AltLeft" => k("LeftAlt", Some(0x3A), Some(0xA4), false),
        "AltRight" => k("RightAlt", Some(0x3D), Some(0xA5), true),
        "MetaLeft" | "OSLeft" => k("LeftSuper", Some(0x37), Some(0x5B), true),
        "MetaRight" | "OSRight" => k("RightSuper", Some(0x36), Some(0x5C), true),
        "CapsLock" => k("CapsLock", Some(0x39), Some(0x14), false),
        "Fn" => k("Fn", Some(0x3F), None, false),
        // 编辑 / 导航
        "Enter" => k("Return", Some(0x24), Some(0x0D), false),
        "Tab" => k("Tab", Some(0x30), Some(0x09), false),
        "Space" => k("Space", Some(0x31), Some(0x20), false),
        "Backspace" => k("Backspace", Some(0x33), Some(0x08), false),
        "Delete" => k("Delete", Some(0x75), Some(0x2E), true),
        "Escape" => k("Escape", Some(0x35), Some(0x1B), false),
        "Home" => k("Home", Some(0x73), Some(0x24), true),
        "End" => k("End", Some(0x77), Some(0x23), true),
        "PageUp" => k("PageUp", Some(0x74), Some(0x21), true),
        "PageDown" => k("PageDown", Some(0x79), Some(0x22), true),
        // PC 键盘的 Insert 在 mac 上是 Help 键的位置
        "Insert" => k("Insert", Some(0x72), Some(0x2D), true),
        "ContextMenu" => k("Menu", Some(0x6E), Some(0x5D), true),
        // mac 没有这三个键，PC 键盘接到 mac 上时系统把它们当 F13/F14/F15
        "PrintScreen" => k("Print", Some(0x69), Some(0x2C), true),
        "ScrollLock" => k("ScrollLock", Some(0x6B), Some(0x91), false),
        "Pause" => k("Pause", Some(0x71), Some(0x13), false),
        "NumLock" => k("NumLock", Some(0x47), Some(0x90), true),
        // 标点
        "Backquote" => k("Grave", Some(0x32), Some(0xC0), false),
        "Minus" => k("Minus", Some(0x1B), Some(0xBD), false),
        "Equal" => k("Equal", Some(0x18), Some(0xBB), false),
        "BracketLeft" => k("LeftBracket", Some(0x21), Some(0xDB), false),
        "BracketRight" => k("RightBracket", Some(0x1E), Some(0xDD), false),
        "Backslash" => k("Backslash", Some(0x2A), Some(0xDC), false),
        "IntlBackslash" => k("Backslash", Some(0x0A), Some(0xE2), false),
        "Semicolon" => k("Semicolon", Some(0x29), Some(0xBA), false),
        "Quote" => k("Quote", Some(0x27), Some(0xDE), false),
        "Comma" => k("Comma", Some(0x2B), Some(0xBC), false),
        "Period" => k("Period", Some(0x2F), Some(0xBE), false),
        "Slash" => k("Slash", Some(0x2C), Some(0xBF), false),
        // 小键盘运算
        "NumpadAdd" => k("Add", Some(0x45), Some(0x6B), false),
        "NumpadSubtract" => k("Subtract", Some(0x4E), Some(0x6D), false),
        "NumpadMultiply" => k("Multiply", Some(0x43), Some(0x6A), false),
        "NumpadDivide" => k("Divide", Some(0x4B), Some(0x6F), true),
        "NumpadDecimal" | "NumpadComma" => k("Decimal", Some(0x41), Some(0x6E), false),
        "NumpadEnter" => k("Enter", Some(0x4C), Some(0x0D), true),
        "NumpadEqual" => k("NumPadEqual", Some(0x51), None, false),
        "NumpadClear" => k("Clear", Some(0x47), Some(0x0C), false),
        // 多媒体（mac 的播放控制是 NX 系统事件，不是键码，暂不支持）
        "AudioVolumeMute" => k("AudioMute", Some(0x4A), Some(0xAD), true),
        "AudioVolumeDown" => k("AudioVolDown", Some(0x49), Some(0xAE), true),
        "AudioVolumeUp" => k("AudioVolUp", Some(0x48), Some(0xAF), true),
        "MediaPlayPause" => k("AudioPlay", None, Some(0xB3), true),
        "MediaStop" => k("AudioStop", None, Some(0xB2), true),
        "MediaTrackPrevious" => k("AudioPrev", None, Some(0xB1), true),
        "MediaTrackNext" => k("AudioNext", None, Some(0xB0), true),
        _ => return None,
    };
    Some(key)
}

pub fn norm_platform(p: &str) -> Option<&'static str> {
    match p {
        "mac" | "darwin" => Some("mac"),
        "win" | "win32" => Some("win"),
        "linux" => Some("linux"),
        _ => None,
    }
}

/// 跨平台修饰键转换（与 keymap.js translateModifier 相同）：
/// 控制端 mac → 被控端 win/linux：Meta(⌘) → Control；控制端 win/linux → 被控端 mac：Control → Meta(⌘)
pub fn translate_modifier<'a>(code: &'a str, from_platform: &str, host_platform: &str) -> &'a str {
    let (Some(from), Some(host)) = (norm_platform(from_platform), norm_platform(host_platform)) else { return code };
    if from == host {
        return code;
    }
    if from == "mac" && host != "mac" {
        match code {
            "MetaLeft" | "OSLeft" => return "ControlLeft",
            "MetaRight" | "OSRight" => return "ControlRight",
            _ => {}
        }
    }
    if from != "mac" && host == "mac" {
        match code {
            "ControlLeft" => return "MetaLeft",
            "ControlRight" => return "MetaRight",
            _ => {}
        }
    }
    code
}

pub fn is_modifier_code(code: &str) -> bool {
    matches!(
        code,
        "ShiftLeft"
            | "ShiftRight"
            | "ControlLeft"
            | "ControlRight"
            | "AltLeft"
            | "AltRight"
            | "MetaLeft"
            | "MetaRight"
            | "OSLeft"
            | "OSRight"
            | "CapsLock"
            | "Fn"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_keymap_js() {
        // 与 keymap.js 第一个候选名相同
        let cases = [
            ("KeyA", "A"),
            ("KeyZ", "Z"),
            ("Digit0", "Num0"),
            ("Digit9", "Num9"),
            ("Numpad5", "NumPad5"),
            ("F1", "F1"),
            ("F24", "F24"),
            ("ArrowUp", "Up"),
            ("MetaLeft", "LeftSuper"),
            ("OSRight", "RightSuper"),
            ("Enter", "Return"),
            ("NumpadEnter", "Enter"),
            ("Backquote", "Grave"),
            ("IntlBackslash", "Backslash"),
            ("ContextMenu", "Menu"),
            ("PrintScreen", "Print"),
            ("NumpadComma", "Decimal"),
            ("MediaPlayPause", "AudioPlay"),
        ];
        for (code, name) in cases {
            assert_eq!(lookup(code).map(|k| k.name), Some(name), "{code}");
        }
        for bad in ["", "KeyAA", "Keya", "Digit10", "F0", "F25", "F01", "Numpad", "Unidentified", "Lang1"] {
            assert_eq!(lookup(bad), None, "{bad}");
        }
    }

    #[test]
    fn platform_codes() {
        let a = lookup("KeyA").unwrap();
        assert_eq!((a.mac, a.win), (Some(0x00), Some(0x41)));
        let q = lookup("KeyQ").unwrap();
        assert_eq!(q.mac, Some(0x0C));
        assert_eq!(lookup("Digit1").unwrap().mac, Some(0x12));
        assert_eq!(lookup("F12").unwrap().win, Some(0x7B));
        assert_eq!(lookup("F12").unwrap().mac, Some(0x6F));
        assert_eq!(lookup("F21").unwrap().mac, None);
        assert_eq!(lookup("F24").unwrap().win, Some(0x87));
        let up = lookup("ArrowUp").unwrap();
        assert!(up.win_ext && up.win == Some(0x26) && up.mac == Some(0x7E));
        assert_eq!(lookup("MetaLeft").unwrap().mac, Some(0x37));
        assert_eq!(lookup("Numpad0").unwrap().win, Some(0x60));
        // 每个 mac 字母键码互不相同
        let mut v: Vec<u16> = LETTERS_MAC.to_vec();
        v.sort();
        v.dedup();
        assert_eq!(v.len(), 26);
    }

    #[test]
    fn modifier_translation() {
        assert_eq!(translate_modifier("MetaLeft", "mac", "win"), "ControlLeft");
        assert_eq!(translate_modifier("OSRight", "mac", "linux"), "ControlRight");
        assert_eq!(translate_modifier("ControlLeft", "win", "mac"), "MetaLeft");
        assert_eq!(translate_modifier("ControlRight", "linux", "darwin"), "MetaRight");
        assert_eq!(translate_modifier("ControlLeft", "mac", "mac"), "ControlLeft");
        assert_eq!(translate_modifier("MetaLeft", "win", "mac"), "MetaLeft");
        assert_eq!(translate_modifier("KeyA", "mac", "win"), "KeyA");
        assert_eq!(translate_modifier("MetaLeft", "", "win"), "MetaLeft");
        assert!(is_modifier_code("CapsLock") && is_modifier_code("OSLeft") && !is_modifier_code("KeyA"));
    }
}
