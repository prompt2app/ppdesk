//! 编码器性能测量（不需要屏幕录制权限）：`cargo run --release -p ppdesk-media --example encperf`
//!
//! 用合成的「桌面」画面（白底 + 大量文字形状）跑本机编码器（mac VideoToolbox / Windows Media Foundation），
//! 按三种场景统计：关键帧大小、P 帧大小、编码耗时（提交 → 输出回调），以及改码率之后的实际码率：
//! - 静止：同一张画面按视频管线的最低帧率（5fps）重复编码；
//! - 只动鼠标：画面不变，只有一个 12×19 的光标每帧移动；
//! - 画面变化：整页文字每帧向上滚动 4 像素。
//!
//! `encperf idr`：每 500ms 强制一个 IDR，看 IDR 大小随目标码率的变化。
use ppdesk_media::{EncodedFrame, EncoderConfig, Frame, FrameData};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default, Clone)]
struct Out {
    sizes: Vec<(usize, bool)>,
    lat_us: Vec<u64>,
}

fn desktop(w: usize, h: usize, scroll: usize) -> Vec<u8> {
    let mut buf = vec![128u8; w * h * 3 / 2];
    // 64 个固定字形（6×10），按行排版，模拟文本编辑器 / 网页
    let mut glyphs = vec![[0u16; 10]; 64];
    let mut s = 0x1234_5678u32;
    let mut rnd = || {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        s
    };
    for g in glyphs.iter_mut() {
        for row in g.iter_mut() {
            *row = (rnd() & 0x3f) as u16;
        }
    }
    let line_h = 18;
    for y in 0..h {
        let doc_y = y + scroll;
        let line = doc_y / line_h;
        let gy = doc_y % line_h;
        for x in 0..w {
            let mut v = 235u8; // 白底（video range）
            if x < 200 {
                v = 200; // 侧边栏
            } else if (4..14).contains(&gy) {
                let col = (x - 200) / 8;
                let gx = (x - 200) % 8;
                // 每行长度不同，行首缩进
                let len = 20 + (line * 37 % 90);
                if col < len && gx < 6 && !(line * 131 + col * 7).is_multiple_of(11) {
                    let g = &glyphs[(line * 17 + col * 29) % 64];
                    if g[gy - 4] >> gx & 1 == 1 {
                        v = 30;
                    }
                }
            }
            buf[y * w + x] = v;
        }
    }
    buf
}

fn cursor(buf: &mut [u8], w: usize, h: usize, cx: usize, cy: usize) {
    for dy in 0..19 {
        for dx in 0..12.min(dy + 1) {
            let (x, y) = (cx + dx, cy + dy);
            if x < w && y < h {
                buf[y * w + x] = if dx == 0 || dx == dy || dy == 18 { 16 } else { 235 };
            }
        }
    }
}

fn pct(v: &mut [u64], p: usize) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(v.len() * p / 100).min(v.len() - 1)]
}

fn run(label: &str, w: u32, h: u32, bitrate: u32, fps: u32, secs: f64, mut gen: impl FnMut(u64) -> Vec<u8>) {
    let out: Arc<Mutex<Out>> = Arc::default();
    let o = out.clone();
    let mut enc = ppdesk_media::create_encoder(
        EncoderConfig { width: w, height: h, bitrate, fps },
        Arc::new(move |f: EncodedFrame| {
            let mut g = o.lock().unwrap();
            g.lat_us.push(f.ts.elapsed().as_micros() as u64);
            g.sizes.push((f.data.len(), f.key));
        }),
    )
    .expect("创建编码器");
    let n = (secs * fps as f64) as u64;
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut next = Instant::now();
    for i in 0..n {
        let data = gen(i);
        let f = Frame { width: w, height: h, ts: Instant::now(), data: FrameData::Nv12(Arc::new(data)) };
        enc.encode(&f, i == 0).unwrap();
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
    }
    let name = enc.name();
    drop(enc);
    let g = out.lock().unwrap().clone();
    let key = g.sizes.iter().find(|s| s.1).map(|s| s.0).unwrap_or(0);
    let p: Vec<usize> = g.sizes.iter().skip(1).filter(|s| !s.1).map(|s| s.0).collect();
    let mut lat = g.lat_us.clone();
    let kbps = |sl: &[(usize, bool)]| sl.iter().map(|s| s.0).sum::<usize>() as f64 * 8.0 / (sl.len() as f64 / fps as f64) / 1000.0;
    let mut line = format!(
        "{label:<10} {w}x{h} {:>5}k@{fps}fps {name}: 输出 {}/{} 帧，IDR {:.1}KB，P 帧均值 {:.2}KB 最大 {:.1}KB，编码耗时 p50 {:.1}ms p90 {:.1}ms max {:.1}ms",
        bitrate / 1000,
        g.sizes.len(),
        n,
        key as f64 / 1024.0,
        p.iter().sum::<usize>() as f64 / p.len().max(1) as f64 / 1024.0,
        p.iter().max().copied().unwrap_or(0) as f64 / 1024.0,
        pct(&mut lat, 50) as f64 / 1000.0,
        pct(&mut lat, 90) as f64 / 1000.0,
        lat.iter().max().copied().unwrap_or(0) as f64 / 1000.0,
    );
    line += &format!("；平均码率 {:.0}kbps", kbps(&g.sizes[1..]));
    println!("{line}");
}

/// 关键帧大小随目标码率的变化：每 500ms（视频管线的 IDR 最短间隔）强制一个 IDR，模拟弱网下连续 PLI
fn idr_sweep() {
    for (w, h) in [(1280u32, 720u32), (1920, 1080)] {
        let base = desktop(w as usize, h as usize, 0);
        for br in [300_000u32, 600_000, 1_000_000, 2_000_000, 5_000_000] {
            let out: Arc<Mutex<Out>> = Arc::default();
            let o = out.clone();
            let mut enc = ppdesk_media::create_encoder(
                EncoderConfig { width: w, height: h, bitrate: br, fps: 30 },
                Arc::new(move |f: EncodedFrame| o.lock().unwrap().sizes.push((f.data.len(), f.key))),
            )
            .expect("创建编码器");
            let n = 90;
            for i in 0..n {
                let f = Frame { width: w, height: h, ts: Instant::now(), data: FrameData::Nv12(Arc::new(base.clone())) };
                enc.encode(&f, i % 15 == 0).unwrap();
                std::thread::sleep(Duration::from_millis(33));
            }
            drop(enc);
            let g = out.lock().unwrap().clone();
            let idr: Vec<String> = g.sizes.iter().filter(|s| s.1).map(|s| format!("{:.0}", s.0 as f64 / 1024.0)).collect();
            let total: usize = g.sizes.iter().map(|s| s.0).sum();
            println!(
                "IDR {w}x{h} 目标 {:>4}k：IDR 大小 KB [{}]，3 秒实际 {:.0}kbps（{:.1} 倍目标），单个 IDR 按目标码率要发 {:.0}ms",
                br / 1000,
                idr.join(", "),
                total as f64 * 8.0 / 3.0 / 1000.0,
                total as f64 * 8.0 / 3.0 / br as f64,
                g.sizes.iter().filter(|s| s.1).map(|s| s.0).max().unwrap_or(0) as f64 * 8.0 / br as f64 * 1000.0
            );
        }
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("idr") {
        return idr_sweep();
    }
    let cases: [(&str, u32, u32, u32); 3] =
        [("smooth", 1280, 720, 2_000_000), ("balanced", 1920, 1080, 5_000_000), ("hd", 2560, 1440, 12_000_000)];
    for (q, w, h, br) in cases {
        let (wu, hu) = (w as usize, h as usize);
        let base = desktop(wu, hu, 0);
        let b = base.clone();
        run(&format!("{q}/静止"), w, h, br, 5, 4.0, move |_| b.clone());
        let b = base.clone();
        run(&format!("{q}/光标"), w, h, br, 30, 4.0, move |i| {
            let mut f = b.clone();
            let t = i as f64 / 30.0;
            cursor(&mut f, wu, hu, (wu as f64 * (0.3 + 0.2 * t.sin())) as usize, (hu as f64 * (0.4 + 0.2 * (t * 1.3).cos())) as usize);
            f
        });
        run(&format!("{q}/滚动"), w, h, br, 30, 6.0, move |i| desktop(wu, hu, i as usize * 4));
    }
}
