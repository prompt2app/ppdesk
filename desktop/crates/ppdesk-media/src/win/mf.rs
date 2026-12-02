//! Windows H.264 编码：Media Foundation 同步 H.264 编码 MFT（系统自带的 Microsoft H.264 Encoder，NV12 输入）。
//!
//! - 低延迟模式（一进一出）、CBR、Constrained Baseline（不支持时退 Baseline）、无 B 帧；GOP 设为 60 秒，
//!   IDR 主要靠 CODECAPI_AVEncVideoForceKeyFrame 按需产生。
//! - 输出是 Annex-B；关键帧前若没有 SPS/PPS，从输出类型的 MF_MT_MPEG_SEQUENCE_HEADER 补上。
//! - 码率可以随时改（CODECAPI_AVEncCommonMeanBitRate）；分辨率变化时重建编码器。
//! - 显卡的硬件 H.264 MFT 都是异步模型（METransformNeedInput / HaveOutput 事件），本版本暂未接入，
//!   统一用同步的软件 MFT（见 SPEC-RS 进度说明）。

use super::ensure_com;
use crate::annexb::{nal_types, START_CODE};
use crate::{EncodedFrame, EncodedSink, Encoder, EncoderConfig, Frame, FrameData};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;
use std::time::{Duration, Instant};
use windows::core::{Interface, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_ConstrainedBase, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame,
    CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFMediaType, IMFSample, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFStartup, MFTEnumEx, MFT_FRIENDLY_NAME_Attribute, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

static MF_INIT: Once = Once::new();
static MF_OK: AtomicBool = AtomicBool::new(false);

fn ensure_mf() -> Result<(), String> {
    ensure_com();
    MF_INIT.call_once(|| {
        // SAFETY: 进程内只调用一次
        let ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_ok();
        MF_OK.store(ok, Ordering::SeqCst);
    });
    if MF_OK.load(Ordering::SeqCst) {
        Ok(())
    } else {
        Err("Media Foundation 不可用（Windows Server 需安装「媒体基础」功能）".into())
    }
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

pub struct MfEncoder {
    t: IMFTransform,
    codec: Option<ICodecAPI>,
    cfg: EncoderConfig,
    sink: EncodedSink,
    base: Instant,
    provides_samples: bool,
    out_size: u32,
    seq_header: Vec<u8>,
    name: String,
    buf: Vec<u8>,
}

// SAFETY: MfEncoder 只在一个线程（视频管线的编码线程）里使用；COM 对象是 MTA 自由线程的
unsafe impl Send for MfEncoder {}

impl MfEncoder {
    pub fn new(cfg: EncoderConfig, sink: EncodedSink) -> Result<MfEncoder, String> {
        Self::build(cfg, sink, Instant::now())
    }

    fn build(cfg: EncoderConfig, sink: EncodedSink, base: Instant) -> Result<MfEncoder, String> {
        ensure_mf()?;
        // SAFETY: 标准 MF 调用，返回值都经过检查；activate 数组用 CoTaskMemFree 释放
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
            let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut n = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &mut acts,
                &mut n,
            )
            .map_err(|e| format!("MFTEnumEx：{e}"))?;
            let list: Vec<IMFActivate> =
                if acts.is_null() { vec![] } else { std::slice::from_raw_parts(acts, n as usize).iter().flatten().cloned().collect() };
            if !acts.is_null() {
                for i in 0..n as usize {
                    std::ptr::drop_in_place(acts.add(i));
                }
                CoTaskMemFree(Some(acts as *const _));
            }
            let mut last_err = "没有可用的 H.264 编码器（MFT）".to_string();
            for a in list {
                let mut name = PWSTR::null();
                let mut len = 0;
                let fname = if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len).is_ok() {
                    let s = name.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(name.0 as *const _));
                    s
                } else {
                    "H.264 MFT".into()
                };
                match a.ActivateObject::<IMFTransform>().map_err(|e| e.to_string()).and_then(|t| Self::configure(t, cfg, &fname)) {
                    Ok((t, codec, provides_samples, out_size, seq_header)) => {
                        log::info!("[encoder] Media Foundation：{fname} {}x{} {}bps {}fps", cfg.width, cfg.height, cfg.bitrate, cfg.fps);
                        return Ok(MfEncoder {
                            t,
                            codec,
                            cfg,
                            sink,
                            base,
                            provides_samples,
                            out_size,
                            seq_header,
                            name: format!("MediaFoundation({fname})"),
                            buf: vec![],
                        });
                    }
                    Err(e) => {
                        log::warn!("[encoder] {fname} 不可用：{e}");
                        last_err = e;
                    }
                }
            }
            Err(last_err)
        }
    }

    #[allow(clippy::type_complexity)]
    unsafe fn configure(
        t: IMFTransform,
        cfg: EncoderConfig,
        _name: &str,
    ) -> Result<(IMFTransform, Option<ICodecAPI>, bool, u32, Vec<u8>), String> {
        let e = |what: &str| {
            let what = what.to_string();
            move |err: windows::core::Error| format!("{what}：{err}")
        };
        // SAFETY: 调用方保证在 unsafe 上下文；所有对象都是刚创建的
        unsafe {
            let codec: Option<ICodecAPI> = t.cast().ok();
            if let Some(c) = codec.as_ref() {
                // 码控模式要在设置媒体类型之前设
                let _ = c.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
                let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let _ = c.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
                let _ = c.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(cfg.fps.max(1) * 60));
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(cfg.bitrate));
            }
            let out_type = |profile: u32| -> Result<IMFMediaType, String> {
                let m = MFCreateMediaType().map_err(e("MFCreateMediaType"))?;
                m.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e("MAJOR_TYPE"))?;
                m.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(e("SUBTYPE"))?;
                m.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate).map_err(e("AVG_BITRATE"))?;
                m.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height)).map_err(e("FRAME_SIZE"))?;
                m.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps.max(1), 1)).map_err(e("FRAME_RATE"))?;
                m.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(e("PIXEL_ASPECT_RATIO"))?;
                m.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(e("INTERLACE_MODE"))?;
                m.SetUINT32(&MF_MT_MPEG2_PROFILE, profile).map_err(e("MPEG2_PROFILE"))?;
                Ok(m)
            };
            let cb = out_type(eAVEncH264VProfile_ConstrainedBase.0 as u32)?;
            if t.SetOutputType(0, &cb, 0).is_err() {
                let b = out_type(eAVEncH264VProfile_Base.0 as u32)?;
                t.SetOutputType(0, &b, 0).map_err(e("SetOutputType"))?;
            }
            let it = MFCreateMediaType().map_err(e("MFCreateMediaType"))?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e("MAJOR_TYPE"))?;
            it.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(e("SUBTYPE"))?;
            it.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height)).map_err(e("FRAME_SIZE"))?;
            it.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps.max(1), 1)).map_err(e("FRAME_RATE"))?;
            it.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(e("PIXEL_ASPECT_RATIO"))?;
            it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(e("INTERLACE_MODE"))?;
            t.SetInputType(0, &it, 0).map_err(e("SetInputType"))?;
            let info = t.GetOutputStreamInfo(0).map_err(e("GetOutputStreamInfo"))?;
            let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            let seq = Self::sequence_header(&t);
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(e("BEGIN_STREAMING"))?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(e("START_OF_STREAM"))?;
            Ok((t, codec, provides, info.cbSize.max(cfg.width * cfg.height * 3 / 2), seq))
        }
    }

    /// 输出类型里的 SPS/PPS（Annex-B）
    fn sequence_header(t: &IMFTransform) -> Vec<u8> {
        // SAFETY: 读当前输出类型的 blob 属性
        unsafe {
            let Ok(m) = t.GetOutputCurrentType(0) else { return vec![] };
            let Ok(n) = m.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else { return vec![] };
            let mut v = vec![0u8; n as usize];
            let mut got = 0u32;
            if m.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut v, Some(&mut got)).is_err() {
                return vec![];
            }
            v.truncate(got as usize);
            v
        }
    }

    fn make_sample(&self, data: &[u8], ts: Instant) -> Result<IMFSample, String> {
        // SAFETY: 新建内存缓冲区并拷入数据；Lock/Unlock 配对
        unsafe {
            let buf = MFCreateMemoryBuffer(data.len() as u32).map_err(|e| format!("MFCreateMemoryBuffer：{e}"))?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(|e| format!("Lock：{e}"))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = buf.Unlock();
            buf.SetCurrentLength(data.len() as u32).map_err(|e| format!("SetCurrentLength：{e}"))?;
            let s = MFCreateSample().map_err(|e| format!("MFCreateSample：{e}"))?;
            s.AddBuffer(&buf).map_err(|e| format!("AddBuffer：{e}"))?;
            let t100 = ts.saturating_duration_since(self.base).as_nanos() as i64 / 100;
            let _ = s.SetSampleTime(t100);
            let _ = s.SetSampleDuration(10_000_000 / self.cfg.fps.max(1) as i64);
            Ok(s)
        }
    }

    fn drain(&mut self) -> Result<(), String> {
        loop {
            let out_sample = if self.provides_samples {
                None
            } else {
                // SAFETY: 新建输出缓冲区
                unsafe {
                    let b = MFCreateMemoryBuffer(self.out_size).map_err(|e| format!("MFCreateMemoryBuffer：{e}"))?;
                    let s = MFCreateSample().map_err(|e| format!("MFCreateSample：{e}"))?;
                    s.AddBuffer(&b).map_err(|e| format!("AddBuffer：{e}"))?;
                    Some(s)
                }
            };
            let mut odb = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY: odb 里的 sample / events 由我们负责释放（ManuallyDrop::take）
            let r = unsafe { self.t.ProcessOutput(0, &mut odb, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut odb[0].pSample) };
            drop(unsafe { ManuallyDrop::take(&mut odb[0].pEvents) });
            match r {
                Ok(()) => {
                    if let Some(s) = sample {
                        self.emit(&s)?;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // 输出格式变化：重新选输出类型
                    // SAFETY: 标准 MF 调用
                    unsafe {
                        let m = self.t.GetOutputAvailableType(0, 0).map_err(|e| format!("GetOutputAvailableType：{e}"))?;
                        self.t.SetOutputType(0, &m, 0).map_err(|e| format!("SetOutputType：{e}"))?;
                        self.seq_header = Self::sequence_header(&self.t);
                        if let Ok(info) = self.t.GetOutputStreamInfo(0) {
                            self.provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                            self.out_size = info.cbSize.max(self.out_size);
                        }
                    }
                }
                Err(e) => return Err(format!("ProcessOutput：{e}")),
            }
        }
    }

    fn emit(&mut self, s: &IMFSample) -> Result<(), String> {
        // SAFETY: 读输出样本的连续缓冲区；Lock/Unlock 配对
        unsafe {
            let b = s.ConvertToContiguousBuffer().map_err(|e| format!("ConvertToContiguousBuffer：{e}"))?;
            let mut p = std::ptr::null_mut();
            let mut len = 0u32;
            b.Lock(&mut p, None, Some(&mut len)).map_err(|e| format!("Lock：{e}"))?;
            self.buf.clear();
            self.buf.extend_from_slice(std::slice::from_raw_parts(p, len as usize));
            let _ = b.Unlock();
            let t100 = s.GetSampleTime().unwrap_or(0).max(0) as u64;
            let ts = self.base + Duration::from_nanos(t100 * 100);
            let types = nal_types(&self.buf);
            let key = types.contains(&5);
            let mut data = Vec::with_capacity(self.buf.len() + self.seq_header.len() + 8);
            if key && !types.contains(&7) && !self.seq_header.is_empty() {
                if !self.seq_header.starts_with(&START_CODE) && !self.seq_header.starts_with(&[0, 0, 1]) {
                    data.extend_from_slice(&START_CODE);
                }
                data.extend_from_slice(&self.seq_header);
            }
            data.extend_from_slice(&self.buf);
            (self.sink)(EncodedFrame { data, key, ts, width: self.cfg.width, height: self.cfg.height });
        }
        Ok(())
    }
}

impl Encoder for MfEncoder {
    fn encode(&mut self, frame: &Frame, force_idr: bool) -> Result<(), String> {
        if frame.width != self.cfg.width || frame.height != self.cfg.height {
            let cfg = EncoderConfig { width: frame.width, height: frame.height, ..self.cfg };
            *self = Self::build(cfg, self.sink.clone(), self.base)?;
            log::info!("[encoder] 分辨率变化，重建 MF 编码器 {}x{}", frame.width, frame.height);
        }
        let FrameData::Nv12(d) = &frame.data;
        if force_idr {
            if let Some(c) = self.codec.as_ref() {
                // SAFETY: 设置编码参数
                let _ = unsafe { c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) };
            }
        }
        let s = self.make_sample(d, frame.ts)?;
        // SAFETY: 同步 MFT：ProcessInput 后把输出取干净
        match unsafe { self.t.ProcessInput(0, &s, 0) } {
            Ok(()) => {}
            Err(e) => {
                // 输入满了：先取输出再试一次
                self.drain()?;
                unsafe { self.t.ProcessInput(0, &s, 0) }.map_err(|_| format!("ProcessInput：{e}"))?;
            }
        }
        self.drain()
    }

    fn set_rate(&mut self, bitrate: u32, fps: u32) {
        self.cfg.bitrate = bitrate;
        if let Some(c) = self.codec.as_ref() {
            // SAFETY: 设置编码参数
            let _ = unsafe { c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate)) };
        }
        // 帧率写在媒体类型里，运行中不改（实际帧率由抓屏决定）
        self.cfg.fps = fps;
    }

    fn config(&self) -> EncoderConfig {
        self.cfg
    }

    fn name(&self) -> String {
        self.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn encodes_fake_screen_if_available() {
        // Windows Server（CI）上可能没装媒体基础：编码器不可用时只打印原因
        let got: Arc<Mutex<Vec<EncodedFrame>>> = Arc::default();
        let g = got.clone();
        let sink: EncodedSink = Arc::new(move |f| g.lock().unwrap().push(f));
        let mut enc = match MfEncoder::new(EncoderConfig { width: 1280, height: 720, bitrate: 2_000_000, fps: 30 }, sink) {
            Ok(e) => e,
            Err(e) => {
                println!("MF 编码器不可用：{e}");
                return;
            }
        };
        let frames: Arc<Mutex<Vec<Frame>>> = Arc::default();
        let f2 = frames.clone();
        let fake = crate::fake::FakeScreen::start(
            &crate::fake::fake_display(),
            crate::CaptureParams { max_width: 0, fps: 30 },
            Arc::new(move |f| f2.lock().unwrap().push(f)),
        );
        let t = Instant::now();
        while frames.lock().unwrap().len() < 15 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(fake);
        let fs: Vec<Frame> = frames.lock().unwrap().drain(..).collect();
        for (i, f) in fs.iter().enumerate() {
            enc.encode(f, i == 0 || i == 10).unwrap();
        }
        let out = got.lock().unwrap();
        println!("{}：输入 {} 帧，输出 {} 帧", enc.name(), fs.len(), out.len());
        assert!(!out.is_empty());
        assert!(out[0].key, "第一帧应为 IDR");
        assert!(nal_types(&out[0].data).contains(&7), "IDR 前应有 SPS");
        assert!(out.iter().filter(|f| f.key).count() >= 2, "请求的第二个 IDR");
    }
}
