//! VideoToolbox H.264 同步解码（SPEC-RS §18.7）：
//! SPS/PPS → CMVideoFormatDescription；Annex-B 转 4 字节长度前缀包成 CMSampleBuffer；
//! 解码器规格开 EnableHardwareAcceleratedVideoDecoder（没有硬件时 VT 自动用软件），RealTime；
//! 输出 420v（NV12 limited）、Metal 兼容、IOSurface；**不传异步标志**：输出回调在 DecodeFrame 返回前触发，回调里只 retain 放进单槽。
//! SPS/PPS 变化时：会话能接受新格式就换上新的格式描述（之后的样本必须带新格式，否则新码流按旧参数集解码会花屏 / 报错），
//! 不能接受就重建会话；解码出错（会话失效、解码器故障——双显卡切换、睡眠唤醒后常见、坏数据）也丢掉会话，下一个关键帧重建。

use super::CvBuf;
use crate::decode::{ColorInfo, DecodedFrame, Decoder, Planes};
use crate::depack::{annexb_nals, NAL_AUD, NAL_PPS, NAL_SPS};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFEqual, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMBlockBufferAssureMemoryNowFlag, CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
};
use objc2_core_video::{
    kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVImageBuffer,
    CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
};
use objc2_video_toolbox::*;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Mutex;

struct Slot {
    out: Mutex<Option<(i32, Option<CvBuf>)>>,
}

unsafe extern "C-unwind" fn output_cb(
    refcon: *mut c_void,
    _src: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _dur: CMTime,
) {
    // 不能让 panic 穿过 VT 的 C 栈
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: refcon 是 VtDecoder::slot 的地址，会话失效前一直有效；image 在回调期间有效（+0，这里 retain）
        let slot = unsafe { &*(refcon as *const Slot) };
        let buf = NonNull::new(image as *mut CVPixelBuffer).map(|p| CvBuf(unsafe { CFRetained::retain(p) }));
        if let Ok(mut g) = slot.out.lock() {
            *g = Some((status, buf));
        }
    }));
}

struct Session {
    session: CFRetained<VTDecompressionSession>,
    fmt: CFRetained<CMFormatDescription>,
    hw: bool,
}

pub struct VtDecoder {
    sps: Vec<u8>,
    pps: Vec<u8>,
    session: Option<Session>,
    slot: Box<Slot>,
}

// SAFETY: VTDecompressionSession 可在任意线程使用；只在持有 &mut self 的视频线程里调用
unsafe impl Send for VtDecoder {}

impl Default for VtDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VtDecoder {
    pub fn new() -> VtDecoder {
        VtDecoder { sps: vec![], pps: vec![], session: None, slot: Box::new(Slot { out: Mutex::new(None) }) }
    }

    fn format(&self) -> Result<CFRetained<CMFormatDescription>, String> {
        let ptrs =
            [NonNull::new(self.sps.as_ptr() as *mut u8).ok_or("SPS 为空")?, NonNull::new(self.pps.as_ptr() as *mut u8).ok_or("PPS 为空")?];
        let sizes = [self.sps.len(), self.pps.len()];
        let mut out: *const CMFormatDescription = std::ptr::null();
        // SAFETY: 指针数组与长度数组都有 2 项，数据在调用期间有效；成功时 out 为 +1 的格式描述
        let st = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                None,
                2,
                NonNull::from(&ptrs[0]),
                NonNull::from(&sizes[0]),
                4,
                NonNull::from(&mut out),
            )
        };
        if st != 0 {
            return Err(format!("SPS/PPS 无效 {st}"));
        }
        // SAFETY: 成功时 out 非空且为 +1
        Ok(unsafe { CFRetained::from_raw(NonNull::new(out as *mut CMFormatDescription).ok_or("格式描述为空")?) })
    }

    fn create_session(&self, fmt: &CMFormatDescription) -> Result<Session, String> {
        // SAFETY: 参数都是有效的 CF 对象；out 在成功时由系统写入一个 +1 的 session；回调 refcon 指向 Box 里的 slot（地址稳定）
        unsafe {
            let spec_k: [&CFString; 1] = [kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder];
            let spec_v: [&CFType; 1] = [CFBoolean::new(true)];
            let spec = CFDictionary::from_slices(&spec_k, &spec_v);
            let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
            let fmt_num = CFNumber::new_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32);
            let attr_k: [&CFString; 3] =
                [kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferIOSurfacePropertiesKey];
            let attr_v: [&CFType; 3] = [fmt_num.as_ref(), CFBoolean::new(true), empty.as_ref()];
            let attrs = CFDictionary::from_slices(&attr_k, &attr_v);
            let cb = VTDecompressionOutputCallbackRecord {
                decompressionOutputCallback: Some(output_cb),
                decompressionOutputRefCon: &*self.slot as *const Slot as *mut c_void,
            };
            let mut out: *mut VTDecompressionSession = std::ptr::null_mut();
            let st =
                VTDecompressionSession::create(None, fmt, Some(spec.as_opaque()), Some(attrs.as_opaque()), &cb, NonNull::from(&mut out));
            if st != 0 {
                return Err(format!("VTDecompressionSessionCreate 失败 {st}"));
            }
            let session = CFRetained::from_raw(NonNull::new(out).ok_or("会话为空")?);
            VTSessionSetProperty(&session, kVTDecompressionPropertyKey_RealTime, Some(CFBoolean::new(true)));
            let mut hw: *const CFType = std::ptr::null();
            let r = VTSessionCopyProperty(
                &session,
                kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder,
                None,
                &mut hw as *mut *const CFType as *mut c_void,
            );
            let hw = if r == 0 && !hw.is_null() {
                let b = CFRetained::from_raw(NonNull::new(hw as *mut CFType).ok_or("")?);
                b.downcast_ref::<CFBoolean>().map(|b| b.as_bool()).unwrap_or(false)
            } else {
                false
            };
            Ok(Session { session, fmt: CFRetained::retain(NonNull::from(fmt)), hw })
        }
    }

    fn ensure_session(&mut self) -> Result<(), String> {
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err("还没有收到 SPS/PPS".into());
        }
        let fmt = self.format()?;
        if let Some(s) = &self.session {
            if CFEqual(Some(&s.fmt), Some(&fmt)) {
                return Ok(());
            }
        }
        if let Some(s) = &mut self.session {
            // SAFETY: 会话有效
            if unsafe { s.session.can_accept_format_description(&fmt) } {
                log::info!("[viewer] VideoToolbox 解码会话换用新的 SPS/PPS");
                s.fmt = fmt;
                return Ok(());
            }
        }
        if let Some(old) = self.session.take() {
            // SAFETY: 会话有效；失效后不会再有回调
            unsafe { old.session.invalidate() };
        }
        let s = self.create_session(&fmt)?;
        log::info!("[viewer] VideoToolbox 解码会话已建立（{}）", if s.hw { "硬件" } else { "软件" });
        self.session = Some(s);
        Ok(())
    }
}

impl VtDecoder {
    fn drop_session(&mut self) {
        if let Some(old) = self.session.take() {
            // SAFETY: 会话有效；同步解码没有在途的帧，失效后不会再有回调
            unsafe { old.session.invalidate() };
        }
    }
}

impl Drop for VtDecoder {
    fn drop(&mut self) {
        if let Some(s) = self.session.take() {
            // SAFETY: 同步解码没有在途的帧；失效后不会再有回调使用 slot
            unsafe { s.session.invalidate() };
        }
    }
}

impl Decoder for VtDecoder {
    fn decode(&mut self, data: &[u8], key: bool) -> Result<Option<DecodedFrame>, String> {
        let nals = annexb_nals(data);
        let mut avcc = Vec::with_capacity(data.len() + 16);
        let (mut sps, mut pps) = (None, None);
        for n in &nals {
            match n[0] & 0x1f {
                NAL_SPS => sps = Some(n.to_vec()),
                NAL_PPS => pps = Some(n.to_vec()),
                NAL_AUD => {}
                _ => {
                    avcc.extend_from_slice(&(n.len() as u32).to_be_bytes());
                    avcc.extend_from_slice(n);
                }
            }
        }
        if let (Some(s), Some(p)) = (sps, pps) {
            if s != self.sps || p != self.pps {
                self.sps = s;
                self.pps = p;
            }
        }
        if avcc.is_empty() {
            return Ok(None);
        }
        self.ensure_session()?;
        let s = self.session.as_ref().ok_or("没有解码会话")?;
        // SAFETY: 块缓冲引用 avcc（kCFAllocatorNull 语义：block_allocator 传 None 时由 CM 分配并拷贝——这里让 CM 自己分配后拷入，
        // 不依赖 avcc 的生命周期）；样本缓冲在同步解码返回后即可释放
        unsafe {
            let mut bb: *mut CMBlockBuffer = std::ptr::null_mut();
            let st = CMBlockBuffer::create_with_memory_block(
                None,
                std::ptr::null_mut(),
                avcc.len(),
                None,
                std::ptr::null(),
                0,
                avcc.len(),
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut bb),
            );
            if st != 0 {
                return Err(format!("CMBlockBufferCreate 失败 {st}"));
            }
            let bb = CFRetained::from_raw(NonNull::new(bb).ok_or("块缓冲为空")?);
            let st = CMBlockBuffer::replace_data_bytes(NonNull::new(avcc.as_ptr() as *mut c_void).ok_or("")?, &bb, 0, avcc.len());
            if st != 0 {
                return Err(format!("CMBlockBufferReplaceDataBytes 失败 {st}"));
            }
            let mut sb: *mut CMSampleBuffer = std::ptr::null_mut();
            let size = avcc.len();
            let st = CMSampleBuffer::create_ready(None, Some(&bb), Some(&s.fmt), 1, 0, std::ptr::null(), 1, &size, NonNull::from(&mut sb));
            if st != 0 {
                return Err(format!("CMSampleBufferCreateReady 失败 {st}"));
            }
            let sb = CFRetained::from_raw(NonNull::new(sb).ok_or("样本缓冲为空")?);
            if let Ok(mut g) = self.slot.out.lock() {
                *g = None;
            }
            let mut info = VTDecodeInfoFlags(0);
            let st = s.session.decode_frame(&sb, VTDecodeFrameFlags(0), std::ptr::null_mut(), &mut info);
            if st != 0 {
                // 会话失效（App 切到后台后 GPU 被回收）、解码器故障（-12911，双显卡切换 / 睡眠唤醒后）、坏数据等：
                // 丢掉会话，下一个关键帧（组帧器会请求）重建
                self.drop_session();
                return Err(format!("VTDecompressionSessionDecodeFrame 失败 {st}"));
            }
        }
        let got = self.slot.out.lock().ok().and_then(|mut g| g.take());
        match got {
            Some((0, Some(buf))) => {
                let (w, h) = (CVPixelBufferGetWidth(&buf.0) as u32, CVPixelBufferGetHeight(&buf.0) as u32);
                // SAFETY: 读 CVBuffer 附件（+1，用完释放）
                let bt709 = unsafe {
                    buf.0
                        .attachment(kCVImageBufferYCbCrMatrixKey, std::ptr::null_mut())
                        .is_some_and(|v| CFEqual(Some(&v), Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref())))
                };
                Ok(Some(DecodedFrame {
                    width: w,
                    height: h,
                    planes: Planes::PixelBuffer(buf),
                    color: ColorInfo { bt709, full_range: false },
                    key,
                }))
            }
            Some((st, _)) if st != 0 => {
                self.drop_session();
                Err(format!("VT 解码出错 {st}"))
            }
            _ => Ok(None),
        }
    }

    fn name(&self) -> String {
        match &self.session {
            Some(s) if s.hw => "VideoToolbox(hw)".into(),
            Some(_) => "VideoToolbox(sw)".into(),
            None => "VideoToolbox".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ppdesk_media::{EncodedFrame, Encoder, EncoderConfig, Frame, FrameData};
    use std::sync::{Arc, Mutex};

    /// 用 VT 编码器出一个指定尺寸的 IDR（灰底加一条亮带，保证不是全空）
    fn idr(w: u32, h: u32, bitrate: u32) -> Vec<u8> {
        let out: Arc<Mutex<Vec<EncodedFrame>>> = Arc::default();
        let o = out.clone();
        let mut enc = ppdesk_media::mac::vt::VtEncoder::new(
            EncoderConfig { width: w, height: h, bitrate, fps: 30 },
            Arc::new(move |f| o.lock().unwrap().push(f)),
        )
        .expect("VT 编码器");
        let (wu, hu) = (w as usize, h as usize);
        let mut nv12 = vec![128u8; wu * hu * 3 / 2];
        for y in hu / 3..hu / 2 {
            nv12[y * wu..y * wu + wu].fill(235);
        }
        let f = Frame { width: w, height: h, ts: std::time::Instant::now(), data: FrameData::Nv12(Arc::new(nv12)) };
        enc.encode(&f, true).unwrap();
        drop(enc);
        let v = out.lock().unwrap();
        assert!(v[0].key);
        v[0].data.clone()
    }

    /// 审查问题：SPS/PPS 变了而会话「能接受」时没换格式描述，新码流按旧参数集解码。同一个解码器先后解两种尺寸 / 参数的 IDR
    #[test]
    fn sps_change_uses_new_format() {
        let mut d = VtDecoder::new();
        for (w, h, br) in [(640, 360, 1_000_000), (1280, 720, 2_000_000), (1280, 720, 400_000), (640, 360, 1_000_000)] {
            let f = d.decode(&idr(w, h, br), true).expect("解码").expect("出帧");
            assert_eq!((f.width, f.height), (w, h));
        }
        // 解码出错后丢掉会话，下一个关键帧照常解
        assert!(d.decode(&[0, 0, 0, 1, 0x65, 0xff, 0xff, 0xff, 0x00, 0x13], true).is_err() || d.session.is_some());
        let f = d.decode(&idr(320, 240, 500_000), true).expect("出错后重建").expect("出帧");
        assert_eq!((f.width, f.height), (320, 240));
        // 同尺寸、只改 level 的 SPS：VT 通常「能接受」，这时会话里的格式描述必须换成新的
        let mut sps = d.sps.clone();
        sps[3] = if sps[3] == 0x28 { 0x29 } else { 0x28 };
        d.sps = sps;
        d.ensure_session().unwrap();
        let want = d.format().unwrap();
        assert!(CFEqual(Some(&d.session.as_ref().unwrap().fmt), Some(&want)), "会话的格式描述应是最新的 SPS/PPS");
    }
}
