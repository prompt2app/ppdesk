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
mod native;
mod overlay;
mod overlay_logic;
mod platform;
mod ui;
mod update;

use ppdesk_core::{filelog, AppInfo, Core, CoreConfig};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::Manager;

/// userData：PPDESK_USER_DATA 覆盖；否则用 Rust 版自己的目录（mac ~/Library/Application Support/dev.prompt2app.ppdesk.rs，
/// Windows %APPDATA%\dev.prompt2app.ppdesk.rs），**不与 Electron 版的「PP远程」目录共用**：两者同时运行时设备 ID、配置、日志互不干扰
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
            update::start(&handle);
            e2e::start(handle.clone());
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
