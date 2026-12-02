// SPDX-License-Identifier: AGPL-3.0-only
// 手势识别 → 远端鼠标事件序列（格式与桌面端 viewer 鼠标处理函数发给被控端的一致）
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { createRecognizer } = require('../src/input/gestures.js');
const { createTouchDriver } = require('../src/input/touch-driver.js');

// 舞台 400×800（竖屏手机），远端 1600×900：画面内容 400×225，上下黑边各 287.5
const GEOM = { W: 400, H: 800, vw: 1600, vh: 900 };
const TOP = (800 - 225) / 2;

function rig(mode) {
  const rec = createRecognizer();
  const drv = createTouchDriver({ mode, geom: () => GEOM });
  const events = [];
  const ui = [];
  let t = 1000;
  const run = (acts) => {
    for (const a of acts) {
      const r = drv.handle(a, t);
      events.push(...r.events);
      if (r.ui) ui.push(r.ui);
    }
  };
  const api = {
    rec, drv, events, ui,
    at: (ms) => { t = ms; },
    feed(type, ms, touches) { t = ms; run(rec.feed(type, ms, touches)); },
    tick(ms) { t = ms; run(rec.tick(ms)); },
    clear() { events.length = 0; },
  };
  return api;
}
const T = (id, x, y) => ({ id, x, y });

test('触控板：单指轻点 = 在当前指针位置左键单击（mm → md → mm → mu）', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 100, 400)]);
  r.feed('end', 1080, []);
  assert.deepEqual(r.events, [
    { t: 'mm', x: 0.5, y: 0.5 }, { t: 'md', b: 0, n: 1 },
    { t: 'mm', x: 0.5, y: 0.5 }, { t: 'mu', b: 0 },
  ]);
});

test('触控板：快速轻点两下 = 双击（第二次 md 带 n:2，mac 被控端据此识别双击）', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 100, 400)]);
  r.feed('end', 1060, []);
  r.feed('start', 1200, [T(2, 104, 398)]);
  r.feed('end', 1260, []);
  const md = r.events.filter((e) => e.t === 'md');
  assert.deepEqual(md, [{ t: 'md', b: 0, n: 1 }, { t: 'md', b: 0, n: 2 }]);
  // 间隔太久不算双击
  r.clear();
  r.feed('start', 3000, [T(3, 100, 400)]);
  r.feed('end', 3050, []);
  assert.deepEqual(r.events.filter((e) => e.t === 'md'), [{ t: 'md', b: 0, n: 1 }]);
});

test('触控板：单指滑动 = 相对移动指针（只发 mm，不按键），慢速时指针位移 ≈ 手指位移 × 灵敏度', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 100, 400)]);
  r.feed('move', 1016, [T(1, 105, 400)]); // 不到 10px：还不算滑动
  assert.equal(r.events.length, 0);
  r.feed('move', 1032, [T(1, 120, 400)]);
  r.feed('move', 1300, [T(1, 140, 400)]); // 慢速（20px / 268ms）
  r.feed('end', 1320, []);
  assert.ok(r.events.length >= 2);
  assert.ok(r.events.every((e) => e.t === 'mm'), JSON.stringify(r.events));
  const last = r.events[r.events.length - 1];
  assert.ok(last.x > 0.5 && last.y === 0.5, '只向右移动');
  // 慢速那段：20px，内容宽 400 → 基础灵敏度 1.25 时约 0.0625，加速很小
  const prev = r.events[r.events.length - 2];
  const step = last.x - prev.x;
  assert.ok(step > 0.06 && step < 0.075, `慢速步长 ${step}`);
});

test('触控板：快速滑动有加速，指针移到边上不越界（0..1）', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 10, 400)]);
  for (let i = 1; i <= 20; i++) r.feed('move', 1000 + i * 8, [T(1, 10 + i * 30, 400)]);
  r.feed('end', 1200, []);
  const xs = r.events.map((e) => e.x);
  assert.equal(Math.max(...xs), 1);
  assert.ok(r.events.every((e) => e.x >= 0 && e.x <= 1 && e.y >= 0 && e.y <= 1));
});

test('触控板：长按后拖动 = 按住左键拖动（md 后的 mm 都在按着时发出，抬起发 mu）', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 200, 400)]);
  assert.equal(r.rec.nextDeadline(), 1450);
  r.tick(1300);
  assert.equal(r.events.length, 0, '还没到长按');
  r.tick(1460);
  assert.deepEqual(r.events, [{ t: 'mm', x: 0.5, y: 0.5 }, { t: 'md', b: 0, n: 1 }]);
  r.feed('move', 1500, [T(1, 230, 420)]);
  r.feed('move', 1530, [T(1, 260, 440)]);
  r.feed('end', 1560, []);
  const types = r.events.map((e) => e.t);
  assert.deepEqual(types, ['mm', 'md', 'mm', 'mm', 'mm', 'mu']);
  const mu = r.events.length - 1;
  assert.deepEqual(r.events[mu - 1], { t: 'mm', x: r.events[mu - 2].x, y: r.events[mu - 2].y }, '抬起前先给出最后位置');
});

test('触控板：双指轻点 = 右键单击', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 100, 400)]);
  r.feed('start', 1020, [T(1, 100, 400), T(2, 200, 400)]);
  r.feed('end', 1100, [T(2, 200, 400)]);
  r.feed('end', 1110, []);
  assert.deepEqual(r.events, [
    { t: 'mm', x: 0.5, y: 0.5 }, { t: 'md', b: 2, n: 1 },
    { t: 'mm', x: 0.5, y: 0.5 }, { t: 'mu', b: 2 },
  ]);
});

test('触控板：双指上滑 = 向下滚（wh.dy > 0，与网页滑动方向一致），不移动指针', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 100, 500), T(2, 200, 500)]);
  r.feed('move', 1020, [T(1, 100, 480), T(2, 200, 480)]);
  r.feed('move', 1040, [T(1, 100, 450), T(2, 200, 450)]);
  r.feed('end', 1060, []);
  assert.ok(r.events.length >= 2);
  assert.ok(r.events.every((e) => e.t === 'wh'), JSON.stringify(r.events));
  const dy = r.events.reduce((s, e) => s + e.dy, 0);
  assert.equal(dy, 100); // 手指上移 50px × 2
  assert.ok(r.events.every((e) => e.dx === 0 || Object.is(e.dx, -0)));
});

test('双指捏合 = 本地缩放画面（不发任何远端事件），以两指中点为中心', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 150, 400), T(2, 250, 400)]);
  r.feed('move', 1020, [T(1, 100, 400), T(2, 300, 400)]); // 距离 100 → 200
  r.feed('end', 1040, []);
  assert.equal(r.events.length, 0);
  const v = r.drv.getView();
  assert.ok(v.s > 1.9 && v.s <= 2.01, `scale ${v.s}`);
});

test('三指轻点 = 显示 / 隐藏工具栏（不发远端事件）', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 100, 400), T(2, 200, 400), T(3, 300, 400)]);
  r.feed('end', 1100, []);
  assert.deepEqual(r.ui, ['toggle-toolbar']);
  assert.equal(r.events.length, 0);
});

test('直接点按：点哪就是点哪（黑边上点不发）', () => {
  const r = rig('direct');
  r.feed('start', 1000, [T(1, 300, TOP + 225 / 4)]);
  r.feed('end', 1050, []);
  assert.deepEqual(r.events, [
    { t: 'mm', x: 0.75, y: 0.25 }, { t: 'md', b: 0, n: 1 },
    { t: 'mm', x: 0.75, y: 0.25 }, { t: 'mu', b: 0 },
  ]);
  r.clear();
  r.feed('start', 2000, [T(2, 300, 50)]); // 上方黑边
  r.feed('end', 2050, []);
  assert.equal(r.events.length, 0);
});

test('直接点按：单指拖动 = 从按下位置按住左键拖动', () => {
  const r = rig('direct');
  r.feed('start', 1000, [T(1, 100, TOP + 100)]);
  r.feed('move', 1020, [T(1, 140, TOP + 100)]);
  r.feed('move', 1040, [T(1, 200, TOP + 100)]);
  r.feed('end', 1060, []);
  const types = r.events.map((e) => e.t);
  assert.deepEqual(types, ['mm', 'md', 'mm', 'mm', 'mm', 'mu']);
  assert.deepEqual(r.events[0], { t: 'mm', x: 0.25, y: 100 / 225 });
  assert.equal(r.events[4].x, 0.5);
});

test('直接点按：长按 = 右键；双指滑动先把指针移到两指中点再滚动', () => {
  const r = rig('direct');
  r.feed('start', 1000, [T(1, 200, TOP + 112.5)]);
  r.tick(1500);
  r.feed('move', 1520, [T(1, 230, TOP + 112.5)]); // 长按之后的移动不再产生事件
  r.feed('end', 1600, []);
  assert.deepEqual(r.events, [
    { t: 'mm', x: 0.5, y: 0.5 }, { t: 'md', b: 2, n: 1 },
    { t: 'mm', x: 0.5, y: 0.5 }, { t: 'mu', b: 2 },
  ]);
  r.clear();
  r.feed('start', 3000, [T(1, 100, TOP + 112.5), T(2, 300, TOP + 112.5)]);
  r.feed('move', 3020, [T(1, 100, TOP + 140), T(2, 300, TOP + 140)]);
  r.feed('end', 3040, []);
  assert.deepEqual(r.events[0], { t: 'mm', x: 0.5, y: 0.5 });
  assert.equal(r.events[1].t, 'wh');
  assert.ok(r.events[1].dy < 0, '手指下滑 = 向上滚');
});

test('直接点按 + 已放大：双指拖动先平移画面（不发远端事件）；到边以后再拖才是滚轮（三指截屏手机也能平移）', () => {
  const r = rig('direct');
  // 竖屏 + 横向画面：放大 4 倍后内容 1600×900，上下左右都能移动
  r.drv.setView({ s: 4, tx: -600, ty: -1200 });
  const v0 = r.drv.getView();
  r.feed('start', 1000, [T(1, 100, 400), T(2, 300, 400)]);
  r.feed('move', 1020, [T(1, 100, 370), T(2, 300, 370)]);
  r.feed('move', 1040, [T(1, 100, 340), T(2, 300, 340)]);
  assert.equal(r.drv.scrollKind(), 'pan');
  r.feed('end', 1060, []);
  assert.equal(r.events.length, 0, JSON.stringify(r.events));
  const v1 = r.drv.getView();
  assert.ok(v1.ty < v0.ty, `画面跟着手指上移：${v0.ty} → ${v1.ty}`);
  assert.equal(v1.s, 4);

  // 推到最下边：再往上拖 = 滚轮（先把指针移到两指中点）
  r.drv.setView({ s: 4, tx: v1.tx, ty: -1e9 });
  const vb = r.drv.getView();
  r.clear();
  r.feed('start', 2000, [T(1, 100, 400), T(2, 300, 400)]);
  r.feed('move', 2020, [T(1, 100, 370), T(2, 300, 370)]);
  r.feed('end', 2040, []);
  assert.deepEqual(r.drv.getView(), vb);
  assert.equal(r.events[0].t, 'mm');
  assert.ok(r.events.slice(1).length >= 1 && r.events.slice(1).every((e) => e.t === 'wh'), JSON.stringify(r.events));
  assert.ok(r.events[1].dy > 0, '手指上推 = 向下滚');
});

test('触控板模式放大后双指拖动仍是滚轮（平移靠指针带着画面走）', () => {
  const r = rig('touchpad');
  r.drv.setView({ s: 4, tx: -600, ty: -1200 });
  const v0 = r.drv.getView();
  r.feed('start', 1000, [T(1, 100, 400), T(2, 300, 400)]);
  r.feed('move', 1020, [T(1, 100, 370), T(2, 300, 370)]);
  r.feed('end', 1040, []);
  assert.deepEqual(r.drv.getView(), v0);
  assert.ok(r.events.length && r.events.every((e) => e.t === 'wh'));
});

test('系统取消触摸（touchcancel）时抬起按着的键', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 200, 400)]);
  r.tick(1500);
  r.feed('cancel', 1600, []);
  assert.deepEqual(r.events.map((e) => e.t), ['mm', 'md', 'mm', 'mu']);
  assert.equal(r.drv.isHeld(), false);
});

test('一个手势结束后残留的手指不会误触发点击 / 移动', () => {
  const r = rig('touchpad');
  r.feed('start', 1000, [T(1, 100, 500), T(2, 200, 500)]);
  r.feed('move', 1020, [T(1, 100, 470), T(2, 200, 470)]);
  r.feed('end', 1040, [T(2, 200, 470)]); // 抬起一指，另一指还按着
  r.clear();
  r.feed('move', 1060, [T(2, 260, 470)]);
  r.feed('end', 1080, []);
  assert.equal(r.events.length, 0);
});
