// SPDX-License-Identifier: AGPL-3.0-only
// 远程画面缩放 / 平移几何
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const V = require('../src/input/view.js');

const W = 400, H = 800, vw = 1600, vh = 900;
const near = (a, b) => Math.abs(a - b) < 1e-9;

test('不缩放：屏幕 ↔ 远端坐标互逆，黑边上 inside=false', () => {
  const v = { s: 1, tx: 0, ty: 0 };
  const p = V.toScreen(v, W, H, vw, vh, 0.25, 0.5);
  assert.deepEqual(p, { x: 100, y: 400 });
  const r = V.toRemote(v, W, H, vw, vh, 100, 400);
  assert.ok(near(r.x, 0.25) && near(r.y, 0.5) && r.inside);
  assert.equal(V.toRemote(v, W, H, vw, vh, 100, 10).inside, false);
});

test('以手指中点缩放：中点下的远端位置不变；缩小不到 1 倍、放大不超过 5 倍', () => {
  // 横屏 800×400：放大 2 倍后两个方向都比舞台大，中点下的远端位置不变
  const v0 = { s: 1, tx: 0, ty: 0 };
  const before = V.toRemote(v0, 800, 400, vw, vh, 420, 210);
  const v1 = V.zoomAt(v0, 2, 420, 210, 800, 400, vw, vh);
  const after = V.toRemote(v1, 800, 400, vw, vh, 420, 210);
  assert.ok(near(before.x, after.x) && near(before.y, after.y), JSON.stringify([before, after]));
  assert.equal(V.zoomAt(v1, 0.2, 0, 0, W, H, vw, vh).s, 1);
  assert.equal(V.zoomAt(v1, 50, 0, 0, W, H, vw, vh).s, 5);
});

test('平移不能把画面拖出舞台；内容比舞台小的方向保持居中', () => {
  const v = V.clampView({ s: 2, tx: 5000, ty: 5000 }, W, H, vw, vh);
  const r = V.contentRect(v, W, H, vw, vh);
  assert.ok(near(r.left, 0), '左边贴住舞台左边');
  // 高度 225×2 = 450 < 800：竖直居中
  assert.ok(near(r.top, (H - 450) / 2));
  const v2 = V.clampView({ s: 2, tx: -5000, ty: 0 }, W, H, vw, vh);
  const r2 = V.contentRect(v2, W, H, vw, vh);
  assert.ok(near(r2.left + r2.width, W), '右边贴住舞台右边');
});

test('放大后指针移到边上，画面跟着走（保持指针在可见区域内）', () => {
  const v = V.clampView({ s: 3, tx: 0, ty: 0 }, W, H, vw, vh);
  const f = V.follow(v, 0.95, 0.5, W, H, vw, vh);
  const p = V.toScreen(f, W, H, vw, vh, 0.95, 0.5);
  assert.ok(p.x <= W * 0.88 + 1e-6, `指针屏幕 x=${p.x}`);
  assert.equal(V.follow({ s: 1, tx: 0, ty: 0 }, 0.99, 0.5, W, H, vw, vh).s, 1, '不缩放时不动');
});
