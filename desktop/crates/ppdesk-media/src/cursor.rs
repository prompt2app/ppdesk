//! 把光标画进 BGRA 画面（Windows DXGI 抓屏不带光标，要按 DXGI_OUTDUPL_POINTER_SHAPE_INFO 自己合成）。
//! 三种形状与 DXGI 定义相同：单色（AND/XOR 两张 1bpp 掩码上下叠放）、彩色（BGRA 预乘前的 alpha 混合）、
//! 带掩码彩色（alpha 字节为 0 时替换、0xFF 时与底色异或）。纯函数，便于在任何平台上单测。

pub const SHAPE_MONOCHROME: u32 = 1;
pub const SHAPE_COLOR: u32 = 2;
pub const SHAPE_MASKED_COLOR: u32 = 4;

#[derive(Clone, Debug, Default)]
pub struct CursorShape {
    pub kind: u32,
    /// 像素宽高（单色形状的 height 是一半缓冲区高度）
    pub width: u32,
    pub height: u32,
    /// 每行字节数
    pub pitch: u32,
    pub data: Vec<u8>,
}

/// 在 (x, y)（形状左上角，画面像素坐标）把光标画进 dst
pub fn draw(dst: &mut [u8], stride: usize, w: usize, h: usize, shape: &CursorShape, x: i32, y: i32) {
    let sw = shape.width as i32;
    let sh = shape.height as i32;
    let pitch = shape.pitch as usize;
    for cy in 0..sh {
        let ty = y + cy;
        if ty < 0 || ty >= h as i32 {
            continue;
        }
        for cx in 0..sw {
            let tx = x + cx;
            if tx < 0 || tx >= w as i32 {
                continue;
            }
            let o = ty as usize * stride + tx as usize * 4;
            if o + 3 >= dst.len() {
                continue;
            }
            match shape.kind {
                SHAPE_MONOCHROME => {
                    let byte = cx as usize / 8;
                    let bit = 0x80u8 >> (cx % 8);
                    let and_i = cy as usize * pitch + byte;
                    let xor_i = (cy + sh) as usize * pitch + byte;
                    let (Some(a), Some(xo)) = (shape.data.get(and_i), shape.data.get(xor_i)) else { continue };
                    let and = if a & bit != 0 { 0xFF } else { 0 };
                    let xor = if xo & bit != 0 { 0xFF } else { 0 };
                    for c in 0..3 {
                        dst[o + c] = (dst[o + c] & and) ^ xor;
                    }
                }
                SHAPE_COLOR => {
                    let si = cy as usize * pitch + cx as usize * 4;
                    let Some(p) = shape.data.get(si..si + 4) else { continue };
                    let a = p[3] as u32;
                    for c in 0..3 {
                        dst[o + c] = ((p[c] as u32 * a + dst[o + c] as u32 * (255 - a) + 127) / 255) as u8;
                    }
                }
                SHAPE_MASKED_COLOR => {
                    let si = cy as usize * pitch + cx as usize * 4;
                    let Some(p) = shape.data.get(si..si + 4) else { continue };
                    if p[3] == 0 {
                        dst[o..o + 3].copy_from_slice(&p[..3]);
                    } else {
                        for c in 0..3 {
                            dst[o + c] ^= p[c];
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(buf: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
        let o = (y * w + x) * 4;
        [buf[o], buf[o + 1], buf[o + 2]]
    }

    #[test]
    fn color_blend_and_clip() {
        let (w, h) = (4usize, 4usize);
        let mut dst = vec![100u8; w * h * 4];
        // 2×2：不透明红、全透明、半透明白、不透明黑
        let data = vec![0, 0, 255, 255, 9, 9, 9, 0, 255, 255, 255, 128, 0, 0, 0, 255];
        let s = CursorShape { kind: SHAPE_COLOR, width: 2, height: 2, pitch: 8, data };
        draw(&mut dst, w * 4, w, h, &s, 3, 3); // 只有左上角那个像素落在画面里
        assert_eq!(px(&dst, w, 3, 3), [0, 0, 255]);
        draw(&mut dst, w * 4, w, h, &s, 0, 0);
        assert_eq!(px(&dst, w, 0, 0), [0, 0, 255]);
        assert_eq!(px(&dst, w, 1, 0), [100, 100, 100]);
        assert_eq!(px(&dst, w, 0, 1), [178, 178, 178]);
        assert_eq!(px(&dst, w, 1, 1), [0, 0, 0]);
        draw(&mut dst, w * 4, w, h, &s, -5, -5); // 完全在外面不越界
    }

    #[test]
    fn monochrome_and_masked() {
        let (w, h) = (8usize, 1usize);
        let mut dst = vec![0x40u8; w * h * 4];
        // 宽 4 高 1：AND 掩码 1100、XOR 掩码 1010 → 像素：保留+异或、保留、清零+异或(白)、清零(黑)
        let s = CursorShape { kind: SHAPE_MONOCHROME, width: 4, height: 1, pitch: 1, data: vec![0b1100_0000, 0b1010_0000] };
        draw(&mut dst, w * 4, w, h, &s, 0, 0);
        assert_eq!(px(&dst, w, 0, 0), [0xBF, 0xBF, 0xBF]);
        assert_eq!(px(&dst, w, 1, 0), [0x40, 0x40, 0x40]);
        assert_eq!(px(&dst, w, 2, 0), [0xFF, 0xFF, 0xFF]);
        assert_eq!(px(&dst, w, 3, 0), [0, 0, 0]);
        let m = CursorShape { kind: SHAPE_MASKED_COLOR, width: 2, height: 1, pitch: 8, data: vec![1, 2, 3, 0, 0xFF, 0, 0x0F, 0xFF] };
        draw(&mut dst, w * 4, w, h, &m, 4, 0);
        assert_eq!(px(&dst, w, 4, 0), [1, 2, 3]);
        assert_eq!(px(&dst, w, 5, 0), [0xBF, 0x40, 0x4F]);
    }
}
