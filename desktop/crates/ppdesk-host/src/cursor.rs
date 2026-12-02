//! 被控端光标同步（SPEC-RS §18.9）：抓屏不带光标，独立线程「ppdesk-cursor」每 16ms 取一次光标位置和形状，
//! 变化时交给会话 actor，由 [`CursorSender`] 按 host.js `sendCursor` 的规则生成 `{t:'cur', x, y, s?}` / `{t:'cur', hide:true}` 经 ctrl 发出。
//!
//! 光标线程不依赖 UI 主线程（位置和形状的系统调用都能在任意线程调用），主线程卡在模态循环里时控制端照样看得到光标在动。

use ppdesk_media::cursor::{CursorProbe, CursorSample, SHAPES};
use ppdesk_media::DisplayInfo;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 轮询间隔
pub const POLL: Duration = Duration::from_millis(16);

/// 光标轮询线程；drop 即停止
pub struct CursorPoller {
    display: Arc<Mutex<DisplayInfo>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CursorPoller {
    /// `on_change` 在光标线程里调用（位置或形状变了才调用）
    pub fn start(display: DisplayInfo, on_change: impl Fn(CursorSample) + Send + 'static) -> CursorPoller {
        let display = Arc::new(Mutex::new(display));
        let stop = Arc::new(AtomicBool::new(false));
        let (d, st) = (display.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("ppdesk-cursor".into())
            .spawn(move || {
                let r = ppdesk_media::catch_panic("光标线程", || {
                    let mut probe = CursorProbe::new();
                    let mut last: Option<CursorSample> = None;
                    while !st.load(Ordering::SeqCst) {
                        let cur = d.lock().unwrap_or_else(|p| p.into_inner()).clone();
                        let s = probe.sample(&cur);
                        if last.as_ref() != Some(&s) {
                            on_change(s.clone());
                            last = Some(s);
                        }
                        std::thread::sleep(POLL);
                    }
                });
                if r.is_err() {
                    log::warn!("[host] 光标同步已停止（本会话控制端看不到被控端光标的变化）");
                }
            })
            .ok();
        CursorPoller { display, stop, thread }
    }

    /// 切换显示器后改抓哪块屏的光标
    pub fn set_display(&self, d: DisplayInfo) {
        *self.display.lock().unwrap_or_else(|p| p.into_inner()) = d;
    }
}

impl Drop for CursorPoller {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 与 rtc-common.js cursorMoved 相同：约万分之五（2560 宽时约 1 像素）
pub fn cursor_moved(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() > 0.0005 || (a.1 - b.1).abs() > 0.0005
}

/// host.js `sendCursor` 的状态：上次发出的位置（None = 还没发过；Some(None) = 发过 hide）与形状
#[derive(Default)]
pub struct CursorSender {
    sent: Option<Option<(f64, f64)>>,
    shape_sent: Option<&'static str>,
    /// 累计发出的光标更新数（日志用）
    pub count: u64,
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

impl CursorSender {
    /// 根据新采样生成要发的消息（不需要发返回 None）；发送成功后调用 [`CursorSender::commit`]
    pub fn next(&self, s: &CursorSample) -> Option<Value> {
        let shape = s.shape.filter(|x| SHAPES.contains(x));
        let new_shape = shape.filter(|x| Some(*x) != self.shape_sent);
        match s.pos {
            Some(p) => {
                if let Some(Some(prev)) = self.sent {
                    if !cursor_moved(p, prev) && new_shape.is_none() {
                        return None;
                    }
                }
                let mut m = json!({"t": "cur", "x": round4(p.0), "y": round4(p.1)});
                if let Some(sh) = new_shape {
                    m["s"] = json!(sh);
                }
                Some(m)
            }
            None => {
                if self.sent == Some(None) {
                    return None;
                }
                Some(json!({"t": "cur", "hide": true}))
            }
        }
    }

    pub fn commit(&mut self, msg: &Value) {
        self.count += 1;
        if msg.get("hide").is_some() {
            self.sent = Some(None);
            return;
        }
        if let (Some(x), Some(y)) = (msg["x"].as_f64(), msg["y"].as_f64()) {
            self.sent = Some(Some((x, y)));
        }
        if let Some(sh) = msg["s"].as_str() {
            self.shape_sent = SHAPES.iter().find(|x| **x == sh).copied();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pos: Option<(f64, f64)>, shape: Option<&'static str>) -> CursorSample {
        CursorSample { pos, shape }
    }

    fn send(c: &mut CursorSender, s: CursorSample) -> Option<Value> {
        let m = c.next(&s)?;
        c.commit(&m);
        Some(m)
    }

    #[test]
    fn sender_rules_match_host_js() {
        let mut c = CursorSender::default();
        // 第一次：位置 + 形状（四位小数）
        assert_eq!(send(&mut c, sample(Some((0.123456, 0.5)), Some("arrow"))), Some(json!({"t":"cur","x":0.1235,"y":0.5,"s":"arrow"})));
        // 没动、形状没变：不发
        assert_eq!(send(&mut c, sample(Some((0.1236, 0.5)), Some("arrow"))), None);
        // 动了：只发位置
        assert_eq!(send(&mut c, sample(Some((0.2, 0.5)), Some("arrow"))), Some(json!({"t":"cur","x":0.2,"y":0.5})));
        // 只变形状：带上 s
        assert_eq!(send(&mut c, sample(Some((0.2, 0.5)), Some("text"))), Some(json!({"t":"cur","x":0.2,"y":0.5,"s":"text"})));
        // 认不出的形状名不发
        assert_eq!(send(&mut c, sample(Some((0.3, 0.5)), Some("weird"))), Some(json!({"t":"cur","x":0.3,"y":0.5})));
        // 离开这块显示器：hide 只发一次
        assert_eq!(send(&mut c, sample(None, Some("text"))), Some(json!({"t":"cur","hide":true})));
        assert_eq!(send(&mut c, sample(None, Some("text"))), None);
        // 回来：形状没变就不带 s
        assert_eq!(send(&mut c, sample(Some((0.3, 0.5)), Some("text"))), Some(json!({"t":"cur","x":0.3,"y":0.5})));
        assert_eq!(c.count, 6);
        // 还没发过就不在显示器上：发一次 hide（与 host.js prev === undefined 相同）
        let mut c2 = CursorSender::default();
        assert_eq!(send(&mut c2, sample(None, None)), Some(json!({"t":"cur","hide":true})));
    }

    #[test]
    fn poller_reports_fake_cursor_changes() {
        let d = ppdesk_media::fake::fake_display();
        let got: Arc<Mutex<Vec<CursorSample>>> = Arc::default();
        let g = got.clone();
        ppdesk_media::cursor::fake_move("fake-1", 0.1, 0.1);
        let p = CursorPoller::start(d, move |s| g.lock().unwrap().push(s));
        std::thread::sleep(Duration::from_millis(100));
        ppdesk_media::cursor::fake_move("fake-1", 0.5, 0.5);
        std::thread::sleep(Duration::from_millis(100));
        drop(p);
        let v = got.lock().unwrap().clone();
        assert_eq!(v.first(), Some(&sample(Some((0.1, 0.1)), Some("arrow"))));
        assert_eq!(v.last(), Some(&sample(Some((0.5, 0.5)), Some("text"))));
        assert_eq!(v.len(), 2, "没变化时不重复上报：{v:?}");
    }
}
