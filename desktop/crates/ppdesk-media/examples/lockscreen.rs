//! 锁屏控制的整机测试（只在一次性的测试机上跑：会锁屏，并输入参数给的密码解锁）：
//! `lockscreen <密码> <输出目录>`。先装好锁屏服务。走主程序同样的抓屏入口和键鼠通道。
//! 密码写 `-`：不解锁（真机上不知道密码时用），只试输入几个字符再删掉，不按回车，也不保存桌面截图；结束后电脑保持锁屏。

#[cfg(not(windows))]
fn main() {
    eprintln!("只支持 Windows");
}

#[cfg(windows)]
fn main() {
    use ppdesk_lock::{InputClient, Op};
    use ppdesk_media::{CaptureParams, Frame, FrameData, FrameSink};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().collect();
    let (password, dir) = (args[1].clone(), std::path::PathBuf::from(&args[2]));
    let sleep = |ms| std::thread::sleep(Duration::from_millis(ms));
    let wait = |what: &str, secs: u64, f: &dyn Fn() -> bool| {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed().as_secs() < secs, "等不到：{what}");
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("[{what}] {} ms", t.elapsed().as_millis());
    };
    assert!(!ppdesk_lock::locked(), "开始时应没锁屏");
    assert!(ppdesk_lock::connect(ppdesk_lock::Hello::Input).is_err(), "没锁屏时不应有代理");

    let d = ppdesk_media::list_displays(false).into_iter().next().expect("没有显示器");
    println!("显示器 {d:?}");
    let last: Arc<Mutex<Option<Frame>>> = Arc::default();
    let l = last.clone();
    let sink: FrameSink = Arc::new(move |f| *l.lock().unwrap() = Some(f));
    let cap = ppdesk_media::start_capture(&d, CaptureParams { max_width: 1280, fps: 15 }, sink).expect("抓屏");
    let save = |name: &str| {
        let f = last.lock().unwrap().clone().expect("没有画面");
        let FrameData::Nv12(p) = f.data;
        let mut out = format!("P5 {} {} 255\n", f.width, f.height).into_bytes();
        out.extend_from_slice(&p[..(f.width * f.height) as usize]);
        std::fs::write(dir.join(name), out).unwrap();
        println!("{name}：{}x{}，路径 {}", f.width, f.height, cap.path());
    };
    sleep(1500);
    if password != "-" {
        save("1-before.pgm");
    }

    let ok = std::process::Command::new("rundll32.exe").args(["user32.dll,LockWorkStation"]).status().unwrap();
    println!("LockWorkStation {ok}");
    wait("锁屏", 15, &ppdesk_lock::locked);
    wait("画面切到锁屏代理", 15, &|| cap.path() == "锁屏代理");
    sleep(2000);
    save("2-locked.pgm");

    // 画面中部是不是纯色（登录界面还没画出来的过渡画面）
    let flat = || {
        let g = last.lock().unwrap();
        let Some(Frame { width, height, data: FrameData::Nv12(p), .. }) = g.as_ref() else { return true };
        let (w, h) = (*width as usize, *height as usize);
        let mid = (h / 4..h * 3 / 4).flat_map(|y| &p[y * w + w / 4..y * w + w * 3 / 4]);
        let (lo, hi) = mid.fold((255u8, 0u8), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        hi - lo < 16
    };
    // 等登录界面画出来，期间每 5 秒留一张图；返回是否等到
    let settle = |tag: &str| {
        let t = Instant::now();
        for i in 0..8 {
            for _ in 0..50 {
                if !flat() {
                    println!("[{tag} 界面出来] {} ms", t.elapsed().as_millis());
                    sleep(1500);
                    return true;
                }
                sleep(100);
            }
            save(&format!("{tag}-wait{i}.pgm"));
        }
        println!("[{tag}] 40 秒后仍是纯色画面");
        false
    };

    let mut input = InputClient::default();
    let mut send = |op: Op| {
        assert!(input.send(op), "锁屏代理没有接收输入");
        std::thread::sleep(Duration::from_millis(40));
    };
    let mut tap = |vk: u16, shift: bool| {
        if shift {
            send(Op::Key { vk: 0xA0, ext: false, down: true });
        }
        send(Op::Key { vk, ext: false, down: true });
        send(Op::Key { vk, ext: false, down: false });
        if shift {
            send(Op::Key { vk: 0xA0, ext: false, down: false });
        }
    };
    // 掀开锁屏封面
    tap(0x20, false);
    sleep(3000);
    save("3-cover-opened.pgm");
    // 需要 Ctrl+Alt+Del 的机器（Windows Server 默认）
    if std::env::var_os("LOCK_SAS").is_some() {
        assert!(InputClient::default().send(Op::Sas), "发不出 Ctrl+Alt+Del");
        sleep(1000);
        settle("4-sas");
        save("4-after-sas.pgm");
    }
    if flat() {
        settle("5-password");
    }
    if password == "-" {
        "abc123".chars().for_each(|c| tap(c.to_ascii_uppercase() as u16, false));
        sleep(800);
        save("5-typed.pgm");
        (0..6).for_each(|_| tap(0x08, false));
        sleep(800);
        save("6-cleared.pgm");
        println!("试输入完成，未解锁");
        return;
    }
    for c in password.chars() {
        assert!(c.is_ascii_alphanumeric());
        tap(c.to_ascii_uppercase() as u16, c.is_ascii_uppercase());
    }
    sleep(500);
    save("5-typed.pgm");
    // 回车抬起时可能已经解锁，不要求代理还在
    assert!(InputClient::default().send(Op::Key { vk: 0x0D, ext: false, down: true }));
    let t = Instant::now();
    while ppdesk_lock::locked() && t.elapsed().as_secs() < 20 {
        sleep(100);
    }
    if ppdesk_lock::locked() {
        save("7-still-locked.pgm");
        // 诊断：登录页没有列出用户时，点左下角「切换用户」看用户会不会出来
        for (i, op) in
            [Op::Move { x: 84, y: 723 }, Op::Button { b: 0, down: true }, Op::Button { b: 0, down: false }].into_iter().enumerate()
        {
            println!("诊断输入 {i}：{}", InputClient::default().send(op));
            sleep(150);
        }
        sleep(5000);
        save("8-switch-user.pgm");
    }
    wait("解锁", 1, &|| !ppdesk_lock::locked());
    wait("画面切回普通抓屏", 10, &|| cap.path() != "锁屏代理");
    wait("代理已退出", 10, &|| ppdesk_lock::connect(ppdesk_lock::Hello::Input).is_err());
    sleep(1500);
    save("6-after.pgm");
    println!("全部通过");
}
