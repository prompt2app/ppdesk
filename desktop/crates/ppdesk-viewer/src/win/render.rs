//! D3D11 呈现与 WebView2 叠加（SPEC-RS §18.8）：
//! - 画面层：组合交换链（`CreateSwapChainForComposition`，FLIP_SEQUENTIAL、BGRA8、可等待、最大延迟 1）经 DirectComposition 挂在
//!   viewer 窗口上，画在 WebView2 **下面**；WebView2 背景设透明，工具栏、菜单、toast 仍由页面画在画面上面，键鼠事件都进页面。
//! - 叠加方式（`PPDESK_WIN_SURFACE`，默认 `dcomp`，C1 实验结论见 SPEC-RS §18.15）：
//!   - `dcomp`：顶层窗口 `CreateTargetForHwnd(topmost = FALSE)` + `DwmEnableBlurBehindWindow`（空区域）让窗口自身的 GDI 内容透明；
//!   - `dcomp-noblur`：同上但不改窗口透明（对照实验用）；
//!   - `child`：新建一个子窗口放在 WebView2 容器下面（不接收输入），DirectComposition 目标挂在这个子窗口上。
//! - 呈现线程：NV12（DXVA 纹理的两个平面视图，或系统内存 NV12 上传成 R8 + R8G8）/ I420（三个 R8）→ 一个覆盖视口的三角形，
//!   像素着色器按帧的矩阵和范围做 YUV → RGB；原始大小 1:1 时用最近邻采样。
//! - 上屏时刻：Present 之后等交换链的可等待对象（帧被 DWM 取走合成时置位），再按 DWM 的合成节拍
//!   （`DwmGetCompositionTimingInfo` 的上次垂直同步 + 刷新周期）推到**下一次垂直同步**作为显示时刻——与 WebView 播放的
//!   rVFC expectedDisplayTime 同义（取不到节拍时用置位时刻并标为估计值）；窗口最小化 / 被遮住时等不到就跳过（不计上屏）。
//!   着色器运行时用 d3dcompiler_47 编译（Windows 10 自带）。

use super::{shared, D3d};
use crate::decode::{DecodedFrame, Planes};
use crate::present::{color_rows, Geometry, PresentDone, Presenter};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::core::{s, w, Interface, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmGetCompositionTimingInfo, DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DWM_TIMING_INFO,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, IDXGISwapChain2, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, FindWindowExW, GetClientRect, RegisterClassExW, SetWindowPos, CS_HREDRAW, CS_VREDRAW, HTTRANSPARENT,
    HWND_BOTTOM, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, WM_NCHITTEST, WNDCLASSEXW,
    WS_CHILD, WS_CLIPSIBLINGS, WS_DISABLED, WS_EX_NOACTIVATE, WS_VISIBLE,
};

const SHADER: &str = r#"
cbuffer C : register(b0) { float4 uvRect; float4 mr; float4 mg; float4 mb; };
Texture2D t0 : register(t0);
Texture2D t1 : register(t1);
Texture2D t2 : register(t2);
SamplerState s0 : register(s0);
struct VOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
// 覆盖整个视口的三角形；uvRect = (u0, v0, u1, v1) 是要显示的纹理子区域（裁掉视口外的部分）
VOut vs(uint vid : SV_VertexID) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    VOut o;
    o.pos = float4(p * 2.0 - 1.0, 0.0, 1.0);
    float2 t = float2(p.x, 1.0 - p.y);
    o.uv = lerp(uvRect.xy, uvRect.zw, t);
    return o;
}
float4 yuv(float y, float u, float v) {
    float4 c = float4(y, u, v, 1.0);
    return float4(saturate(float3(dot(mr, c), dot(mg, c), dot(mb, c))), 1.0);
}
float4 ps_nv12(VOut i) : SV_Target {
    float2 c = t1.Sample(s0, i.uv).rg;
    return yuv(t0.Sample(s0, i.uv).r, c.x, c.y);
}
float4 ps_i420(VOut i) : SV_Target {
    return yuv(t0.Sample(s0, i.uv).r, t1.Sample(s0, i.uv).r, t2.Sample(s0, i.uv).r);
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceMode {
    /// 顶层窗口的 DComp 目标（topmost = FALSE）+ 窗口 GDI 内容透明
    Dcomp,
    /// 同上，不改窗口透明（对照）
    DcompNoBlur,
    /// WebView2 容器下面的子窗口
    Child,
}

impl SurfaceMode {
    pub fn from_env() -> SurfaceMode {
        match std::env::var("PPDESK_WIN_SURFACE").unwrap_or_default().to_ascii_lowercase().as_str() {
            "child" => SurfaceMode::Child,
            "dcomp-noblur" => SurfaceMode::DcompNoBlur,
            _ => SurfaceMode::Dcomp,
        }
    }
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("{what}：{e}")
}

struct Swap {
    sc: IDXGISwapChain1,
    waitable: HANDLE,
    size: (u32, u32),
    /// 上一帧 Present 之后还没等到可等待对象
    need_wait: bool,
}

/// 挂在 viewer 窗口上的画面层（在主线程创建；交换链之后只由呈现线程使用，经互斥量串行）
pub struct VideoSurface {
    d3d: Arc<D3d>,
    swap: Mutex<Swap>,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    /// child 模式下画面子窗口（呈现线程按可绘制尺寸异步调整大小）
    child: Option<isize>,
    pub mode: SurfaceMode,
}

// SAFETY: DComp 对象只在主线程创建与提交（之后不再调用，只持有引用）；交换链与 D3D 设备可跨线程使用，交换链经 Mutex 串行
unsafe impl Send for VideoSurface {}
// SAFETY: 同上
unsafe impl Sync for VideoSurface {}

impl Drop for VideoSurface {
    fn drop(&mut self) {
        let s = self.swap.get_mut().unwrap_or_else(|p| p.into_inner());
        if !s.waitable.is_invalid() {
            // SAFETY: 可等待对象由 GetFrameLatencyWaitableObject 返回，归我们关闭
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(s.waitable);
            }
        }
    }
}

unsafe extern "system" fn video_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        // 画面子窗口不接收鼠标：事件落到上面的 WebView2
        return LRESULT(HTTRANSPARENT as isize);
    }
    // SAFETY: 默认窗口过程
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    // SAFETY: hwnd 是本进程的有效窗口
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    (((r.right - r.left).max(1)) as u32, ((r.bottom - r.top).max(1)) as u32)
}

/// 新建画面子窗口，放在 WebView2 容器（WRY_WEBVIEW）下面
unsafe fn create_child(parent: HWND, w: u32, h: u32) -> Result<HWND, String> {
    // SAFETY: 标准 Win32 调用；类名注册失败（已注册）忽略
    unsafe {
        let hinst = GetModuleHandleW(None).map_err(err("GetModuleHandleW"))?;
        let class = w!("PPDESK_VIDEO");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(video_wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let child = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class,
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_DISABLED | WS_CLIPSIBLINGS,
            0,
            0,
            w as i32,
            h as i32,
            Some(parent),
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(err("CreateWindowExW"))?;
        SetWindowPos(child, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).map_err(err("SetWindowPos"))?;
        if FindWindowExW(Some(parent), None, w!("WRY_WEBVIEW"), PCWSTR::null()).is_err() {
            log::warn!("[viewer] 没找到 WebView2 容器窗口（WRY_WEBVIEW），画面子窗口放在最底层");
        }
        Ok(child)
    }
}

/// 让窗口自身的 GDI 内容按 alpha 透明（与 tao 的透明窗口相同的做法：空区域的 blur-behind）
unsafe fn make_transparent(hwnd: HWND) -> Result<(), String> {
    // SAFETY: 标准 DWM 调用；区域用完释放
    unsafe {
        let rgn = CreateRectRgn(0, 0, -1, -1);
        let bb = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            fEnable: true.into(),
            hRgnBlur: rgn,
            fTransitionOnMaximized: false.into(),
        };
        let r = DwmEnableBlurBehindWindow(hwnd, &bb).map_err(err("DwmEnableBlurBehindWindow"));
        let _ = DeleteObject(rgn.into());
        r
    }
}

impl VideoSurface {
    /// 在 viewer 窗口上挂画面层（必须在主线程调用；WebView2 背景透明由调用方设置）
    ///
    /// # Safety
    /// `hwnd` 必须是本进程里有效的顶层窗口句柄
    pub unsafe fn attach(hwnd: isize) -> Result<VideoSurface, String> {
        let mode = SurfaceMode::from_env();
        let d3d = shared()?;
        let top = HWND(hwnd as *mut c_void);
        let (w, h) = client_size(top);
        // SAFETY: 标准 D3D / DXGI / DComp 调用，返回值都经过检查
        unsafe {
            let dxgi: IDXGIDevice = d3d.device.cast().map_err(err("IDXGIDevice"))?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi).map_err(err("DCompositionCreateDevice"))?;
            let (target_hwnd, topmost, child) = match mode {
                SurfaceMode::Child => {
                    let c = create_child(top, w, h)?;
                    (c, true, Some(c.0 as isize))
                }
                SurfaceMode::Dcomp => {
                    make_transparent(top)?;
                    (top, false, None)
                }
                SurfaceMode::DcompNoBlur => (top, false, None),
            };
            let target = dcomp.CreateTargetForHwnd(target_hwnd, topmost).map_err(err("CreateTargetForHwnd"))?;
            let visual = dcomp.CreateVisual().map_err(err("CreateVisual"))?;
            let adapter: IDXGIAdapter = dxgi.GetAdapter().map_err(err("GetAdapter"))?;
            let factory: IDXGIFactory2 = adapter.GetParent().map_err(err("IDXGIFactory2"))?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
            };
            let sc = factory.CreateSwapChainForComposition(&d3d.device, &desc, None).map_err(err("CreateSwapChainForComposition"))?;
            let sc2: IDXGISwapChain2 = sc.cast().map_err(err("IDXGISwapChain2"))?;
            sc2.SetMaximumFrameLatency(1).map_err(err("SetMaximumFrameLatency"))?;
            let waitable = sc2.GetFrameLatencyWaitableObject();
            visual.SetContent(&sc).map_err(err("SetContent"))?;
            target.SetRoot(&visual).map_err(err("SetRoot"))?;
            dcomp.Commit().map_err(err("Commit"))?;
            let s = VideoSurface {
                d3d,
                swap: Mutex::new(Swap { sc, waitable, size: (w, h), need_wait: true }),
                _dcomp: dcomp,
                _target: target,
                _visual: visual,
                child,
                mode,
            };
            // 先画一帧黑色：交换链初始内容未定义
            s.clear_black()?;
            log::info!("[viewer] 画面层已挂到窗口（{mode:?}，{w}x{h}，{}）", s.d3d.adapter);
            Ok(s)
        }
    }

    fn clear_black(&self) -> Result<(), String> {
        let mut s = self.swap.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: 后缓冲区与设备同源；RTV 用完即释放
        unsafe {
            let back: ID3D11Texture2D = s.sc.GetBuffer(0).map_err(err("GetBuffer"))?;
            let mut rtv = None;
            self.d3d.device.CreateRenderTargetView(&back, None, Some(&mut rtv)).map_err(err("CreateRenderTargetView"))?;
            let rtv = rtv.ok_or("CreateRenderTargetView 返回空")?;
            {
                let _g = self.d3d.lock();
                self.d3d.context.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
            drop(rtv);
            drop(back);
            // 可等待对象是信号量：每次 Present 前后各等一次要配平（初始计数 1，每取走一帧加 1）
            if s.need_wait {
                wait(s.waitable, 100);
            }
            s.sc.Present(0, DXGI_PRESENT(0)).ok().map_err(err("Present"))?;
            s.need_wait = true;
        }
        Ok(())
    }

    /// 画面层所在的设备还能用（显卡重置后要重建画面层）
    pub fn alive(&self) -> bool {
        self.d3d.alive()
    }
}

struct Tex {
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    w: u32,
    h: u32,
}

/// 呈现诊断（进统计的 ppdeskNative.presentDiag）
#[derive(Default)]
struct Diag {
    waits: u64,
    wait_ms: f64,
    max_wait_ms: f64,
    /// 等可等待对象超时（窗口最小化 / 被遮住）：这一帧没画
    timeouts: u64,
    /// Present 之后没等到 DWM 取走（不计上屏）
    not_shown: u64,
    shown: u64,
    /// 取不到 DWM 合成节拍、上屏时刻用置位时刻（估计值）的次数
    no_timing: u64,
    uploads: u64,
    upload_ms: f64,
}

/// 着色器输入：（像素着色器是否 NV12、各平面视图、纹理坐标缩放）
type Bound = (bool, Vec<ID3D11ShaderResourceView>, (f32, f32));

pub struct D3dPresenter {
    surface: Arc<VideoSurface>,
    d3d: Arc<D3d>,
    vs: ID3D11VertexShader,
    ps_nv12: ID3D11PixelShader,
    ps_i420: ID3D11PixelShader,
    linear: ID3D11SamplerState,
    point: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    cb: ID3D11Buffer,
    /// 系统内存画面上传用的纹理（NV12：Y + UV；I420：Y + U + V）
    planes: Vec<Tex>,
    sync: u32,
    diag: Diag,
}

// SAFETY: 只在呈现线程里使用；D3D11 对象可跨线程传递，立即上下文有多线程保护
unsafe impl Send for D3dPresenter {}

fn compile(entry: &str, target: &str) -> Result<ID3DBlob, String> {
    let e = std::ffi::CString::new(entry).map_err(|_| "入口名")?;
    let t = std::ffi::CString::new(target).map_err(|_| "目标名")?;
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    // SAFETY: 源码与名字在调用期间有效；输出 blob 由我们持有
    let r = unsafe {
        D3DCompile(
            SHADER.as_ptr() as *const c_void,
            SHADER.len(),
            s!("ppdesk-video.hlsl"),
            None,
            None,
            windows::core::PCSTR(e.as_ptr() as *const u8),
            windows::core::PCSTR(t.as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errs),
        )
    };
    if let Err(x) = r {
        let msg = errs
            .map(|b| unsafe {
                // SAFETY: 错误信息 blob 是以 0 结尾的 ASCII
                String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).into_owned()
            })
            .unwrap_or_default();
        return Err(format!("编译着色器 {entry} 失败：{x} {msg}"));
    }
    code.ok_or_else(|| format!("编译着色器 {entry} 没有输出"))
}

fn blob(b: &ID3DBlob) -> &[u8] {
    // SAFETY: blob 存活期间缓冲区有效
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

impl D3dPresenter {
    pub fn new(surface: Arc<VideoSurface>) -> Result<D3dPresenter, String> {
        let d3d = surface.d3d.clone();
        let dev = &d3d.device;
        // 着色器模型 4.0：WARP 与 10_0 以上的显卡都能用
        let vsb = compile("vs", "vs_4_0")?;
        let nv = compile("ps_nv12", "ps_4_0")?;
        let i4 = compile("ps_i420", "ps_4_0")?;
        // SAFETY: 标准 D3D11 资源创建，返回值都经过检查
        unsafe {
            let mut vs = None;
            dev.CreateVertexShader(blob(&vsb), None, Some(&mut vs)).map_err(err("CreateVertexShader"))?;
            let mut p1 = None;
            dev.CreatePixelShader(blob(&nv), None, Some(&mut p1)).map_err(err("CreatePixelShader"))?;
            let mut p2 = None;
            dev.CreatePixelShader(blob(&i4), None, Some(&mut p2)).map_err(err("CreatePixelShader"))?;
            let sampler = |f: D3D11_FILTER| -> Result<ID3D11SamplerState, String> {
                let d = D3D11_SAMPLER_DESC {
                    Filter: f,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                let mut s = None;
                dev.CreateSamplerState(&d, Some(&mut s)).map_err(err("CreateSamplerState"))?;
                s.ok_or_else(|| "CreateSamplerState 返回空".to_string())
            };
            let rd = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut raster = None;
            dev.CreateRasterizerState(&rd, Some(&mut raster)).map_err(err("CreateRasterizerState"))?;
            let bd = D3D11_BUFFER_DESC {
                ByteWidth: 64,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut cb = None;
            dev.CreateBuffer(&bd, None, Some(&mut cb)).map_err(err("CreateBuffer"))?;
            let sync = if std::env::var("PPDESK_VSYNC").map(|v| v == "0").unwrap_or(false) { 0 } else { 1 };
            Ok(D3dPresenter {
                vs: vs.ok_or("顶点着色器为空")?,
                ps_nv12: p1.ok_or("像素着色器为空")?,
                ps_i420: p2.ok_or("像素着色器为空")?,
                linear: sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?,
                point: sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?,
                raster: raster.ok_or("光栅化状态为空")?,
                cb: cb.ok_or("常量缓冲为空")?,
                planes: vec![],
                sync,
                diag: Diag::default(),
                surface,
                d3d,
            })
        }
    }

    /// 确保第 i 个上传纹理是 w × h 的 fmt
    fn plane(&mut self, i: usize, w: u32, h: u32, fmt: DXGI_FORMAT) -> Result<(), String> {
        if self.planes.get(i).is_some_and(|t| t.w == w && t.h == h) {
            return Ok(());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        // SAFETY: 描述合法
        let t = unsafe {
            let mut tex = None;
            self.d3d.device.CreateTexture2D(&desc, None, Some(&mut tex)).map_err(err("CreateTexture2D"))?;
            let tex: ID3D11Texture2D = tex.ok_or("CreateTexture2D 返回空")?;
            let mut srv = None;
            self.d3d.device.CreateShaderResourceView(&tex, None, Some(&mut srv)).map_err(err("CreateShaderResourceView"))?;
            Tex { tex, srv: srv.ok_or("CreateShaderResourceView 返回空")?, w, h }
        };
        if i < self.planes.len() {
            self.planes[i] = t;
        } else {
            self.planes.push(t);
        }
        Ok(())
    }

    fn upload(&mut self, i: usize, data: &[u8], row: u32) {
        let t = &self.planes[i];
        if data.len() < (row * t.h) as usize {
            return;
        }
        // SAFETY: data 覆盖 row × h 字节
        unsafe { self.d3d.context.UpdateSubresource(&t.tex, 0, None, data.as_ptr() as *const c_void, row, 0) };
    }

    /// 准备着色器输入
    fn bind_frame(&mut self, f: &DecodedFrame) -> Result<Bound, String> {
        let (w, h) = (f.width, f.height);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let t0 = Instant::now();
        let r = match &f.planes {
            Planes::Nv12 { y, uv } => {
                self.plane(0, w, h, DXGI_FORMAT_R8_UNORM)?;
                self.plane(1, cw, ch, DXGI_FORMAT_R8G8_UNORM)?;
                self.upload(0, y, w);
                self.upload(1, uv, cw * 2);
                (true, vec![self.planes[0].srv.clone(), self.planes[1].srv.clone()], (1.0, 1.0))
            }
            Planes::I420 { y, u, v } => {
                self.plane(0, w, h, DXGI_FORMAT_R8_UNORM)?;
                self.plane(1, cw, ch, DXGI_FORMAT_R8_UNORM)?;
                self.plane(2, cw, ch, DXGI_FORMAT_R8_UNORM)?;
                self.upload(0, y, w);
                self.upload(1, u, cw);
                self.upload(2, v, cw);
                (false, vec![self.planes[0].srv.clone(), self.planes[1].srv.clone(), self.planes[2].srv.clone()], (1.0, 1.0))
            }
            Planes::Texture(t) => {
                if !Arc::ptr_eq(&t.d3d, &self.d3d) {
                    return Err("解码纹理与画面层不在同一个 D3D11 设备上".into());
                }
                let s = (t.w as f32 / t.tex.tw as f32, t.h as f32 / t.tex.th as f32);
                return Ok((true, vec![t.tex.srv_y.clone(), t.tex.srv_uv.clone()], s));
            }
        };
        self.diag.uploads += 1;
        self.diag.upload_ms += t0.elapsed().as_secs_f64() * 1000.0;
        Ok(r)
    }
}

fn wait(h: HANDLE, ms: u32) -> bool {
    // SAFETY: 可等待对象由交换链持有，画面层存活期间有效
    unsafe { WaitForSingleObject(h, ms) == WAIT_OBJECT_0 }
}

/// DWM 取走这一帧之后它真正显示的时刻：DWM 合成节拍的下一次垂直同步（取不到节拍返回 None）
fn next_vblank(now: Instant) -> Option<Instant> {
    // SAFETY: 结构体按文档先填 cbSize；hwnd 传空取全局合成节拍（Windows 8.1 起）；QPC 函数只写出参
    unsafe {
        let mut ti = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
        DwmGetCompositionTimingInfo(HWND::default(), &mut ti).ok()?;
        let (mut qpc, mut freq) = (0i64, 0i64);
        QueryPerformanceCounter(&mut qpc).ok()?;
        QueryPerformanceFrequency(&mut freq).ok()?;
        let (period, vblank) = (ti.qpcRefreshPeriod, ti.qpcVBlank);
        if period == 0 || freq <= 0 || vblank == 0 {
            return None;
        }
        let qpc = qpc as u64;
        // 上次垂直同步之后的第一个刷新边界（严格晚于现在）
        let k = if qpc >= vblank { (qpc - vblank) / period + 1 } else { 0 };
        let next = vblank + k * period;
        let ahead = next.checked_sub(qpc)?;
        // 合成节拍异常（比 3 个刷新周期还远）就不信
        if ahead > period * 3 {
            return None;
        }
        Some(now + std::time::Duration::from_secs_f64(ahead as f64 / freq as f64))
    }
}

impl Presenter for D3dPresenter {
    fn prepare(&mut self, geom: &Geometry) -> Result<bool, String> {
        let surface = self.surface.clone();
        let mut sw = surface.swap.lock().unwrap_or_else(|p| p.into_inner());
        let (dw, dh) = (geom.drawable_w.max(1), geom.drawable_h.max(1));
        if sw.size != (dw, dh) {
            // SAFETY: 调整前没有持有后缓冲区的引用（RTV 每帧现建现放）
            unsafe {
                sw.sc
                    .ResizeBuffers(
                        2,
                        dw,
                        dh,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0),
                    )
                    .map_err(err("ResizeBuffers"))?;
                if let Some(c) = surface.child {
                    // 异步：不等主线程处理（主线程卡住时不拖住呈现）
                    let _ = SetWindowPos(
                        HWND(c as *mut c_void),
                        None,
                        0,
                        0,
                        dw as i32,
                        dh as i32,
                        SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                    );
                }
            }
            sw.size = (dw, dh);
        }
        if sw.need_wait {
            let tw = Instant::now();
            let ok = wait(sw.waitable, 100);
            let ms = tw.elapsed().as_secs_f64() * 1000.0;
            self.diag.waits += 1;
            self.diag.wait_ms += ms;
            self.diag.max_wait_ms = self.diag.max_wait_ms.max(ms);
            if !ok {
                self.diag.timeouts += 1;
                return Ok(false); // 窗口最小化 / 被遮住
            }
            sw.need_wait = false;
        }
        Ok(true)
    }

    fn present(&mut self, frame: Option<&DecodedFrame>, geom: &Geometry, done: PresentDone) -> Result<bool, String> {
        if !self.prepare(geom)? {
            return Ok(false);
        }
        let surface = self.surface.clone();
        let mut sw = surface.swap.lock().unwrap_or_else(|p| p.into_inner());
        let bound = match frame {
            Some(f) => match geom.place(f.width, f.height) {
                Some(p) => Some((self.bind_frame(f)?, p, f.color)),
                None => None,
            },
            None => None,
        };
        // SAFETY: 后缓冲区与设备同源；所有绑定的资源在 Draw 返回前都由本函数持有；立即上下文在独占区间内
        unsafe {
            let back: ID3D11Texture2D = sw.sc.GetBuffer(0).map_err(err("GetBuffer"))?;
            let mut rtv = None;
            self.d3d.device.CreateRenderTargetView(&back, None, Some(&mut rtv)).map_err(err("CreateRenderTargetView"))?;
            let rtv = rtv.ok_or("CreateRenderTargetView 返回空")?;
            {
                let _g = self.d3d.lock();
                let ctx = &self.d3d.context;
                ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
                if let Some(((nv12, srvs, (su, sv)), place, color)) = &bound {
                    let rows = color_rows(*color);
                    let uv = [place.uv.x * su, place.uv.y * sv, (place.uv.x + place.uv.w) * su, (place.uv.y + place.uv.h) * sv];
                    let mut cbd = [0f32; 16];
                    cbd[..4].copy_from_slice(&uv);
                    cbd[4..8].copy_from_slice(&rows[0]);
                    cbd[8..12].copy_from_slice(&rows[1]);
                    cbd[12..16].copy_from_slice(&rows[2]);
                    ctx.UpdateSubresource(&self.cb, 0, None, cbd.as_ptr() as *const c_void, 0, 0);
                    let vp = place.viewport;
                    ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                        TopLeftX: vp.x,
                        TopLeftY: vp.y,
                        Width: vp.w,
                        Height: vp.h,
                        MinDepth: 0.0,
                        MaxDepth: 1.0,
                    }]));
                    ctx.RSSetState(&self.raster);
                    ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                    ctx.OMSetBlendState(None, None, 0xffff_ffff);
                    ctx.IASetInputLayout(None);
                    ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    ctx.VSSetShader(&self.vs, None);
                    ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
                    ctx.PSSetShader(if *nv12 { &self.ps_nv12 } else { &self.ps_i420 }, None);
                    ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
                    let views: Vec<Option<ID3D11ShaderResourceView>> = srvs.iter().cloned().map(Some).collect();
                    ctx.PSSetShaderResources(0, Some(&views));
                    ctx.PSSetSamplers(0, Some(&[Some(if place.pixel_exact { self.point.clone() } else { self.linear.clone() })]));
                    ctx.Draw(3, 0);
                    // 解绑：不让上下文持有解码纹理和后缓冲区（ResizeBuffers 要求没有引用）
                    ctx.PSSetShaderResources(0, Some(&[None, None, None]));
                    ctx.OMSetRenderTargets(None, None);
                }
            }
            drop(rtv);
            drop(back);
            let hr = sw.sc.Present(self.sync, DXGI_PRESENT(0));
            if hr.is_err() {
                let reason = self.d3d.device.GetDeviceRemovedReason();
                return Err(format!("Present 失败 {hr:?}（设备状态 {reason:?}）"));
            }
        }
        sw.need_wait = true;
        // 等 DWM 取走这一帧（最大延迟 1：可等待对象置位 = 这一帧已进合成），以此为上屏时刻
        if wait(sw.waitable, 50) {
            sw.need_wait = false;
            self.diag.shown += 1;
            let now = Instant::now();
            match next_vblank(now) {
                Some(t) => done(t, false),
                None => {
                    self.diag.no_timing += 1;
                    done(now, true);
                }
            }
        } else {
            self.diag.not_shown += 1;
        }
        Ok(true)
    }

    fn diag(&self) -> serde_json::Value {
        let d = &self.diag;
        serde_json::json!({
            "mode": format!("{:?}", self.surface.mode),
            "adapter": self.d3d.adapter,
            "hardware": self.d3d.hardware,
            "waits": d.waits,
            "avgWaitMs": if d.waits > 0 { d.wait_ms / d.waits as f64 } else { 0.0 },
            "maxWaitMs": d.max_wait_ms,
            "timeouts": d.timeouts,
            "notShown": d.not_shown,
            "shown": d.shown,
            "noTiming": d.no_timing,
            "avgUploadMs": if d.uploads > 0 { d.upload_ms / d.uploads as f64 } else { 0.0 },
        })
    }
}
