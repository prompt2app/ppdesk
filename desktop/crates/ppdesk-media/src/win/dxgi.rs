//! Windows 抓屏：DXGI Desktop Duplication（每个显示器一个 IDXGIOutputDuplication），失败时回退 GDI BitBlt。
//!
//! - 画面拷到 staging 纹理再 Map 回 CPU；DXGI 不带光标，按 DXGI_OUTDUPL_POINTER_SHAPE_INFO 自己画上（[`crate::cursor`]）；
//!   只动鼠标时 DXGI 也会返回帧（LastMouseUpdateTime），用上一张干净画面重新合成，光标移动不会掉帧。
//! - 按画质档位限宽缩小后转 NV12（BT.709 limited），帧率不超过档位上限。
//! - ACCESS_LOST（UAC 安全桌面、锁屏、分辨率变化）时重建；重建失败先用 GDI 顶上，每 2 秒再试 DXGI。
//! - 远程桌面会话里 DuplicateOutput 通常失败（E_ACCESSDENIED / UNSUPPORTED），直接走 GDI。

use super::{ensure_com, wide_eq};
use crate::cursor::{self, CursorShape};
use crate::{scaled_size, CaptureParams, CaptureStream, DisplayInfo, Frame, FrameData, FrameSink};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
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
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO};

pub struct WinCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    size: (u32, u32),
}

impl CaptureStream for WinCapture {
    fn size(&self) -> (u32, u32) {
        self.size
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
    let thread = std::thread::Builder::new()
        .name("ppdesk-capture".into())
        .spawn(move || run(st, d, size, fps, sink))
        .map_err(|e| format!("启动抓屏线程失败：{e}"))?;
    Ok(Box::new(WinCapture { stop, thread: Some(thread), size }))
}

/// 一张原始分辨率的 BGRA 画面（紧凑行宽）
struct Desk {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

struct Pointer {
    visible: bool,
    x: i32,
    y: i32,
    shape: Option<CursorShape>,
}

fn run(stop: Arc<AtomicBool>, d: DisplayInfo, size: (u32, u32), fps: u32, sink: FrameSink) {
    ensure_com();
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut dxgi: Option<Dxgi> = None;
    let mut last_dxgi_try: Option<Instant> = None;
    let mut desk: Option<Desk> = None;
    let mut ptr = Pointer { visible: false, x: 0, y: 0, shape: None };
    let mut last_emit: Option<Instant> = None;
    let mut dirty = false;
    let mut scaled = vec![];
    let mut nv12 = vec![];
    let mut using_gdi_logged = false;
    while !stop.load(Ordering::SeqCst) {
        if dxgi.is_none() && last_dxgi_try.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            last_dxgi_try = Some(Instant::now());
            match Dxgi::new(&d) {
                Ok(x) => {
                    log::info!("[capture] DXGI 抓屏 {} {}x{}", d.id, d.width, d.height);
                    dxgi = Some(x);
                    using_gdi_logged = false;
                }
                Err(e) => {
                    if !using_gdi_logged {
                        log::warn!("[capture] DXGI 不可用（{e}），使用 GDI 抓屏");
                        using_gdi_logged = true;
                    }
                }
            }
        }
        let wait = last_emit.map(|t| interval.saturating_sub(t.elapsed())).unwrap_or_default();
        if let Some(x) = dxgi.as_mut() {
            // 等下一帧，最多等到该出帧的时刻（画面没变时超时，交给视频管线重复上一帧）
            match x.next(wait.max(Duration::from_millis(1)), &mut desk, &mut ptr) {
                Ok(changed) => dirty |= changed,
                Err(e) => {
                    log::info!("[capture] DXGI 需要重建：{e}");
                    dxgi = None;
                    continue;
                }
            }
        } else {
            std::thread::sleep(wait);
            match Gdi::grab(&d) {
                Ok(g) => {
                    desk = Some(g);
                    dirty = true;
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
        let mut img = dk.px.clone();
        if let (true, Some(shape)) = (ptr.visible && dxgi.is_some(), ptr.shape.as_ref()) {
            cursor::draw(&mut img, dk.w * 4, dk.w, dk.h, shape, ptr.x, ptr.y);
        }
        let (dw, dh) = (size.0 as usize, size.1 as usize);
        let src: &[u8] = if (dk.w, dk.h) != (dw, dh) {
            crate::nv12::downscale_bgra(&img, dk.w * 4, dk.w, dk.h, dw, dh, &mut scaled);
            &scaled
        } else {
            &img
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

    /// 取下一帧：画面有更新时写进 desk；光标位置 / 形状更新时改 ptr。返回是否需要出新帧。
    fn next(&mut self, timeout: Duration, desk: &mut Option<Desk>, ptr: &mut Pointer) -> Result<bool, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res = None;
        // SAFETY: dup 有效；成功后必须 ReleaseFrame
        match unsafe { self.dup.AcquireNextFrame(timeout.as_millis().min(1000) as u32, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Err("ACCESS_LOST（桌面切换）".into()),
            Err(e) => return Err(format!("AcquireNextFrame：{e}")),
        }
        let r = self.handle_frame(&info, res, desk, ptr);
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
        ptr: &mut Pointer,
    ) -> Result<bool, String> {
        let mut changed = false;
        if info.LastPresentTime != 0 || desk.is_none() {
            if let Some(res) = res {
                let tex: ID3D11Texture2D = res.cast().map_err(|e| format!("ID3D11Texture2D：{e}"))?;
                self.copy(&tex, desk)?;
                changed = true;
            }
        }
        if info.LastMouseUpdateTime != 0 {
            let p = info.PointerPosition;
            let visible = p.Visible.as_bool();
            if visible != ptr.visible || p.Position.x != ptr.x || p.Position.y != ptr.y {
                changed = true;
            }
            ptr.visible = visible;
            ptr.x = p.Position.x;
            ptr.y = p.Position.y;
            if info.PointerShapeBufferSize > 0 {
                let mut buf = vec![0u8; info.PointerShapeBufferSize as usize];
                let mut req = 0u32;
                let mut si = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                // SAFETY: buf 足够大（PointerShapeBufferSize）
                if unsafe { self.dup.GetFramePointerShape(buf.len() as u32, buf.as_mut_ptr().cast(), &mut req, &mut si) }.is_ok() {
                    let height = if si.Type == cursor::SHAPE_MONOCHROME { si.Height / 2 } else { si.Height };
                    ptr.shape = Some(CursorShape { kind: si.Type, width: si.Width, height, pitch: si.Pitch, data: buf });
                    changed = true;
                }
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
    /// BitBlt 一个显示器（虚拟桌面坐标），并用 DrawIconEx 把光标画上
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
            // 光标
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if ok && GetCursorInfo(&mut ci).is_ok() && ci.flags.0 & CURSOR_SHOWING.0 != 0 {
                let mut ii = ICONINFO::default();
                if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                    let cx = ci.ptScreenPos.x - x - ii.xHotspot as i32;
                    let cy = ci.ptScreenPos.y - y - ii.yHotspot as i32;
                    let _ = DrawIconEx(mdc, cx, cy, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
                    if !ii.hbmMask.is_invalid() {
                        let _ = DeleteObject(ii.hbmMask.into());
                    }
                    if !ii.hbmColor.is_invalid() {
                        let _ = DeleteObject(ii.hbmColor.into());
                    }
                }
            }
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
