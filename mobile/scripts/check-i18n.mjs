// SPDX-License-Identifier: AGPL-3.0-only
// 检查手机端三语文案：zh / en / ja 的 key 完全一致，源码里用到的 key（t('xxx')、data-t="xxx"）都有。
// 有缺失时退出码 1（构建与 CI 都会失败）。
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { MOBILE } from './esbuild-common.mjs';

const require = createRequire(import.meta.url);

export function checkI18n() {
  const dicts = {};
  for (const l of ['zh', 'en', 'ja']) dicts[l] = require(path.join(MOBILE, 'src', 'i18n', `${l}.js`));
  const problems = [];
  const all = new Set(Object.keys(dicts.zh).concat(Object.keys(dicts.en), Object.keys(dicts.ja)));
  for (const k of all) {
    for (const l of ['zh', 'en', 'ja']) {
      if (typeof dicts[l][k] !== 'string' || !dicts[l][k]) problems.push(`${l}.js 缺少 ${k}`);
    }
  }
  // 源码里用到的 key
  const used = new Set();
  const files = ['src/app/app.js', 'src/app/index.html', 'src/viewer/mobile-viewer.js'];
  for (const f of files) {
    const text = fs.readFileSync(path.join(MOBILE, f), 'utf8');
    for (const m of text.matchAll(/\bt\('([a-zA-Z_]+)'\s*[,)]/g)) used.add(m[1]);
    for (const m of text.matchAll(/data-t(?:-ph|-aria)?="([a-zA-Z_]+)"/g)) used.add(m[1]);
    for (const m of text.matchAll(/'((?:help|q|rotate|err)_?[a-zA-Z]+)'/g)) if (m[1] in dicts.zh) used.add(m[1]);
  }
  // 拼接出来的 key
  for (const q of ['smooth', 'balanced', 'hd']) used.add('q_' + q);
  for (const o of ['auto', 'landscape', 'portrait']) used.add('rotate_' + o);
  for (const k of used) if (!(k in dicts.zh)) problems.push(`源码用到的 ${k} 在 zh.js 里没有`);
  // 占位符一致
  for (const k of Object.keys(dicts.zh)) {
    const ph = (s) => (String(s).match(/\{\w+\}/g) || []).sort().join(',');
    for (const l of ['en', 'ja']) if (dicts[l][k] && ph(dicts[l][k]) !== ph(dicts.zh[k])) problems.push(`${l}.js 的 ${k} 占位符与中文不一致`);
  }
  // 远程画面页翻译表每行都要有三种语言
  const vs = require(path.join(MOBILE, 'src', 'i18n', 'viewer-strings.js'));
  vs.EXACT.forEach((row, i) => { if (row.length !== 3 || row.some((s) => !s)) problems.push(`viewer-strings.js 第 ${i + 1} 条不完整`); });
  // 共享的远程画面页（桌面端 viewer.html / viewer.js）在手机上能看到的中文都要能翻译：桌面端新加 / 改了文案而
  // viewer-strings.js 没跟上时构建失败（否则英 / 日界面会悄悄冒出中文）
  const viewerTexts = viewerVisibleTexts();
  for (const { text, where } of viewerTexts) {
    for (const l of ['en', 'ja']) {
      if (vs.translate(l, text) === text) problems.push(`viewer-strings.js 没有 ${l} 译文：「${text.replace(/\n/g, '\\n')}」（${where}）`);
    }
  }
  return { problems, keys: Object.keys(dicts.zh).length, used: used.size, viewerTexts: viewerTexts.length };
}

const HAN = /[\u4e00-\u9fff]/;

/** JS 字符串字面量（单 / 双引号）→ 字符串 */
function unquote(lit) {
  const q = lit[0];
  return lit.slice(1, -1).replace(/\\(.)/g, (_, c) => (c === 'n' ? '\n' : c === 't' ? '\t' : c)).replace(new RegExp('\\\\' + q, 'g'), q);
}

function literals(src) {
  const out = [];
  for (const m of src.matchAll(/'(?:[^'\\\n]|\\.)*'|"(?:[^"\\\n]|\\.)*"/g)) out.push(unquote(m[0]));
  return out;
}

/**
 * 手机上可见的共享页面文案：viewer.html 里连接 / 验证 / 断开面板（工具栏 #toolbar-wrap 在手机上隐藏，不算），
 * viewer.js 的断开原因（reasonInfo）与组合键菜单（COMBOS），以及手机外壳直接写进共享页面的中文。
 */
export function viewerVisibleTexts() {
  const ROOT = path.resolve(MOBILE, '..');
  const out = [];
  const add = (text, where) => {
    const t = String(text).trim();
    if (!t || !HAN.test(t) || /[：:]$/.test(t)) return; // 「原因：」之类的拼接前缀由 PATTERNS 处理
    if (!out.some((x) => x.text === t)) out.push({ text: t, where });
  };
  const htmlFile = path.join(ROOT, 'src', 'renderer', 'viewer', 'viewer.html');
  let html = fs.readFileSync(htmlFile, 'utf8');
  const a = html.indexOf('<body');
  const b = html.indexOf('<div id="toolbar-wrap">');
  if (a < 0 || b < 0) throw new Error('viewer.html 结构变了：找不到 <body 或 #toolbar-wrap，请同步修改 mobile/scripts/check-i18n.mjs');
  html = html.slice(a, b).replace(/<!--[\s\S]*?-->/g, '');
  for (const m of html.matchAll(/>([^<>]+)</g)) add(m[1], 'viewer.html');
  for (const m of html.matchAll(/\b(?:placeholder|title|aria-label)="([^"]*)"/g)) add(m[1], 'viewer.html');

  const js = fs.readFileSync(path.join(ROOT, 'src', 'renderer', 'viewer', 'viewer.js'), 'utf8');
  const section = (start, what) => {
    const i = js.indexOf(start);
    if (i < 0) throw new Error(`viewer.js 结构变了：找不到 ${start}（${what}），请同步修改 mobile/scripts/check-i18n.mjs`);
    const j = js.indexOf('\n  }', i);
    return js.slice(i, j < 0 ? undefined : j);
  };
  for (const s of literals(section('function reasonInfo(', '断开原因'))) add(s, 'viewer.js reasonInfo');
  const combos = js.slice(js.indexOf('var COMBOS = {'), js.indexOf('function renderKeysMenu'));
  if (combos.length < 20) throw new Error('viewer.js 结构变了：找不到 COMBOS / renderKeysMenu，请同步修改 mobile/scripts/check-i18n.mjs');
  for (const m of combos.matchAll(/label:\s*('(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*")/g)) add(unquote(m[1]), 'viewer.js COMBOS');

  // 手机外壳写进共享页面的中文（textContent = '…'）
  const mv = fs.readFileSync(path.join(MOBILE, 'src', 'viewer', 'mobile-viewer.js'), 'utf8');
  for (const m of mv.matchAll(/textContent\s*=\s*('(?:[^'\\]|\\.)*')/g)) add(unquote(m[1]), 'mobile-viewer.js');
  return out;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const r = checkI18n();
  if (r.problems.length) {
    console.error('[i18n] 缺失 ' + r.problems.length + ' 处：\n  ' + r.problems.join('\n  '));
    process.exit(1);
  }
  console.log(`[i18n] 三语齐全：${r.keys} 个 key，源码用到 ${r.used} 个；共享远程画面页 ${r.viewerTexts} 条中文都有英 / 日译文；0 缺失`);
}
