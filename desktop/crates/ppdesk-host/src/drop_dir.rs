//! 拖放落点处的文件夹：控制端把文件拖到远程画面上松开，落点是资源管理器窗口就存到它当前打开的文件夹，
//! 落在桌面就存到桌面；别的窗口、「此电脑」这类虚拟目录返回 None（会话照旧存到「下载」）。
//! 目前只有 Windows 实现，其他系统返回 None。

use std::path::PathBuf;

/// 屏幕坐标（物理像素，和输入注入同一套）处的文件夹
pub fn folder_at(x: i32, y: i32) -> Option<PathBuf> {
    imp::folder_at(x, y).filter(|p| p.is_absolute() && p.is_dir())
}

#[cfg(not(windows))]
mod imp {
    use std::path::PathBuf;

    pub fn folder_at(_x: i32, _y: i32) -> Option<PathBuf> {
        None
    }
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use windows::core::{Interface, GUID};
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, IFolderView, IPersistFolder2, IShellBrowser, IShellWindows, SHGetKnownFolderPath, SHGetPathFromIDListW,
        ShellWindows, KF_FLAG_DEFAULT, SID_STopLevelBrowser,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetClassNameW, IsWindowVisible, WindowFromPoint, GA_ROOT};

    pub fn folder_at(x: i32, y: i32) -> Option<PathBuf> {
        // SAFETY: 只读窗口信息
        let (root, class) = unsafe {
            let hwnd = WindowFromPoint(POINT { x, y });
            if hwnd.is_invalid() {
                return None;
            }
            let root = GetAncestor(hwnd, GA_ROOT);
            (root, class_name(root))
        };
        let r = match class.as_str() {
            // 桌面：Progman，或换过壁纸 / 多桌面时的 WorkerW
            "Progman" | "WorkerW" => known_folder(&FOLDERID_Desktop),
            "CabinetWClass" | "ExploreWClass" => explorer_folder(root),
            _ => None,
        };
        log::info!("[host] 拖放落点 ({x},{y}) 窗口 {class} → {:?}", r);
        r
    }

    fn class_name(h: HWND) -> String {
        let mut buf = [0u16; 128];
        // SAFETY: 缓冲区长度由切片给出
        let n = unsafe { GetClassNameW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        // SAFETY: 返回的字符串用 CoTaskMemFree 释放
        unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as _));
            s.map(PathBuf::from)
        }
    }

    /// 本线程的 COM 初始化（成功才配对反初始化；线程已是别的套间模式时直接用）
    struct Com(bool);
    impl Com {
        fn init() -> Com {
            // SAFETY: 和 Drop 里的 CoUninitialize 配对
            Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: 与 init 成功的那次配对
                unsafe { CoUninitialize() };
            }
        }
    }

    /// 资源管理器窗口当前打开的文件夹：遍历 ShellWindows，找属于这个顶层窗口的那项；
    /// Win11 一个窗口多个标签时每个标签一项，取界面可见（当前）的标签
    fn explorer_folder(root: HWND) -> Option<PathBuf> {
        let _com = Com::init();
        // SAFETY: COM 调用，接口由 windows crate 管理引用计数
        unsafe {
            let wins: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
            let n = wins.Count().ok()?;
            let mut hidden = vec![];
            for i in 0..n {
                let Ok(disp) = wins.Item(&VARIANT::from(i)) else { continue };
                let Ok(sp) = disp.cast::<IServiceProvider>() else { continue };
                let Ok(browser) = sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) else { continue };
                let Ok(bw) = browser.GetWindow() else { continue };
                if GetAncestor(bw, GA_ROOT) != root {
                    continue;
                }
                let Ok(view) = browser.QueryActiveShellView() else { continue };
                let visible = view.GetWindow().map(|v| IsWindowVisible(v).as_bool()).unwrap_or(false);
                let Ok(fv) = view.cast::<IFolderView>() else { continue };
                let Some(path) = view_path(&fv) else { continue };
                if visible {
                    return Some(path);
                }
                hidden.push(path);
            }
            // 没有可见的那项：只有一项时就是它，多项分不清就不猜
            (hidden.len() == 1).then(|| hidden.remove(0))
        }
    }

    unsafe fn view_path(fv: &IFolderView) -> Option<PathBuf> {
        // SAFETY: pidl 由 GetCurFolder 分配，用 CoTaskMemFree 释放
        unsafe {
            let pf: IPersistFolder2 = fv.GetFolder().ok()?;
            let pidl = pf.GetCurFolder().ok()?;
            let mut buf = [0u16; 260];
            // 「此电脑」「网络」等虚拟文件夹没有文件系统路径，这里返回失败
            let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
            CoTaskMemFree(Some(pidl as _));
            if !ok {
                return None;
            }
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
        }
    }
}
