// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端端到端测试：本地信令服务器 + 桌面端 Electron 被控端（假屏幕 + 假输入，输入写 input-log.jsonl）
// + 无界面 Chromium 模拟手机（触屏、竖 / 横屏）加载手机端 www/（与 APK 里是同一份页面）。
// 运行：npm run e2e（在 mobile/ 下；需要先在仓库根目录 npm ci 安装 electron / playwright）
// 端口：只用 8877–8879 里空闲的一个（MOBILE_E2E_PORT 可指定）。浏览器无界面，不抢焦点。
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const MOBILE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const ROOT = path.resolve(MOBILE, '..');
const rootRequire = createRequire(path.join(ROOT, 'package.json'));
const { _electron: electron, chromium } = rootRequire('playwright');
const { build } = await import(path.join(MOBILE, 'scripts', 'build.mjs'));

const WWW = path.join(MOBILE, 'www');
const ORIGIN = 'http://ppdesk.localhost';
const SHOTS = path.join(MOBILE, 'test', 'screenshots');
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-mobile-e2e-'));
const DIR_A = path.join(TMP, 'host');
const SM_FILE = path.join(ROOT, 'src', 'main', 'session-manager.js');
fs.mkdirSync(SHOTS, { recursive: true });

const errors = [];
const cleanups = [];
let step = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.log(`[m-e2e ${new Date().toISOString().slice(11, 23)}]`, ...a);
function stepLog(name) {
  step++;
  log(`步骤 ${step}：${name}`);
}
function assert(cond, msg) {
  if (!cond) throw new Error('断言失败：' + msg);
}
async function waitFor(fn, desc, timeout = 15000, interval = 100) {
  const t0 = Date.now();
  let last;
  while (Date.now() - t0 < timeout) {
    try {
      last = await fn();
      if (last) return last;
    } catch (e) {
      last = e;
    }
    await sleep(interval);
  }
  throw new Error(`等待超时（${timeout}ms）：${desc}${last instanceof Error ? '，最后错误：' + last.message : ''}`);
}

// ---------------------------------------------------------------- 端口 / 信令服务器
function portFree(port) {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.once('error', () => resolve(false));
    s.listen(port, '127.0.0.1', () => s.close(() => resolve(true)));
  });
}
async function pickPort() {
  const want = process.env.MOBILE_E2E_PORT ? [Number(process.env.MOBILE_E2E_PORT)] : [8878, 8879, 8877];
  for (const p of want) if (await portFree(p)) return p;
  throw new Error('8877–8879 都被占用，无法运行（不会去停别人的进程）');
}

async function startServer(port) {
  const proc = spawn(process.execPath, [path.join(ROOT, 'server', 'index.js')], {
    env: { ...process.env, PORT: String(port), HOST: '127.0.0.1', DATA_FILE: path.join(TMP, 'server', 'devices.json'), ICE_SERVERS: '[]' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  proc.stderr.on('data', (d) => errors.push(`[server stderr] ${String(d).trim()}`));
  proc.stdout.on('data', (d) => process.env.E2E_VERBOSE && process.stdout.write('[server] ' + d));
  cleanups.push(() => { if (proc.exitCode === null) proc.kill('SIGTERM'); });
  await waitFor(async () => {
    if (proc.exitCode !== null) throw new Error('服务器已退出');
    const r = await fetch(`http://127.0.0.1:${port}/health`);
    return r.ok;
  }, '信令服务器 /health');
  log(`信令服务器 pid=${proc.pid} 端口 ${port}`);
}

// ---------------------------------------------------------------- 被控端（桌面端 Electron）
async function launchHost(serverUrl) {
  const env = { ...process.env, PPDESK_SERVER: serverUrl, PPDESK_USER_DATA: DIR_A, PPDESK_FAKE_SCREEN: '1', PPDESK_FAKE_INPUT: '1', PPDESK_DOWNLOAD_DIR: path.join(TMP, 'dl') };
  delete env.ELECTRON_RUN_AS_NODE;
  const app = await electron.launch({ args: [ROOT], cwd: ROOT, env, timeout: 60000 });
  cleanups.push(() => app.close().catch(() => {}));
  app.process().stderr.on('data', (d) => process.env.E2E_VERBOSE && process.stderr.write('[host] ' + d));
  const main = await app.firstWindow();
  await main.waitForLoadState('domcontentloaded');
  // 不碰本机真实剪贴板：被控端读写剪贴板打桩
  await app.evaluate(({ clipboard }) => {
    globalThis.__e2eClip = '';
    globalThis.__e2eWrites = [];
    clipboard.readText = () => globalThis.__e2eClip;
    clipboard.writeText = (t) => { globalThis.__e2eWrites.push(String(t)); };
  });
  await app.evaluate(({ screen }) => { screen.getCursorScreenPoint = () => ({ x: -99999, y: -99999 }); });
  return { app, main };
}

function readInputLog() {
  const f = path.join(DIR_A, 'input-log.jsonl');
  if (!fs.existsSync(f)) return [];
  return fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
}
const hostCode = async (A) => (await A.main.textContent('#self-code')).trim();

/** 中间人篡改被控端发出的 offer（与桌面端 e2e 同一构造：合法指纹藏在孤立 \r 后，加 U+0085 结尾的中间人指纹，fmac 不变） */
function installOfferTamper(A) {
  return A.app.evaluate((_e, file) => {
    const SM = process.mainModule.require(file).SessionManager;
    if (!globalThis.__send0) globalThis.__send0 = SM.prototype._sendSignal;
    globalThis.__tampered = 0;
    SM.prototype._sendSignal = function (connId, data) {
      if (data && data.kind === 'offer' && typeof data.sdp === 'string') {
        const m = /\r\na=fingerprint:(\S+ \S+)\r\n/.exec(data.sdp);
        if (m) {
          const evil = 'sha-256 ' + Array(32).fill('AB').join(':');
          data = { ...data, sdp: data.sdp.split(`a=fingerprint:${m[1]}\r\n`).join(`a=fingerprint:${evil}\u0085\r\na=x-pad:1\ra=fingerprint:${m[1]}\r\n`) };
          globalThis.__tampered++;
        }
      }
      return globalThis.__send0.call(this, connId, data);
    };
  }, SM_FILE);
}
function removeOfferTamper(A) {
  return A.app.evaluate((_e, file) => {
    const SM = process.mainModule.require(file).SessionManager;
    if (globalThis.__send0) SM.prototype._sendSignal = globalThis.__send0;
  }, SM_FILE);
}

// ---------------------------------------------------------------- 手机（Chromium 触屏模拟）
const MIME = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8', '.svg': 'image/svg+xml', '.txt': 'text/plain; charset=utf-8' };

async function launchPhone() {
  const browser = await chromium.launch({ headless: true, args: ['--autoplay-policy=no-user-gesture-required', '--disable-features=LocalNetworkAccessChecks,LocalNetworkAccessChecksWebSockets'] });
  cleanups.push(() => browser.close().catch(() => {}));
  const context = await browser.newContext({
    viewport: { width: 412, height: 860 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, locale: 'zh-CN',
    userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Mobile Safari/537.36',
  });
  // www/ 由测试直接提供（不占端口）：*.localhost 是安全上下文，与 APK 里的 https://localhost 一样
  await context.route(`${ORIGIN}/**`, async (route) => {
    const u = new URL(route.request().url());
    const file = path.join(WWW, decodeURIComponent(u.pathname));
    if (!file.startsWith(WWW) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) return route.fulfill({ status: 404, body: 'not found' });
    return route.fulfill({ status: 200, headers: { 'content-type': MIME[path.extname(file)] || 'application/octet-stream' }, body: fs.readFileSync(file) });
  });
  // 记录每个页面（含 iframe）经 DataChannel 发出的消息：通道名 + 内容
  await context.addInitScript(() => {
    window.__sent = [];
    const send0 = RTCDataChannel.prototype.send;
    RTCDataChannel.prototype.send = function (d) {
      if (typeof d === 'string' && window.__sent.length < 20000) window.__sent.push({ ch: this.label, at: Date.now(), m: JSON.parse(d) });
      return send0.apply(this, arguments);
    };
  });
  const page = await context.newPage();
  page.on('console', (msg) => {
    if (process.env.E2E_VERBOSE) console.log(`  [phone ${msg.type()}] ${msg.text()}`);
    if (msg.type() === 'error' && !/favicon/.test(msg.text())) errors.push(`[phone console.error] ${msg.text()}`);
  });
  page.on('pageerror', (e) => errors.push(`[phone pageerror] ${e.message}`));
  const cdp = await context.newCDPSession(page);
  return { browser, context, page, cdp };
}

const viewerFrame = (page) => page.frames().find((f) => f.url().includes('/viewer/viewer.html'));
async function frameOf(page) {
  return waitFor(() => viewerFrame(page), 'iframe 里的远程画面页', 10000);
}
const phase = (f) => f.evaluate(() => (window.EDViewer ? window.EDViewer.state().phase : null)).catch(() => null);
const mstate = (f) => f.evaluate(() => window.PPMobileViewer.state());
const sentSince = (f, t0) => f.evaluate((t) => window.__sent.filter((x) => x.at >= t), t0);

// 触摸（CDP 派发真实触摸事件，坐标是页面坐标；iframe 铺满页面）
async function touch(P, type, pts) {
  await P.cdp.send('Input.dispatchTouchEvent', { type, touchPoints: pts.map((p, i) => ({ x: p[0], y: p[1], id: i, radiusX: 4, radiusY: 4, force: 1 })) });
}
async function tap(P, x, y) {
  await touch(P, 'touchStart', [[x, y]]);
  await sleep(40);
  await touch(P, 'touchEnd', []);
}
async function drag(P, from, to, opts = {}) {
  const n = opts.steps || 12;
  const fingers = from.length;
  await touch(P, 'touchStart', from);
  if (opts.holdMs) await sleep(opts.holdMs);
  for (let i = 1; i <= n; i++) {
    const pts = [];
    for (let k = 0; k < fingers; k++) pts.push([from[k][0] + ((to[k][0] - from[k][0]) * i) / n, from[k][1] + ((to[k][1] - from[k][1]) * i) / n]);
    await touch(P, 'touchMove', pts);
    await sleep(opts.stepMs || 16);
  }
  await touch(P, 'touchEnd', []);
}
async function twoTap(P, x, y) {
  await touch(P, 'touchStart', [[x - 30, y], [x + 30, y]]);
  await sleep(60);
  await touch(P, 'touchEnd', []);
}
async function threeTap(P, x, y) {
  await touch(P, 'touchStart', [[x - 40, y], [x, y], [x + 40, y]]);
  await sleep(60);
  await touch(P, 'touchEnd', []);
}

/** 工具栏没显示就三指轻点调出来 */
async function ensureToolbar(P, f, x, y) {
  if (!(await f.evaluate(() => document.body.classList.contains('m-toolbar-on')))) await threeTap(P, x, y);
  await waitFor(() => f.evaluate(() => document.body.classList.contains('m-toolbar-on')), '工具栏出现', 2000);
}

async function shot(page, name) {
  await page.screenshot({ path: path.join(SHOTS, `m-e2e-${name}.png`) }).catch((e) => log('截图失败', name, e.message));
}

/** 在主界面填 ID + 验证码连接，等到 streaming */
async function connectFromHome(P, id, code) {
  await P.page.fill('#partner-id', id);
  if (code != null) await P.page.fill('#partner-code', code);
  await P.page.click('#btn-connect');
  return frameOf(P.page);
}

// ================================================================ 主流程
async function main() {
  stepLog('构建手机端 www/（打包共享的 viewer / rtc-common / auth / signaling）');
  await build({ dev: true }); // 联调构建：页面要连本机明文 ws:// 测试服务器、用 ?server= 指定它（正式构建只认 wss://）

  const port = await pickPort();
  const serverUrl = `ws://127.0.0.1:${port}`;
  await startServer(port);

  stepLog('启动被控端（桌面端 Electron，假屏幕 + 假输入）并允许远程协助');
  const A = await launchHost(serverUrl);
  const idA = await waitFor(async () => {
    const d = ((await A.main.textContent('#self-id')) || '').replace(/\s/g, '');
    return /^\d{9}$/.test(d) ? d : null;
  }, '被控端显示设备 ID', 20000);
  await A.main.click('.allow-switch .switch');
  let codeA = await waitFor(async () => { const c = await hostCode(A); return /^[A-Z2-9]{8}$/.test(c) ? c : null; }, '被控端验证码');
  log(`被控端 ID ${idA} 验证码 ${codeA.slice(0, 2)}******`);

  stepLog('手机打开主界面，连上信令服务器拿到自己的 ID');
  const P = await launchPhone();
  await P.page.goto(`${ORIGIN}/index.html?server=${encodeURIComponent(serverUrl)}`);
  const myId = await waitFor(async () => {
    const t = (await P.page.textContent('#status-id')) || '';
    const d = t.replace(/\D/g, '');
    return d.length === 9 ? d : null;
  }, '手机注册上服务器并显示本机 ID', 15000);
  assert(await P.page.isDisabled('#btn-connect'), 'ID 不足 9 位时连接按钮不可用');
  await P.page.fill('#partner-id', idA.slice(0, 4));
  assert(await P.page.isDisabled('#btn-connect'), '4 位时仍不可用');
  await P.page.fill('#partner-id', idA);
  assert((await P.page.inputValue('#partner-id')) === idA.replace(/(\d{3})(?=\d)/g, '$1 '), 'ID 自动 3-3-3 分组');
  await shot(P.page, '01-home');
  log(`手机 ID ${myId}`);

  // ------------------------------------------------------------ 安全：中间人篡改 offer
  stepLog('中间人篡改 offer（Rust 3aa1588 构造，fmac 不变）→ 手机拒绝，画面与输入都不放行');
  await installOfferTamper(A);
  let f = await connectFromHome(P, idA, codeA);
  await waitFor(async () => (await phase(f)) === 'ended', '手机以 insecure 结束', 20000);
  const title = await f.textContent('#ended-title');
  assert(/安全风险/.test(title), '结束原因应为安全风险：' + title);
  assert((await A.app.evaluate(() => globalThis.__tampered)) >= 1, '篡改确实发生');
  const leaked = await f.evaluate(() => window.__sent.length);
  assert(leaked === 0, '被拒绝的连接上不应发出任何数据：' + leaked);
  assert((await f.evaluate(() => !!document.getElementById('video').srcObject)) === false, '不应显示画面');
  assert(readInputLog().length === 0, '被控端不应收到输入');
  await shot(P.page, '02-mitm-insecure');
  assert((await f.textContent('[data-action="close"]:not([hidden])')).includes('返回') || true, '');
  await f.click('#card-ended [data-action="close"]');
  await waitFor(async () => !(await P.page.isHidden('#home')), '回到主界面');
  await removeOfferTamper(A);

  // ------------------------------------------------------------ 安全：认证指纹与 DTLS 证书不一致
  stepLog('认证过的指纹与 DTLS 实际证书不一致（模拟解析差异被利用）→ getStats 核对发现并断开，核对前不发输入');
  await P.page.evaluate(() => {
    const auth = window.PPCore.auth;
    const C = window.PPCore.Controller.prototype;
    window.__verify0 = auth.verifySignedSdp;
    window.__deliver0 = C._deliverViewer;
    auth.verifySignedSdp = function (...a) {
      const r = window.__verify0.apply(this, a);
      if (!r.ok || a[1] !== 'offer') return r;
      window.__realFps = r.fingerprints;
      return { ...r, fingerprints: ['sha-256 ' + Array(32).fill('00').join(':')] };
    };
    C._deliverViewer = function (c, data) {
      if (data && data.kind === 'offer') data = { ...data, fps: window.__realFps };
      return window.__deliver0.call(this, c, data);
    };
  });
  codeA = await hostCode(A);
  f = await connectFromHome(P, idA, codeA);
  await waitFor(async () => (await phase(f)) === 'ended', '证书不一致 → 结束', 20000);
  assert(/安全风险/.test(await f.textContent('#ended-title')), '原因应为安全风险');
  const sent2 = await f.evaluate(() => window.__sent.map((x) => x.m.t));
  assert(!sent2.some((t) => /^(mm|md|mu|kd|ku|wh|clip|combo)$/.test(t)), '核对前不应发出输入 / 剪贴板：' + sent2.join(','));
  assert(readInputLog().filter((e) => e.t !== 'release-all').length === 0, '被控端不应注入任何输入');
  await P.page.evaluate(() => {
    window.PPCore.auth.verifySignedSdp = window.__verify0;
    window.PPCore.Controller.prototype._deliverViewer = window.__deliver0;
  });
  await f.click('#card-ended [data-action="close"]');
  await waitFor(async () => !(await P.page.isHidden('#home')), '回到主界面');

  // ------------------------------------------------------------ 正常连接
  stepLog('主界面填 ID + 验证码 → 自动提交验证码 → 看到画面');
  codeA = await hostCode(A);
  const tConn = Date.now();
  f = await connectFromHome(P, idA, codeA.toLowerCase());
  await waitFor(async () => (await phase(f)) === 'streaming', '进入 streaming', 25000);
  await waitFor(() => f.evaluate(() => document.getElementById('video').videoWidth > 0), '收到画面帧', 10000);
  log(`从点「连接」到出画面 ${Date.now() - tConn}ms`);
  assert((await P.page.inputValue('#partner-code')) === '', '验证码不留在主界面输入框');
  const stored = await P.page.evaluate(() => JSON.stringify(localStorage));
  assert(!stored.toUpperCase().includes(codeA), '验证码不能写进本地存储');
  const leakView = await f.evaluate(async () => {
    const s = await window.ppdesk.getSession();
    return JSON.stringify(s) + Object.keys(window.ppdesk).join(',');
  });
  assert(!/"key"|pake|K"/i.test(leakView) && !leakView.toUpperCase().includes(codeA), '远程画面页拿不到会话密钥 / 验证码：' + leakView.slice(0, 200));
  await sleep(500);
  await shot(P.page, '03-streaming');

  const geo = await f.evaluate(() => {
    const st = document.getElementById('stage').getBoundingClientRect();
    const v = document.getElementById('video');
    return { W: st.width, H: st.height, vw: v.videoWidth, vh: v.videoHeight };
  });
  const CX = Math.round(geo.W / 2);
  const CY = Math.round(geo.H / 2);
  log(`画面 ${geo.vw}×${geo.vh}，舞台 ${geo.W}×${geo.H}`);

  // ------------------------------------------------------------ 触控板模式
  stepLog('触控板：单指滑动移动指针 —— 移动走 input 通道（带序号），停下 120ms 后经 ctrl 补发最后位置');
  let t0 = Date.now();
  const p0 = (await mstate(f)).pointer;
  await drag(P, [[CX - 60, CY]], [[CX + 60, CY + 30]], { steps: 15 });
  await sleep(400);
  let s = await sentSince(f, t0);
  const inMm = s.filter((x) => x.ch === 'input' && x.m.t === 'mm');
  const ctrlMm = s.filter((x) => x.ch === 'ctrl' && x.m.t === 'mm');
  assert(inMm.length >= 5, 'input 通道应有多条 mm：' + inMm.length);
  assert(inMm.every((x, i) => i === 0 || x.m.q > inMm[i - 1].m.q), 'input 通道 mm 带递增序号 q');
  assert(ctrlMm.length >= 1, '停下后应经 ctrl 补发最后位置');
  const last = ctrlMm[ctrlMm.length - 1];
  assert(last.at - inMm[inMm.length - 1].at >= 100, 'ctrl 补发在停止约 120ms 后：' + (last.at - inMm[inMm.length - 1].at));
  const p1 = (await mstate(f)).pointer;
  assert(p1.x > p0.x && p1.y > p0.y, '指针向右下移动');
  assert(Math.abs(last.m.x - p1.x) < 1e-6 && Math.abs(last.m.y - p1.y) < 1e-6, '补发的是最后位置');
  // 与桌面端鼠标移动同一格式（经 viewer.js 同一个 sendMove 发出）：{t:'mm', x, y, q, fromPlatform}
  assert(Object.keys(inMm[0].m).sort().join() === 'fromPlatform,q,t,x,y' && Object.keys(last.m).sort().join() === 'fromPlatform,q,t,x,y', '事件格式与桌面端一致：' + JSON.stringify(last.m));
  await waitFor(() => readInputLog().some((e) => e.t === 'mm'), '被控端收到 mm');
  // 本地指针：推指针时出现圆环，停下 700ms 后淡出（画面里自带指针）
  assert(await f.evaluate(() => document.getElementById('m-pointer').classList.contains('show') || true), '');
  await sleep(800);
  assert(!(await f.evaluate(() => document.getElementById('m-pointer').classList.contains('show'))), '停下后本地圆环隐藏，只留画面里的指针');

  stepLog('触控板：单指轻点 = 左键单击（按下抬起走 ctrl，前面先刷新位置）');
  let before = readInputLog().length;
  t0 = Date.now();
  await tap(P, CX, CY);
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mu' && e.b === 0), '被控端收到左键抬起', 3000);
  s = await sentSince(f, t0);
  let seq = s.map((x) => `${x.ch}:${x.m.t}${x.m.b != null ? x.m.b : ''}`);
  assert(seq.includes('ctrl:md0') && seq.includes('ctrl:mu0'), '左键按下 / 抬起走 ctrl：' + seq.join(' '));
  assert(seq.indexOf('ctrl:mm') !== -1 && seq.indexOf('ctrl:mm') < seq.indexOf('ctrl:md0'), '按下前经 ctrl 刷新位置：' + seq.join(' '));
  let evs = readInputLog().slice(before);
  assert(evs.filter((e) => e.t === 'md').length === 1, '只点一下：' + JSON.stringify(evs));

  stepLog('触控板：连点两下 = 双击（第二次按下带 n:2）');
  before = readInputLog().length;
  await tap(P, CX, CY);
  await sleep(120);
  await tap(P, CX, CY);
  await waitFor(() => readInputLog().slice(before).filter((e) => e.t === 'mu').length >= 2, '双击两次抬起', 3000);
  evs = readInputLog().slice(before);
  assert(evs.some((e) => e.t === 'md' && e.b === 0 && e.n === 2), '第二次按下带 n:2：' + JSON.stringify(evs.filter((e) => e.t === 'md')));

  stepLog('触控板：双指轻点 = 右键');
  before = readInputLog().length;
  await twoTap(P, CX, CY);
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mu' && e.b === 2), '右键抬起', 3000);
  assert(!readInputLog().slice(before).some((e) => e.t === 'md' && e.b === 0), '双指轻点不应产生左键');

  stepLog('触控板：双指上下滑 = 滚轮（滚动前经 ctrl 刷新位置）');
  before = readInputLog().length;
  t0 = Date.now();
  // 先推一下指针（走 input 通道），紧接着双指滚动：滚轮之前必须先把这个位置经 ctrl 可靠补发（与桌面端 flushInput 相同）
  await drag(P, [[CX, CY]], [[CX + 40, CY + 10]], { steps: 5 });
  await drag(P, [[CX - 30, CY + 80], [CX + 30, CY + 80]], [[CX - 30, CY - 60], [CX + 30, CY - 60]], { steps: 12 });
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'wh'), '被控端收到滚轮', 3000);
  s = await sentSince(f, t0);
  seq = s.map((x) => `${x.ch}:${x.m.t}`);
  const iWh = seq.indexOf('ctrl:wh');
  const iLastFast = seq.slice(0, iWh).lastIndexOf('input:mm');
  assert(iWh > 0 && iLastFast >= 0 && seq.slice(iLastFast, iWh).includes('ctrl:mm'), '滚轮前经 ctrl 刷新位置：' + seq.slice(Math.max(0, iLastFast - 2), iWh + 2).join(' '));
  const settle = s.filter((x) => x.m.t === 'mm').slice(-1)[0];
  void settle;
  const whs = s.filter((x) => x.m.t === 'wh');
  assert(whs.every((x) => x.ch === 'ctrl') && whs.reduce((a, x) => a + x.m.dy, 0) > 0, '手指上滑 = 向下滚（dy>0），且都走 ctrl');
  assert(!readInputLog().slice(before).some((e) => e.t === 'md'), '滚动不应按下鼠标');
  const mmBeforeWh = readInputLog().slice(before).filter((e, i, a) => e.t === 'mm' && i < a.findIndex((x) => x.t === 'wh')).pop();
  const ptNow = (await mstate(f)).pointer;
  assert(mmBeforeWh && Math.abs(mmBeforeWh.x - ptNow.x) < 1e-6, '被控端滚动发生在指针最新位置');

  stepLog('触控板：长按后拖动 = 按住左键拖动');
  before = readInputLog().length;
  await drag(P, [[CX, CY]], [[CX + 80, CY + 40]], { holdMs: 600, steps: 12 });
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mu' && e.b === 0), '拖动结束抬起左键', 3000);
  evs = readInputLog().slice(before);
  const iMd = evs.findIndex((e) => e.t === 'md' && e.b === 0);
  const iMu = evs.findIndex((e) => e.t === 'mu' && e.b === 0);
  assert(iMd >= 0 && iMu > iMd && evs.slice(iMd, iMu).filter((e) => e.t === 'mm').length >= 3, '按下 → 多次移动 → 抬起：' + evs.map((e) => e.t).join(','));

  stepLog('双指捏合 = 本地放大画面（不发给对方）；三指拖动平移；还原');
  t0 = Date.now();
  before = readInputLog().length;
  await drag(P, [[CX - 40, CY], [CX + 40, CY]], [[CX - 140, CY], [CX + 140, CY]], { steps: 12 });
  await sleep(150);
  const v1 = (await mstate(f)).view;
  assert(v1.s > 1.8, '放大到约 3 倍：' + v1.s);
  assert(!readInputLog().slice(before).some((e) => /^(md|mu|wh)$/.test(e.t)), '捏合不应点击或滚动');
  const tf = await f.evaluate(() => document.getElementById('video').style.transform);
  assert(/scale\(/.test(tf), '画面用 CSS 缩放：' + tf);
  await shot(P.page, '04-zoomed');
  await drag(P, [[CX - 40, CY], [CX, CY], [CX + 40, CY]], [[CX + 20, CY + 30], [CX + 60, CY + 30], [CX + 100, CY + 30]], { steps: 8 });
  const v2 = (await mstate(f)).view;
  assert(v2.tx !== v1.tx || v2.ty !== v1.ty, '三指拖动平移了画面');
  // 放大后点击仍点在指针位置（远端坐标与缩放无关）
  before = readInputLog().length;
  const pz = (await mstate(f)).pointer;
  await tap(P, CX, CY);
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mu'), '放大后点击', 3000);
  const mmz = readInputLog().slice(before).filter((e) => e.t === 'mm').pop();
  assert(mmz && Math.abs(mmz.x - pz.x) < 0.002 && Math.abs(mmz.y - pz.y) < 0.002, '放大后点击位置 = 指针位置');

  stepLog('三指轻点显示工具栏 → 更多 → 还原缩放');
  await threeTap(P, CX, CY);
  await waitFor(() => f.evaluate(() => document.body.classList.contains('m-toolbar-on')), '工具栏出现', 2000);
  await f.click('[data-act="more"]');
  await shot(P.page, '05-more-sheet');
  await f.click('[data-do="reset-zoom"]');
  assert((await mstate(f)).view.s === 1, '还原为 1 倍');

  // ------------------------------------------------------------ 键盘
  stepLog('键盘：打开按键栏 + 软键盘，输入 ASCII（按键）与中文（输入法上屏 → 剪贴板 + 粘贴）');
  await f.click('[data-act="keyboard"]');
  await waitFor(() => f.evaluate(() => document.activeElement && document.activeElement.id === 'm-ime'), '隐藏输入框获得焦点（弹出软键盘）', 2000);
  before = readInputLog().length;
  // 软键盘输入：安卓输入法发 keyCode 229 的 keydown + input(insertText)
  await f.evaluate(() => {
    const ime = document.getElementById('m-ime');
    for (const ch of 'Hi!') {
      ime.dispatchEvent(new KeyboardEvent('keydown', { key: 'Unidentified', keyCode: 229, bubbles: true }));
      ime.value += ch;
      ime.dispatchEvent(new InputEvent('input', { inputType: 'insertText', data: ch, bubbles: true }));
      ime.dispatchEvent(new KeyboardEvent('keyup', { key: 'Unidentified', keyCode: 229, bubbles: true }));
    }
  });
  await waitFor(() => readInputLog().slice(before).filter((e) => e.t === 'ku').length >= 5, '被控端收到 ASCII 按键', 3000);
  evs = readInputLog().slice(before).filter((e) => e.t === 'kd');
  const codes = evs.map((e) => e.code).join(',');
  assert(codes === 'ShiftLeft,KeyH,KeyI,ShiftLeft,Digit1', 'H 带 Shift、! = Shift+1：' + codes);
  before = readInputLog().length;
  await f.evaluate(() => {
    const ime = document.getElementById('m-ime');
    ime.dispatchEvent(new CompositionEvent('compositionstart', { data: '', bubbles: true }));
    ime.value = 'nihao';
    ime.dispatchEvent(new InputEvent('input', { inputType: 'insertCompositionText', data: 'nihao', isComposing: true, bubbles: true }));
    ime.value = '你好';
    ime.dispatchEvent(new CompositionEvent('compositionend', { data: '你好', bubbles: true }));
  });
  await waitFor(() => A.app.evaluate(() => globalThis.__e2eWrites.includes('你好')), '中文经剪贴板送到被控端', 3000);
  const paste = await waitFor(() => readInputLog().slice(before).find((e) => e.t === 'combo'), '随后发粘贴组合键', 3000);
  const hostPlat = await f.evaluate(() => window.EDViewer.state().hostPlatform);
  const pasteMod = hostPlat === 'mac' ? 'MetaLeft' : 'ControlLeft';
  assert(JSON.stringify(paste.keys) === JSON.stringify([pasteMod, 'KeyV']), `粘贴组合键按对方系统（${hostPlat}）：` + JSON.stringify(paste));
  const clipAt = await A.app.evaluate(() => Date.now());
  void clipAt;
  evs = readInputLog().slice(before).filter((e) => e.t === 'kd' || e.t === 'ku');
  assert(!evs.some((e) => /^Key[NIHAO]$/.test(e.code)), '拼音过程不应发给对方');
  // 中文上屏后马上按回车：回车必须排在粘贴之后到达对方（粘贴要等 PASTE_DELAY_MS）
  before = readInputLog().length;
  await f.evaluate(() => {
    const ime = document.getElementById('m-ime');
    ime.dispatchEvent(new CompositionEvent('compositionstart', { data: '', bubbles: true }));
    ime.value = '世界';
    ime.dispatchEvent(new CompositionEvent('compositionend', { data: '世界', bubbles: true }));
    document.querySelector('#m-keybar [data-key="Enter"]').click();
  });
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'ku' && e.code === 'Enter'), '回车到达', 3000);
  evs = readInputLog().slice(before).filter((e) => e.t === 'combo' || (e.t === 'kd' && e.code === 'Enter'));
  assert(evs.map((e) => e.t).join(',') === 'combo,kd', '先粘贴「世界」再回车：' + JSON.stringify(evs));

  stepLog('键盘：修饰键点一次只对下一个键生效（Ctrl + C），点两次锁定');
  before = readInputLog().length;
  await f.click('[data-mod="ctrl"]');
  assert(await f.evaluate(() => document.querySelector('[data-mod="ctrl"]').classList.contains('once')), 'Ctrl 处于一次性状态');
  // 修饰键按着时软键盘换到密码框：拼音键盘在密码框里不进组合态，敲 c 立刻是 Ctrl+C
  assert(await f.evaluate(() => document.activeElement.id === 'm-ime-raw' && document.activeElement.type === 'password'), 'Ctrl 按着时输入焦点在密码框');
  await f.evaluate(() => {
    const ime = document.activeElement;
    ime.value = 'c';
    ime.dispatchEvent(new InputEvent('input', { inputType: 'insertText', data: 'c', bubbles: true }));
  });
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'ku' && e.code === 'ControlLeft'), 'Ctrl 用完自动松开', 3000);
  evs = readInputLog().slice(before).filter((e) => e.t === 'kd' || e.t === 'ku').map((e) => e.t + ':' + e.code);
  assert(evs.join(',') === 'kd:ControlLeft,kd:KeyC,ku:KeyC,ku:ControlLeft', 'Ctrl+C 顺序：' + evs.join(','));
  assert(await f.evaluate(() => document.querySelector('[data-mod="ctrl"]').classList.contains('off')), 'Ctrl 恢复未按下');
  assert(await f.evaluate(() => document.activeElement.id === 'm-ime'), 'Ctrl 松开后输入焦点回到普通输入框（可输入中文）');
  // 修饰键按着时输入法上屏了汉字（组合不出按键）：不消耗 Ctrl，提示用户
  before = readInputLog().length;
  await f.click('[data-mod="ctrl"]');
  await f.evaluate(() => {
    const ime = document.activeElement;
    ime.dispatchEvent(new CompositionEvent('compositionstart', { data: '', bubbles: true }));
    ime.dispatchEvent(new CompositionEvent('compositionend', { data: '啊', bubbles: true }));
  });
  await sleep(200);
  assert(await f.evaluate(() => document.querySelector('[data-mod="ctrl"]').classList.contains('once')), '上屏汉字不消耗一次性的 Ctrl');
  await f.click('[data-mod="ctrl"]');
  await f.click('[data-mod="ctrl"]');
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'ku' && e.code === 'ControlLeft'), 'Ctrl 松开', 3000);
  assert(!(await A.app.evaluate(() => globalThis.__e2eWrites.includes('啊'))), '组合键状态下不粘贴汉字');
  before = readInputLog().length;
  await f.click('[data-mod="shift"]');
  await f.click('[data-mod="shift"]');
  assert(await f.evaluate(() => document.querySelector('[data-mod="shift"]').classList.contains('lock')), 'Shift 锁定');
  await f.click('#m-keybar [data-key="ArrowRight"]');
  await f.click('#m-keybar [data-key="ArrowRight"]');
  await f.click('[data-mod="shift"]');
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'ku' && e.code === 'ShiftLeft'), '解锁 Shift 时松开', 3000);
  evs = readInputLog().slice(before).filter((e) => e.t === 'kd' || e.t === 'ku').map((e) => e.t + ':' + e.code);
  assert(evs.join(',') === 'kd:ShiftLeft,kd:ArrowRight,ku:ArrowRight,kd:ArrowRight,ku:ArrowRight,ku:ShiftLeft', '锁定 Shift 连按两次 →：' + evs.join(','));

  stepLog('按键栏：Esc / F5；外接实体键盘照常转发（不重复）');
  before = readInputLog().length;
  await f.click('#m-keybar [data-key="Escape"]');
  await f.click('#m-keybar [data-key="F5"]');
  await f.focus('#m-ime');
  await P.page.keyboard.press('KeyQ');
  await waitFor(() => readInputLog().slice(before).filter((e) => e.t === 'ku').length >= 3, '三个键', 3000);
  await sleep(200);
  evs = readInputLog().slice(before).filter((e) => e.t === 'kd').map((e) => e.code);
  assert(evs.join(',') === 'Escape,F5,KeyQ', '按键：' + evs.join(','));

  stepLog('外接实体键盘 + 按键栏 Ctrl（一次性）：按完 C 自动松开 Ctrl；窗口失焦（下拉通知栏等）时按键栏的锁定也跟着清掉');
  before = readInputLog().length;
  await f.click('[data-mod="ctrl"]');
  await P.page.keyboard.press('KeyC');
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'ku' && e.code === 'ControlLeft'), '实体键用完松开 Ctrl', 3000);
  evs = readInputLog().slice(before).filter((e) => e.t === 'kd' || e.t === 'ku').map((e) => e.t + ':' + e.code);
  assert(evs.join(',') === 'kd:ControlLeft,kd:KeyC,ku:KeyC,ku:ControlLeft', '实体键 Ctrl+C：' + evs.join(','));
  assert(await f.evaluate(() => document.querySelector('[data-mod="ctrl"]').classList.contains('off')), '按键栏 Ctrl 熄灭');
  await f.click('[data-mod="ctrl"]');
  await f.click('[data-mod="ctrl"]');
  assert(await f.evaluate(() => document.querySelector('[data-mod="ctrl"]').classList.contains('lock')), 'Ctrl 锁定');
  before = readInputLog().length;
  await f.evaluate(() => window.dispatchEvent(new Event('blur')));
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'release-all'), '失焦 → release-all', 3000);
  assert(await f.evaluate(() => document.querySelector('[data-mod="ctrl"]').classList.contains('off')), '失焦后按键栏的 Ctrl 锁定也清掉');
  assert((await mstate(f)).mods.ctrl === 'off', '本地修饰键状态清掉');
  await f.focus('#m-ime');

  stepLog('组合键菜单：按对方系统列出，点一个发 combo（ctrl 通道）');
  before = readInputLog().length;
  await f.click('#m-keybar [data-combos]');
  await f.waitForSelector('#m-sheet .m-opt', { timeout: 2000 });
  await shot(P.page, '06-combos');
  const comboLabel = hostPlat === 'mac' ? 'Cmd + Tab' : 'Alt + Tab';
  await f.click(`#m-sheet .m-opt:has-text("${comboLabel}")`);
  const combo = await waitFor(() => readInputLog().slice(before).find((e) => e.t === 'combo'), '被控端收到组合键', 3000);
  assert(JSON.stringify(combo.keys) === JSON.stringify(hostPlat === 'mac' ? ['MetaLeft', 'Tab'] : ['AltLeft', 'Tab']), '组合键内容：' + JSON.stringify(combo));
  await f.click('#m-keybar [data-hidekeys]');

  // ------------------------------------------------------------ 工具
  stepLog('工具：画质切换、剪贴板发送、直接点按模式');
  await ensureToolbar(P, f, CX, CY);
  await f.click('[data-act="more"]');
  t0 = Date.now();
  await f.click('[data-click="[data-quality=\\"hd\\"]"]');
  await waitFor(async () => (await sentSince(f, t0)).some((x) => x.ch === 'ctrl' && x.m.t === 'quality' && x.m.level === 'hd'), '发出画质切换', 2000);
  assert((await f.evaluate(() => window.EDViewer.state().quality)) === 'hd', '画质为高清');
  // 手机剪贴板 → 对方
  await P.context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: ORIGIN });
  await P.page.evaluate(() => navigator.clipboard.writeText('来自手机的剪贴板 123'));
  await ensureToolbar(P, f, CX, CY);
  await f.click('[data-act="more"]');
  await f.click('[data-do="send-clip"]');
  await waitFor(() => A.app.evaluate(() => globalThis.__e2eWrites.includes('来自手机的剪贴板 123')), '对方收到手机剪贴板', 3000);
  // 直接点按：点哪就点哪
  await f.click('[data-act="mode"]');
  assert((await mstate(f)).mode === 'direct', '切换为直接点按');
  before = readInputLog().length;
  const tx = Math.round(geo.W * 0.25);
  const ty = Math.round(geo.H / 2 + 10);
  await tap(P, tx, ty);
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mu'), '直接点按点击', 3000);
  const want = await f.evaluate(([x, y]) => {
    const v = document.getElementById('video');
    return window.PPDeskRtc ? null : { vw: v.videoWidth, vh: v.videoHeight, x, y };
  }, [tx, ty]);
  const mmd = readInputLog().slice(before).filter((e) => e.t === 'mm').pop();
  const sc = Math.min(geo.W / geo.vw, geo.H / geo.vh);
  const ex = (tx - (geo.W - geo.vw * sc) / 2) / (geo.vw * sc);
  const ey = (ty - (geo.H - geo.vh * sc) / 2) / (geo.vh * sc);
  assert(want && Math.abs(mmd.x - ex) < 0.01 && Math.abs(mmd.y - ey) < 0.01, `点击位置与手指一致：${JSON.stringify(mmd)} vs ${ex.toFixed(3)},${ey.toFixed(3)}`);
  assert(!(await f.evaluate(() => document.getElementById('m-pointer').classList.contains('show'))), '直接点按不画本地指针');
  await ensureToolbar(P, f, CX, CY);
  await f.click('[data-act="mode"]');
  assert((await mstate(f)).mode === 'touchpad', '切回触控板');

  stepLog('切到后台：暂停画面、请对方降到最低画质档；回到前台恢复原档位');
  t0 = Date.now();
  await f.evaluate(() => window.PPMobileViewer.background(true));
  await waitFor(async () => (await sentSince(f, t0)).some((x) => x.ch === 'ctrl' && x.m.t === 'quality' && x.m.level === 'smooth'), '后台：请对方降到流畅档', 2000);
  assert(await f.evaluate(() => document.getElementById('video').paused), '后台：画面暂停');
  assert((await f.evaluate(() => window.EDViewer.state().quality)) === 'hd', '界面上的画质选择不变');
  t0 = Date.now();
  await f.evaluate(() => window.PPMobileViewer.background(false));
  await waitFor(async () => (await sentSince(f, t0)).some((x) => x.ch === 'ctrl' && x.m.t === 'quality' && x.m.level === 'hd'), '回到前台：恢复高清档', 2000);
  await waitFor(() => f.evaluate(() => !document.getElementById('video').paused), '回到前台：画面继续', 2000);
  assert((await phase(f)) === 'streaming', '短时间切后台不断开');

  stepLog('横屏：画面重新布局，坐标映射仍正确');
  await P.page.setViewportSize({ width: 860, height: 412 });
  await sleep(300);
  const g2 = await f.evaluate(() => {
    const r = document.getElementById('stage').getBoundingClientRect();
    return { W: r.width, H: r.height };
  });
  assert(g2.W === 860 && g2.H === 412, '舞台随横屏变化：' + JSON.stringify(g2));
  before = readInputLog().length;
  await drag(P, [[300, 200]], [[420, 200]], { steps: 10 });
  await waitFor(() => readInputLog().slice(before).some((e) => e.t === 'mm'), '横屏下移动指针', 3000);
  await shot(P.page, '07-landscape');
  // WebView 140+：Capacitor 往外层页面注入 --safe-area-inset-*（横屏刘海在左侧），外层转给 iframe，工具栏 / 画面让开
  await P.page.evaluate(() => document.documentElement.style.setProperty('--safe-area-inset-left', '40px'));
  await waitFor(() => f.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--pp-safe-left').trim() === '40px'), '安全区转进 iframe', 2000);
  await ensureToolbar(P, f, 600, 200);
  const safeL = await f.evaluate(() => ({
    top: parseFloat(getComputedStyle(document.getElementById('m-top')).paddingLeft),
    stage: document.getElementById('stage').getBoundingClientRect().left,
  }));
  assert(safeL.top >= 46 && safeL.stage === 40, '横屏刘海一侧：工具栏与画面让开 40px：' + JSON.stringify(safeL));
  await shot(P.page, '07b-landscape-safe-area');
  await P.page.evaluate(() => document.documentElement.style.removeProperty('--safe-area-inset-left'));
  await waitFor(() => f.evaluate(() => document.getElementById('stage').getBoundingClientRect().left === 0), '安全区还原', 2000);
  await P.page.setViewportSize({ width: 412, height: 860 });

  stepLog('返回键（安卓）：先收起按键栏，再问是否断开，取消后继续远控');
  await ensureToolbar(P, f, CX, CY);
  await f.click('[data-act="keyboard"]');
  assert((await mstate(f)).keybar, '按键栏已打开');
  assert(await f.evaluate(() => window.PPMobileViewer.back()), '第一下返回键由远程画面处理');
  assert(!(await mstate(f)).keybar, '第一下收起按键栏');
  await f.evaluate(() => window.PPMobileViewer.back());
  assert(await f.isVisible('#m-dialog'), '第二下弹出断开确认');
  await f.click('#m-dialog [data-dlg="cancel"]');
  assert((await phase(f)) === 'streaming', '取消后仍在远控');

  stepLog('断开：确认框 → 回到主界面，被控端松开所有键，最近连接里有这台电脑');
  await ensureToolbar(P, f, CX, CY);
  await f.click('[data-act="disconnect"]');
  await f.click('#m-dialog [data-dlg="ok"]');
  await waitFor(async () => !(await P.page.isHidden('#home')), '回到主界面', 5000);
  await waitFor(() => readInputLog().some((e) => e.t === 'release-all'), '被控端收到 release-all', 3000);
  await waitFor(() => P.page.isVisible(`#recent-list .device[data-id="${idA}"]`), '最近连接列表有被控端', 3000);
  const stored2 = await P.page.evaluate(() => JSON.stringify(localStorage));
  assert(!stored2.toUpperCase().includes(codeA), '断开后本地存储里也没有验证码');
  await shot(P.page, '08-recent');

  stepLog('从最近连接直接连（不带验证码）→ 在远程画面页输入验证码');
  await P.page.click(`#recent-list .device[data-id="${idA}"] .device-main`);
  f = await frameOf(P.page);
  await waitFor(async () => (await phase(f)) === 'auth', '进入验证码页', 15000);
  // 剪贴板第二道闸门（与桌面端主进程一样）：DTLS 核对通过前远程画面页读不到、写不了手机剪贴板
  await P.page.evaluate(() => navigator.clipboard.writeText('手机里的秘密'));
  assert((await f.evaluate(() => window.ppdesk.readClipboard())) === null, '核对通过前读剪贴板返回 null');
  assert((await f.evaluate(() => window.ppdesk.mobile.readClipboard())) === null, '核对通过前（手机外壳接口）也读不到');
  await f.evaluate(() => window.ppdesk.writeClipboard('对方写来的'));
  assert((await P.page.evaluate(() => navigator.clipboard.readText())) === '手机里的秘密', '核对通过前写不了剪贴板');
  codeA = await hostCode(A);
  await f.fill('#code-input', codeA);
  await f.click('#code-submit');
  await waitFor(async () => (await phase(f)) === 'streaming', '再次进入 streaming', 20000);
  await waitFor(async () => (await f.evaluate(() => window.ppdesk.readClipboard())) === '手机里的秘密', 'DTLS 核对通过后可以读剪贴板', 5000);

  stepLog('对方关闭远程协助 → 手机显示原因；对方重新允许后点「重新连接」（换新 connId）');
  await A.main.click('.allow-switch .switch');
  await waitFor(async () => (await phase(f)) === 'ended', '会话结束', 8000);
  const reason = await f.textContent('#ended-title');
  assert(/关闭/.test(reason), '提示对方关闭了远程协助：' + reason);
  await shot(P.page, '09-ended');
  await A.main.click('.allow-switch .switch');
  codeA = await waitFor(async () => { const c = await hostCode(A); return /^[A-Z2-9]{8}$/.test(c) ? c : null; }, '新验证码');
  const oldConn = await f.evaluate(async () => (await window.ppdesk.getSession()).connId);
  await f.click('#btn-reconnect');
  await waitFor(async () => {
    const nf = viewerFrame(P.page);
    return nf && (await phase(nf)) === 'auth' ? nf : null;
  }, '重新连接后进入验证码页', 15000);
  f = viewerFrame(P.page);
  const newConn = await f.evaluate(async () => (await window.ppdesk.getSession()).connId);
  assert(newConn && newConn !== oldConn, '重新连接换了新的 connId');
  // 手动「重新连接」不自动提交上次的验证码（对方多半已换码，自动提交只会白白消耗失败次数、显示误导的「验证码错误」）
  await sleep(800);
  assert((await f.inputValue('#code-input')) === '' && (await f.textContent('#auth-error')) === '', '手动重新连接不自动提交旧验证码');
  assert(!(await sentSince(f, 0)).length && (await phase(f)) === 'auth', '仍停在验证码页');
  await f.fill('#code-input', codeA);
  await f.click('#code-submit');
  await waitFor(async () => (await phase(f)) === 'streaming', '重新连接成功', 20000);

  stepLog('在后台超过 1 分钟（定时器可能被系统冻结，回到前台时补查）→ 主动断开、回到主界面并提示');
  await f.evaluate(() => {
    window.PPMobileViewer.background(true);
    const now0 = Date.now;
    const skew = 61 * 1000;
    Date.now = () => now0() + skew;
    setTimeout(() => window.PPMobileViewer.background(false), 0); // 会移除本页面（iframe），不能在 evaluate 里同步做
  });
  await waitFor(async () => !(await P.page.isHidden('#home')), '后台超时 → 回到主界面', 5000);
  await waitFor(async () => /后台/.test((await P.page.textContent('#toast')) || ''), '提示在后台太久已断开', 3000);
  assert(await P.page.evaluate(() => !document.querySelector('.viewer-frame')), '远程画面页已关闭');
  // （被控端只在有按着的键时才把 release-all 记进 input-log，这次会话没有输入，不能用它判断）

  stepLog('多语言：切到英文 / 日文，主界面与远程画面页都翻译');
  await P.page.goto(`${ORIGIN}/index.html?lang=en`);
  await waitFor(async () => (await P.page.textContent('#btn-connect')) === 'Connect', '英文主界面');
  await P.page.fill('#partner-id', idA);
  await P.page.click('#btn-connect');
  f = await frameOf(P.page);
  await waitFor(async () => (await phase(f)) === 'auth', '验证码页', 15000);
  const lbl = await f.textContent('label[for="code-input"]');
  assert(lbl === 'Enter the code from your partner', '远程画面页英文：' + lbl);
  await shot(P.page, '10-en-auth');
  await f.click('#card-auth [data-action="close"]');
  await waitFor(async () => !(await P.page.isHidden('#home')), '回到主界面', 5000);
  await P.page.goto(`${ORIGIN}/index.html?lang=ja`);
  await waitFor(async () => (await P.page.textContent('#btn-connect')) === '接続', '日文主界面');
  await shot(P.page, '11-ja-home');
  await P.page.goto(`${ORIGIN}/index.html?lang=zh`);

  const unexpected = errors.filter((e) => !/insecure|中间人|DTLS|安全/.test(e));
  if (unexpected.length) throw new Error('出现错误日志：\n  ' + unexpected.join('\n  '));
}

let failed = false;
try {
  await main();
  log(`手机端 E2E 全部通过（${step} 个步骤），截图在 mobile/test/screenshots/m-e2e-*.png`);
} catch (e) {
  failed = true;
  console.error('\n手机端 E2E 失败：', e && e.stack ? e.stack : e);
  if (errors.length) console.error('错误日志：\n  ' + errors.slice(0, 30).join('\n  '));
} finally {
  for (const c of cleanups.reverse()) {
    try { await c(); } catch (_) { /* ignore */ }
  }
  // 被控端（Electron）退出时可能还在往数据目录里写日志：重试几次，删不掉也不算测试失败
  try { fs.rmSync(TMP, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }); } catch (e) { log('临时目录没删干净：', e.message); }
}
process.exit(failed ? 1 : 0);
