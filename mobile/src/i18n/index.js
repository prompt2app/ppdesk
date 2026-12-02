// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：中 / 英 / 日三语。
//   - 手机专有界面（主界面、工具栏、快捷键栏）按 key 取文案：t('connect')，支持 {name} 占位。
//   - 共享的远程画面页（桌面端 viewer.html / viewer.js，界面文字写死中文）不改源码，
//     由 mobile-viewer.js 按「中文原文 → 译文」字典翻译页面上的文字（含动态出现的提示），见 viewer-strings.js。
// 构建时 scripts/check-i18n.mjs 检查三种语言 key 是否齐全（缺一个就构建失败）。
'use strict';

const zh = require('./zh.js');
const en = require('./en.js');
const ja = require('./ja.js');
const VS = require('./viewer-strings.js');

const DICTS = { zh, en, ja };
const LANGS = [
  { id: 'zh', label: '简体中文' },
  { id: 'en', label: 'English' },
  { id: 'ja', label: '日本語' },
];

/** 系统语言 → zh / en / ja（其它语言用英文） */
function detectLang(list) {
  const arr = (Array.isArray(list) ? list : [list]).filter(Boolean).map((s) => String(s).toLowerCase());
  for (const l of arr) {
    if (l.startsWith('zh')) return 'zh';
    if (l.startsWith('ja')) return 'ja';
    if (l.startsWith('en')) return 'en';
  }
  return arr.length ? 'en' : 'zh';
}

function createI18n(lang) {
  const id = DICTS[lang] ? lang : 'zh';
  const dict = DICTS[id];
  function t(key, vars) {
    let s = Object.prototype.hasOwnProperty.call(dict, key) ? dict[key] : zh[key];
    if (s == null) return key;
    if (vars) s = s.replace(/\{(\w+)\}/g, (m, k) => (vars[k] != null ? String(vars[k]) : m));
    return s;
  }
  /** 远程画面页里的中文原文 → 当前语言（没有对应译文时原样返回） */
  function tv(text) {
    return VS.translate(id, text);
  }
  return { lang: id, t, tv };
}

module.exports = { createI18n, detectLang, LANGS, DICTS };
