//! Windows Graphics Capture（WGC，Win10 1903+）：从桌面合成器（DWM）取整个显示器的画面。
//!
//! 为什么需要：没接显示器的电脑（远程主机大多如此；win188 GTX 1050 Ti 空接口）显卡不往外扫描输出，
//! DXGI Desktop Duplication 一帧不给，以前只能退回 GDI BitBlt（2560×1440 约 12fps，Electron 版 Chromium 只有 1fps）。
//! WGC 拿的是 DWM 合成结果，不依赖扫描输出：2026-12-10 win188 实测 2560×1440 46fps。
//! 所以 DXGI 不出画面时先用 WGC，WGC 也用不了（UAC 安全桌面、旧系统）才用 GDI，见 dxgi.rs 的 run。
//!
//! - 帧池用 CreateFreeThreaded（不需要 DispatcherQueue），抓屏线程轮询 TryGetNextFrame，只取最新一帧；
//! - 不画光标（光标经 ctrl `cur` 单独同步）、不要黄色边框（Win11 支持，旧系统设置失败就算了）；
//! - 画面拷到 staging 纹理再 Map 回 CPU，输出紧凑 BGRA。

use windows::core::Interface;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;

pub struct Wgc {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    d3d: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    _item: GraphicsCaptureItem,
    size: SizeInt32,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

impl Wgc {
    /// 抓虚拟桌面坐标 (x, y) 所在的显示器（显示器左上角往里一个像素）
    pub fn new(x: i32, y: i32) -> Result<Wgc, String> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("系统不支持 Windows Graphics Capture".into());
        }
        // SAFETY: 标准 D3D11 / WinRT 互操作调用，返回值都经过检查
        unsafe {
            let mut dev = None;
            let mut ctx = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .map_err(|e| format!("D3D11CreateDevice：{e}"))?;
            let (Some(device), Some(ctx)) = (dev, ctx) else { return Err("D3D11 设备为空".into()) };
            let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice：{e}"))?;
            let d3d: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .and_then(|i| i.cast())
                .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice：{e}"))?;
            let mon = MonitorFromPoint(POINT { x: x + 1, y: y + 1 }, MONITOR_DEFAULTTONULL);
            if mon.is_invalid() {
                return Err(format!("找不到 ({x}, {y}) 处的显示器"));
            }
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| format!("IGraphicsCaptureItemInterop：{e}"))?;
            let item: GraphicsCaptureItem = interop.CreateForMonitor(mon).map_err(|e| format!("CreateForMonitor：{e}"))?;
            let size = item.Size().map_err(|e| format!("GraphicsCaptureItem.Size：{e}"))?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, FORMAT, BUFFERS, size)
                .map_err(|e| format!("CreateFreeThreaded：{e}"))?;
            let session = pool.CreateCaptureSession(&item).map_err(|e| format!("CreateCaptureSession：{e}"))?;
            // 光标单独同步；Win11 才能去掉黄框，旧系统设置失败不影响抓屏
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIsBorderRequired(false);
            session.StartCapture().map_err(|e| format!("StartCapture：{e}"))?;
            Ok(Wgc { device, ctx, d3d, pool, session, _item: item, size, staging: None })
        }
    }

    /// 取最新一帧（不等待）：有新画面时写进 px（紧凑 BGRA）并返回 Some((宽, 高))；没有新画面返回 None
    pub fn poll(&mut self, px: &mut Vec<u8>) -> Result<Option<(usize, usize)>, String> {
        // 帧池里可能攒了几帧，只要最新的；旧的立刻还给帧池
        let mut latest = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            if let Some(old) = latest.replace(f) {
                let _ = old.Close();
            }
        }
        let Some(frame) = latest else { return Ok(None) };
        let r = self.copy_frame(&frame, px);
        let _ = frame.Close();
        r
    }

    fn copy_frame(
        &mut self,
        frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
        px: &mut Vec<u8>,
    ) -> Result<Option<(usize, usize)>, String> {
        let cs = frame.ContentSize().map_err(|e| format!("ContentSize：{e}"))?;
        if cs.Width != self.size.Width || cs.Height != self.size.Height {
            // 显示器分辨率变了：按新尺寸重建帧池，这一帧不要（会话通常也会按新尺寸重开抓屏）
            self.size = cs;
            self.pool.Recreate(&self.d3d, FORMAT, BUFFERS, cs).map_err(|e| format!("Recreate：{e}"))?;
            return Ok(None);
        }
        let surf = frame.Surface().map_err(|e| format!("Surface：{e}"))?;
        let access: IDirect3DDxgiInterfaceAccess = surf.cast().map_err(|e| format!("IDirect3DDxgiInterfaceAccess：{e}"))?;
        // SAFETY: 取帧纹理、建 staging 纹理、拷贝并 Map 回 CPU；Map 成功必须 Unmap
        unsafe {
            let tex: ID3D11Texture2D = access.GetInterface().map_err(|e| format!("GetInterface：{e}"))?;
            let mut td = D3D11_TEXTURE2D_DESC::default();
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
            let Some((staging, _, _)) = self.staging.as_ref() else { return Err("staging 纹理为空".into()) };
            self.ctx.CopyResource(staging, &tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).map_err(|e| format!("Map：{e}"))?;
            // 只取内容区域（纹理可能比内容大）
            let w = (cs.Width.max(0) as usize).min(td.Width as usize);
            let h = (cs.Height.max(0) as usize).min(td.Height as usize);
            let pitch = m.RowPitch as usize;
            let src = std::slice::from_raw_parts(m.pData as *const u8, pitch * td.Height as usize);
            px.resize(w * h * 4, 0);
            for y in 0..h {
                px[y * w * 4..(y + 1) * w * 4].copy_from_slice(&src[y * pitch..y * pitch + w * 4]);
            }
            self.ctx.Unmap(staging, 0);
            Ok(Some((w, h)))
        }
    }
}

impl Drop for Wgc {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
