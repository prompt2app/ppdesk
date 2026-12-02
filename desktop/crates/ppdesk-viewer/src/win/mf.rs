//! Windows H.264 解码（SPEC-RS §18.7）：系统自带的 Microsoft H.264 解码 MFT（同步 MFT），同步一进一出。
//!
//! - **开始流之前**设 `CODECAPI_AVLowLatencyMode = TRUE`，否则 MS 解码器会为重排攒几帧（延迟多 2–4 帧）；
//! - 有硬件 GPU 时把共用的 D3D11 设备经 `IMFDXGIDeviceManager` 交给 MFT（DXVA）：输出是解码器纹理池里的一片，
//!   在显存里拷进解码器自有的 NV12 纹理（4 个轮转，呈现线程还在用的不覆盖）后立即还给 MFT，不回读；
//! - 没有硬件（虚拟机、gwin、CI 的 Basic Render Driver / WARP）或 DXVA 建不起来时，同一个 MFT 软件解码，
//!   输出系统内存 NV12（行宽对齐、高度按宏块对齐，按显示区域裁出），呈现线程上传；
//! - `PPDESK_MF_DXVA=0` 关掉 DXVA，`=force` 在软件适配器上也试 DXVA（测试用）。

use super::{ensure_mf, shared, D3d, NvTex, TexFrame};
use crate::decode::{ColorInfo, DecodedFrame, Decoder, Planes};
use std::mem::ManuallyDrop;
use std::sync::Arc;
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_FORMAT_SUPPORT_SHADER_SAMPLE,
    D3D11_FORMAT_SUPPORT_TEXTURE2D, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType,
    IMFSample, IMFTransform, MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFNominalRange_0_255, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoTransferMatrix_BT601,
    MFVideoTransferMatrix_BT709, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;

/// 输出格式（每次 STREAM_CHANGE 后重读）
#[derive(Clone, Copy, Debug, Default)]
struct OutFmt {
    /// 解码缓冲尺寸（高度按 16 对齐，如 1920 × 1088）
    aw: u32,
    ah: u32,
    /// 显示区域
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    /// 系统内存输出的行宽（字节）
    stride: u32,
    color: ColorInfo,
}

struct Dxva {
    d3d: Arc<D3d>,
    _mgr: IMFDXGIDeviceManager,
    ring: Vec<Arc<NvTex>>,
}

pub struct MfDecoder {
    t: IMFTransform,
    dxva: Option<Dxva>,
    fmt: Option<OutFmt>,
    provides_samples: bool,
    out_size: u32,
    n: i64,
    name: String,
}

// SAFETY: 只在视频线程（持有 &mut self）里使用；MF 对象是 MTA 自由线程的
unsafe impl Send for MfDecoder {}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("{what}：{e}")
}

fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

impl MfDecoder {
    pub fn new() -> Result<MfDecoder, String> {
        ensure_mf()?;
        let mode = std::env::var("PPDESK_MF_DXVA").unwrap_or_default();
        if mode != "0" {
            match shared() {
                Ok(d3d) if d3d.hardware || mode.eq_ignore_ascii_case("force") => match Self::build(Some(d3d)) {
                    Ok(d) => return Ok(d),
                    Err(e) => log::warn!("[viewer] DXVA 解码不可用，改用软件解码：{e}"),
                },
                Ok(_) => {}
                Err(e) => log::warn!("[viewer] {e}，用软件解码"),
            }
        }
        Self::build(None)
    }

    fn create_transform() -> Result<IMFTransform, String> {
        // SAFETY: 标准 COM 创建；失败时按系统枚举到的第一个同步解码 MFT
        unsafe {
            match CoCreateInstance::<_, IMFTransform>(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER) {
                Ok(t) => Ok(t),
                Err(e) => {
                    let list = super::decoder_activates()?;
                    let a = list.first().ok_or_else(|| format!("没有 H.264 解码 MFT（{e}）"))?;
                    a.ActivateObject::<IMFTransform>().map_err(err("ActivateObject"))
                }
            }
        }
    }

    fn build(d3d: Option<Arc<D3d>>) -> Result<MfDecoder, String> {
        let t = Self::create_transform()?;
        // SAFETY: 标准 MF 调用，返回值都经过检查
        unsafe {
            let attrs = t.GetAttributes().map_err(err("GetAttributes"))?;
            // 低延迟模式必须在设媒体类型、开始流之前设
            attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1).map_err(err("AVLowLatencyMode"))?;
            if let Ok(c) = t.cast::<ICodecAPI>() {
                let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            }
            let mut dxva = None;
            if let Some(d3d) = d3d {
                if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                    return Err("解码 MFT 不支持 D3D11".into());
                }
                let need = (D3D11_FORMAT_SUPPORT_TEXTURE2D.0 | D3D11_FORMAT_SUPPORT_SHADER_SAMPLE.0) as u32;
                let sup = d3d.device.CheckFormatSupport(DXGI_FORMAT_NV12).unwrap_or(0);
                if sup & need != need {
                    return Err("显卡不支持 NV12 纹理采样".into());
                }
                let mut token = 0u32;
                let mut mgr: Option<IMFDXGIDeviceManager> = None;
                MFCreateDXGIDeviceManager(&mut token, &mut mgr).map_err(err("MFCreateDXGIDeviceManager"))?;
                let mgr = mgr.ok_or("MFCreateDXGIDeviceManager 返回空")?;
                mgr.ResetDevice(&d3d.device, token).map_err(err("ResetDevice"))?;
                t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize).map_err(err("SET_D3D_MANAGER"))?;
                dxva = Some(Dxva { d3d, _mgr: mgr, ring: vec![] });
            }
            let it = MFCreateMediaType().map_err(err("MFCreateMediaType"))?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(err("MAJOR_TYPE"))?;
            it.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(err("SUBTYPE"))?;
            it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(err("INTERLACE_MODE"))?;
            t.SetInputType(0, &it, 0).map_err(err("SetInputType"))?;
            let mut d = MfDecoder {
                t,
                name: if dxva.is_some() { "MediaFoundation(DXVA)".into() } else { "MediaFoundation(sw)".into() },
                dxva,
                fmt: None,
                provides_samples: false,
                out_size: 0,
                n: 0,
            };
            d.set_output()?;
            d.t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(err("BEGIN_STREAMING"))?;
            d.t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(err("START_OF_STREAM"))?;
            log::info!("[viewer] H.264 解码器：{}", d.name);
            Ok(d)
        }
    }

    /// 选 NV12 输出类型并读出尺寸、显示区域、色彩（开始时和 STREAM_CHANGE 后调用）
    fn set_output(&mut self) -> Result<(), String> {
        // SAFETY: 标准 MF 调用
        unsafe {
            let mut chosen: Option<IMFMediaType> = None;
            for i in 0..32 {
                let Ok(m) = self.t.GetOutputAvailableType(0, i) else { break };
                if m.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    chosen = Some(m);
                    break;
                }
            }
            let m = chosen.ok_or("解码 MFT 没有 NV12 输出")?;
            self.t.SetOutputType(0, &m, 0).map_err(err("SetOutputType"))?;
            let info = self.t.GetOutputStreamInfo(0).map_err(err("GetOutputStreamInfo"))?;
            self.provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            self.out_size = info.cbSize;
            self.fmt = m.GetUINT64(&MF_MT_FRAME_SIZE).ok().map(|fs| {
                let (aw, ah) = unpack(fs);
                let area = |key: &GUID| -> Option<MFVideoArea> {
                    let mut a = MFVideoArea::default();
                    let mut got = 0u32;
                    let buf = std::slice::from_raw_parts_mut(&mut a as *mut MFVideoArea as *mut u8, std::mem::size_of::<MFVideoArea>());
                    m.GetBlob(key, buf, Some(&mut got)).ok()?;
                    (got as usize == std::mem::size_of::<MFVideoArea>() && a.Area.cx > 0 && a.Area.cy > 0).then_some(a)
                };
                let (x, y, w, h) = match area(&MF_MT_MINIMUM_DISPLAY_APERTURE).or_else(|| area(&MF_MT_GEOMETRIC_APERTURE)) {
                    Some(a) => {
                        let x = a.OffsetX.value.max(0) as u32;
                        let y = a.OffsetY.value.max(0) as u32;
                        (x, y, (a.Area.cx as u32).min(aw.saturating_sub(x)), (a.Area.cy as u32).min(ah.saturating_sub(y)))
                    }
                    None => (0, 0, aw, ah),
                };
                let stride = m.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| (s as i32).unsigned_abs()).unwrap_or(aw).max(aw);
                // 码流 VUI 的矩阵与范围；没写时按高清惯例（≥ 720 行 BT.709）
                let bt709 = match m.GetUINT32(&MF_MT_YUV_MATRIX) {
                    Ok(v) if v == MFVideoTransferMatrix_BT709.0 as u32 => true,
                    Ok(v) if v == MFVideoTransferMatrix_BT601.0 as u32 => false,
                    _ => h >= 720,
                };
                let full_range = m.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok() == Some(MFNominalRange_0_255.0 as u32);
                OutFmt { aw, ah, x, y, w, h, stride, color: ColorInfo { bt709, full_range } }
            });
            if let Some(f) = self.fmt {
                log::info!(
                    "[viewer] MF 输出 NV12 {}x{}（显示 {}x{}，行宽 {}），{}",
                    f.aw,
                    f.ah,
                    f.w,
                    f.h,
                    f.stride,
                    if self.provides_samples { "MFT 分配样本" } else { "自行分配样本" }
                );
            }
            Ok(())
        }
    }

    fn make_sample(&mut self, data: &[u8]) -> Result<IMFSample, String> {
        // SAFETY: 新建内存缓冲区并拷入数据；Lock/Unlock 配对
        unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32).map_err(err("MFCreateMemoryBuffer"))?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(err("Lock"))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = buf.Unlock();
            buf.SetCurrentLength(data.len() as u32).map_err(err("SetCurrentLength"))?;
            let s = MFCreateSample().map_err(err("MFCreateSample"))?;
            s.AddBuffer(&buf).map_err(err("AddBuffer"))?;
            // 时间戳只要单调（低延迟模式不按它排期）
            self.n += 1;
            let _ = s.SetSampleTime(self.n * 166_666);
            let _ = s.SetSampleDuration(166_666);
            Ok(s)
        }
    }

    /// 把输出取干净，返回最后一帧
    fn drain(&mut self, key: bool) -> Result<Option<DecodedFrame>, String> {
        let mut last = None;
        for _ in 0..16 {
            let out_sample = if self.provides_samples {
                None
            } else {
                let fmt = self.fmt.unwrap_or_default();
                let size = self.out_size.max(fmt.stride * fmt.ah * 3 / 2).max(1);
                // SAFETY: 新建输出缓冲区
                unsafe {
                    let b = MFCreateMemoryBuffer(size).map_err(err("MFCreateMemoryBuffer"))?;
                    let s = MFCreateSample().map_err(err("MFCreateSample"))?;
                    s.AddBuffer(&b).map_err(err("AddBuffer"))?;
                    Some(s)
                }
            };
            let mut odb = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY: odb 里的 sample / events 由我们负责释放（ManuallyDrop::take）
            let r = unsafe { self.t.ProcessOutput(0, &mut odb, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut odb[0].pSample) };
            drop(unsafe { ManuallyDrop::take(&mut odb[0].pEvents) });
            match r {
                Ok(()) => {
                    if let Some(s) = sample {
                        last = Some(self.frame(&s, key)?);
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(last),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.set_output()?,
                Err(e) => return Err(format!("ProcessOutput：{e}")),
            }
        }
        Ok(last)
    }

    fn frame(&mut self, s: &IMFSample, key: bool) -> Result<DecodedFrame, String> {
        let f = self.fmt.ok_or("没有输出格式")?;
        if f.w == 0 || f.h == 0 {
            return Err("输出尺寸为 0".into());
        }
        // SAFETY: 读输出样本的缓冲区
        let buf = unsafe { s.GetBufferByIndex(0) }.map_err(err("GetBufferByIndex"))?;
        if let Some(dx) = self.dxva.as_mut() {
            let db: IMFDXGIBuffer = buf.cast().map_err(err("IMFDXGIBuffer"))?;
            let mut tex: Option<ID3D11Texture2D> = None;
            // SAFETY: GetResource 按 IID 返回 +1 的纹理
            unsafe {
                db.GetResource(&ID3D11Texture2D::IID, &mut tex as *mut _ as *mut *mut std::ffi::c_void).map_err(err("GetResource"))?;
            }
            let src = tex.ok_or("解码输出没有纹理")?;
            let sub = unsafe { db.GetSubresourceIndex() }.map_err(err("GetSubresourceIndex"))?;
            let dst = take_ring(dx, f.w, f.h)?;
            {
                let _g = dx.d3d.lock();
                let bx = D3D11_BOX { left: f.x, top: f.y, front: 0, right: f.x + dst.tw, bottom: f.y + dst.th, back: 1 };
                // SAFETY: 两者都是 NV12、同一设备；区域在源纹理范围内（显示区域 ≤ 解码尺寸，偶数对齐）
                unsafe { dx.d3d.context.CopySubresourceRegion(&dst.tex, 0, 0, 0, 0, &src, sub, Some(&bx)) };
            }
            return Ok(DecodedFrame {
                width: f.w,
                height: f.h,
                planes: Planes::Texture(TexFrame { tex: dst, d3d: dx.d3d.clone(), w: f.w, h: f.h }),
                color: f.color,
                key,
            });
        }
        // 系统内存 NV12：优先 IMF2DBuffer（行宽以它为准），否则连续缓冲按输出类型的行宽
        let (cw, ch) = (f.w.div_ceil(2) as usize, f.h.div_ceil(2) as usize);
        let (w, h) = (f.w as usize, f.h as usize);
        let mut y = vec![0u8; w * h];
        let mut uv = vec![0u8; cw * 2 * ch];
        let copy = |base: *const u8, pitch: usize, len: usize, y: &mut [u8], uv: &mut [u8]| -> Result<(), String> {
            let uv_off = pitch * f.ah as usize;
            let need = uv_off + pitch * (f.y as usize / 2 + ch);
            if pitch < f.x as usize + w || (len > 0 && len < need) {
                return Err(format!("输出缓冲区太小（{len} < {need}，行宽 {pitch}）"));
            }
            // SAFETY: 上面已检查缓冲区覆盖要读的范围
            unsafe {
                for r in 0..h {
                    std::ptr::copy_nonoverlapping(base.add((f.y as usize + r) * pitch + f.x as usize), y.as_mut_ptr().add(r * w), w);
                }
                let xo = f.x as usize & !1;
                for r in 0..ch {
                    std::ptr::copy_nonoverlapping(
                        base.add(uv_off + (f.y as usize / 2 + r) * pitch + xo),
                        uv.as_mut_ptr().add(r * cw * 2),
                        cw * 2,
                    );
                }
            }
            Ok(())
        };
        // SAFETY: Lock / Unlock 配对；指针只在锁定期间使用
        unsafe {
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                let mut p = std::ptr::null_mut();
                let mut pitch = 0i32;
                if b2.Lock2D(&mut p, &mut pitch).is_ok() {
                    let r = if pitch > 0 && !p.is_null() {
                        copy(p, pitch as usize, 0, &mut y, &mut uv)
                    } else {
                        Err(format!("行宽 {pitch}"))
                    };
                    let _ = b2.Unlock2D();
                    r?;
                    return Ok(DecodedFrame { width: f.w, height: f.h, planes: Planes::Nv12 { y, uv }, color: f.color, key });
                }
            }
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            buf.Lock(&mut p, None, Some(&mut len)).map_err(err("Lock"))?;
            let r = copy(p, f.stride as usize, len as usize, &mut y, &mut uv);
            let _ = buf.Unlock();
            r?;
        }
        Ok(DecodedFrame { width: f.w, height: f.h, planes: Planes::Nv12 { y, uv }, color: f.color, key })
    }
}

/// 取一个没人在用的输出纹理（4 个轮转；呈现线程还拿着的不覆盖，不够时新建）
fn take_ring(dx: &mut Dxva, w: u32, h: u32) -> Result<Arc<NvTex>, String> {
    let (tw, th) = ((w + 1) & !1, (h + 1) & !1);
    dx.ring.retain(|t| t.tw == tw && t.th == th);
    if let Some(t) = dx.ring.iter().find(|t| Arc::strong_count(t) == 1) {
        return Ok(t.clone());
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: tw,
        Height: th,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let dev = &dx.d3d.device;
    // SAFETY: 描述合法；视图按 NV12 的两个平面（R8 / R8G8）建
    unsafe {
        let mut tex = None;
        dev.CreateTexture2D(&desc, None, Some(&mut tex)).map_err(err("CreateTexture2D(NV12)"))?;
        let tex: ID3D11Texture2D = tex.ok_or("CreateTexture2D 返回空")?;
        let srv = |fmt: DXGI_FORMAT| -> Result<ID3D11ShaderResourceView, String> {
            let d = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
            };
            let mut v = None;
            dev.CreateShaderResourceView(&tex, Some(&d), Some(&mut v)).map_err(err("CreateShaderResourceView"))?;
            v.ok_or_else(|| "CreateShaderResourceView 返回空".to_string())
        };
        let t = Arc::new(NvTex { srv_y: srv(DXGI_FORMAT_R8_UNORM)?, srv_uv: srv(DXGI_FORMAT_R8G8_UNORM)?, tex, tw, th });
        if dx.ring.len() < 4 {
            dx.ring.push(t.clone());
        }
        Ok(t)
    }
}

impl Decoder for MfDecoder {
    fn decode(&mut self, data: &[u8], key: bool) -> Result<Option<DecodedFrame>, String> {
        let s = self.make_sample(data)?;
        // SAFETY: 同步 MFT：ProcessInput 后把输出取干净
        match unsafe { self.t.ProcessInput(0, &s, 0) } {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                // 还有没取的输出：先取再送（低延迟模式下不应发生）
                let early = self.drain(key)?;
                unsafe { self.t.ProcessInput(0, &s, 0) }.map_err(err("ProcessInput"))?;
                return Ok(self.drain(key)?.or(early));
            }
            Err(e) => return Err(format!("ProcessInput：{e}")),
        }
        self.drain(key)
    }

    fn name(&self) -> String {
        self.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_without_crash() {
        let mut d = match MfDecoder::new() {
            Ok(d) => d,
            Err(e) => {
                println!("H.264 解码 MFT 不可用：{e}");
                return;
            }
        };
        println!("{}", d.name());
        // 没有 SPS/PPS 的垃圾数据：解不出帧，可以报错，但不能崩
        let r = d.decode(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x33, 0xff], true);
        println!("垃圾输入：{:?}", r.as_ref().map(|f| f.is_some()));
    }
}
