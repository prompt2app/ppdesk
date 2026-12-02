// Rust 被控端健壮性测试（SPEC-RS §18.15 A2/A4，Electron 控制端 → Rust 被控端）：
//   1. PPDESK_FAKE_PANIC=capture / encode：抓屏回调、编码线程出错 → 只结束这次会话（控制端看到结束原因），
//      进程不退出，下一次连接正常出画面；
//   2. PPDESK_FAKE_PANIC=input：注入线程处理第一个鼠标按下时出错 → 只丢弃这个事件、提示一次，会话继续，之后的键鼠照常注入；
//      同一会话里让被控端主线程（窗口 / 事件循环所在的 UI 线程）卡 4 秒（模拟远程拖被控端自己窗口标题栏时的模态循环）：
//      卡住期间键鼠照常注入、光标形状照常同步（对照 Electron 版 test/e2e/input-block.mjs）；
//   3. PPDESK_FAKE_PANIC=file：写盘出错 → 这个文件失败（控制端显示原因），下一个文件正常；
//   4. 大文件（E2E_BIG_MB，默认 128MB）接收期间 RSS 增量有上限；
//   5. 反复在不同阶段突然断开（输完临时码马上关、出画面后关、传文件中途关）→ 被控端线程数、内存回到基线，没有残留的半截文件。
// 运行：node desktop/tests/robustness.mjs（先 npm ci、npm ci --prefix server；脚本会自动 cargo build --features dev-flags）
// 只停自己启动的进程（按 PID）。端口被占用时设 E2E_PORT=8879。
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
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-rob-'));
const RS_DATA = path.join(TMP, 'rust-host');
const RS_E2E = path.join(TMP, 'rust-e2e');
const EL_DATA = path.join(TMP, 'electron-ctl');
const RS_DL = path.join(TMP, 'rust-downloads');
const EXE = process.env.PPDESK_EXE || path.join(DESKTOP, 'target', 'debug', process.platform === 'win32' ? 'ppdesk.exe' : 'ppdesk');
// 断开循环的轮数（每轮三种断开方式）
const ROUNDS = Number(process.env.E2E_ROUNDS || 3);
// 测接收内存用的大文件（MB）
const BIG_MB = Number(process.env.E2E_BIG_MB || 128);

const cleanups = [];
const errors = [];
let step = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
function log(...a) {
  console.log(`[rob ${((Date.now() - t0) / 1000).toFixed(1).padStart(5)}s]`, ...a);
}
function stepLog(name) {
  step++;
  log(`步骤 ${step}：${name}`);
}
const BENIGN_ERROR = /Failed to write packet to|mDNS Query \d+ timed out|asset not found: favicon\.ico/;
// 本测试故意制造的出错日志
// （panic 钩子在捕获之前记 FATAL，这几个线程的 panic 都由各自的 catch_unwind 接住）
const EXPECTED_ERROR = /PPDESK_FAKE_PANIC|视频管线失败|会话 .* 出错|注入 .* 出错|写盘出错|异常：|FATAL panic（线程 ppdesk-(fake-screen|encoder|input|file-rx)）/;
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

// ---------------------------------------------------------------- 信令服务器
async function startServer() {
  const busy = await fetch(`http://127.0.0.1:${PORT}/health`).then(() => true, () => false);
  if (busy) throw new Error(`端口 ${PORT} 已被占用（可能是别的测试在跑），请稍后再试或设 E2E_PORT=8879`);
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
  fs.rmSync(path.join(RS_E2E, 'cmd.jsonl'), { force: true });
  fs.rmSync(path.join(RS_DATA, 'logs'), { recursive: true, force: true });
  fs.rmSync(path.join(RS_DATA, 'input-log.jsonl'), { force: true });
  fs.mkdirSync(RS_DATA, { recursive: true });
  fs.mkdirSync(RS_DL, { recursive: true });
  fs.writeFileSync(path.join(RS_DATA, 'config.json'), JSON.stringify({ allowRemote: true, verifyMode: 'temp' }, null, 2));
  const proc = spawn(EXE, ['--hidden'], {
    env: {
      ...process.env,
      PPDESK_SERVER: SERVER_URL,
      PPDESK_USER_DATA: RS_DATA,
      PPDESK_E2E_DIR: RS_E2E,
      PPDESK_AUTO_ACCEPT: '1',
      PPDESK_FAKE_SCREEN: '1',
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
      if (/ (ERROR|FATAL) /.test(line) && !BENIGN_ERROR.test(line) && !EXPECTED_ERROR.test(line)) errors.push('[rust] ' + line);
    }
  });
  cleanups.push(() => proc.exitCode === null && proc.kill('SIGTERM'));
  rustProc = proc;
  const st = await waitFor(() => {
    if (proc.exitCode !== null) throw new Error('Rust 进程已退出 code=' + proc.exitCode);
    const s = rustState();
    return s && s.online && /^\d{9}$/.test(s.deviceId || '') ? s : null;
  }, 'Rust 被控端注册上线', 20000);
  log(`Rust 被控端 pid=${proc.pid} ${Object.keys(extraEnv).length ? JSON.stringify(extraEnv) : ''}`);
  return st;
}
async function stopRust() {
  const p = rustProc;
  if (!p || p.exitCode !== null) return;
  p.kill('SIGTERM');
  await waitFor(() => p.exitCode !== null || p.signalCode !== null, 'Rust 进程退出', 5000);
}
function rustAlive() {
  return rustProc && rustProc.exitCode === null && rustProc.signalCode === null;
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
let cmdId = 0;
/** 经 E2E 钩子让被控端主线程卡住 ms 毫秒 */
function blockMainThread(ms) {
  fs.appendFileSync(path.join(RS_E2E, 'cmd.jsonl'), JSON.stringify({ id: ++cmdId, blockMainMs: ms }) + '\n');
}
/** 线程数与常驻内存（MB）；Windows 返回 null */
function procRes(pid) {
  if (process.platform === 'win32') return null;
  if (process.platform === 'linux') {
    const threads = fs.readdirSync(`/proc/${pid}/task`).length;
    const rss = Number((fs.readFileSync(`/proc/${pid}/status`, 'utf8').match(/VmRSS:\s+(\d+)/) || [])[1] || 0);
    return { threads, rssMb: Math.round(rss / 1024) };
  }
  const t = spawnSync('ps', ['-M', '-p', String(pid)], { encoding: 'utf8' });
  const threads = (t.stdout || '').trim().split('\n').length - 1;
  const r = spawnSync('ps', ['-o', 'rss=', '-p', String(pid)], { encoding: 'utf8' });
  return { threads, rssMb: Math.round(Number((r.stdout || '').trim()) / 1024) };
}

// ---------------------------------------------------------------- Electron 控制端
async function launchElectron() {
  const env = { ...process.env, PPDESK_SERVER: SERVER_URL, PPDESK_USER_DATA: EL_DATA };
  delete env.ELECTRON_RUN_AS_NODE;
  const app = await electron.launch({ args: [ROOT], cwd: ROOT, env, timeout: 60000 });
  cleanups.push(() => app.close().catch(() => {}));
  app.on('window', (p) => {
    p.on('pageerror', (e) => errors.push('[electron pageerror] ' + e.message));
  });
  const main = await app.firstWindow();
  await main.waitForLoadState('domcontentloaded');
  await app.evaluate(({ clipboard }) => {
    clipboard.readText = () => '';
    clipboard.writeText = () => {};
  });
  await waitFor(async () => /^\d{9}$/.test(((await main.textContent('#self-id')) || '').replace(/\s/g, '')), 'Electron 控制端显示设备 ID', 20000);
  return { app, main };
}

async function openViewer(el, targetId) {
  await el.main.fill('#partner-id', '');
  await el.main.click('#partner-id');
  await el.main.keyboard.type(targetId, { delay: 10 });
  const vp = el.app.waitForEvent('window', { timeout: 15000 });
  vp.catch(() => {});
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

const phase = (viewer) => viewer.evaluate(() => (document.body.className.match(/state-(\w+)/) || [])[1]);

// 临时码用过一次就换：每次连接前取当前的（和上次用过的不同）
const usedCodes = new Set();
async function freshCode() {
  // 上次连接在验证完成前就断开时临时码不会换，等一会儿还是旧的就照用
  const s = await waitFor(() => {
    const x = rustState();
    return x && x.tempCode && !usedCodes.has(x.tempCode) ? x : null;
  }, '被控端换了新的临时码', 4000).catch(() => rustState());
  usedCodes.add(s.tempCode);
  return s;
}

async function openAndSubmit(el) {
  const s = await freshCode();
  const viewer = await openViewer(el, s.deviceId);
  await submit(viewer, s.tempCode);
  return viewer;
}

async function connect(el) {
  const viewer = await openAndSubmit(el);
  await waitFor(async () => (await phase(viewer)) === 'streaming', '控制端进入 streaming（出画面）', 30000);
  await waitFor(() => viewer.evaluate(() => (document.getElementById('video')?.getVideoPlaybackQuality?.().totalVideoFrames || 0) > 10), '控制端解码出画面', 10000);
  return viewer;
}

async function closeViewer(viewer) {
  if (viewer.isClosed()) return;
  await viewer.evaluate(() => window.ppdesk.close('user')).catch(() => {});
  await waitFor(() => viewer.isClosed(), 'viewer 窗口关闭', 5000).catch(() => viewer.close().catch(() => {}));
}

async function sessionsGone() {
  await waitFor(() => rustState()?.activeSessions.length === 0, 'Rust 被控端没有活动会话', 15000);
}

/** 在画面坐标 (fx, fy) 上派发鼠标事件（object-fit: contain 的画面区域） */
async function mouse(viewer, type, fx, fy, extra = {}) {
  await viewer.evaluate(
    ([type, x, y, extra]) => {
      const v = document.getElementById('video');
      const r = v.getBoundingClientRect();
      const k = Math.min(r.width / v.videoWidth, r.height / v.videoHeight);
      const w = v.videoWidth * k;
      const h = v.videoHeight * k;
      const init = { clientX: r.left + (r.width - w) / 2 + w * x, clientY: r.top + (r.height - h) / 2 + h * y, bubbles: true, cancelable: true, ...extra };
      (type === 'mousedown' ? v : window).dispatchEvent(new MouseEvent(type, init));
    },
    [type, fx, fy, extra]
  );
}
const videoCursor = (viewer) => viewer.evaluate(() => document.getElementById('video').style.cursor);
const toasts = (viewer) => viewer.evaluate(() => document.getElementById('toasts')?.textContent || '');

// ---------------------------------------------------------------- 主流程
async function main() {
  if (!process.env.SKIP_CARGO_BUILD && !process.env.SKIP_BUILD && !process.env.PPDESK_EXE) {
    stepLog('cargo build -p ppdesk --features dev-flags');
    const r = spawnSync('cargo', ['build', '-p', 'ppdesk', '--features', 'dev-flags'], { cwd: DESKTOP, stdio: 'inherit' });
    if (r.status !== 0) throw new Error('cargo build 失败');
  }
  await startServer();
  const el = await launchElectron();

  for (const kind of ['capture', 'encode']) {
    stepLog(`PPDESK_FAKE_PANIC=${kind}：只结束这次会话，进程不退出，下一次连接正常`);
    await startRust({ PPDESK_FAKE_PANIC: kind });
    const viewer = await openAndSubmit(el);
    await waitFor(() => new RegExp(`PPDESK_FAKE_PANIC=${kind}`).test(rustLog()), `Rust 日志记下 ${kind} 出错`, 20000);
    await waitFor(async () => (await phase(viewer)) === 'ended', '控制端进入「已结束」', 15000);
    const ended = await viewer.evaluate(() => `${document.getElementById('ended-title').textContent}｜${document.getElementById('ended-reason').textContent}`);
    await sessionsGone();
    assert(rustAlive(), `${kind} 出错后 Rust 进程不应退出`);
    assert(/结束会话 \S+ host-crashed/.test(rustLog()), '被控端以 host-crashed 结束会话');
    assert(/异常退出/.test(ended), '控制端显示「对方会话异常退出」：' + ended);
    log(`  控制端：${ended}`);
    await closeViewer(viewer);
    const v2 = await connect(el);
    log('  再次连接正常出画面');
    await closeViewer(v2);
    await sessionsGone();
    await stopRust();
  }

  stepLog('PPDESK_FAKE_PANIC=input：出错的事件被丢弃并提示一次，会话继续');
  {
    await startRust({ PPDESK_FAKE_PANIC: 'input' });
    const viewer = await connect(el);
    await viewer.bringToFront();
    await mouse(viewer, 'mousemove', 0.5, 0.5);
    await sleep(100);
    await mouse(viewer, 'mousedown', 0.5, 0.5, { button: 0, detail: 1 });
    await mouse(viewer, 'mouseup', 0.5, 0.5, { button: 0, detail: 1 });
    await sleep(100);
    await mouse(viewer, 'mousedown', 0.5, 0.5, { button: 2, detail: 1 });
    await mouse(viewer, 'mouseup', 0.5, 0.5, { button: 2, detail: 1 });
    await waitFor(async () => /注入键盘鼠标时出错/.test(await toasts(viewer)), '控制端提示「被控端注入键盘鼠标时出错」', 8000);
    const evts = await waitFor(() => {
      const l = inputLog();
      return l.some((e) => e.t === 'md' && e.b === 2) && l.some((e) => e.t === 'mu' && e.b === 2) ? l : null;
    }, '出错之后的右键照常注入', 8000);
    assert(!evts.some((e) => e.t === 'md' && e.b === 0), '出错的那个左键按下被丢弃');
    assert(rustState()?.activeSessions.length === 1 && (await phase(viewer)) === 'streaming', '会话继续');
    log(`  注入出错已丢弃，之后 ${evts.filter((e) => e.t !== 'mm').length} 个按键事件照常注入`);

    stepLog('被控端主线程卡住 4 秒（模拟模态循环）：键鼠注入、光标形状同步照常');
    await mouse(viewer, 'mousemove', 0.1, 0.5);
    await waitFor(async () => (await videoCursor(viewer)) === 'default', '指针先在窗口外（箭头）', 5000);
    const n0 = inputLog().length;
    blockMainThread(4000);
    await waitFor(() => /主线程阻塞 4000ms 开始/.test(rustLog()), 'Rust 主线程开始阻塞', 5000);
    const tb = Date.now();
    await mouse(viewer, 'mousemove', 0.5, 0.5);
    await sleep(150);
    await mouse(viewer, 'mousedown', 0.5, 0.5, { button: 0, detail: 1 });
    await mouse(viewer, 'mouseup', 0.5, 0.5, { button: 0, detail: 1 });
    await viewer.evaluate(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyB', key: 'b', bubbles: true, cancelable: true }));
      window.dispatchEvent(new KeyboardEvent('keyup', { code: 'KeyB', key: 'b', bubbles: true, cancelable: true }));
    });
    await waitFor(() => {
      const l = inputLog().slice(n0);
      return l.some((e) => e.t === 'md' && e.b === 0) && l.some((e) => e.t === 'mu' && e.b === 0) && l.some((e) => e.t === 'ku' && e.code === 'KeyB');
    }, '主线程卡住期间点击、按键已注入', 3000);
    const injectedMs = Date.now() - tb;
    await waitFor(async () => (await videoCursor(viewer)) === 'text', '主线程卡住期间光标形状同步（text）', 2500);
    const shapeMs = Date.now() - tb;
    assert(!/主线程阻塞结束/.test(rustLog()), '以上都应发生在主线程卡住期间');
    await waitFor(() => /主线程阻塞结束/.test(rustLog()), 'Rust 主线程恢复', 8000);
    assert(rustState()?.activeSessions.length === 1 && (await phase(viewer)) === 'streaming', '主线程恢复后会话照常');
    log(`  卡住后 ${injectedMs}ms 内注入完成、${shapeMs}ms 内光标形状已同步`);
    await closeViewer(viewer);
    await sessionsGone();
    await stopRust();
  }

  stepLog('PPDESK_FAKE_PANIC=file：这个文件失败（控制端显示原因），下一个文件正常');
  await startRust({ PPDESK_FAKE_PANIC: 'file' });
  {
    const viewer = await connect(el);
    const a = path.join(TMP, 'a.bin');
    const b = path.join(TMP, 'b.bin');
    fs.writeFileSync(a, crypto.randomBytes(2 * 1024 * 1024));
    const pb = crypto.randomBytes(3 * 1024 * 1024 + 7);
    fs.writeFileSync(b, pb);
    await viewer.setInputFiles('#file-input', a);
    await waitFor(async () => /被控端写入文件出错/.test(await viewer.evaluate(() => document.getElementById('transfers')?.textContent || '')), '控制端显示 a.bin 失败原因', 15000);
    assert(!fs.existsSync(path.join(RS_DL, 'a.bin')), '失败的文件不留半截');
    await viewer.setInputFiles('#file-input', b);
    await waitFor(() => fs.existsSync(path.join(RS_DL, 'b.bin')) && fs.statSync(path.join(RS_DL, 'b.bin')).size === pb.length, 'b.bin 完整写入', 30000, 200);
    assert(crypto.createHash('sha256').update(fs.readFileSync(path.join(RS_DL, 'b.bin'))).digest('hex') === crypto.createHash('sha256').update(pb).digest('hex'), 'b.bin 内容一致');
    log('  a.bin 失败、b.bin 正常');
    await closeViewer(viewer);
    await sessionsGone();
  }

  stepLog(`大文件接收内存：${BIG_MB}MB 文件接收期间被控端 RSS 增量有上限（积压上限 32MB）`);
  {
    const viewer = await connect(el);
    await sleep(1500);
    const r0 = procRes(rustProc.pid);
    const bigFile = path.join(TMP, 'rss.bin');
    const fd = fs.openSync(bigFile, 'w');
    const chunk = crypto.randomBytes(1024 * 1024);
    for (let i = 0; i < BIG_MB; i++) fs.writeSync(fd, chunk);
    fs.closeSync(fd);
    const t = Date.now();
    await viewer.setInputFiles('#file-input', bigFile);
    let maxRss = 0;
    const out = path.join(RS_DL, 'rss.bin');
    await waitFor(() => {
      const r = procRes(rustProc.pid);
      if (r) maxRss = Math.max(maxRss, r.rssMb);
      return fs.existsSync(out) && fs.statSync(out).size === BIG_MB * 1024 * 1024;
    }, `${BIG_MB}MB 文件完整写入`, BIG_MB * 1000, 200);
    const secs = (Date.now() - t) / 1000;
    const pauses = (rustLog().match(/file-pause/g) || []).length;
    if (r0) {
      log(`  RSS ${r0.rssMb}MB → 峰值 ${maxRss}MB（+${maxRss - r0.rssMb}MB），${secs.toFixed(1)}s（${(BIG_MB / secs).toFixed(1)}MB/s），背压暂停 ${pauses} 次`);
      assert(maxRss - r0.rssMb <= 48, `接收大文件时 RSS 增量应有上限：+${maxRss - r0.rssMb}MB`);
    }
    fs.rmSync(out, { force: true });
    fs.rmSync(bigFile, { force: true });
    await closeViewer(viewer);
    await sessionsGone();
  }

  stepLog(`不同阶段突然断开 ×${ROUNDS} 轮：线程数、内存回到基线，没有半截文件`);
  // 先完整跑一次热身（首次加载编码器等），再取基线
  await sleep(2000);
  const base = procRes(rustProc.pid);
  log(`  基线：${JSON.stringify(base)}`);
  const big = path.join(TMP, 'big.bin');
  fs.writeFileSync(big, crypto.randomBytes(64 * 1024 * 1024));
  const peak = { threads: 0, rssMb: 0 };
  const sample = () => {
    const r = procRes(rustProc.pid);
    if (r) {
      peak.threads = Math.max(peak.threads, r.threads);
      peak.rssMb = Math.max(peak.rssMb, r.rssMb);
    }
  };
  for (let i = 0; i < ROUNDS; i++) {
    // a. 输完临时码马上关（会话可能还在协商 / 刚建好）
    let v = await openAndSubmit(el);
    await sleep(150 + i * 200);
    await v.close().catch(() => {});
    await sessionsGone();
    // b. 出画面后直接关窗口
    v = await connect(el);
    sample();
    await v.close().catch(() => {});
    await sessionsGone();
    // c. 传大文件中途关
    v = await connect(el);
    await v.setInputFiles('#file-input', big);
    await waitFor(() => fs.readdirSync(RS_DL).some((f) => f.startsWith('big')), '开始接收大文件', 10000, 100);
    await sleep(500 + i * 300);
    sample();
    await v.close().catch(() => {});
    await sessionsGone();
    assert(rustAlive(), '反复断开后进程仍在');
  }
  await waitFor(() => !fs.readdirSync(RS_DL).some((f) => f.startsWith('big')), '中途断开的文件被删除', 10000);
  await sleep(3000);
  const after = procRes(rustProc.pid);
  log(`  峰值：${JSON.stringify(peak)}；断开 ${ROUNDS * 3} 次后：${JSON.stringify(after)}`);
  if (base && after) {
    assert(after.threads <= base.threads + 4, `线程数应回到基线附近：${base.threads} → ${after.threads}`);
    assert(after.rssMb <= base.rssMb + 80, `内存应回到基线附近：${base.rssMb}MB → ${after.rssMb}MB`);
  }
  const v = await connect(el);
  log('  之后再连接正常出画面');
  await closeViewer(v);
  await sessionsGone();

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
  const tail = rustLog().split('\n').slice(-40).join('\n');
  if (tail.trim()) console.error('\nRust 日志末尾：\n' + tail);
} finally {
  for (const c of cleanups.reverse()) {
    try {
      await c();
    } catch (_) { /* ignore */ }
  }
  if (!code && !process.env.E2E_KEEP) {
    await sleep(300);
    try {
      fs.rmSync(TMP, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    } catch (e) {
      log('清理临时目录失败（忽略）：' + e.message);
    }
  } else log('临时目录保留：' + TMP);
}
process.exit(code);
