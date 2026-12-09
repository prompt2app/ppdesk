//! PP远程被控端媒体（SPEC-RS §4）：显示器枚举、抓屏、H.264 编码。
//!
//! - 抓屏：mac ScreenCaptureKit（420v 直通 VideoToolbox）；Windows DXGI Desktop Duplication
//!   （拷回 CPU、按档位缩小、转 NV12；失败回退 GDI）；画面里都**不带光标**，光标位置和形状由 [`cursor`] 单独取、经 ctrl 同步；
//!   测试画面 [`fake`]（`PPDESK_FAKE_SCREEN`，与 Electron 版同一个假显示器 `fake-1` 1280×720）。
//! - 编码：mac VideoToolbox（硬件优先，失败退 VT 软件）；Windows Media Foundation（同步 MFT，NV12 输入）。
//!   输出统一为 Annex-B，IDR 前带 SPS/PPS，GOP 无限长，只在请求时出 IDR。
//! - 帧传递「最新帧优先」由调用方（ppdesk-host 的视频管线）负责：抓屏回调只把帧交给 [`FrameSink`]。
//! - 出错不让整个程序退出：抓屏线程、系统回调都用 [`catch_panic`] 包住，panic 时记日志并经 [`CaptureStream::failed`] 报告，
//!   由会话以 `capture-failed` 结束（release 配置是 `panic = "unwind"`）。

use std::sync::Arc;
use std::time::Instant;

pub mod annexb;
pub mod capture_policy;
pub mod cursor;
pub mod fake;
pub mod nv12;
pub mod resolution;

#[cfg(target_os = "macos")]
pub mod mac;
#[cfg(windows)]
pub mod win;

/// 显示器信息。`width/height` 为物理像素（发给控制端的 displays 列表用）；
/// `bounds` 为注入输入用的坐标矩形：mac 是全局逻辑点（CGDisplayBounds），Windows 是物理像素虚拟桌面坐标。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub bounds: Rect,
    pub scale: f64,
    pub fake: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 一帧画面
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 抓屏时刻（RTP 时间戳取这个，不取编码完成时间）
    pub ts: Instant,
    pub data: FrameData,
}

#[derive(Clone)]
pub enum FrameData {
    /// NV12，BT.709 limited：Y 平面 `width*height` 字节，紧跟交错 UV 平面 `width*height/2` 字节（宽高为偶数，无行填充）
    Nv12(Arc<Vec<u8>>),
    /// mac：SCK 给的 CVPixelBuffer（420v），直接交给 VideoToolbox
    #[cfg(target_os = "macos")]
    PixelBuffer(mac::PixelBuffer),
}

/// 抓屏回调：在抓屏线程里调用，必须很快返回
pub type FrameSink = Arc<dyn Fn(Frame) + Send + Sync>;

/// 抓屏参数：`max_width` 为 0 表示不限（按显示器原生像素）；GPU/SCK 负责缩放
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureParams {
    pub max_width: u32,
    pub fps: u32,
}

/// 正在进行的抓屏；drop 即停止
pub trait CaptureStream: Send + Sync {
    /// 实际输出的像素尺寸
    fn size(&self) -> (u32, u32);
    /// 抓屏被系统意外停止（显示器拔掉、用户在菜单栏停止共享、撤销屏幕录制权限等）时返回原因；
    /// 对应 Electron 版采集轨道的 onended。主动 drop 停止不算
    fn ended(&self) -> Option<String> {
        None
    }
    /// 抓屏线程 / 回调出错（panic）时返回原因，会话应以 `capture-failed` 结束
    fn failed(&self) -> Option<String> {
        None
    }
    /// 当前抓屏路径（日志 / 控制端统计用），如 "DXGI"、"GDI"、"SCK"
    fn path(&self) -> String {
        String::new()
    }
}

/// panic 负载 → 文字
pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知错误".into()
    }
}

/// 运行 `f`，panic 时记 ERROR 日志并返回 Err(说明)；线程入口和系统回调都用它包住，出错只影响对应会话
pub fn catch_panic<R>(what: &str, f: impl FnOnce() -> R) -> Result<R, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|p| {
        let m = format!("{what}异常：{}", panic_message(p.as_ref()));
        log::error!("[media] {m}");
        m
    })
}

/// 编码输出（Annex-B，IDR 前已带 SPS/PPS）
#[derive(Clone, Debug)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub key: bool,
    pub ts: Instant,
    pub width: u32,
    pub height: u32,
}

/// 编码回调：可能在编码器内部线程里调用
pub type EncodedSink = Arc<dyn Fn(EncodedFrame) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub bitrate: u32,
    pub fps: u32,
}

pub trait Encoder: Send {
    /// 编码一帧；输出经 [`EncodedSink`] 给出（VT 异步回调，其它同步）
    fn encode(&mut self, frame: &Frame, force_idr: bool) -> Result<(), String>;
    /// 动态改码率 / 帧率
    fn set_rate(&mut self, bitrate: u32, fps: u32);
    fn config(&self) -> EncoderConfig;
    /// 编码器名称（日志用），如 "VideoToolbox(hw)"
    fn name(&self) -> String;
}

/// 枚举可抓的显示器，主显示器排第一。`fake` 时返回与 Electron 版相同的假显示器。
pub fn list_displays(fake: bool) -> Vec<DisplayInfo> {
    if fake {
        return vec![fake::fake_display()];
    }
    #[cfg(target_os = "macos")]
    {
        mac::display::list()
    }
    #[cfg(windows)]
    {
        win::display::list()
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        vec![]
    }
}

/// 开始抓取指定显示器
pub fn start_capture(display: &DisplayInfo, params: CaptureParams, sink: FrameSink) -> Result<Box<dyn CaptureStream>, String> {
    if display.fake {
        return Ok(Box::new(fake::FakeScreen::start(display, params, sink)));
    }
    #[cfg(target_os = "macos")]
    {
        mac::sck::start(display, params, sink)
    }
    #[cfg(windows)]
    {
        win::dxgi::start(display, params, sink)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (params, sink);
        Err("本平台暂不支持抓屏".into())
    }
}

/// 创建 H.264 编码器（Constrained Baseline，packetization-mode=1 可直接打包）
pub fn create_encoder(cfg: EncoderConfig, sink: EncodedSink) -> Result<Box<dyn Encoder>, String> {
    #[cfg(target_os = "macos")]
    {
        mac::vt::VtEncoder::new(cfg, sink).map(|e| Box::new(e) as Box<dyn Encoder>)
    }
    #[cfg(windows)]
    {
        win::mf::MfEncoder::new(cfg, sink).map(|e| Box::new(e) as Box<dyn Encoder>)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (cfg, sink);
        Err("本平台暂无 H.264 编码器".into())
    }
}

/// 按长边/宽度上限等比缩放，结果取偶数（H.264 4:2:0 要求）。
/// 缩放时高度取 16 的倍数（宽度上限本来就是 16 的倍数）：编码按 16×16 宏块，不对齐的高度要靠 SPS 裁剪，
/// 部分安卓硬件解码器对裁剪支持不好；比例偏差 < 1%，坐标按 0..1 换算不受影响。
pub fn scaled_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    let (w, h) = if max_width > 0 && width > max_width {
        let s = max_width as f64 / width as f64;
        let h = ((height as f64 * s / 16.0).round() as u32 * 16).max(16);
        (max_width, h)
    } else {
        (width, height)
    };
    ((w & !1).max(2), (h & !1).max(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_size_rules() {
        assert_eq!(scaled_size(1280, 720, 1280), (1280, 720));
        assert_eq!(scaled_size(1280, 720, 0), (1280, 720));
        assert_eq!(scaled_size(2560, 1600, 1920), (1920, 1200));
        assert_eq!(scaled_size(3024, 1964, 1280), (1280, 832));
        assert_eq!(scaled_size(3456, 2234, 1920), (1920, 1248), "MacBook Pro 16 寸：1241 → 1248（16 的倍数）");
        assert_eq!(scaled_size(3456, 2234, 1600), (1600, 1040));
        assert_eq!(scaled_size(1281, 721, 0), (1280, 720));
        assert_eq!(scaled_size(5120, 2880, 1920), (1920, 1088));
    }

    #[test]
    fn fake_second_display_scales_with_quality() {
        let d = fake::fake_displays(2);
        assert_eq!(d.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["fake-1", "fake-2"]);
        assert!(d[0].primary && !d[1].primary);
        let sink: FrameSink = Arc::new(|_| {});
        let c = start_capture(&d[1], CaptureParams { max_width: 1280, fps: 5 }, sink.clone()).unwrap();
        assert_eq!(c.size(), (1280, 720));
        let c = start_capture(&d[1], CaptureParams { max_width: 0, fps: 5 }, sink).unwrap();
        assert_eq!(c.size(), (1920, 1080));
    }

    #[test]
    fn fake_display_matches_electron() {
        let d = list_displays(true);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].id, "fake-1");
        assert_eq!(d[0].name, "Fake Display");
        assert_eq!((d[0].width, d[0].height, d[0].primary), (1280, 720, true));
    }
}
