//! 被控端悬浮条窗口（与 Electron 版 0.1.10 的 overlay-window.js 行为一致，形态 / 位置规则见 [`crate::overlay_logic`]）：
//! - 刚被控时完整条显示 3 秒，之后缩成屏幕**顶部偏右**的半透明小标签「● 00:12:34」，鼠标点击穿透，不挡本机操作；
//! - 鼠标在小标签上停 0.6 秒才展开（每 100ms 读一次全局鼠标位置），离开 1 秒缩回；完整条按小标签位置往空的一侧展开；
//! - 完整条可拖动，拖到的位置记在 `<userData>/overlay-pos.json`，下次会话沿用（显示器范围变了回到默认位置）；
//! - 完整条有「隐藏」：本次远控期间不再显示，托盘提示「远控中」，托盘菜单「显示提示条」可重新显示；
//!   远程输入后 1.5 秒内点的「隐藏」不生效（可能是对方点的），在条上说明原因；
//! - 新会话接入时不管是否隐藏都重新完整显示 3 秒。

use crate::overlay_logic::{self as lg, Anchor, Mode, Rect, Saved, State, View};
use ppdesk_core::Core;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

pub const OVERLAY: &str = "overlay";
const POLL: Duration = Duration::from_millis(100);
/// 远程输入后这么久内的「隐藏」不生效
pub const HIDE_GUARD: Duration = Duration::from_millis(1500);

fn now_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

struct Screen {
    display: Rect,
    wa: Rect,
    scale: f64,
}

struct Inner {
    /// 第几个悬浮条（会话全部结束再开始算新的；旧的轮询线程据此退出）
    gen: u64,
    st: State,
    anchor: Anchor,
    screen: Screen,
    conn_ids: Vec<String>,
    /// 页面量出的完整条宽度（逻辑像素）
    measured: Option<f64>,
    /// 程序最后一次设置的窗口位置（区分用户拖动和程序移动）
    set_bounds: Option<Rect>,
    last_view: Option<View>,
    ready: bool,
    /// 有托盘图标才能「隐藏」（否则隐藏后没地方找回来）
    can_hide: bool,
    /// 拖动后待写的位置（停下 0.5 秒后由轮询线程写）
    pending_save: Option<(Saved, Instant)>,
}

#[derive(Default)]
pub struct OverlayMgr(Mutex<Option<Inner>>);

fn pos_file(app: &AppHandle) -> PathBuf {
    app.state::<Core>().user_data().join("overlay-pos.json")
}

fn load_saved(app: &AppHandle) -> Option<Saved> {
    serde_json::from_slice(&std::fs::read(pos_file(app)).ok()?).ok()
}

fn store_saved(app: &AppHandle, s: &Saved) {
    if let Ok(b) = serde_json::to_vec(s) {
        let _ = std::fs::write(pos_file(app), b);
    }
}

fn rect_of(pos: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> Rect {
    Rect { x: pos.x as f64, y: pos.y as f64, w: size.width as f64, h: size.height as f64 }
}

/// 所有显示器 (范围, 工作区, 缩放)，主显示器排第一
fn screens(app: &AppHandle) -> Vec<(Rect, Rect, f64)> {
    let primary = app.primary_monitor().ok().flatten().map(|m| (m.position().x, m.position().y));
    let mut list: Vec<(Rect, Rect, f64, bool)> = app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let wa = m.work_area();
            let is_primary = primary == Some((m.position().x, m.position().y));
            (
                rect_of(*m.position(), *m.size()),
                Rect { x: wa.position.x as f64, y: wa.position.y as f64, w: wa.size.width as f64, h: wa.size.height as f64 },
                m.scale_factor(),
                is_primary,
            )
        })
        .collect();
    list.sort_by_key(|x| !x.3);
    list.into_iter().map(|(a, b, c, _)| (a, b, c)).collect()
}

/// 与窗口重叠最多的显示器
fn screen_for(app: &AppHandle, b: Rect) -> Option<Screen> {
    let overlap = |d: &Rect| {
        let w = (b.x + b.w).min(d.x + d.w) - b.x.max(d.x);
        let h = (b.y + b.h).min(d.y + d.h) - b.y.max(d.y);
        w.max(0.0) * h.max(0.0)
    };
    screens(app)
        .into_iter()
        .max_by(|a, c| overlap(&a.0).partial_cmp(&overlap(&c.0)).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(display, wa, scale)| Screen { display, wa, scale })
}

impl Inner {
    fn bounds(&self, expanded: bool) -> Rect {
        let s = self.screen.scale;
        let (w, h) = if expanded {
            (lg::full_width(self.measured, self.screen.wa.w / s), lg::FULL_H)
        } else {
            (lg::mini_width(self.conn_ids.len()), lg::MINI_H)
        };
        lg::bounds_for(&self.anchor, self.screen.wa, (w * s).round(), (h * s).round(), s)
    }
}

/// 按当前形态摆窗口。只调用不等主线程的操作（setter、emit）——调用方持着锁，主线程可能正在等这把锁。
/// 返回托盘「远控中」状态要不要变（托盘菜单操作会等主线程，由调用方放锁后再做，见 [`OverlayMgr::with`]）
fn apply(app: &AppHandle, inner: &mut Inner, force: bool) -> Option<bool> {
    let w = app.get_webview_window(OVERLAY)?;
    let v = lg::view(&inner.st);
    let b = inner.bounds(v.expanded);
    let prev = inner.last_view;
    if force || prev.map(|p| p.expanded) != Some(v.expanded) {
        let align = match lg::expand_align(&inner.anchor, inner.screen.wa) {
            lg::Side::Right => "right",
            lg::Side::Left => "left",
            lg::Side::Center => "center",
        };
        let _ = app.emit_to(OVERLAY, "overlay:prepare", json!({"align": align, "canHide": inner.can_hide}));
    }
    if force || inner.set_bounds != Some(b) {
        inner.set_bounds = Some(b);
        let _ = w.set_size(PhysicalSize::new(b.w as u32, b.h as u32));
        let _ = w.set_position(PhysicalPosition::new(b.x as i32, b.y as i32));
    }
    if force || prev.map(|p| p.click_through) != Some(v.click_through) {
        let _ = w.set_ignore_cursor_events(v.click_through);
    }
    if force || prev.map(|p| p.dim) != Some(v.dim) {
        let _ = app.emit_to(OVERLAY, "overlay:dim", v.dim);
    }
    let mut tray = None;
    if force || prev.map(|p| p.visible) != Some(v.visible) {
        if v.visible && inner.ready {
            let _ = w.show();
        } else if !v.visible {
            let _ = w.hide();
        }
        tray = Some(!v.visible);
    }
    inner.last_view = Some(v);
    tray
}

fn update_tray(app: &AppHandle, tray: Option<bool>) {
    if let Some(hidden) = tray {
        crate::ui::set_tray_overlay_hidden(app, hidden);
    }
}

impl OverlayMgr {
    /// 持锁改状态（f 返回托盘要不要变），放锁后再更新托盘
    fn with(&self, app: &AppHandle, f: impl FnOnce(&mut Inner) -> Option<bool>) {
        let tray = {
            let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
            match g.as_mut() {
                Some(inner) => f(inner),
                None => None,
            }
        };
        update_tray(app, tray);
    }

    /// 会话列表变化（SessionManager 的 Effect::Overlay）
    pub fn sessions(&self, app: &AppHandle, list: Vec<Value>) {
        let ids: Vec<String> = list.iter().filter_map(|s| s["connId"].as_str().map(String::from)).collect();
        if ids.is_empty() {
            *self.0.lock().unwrap_or_else(|p| p.into_inner()) = None;
            crate::ui::set_tray_overlay_hidden(app, false);
            if let Some(w) = app.get_webview_window(OVERLAY) {
                let _ = w.destroy();
            }
            return;
        }
        {
            let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(inner) = g.as_mut() {
                let fresh = ids.iter().any(|id| !inner.conn_ids.contains(id));
                inner.conn_ids = ids;
                if fresh {
                    inner.st = lg::on_new_session(inner.st, now_ms());
                }
                let _ = app.emit_to(OVERLAY, "overlay:sessions", list);
                let tray = apply(app, inner, false);
                drop(g);
                update_tray(app, tray);
                return;
            }
        }
        // 新建：显示器信息、建窗口都要等主线程，不能持锁做（主线程可能在等这把锁）
        let all = screens(app);
        let Some((anchor, restored, idx)) = lg::restore_anchor(load_saved(app).as_ref(), &all) else {
            log::warn!("[overlay] 取不到显示器信息，不显示悬浮条");
            return;
        };
        let (display, wa, scale) = all[idx];
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let inner = Inner {
            gen,
            st: lg::initial_state(now_ms()),
            anchor,
            screen: Screen { display, wa, scale },
            conn_ids: ids,
            measured: None,
            set_bounds: None,
            last_view: None,
            ready: false,
            can_hide: app.try_state::<Mutex<crate::ui::TrayItems>>().is_some(),
            pending_save: None,
        };
        log::info!("[overlay] 显示被控提示条（{}位置）", if restored { "上次的" } else { "默认" });
        let b = inner.bounds(true);
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(inner);
        let builder = WebviewWindowBuilder::new(app, OVERLAY, WebviewUrl::App("overlay/overlay.html".into()))
            .title(crate::brand::DISPLAY_NAME)
            .inner_size(b.w / scale, b.h / scale)
            .position(b.x / scale, b.y / scale)
            .decorations(false)
            .resizable(false)
            .minimizable(false)
            .maximizable(false)
            .skip_taskbar(true)
            .shadow(false)
            .always_on_top(true)
            .visible_on_all_workspaces(true)
            .focused(false)
            .visible(false)
            .initialization_script(crate::ui::boot_script("overlay"));
        // Windows 窗口透明（圆角外透出桌面）；mac 透明窗口要私有 API，改用与条子相同的深色背景
        #[cfg(windows)]
        let builder = builder.transparent(true).background_color(tauri::window::Color(0, 0, 0, 0));
        #[cfg(not(windows))]
        let builder = builder.background_color(tauri::window::Color(24, 24, 28, 255));
        if let Err(e) = crate::ui::with_data_dir(builder, app).build() {
            log::error!("[session] 创建悬浮条失败 {e}");
            *self.0.lock().unwrap_or_else(|p| p.into_inner()) = None;
            return;
        }
        self.with(app, |inner| apply(app, inner, true));
        let app2 = app.clone();
        let _ = std::thread::Builder::new().name("ppdesk-overlay".into()).spawn(move || poll_loop(app2, gen));
    }

    /// 页面加载完成：从现在开始完整显示 3 秒
    pub fn ready(&self, app: &AppHandle) {
        self.with(app, |inner| {
            inner.ready = true;
            if !matches!(inner.st.mode, Mode::Hidden) {
                inner.st = lg::on_new_session(inner.st, now_ms());
            }
            apply(app, inner, true)
        });
    }

    /// 页面量出的完整条宽度
    pub fn set_width(&self, app: &AppHandle, w: f64) {
        self.with(app, |inner| {
            if w.is_finite() && w > 0.0 && w < 4000.0 && inner.measured != Some(w) {
                inner.measured = Some(w);
                return apply(app, inner, false);
            }
            None
        });
    }

    /// 条上的「隐藏」：只有本机用户能隐藏（远程输入后 1.5 秒内点的不生效）
    pub fn hide(&self, app: &AppHandle) {
        if ppdesk_input::since_remote_input().is_some_and(|d| d < HIDE_GUARD) {
            log::info!("[overlay] 远程输入刚发生，不能隐藏提示条");
            let _ = app.emit_to(OVERLAY, "overlay:notice", json!({"msg": "对方正在操作，只能由本机用户隐藏提示条", "ms": 4000}));
            return;
        }
        self.with(app, |inner| {
            if !inner.can_hide {
                return None;
            }
            log::info!("[overlay] 本机用户隐藏了提示条（托盘可重新显示）");
            inner.st = lg::hide(inner.st);
            apply(app, inner, false)
        });
    }

    /// 右键提示条（完整条或小标签）：弹「隐藏提示条 / 断开此远程控制 / 全部断开」菜单，
    /// 与 Electron 版 3577447 / 6c525c7 相同。菜单点击在 [`crate::ui::setup_menu`] 的 on_menu_event 里按 `ovm:` 前缀分派
    pub fn context_menu(&self, app: &AppHandle, conn_id: Option<&str>) {
        let (can_hide, ids) = {
            let g = self.0.lock().unwrap_or_else(|p| p.into_inner());
            let Some(inner) = g.as_ref() else { return };
            (inner.can_hide, inner.conn_ids.clone())
        };
        // 只认当前确实在被控的会话
        let conn_id = conn_id.filter(|c| ids.iter().any(|x| x == c));
        let items = lg::context_menu_items(can_hide, conn_id, ids.len());
        if items.is_empty() {
            return;
        }
        let Some(w) = app.get_webview_window(OVERLAY) else { return };
        let built: tauri::Result<tauri::menu::Menu<tauri::Wry>> = (|| {
            let menu = tauri::menu::Menu::new(app)?;
            for (a, label) in &items {
                menu.append(&tauri::menu::MenuItem::with_id(app, a.id(), *label, true, None::<&str>)?)?;
            }
            Ok(menu)
        })();
        match built {
            Ok(menu) => {
                if let Err(e) = w.popup_menu(&menu) {
                    log::warn!("[overlay] 弹出右键菜单失败 {e}");
                }
            }
            Err(e) => log::warn!("[overlay] 建右键菜单失败 {e}"),
        }
    }

    /// 点小标签：展开成完整条
    pub fn expand(&self, app: &AppHandle) {
        self.with(app, |inner| {
            let next = lg::expand(inner.st);
            if next == inner.st {
                return None;
            }
            inner.st = next;
            apply(app, inner, false)
        });
    }

    /// 托盘「显示提示条」
    pub fn show(&self, app: &AppHandle) {
        self.with(app, |inner| {
            inner.st = lg::show(now_ms());
            apply(app, inner, false)
        });
    }

    /// 窗口移动：和程序设置的位置差超过 2px 就是用户拖动的，记下新位置（停下 0.5 秒后写文件）
    pub fn moved(&self, app: &AppHandle) {
        let Some(w) = app.get_webview_window(OVERLAY) else { return };
        let (Ok(pos), Ok(size)) = (w.outer_position(), w.outer_size()) else { return };
        let b = rect_of(pos, size);
        let Some(scr) = screen_for(app, b) else { return };
        // 程序自己 set_position 时（持锁）可能同步触发 Moved：拿不到锁就是程序移动，跳过（也避免自锁）
        let Ok(mut g) = self.0.try_lock() else { return };
        let Some(inner) = g.as_mut() else { return };
        if inner.set_bounds.is_some_and(|s| (s.x - b.x).abs() <= 2.0 && (s.y - b.y).abs() <= 2.0) {
            return;
        }
        let expanded = lg::view(&inner.st).expanded;
        let a = lg::anchor_from_bounds(b, scr.wa, expanded, scr.scale);
        inner.set_bounds = Some(b);
        inner.anchor = a;
        inner.pending_save = Some((lg::to_saved(&a, scr.display), Instant::now()));
        inner.screen = scr;
    }
}

static GEN: AtomicU64 = AtomicU64::new(0);

fn poll_loop(app: AppHandle, gen: u64) {
    loop {
        std::thread::sleep(POLL);
        let mgr = app.state::<OverlayMgr>();
        let Some(w) = app.get_webview_window(OVERLAY) else { return };
        // 读鼠标 / 窗口位置要等主线程：先读，再拿锁
        let inside = match (app.cursor_position(), w.outer_position(), w.outer_size()) {
            (Ok(c), Ok(p), Ok(s)) => w.is_visible().unwrap_or(false) && rect_of(p, s).contains(c.x, c.y),
            _ => false,
        };
        let mut save = None;
        let mut g = mgr.0.lock().unwrap_or_else(|p| p.into_inner());
        let Some(inner) = g.as_mut().filter(|i| i.gen == gen) else { return };
        if inner.pending_save.as_ref().is_some_and(|(_, t)| t.elapsed() >= Duration::from_millis(500)) {
            save = inner.pending_save.take().map(|(s, _)| s);
        }
        let mut tray = None;
        if inner.ready {
            let next = lg::tick(inner.st, now_ms(), inside);
            if next != inner.st {
                inner.st = next;
                tray = apply(&app, inner, false);
            }
        }
        drop(g);
        update_tray(&app, tray);
        if let Some(s) = save {
            store_saved(&app, &s);
        }
    }
}
