//! 测试画面（`PPDESK_FAKE_SCREEN=1`，SPEC-RS §4.1）：不抓真实屏幕，30fps 生成 1280×720 NV12 帧，
//! 画渐变背景、网格、移动方块、时间文字、四角黄色标记（与 Electron 版 host.js 的假画面同构），
//! 另在顶部画一行 64 位「时间条码」（被控端系统时间毫秒数，大端，每位 16×16 黑白块），供延迟测量。
//! 测试画面也走真实编码器，所以测试模式同样覆盖编码和发送。
//! 打开 [`crate::cursor::set_fake_probe`]（`PPDESK_FAKE_SCREEN_MODE=probe`）时左上角画延迟探针块：
//! 与 test/latency/probe.ps1 相同，注入的鼠标在左半边为黑、右半边为白（每帧按最新注入位置画），
//! 控制端看这块变色就能测「鼠标事件 → 画面变化」（desktop/tests/latency-rs.mjs）。
//! 默认不画光标（与真实抓屏一致，cur-caps inFrame:false）；[`crate::cursor::set_fake_in_frame`] 打开后在
//! [`crate::cursor::fake_position`] 处画一个箭头（覆盖 inFrame:true 的分支）。

use crate::nv12::{rgb_to_yuv, Canvas};
use crate::{CaptureParams, CaptureStream, DisplayInfo, Frame, FrameData, FrameSink, Rect};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const FAKE_W: u32 = 1280;
pub const FAKE_H: u32 = 720;
/// 时间条码：起点、每位块大小、位数
pub const BARCODE_X: usize = 16;
pub const BARCODE_Y: usize = 16;
pub const BARCODE_CELL: usize = 16;
pub const BARCODE_BITS: usize = 64;

pub fn fake_display() -> DisplayInfo {
    DisplayInfo {
        id: "fake-1".into(),
        name: "Fake Display".into(),
        width: FAKE_W,
        height: FAKE_H,
        primary: true,
        bounds: Rect { x: 0.0, y: 0.0, width: FAKE_W as f64, height: FAKE_H as f64 },
        scale: 1.0,
        fake: true,
    }
}

/// 测试用的多个假显示器：fake-1 1280×720（主），fake-2 1920×1080 在其右侧
pub fn fake_displays(n: u32) -> Vec<DisplayInfo> {
    let mut v = vec![fake_display()];
    if n >= 2 {
        v.push(DisplayInfo {
            id: "fake-2".into(),
            name: "Fake Display 2".into(),
            width: 1920,
            height: 1080,
            primary: false,
            bounds: Rect { x: FAKE_W as f64, y: 0.0, width: 1920.0, height: 1080.0 },
            scale: 1.0,
            fake: true,
        });
    }
    v
}

pub struct FakeScreen {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    size: (u32, u32),
    failed: Arc<Mutex<Option<String>>>,
}

impl FakeScreen {
    pub fn start(display: &DisplayInfo, params: CaptureParams, sink: FrameSink) -> FakeScreen {
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        // 和真实抓屏一样按画质档位的宽度上限缩放
        let size = crate::scaled_size(display.width, display.height, params.max_width);
        let label = format!("PPDESK RUST {} {}X{}", display.id.to_uppercase().replace('-', " "), display.width, display.height);
        let fps = params.fps.clamp(1, 60);
        let id = display.id.clone();
        let failed = Arc::new(Mutex::new(None));
        let fl = failed.clone();
        let thread = std::thread::Builder::new()
            .name("ppdesk-fake-screen".into())
            .spawn(move || {
                if let Err(e) = crate::catch_panic("抓屏线程", || run(st, sink, fps, size, &label, &id)) {
                    *fl.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                }
            })
            .ok();
        FakeScreen { stop, thread, size, failed }
    }
}

impl CaptureStream for FakeScreen {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn path(&self) -> String {
        "测试画面".into()
    }

    fn failed(&self) -> Option<String> {
        self.failed.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Drop for FakeScreen {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(stop: Arc<AtomicBool>, sink: FrameSink, fps: u32, size: (u32, u32), label: &str, display_id: &str) {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let bg = background(w, h);
    let start = Instant::now();
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut next = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let mut buf = bg.clone();
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        draw(&mut buf, w, h, start.elapsed().as_secs_f64(), now_ms, label);
        if crate::cursor::fake_probe() {
            let right = crate::cursor::fake_position(display_id).map(|(x, _)| x >= 0.5).unwrap_or(false);
            draw_probe(&mut Canvas::new(&mut buf, w, h), w, h, right);
        }
        if crate::cursor::fake_in_frame() {
            if let Some((x, y)) = crate::cursor::fake_position(display_id) {
                draw_arrow(&mut Canvas::new(&mut buf, w, h), (x * w as f64) as i64, (y * h as f64) as i64);
            }
        }
        sink(Frame { width: size.0, height: size.1, ts: Instant::now(), data: FrameData::Nv12(Arc::new(buf)) });
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

/// 渐变背景（#16233f → #2a4d8f，左上到右下）+ 80px 网格
fn background(w: usize, h: usize) -> Vec<u8> {
    let mut buf = vec![0u8; w * h * 3 / 2];
    let (c0, c1) = ((0x16, 0x23, 0x3f), (0x2a, 0x4d, 0x8f));
    let lerp = |a: u8, b: u8, t: f64| (a as f64 + (b as f64 - a as f64) * t).round() as u8;
    let denom = (w * w + h * h) as f64;
    {
        let mut c = Canvas::new(&mut buf, w, h);
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let t = ((x * w + y * h) as f64 / denom).clamp(0.0, 1.0);
                let rgb = (lerp(c0.0, c1.0, t), lerp(c0.1, c1.1, t), lerp(c0.2, c1.2, t));
                c.fill_rect(x as i64, y as i64, 2, 2, rgb);
            }
        }
    }
    // 网格线（只改亮度，约 8% 白）
    for y in 0..h {
        for x in 0..w {
            if x % 80 == 0 || y % 80 == 0 {
                let p = &mut buf[y * w + x];
                *p = p.saturating_add(14);
            }
        }
    }
    buf
}

fn draw(buf: &mut [u8], w: usize, h: usize, t: f64, now_ms: u64, label: &str) {
    let mut c = Canvas::new(buf, w, h);
    // 移动方块（与 Electron 版相同的轨迹）
    let size = (w.min(h) / 8) as f64;
    let bx = ((t * 0.9).sin() * 0.5 + 0.5) * (w as f64 - size);
    let by = ((t * 1.3).cos() * 0.5 + 0.5) * (h as f64 - size);
    c.fill_rect(bx as i64, by as i64, size as i64, size as i64, (0x1f, 0x6f, 0xff));
    c.fill_rect((bx + size * 0.35) as i64, (by + size * 0.35) as i64, (size * 0.3) as i64, (size * 0.3) as i64, (255, 255, 255));
    // 时间文字 HH:MM:SS.mmm（本地时区无从得知，用 UTC+8 显示，测试画面只要会动即可）
    let secs = now_ms / 1000 + 8 * 3600;
    let text = format!("{:02}:{:02}:{:02}.{:03}", (secs / 3600) % 24, (secs / 60) % 60, secs % 60, now_ms % 1000);
    draw_text(&mut c, 40, 60, 8, &text, (255, 255, 255));
    draw_text(&mut c, 40, 140, 4, label, (200, 210, 230));
    // 四角标记
    let m = 12;
    for (x, y) in [(0, 0), (w as i64 - m, 0), (0, h as i64 - m), (w as i64 - m, h as i64 - m)] {
        c.fill_rect(x, y, m, m, (0xff, 0xcc, 0x00));
    }
    draw_barcode(&mut c, now_ms);
}

/// 延迟探针块：与 probe.ps1 的指示块同样的像素位置（0..320 × 0..240，按 1280 宽的测试画面缩放），
/// 让开顶部的时间条码（y 40 起）；控制端读块中间 (140..180, 100..140)。右半边 = 白，左半边 = 黑
pub fn draw_probe(c: &mut Canvas, w: usize, _h: usize, right: bool) {
    let k = w as f64 / FAKE_W as f64;
    let (x1, y0, y1) = ((320.0 * k) as i64, (40.0 * k) as i64, (240.0 * k) as i64);
    c.fill_rect(0, y0, x1, y1 - y0, if right { (255, 255, 255) } else { (0, 0, 0) });
}

/// 画一个 12×18 的箭头光标（黑边白芯），尖端在 (x, y)
fn draw_arrow(c: &mut Canvas, x: i64, y: i64) {
    for row in 0..18i64 {
        let len = (row * 2 / 3 + 1).min(12);
        c.fill_rect(x, y + row, len, 1, (0, 0, 0));
        if row > 1 && len > 2 {
            c.fill_rect(x + 1, y + row, len - 2, 1, (255, 255, 255));
        }
    }
}

/// 顶部时间条码：64 位大端，1 = 白块，0 = 黑块
pub fn draw_barcode(c: &mut Canvas, value: u64) {
    for i in 0..BARCODE_BITS {
        let bit = (value >> (BARCODE_BITS - 1 - i)) & 1 == 1;
        let rgb = if bit { (255, 255, 255) } else { (0, 0, 0) };
        c.fill_rect((BARCODE_X + i * BARCODE_CELL) as i64, BARCODE_Y as i64, BARCODE_CELL as i64, BARCODE_CELL as i64, rgb);
    }
}

/// 读回时间条码（测试和延迟测量脚本用同样的规则：取每块中心亮度）
pub fn read_barcode(luma: impl Fn(usize, usize) -> u8) -> u64 {
    let mut v = 0u64;
    for i in 0..BARCODE_BITS {
        let x = BARCODE_X + i * BARCODE_CELL + BARCODE_CELL / 2;
        let y = BARCODE_Y + BARCODE_CELL / 2;
        v = (v << 1) | u64::from(luma(x, y) > 128);
    }
    v
}

/// 5×7 点阵字体（只含测试画面用到的字符）
fn glyph(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        ':' => [0x00, 0x0c, 0x0c, 0x00, 0x0c, 0x0c, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x0c],
        'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
        'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
        'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        _ => [0; 7],
    }
}

fn draw_text(c: &mut Canvas, x: i64, y: i64, scale: i64, text: &str, rgb: (u8, u8, u8)) {
    let mut cx = x;
    for ch in text.chars() {
        let g = glyph(ch);
        for (row, bits) in g.iter().enumerate() {
            for col in 0..5 {
                if bits & (0x10 >> col) != 0 {
                    c.fill_rect(cx + col * scale, y + row as i64 * scale, scale, scale, rgb);
                }
            }
        }
        cx += 6 * scale;
    }
}

/// 测试画面背景的 Y 值（单测用）
pub fn background_luma_range() -> (u8, u8) {
    (rgb_to_yuv(0x16, 0x23, 0x3f).0, rgb_to_yuv(0x2a, 0x4d, 0x8f).0 + 14)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn barcode_roundtrip() {
        let (w, h) = (1280usize, 720usize);
        let mut buf = vec![0u8; w * h * 3 / 2];
        let v = 1_764_000_123_456u64;
        {
            let mut c = Canvas::new(&mut buf, w, h);
            draw_barcode(&mut c, v);
        }
        assert_eq!(read_barcode(|x, y| buf[y * w + x]), v);
    }

    #[test]
    fn generates_frames_at_requested_rate() {
        let got: Arc<Mutex<Vec<Frame>>> = Arc::default();
        let g = got.clone();
        let fs = FakeScreen::start(&fake_display(), CaptureParams { max_width: 0, fps: 30 }, Arc::new(move |f| g.lock().unwrap().push(f)));
        std::thread::sleep(Duration::from_millis(1000));
        drop(fs);
        let frames = got.lock().unwrap();
        // 上限是主要的（不能超过请求的帧率）；下限放宽，CI 虚拟机并行跑测试时会慢
        assert!(frames.len() >= 10 && frames.len() <= 34, "1s 内应有约 30 帧，实际 {}", frames.len());
        let f = &frames[frames.len() - 1];
        assert_eq!((f.width, f.height), (1280, 720));
        // Windows 上 FrameData 只有 NV12 一种
        #[allow(irrefutable_let_patterns)]
        let FrameData::Nv12(buf) = &f.data
        else {
            panic!("应为 NV12")
        };
        assert_eq!(buf.len(), 1280 * 720 * 3 / 2);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let code = read_barcode(|x, y| buf[y * 1280 + x]);
        assert!(now >= code && now - code < 2000, "条码应为最近的时间 {code} vs {now}");
        // 四角黄色
        assert!(buf[0] > 150 && buf[1279] > 150);
        let (lo, hi) = background_luma_range();
        let mid = buf[400 * 1280 + 1000];
        assert!(mid >= lo.saturating_sub(2) && mid <= hi + 40, "背景亮度 {mid}");
    }
}
