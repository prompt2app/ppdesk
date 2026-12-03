// Rust 版 ↔ Electron 版认证互通测试（M1；画面互通见 electron-to-rs.mjs）：
//   本地信令服务器（127.0.0.1:8877）+ Rust 被控端（隐藏窗口，dev-flags 构建）+ Electron 控制端（playwright 驱动）。
// 覆盖：错误验证码被拒且剩余次数正确 → 正确临时码（小写）通过、双方进入会话（auth-result ok 且控制端校验了被控端确认值）
//       → 断开后被控端刷新临时码 → 固定密码通过 → 同一控制端失败 10 次后被锁定 → 关闭「允许远程协助」时被拒绝。
// 运行：node desktop/tests/interop-auth.mjs（先 npm ci、npm ci --prefix server；脚本会自动 cargo build --features dev-flags）
// 只停自己启动的进程（按 PID）。
import { _electron as electron } from 'playwright';
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const ROOT = path.resolve(DESKTOP, '..');
const PORT = Number(process.env.E2E_PORT || 8877);
const SERVER_URL = `ws://127.0.0.1:${PORT}`;
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-interop-'));
const RS_DATA = path.join(TMP, 'rust-host');
const RS_E2E = path.join(TMP, 'rust-e2e');
const EL_DATA = path.join(TMP, 'electron-ctl');
const FIXED_PW = 'MyPass!23';
const EXE = path.join(DESKTOP, 'target', 'debug', process.platform === 'win32' ? 'ppdesk.exe' : 'ppdesk');
const SHOTS = path.join(DESKTOP, 'tests', 'screenshots');

const cleanups = [];
const errors = [];
let step = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
function log(...a) {
  console.log(`[interop ${((Date.now() - t0) / 1000).toFixed(1).padStart(5)}s]`, ...a);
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
function writeRustConfig(extra) {
  fs.mkdirSync(RS_DATA, { recursive: true });
  const file = path.join(RS_DATA, 'config.json');
  const cur = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : {};
  fs.writeFileSync(file, JSON.stringify({ ...cur, ...extra }, null, 2));
}

let rust = null;
async function startRust() {
  fs.rmSync(path.join(RS_E2E, 'state.json'), { force: true });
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
  const stop = () => proc.exitCode === null && proc.kill('SIGTERM');
  cleanups.push(stop);
  rust = { proc, stop };
  const st = await waitFor(() => {
    if (proc.exitCode !== null) throw new Error('Rust 进程已退出 code=' + proc.exitCode);
    const s = rustState();
    return s && s.online && /^\d{9}$/.test(s.deviceId || '') ? s : null;
  }, 'Rust 被控端注册上线', 20000);
  log(`Rust 被控端 pid=${proc.pid} ID ${fmt(st.deviceId)} 临时码 ${st.tempCode} verifyMode=${st.verifyMode}`);
  return st;
}
async function stopRust() {
  if (!rust) return;
  const p = rust.proc;
  rust.stop();
  await waitFor(() => p.exitCode !== null || p.signalCode !== null, 'Rust 进程退出', 5000);
  rust = null;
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

// ---------------------------------------------------------------- Electron 控制端
async function launchElectron() {
  const env = { ...process.env, PPDESK_SERVER: SERVER_URL, PPDESK_USER_DATA: EL_DATA };
  delete env.ELECTRON_RUN_AS_NODE;
  const app = await electron.launch({ args: [ROOT], cwd: ROOT, env, timeout: 60000 });
  cleanups.push(() => app.close().catch(() => {}));
  app.on('window', (p) => p.on('pageerror', (e) => errors.push('[electron pageerror] ' + e.message)));
  const main = await app.firstWindow();
  await main.waitForLoadState('domcontentloaded');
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

async function authErrorText(viewer) {
  return ((await viewer.textContent('#auth-error')) || '').trim();
}

async function expectBadCode(viewer, remaining) {
  const t = await waitFor(async () => {
    const s = await authErrorText(viewer);
    return s.includes(`还可以尝试 ${remaining} 次`) ? s : null;
  }, `提示「还可以尝试 ${remaining} 次」`, 10000);
  log(`  控制端提示：${t}`);
}

async function expectEnded(viewer, title) {
  const t = await waitFor(async () => {
    const ended = await viewer.evaluate(() => document.body.className.includes('state-ended'));
    const s = ((await viewer.textContent('#ended-title')) || '').trim();
    return ended && s.includes(title) ? s : null;
  }, `控制端显示「${title}」`, 10000);
  log(`  控制端结束：${t}`);
}

async function expectAuthOk(el, viewer, rsId) {
  await waitFor(
    // M2 起被控端认证后马上发 offer，控制端可能很快从「验证通过，正在等待对方画面」进入 streaming
    () =>
      viewer.evaluate(
        () =>
          document.body.className.includes('state-streaming') ||
          (document.body.className.includes('state-waiting') && /验证通过/.test(document.getElementById('waiting-title').textContent))
      ),
    '控制端显示「验证通过」或已出画面（收到 auth-result ok，且被控端确认值校验通过）',
    15000
  );
  const st = await waitFor(() => {
    const s = rustState();
    return s && s.activeSessions.length === 1 ? s : null;
  }, 'Rust 被控端有 1 个活动会话', 10000);
  assert(st.activeSessions[0].role === 'host' && st.activeSessions[0].peerId === el.id, '会话对端应为 Electron 控制端：' + JSON.stringify(st.activeSessions));
  await waitFor(
    () => el.main.locator('#badge-sessions').evaluate((e) => !e.classList.contains('hidden') && e.textContent.trim() === '1'),
    'Electron 控制端会话角标显示 1',
    5000
  );
  log(`  双方进入会话：Rust 被控端 activeSessions=1（对端 ${fmt(el.id)}），Electron 角标=1`);
  return st;
}

async function closeViewer(viewer) {
  // 远控进行中关窗会弹确认；这里用页面的 close（与「断开」按钮相同路径）
  await viewer.evaluate(() => window.ppdesk.close('user')).catch(() => {});
  await waitFor(() => viewer.isClosed(), 'viewer 窗口关闭', 5000);
}

// ---------------------------------------------------------------- 主流程
async function main() {
  if (!process.env.SKIP_CARGO_BUILD) {
    stepLog('cargo build -p ppdesk --features dev-flags');
    const r = spawnSync('cargo', ['build', '-p', 'ppdesk', '--features', 'dev-flags'], { cwd: DESKTOP, stdio: 'inherit' });
    if (r.status !== 0) throw new Error('cargo build 失败');
  }
  fs.mkdirSync(SHOTS, { recursive: true });
  await startServer();

  stepLog('启动 Rust 被控端（允许远程协助，验证方式：临时码和固定密码）');
  writeRustConfig({ allowRemote: true, verifyMode: 'both', fixedPassword: 'plain:' + Buffer.from(FIXED_PW).toString('base64') });
  let st = await startRust();
  assert(st.allowRemote === true && st.verifyMode === 'both' && st.hasFixedPassword === true, 'Rust 配置读取：' + JSON.stringify(st));
  assert(/^[A-HJ-NP-Z2-9]{8}$/.test(st.tempCode), '临时码格式：' + st.tempCode);
  // 发布名与 Electron 版不同（SPEC-RS §19）：启动日志里是预览版名字与 Bundle ID，界面版本带「Rust预览版」
  assert(/PP远程 Rust预览版 \d+\.\d+\.\d+ Rust预览版（dev\.prompt2app\.ppdesk\.rs）启动/.test(rustLog()), 'Rust 启动日志应带预览版名字与标识：' + rustLog().split('\n')[0]);
  assert(/^\d+\.\d+\.\d+ Rust预览版$/.test(st.version), 'AppState.version 应带「Rust预览版」：' + st.version);
  const rsId = st.deviceId;
  const code1 = st.tempCode;

  stepLog('启动 Electron 控制端，连接 Rust 被控端');
  const el = await launchElectron();
  let viewer = await openViewer(el, rsId);

  stepLog('输入错误验证码两次：应被拒绝，剩余次数 4、3');
  const wrong = code1 === 'WRONG234' ? 'WRONG235' : 'WRONG234';
  await submit(viewer, wrong);
  await expectBadCode(viewer, 4);
  await submit(viewer, wrong.replace('4', '5'));
  await expectBadCode(viewer, 3);
  assert(/验证码错误 .* 剩余 4 次/.test(rustLog()) && /验证码错误 .* 剩余 3 次/.test(rustLog()), 'Rust 日志记录了失败次数');
  await viewer.screenshot({ path: path.join(SHOTS, 'interop-01-bad-code.png') }).catch(() => {});

  stepLog('输入正确临时码（小写，不区分大小写）：认证通过');
  await submit(viewer, code1.toLowerCase());
  await expectAuthOk(el, viewer, rsId);
  assert(/控制端认证通过|被控会话已建立 .* via temp/.test(rustLog()), 'Rust 日志：via temp');
  await viewer.screenshot({ path: path.join(SHOTS, 'interop-02-auth-ok.png') }).catch(() => {});

  stepLog('控制端断开：被控端结束会话并刷新临时码（refreshAfterSession）');
  await closeViewer(viewer);
  st = await waitFor(() => {
    const s = rustState();
    return s && s.activeSessions.length === 0 ? s : null;
  }, 'Rust 被控端会话结束', 10000);
  assert(st.tempCode !== code1, '会话结束后临时码应刷新');
  log(`  临时码已刷新：${code1} → ${st.tempCode}`);

  stepLog('用固定密码连接（区分大小写：先错大小写被拒，再正确通过）');
  viewer = await openViewer(el, rsId);
  await submit(viewer, FIXED_PW.toLowerCase());
  await expectBadCode(viewer, 4);
  await submit(viewer, FIXED_PW);
  await expectAuthOk(el, viewer, rsId);
  assert(/被控会话已建立 .* via fixed/.test(rustLog()), 'Rust 日志：via fixed');
  await closeViewer(viewer);
  await waitFor(() => rustState()?.activeSessions.length === 0, 'Rust 会话结束', 10000);

  stepLog('同一连接错 5 次：too-many 结束');
  viewer = await openViewer(el, rsId);
  for (let i = 0; i < 5; i++) {
    await submit(viewer, 'BADCODE' + (i + 2));
    if (i < 4) await expectBadCode(viewer, 4 - i);
  }
  await expectEnded(viewer, '验证码错误次数过多');
  await viewer.close();

  stepLog('累计失败 10 次（认证成功会清零；上一个连接已错 5 次，再错 5 次）：同一控制端被锁定 10 分钟');
  viewer = await openViewer(el, rsId);
  for (let i = 0; i < 5; i++) {
    await submit(viewer, 'BADCODE' + 'ABCDE'[i]);
    if (i < 4) await expectBadCode(viewer, 4 - i);
  }
  await expectEnded(viewer, '验证失败次数过多');
  await viewer.close();
  viewer = await openViewer(el, rsId);
  await expectEnded(viewer, '验证失败次数过多');
  log('  锁定期间再次连接：直接被拒绝 locked');
  await viewer.screenshot({ path: path.join(SHOTS, 'interop-03-locked.png') }).catch(() => {});
  await viewer.close();

  stepLog('重启 Rust 被控端并关闭「允许远程协助」：连接被拒绝 disabled');
  await stopRust();
  writeRustConfig({ allowRemote: false });
  st = await startRust();
  assert(st.deviceId === rsId, '重启后设备 ID 不变（config.json 里的 deviceId/deviceKey）');
  viewer = await openViewer(el, rsId);
  await expectEnded(viewer, '对方未开启远程协助');
  await viewer.close();

  const fatal = errors.filter((e) => !/Debugger|DevTools/.test(e));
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
  const tail = rustLog().split('\n').slice(-25).join('\n');
  if (tail.trim()) console.error('\nRust 日志末尾：\n' + tail);
} finally {
  for (const c of cleanups.reverse()) {
    try {
      await c();
    } catch (_) { /* ignore */ }
  }
  if (!code && !process.env.E2E_KEEP) fs.rmSync(TMP, { recursive: true, force: true });
  else log('临时目录保留：' + TMP);
}
process.exit(code);
