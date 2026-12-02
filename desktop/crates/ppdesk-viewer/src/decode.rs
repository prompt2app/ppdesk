//! 解码统一接口（SPEC-RS §18.7）：同步解一帧，输出可直接交给呈现线程的帧。
//! mac：H.264 走 VideoToolbox（硬件，失败退软件），输出 NV12 的 CVPixelBuffer（IOSurface，零拷贝映射成 Metal 纹理）；
//! VP8 走 libvpx（BSD-3，[`crate::vpx`]），输出 I420。

use crate::depack::Codec;
use std::time::Instant;

/// YUV → RGB 的矩阵与范围
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
            Planes::I420 { y: yp, .. } => yp.get(y * self.width as usize + x).copied(),
        }
    }

    /// 一次读多个点的亮度（mac 只锁一次 CVPixelBuffer）
    pub fn lumas(&self, pts: &[(usize, usize)]) -> Option<Vec<u8>> {
        match &self.planes {
            #[cfg(target_os = "macos")]
            Planes::PixelBuffer(b) => b.lumas(pts, self.width as usize, self.height as usize),
            Planes::I420 { .. } => pts.iter().map(|&(x, y)| self.luma(x, y)).collect(),
        }
    }
}

pub trait Decoder: Send {
    /// 同步解一帧；Ok(None) 表示解码器没出帧（低延迟模式下不应发生，计为告警）
    fn decode(&mut self, data: &[u8], key: bool) -> Result<Option<DecodedFrame>, String>;
    /// 实现名（统计里的 decoderImplementation），如 `VideoToolbox(hw)`、`libvpx`
    fn name(&self) -> String;
}

/// 本构建能解的编码（按偏好顺序之外的能力判断；answer 按 offer 的顺序选第一个能解的）
pub fn supported(c: Codec) -> bool {
    match c {
        Codec::H264 => cfg!(target_os = "macos"),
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
        #[cfg(not(target_os = "macos"))]
        Codec::H264 => Err("本平台的原生 H.264 解码尚未实现（SPEC-RS §18.15 C 段）".into()),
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
