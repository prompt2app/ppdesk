// Electron 控制端 → Rust 被控端 画面互通测试（M2）：
//   本地信令服务器（127.0.0.1:8877）+ Rust 被控端（隐藏窗口，dev-flags 构建，PPDESK_FAKE_SCREEN 测试画面）
//   + Electron 控制端（playwright 驱动）。
// 覆盖：认证 → Rust 被控端发 offer（fmac 由控制端校验）→ 控制端进入 streaming；统计显示 1280×720、≥20fps、直连；
//       ctrl 双向 ping/pong；测试画面顶部的时间条码 → 端到端延迟；
//       多显示器（PPDESK_FAKE_SCREEN=2：fake-1 1280×720 + fake-2 1920×1080）列表与切换；
//       画质档位（smooth 限宽 1280 / hd 不限）→ 分辨率、码率变化且画面不中断；
//       指针（SPEC-RS §18.9）：被控端 cur-caps inFrame:false → 控制端显示本机指针、「只显示对方指针」不可选，
//       本机指针形状跟随被控端光标形状（测试画面按位置给出 text / move / arrow）；鼠标移动走 input 通道（带序号 q）；
//       控制端断开后被控端会话结束；PPDESK_FAKE_LOSS=15 模拟丢包 → 被控端自动降码率并通知控制端（「自动降码率」标记）。
// 运行：node desktop/tests/electron-to-rs.mjs（先 npm ci、npm ci --prefix server；脚本会自动 cargo build --features dev-flags）
// 只停自己启动的进程（按 PID）。端口被占用时设 E2E_PORT=8878。
import { _electron as electron } from 'playwright';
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
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-e2r-'));
const RS_DATA = path.join(TMP, 'rust-host');
const RS_E2E = path.join(TMP, 'rust-e2e');
const EL_DATA = path.join(TMP, 'electron-ctl');
const RS_DL = path.join(TMP, 'rust-downloads');
// PPDESK_EXE：指定要测的可执行文件（例如 release + dev-flags 构建，用来量 CPU / 内存）
const EXE = process.env.PPDESK_EXE || path.join(DESKTOP, 'target', 'debug', process.platform === 'win32' ? 'ppdesk.exe' : 'ppdesk');
const SHOTS = path.join(DESKTOP, 'tests', 'screenshots');
const MIN_FPS = Number(process.env.E2E_MIN_FPS || 20);

const cleanups = [];
const errors = [];
let step = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
function log(...a) {
  console.log(`[e2r ${((Date.now() - t0) / 1000).toFixed(1).padStart(5)}s]`, ...a);
}
function stepLog(name) {
  step++;
  log(`步骤 ${step}：${name}`);
}
// webrtc-rs / Tauri 的无害 ERROR：发往不可达网卡（VPN、Hyper-V 虚拟网卡）的包、对端 mDNS 候选解析超时（其它候选可用）、
// WebView2 自动请求 favicon.ico
const BENIGN_ERROR = /Failed to write packet to|mDNS Query \d+ timed out|asset not found: favicon\.ico/;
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

// ---------------------------------------------------------------- Rust 被控端
let rustProc = null;
async function startRust(extraEnv = {}) {
  fs.rmSync(path.join(RS_E2E, 'state.json'), { force: true });
  fs.mkdirSync(RS_DATA, { recursive: true });
  fs.writeFileSync(path.join(RS_DATA, 'config.json'), JSON.stringify({ allowRemote: true, verifyMode: 'temp' }, null, 2));
  const proc = spawn(EXE, ['--hidden'], {
    env: {
      ...process.env,
      PPDESK_SERVER: SERVER_URL,
      PPDESK_USER_DATA: RS_DATA,
      PPDESK_E2E_DIR: RS_E2E,
      PPDESK_AUTO_ACCEPT: '1',
      PPDESK_FAKE_SCREEN: '2',
      PPDESK_FAKE_INPUT: '1',
      PPDESK_LOG_STDERR: '1',
      PPDESK_DOWNLOAD_DIR: RS_DL,
      ...extraEnv,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  proc.stderr.on('data', (d) => {
    for (const line of String(d).split('\n')) {
      if (process.env.E2E_VERBOSE && line.trim()) console.log('  [rust] ' + line);
      // ICE 连通性检查会试所有候选对，发往不可达地址（VPN / 虚拟网卡）的包失败是正常的
      if (/ (ERROR|FATAL) /.test(line) && !BENIGN_ERROR.test(line)) errors.push('[rust] ' + line);
    }
  });
  cleanups.push(() => proc.exitCode === null && proc.kill('SIGTERM'));
  rustProc = proc;
  const st = await waitFor(() => {
    if (proc.exitCode !== null) throw new Error('Rust 进程已退出 code=' + proc.exitCode);
    const s = rustState();
    return s && s.online && /^\d{9}$/.test(s.deviceId || '') ? s : null;
  }, 'Rust 被控端注册上线', 20000);
  log(`Rust 被控端 pid=${proc.pid} ID ${fmt(st.deviceId)} 临时码 ${st.tempCode}`);
  return st;
}
let cmdId = 1000;
/** 在 Rust 被控端某个窗口（main / overlay）里执行 async 函数体，返回其返回值（经 PPDESK_E2E_DIR 的 cmd.jsonl / result.jsonl） */
async function rsEval(win, js, timeout = 10000) {
  const id = ++cmdId;
  fs.appendFileSync(path.join(RS_E2E, 'cmd.jsonl'), JSON.stringify({ id, window: win, js }) + '\n');
  const r = await waitFor(() => {
    let lines = [];
    try {
      lines = fs.readFileSync(path.join(RS_E2E, 'result.jsonl'), 'utf8').split('\n').filter(Boolean);
    } catch (_) {
      return null;
    }
    for (const l of lines) {
      try {
        const x = JSON.parse(l);
        if (x && x.id === id) return x;
      } catch (_) {
        /* 半行 */
      }
    }
    return null;
  }, `rsEval#${id} 在 ${win} 执行`, timeout, 50);
  if (!r.ok) throw new Error(`rsEval#${id}（${win}）失败：${r.error}`);
  return r.value;
}
async function stopRust() {
  const p = rustProc;
  if (!p || p.exitCode !== null) return;
  p.kill('SIGTERM');
  await waitFor(() => p.exitCode !== null || p.signalCode !== null, 'Rust 进程退出', 5000);
}
function inputLog() {
  try {
    return fs
      .readFileSync(path.join(RS_DATA, 'input-log.jsonl'), 'utf8')
      .split('\n')
      .filter(Boolean)
      .map((l) => JSON.parse(l));
  } catch (_) {
    return [];
  }
}
function rustClipWrites() {
  try {
    return fs
      .readFileSync(path.join(RS_E2E, 'clipboard-writes.jsonl'), 'utf8')
      .split('\n')
      .filter(Boolean)
      .map((l) => JSON.parse(l));
  } catch (_) {
    return [];
  }
}
function rustState() {
  try {
    return JSON.parse(fs.readFileSync(path.join(RS_E2E, 'state.json'), 'utf8'));
  } catch (_) {
    return null;
  }
}
function rustLog() {
  try {
    return fs.readFileSync(path.join(RS_DATA, 'logs', 'ppdesk.log'), 'utf8');
  } catch (_) {
    return '';
  }
}
/** 进程 CPU（%）与常驻内存（MB），用 ps 采样 */
function procUsage(pid) {
  if (process.platform === 'win32') return null;
  const r = spawnSync('ps', ['-o', '%cpu=,rss=', '-p', String(pid)], { encoding: 'utf8' });
  const [cpu, rss] = (r.stdout || '').trim().split(/\s+/).map(Number);
  return Number.isFinite(cpu) ? { cpu, rssMb: Math.round(rss / 1024) } : null;
}

// ---------------------------------------------------------------- Electron 控制端
async function launchElectron() {
  const env = { ...process.env, PPDESK_SERVER: SERVER_URL, PPDESK_USER_DATA: EL_DATA };
  delete env.ELECTRON_RUN_AS_NODE;
  const app = await electron.launch({ args: [ROOT], cwd: ROOT, env, timeout: 60000 });
  cleanups.push(() => app.close().catch(() => {}));
  app.on('window', (p) => {
    p.on('pageerror', (e) => errors.push('[electron pageerror] ' + e.message));
    p.on('console', (m) => m.type() === 'error' && errors.push('[electron console] ' + m.text()));
  });
  const main = await app.firstWindow();
  await main.waitForLoadState('domcontentloaded');
  // 剪贴板打桩（与 rs-to-electron 相同）：不读写用户的系统剪贴板
  await app.evaluate(({ clipboard }) => {
    globalThis.__e2eClip = '';
    globalThis.__e2eWrites = [];
    clipboard.readText = () => globalThis.__e2eClip;
    clipboard.writeText = (t) => {
      globalThis.__e2eWrites.push(String(t));
    };
  });
  const id = await waitFor(async () => {
    const d = ((await main.textContent('#self-id')) || '').replace(/\s/g, '');
    return /^\d{9}$/.test(d) ? d : null;
  }, 'Electron 控制端显示设备 ID', 20000);
  log(`Electron 控制端 ID ${fmt(id)}`);
  return { app, main, id };
}

async function openViewer(el, targetId) {
  await el.main.fill('#partner-id', '');
  await el.main.click('#partner-id');
  await el.main.keyboard.type(targetId, { delay: 10 });
  const vp = el.app.waitForEvent('window', { timeout: 15000 });
  vp.catch(() => {}); // 避免 click 期间超时变成未处理的 rejection（那样不会走清理）
  await el.main.click('#btn-connect');
  const viewer = await vp;
  await viewer.waitForLoadState('domcontentloaded');
  return viewer;
}

async function submit(viewer, code) {
  await viewer.waitForSelector('#code-input', { state: 'visible', timeout: 15000 });
  await viewer.fill('#code-input', code);
  await waitFor(() => viewer.isEnabled('#code-submit'), '提交按钮可用', 5000);
  await viewer.click('#code-submit');
}

async function viewerStats(viewer) {
  return viewer.evaluate(() => {
    const t = (id) => (document.getElementById(id)?.textContent || '').trim();
    const v = document.getElementById('video');
    return {
      phase: (document.body.className.match(/state-(\w+)/) || [])[1],
      fps: parseInt(t('st-fps'), 10) || 0,
      res: t('st-res'),
      path: t('st-path'),
      rtt: t('st-rtt'),
      bitrate: t('st-bitrate'),
      video: v ? `${v.videoWidth}x${v.videoHeight}` : '',
      decoded: v?.getVideoPlaybackQuality?.().totalVideoFrames || 0,
    };
  });
}

/** 读控制端 <video> 当前帧顶部的时间条码（与 ppdesk-media fake.rs 的 draw_barcode 对应），返回若干次「现在 - 抓屏时刻」 */
async function measureLatency(viewer, samples = 40) {
  return viewer.evaluate(async (n) => {
    const v = document.getElementById('video');
    const c = document.createElement('canvas');
    c.width = v.videoWidth;
    c.height = v.videoHeight;
    const g = c.getContext('2d', { willReadFrequently: true });
    const out = [];
    for (let k = 0; k < n; k++) {
      await new Promise((r) => (v.requestVideoFrameCallback ? v.requestVideoFrameCallback(() => r()) : setTimeout(r, 33)));
      const now = Date.now();
      g.drawImage(v, 0, 0);
      const px = g.getImageData(0, 0, Math.min(c.width, 16 + 64 * 16), 32).data;
      const w = Math.min(c.width, 16 + 64 * 16);
      let val = 0n;
      for (let i = 0; i < 64; i++) {
        const x = 16 + i * 16 + 8;
        const y = 24;
        const o = (y * w + x) * 4;
        const l = 0.2126 * px[o] + 0.7152 * px[o + 1] + 0.0722 * px[o + 2];
        val = (val << 1n) | (l > 128 ? 1n : 0n);
      }
      const ts = Number(val);
      if (ts > now - 60000 && ts <= now + 1000) out.push(now - ts);
    }
    return out;
  }, samples);
}

async function setQuality(viewer, level) {
  // 工具栏「画质」菜单项（与用户点击同一路径：setQuality + 发 ctrl quality + toast）
  await viewer.evaluate((lv) => document.querySelector(`[data-quality="${lv}"]`).click(), level);
}

async function switchDisplay(viewer, id) {
  await viewer.evaluate((x) => document.querySelector(`[data-display-id="${x}"]`).click(), id);
}

async function expectStreamingAt(viewer, res, desc, minDecoded = 30) {
  const before = (await viewerStats(viewer)).decoded;
  return waitFor(async () => {
    const x = await viewerStats(viewer);
    return x.res === res && x.video === res.replace('×', 'x') && x.decoded > before + minDecoded && x.fps >= MIN_FPS ? x : null;
  }, `${desc}：${res}、继续出帧且 ≥${MIN_FPS}fps`, 15000, 500);
}

async function connect(el, st) {
  const viewer = await openViewer(el, st.deviceId);
  await submit(viewer, st.tempCode);
  await waitFor(() => viewer.evaluate(() => document.body.className.includes('state-streaming')), '控制端进入 streaming（出画面）', 30000);
  return viewer;
}

async function disconnect(viewer) {
  await viewer.evaluate(() => window.ppdesk.close('user')).catch(() => {});
  await waitFor(() => viewer.isClosed(), 'viewer 窗口关闭', 5000);
  await waitFor(() => rustState()?.activeSessions.length === 0, 'Rust 被控端会话结束', 10000);
}

function pct(arr, p) {
  const s = [...arr].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor((s.length * p) / 100))];
}

// ---------------------------------------------------------------- 主流程
async function main() {
  if (!process.env.SKIP_CARGO_BUILD && !process.env.SKIP_BUILD) {
    stepLog('cargo build -p ppdesk --features dev-flags');
    const r = spawnSync('cargo', ['build', '-p', 'ppdesk', '--features', 'dev-flags'], { cwd: DESKTOP, stdio: 'inherit' });
    if (r.status !== 0) throw new Error('cargo build 失败');
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  await startServer();

  stepLog('启动 Rust 被控端（测试画面）与 Electron 控制端');
  const st = await startRust();
  const el = await launchElectron();

  stepLog('连接并输入临时码：Rust 被控端发 offer，控制端进入 streaming');
  const viewer = await connect(el, st);
  assert(/已发送 offer m=video .* m=application/.test(rustLog()), 'Rust 日志：offer 含视频和数据通道');
  log('  控制端已出画面');

  stepLog(`统计：分辨率 1280×720、帧率 ≥${MIN_FPS}fps、直连`);
  let lastStats = null;
  const s1 = await waitFor(async () => {
    const s = (lastStats = await viewerStats(viewer));
    return s.fps >= MIN_FPS && s.res === '1280×720' && s.path.includes('直连') ? s : null;
  }, `统计显示 1280×720 / ≥${MIN_FPS}fps / 直连`, 15000, 500).catch((e) => {
    throw new Error(`${e.message}；最后一次统计：${JSON.stringify(lastStats)}`);
  });
  log(`  ${JSON.stringify(s1)}`);
  const host = await waitFor(() => {
    const s = rustState();
    return s && s.activeSessions.length === 1 ? s.activeSessions[0] : null;
  }, 'Rust 被控端有 1 个活动会话', 5000);
  assert(host.role === 'host' && host.peerId === el.id, '会话对端应为 Electron 控制端：' + JSON.stringify(host));
  await viewer.screenshot({ path: path.join(SHOTS, 'e2r-01-streaming.png') }).catch(() => {});

  stepLog('被控端提示条：不是系统拖动区（Windows WebView2 在 -webkit-app-region: drag 上右键会弹系统窗口菜单，收不到「隐藏 / 断开」菜单）');
  const region = await waitFor(
    () => rsEval('overlay', `const b = document.getElementById('bar'); if (!b) return null; const cs = getComputedStyle(b); return { bar: cs.getPropertyValue('-webkit-app-region') || cs.getPropertyValue('app-region') || '', text: getComputedStyle(document.getElementById('text')).getPropertyValue('-webkit-app-region') || '' };`).catch(() => null),
    '提示条页面可执行脚本',
    10000,
    300,
  );
  log(`  #bar app-region=${JSON.stringify(region)}`);
  assert(region.bar !== 'drag' && region.text !== 'drag', '提示条不应是 -webkit-app-region: drag：' + JSON.stringify(region));

  stepLog('ctrl 通道 ping/pong（双向）');
  await waitFor(() => /收到 pong/.test(rustLog()), 'Rust 被控端收到控制端的 pong（被控端 ping → 控制端回 pong）', 8000);
  const rtt = await waitFor(async () => {
    const s = await viewerStats(viewer);
    return /^\d+ ms$/.test(s.rtt) ? s.rtt : null;
  }, '控制端显示 RTT（控制端 ping → 被控端回 pong）', 8000);
  log(`  被控端收到 pong；控制端 RTT ${rtt}`);

  stepLog('端到端延迟（测试画面时间条码 → 控制端解码显示）');
  const lat = await measureLatency(viewer, 60);
  assert(lat.length >= 20, `读到的时间条码太少：${lat.length}`);
  const latency = { n: lat.length, p50: pct(lat, 50), p90: pct(lat, 90), max: Math.max(...lat) };
  log(`  延迟 ms：${JSON.stringify(latency)}`);
  assert(latency.p50 < 500, '本机直连延迟中位数应 < 500ms：' + latency.p50);

  stepLog('键鼠：移动、点击、右键、滚轮、双击、拖拽、按键、快捷键菜单组合键 → Rust 被控端 input-log（格式与 Electron 版相同）');
  const before = inputLog().length;
  await viewer.bringToFront();
  await viewer.evaluate(async () => {
    const v = document.getElementById('video');
    const r = v.getBoundingClientRect();
    const at = (fx, fy) => ({ clientX: r.left + r.width * fx, clientY: r.top + r.height * fy, bubbles: true, cancelable: true });
    const wait = (ms) => new Promise((ok) => setTimeout(ok, ms));
    window.dispatchEvent(new MouseEvent('mousemove', at(0.3, 0.5)));
    await wait(80);
    window.dispatchEvent(new MouseEvent('mousemove', at(0.5, 0.5)));
    await wait(80);
    v.dispatchEvent(new MouseEvent('mousedown', { ...at(0.5, 0.5), button: 0, detail: 1 }));
    await wait(40);
    window.dispatchEvent(new MouseEvent('mouseup', { ...at(0.5, 0.5), button: 0, detail: 1 }));
    await wait(40);
    v.dispatchEvent(new MouseEvent('mousedown', { ...at(0.5, 0.5), button: 2, detail: 1 }));
    window.dispatchEvent(new MouseEvent('mouseup', { ...at(0.5, 0.5), button: 2, detail: 1 }));
    await wait(40);
    v.dispatchEvent(new WheelEvent('wheel', { ...at(0.5, 0.5), deltaY: 120, deltaMode: 0 }));
    await wait(80);
    v.dispatchEvent(new MouseEvent('mousedown', { ...at(0.5, 0.5), button: 0, detail: 1 }));
    window.dispatchEvent(new MouseEvent('mouseup', { ...at(0.5, 0.5), button: 0, detail: 1 }));
    v.dispatchEvent(new MouseEvent('mousedown', { ...at(0.5, 0.5), button: 0, detail: 2 }));
    window.dispatchEvent(new MouseEvent('mouseup', { ...at(0.5, 0.5), button: 0, detail: 2 }));
    await wait(80);
    // 拖拽：按下 → 移动 → 抬起
    v.dispatchEvent(new MouseEvent('mousedown', { ...at(0.25, 0.25), button: 0, detail: 1 }));
    await wait(40);
    window.dispatchEvent(new MouseEvent('mousemove', { ...at(0.75, 0.75), buttons: 1 }));
    await wait(80);
    window.dispatchEvent(new MouseEvent('mouseup', { ...at(0.75, 0.75), button: 0, detail: 1 }));
    await wait(40);
    window.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyA', key: 'a', bubbles: true, cancelable: true }));
    window.dispatchEvent(new KeyboardEvent('keyup', { code: 'KeyA', key: 'a', bubbles: true, cancelable: true }));
    window.dispatchEvent(new KeyboardEvent('keydown', { code: 'ShiftLeft', key: 'Shift', bubbles: true, cancelable: true }));
    window.dispatchEvent(new KeyboardEvent('keyup', { code: 'ShiftLeft', key: 'Shift', bubbles: true, cancelable: true }));
    // 按住不放的键：断开时应由被控端 release-all 抬起
    window.dispatchEvent(new KeyboardEvent('keydown', { code: 'ControlLeft', key: 'Control', bubbles: true, cancelable: true }));
    // 快捷键菜单第二项（Windows 被控端的第一项是 Ctrl+Alt+Del，会被拒绝）
    document.querySelectorAll('[data-combo]')[1]?.click();
  });
  const evts = await waitFor(() => {
    const all = inputLog().slice(before);
    const has = (fn) => all.some(fn);
    const ok =
      has((e) => e.t === 'mm') &&
      has((e) => e.t === 'md' && e.b === 0) &&
      has((e) => e.t === 'mu' && e.b === 0) &&
      has((e) => e.t === 'md' && e.b === 2) &&
      has((e) => e.t === 'wh' && e.dy > 0) &&
      has((e) => e.t === 'kd' && e.code === 'KeyA') &&
      has((e) => e.t === 'ku' && e.code === 'KeyA') &&
      has((e) => e.t === 'kd' && e.code === 'ShiftLeft') &&
      has((e) => e.t === 'kd' && e.code === 'ControlLeft') &&
      has((e) => e.t === 'combo') &&
      has((e) => e.t === 'md' && e.b === 0 && e.n === 2) &&
      has((e) => e.t === 'mm' && e.px === 960);
    return ok ? all : null;
  }, 'input-log 出现 mm/md/mu/wh/kd/ku/双击/拖拽/组合键', 10000);
  const centre = evts.find((e) => e.t === 'mm' && Math.abs(e.x - 0.5) < 0.02 && Math.abs(e.y - 0.5) < 0.02);
  assert(centre && Math.abs(centre.px - 640) <= 1 && Math.abs(centre.py - 360) <= 1 && centre.displayId === 'fake-1', `中心点应映射到 fake-1 的 640,360：${JSON.stringify(centre)}`);
  assert(evts.every((e) => e.connId && typeof e.ts === 'number'), '每条都有 ts、connId');
  assert(evts.find((e) => e.t === 'kd' && e.code === 'KeyA').mapped === 'A', 'KeyA 应映射为 A');
  // 拖拽：按下与抬起之间有移动
  // 画面按比例居中显示，纵向可能有黑边，只比较横坐标
  const iDrag = evts.findIndex((e) => e.t === 'mm' && e.px === 960);
  const lastDown = evts.slice(0, iDrag).map((e) => e.t === 'md' ? 'down' : e.t === 'mu' ? 'up' : null).filter(Boolean).pop();
  assert(lastDown === 'down' && evts.slice(iDrag).some((e) => e.t === 'mu' && e.b === 0), '拖拽：按下 → 移动到 x=960 → 抬起');
  const combo = evts.find((e) => e.t === 'combo');
  assert(Array.isArray(combo.mapped) && combo.mapped.every((m) => typeof m === 'string'), '组合键每个键都能映射：' + JSON.stringify(combo));
  log(`  输入事件 ${evts.length} 条；中心 → (${centre.px},${centre.py})；组合键 ${combo.keys.join('+')} → ${combo.mapped.join('+')}`);

  stepLog('指针：画面不带光标（cur-caps inFrame:false），本机指针形状跟随被控端（cur 消息），移动走 input 通道');
  const caps = await viewer.evaluate(() => ({
    hidden: document.body.classList.contains('pointer-hidden'),
    remoteDisabled: document.querySelector('[data-cursor-mode="remote"]')?.disabled,
    note: document.getElementById('cursor-note')?.textContent || '',
  }));
  assert(!caps.hidden && caps.remoteDisabled === true, '画面里没有指针时应显示本机指针、「只显示对方指针」不可选：' + JSON.stringify(caps));
  // 测试画面的光标形状（ppdesk-media cursor::fake_shape）：画面中间的「窗口」里是 text、窗口标题栏是 move、窗口外是 arrow
  const shapes = [];
  for (const [fx, fy, css] of [[0.5, 0.5, 'text'], [0.1, 0.5, 'default'], [0.5, 0.28, 'move'], [0.5, 0.6, 'text']]) {
    await viewer.evaluate(([x, y]) => {
      const v = document.getElementById('video');
      const r = v.getBoundingClientRect();
      // object-fit: contain 的画面区域
      const k = Math.min(r.width / v.videoWidth, r.height / v.videoHeight);
      const w = v.videoWidth * k;
      const h = v.videoHeight * k;
      const cx = r.left + (r.width - w) / 2 + w * x;
      const cy = r.top + (r.height - h) / 2 + h * y;
      window.dispatchEvent(new MouseEvent('mousemove', { clientX: cx, clientY: cy, bubbles: true, cancelable: true }));
    }, [fx, fy]);
    const got = await waitFor(async () => {
      const c = await viewer.evaluate(() => document.getElementById('video').style.cursor);
      return c === css ? c : null;
    }, `移到画面 (${fx},${fy}) 后本机指针形状为 ${css}`, 5000).catch(async (e) => {
      throw new Error(`${e.message}；实际 ${await viewer.evaluate(() => document.getElementById('video').style.cursor)}`);
    });
    shapes.push(got);
  }
  log(`  本机指针形状依次：${shapes.join(' → ')}；${caps.note}`);

  stepLog('剪贴板：Electron 控制端 → Rust 被控端（含 150KB 大文本，验证 SCTP 消息上限）');
  const clipA = '控制端剪贴板 ' + crypto.randomBytes(4).toString('hex');
  await el.app.evaluate((_e, t) => {
    globalThis.__e2eClip = t;
  }, clipA);
  await viewer.evaluate(() => {
    window.dispatchEvent(new Event('blur'));
    window.dispatchEvent(new Event('focus'));
  });
  await waitFor(() => rustClipWrites().includes(clipA), 'Rust 被控端写入剪贴板', 8000);
  const bigClip = '大'.repeat(50 * 1024) + crypto.randomBytes(4).toString('hex');
  await el.app.evaluate((_e, t) => {
    globalThis.__e2eClip = t;
  }, bigClip);
  await viewer.evaluate(() => {
    window.dispatchEvent(new Event('blur'));
    window.dispatchEvent(new Event('focus'));
  });
  await waitFor(() => rustClipWrites().includes(bigClip), 'Rust 被控端写入 150KB 剪贴板', 8000);
  log(`  已同步：${clipA}；大文本 ${Buffer.byteLength(bigClip)} 字节`);

  stepLog('剪贴板：Rust 被控端 → Electron 控制端（Rust 侧打桩，每秒轮询）');
  const clipB = '被控端剪贴板 ' + crypto.randomBytes(4).toString('hex');
  fs.writeFileSync(path.join(RS_E2E, 'clipboard.txt'), clipB);
  await waitFor(() => el.app.evaluate((_e, t) => globalThis.__e2eWrites.includes(t), clipB), 'Electron 控制端收到剪贴板', 8000);
  log(`  已同步：${clipB}`);

  stepLog('文件：Electron 控制端发送 24MB 文件 → Rust 被控端保存到下载目录（分片、背压、重名）');
  const fileSize = 24 * 1024 * 1024 + 4321;
  const payload = crypto.randomBytes(fileSize);
  const src = path.join(TMP, '发送 测试.bin');
  fs.writeFileSync(src, payload);
  fs.mkdirSync(RS_DL, { recursive: true });
  fs.writeFileSync(path.join(RS_DL, '发送 测试.bin'), 'existing');
  const tf0 = Date.now();
  await viewer.setInputFiles('#file-input', src);
  const saved = path.join(RS_DL, '发送 测试 (1).bin');
  await waitFor(() => fs.existsSync(saved) && fs.statSync(saved).size === fileSize, '文件完整写入被控端下载目录（重名加 (1)）', 60000, 200);
  await waitFor(() => viewer.evaluate(() => /已发送到对方/.test(document.getElementById('toasts').textContent || '')), '控制端提示「已发送到对方」', 10000);
  const secs = (Date.now() - tf0) / 1000;
  assert(crypto.createHash('sha256').update(fs.readFileSync(saved)).digest('hex') === crypto.createHash('sha256').update(payload).digest('hex'), '文件内容一致');
  assert(fs.readFileSync(path.join(RS_DL, '发送 测试.bin'), 'utf8') === 'existing', '已有同名文件不被覆盖');
  const pauses = (rustLog().match(/file-pause/g) || []).length;
  log(`  24MB 用时 ${secs.toFixed(1)}s（${(fileSize / 1024 / 1024 / secs).toFixed(1)} MB/s）${pauses ? `，背压暂停 ${pauses} 次` : ''}`);

  stepLog('显示器列表：控制端菜单里有 2 个显示器，当前 fake-1');
  const menu = await waitFor(
    () => viewer.evaluate(() => [...document.querySelectorAll('[data-display-id]')].map((e) => e.dataset.displayId)),
    '控制端显示器菜单',
    5000
  ).then((m) => (m.length === 2 ? m : Promise.reject(new Error('显示器菜单：' + JSON.stringify(m)))));
  log(`  显示器菜单：${menu.join(', ')}`);

  stepLog('切换到 fake-2（1920×1080，默认「均衡」档限宽 1920）');
  await switchDisplay(viewer, 'fake-2');
  await waitFor(() => /已切换到显示器 fake-2 .* 1920x1080/.test(rustLog()), 'Rust 日志：已切换到 fake-2', 8000);
  let s = await expectStreamingAt(viewer, '1920×1080', '切到 fake-2');
  log(`  fake-2：${s.fps}fps ${s.res} ${s.bitrate}`);
  await viewer.screenshot({ path: path.join(SHOTS, 'e2r-02-display2.png') }).catch(() => {});

  stepLog('画质切换：流畅（限宽 1280，2 Mbps）→ 高清（不限宽，12 Mbps）');
  for (const [level, res, bitrate] of [['smooth', '1280×720', '2.0 Mbps'], ['hd', '1920×1080', '12 Mbps']]) {
    await setQuality(viewer, level);
    await waitFor(() => new RegExp(`画质 ${level} .*${bitrate.replace('.', '\\.')}`).test(rustLog()), `Rust 日志：画质 ${level} 码率 ${bitrate}`, 8000);
    s = await expectStreamingAt(viewer, res, `画质 ${level}`);
    log(`  ${level}：${s.fps}fps ${s.res} ${s.bitrate}`);
  }

  stepLog('切回 fake-1（1280×720）');
  await switchDisplay(viewer, 'fake-1');
  s = await expectStreamingAt(viewer, '1280×720', '切回 fake-1');
  log(`  fake-1：${s.fps}fps ${s.res}`);

  stepLog('被控端资源占用（测试画面，30fps 1280×720）');
  const usage = [];
  for (let i = 0; i < 5; i++) {
    await sleep(1000);
    const u = procUsage(rustProc.pid);
    if (u) usage.push(u);
  }
  if (usage.length) {
    log(`  Rust 被控端 CPU ${(usage.reduce((a, u) => a + u.cpu, 0) / usage.length).toFixed(1)}%  RSS ${Math.max(...usage.map((u) => u.rssMb))} MB`);
  }

  stepLog('控制端断开：被控端会话结束并 release-all');
  await disconnect(viewer);
  await waitFor(() => inputLog().pop()?.t === 'release-all', 'input-log 最后一条是 release-all', 5000);
  const ra = inputLog().find((e) => e.t === 'release-all' && e.keys.includes('LeftControl'));
  assert(ra, '按住的 Ctrl 应在 release-all 时抬起（切屏或断开）');
  const m = rustLog().match(/会话清理 .*：抓屏 (\d+) 帧，编码 (\d+) 帧（关键帧 (\d+)），发送 (\d+) 帧/);
  assert(m, 'Rust 日志：会话清理统计');
  log(`  被控端统计：抓屏 ${m[1]} 编码 ${m[2]} 关键帧 ${m[3]} 发送 ${m[4]}`);
  const mm = rustLog().match(/鼠标移动：input 通道 (\d+) 条，ctrl (\d+) 条，迟到丢弃 (\d+) 条/);
  assert(mm && Number(mm[1]) > 0, '鼠标移动应经 input 通道到达：' + (mm && mm[0]));
  const cur = rustLog().match(/光标更新 (\d+) 次/);
  assert(cur && Number(cur[1]) >= 4, '被控端应发出光标更新：' + (cur && cur[0]));
  log(`  ${mm[0]}；${cur[0]}`);

  stepLog('弱网自适应码率：重启被控端并模拟 15% 丢包 → 自动降码率，控制端显示「自动降码率」');
  await stopRust();
  const st2 = await startRust({ PPDESK_FAKE_LOSS: '15' });
  const v2 = await connect(el, st2);
  // 15% 丢包（不可重传）时控制端会频繁要关键帧：可能先按「频繁请求关键帧」降，再按丢包降（之后可能被判为随机丢包回升），只要求降过一次
  await waitFor(
    () => /自适应码率 Down [\d.]+ Mbps 丢包 \d+\.\d%|控制端频繁请求关键帧（\d+ 次\/\d+ms），降码率到 [\d.]+ Mbps/.test(rustLog()),
    'Rust 日志：丢包 >5% 或频繁请求关键帧 → 自动降码率',
    20000
  );
  const abr = await waitFor(
    () => v2.evaluate(() => {
      const e = document.getElementById('st-abr');
      return e && !e.hidden ? e.title : null;
    }),
    '控制端显示「自动降码率」',
    8000
  );
  log(`  控制端提示：${abr.split('\n')[0]}`);
  assert(/当前画质上限 5\.0 Mbps/.test(abr), '提示里的画质上限应为 5.0 Mbps：' + abr);
  await v2.screenshot({ path: path.join(SHOTS, 'e2r-03-abr.png') }).catch(() => {});
  await disconnect(v2);

  const fatal = errors.filter((e) => !/Debugger|DevTools|Autofill/.test(e));
  if (fatal.length) {
    console.log('\n收集到的错误：\n  ' + fatal.join('\n  '));
    throw new Error(`出现 ${fatal.length} 条错误日志`);
  }
  log('全部通过 ✅');
}

let code = 0;
try {
  await main();
} catch (e) {
  code = 1;
  console.error('\n❌ 失败：', e.message);
  const tail = rustLog().split('\n').slice(-30).join('\n');
  if (tail.trim()) console.error('\nRust 日志末尾：\n' + tail);
} finally {
  for (const c of cleanups.reverse()) {
    try {
      await c();
    } catch (_) { /* ignore */ }
  }
  // 子进程退出时可能还在写日志，稍等并重试
  if (!code && !process.env.E2E_KEEP) {
    await sleep(300);
    try {
      fs.rmSync(TMP, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    } catch (e) {
      log('清理临时目录失败（忽略）：' + e.message);
    }
  }
  else log('临时目录保留：' + TMP);
}
process.exit(code);
