//! VP8 软件解码（libvpx，BSD-3 + Google VP8 专利免费授权，与 AGPL-3.0-only 兼容；SPEC-RS §18.12）。
//! 只手写 5 个函数的绑定，不引入 bindgen；结构体布局按 libvpx 1.x 的 vpx_codec.h / vpx_image.h（ABI 版本见 [`DECODER_ABI_VERSION`]）。
//! 没链接 libvpx 的构建（build.rs 没找到库）里 [`available`] 返回 false，answer 只接受 H.264。

use crate::decode::{ColorInfo, DecodedFrame, Decoder, Planes};

#[cfg(ppdesk_vpx)]
mod ffi {
    use std::ffi::{c_char, c_int, c_long, c_uint, c_void};

    /// VPX_IMAGE_ABI_VERSION 5 → VPX_CODEC_ABI_VERSION 9 → VPX_DECODER_ABI_VERSION 12
    pub const DECODER_ABI_VERSION: c_int = 12;
    pub const VPX_IMG_FMT_I420: c_int = 0x102;

    #[repr(C)]
    pub struct CodecCtx {
        pub name: *const c_char,
        pub iface: *const c_void,
        pub err: c_int,
        pub err_detail: *const c_char,
        pub init_flags: c_long,
        pub config: *const c_void,
        pub priv_: *mut c_void,
    }

    #[repr(C)]
    pub struct DecCfg {
        pub threads: c_uint,
        pub w: c_uint,
        pub h: c_uint,
    }

    #[repr(C)]
    pub struct Image {
        pub fmt: c_int,
        pub cs: c_int,
        pub range: c_int,
        pub w: c_uint,
        pub h: c_uint,
        pub bit_depth: c_uint,
        pub d_w: c_uint,
        pub d_h: c_uint,
        pub r_w: c_uint,
        pub r_h: c_uint,
        pub x_chroma_shift: c_uint,
        pub y_chroma_shift: c_uint,
        pub planes: [*mut u8; 4],
        pub stride: [c_int; 4],
        pub bps: c_int,
        pub user_priv: *mut c_void,
        pub img_data: *mut u8,
        pub img_data_owner: c_int,
        pub self_allocd: c_int,
        pub fb_priv: *mut c_void,
    }

    extern "C" {
        pub fn vpx_codec_vp8_dx() -> *const c_void;
        pub fn vpx_codec_dec_init_ver(ctx: *mut CodecCtx, iface: *const c_void, cfg: *const DecCfg, flags: c_long, ver: c_int) -> c_int;
        pub fn vpx_codec_decode(ctx: *mut CodecCtx, data: *const u8, data_sz: c_uint, user_priv: *mut c_void, deadline: c_long) -> c_int;
        pub fn vpx_codec_get_frame(ctx: *mut CodecCtx, iter: *mut *const c_void) -> *const Image;
        pub fn vpx_codec_destroy(ctx: *mut CodecCtx) -> c_int;
    }
}

/// 本构建是否带 VP8 解码
pub fn available() -> bool {
    cfg!(ppdesk_vpx)
}

pub struct VpxDecoder {
    #[cfg(ppdesk_vpx)]
    ctx: Box<ffi::CodecCtx>,
}

// SAFETY: libvpx 解码上下文只在持有 &mut self 的视频线程里使用
unsafe impl Send for VpxDecoder {}

impl VpxDecoder {
    #[cfg(ppdesk_vpx)]
    pub fn new() -> Result<VpxDecoder, String> {
        let mut ctx = Box::new(ffi::CodecCtx {
            name: std::ptr::null(),
            iface: std::ptr::null(),
            err: 0,
            err_detail: std::ptr::null(),
            init_flags: 0,
            config: std::ptr::null(),
            priv_: std::ptr::null_mut(),
        });
        // 单线程：单 token 分区的 VP8 码流多线程没有收益（§18.12 实验 1）
        let cfg = ffi::DecCfg { threads: 1, w: 0, h: 0 };
        // SAFETY: ctx、cfg 有效；iface 由 libvpx 返回的静态对象
        let r = unsafe { ffi::vpx_codec_dec_init_ver(&mut *ctx, ffi::vpx_codec_vp8_dx(), &cfg, 0, ffi::DECODER_ABI_VERSION) };
        if r != 0 {
            return Err(format!("vpx_codec_dec_init 失败 {r}"));
        }
        Ok(VpxDecoder { ctx })
    }

    #[cfg(not(ppdesk_vpx))]
    pub fn new() -> Result<VpxDecoder, String> {
        Err("本构建没有链接 libvpx（VP8 解码不可用）".into())
    }
}

#[cfg(ppdesk_vpx)]
impl Drop for VpxDecoder {
    fn drop(&mut self) {
        // SAFETY: ctx 已成功初始化
        unsafe {
            ffi::vpx_codec_destroy(&mut *self.ctx);
        }
    }
}

impl Decoder for VpxDecoder {
    #[cfg(ppdesk_vpx)]
    fn decode(&mut self, data: &[u8], key: bool) -> Result<Option<DecodedFrame>, String> {
        // SAFETY: data 在调用期间有效；取到的图像在下一次 decode 之前有效，这里立即拷出
        unsafe {
            let r = ffi::vpx_codec_decode(&mut *self.ctx, data.as_ptr(), data.len() as u32, std::ptr::null_mut(), 0);
            if r != 0 {
                return Err(format!("vpx_codec_decode 失败 {r}"));
            }
            let mut iter: *const std::ffi::c_void = std::ptr::null();
            let mut last = None;
            loop {
                let img = ffi::vpx_codec_get_frame(&mut *self.ctx, &mut iter);
                if img.is_null() {
                    break;
                }
                last = Some(img);
            }
            let Some(img) = last else { return Ok(None) };
            let img = &*img;
            if img.fmt != ffi::VPX_IMG_FMT_I420 || img.d_w == 0 || img.d_h == 0 {
                return Err(format!("不支持的 VP8 输出格式 {:#x}", img.fmt));
            }
            let (w, h) = (img.d_w as usize, img.d_h as usize);
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            // 每个平面拷一次（不先清零；行宽等于 stride 时整块拷贝）。尺寸已由管线按帧头检查过（≤ 8192×4352）
            let copy = |plane: usize, pw: usize, ph: usize| -> Vec<u8> {
                let stride = img.stride[plane].max(0) as usize;
                let src = img.planes[plane];
                if src.is_null() || stride < pw {
                    return vec![0u8; pw * ph];
                }
                let mut out = Vec::with_capacity(pw * ph);
                if stride == pw {
                    out.extend_from_slice(std::slice::from_raw_parts(src, pw * ph));
                } else {
                    for r in 0..ph {
                        out.extend_from_slice(std::slice::from_raw_parts(src.add(r * stride), pw));
                    }
                }
                out
            };
            Ok(Some(DecodedFrame {
                width: w as u32,
                height: h as u32,
                planes: Planes::I420 { y: copy(0, w, h), u: copy(1, cw, ch), v: copy(2, cw, ch) },
                color: ColorInfo::VP8,
                key,
            }))
        }
    }

    #[cfg(not(ppdesk_vpx))]
    fn decode(&mut self, _data: &[u8], _key: bool) -> Result<Option<DecodedFrame>, String> {
        let _ = (ColorInfo::VP8, std::mem::size_of::<Planes>());
        Err("VP8 解码不可用".into())
    }

    fn name(&self) -> String {
        "libvpx".into()
    }
}

#[cfg(all(test, ppdesk_vpx))]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_and_inits() {
        let mut d = VpxDecoder::new().expect("libvpx 初始化");
        assert!(d.decode(&[0x00, 0x01, 0x02], true).is_err() || d.decode(&[0x00, 0x01, 0x02], true).unwrap().is_none());
    }
}
