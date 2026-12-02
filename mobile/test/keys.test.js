// SPDX-License-Identifier: AGPL-3.0-only
// 软键盘文字 / 快捷键栏 → 远端键盘事件（格式与桌面端 viewer 的 kd / ku / combo 一致）
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const K = require('../src/input/keys.js');
const keymap = require('../../src/main/keymap.js');

const kd = (code, key) => ({ t: 'kd', code, key });
const ku = (code, key) => ({ t: 'ku', code, key });

test('ASCII 文字按美式键盘换成按键：大写 / 符号带 Shift', () => {
  assert.deepEqual(K.textToSteps('aB!'), [{
    events: [
      kd('KeyA', 'a'), ku('KeyA', 'a'),
      kd('ShiftLeft', 'Shift'), kd('KeyB', 'B'), ku('KeyB', 'B'), ku('ShiftLeft', 'Shift'),
      kd('ShiftLeft', 'Shift'), kd('Digit1', '!'), ku('Digit1', '!'), ku('ShiftLeft', 'Shift'),
    ],
  }]);
  assert.deepEqual(K.textToSteps('\n'), [{ events: [kd('Enter', 'Enter'), ku('Enter', 'Enter')] }]);
});

test('中文等非 ASCII 文字（输入法上屏的整段）走剪贴板粘贴，与前后 ASCII 分段', () => {
  assert.deepEqual(K.textToSteps('你好'), [{ paste: '你好' }]);
  const s = K.textToSteps('a你好b');
  assert.equal(s.length, 3);
  assert.deepEqual(s[1], { paste: '你好' });
  assert.deepEqual(s[2].events, [kd('KeyB', 'b'), ku('KeyB', 'b')]);
});

test('所有 ASCII 可打印字符换出的 code 被控端 keymap 都认识', () => {
  for (const ch of Object.keys(K.CHAR_KEYS)) {
    const [code] = K.CHAR_KEYS[ch];
    assert.ok(keymap.candidates(code), `${JSON.stringify(ch)} → ${code}`);
  }
  for (const code of Object.keys(K.SPECIAL_KEYS)) assert.ok(keymap.candidates(code), code);
  for (const m of Object.values(K.MODIFIERS)) assert.ok(keymap.candidates(m.code), m.code);
});

test('粘贴组合键按对方系统写：Mac 用 ⌘V，Windows 用 Ctrl+V（fromPlatform 为对方系统，不做互换）', () => {
  assert.deepEqual(K.pasteCombo('mac'), { t: 'combo', keys: ['MetaLeft', 'KeyV'], fromPlatform: 'mac' });
  assert.deepEqual(K.pasteCombo('win'), { t: 'combo', keys: ['ControlLeft', 'KeyV'], fromPlatform: 'win' });
  assert.deepEqual(K.pasteCombo(''), { t: 'combo', keys: ['ControlLeft', 'KeyV'], fromPlatform: 'win' });
});

test('修饰键粘滞：点一下 = 只对下一个键生效（立即发按下，按键后发抬起），点两下锁定，再点松开', () => {
  const m = K.createModifiers();
  assert.deepEqual(m.tap('ctrl'), [kd('ControlLeft', 'Control')]);
  assert.deepEqual(m.active(), ['ctrl']);
  // Ctrl + C：修饰键已按着，只发 C（Ctrl 组合下大写也按小写键发）
  assert.deepEqual(K.textToSteps('C', { mods: m.active() }), [{ events: [kd('KeyC', 'c'), ku('KeyC', 'c')] }]);
  assert.deepEqual(m.afterAction(), [ku('ControlLeft', 'Control')]);
  assert.deepEqual(m.active(), []);

  assert.deepEqual(m.tap('shift'), [kd('ShiftLeft', 'Shift')]);
  assert.deepEqual(m.tap('shift'), [], '第二下锁定');
  assert.equal(m.get('shift'), 'lock');
  assert.deepEqual(m.afterAction(), [], '锁定的不自动松开');
  // Shift 锁定时打大写字母不再额外按 Shift
  assert.deepEqual(K.textToSteps('A', { mods: m.active() }), [{ events: [kd('KeyA', 'A'), ku('KeyA', 'A')] }]);
  assert.deepEqual(m.tap('shift'), [ku('ShiftLeft', 'Shift')]);
  assert.equal(m.get('shift'), 'off');
});

test('多个修饰键同时生效时按相反顺序松开；组合状态下中文被丢弃', () => {
  const m = K.createModifiers();
  m.tap('ctrl');
  m.tap('alt');
  assert.deepEqual(K.textToSteps('中', { mods: m.active() }), []);
  assert.deepEqual(m.afterAction(), [ku('AltLeft', 'Alt'), ku('ControlLeft', 'Control')]);
});

test('Android 输入法事件 → 文字 / 特殊键', () => {
  assert.deepEqual(K.fromInputEvent('insertText', 'x'), { text: 'x' });
  assert.deepEqual(K.fromInputEvent('insertFromComposition', '你好'), { text: '你好' });
  assert.deepEqual(K.fromInputEvent('insertLineBreak', null), { key: 'Enter' });
  assert.deepEqual(K.fromInputEvent('deleteContentBackward', null), { key: 'Backspace' });
  assert.equal(K.fromInputEvent('formatBold', null), null);
  assert.deepEqual(K.tapKey('F5', 'F5'), [kd('F5', 'F5'), ku('F5', 'F5')]);
});
