//! 开机自动启动（设置里的「开机自动启动」，issue #2：以前只记设置、没真正注册）。
//!
//! - Windows：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下写值 `PPDesk PP远程` = `"<exe>" --hidden`；
//!   启动时顺手删掉旧产品名（PP远程 Rust / PP远程 Rust预览版）留下的 Run 值，免得指向已删的旧程序；
//! - mac：`~/Library/LaunchAgents/dev.prompt2app.ppdesk.rs.plist`（RunAtLoad，参数 `<exe> --hidden`）。
//!
//! `--hidden` 启动不弹主窗口、只在托盘，随时可被协助（main.rs）。
//! 启动时按设置同步一次：安装目录变了（重装到别处、mac 挪了 .app）也会改成当前路径；关掉时删除。
//! 设置了 PPDESK_USER_DATA（测试实例）或 debug 构建不写，免得测试把开发版注册成开机启动。
use std::path::Path;

/// Run 键值名 / LaunchAgent 标签
#[cfg_attr(not(windows), allow(dead_code))]
const RUN_VALUE: &str = crate::brand::PRODUCT_NAME;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const AGENT_LABEL: &str = crate::brand::IDENTIFIER;

/// 是否允许改系统的开机启动项
pub fn allowed(user_data_overridden: bool) -> bool {
    !user_data_overridden && !cfg!(debug_assertions)
}

#[cfg_attr(not(windows), allow(dead_code))]
/// Windows Run 键里的命令行：路径带引号（安装目录有空格「PPDesk PP远程」）
pub fn win_command(exe: &Path) -> String {
    format!("\"{}\" --hidden", exe.display())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// mac LaunchAgent plist
pub fn mac_plist(exe: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>--hidden</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
</dict>
</plist>
"#,
        xml_escape(AGENT_LABEL),
        xml_escape(&exe.display().to_string())
    )
}

/// 按设置注册 / 取消开机启动；返回结果说明（写日志用）
pub fn apply(on: bool) -> Result<&'static str, String> {
    let exe = std::env::current_exe().map_err(|e| format!("取不到程序路径：{e}"))?;
    sys::apply(on, &exe)
}

static OVERRIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 启动时同步一次（只写日志，不打断启动）；记下是否测试实例，之后设置改动走 [`on_setting`]
pub fn sync_at_startup(on: bool, user_data_overridden: bool) {
    OVERRIDDEN.store(user_data_overridden, std::sync::atomic::Ordering::Relaxed);
    on_setting(on);
}

/// 用户在设置里开 / 关
pub fn on_setting(on: bool) {
    if !allowed(OVERRIDDEN.load(std::sync::atomic::Ordering::Relaxed)) {
        log::info!("[main] 开机启动设置为 {on}：测试实例 / 开发构建，不改系统启动项");
        return;
    }
    match apply(on) {
        Ok(what) => log::info!("[main] 开机启动 {}：{what}", if on { "开" } else { "关" }),
        Err(e) => log::warn!("[main] 开机启动同步失败：{e}"),
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn apply(on: bool, exe: &Path) -> Result<&'static str, String> {
        let name = HSTRING::from(RUN_VALUE);
        // SAFETY: 标准注册表调用，键句柄用完关闭，缓冲区长度按字节传
        unsafe {
            // 旧名字的 Run 值（0.2.10 改名）：删掉，免得开机时拉起已经不存在的旧程序
            for legacy in crate::brand::LEGACY_PRODUCT_NAMES {
                let _ = RegDeleteValueW(HKEY_CURRENT_USER, &HSTRING::from(legacy));
            }
            let mut key = HKEY::default();
            let r = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(RUN_KEY),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                None,
                &mut key,
                None,
            );
            if r.is_err() {
                return Err(format!("打开 Run 键失败：{r:?}"));
            }
            let res = if on {
                let want = to_wide(&win_command(exe));
                // 已经是当前路径就不重写
                let mut buf = vec![0u16; 1024];
                let mut len = (buf.len() * 2) as u32;
                let cur = RegQueryValueExW(key, &name, None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len));
                if cur.is_ok() && buf[..(len as usize / 2)] == want[..] {
                    Ok("已是当前路径")
                } else {
                    let bytes = std::slice::from_raw_parts(want.as_ptr() as *const u8, want.len() * 2);
                    let r = RegSetValueExW(key, &name, None, REG_SZ, Some(bytes));
                    if r.is_ok() {
                        Ok("已写入注册表 Run")
                    } else {
                        Err(format!("写 Run 键失败：{r:?}"))
                    }
                }
            } else {
                let r = RegDeleteValueW(key, &name);
                if r.is_ok() {
                    Ok("已从注册表 Run 删除")
                } else if r == ERROR_FILE_NOT_FOUND {
                    Ok("本来就没有")
                } else {
                    Err(format!("删除 Run 值失败：{r:?}"))
                }
            };
            let _ = RegCloseKey(key);
            res
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use super::*;

    pub fn apply(on: bool, exe: &Path) -> Result<&'static str, String> {
        let home = dirs::home_dir().ok_or("取不到用户目录")?;
        let dir = home.join("Library").join("LaunchAgents");
        let file = dir.join(format!("{AGENT_LABEL}.plist"));
        if on {
            let want = mac_plist(exe);
            if std::fs::read_to_string(&file).ok().as_deref() == Some(want.as_str()) {
                return Ok("已是当前路径");
            }
            std::fs::create_dir_all(&dir).map_err(|e| format!("建 LaunchAgents 目录失败：{e}"))?;
            std::fs::write(&file, want).map_err(|e| format!("写 {} 失败：{e}", file.display()))?;
            Ok("已写入 LaunchAgents")
        } else {
            match std::fs::remove_file(&file) {
                Ok(()) => Ok("已删除 LaunchAgents 项"),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok("本来就没有"),
                Err(e) => Err(format!("删除 {} 失败：{e}", file.display())),
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod sys {
    use super::*;
    pub fn apply(_on: bool, _exe: &Path) -> Result<&'static str, String> {
        Err("此系统暂不支持开机启动".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn win_command_quotes_path_with_spaces() {
        let p = PathBuf::from(r"C:\Users\a\AppData\Local\PP远程 Rust\PPDeskRS.exe");
        assert_eq!(win_command(&p), r#""C:\Users\a\AppData\Local\PP远程 Rust\PPDeskRS.exe" --hidden"#);
    }

    #[test]
    fn mac_plist_has_label_args_and_escapes() {
        let s = mac_plist(&PathBuf::from("/Applications/PP远程 Rust.app/Contents/MacOS/PPDeskRS"));
        assert!(s.contains("<string>dev.prompt2app.ppdesk.rs</string>"));
        assert!(s.contains("<string>/Applications/PP远程 Rust.app/Contents/MacOS/PPDeskRS</string>\n    <string>--hidden</string>"));
        assert!(s.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(mac_plist(&PathBuf::from("/a&b/<x>")).contains("/a&amp;b/&lt;x&gt;"));
    }

    #[test]
    fn not_allowed_for_test_instances() {
        assert!(!allowed(true));
    }
}
