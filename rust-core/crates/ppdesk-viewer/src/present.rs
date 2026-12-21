//! 呈现布局与接口（SPEC-RS §18.8）：页面报告 `#video` 元素的位置（CSS 像素），Rust 在其中按 object-fit: contain 摆放画面，
//! 再与可绘制区域求交、相应裁剪纹理坐标（不让视口越界）。原始大小模式下画面与像素一一对应时用最近邻采样。

use crate::decode::{ColorInfo, DecodedFrame};
use serde_json::Value;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// 页面报告的布局（CSS 像素）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    /// `#video` 的 getBoundingClientRect（相对视口，原始大小模式下可能超出视口）
    pub video: Rect,
    pub view_w: f32,
    pub view_h: f32,
    pub dpr: f32,
    /// 页面处于出画面状态（state-streaming）
    pub visible: bool,
    /// 原始大小模式（1:1）
    pub original: bool,
}

fn num(v: &Value, k: &str) -> Option<f32> {
    v.get(k)?.as_f64().filter(|x| x.is_finite()).map(|x| x as f32)
}

impl Layout {
    pub fn from_json(v: &Value) -> Option<Layout> {
        let r = Layout {
            video: Rect { x: num(v, "x")?, y: num(v, "y")?, w: num(v, "w")?.max(0.0), h: num(v, "h")?.max(0.0) },
            view_w: num(v, "vw")?.clamp(1.0, 32768.0),
            view_h: num(v, "vh")?.clamp(1.0, 32768.0),
            dpr: num(v, "dpr").unwrap_or(1.0).clamp(0.5, 8.0),
            visible: v.get("visible").and_then(Value::as_bool).unwrap_or(true),
            original: v.get("original").and_then(Value::as_bool).unwrap_or(false),
        };
        Some(r)
    }

    pub fn geometry(&self) -> Geometry {
        let d = self.dpr;
        Geometry {
            drawable_w: (self.view_w * d).round().clamp(1.0, 16384.0) as u32,
            drawable_h: (self.view_h * d).round().clamp(1.0, 16384.0) as u32,
            video: Rect { x: self.video.x * d, y: self.video.y * d, w: self.video.w * d, h: self.video.h * d },
            visible: self.visible,
            original: self.original,
        }
    }
}

/// 呈现用的几何（可绘制区域像素）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Geometry {
    pub drawable_w: u32,
    pub drawable_h: u32,
    pub video: Rect,
    pub visible: bool,
    pub original: bool,
}

/// 一帧画面落在哪里：视口（像素，已裁到可绘制区域内）和对应的纹理子区域（0–1）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub viewport: Rect,
    pub uv: Rect,
    pub pixel_exact: bool,
}

impl Geometry {
    pub fn place(&self, fw: u32, fh: u32) -> Option<Placement> {
        let v = self.video;
        if !self.visible || fw == 0 || fh == 0 || v.w < 1.0 || v.h < 1.0 {
            return None;
        }
        let (fwf, fhf) = (fw as f32, fh as f32);
        let s = (v.w / fwf).min(v.h / fhf);
        let (cw, ch) = (fwf * s, fhf * s);
        let pixel_exact = self.original && (cw - fwf).abs() < 1.5 && (ch - fhf).abs() < 1.5;
        let (cw, ch) = if pixel_exact { (fwf, fhf) } else { (cw, ch) };
        let mut cx = v.x + (v.w - cw) / 2.0;
        let mut cy = v.y + (v.h - ch) / 2.0;
        if pixel_exact {
            cx = cx.round();
            cy = cy.round();
        }
        let (dw, dh) = (self.drawable_w as f32, self.drawable_h as f32);
        let (x0, y0) = (cx.max(0.0), cy.max(0.0));
        let (x1, y1) = ((cx + cw).min(dw), (cy + ch).min(dh));
        if x1 - x0 < 0.5 || y1 - y0 < 0.5 {
            return None;
        }
        Some(Placement {
            viewport: Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 },
            uv: Rect { x: (x0 - cx) / cw, y: (y0 - cy) / ch, w: (x1 - x0) / cw, h: (y1 - y0) / ch },
            pixel_exact,
        })
    }
}

/// YUV → RGB 的三行系数（mac 与 Windows 的着色器共用）：每个分量 = dot(行, (y, cb, cr, 1))，输入是 0–1 的归一化值
pub fn color_rows(c: ColorInfo) -> [[f32; 4]; 3] {
    let (kr, kb) = if c.bt709 { (0.2126f32, 0.0722f32) } else { (0.299f32, 0.114f32) };
    let kg = 1.0 - kr - kb;
    let r_cr = 2.0 * (1.0 - kr);
    let b_cb = 2.0 * (1.0 - kb);
    let g_cb = -b_cb * kb / kg;
    let g_cr = -r_cr * kr / kg;
    let (ys, yo, cs) = if c.full_range { (1.0f32, 0.0f32, 1.0f32) } else { (255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0) };
    let co = 128.0 / 255.0;
    // 每个分量：ys*(y - yo) + a*cs*(cb - co) + b*cs*(cr - co)
    let row = |a: f32, b: f32| [ys, a * cs, b * cs, -ys * yo - a * cs * co - b * cs * co];
    [row(0.0, r_cr), row(g_cb, g_cr), row(b_cb, 0.0)]
}

/// 上屏回调：参数是画面显示到屏幕上的时刻，以及这个时刻是不是「退而求其次」的估计
/// （false：mac 的 presentedTime、Windows 按 DWM 合成节拍推出的下一次垂直同步——与 WebView 的 rVFC expectedDisplayTime 同义；
/// true：机器不报告上屏时刻时用的命令缓冲完成 / 可等待对象置位时刻，比真正显示早，统计时单独标记）
pub type PresentDone = Box<dyn Fn(Instant, bool) + Send + Sync>;

pub trait Presenter: Send {
    /// 呈现前的准备：拿可绘制对象（mac nextDrawable）/ 等交换链可以再收一帧（Windows 可等待对象），可能阻塞到下一个刷新周期。
    /// 管线**先准备好再去槽里取最新帧**，等待期间到达的新帧这一轮就能画上，不会画等待前取出的旧帧。
    /// 返回 false 表示这次拿不到（窗口不可见、最小化、超时），帧留在槽里，之后再试
    fn prepare(&mut self, _geom: &Geometry) -> Result<bool, String> {
        Ok(true)
    }

    /// 画一帧（frame 为 None 时只清成黑色）；返回 false 表示这次没拿到可绘制对象（窗口不可见等）
    fn present(&mut self, frame: Option<&DecodedFrame>, geom: &Geometry, done: PresentDone) -> Result<bool, String>;

    /// 诊断数据（进统计的 ppdeskNative.presentDiag）
    fn diag(&self) -> Value {
        Value::Null
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom(vx: f32, vy: f32, vw: f32, vh: f32, dw: u32, dh: u32, original: bool) -> Geometry {
        Geometry { drawable_w: dw, drawable_h: dh, video: Rect { x: vx, y: vy, w: vw, h: vh }, visible: true, original }
    }

    #[test]
    fn contain_letterbox() {
        // 1280×720 放进 1000×1000：上下留黑边
        let p = geom(0.0, 0.0, 1000.0, 1000.0, 1000, 1000, false).place(1280, 720).unwrap();
        assert_eq!(p.viewport.x, 0.0);
        assert!((p.viewport.h - 562.5).abs() < 0.01);
        assert!((p.viewport.y - 218.75).abs() < 0.01);
        assert_eq!(p.uv, Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 });
        assert!(!p.pixel_exact);
    }

    #[test]
    fn original_scrolled_clips_uv() {
        // 原始大小 1920×1080，可绘制 1000×800，页面滚动了 (-500, -100)
        let p = geom(-500.0, -100.0, 1920.0, 1080.0, 1000, 800, true).place(1920, 1080).unwrap();
        assert!(p.pixel_exact);
        assert_eq!(p.viewport, Rect { x: 0.0, y: 0.0, w: 1000.0, h: 800.0 });
        assert!((p.uv.x - 500.0 / 1920.0).abs() < 1e-6);
        assert!((p.uv.y - 100.0 / 1080.0).abs() < 1e-6);
        assert!((p.uv.w - 1000.0 / 1920.0).abs() < 1e-6);
    }

    #[test]
    fn hidden_or_offscreen() {
        let mut g = geom(0.0, 0.0, 100.0, 100.0, 100, 100, false);
        g.visible = false;
        assert!(g.place(100, 100).is_none());
        assert!(geom(200.0, 0.0, 100.0, 100.0, 100, 100, false).place(100, 100).is_none());
        assert!(geom(0.0, 0.0, 100.0, 100.0, 100, 100, false).place(0, 100).is_none());
    }

    #[test]
    fn color_rows_white_black_limited() {
        let apply = |c: ColorInfo, y: f32, cb: f32, cr: f32| -> [f32; 3] {
            let rows = color_rows(c);
            let v = [y, cb, cr, 1.0];
            rows.map(|r| r.iter().zip(v.iter()).map(|(a, b)| a * b).sum::<f32>())
        };
        for c in [ColorInfo::VP8, ColorInfo { bt709: true, full_range: false }] {
            let w = apply(c, 235.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
            let k = apply(c, 16.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
            for i in 0..3 {
                assert!((w[i] - 1.0).abs() < 0.01, "白 {w:?}");
                assert!(k[i].abs() < 0.01, "黑 {k:?}");
            }
        }
        // BT.709 limited 的纯红（R=1, G=B=0）：Y=63, Cb=102, Cr=240
        let r = apply(ColorInfo { bt709: true, full_range: false }, 63.0 / 255.0, 102.0 / 255.0, 240.0 / 255.0);
        assert!((r[0] - 1.0).abs() < 0.02 && r[1].abs() < 0.02 && r[2].abs() < 0.02, "红 {r:?}");
    }

    #[test]
    fn layout_json_scales_by_dpr() {
        let l =
            Layout::from_json(&serde_json::json!({"x": 0, "y": 10, "w": 800, "h": 450, "vw": 800, "vh": 600, "dpr": 2, "visible": true}))
                .unwrap();
        let g = l.geometry();
        assert_eq!((g.drawable_w, g.drawable_h), (1600, 1200));
        assert_eq!(g.video, Rect { x: 0.0, y: 20.0, w: 1600.0, h: 900.0 });
        assert!(Layout::from_json(&serde_json::json!({"x": "a"})).is_none());
    }
}
