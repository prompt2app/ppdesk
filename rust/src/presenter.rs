//! 软件呈现：解码帧转 RGBA 放进每个窗口的「最新帧」槽，通知 Dart 来取（Dart 没取走前不重复通知）
use ppdesk_viewer::decode::{DecodedFrame, Planes};
use ppdesk_viewer::present::{Geometry, PresentDone, Presenter};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Default)]
pub struct Slot {
    frame: Option<Frame>,
    /// 已通知 Dart、还没取走
    notified: bool,
    /// 回收的 RGBA 缓冲（避免每帧分配）
    spare: Option<Vec<u8>>,
}

type Slots = Mutex<HashMap<String, Arc<Mutex<Slot>>>>;

fn slots() -> &'static Slots {
    static S: OnceLock<Slots> = OnceLock::new();
    S.get_or_init(Default::default)
}

fn slot(label: &str) -> Arc<Mutex<Slot>> {
    slots().lock().unwrap_or_else(|p| p.into_inner()).entry(label.to_string()).or_default().clone()
}

/// Dart 取最新帧（取走后槽为空，下次 present 再通知）
pub fn take(label: &str) -> Option<Frame> {
    let s = slot(label);
    let mut g = s.lock().unwrap_or_else(|p| p.into_inner());
    g.notified = false;
    g.frame.take()
}

/// Dart 显示完后把缓冲还回来复用
#[allow(dead_code)]
pub fn recycle(label: &str, buf: Vec<u8>) {
    let s = slot(label);
    s.lock().unwrap_or_else(|p| p.into_inner()).spare = Some(buf);
}

pub fn remove(label: &str) {
    slots().lock().unwrap_or_else(|p| p.into_inner()).remove(label);
}

pub struct SoftPresenter {
    label: String,
    slot: Arc<Mutex<Slot>>,
    notify: Box<dyn Fn(&str) + Send>,
    frames: u64,
    convert_us: u64,
}

impl SoftPresenter {
    pub fn new(label: &str, notify: Box<dyn Fn(&str) + Send>) -> SoftPresenter {
        SoftPresenter { label: label.to_string(), slot: slot(label), notify, frames: 0, convert_us: 0 }
    }
}

impl Presenter for SoftPresenter {
    fn present(&mut self, frame: Option<&DecodedFrame>, _geom: &Geometry, done: PresentDone) -> Result<bool, String> {
        let Some(f) = frame else {
            done(Instant::now(), true);
            return Ok(true);
        };
        let t0 = Instant::now();
        let mut buf = self.slot.lock().unwrap_or_else(|p| p.into_inner()).spare.take().unwrap_or_default();
        to_rgba(f, &mut buf)?;
        self.convert_us += t0.elapsed().as_micros() as u64;
        self.frames += 1;
        let first = {
            let mut g = self.slot.lock().unwrap_or_else(|p| p.into_inner());
            // 上一帧没被取走：直接替换（丢旧帧），缓冲留作下次用
            if let Some(old) = g.frame.replace(Frame { width: f.width, height: f.height, rgba: buf }) {
                g.spare = Some(old.rgba);
            }
            let first = !g.notified;
            g.notified = true;
            first
        };
        if first {
            (self.notify)(&self.label);
        }
        done(Instant::now(), true);
        Ok(true)
    }

    fn diag(&self) -> Value {
        json!({ "presenter": "soft-rgba", "frames": self.frames, "convertUsAvg": self.convert_us.checked_div(self.frames).unwrap_or(0) })
    }
}

/// YUV → RGBA（整数运算，BT.601 / BT.709，limited / full）
fn to_rgba(f: &DecodedFrame, out: &mut Vec<u8>) -> Result<(), String> {
    let (w, h) = (f.width as usize, f.height as usize);
    out.resize(w * h * 4, 255);
    // 系数 ×256：R = Y' + cr·rv；G = Y' - cb·gu - cr·gv；B = Y' + cb·bu
    let (ys, yo, rv, gu, gv, bu) = match (f.color.bt709, f.color.full_range) {
        (false, false) => (298, 16, 409, 100, 208, 516),
        (false, true) => (256, 0, 359, 88, 183, 454),
        (true, false) => (298, 16, 459, 55, 136, 541),
        (true, true) => (256, 0, 403, 48, 120, 475),
    };
    let cw = w.div_ceil(2);
    let px = |y: u8, cb: i32, cr: i32, o: &mut [u8]| {
        let c = (y as i32 - yo) * ys + 128;
        o[0] = ((c + rv * cr) >> 8).clamp(0, 255) as u8;
        o[1] = ((c - gu * cb - gv * cr) >> 8).clamp(0, 255) as u8;
        o[2] = ((c + bu * cb) >> 8).clamp(0, 255) as u8;
    };
    match &f.planes {
        Planes::I420 { y, u, v } => {
            for row in 0..h {
                let (yr, cr_row) = (&y[row * w..row * w + w], (row / 2) * cw);
                let o = &mut out[row * w * 4..(row + 1) * w * 4];
                for x in 0..w {
                    let ci = cr_row + x / 2;
                    px(yr[x], u[ci] as i32 - 128, v[ci] as i32 - 128, &mut o[x * 4..x * 4 + 4]);
                }
            }
        }
        Planes::Nv12 { y, uv } => {
            let uvw = cw * 2;
            for row in 0..h {
                let (yr, cr_row) = (&y[row * w..row * w + w], (row / 2) * uvw);
                let o = &mut out[row * w * 4..(row + 1) * w * 4];
                for x in 0..w {
                    let ci = cr_row + (x / 2) * 2;
                    px(yr[x], uv[ci] as i32 - 128, uv[ci + 1] as i32 - 128, &mut o[x * 4..x * 4 + 4]);
                }
            }
        }
        #[allow(unreachable_patterns)]
        _ => return Err("unsupported frame format".into()),
    }
    Ok(())
}
