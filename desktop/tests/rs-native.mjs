// Rust 原生控制端 ↔ Rust 被控端 全流程测试（SPEC-RS §18，M3-B）：
//   本地信令服务器（127.0.0.1:8877）+ Rust 被控端（隐藏窗口，测试画面 ×2、假输入、自动同意）
//   + Rust 控制端（dev-flags 构建；画面由 webrtc-rs 收流，mac：VideoToolbox 解码、Metal 画在透明 WKWebView 下面；
//     Windows：Media Foundation 解码、D3D11 + DirectComposition 画在透明 WebView2 下面）。
//   两个进程用不同的 PPDESK_USER_DATA / PPDESK_E2E_DIR，经 cmd.jsonl 在各自页面里执行脚本。
// 覆盖：连接 + 验证码 → 原生模式（html.ppdesk-native、decoderImplementation=VideoToolbox）出画面、统计「直连」；
//       键鼠（含 input 通道带序号的移动、停下后经 ctrl 补发、滚轮前补位置）→ 被控端 input-log；剪贴板双向；文件（3MB，分片批量 + 背压）；
//       显示器切换（1920×1080）、画质切换（流畅限宽 1280）；改窗口大小、全屏 → 画面层可绘制区域跟着变；
//       延迟（测试画面时间条码：原生「抓屏 → 上屏」vs 同一画面的 WebView 播放「抓屏 → rVFC」）；
//       网络丢包 5%（被控端出口丢包，可重传）→ NACK 恢复、不冻结；断开 / 重新连接；
//       回退：PPDESK_VIEWER=webview、PPDESK_FAKE_NATIVE_FAIL=decoder（answer 前失败 → 无感改用 WebView）、
//       =decode（运行中失败 → 结束并提示，重新连接后用 WebView）；
//       Windows 另测：从屏幕像素读出画面层上的时间条码（证明画面确实透过透明 WebView2 显示）、=no-h264（模拟 Windows N → 改用 WebView 播放）。
// 运行：node desktop/tests/rs-native.mjs（先 npm ci --prefix server；脚本会自动 cargo build --features dev-flags）
// 只停自己启动的进程（按 PID）。端口被占用时设 E2E_PORT=8878。结果（延迟对比）写到 $GITHUB_STEP_SUMMARY（若有）。
import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const ROOT = path.resolve(DESKTOP, '..');
const PORT = Number(process.env.E2E_PORT || 8877);
const SERVER_URL = `ws://127.0.0.1:${PORT}`;
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-native-'));
const EXE = process.env.PPDESK_EXE || path.join(DESKTOP, 'target', 'debug', process.platform === 'win32' ? 'ppdesk.exe' : 'ppdesk');
const HOST_DL = path.join(TMP, 'host-downloads');
// macOS CI 虚拟机上 VideoToolbox 编码只有约 10fps
const MIN_FPS = Number(process.env.E2E_MIN_FPS || 20);
// mDNS Query timed out：WebView 播放时 WKWebView 给出 .local 候选，被控端解析不到（不影响直连候选）
const BENIGN_ERROR = /sendto|Network is unreachable|No route to host|Can't assign requested address|Host is down|mDNS Query \d+ timed out|asset not found: favicon\.ico|Failed to write packet to/i;

const cleanups = [];
const errors = [];
let step = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
function log(...a) {
  console.log(`[native ${((Date.now() - t0) / 1000).toFixed(1).padStart(5)}s]`, ...a);
}
function stepLog(name) {
  step++;
  log(`步骤 ${step}：${name}`);
}
function assert(cond, msg) {
  if (!cond) throw new Error('断言失败：' + msg);
}
async function waitFor(fn, desc, timeout = 15000, interval = 150) {
  const start = Date.now();
  let last;
  while (Date.now() - start < timeout) {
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
const fmt = (id) => id.replace(/^(\d{3})(\d{3})(\d{3})$/, '$1 $2 $3');
const readJson = (f) => JSON.parse(fs.readFileSync(f, 'utf8'));
const readLines = (f) => (fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []);
function pct(arr, p) {
  const s = [...arr].sort((a, b) => a - b);
  return s.length ? s[Math.min(s.length - 1, Math.floor((s.length * p) / 100))] : NaN;
}

// ---------------------------------------------------------------- 信令服务器
async function startServer() {
  const busy = await fetch(`http://127.0.0.1:${PORT}/health`).then(() => true, () => false);
  if (busy) throw new Error(`端口 ${PORT} 已被占用（可能是别的测试在跑），请稍后再试或设 E2E_PORT=8878/8879`);
  const proc = spawn(process.execPath, [path.join(ROOT, 'server', 'index.js')], {
    env: { ...process.env, PORT: String(PORT), HOST: '127.0.0.1', DATA_FILE: path.join(TMP, 'server', 'devices.json'), ICE_SERVERS: '[]' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  proc.stderr.on('data', (d) => errors.push('[server stderr] ' + String(d).trim()));
  cleanups.push(() => proc.exitCode === null && proc.kill('SIGTERM'));
  await waitFor(async () => (await fetch(`http://127.0.0.1:${PORT}/health`)).ok, '信令服务器 /health');
  log(`信令服务器 pid=${proc.pid} ${SERVER_URL}`);
}

// ---------------------------------------------------------------- Rust 进程（被控端 / 控制端）
class RustApp {
  constructor(name, role) {
    this.name = name;
    this.role = role;
    this.data = path.join(TMP, name);
    this.e2e = path.join(TMP, name + '-e2e');
    this.proc = null;
    this.cmdId = 0;
    this.allowErrors = [];
  }
  state() {
    try {
      return readJson(path.join(this.e2e, 'state.json'));
    } catch (_) {
      return null;
    }
  }
  log() {
    try {
      return fs.readFileSync(path.join(this.data, 'logs', 'ppdesk.log'), 'utf8');
    } catch (_) {
      return '';
    }
  }
  async start(extraEnv = {}) {
    fs.rmSync(path.join(this.e2e, 'state.json'), { force: true });
    fs.mkdirSync(this.e2e, { recursive: true });
    fs.mkdirSync(this.data, { recursive: true });
    if (this.role === 'host') {
      fs.writeFileSync(path.join(this.data, 'config.json'), JSON.stringify({ allowRemote: true, verifyMode: 'temp' }, null, 2));
    }
    // 重启后 cmd.jsonl 从头读：清掉旧命令
    fs.rmSync(path.join(this.e2e, 'cmd.jsonl'), { force: true });
    fs.rmSync(path.join(this.e2e, 'result.jsonl'), { force: true });
    const base = { PPDESK_SERVER: SERVER_URL, PPDESK_USER_DATA: this.data, PPDESK_E2E_DIR: this.e2e, PPDESK_LOG_STDERR: '1' };
    const roleEnv =
      this.role === 'host'
        ? { PPDESK_AUTO_ACCEPT: '1', PPDESK_FAKE_SCREEN: '2', PPDESK_FAKE_INPUT: '1', PPDESK_DOWNLOAD_DIR: HOST_DL }
        : {};
    const env = { ...process.env, ...base, ...roleEnv, ...extraEnv };
    for (const k of Object.keys(env)) if (env[k] === undefined || env[k] === null) delete env[k];
    const proc = spawn(EXE, ['--hidden'], { env, stdio: ['ignore', 'pipe', 'pipe'] });
    proc.stderr.on('data', (d) => {
      for (const line of String(d).split('\n')) {
        if (process.env.E2E_VERBOSE && line.trim()) console.log(`  [${this.name}] ` + line);
        if (/ (ERROR|FATAL) |PAGE \[\w+\] error /.test(line) && !BENIGN_ERROR.test(line) && !this.allowErrors.some((r) => r.test(line))) {
          errors.push(`[${this.name}] ` + line);
        }
      }
    });
    this.proc = proc;
    this.cmdId = 0;
    cleanups.push(() => proc.exitCode === null && proc.kill('SIGTERM'));
    const st = await waitFor(() => {
      if (proc.exitCode !== null) throw new Error(`${this.name} 进程已退出 code=` + proc.exitCode);
      const s = this.state();
      return s && s.online && /^\d{9}$/.test(s.deviceId || '') ? s : null;
    }, `${this.name} 注册上线`, 20000);
    log(`${this.name} pid=${proc.pid} ID ${fmt(st.deviceId)}`);
    return st;
  }
  async stop() {
    const p = this.proc;
    if (!p || p.exitCode !== null) return;
    p.kill('SIGTERM');
    await waitFor(() => p.exitCode !== null || p.signalCode !== null, `${this.name} 退出`, 5000);
  }
  async raw(cmd, timeout = 10000) {
    const id = ++this.cmdId;
    fs.appendFileSync(path.join(this.e2e, 'cmd.jsonl'), JSON.stringify({ id, ...cmd }) + '\n');
    const r = await waitFor(() => readLines(path.join(this.e2e, 'result.jsonl')).find((x) => x && x.id === id), `${this.name}#${id}`, timeout, 50);
    if (!r.ok) throw new Error(`${this.name}#${id}（${cmd.window || ''}）失败：${r.error}`);
    return r.value;
  }
  eval(win, js, timeout = 10000, focus = false) {
    return this.raw({ window: win, js, focus }, timeout);
  }
  async wait(win, expr, desc, timeout = 15000) {
    return waitFor(async () => {
      try {
        return await this.eval(win, `return (${expr});`, 3000);
      } catch (e) {
        if (/窗口不存在/.test(e.message)) return null;
        throw e;
      }
    }, desc, timeout, 200);
  }
  inputLog() {
    return readLines(path.join(this.data, 'input-log.jsonl'));
  }
  clipWrites() {
    return readLines(path.join(this.e2e, 'clipboard-writes.jsonl'));
  }
}

const H = new RustApp('host', 'host');
const C = new RustApp('ctl', 'ctl');

// ---------------------------------------------------------------- 控制端页面操作
async function connect(code) {
  const hs = H.state();
  await C.wait('main', `document.getElementById('self-id') && /\\d/.test(document.getElementById('self-id').textContent)`, '控制端主界面就绪');
  await C.eval('main', `
    const i = document.getElementById('partner-id');
    i.value = ${JSON.stringify(hs.deviceId)};
    i.dispatchEvent(new Event('input', { bubbles: true }));
    document.getElementById('btn-connect').click();`);
  await C.wait('viewer', `location.pathname.endsWith('/viewer/viewer.html') && document.readyState === 'complete'`, '打开控制端窗口');
  await submit(code || hs.tempCode);
}
async function submit(code) {
  await C.wait('viewer', `document.getElementById('code-input').offsetParent !== null`, '验证码输入框出现');
  await C.eval('viewer', `
    const i = document.getElementById('code-input');
    i.value = ${JSON.stringify(code)};
    i.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 50));
    document.getElementById('code-submit').click();`);
}
const isNative = () => C.eval('viewer', `return document.documentElement.classList.contains('ppdesk-native');`);
const videoSize = () => C.eval('viewer', `const v = document.getElementById('video'); return v.videoWidth + 'x' + v.videoHeight;`);
const nativeStats = () =>
  C.eval('viewer', `const l = await window.__TAURI__.core.invoke('native_stats'); return l.find((s) => s.type === 'inbound-rtp');`);
async function pageStats() {
  return C.eval('viewer', `
    const t = (id) => (document.getElementById(id)?.textContent || '').trim();
    return { phase: (document.body.className.match(/state-(\\w+)/) || [])[1], fps: parseInt(t('st-fps'), 10) || 0, res: t('st-res'), path: t('st-path'), text: t('tb-stats') };`);
}
async function expectSize(size, desc, timeout = 20000) {
  return waitFor(async () => ((await videoSize()) === size ? size : null), `${desc}：画面 ${size}`, timeout, 300);
}
/** 原生：解码帧数在涨（统计来自 Rust） */
async function expectNativeFrames(desc, min = 20) {
  const a = (await nativeStats()).framesDecoded;
  return waitFor(async () => {
    const s = await nativeStats();
    // 锁屏时窗口不上屏（presentedTime = 0 不算上屏），只看解码
    return s.framesDecoded >= a + min && (s.framesRendered > 0 || screenLocked()) ? s : null;
  }, `${desc}：继续解码出帧`, 15000, 300);
}

/** 原生模式的延迟：开启测量钩子，取「抓屏 → 上屏」等各段 */
async function nativeLatency(ms = 4000) {
  await C.eval('viewer', `await window.__TAURI__.core.invoke('native_lat', { on: true });`);
  await sleep(ms);
  const s = await C.eval('viewer', `return await window.__TAURI__.core.invoke('native_lat', { on: false });`);
  return {
    n: s.length,
    total: s.map((x) => x.presented - x.capture),
    net: s.map((x) => x.recv - x.capture),
    asm: s.map((x) => x.assembled - x.recv),
    dec: s.map((x) => x.decoded - x.assembled),
    pres: s.map((x) => x.presented - x.decoded),
  };
}
/** WebView 播放的延迟：rVFC 回调时读画面顶部条码（与 electron-to-rs.mjs 相同的方法） */
async function webviewLatency(samples = 90) {
  return C.eval('viewer', `
    const v = document.getElementById('video');
    const c = document.createElement('canvas');
    c.width = v.videoWidth; c.height = v.videoHeight;
    const g = c.getContext('2d', { willReadFrequently: true });
    const out = [];
    for (let k = 0; k < ${samples}; k++) {
      await new Promise((r) => (v.requestVideoFrameCallback ? v.requestVideoFrameCallback(() => r()) : setTimeout(r, 33)));
      const now = Date.now();
      g.drawImage(v, 0, 0);
      const w = Math.min(c.width, 16 + 64 * 16);
      const px = g.getImageData(0, 0, w, 32).data;
      let val = 0n;
      for (let i = 0; i < 64; i++) {
        const o = (24 * w + 16 + i * 16 + 8) * 4;
        const l = 0.2126 * px[o] + 0.7152 * px[o + 1] + 0.0722 * px[o + 2];
        val = (val << 1n) | (l > 128 ? 1n : 0n);
      }
      const ts = Number(val);
      if (ts > now - 60000 && ts <= now + 1000) out.push(now - ts);
    }
    return out;`, 60000, true);
}
const SHOTS = path.join(DESKTOP, 'tests', 'screenshots');
/** 整屏截图（原生画面在 WebView 下面，WebView 自己的截图里看不到；锁屏时不截） */
function shot(name) {
  if (screenLocked()) return;
  fs.mkdirSync(SHOTS, { recursive: true });
  const file = path.join(SHOTS, `native-${name}.png`);
  let r;
  if (process.platform === 'darwin') {
    r = spawnSync('screencapture', ['-x', file], { encoding: 'utf8' });
  } else if (IS_WIN) {
    const ps = `Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.SystemInformation]::VirtualScreen; ` +
      `$bmp=New-Object System.Drawing.Bitmap $b.Width,$b.Height; $g=[System.Drawing.Graphics]::FromImage($bmp); ` +
      `$g.CopyFromScreen($b.Left,$b.Top,0,0,$bmp.Size); $bmp.Save('${file.replace(/'/g, "''")}'); $g.Dispose(); $bmp.Dispose()`;
    r = spawnSync('powershell', ['-NoProfile', '-Command', ps], { encoding: 'utf8' });
  } else return;
  if (r.status !== 0) log(`  截图失败：${(r.stderr || '').trim()}`);
}
/** 本机屏幕是否锁定（锁定时窗口不上屏：Metal 的 presentedHandler 和 rVFC 都不触发，只能跳过延迟测量） */
function screenLocked() {
  if (process.platform !== 'darwin') return false;
  const r = spawnSync('ioreg', ['-n', 'Root', '-d1', '-a'], { encoding: 'utf8' });
  return /CGSSessionScreenIsLocked<\/key>\s*<true\/>/.test(r.stdout || '');
}
const IS_WIN = process.platform === 'win32';
/**
 * Windows（H-W1）：读合成后的屏幕，同时看两层 ——
 * 下层：原生画面层上测试画面的时间条码（被 WebView2 盖住时读不出来）；
 * 上层：页面在画面中间放的一个品红小方块（WebView2 内容要在画面上面、照常显示）。
 */
async function screenBarcode() {
  const s = await nativeStats();
  const [vx, vy, vw, vh] = s.ppdeskNative.viewport;
  const [fw, fh] = (await videoSize()).split('x').map(Number);
  const probe = await C.eval('viewer', `
    let p = document.getElementById('e2e-probe');
    if (!p) {
      p = document.createElement('div');
      p.id = 'e2e-probe';
      p.style.cssText = 'position:fixed;width:24px;height:24px;background:#ff00ff;z-index:99999;pointer-events:none';
      document.body.appendChild(p);
    }
    const r = document.getElementById('video').getBoundingClientRect();
    p.style.left = Math.round(r.left + r.width / 2 - 12) + 'px';
    p.style.top = Math.round(r.top + r.height / 2 - 12) + 'px';
    await new Promise((ok) => requestAnimationFrame(() => requestAnimationFrame(ok)));
    const d = window.devicePixelRatio || 1;
    return [(Math.round(r.left + r.width / 2 - 12) + 12) * d, (Math.round(r.top + r.height / 2 - 12) + 12) * d];
  `);
  const pts = [];
  for (let i = 0; i < 64; i++) pts.push([vx + ((16 + i * 16 + 8) * vw) / fw, vy + (24 * vh) / fh]);
  pts.push(probe, [vx + vw / 4, vy + (vh * 3) / 4]);
  const now = Date.now();
  const px = await C.raw({ window: 'viewer', screenPixels: pts });
  let val = 0n;
  for (let i = 0; i < 64; i++) {
    const c = px[i] || [0, 0, 0];
    const l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    val = (val << 1n) | (l > 128 ? 1n : 0n);
  }
  const ts = Number(val);
  const pc = px[64] || [0, 0, 0];
  const probeOk = pc[0] > 200 && pc[1] < 60 && pc[2] > 200;
  const barOk = ts > now - 10000 && ts <= now + 1000;
  return { ok: barOk && probeOk, barOk, probeOk, lagMs: now - ts, sample: px.slice(0, 6).concat(px.slice(64)) };
}
let lastScreen = null;
/** 等屏幕上同时读出时间条码与页面方块（最多 8 秒）；读不出返回 null 并打印采样 */
async function screenVisible() {
  let last = null;
  for (let k = 0; k < 16; k++) {
    last = await screenBarcode();
    if (last.ok) break;
    await sleep(500);
  }
  // 方块留在页面上（截图里能看到；不挡事件，也不影响条码与延迟测量）
  lastScreen = last;
  if (last && last.ok) return last;
  log(`  ❌ 屏幕上${last && !last.barOk ? '读不出时间条码（画面层被盖住？）' : ''}${last && !last.probeOk ? '看不到页面方块（WebView2 内容被画面盖住？）' : ''}，采样 ${JSON.stringify(last && last.sample)}`);
  return null;
}
const summary = (arr) => `p50 ${pct(arr, 50)}ms / p95 ${pct(arr, 95)}ms（${arr.length} 帧）`;

async function sendInputs() {
  const before = H.inputLog().length;
  await C.eval('viewer', `await new Promise((ok, no) => { requestAnimationFrame(ok); setTimeout(() => no(new Error('requestAnimationFrame 未触发（窗口被遮挡？）')), 3000); });`, 10000, true);
  await C.eval('viewer', `
    const v = document.getElementById('video');
    const r = v.getBoundingClientRect();
    const at = (fx, fy) => ({ clientX: r.left + r.width * fx, clientY: r.top + r.height * fy, bubbles: true, cancelable: true });
    const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
    window.dispatchEvent(new MouseEvent('mousemove', at(0.3, 0.5)));
    await wait(80);
    window.dispatchEvent(new MouseEvent('mousemove', at(0.5, 0.5)));
    await wait(200);
    v.dispatchEvent(new MouseEvent('mousedown', { ...at(0.5, 0.5), button: 0, detail: 1 }));
    await wait(40);
    window.dispatchEvent(new MouseEvent('mouseup', { ...at(0.5, 0.5), button: 0, detail: 1 }));
    await wait(40);
    v.dispatchEvent(new MouseEvent('mousedown', { ...at(0.5, 0.5), button: 2, detail: 1 }));
    window.dispatchEvent(new MouseEvent('mouseup', { ...at(0.5, 0.5), button: 2, detail: 1 }));
    await wait(40);
    v.dispatchEvent(new WheelEvent('wheel', { ...at(0.5, 0.5), deltaY: 120, deltaMode: 0 }));
    await wait(80);
    window.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyA', key: 'a', bubbles: true, cancelable: true }));
    window.dispatchEvent(new KeyboardEvent('keyup', { code: 'KeyA', key: 'a', bubbles: true, cancelable: true }));`);
  const evts = await waitFor(() => {
    const all = H.inputLog().slice(before);
    const has = (fn) => all.some(fn);
    const ok = has((e) => e.t === 'mm') && has((e) => e.t === 'md' && e.b === 0) && has((e) => e.t === 'mu' && e.b === 0) &&
      has((e) => e.t === 'md' && e.b === 2) && has((e) => e.t === 'wh') && has((e) => e.t === 'kd' && e.code === 'KeyA') && has((e) => e.t === 'ku' && e.code === 'KeyA');
    return ok ? all : null;
  }, '被控端 input-log 出现 mm/md/mu/右键/wh/kd/ku', 10000);
  const lastMm = evts.filter((e) => e.t === 'mm').pop();
  assert(Math.abs(lastMm.px - 640) <= 1 && Math.abs(lastMm.py - 360) <= 1, `像素坐标应约为 640,360：${JSON.stringify(lastMm)}`);
  return evts;
}

async function sendFile(n, name) {
  const seed = crypto.randomBytes(8);
  const payload = Buffer.alloc(n);
  for (let i = 0; i < n; i++) payload[i] = (i * 31 + seed[i % 8]) & 255;
  await C.eval('viewer', `
    const seed = ${JSON.stringify([...seed])};
    const n = ${n};
    const u = new Uint8Array(n);
    for (let i = 0; i < n; i++) u[i] = (i * 31 + seed[i % 8]) & 255;
    const dt = new DataTransfer();
    dt.items.add(new File([u], ${JSON.stringify(name)}, { type: 'application/octet-stream' }));
    const input = document.getElementById('file-input');
    input.files = dt.files;
    input.dispatchEvent(new Event('change', { bubbles: true }));`);
  const saved = path.join(HOST_DL, name);
  await waitFor(() => fs.existsSync(saved) && fs.statSync(saved).size === n, `文件 ${name} 完整写入被控端下载目录`, 60000, 300);
  assert(fs.readFileSync(saved).equals(payload), `文件 ${name} 内容一致`);
}

async function disconnect() {
  // 点击放到下一轮事件循环：断开会关掉这个窗口，同步点击时窗口可能在 eval 回结果之前就没了（CI macOS 偶发 ctl#N 超时）
  await C.eval('viewer', `setTimeout(() => document.getElementById('btn-disconnect').click(), 0);`);
  await waitFor(() => (H.state().activeSessions || []).length === 0, '被控端会话结束', 10000);
  await waitFor(async () => {
    try {
      await C.eval('viewer', 'return 1;', 1500);
      return false;
    } catch (e) {
      return /窗口不存在/.test(e.message);
    }
  }, '控制端窗口关闭', 10000);
}

// ---------------------------------------------------------------- 主流程
const report = [];
/** 不中断后续步骤、最后判失败的问题（便于一次 CI 拿到更多信息） */
const softFail = [];
async function main() {
  if (process.platform !== 'darwin' && !IS_WIN) {
    log('原生控制端只在 macOS / Windows 上：跳过');
    return;
  }
  if (!process.env.SKIP_BUILD) {
    log('cargo build -p ppdesk --features dev-flags');
    const r = spawnSync('cargo', ['build', '-p', 'ppdesk', '--features', 'dev-flags'], { cwd: DESKTOP, stdio: 'inherit' });
    if (r.status !== 0) throw new Error('cargo build 失败');
  }
  await startServer();

  stepLog('启动 Rust 被控端（测试画面 ×2、假输入）与 Rust 控制端（原生模式）');
  await H.start();
  await C.start();

  stepLog(`连接并输入临时码：原生控制端接管画面（${IS_WIN ? 'Media Foundation 解码 + D3D11 / DirectComposition' : 'VideoToolbox 解码 + Metal'}），统计显示直连`);
  await connect();
  await expectSize('1280x720', '首个画面', 30000);
  assert(await isNative(), '应为原生模式（html.ppdesk-native）');
  await C.eval('viewer', 'return 1;', 5000, true);
  await sleep(1500);
  shot('01-streaming');
  log(`  呈现诊断 ${JSON.stringify((await nativeStats()).ppdeskNative.presentDiag)}`);
  const s0 = await expectNativeFrames('原生解码', 30);
  const wantDec = IS_WIN ? /^MediaFoundation/ : /^VideoToolbox/;
  assert(wantDec.test(s0.decoderImplementation), '解码器不对：' + s0.decoderImplementation);
  assert(s0.ppdeskNative.codec === 'H264', '编码应为 H.264：' + s0.ppdeskNative.codec);
  const ps = await waitFor(async () => {
    const x = await pageStats();
    return x.phase === 'streaming' && x.path.includes('直连') && x.res === '1280×720' && x.fps >= MIN_FPS ? x : null;
  }, `统计栏：streaming、直连、1280×720、≥${MIN_FPS}fps`, 20000, 500);
  log(`  ${ps.text.replace(/\s+/g, ' ')}；解码器 ${s0.decoderImplementation}，画面层 ${s0.ppdeskNative.drawable.join('×')}`);
  log(`  呈现诊断 ${JSON.stringify((await nativeStats()).ppdeskNative.presentDiag)}`);
  assert(s0.ppdeskNative.drawable[0] > 0 && s0.ppdeskNative.viewport[2] > 0, '画面层应有可绘制区域和画面落点');
  // 组帧器用的 RTT 要来自实测（ctrl ping/pong 或 ICE），不能一直是默认的 100ms（审查问题：NACK 重发、放弃期限都按默认值算）
  const rtt = await waitFor(async () => {
    const n = (await nativeStats()).ppdeskNative;
    return n.rttSource && n.rttSource !== 'default' ? n : null;
  }, '组帧器 RTT 来自实测', 10000, 500);
  log(`  组帧器 RTT ${rtt.rttMs}ms（来源 ${rtt.rttSource}）`);
  assert(rtt.rttMs < 100, '同机 RTT 应远小于默认的 100ms：' + rtt.rttMs);
  if (IS_WIN) {
    // H-W1：画面层在 WebView2 下面，透明 WebView2 要能透出它（读合成后的屏幕像素里的时间条码）
    const sb = await screenVisible();
    if (sb) log(`  屏幕上读到时间条码：比现在晚 ${sb.lagMs}ms；采样 ${JSON.stringify(sb.sample)}`);
    else softFail.push('默认叠加方式下屏幕上读不出画面层（被 WebView2 盖住？见最后的「C1 实验」）');
  }

  stepLog('延迟（原生）：测试画面时间条码，抓屏 → 上屏');
  const locked = screenLocked();
  if (locked) log('  ⚠️ 屏幕已锁定：窗口不上屏，跳过延迟测量（解锁后或在 CI 上测）');
  // 把控制端窗口提到前台（被遮住的窗口 CAMetalLayer 拿不到 drawable）
  await C.eval('viewer', 'return 1;', 5000, true);
  await sleep(300);
  const nl = locked ? null : await nativeLatency();
  if (nl && nl.n < 20) {
    const x = await nativeStats();
    softFail.push(`原生延迟样本太少：${nl.n}（解码 ${x.framesDecoded}，上屏 ${x.framesRendered}，平均解码→上屏 ${x.ppdeskNative.avgPresentMs.toFixed(1)}ms，呈现诊断 ${JSON.stringify(x.ppdeskNative.presentDiag)}）`);
    log('  ❌ ' + softFail[softFail.length - 1]);
  } else if (nl) {
    log(`  原生 抓屏→上屏 ${summary(nl.total)}；其中 抓屏→首包 p50 ${pct(nl.net, 50)}ms，组帧 ${pct(nl.asm, 50)}ms，解码 ${pct(nl.dec, 50)}ms，解码→上屏 ${pct(nl.pres, 50)}ms`);
    log(`  呈现诊断 ${JSON.stringify((await nativeStats()).ppdeskNative.presentDiag)}`);
    report.push([IS_WIN ? '原生（Rust 收流 + Media Foundation + D3D11）' : '原生（Rust 收流 + VideoToolbox + Metal）', nl.total, `首包 ${pct(nl.net, 50)} / 组帧 ${pct(nl.asm, 50)} / 解码 ${pct(nl.dec, 50)} / 上屏 ${pct(nl.pres, 50)}`]);
  }

  stepLog('键鼠 → 被控端 input-log（移动走 input 通道带序号，点击 / 滚轮 / 按键走 ctrl）');
  const evts = await sendInputs();
  log(`  输入事件 ${evts.length} 条`);

  stepLog('剪贴板：控制端 → 被控端；被控端 → 控制端（两边都打桩）');
  const clipC = '原生控制端剪贴板 ' + crypto.randomBytes(4).toString('hex');
  fs.writeFileSync(path.join(C.e2e, 'clipboard.txt'), clipC);
  await C.eval('viewer', `window.dispatchEvent(new Event('blur')); window.dispatchEvent(new Event('focus'));`);
  await waitFor(() => H.clipWrites().includes(clipC), '被控端收到剪贴板', 8000);
  const clipH = '被控端剪贴板 ' + crypto.randomBytes(4).toString('hex');
  fs.writeFileSync(path.join(H.e2e, 'clipboard.txt'), clipH);
  await waitFor(() => C.clipWrites().includes(clipH), '控制端写入剪贴板', 8000);

  stepLog('文件：200KB 与 3MB（分片合并发送、背压）→ 被控端下载目录，内容一致');
  await sendFile(200 * 1024 + 123, '原生 小文件.bin');
  const tf = Date.now();
  await sendFile(3 * 1024 * 1024 + 7, '原生 大文件.bin');
  log(`  3MB 用时 ${Date.now() - tf}ms`);
  await C.wait('viewer', `/已发送到对方/.test(document.getElementById('toasts').textContent || '')`, '提示「已发送到对方」', 10000);

  stepLog('显示器切换到 fake-2（1920×1080），画面不中断');
  // 显示器菜单由被控端的 displays 消息生成（偶尔比文件步骤晚到）：先等元素出现
  await C.wait('viewer', `!!document.querySelector('[data-display-id="fake-2"]')`, '显示器菜单里有 fake-2', 10000);
  await C.eval('viewer', `document.querySelector('[data-display-id="fake-2"]').click();`);
  await expectSize('1920x1080', '切换显示器');
  shot('02-display2');
  await expectNativeFrames('切换显示器后');

  stepLog('画质「流畅」（限宽 1280）→ 1280×720；「高清」→ 1920×1080');
  await C.eval('viewer', `document.querySelector('[data-quality="smooth"]').click();`);
  await expectSize('1280x720', '流畅档');
  await C.eval('viewer', `document.querySelector('[data-quality="hd"]').click();`);
  await expectSize('1920x1080', '高清档');
  await C.eval('viewer', `document.querySelector('[data-display-id="fake-1"]').click();`);
  await expectSize('1280x720', '切回 fake-1');

  stepLog('改窗口大小与全屏：画面层可绘制区域跟着页面布局变化');
  const d0 = (await nativeStats()).ppdeskNative.drawable;
  await C.raw({ window: 'viewer', resize: [900, 600] });
  const d1 = await waitFor(async () => {
    const d = (await nativeStats()).ppdeskNative.drawable;
    return d[0] !== d0[0] && d[1] !== d0[1] ? d : null;
  }, '改窗口大小后可绘制区域变化', 10000, 300);
  const dpr = await C.eval('viewer', `return window.devicePixelRatio;`);
  assert(Math.abs(d1[0] - 900 * dpr) <= 2, `可绘制宽度应为 900×dpr：${d1}`);
  await C.eval('viewer', `window.ppdesk.setFullScreen(true);`);
  const d2 = await waitFor(async () => {
    const d = (await nativeStats()).ppdeskNative.drawable;
    return d[0] > d1[0] ? d : null;
  }, '全屏后可绘制区域变大', 15000, 300);
  await C.eval('viewer', `window.ppdesk.setFullScreen(false);`);
  await waitFor(async () => !(await C.eval('viewer', `return await window.ppdesk.isFullScreen();`)), '退出全屏', 15000, 300);
  log(`  可绘制区域 ${d0.join('×')} → ${d1.join('×')} → 全屏 ${d2.join('×')}`);
  if (IS_WIN) {
    const sb = await screenVisible();
    if (sb) log(`  改窗口大小 / 全屏后屏幕上仍读到时间条码（晚 ${sb.lagMs}ms）`);
    else softFail.push('改窗口大小 / 全屏后屏幕上读不出画面层');
  }
  shot('03-after-fullscreen');
  await expectNativeFrames('全屏切换后');

  stepLog('断开：被控端会话结束、控制端窗口关闭');
  await disconnect();
  assert(H.inputLog().some((e) => e.t === 'release-all'), '会话结束被控端应 release-all');
  // 原生垫片发的鼠标移动应经 input 通道（不排序、带序号 q）到达
  const mmc = H.log().match(/鼠标移动：input 通道 (\d+) 条，ctrl (\d+) 条，迟到丢弃 (\d+) 条/);
  assert(mmc && Number(mmc[1]) > 0, '鼠标移动应经 input 通道到达：' + (mmc && mmc[0]));
  log(`  ${mmc[0]}`);

  stepLog('网络丢包 5%（被控端出口丢包，可经 NACK 重传）：原生控制端 NACK 恢复、画面不冻结');
  await H.stop();
  await H.start({ PPDESK_FAKE_NET_LOSS: '5' });
  await connect();
  await expectSize('1280x720', '丢包下出画面', 30000);
  const l0 = await expectNativeFrames('丢包下', 30);
  await sleep(5000);
  const l1 = await nativeStats();
  const n1 = l1.ppdeskNative;
  log(`  5 秒：解码 ${l1.framesDecoded - l0.framesDecoded} 帧，缺包 ${n1.missing - l0.ppdeskNative.missing}，NACK ${l1.nackCount - l0.nackCount}，恢复 ${n1.recovered - l0.ppdeskNative.recovered}（平均 ${n1.avgRecoverMs.toFixed(1)}ms），放弃 ${n1.giveups}，PLI ${l1.pliCount}，冻结 ${l1.freezeCount}`);
  assert(n1.recovered > l0.ppdeskNative.recovered, '应有经 NACK 恢复的包');
  assert(l1.framesDecoded - l0.framesDecoded >= 5 * MIN_FPS * 0.7, '丢包下应持续出帧');
  if (!screenLocked()) {
    await C.eval('viewer', 'return 1;', 5000, true);
    const nll = await nativeLatency(3000);
    log(`  丢包 5% 时 原生 抓屏→上屏 ${summary(nll.total)}`);
    if (nll.n) report.push(['原生，丢包 5%', nll.total, `恢复平均 ${n1.avgRecoverMs.toFixed(1)}ms`]);
  }

  stepLog('重新连接（页面重载 → 新 connId，重新输入临时码）：仍是原生模式');
  // 与工具栏「重新连接」相同：重载控制端页面（主进程结束旧会话、换新 connId 重新发起）
  await C.eval('viewer', `setTimeout(() => location.reload(), 50);`);
  await waitFor(() => (H.state().activeSessions || []).length === 0, '旧会话结束', 10000);
  await sleep(500);
  await submit(H.state().tempCode);
  await expectSize('1280x720', '重新连接后出画面', 30000);
  assert(await isNative(), '重新连接后应仍为原生模式');
  await disconnect();
  await H.stop();
  await H.start();

  if (softFail.some((x) => x.startsWith('原生延迟')) && !screenLocked()) {
    stepLog('诊断：关掉画面层的垂直同步（PPDESK_VSYNC=0）再量一次原生延迟');
    await C.stop();
    await C.start({ PPDESK_VSYNC: '0' });
    await connect();
    await expectSize('1280x720', 'VSYNC=0 出画面', 30000);
    await sleep(1000);
    await C.eval('viewer', 'return 1;', 5000, true);
    const v0 = await nativeLatency();
    const x = await nativeStats();
    log(`  VSYNC=0：样本 ${v0.n}，${v0.n ? summary(v0.total) : ''}；解码 ${x.framesDecoded}，上屏 ${x.framesRendered}，呈现诊断 ${JSON.stringify(x.ppdeskNative.presentDiag)}`);
    if (v0.n) report.push(['原生，PPDESK_VSYNC=0', v0.total, '诊断']);
    await disconnect();
  }

  stepLog('回退：PPDESK_VIEWER=webview → WebView 播放；同一测试画面量延迟做对比');
  await C.stop();
  await C.start({ PPDESK_VIEWER: 'webview' });
  await connect();
  await expectSize('1280x720', 'WebView 播放出画面', 30000);
  assert(!(await isNative()), 'PPDESK_VIEWER=webview 时不应是原生模式');
  await C.eval('viewer', 'return 1;', 5000, true);
  await sleep(1000);
  shot('04-webview');
  await waitFor(async () => ((await pageStats()).fps >= MIN_FPS ? 1 : null), `WebView ≥${MIN_FPS}fps`, 15000, 500);
  if (!screenLocked()) {
    await C.eval('viewer', 'return 1;', 5000, true);
    const wl = await webviewLatency();
    if (wl.length < 20) softFail.push('WebView 延迟样本太少：' + wl.length);
    else {
      log(`  WebView 抓屏→rVFC ${summary(wl)}`);
      report.push([IS_WIN ? 'WebView 播放（WebView2 WebRTC）' : 'WebView 播放（WKWebView WebRTC）', wl, 'rVFC 回调时刻']);
    }
  }
  await disconnect();

  stepLog('回退：PPDESK_FAKE_NATIVE_FAIL=decoder（answer 前失败）→ 无感改用 WebView 播放');
  await C.stop();
  C.allowErrors = [/原生控制端出错|解码失败|VT 解码出错|PPDESK_FAKE_NATIVE_FAIL|没有可解的编码/];
  await C.start({ PPDESK_FAKE_NATIVE_FAIL: 'decoder' });
  await connect();
  await expectSize('1280x720', '回退后出画面', 30000);
  assert(!(await isNative()), '建解码器失败时应改用 WebView 播放');
  assert(/原生控制端建立失败，改用 WebView 播放/.test(C.log()), '日志应记录回退原因');
  await disconnect();

  if (IS_WIN) {
    stepLog('Windows N 模拟：PPDESK_FAKE_NATIVE_FAIL=no-h264（没有 H.264 解码器）→ Rust 被控端只给 H.264，改用 WebView 播放');
    await C.stop();
    await C.start({ PPDESK_FAKE_NATIVE_FAIL: 'no-h264' });
    await connect();
    await expectSize('1280x720', 'no-h264 回退后出画面', 30000);
    assert(!(await isNative()), '没有 H.264 解码器时连 Rust 被控端应改用 WebView 播放');
    assert(/原生控制端建立失败，改用 WebView 播放/.test(C.log()), '日志应记录回退原因');
    await disconnect();
  }

  stepLog('回退：PPDESK_FAKE_NATIVE_FAIL=decode（运行中失败）→ 结束并提示；重新连接后用 WebView 播放');
  await C.stop();
  await C.start({ PPDESK_FAKE_NATIVE_FAIL: 'decode' });
  await connect();
  await C.wait('viewer', `/解码出错/.test(document.getElementById('card-ended').textContent || '') && document.body.className.includes('state-ended')`, '提示「本机画面解码出错…请点击重新连接」', 30000);
  await waitFor(() => (H.state().activeSessions || []).length === 0, '被控端会话结束', 10000);
  await C.eval('viewer', `document.getElementById('btn-reconnect').click();`);
  await sleep(500);
  await submit(H.state().tempCode);
  await expectSize('1280x720', '重新连接后（WebView）出画面', 30000);
  assert(!(await isNative()), '运行中失败过的窗口重新连接应使用 WebView 播放');
  await disconnect();

  if (IS_WIN) {
    // C1 实验（SPEC-RS §18.15）：三种叠加方式下，画面层能否透过透明 WebView2 显示（读屏幕像素里的时间条码）
    stepLog('C1 实验：PPDESK_WIN_SURFACE = dcomp / dcomp-noblur / child，屏幕上能否读出画面');
    const res = [];
    for (const mode of ['dcomp', 'dcomp-noblur', 'child']) {
      await C.stop();
      await C.start({ PPDESK_WIN_SURFACE: mode });
      await connect();
      await expectSize('1280x720', `${mode} 出画面`, 30000);
      assert(await isNative(), `${mode} 应为原生模式`);
      await C.eval('viewer', 'return 1;', 5000, true);
      await sleep(1000);
      const r = await screenVisible();
      shot(`c1-${mode}`);
      const diag = (await nativeStats()).ppdeskNative.presentDiag;
      const ls = lastScreen || {};
      res.push(`${mode}：${r ? `两层都可见（条码晚 ${r.lagMs}ms）` : `画面层${ls.barOk ? '可见' : '不可见'}、页面层${ls.probeOk ? '可见' : '不可见'}`}，呈现 ${JSON.stringify(diag)}`);
      await disconnect();
    }
    for (const x of res) log('  ' + x);
    report.c1 = res;
  }
}

for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, async () => {
    for (const fn of cleanups.reverse()) await Promise.resolve().then(fn).catch(() => {});
    process.exit(130);
  });
}
process.on('unhandledRejection', (e) => errors.push(`[unhandledRejection] ${e && e.message ? e.message.split('\n')[0] : e}`));

let failed = null;
try {
  await main();
  if (softFail.length) throw new Error('以下检查未通过：\n  ' + softFail.join('\n  '));
} catch (e) {
  failed = e;
  try {
    console.log('控制端界面：' + JSON.stringify(await pageStats()));
  } catch (e2) {
    console.log('读控制端界面失败：' + e2.message);
  }
  for (const a of [C, H]) {
    const lines = a.log().split('\n');
    console.log(`${a.name} 日志（最后 40 行相关）：\n  ` + lines.filter((l) => /native|viewer|ICE|connectionState|ERROR|WARN|session/.test(l)).slice(-40).join('\n  '));
  }
}
for (const fn of cleanups.reverse()) {
  try {
    await fn();
  } catch (_) {
    /* ignore */
  }
}
if (report.length) {
  const lines = ['| 播放方式 | 抓屏→显示 p50 | p95 | 样本 | 说明 |', '|---|---|---|---|---|'];
  for (const [name, arr, note] of report) lines.push(`| ${name} | ${pct(arr, 50)}ms | ${pct(arr, 95)}ms | ${arr.length} | ${note} |`);
  console.log('\n延迟对比（同一测试画面，1280×720）：\n' + lines.join('\n'));
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, `\n### 原生控制端延迟对比（${IS_WIN ? 'Windows' : 'macOS'} runner）\n\n` + lines.join('\n') + '\n');
}
if (report.c1 && process.env.GITHUB_STEP_SUMMARY) {
  fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, '\n### C1 实验：画面层叠在透明 WebView2 下面能否显示\n\n' + report.c1.map((x) => '- ' + x).join('\n') + '\n');
}
if (errors.length) {
  console.log('\n收集到的错误：');
  for (const e of errors) console.log('  ' + e);
}
if (failed || errors.length) {
  console.log(`临时目录保留以便排查：${TMP}`);
  console.error('\n失败：', failed ? failed.stack || failed.message : `有 ${errors.length} 条错误输出`);
  process.exit(1);
}
// Windows 上 WebView2 子进程退出稍晚，缓存文件可能还被占着：重试几次，仍失败就忽略（与 electron-to-rs / robustness 相同）
try {
  fs.rmSync(TMP, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
} catch (e) {
  log('清理临时目录失败（忽略）：' + e.message);
}
log(`全部通过 ✅（${step} 个步骤）`);
process.exit(0);
