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

// 手机外壳（mobile-viewer.js）运行时依赖的共享页面结构：桌面端改名 / 改结构而这里没跟上时，手机上只会静默失效
// （画质 / 显示器点了没反应、组合键菜单是空的……），桌面端 e2e 也测不出来，所以构建时逐条核对。
// [说明, 'html' | 'js', 必须出现的文本]
const VIEWER_CONTRACT = [
  ['画质菜单：流畅', 'html', 'data-quality="smooth"'],
  ['画质菜单：均衡', 'html', 'data-quality="balanced"'],
  ['画质菜单：高清', 'html', 'data-quality="hd"'],
  ['剪贴板同步按钮', 'html', 'id="btn-clip" data-action="clip"'],
  ['断开按钮', 'html', 'id="btn-disconnect" data-action="disconnect"'],
  ['网络状态（.tb-peer.warn）', 'html', 'class="tb-peer"'],
  ['网络不佳时加 warn', 'js', "classList.add('warn')"],
  ['验证码错误时加 invalid', 'js', "classList.toggle('invalid'"],
  ['显示器菜单项 [data-display-id]', 'js', 'dataset.displayId = '],
  ['显示器菜单点击', 'js', "closest('[data-display-id]')"],
  ['组合键菜单项 #keys-list [data-combo]', 'js', 'dataset.combo = '],
  ['组合键菜单点击', 'js', "closest('[data-combo]')"],
  ['可插拔点 EDViewer', 'js', 'window.EDViewer = Object.freeze({'],
  ['EDViewer.input', 'js', 'input: hookInput'],
  ['EDViewer.sendClip', 'js', 'sendClip: function'],
  ['EDViewer.background', 'js', 'background: function'],
  ['EDViewer.setKeyFilter', 'js', 'setKeyFilter: function'],
  ["EDViewer.on('phase')", 'js', "notifyHooks('phase')"],
  ["EDViewer.on('cursor')", 'js', "notifyHooks('cursor')"],
  ["EDViewer.on('displays')", 'js', "notifyHooks('displays')"],
  ["EDViewer.on('released')", 'js', "notifyHooks('released')"],
  ["EDViewer.on('key-up')", 'js', "notifyHooks('key-up')"],
];

/** 核对共享 viewer 页面的结构（VIEWER_CONTRACT + mobile-viewer.js 里用到的每个非 m- 开头的元素 id） */
export function checkViewerContract() {
  const html = fs.readFileSync(path.join(DESKTOP, 'viewer', 'viewer.html'), 'utf8');
  const js = fs.readFileSync(path.join(DESKTOP, 'viewer', 'viewer.js'), 'utf8');
  const mv = fs.readFileSync(path.join(SRC, 'viewer', 'mobile-viewer.js'), 'utf8');
  const problems = [];
  for (const [what, where, text] of VIEWER_CONTRACT) {
    if (!(where === 'html' ? html : js).includes(text)) problems.push(`${what}：viewer.${where} 里找不到「${text}」`);
  }
  const ids = new Set();
  for (const m of mv.matchAll(/\$\('([\w-]+)'\)/g)) ids.add(m[1]);
  for (const m of mv.matchAll(/querySelector(?:All)?\('#([\w-]+)/g)) ids.add(m[1]);
  for (const m of mv.matchAll(/click: '#([\w-]+)/g)) ids.add(m[1]);
  for (const id of ids) {
    if (id.startsWith('m-')) continue; // 手机外壳自己的元素
    if (!html.includes(`id="${id}"`)) problems.push(`mobile-viewer.js 用到的 #${id} 在 viewer.html 里没有`);
  }
  return { problems, checked: VIEWER_CONTRACT.length + ids.size };
}

/**
 * @param {{dev?: boolean, devServer?: string}} [opts] dev：本地联调构建（允许 ws://、?server=）；devServer：本地联调构建的默认信令服务器（如 ws://10.0.2.2:8878），只能由 sync.mjs --dev 传入；
 *   正式构建不传，默认服务器是 wss://desk.prompt2app.dev
 */
export async function build(opts = {}) {
  const devServer = opts.devServer || '';
  const dev = !!opts.dev || !!devServer;
  if (devServer && !/^wss?:\/\/[^\s/?#]+(\/[^\s]*)?$/i.test(devServer)) throw new Error('构建失败：--server 地址不合法：' + devServer);
  const i18n = checkI18n();
  if (i18n.problems.length) throw new Error('构建失败：三语文案缺失 ' + i18n.problems.length + ' 处：\n  ' + i18n.problems.join('\n  '));
  console.log(`[build] 三语文案齐全：${i18n.keys} 个 key；共享远程画面页 ${i18n.viewerTexts} 条中文都有译文`);
  const contract = checkViewerContract();
  if (contract.problems.length) {
    throw new Error('构建失败：共享远程画面页的结构与手机外壳对不上 ' + contract.problems.length + ' 处（桌面端改了 viewer.html / viewer.js？请同步修改 mobile/src/viewer/mobile-viewer.js 与本文件 VIEWER_CONTRACT）：\n  ' + contract.problems.join('\n  '));
  }
  console.log(`[build] 共享远程画面页结构核对通过（${contract.checked} 项）`);
  fs.rmSync(WWW, { recursive: true, force: true });
  fs.mkdirSync(path.join(WWW, 'js'), { recursive: true });

  // 1. 「主进程」：认证 + 信令 + 控制端会话管理（桌面端 auth.js / signaling.js 原样打包）
  await esbuild.build({
    ...nodeShimOptions(),
    entryPoints: [path.join(SRC, 'core', 'index.js')],
    format: 'iife',
    globalName: 'PPCore',
    outfile: path.join(WWW, 'js', 'core.js'),
    // 正式构建：__PPDESK_DEV_BUILD__ = false，只认 wss://、忽略 ?server=（src/core/store.js）
    define: { __PPDESK_DEV_BUILD__: String(dev), ...(devServer ? { __PPDESK_DEV_SERVER__: JSON.stringify(devServer) } : {}) },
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

  // 3. 共享的控制端页面：桌面端 viewer.html / viewer.css / viewer.js / rtc-common.js 原样打包，
  //    只在 viewer.html 里插入手机端的「preload」（bridge.js，提供 window.ppdesk）、手机样式与触控/键盘脚本。
  //    桌面端是 Electron 自带的新 Chromium，手机上是系统 WebView（minWebViewVersion 100，见 capacitor.config.json）：
  //    脚本按 chrome100 语法降级（不改逻辑、不打包、不压缩），桌面端用了新语法也不会在旧 WebView 上白屏
  await transformScript(path.join(DESKTOP, 'common', 'rtc-common.js'), path.join(WWW, 'common', 'rtc-common.js'));
  await transformScript(path.join(DESKTOP, 'viewer', 'viewer.js'), path.join(WWW, 'viewer', 'viewer.js'));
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

  // 4. 主界面（error.html：系统 WebView 低于 minWebViewVersion 时 Capacitor 显示的页面，即 server.errorPath）
  for (const f of ['app.css', 'error.html']) copy(path.join(SRC, 'app', f), path.join(WWW, f));
  // 正式构建的内容安全策略不允许页面连明文 ws://（联调构建要连本机测试服务器，保留 ws:）
  let index = fs.readFileSync(path.join(SRC, 'app', 'index.html'), 'utf8');
  if (!dev) index = mustReplace(index, "connect-src 'self' ws: wss:;", "connect-src 'self' wss:;", rel(path.join(SRC, 'app', 'index.html')));
  write(path.join(WWW, 'index.html'), index);
  copy(path.join(ROOT, 'src', 'renderer', 'assets', 'logo.svg'), path.join(WWW, 'assets', 'logo.svg'));
  for (const p of ['mac', 'win', 'linux']) copy(path.join(DESKTOP, 'assets', `platform-${p}.svg`), path.join(WWW, 'assets', `platform-${p}.svg`));

  // 5. 许可：AGPL 全文与第三方许可声明随包分发
  copy(path.join(ROOT, 'LICENSE'), path.join(WWW, 'LICENSE.txt'));
  write(path.join(WWW, 'THIRD_PARTY_NOTICES.txt'), thirdPartyNotices());

  // 联调构建标记：安卓 release 构建检查到它就失败（app/build.gradle checkReleaseWebAssets）
  if (dev) write(path.join(WWW, 'ppdesk-dev-build.txt'), `本地联调构建，不能发布。默认信令服务器：${devServer || '（正式服务器）'}\n`);

  const n = countFiles(WWW);
  console.log(`[build] www/ 已生成（${n} 个文件）`);
}

async function transformScript(from, to) {
  const code = fs.readFileSync(from, 'utf8');
  const r = await esbuild.transform(code, { loader: 'js', target: 'chrome100', sourcefile: rel(from), legalComments: 'inline', logLevel: 'warning' });
  write(to, r.code);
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
