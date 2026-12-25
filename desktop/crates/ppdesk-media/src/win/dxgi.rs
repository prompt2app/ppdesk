//! Windows 抓屏：DXGI Desktop Duplication（每个显示器一个 IDXGIOutputDuplication），失败时回退 GDI BitBlt。
//!
//! - 画面拷到 staging 纹理再 Map 回 CPU。DXGI 本身不带光标，**也不再合成光标**（GDI 路径同样不画）：
//!   光标位置和形状由 [`crate::cursor`] 单独取、经 ctrl 的 `cur` 消息同步，控制端用本机系统光标显示（SPEC-RS §18.9）。
//!   只动鼠标时 DXGI 返回的帧没有画面更新（LastPresentTime 为 0），不出新帧。
//! - 按画质档位限宽缩小后转 NV12（BT.709 limited），帧率不超过档位上限。
//! - 走 DXGI 还是 GDI 由 [`crate::capture_policy`] 决定：DXGI 建好后还没给过画面时 GDI 同时出画面（控制端不黑屏），
//!   DXGI 一给出画面更新就只用 DXGI；画面静止时的超时不算失败（0.2.0 曾因此在正常机器上误切到 GDI，只有约 10fps）。
//!   只有 GDI 看到画面在变而 DXGI 仍一帧不给（win188：GTX 1050 Ti 没接显示器 + 虚拟显卡）才改用 GDI，每 30 秒重试 DXGI。
//! - ACCESS_LOST（UAC 安全桌面、锁屏、分辨率变化）时立刻重建；建不起来先用 GDI 顶上，每 2 秒再试 DXGI。
//! - 远程桌面会话里 DuplicateOutput 通常失败（E_ACCESSDENIED / UNSUPPORTED），走 GDI。
//! - 判定 DXGI 不可用 / 建不起来之后（[`Path::Gdi`]、[`Path::GdiFallback`]）改用 Windows Graphics Capture（[`super::wgc`]）：
//!   GDI 在 2560×1440 只有约 12fps，WGC 有 40fps 以上（2026-12-10 win188 实测）。WGC 建不起来 / 出错才真正用 GDI，
//!   每 [`WGC_RETRY`] 再试。
//! - **等 DXGI 首帧期间（[`Path::DxgiPending`]）不开 WGC，WGC 在用时也不重试 DXGI**：没接显示器时 WGC 开着 DXGI 也会出帧
//!   （WGC 让 DWM 一直合成），一关 WGC 就又 0 帧。0.2.3 测试包两边同时开着比较，结果判定 DXGI 可用、关掉 WGC，
//!   画面整场冻住（2026-12-10 win188 两次复现）。所以「有没有显示器」只用 DXGI 和 GDI 比，判定没有就一直用 WGC。
//! - 只用 DXGI 后，DXGI 每 1.5 秒没出帧就用 GDI 抽查一次画面，两次抽查之间画面变了而 DXGI 没给帧 → 改用 WGC
//!   （别的程序开着 WGC 时开头的比较会被骗过，见 capture_policy::PROBE_EVERY）。
//! - 路径变化写日志（「抓屏路径 A → B」），当前路径经 [`CaptureStream::path`] 给会话统计用。
//! - 抓屏线程用 [`crate::catch_panic`] 包住，出错时经 [`CaptureStream::failed`] 报告，只结束本会话。

use super::{ensure_com, wide_eq};
use crate::capture_policy::{self as policy, CapturePolicy, Path};
use crate::{scaled_size, CaptureParams, CaptureStream, DisplayInfo, Frame, FrameData, FrameSink};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};

pub struct WinCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    size: (u32, u32),
    failed: Arc<Mutex<Option<String>>>,
    path: Arc<Mutex<&'static str>>,
}

impl CaptureStream for WinCapture {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn failed(&self) -> Option<String> {
        self.failed.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn path(&self) -> String {
        self.path.lock().unwrap_or_else(|p| p.into_inner()).to_string()
    }
}

impl Drop for WinCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start(display: &DisplayInfo, params: CaptureParams, sink: FrameSink) -> Result<Box<dyn CaptureStream>, String> {
    let size = scaled_size(display.width, display.height, params.max_width);
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    let d = display.clone();
    let fps = params.fps.clamp(1, 60);
    // 先在调用线程里试一次，能立刻报告「抓不了」（例如显示器已拔掉）
    let probe = Dxgi::new(&d).map(|_| ()).or_else(|e| {
        log::warn!("[capture] DXGI 不可用（{e}），改用 GDI");
        Gdi::grab(&d).map(|_| ())
    });
    probe?;
    let failed = Arc::new(Mutex::new(None));
    let fl = failed.clone();
    let path = Arc::new(Mutex::new(Path::Gdi.label()));
    let pa = path.clone();
    let thread = std::thread::Builder::new()
        .name("ppdesk-capture".into())
        .spawn(move || {
            if let Err(e) = crate::catch_panic("抓屏线程", || run(st, d, size, fps, sink, pa)) {
                *fl.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
            }
        })
        .map_err(|e| format!("启动抓屏线程失败：{e}"))?;
    Ok(Box::new(WinCapture { stop, thread: Some(thread), size, failed, path }))
}

/// WGC 建不起来 / 出错后多久再试
const WGC_RETRY: Duration = Duration::from_secs(10);

/// 路径名：要用 GDI 的地方实际用的是 WGC 时换个说法（日志、控制端统计里看得出来）
fn path_label(p: Path, wgc: bool) -> &'static str {
    match (p, wgc) {
        (Path::DxgiPending, true) => "WGC(等DXGI)",
        (Path::Gdi, true) => "WGC",
        (Path::GdiFallback, true) => "WGC(DXGI无帧)",
        (p, _) => p.label(),
    }
}

/// 只用 DXGI、没有待出的帧时，一次最多等多久（来了新帧会立刻返回）
const DXGI_IDLE_WAIT: Duration = Duration::from_millis(100);

/// 一张原始分辨率的 BGRA 画面（紧凑行宽）
struct Desk {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

fn run(stop: Arc<AtomicBool>, d: DisplayInfo, size: (u32, u32), fps: u32, sink: FrameSink, path_out: Arc<Mutex<&'static str>>) {
    ensure_com();
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut dxgi: Option<Dxgi> = None;
    let mut policy = CapturePolicy::new();
    let mut desk: Option<Desk> = None;
    // desk 里的画面是不是 GDI 抓的（GDI 比对画面是否变化用）
    let mut desk_from_gdi = false;
    let mut last_emit: Option<Instant> = None;
    // GDI 按帧率间隔抓（画面没变时不出帧，但也不能连着抓）
    let mut last_gdi: Option<Instant> = None;
    let mut dirty = false;
    let mut scaled = vec![];
    let mut nv12 = vec![];
    let mut logged_path: Option<&'static str> = None;
    let mut create_err_logged = false;
    let mut wgc: Option<super::wgc::Wgc> = None;
    let mut wgc_next_try: Option<Instant> = None;
    let mut wgc_err_logged = false;
    let mut wgc_buf: Vec<u8> = vec![];
    // 只用 DXGI 时上一次 GDI 抽查的画面
    let mut probe_px: Option<Vec<u8>> = None;
    while !stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        // WGC 正在顶替不出帧的 DXGI 时不再试 DXGI（WGC 开着会让 DXGI 假装有帧，见文件头）
        let wgc_replaces_dxgi = policy.path() == Path::GdiFallback && wgc.is_some();
        if dxgi.is_none() && !wgc_replaces_dxgi && policy.should_try_dxgi(now) {
            match Dxgi::new(&d) {
                Ok(x) => {
                    dxgi = Some(x);
                    policy.dxgi_created(now);
                    create_err_logged = false;
                }
                Err(e) => {
                    if !create_err_logged {
                        log::warn!("[capture] DXGI 不可用（{e}），使用 GDI 抓屏，每 {}s 重试", policy::CREATE_RETRY.as_secs());
                        create_err_logged = true;
                    }
                    policy.dxgi_create_failed(now);
                }
            }
        }
        if !policy.path().uses_wgc() {
            wgc = None; // 只用 DXGI / 等 DXGI 首帧（用 GDI 比对）：不开 WGC
        } else if wgc.is_none() && wgc_next_try.is_none_or(|t| now >= t) {
            match super::wgc::Wgc::new(d.bounds.x as i32, d.bounds.y as i32) {
                Ok(w) => {
                    wgc = Some(w);
                    wgc_err_logged = false;
                }
                Err(e) => {
                    if !wgc_err_logged {
                        log::warn!("[capture] WGC 不可用（{e}），使用 GDI，每 {}s 重试", WGC_RETRY.as_secs());
                        wgc_err_logged = true;
                    }
                    wgc_next_try = Some(now + WGC_RETRY);
                }
            }
        }
        let label = path_label(policy.path(), wgc.is_some());
        if logged_path != Some(label) {
            log::info!("[capture] 抓屏路径 {} → {label} {} {}x{}", logged_path.unwrap_or("（开始）"), d.id, d.width, d.height);
            *path_out.lock().unwrap_or_else(|p| p.into_inner()) = label;
            logged_path = Some(label);
        }
        let emit_wait = last_emit.map(|t| interval.saturating_sub(t.elapsed())).unwrap_or_default();
        let gdi_wait = last_gdi.map(|t| interval.saturating_sub(t.elapsed())).unwrap_or_default();
        if let Some(x) = dxgi.as_mut() {
            // 等下一帧（画面没变时超时，交给视频管线重复上一帧；静止超时不算失败）：
            // 只用 DXGI 时有待出的帧就等到该出帧的时刻，否则最多等 100ms（来了新帧会立刻返回）；
            // 等 DXGI 首帧期间等到该用 GDI 抓下一帧的时刻
            let timeout = match policy.path() {
                Path::Dxgi if dirty => emit_wait,
                Path::Dxgi => DXGI_IDLE_WAIT,
                _ => gdi_wait,
            };
            match x.next(timeout.max(Duration::from_millis(1)), &mut desk) {
                Ok(true) => {
                    dirty = true;
                    desk_from_gdi = false;
                    if policy.dxgi_frame(Instant::now()) == policy::Action::DropDxgi {
                        dxgi = None;
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    log::info!("[capture] DXGI 需要重建：{e}");
                    dxgi = None;
                    policy.dxgi_lost();
                    continue;
                }
            }
            // 只用 DXGI 却一阵子没出帧：用 GDI 抽查画面变没变（DXGI 中途不出帧时画面会整场冻住，见 capture_policy::PROBE_EVERY）
            if policy.probe_due(Instant::now()) {
                if let Ok(g) = Gdi::grab(&d) {
                    let changed = probe_px.as_ref().is_some_and(|p| *p != g.px);
                    probe_px = Some(g.px);
                    if policy.probe_result(changed, Instant::now()) == policy::Action::DropDxgi {
                        log::warn!("[capture] 画面在变化但 DXGI 不再出帧（未接显示器？），改用 WGC / GDI 抓屏 {}", d.id);
                        dxgi = None;
                        probe_px = None;
                    }
                }
            }
        } else {
            std::thread::sleep(gdi_wait);
        }
        if let (true, Some(cap)) = (policy.path().uses_wgc(), wgc.as_mut()) {
            last_gdi = Some(Instant::now());
            match cap.poll(&mut wgc_buf) {
                Ok(got) => {
                    if let Some((w, h)) = got {
                        // 新画面换进 desk，旧的缓冲留给下一次用
                        if let Some(old) = desk.replace(Desk { w, h, px: std::mem::take(&mut wgc_buf) }) {
                            wgc_buf = old.px;
                        }
                        dirty = true;
                        desk_from_gdi = false;
                    }
                }
                Err(e) => {
                    log::warn!("[capture] WGC 抓屏出错（{e}），改用 GDI，{}s 后再试", WGC_RETRY.as_secs());
                    wgc = None;
                    wgc_next_try = Some(Instant::now() + WGC_RETRY);
                    continue;
                }
            }
        } else if policy.path().uses_gdi() {
            last_gdi = Some(Instant::now());
            match Gdi::grab(&d) {
                Ok(g) => {
                    let first = !desk_from_gdi;
                    let changed = !first && desk.as_ref().is_some_and(|k| k.px != g.px);
                    if policy.gdi_frame(changed, Instant::now()) == policy::Action::DropDxgi {
                        log::warn!("[capture] 画面在变化但 DXGI 一直不给帧（未接显示器 / 虚拟显卡？），改用 WGC / GDI 抓屏 {}", d.id,);
                        dxgi = None;
                    }
                    dirty |= first || changed;
                    desk = Some(g);
                    desk_from_gdi = true;
                }
                Err(e) => {
                    log::warn!("[capture] GDI 抓屏失败 {e}");
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
            }
        }
        if !dirty || last_emit.is_some_and(|t| t.elapsed() < interval) {
            continue;
        }
        let Some(dk) = desk.as_ref() else { continue };
        let ts = Instant::now();
        let (dw, dh) = (size.0 as usize, size.1 as usize);
        let src: &[u8] = if (dk.w, dk.h) != (dw, dh) {
            crate::nv12::downscale_bgra(&dk.px, dk.w * 4, dk.w, dk.h, dw, dh, &mut scaled);
            &scaled
        } else {
            &dk.px
        };
        crate::nv12::bgra_to_nv12(src, dw * 4, dw, dh, &mut nv12);
        sink(Frame { width: size.0, height: size.1, ts, data: FrameData::Nv12(Arc::new(std::mem::take(&mut nv12))) });
        last_emit = Some(ts);
        dirty = false;
    }
}

// ------------------------------------------------------------------ DXGI

struct Dxgi {
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    device: ID3D11Device,
}

impl Dxgi {
    fn new(d: &DisplayInfo) -> Result<Dxgi, String> {
        ensure_com();
        // SAFETY: 标准 DXGI / D3D11 调用，返回值都经过检查
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1：{e}"))?;
            let mut ai = 0;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut oi = 0;
                while let Ok(out) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let Ok(desc) = out.GetDesc() else { continue };
                    if !wide_eq(&desc.DeviceName, &d.id) {
                        continue;
                    }
                    let mut dev = None;
                    let mut ctx = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        None,
                        Some(&mut ctx),
                    )
                    .map_err(|e| format!("D3D11CreateDevice：{e}"))?;
                    let (Some(dev), Some(ctx)) = (dev, ctx) else { return Err("D3D11 设备为空".into()) };
                    let out1: IDXGIOutput1 = out.cast().map_err(|e| format!("IDXGIOutput1：{e}"))?;
                    let dup = out1.DuplicateOutput(&dev).map_err(|e| format!("DuplicateOutput：{e}"))?;
                    return Ok(Dxgi { ctx, dup, staging: None, device: dev });
                }
            }
        }
        Err(format!("找不到显示器 {}", d.id))
    }

    /// 取下一帧：画面有更新时写进 desk。返回是否需要出新帧（只有光标移动时不出）。
    fn next(&mut self, timeout: Duration, desk: &mut Option<Desk>) -> Result<bool, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res = None;
        // SAFETY: dup 有效；成功后必须 ReleaseFrame
        match unsafe { self.dup.AcquireNextFrame(timeout.as_millis().min(1000) as u32, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Err("ACCESS_LOST（桌面切换）".into()),
            Err(e) => return Err(format!("AcquireNextFrame：{e}")),
        }
        let r = self.handle_frame(&info, res, desk);
        // SAFETY: 与上面的 AcquireNextFrame 配对
        unsafe {
            let _ = self.dup.ReleaseFrame();
        }
        r
    }

    fn handle_frame(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        res: Option<windows::Win32::Graphics::Dxgi::IDXGIResource>,
        desk: &mut Option<Desk>,
    ) -> Result<bool, String> {
        let mut changed = false;
        // 只认真正的画面更新（LastPresentTime 非 0）：只有光标变化的帧不算，也不能据此认为 DXGI 能出画面
        // （win188 上画面帧一直不来，但注入鼠标后可能有光标帧）。DXGI 首帧到来前由 GDI 出画面，见 capture_policy
        if info.LastPresentTime != 0 {
            if let Some(res) = res {
                let tex: ID3D11Texture2D = res.cast().map_err(|e| format!("ID3D11Texture2D：{e}"))?;
                self.copy(&tex, desk)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    fn copy(&mut self, tex: &ID3D11Texture2D, desk: &mut Option<Desk>) -> Result<(), String> {
        let mut td = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: 读纹理描述、建 staging 纹理、拷贝并 Map 回 CPU；Map 成功必须 Unmap
        unsafe {
            tex.GetDesc(&mut td);
            if self.staging.as_ref().is_none_or(|s| s.1 != td.Width || s.2 != td.Height) {
                let mut sd = td;
                sd.Usage = D3D11_USAGE_STAGING;
                sd.BindFlags = 0;
                sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sd.MiscFlags = 0;
                sd.MipLevels = 1;
                sd.ArraySize = 1;
                let mut st = None;
                self.device.CreateTexture2D(&sd, None, Some(&mut st)).map_err(|e| format!("CreateTexture2D：{e}"))?;
                self.staging = st.map(|t| (t, td.Width, td.Height));
            }
            let Some((staging, w, h)) = self.staging.as_ref() else { return Err("staging 纹理为空".into()) };
            self.ctx.CopyResource(staging, tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).map_err(|e| format!("Map：{e}"))?;
            let (w, h) = (*w as usize, *h as usize);
            let pitch = m.RowPitch as usize;
            let src = std::slice::from_raw_parts(m.pData as *const u8, pitch * h);
            let dk = desk.get_or_insert_with(|| Desk { w, h, px: vec![] });
            dk.w = w;
            dk.h = h;
            dk.px.resize(w * h * 4, 0);
            for y in 0..h {
                dk.px[y * w * 4..(y + 1) * w * 4].copy_from_slice(&src[y * pitch..y * pitch + w * 4]);
            }
            self.ctx.Unmap(staging, 0);
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ GDI

struct Gdi;

impl Gdi {
    /// BitBlt 一个显示器（虚拟桌面坐标）；不画光标（CAPTUREBLT 不含光标）
    fn grab(d: &DisplayInfo) -> Result<Desk, String> {
        let (x, y, w, h) = (d.bounds.x as i32, d.bounds.y as i32, d.width as i32, d.height as i32);
        if w <= 0 || h <= 0 {
            return Err("显示器尺寸无效".into());
        }
        // SAFETY: 标准 GDI 调用；所有句柄都在函数末尾释放
        unsafe {
            let sdc = GetDC(None);
            if sdc.is_invalid() {
                return Err("GetDC 失败".into());
            }
            let mdc = CreateCompatibleDC(Some(sdc));
            let bmp = CreateCompatibleBitmap(sdc, w, h);
            let old = SelectObject(mdc, bmp.into());
            let ok = BitBlt(mdc, 0, 0, w, h, Some(sdc), x, y, SRCCOPY | CAPTUREBLT).is_ok();
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; (w * h * 4) as usize];
            let lines = if ok { GetDIBits(mdc, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS) } else { 0 };
            SelectObject(mdc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mdc);
            ReleaseDC(None, sdc);
            if !ok || lines == 0 {
                return Err("BitBlt / GetDIBits 失败（远程桌面已断开或最小化？）".into());
            }
            Ok(Desk { w: w as usize, h: h as usize, px })
        }
    }
}

/// 锁屏代理用：抓当前线程所在桌面的一块并转成 NV12；画面没变返回 None
pub struct GdiGrabber {
    d: DisplayInfo,
    out: (usize, usize),
    last: Vec<u8>,
    scaled: Vec<u8>,
}

impl GdiGrabber {
    pub fn new(x: i32, y: i32, w: u32, h: u32, out: (u32, u32)) -> GdiGrabber {
        let bounds = crate::Rect { x: x as f64, y: y as f64, width: w as f64, height: h as f64 };
        let d =
            DisplayInfo { id: String::new(), name: String::new(), width: w, height: h, primary: false, bounds, scale: 1.0, fake: false };
        GdiGrabber { d, out: (out.0 as usize, out.1 as usize), last: vec![], scaled: vec![] }
    }

    pub fn grab(&mut self) -> Result<Option<Vec<u8>>, String> {
        let g = Gdi::grab(&self.d)?;
        if g.px == self.last {
            return Ok(None);
        }
        let (dw, dh) = self.out;
        let src: &[u8] = if (g.w, g.h) != (dw, dh) {
            crate::nv12::downscale_bgra(&g.px, g.w * 4, g.w, g.h, dw, dh, &mut self.scaled);
            &self.scaled
        } else {
            &g.px
        };
        let mut out = vec![];
        crate::nv12::bgra_to_nv12(src, dw * 4, dw, dh, &mut out);
        self.last = g.px;
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn capture_primary_if_possible() {
        // CI 的 Windows 虚拟机可能没有可复制的桌面：抓不了只打印原因，不算失败
        let Some(d) = super::super::display::list().into_iter().next() else {
            println!("没有显示器");
            return;
        };
        let got: Arc<Mutex<Vec<(u32, u32)>>> = Arc::default();
        let g = got.clone();
        let sink: FrameSink = Arc::new(move |f: Frame| g.lock().unwrap().push((f.width, f.height)));
        match start(&d, CaptureParams { max_width: 1280, fps: 10 }, sink) {
            Ok(c) => {
                std::thread::sleep(Duration::from_millis(1500));
                let size = c.size();
                drop(c);
                let frames = got.lock().unwrap();
                println!("抓屏 {} → {:?}，{} 帧", d.id, size, frames.len());
                assert!(size.0 <= 1280 && size.0 % 2 == 0 && size.1 % 2 == 0);
                assert!(frames.iter().all(|s| *s == size));
            }
            Err(e) => println!("抓屏不可用：{e}"),
        }
    }
}
