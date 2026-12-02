// SPDX-License-Identifier: AGPL-3.0-only
// 三语文案：key 齐全、占位符替换、系统语言识别、共享远程画面页的中文翻译
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { createI18n, detectLang, DICTS } = require('../src/i18n/index.js');
const VS = require('../src/i18n/viewer-strings.js');

test('三种语言的 key 完全一致', () => {
  const zh = Object.keys(DICTS.zh).sort();
  assert.deepEqual(Object.keys(DICTS.en).sort(), zh);
  assert.deepEqual(Object.keys(DICTS.ja).sort(), zh);
});

test('占位符替换；缺的 key 退回中文，再缺就显示 key', () => {
  const en = createI18n('en');
  assert.equal(en.t('minutesAgo', { n: 5 }), '5 min ago');
  assert.equal(en.t('myId', { id: '123 456 789' }), 'My ID 123 456 789');
  assert.equal(en.t('no_such_key'), 'no_such_key');
  assert.equal(createI18n('xx').lang, 'zh');
});

test('系统语言识别：zh-* → zh，ja → ja，其它 → en', () => {
  assert.equal(detectLang(['zh-TW', 'en']), 'zh');
  assert.equal(detectLang(['ja-JP']), 'ja');
  assert.equal(detectLang(['fr-FR', 'en-US']), 'en');
  assert.equal(detectLang(['de-DE']), 'en');
  assert.equal(detectLang([]), 'zh');
});

test('远程画面页：固定文字、拼接文字、中文下的改写', () => {
  assert.equal(VS.translate('en', '连接存在安全风险，已中止'), 'Connection stopped: security risk');
  assert.equal(VS.translate('ja', '验证码错误，还可以尝试 4 次'), 'コードが違います。残り 4 回');
  assert.equal(VS.translate('en', '画质已切换为「流畅」'), 'Quality: Smooth');
  assert.equal(VS.translate('en', '发送到对方（Windows）'), 'Send to Windows');
  assert.equal(VS.translate('zh', '关闭窗口'), '返回');
  assert.equal(VS.translate('zh', '连接已断开'), '连接已断开');
  assert.equal(VS.translate('en', '没收录的文字'), '没收录的文字');
  for (const row of VS.EXACT) assert.equal(row.length, 3);
});
