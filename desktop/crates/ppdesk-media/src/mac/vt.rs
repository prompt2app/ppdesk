//! VideoToolbox H.264 编码（SPEC-RS §4.2）：Constrained Baseline、实时、不重排、低延迟码控、硬件优先（失败退 VT 软件编码）。
//! GOP 无限长，只在 `force_idr` 时出 IDR；输出 AVCC 转成 Annex-B，IDR 前补 SPS/PPS（取自格式描述）。
//! 输出在 VT 内部线程的回调里交给 [`EncodedSink`]。

use super::PixelBuffer;
use crate::annexb::{avcc_to_annexb, START_CODE};
use crate::{EncodedFrame, EncodedSink, Encoder, EncoderConfig, Frame, FrameData};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, kCMVideoCodecType_H264, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
};
use objc2_core_video::{
    kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrix_ITU_R_709_2,
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer, CVPixelBufferCreate,
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_video_toolbox::*;
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

struct Ctx {
    sink: EncodedSink,
    base: Instant,
    width: u32,
    height: u32,
}

pub struct VtEncoder {
    session: CFRetained<VTCompressionSession>,
    /// 回调 refcon 指向它，必须在 session 失效之后才释放
    _ctx: Box<Ctx>,
    cfg: EncoderConfig,
    hw: bool,
    sink: EncodedSink,
    base: Instant,
    alive: bool,
}

// SAFETY: VTCompressionSession 可在任意线程调用；我们只在持有 &mut self 的线程里编码/改参数
unsafe impl Send for VtEncoder {}

fn set(s: &VTCompressionSession, k: &CFString, v: &CFType) -> i32 {
    // SAFETY: k、v 是有效的 CF 对象；VTCompressionSession 是 VTSession
    unsafe { VTSessionSetProperty(s, k, Some(v)) }
}

unsafe extern "C-unwind" fn output_cb(
    refcon: *mut c_void,
    src_refcon: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sb: *mut CMSampleBuffer,
) {
    // 不能让 panic 穿过 VT 的 C 栈
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if status != 0 {
            log::warn!("[encoder] VT 编码失败 status={status}");
            return;
        }
        if sb.is_null() || flags.contains(VTEncodeInfoFlags::FrameDropped) {
            return;
        }
        // SAFETY: refcon 是 VtEncoder::ctx 的地址，session 失效前一直有效；sb 在回调期间有效
        let (ctx, sb) = unsafe { (&*(refcon as *const Ctx), &*sb) };
        let ts = ctx.base + Duration::from_micros(src_refcon as u64);
        if let Some(f) = unsafe { annexb_frame(sb) } {
            (ctx.sink)(EncodedFrame { data: f.0, key: f.1, ts, width: ctx.width, height: ctx.height });
        }
    }));
}

/// 取出 Annex-B 数据和是否关键帧
///
/// # Safety
/// `sb` 必须是有效的已编码 H.264 CMSampleBuffer。
unsafe fn annexb_frame(sb: &CMSampleBuffer) -> Option<(Vec<u8>, bool)> {
    // SAFETY: 以下均为对有效 CMSampleBuffer 的只读查询
    unsafe {
        let mut key = true;
        if let Some(arr) = sb.sample_attachments_array(false) {
            if arr.count() > 0 {
                let dict = arr.value_at_index(0) as *const CFDictionary;
                if !dict.is_null() {
                    let k: *const CFString = kCMSampleAttachmentKey_NotSync;
                    let v = (*dict).value(k.cast());
                    if !v.is_null() && (*(v as *const CFBoolean)).as_bool() {
                        key = false;
                    }
                }
            }
        }
        let fd = sb.format_description()?;
        let mut count = 0usize;
        let mut nal_len: c_int = 4;
        let mut out = Vec::new();
        if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&fd, 0, std::ptr::null_mut(), std::ptr::null_mut(), &mut count, &mut nal_len)
            != 0
        {
            nal_len = 4;
            count = 0;
        }
        if key {
            for i in 0..count {
                let mut p: *const u8 = std::ptr::null();
                let mut n = 0usize;
                if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&fd, i, &mut p, &mut n, std::ptr::null_mut(), std::ptr::null_mut())
                    == 0
                    && !p.is_null()
                {
                    out.extend_from_slice(&START_CODE);
                    out.extend_from_slice(std::slice::from_raw_parts(p, n));
                }
            }
        }
        let bb = sb.data_buffer()?;
        let len = bb.data_length();
        let mut avcc = vec![0u8; len];
        if len == 0 || bb.copy_data_bytes(0, len, NonNull::new(avcc.as_mut_ptr() as *mut c_void)?) != 0 {
            return None;
        }
        if !avcc_to_annexb(&avcc, nal_len as usize, &mut out) {
            log::warn!("[encoder] VT 输出格式异常（nal_len={nal_len}）");
            return None;
        }
        Some((out, key))
    }
}

fn create_session(cfg: &EncoderConfig, hw: bool, ctx: &Ctx) -> Result<CFRetained<VTCompressionSession>, i32> {
    // SAFETY: 参数都是有效的 CF 对象；out 在成功时由系统写入一个 +1 的 session
    unsafe {
        let keys: [&CFString; 2] =
            [kVTVideoEncoderSpecification_EnableLowLatencyRateControl, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder];
        let vals: [&CFType; 2] = [CFBoolean::new(true), CFBoolean::new(hw)];
        let spec = CFDictionary::from_slices(&keys, &vals);
        let mut out: *mut VTCompressionSession = std::ptr::null_mut();
        let st = VTCompressionSession::create(
            None,
            cfg.width as i32,
            cfg.height as i32,
            kCMVideoCodecType_H264,
            Some(spec.as_opaque()),
            None,
            None,
            Some(output_cb),
            ctx as *const Ctx as *mut c_void,
            NonNull::from(&mut out),
        );
        if st != 0 {
            return Err(st);
        }
        let s = CFRetained::from_raw(NonNull::new(out).ok_or(-1)?);
        set(&s, kVTCompressionPropertyKey_RealTime, CFBoolean::new(true));
        set(&s, kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false));
        let r = set(&s, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel);
        if r != 0 {
            set(&s, kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Baseline_AutoLevel);
        }
        // GOP 无限长（只在请求时出 IDR）
        set(&s, kVTCompressionPropertyKey_MaxKeyFrameInterval, &CFNumber::new_i32(i32::MAX));
        set(&s, kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2);
        set(&s, kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2);
        set(&s, kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2);
        apply_rate(&s, cfg.bitrate, cfg.fps);
        s.prepare_to_encode_frames();
        Ok(s)
    }
}

fn apply_rate(s: &VTCompressionSession, bitrate: u32, fps: u32) {
    // SAFETY: 读取 VideoToolbox 导出的常量 CFString
    let (k_avg, k_fps, k_limits) = unsafe {
        (kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_DataRateLimits)
    };
    set(s, k_avg, &CFNumber::new_i32(bitrate.min(i32::MAX as u32) as i32));
    set(s, k_fps, &CFNumber::new_i32(fps as i32));
    // 单秒峰值压到目标码率 1.5 倍以内，避免 IDR 过大堵塞（低延迟码控下部分机型不支持，失败忽略）
    let bytes = CFNumber::new_i64((bitrate as i64) * 3 / 2 / 8);
    let secs = CFNumber::new_f64(1.0);
    let limits = CFArray::from_objects(&[&*bytes, &*secs]);
    let r = set(s, k_limits, limits.as_ref());
    if r != 0 {
        log::debug!("[encoder] VT DataRateLimits 不支持 {r}");
    }
}

/// 把 CPU 上的 NV12 拷进一个新的 CVPixelBuffer（420v，IOSurface 支持）
fn nv12_to_pixel_buffer(data: &[u8], w: usize, h: usize) -> Option<PixelBuffer> {
    // 下面按 w×h（Y）+ w×h/2（UV）逐行读 data：长度不够时直接拒绝，避免越界读
    if w == 0 || h == 0 || data.len() < w.checked_mul(h)?.checked_add(w.checked_mul(h / 2)?)? {
        log::warn!("[encoder] NV12 数据长度 {} 与 {w}x{h} 不符", data.len());
        return None;
    }
    // SAFETY: CVPixelBufferCreate 成功后得到 +1 的缓冲区；锁定期间按各平面的行宽拷贝，不越界
    unsafe {
        let mut pb: *mut CVPixelBuffer = std::ptr::null_mut();
        let keys: [&CFString; 1] = [kCVPixelBufferIOSurfacePropertiesKey];
        let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let vals: [&CFType; 1] = [empty.as_ref()];
        let attrs = CFDictionary::from_slices(&keys, &vals);
        if CVPixelBufferCreate(None, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, Some(attrs.as_opaque()), NonNull::from(&mut pb))
            != 0
        {
            return None;
        }
        let pb = CFRetained::from_raw(NonNull::new(pb)?);
        CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0));
        for (plane, offset, rows) in [(0usize, 0usize, h), (1, w * h, h / 2)] {
            let dst = CVPixelBufferGetBaseAddressOfPlane(&pb, plane) as *mut u8;
            let stride = CVPixelBufferGetBytesPerRowOfPlane(&pb, plane);
            if dst.is_null() || stride < w {
                CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
                return None;
            }
            for r in 0..rows {
                std::ptr::copy_nonoverlapping(data.as_ptr().add(offset + r * w), dst.add(r * stride), w);
            }
        }
        CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
        Some(PixelBuffer::from_retained(pb))
    }
}

impl VtEncoder {
    pub fn new(cfg: EncoderConfig, sink: EncodedSink) -> Result<VtEncoder, String> {
        Self::build(cfg, sink, Instant::now())
    }

    fn build(cfg: EncoderConfig, sink: EncodedSink, base: Instant) -> Result<VtEncoder, String> {
        let ctx = Box::new(Ctx { sink: sink.clone(), base, width: cfg.width, height: cfg.height });
        let (session, hw) = match create_session(&cfg, true, &ctx) {
            Ok(s) => (s, true),
            Err(e) => {
                log::warn!("[encoder] VT 硬件编码器不可用（{e}），改用 VT 软件编码");
                (create_session(&cfg, false, &ctx).map_err(|e| format!("VTCompressionSessionCreate 失败 {e}"))?, false)
            }
        };
        Ok(VtEncoder { session, _ctx: ctx, cfg, hw, sink, base, alive: true })
    }

    fn shutdown(&mut self) {
        if !std::mem::replace(&mut self.alive, false) {
            return;
        }
        // SAFETY: 先让已提交的帧全部完成，再使 session 失效；之后不会再有回调使用 ctx
        unsafe {
            self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
        }
    }
}

impl Drop for VtEncoder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Encoder for VtEncoder {
    fn encode(&mut self, frame: &Frame, force_idr: bool) -> Result<(), String> {
        if frame.width != self.cfg.width || frame.height != self.cfg.height {
            // 分辨率变了（切换显示器 / 换档）：重建编码器，下一帧自然是 IDR
            self.shutdown();
            let cfg = EncoderConfig { width: frame.width, height: frame.height, ..self.cfg };
            let next = Self::build(cfg, self.sink.clone(), self.base)?;
            *self = next;
            log::info!("[encoder] 分辨率变化，重建 VT 编码器 {}x{}", frame.width, frame.height);
        }
        let owned;
        let pb: &CVPixelBuffer = match &frame.data {
            FrameData::PixelBuffer(p) => p.buffer(),
            FrameData::Nv12(d) => {
                owned = nv12_to_pixel_buffer(d, frame.width as usize, frame.height as usize).ok_or("创建 CVPixelBuffer 失败")?;
                owned.buffer()
            }
        };
        let micros = frame.ts.saturating_duration_since(self.base).as_micros() as i64;
        // SAFETY: session 有效；pb 在调用期间被引用（VT 内部会 retain）；props 在调用期间有效
        let st = unsafe {
            let pts = CMTime::new(micros, 1_000_000);
            let props;
            let props_ref = if force_idr {
                let k: [&CFString; 1] = [kVTEncodeFrameOptionKey_ForceKeyFrame];
                let v: [&CFType; 1] = [CFBoolean::new(true)];
                props = CFDictionary::from_slices(&k, &v);
                Some(props.as_opaque())
            } else {
                None
            };
            self.session.encode_frame(pb, pts, kCMTimeInvalid, props_ref, micros as usize as *mut c_void, std::ptr::null_mut())
        };
        if st != 0 {
            return Err(format!("VTCompressionSessionEncodeFrame 失败 {st}"));
        }
        Ok(())
    }

    fn set_rate(&mut self, bitrate: u32, fps: u32) {
        self.cfg.bitrate = bitrate;
        self.cfg.fps = fps;
        apply_rate(&self.session, bitrate, fps);
    }

    fn config(&self) -> EncoderConfig {
        self.cfg
    }

    fn name(&self) -> String {
        format!("VideoToolbox({})", if self.hw { "硬件" } else { "软件" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annexb::nal_types;
    use crate::fake::{fake_display, FakeScreen};
    use crate::CaptureParams;
    use std::sync::{Arc, Mutex};

    #[test]
    fn short_nv12_is_rejected_not_read_out_of_bounds() {
        assert!(nv12_to_pixel_buffer(&[0u8; 64 * 64 * 3 / 2 - 1], 64, 64).is_none());
        assert!(nv12_to_pixel_buffer(&[], 0, 0).is_none());
        assert!(nv12_to_pixel_buffer(&[16u8; 64 * 64 * 3 / 2], 64, 64).is_some());
    }

    #[test]
    fn encodes_fake_screen_with_idr_on_request() {
        let out: Arc<Mutex<Vec<EncodedFrame>>> = Arc::default();
        let o = out.clone();
        let mut enc = VtEncoder::new(
            EncoderConfig { width: 1280, height: 720, bitrate: 2_000_000, fps: 30 },
            Arc::new(move |f| o.lock().unwrap().push(f)),
        )
        .expect("VT 编码器");
        let frames: Arc<Mutex<Vec<Frame>>> = Arc::default();
        let fr = frames.clone();
        let fs = FakeScreen::start(&fake_display(), CaptureParams { max_width: 0, fps: 30 }, Arc::new(move |f| fr.lock().unwrap().push(f)));
        // CI 上并行跑测试时测试画面可能出帧慢：等到够 8 帧（最多 5 秒）
        let t = std::time::Instant::now();
        while frames.lock().unwrap().len() < 8 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(fs);
        let frames = frames.lock().unwrap().clone();
        assert!(frames.len() >= 8, "测试画面 5 秒内只出了 {} 帧", frames.len());
        for (i, f) in frames.iter().enumerate() {
            enc.encode(f, i == 0 || i == 5).unwrap();
        }
        drop(enc); // complete_frames：等全部输出
        let out = out.lock().unwrap();
        assert_eq!(out.len(), frames.len(), "每帧都应有输出");
        let t0 = nal_types(&out[0].data);
        assert!(out[0].key && t0.contains(&7) && t0.contains(&8) && t0.contains(&5), "首帧应为带 SPS/PPS 的 IDR：{t0:?}");
        assert!(out[5].key && nal_types(&out[5].data).contains(&5), "请求的第 6 帧应为 IDR");
        assert!(!out[2].key && !nal_types(&out[2].data).contains(&5), "其余帧不应是 IDR");
        assert!(out.iter().all(|f| f.width == 1280 && f.height == 720));
        assert!(out.windows(2).all(|w| w[1].ts >= w[0].ts), "时间戳单调");
    }
}
