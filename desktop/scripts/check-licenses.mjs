// 依赖许可检查（SPEC-RS §18.15 A1）：项目按 AGPL-3.0-only 发布，依赖必须是与之兼容的许可。
// 用 `cargo metadata` 列出全部平台的全部依赖（含 Windows / Linux 专用的），按 SPDX 表达式判断：
//   OR：任一分支可用即可；AND：每一项都要可用；`/` 是旧写法的 OR；`X WITH 例外` 按 X 判断。
// 不在白名单里、或没有写 license 字段的依赖会让脚本以退出码 1 失败。
// 用法：node desktop/scripts/check-licenses.mjs [--list]（--list 打印每种许可的依赖数）
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

// 与 AGPL-3.0-only 兼容的宽松 / 弱 copyleft 许可
export const ALLOWED = new Set([
  'MIT', 'MIT-0', 'Apache-2.0', 'BSD-2-Clause', 'BSD-3-Clause', '0BSD', 'ISC', 'Zlib', 'MPL-2.0',
  'Unicode-3.0', 'Unicode-DFS-2016', 'CC0-1.0', 'BSL-1.0', 'Unlicense', 'CDLA-Permissive-2.0',
]);
// 本项目自己的 crate
const OWN = 'AGPL-3.0-only';

/** SPDX 表达式是否可用（简化解析：括号、OR、AND、WITH、旧式 `/`） */
export function allowed(expr) {
  const toks = String(expr).replace(/\//g, ' OR ').replace(/\(/g, ' ( ').replace(/\)/g, ' ) ').split(/\s+/).filter(Boolean);
  let i = 0;
  function atom() {
    const t = toks[i++];
    if (t === '(') {
      const v = or();
      if (toks[i++] !== ')') throw new Error('括号不匹配：' + expr);
      return v;
    }
    if (t === undefined) throw new Error('表达式不完整：' + expr);
    let ok = ALLOWED.has(t);
    if (toks[i] === 'WITH') i += 2; // 例外条款只会放宽，按主许可判断
    return ok;
  }
  function and() {
    let v = atom();
    while (toks[i] === 'AND') {
      i++;
      v = atom() && v;
    }
    return v;
  }
  function or() {
    let v = and();
    while (toks[i] === 'OR') {
      i++;
      v = and() || v;
    }
    return v;
  }
  const v = or();
  if (i !== toks.length) throw new Error('无法解析：' + expr);
  return v;
}

function main() {
  const r = spawnSync('cargo', ['metadata', '--format-version', '1', '--locked'], { cwd: DESKTOP, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 });
  if (r.status !== 0) {
    console.error(r.stderr);
    process.exit(1);
  }
  const meta = JSON.parse(r.stdout);
  const members = new Set(meta.workspace_members);
  const bad = [];
  const count = new Map();
  for (const p of meta.packages) {
    const lic = p.license;
    count.set(lic || '(无)', (count.get(lic || '(无)') || 0) + 1);
    if (members.has(p.id)) {
      if (lic !== OWN) bad.push(`${p.name} ${p.version}：本项目 crate 应为 ${OWN}，实际 ${lic}`);
      continue;
    }
    if (!lic) {
      bad.push(`${p.name} ${p.version}：没有 license 字段（license-file: ${p.license_file || '无'}），需人工确认`);
      continue;
    }
    let ok;
    try {
      ok = allowed(lic);
    } catch (e) {
      ok = false;
    }
    if (!ok) bad.push(`${p.name} ${p.version}：${lic}`);
  }
  if (process.argv.includes('--list')) {
    for (const [k, v] of [...count].sort((a, b) => b[1] - a[1])) console.log(String(v).padStart(4), k);
  }
  if (bad.length) {
    console.error('以下依赖的许可不在白名单（与 AGPL-3.0-only 兼容）里：\n  ' + bad.join('\n  '));
    process.exit(1);
  }
  console.log(`依赖许可检查通过：${meta.packages.length} 个包（含本项目 ${members.size} 个）`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
