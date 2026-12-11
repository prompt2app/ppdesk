//! 被控端屏幕分辨率：列出支持的分辨率、按控制端要求修改、会话结束自动恢复原分辨率。
//! 逐条对照 Electron 版 `src/main/resolution.js`（列表过滤 / 去重、挑选具体模式、恢复文件、操作排队），系统调用在
//! [`ppdesk_media::resolution`]。
//!
//! 原分辨率在第一次修改前写进 `<userData>/resolution-restore.json`，恢复成功后删掉；
//! 程序崩溃或被强制结束后，下次启动发现残留就先恢复（[`restore_all`]）。
//! 所有读写都在一把全局锁里串行执行（也保证「改」和「恢复」不交错），调用方要放在 `spawn_blocking` 里。

use ppdesk_media::resolution::{self as sys, ApplyError, Mode};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// 只列宽度 ≥1024 的常用档（当前值例外）
pub const MIN_WIDTH: u32 = 1024;
/// 刷新率与当前相差这么多以内算「相近」（59.94 与 60）
const HZ_TOLERANCE: f64 = 1.5;
pub const RESTORE_FILE: &str = "resolution-restore.json";
/// 发给控制端的档数上限（与 host.js / viewer.js 一致）
pub const MAX_MODES: usize = 80;

/// 读写分辨率的系统接口（测试里换成假的）
pub trait Provider {
    fn platform(&self) -> &'static str;
    fn support(&self) -> Result<(), &'static str>;
    fn query(&self, device: &str) -> Option<(Mode, Vec<Mode>)>;
    fn apply(&self, device: &str, mode: &Mode, restore: bool) -> Result<(), ApplyError>;
}

pub struct SysProvider;

impl Provider for SysProvider {
    fn platform(&self) -> &'static str {
        if cfg!(windows) {
            "win"
        } else if cfg!(target_os = "macos") {
            "mac"
        } else {
            "none"
        }
    }
    fn support(&self) -> Result<(), &'static str> {
        sys::support()
    }
    fn query(&self, device: &str) -> Option<(Mode, Vec<Mode>)> {
        sys::query(device)
    }
    fn apply(&self, device: &str, mode: &Mode, restore: bool) -> Result<(), ApplyError> {
        sys::apply(device, mode, restore)
    }
}

/// 菜单里的一档
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuMode {
    pub w: u32,
    pub h: u32,
    pub current: bool,
    pub native: bool,
}

fn is_mode(m: &Mode) -> bool {
    m.w > 0 && m.h > 0
}

fn hz_close(a: f64, b: f64) -> bool {
    // 刷新率未知（0）时不按刷新率过滤（mac 内建屏、部分虚拟显示器报 0）
    if a.is_nan() || b.is_nan() || a <= 0.0 || b <= 0.0 {
        return true;
    }
    (a - b).abs() <= HZ_TOLERANCE
}

/// mac：像素宽 > 逻辑宽
fn hidpi(m: &Mode) -> bool {
    m.pw > m.w
}

/// 一个模式能不能出现在菜单里 / 被控制端选中：当前宽×高总可以；
/// 其它的要求宽 ≥1024、刷新率与当前相近、色深与当前相同。filter_modes（列表）和 set（修改）共用
pub fn eligible(m: &Mode, cur: &Mode) -> bool {
    if !is_mode(m) {
        return false;
    }
    if m.w == cur.w && m.h == cur.h {
        return true;
    }
    if m.w < MIN_WIDTH || !hz_close(m.hz, cur.hz) {
        return false;
    }
    !(cur.bpp > 0 && m.bpp > 0 && m.bpp != cur.bpp)
}

/// 原始模式 → 菜单档：按宽×高去重、按面积降序；当前值总是保留。
/// 系统没标「推荐」时（Windows），把面积最大的一档当作推荐（一般就是屏幕原始分辨率）
pub fn filter_modes(raw: &[Mode], cur: &Mode) -> Vec<MenuMode> {
    let mut list: Vec<MenuMode> = vec![];
    let mut any_native = false;
    for m in raw.iter().filter(|m| is_mode(m)) {
        any_native |= m.native;
        if !eligible(m, cur) {
            continue;
        }
        let is_cur = m.w == cur.w && m.h == cur.h;
        match list.iter_mut().find(|e| e.w == m.w && e.h == m.h) {
            Some(e) => {
                e.current |= is_cur;
                e.native |= m.native;
            }
            None => list.push(MenuMode { w: m.w, h: m.h, current: is_cur, native: m.native }),
        }
    }
    if is_mode(cur) && !list.iter().any(|e| e.w == cur.w && e.h == cur.h) {
        list.push(MenuMode { w: cur.w, h: cur.h, current: true, native: cur.native });
    }
    list.sort_by(|a, b| (b.w as u64 * b.h as u64).cmp(&(a.w as u64 * a.h as u64)).then(b.w.cmp(&a.w)));
    if !any_native && !list.iter().any(|x| x.native) {
        if let Some(f) = list.first_mut() {
            f.native = true;
        }
    }
    list
}

/// 按宽×高挑一个具体模式去设置：优先与当前同样是 / 不是 HiDPI（mac），其次色深相同、刷新率最接近当前，再其次刷新率更高
pub fn pick_variant(raw: &[Mode], w: u32, h: u32, cur: &Mode) -> Option<Mode> {
    let score = |m: &Mode| {
        (
            (hidpi(m) != hidpi(cur)) as u8,
            (cur.bpp > 0 && m.bpp > 0 && m.bpp != cur.bpp) as u8,
            if cur.hz > 0.0 && m.hz > 0.0 { (m.hz - cur.hz).abs() } else { 0.0 },
            -m.hz,
        )
    };
    raw.iter()
        .filter(|m| is_mode(m) && m.w == w && m.h == h)
        .min_by(|a, b| score(a).partial_cmp(&score(b)).unwrap_or(std::cmp::Ordering::Equal))
        .copied()
}

pub fn same_mode(a: &Mode, b: &Mode) -> bool {
    if !is_mode(a) || !is_mode(b) || a.w != b.w || a.h != b.h {
        return false;
    }
    if a.pw > 0 && b.pw > 0 && a.pw != b.pw {
        return false;
    }
    !(a.hz > 0.0 && b.hz > 0.0 && (a.hz - b.hz).abs() > 0.5)
}

// ---------------------------------------------------------------- 恢复文件

fn mode_json(m: &Mode) -> Value {
    json!({"w": m.w, "h": m.h, "pw": m.pw, "ph": m.ph, "hz": m.hz, "bpp": m.bpp})
}

fn mode_from(v: &Value) -> Option<Mode> {
    let u = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let m = Mode {
        w: u("w"),
        h: u("h"),
        pw: u("pw"),
        ph: u("ph"),
        hz: v.get("hz").and_then(|x| x.as_f64()).unwrap_or(0.0),
        bpp: u("bpp"),
        native: false,
    };
    is_mode(&m).then_some(m)
}

/// `<userData>/resolution-restore.json`：{ entries: { [设备]: { device, displayId, platform, mode, savedAt } } }，写文件用 tmp + rename
pub struct RestoreStore {
    file: PathBuf,
}

impl RestoreStore {
    pub fn new(dir: &Path) -> RestoreStore {
        RestoreStore { file: dir.join(RESTORE_FILE) }
    }

    fn read(&self) -> Map<String, Value> {
        std::fs::read(&self.file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| v.get("entries").and_then(|e| e.as_object()).cloned())
            .unwrap_or_default()
    }

    fn write(&self, entries: Map<String, Value>) {
        if entries.is_empty() {
            let _ = std::fs::remove_file(&self.file);
            return;
        }
        let tmp = self.file.with_extension("json.tmp");
        if let Some(d) = self.file.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let body = serde_json::to_vec_pretty(&json!({"entries": entries})).unwrap_or_default();
        if let Err(e) = std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, &self.file)) {
            log::warn!("[分辨率] 写恢复记录失败 {e}");
        }
    }

    pub fn devices(&self) -> Vec<String> {
        self.read().keys().cloned().collect()
    }

    /// Some(Some(mode)) 有记录；Some(None) 记录损坏；None 没有记录
    pub fn get(&self, device: &str) -> Option<Option<Mode>> {
        self.read().get(device).map(|e| e.get("mode").and_then(mode_from))
    }

    pub fn put(&self, device: &str, display_id: &str, platform: &str, mode: &Mode) {
        let mut e = self.read();
        let saved = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        e.insert(
            device.into(),
            json!({"device": device, "displayId": display_id, "platform": platform, "mode": mode_json(mode), "savedAt": saved}),
        );
        self.write(e);
    }

    pub fn remove(&self, device: &str) {
        let mut e = self.read();
        if e.remove(device).is_some() {
            self.write(e);
        }
    }
}

// ---------------------------------------------------------------- 管理器

/// owner 为被控会话的 connId：同一显示器被多个会话改过时，最后一个会话结束才恢复
pub struct Manager<P: Provider> {
    provider: P,
    store: RestoreStore,
    owners: HashMap<String, HashSet<String>>,
}

fn reason_of(no: &'static str) -> &'static str {
    if no == "rdp" {
        "rdp"
    } else {
        "unsupported"
    }
}

impl<P: Provider> Manager<P> {
    pub fn new(provider: P, dir: &Path) -> Self {
        Manager { provider, store: RestoreStore::new(dir), owners: HashMap::new() }
    }

    fn add_owner(&mut self, device: &str, owner: &str) {
        self.owners.entry(device.into()).or_default().insert(owner.into());
    }

    fn restore_device(&mut self, device: &str, why: &str) -> Value {
        self.owners.remove(device);
        let Some(entry) = self.store.get(device) else { return json!({"ok": true}) };
        let Some(mode) = entry else {
            // 记录损坏：没法恢复，删掉，免得每次启动、退出都卡在这一项上
            self.store.remove(device);
            log::warn!("[分辨率] 恢复记录无效，已删除 {device} {why}");
            return json!({"ok": false, "reason": "failed", "msg": "恢复记录无效"});
        };
        if let Some((cur, _)) = self.provider.query(device) {
            if same_mode(&cur, &mode) {
                self.store.remove(device);
                log::info!("[分辨率] 已是原分辨率，无需恢复 {device} {}×{} {why}", mode.w, mode.h);
                return json!({"ok": true});
            }
        }
        match self.provider.apply(device, &mode, true) {
            // 显示器已拔掉 / 重启后找不到：修改只在本次登录有效，已无需恢复
            Ok(()) | Err(ApplyError { gone: true, .. }) => {
                self.store.remove(device);
                log::info!("[分辨率] 已恢复原分辨率 {device} {}×{} {why}", mode.w, mode.h);
                json!({"ok": true})
            }
            Err(e) => {
                log::warn!("[分辨率] 恢复原分辨率失败（下次启动再试）{device} {} {} {why}", e.code, e.msg);
                json!({"ok": false, "reason": "failed", "msg": e.msg})
            }
        }
    }

    /// 列出某显示器支持的分辨率：{supported, reason, modes:[{w,h,cur,rec}], current:{w,h}, original:{w,h}|null}（res-list 的字段）
    pub fn list(&mut self, device: &str) -> Value {
        if let Err(no) = self.provider.support() {
            return json!({"supported": false, "reason": reason_of(no)});
        }
        let Some((cur, raw)) = self.provider.query(device).filter(|(c, _)| is_mode(c)) else {
            return json!({"supported": false, "reason": "no-device"});
        };
        let modes: Vec<Value> = filter_modes(&raw, &cur)
            .iter()
            .take(MAX_MODES)
            .map(|m| json!({"w": m.w, "h": m.h, "cur": m.current, "rec": m.native}))
            .collect();
        let original = match self.store.get(device) {
            Some(Some(o)) if !same_mode(&o, &cur) => json!({"w": o.w, "h": o.h}),
            _ => Value::Null,
        };
        json!({"supported": true, "reason": "", "modes": modes, "current": {"w": cur.w, "h": cur.h}, "original": original})
    }

    /// 把某显示器改成 w×h（必须是 list 列出的档）：{ok, w, h, reason, msg}
    pub fn set(&mut self, owner: &str, device: &str, w: u32, h: u32) -> Value {
        let fail = |reason: &str, msg: &str| json!({"ok": false, "w": w, "h": h, "reason": reason, "msg": msg});
        if let Err(no) = self.provider.support() {
            return fail(reason_of(no), "");
        }
        let Some((cur, raw)) = self.provider.query(device).filter(|(c, _)| is_mode(c)) else { return fail("no-device", "") };
        // 只在菜单列出的档里挑，控制端不能借此设成 800×600、低色深、异常刷新率等
        let raw: Vec<Mode> = raw.into_iter().filter(|m| eligible(m, &cur)).collect();
        let Some(target) = pick_variant(&raw, w, h, &cur) else { return fail("bad-mode", "") };
        if same_mode(&target, &cur) {
            if self.store.get(device).is_some() {
                self.add_owner(device, owner);
            }
            return json!({"ok": true, "w": w, "h": h, "same": true});
        }
        let fresh = self.store.get(device).is_none();
        if fresh {
            // 先把原分辨率落盘，再改（改到一半崩溃，下次启动也能恢复）
            self.store.put(device, device, self.provider.platform(), &cur);
        }
        if let Err(e) = self.provider.apply(device, &target, false) {
            if fresh {
                // 失败也可能已经改了：再读一次，确认还是原分辨率才删恢复记录，否则记到本会话名下，会话结束时照常恢复
                match self.provider.query(device) {
                    Some((now, _)) if same_mode(&now, &cur) => self.store.remove(device),
                    _ => self.add_owner(device, owner),
                }
            }
            log::warn!("[分辨率] 修改失败 {device} {w}×{h} {} {}", e.code, e.msg);
            return fail("failed", &e.msg);
        }
        self.add_owner(device, owner);
        log::info!("[分辨率] 已修改 {device} {}×{} → {w}×{h} 会话 {owner}", cur.w, cur.h);
        json!({"ok": true, "w": w, "h": h})
    }

    /// 立即恢复某显示器的原分辨率（控制端点「恢复原分辨率」）
    pub fn reset(&mut self, device: &str) -> Value {
        if self.store.get(device).is_none() {
            return json!({"ok": true, "same": true});
        }
        self.restore_device(device, "控制端要求恢复")
    }

    /// 会话结束：它改过的显示器里，已没有其它会话在用的，恢复原分辨率；返回是否恢复过
    pub fn release(&mut self, owner: &str, why: &str) -> bool {
        let devs: Vec<String> =
            self.owners.iter_mut().filter_map(|(d, set)| (set.remove(owner) && set.is_empty()).then(|| d.clone())).collect();
        for d in &devs {
            self.restore_device(d, why);
        }
        !devs.is_empty()
    }

    /// 恢复所有改过的分辨率（启动时处理上次残留、退出程序时）
    pub fn restore_all(&mut self, why: &str) {
        for d in self.store.devices() {
            self.restore_device(&d, why);
        }
    }
}

// ---------------------------------------------------------------- 全局实例

static MGR: Mutex<Option<Manager<SysProvider>>> = Mutex::new(None);

fn with<R>(dir: &Path, f: impl FnOnce(&mut Manager<SysProvider>) -> R) -> R {
    let mut g = MGR.lock().unwrap_or_else(|p| p.into_inner());
    let m = g.get_or_insert_with(|| Manager::new(SysProvider, dir));
    f(m)
}

/// 以下都是阻塞调用（系统切换分辨率要一两秒），放在 spawn_blocking 里
pub fn list(dir: &Path, device: &str) -> Value {
    with(dir, |m| m.list(device))
}
pub fn set(dir: &Path, owner: &str, device: &str, w: u32, h: u32) -> Value {
    with(dir, |m| m.set(owner, device, w, h))
}
pub fn reset(dir: &Path, device: &str) -> Value {
    with(dir, |m| m.reset(device))
}
pub fn release(dir: &Path, owner: &str, why: &str) -> bool {
    with(dir, |m| m.release(owner, why))
}
pub fn restore_all(dir: &Path, why: &str) {
    with(dir, |m| m.restore_all(why))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn m(w: u32, h: u32, hz: f64) -> Mode {
        Mode { w, h, hz, bpp: 32, ..Default::default() }
    }

    #[test]
    fn filter_dedupes_and_sorts() {
        let cur = m(1920, 1080, 60.0);
        let raw =
            [m(1920, 1080, 60.0), m(1920, 1080, 30.0), m(1280, 720, 60.0), m(1280, 720, 59.0), m(800, 600, 60.0), m(2560, 1440, 144.0)];
        let l = filter_modes(&raw, &cur);
        assert_eq!(l.iter().map(|x| (x.w, x.h)).collect::<Vec<_>>(), vec![(1920, 1080), (1280, 720)], "800 太小、144Hz 与当前不相近");
        assert!(l[0].current && l[0].native, "没标推荐时面积最大的当推荐");
        // 当前值不在列表里也保留
        let l = filter_modes(&[m(1280, 720, 60.0)], &m(800, 600, 60.0));
        assert!(l.iter().any(|x| x.w == 800 && x.current));
    }

    #[test]
    fn pick_prefers_same_hidpi_and_hz() {
        let cur = Mode { w: 1728, h: 1117, pw: 3456, ph: 2234, hz: 120.0, ..Default::default() };
        let lo = Mode { w: 1440, h: 900, pw: 1440, ph: 900, hz: 120.0, ..Default::default() };
        let hi60 = Mode { w: 1440, h: 900, pw: 2880, ph: 1800, hz: 60.0, ..Default::default() };
        let hi120 = Mode { hz: 120.0, ..hi60 };
        assert_eq!(pick_variant(&[lo, hi60, hi120], 1440, 900, &cur), Some(hi120));
        assert_eq!(pick_variant(&[lo, hi60], 1440, 900, &cur), Some(hi60));
        assert_eq!(pick_variant(&[lo], 1280, 800, &cur), None);
    }

    struct Fake {
        cur: RefCell<Mode>,
        modes: Vec<Mode>,
        support: Result<(), &'static str>,
        fail: bool,
        log: RefCell<Vec<(u32, u32, bool)>>,
    }

    impl Provider for &Fake {
        fn platform(&self) -> &'static str {
            "mock"
        }
        fn support(&self) -> Result<(), &'static str> {
            self.support
        }
        fn query(&self, device: &str) -> Option<(Mode, Vec<Mode>)> {
            (device == "d1").then(|| (*self.cur.borrow(), self.modes.clone()))
        }
        fn apply(&self, _: &str, mode: &Mode, restore: bool) -> Result<(), ApplyError> {
            self.log.borrow_mut().push((mode.w, mode.h, restore));
            if self.fail {
                return Err(ApplyError { code: -1, msg: "显卡驱动拒绝了这个分辨率".into(), gone: false });
            }
            *self.cur.borrow_mut() = *mode;
            Ok(())
        }
    }

    fn fake() -> Fake {
        Fake {
            cur: RefCell::new(m(1920, 1080, 60.0)),
            modes: vec![m(1920, 1080, 60.0), m(1600, 900, 60.0), m(1280, 720, 60.0), m(800, 600, 60.0)],
            support: Ok(()),
            fail: false,
            log: RefCell::new(vec![]),
        }
    }

    #[test]
    fn set_then_release_restores() {
        let dir = std::env::temp_dir().join(format!("ppdesk-res-{}", uuid::Uuid::new_v4().simple()));
        let f = fake();
        let mut mgr = Manager::new(&f, &dir);
        let l = mgr.list("d1");
        assert_eq!(l["supported"], true);
        assert_eq!(l["modes"].as_array().unwrap().len(), 3);
        assert_eq!(l["original"], Value::Null);
        assert_eq!(mgr.set("c1", "d1", 800, 600)["reason"], "bad-mode", "不在菜单里的档不能设");
        assert_eq!(mgr.set("c1", "d1", 1280, 720)["ok"], true);
        assert!(dir.join(RESTORE_FILE).exists(), "改之前先记下原分辨率");
        assert_eq!(mgr.list("d1")["original"], json!({"w": 1920, "h": 1080}));
        // 另一个会话也改过：第一个会话结束时不恢复
        assert_eq!(mgr.set("c2", "d1", 1600, 900)["ok"], true);
        assert!(!mgr.release("c1", "test"));
        assert!(mgr.release("c2", "test"));
        assert_eq!(*f.cur.borrow(), m(1920, 1080, 60.0));
        assert!(!dir.join(RESTORE_FILE).exists(), "恢复后删掉记录");
        assert_eq!(f.log.borrow().last(), Some(&(1920, 1080, true)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftover_restored_on_start_and_reset() {
        let dir = std::env::temp_dir().join(format!("ppdesk-res-{}", uuid::Uuid::new_v4().simple()));
        let f = fake();
        {
            let mut mgr = Manager::new(&f, &dir);
            mgr.set("c1", "d1", 1280, 720);
        } // 模拟崩溃：没 release
        let mut mgr = Manager::new(&f, &dir);
        mgr.restore_all("启动");
        assert_eq!(f.cur.borrow().w, 1920);
        assert_eq!(mgr.reset("d1")["same"], true, "没改过时恢复什么也不做");
        mgr.set("c1", "d1", 1600, 900);
        assert_eq!(mgr.reset("d1")["ok"], true);
        assert_eq!(f.cur.borrow().w, 1920);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsupported_and_failures() {
        let dir = std::env::temp_dir().join(format!("ppdesk-res-{}", uuid::Uuid::new_v4().simple()));
        let f = Fake { support: Err("rdp"), ..fake() };
        assert_eq!(Manager::new(&f, &dir).list("d1"), json!({"supported": false, "reason": "rdp"}));
        let f = fake();
        assert_eq!(Manager::new(&f, &dir).list("nope")["reason"], "no-device");
        let f = Fake { fail: true, ..fake() };
        let mut mgr = Manager::new(&f, &dir);
        let r = mgr.set("c1", "d1", 1280, 720);
        assert_eq!((r["ok"].clone(), r["reason"].clone()), (json!(false), json!("failed")));
        assert!(!dir.join(RESTORE_FILE).exists(), "没改成功（仍是原分辨率）就不留记录");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
