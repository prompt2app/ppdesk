// SPDX-License-Identifier: AGPL-3.0-only
// 本地指针与画面里对方指针的共存规则
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const P = require('../src/input/pointer.js');

const base = { mode: 'touchpad', phase: 'streaming', curInFrame: true, remoteShape: null, held: false, lastLocalMove: 0, now: 10000, remoteCursorShown: false };

test('画面里带指针：静止时不画本地指针（只剩画面里那一个），推指针时画圆环，停下 700ms 后消失', () => {
  assert.equal(P.pointerLook(base).show, false);
  const moving = { ...base, lastLocalMove: 9900 };
  assert.deepEqual(P.pointerLook(moving), { show: true, style: 'ring', shape: null });
  assert.equal(P.nextLookChange(moving), 9900 + P.LINGER_MS);
  assert.equal(P.pointerLook({ ...base, lastLocalMove: 10000 - P.LINGER_MS - 1 }).show, false);
  assert.equal(P.pointerLook({ ...base, held: true }).show, true, '按住拖动时一直显示');
});

test('对方自己动指针（viewer 正在画蓝光晕箭头）时不画本地圆环', () => {
  assert.equal(P.pointerLook({ ...base, lastLocalMove: 9900, remoteCursorShown: true }).show, false);
});

test('画面里没有指针（cur-caps inFrame:false）：一直画箭头，形状跟随对方', () => {
  assert.deepEqual(P.pointerLook({ ...base, curInFrame: false, remoteShape: 'text' }), { show: true, style: 'arrow', shape: 'text' });
});

test('直接点按模式 / 非远程画面阶段不画本地指针', () => {
  assert.equal(P.pointerLook({ ...base, mode: 'direct', lastLocalMove: 9990 }).show, false);
  assert.equal(P.pointerLook({ ...base, phase: 'waiting', curInFrame: false }).show, false);
});

test('对方指针跟随：本地最近没推指针、位置差超过容差才跟过去', () => {
  const s = { remoteCur: { x: 0.3, y: 0.3 }, pointer: { x: 0.5, y: 0.5 }, held: false, lastLocalMove: 0, now: 10000 };
  assert.equal(P.shouldSync(s), true, '刚连上：本地指针跟到对方当前位置');
  assert.equal(P.shouldSync({ ...s, lastLocalMove: 9800 }), false, '本地刚推过（对方指针是被我们带着走的）');
  assert.equal(P.shouldSync({ ...s, pointer: { x: 0.301, y: 0.3 } }), false, '容差内');
  assert.equal(P.shouldSync({ ...s, held: true }), false, '拖动中不跟');
  assert.equal(P.shouldSync({ ...s, remoteCur: null }), false);
});
