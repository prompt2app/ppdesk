// SPDX-License-Identifier: AGPL-3.0-only
// 手机端安全测试的运行壳：在 Electron 的 Chromium（与安卓 WebView 同源的 WebRTC / SDP 解析器）隐藏窗口里
// 加载 run.mjs 打包好的页面（auth.js 用手机端的垫片打包），收集结果。用 Electron 而不是 Playwright 的 Chromium，
// 是因为后者没有媒体权限时只用默认路由网卡（本机若开了代理 TUN 模式，同机两个 PeerConnection 连不上）。
'use strict';
const { app, BrowserWindow, ipcMain } = require('electron');

const pageFile = process.argv[process.argv.length - 1];
app.commandLine.appendSwitch('disable-gpu');
app.commandLine.appendSwitch('js-flags', '--expose-gc');
app.commandLine.appendSwitch('disable-features', 'WebRtcHideLocalIpsWithMdns');
if (app.dock) app.dock.hide();

app.whenReady().then(() => {
  const win = new BrowserWindow({
    show: false,
    // 页面里只有 require('electron')（ipcRenderer）走 Node；auth.js 的 crypto / Buffer 都已打包成手机端垫片
    webPreferences: { nodeIntegration: true, contextIsolation: false, sandbox: false, backgroundThrottling: false },
  });
  const timer = setTimeout(() => { console.error('超时'); app.exit(2); }, 15 * 60 * 1000);
  ipcMain.on('log', (_e, s) => console.log(s));
  ipcMain.on('done', (_e, res) => {
    clearTimeout(timer);
    process.stdout.write('\n@@RESULT@@' + JSON.stringify(res) + '\n', () => app.exit(0));
  });
  win.loadFile(pageFile);
});
