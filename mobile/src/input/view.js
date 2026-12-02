// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：远程画面的缩放 / 平移几何（纯函数，单元测试见 test/view.test.js）。
//
// 画面 <video> 铺满舞台（W×H，CSS 像素），object-fit: contain 把 vw×vh 的远端画面等比放进去（留黑边）；
// 双指缩放 / 平移用 CSS transform: translate(tx, ty) scale(s)（transform-origin 0 0）施加在 <video> 上。
// 坐标约定：屏幕坐标 = 舞台内 CSS 像素；远端坐标 = 远端显示器 0..1（与 mm 消息一致）。
'use strict';

const MIN_SCALE = 1;
const MAX_SCALE = 5;

function clamp(v, lo, hi) {
  return Math.min(hi, Math.max(lo, v));
}

/** 不缩放时画面内容（去掉黑边）在舞台里的矩形 */
function baseContent(W, H, vw, vh) {
  if (!(W > 0) || !(H > 0) || !(vw > 0) || !(vh > 0)) return null;
  const k = Math.min(W / vw, H / vh);
  const w = vw * k;
  const h = vh * k;
  return { left: (W - w) / 2, top: (H - h) / 2, width: w, height: h };
}

/** 当前视图下画面内容在屏幕上的矩形 */
function contentRect(view, W, H, vw, vh) {
  const b = baseContent(W, H, vw, vh);
  if (!b) return null;
  return { left: view.tx + b.left * view.s, top: view.ty + b.top * view.s, width: b.width * view.s, height: b.height * view.s };
}

/** 远端 0..1 → 屏幕坐标 */
function toScreen(view, W, H, vw, vh, x, y) {
  const r = contentRect(view, W, H, vw, vh);
  if (!r) return null;
  return { x: r.left + x * r.width, y: r.top + y * r.height };
}

/** 屏幕坐标 → 远端 0..1；inside 表示落在画面内容上（不在黑边） */
function toRemote(view, W, H, vw, vh, sx, sy) {
  const r = contentRect(view, W, H, vw, vh);
  if (!r) return null;
  const x = (sx - r.left) / r.width;
  const y = (sy - r.top) / r.height;
  return { x, y, inside: x >= 0 && x <= 1 && y >= 0 && y <= 1 };
}

/**
 * 限制平移：放大后不能把画面拖出舞台（内容比舞台小的方向上居中）。
 * 内容矩形在 s 倍时为 base×s；要求 内容左边 ≤ 0 且 内容右边 ≥ W（内容比舞台宽时）。
 */
function clampView(view, W, H, vw, vh) {
  const s = clamp(view.s, MIN_SCALE, MAX_SCALE);
  const b = baseContent(W, H, vw, vh);
  if (!b) return { s: 1, tx: 0, ty: 0 };
  const cw = b.width * s;
  const ch = b.height * s;
  let tx = view.tx;
  let ty = view.ty;
  if (cw <= W) tx = (W - cw) / 2 - b.left * s;
  else tx = clamp(tx, W - (b.left + b.width) * s, -b.left * s);
  if (ch <= H) ty = (H - ch) / 2 - b.top * s;
  else ty = clamp(ty, H - (b.top + b.height) * s, -b.top * s);
  return { s, tx, ty };
}

/** 以屏幕点 (cx, cy) 为中心把缩放改为 s2（双指捏合），返回新视图（已 clamp） */
function zoomAt(view, s2, cx, cy, W, H, vw, vh) {
  const s = clamp(s2, MIN_SCALE, MAX_SCALE);
  // 保持 (cx, cy) 下的舞台点不动：(cx - tx) / s = (cx - tx2) / s2
  const tx = cx - ((cx - view.tx) * s) / view.s;
  const ty = cy - ((cy - view.ty) * s) / view.s;
  return clampView({ s, tx, ty }, W, H, vw, vh);
}

function panBy(view, dx, dy, W, H, vw, vh) {
  return clampView({ s: view.s, tx: view.tx + dx, ty: view.ty + dy }, W, H, vw, vh);
}

/**
 * 放大后让远端点 (x, y) 保持在可见区域内（离边缘至少 margin 比例）：触控板模式下指针移到画面边上时，画面跟着走。
 */
function follow(view, x, y, W, H, vw, vh, margin) {
  if (view.s <= 1.0001) return view;
  const m = margin == null ? 0.12 : margin;
  const p = toScreen(view, W, H, vw, vh, x, y);
  if (!p) return view;
  let dx = 0;
  let dy = 0;
  const mx = W * m;
  const my = H * m;
  if (p.x < mx) dx = mx - p.x;
  else if (p.x > W - mx) dx = W - mx - p.x;
  if (p.y < my) dy = my - p.y;
  else if (p.y > H - my) dy = H - my - p.y;
  if (!dx && !dy) return view;
  return panBy(view, dx, dy, W, H, vw, vh);
}

module.exports = { MIN_SCALE, MAX_SCALE, baseContent, contentRect, toScreen, toRemote, clampView, zoomAt, panBy, follow };
