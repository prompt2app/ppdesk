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
  return { problems, keys: Object.keys(dicts.zh).length, used: used.size };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const r = checkI18n();
  if (r.problems.length) {
    console.error('[i18n] 缺失 ' + r.problems.length + ' 处：\n  ' + r.problems.join('\n  '));
    process.exit(1);
  }
  console.log(`[i18n] 三语齐全：${r.keys} 个 key，源码用到 ${r.used} 个，0 缺失`);
}
