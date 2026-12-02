//! 打印本机光标位置与形状（mac 另打印标准光标特征）：cargo run -p ppdesk-media --example cursor [秒数]
fn main() {
    #[cfg(target_os = "macos")]
    {
        // 标准光标类方法要有 NSApplication 才返回非 nil（应用里由 Tauri 创建）
        // SAFETY: 在主线程创建共享 NSApplication
        let _: *mut objc2::runtime::AnyObject = unsafe { objc2::msg_send![objc2::class!(NSApplication), sharedApplication] };
        ppdesk_media::cursor::debug_dump();
    }
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3);
    let Some(d) = ppdesk_media::list_displays(false).into_iter().next() else {
        println!("没有显示器");
        return;
    };
    // 与应用里一样在后台线程（ppdesk-cursor）里取
    std::thread::spawn(move || {
        let mut p = ppdesk_media::cursor::CursorProbe::new();
        let t0 = std::time::Instant::now();
        let mut last = None;
        while t0.elapsed().as_secs() < secs {
            let s = p.sample(&d);
            if last.as_ref() != Some(&s) {
                println!("{:>6}ms {:?}", t0.elapsed().as_millis(), s);
                last = Some(s);
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    })
    .join()
    .ok();
}
