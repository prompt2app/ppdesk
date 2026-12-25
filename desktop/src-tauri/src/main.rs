//! PP远程（PPDesk）Rust 版（发布名「PP远程 Rust」，与 Electron 版并存，见 brand.rs）：Tauri 2 应用壳。
//! 核心逻辑在 ppdesk-core；这里只负责窗口、托盘、菜单、对话框、剪贴板等原生能力和 window.ppdesk 桥接命令。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod brand;
mod clip_media;
mod commands;
mod devflags;
mod e2e;
mod host;
#[cfg(windows)]
mod lock_helper;
#[cfg(target_os = "macos")]
mod mac_ssh;
mod native;
mod overlay;
mod overlay_logic;
mod platform;
mod ssh_pair;
mod ui;
mod update;
#[cfg(any(windows, test))]
mod windows_ssh;

use ppdesk_core::{filelog, AppInfo, Core, CoreConfig};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::Manager;

/// userData：PPDESK_USER_DATA 覆盖；否则用 Rust 版自己的目录（mac ~/Library/Application Support/dev.prompt2app.ppdesk.rs，
/// Windows %APPDATA%\dev.prompt2app.ppdesk.rs），**不与 Electron 版的「PP远程」目录共用**；第一次启动时导入 Electron 版的 config.json（见 brand::import_electron_config）
fn user_data_dir() -> (PathBuf, bool) {
    if let Some(p) = std::env::var_os("PPDESK_USER_DATA").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        let p = if p.is_absolute() { p } else { std::env::current_dir().unwrap_or_default().join(p) };
        return (p, true);
    }
    let base = dirs::config_dir().unwrap_or_else(std::env::temp_dir);
    (brand::default_user_data(&base), false)
}

fn main() {
    // 配对时以管理员身份再启动的那一次：只写 SSH 管理员授权文件，然后退出（不启动界面）
    #[cfg(windows)]
    {
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        // 锁屏控制：安装 / 卸载（管理员）、服务和锁屏代理（SYSTEM）都是本程序的另一种启动方式
        if let Some(code) = lock_helper::dispatch(&args) {
            std::process::exit(code);
        }
        if args.len() == 3 && args[1] == "--ssh-admin-keys" {
            std::process::exit(ssh_pair::windows::admin_helper(std::path::Path::new(&args[2])));
        }
    }
    let (user_data, overridden) = user_data_dir();
    let log_file = filelog::init(&user_data);
    let version = brand::display_version();
    let env_server = std::env::var("PPDESK_SERVER").ok().filter(|s| !s.trim().is_empty());
    log::info!(
        "[main] {} {version}（{}）启动：{} {}，userData {}，日志 {}{}",
        brand::PRODUCT_NAME,
        brand::IDENTIFIER,
        std::env::consts::OS,
        std::env::consts::ARCH,
        user_data.display(),
        log_file.map(|p| p.display().to_string()).unwrap_or_default(),
        devflags::describe()
    );
    let start_hidden = std::env::args().any(|a| a == "--hidden");
    // 从 Electron 版升级：第一次启动时沿用它的设备 ID 和设置（Core 打开 config.json 之前）；Electron 版还装着就提示卸载
    let imported = if overridden { None } else { dirs::config_dir().and_then(|c| brand::import_electron_config(&c, &user_data)) };
    let warn_electron = imported.filter(|_| brand::electron_installed());

    let core = tauri::async_runtime::block_on(async {
        Core::new(CoreConfig {
            user_data: user_data.clone(),
            info: AppInfo { version, platform: ppdesk_core::platform_name().into(), env_server },
            auto_accept: devflags::auto_accept(),
            e2e_dir: devflags::e2e_dir(),
            vault: if devflags::fake_safe_storage() {
                std::sync::Arc::new(ppdesk_core::vault::FakeVault)
            } else {
                ppdesk_core::vault::platform()
            },
        })
    });

    // SSH 临时授权到期：把系统授权文件里过期的 PP远程 行删掉（不弹管理员授权；sshd 本身也会按 expiry-time 拒绝）
    {
        let core = core.clone();
        std::thread::spawn(move || {
            if let Err(e) = ssh_pair::sync(&core, false) {
                log::warn!("[ssh] 启动时同步授权失败：{e}");
            }
        });
    }
    // 上次被控时改过分辨率、程序没来得及恢复（崩溃 / 被强制结束）：先恢复
    {
        let dir = user_data.clone();
        std::thread::spawn(move || ppdesk_host::resolution::restore_all(&dir, "启动时恢复上次残留"));
    }
    autostart::sync_at_startup(core.with(|a| a.sm.store.data.launch_at_login), overridden);
    ppdesk_viewer::set_fake_fail(&devflags::fake_native_fail());
    let native_viewer = native::enabled();
    core.with(|a| a.sm.native_viewer = native_viewer);

    let mut builder = tauri::Builder::default();
    if !overridden {
        // 第二个实例启动时聚焦已有主窗口；设置了 PPDESK_USER_DATA 时不加锁（同机跑两个实例做测试）
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| ui::show_main(app)));
    }
    let core_setup = core.clone();
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .manage(core.clone())
        .manage(commands::PageLogLimiter::default())
        .manage(host::HostManager::default())
        .manage(native::NativeManager::default())
        .manage(overlay::OverlayMgr::default())
        .manage(update::UpdateMgr::default())
        .invoke_handler(commands::handler())
        .on_page_load(ui::on_page_load)
        .on_window_event(ui::on_window_event)
        .setup(move |app| {
            let handle = app.handle().clone();
            ui::setup_menu(&handle)?;
            ui::create_main_window(&handle, !start_hidden)?;
            if let Err(e) = ui::create_tray(&handle) {
                log::warn!("[main] 创建托盘失败 {e}");
            }
            let tauri_ui = Arc::new(ui::TauriUi::new(handle.clone()));
            handle.manage(tauri_ui.clone());
            core_setup.start(tauri_ui);
            watch_local_net(core_setup.clone());
            update::start(&handle);
            e2e::start(handle.clone());
            // 等主窗口先显示出来再弹，提示框不被主窗口盖住
            if let Some(id) = warn_electron.clone() {
                let h = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    ui::warn_electron_installed(&h, &id);
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("启动 Tauri 失败");

    app.run(move |handle, ev| match ev {
        // 关闭所有窗口不退出（常驻托盘）；只有「退出」才真正退出
        tauri::RunEvent::ExitRequested { api, code, .. } => {
            if code.is_none() {
                api.prevent_exit();
            }
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => ui::show_main(handle),
        tauri::RunEvent::Exit => {
            log::info!("[main] 退出");
            let _ = handle;
        }
        _ => {}
    });
}

/// 本机网络变化（换 Wi-Fi、切手机热点、网线拔插）时信令的旧 TCP 连接已经废了，但要等心跳超时（25 秒）才发现；
/// 每 2 秒看一次网卡地址，变了就立即重连信令，让服务器尽快知道本机回来了、把暂存的信令补发出去
fn watch_local_net(core: Core) {
    std::thread::spawn(move || {
        let mut prev = ppdesk_rtc::ifbind::local_ips();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let Some(now) = ppdesk_rtc::ifbind::local_ips() else { continue };
            if prev.as_ref() == Some(&now) {
                continue;
            }
            let old = prev.replace(now.clone());
            let Some(old) = old else { continue };
            // 刚断网（地址全没了）先不动，等新地址出来再重连；只多了地址（插上网线、多了 IPv6 临时地址）旧连接还能用，不重连
            if now.is_empty() || (!old.is_empty() && old.iter().all(|ip| now.contains(ip))) {
                continue;
            }
            log::info!("[signaling] 本机网络变化 {old:?} -> {now:?}，立即重连");
            core.signal().restart();
        }
    });
}

/// 退出：结束全部会话（发 bye）后稍等让信令发出去
pub fn quit_app(handle: &tauri::AppHandle) {
    let core = handle.state::<Core>().inner().clone();
    let h = handle.clone();
    tauri::async_runtime::spawn(async move {
        core.shutdown();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // 被控时改过的分辨率全部恢复再退出
        let dir = core.user_data().clone();
        let _ = tokio::task::spawn_blocking(move || ppdesk_host::resolution::restore_all(&dir, "程序退出")).await;
        h.exit(0);
    });
}
