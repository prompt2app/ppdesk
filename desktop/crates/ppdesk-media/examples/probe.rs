//! 本机抓屏 / 编码探测：`cargo run -p ppdesk-media --example probe [秒数]`
//! 打印屏幕录制权限、显示器列表，并对主显示器抓屏 + 编码若干秒，统计帧率与码率。
use ppdesk_media::{CaptureParams, EncodedFrame, EncoderConfig, Frame};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3);
    #[cfg(target_os = "macos")]
    println!("屏幕录制权限：{}", ppdesk_media::mac::screen_capture_allowed());
    #[cfg(target_os = "macos")]
    for d in ppdesk_media::mac::display::list_all() {
        println!("显示器 {:?}", d);
    }
    let displays = ppdesk_media::list_displays(std::env::var("PPDESK_FAKE_SCREEN").is_ok());
    let Some(d) = displays.first().cloned() else {
        println!("没有可抓的显示器（未授权屏幕录制？）");
        return;
    };
    let max_width: u32 = std::env::var("MAX_WIDTH").ok().and_then(|s| s.parse().ok()).unwrap_or(1920);
    let latest: Arc<Mutex<Option<Frame>>> = Arc::default();
    let frames = Arc::new(Mutex::new(0u64));
    let (l2, f2) = (latest.clone(), frames.clone());
    let cap = ppdesk_media::start_capture(
        &d,
        CaptureParams { max_width, fps: 30 },
        Arc::new(move |f| {
            *f2.lock().unwrap() += 1;
            *l2.lock().unwrap() = Some(f);
        }),
    )
    .expect("开始抓屏");
    let (w, h) = cap.size();
    println!("抓屏 {} {}x{}", d.id, w, h);
    let out: Arc<Mutex<(u64, u64, u64)>> = Arc::default();
    let o2 = out.clone();
    let mut enc = ppdesk_media::create_encoder(
        EncoderConfig { width: w, height: h, bitrate: 5_000_000, fps: 30 },
        Arc::new(move |e: EncodedFrame| {
            let mut g = o2.lock().unwrap();
            g.0 += 1;
            g.1 += e.data.len() as u64;
            g.2 += e.key as u64;
        }),
    )
    .expect("创建编码器");
    println!("编码器 {}", enc.name());
    let t0 = Instant::now();
    let mut n = 0;
    let mut last_path = String::new();
    let mut last_report = Instant::now();
    let mut last_count = 0u64;
    while t0.elapsed() < Duration::from_secs(secs) {
        // 每秒打印一次抓屏路径（Windows：DXGI / GDI(等DXGI) / GDI…）与这一秒的抓屏帧数
        if last_report.elapsed() >= Duration::from_secs(1) {
            let c = *frames.lock().unwrap();
            let p = cap.path();
            println!(
                "  {:.0}s 抓屏路径 {}{}，{} 帧/秒",
                t0.elapsed().as_secs_f64(),
                p,
                if p != last_path { "（变化）" } else { "" },
                c - last_count
            );
            last_path = p;
            last_count = c;
            last_report = Instant::now();
        }
        let f = latest.lock().unwrap().take();
        if let Some(f) = f {
            enc.encode(&f, n == 0).unwrap();
            n += 1;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(enc);
    drop(cap);
    let g = *out.lock().unwrap();
    // 先取出计数再打印：同一条语句里锁两次同一个 Mutex 会自己把自己锁死
    let captured = *frames.lock().unwrap();
    let el = t0.elapsed().as_secs_f64();
    println!(
        "{:.1}s：抓屏 {} 帧（{:.1}fps），编码 {} 帧（关键帧 {}），{:.0} kbps",
        el,
        captured,
        captured as f64 / el,
        g.0,
        g.2,
        g.1 as f64 * 8.0 / el / 1000.0
    );
}
