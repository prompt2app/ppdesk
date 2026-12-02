//! DXGI 抓屏（M2 第 5 步实现）
use crate::{CaptureParams, CaptureStream, DisplayInfo, FrameSink};

pub fn start(_display: &DisplayInfo, _params: CaptureParams, _sink: FrameSink) -> Result<Box<dyn CaptureStream>, String> {
    Err("Windows 抓屏尚未实现".into())
}
