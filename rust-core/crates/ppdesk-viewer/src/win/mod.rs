//! Windows 原生控制端（SPEC-RS §18.7–18.8）：
//! - [`mf`]：Media Foundation 的 H.264 解码 MFT（低延迟模式；有硬件时 DXVA 输出 D3D11 纹理，否则软件输出 NV12）；
//! - [`render`]：D3D11 着色呈现，交换链经 DirectComposition 挂在窗口上、画在透明 WebView2 **下面**；
//! - 进程内共用一个 D3D11 设备（硬件优先，没有就 WARP），开多线程保护，解码与呈现共用，DXVA 输出不出显存。

pub mod mf;
pub mod render;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MFMediaType_Video, MFStartup, MFTEnumEx, MFVideoFormat_H264, MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_DECODER,
    MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

thread_local! {
    static COM: () = {
        // SAFETY: 每个线程只初始化一次；主线程已经是 STA 时返回 RPC_E_CHANGED_MODE，忽略即可
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    };
}

/// 本线程初始化 COM（MTA）
pub fn ensure_com() {
    COM.with(|_| {});
}

static MF_INIT: Once = Once::new();
static MF_OK: AtomicBool = AtomicBool::new(false);

pub(crate) fn ensure_mf() -> Result<(), String> {
    ensure_com();
    MF_INIT.call_once(|| {
        // SAFETY: 进程内只调用一次
        MF_OK.store(unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_ok(), Ordering::SeqCst);
    });
    if MF_OK.load(Ordering::SeqCst) {
        Ok(())
    } else {
        Err("Media Foundation 不可用（Windows N 版需安装「媒体功能包」，Server 需安装「媒体基础」）".into())
    }
}

/// 进程内共用的 D3D11 设备
pub struct D3d {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    mt: ID3D11Multithread,
    /// 硬件适配器（不是 WARP / Microsoft Basic Render Driver）：只有硬件时才开 DXVA
    pub hardware: bool,
    /// 适配器名（统计与日志）
    pub adapter: String,
}

// SAFETY: ID3D11Device 是自由线程的；立即上下文开了多线程保护（SetMultithreadProtected），
// 多步操作（呈现一帧、DXVA 输出拷贝）再用 [`D3d::lock`] 包成原子的
unsafe impl Send for D3d {}
// SAFETY: 同上
unsafe impl Sync for D3d {}

/// 立即上下文的独占区间（ID3D11Multithread::Enter / Leave）
pub struct CtxGuard<'a>(&'a ID3D11Multithread);

impl Drop for CtxGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: 与 lock() 里的 Enter 配对
        unsafe { self.0.Leave() };
    }
}

impl D3d {
    pub fn lock(&self) -> CtxGuard<'_> {
        // SAFETY: Enter / Leave 配对（CtxGuard 的 Drop）
        unsafe { self.mt.Enter() };
        CtxGuard(&self.mt)
    }

    /// 设备是否还能用（显卡驱动重置、拔掉外接显卡后会失效）
    pub fn alive(&self) -> bool {
        // SAFETY: 只读查询
        unsafe { self.device.GetDeviceRemovedReason() }.is_ok()
    }

    /// D3D11 / DXGI 不需要 COM 初始化（可在主线程调用，不改变它的套间）
    fn create() -> Result<D3d, String> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
        let force_warp = std::env::var("PPDESK_D3D").map(|v| v.eq_ignore_ascii_case("warp")).unwrap_or(false);
        let try_create =
            |kind: D3D_DRIVER_TYPE, flags: D3D11_CREATE_DEVICE_FLAG| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
                let mut dev = None;
                let mut ctx = None;
                let mut fl = D3D_FEATURE_LEVEL::default();
                // SAFETY: 输出参数都是本地变量
                unsafe {
                    D3D11CreateDevice(
                        None,
                        kind,
                        HMODULE::default(),
                        flags,
                        Some(&levels),
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        Some(&mut fl),
                        Some(&mut ctx),
                    )?;
                }
                match (dev, ctx) {
                    (Some(d), Some(c)) => Ok((d, c)),
                    _ => Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)),
                }
            };
        let base = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let video = base | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let mut errs = vec![];
        let mut got = None;
        if !force_warp {
            for flags in [video, base] {
                match try_create(D3D_DRIVER_TYPE_HARDWARE, flags) {
                    Ok(x) => {
                        got = Some(x);
                        break;
                    }
                    Err(e) => errs.push(format!("硬件：{e}")),
                }
            }
        }
        if got.is_none() {
            match try_create(D3D_DRIVER_TYPE_WARP, base) {
                Ok(x) => got = Some(x),
                Err(e) => errs.push(format!("WARP：{e}")),
            }
        }
        let (device, context) = got.ok_or_else(|| format!("建不了 D3D11 设备（{}）", errs.join("；")))?;
        let mt: ID3D11Multithread = context.cast().map_err(|e| format!("ID3D11Multithread：{e}"))?;
        // SAFETY: 设备刚建好
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
        let (hardware, adapter) = adapter_info(&device);
        log::info!("[viewer] D3D11 设备：{adapter}（{}）", if hardware { "硬件" } else { "软件" });
        Ok(D3d { device, context, mt, hardware, adapter })
    }
}

fn adapter_info(device: &ID3D11Device) -> (bool, String) {
    // SAFETY: 只读查询
    unsafe {
        let Ok(dxgi) = device.cast::<IDXGIDevice>() else { return (false, "?".into()) };
        let Ok(adapter) = dxgi.GetAdapter() else { return (false, "?".into()) };
        let Ok(a1) = adapter.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter1>() else { return (false, "?".into()) };
        let Ok(d) = a1.GetDesc1() else { return (false, "?".into()) };
        let n = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
        let name = String::from_utf16_lossy(&d.Description[..n]);
        // WARP 与 Microsoft Basic Render Driver：VendorId 0x1414，DeviceId 0x8c；或带 SOFTWARE 标志
        let soft = (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 || (d.VendorId == 0x1414 && d.DeviceId == 0x8c);
        (!soft, name)
    }
}

static D3D: Mutex<Option<Arc<D3d>>> = Mutex::new(None);

/// 共用的 D3D11 设备（失效时重建）
pub fn shared() -> Result<Arc<D3d>, String> {
    let mut g = D3D.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(d) = g.as_ref() {
        if d.alive() {
            return Ok(d.clone());
        }
        log::warn!("[viewer] D3D11 设备已失效，重建");
    }
    let d = Arc::new(D3d::create()?);
    *g = Some(d.clone());
    Ok(d)
}

/// 本机有没有 H.264 解码 MFT（Windows N / KN 没有；结果缓存）
pub fn h264_available() -> bool {
    static R: OnceLock<bool> = OnceLock::new();
    *R.get_or_init(|| {
        let n = decoder_activates().map(|v| v.len()).unwrap_or(0);
        if n == 0 {
            log::info!("[viewer] 没有 H.264 解码 MFT（Windows N 版？）：原生控制端只接受 VP8");
        }
        n > 0
    })
}

/// 系统里的同步 H.264 解码 MFT（按系统推荐顺序；硬件厂商的解码 MFT 是异步的，不在其中）
pub(crate) fn decoder_activates() -> Result<Vec<IMFActivate>, String> {
    ensure_mf()?;
    // SAFETY: 标准 MF 枚举；activate 数组用 CoTaskMemFree 释放，元素逐个 drop
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
        let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut acts,
            &mut n,
        )
        .map_err(|e| format!("MFTEnumEx：{e}"))?;
        let list: Vec<IMFActivate> =
            if acts.is_null() { vec![] } else { std::slice::from_raw_parts(acts, n as usize).iter().flatten().cloned().collect() };
        if !acts.is_null() {
            for i in 0..n as usize {
                std::ptr::drop_in_place(acts.add(i));
            }
            CoTaskMemFree(Some(acts as *const _));
        }
        Ok(list)
    }
}

/// 能力检测（SPEC-RS §18.13）：能建 D3D11 设备，且至少能解一种编码。
///
/// 在临时线程里做：启动时在主线程调用，而 Media Foundation 要先初始化 COM（MTA）；主线程之后要由 tao 以 STA
/// 调 OleInitialize（拖放），先被设成 MTA 会让它失败（RPC_E_CHANGED_MODE）。
pub fn capable() -> Result<(), String> {
    std::thread::Builder::new()
        .name("ppdesk-viewer-probe".into())
        .spawn(|| std::panic::catch_unwind(capable_inner).unwrap_or_else(|_| Err("能力检测异常".into())))
        .map_err(|e| format!("能力检测线程：{e}"))?
        .join()
        .unwrap_or_else(|_| Err("能力检测线程异常".into()))
}

fn capable_inner() -> Result<(), String> {
    let d = shared()?;
    if !h264_available() && !crate::vpx::available() {
        return Err("既没有 H.264 解码 MFT，也没有 libvpx".into());
    }
    log::info!(
        "[viewer] 原生控制端可用：{}，H.264 {}，VP8 {}",
        d.adapter,
        if h264_available() { "MF" } else { "无" },
        if crate::vpx::available() { "libvpx" } else { "无" }
    );
    Ok(())
}

/// 解码器自有的 NV12 纹理（DXVA 输出拷进来），附带两个平面的着色器视图
pub struct NvTex {
    pub tex: ID3D11Texture2D,
    pub srv_y: ID3D11ShaderResourceView,
    pub srv_uv: ID3D11ShaderResourceView,
    /// 纹理尺寸（偶数，可能比画面大 1 像素）
    pub tw: u32,
    pub th: u32,
}

// SAFETY: D3D11 资源对象可跨线程传递；读写都经立即上下文（多线程保护）
unsafe impl Send for NvTex {}
// SAFETY: 同上
unsafe impl Sync for NvTex {}

/// 一帧 GPU 画面
#[derive(Clone)]
pub struct TexFrame {
    pub tex: Arc<NvTex>,
    pub d3d: Arc<D3d>,
    /// 画面尺寸（纹理左上角的 w × h）
    pub w: u32,
    pub h: u32,
}

impl TexFrame {
    /// 回读 Y 平面上若干点（测量钩子，只在测量打开时、呈现线程把这一帧交出去之后调用）：
    /// 只拷包含这些点的最小矩形（NV12 要求偶数对齐）到暂存纹理再映射；暂存纹理按尺寸复用
    pub fn lumas(&self, pts: &[(usize, usize)]) -> Option<Vec<u8>> {
        if pts.is_empty() || pts.iter().any(|p| p.0 >= self.w as usize || p.1 >= self.h as usize) {
            return None;
        }
        let x0 = (pts.iter().map(|p| p.0).min()? as u32) & !1;
        let y0 = (pts.iter().map(|p| p.1).min()? as u32) & !1;
        let x1 = ((pts.iter().map(|p| p.0).max()? as u32 + 2) & !1).min(self.tex.tw);
        let y1 = ((pts.iter().map(|p| p.1).max()? as u32 + 2) & !1).min(self.tex.th);
        let (bw, bh) = (x1 - x0, y1 - y0);
        thread_local! {
            // 条码和探针各一块，最多留 4 个尺寸
            static STAGING: std::cell::RefCell<Vec<(usize, u32, u32, ID3D11Texture2D)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let dev_key = self.d3d.device.as_raw() as usize;
        let st = STAGING.with(|c| {
            let mut c = c.borrow_mut();
            if let Some((_, _, _, t)) = c.iter().find(|(k, w, h, _)| *k == dev_key && *w == bw && *h == bh) {
                return Some(t.clone());
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: bw,
                Height: bh,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut t: Option<ID3D11Texture2D> = None;
            // SAFETY: 描述合法（NV12 暂存纹理，宽高为偶数）
            unsafe { self.d3d.device.CreateTexture2D(&desc, None, Some(&mut t)).ok()? };
            let t = t?;
            if c.len() >= 4 {
                c.remove(0);
            }
            c.push((dev_key, bw, bh, t.clone()));
            Some(t)
        })?;
        // SAFETY: 暂存纹理与源纹理同格式，拷贝区域在两者范围内（偶数对齐）；Map / Unmap 配对，按 RowPitch 读
        unsafe {
            let _g = self.d3d.lock();
            let bx = D3D11_BOX { left: x0, top: y0, front: 0, right: x1, bottom: y1, back: 1 };
            self.d3d.context.CopySubresourceRegion(&st, 0, 0, 0, 0, &self.tex.tex, 0, Some(&bx));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d.context.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).ok()?;
            let base = m.pData as *const u8;
            let pitch = m.RowPitch as usize;
            let out = pts.iter().map(|&(x, y)| *base.add((y - y0 as usize) * pitch + (x - x0 as usize))).collect();
            self.d3d.context.Unmap(&st, 0);
            Some(out)
        }
    }
}
