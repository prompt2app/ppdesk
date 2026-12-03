// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端安卓验收的公共部分：本机信令服务器 + 桌面端被控端（假屏幕 + 假输入）、adb、WebView 调试接口、
// 真实触摸（单指用 adb input；多指直接往模拟器的触摸屏设备写 Linux 多点触控协议 B 的事件）。
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { spawn, execFile, execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

export const MOBILE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
export const ROOT = path.resolve(MOBILE, '..');
export const SDK = process.env.ANDROID_HOME || path.join(os.homedir(), 'Library', 'Android', 'sdk');
export const ADB = path.join(SDK, 'platform-tools', 'adb');
// PPDESK_ANDROID_APK：验收指定的安装包（如签名正式包 android/app/build/outputs/apk/release/app-release.apk），默认联调调试版
export const APK = process.env.PPDESK_ANDROID_APK ? path.resolve(process.env.PPDESK_ANDROID_APK)
  : path.join(MOBILE, 'android', 'app', 'build', 'outputs', 'apk', 'debug', 'app-debug.apk');
// PPDESK_ANDROID_SERVER：用外部信令服务器（如正式服务器 wss://desk.prompt2app.dev，正式包只认 wss://），不在本机起测试服务器
export const EXTERNAL_SERVER = process.env.PPDESK_ANDROID_SERVER || '';
export const PKG = 'dev.prompt2app.ppdesk.mobile';
// PPDESK_ANDROID_SHOTS：截图目录（默认 mobile/test/screenshots，已在 .gitignore 里）
export const SHOTS = process.env.PPDESK_ANDROID_SHOTS ? path.resolve(process.env.PPDESK_ANDROID_SHOTS) : path.join(MOBILE, 'test', 'screenshots');

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const log = (...a) => console.log(`[android ${new Date().toISOString().slice(11, 23)}]`, ...a);
export function assert(c, m) { if (!c) throw new Error('断言失败：' + m); }
export async function waitFor(fn, desc, timeout = 20000, interval = 200) {
  const t0 = Date.now();
  let last;
  while (Date.now() - t0 < timeout) {
    try { last = await fn(); if (last) return last; } catch (e) { last = e; }
    await sleep(interval);
  }
  throw new Error(`等待超时（${timeout}ms）：${desc}${last instanceof Error ? '，' + last.message : ''}`);
}
export const adb = (...a) => execFileSync(ADB, a, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();

function portFree(port) {
  return new Promise((resolve) => {
    const s = net.createServer();
    s.once('error', () => resolve(false));
    s.listen(port, '127.0.0.1', () => s.close(() => resolve(true)));
  });
}
/** 8877–8879 里取 n 个空闲端口；prefer 优先（APK 里写死的联调服务器端口） */
export async function freePorts(n, prefer) {
  const out = [];
  const order = [prefer, 8879, 8878, 8877].filter((p, i, a) => p && a.indexOf(p) === i);
  for (const p of order) if (out.length < n && (await portFree(p))) out.push(p);
  if (out.length < n) throw new Error('8877–8879 里空闲端口不够');
  return out;
}

/** APK 构建时写进去的默认信令服务器（PPDESK_DEV_SERVER=ws://10.0.2.2:端口 npm run android:dev）；读不到返回 null */
export function apkDevServer() {
  try {
    const core = fs.readFileSync(path.join(MOBILE, 'android', 'app', 'src', 'main', 'assets', 'public', 'js', 'core.js'), 'utf8');
    const m = core.match(/DEV_SERVER\s*=\s*(?:typeof\s+)?"(wss?:\/\/[^"]+)"/) || core.match(/"(ws:\/\/10\.0\.2\.2:\d+)"/);
    return m ? m[1] : null;
  } catch (_) {
    return null;
  }
}

/**
 * 本机信令服务器 + 桌面端开发版被控端（假屏幕、假输入：注入的事件写进 input-log.jsonl）。
 * mode：假屏幕内容 anim / desktop / desktop-cursor（默认 desktop-cursor：静止桌面 + 可拖动窗口，打字会出现在窗口里，光标画进画面）
 */
export async function startHost({ port, tmp, cleanups, mode = 'desktop-cursor', displays = 2, server: serverUrl = '' }) {
  const { _electron: electron } = createRequire(path.join(ROOT, 'package.json'))('playwright');
  if (!serverUrl) {
    const server = spawn(process.execPath, [path.join(ROOT, 'server', 'index.js')], {
      env: { ...process.env, PORT: String(port), HOST: '127.0.0.1', DATA_FILE: path.join(tmp, 'devices.json'), ICE_SERVERS: '[]' },
      stdio: 'ignore',
    });
    cleanups.push(() => server.kill('SIGTERM'));
    await waitFor(async () => (await fetch(`http://127.0.0.1:${port}/health`)).ok, '信令服务器');
  }
  const dir = path.join(tmp, 'host');
  const env = {
    ...process.env,
    PPDESK_SERVER: serverUrl || `ws://127.0.0.1:${port}`,
    PPDESK_USER_DATA: dir,
    PPDESK_FAKE_SCREEN: '1',
    PPDESK_FAKE_SCREEN_MODE: mode,
    PPDESK_FAKE_DISPLAYS: String(displays),
    PPDESK_FAKE_INPUT: '1',
  };
  delete env.ELECTRON_RUN_AS_NODE;
  const A = await electron.launch({ args: [ROOT], cwd: ROOT, env });
  cleanups.push(() => A.close().catch(() => {}));
  const main = await A.firstWindow();
  // 被控端的系统剪贴板换成内存：不碰本机剪贴板，测试里读对方「粘贴」到的内容
  await A.evaluate(({ clipboard }) => {
    globalThis.__clip = '';
    globalThis.__w = [];
    clipboard.readText = () => globalThis.__clip;
    clipboard.writeText = (t) => { globalThis.__clip = String(t); globalThis.__w.push(String(t)); };
  });
  const id = await waitFor(async () => {
    const d = ((await main.textContent('#self-id')) || '').replace(/\s/g, '');
    return /^\d{9}$/.test(d) ? d : null;
  }, '被控端 ID');
  await main.click('.allow-switch .switch');
  const code = await waitFor(async () => { const c = (await main.textContent('#self-code')).trim(); return /^[A-Z2-9]{8}$/.test(c) ? c : null; }, '验证码');
  const logFile = path.join(dir, 'input-log.jsonl');
  return {
    A, main, id, code, dir,
    readInputLog() {
      return fs.existsSync(logFile) ? fs.readFileSync(logFile, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)) : [];
    },
    clipWrites: () => A.evaluate(() => globalThis.__w.slice()),
    /** 被控端剪贴板（内存）：设成 text 后被控端的剪贴板同步会把它推给手机 */
    setClip: (text) => A.evaluate((_e, t) => { globalThis.__clip = t; }, text),
    /** 被控端日志（logs/ppdesk.log）里匹配 re 的行 */
    logLines(re) {
      const f = path.join(dir, 'logs', 'ppdesk.log');
      return fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split('\n').filter((l) => re.test(l)) : [];
    },
    /** 被控端主界面当前显示的临时验证码（每次会话结束后会换新的） */
    currentCode: () => waitFor(async () => { const c = (await main.textContent('#self-code')).trim(); return /^[A-Z2-9]{8}$/.test(c) ? c : null; }, '验证码'),
  };
}

export function screencap(name) {
  fs.mkdirSync(SHOTS, { recursive: true });
  const file = path.join(SHOTS, `android-${name}.png`);
  try {
    fs.writeFileSync(file, execFileSync(ADB, ['exec-out', 'screencap', '-p'], { maxBuffer: 64 << 20 }));
  } catch (e) {
    log('截图失败', e.message);
  }
  return file;
}

/** 极简 CDP 客户端：只用 Runtime.evaluate（WebView 不支持 Playwright 的 connectOverCDP） */
export async function cdpConnect(port) {
  const list = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
  const target = list.find((t) => t.type === 'page' && /^https:\/\/localhost/.test(t.url));
  if (!target) throw new Error('找不到 App 页面：' + JSON.stringify(list.map((t) => t.url)));
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
  let id = 0;
  const pending = new Map();
  const errors = [];
  const consoleLines = [];
  ws.onmessage = (m) => {
    const d = JSON.parse(m.data);
    if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id); }
    if (d.method === 'Runtime.exceptionThrown') errors.push(d.params.exceptionDetails.text + ' ' + ((d.params.exceptionDetails.exception || {}).description || ''));
    if (d.method === 'Runtime.consoleAPICalled') {
      const fmt = (a) => {
        if (a.value !== undefined) return typeof a.value === 'string' ? a.value : JSON.stringify(a.value);
        if (a.preview && a.preview.properties) return '{' + a.preview.properties.map((p) => `${p.name}: ${p.value}`).join(', ') + '}';
        return a.description || '';
      };
      const line = d.params.args.map(fmt).join(' ');
      consoleLines.push(`${d.params.type}: ${line}`);
      if (d.params.type === 'error') errors.push('console.error ' + line);
    }
  };
  const send = (method, params) => new Promise((r) => { const i = ++id; pending.set(i, r); ws.send(JSON.stringify({ id: i, method, params })); });
  await send('Runtime.enable', {});
  async function js(expr) {
    const r = await send('Runtime.evaluate', { expression: `(async () => { ${expr} })()`, awaitPromise: true, returnByValue: true });
    if (r.result && r.result.exceptionDetails) throw new Error('页面执行出错：' + ((r.result.exceptionDetails.exception || {}).description || r.result.exceptionDetails.text));
    return r.result && r.result.result ? r.result.result.value : undefined;
  }
  // 远程画面页（iframe）里执行：w = iframe 的 window，d = 它的 document
  const fjs = (expr) => js(`const fr = document.querySelector('.viewer-frame'); if (!fr) return null; const w = fr.contentWindow, d = w.document; ${expr}`);
  // cdp：直接发其它 CDP 命令（如 Input.imeSetComposition / Input.insertText 模拟输入法组合输入）
  return { js, fjs, cdp: send, errors, consoleLines, close: () => ws.close() };
}

/** 安装（可选）并冷启动 App，接上 WebView 调试接口。返回 P（js / fjs） */
export async function launchApp({ cdpPort, cleanups, install = true, clear = true }) {
  if (install) {
    try {
      adb('install', '-r', APK);
    } catch (e) {
      // 已装的是另一把证书签的包（调试版 ↔ 正式版）：先卸载再装
      if (!/INSTALL_FAILED_UPDATE_INCOMPATIBLE|signatures do not match/i.test(String(e.stderr || e.message))) throw e;
      log('已装的包签名不同，先卸载');
      adb('uninstall', PKG);
      adb('install', APK);
    }
  }
  if (clear) adb('shell', 'pm', 'clear', PKG);
  else adb('shell', 'am', 'force-stop', PKG);
  try { adb('shell', 'pm', 'grant', PKG, 'android.permission.ACCESS_LOCAL_NETWORK'); } catch (_) { /* 安卓 17 以下没有这个权限 */ }
  // 模拟器上第一次沉浸式全屏会弹系统说明（「向下滑动退出全屏」），测试里预先确认掉（只改模拟器设置）
  try { adb('shell', 'settings', 'put', 'secure', 'immersive_mode_confirmations', 'confirmed'); } catch (_) { /* ignore */ }
  const t0 = Date.now();
  adb('shell', 'am', 'start', '-W', '-n', `${PKG}/.MainActivity`);
  const pid = await waitFor(() => adb('shell', 'pidof', PKG), 'App 进程');
  const sock = await waitFor(() => {
    const m = adb('shell', 'cat', '/proc/net/unix').match(new RegExp(`@(webview_devtools_remote_${pid})`));
    return m && m[1];
  }, 'WebView 调试接口（需 --dev 构建；正式包只在 userdebug 系统的模拟器上有）');
  try { adb('forward', '--remove', `tcp:${cdpPort}`); } catch (_) { /* ignore */ }
  adb('forward', `tcp:${cdpPort}`, `localabstract:${sock}`);
  cleanups.push(() => { try { adb('forward', '--remove', `tcp:${cdpPort}`); } catch (_) { /* ignore */ } });
  const P = await waitFor(() => cdpConnect(cdpPort), 'WebView 调试连接', 20000, 500);
  cleanups.push(() => P.close());
  await waitFor(() => P.js("return !!document.getElementById('btn-settings')"), '主界面加载');
  P.launchedAt = t0;
  return P;
}

/**
 * 真实触摸：屏幕物理像素坐标。toScreen 把页面 CSS 坐标换算成屏幕坐标（calibrate 之后可用）。
 */
export function createDevice(P) {
  const dev = { dpr: 1, offX: 0, offY: 0, W: 0, H: 0, rot: 0, touchDev: null, natW: 0, natH: 0 };
  dev.refreshSize = () => {
    const s = adb('shell', 'wm', 'size').match(/(\d+)x(\d+)/);
    dev.natW = Number(s[1]);
    dev.natH = Number(s[2]);
    const r = adb('shell', 'dumpsys', 'input').match(/SurfaceOrientation:\s*(\d)/) || adb('shell', 'dumpsys', 'window', 'displays').match(/mRotation=(?:ROTATION_)?(\d+)/);
    dev.rot = r ? Number(r[1]) % 90 === 0 && Number(r[1]) >= 90 ? Number(r[1]) / 90 : Number(r[1]) : 0;
    dev.W = dev.rot % 2 ? dev.natH : dev.natW;
    dev.H = dev.rot % 2 ? dev.natW : dev.natH;
    return dev;
  };
  /** 点一下读回 clientX/Y 算出 WebView 在屏幕上的偏移（沉浸式全屏前后不同） */
  dev.calibrate = async (inFrame) => {
    dev.refreshSize();
    dev.dpr = await P.js('return window.devicePixelRatio');
    const doc = inFrame ? 'd' : 'document';
    const run = inFrame ? P.fjs : P.js;
    await run(`window.__cal = null; ${doc}.addEventListener('pointerdown', (e) => { window.__cal = [e.clientX, e.clientY]; }, { capture: true, once: true });`);
    const calX = Math.round(dev.W / 2);
    const calY = Math.round(dev.H * 0.8);
    adb('shell', 'input', 'tap', String(calX), String(calY));
    const cal = await waitFor(() => run('return window.__cal'), '校准点击', 5000);
    dev.offX = calX - cal[0] * dev.dpr;
    dev.offY = calY - cal[1] * dev.dpr;
    return dev;
  };
  /** 不阻塞的滑动（滑动期间要在页面上采样帧率等） */
  dev.swipeAsync = (x1, y1, x2, y2, ms) => new Promise((resolve) => {
    execFile(ADB, ['shell', 'input', 'swipe', ...[x1, y1, x2, y2].map((v) => String(Math.round(v))), String(ms || 300)], () => resolve());
  });
  /** 读屏幕上一个像素（当前方向的坐标）→ [r, g, b]；用不带 -p 的原始截图，免得解 PNG */
  dev.pixel = (x, y) => {
    const buf = execFileSync(ADB, ['exec-out', 'screencap'], { maxBuffer: 64 << 20 });
    const w = buf.readUInt32LE(0);
    const h = buf.readUInt32LE(4);
    const head = buf.length - w * h * 4; // 安卓 10 起头部 16 字节（多一个色彩空间），之前 12 字节
    const o = head + (Math.round(y) * w + Math.round(x)) * 4;
    return [buf[o], buf[o + 1], buf[o + 2]];
  };
  dev.toScreen = (x, y) => [Math.round(dev.offX + x * dev.dpr), Math.round(dev.offY + y * dev.dpr)];
  dev.tap = (x, y) => adb('shell', 'input', 'tap', String(Math.round(x)), String(Math.round(y)));
  dev.swipe = (x1, y1, x2, y2, ms) => adb('shell', 'input', 'swipe', ...[x1, y1, x2, y2].map((v) => String(Math.round(v))), String(ms || 300));
  /** 点页面元素（CSS 选择器）的中心 */
  dev.tapEl = async (inFrame, sel) => {
    // 横向滚动条里的按钮（按键栏的 F 键等）先滚进可见区域
    const code = `const el = ${inFrame ? 'd' : 'document'}.querySelector(${JSON.stringify(sel)}); if (!el) return null; el.scrollIntoView({ block: 'nearest', inline: 'nearest' }); const r = el.getBoundingClientRect(); return r.width ? [r.left + r.width / 2, r.top + r.height / 2] : null;`;
    const c = await waitFor(() => (inFrame ? P.fjs(code) : P.js(code)), '元素可见 ' + sel, 5000);
    dev.tap(...dev.toScreen(c[0], c[1]));
    await sleep(300);
  };

  // ---------------------------------------------------------------- 多点触控（模拟器的 virtio 触摸屏，协议 B）
  function findTouchDev() {
    if (dev.touchDev) return dev.touchDev;
    const out = adb('shell', 'getevent', '-pl');
    const blocks = out.split(/add device \d+: /).slice(1);
    for (const b of blocks) {
      const m = b.match(/^(\S+)/);
      if (/ABS_MT_POSITION_X/.test(b) && /ABS_MT_SLOT/.test(b)) {
        const mx = b.match(/ABS_MT_POSITION_X\s*:.*max (\d+)/);
        const my = b.match(/ABS_MT_POSITION_Y\s*:.*max (\d+)/);
        dev.touchDev = { path: m[1], maxX: Number(mx[1]), maxY: Number(my[1]) };
        return dev.touchDev;
      }
    }
    throw new Error('找不到多点触控设备');
  }
  /** 屏幕（当前方向）坐标 → 触摸屏原始坐标（自然方向） */
  function raw(x, y) {
    const t = findTouchDev();
    let nx;
    let ny;
    switch (dev.rot) {
      case 1: nx = dev.natW - y; ny = x; break; // 逆时针转 90°（横屏）
      case 2: nx = dev.natW - x; ny = dev.natH - y; break;
      case 3: nx = y; ny = dev.natH - x; break;
      default: nx = x; ny = y;
    }
    return [Math.round((nx / dev.natW) * t.maxX), Math.round((ny / dev.natH) * t.maxY)];
  }
  /** 能不能直接写触摸屏设备（模拟器上要 adb root；真机一般不行，多指手势就跳过） */
  dev.canMultitouch = () => {
    try {
      const t = findTouchDev();
      return adb('shell', `test -w ${t.path} && echo ok || echo no`) === 'ok';
    } catch (_) {
      return false;
    }
  };
  function ev(type, code, value) {
    const b = Buffer.alloc(24);
    b.writeUInt16LE(type, 16);
    b.writeUInt16LE(code, 18);
    b.writeInt32LE(value, 20);
    return b;
  }
  let trackId = 100;
  /**
   * frames：[{ f: [[x, y] | null, …]（每个槽位一根手指，null = 抬起 / 不在），ms: 这一帧之后停多久 }]
   * 写成一串小文件，在设备上按帧 cat 进触摸屏设备（帧间 sleep），整个手势一次 adb 调用完成，时序稳定。
   */
  dev.multitouch = (frames) => {
    const t = findTouchDev();
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-mt-'));
    const ids = [];
    const down = [];
    const script = ['cd /data/local/tmp/ppmt'];
    frames.forEach((fr, i) => {
      const parts = [];
      fr.f.forEach((p, slot) => {
        // ABS_MT_TOOL_TYPE 写明是手指（0）：这个虚拟触摸屏也声明了触控笔按键，不写的话输入法可能当成触控笔（弹手写引导）
        if (p && !down[slot]) { down[slot] = true; ids[slot] = trackId++; parts.push(ev(3, 0x2f, slot), ev(3, 0x39, ids[slot]), ev(3, 0x37, 0), ev(3, 0x3a, 50), ev(3, 0x30, 5)); }
        else if (p) parts.push(ev(3, 0x2f, slot));
        if (p) { const [rx, ry] = raw(p[0], p[1]); parts.push(ev(3, 0x35, rx), ev(3, 0x36, ry)); }
        if (!p && down[slot]) { down[slot] = false; parts.push(ev(3, 0x2f, slot), ev(3, 0x39, -1)); }
      });
      parts.push(ev(0, 0, 0));
      fs.writeFileSync(path.join(dir, `f${i}`), Buffer.concat(parts));
      script.push(`cat f${i} > ${t.path}`);
      if (fr.ms) script.push(`sleep ${(fr.ms / 1000).toFixed(3)}`);
    });
    fs.writeFileSync(path.join(dir, 'run.sh'), script.join('\n') + '\n');
    adb('shell', 'rm', '-rf', '/data/local/tmp/ppmt');
    adb('push', dir + '/.', '/data/local/tmp/ppmt');
    adb('shell', 'sh', '/data/local/tmp/ppmt/run.sh');
    fs.rmSync(dir, { recursive: true, force: true });
  };
  /** 两指（或多指）从 a 点组平滑移动到 b 点组：pts0/pts1 为 [[x,y],…]，steps 帧，每帧 ms */
  dev.fingers = (pts0, pts1, { steps = 10, ms = 16, hold = 0, liftTogether = true } = {}) => {
    const frames = [{ f: pts0, ms: hold || ms }];
    for (let i = 1; i <= steps; i++) {
      const k = i / steps;
      frames.push({ f: pts0.map((p, j) => [p[0] + (pts1[j][0] - p[0]) * k, p[1] + (pts1[j][1] - p[1]) * k]), ms });
    }
    if (liftTogether) frames.push({ f: pts0.map(() => null), ms: 0 });
    dev.multitouch(frames);
  };
  return dev;
}
