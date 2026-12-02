//! Windows 显示器枚举：EnumDisplayMonitors + GetMonitorInfoW。
//! id 用设备名（`\\.\DISPLAY1`，与 DXGI 输出的 DeviceName 相同）；bounds 是虚拟桌面里的物理像素
//! （本进程 Per-Monitor DPI Aware），宽高即物理分辨率；scale 来自 GetDpiForMonitor。

use crate::{DisplayInfo, Rect};
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

unsafe extern "system" fn collect(m: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: data 是 list() 里传入的 Vec 指针，回调期间有效
    let v = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    v.push(m);
    BOOL(1)
}

pub fn list() -> Vec<DisplayInfo> {
    let mut mons: Vec<HMONITOR> = vec![];
    // SAFETY: 回调只往 mons 里追加
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut mons as *mut _ as isize));
    }
    let mut out = vec![];
    for m in mons {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: info 大小已填好
        if !unsafe { GetMonitorInfoW(m, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
            continue;
        }
        let r = info.monitorInfo.rcMonitor;
        let (w, h) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
        if w == 0 || h == 0 {
            continue;
        }
        let end = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
        let id = String::from_utf16_lossy(&info.szDevice[..end]);
        let (mut dx, mut dy) = (96u32, 96u32);
        // SAFETY: 纯查询
        let scale = if unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_ok() { dx as f64 / 96.0 } else { 1.0 };
        out.push(DisplayInfo {
            id,
            name: String::new(),
            width: w,
            height: h,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            bounds: Rect { x: r.left as f64, y: r.top as f64, width: w as f64, height: h as f64 },
            scale,
            fake: false,
        });
    }
    // 主显示器排第一，其余按位置从左到右
    out.sort_by(|a, b| b.primary.cmp(&a.primary).then(a.bounds.x.total_cmp(&b.bounds.x)).then(a.bounds.y.total_cmp(&b.bounds.y)));
    for (i, d) in out.iter_mut().enumerate() {
        d.name = if d.primary { "主显示器".into() } else { format!("显示器 {}", i + 1) };
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_does_not_panic() {
        // CI 的 Windows 虚拟机一般有一个虚拟显示器；没有也不应出错
        let l = super::list();
        for d in &l {
            assert!(d.width > 0 && d.height > 0 && d.id.starts_with("\\\\.\\"), "{d:?}");
        }
        assert!(l.iter().filter(|d| d.primary).count() <= 1);
        println!("{l:?}");
    }
}
