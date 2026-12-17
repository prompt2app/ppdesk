//! 解码统一接口（SPEC-RS §18.7）：同步解一帧，输出可直接交给呈现线程的帧。
//! mac：H.264 走 VideoToolbox（硬件，失败退软件），输出 NV12 的 CVPixelBuffer（IOSurface，零拷贝映射成 Metal 纹理）；
//! VP8 走 libvpx（BSD-3，[`crate::vpx`]），输出 I420。
//! Windows：H.264 走 Media Foundation 的 H.264 解码 MFT（[`crate::win::mf`]）：有硬件时开 DXVA，输出 D3D11 纹理（显存内拷贝，不回读）；
//! 没有硬件（虚拟机、gwin、CI）时同一个 MFT 软件解码，输出系统内存 NV12。

use crate::depack::Codec;
use std::time::Instant;

/// 画面尺寸上限（SPEC-RS §18.14）：宽、高各不超过 8192，面积不超过 8192×4352（容得下 8K UHD 7680×4320）。
/// 对方恶意发 16383×16383 的 VP8 关键帧时，libvpx、拷贝、纹理会按这个尺寸分配好几 GB，所以解码前（VP8 帧头）和解码后都检查
pub const MAX_DIM: u32 = 8192;
pub const MAX_AREA: u64 = 8192 * 4352;

pub fn size_ok(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= MAX_DIM && h <= MAX_DIM && (w as u64) * (h as u64) <= MAX_AREA
}

/// YUV → RGB 的矩阵与范围（默认 BT.601 limited）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorInfo {
    /// true = BT.709，false = BT.601
    pub bt709: bool,
    /// true = full range（0–255），false = limited（16–235）
    pub full_range: bool,
}

impl ColorInfo {
    /// VP8 码流没有色彩信息：按 Chromium 的约定 BT.601 limited
    pub const VP8: ColorInfo = ColorInfo { bt709: false, full_range: false };
}

/// 解码后的画面数据
pub enum Planes {
    /// NV12（420v），IOSurface 支持的 CVPixelBuffer
    #[cfg(target_os = "macos")]
    PixelBuffer(crate::mac::CvBuf),
    /// I420，各平面紧凑存放（stride = 宽）
    I420 { y: Vec<u8>, u: Vec<u8>, v: Vec<u8> },
    /// NV12（系统内存），各平面紧凑存放：Y 行宽 = 宽，UV 交错、行宽 = 2 × ceil(宽 / 2)
    Nv12 { y: Vec<u8>, uv: Vec<u8> },
    /// NV12 的 D3D11 纹理（DXVA 解码输出拷进来的，与呈现共用同一个设备）
    #[cfg(windows)]
    Texture(crate::win::TexFrame),
}

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub planes: Planes,
    pub color: ColorInfo,
    pub key: bool,
}

impl DecodedFrame {
    /// 读 (x, y) 处的亮度（测量钩子：读测试画面的时间条码）
    pub fn luma(&self, x: usize, y: usize) -> Option<u8> {
        if x >= self.width as usize || y >= self.height as usize {
            return None;
        }
        match &self.planes {
            #[cfg(target_os = "macos")]
            Planes::PixelBuffer(b) => b.luma(x, y),
            Planes::I420 { y: yp, .. } | Planes::Nv12 { y: yp, .. } => yp.get(y * self.width as usize + x).copied(),
            #[cfg(windows)]
            Planes::Texture(t) => t.lumas(&[(x, y)]).and_then(|v| v.first().copied()),
        }
    }

    /// 一次读多个点的亮度（mac 只锁一次 CVPixelBuffer）
    pub fn lumas(&self, pts: &[(usize, usize)]) -> Option<Vec<u8>> {
        match &self.planes {
            #[cfg(target_os = "macos")]
            Planes::PixelBuffer(b) => b.lumas(pts, self.width as usize, self.height as usize),
            Planes::I420 { .. } | Planes::Nv12 { .. } => pts.iter().map(|&(x, y)| self.luma(x, y)).collect(),
            // 回读显存（只在测量钩子打开时调用）
            #[cfg(windows)]
            Planes::Texture(t) => t.lumas(pts),
        }
    }
}

pub trait Decoder: Send {
    /// 同步解一帧；Ok(None) 表示解码器没出帧（低延迟模式下不应发生，计为告警）
    fn decode(&mut self, data: &[u8], key: bool) -> Result<Option<DecodedFrame>, String>;
    /// 实现名（统计里的 decoderImplementation），如 `VideoToolbox(hw)`、`libvpx`
    fn name(&self) -> String;
}

/// 外部 H.264 解码器工厂（移动端用）：mac / Windows 之外的平台由宿主注册，如 iOS VideoToolbox、Android MediaCodec、openh264
pub type H264Factory = fn() -> Result<Box<dyn Decoder>, String>;

#[cfg(not(any(target_os = "macos", windows)))]
static H264_FACTORY: std::sync::OnceLock<H264Factory> = std::sync::OnceLock::new();

/// 注册外部 H.264 解码器（只能注册一次；mac / Windows 用内置解码器，调用无效、返回 false）
pub fn set_h264_decoder(f: H264Factory) -> bool {
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        H264_FACTORY.set(f).is_ok()
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        let _ = f;
        false
    }
}

/// 本构建能解的编码（按偏好顺序之外的能力判断；answer 按 offer 的顺序选第一个能解的）
pub fn supported(c: Codec) -> bool {
    // 测试开关：模拟 Windows N（没有 H.264 解码器）
    if c == Codec::H264 && crate::fake_fail() == Some("no-h264") {
        return false;
    }
    match c {
        #[cfg(target_os = "macos")]
        Codec::H264 => true,
        // Windows N / KN 没有 H.264 解码 MFT（§18.7）：只接受 VP8
        #[cfg(windows)]
        Codec::H264 => crate::win::h264_available(),
        #[cfg(not(any(target_os = "macos", windows)))]
        Codec::H264 => H264_FACTORY.get().is_some(),
        Codec::Vp8 => crate::vpx::available(),
    }
}

/// 建解码器
pub fn create(c: Codec) -> Result<Box<dyn Decoder>, String> {
    if crate::fake_fail() == Some("decoder") {
        return Err("测试开关 PPDESK_FAKE_NATIVE_FAIL=decoder".into());
    }
    match c {
        #[cfg(target_os = "macos")]
        Codec::H264 => Ok(Box::new(crate::mac::vt::VtDecoder::new())),
        #[cfg(windows)]
        Codec::H264 => crate::win::mf::MfDecoder::new().map(|d| Box::new(d) as Box<dyn Decoder>),
        #[cfg(not(any(target_os = "macos", windows)))]
        Codec::H264 => match H264_FACTORY.get() {
            Some(f) => f(),
            None => Err("本平台没有原生 H.264 解码".into()),
        },
        Codec::Vp8 => crate::vpx::VpxDecoder::new().map(|d| Box::new(d) as Box<dyn Decoder>),
    }
}

/// 解码耗时等统计用的时刻
#[derive(Clone, Copy, Debug)]
pub struct FrameTimes {
    /// 第一个包到达
    pub rt: Instant,
    /// 组帧完成
    pub ct: Instant,
    /// 解码完成
    pub dt: Instant,
}
