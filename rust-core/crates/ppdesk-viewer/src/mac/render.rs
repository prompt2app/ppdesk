//! Metal 呈现（SPEC-RS §18.8）：
//! - 画面视图：layer-hosting 的 NSView（CAMetalLayer）插在 WKWebView **下面**，WKWebView 设 `drawsBackground = NO`（透明），
//!   工具栏、菜单、toast 仍由页面画在画面上面，鼠标键盘事件都进页面；
//! - 呈现线程：CVPixelBuffer 的 Y / UV 平面经 CVMetalTextureCache 直接映射成 R8 / RG8 纹理（零拷贝）；VP8 的 I420 用 replaceRegion 上传；
//!   一个覆盖视口的三角形，片元着色器按帧的矩阵（BT.601 / 709）和范围做 YUV → RGB；
//! - 着色器源码运行时编译（启动约 1ms，不依赖构建机的 Metal 工具链）；
//! - `addPresentedHandler` 记真实上屏时刻（测量钩子）。

use crate::decode::{ColorInfo, DecodedFrame, Planes};
use crate::present::{Geometry, PresentDone, Presenter};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::Message;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSView, NSWindowOrderingMode};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_video::{CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture};
use objc2_foundation::{ns_string, NSNumber, NSObjectNSKeyValueCoding, NSString};
use objc2_metal::*;
use objc2_quartz_core::{CACurrentMediaTime, CAMetalDrawable, CAMetalLayer};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::time::Instant;

const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;
struct VOut { float4 pos [[position]]; float2 uv; };
// 覆盖整个视口的三角形；uvRect = (u0, v0, u1, v1) 是要显示的纹理子区域（裁掉视口外的部分）
vertex VOut vs(uint vid [[vertex_id]], constant float4 &uvRect [[buffer(0)]]) {
    float2 p = float2((vid << 1) & 2, vid & 2);
    VOut o;
    o.pos = float4(p * 2.0 - 1.0, 0.0, 1.0);
    float2 t = float2(p.x, 1.0 - p.y);
    o.uv = mix(uvRect.xy, uvRect.zw, t);
    return o;
}
fragment float4 fs_nv12(VOut in [[stage_in]], texture2d<float> ty [[texture(0)]], texture2d<float> tc [[texture(1)]],
                        sampler s [[sampler(0)]], constant float4x4 &m [[buffer(0)]]) {
    float y = ty.sample(s, in.uv).r;
    float2 c = tc.sample(s, in.uv).rg;
    return float4(saturate((m * float4(y, c.x, c.y, 1.0)).rgb), 1.0);
}
fragment float4 fs_i420(VOut in [[stage_in]], texture2d<float> ty [[texture(0)]], texture2d<float> tu [[texture(1)]],
                        texture2d<float> tv [[texture(2)]], sampler s [[sampler(0)]], constant float4x4 &m [[buffer(0)]]) {
    float y = ty.sample(s, in.uv).r;
    float u = tu.sample(s, in.uv).r;
    float v = tv.sample(s, in.uv).r;
    return float4(saturate((m * float4(y, u, v, 1.0)).rgb), 1.0);
}
"#;

/// YUV → RGB 矩阵（Metal float4x4 按列存放；rgb = M × (y, cb, cr, 1)）
pub fn color_matrix(c: ColorInfo) -> [[f32; 4]; 4] {
    let [r, g, b] = crate::present::color_rows(c);
    [[r[0], g[0], b[0], 0.0], [r[1], g[1], b[1], 0.0], [r[2], g[2], b[2], 0.0], [r[3], g[3], b[3], 1.0]]
}

/// 插在 WebView 下面的画面层（只在主线程创建，层本身可在呈现线程使用）
pub struct VideoSurface {
    layer: Retained<CAMetalLayer>,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    /// 画面视图和它要对齐的 WKWebView（只在主线程访问，见 [`VideoSurface::sync_frame`]）
    view: Retained<NSView>,
    web: Retained<NSView>,
}

// SAFETY: CAMetalLayer 的 nextDrawable / drawableSize 可在任意线程调用（Apple 文档允许在渲染线程使用）；MTLDevice 线程安全。
// 视图本身（NSView）只在主线程创建和修改，这里不持有。
unsafe impl Send for VideoSurface {}
// SAFETY: 同上
unsafe impl Sync for VideoSurface {}

/// 本机是否有 Metal 设备（能力检测，SPEC-RS §18.13）
pub fn metal_available() -> bool {
    MTLCreateSystemDefaultDevice().is_some()
}

impl VideoSurface {
    /// 在 WKWebView 下面插入画面视图，并把 WKWebView 设为透明。必须在主线程调用。
    ///
    /// # Safety
    /// `webview` 必须是当前窗口里有效的 WKWebView（NSView 子类）指针。
    pub unsafe fn attach_below(webview: *mut c_void) -> Result<VideoSurface, String> {
        let mtm = MainThreadMarker::new().ok_or("必须在主线程插入画面视图")?;
        let web: &NSView = unsafe { (webview as *const NSView).as_ref() }.ok_or("WebView 指针为空")?;
        let sup = web.superview().ok_or("WebView 没有父视图")?;
        let device = MTLCreateSystemDefaultDevice().ok_or("没有 Metal 设备")?;
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(true);
        layer.setMaximumDrawableCount(2);
        layer.setPresentsWithTransaction(false);
        layer.setOpaque(true);
        layer.setAllowsNextDrawableTimeout(true);
        if std::env::var("PPDESK_VSYNC").map(|v| v == "0").unwrap_or(false) {
            layer.setDisplaySyncEnabled(false);
        }
        // 画面视图必须与 WKWebView 的 frame 完全重合：可绘制区域按页面视口（innerWidth × innerHeight）定尺寸，
        // 视图比 WebView 大时 CAMetalLayer 会把画面拉伸铺满。普通标题栏的窗口里 WKWebView 就是 contentView，
        // 父视图是整个窗口框架（含标题栏），用父视图 bounds 会让画面竖向拉伸一个标题栏的高度、
        // 与页面换算鼠标坐标用的位置对不上（0.2.3 及以前：越靠上点得越偏，拖动按不中）。
        let view = NSView::initWithFrame(NSView::alloc(mtm), web.frame());
        // 先设 layer 再 wantsLayer：layer-hosting 视图，层由我们管理
        view.setLayer(Some(&layer));
        view.setWantsLayer(true);
        view.setAutoresizingMask(web.autoresizingMask());
        if let Some(w) = web.window() {
            layer.setContentsScale(w.backingScaleFactor());
        }
        sup.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Below, Some(web));
        // WKWebView 透明（与 wry 的 transparent 相同的 KVC）
        let no = NSNumber::new_bool(false);
        // SAFETY: drawsBackground 是 WKWebView 支持的 KVC 键
        unsafe { web.setValue_forKey(Some(&no), ns_string!("drawsBackground")) };
        Ok(VideoSurface { layer, device, view, web: web.retain() })
    }

    /// 让画面视图与页面视口重合。主线程调用；`vw` / `vh` 是页面报告的视口大小（CSS 像素 = 点）。
    ///
    /// 普通标题栏的窗口里 WKWebView 铺满整个窗口（含标题栏下面），页面视口只是它下面的一块：
    /// 顶部留出标题栏高度的内边距（实测 WebView 800pt、视口 768pt）。可绘制区域按视口定尺寸，
    /// 画面视图如果按 WebView 的 frame 摆，CAMetalLayer 会把画面竖向拉伸「WebView 高 / 视口高」倍、
    /// 与页面换算鼠标坐标用的位置对不上（0.2.3 及以前：越靠上点得越偏、拖动按不中）。
    pub fn sync_frame(&self, vw: f64, vh: f64) {
        let target = viewport_frame(self.web.frame(), vw, vh, self.superview_flipped());
        if self.view.frame() != target {
            log::info!("[viewer] 画面视图对齐页面视口：WebView {:?} → 视口 {:?}", self.web.frame().size, target);
            self.view.setFrame(target);
        }
    }

    fn superview_flipped(&self) -> bool {
        // SAFETY: 主线程读取父视图
        unsafe { self.web.superview() }.map(|s| s.isFlipped()).unwrap_or(false)
    }

    /// 窗口缩放比例变化（在多个显示器之间拖动）：主线程调用
    pub fn set_scale(&self, scale: f64) {
        self.layer.setContentsScale(scale);
    }
}

/// 页面视口在父视图坐标系里的位置：与 WebView 左边、底边对齐（视口贴着 WebView 底部，顶部是标题栏内边距），宽高为视口大小。
/// `flipped`：父视图坐标原点在左上（否则在左下）。视口比 WebView 大（不应出现）时按 WebView 的 frame。
pub fn viewport_frame(web: CGRect, vw: f64, vh: f64, flipped: bool) -> CGRect {
    if !(vw.is_finite() && vh.is_finite()) || vw < 1.0 || vh < 1.0 || vw > web.size.width + 0.5 || vh > web.size.height + 0.5 {
        return web;
    }
    let top_inset = web.size.height - vh;
    let y = if flipped { web.origin.y + top_inset } else { web.origin.y };
    CGRect { origin: CGPoint { x: web.origin.x, y }, size: CGSize { width: vw, height: vh } }
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    fn r(x: f64, y: f64, w: f64, h: f64) -> CGRect {
        CGRect { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
    }

    #[test]
    fn viewport_below_title_bar() {
        // 实测：WebView 1280×800，视口 1280×768（标题栏 32pt）
        assert_eq!(viewport_frame(r(0.0, 0.0, 1280.0, 800.0), 1280.0, 768.0, false), r(0.0, 0.0, 1280.0, 768.0));
        assert_eq!(viewport_frame(r(0.0, 0.0, 1280.0, 800.0), 1280.0, 768.0, true), r(0.0, 32.0, 1280.0, 768.0));
        // 视口与 WebView 一样大（全屏 / 无内边距）：不变
        assert_eq!(viewport_frame(r(0.0, 0.0, 1440.0, 900.0), 1440.0, 900.0, true), r(0.0, 0.0, 1440.0, 900.0));
        // 异常输入：按 WebView
        assert_eq!(viewport_frame(r(0.0, 0.0, 800.0, 600.0), 0.0, 600.0, true), r(0.0, 0.0, 800.0, 600.0));
        assert_eq!(viewport_frame(r(0.0, 0.0, 800.0, 600.0), 900.0, 600.0, true), r(0.0, 0.0, 800.0, 600.0));
    }
}

struct I420Set {
    w: usize,
    h: usize,
    tex: [Retained<ProtocolObject<dyn MTLTexture>>; 3],
}

pub struct MetalPresenter {
    surface: std::sync::Arc<VideoSurface>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    nv12: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    i420: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    linear: Retained<ProtocolObject<dyn MTLSamplerState>>,
    nearest: Retained<ProtocolObject<dyn MTLSamplerState>>,
    cache: CFRetained<CVMetalTextureCache>,
    /// 还在 GPU 上用的 CVMetalTexture（最近 3 帧），用完才能释放
    in_flight: VecDeque<Vec<CFRetained<CVMetalTexture>>>,
    /// I420 上传用的纹理轮转（3 组，避免改写 GPU 正在读的纹理）
    i420_sets: Vec<I420Set>,
    i420_next: usize,
    drawable_size: (u32, u32),
    /// prepare 拿到、还没画的可绘制对象
    drawable: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>>,
    diag: PresentDiag,
}

/// 呈现诊断：等 drawable 的耗时、超时次数、上屏回调里「没真正上屏」（presentedTime = 0）的次数
#[derive(Default)]
struct PresentDiag {
    waits: u64,
    wait_ms: f64,
    max_wait_ms: f64,
    timeouts: u64,
    not_shown: std::sync::Arc<std::sync::atomic::AtomicU64>,
    handlers: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// presentedTime > 0 的次数：为 0 说明这台机器不报告上屏时刻（CI 虚拟机、锁屏），这时以回调时刻代替
    shown: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

// SAFETY: 只在呈现线程里使用；Metal 对象线程安全
unsafe impl Send for MetalPresenter {}

impl MetalPresenter {
    pub fn new(surface: std::sync::Arc<VideoSurface>) -> Result<MetalPresenter, String> {
        let device = &surface.device;
        let queue = device.newCommandQueue().ok_or("newCommandQueue 失败")?;
        let lib = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADER), None)
            .map_err(|e| format!("编译着色器失败：{}", e.localizedDescription()))?;
        let f = |n: &str| lib.newFunctionWithName(&NSString::from_str(n)).ok_or(format!("找不到着色器函数 {n}"));
        let vs = f("vs")?;
        let pipeline = |frag: &str| -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, String> {
            let d = MTLRenderPipelineDescriptor::new();
            d.setVertexFunction(Some(&vs));
            let frag_fn = f(frag)?;
            d.setFragmentFunction(Some(&frag_fn));
            // SAFETY: 下标 0 的颜色附件总是存在
            unsafe { d.colorAttachments().objectAtIndexedSubscript(0) }.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            device.newRenderPipelineStateWithDescriptor_error(&d).map_err(|e| format!("建渲染管线失败：{}", e.localizedDescription()))
        };
        let nv12 = pipeline("fs_nv12")?;
        let i420 = pipeline("fs_i420")?;
        let sampler = |filter: MTLSamplerMinMagFilter| -> Result<_, String> {
            let d = MTLSamplerDescriptor::new();
            d.setMinFilter(filter);
            d.setMagFilter(filter);
            d.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
            d.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
            device.newSamplerStateWithDescriptor(&d).ok_or_else(|| "建采样器失败".to_string())
        };
        let linear = sampler(MTLSamplerMinMagFilter::Linear)?;
        let nearest = sampler(MTLSamplerMinMagFilter::Nearest)?;
        let mut cache: *mut CVMetalTextureCache = std::ptr::null_mut();
        // SAFETY: device 有效；成功时 cache 为 +1
        let st = unsafe { CVMetalTextureCache::create(None, None, device, None, NonNull::from(&mut cache)) };
        if st != 0 {
            return Err(format!("CVMetalTextureCacheCreate 失败 {st}"));
        }
        // SAFETY: 成功时非空且 +1
        let cache = unsafe { CFRetained::from_raw(NonNull::new(cache).ok_or("纹理缓存为空")?) };
        Ok(MetalPresenter {
            surface,
            queue,
            nv12,
            i420,
            linear,
            nearest,
            cache,
            in_flight: VecDeque::new(),
            i420_sets: vec![],
            i420_next: 0,
            drawable_size: (0, 0),
            drawable: None,
            diag: PresentDiag::default(),
        })
    }

    fn plane_texture(&self, f: &crate::mac::CvBuf, plane: usize, fmt: MTLPixelFormat) -> Option<CFRetained<CVMetalTexture>> {
        // SAFETY: CVPixelBuffer 有效；按平面实际宽高创建
        unsafe {
            let w = objc2_core_video::CVPixelBufferGetWidthOfPlane(f.buffer(), plane);
            let h = objc2_core_video::CVPixelBufferGetHeightOfPlane(f.buffer(), plane);
            let mut out: *mut CVMetalTexture = std::ptr::null_mut();
            let st = CVMetalTextureCache::create_texture_from_image(
                None,
                &self.cache,
                f.buffer(),
                None,
                fmt,
                w,
                h,
                plane,
                NonNull::from(&mut out),
            );
            if st != 0 {
                return None;
            }
            Some(CFRetained::from_raw(NonNull::new(out)?))
        }
    }

    fn upload_i420(&mut self, w: usize, h: usize, y: &[u8], u: &[u8], v: &[u8]) -> Option<[Retained<ProtocolObject<dyn MTLTexture>>; 3]> {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if self.i420_sets.first().is_some_and(|s| s.w != w || s.h != h) {
            self.i420_sets.clear();
        }
        if self.i420_sets.len() < 3 {
            let mk = |tw: usize, th: usize| -> Option<Retained<ProtocolObject<dyn MTLTexture>>> {
                // SAFETY: 参数合法的 2D 纹理描述
                let d = unsafe {
                    MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(MTLPixelFormat::R8Unorm, tw, th, false)
                };
                d.setUsage(MTLTextureUsage::ShaderRead);
                d.setStorageMode(MTLStorageMode::Shared);
                self.surface.device.newTextureWithDescriptor(&d)
            };
            self.i420_sets.push(I420Set { w, h, tex: [mk(w, h)?, mk(cw, ch)?, mk(cw, ch)?] });
            self.i420_next = self.i420_sets.len() - 1;
        } else {
            self.i420_next = (self.i420_next + 1) % self.i420_sets.len();
        }
        let set = &self.i420_sets[self.i420_next];
        for (t, data, pw, ph) in [(&set.tex[0], y, w, h), (&set.tex[1], u, cw, ch), (&set.tex[2], v, cw, ch)] {
            if data.len() < pw * ph {
                return None;
            }
            let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: pw, height: ph, depth: 1 } };
            // SAFETY: data 至少 pw*ph 字节，行宽 pw
            unsafe {
                t.replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, NonNull::new(data.as_ptr() as *mut c_void)?, pw);
            }
        }
        Some(set.tex.clone())
    }
}

impl Presenter for MetalPresenter {
    fn prepare(&mut self, geom: &Geometry) -> Result<bool, String> {
        let (dw, dh) = (geom.drawable_w.max(1), geom.drawable_h.max(1));
        if self.drawable_size != (dw, dh) {
            self.surface.layer.setDrawableSize(CGSize { width: dw as f64, height: dh as f64 });
            self.drawable_size = (dw, dh);
            self.drawable = None; // 旧尺寸的可绘制对象不能用了
        }
        if self.drawable.is_some() {
            return Ok(true);
        }
        let tw = Instant::now();
        let next = self.surface.layer.nextDrawable();
        let wait = tw.elapsed().as_secs_f64() * 1000.0;
        self.diag.waits += 1;
        self.diag.wait_ms += wait;
        self.diag.max_wait_ms = self.diag.max_wait_ms.max(wait);
        match next {
            Some(d) => {
                self.drawable = Some(d);
                Ok(true)
            }
            None => {
                self.diag.timeouts += 1;
                Ok(false) // 窗口不可见 / 超时
            }
        }
    }

    fn present(&mut self, frame: Option<&DecodedFrame>, geom: &Geometry, done: PresentDone) -> Result<bool, String> {
        if !self.prepare(geom)? {
            return Ok(false);
        }
        let Some(drawable) = self.drawable.take() else { return Ok(false) };
        let rp = MTLRenderPassDescriptor::new();
        // SAFETY: 下标 0 的颜色附件总是存在
        let ca = unsafe { rp.colorAttachments().objectAtIndexedSubscript(0) };
        ca.setTexture(Some(&drawable.texture()));
        ca.setLoadAction(MTLLoadAction::Clear);
        ca.setClearColor(MTLClearColor { red: 0.0, green: 0.0, blue: 0.0, alpha: 1.0 });
        ca.setStoreAction(MTLStoreAction::Store);
        let cb = self.queue.commandBuffer().ok_or("commandBuffer 失败")?;
        let enc = cb.renderCommandEncoderWithDescriptor(&rp).ok_or("renderCommandEncoder 失败")?;
        let mut keep = vec![];
        if let Some(f) = frame {
            if let Some(place) = geom.place(f.width, f.height) {
                let ok = match &f.planes {
                    Planes::PixelBuffer(b) => {
                        match (self.plane_texture(b, 0, MTLPixelFormat::R8Unorm), self.plane_texture(b, 1, MTLPixelFormat::RG8Unorm)) {
                            (Some(ty), Some(tc)) => {
                                let (Some(y), Some(c)) = (CVMetalTextureGetTexture(&ty), CVMetalTextureGetTexture(&tc)) else {
                                    return Err("CVMetalTextureGetTexture 失败".into());
                                };
                                enc.setRenderPipelineState(&self.nv12);
                                // SAFETY: 纹理在命令缓冲完成前由 in_flight 持有
                                unsafe {
                                    enc.setFragmentTexture_atIndex(Some(&y), 0);
                                    enc.setFragmentTexture_atIndex(Some(&c), 1);
                                }
                                keep.push(ty);
                                keep.push(tc);
                                true
                            }
                            _ => false,
                        }
                    }
                    Planes::I420 { y, u, v } => match self.upload_i420(f.width as usize, f.height as usize, y, u, v) {
                        Some(t) => {
                            enc.setRenderPipelineState(&self.i420);
                            // SAFETY: 纹理归 i420_sets 所有，3 组轮转
                            unsafe {
                                enc.setFragmentTexture_atIndex(Some(&t[0]), 0);
                                enc.setFragmentTexture_atIndex(Some(&t[1]), 1);
                                enc.setFragmentTexture_atIndex(Some(&t[2]), 2);
                            }
                            true
                        }
                        None => false,
                    },
                    // mac 的解码器不出系统内存 NV12
                    Planes::Nv12 { .. } => false,
                };
                if ok {
                    let m = color_matrix(f.color);
                    let uv = [place.uv.x, place.uv.y, place.uv.x + place.uv.w, place.uv.y + place.uv.h];
                    let vp = place.viewport;
                    enc.setViewport(MTLViewport {
                        originX: vp.x as f64,
                        originY: vp.y as f64,
                        width: vp.w as f64,
                        height: vp.h as f64,
                        znear: 0.0,
                        zfar: 1.0,
                    });
                    // SAFETY: 常量缓冲按值拷贝进命令流（< 4KB）
                    unsafe {
                        enc.setVertexBytes_length_atIndex(NonNull::from(&uv).cast(), std::mem::size_of_val(&uv), 0);
                        enc.setFragmentBytes_length_atIndex(NonNull::from(&m).cast(), std::mem::size_of_val(&m), 0);
                        enc.setFragmentSamplerState_atIndex(Some(if place.pixel_exact { &self.nearest } else { &self.linear }), 0);
                        enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
                    }
                }
            }
        }
        enc.endEncoding();
        // 上屏时刻：机器报告 presentedTime 时用它（真正上屏）；不报告时（CI 虚拟机、锁屏，presentedTime 恒为 0，
        // 而且回调可能晚很久或不再回调）用命令缓冲完成的时刻（画面已交给合成器，比真正上屏早不到一个刷新周期）。
        // 两个回调里只有一个调 done。
        let done: std::sync::Arc<dyn Fn(Instant, bool) + Send + Sync> = std::sync::Arc::from(done);
        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (not_shown, handlers, shown) = (self.diag.not_shown.clone(), self.diag.handlers.clone(), self.diag.shown.clone());
        let (done_p, fired_p, shown_c) = (done.clone(), fired.clone(), shown.clone());
        let handler = block2::RcBlock::new(move |d: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            use std::sync::atomic::Ordering::Relaxed;
            // SAFETY: 回调期间 drawable 有效；presentedTime 是 CACurrentMediaTime 时基
            let t = unsafe { d.as_ref() }.presentedTime();
            handlers.fetch_add(1, Relaxed);
            if t <= 0.0 {
                not_shown.fetch_add(1, Relaxed); // 被合成器丢掉，或这台机器不报告
                return;
            }
            shown.fetch_add(1, Relaxed);
            if !fired_p.swap(true, Relaxed) {
                let now = Instant::now();
                let ago = (CACurrentMediaTime() - t).clamp(0.0, 1.0);
                done_p(now.checked_sub(std::time::Duration::from_secs_f64(ago)).unwrap_or(now), false);
            }
        });
        let completed = block2::RcBlock::new(move |_cb: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            use std::sync::atomic::Ordering::Relaxed;
            if shown_c.load(Relaxed) == 0 && !fired.swap(true, Relaxed) {
                done(Instant::now(), true);
            }
        });
        // SAFETY: Metal 复制块，命令缓冲完成后调用一次
        unsafe { cb.addCompletedHandler(&*completed as *const _ as *mut _) };
        let md: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
        // SAFETY: 块在呈现后由 Metal 调用一次
        unsafe { md.addPresentedHandler(&*handler as *const _ as *mut _) };
        cb.presentDrawable(md);
        cb.commit();
        self.in_flight.push_back(keep);
        while self.in_flight.len() > 3 {
            self.in_flight.pop_front();
        }
        Ok(true)
    }

    fn diag(&self) -> serde_json::Value {
        let d = &self.diag;
        serde_json::json!({
            "waits": d.waits,
            "avgWaitMs": if d.waits > 0 { d.wait_ms / d.waits as f64 } else { 0.0 },
            "maxWaitMs": d.max_wait_ms,
            "timeouts": d.timeouts,
            "handlers": d.handlers.load(std::sync::atomic::Ordering::Relaxed),
            "notShown": d.not_shown.load(std::sync::atomic::Ordering::Relaxed),
            "shown": d.shown.load(std::sync::atomic::Ordering::Relaxed),
        })
    }
}
