//! Media Foundation H.264 编码（M2 第 5 步实现）
use crate::{EncodedSink, Encoder, EncoderConfig, Frame};

pub struct MfEncoder;

impl MfEncoder {
    pub fn new(_cfg: EncoderConfig, _sink: EncodedSink) -> Result<MfEncoder, String> {
        Err("Windows 编码器尚未实现".into())
    }
}

impl Encoder for MfEncoder {
    fn encode(&mut self, _frame: &Frame, _force_idr: bool) -> Result<(), String> {
        Err("未实现".into())
    }
    fn set_rate(&mut self, _bitrate: u32, _fps: u32) {}
    fn config(&self) -> EncoderConfig {
        EncoderConfig { width: 0, height: 0, bitrate: 0, fps: 0 }
    }
    fn name(&self) -> String {
        "MediaFoundation".into()
    }
}
