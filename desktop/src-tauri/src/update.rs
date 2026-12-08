//! 新版本提醒（壳一侧，对应 Electron 版 main.js 的 setupUpdater / app:*Update）：
//! 启动 15 秒后、之后每 12 小时（设置里关掉自动检查时跳过）读取官网 latest.json 的 `parts.rs`，
//! 有新版本就推 `app:update` 给主窗口；菜单「检查更新…」和界面的「检查更新」走 [`check`]（manual，跳过的版本也提示）。
//! 解析与版本比较在 ppdesk-core `update.rs`；地址可用环境变量 `PPDESK_UPDATE_URL` 覆盖（本地测试用）。

use crate::ui::MAIN;
use ppdesk_core::update::{self, Edition, UpdateInfo};
use ppdesk_core::Core;
use serde_json::{json, Value};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

/// 界面只有中文，更新要点也取中文
const LANG: &str = "zh";

#[derive(Default)]
pub struct UpdateMgr(Mutex<State>);

#[derive(Default)]
struct State {
    /// 最近一次查到、比当前新的版本（跳过的也算：「更新内容」等按钮要用）
    latest: Option<UpdateInfo>,
    /// 要在主界面提示的版本（跳过 / 已是最新时为 None）
    shown: Option<UpdateInfo>,
}

impl UpdateMgr {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// app_get_update：已查到、未跳过的新版本
    pub fn shown_json(&self) -> Value {
        self.lock().shown.as_ref().map(|i| i.to_ui_json()).unwrap_or(Value::Null)
    }

    /// 「跳过此版本」后不再显示
    pub fn skipped(&self, version: &str) {
        let mut st = self.lock();
        if st.shown.as_ref().is_some_and(|i| i.version == version) {
            st.shown = None;
        }
    }

    /// 「下载更新」/「更新内容」要打开的地址（已按白名单校验；还没查到时打开默认介绍页）
    pub fn open_url(&self, download: bool) -> String {
        self.lock().latest.as_ref().map(|i| i.open_url(download).to_string()).unwrap_or_else(|| update::DEFAULT_PAGE.into())
    }
}

fn url() -> String {
    std::env::var("PPDESK_UPDATE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| update::DEFAULT_URL.into())
}

/// 与 latest.json 比较用的版本：Cargo 版本号（界面上显示的「0.2.2 Rust」去掉后缀）
fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn platform_key() -> Option<String> {
    update::platform_key(std::env::consts::OS, std::env::consts::ARCH)
}

/// 启动定时检查
pub fn start(app: &AppHandle) {
    let u = url();
    if u != update::DEFAULT_URL {
        log::info!("[update] 版本信息地址由环境变量 PPDESK_UPDATE_URL 指定：{u}");
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(update::FIRST_DELAY).await;
        loop {
            let auto = app.state::<Core>().with(|a| a.sm.store.data.update_auto_check);
            if auto {
                check(&app, false).await;
            }
            tokio::time::sleep(update::INTERVAL).await;
        }
    });
}

/// 检查一次。返回 `{status: available|latest|skipped|error, manual, current, info}`；
/// 有新版本（或手动检查的任何结果）推 `app:update` 给主窗口。失败只记日志，自动检查时不打扰用户
pub async fn check(app: &AppHandle, manual: bool) -> Value {
    let res = update::fetch(&url(), Edition::Rs, current(), LANG, platform_key().as_deref()).await;
    let skip = app.state::<Core>().with(|a| a.sm.store.data.update_skip_version.clone());
    let mgr = app.state::<UpdateMgr>();
    let (status, info) = match res {
        Ok(i) => {
            log::info!("[update] 当前 {}，最新 {}{}", current(), i.version, if i.newer { "（有新版本）" } else { "" });
            let mut st = mgr.lock();
            st.latest = i.newer.then(|| i.clone());
            if !i.newer {
                st.shown = None;
                ("latest", None)
            } else if !manual && i.version == skip {
                // 「跳过此版本」只对自动检查生效
                st.shown = None;
                ("skipped", Some(i))
            } else {
                st.shown = Some(i.clone());
                ("available", Some(i))
            }
        }
        Err(e) => {
            log::info!("[update] 检查失败：{e}");
            ("error", None)
        }
    };
    let payload = json!({
        "status": status,
        "manual": manual,
        "current": current(),
        "info": info.as_ref().map(|i| i.to_ui_json()),
    });
    if status == "available" || manual {
        let _ = app.emit_to(MAIN, "app:update", payload.clone());
    }
    payload
}

/// 菜单「检查更新…」：打开主窗口，结果在主界面显示
pub fn check_from_menu(app: &AppHandle) {
    crate::ui::show_main(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        check(&app, true).await;
    });
}
