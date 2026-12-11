//! 读写显示器分辨率（被控端「对方屏幕分辨率」菜单），对照 Electron 版 `src/main/resolution-providers.js`：
//! - Windows：EnumDisplaySettingsEx / ChangeDisplaySettingsEx，dwflags 用 0（只改当前、不写注册表），注销 / 重启后自动回到原分辨率；
//! - macOS：CoreGraphics，`CGCompleteDisplayConfiguration(kCGConfigureForSession)` 只在本次登录有效。
//!
//! 设备名就是 [`crate::DisplayInfo::id`]（Windows `\\.\DISPLAY1`、mac CGDirectDisplayID）。
//! 这里只有系统调用；列表过滤、挑选、恢复记录在 ppdesk-host 的 resolution 模块。

/// 一个显示模式。w / h：Windows 是像素；mac 是逻辑点（菜单显示的分辨率），pw / ph 是实际像素
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Mode {
    pub w: u32,
    pub h: u32,
    pub pw: u32,
    pub ph: u32,
    /// 刷新率；0 = 未知（mac 内建屏）
    pub hz: f64,
    /// 色深；0 = 未知（mac）
    pub bpp: u32,
    /// 系统标的推荐 / 默认模式（mac）
    pub native: bool,
}

/// 修改失败
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyError {
    pub code: i32,
    pub msg: String,
    /// 显示器已不存在（拔掉了 / 重启后编号变了）：恢复时当作已无需恢复
    pub gone: bool,
}

/// 能不能改分辨率：Err("rdp") 远程桌面会话（分辨率由远程桌面决定）/ Err("unsupported")
pub fn support() -> Result<(), &'static str> {
    #[cfg(target_os = "macos")]
    {
        Ok(())
    }
    #[cfg(windows)]
    {
        win::support()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Err("unsupported")
    }
}

/// 当前模式与全部可用模式；显示器不存在返回 None
pub fn query(device: &str) -> Option<(Mode, Vec<Mode>)> {
    #[cfg(target_os = "macos")]
    {
        mac::query(device)
    }
    #[cfg(windows)]
    {
        win::query(device)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = device;
        None
    }
}

/// 改成 mode（必须是 query 列出的模式之一）。restore = 恢复原分辨率（Windows 失败时退回注册表里的模式）
pub fn apply(device: &str, mode: &Mode, restore: bool) -> Result<(), ApplyError> {
    #[cfg(target_os = "macos")]
    {
        let _ = restore;
        mac::apply(device, mode)
    }
    #[cfg(windows)]
    {
        win::apply(device, mode, restore)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (device, mode, restore);
        Err(ApplyError { code: -1, msg: "不支持".into(), gone: true })
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::{ApplyError, Mode};
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        static kCGDisplayShowDuplicateLowResolutionModes: CFTypeRef;
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
        fn CGDisplayCopyAllDisplayModes(display: u32, options: CFTypeRef) -> CFTypeRef;
        fn CGDisplayModeGetWidth(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetHeight(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetRefreshRate(mode: *mut c_void) -> f64;
        fn CGDisplayModeGetIOFlags(mode: *mut c_void) -> u32;
        fn CGDisplayModeIsUsableForDesktopGUI(mode: *mut c_void) -> bool;
        fn CGDisplayModeRelease(mode: *mut c_void);
        fn CGBeginDisplayConfiguration(cfg: *mut *mut c_void) -> i32;
        fn CGConfigureDisplayWithDisplayMode(cfg: *mut c_void, display: u32, mode: *const c_void, options: CFTypeRef) -> i32;
        fn CGCompleteDisplayConfiguration(cfg: *mut c_void, option: u32) -> i32;
        fn CGCancelDisplayConfiguration(cfg: *mut c_void) -> i32;
    }

    #[repr(C)]
    struct CFDictionaryCallBacks([usize; 6]);

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: CFDictionaryCallBacks;
        static kCFTypeDictionaryValueCallBacks: CFDictionaryCallBacks;
        fn CFDictionaryCreate(
            alloc: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            n: isize,
            kcb: *const CFDictionaryCallBacks,
            vcb: *const CFDictionaryCallBacks,
        ) -> CFTypeRef;
        fn CFArrayGetCount(a: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> *const c_void;
        fn CFRelease(o: CFTypeRef);
    }

    /// kDisplayModeDefaultFlag：系统给这台显示器的默认（推荐）模式
    const DEFAULT_FLAG: u32 = 0x4;
    /// kCGConfigureForSession：只在本次登录有效
    const FOR_SESSION: u32 = 1;

    fn parse_id(device: &str) -> Option<u32> {
        device.parse::<u32>().ok().filter(|v| *v > 0)
    }

    fn active(id: u32) -> bool {
        let mut ids = [0u32; 32];
        let mut n = 0u32;
        // SAFETY: 缓冲区长度与 max 一致
        if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) } != 0 {
            return false;
        }
        ids[..n as usize].contains(&id)
    }

    /// SAFETY: m 是有效的 CGDisplayModeRef
    unsafe fn desc(m: *const c_void) -> (Mode, bool) {
        let m = m as *mut c_void;
        unsafe {
            let hz = CGDisplayModeGetRefreshRate(m);
            let mode = Mode {
                w: CGDisplayModeGetWidth(m) as u32,
                h: CGDisplayModeGetHeight(m) as u32,
                pw: CGDisplayModeGetPixelWidth(m) as u32,
                ph: CGDisplayModeGetPixelHeight(m) as u32,
                hz: (hz * 100.0).round() / 100.0,
                bpp: 0,
                native: CGDisplayModeGetIOFlags(m) & DEFAULT_FLAG != 0,
            };
            (mode, CGDisplayModeIsUsableForDesktopGUI(m))
        }
    }

    /// 遍历全部模式（含 HiDPI 的「低分辨率副本」，即 Retina 缩放档），f 返回 true 时停止并保留该模式去设置
    fn with_modes<R>(id: u32, mut f: impl FnMut(*const c_void, Mode, bool) -> Option<R>) -> Option<R> {
        // SAFETY: 字典 / 数组按 CF 规则创建和释放；数组里的模式只在数组存活期间使用
        unsafe {
            let keys = [kCGDisplayShowDuplicateLowResolutionModes];
            let vals = [kCFBooleanTrue];
            let opts = CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            );
            let arr = CGDisplayCopyAllDisplayModes(id, opts);
            if !opts.is_null() {
                CFRelease(opts);
            }
            if arr.is_null() {
                return None;
            }
            let mut out = None;
            for i in 0..CFArrayGetCount(arr) {
                let m = CFArrayGetValueAtIndex(arr, i);
                let (d, gui) = desc(m);
                if let Some(r) = f(m, d, gui) {
                    out = Some(r);
                    break;
                }
            }
            CFRelease(arr);
            out
        }
    }

    pub fn query(device: &str) -> Option<(Mode, Vec<Mode>)> {
        let id = parse_id(device)?;
        if !active(id) {
            return None;
        }
        // SAFETY: 当前模式用完即释放
        let cur = unsafe {
            let m = CGDisplayCopyDisplayMode(id);
            if m.is_null() {
                return None;
            }
            let d = desc(m).0;
            CGDisplayModeRelease(m);
            d
        };
        let mut list = vec![];
        with_modes::<()>(id, |_, d, gui| {
            if gui {
                list.push(d);
            }
            None
        });
        Some((cur, list))
    }

    pub fn apply(device: &str, mode: &Mode) -> Result<(), ApplyError> {
        let gone = |msg: &str| ApplyError { code: 0, msg: msg.into(), gone: true };
        let id = parse_id(device).ok_or_else(|| gone("显示器编号无效"))?;
        if !active(id) {
            return Err(gone("找不到该显示器"));
        }
        let r = with_modes(id, |m, d, _| {
            let hit = d.w == mode.w
                && d.h == mode.h
                && (mode.pw == 0 || d.pw == mode.pw)
                && (mode.hz.is_nan() || mode.hz <= 0.0 || (d.hz - mode.hz).abs() < 0.5);
            if !hit {
                return None;
            }
            // SAFETY: m 属于 with_modes 里还活着的数组；cfg 由 Begin 创建，Complete / Cancel 释放
            Some(unsafe {
                let mut cfg: *mut c_void = std::ptr::null_mut();
                let r = CGBeginDisplayConfiguration(&mut cfg);
                if r != 0 {
                    return Some(Err(ApplyError { code: r, msg: format!("CGBeginDisplayConfiguration {r}"), gone: false }));
                }
                let r = CGConfigureDisplayWithDisplayMode(cfg, id, m, std::ptr::null());
                if r != 0 {
                    CGCancelDisplayConfiguration(cfg);
                    return Some(Err(ApplyError { code: r, msg: format!("CGConfigureDisplayWithDisplayMode {r}"), gone: false }));
                }
                let r = CGCompleteDisplayConfiguration(cfg, FOR_SESSION);
                if r != 0 {
                    Err(ApplyError { code: r, msg: format!("CGCompleteDisplayConfiguration {r}"), gone: false })
                } else {
                    Ok(())
                }
            })
        });
        r.unwrap_or_else(|| Err(ApplyError { code: -2, msg: "显示器不支持这个分辨率".into(), gone: false }))
    }
}

#[cfg(windows)]
mod win {
    use super::{ApplyError, Mode};
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplaySettingsExW, CDS_TEST, CDS_TYPE, DEVMODEW, DISP_CHANGE, DISP_CHANGE_SUCCESSFUL, DM_BITSPERPEL,
        DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

    pub fn support() -> Result<(), &'static str> {
        // SAFETY: 纯查询
        if unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0 {
            return Err("rdp");
        }
        Ok(())
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn new_mode() -> DEVMODEW {
        DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() }
    }

    fn enum_mode(dev: &[u16], n: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
        let mut m = new_mode();
        // SAFETY: dev 以 0 结尾；m.dmSize 已填
        unsafe { EnumDisplaySettingsExW(PCWSTR(dev.as_ptr()), n, &mut m, ENUM_DISPLAY_SETTINGS_FLAGS(0)) }.as_bool().then_some(m)
    }

    fn to_mode(m: &DEVMODEW) -> Mode {
        Mode { w: m.dmPelsWidth, h: m.dmPelsHeight, pw: 0, ph: 0, hz: m.dmDisplayFrequency as f64, bpp: m.dmBitsPerPel, native: false }
    }

    pub fn query(device: &str) -> Option<(Mode, Vec<Mode>)> {
        let dev = wide(device);
        let cur = to_mode(&enum_mode(&dev, ENUM_CURRENT_SETTINGS)?);
        let mut list: Vec<Mode> = vec![];
        for n in 0..10_000u32 {
            let Some(m) = enum_mode(&dev, ENUM_DISPLAY_SETTINGS_MODE(n)) else { break };
            let m = to_mode(&m);
            if !list.contains(&m) {
                list.push(m);
            }
        }
        Some((cur, list))
    }

    /// ChangeDisplaySettingsEx 返回码 → 说明（resolution.js winResultText）
    fn result_text(code: i32) -> String {
        match code {
            1 => "需要重启电脑才能生效".into(),
            -1 => "显卡驱动拒绝了这个分辨率".into(),
            -2 => "显示器不支持这个分辨率".into(),
            -3 => "无法写入设置".into(),
            -4 | -5 => "参数错误".into(),
            -6 => "系统处于双屏 DualView 模式，无法修改".into(),
            c => format!("代码 {c}"),
        }
    }

    fn change(dev: &[u16], m: Option<&DEVMODEW>, flags: CDS_TYPE) -> DISP_CHANGE {
        // SAFETY: dev 以 0 结尾；m 为 None 时退回注册表里保存的模式
        unsafe { ChangeDisplaySettingsExW(PCWSTR(dev.as_ptr()), m.map(|m| m as *const DEVMODEW), None, flags, None) }
    }

    fn set(dev: &[u16], mode: &Mode) -> i32 {
        let Some(mut m) = enum_mode(dev, ENUM_CURRENT_SETTINGS) else { return -100 };
        m.dmPelsWidth = mode.w;
        m.dmPelsHeight = mode.h;
        m.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        if mode.hz > 0.0 {
            m.dmDisplayFrequency = mode.hz.round() as u32;
            m.dmFields |= DM_DISPLAYFREQUENCY;
        }
        if mode.bpp > 0 {
            m.dmBitsPerPel = mode.bpp;
            m.dmFields |= DM_BITSPERPEL;
        }
        let r = change(dev, Some(&m), CDS_TEST);
        if r != DISP_CHANGE_SUCCESSFUL {
            return r.0;
        }
        change(dev, Some(&m), CDS_TYPE(0)).0
    }

    pub fn apply(device: &str, mode: &Mode, restore: bool) -> Result<(), ApplyError> {
        let dev = wide(device);
        if enum_mode(&dev, ENUM_CURRENT_SETTINGS).is_none() {
            return Err(ApplyError { code: -100, msg: "找不到该显示器".into(), gone: true });
        }
        let mut r = set(&dev, mode);
        if r != 0 && restore {
            // 恢复失败：退回注册表里的模式（我们从不写注册表，所以就是原来的）
            r = change(&dev, None, CDS_TYPE(0)).0;
        }
        if r == 0 {
            Ok(())
        } else {
            Err(ApplyError { code: r, msg: result_text(r), gone: false })
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn query_does_not_panic() {
        // 只读：列出每台显示器的当前模式和可用模式个数（CI 虚拟机可能没有显示器）
        #[cfg(target_os = "macos")]
        let all = crate::mac::display::list_all();
        #[cfg(not(target_os = "macos"))]
        let all = crate::list_displays(false);
        for d in all {
            if let Some((cur, list)) = super::query(&d.id) {
                assert!(cur.w > 0 && cur.h > 0, "{cur:?}");
                println!("{} 当前 {cur:?}，共 {} 个模式：{:?}", d.id, list.len(), list.iter().take(8).collect::<Vec<_>>());
            }
        }
        assert!(super::query("999999").is_none());
        println!("support = {:?}", super::support());
    }
}
