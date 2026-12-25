//! PP远程被控端键鼠注入（SPEC-RS §8）：移植 Electron 版 `src/main/input.js`。
//!
//! - 每个被控会话一个 [`InputSession`]（独立线程「ppdesk-input」串行注入，连续的鼠标移动只取最后一个）。
//!   **注入绝不放在拥有窗口的 UI 线程**：远程点到被控端自己窗口的标题栏 / 边框时，系统在拥有窗口的线程里进入模态循环、
//!   一直等鼠标抬起，注入线程若就是它就会「自己等自己」卡死（Electron 版 0.1.7 的真机问题，docs/field-notes.md）。
//!   注入线程不创建窗口，所以主线程卡在模态循环里时「抬起」照常注入，模态循环随即结束；
//!   单个事件注入出错（panic）只丢弃该事件并提示一次，线程继续服务；
//!   记录按下的键和鼠标键，`release-all` / 会话结束时全部抬起，避免「粘键」。
//! - 后端：mac CGEvent（kCGHIDEventTap，按物理键码）、Windows SendInput；
//!   `PPDESK_FAKE_INPUT` 时不注入，写 `<userData>/input-log.jsonl`（字段与 Electron 版完全相同）。
//! - 坐标：控制端发 0~1 的相对坐标，按当前显示器的 `bounds` 映射；mac 是全局逻辑点（Retina 不需要再乘缩放），
//!   Windows 是虚拟桌面的物理像素。

pub mod keymap;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::RawInjector;

use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;

/// 显示器坐标矩形（注入用）
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 注入目标：当前显示器
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub display_id: String,
    pub bounds: Bounds,
}

/// ctrl 通道里的输入事件（已校验、规整，与 host.js handleInput + main.js sanitizeInput 相同的规则）
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    Move { x: f64, y: f64 },
    Button { down: bool, b: u8, n: Option<u8> },
    Wheel { dx: f64, dy: f64 },
    Key { down: bool, code: String, key: String },
    Combo { keys: Vec<String> },
    ReleaseAll,
}

const MAX_STR: usize = 64;

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(|x| x.as_f64()).filter(|x| x.is_finite())
}

fn short_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(|x| x.as_str()).filter(|s| s.chars().count() <= MAX_STR)
}

impl InputEvent {
    /// ctrl 消息 → 输入事件；不是输入或参数不合法返回 None
    pub fn parse(msg: &Value) -> Option<InputEvent> {
        let t = msg.get("t")?.as_str()?;
        Some(match t {
            "mm" => InputEvent::Move { x: num(msg.get("x"))?.clamp(0.0, 1.0), y: num(msg.get("y"))?.clamp(0.0, 1.0) },
            "md" | "mu" => {
                let b = msg.get("b")?.as_u64().filter(|b| *b <= 2)? as u8;
                let n =
                    if t == "md" { msg.get("n").and_then(|n| n.as_u64()).filter(|n| *n == 2 || *n == 3).map(|n| n as u8) } else { None };
                InputEvent::Button { down: t == "md", b, n }
            }
            "wh" => {
                let dx = num(msg.get("dx")).unwrap_or(0.0).clamp(-10000.0, 10000.0);
                let dy = num(msg.get("dy")).unwrap_or(0.0).clamp(-10000.0, 10000.0);
                if dx == 0.0 && dy == 0.0 {
                    return None;
                }
                InputEvent::Wheel { dx, dy }
            }
            "kd" | "ku" => {
                let code = short_str(msg.get("code")).filter(|c| !c.is_empty())?.to_string();
                let key = short_str(msg.get("key")).unwrap_or("").to_string();
                InputEvent::Key { down: t == "kd", code, key }
            }
            "combo" => {
                let arr = msg.get("keys")?.as_array()?;
                let keys: Vec<String> = arr.iter().filter_map(|k| k.as_str()).take(8).map(String::from).collect();
                if keys.is_empty() || keys.iter().any(|k| k.is_empty() || k.chars().count() > MAX_STR) {
                    return None;
                }
                InputEvent::Combo { keys }
            }
            "release-all" => InputEvent::ReleaseAll,
            _ => return None,
        })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            InputEvent::Move { .. } => "mm",
            InputEvent::Button { down: true, .. } => "md",
            InputEvent::Button { down: false, .. } => "mu",
            InputEvent::Wheel { .. } => "wh",
            InputEvent::Key { down: true, .. } => "kd",
            InputEvent::Key { down: false, .. } => "ku",
            InputEvent::Combo { .. } => "combo",
            InputEvent::ReleaseAll => "release-all",
        }
    }
}

/// 控制端消息里的 fromPlatform（≤16 字符）
pub fn from_platform_of(msg: &Value) -> Option<String> {
    msg.get("fromPlatform").and_then(|v| v.as_str()).filter(|s| s.chars().count() <= 16).map(String::from)
}

/// 选用哪个平台做修饰键转换（与 session-manager.js hostInput 相同）：
/// 快捷键菜单的组合键按被控端系统编写，viewer 以 fromPlatform 标明，优先采用；其余优先用会话里控制端的系统
pub fn effective_from_platform<'a>(evt: &InputEvent, peer_platform: &'a str, msg_from: Option<&'a str>) -> &'a str {
    let msg_from = msg_from.filter(|s| !s.is_empty());
    let peer = Some(peer_platform).filter(|s| !s.is_empty());
    match evt {
        InputEvent::Combo { .. } => msg_from.or(peer).unwrap_or(""),
        _ => peer.or(msg_from).unwrap_or(""),
    }
}

/// 相对坐标 → 显示器坐标（留 1px 余量，避免落到相邻显示器；与 input.js mapPoint 相同）
pub fn map_point(b: &Bounds, x: f64, y: f64) -> (f64, f64) {
    let cx = x.clamp(0.0, 1.0);
    let cy = y.clamp(0.0, 1.0);
    let px = b.x + (cx * b.width).min(b.width - 1.0);
    let py = b.y + (cy * b.height).min(b.height - 1.0);
    (px.round(), py.round())
}

/// 滚轮量（与 input.js scrollAmount 相同）：mac 按像素，Windows 按 WHEEL_DELTA(120)≈100px，其它按格
pub fn scroll_amount(delta: f64, host_platform: &str) -> i32 {
    let a = delta.abs();
    if a == 0.0 {
        return 0;
    }
    let v = match host_platform {
        "mac" => a.round(),
        "win" => (a * 1.2).round(),
        _ => (a / 100.0).round(),
    };
    v.max(1.0).min(i32::MAX as f64) as i32
}

/// 是否 Ctrl+Alt+Del（Windows 不允许程序模拟）
pub fn is_ctrl_alt_del(keys: &[String]) -> bool {
    let (mut c, mut a, mut d) = (false, false, false);
    for k in keys {
        let k = k.trim_end_matches("Left").trim_end_matches("Right");
        match k {
            "Control" => c = true,
            "Alt" => a = true,
            "Delete" | "NumpadDecimal" => d = true,
            _ => {}
        }
    }
    c && a && d
}

pub type ToastFn = Arc<dyn Fn(String) + Send + Sync>;

#[derive(Clone)]
pub struct InputConfig {
    pub conn_id: String,
    /// 本机：'mac' | 'win' | 'linux'
    pub host_platform: String,
    /// 测试模式：不注入，写这个文件（`<userData>/input-log.jsonl`）
    pub fake_log: Option<PathBuf>,
    /// 测试用（PPDESK_FAKE_PANIC=input）：处理第一个鼠标按下时故意 panic，验证出错只丢弃该事件
    pub fake_panic: bool,
}

/// 注入出错时给控制端的提示（只提示一次）
pub const PANIC_TOAST: &str = "被控端注入键盘鼠标时出错，已忽略这次操作";

/// 锁屏了又没有锁屏代理时给控制端的提示（每次会话一次）
pub const LOCKED_TOAST: &str = "对方电脑已锁屏，无法输入。请对方解锁，并在 PP远程「设置」里打开「锁屏后也能远程控制」";

/// 系统注入后端（在输入线程里创建和使用）
pub(crate) trait Backend {
    fn move_to(&mut self, x: f64, y: f64);
    /// b：0 左 1 中 2 右；clicks：1~3（mac 用来让系统认出双击 / 三击）
    fn button(&mut self, b: u8, down: bool, clicks: u8);
    /// 已换算好的滚动量（正数 = 向下 / 向右，与浏览器 deltaY/deltaX 同向）
    fn wheel(&mut self, dx: i32, dy: i32);
    fn key(&mut self, key: &keymap::Key, down: bool);
    /// 发 Ctrl+Alt+Del；只有 Windows 锁屏且锁屏代理在时能发，返回是否已发
    fn sas(&mut self) -> bool {
        false
    }
    /// 注入前检查（mac 辅助功能权限、Windows 锁屏）：返回要提示给控制端的话
    fn check(&mut self) -> Option<String> {
        None
    }
}

enum Msg {
    Event(InputEvent, String, Target),
    Stop,
}

/// 最近一次远程输入（任一会话，不含 release-all）的时刻，毫秒（进程内单调时钟，0 = 没有）
static LAST_REMOTE_INPUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CLOCK_BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn clock_ms() -> u64 {
    CLOCK_BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// 距最近一次远程输入过了多久（没有远程输入过返回 None）。悬浮条「隐藏」据此判断是不是本机用户点的：
/// 远程输入后很短时间内的「隐藏」可能是对方点的，不生效（与 Electron 版 4d0a33f 相同，控制端失焦时自动发的 release-all 不算）
pub fn since_remote_input() -> Option<std::time::Duration> {
    match LAST_REMOTE_INPUT_MS.load(std::sync::atomic::Ordering::Relaxed) {
        0 => None,
        t => Some(std::time::Duration::from_millis(clock_ms().saturating_sub(t))),
    }
}

fn note_remote_input(evt: &InputEvent) {
    if !matches!(evt, InputEvent::ReleaseAll) {
        LAST_REMOTE_INPUT_MS.store(clock_ms(), std::sync::atomic::Ordering::Relaxed);
    }
}

/// 一个被控会话的输入注入器
pub struct InputSession {
    tx: mpsc::Sender<Msg>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl InputSession {
    pub fn new(cfg: InputConfig, toast: ToastFn) -> InputSession {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("ppdesk-input".into()).spawn(move || run(cfg, toast, rx)).ok();
        InputSession { tx, thread }
    }

    /// 处理一个输入事件；`from_platform` 已按 [`effective_from_platform`] 选好
    pub fn handle(&self, evt: InputEvent, from_platform: &str, target: &Target) {
        note_remote_input(&evt);
        let _ = self.tx.send(Msg::Event(evt, from_platform.to_string(), target.clone()));
    }

    pub fn release_all(&self, target: &Target) {
        self.handle(InputEvent::ReleaseAll, "", target);
    }
}

impl Drop for InputSession {
    /// 会话结束：抬起所有按下的键再退出
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct State {
    cfg: InputConfig,
    toast: ToastFn,
    backend: Option<Box<dyn Backend>>,
    log: Option<std::fs::File>,
    /// 按下的键：(转换后的 code, 键)；按下顺序
    keys: Vec<(String, keymap::Key)>,
    buttons: Vec<u8>,
    warned: Vec<&'static str>,
    /// PPDESK_FAKE_PANIC=input 已触发过
    panicked: bool,
}

/// 数字按 JS JSON.stringify 的样子写：整数不带 .0（日志与 Electron 版逐字段一致）
fn jnum(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn make_backend(host_platform: &str) -> Result<Box<dyn Backend>, String> {
    let _ = host_platform;
    #[cfg(target_os = "macos")]
    {
        mac::MacBackend::new().map(|b| Box::new(b) as Box<dyn Backend>)
    }
    #[cfg(windows)]
    {
        win::WinBackend::new().map(|b| Box::new(b) as Box<dyn Backend>)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Err("本平台暂不支持键鼠注入".into())
    }
}

fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "未知错误".into())
}

fn run(cfg: InputConfig, toast: ToastFn, rx: mpsc::Receiver<Msg>) {
    let mut st = State { cfg, toast, backend: None, log: None, keys: vec![], buttons: vec![], warned: vec![], panicked: false };
    if let Some(p) = st.cfg.fake_log.clone() {
        match std::fs::OpenOptions::new().create(true).append(true).open(&p) {
            Ok(f) => st.log = Some(f),
            Err(e) => log::error!("[input] 打开 {} 失败 {e}", p.display()),
        }
    } else {
        match make_backend(&st.cfg.host_platform) {
            Ok(b) => st.backend = Some(b),
            Err(e) => {
                log::error!("[input] 输入注入不可用 {e}");
                st.warn_once("backend", format!("被控端无法注入键盘鼠标：{e}"));
            }
        }
    }
    let mut queue: VecDeque<Msg> = VecDeque::new();
    loop {
        if queue.is_empty() {
            match rx.recv() {
                Ok(m) => queue.push_back(m),
                Err(_) => break,
            }
        }
        while let Ok(m) = rx.try_recv() {
            queue.push_back(m);
        }
        let Some(m) = queue.pop_front() else { continue };
        match m {
            Msg::Stop => break,
            Msg::Event(evt, from, target) => {
                // 连续的鼠标移动只注入最后一个
                if matches!(evt, InputEvent::Move { .. }) && matches!(queue.front(), Some(Msg::Event(InputEvent::Move { .. }, ..))) {
                    continue;
                }
                let kind = evt.kind();
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| st.handle(evt, &from, &target)));
                if let Err(p) = r {
                    log::error!("[input] 注入 {kind} 出错，已丢弃该事件：{}", panic_message(p.as_ref()));
                    st.warn_once("panic", PANIC_TOAST.into());
                }
            }
        }
    }
    if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| st.release_all())) {
        log::error!("[input] 会话结束时抬起按键出错：{}", panic_message(p.as_ref()));
    }
}

impl State {
    fn warn_once(&mut self, key: &'static str, msg: String) {
        if self.warned.contains(&key) {
            return;
        }
        self.warned.push(key);
        (self.toast)(msg);
    }

    fn fake_log(&mut self, t: &str, fields: Value) {
        let Some(f) = self.log.as_mut() else { return };
        let mut m = Map::new();
        m.insert("ts".into(), json!(now_ms()));
        m.insert("connId".into(), json!(self.cfg.conn_id));
        m.insert("t".into(), json!(t));
        if let Value::Object(o) = fields {
            m.extend(o);
        }
        if let Err(e) = writeln!(f, "{}", Value::Object(m)) {
            log::error!("[input] 写 input-log 失败 {e}");
        }
    }

    fn resolve(&self, code: &str, from: &str) -> Option<(String, keymap::Key)> {
        let translated = keymap::translate_modifier(code, from, &self.cfg.host_platform);
        keymap::lookup(translated).map(|k| (translated.to_string(), k))
    }

    fn handle(&mut self, evt: InputEvent, from: &str, target: &Target) {
        if let InputEvent::Combo { keys } = &evt {
            if self.cfg.host_platform == "win" && is_ctrl_alt_del(keys) {
                if self.backend.as_mut().is_some_and(|b| b.sas()) {
                    return;
                }
                (self.toast)("Windows 不允许程序模拟 Ctrl+Alt+Del，已忽略".into());
                let keys = keys.clone();
                self.fake_log("combo", json!({"keys": keys, "ignored": true}));
                return;
            }
        }
        if let InputEvent::ReleaseAll = evt {
            return self.release_all();
        }
        if self.cfg.fake_panic && !self.panicked && matches!(evt, InputEvent::Button { down: true, .. }) {
            self.panicked = true;
            panic!("PPDESK_FAKE_PANIC=input：模拟注入出错");
        }
        if self.log.is_some() {
            return self.handle_fake(evt, from, target);
        }
        // 注入时把后端拿出来（借用规则）；出错也要放回去，否则之后的事件都注入不了
        let Some(mut be) = self.backend.take() else { return };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.inject(be.as_mut(), evt, from, target)));
        self.backend = Some(be);
        if let Err(p) = r {
            std::panic::resume_unwind(p);
        }
    }

    fn inject(&mut self, be: &mut dyn Backend, evt: InputEvent, from: &str, target: &Target) {
        if let Some(w) = be.check() {
            self.warn_once("ax", w);
        }
        let host = self.cfg.host_platform.clone();
        match evt {
            InputEvent::Move { x, y } => {
                let (px, py) = map_point(&target.bounds, x, y);
                be.move_to(px, py);
            }
            InputEvent::Button { down, b, n } => {
                if down {
                    if !self.buttons.contains(&b) {
                        self.buttons.push(b);
                    }
                } else {
                    self.buttons.retain(|x| *x != b);
                }
                be.button(b, down, n.unwrap_or(1));
            }
            InputEvent::Wheel { dx, dy } => {
                let ax = scroll_amount(dx, &host) * dx.signum() as i32;
                let ay = scroll_amount(dy, &host) * dy.signum() as i32;
                be.wheel(ax, ay);
            }
            InputEvent::Key { down, code, .. } => {
                let Some((code, k)) = self.resolve(&code, from) else { return };
                if down {
                    if !self.keys.iter().any(|(c, _)| *c == code) {
                        self.keys.push((code, k));
                    }
                } else {
                    self.keys.retain(|(c, _)| *c != code);
                }
                be.key(&k, down);
            }
            InputEvent::Combo { keys } => {
                let ks: Vec<keymap::Key> = keys.iter().filter_map(|c| self.resolve(c, from)).map(|x| x.1).collect();
                for k in &ks {
                    be.key(k, true);
                }
                for k in ks.iter().rev() {
                    be.key(k, false);
                }
            }
            InputEvent::ReleaseAll => {}
        }
    }

    fn handle_fake(&mut self, evt: InputEvent, from: &str, target: &Target) {
        match evt {
            InputEvent::Move { x, y } => {
                let (px, py) = map_point(&target.bounds, x, y);
                let id = target.display_id.clone();
                self.fake_log("mm", json!({"x": jnum(x), "y": jnum(y), "displayId": id, "px": px as i64, "py": py as i64}));
            }
            InputEvent::Button { down, b, n } => {
                if down {
                    if !self.buttons.contains(&b) {
                        self.buttons.push(b);
                    }
                } else {
                    self.buttons.retain(|x| *x != b);
                }
                let mut f = json!({"b": b});
                if let Some(n) = n {
                    f["n"] = json!(n);
                }
                self.fake_log(if down { "md" } else { "mu" }, f);
            }
            InputEvent::Wheel { dx, dy } => self.fake_log("wh", json!({"dx": jnum(dx), "dy": jnum(dy)})),
            InputEvent::Key { down, code, key } => {
                let r = self.resolve(&code, from);
                let mapped = r.as_ref().map(|x| x.1.name);
                if let Some((c, k)) = r {
                    if down {
                        if !self.keys.iter().any(|(x, _)| *x == c) {
                            self.keys.push((c, k));
                        }
                    } else {
                        self.keys.retain(|(x, _)| *x != c);
                    }
                }
                self.fake_log(if down { "kd" } else { "ku" }, json!({"code": code, "key": key, "mapped": mapped}));
            }
            InputEvent::Combo { keys } => {
                let mapped: Vec<Value> =
                    keys.iter().map(|c| self.resolve(c, from).map(|x| json!(x.1.name)).unwrap_or(Value::Null)).collect();
                self.fake_log("combo", json!({"keys": keys, "mapped": mapped}));
            }
            InputEvent::ReleaseAll => {}
        }
    }

    /// 抬起所有按下的键（后按的先抬）和鼠标键
    fn release_all(&mut self) {
        let keys: Vec<keymap::Key> = self.keys.drain(..).map(|x| x.1).collect();
        let buttons: Vec<u8> = std::mem::take(&mut self.buttons);
        if self.log.is_some() {
            let names: Vec<&str> = keys.iter().map(|k| k.name).collect();
            self.fake_log("release-all", json!({"keys": names, "buttons": buttons}));
            return;
        }
        let Some(be) = self.backend.as_mut() else { return };
        for k in keys.iter().rev() {
            be.key(k, false);
        }
        for b in buttons {
            be.button(b, false, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn remote_input_time_ignores_release_all() {
        note_remote_input(&InputEvent::ReleaseAll);
        // 别的测试可能已经注入过；这里只验证 release-all 不刷新、普通输入会刷新
        let before = since_remote_input();
        std::thread::sleep(std::time::Duration::from_millis(5));
        note_remote_input(&InputEvent::ReleaseAll);
        if let (Some(a), Some(b)) = (before, since_remote_input()) {
            assert!(b >= a, "release-all 不算远程输入");
        }
        note_remote_input(&InputEvent::Move { x: 0.5, y: 0.5 });
        assert!(since_remote_input().unwrap() < std::time::Duration::from_millis(1000));
    }

    #[test]
    fn parse_rules() {
        let p = |v: Value| InputEvent::parse(&v);
        assert_eq!(p(json!({"t":"mm","x":1.5,"y":-1})), Some(InputEvent::Move { x: 1.0, y: 0.0 }));
        assert_eq!(p(json!({"t":"mm","x":"0.5","y":0.5})), None);
        assert_eq!(p(json!({"t":"md","b":2,"n":2})), Some(InputEvent::Button { down: true, b: 2, n: Some(2) }));
        assert_eq!(p(json!({"t":"md","b":0,"n":5})), Some(InputEvent::Button { down: true, b: 0, n: None }));
        assert_eq!(p(json!({"t":"mu","b":0,"n":2})), Some(InputEvent::Button { down: false, b: 0, n: None }));
        assert_eq!(p(json!({"t":"md","b":3})), None);
        assert_eq!(p(json!({"t":"wh","dx":0,"dy":0})), None);
        assert_eq!(p(json!({"t":"wh","dy":99999})), Some(InputEvent::Wheel { dx: 0.0, dy: 10000.0 }));
        assert_eq!(
            p(json!({"t":"kd","code":"KeyA","key":"a"})),
            Some(InputEvent::Key { down: true, code: "KeyA".into(), key: "a".into() })
        );
        assert_eq!(p(json!({"t":"ku","code":""})), None);
        assert_eq!(p(json!({"t":"kd","code":"x".repeat(65)})), None);
        assert_eq!(
            p(json!({"t":"combo","keys":["ControlLeft", 5, "KeyC"]})),
            Some(InputEvent::Combo { keys: vec!["ControlLeft".into(), "KeyC".into()] })
        );
        assert_eq!(p(json!({"t":"combo","keys":[]})), None);
        assert_eq!(p(json!({"t":"combo","keys":["", "KeyC"]})), None);
        assert_eq!(p(json!({"t":"release-all"})), Some(InputEvent::ReleaseAll));
        assert_eq!(p(json!({"t":"ping"})), None);
    }

    #[test]
    fn platform_choice() {
        let k = InputEvent::Key { down: true, code: "KeyA".into(), key: String::new() };
        let c = InputEvent::Combo { keys: vec!["KeyA".into()] };
        assert_eq!(effective_from_platform(&k, "mac", Some("win")), "mac");
        assert_eq!(effective_from_platform(&k, "", Some("win")), "win");
        assert_eq!(effective_from_platform(&c, "mac", Some("win")), "win");
        assert_eq!(effective_from_platform(&c, "mac", None), "mac");
    }

    #[test]
    fn mapping() {
        let b = Bounds { x: 0.0, y: 0.0, width: 1280.0, height: 720.0 };
        assert_eq!(map_point(&b, 0.5, 0.5), (640.0, 360.0));
        assert_eq!(map_point(&b, 1.0, 1.0), (1279.0, 719.0));
        // 第二块屏在左边（负坐标），Retina 屏 bounds 是逻辑点
        let b2 = Bounds { x: -1512.0, y: 0.0, width: 1512.0, height: 982.0 };
        assert_eq!(map_point(&b2, 0.0, 0.0), (-1512.0, 0.0));
        assert_eq!(map_point(&b2, 0.5, 0.25), (-756.0, 246.0));
        assert_eq!(scroll_amount(0.4, "mac"), 1);
        assert_eq!(scroll_amount(-100.0, "win"), 120);
        assert_eq!(scroll_amount(250.0, "linux"), 3);
        assert!(is_ctrl_alt_del(&["ControlLeft".into(), "AltRight".into(), "Delete".into()]));
        assert!(!is_ctrl_alt_del(&["ControlLeft".into(), "Delete".into()]));
    }

    #[test]
    fn fake_log_matches_electron_format() {
        let dir = std::env::temp_dir().join(format!("ppdesk-input-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("input-log.jsonl");
        let _ = std::fs::remove_file(&file);
        let toasts: Arc<Mutex<Vec<String>>> = Arc::default();
        let t2 = toasts.clone();
        let s = InputSession::new(
            InputConfig { conn_id: "c1".into(), host_platform: "win".into(), fake_log: Some(file.clone()), fake_panic: false },
            Arc::new(move |m| t2.lock().unwrap().push(m)),
        );
        let target = Target { display_id: "fake-1".into(), bounds: Bounds { x: 0.0, y: 0.0, width: 1280.0, height: 720.0 } };
        let ev = |v: Value| InputEvent::parse(&v).unwrap();
        s.handle(ev(json!({"t":"mm","x":0.5,"y":0.5})), "mac", &target);
        s.handle(ev(json!({"t":"md","b":0})), "mac", &target);
        s.handle(ev(json!({"t":"md","b":0,"n":2})), "mac", &target);
        s.handle(ev(json!({"t":"kd","code":"MetaLeft","key":"Meta"})), "mac", &target);
        s.handle(ev(json!({"t":"kd","code":"KeyA","key":"a"})), "mac", &target);
        s.handle(ev(json!({"t":"combo","keys":["ControlLeft","AltLeft","Delete"]})), "win", &target);
        s.handle(ev(json!({"t":"combo","keys":["ControlLeft","KeyZ"]})), "win", &target);
        s.handle(ev(json!({"t":"wh","dx":0,"dy":120})), "mac", &target);
        s.handle(ev(json!({"t":"mm","x":1,"y":0.25})), "mac", &target);
        s.release_all(&target);
        drop(s);
        let lines: Vec<Value> = std::fs::read_to_string(&file).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let t: Vec<&str> = lines.iter().map(|l| l["t"].as_str().unwrap()).collect();
        assert_eq!(t, ["mm", "md", "md", "kd", "kd", "combo", "combo", "wh", "mm", "release-all", "release-all"]);
        // 数字格式与 JSON.stringify 相同
        let raw = std::fs::read_to_string(&file).unwrap();
        assert!(raw.contains(r#""dx":0,"dy":120"#) && raw.contains(r#""x":1,"y":0.25"#), "{raw}");
        assert_eq!(
            (lines[0]["px"].as_i64(), lines[0]["py"].as_i64(), lines[0]["displayId"].as_str()),
            (Some(640), Some(360), Some("fake-1"))
        );
        assert_eq!(lines[0]["connId"], "c1");
        assert!(lines[0]["ts"].as_u64().unwrap() > 1_700_000_000_000);
        assert_eq!(lines[2]["n"], 2);
        assert!(lines[1].get("n").is_none());
        // mac 控制端 ⌘ → Windows 被控端 Ctrl
        assert_eq!(lines[3]["mapped"], "LeftControl");
        assert_eq!(lines[4]["mapped"], "A");
        assert_eq!(lines[5]["ignored"], true);
        assert_eq!(lines[6]["mapped"], json!(["LeftControl", "Z"]));
        assert_eq!(lines[9]["keys"], json!(["LeftControl", "A"]));
        assert_eq!(lines[9]["buttons"], json!([0]));
        // 第二次 release-all（会话结束）什么都没按
        assert_eq!(lines[10]["keys"], json!([]));
        assert_eq!(toasts.lock().unwrap().as_slice(), ["Windows 不允许程序模拟 Ctrl+Alt+Del，已忽略"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panic_in_injection_drops_only_that_event() {
        let dir = std::env::temp_dir().join(format!("ppdesk-input-panic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("input-log.jsonl");
        let _ = std::fs::remove_file(&file);
        let toasts: Arc<Mutex<Vec<String>>> = Arc::default();
        let t2 = toasts.clone();
        let s = InputSession::new(
            InputConfig { conn_id: "c1".into(), host_platform: "mac".into(), fake_log: Some(file.clone()), fake_panic: true },
            Arc::new(move |m| t2.lock().unwrap().push(m)),
        );
        let target = Target { display_id: "fake-1".into(), bounds: Bounds { x: 0.0, y: 0.0, width: 1280.0, height: 720.0 } };
        let ev = |v: Value| InputEvent::parse(&v).unwrap();
        s.handle(ev(json!({"t":"md","b":0})), "mac", &target); // 这一个出错被丢弃
        s.handle(ev(json!({"t":"md","b":2})), "mac", &target);
        s.handle(ev(json!({"t":"mu","b":2})), "mac", &target);
        s.handle(ev(json!({"t":"kd","code":"KeyA","key":"a"})), "mac", &target);
        drop(s);
        let t: Vec<String> = std::fs::read_to_string(&file)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["t"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(t, ["md", "mu", "kd", "release-all"], "出错的事件被丢弃，线程继续注入之后的事件");
        assert_eq!(toasts.lock().unwrap().as_slice(), [PANIC_TOAST]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
