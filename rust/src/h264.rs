//! openh264 软解（iOS / Android 共用）；输出紧凑存放的 I420
use ppdesk_viewer::decode::{ColorInfo, DecodedFrame, Decoder, Planes};

pub struct OpenH264 {
    dec: openh264::decoder::Decoder,
}

pub fn create() -> Result<Box<dyn Decoder>, String> {
    let dec = openh264::decoder::Decoder::new().map_err(|e| format!("openh264: {e}"))?;
    Ok(Box::new(OpenH264 { dec }))
}

fn copy_plane(src: &[u8], stride: usize, w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h);
    for row in 0..h {
        let s = row * stride;
        out.extend_from_slice(&src[s..s + w]);
    }
    out
}

impl Decoder for OpenH264 {
    fn decode(&mut self, data: &[u8], key: bool) -> Result<Option<DecodedFrame>, String> {
        use openh264::formats::YUVSource;
        let Some(yuv) = self.dec.decode(data).map_err(|e| format!("openh264: {e}"))? else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        let (sy, su, sv) = yuv.strides();
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let planes = Planes::I420 {
            y: copy_plane(yuv.y(), sy, w, h),
            u: copy_plane(yuv.u(), su, cw, ch),
            v: copy_plane(yuv.v(), sv, cw, ch),
        };
        Ok(Some(DecodedFrame {
            width: w as u32,
            height: h as u32,
            planes,
            color: ColorInfo { bt709: false, full_range: false },
            key,
        }))
    }

    fn name(&self) -> String {
        "openh264".into()
    }
}
