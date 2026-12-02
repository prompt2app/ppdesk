// SPDX-License-Identifier: AGPL-3.0-only
// 构建 www/ 并同步进安卓工程（cap sync android）。
//   node scripts/sync.mjs        正式配置：只允许 wss://（加密）信令服务器
//   node scripts/sync.mjs --dev  本地联调：允许页面连 ws://10.0.2.2:端口（模拟器访问本机的测试信令服务器）、可用 chrome://inspect 调试。
//                                只改这次同步写进安卓工程的配置，capacitor.config.json 本身不变；正式打包前再跑一次不带 --dev 的同步即可还原。
import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { MOBILE } from './esbuild-common.mjs';
import { build } from './build.mjs';

const dev = process.argv.includes('--dev');
const CONFIG = path.join(MOBILE, 'capacitor.config.json');

await build();
const original = fs.readFileSync(CONFIG, 'utf8');
try {
  if (dev) {
    const c = JSON.parse(original);
    c.android = { ...c.android, allowMixedContent: true, webContentsDebuggingEnabled: true };
    c.server = { ...(c.server || {}), cleartext: true };
    fs.writeFileSync(CONFIG, JSON.stringify(c, null, 2) + '\n');
    console.log('[sync] 本地联调配置：允许 ws:// 明文信令（只用于测试）');
  }
  const r = spawnSync(process.platform === 'win32' ? 'npx.cmd' : 'npx', ['cap', 'sync', 'android'], { cwd: MOBILE, stdio: 'inherit' });
  if (r.status !== 0) process.exit(r.status || 1);
} finally {
  fs.writeFileSync(CONFIG, original);
}
