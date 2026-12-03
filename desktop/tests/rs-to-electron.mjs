// Rust 控制端 → Electron 被控端互通测试（SPEC-RS §12.2 rs-to-electron，M1 验收项）：
//   本地信令服务器（127.0.0.1:8877）+ Electron 被控端（playwright 驱动，假屏幕 + 假输入 + 剪贴板打桩）
//   + Rust 控制端（dev-flags 构建，主窗口隐藏；经 PPDESK_E2E_DIR 的 cmd.jsonl / result.jsonl 在 WKWebView / WebView2 里执行脚本）。
// 覆盖：主界面输入 ID 连接 → 错误验证码被拒（剩余 4 次）→ 小写临时码通过（控制端 Rust 校验被控端确认值、
//       校验 offer 的 fmac、给 answer 附 fmac）→ WebView 收到 1280x720 画面、统计显示「直连」→ 鼠标/滚轮/双击/按键到达被控端
//       → 剪贴板双向同步（Rust 侧打桩，不碰系统剪贴板）→ 发送文件 → 断开后被控端刷新临时码 → 历史设备记下对方
//       → 「记住密码」（docs/protocol.md）：临时码不保存、固定密码保存后再连不弹框、对方改密码后弹框并清除、主界面清除。
//       Rust 控制端用 PPDESK_FAKE_SAFESTORAGE=1（假加密，不碰系统钥匙串 / DPAPI）。
// 运行：node desktop/tests/rs-to-electron.mjs（先 npm ci、npm ci --prefix server；脚本会自动 cargo build --features dev-flags）
// 只停自己启动的进程（按 PID）。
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
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-rs2el-'));
const EL_DATA = path.join(TMP, 'electron-host');
const EL_DL = path.join(TMP, 'electron-downloads');
const RS_DATA = path.join(TMP, 'rust-ctl');
const RS_E2E = path.join(TMP, 'rust-e2e');
const EXE = path.join(DESKTOP, 'target', 'debug', process.platform === 'win32' ? 'ppdesk.exe' : 'ppdesk');

const cleanups = [];
const errors = [];
let step = 0;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
function log(...a) {
  console.log(`[rs2el ${((Date.now() - t0) / 1000).toFixed(1).padStart(5)}s]`, ...a);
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

// ---------------------------------------------------------------- Electron 被控端
async function launchElectronHost() {
  const env = {
    ...process.env,
    PPDESK_SERVER: SERVER_URL,
    PPDESK_USER_DATA: EL_DATA,
    PPDESK_FAKE_SCREEN: '1',
    PPDESK_FAKE_INPUT: '1',
    PPDESK_DOWNLOAD_DIR: EL_DL,
  };
  delete env.ELECTRON_RUN_AS_NODE;
  const app = await electron.launch({ args: [ROOT], cwd: ROOT, env, timeout: 60000 });
  cleanups.push(() => app.close().catch(() => {}));
  app.on('window', (p) => p.on('pageerror', (e) => errors.push('[electron pageerror] ' + e.message)));
  const main = await app.firstWindow();
  await main.waitForLoadState('domcontentloaded');
  // 剪贴板打桩（与 test/e2e/run.mjs 相同）：不读写用户的系统剪贴板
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
  }, 'Electron 被控端显示设备 ID', 20000);
  log(`Electron 被控端 ID ${fmt(id)}`);
  return { app, main, id };
}

const elConfig = () => readJson(path.join(EL_DATA, 'config.json'));
const inputLog = () => readLines(path.join(EL_DATA, 'input-log.jsonl'));
const hostWindows = (el) => el.app.windows().filter((p) => {
  try {
    return p.url().includes('/renderer/host/');
  } catch (_) {
    return false;
  }
});

// ---------------------------------------------------------------- Rust 控制端
let rustProc = null;
async function startRust() {
  fs.mkdirSync(RS_E2E, { recursive: true });
  const proc = spawn(EXE, ['--hidden'], {
    env: { ...process.env, PPDESK_SERVER: SERVER_URL, PPDESK_USER_DATA: RS_DATA, PPDESK_E2E_DIR: RS_E2E, PPDESK_LOG_STDERR: '1', PPDESK_FAKE_SAFESTORAGE: '1' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  proc.stderr.on('data', (d) => {
    for (const line of String(d).split('\n')) {
      if (process.env.E2E_VERBOSE && line.trim()) console.log('  [rust] ' + line);
      // 页面 console.error、Rust ERROR/FATAL 都算错误
      // 与 electron-to-rs / robustness 相同的无害输出：WebView2 请求 favicon.ico、往不可达网卡地址发 ICE 探测包失败
      if (/ (ERROR|FATAL) |PAGE \[\w+\] error /.test(line) && !/asset not found: favicon\.ico|Failed to write packet to|mDNS Query \d+ timed out/.test(line)) errors.push('[rust] ' + line);
    }
  });
  rustProc = proc;
  cleanups.push(() => proc.exitCode === null && proc.kill('SIGTERM'));
  const st = await waitFor(() => {
    if (proc.exitCode !== null) throw new Error('Rust 进程已退出 code=' + proc.exitCode);
    const s = rustState();
    return s && s.online && /^\d{9}$/.test(s.deviceId || '') ? s : null;
  }, 'Rust 控制端注册上线', 20000);
  log(`Rust 控制端 pid=${proc.pid} ID ${fmt(st.deviceId)}`);
  return st;
}
function rustState() {
  try {
    return readJson(path.join(RS_E2E, 'state.json'));
  } catch (_) {
    return null;
  }
}

let cmdId = 0;
/** 在 Rust 版某个窗口里执行 async 函数体，返回其返回值（JSON） */
async function rsEval(win, js, timeout = 10000, focus = false) {
  const id = ++cmdId;
  fs.appendFileSync(path.join(RS_E2E, 'cmd.jsonl'), JSON.stringify({ id, window: win, js, focus }) + '\n');
  const r = await waitFor(() => readLines(path.join(RS_E2E, 'result.jsonl')).find((x) => x && x.id === id), `rsEval#${id} 在 ${win} 执行`, timeout, 50);
  if (!r.ok) throw new Error(`rsEval#${id}（${win}）失败：${r.error}`);
  return r.value;
}
/** 轮询直到页面里的表达式为真（返回其值） */
async function rsWait(win, expr, desc, timeout = 15000) {
  return waitFor(async () => {
    try {
      return await rsEval(win, `return (${expr});`, 3000);
    } catch (e) {
      if (/窗口不存在/.test(e.message)) return null;
      throw e;
    }
  }, desc, timeout, 200);
}

// ---------------------------------------------------------------- 主流程
async function main() {
  if (!fs.existsSync(path.join(ROOT, 'node_modules', 'playwright'))) throw new Error('请先在仓库根目录 npm ci');
  if (!process.env.SKIP_BUILD) {
    log('cargo build -p ppdesk --features dev-flags');
    const r = spawnSync('cargo', ['build', '-p', 'ppdesk', '--features', 'dev-flags'], { cwd: DESKTOP, stdio: 'inherit' });
    if (r.status !== 0) throw new Error('cargo build 失败');
  }
  await startServer();

  stepLog('启动 Electron 被控端（假屏幕 + 假输入）并打开「允许远程协助」');
  const A = await launchElectronHost();
  await A.main.click('.allow-switch .switch');
  await waitFor(() => elConfig().allowRemote === true, 'Electron 的 allowRemote 写入配置');
  const codeA = elConfig().tempCode;

  stepLog('启动 Rust 控制端，在主界面输入对方 ID 并点击连接');
  const B = await startRust();
  await rsWait('main', `document.getElementById('self-id') && document.getElementById('self-id').textContent.replace(/\\s/g,'') === ${JSON.stringify(B.deviceId)}`, 'Rust 主界面显示本机 ID');
  const typed = await rsEval('main', `
    const i = document.getElementById('partner-id');
    i.focus();
    i.value = ${JSON.stringify(A.id)};
    i.dispatchEvent(new Event('input', { bubbles: true }));
    const v = i.value;
    document.getElementById('btn-connect').click();
    return v;`);
  assert(typed === fmt(A.id), `ID 输入框应自动 3-3-3 格式化：${typed}`);
  await rsWait('viewer', `location.pathname.endsWith('/viewer/viewer.html') && document.readyState === 'complete'`, 'Rust 打开控制端窗口');

  stepLog('先输入错误验证码：应提示剩余 4 次');
  await rsWait('viewer', `!document.getElementById('code-input').closest('[hidden]') && document.getElementById('code-input').offsetParent !== null`, '验证码输入框出现');
  const submit = (code) => rsEval('viewer', `
    const i = document.getElementById('code-input');
    i.value = ${JSON.stringify(code)};
    i.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 50));
    const b = document.getElementById('code-submit');
    if (b.disabled) throw new Error('提交按钮不可用');
    b.click();`);
  await submit(codeA === 'WRONG234' ? 'WRONG235' : 'WRONG234');
  const err = await rsWait('viewer', `(document.getElementById('auth-error').textContent || '').includes('还可以尝试 4 次') && document.getElementById('auth-error').textContent.trim()`, '提示「还可以尝试 4 次」');
  log('  ' + err);

  stepLog('输入正确临时码（小写）：认证通过，WebView 收到被控端画面');
  await submit(codeA.toLowerCase());
  const size = await rsWait('viewer', `(() => { const v = document.getElementById('video'); return v && v.videoWidth > 0 ? v.videoWidth + 'x' + v.videoHeight : null; })()`, 'video.videoWidth > 0（收到画面）', 30000);
  assert(size === '1280x720', '假屏幕应为 1280x720：' + size);
  const stats = await rsWait('viewer', `(() => { const t = (document.getElementById('tb-stats').textContent || '').trim(); return t.includes('直连') ? t : null; })()`, '统计栏显示「直连」', 15000);
  log(`  收到画面 ${size}，统计：${stats.replace(/\s+/g, ' ')}`);
  // 播放方式（SPEC-RS §18）：mac / Windows 默认原生控制端（Rust 收流；Electron 被控端的 offer 首选 VP8 → libvpx 解码），
  // PPDESK_VIEWER=webview 时 WebView 播放
  const wantNative = ['darwin', 'win32'].includes(process.platform) && (process.env.PPDESK_VIEWER || '').toLowerCase() !== 'webview';
  const native = await rsEval('viewer', `return document.documentElement.classList.contains('ppdesk-native');`);
  assert(native === wantNative, `播放方式应为${wantNative ? '原生' : ' WebView'}`);
  if (native) {
    const ib = await rsEval('viewer', `const l = await window.__TAURI__.core.invoke('native_stats'); return l.find((s) => s.type === 'inbound-rtp');`);
    log(`  原生控制端：${ib.ppdeskNative.codec} / ${ib.decoderImplementation}，已解码 ${ib.framesDecoded} 帧`);
    if (process.env.E2E_EXPECT_VP8) assert(ib.ppdeskNative.codec === 'VP8' && ib.decoderImplementation === 'libvpx', 'Electron 被控端应走 VP8 + libvpx：' + ib.decoderImplementation);
  }
  await waitFor(() => hostWindows(A).length === 1, 'Electron 被控端有 1 个 host 窗口', 5000);
  await waitFor(() => (rustState().activeSessions || []).some((s) => s.role === 'controller' && s.peerId === A.id), 'Rust 控制端 activeSessions 含对方', 5000);

  stepLog('在画面上移动、点击、右键、滚轮、双击、按键：被控端 input-log 收到对应事件');
  const before = inputLog().length;
  // 窗口被遮挡时 WKWebView 暂停 requestAnimationFrame（mm / wh 靠它发送），先提到前台并确认 rAF 在跑
  await rsEval('viewer', `await new Promise((ok, no) => { requestAnimationFrame(ok); setTimeout(() => no(new Error('requestAnimationFrame 未触发（窗口被遮挡？）')), 3000); });`, 10000, true);
  await rsEval('viewer', `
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
    await wait(40);
    window.dispatchEvent(new KeyboardEvent('keydown', { code: 'KeyA', key: 'a', bubbles: true, cancelable: true }));
    window.dispatchEvent(new KeyboardEvent('keyup', { code: 'KeyA', key: 'a', bubbles: true, cancelable: true }));
    window.dispatchEvent(new KeyboardEvent('keydown', { code: 'ShiftLeft', key: 'Shift', bubbles: true, cancelable: true }));
    window.dispatchEvent(new KeyboardEvent('keyup', { code: 'ShiftLeft', key: 'Shift', bubbles: true, cancelable: true }));`);
  const evts = await waitFor(() => {
    const all = inputLog().slice(before);
    const has = (fn) => all.some(fn);
    const ok =
      has((e) => e.t === 'mm') &&
      has((e) => e.t === 'md' && e.b === 0) &&
      has((e) => e.t === 'mu' && e.b === 0) &&
      has((e) => e.t === 'md' && e.b === 2) &&
      has((e) => e.t === 'wh') &&
      has((e) => e.t === 'kd' && e.code === 'KeyA') &&
      has((e) => e.t === 'ku' && e.code === 'KeyA') &&
      has((e) => e.t === 'kd' && e.code === 'ShiftLeft') &&
      has((e) => e.t === 'md' && e.b === 0 && e.n === 2);
    return ok ? all : null;
  }, 'input-log 出现 mm/md/mu/wh/kd/ku/双击', 10000);
  const lastMm = evts.filter((e) => e.t === 'mm').pop();
  // 窗口在小屏幕上被缩放时，画面中心落在非整数 CSS 像素上，允许 ±1 像素的取整误差
  assert(Math.abs(lastMm.x - 0.5) < 0.02 && Math.abs(lastMm.y - 0.5) < 0.02, `中心点应约为 0.5：${JSON.stringify(lastMm)}`);
  assert(Math.abs(lastMm.px - 640) <= 1 && Math.abs(lastMm.py - 360) <= 1, `像素坐标应约为 640,360：${JSON.stringify(lastMm)}`);
  assert(evts.find((e) => e.t === 'kd' && e.code === 'KeyA').mapped === 'A', 'KeyA 应映射为 Key.A');
  log(`  输入事件 ${evts.length} 条，最后一次移动 → (${lastMm.px},${lastMm.py})`);

  stepLog('控制端工具栏：自动收起后，鼠标停在窗口顶部（把手以外）不展开，停在中间把手上 200ms 才展开');
  await rsWait('viewer', `document.getElementById('toolbar-wrap').classList.contains('collapsed')`, '工具栏自动收起', 10000);
  // 模拟在远端浏览器标签栏位置（顶部、把手左边）停留：旧版顶部热区会在 150ms 后展开
  await rsEval('viewer', `
    var r = document.getElementById('toolbar').getBoundingClientRect();
    var ev = { bubbles: true, clientX: r.left + 40, clientY: 2 };
    window.dispatchEvent(new MouseEvent('mousemove', ev));
    document.getElementById('video').dispatchEvent(new MouseEvent('mousemove', ev));
    return true;`);
  await sleep(600);
  assert(await rsEval('viewer', `return document.getElementById('toolbar-wrap').classList.contains('collapsed');`), '鼠标停在顶部把手以外，工具栏不应展开');
  // 快速划过把手（< 200ms）不展开；停住才展开
  await rsEval('viewer', `var h = document.getElementById('toolbar-handle');
    h.dispatchEvent(new MouseEvent('mouseenter')); setTimeout(function () { h.dispatchEvent(new MouseEvent('mouseleave')); }, 50); return true;`);
  await sleep(400);
  assert(await rsEval('viewer', `return document.getElementById('toolbar-wrap').classList.contains('collapsed');`), '快速划过把手不应展开');
  await rsEval('viewer', `document.getElementById('toolbar-handle').dispatchEvent(new MouseEvent('mouseenter')); return true;`);
  await rsWait('viewer', `!document.getElementById('toolbar-wrap').classList.contains('collapsed')`, '停在把手上后工具栏展开', 3000);
  await rsEval('viewer', `document.getElementById('toolbar-handle').dispatchEvent(new MouseEvent('mouseleave')); document.getElementById('toolbar').dispatchEvent(new MouseEvent('mouseleave')); return true;`);

  stepLog('剪贴板同步：Rust 控制端 → Electron 被控端（Rust 侧打桩）');
  const clipB = 'rs 控制端剪贴板 ' + crypto.randomBytes(4).toString('hex');
  fs.writeFileSync(path.join(RS_E2E, 'clipboard.txt'), clipB);
  await rsEval('viewer', `window.dispatchEvent(new Event('blur')); window.dispatchEvent(new Event('focus'));`);
  await waitFor(() => A.app.evaluate((_e, t) => globalThis.__e2eWrites.includes(t), clipB), 'Electron 被控端收到剪贴板', 8000);

  stepLog('剪贴板同步：Electron 被控端 → Rust 控制端');
  const clipA = 'electron 被控端剪贴板 ' + crypto.randomBytes(4).toString('hex');
  await A.app.evaluate((_e, t) => {
    globalThis.__e2eClip = t;
  }, clipA);
  await waitFor(() => readLines(path.join(RS_E2E, 'clipboard-writes.jsonl')).includes(clipA), 'Rust 控制端写入剪贴板', 8000);

  stepLog('从 Rust 控制端发送文件到 Electron 被控端');
  const n = 200 * 1024 + 123;
  const seed = crypto.randomBytes(8).toString('hex');
  // 页面和这里用同一个算法生成内容：第 i 字节 = (i * 31 + seed 字节) & 255
  const seedBytes = Buffer.from(seed, 'hex');
  const payload = Buffer.alloc(n);
  for (let i = 0; i < n; i++) payload[i] = (i * 31 + seedBytes[i % 8]) & 255;
  await rsEval('viewer', `
    const seed = ${JSON.stringify([...seedBytes])};
    const n = ${n};
    const u = new Uint8Array(n);
    for (let i = 0; i < n; i++) u[i] = (i * 31 + seed[i % 8]) & 255;
    const dt = new DataTransfer();
    dt.items.add(new File([u], 'rs 测试文件.bin', { type: 'application/octet-stream' }));
    const input = document.getElementById('file-input');
    input.files = dt.files;
    input.dispatchEvent(new Event('change', { bubbles: true }));`);
  const saved = path.join(EL_DL, 'rs 测试文件.bin');
  await waitFor(() => fs.existsSync(saved) && fs.statSync(saved).size === n, '文件完整写入被控端下载目录', 20000);
  assert(fs.readFileSync(saved).equals(payload), '文件内容一致');
  await rsWait('viewer', `/已发送到对方/.test(document.getElementById('toasts').textContent || '')`, '控制端提示「已发送到对方」', 10000);

  stepLog('Rust 控制端点击「断开」：窗口关闭，被控端结束会话并刷新临时码');
  const tempBefore = elConfig().tempCode;
  await rsEval('viewer', `setTimeout(() => document.getElementById('btn-disconnect').click(), 0);`);
  await waitFor(() => hostWindows(A).length === 0, 'Electron 被控端 host 窗口关闭', 10000);
  await waitFor(() => elConfig().tempCode !== tempBefore, 'Electron 被控端临时码刷新', 10000);
  await waitFor(() => (rustState().activeSessions || []).length === 0, 'Rust 控制端没有活动会话', 5000);
  await waitFor(async () => {
    try {
      await rsEval('viewer', 'return 1;', 1500);
      return false;
    } catch (e) {
      return /窗口不存在/.test(e.message);
    }
  }, 'Rust 控制端窗口关闭', 10000);
  await waitFor(() => /回到主界面：已断开与设备/.test(fs.readFileSync(path.join(RS_DATA, 'logs', 'ppdesk.log'), 'utf8')), '回到主界面并提示「已断开与设备 … 的远程控制」', 5000);
  assert(readLines(path.join(EL_DATA, 'input-log.jsonl')).some((e) => e.t === 'release-all'), '会话结束被控端应 release-all');

  stepLog('Rust 控制端的历史设备记下了对方');
  await waitFor(() => readJson(path.join(RS_DATA, 'config.json')).devices.some((d) => d.id === A.id && d.platform), 'Rust config.json 的 devices 有对方', 5000);
  const devs = await rsEval('main', `return await window.ppdesk.getDevices();`);
  assert(devs.some((d) => d.id === A.id), '主界面 getDevices 返回对方');

  stepLog('被控端关闭「允许远程协助」后再连：Rust 控制端显示「对方未开启远程协助」');
  await A.main.click('.allow-switch .switch');
  await waitFor(() => elConfig().allowRemote === false, 'Electron 的 allowRemote=false');
  await rsEval('main', `document.getElementById('btn-connect').click();`);
  await rsWait('viewer', `/未开启远程协助/.test(document.getElementById('card-ended').textContent || '')`, '控制端显示「对方未开启远程协助」', 15000);

  stepLog('被控端重新允许后点「重新连接」（页面重载 → 换新 connId 重新发起），再次收到画面');
  await A.main.click('.allow-switch .switch');
  await waitFor(() => elConfig().allowRemote === true, 'Electron 的 allowRemote=true');
  await rsEval('viewer', `document.getElementById('btn-reconnect').click();`);
  await sleep(300);
  await rsWait('viewer', `document.readyState === 'complete' && document.getElementById('code-input').offsetParent !== null`, '重载后出现验证码输入框', 15000);
  await submit(elConfig().tempCode);
  await rsWait('viewer', `document.getElementById('video').videoWidth > 0`, '重新连接后收到画面', 30000);
  await waitFor(() => hostWindows(A).length === 1, 'Electron 被控端只有 1 个 host 窗口', 5000);

  stepLog('被控端在悬浮条上点「断开」：Rust 控制端关窗回到主界面，提示「…已结束远程控制」（与自己点断开一致）');
  const ov = await waitFor(() => A.app.windows().find((p) => p.url().includes('/renderer/overlay/')), 'Electron 悬浮条', 10000);
  // 只要按钮在 DOM 里就用脚本点：CI 的 macOS 虚拟机上悬浮条窗口偶尔还没显示出来（不可见），page.click 会等满 30 秒（之前偶发失败）
  await ov.waitForSelector('#disconnect', { state: 'attached' });
  await ov.evaluate(() => document.getElementById('disconnect').click());
  await waitFor(() => /回到主界面：设备 .*已结束远程控制/.test(fs.readFileSync(path.join(RS_DATA, 'logs', 'ppdesk.log'), 'utf8')), '回到主界面并提示「设备 … 已结束远程控制」', 10000);
  await waitFor(async () => {
    try {
      await rsEval('viewer', 'return 1;', 2000);
      return false;
    } catch (e) {
      return /窗口不存在/.test(e.message);
    }
  }, '控制端窗口已关闭', 10000);
  await waitFor(() => (rustState().activeSessions || []).length === 0, 'Rust 控制端没有活动会话', 5000);

  stepLog('页面不能导航到外部网址、不能 window.open（与 Electron 版 setupSecurity 相同）');
  await rsEval('main', `window.open('https://example.invalid/x', '_blank'); location.href = 'https://example.invalid/y';`);
  // 不能固定等一会儿就读日志：CI 的 macOS 虚拟机上 WebView 处理导航请求偶尔超过 800ms，改为轮询日志
  await waitFor(
    () => /已阻止页面导航到 https:\/\/example\.invalid/.test(fs.readFileSync(path.join(RS_DATA, 'logs', 'ppdesk.log'), 'utf8')),
    '日志应记录阻止导航',
    10000,
  );
  await sleep(300);
  const where = await rsEval('main', `return location.href;`);
  assert(/\/app\/index\.html/.test(where) && !where.includes('example.invalid'), '主窗口应仍在本应用页面：' + where);

  // ---------------- 记住密码（Rust 控制端 ↔ Electron 被控端互通；Electron 0.1.9 被控端的 auth-result 没有 matched，按 via 保存）
  const rsLog = () => fs.readFileSync(path.join(RS_DATA, 'logs', 'ppdesk.log'), 'utf8');
  const savedPw = () => (readJson(path.join(RS_DATA, 'config.json')).devices.find((d) => d.id === A.id) || {}).savedPw || '';
  const viewerGone = () => waitFor(async () => {
    try {
      await rsEval('viewer', 'return 1;', 1500);
      return false;
    } catch (e) {
      return /窗口不存在/.test(e.message);
    }
  }, 'Rust 控制端窗口关闭', 10000);
  const disconnect = async () => {
    await rsEval('viewer', `setTimeout(() => document.getElementById('btn-disconnect').click(), 0);`);
    await viewerGone();
    await waitFor(() => hostWindows(A).length === 0, 'Electron 被控端 host 窗口关闭', 10000);
  };
  const connect = async () => {
    await rsEval('main', `document.getElementById('btn-connect').click();`);
    await rsWait('viewer', `location.pathname.endsWith('/viewer/viewer.html') && document.readyState === 'complete'`, 'Rust 打开控制端窗口');
  };
  const codeBox = () => rsWait('viewer', `document.getElementById('code-input').offsetParent !== null`, '验证码输入框出现', 15000);
  const gotVideo = () => rsWait('viewer', `document.getElementById('video').videoWidth > 0`, '收到画面', 30000);
  const FIXED = 'Fixed#123';

  stepLog('记住密码：Electron 被控端设固定密码；Rust 控制端输入固定密码（默认勾「记住密码」）→ 加密保存');
  await A.main.evaluate(async (pw) => {
    await window.ppdesk.setVerifyMode('both');
    await window.ppdesk.setFixedPassword(pw);
  }, FIXED);
  assert(savedPw() === '', '之前用临时码连接（勾着记住）不应保存密码');
  await connect();
  await codeBox();
  assert(await rsEval('viewer', `return document.getElementById('remember-pw').checked;`), '「记住密码」默认勾选');
  await submit(FIXED);
  await gotVideo();
  await waitFor(() => savedPw().startsWith('fake:'), 'config.json 里有加密后的 savedPw', 5000);
  assert(!fs.readFileSync(path.join(RS_DATA, 'config.json'), 'utf8').includes(FIXED), '密码不明文落盘');
  assert(!rsLog().includes(FIXED), '密码不进日志');
  const dev1 = (await rsEval('main', `return await window.ppdesk.getDevices();`)).find((d) => d.id === A.id);
  assert(dev1 && dev1.savedPassword === true && !('savedPw' in dev1), '主界面只拿到 savedPassword=true：' + JSON.stringify(dev1));
  await disconnect();

  stepLog('再次连接：不弹验证框，用保存的密码自动认证并出画面');
  await connect();
  await gotVideo();
  assert(/使用保存的密码自动认证/.test(rsLog()), '日志应记「使用保存的密码自动认证」');
  assert(!(await rsEval('viewer', `return document.getElementById('code-input').offsetParent !== null;`)), '不应弹验证框');
  await disconnect();

  stepLog('对方改了固定密码：自动认证失败 → 清除保存的密码，弹验证框提示「保存的密码已失效」；手动输入新密码后再次保存');
  await A.main.evaluate(async () => { await window.ppdesk.setFixedPassword('New#4567'); });
  await connect();
  const inval = await rsWait('viewer', `/保存的密码已失效/.test(document.getElementById('auth-error').textContent || '') && document.getElementById('auth-error').textContent.trim()`, '提示「保存的密码已失效」', 20000);
  log('  ' + inval);
  await waitFor(() => savedPw() === '', '失效的密码已从 config.json 清除', 5000);
  await codeBox();
  await submit('New#4567');
  await gotVideo();
  await waitFor(() => savedPw().startsWith('fake:'), '新密码已保存', 5000);
  await disconnect();

  stepLog('主界面「清除保存的密码」');
  assert((await rsEval('main', `return await window.ppdesk.clearDevicePassword(${JSON.stringify(A.id)});`)) === true, 'clearDevicePassword 返回 true');
  await waitFor(() => savedPw() === '', 'config.json 的 savedPw 已清除', 5000);
  const dev2 = (await rsEval('main', `return await window.ppdesk.getDevices();`)).find((d) => d.id === A.id);
  assert(dev2 && dev2.savedPassword === false, '清除后 savedPassword=false');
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
} catch (e) {
  failed = e;
  // 排查用：控制端统计栏、阶段，以及 Rust 日志里的连接 / ICE 记录
  try {
    const d = await rsEval(
      'viewer',
      `const p = document.getElementById('st-path'); return { phase: document.body.className, stats: document.getElementById('tb-stats')?.textContent, pathTitle: p && p.title };`,
      3000
    );
    console.log('控制端界面：' + JSON.stringify(d));
  } catch (e2) {
    console.log('读控制端界面失败：' + e2.message);
  }
  try {
    const lines = fs.readFileSync(path.join(RS_DATA, 'logs', 'ppdesk.log'), 'utf8').split('\n');
    console.log('Rust 控制端日志（连接相关）：\n  ' + lines.filter((l) => /ICE|connectionState|viewer|首帧|ERROR|WARN/.test(l)).slice(-40).join('\n  '));
  } catch (_) {
    /* ignore */
  }
}
for (const fn of cleanups.reverse()) {
  try {
    await fn();
  } catch (_) {
    /* ignore */
  }
}
if (rustProc) await waitFor(() => rustProc.exitCode !== null || rustProc.signalCode !== null, 'Rust 进程退出', 5000).catch(() => {});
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
