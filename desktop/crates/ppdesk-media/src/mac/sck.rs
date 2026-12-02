//! ScreenCaptureKit 抓屏（SPEC-RS §4.1）：420v（NV12 video range）直通 VideoToolbox，全程不做颜色转换；
//! 输出尺寸按画质档位缩放（SCK 用 GPU 缩放）；`showsCursor = true` 把光标画进画面，光标移动 SCK 也会出新帧；
//! 画面静止时 SCK 只回调 Idle（不带图像），由视频管线按最低帧率重复上一帧，保证「只动鼠标」或静止时不会掉到 0fps。

use super::PixelBuffer;
use crate::{scaled_size, CaptureParams, CaptureStream, DisplayInfo, Frame, FrameData, FrameSink};
use screencapturekit::prelude::*;
use screencapturekit::stream::delegate_trait::SCStreamDelegateTrait;
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Output {
    sink: FrameSink,
}

impl SCStreamOutputTrait for Output {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, of_type: SCStreamOutputType) {
        if !matches!(of_type, SCStreamOutputType::Screen) {
            return;
        }
        let ptr = sample.image_buffer_ptr_borrowed();
        // SAFETY: 指针来自本回调持有的 CMSampleBuffer（+0），retain 后单独持有
        let Some(pb) = (unsafe { PixelBuffer::retain_raw(ptr) }) else {
            return; // Idle / Blank：画面没变化
        };
        let (width, height) = pb.size();
        (self.sink)(Frame { width, height, ts: Instant::now(), data: FrameData::PixelBuffer(pb) });
    }
}

/// SCK 意外停止（显示器拔掉、用户在菜单栏「停止共享」、撤销屏幕录制权限）时记下原因；主动 stop_capture 不回调
struct StopWatcher(Arc<Mutex<Option<String>>>);

impl SCStreamDelegateTrait for StopWatcher {
    fn did_stop_with_error(&self, error: SCError) {
        log::warn!("[capture] SCK 抓屏被系统停止 {error}");
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(error.to_string());
    }
}

pub struct SckStream {
    stream: SCStream,
    size: (u32, u32),
    ended: Arc<Mutex<Option<String>>>,
}

// SAFETY: SCStream 只在创建线程之外调用 stop_capture（SCK 本身线程安全，回调在它自己的队列上）
unsafe impl Send for SckStream {}
// SAFETY: 同上，SckStream 没有可变的共享状态（只在 drop 时停止）
unsafe impl Sync for SckStream {}

impl CaptureStream for SckStream {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn ended(&self) -> Option<String> {
        self.ended.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Drop for SckStream {
    fn drop(&mut self) {
        if let Err(e) = self.stream.stop_capture() {
            log::warn!("[capture] 停止 SCK 抓屏失败 {e:?}");
        }
    }
}

pub fn start(display: &DisplayInfo, params: CaptureParams, sink: FrameSink) -> Result<Box<dyn CaptureStream>, String> {
    let content = SCShareableContent::get().map_err(|e| format!("获取可抓取内容失败（多半是没有屏幕录制权限）：{e:?}"))?;
    let target = content
        .displays()
        .into_iter()
        .find(|d| d.display_id().to_string() == display.id)
        .ok_or_else(|| format!("找不到显示器 {}", display.id))?;
    let (w, h) = scaled_size(display.width, display.height, params.max_width);
    let filter = SCContentFilter::create()
        .with_display(&target)
        .with_excluding_windows(&[])
        .build()
        .map_err(|e| format!("创建抓屏过滤器失败：{e:?}"))?;
    let mut cfg = SCStreamConfiguration::new()
        .with_width(w)
        .with_height(h)
        .with_scales_to_fit(true)
        .with_pixel_format(PixelFormat::YCbCr_420v)
        .with_shows_cursor(true)
        .with_queue_depth(3)
        .with_minimum_frame_interval(&CMTime::new(1, params.fps.clamp(1, 60) as i32));
    match cfg.clone().with_color_matrix("ITU_R_709_2") {
        Ok(c) => cfg = c,
        Err(e) => log::warn!("[capture] 设置色彩矩阵失败 {e:?}"),
    }
    let ended = Arc::new(Mutex::new(None));
    let mut stream =
        SCStream::new_with_delegate(&filter, &cfg, StopWatcher(ended.clone())).map_err(|e| format!("创建 SCStream 失败：{e:?}"))?;
    stream.add_output_handler(Output { sink }, SCStreamOutputType::Screen).map_err(|e| format!("注册 SCK 输出失败：{e:?}"))?;
    stream.start_capture().map_err(|e| format!("开始抓屏失败：{e:?}"))?;
    log::info!("[capture] SCK 抓屏 显示器 {} {}x{} → {w}x{h} @{}fps", display.id, display.width, display.height, params.fps);
    Ok(Box::new(SckStream { stream, size: (w, h), ended }))
}
