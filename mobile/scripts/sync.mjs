// SPDX-License-Identifier: AGPL-3.0-only
// 构建 www/ 并同步进安卓工程（cap sync android）。
//   node scripts/sync.mjs        正式配置：只允许 wss://（加密）信令服务器
//   node scripts/sync.mjs --dev [--server=ws://10.0.2.2:8878]
//                                本地联调：允许页面连 ws://10.0.2.2:端口（模拟器访问本机的测试信令服务器）、可用 chrome://inspect 调试。
//                                --server（或环境变量 PPDESK_DEV_SERVER）把新装 App 的默认信令服务器设成本机测试服务器，
//                                不带就仍是正式服务器（可在设置里改）。正式构建（不带 --dev）忽略这两个参数。
//                                只改这次同步写进安卓工程的配置，capacitor.config.json 本身不变；正式打包前再跑一次不带 --dev 的同步即可还原
//                                （npm run android:release 会先做正式同步；联调配置还在时 gradle 的 release 构建直接失败，见 app/build.gradle）。
import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { MOBILE } from './esbuild-common.mjs';
import { build } from './build.mjs';

const dev = process.argv.includes('--dev');
const serverArg = process.argv.find((a) => a.startsWith('--server='));
const devServer = dev ? (serverArg ? serverArg.slice('--server='.length) : process.env.PPDESK_DEV_SERVER || '') : '';
if (!dev && (serverArg || process.env.PPDESK_DEV_SERVER)) console.log('[sync] 正式配置：忽略 --server / PPDESK_DEV_SERVER');
const CONFIG = path.join(MOBILE, 'capacitor.config.json');

await build({ devServer, dev });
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
  // cap sync 从 Cordova 模板生成 res/xml/config.xml，里面的 <access origin="*" /> 在 Capacitor 上不生效，
  // 但看上去像「允许所有来源」，这里去掉（导航白名单只看 capacitor.config.json 的 server.allowNavigation，发版检查会确认它没配）
  const cfgXml = path.join(MOBILE, 'android/app/src/main/res/xml/config.xml');
  if (fs.existsSync(cfgXml)) fs.writeFileSync(cfgXml, fs.readFileSync(cfgXml, 'utf8').replace(/^\s*<access origin="\*"\s*\/>\s*\n/gm, ''));
} finally {
  fs.writeFileSync(CONFIG, original);
}
