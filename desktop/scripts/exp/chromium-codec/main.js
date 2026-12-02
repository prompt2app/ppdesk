// M3 设计小实验（SPEC-RS §18.12 实验 3）：Chromium（Electron）回环 PeerConnection，量 1080p 类屏幕画面下
// VP8 / H.264 的编码、解码耗时与实现名（encoderImplementation / decoderImplementation）。
// 用法（仓库根目录，先 npm ci；Mac 不能锁屏，否则窗口渲染暂停、测不出来）：
//   CODEC=VP8  node_modules/.bin/electron desktop/scripts/exp/chromium-codec/main.js
//   CODEC=H264 node_modules/.bin/electron desktop/scripts/exp/chromium-codec/main.js
//   CODEC=H264 node_modules/.bin/electron desktop/scripts/exp/chromium-codec/main.js --disable-accelerated-video-encode   # 模拟无硬件编码（OpenH264）
// 可选环境变量：W、H（默认 1920×1080）、SECS（采样秒数，默认 12）。窗口不显示、不抢焦点。
const { app, BrowserWindow } = require('electron');
const path = require('path');
app.commandLine.appendSwitch('disable-renderer-backgrounding');
app.commandLine.appendSwitch('disable-background-timer-throttling');
app.commandLine.appendSwitch('disable-backgrounding-occluded-windows');
const codec = process.env.CODEC || 'VP8';
const W = +(process.env.W || 1920);
const H = +(process.env.H || 1080);
const SECS = +(process.env.SECS || 12);
app.whenReady().then(async () => {
  const timer = setTimeout(() => { console.error('超时（Mac 锁屏时窗口不渲染）'); app.exit(2); }, (SECS + 30) * 1000);
  const win = new BrowserWindow({ show: false, width: 400, height: 300, webPreferences: { backgroundThrottling: false } });
  await win.loadFile(path.join(__dirname, 'page.html'));
  const r = await win.webContents.executeJavaScript(`run(${JSON.stringify(codec)}, ${W}, ${H}, ${SECS})`);
  clearTimeout(timer);
  console.log(JSON.stringify({ codec, W, H, args: process.argv.slice(2).join(' '), ...r }));
  app.quit();
});
