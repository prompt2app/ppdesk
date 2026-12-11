// 把 Electron 版界面 src/renderer/{app,viewer,overlay,common,assets} 同步到 desktop/ui/，
// 并给每个 html 在第一个业务脚本前插入 /bridge/ppdesk-bridge.js（window.ppdesk → Tauri invoke/event）。
// desktop/ui/bridge/ 是唯一手写的部分，不会被覆盖；其余都是生成物，不要手改。
// 用法：node desktop/scripts/sync-ui.mjs [--check]（--check：只检查是否已同步，不一致时退出码 1）
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SRC = path.resolve(DESKTOP, '..', 'src', 'renderer');
const OUT = path.join(DESKTOP, 'ui');
const DIRS = ['app', 'viewer', 'overlay', 'common', 'assets'];
const BRIDGE_TAG = '<script src="/bridge/ppdesk-bridge.js"></script>';
// Tauri IPC 走自定义协议（mac/Linux 为 ipc://localhost，Windows 为 http://ipc.localhost），页面 CSP 需要放行
// Tauri IPC 走自定义协议（mac/Linux 为 ipc://localhost，Windows 为 http://ipc.localhost），页面 CSP 的 connect-src 必须放行。
// 源页面可能已有自己的 connect-src（如「反馈问题」SDK 要连 prompt2app.cn）：有就把 IPC 加进去，没有才补整条。
const CSP_IPC = "ipc: http://ipc.localhost";

function withIpc(cspContent) {
  if (/ipc:/.test(cspContent)) return cspContent;
  if (/connect-src/.test(cspContent)) return cspContent.replace(/connect-src([^;]*)/, (_m, list) => `connect-src${list} ${CSP_IPC}`);
  return cspContent + "; connect-src 'self' " + CSP_IPC;
}

function transformHtml(text, file) {
  let out = text;
  const csp = /(<meta http-equiv="Content-Security-Policy" content=")([^"]*)(")/;
  if (!csp.test(out)) throw new Error(`${file}：找不到 CSP meta`);
  out = out.replace(csp, (_m, a, c, b) => a + withIpc(c) + b);
  const idx = out.indexOf('<script');
  if (idx === -1) throw new Error(`${file}：找不到 <script>`);
  out = out.slice(0, idx) + BRIDGE_TAG + '\n  ' + out.slice(idx);
  return out;
}

function walk(dir) {
  const list = [];
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) list.push(...walk(p));
    else list.push(p);
  }
  return list;
}

const check = process.argv.includes('--check');
const expected = new Map();
for (const d of DIRS) {
  for (const f of walk(path.join(SRC, d))) {
    const rel = path.relative(SRC, f);
    let data = fs.readFileSync(f);
    if (f.endsWith('.html')) data = Buffer.from(transformHtml(data.toString('utf8'), rel), 'utf8');
    expected.set(rel, data);
  }
}

let diff = 0;
for (const [rel, data] of expected) {
  const dst = path.join(OUT, rel);
  const cur = fs.existsSync(dst) ? fs.readFileSync(dst) : null;
  if (cur && cur.equals(data)) continue;
  diff++;
  if (check) {
    console.error('未同步：ui/' + rel.split(path.sep).join('/'));
    continue;
  }
  fs.mkdirSync(path.dirname(dst), { recursive: true });
  fs.writeFileSync(dst, data);
}
// 删除源里已不存在的文件（bridge 目录除外）
for (const d of DIRS) {
  const root = path.join(OUT, d);
  if (!fs.existsSync(root)) continue;
  for (const f of walk(root)) {
    const rel = path.relative(OUT, f);
    if (expected.has(rel)) continue;
    diff++;
    if (check) console.error('多余：ui/' + rel.split(path.sep).join('/'));
    else fs.rmSync(f);
  }
}
if (check && diff) {
  console.error(`desktop/ui 与 src/renderer 不一致（${diff} 处），请运行 node desktop/scripts/sync-ui.mjs`);
  process.exit(1);
}
console.log(check ? 'desktop/ui 已同步' : `已同步 ${expected.size} 个文件（更新 ${diff} 处）`);
