// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端真机 / 模拟器验收：安装调试版 APK（本地联调配置），在安卓里用真实触摸（adb input）操作，
// 被控端是本机的桌面端 Electron（假屏幕 + 假输入，输入写 input-log.jsonl），信令服务器在本机（模拟器经 10.0.2.2 访问）。
// 页面状态经 WebView 调试接口（chrome devtools 协议，adb forward）读取；远程画面页在同源 iframe 里，从外层页面访问。
//
// 前提：已启动一个模拟器 / 连着一台打开 USB 调试的手机（adb devices 只有一台），已 npm run android:dev 构建好 APK。
// 运行：node test/android/run.mjs        端口只用 8877–8879 里空闲的（信令一个、调试转发一个）
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { spawn, execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const MOBILE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const ROOT = path.resolve(MOBILE, '..');
const { _electron: electron } = createRequire(path.join(ROOT, 'package.json'))('playwright');
const SDK = process.env.ANDROID_HOME || path.join(os.homedir(), 'Library', 'Android', 'sdk');
const ADB = path.join(SDK, 'platform-tools', 'adb');
const APK = path.join(MOBILE, 'android', 'app', 'build', 'outputs', 'apk', 'debug', 'app-debug.apk');
const PKG = 'dev.prompt2app.ppdesk.mobile';
const SHOTS = path.join(MOBILE, 'test', 'screenshots');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-android-'));
const DIR_A = path.join(TMP, 'host');
fs.mkdirSync(SHOTS, { recursive: true });

const cleanups = [];
let step = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.log(`[android ${new Date().toISOString().slice(11, 23)}]`, ...a);
const stepLog = (s) => log(`步骤 ${++step}：${s}`);
function assert(c, m) { if (!c) throw new Error('断言失败：' + m); }
async function waitFor(fn, desc, timeout = 20000, interval = 200) {
  const t0 = Date.now();
  let last;
  while (Date.now() - t0 < timeout) {
    try { last = await fn(); if (last) return last; } catch (e) { last = e; }
    await sleep(interval);
  }
  throw new Error(`等待超时（${timeout}ms）：${desc}${last instanceof Error ? '，' + last.message : ''}`);
}
const adb = (...a) => execFileSync(ADB, a, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();

function portFree(port) {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.once('error', () => resolve(false));
    s.listen(port, '127.0.0.1', () => s.close(() => resolve(true)));
  });
}
async function freePorts(n) {
  const out = [];
  for (const p of [8878, 8879, 8877]) if (out.length < n && (await portFree(p))) out.push(p);
  if (out.length < n) throw new Error('8877–8879 里空闲端口不够');
  return out;
}
function readInputLog() {
  const f = path.join(DIR_A, 'input-log.jsonl');
  return fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)) : [];
}
function screencap(name) {
  try {
    fs.writeFileSync(path.join(SHOTS, `android-${name}.png`), execFileSync(ADB, ['exec-out', 'screencap', '-p']));
  } catch (e) {
    log('截图失败', e.message);
  }
}

/** 极简 CDP 客户端：只用 Runtime.evaluate（WebView 不支持 Playwright 的 connectOverCDP） */
async function cdpConnect(port) {
  const list = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
  const target = list.find((t) => t.type === 'page' && /^https:\/\/localhost/.test(t.url));
  if (!target) throw new Error('找不到 App 页面：' + JSON.stringify(list.map((t) => t.url)));
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
  let id = 0;
  const pending = new Map();
  const errors = [];
  ws.onmessage = (m) => {
    const d = JSON.parse(m.data);
    if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id); }
    if (d.method === 'Runtime.exceptionThrown') errors.push(d.params.exceptionDetails.text + ' ' + ((d.params.exceptionDetails.exception || {}).description || ''));
  };
  const send = (method, params) => new Promise((r) => { const i = ++id; pending.set(i, r); ws.send(JSON.stringify({ id: i, method, params })); });
  await send('Runtime.enable', {});
  async function js(expr) {
    const r = await send('Runtime.evaluate', { expression: `(async () => { ${expr} })()`, awaitPromise: true, returnByValue: true });
    if (r.result && r.result.exceptionDetails) throw new Error('页面执行出错：' + (r.result.exceptionDetails.exception || {}).description);
    return r.result && r.result.result ? r.result.result.value : undefined;
  }
  // 远程画面页（iframe）里执行：w = iframe 的 window，d = 它的 document
  const fjs = (expr) => js(`const fr = document.querySelector('.viewer-frame'); if (!fr) return null; const w = fr.contentWindow, d = w.document; ${expr}`);
  return { js, fjs, errors, close: () => ws.close() };
}

async function main() {
  const devs = adb('devices').split('\n').slice(1).filter((l) => /\tdevice$/.test(l));
  assert(devs.length === 1, '需要正好一台 adb 设备：' + devs.join(', '));
  assert(fs.existsSync(APK), '先 npm run android:dev 构建 APK');
  const [port, cdpPort] = await freePorts(2);

  stepLog(`本机信令服务器（端口 ${port}，模拟器经 10.0.2.2 访问）+ 桌面端被控端`);
  const server = spawn(process.execPath, [path.join(ROOT, 'server', 'index.js')], {
    env: { ...process.env, PORT: String(port), HOST: '127.0.0.1', DATA_FILE: path.join(TMP, 'devices.json'), ICE_SERVERS: '[]' },
    stdio: 'ignore',
  });
  cleanups.push(() => server.kill('SIGTERM'));
  await waitFor(async () => (await fetch(`http://127.0.0.1:${port}/health`)).ok, '信令服务器');
  const env = { ...process.env, PPDESK_SERVER: `ws://127.0.0.1:${port}`, PPDESK_USER_DATA: DIR_A, PPDESK_FAKE_SCREEN: '1', PPDESK_FAKE_INPUT: '1' };
  delete env.ELECTRON_RUN_AS_NODE;
  const A = await electron.launch({ args: [ROOT], cwd: ROOT, env });
  cleanups.push(() => A.close().catch(() => {}));
  const hostMain = await A.firstWindow();
  await A.evaluate(({ clipboard }) => {
    globalThis.__w = [];
    clipboard.readText = () => '';
    clipboard.writeText = (t) => globalThis.__w.push(String(t));
  });
  const idA = await waitFor(async () => {
    const d = ((await hostMain.textContent('#self-id')) || '').replace(/\s/g, '');
    return /^\d{9}$/.test(d) ? d : null;
  }, '被控端 ID');
  await hostMain.click('.allow-switch .switch');
  const code = await waitFor(async () => { const c = (await hostMain.textContent('#self-code')).trim(); return /^[A-Z2-9]{8}$/.test(c) ? c : null; }, '验证码');

  stepLog('安装 APK 并启动');
  adb('install', '-r', APK);
  adb('shell', 'pm', 'clear', PKG);
  try { adb('shell', 'pm', 'grant', PKG, 'android.permission.ACCESS_LOCAL_NETWORK'); } catch (_) { /* 安卓 17 以下没有这个权限 */ }
  adb('shell', 'am', 'start', '-W', '-n', `${PKG}/.MainActivity`);
  const pid = await waitFor(() => adb('shell', 'pidof', PKG), 'App 进程');
  const sock = await waitFor(() => {
    const m = adb('shell', 'cat', '/proc/net/unix').match(new RegExp(`@(webview_devtools_remote_${pid})`));
    return m && m[1];
  }, 'WebView 调试接口（需 --dev 构建）');
  adb('forward', `tcp:${cdpPort}`, `localabstract:${sock}`);
  cleanups.push(() => { try { adb('forward', '--remove', `tcp:${cdpPort}`); } catch (_) { /* ignore */ } });
  const P = await waitFor(() => cdpConnect(cdpPort), 'WebView 调试连接', 20000, 500);
  cleanups.push(() => P.close());
  const ua = await P.js('return navigator.userAgent');
  log('WebView', /Chrome\/[\d.]+/.exec(ua)[0], '安卓', adb('shell', 'getprop', 'ro.build.version.release'));
  await waitFor(() => P.js("return !!document.getElementById('btn-settings')"), '主界面加载');

  stepLog('设置里把信令服务器改成本机测试服务器（ws://10.0.2.2）');
  const dpr = await P.js('return window.devicePixelRatio');
  // 校准：WebView 在状态栏下方（老版本 WebView 由原生加内边距；沉浸式全屏后又没有了），点一下读回 clientX/Y 算出偏移
  const size0 = adb('shell', 'wm', 'size').match(/(\d+)x(\d+)/);
  await sleep(1500); // 启动画面淡出
  let offX = 0;
  let offY = 0;
  async function calibrate(inFrame) {
    const doc = inFrame ? 'd' : 'document';
    const run = inFrame ? P.fjs : P.js;
    await run(`window.__cal = null; ${doc}.addEventListener('pointerdown', (e) => { window.__cal = [e.clientX, e.clientY]; }, { capture: true, once: true });`);
    const calX = Math.round(Number(size0[1]) / 2);
    const calY = Math.round(Number(size0[2]) * 0.8);
    adb('shell', 'input', 'tap', String(calX), String(calY));
    const cal = await waitFor(() => run('return window.__cal'), '校准点击', 5000);
    offX = calX - cal[0] * dpr;
    offY = calY - cal[1] * dpr;
    log(`像素比 ${dpr}，WebView 偏移 ${offX.toFixed(0)},${offY.toFixed(0)}`);
  }
  await calibrate(false);
  // 用真实触摸点按钮：屏幕坐标 = 偏移 + CSS 坐标 × 像素比（iframe 铺满 WebView，坐标与外层一致）
  const toScreen = (x, y) => [String(Math.round(offX + x * dpr)), String(Math.round(offY + y * dpr))];
  // 模拟器上第一次沉浸式全屏会弹系统说明（「向下滑动退出全屏」），测试里预先确认掉（只改模拟器设置）
  try { adb('shell', 'settings', 'put', 'secure', 'immersive_mode_confirmations', 'confirmed'); } catch (_) { /* ignore */ }
  async function tapEl(inFrame, sel) {
    const code = `const el = ${inFrame ? 'd' : 'document'}.querySelector(${JSON.stringify(sel)}); if (!el) return null; const r = el.getBoundingClientRect(); return r.width ? [r.left + r.width / 2, r.top + r.height / 2] : null;`;
    const c = await waitFor(() => (inFrame ? P.fjs(code) : P.js(code)), '元素可见 ' + sel, 5000);
    adb('shell', 'input', 'tap', ...toScreen(c[0], c[1]));
    await sleep(300);
  }
  const phase = () => P.fjs('return w.EDViewer ? w.EDViewer.state().phase : null');
  const homeShown = () => P.js("return !document.getElementById('home').hidden");
  await waitFor(async () => {
    if (await P.js("return !document.getElementById('settings').hidden")) return true;
    await tapEl(false, '#btn-settings');
    return P.js("return !document.getElementById('settings').hidden");
  }, '打开设置', 8000, 500);
  await P.js(`const i = document.getElementById('set-server'); i.value = ${JSON.stringify(`ws://10.0.2.2:${port}`)};`);
  await tapEl(false, '#btn-save');
  await waitFor(async () => String(await P.js("return document.getElementById('status-id').textContent")).replace(/\D/g, '').length === 9, '手机注册上本机服务器');
  screencap('01-home');

  stepLog('输入 ID 和验证码（真实软键盘输入）→ 连接 → 出画面');
  await tapEl(false, '#partner-id');
  adb('shell', 'input', 'text', idA);
  await tapEl(false, '#partner-code');
  adb('shell', 'input', 'text', code);
  await sleep(300);
  assert((await P.js("return document.getElementById('partner-id').value")).replace(/\s/g, '') === idA, '软键盘输入的 ID');
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK'); // 收起软键盘
  await sleep(600);
  const t0 = Date.now();
  await tapEl(false, '#btn-connect');
  await waitFor(async () => (await phase()) === 'streaming', '进入 streaming', 40000);
  await waitFor(() => P.fjs("return d.getElementById('video').videoWidth > 0"), '画面帧', 15000);
  log(`出画面用时 ${Date.now() - t0}ms`);
  await sleep(2500);
  screencap('02-streaming');
  log('连接状态', await P.fjs("return ['st-rtt','st-fps','st-path','st-res'].map((i) => (d.getElementById(i) || {}).textContent).join(' | ')"));

  // 全屏后 WebView 位置变了：重新校准（这一下会在对方点一次左键，假输入无所谓）
  await calibrate(true);
  await sleep(500);
  const size = adb('shell', 'wm', 'size').match(/(\d+)x(\d+)/);
  const W = Number(size[1]);
  const H = Number(size[2]);

  stepLog('真实触摸：单指滑动移动指针、轻点左键、长按后拖动');
  let before = readInputLog().length;
  adb('shell', 'input', 'swipe', String(W * 0.3 | 0), String(H * 0.5 | 0), String(W * 0.6 | 0), String(H * 0.55 | 0), '300');
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mm'), '被控端收到移动', 5000);
  before = readInputLog().length;
  adb('shell', 'input', 'tap', String(W / 2 | 0), String(H / 2 | 0));
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mu' && e.b === 0), '被控端收到左键单击', 5000);
  before = readInputLog().length;
  // 按下 → 停 700ms（长按）→ 分几步移动 → 抬起（input motionevent 是真实的触摸事件）
  const y0 = String(H * 0.5 | 0);
  adb('shell', 'input', 'motionevent', 'DOWN', String(W * 0.4 | 0), y0);
  await sleep(700);
  for (let i = 1; i <= 6; i++) {
    adb('shell', 'input', 'motionevent', 'MOVE', String((W * (0.4 + i * 0.05)) | 0), y0);
    await sleep(30);
  }
  adb('shell', 'input', 'motionevent', 'UP', String(W * 0.7 | 0), y0);
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mu' && e.b === 0), '长按拖动结束', 8000);
  const ev = readInputLog().slice(before);
  const iMd = ev.findIndex((e) => e.t === 'md');
  assert(iMd >= 0 && ev.slice(iMd).filter((e) => e.t === 'mm').length >= 2, '长按后拖动 = 按住左键移动：' + ev.map((e) => e.t).join(','));

  stepLog('软键盘：三指轻点调出工具栏（这里直接显示）→ 键盘 → adb 输入文字（安卓键盘事件）');
  await P.fjs("d.body.classList.add('m-toolbar-on')");
  await tapEl(true, '[data-act="keyboard"]');
  await waitFor(() => P.fjs("return d.activeElement && d.activeElement.id === 'm-ime'"), '输入框获得焦点', 3000);
  before = readInputLog().length;
  adb('shell', 'input', 'text', 'ok');
  await waitFor(() => readInputLog().slice(before).filter((e) => e.t === 'kd' && /^Key[OK]$/.test(e.code)).length >= 2, '被控端收到 o k', 5000);
  await sleep(800);
  screencap('03-keyboard');
  const dupe = readInputLog().slice(before).filter((e) => e.t === 'kd' && e.code === 'KeyO').length;
  assert(dupe === 1, '每个字只发一次：' + dupe);
  // 返回键：第一下收起软键盘（输入法处理），第二下收起按键栏（App 处理）
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK');
  await sleep(600);
  assert(await P.fjs('return w.PPMobileViewer.state().keybar'), '收起软键盘后按键栏还在');
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK');
  await waitFor(async () => !(await P.fjs('return w.PPMobileViewer.state().keybar')), '第二下返回键收起按键栏', 3000);

  stepLog('横屏');
  adb('shell', 'settings', 'put', 'system', 'accelerometer_rotation', '0');
  adb('shell', 'settings', 'put', 'system', 'user_rotation', '1');
  await sleep(2000);
  const land = await P.fjs('return [w.innerWidth, w.innerHeight]');
  assert(land[0] > land[1], '横屏后宽 > 高：' + land);
  log('横屏 WebView 视口', land.join('×'), '（CSS 像素）', '外层', (await P.js('return [innerWidth, innerHeight, getComputedStyle(document.body).backgroundColor, document.elementFromPoint(5, 100) && document.elementFromPoint(5, 100).id]')).join(' '));
  screencap('04-landscape');
  adb('shell', 'settings', 'put', 'system', 'user_rotation', '0');
  await sleep(1500);

  stepLog('返回键 → 断开确认 → 回到主界面');
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK');
  await waitFor(() => P.fjs("return !d.getElementById('m-dialog-layer').hidden"), '返回键弹出断开确认', 4000).catch(async (e) => {
    log('logcat', adb('logcat', '-d', '-t', '300').split('\n').filter((l) => /Capacitor\/Console|backButton|返回/.test(l)).slice(-8).join('\n'));
    log('状态', JSON.stringify(await P.fjs('return [w.PPMobileViewer.state(), d.getElementById("m-dialog-layer").hidden, d.getElementById("m-sheet-layer").hidden]')));
    throw e;
  });
  screencap('05-back-confirm');
  await tapEl(true, '#m-dialog [data-dlg="ok"]');
  await waitFor(homeShown, '回到主界面', 8000);
  await waitFor(() => readInputLog().some((e) => e.t === 'release-all'), '被控端松开所有键', 5000);
  screencap('06-recent');
  assert(!P.errors.length, '页面错误：' + P.errors.join('; '));
}

let failed = false;
try {
  await main();
  log(`安卓 APK 验收通过（${step} 个步骤），截图在 mobile/test/screenshots/android-*.png`);
} catch (e) {
  failed = true;
  console.error('安卓验收失败：', e && e.stack ? e.stack : e);
  screencap('failure');
} finally {
  for (const c of cleanups.reverse()) { try { await c(); } catch (_) { /* ignore */ } }
  fs.rmSync(TMP, { recursive: true, force: true });
}
process.exit(failed ? 1 : 0);
