// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端构建：把共享代码（桌面端 src/renderer/common、src/renderer/viewer、src/main/auth.js、signaling.js）
// 与手机专有代码（mobile/src）打进 www/，再由 `cap sync android` 拷进安卓工程。
// 共享代码只引用、不复制：桌面端改了 viewer.js / rtc-common.js / auth.js，重新构建手机端就跟着变。
import fs from 'node:fs';
import path from 'node:path';
import * as esbuild from 'esbuild';
import { MOBILE, ROOT, nodeShimOptions } from './esbuild-common.mjs';
import { checkI18n } from './check-i18n.mjs';

const WWW = path.join(MOBILE, 'www');
const SRC = path.join(MOBILE, 'src');
const DESKTOP = path.join(ROOT, 'src', 'renderer');

function rel(p) {
  return path.relative(ROOT, p);
}

function copy(from, to) {
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.copyFileSync(from, to);
}

function write(to, text) {
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.writeFileSync(to, text);
}

/** 必须找到的替换：找不到说明桌面端页面结构变了，构建直接失败，免得悄悄打出坏包 */
function mustReplace(text, from, to, what) {
  if (!text.includes(from)) throw new Error(`构建失败：在 ${what} 里找不到「${from.trim()}」，桌面端页面结构可能变了，请同步修改 mobile/scripts/build.mjs`);
  return text.replace(from, to);
}

/**
 * @param {{devServer?: string}} [opts] devServer：本地联调构建的默认信令服务器（如 ws://10.0.2.2:8878），只能由 sync.mjs --dev 传入；
 *   正式构建不传，默认服务器是 wss://desk.prompt2app.dev
 */
export async function build(opts = {}) {
  const devServer = opts.devServer || '';
  if (devServer && !/^wss?:\/\/[^\s/?#]+(\/[^\s]*)?$/i.test(devServer)) throw new Error('构建失败：--server 地址不合法：' + devServer);
  const i18n = checkI18n();
  if (i18n.problems.length) throw new Error('构建失败：三语文案缺失 ' + i18n.problems.length + ' 处：\n  ' + i18n.problems.join('\n  '));
  console.log(`[build] 三语文案齐全：${i18n.keys} 个 key，0 缺失`);
  fs.rmSync(WWW, { recursive: true, force: true });
  fs.mkdirSync(path.join(WWW, 'js'), { recursive: true });

  // 1. 「主进程」：认证 + 信令 + 控制端会话管理（桌面端 auth.js / signaling.js 原样打包）
  await esbuild.build({
    ...nodeShimOptions(),
    entryPoints: [path.join(SRC, 'core', 'index.js')],
    format: 'iife',
    globalName: 'PPCore',
    outfile: path.join(WWW, 'js', 'core.js'),
    define: devServer ? { __PPDESK_DEV_SERVER__: JSON.stringify(devServer) } : {},
  });
  if (devServer) console.log(`[build] 本地联调构建：默认信令服务器 ${devServer}`);

  // 2. 手机专有的纯逻辑模块（手势、按键、i18n）与界面脚本
  await esbuild.build({
    entryPoints: [path.join(SRC, 'app', 'app.js')],
    bundle: true,
    format: 'iife',
    target: ['chrome100'],
    outfile: path.join(WWW, 'js', 'app.js'),
    logLevel: 'warning',
  });
  await esbuild.build({
    entryPoints: [path.join(SRC, 'viewer', 'mobile-viewer.js')],
    bundle: true,
    format: 'iife',
    target: ['chrome100'],
    outfile: path.join(WWW, 'viewer', 'mobile-viewer.js'),
    logLevel: 'warning',
  });
  copy(path.join(SRC, 'viewer', 'bridge.js'), path.join(WWW, 'viewer', 'bridge.js'));

  // 3. 共享的控制端页面：桌面端 viewer.html / viewer.css / viewer.js / rtc-common.js 原样拷贝，
  //    只在 viewer.html 里插入手机端的「preload」（bridge.js，提供 window.ppdesk）、手机样式与触控/键盘脚本
  copy(path.join(DESKTOP, 'common', 'rtc-common.js'), path.join(WWW, 'common', 'rtc-common.js'));
  copy(path.join(DESKTOP, 'viewer', 'viewer.js'), path.join(WWW, 'viewer', 'viewer.js'));
  copy(path.join(DESKTOP, 'viewer', 'viewer.css'), path.join(WWW, 'viewer', 'viewer.css'));
  copy(path.join(SRC, 'viewer', 'mobile-viewer.css'), path.join(WWW, 'viewer', 'mobile-viewer.css'));
  let html = fs.readFileSync(path.join(DESKTOP, 'viewer', 'viewer.html'), 'utf8');
  const what = rel(path.join(DESKTOP, 'viewer', 'viewer.html'));
  html = mustReplace(html, '<link rel="stylesheet" href="viewer.css">',
    '<meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=1, user-scalable=no, viewport-fit=cover">\n' +
    '  <link rel="stylesheet" href="viewer.css">\n  <link rel="stylesheet" href="mobile-viewer.css">', what);
  html = mustReplace(html, '<script src="../common/rtc-common.js"></script>',
    '<script src="bridge.js"></script>\n  <script src="../common/rtc-common.js"></script>', what);
  html = mustReplace(html, '<script src="viewer.js"></script>',
    '<script src="viewer.js"></script>\n  <script src="mobile-viewer.js"></script>', what);
  html = mustReplace(html, '<body class="state-connecting">', '<body class="state-connecting mobile">', what);
  write(path.join(WWW, 'viewer', 'viewer.html'), html);

  // 4. 主界面
  for (const f of ['index.html', 'app.css']) copy(path.join(SRC, 'app', f), path.join(WWW, f));
  copy(path.join(ROOT, 'src', 'renderer', 'assets', 'logo.svg'), path.join(WWW, 'assets', 'logo.svg'));
  for (const p of ['mac', 'win', 'linux']) copy(path.join(DESKTOP, 'assets', `platform-${p}.svg`), path.join(WWW, 'assets', `platform-${p}.svg`));

  // 5. 许可：AGPL 全文与第三方许可声明随包分发
  copy(path.join(ROOT, 'LICENSE'), path.join(WWW, 'LICENSE.txt'));
  write(path.join(WWW, 'THIRD_PARTY_NOTICES.txt'), thirdPartyNotices());

  const n = countFiles(WWW);
  console.log(`[build] www/ 已生成（${n} 个文件）`);
}

function countFiles(dir) {
  let n = 0;
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) n += e.isDirectory() ? countFiles(path.join(dir, e.name)) : 1;
  return n;
}

/** 打进 www/ 的第三方代码（esbuild 打包的 npm 包 + Capacitor 运行时）的许可声明 */
function thirdPartyNotices() {
  const pkgs = ['buffer', 'base64-js', 'ieee754', 'events', '@noble/hashes', '@capacitor/core', '@capacitor/android',
    '@capacitor/app', '@capacitor/clipboard', '@capacitor/keyboard', '@capacitor/screen-orientation'];
  const out = ['PP远程（PPDesk）手机端使用的第三方软件许可声明', '本程序以 AGPL-3.0-only 发布，源码：https://github.com/prompt2app/ppdesk', ''];
  for (const name of pkgs) {
    const dir = path.join(MOBILE, 'node_modules', name);
    if (!fs.existsSync(dir)) continue;
    const pj = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
    const lic = fs.readdirSync(dir).find((f) => /^licen[cs]e/i.test(f));
    out.push('='.repeat(72), `${name}@${pj.version}（${pj.license || '见下文'}）`, '='.repeat(72));
    out.push(lic ? fs.readFileSync(path.join(dir, lic), 'utf8').trim() : `许可：${pj.license || '未知'}`, '');
  }
  return out.join('\n');
}

if (import.meta.url === `file://${process.argv[1]}`) {
  build().catch((e) => {
    console.error(e.message || e);
    process.exit(1);
  });
}
