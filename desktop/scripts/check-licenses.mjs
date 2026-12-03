// 依赖许可检查（SPEC-RS §18.15 A1）：项目按 AGPL-3.0-only 发布，依赖必须是与之兼容的许可。
// 用 `cargo metadata` 列出全部平台的全部依赖（含 Windows / Linux 专用的），按 SPDX 表达式判断：
//   OR：任一分支可用即可；AND：每一项都要可用；`/` 是旧写法的 OR；`X WITH 例外` 按 X 判断。
// 不在白名单里、或没有写 license 字段的依赖会让脚本以退出码 1 失败。
//
// 不经 cargo 的原生依赖（[`NATIVE`]：build.rs 静态链接的 libvpx）单独登记：版本须与 build-libvpx.sh、build.rs 一致，
// 许可须在白名单里；`--native-dir <目录>` 再核对实际链接进来的那份库（mac：build-libvpx.sh 装进去的 LICENSE/PATENTS；
// Windows：vcpkg 的 share/libvpx/vcpkg.spdx.json 里的版本与许可——vcpkg 端口没有锁版本，许可或版本变了这里会报出来）。
//
// 第三方声明：BSD / MIT / Apache 要求以二进制分发时附带版权与许可声明。desktop/THIRD_PARTY_NOTICES.txt 由本脚本
// `--notices` 生成（原生依赖的 LICENSE/PATENTS + 每个 Rust 依赖源码里的 LICENSE / COPYING / NOTICE 文本，相同文本合并），
// 提交进仓库并由 tauri.conf.json 的 bundle.resources 打进安装包；默认检查会重新生成比对，依赖变了没更新就失败。
//
// 用法：node desktop/scripts/check-licenses.mjs [--list] [--native-dir <目录>] [--notices]
//   --list 打印每种许可的依赖数；--notices 重新生成 THIRD_PARTY_NOTICES.txt
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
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

/** 不经 cargo 的原生依赖（静态链接进可执行文件） */
export const NATIVE = [
  {
    name: 'libvpx',
    // mac：build-libvpx.sh 固定的版本；Windows：vcpkg 端口给的版本（端口没锁版本，CI 用 spdx 核对，变了要改这里）
    version: '1.17.0',
    winVersion: '1.16.0',
    license: 'BSD-3-Clause',
    use: 'VP8 解码（原生控制端看 Electron 被控端的画面），只编 VP8 解码器、静态链接',
    source: 'https://github.com/webmproject/libvpx（mac：scripts/build-libvpx.sh 固定版本 + sha256；Windows：vcpkg libvpx:x64-windows-static-md）',
    files: ['licenses/libvpx/LICENSE', 'licenses/libvpx/PATENTS'],
  },
];
const NOTICES = path.join(DESKTOP, 'THIRD_PARTY_NOTICES.txt');

/** 原生依赖登记的版本与构建脚本一致、许可在白名单里、声明文件都在 */
function checkNativeManifest(bad) {
  const vpx = NATIVE.find((n) => n.name === 'libvpx');
  const sh = fs.readFileSync(path.join(DESKTOP, 'scripts', 'build-libvpx.sh'), 'utf8').match(/^VER=(\S+)/m)?.[1];
  const rs = fs.readFileSync(path.join(DESKTOP, 'crates', 'ppdesk-viewer', 'build.rs'), 'utf8').match(/VPX_VERSION: &str = "([^"]+)"/)?.[1];
  if (sh !== vpx.version || rs !== vpx.version) bad.push(`libvpx 版本不一致：登记 ${vpx.version}，build-libvpx.sh ${sh}，build.rs ${rs}`);
  for (const n of NATIVE) {
    if (!allowed(n.license)) bad.push(`${n.name} ${n.version}：${n.license}`);
    for (const f of n.files) if (!fs.existsSync(path.join(DESKTOP, f))) bad.push(`${n.name}：缺声明文件 ${f}`);
  }
}

/** 核对实际链接的 libvpx：mac 自编的带 LICENSE/PATENTS；vcpkg 的看 spdx 里的版本和许可 */
function checkNativeDir(dir, bad) {
  const spdx = path.join(dir, 'share', 'libvpx', 'vcpkg.spdx.json');
  if (fs.existsSync(spdx)) {
    const j = JSON.parse(fs.readFileSync(spdx, 'utf8'));
    const pkg = (j.packages || []).find((p) => p.name === 'libvpx') || {};
    const lic = pkg.licenseConcluded && pkg.licenseConcluded !== 'NOASSERTION' ? pkg.licenseConcluded : pkg.licenseDeclared;
    console.log(`vcpkg libvpx：版本 ${pkg.versionInfo}，许可 ${lic}`);
    if (!lic || !allowed(lic)) bad.push(`vcpkg 的 libvpx 许可变成了 ${lic}`);
    if (!/^1\./.test(String(pkg.versionInfo))) bad.push(`vcpkg 的 libvpx 版本 ${pkg.versionInfo} 不是 1.x（结构体布局按 1.x 手写，需核对 vpx.rs 的 ABI 版本）`);
    const want = NATIVE.find((n) => n.name === 'libvpx').winVersion;
    // vcpkg 的 versionInfo 带移植修订号（如 1.16.0#3），只比上游版本
    if (String(pkg.versionInfo).replace(/#\d+$/, '') !== want) bad.push(`vcpkg 的 libvpx 版本 ${pkg.versionInfo} 与第三方声明登记的 Windows 版本 ${want} 不同：请改 check-licenses.mjs 的 winVersion 并重新生成 THIRD_PARTY_NOTICES.txt`);
    return;
  }
  const lic = path.join(dir, 'LICENSE');
  if (!fs.existsSync(lic) || !fs.existsSync(path.join(dir, 'PATENTS'))) {
    bad.push(`${dir} 下没有 LICENSE / PATENTS（不是 build-libvpx.sh 的产物？）`);
    return;
  }
  const norm = (f) => fs.readFileSync(f, 'utf8').replace(/\r\n/g, '\n');
  if (norm(lic) !== norm(path.join(DESKTOP, 'licenses', 'libvpx', 'LICENSE'))) bad.push('链接的 libvpx 的 LICENSE 与 licenses/libvpx/LICENSE 不同（许可变了？）');
  console.log(`libvpx（${dir}）许可文件与登记一致`);
}

const LICENSE_FILE = /^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT|UNLICENSE)([-._].*)?$/i;

/** 生成第三方声明文本（内容只取决于 Cargo.lock 和登记的原生依赖，可重复生成比对） */
function buildNotices(meta, members) {
  const out = [
    'PP远程（Rust 版）第三方软件声明 / Third-party notices',
    '',
    '本程序以 AGPL-3.0-only 发布（见 LICENSE）。以下第三方组件按各自许可随本程序以二进制形式分发，按其要求附上版权与许可声明。',
    '本文件由 desktop/scripts/check-licenses.mjs --notices 生成，请勿手改。',
    '',
    '=== 原生库（静态链接）===',
    '',
  ];
  for (const n of NATIVE) {
    const ver = n.winVersion && n.winVersion !== n.version ? `${n.version}（macOS）/ ${n.winVersion}（Windows）` : n.version;
    out.push(`--- ${n.name} ${ver}（${n.license}）`, `用途：${n.use}`, `来源：${n.source}`, '');
    for (const f of n.files) out.push(`[${path.basename(f)}]`, fs.readFileSync(path.join(DESKTOP, f), 'utf8').replace(/\r\n/g, '\n').trim(), '');
  }
  out.push('=== Rust 依赖（cargo，全部平台）===', '');
  const texts = new Map(); // 规范化文本（空白折叠）→ { 原文, 用到它的包 }
  const list = [];
  const pkgs = meta.packages.filter((p) => !members.has(p.id)).sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
  for (const p of pkgs) {
    list.push(`${p.name} ${p.version} — ${p.license || '(见许可文件)'}${p.repository ? ' — ' + p.repository : ''}`);
    const dir = path.dirname(p.manifest_path);
    let files = [];
    try {
      files = fs.readdirSync(dir).filter((f) => LICENSE_FILE.test(f) && fs.statSync(path.join(dir, f)).isFile()).sort();
    } catch {
      /* 源码不在本机（没 fetch）：只列名字 */
    }
    if (p.license_file && !files.includes(path.basename(p.license_file))) files.push(path.basename(p.license_file));
    for (const f of files) {
      let t;
      try {
        t = fs.readFileSync(path.join(dir, f), 'utf8').replace(/\r\n/g, '\n').trim();
      } catch {
        continue;
      }
      const k = t.replace(/\s+/g, ' ');
      if (!texts.has(k)) texts.set(k, { t, who: [] });
      texts.get(k).who.push(`${p.name} ${p.version}（${f}）`);
    }
  }
  out.push(...list, '', '=== 许可文本（相同文本只列一次，前面是用到它的包）===', '');
  for (const { t, who } of texts.values()) out.push('-'.repeat(72), who.join('、'), '', t, '');
  return out.join('\n') + '\n';
}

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
  checkNativeManifest(bad);
  const nd = process.argv.indexOf('--native-dir');
  if (nd > 0 && process.argv[nd + 1]) checkNativeDir(process.argv[nd + 1], bad);
  const notices = buildNotices(meta, members);
  if (process.argv.includes('--notices')) {
    fs.writeFileSync(NOTICES, notices);
    console.log(`已生成 ${path.relative(DESKTOP, NOTICES)}（${(notices.length / 1024).toFixed(0)} KB）`);
  } else if (!fs.existsSync(NOTICES) || fs.readFileSync(NOTICES, 'utf8').replace(/\r\n/g, '\n') !== notices) {
    bad.push('THIRD_PARTY_NOTICES.txt 不是最新的（依赖变了）：运行 node scripts/check-licenses.mjs --notices 后提交');
  }
  if (bad.length) {
    console.error('以下依赖的许可不在白名单（与 AGPL-3.0-only 兼容）里：\n  ' + bad.join('\n  '));
    process.exit(1);
  }
  console.log(`依赖许可检查通过：${meta.packages.length} 个包（含本项目 ${members.size} 个）`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
