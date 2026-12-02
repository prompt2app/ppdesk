//! NV12（BT.709 limited range）缓冲区的小工具：颜色换算、画矩形、BGRA→NV12（CPU 路径）。
//! 与编码器写进 VUI 的色彩参数一致（VT/MF 都设成 BT.709）。

/// sRGB 8 位 → BT.709 limited 的 (Y, Cb, Cr)
pub fn rgb_to_yuv(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (r, g, b) = (r as f32, g as f32, b as f32);
    let y = 16.0 + (0.2126 * r + 0.7152 * g + 0.0722 * b) * 219.0 / 255.0;
    let cb = 128.0 + (-0.114_572 * r - 0.385_428 * g + 0.5 * b) * 224.0 / 255.0;
    let cr = 128.0 + (0.5 * r - 0.454_153 * g - 0.045_847 * b) * 224.0 / 255.0;
    let c = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (c(y), c(cb), c(cr))
}

/// 可写的 NV12 画布（Y 平面后紧跟 UV 平面，无行填充）
pub struct Canvas<'a> {
    pub buf: &'a mut [u8],
    pub width: usize,
    pub height: usize,
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut [u8], width: usize, height: usize) -> Canvas<'a> {
        assert!(width.is_multiple_of(2) && height.is_multiple_of(2) && buf.len() >= width * height * 3 / 2);
        Canvas { buf, width, height }
    }

    /// 填充矩形（坐标会被裁剪到画布内；色度按 2×2 块写，x/y 向下取偶）
    pub fn fill_rect(&mut self, x: i64, y: i64, w: i64, h: i64, rgb: (u8, u8, u8)) {
        let (yv, u, v) = rgb_to_yuv(rgb.0, rgb.1, rgb.2);
        let x0 = x.clamp(0, self.width as i64) as usize;
        let y0 = y.clamp(0, self.height as i64) as usize;
        let x1 = (x + w).clamp(0, self.width as i64) as usize;
        let y1 = (y + h).clamp(0, self.height as i64) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for row in y0..y1 {
            self.buf[row * self.width + x0..row * self.width + x1].fill(yv);
        }
        let uv = self.width * self.height;
        let (cx0, cx1) = (x0 / 2, x1.div_ceil(2));
        for crow in y0 / 2..y1.div_ceil(2) {
            let base = uv + crow * self.width;
            for cx in cx0..cx1 {
                self.buf[base + cx * 2] = u;
                self.buf[base + cx * 2 + 1] = v;
            }
        }
    }

    pub fn luma(&self, x: usize, y: usize) -> u8 {
        self.buf[y * self.width + x]
    }
}

/// BGRA → NV12（BT.709 limited），输出尺寸与输入相同（宽高须为偶数）。CPU 路径（GDI / DXGI 回读）用。
pub fn bgra_to_nv12(src: &[u8], stride: usize, width: usize, height: usize, out: &mut Vec<u8>) {
    let w = width & !1;
    let h = height & !1;
    out.clear();
    out.resize(w * h * 3 / 2, 0);
    let (ys, uvs) = out.split_at_mut(w * h);
    // 定点系数（×256）
    const YR: i32 = 47; // 0.2126*219/255*256
    const YG: i32 = 157; // 0.7152*219/255*256
    const YB: i32 = 16; // 0.0722*219/255*256
    for row in 0..h {
        let s = &src[row * stride..row * stride + w * 4];
        let d = &mut ys[row * w..row * w + w];
        for (x, px) in d.iter_mut().enumerate() {
            let b = s[x * 4] as i32;
            let g = s[x * 4 + 1] as i32;
            let r = s[x * 4 + 2] as i32;
            *px = (((YR * r + YG * g + YB * b + 128) >> 8) + 16).clamp(0, 255) as u8;
        }
    }
    for crow in 0..h / 2 {
        for cx in 0..w / 2 {
            let mut r = 0i32;
            let mut g = 0i32;
            let mut b = 0i32;
            for dy in 0..2 {
                let o = (crow * 2 + dy) * stride + cx * 8;
                for dx in 0..2 {
                    b += src[o + dx * 4] as i32;
                    g += src[o + dx * 4 + 1] as i32;
                    r += src[o + dx * 4 + 2] as i32;
                }
            }
            // 平均后算色度：Cb = 128 + (-0.1146R - 0.3854G + 0.5B)·224/255，Cr 同理（×256 定点）
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let cb = 128 + ((-26 * r - 86 * g + 112 * b + 128) >> 8);
            let cr = 128 + ((112 * r - 102 * g - 10 * b + 128) >> 8);
            uvs[crow * w + cx * 2] = cb.clamp(0, 255) as u8;
            uvs[crow * w + cx * 2 + 1] = cr.clamp(0, 255) as u8;
        }
    }
}

/// BGRA 区域平均缩小（Windows 抓屏按画质档位限宽用）：每个目标像素取源图对应方框的平均，最多取 4×4 个采样点。
/// 输出 BGRA，行宽 `dw * 4`。
pub fn downscale_bgra(src: &[u8], stride: usize, sw: usize, sh: usize, dw: usize, dh: usize, out: &mut Vec<u8>) {
    out.clear();
    out.resize(dw * dh * 4, 0);
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return;
    }
    let ranges = |s: usize, d: usize| -> Vec<(usize, usize)> {
        (0..d)
            .map(|i| {
                let a = i * s / d;
                let b = ((i + 1) * s / d).max(a + 1).min(s);
                (a, b)
            })
            .collect()
    };
    let xr = ranges(sw, dw);
    let yr = ranges(sh, dh);
    let samples = |a: usize, b: usize| -> [usize; 4] {
        let n = b - a;
        if n <= 4 {
            [a, a + 1.min(n - 1), a + 2.min(n - 1), a + 3.min(n - 1)]
        } else {
            [a, a + n / 4, a + n / 2, a + 3 * n / 4]
        }
    };
    for (dy, &(y0, y1)) in yr.iter().enumerate() {
        let ys = samples(y0, y1);
        let ny = (y1 - y0).min(4);
        for (dx, &(x0, x1)) in xr.iter().enumerate() {
            let xs = samples(x0, x1);
            let nx = (x1 - x0).min(4);
            let mut acc = [0u32; 4];
            for &y in &ys[..ny] {
                let row = &src[y * stride..];
                for &x in &xs[..nx] {
                    let p = &row[x * 4..x * 4 + 4];
                    for c in 0..4 {
                        acc[c] += p[c] as u32;
                    }
                }
            }
            let n = (nx * ny) as u32;
            let o = (dy * dw + dx) * 4;
            for c in 0..4 {
                out[o + c] = ((acc[c] + n / 2) / n) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_colors() {
        assert_eq!(rgb_to_yuv(0, 0, 0), (16, 128, 128));
        assert_eq!(rgb_to_yuv(255, 255, 255), (235, 128, 128));
        let (y, cb, cr) = rgb_to_yuv(255, 0, 0);
        assert_eq!(y, 63);
        assert!((cb as i32 - 102).abs() <= 1 && (cr as i32 - 240).abs() <= 1, "{cb} {cr}");
    }

    #[test]
    fn bgra_matches_float_formula() {
        let (w, h) = (4usize, 2usize);
        let mut src = vec![];
        let colors = [(255u8, 0u8, 0u8), (0, 255, 0), (0, 0, 255), (200, 100, 50)];
        for _ in 0..h {
            for x in 0..w {
                let (r, g, b) = colors[x / 2 * 2 % 4];
                src.extend_from_slice(&[b, g, r, 255]);
            }
        }
        let mut out = vec![];
        bgra_to_nv12(&src, w * 4, w, h, &mut out);
        assert_eq!(out.len(), w * h * 3 / 2);
        for x in 0..w {
            let (r, g, b) = colors[x / 2 * 2 % 4];
            let (y, cb, cr) = rgb_to_yuv(r, g, b);
            assert!((out[x] as i32 - y as i32).abs() <= 1, "Y x={x}: {} vs {y}", out[x]);
            let c = x / 2;
            assert!((out[w * h + c * 2] as i32 - cb as i32).abs() <= 2);
            assert!((out[w * h + c * 2 + 1] as i32 - cr as i32).abs() <= 2);
        }
    }

    #[test]
    fn downscale_averages_boxes() {
        // 4×2 → 2×1：每个目标像素是 2×2 方框的平均
        let mut src = vec![0u8; 4 * 2 * 4];
        for (i, v) in [0u8, 100, 200, 50, 0, 100, 200, 50].iter().enumerate() {
            let (x, y) = (i % 4, i / 4);
            src[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4].copy_from_slice(&[*v, *v, *v, 255]);
        }
        let mut out = vec![];
        downscale_bgra(&src, 16, 4, 2, 2, 1, &mut out);
        assert_eq!(out, vec![50, 50, 50, 255, 125, 125, 125, 255]);
        // 同尺寸原样复制，行填充被去掉
        let mut padded = vec![9u8; 3 * 8];
        padded[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        downscale_bgra(&padded, 8, 2, 1, 2, 1, &mut out);
        assert_eq!(out, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        // 大比例缩小（3840 → 1280）不越界
        let big = vec![128u8; 3840 * 4 * 6];
        downscale_bgra(&big, 3840 * 4, 3840, 6, 1280, 2, &mut out);
        assert!(out.iter().all(|v| *v == 128));
    }

    #[test]
    fn fill_rect_clips() {
        let mut buf = vec![0u8; 8 * 4 * 3 / 2];
        let mut c = Canvas::new(&mut buf, 8, 4);
        c.fill_rect(-2, -2, 4, 4, (255, 255, 255));
        assert_eq!(c.luma(0, 0), 235);
        assert_eq!(c.luma(1, 1), 235);
        assert_eq!(c.luma(2, 2), 0);
        c.fill_rect(6, 2, 10, 10, (0, 0, 0));
        assert_eq!(c.luma(7, 3), 16);
    }
}
