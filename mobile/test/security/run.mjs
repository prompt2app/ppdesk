// SPDX-License-Identifier: AGPL-3.0-only
// 手机端 SDP 指纹安全测试：与桌面端 npm run test:security 同一套构造（test/security/sdp-fingerprint/page.js、constructs.js，
// 共 400+ 种 SDP 改写，含 Rust 版 3aa1588 的构造），但 auth.js 用**手机端的打包方式**（crypto / Buffer 换成
// @noble/hashes + buffer 垫片，与 www/js/core.js 相同），在 Electron 自带的 Chromium（与安卓 WebView 同一套 WebRTC / SDP 解析器）里
// 建真实的 RTCPeerConnection（受害端 + 合法对端 + 中间人）检查：
//   1) fmac 能通过的构造，严格检查（auth.verifySignedSdp）是否拦下；
//   2) 三层检查（严格检查 / 解析后指纹核对 / getStats 证书核对）是否都放行却与中间人握手；
//   3) 基线与正常连接不误拒。
// 退出码：0 未发现可利用构造；1 有可利用构造；3 基线不成立。
// 隐藏窗口，不占端口，不抢焦点。
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';
import { spawn } from 'node:child_process';
import { ROOT, nodeShimOptions } from '../../scripts/esbuild-common.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const rootRequire = createRequire(path.join(ROOT, 'package.json'));
const ELECTRON = rootRequire('electron'); // electron 包导出的是可执行文件路径
const PAGE = path.join(ROOT, 'test', 'security', 'sdp-fingerprint', 'page.js');

// 1. 打包：桌面端安全测试页原样，auth.js / rtc-common.js 走手机端打包（crypto → @noble/hashes 垫片，Buffer → buffer 包）
const opts = nodeShimOptions();
const out = await esbuild.build({ ...opts, entryPoints: [PAGE], format: 'iife', write: false, external: ['electron'] });
const bundle = out.outputFiles[0].text;
if (/require\("(crypto|buffer)"\)/.test(bundle)) throw new Error('打包结果里还有 Node 的 crypto / buffer');
if (!/noble|sha256/i.test(bundle)) throw new Error('打包结果里没有手机端哈希垫片');
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-mobile-sec-'));
fs.writeFileSync(path.join(dir, 'page.js'), bundle);
// 页面里把 Node 的 Buffer / crypto 藏起来，确保 auth.js 只能用打包进来的垫片
fs.writeFileSync(path.join(dir, 'page.html'), '<!DOCTYPE html><meta charset="utf-8"><title>sdp-fingerprint (mobile)</title>' +
  '<script>window.Buffer = undefined; globalThis.Buffer = undefined;</script><body><script src="page.js"></script></body>');

// 2. 在 Electron 隐藏窗口里跑
const env = { ...process.env };
delete env.ELECTRON_RUN_AS_NODE;
const child = spawn(ELECTRON, [path.join(HERE, 'electron-main.cjs'), path.join(dir, 'page.html')], { env, stdio: ['ignore', 'pipe', 'inherit'] });
let buf = '';
let res = null;
child.stdout.on('data', (d) => {
  buf += d;
  let i;
  while ((i = buf.indexOf('\n')) >= 0) {
    const line = buf.slice(0, i);
    buf = buf.slice(i + 1);
    if (line.startsWith('@@RESULT@@')) res = JSON.parse(line.slice(10));
    else if (line.trim()) console.log(line);
  }
});
const exitCode = await new Promise((r) => child.on('exit', r));
fs.rmSync(dir, { recursive: true, force: true });
if (!res) {
  console.error('安全测试没有给出结果，Electron 退出码', exitCode);
  process.exit(2);
}
if (process.argv.includes('--json')) fs.writeFileSync(path.join(os.tmpdir(), 'ppdesk-mobile-security.json'), JSON.stringify(res, null, 2));
const bad = res.rows.filter((r) => r.exploitable || r.bypassGuard);
const s = res.sanity || {};
const n = s.normal || {};
const sane = s.evilConnects && !s.legitConnects && s.evilCertRejected && n.connected && n.guardOk && n.renderOk && n.certOk;
console.log('\n==== 结论（手机端打包的 auth.js）====');
console.log('构造总数', res.rows.length, '，fmac 能通过且 Chromium 接受的', res.rows.filter((r) => r.macOk && r.accepted).length,
  '，严格检查放行的', res.rows.filter((r) => r.guardOk).length);
console.log('基线：中间人不改指纹时连上 =', s.evilConnects, '；只放合法指纹时连上 =', s.legitConnects, '；与中间人握手时证书核对拒绝 =', s.evilCertRejected);
console.log('正常连接（不误拒）：', JSON.stringify(n));
console.log(bad.length ? '可利用的构造：' + bad.map((r) => r.dir + '/' + r.name).join('; ') : '未发现可利用的构造');
process.exit(bad.length ? 1 : sane ? 0 : 3);
