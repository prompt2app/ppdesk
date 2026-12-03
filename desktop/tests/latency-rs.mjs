// Rust 控制端「鼠标事件 → 画面变化」延迟对比（M3 验收，SPEC-RS §17）：同一把尺子测 WebView 播放与原生播放。
//
// 尺子（与 Electron 版 test/latency 相同）：被控端屏幕左上角有一块探针（0..320 × 0..240 像素），
// 鼠标在左半边时为黑、右半边时为白；控制端页面里发一次 mousemove（左右交替，每次都跨半屏），
// 记下发出时刻，再看画面上探针中间那块 (140..180, 100..140) 第一次变成目标颜色的时刻：
//   - WebView 播放：<video> 的 requestVideoFrameCallback 里用 canvas 读这块，时刻取 expectedDisplayTime（没有时取回调时刻）；
//   - 原生播放：Rust 管线的测量钩子（native_lat probe）每个解码帧读同一块的平均亮度，时刻取真实上屏时刻（Metal presentedHandler / DWM）。
// 两边的「发出」都是页面里同一个 window mousemove 事件（viewer.js 同一套代码发出 mm），所以差别只在收流、解码、显示这一段。
//
// 本机模式（默认）：本地信令服务器 + Rust 被控端（测试画面 PPDESK_FAKE_SCREEN_MODE=probe、假输入）+ Rust 控制端；
//   测试画面另有时间条码，可把延迟拆成「事件 → 被控端抓到」与「抓屏 → 上屏」。
// 跨公网模式（--ssh gwin）：经正式服务器连 gwin 上的被控端（安装版 Electron；--dev-host 用开发版；--rs-host 用 gwin 上的 Rust 版），
//   gwin 桌面上跑 test/latency/probe.ps1 探针窗口。
//
// 用法：
//   node desktop/tests/latency-rs.mjs [--modes webview,native] [--n 60] [--quality balanced] [--label 本机]
//   node desktop/tests/latency-rs.mjs --ssh gwin [--rs-host] [--modes webview,native] [--n 60]
// 选项：
//   --exe <path>    控制端程序（默认 target/rel-devflags/release/ppdesk，需 dev-flags 构建：
//                   CARGO_TARGET_DIR=target/rel-devflags cargo build --release -p ppdesk --features dev-flags）
//   --name <名字>   把控制端程序复制成这个名字再运行（进程名；例如 PP远程，让用户 Clash 里已有的 PROCESS-NAME 直连规则生效）
//   --out <file>    结果 JSON（默认 desktop/tests/results/<时间>-<label>.json）
// 端口：本机模式用 E2E_PORT（默认在 8877–8879 里找空闲的）。只停自己启动的进程（按 PID）。
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const ROOT = path.resolve(DESKTOP, '..');
const IS_WIN = process.platform === 'win32';

function parseArgs(argv) {
  const o = { modes: 'webview,native', n: 60, quality: 'balanced', label: '', warmup: 5, motion: 6 };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    if (a === '--modes') o.modes = next();
    else if (a === '--n') o.n = Number(next());
    else if (a === '--quality') o.quality = next();
    else if (a === '--label') o.label = next();
    else if (a === '--exe') o.exe = next();
    else if (a === '--name') o.name = next();
    else if (a === '--out') o.out = next();
    else if (a === '--ssh') o.ssh = next();
    else if (a === '--server') o.server = next();
    else if (a === '--dev-host') o.devHost = true;
    else if (a === '--rs-host') o.rsHost = true;
    else if (a === '--warmup') o.warmup = Number(next());
    else if (a === '--motion') o.motion = Number(next());
    else if (a === '--no-probe') o.noProbe = true;
    else { console.error('未知参数', a); process.exit(2); }
  }
  return o;
}
const opt = parseArgs(process.argv.slice(2));
const REMOTE = !!opt.ssh;
const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-lat-rs-'));
let EXE = opt.exe || path.join(DESKTOP, 'target', 'rel-devflags', 'release', IS_WIN ? 'ppdesk.exe' : 'ppdesk');

const cleanups = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const t0 = Date.now();
const log = (...a) => console.log(`[lat ${((Date.now() - t0) / 1000).toFixed(1).padStart(6)}s]`, ...a);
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
const readJson = (f) => JSON.parse(fs.readFileSync(f, 'utf8'));
const readLines = (f) => (fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []);
function pct(arr, p) {
  const s = [...arr].sort((a, b) => a - b);
  return s.length ? s[Math.min(s.length - 1, Math.ceil((s.length * p) / 100) - 1)] : NaN;
}
const r1 = (x) => (Number.isFinite(x) ? Math.round(x * 10) / 10 : null);

// ---------------------------------------------------------------- 信令服务器（本机模式）
async function freePort() {
  if (process.env.E2E_PORT) return Number(process.env.E2E_PORT);
  for (const p of [8877, 8878, 8879]) {
    try {
      execFileSync('lsof', ['-nP', `-iTCP:${p}`, '-sTCP:LISTEN'], { stdio: 'pipe' });
    } catch (_) {
      return p; // lsof 没找到监听者时退出码非 0
    }
  }
  throw new Error('8877–8879 都被占用');
}
async function startServer() {
  const port = await freePort();
  const proc = spawn(process.execPath, [path.join(ROOT, 'server', 'index.js')], {
    env: { ...process.env, PORT: String(port), HOST: '127.0.0.1', DATA_FILE: path.join(TMP, 'server', 'devices.json'), ICE_SERVERS: '[]' },
    stdio: ['ignore', 'ignore', 'pipe'],
  });
  cleanups.push(() => proc.exitCode === null && proc.kill('SIGTERM'));
  await waitFor(async () => (await fetch(`http://127.0.0.1:${port}/health`)).ok, '信令服务器 /health');
  log(`信令服务器 pid=${proc.pid} 端口 ${port}`);
  return `ws://127.0.0.1:${port}`;
}

// ---------------------------------------------------------------- Rust 进程
class RustApp {
  constructor(name, role, dataDir) {
    this.name = name;
    this.role = role;
    this.data = dataDir || path.join(TMP, name);
    this.e2e = path.join(TMP, name + '-e2e-' + Date.now());
    this.proc = null;
    this.cmdId = 0;
  }
  state() {
    try {
      return readJson(path.join(this.e2e, 'state.json'));
    } catch (_) {
      return null;
    }
  }
  async start(server, extraEnv = {}) {
    fs.mkdirSync(this.e2e, { recursive: true });
    fs.mkdirSync(this.data, { recursive: true });
    const cfgFile = path.join(this.data, 'config.json');
    const cfg = fs.existsSync(cfgFile) ? readJson(cfgFile) : {};
    Object.assign(cfg, this.role === 'host' ? { allowRemote: true, verifyMode: 'temp' } : { allowRemote: false });
    fs.writeFileSync(cfgFile, JSON.stringify(cfg, null, 2));
    const base = { PPDESK_SERVER: server, PPDESK_USER_DATA: this.data, PPDESK_E2E_DIR: this.e2e, PPDESK_LOG_STDERR: '1' };
    const roleEnv = this.role === 'host' ? { PPDESK_AUTO_ACCEPT: '1', PPDESK_FAKE_SCREEN: '1', PPDESK_FAKE_INPUT: '1', PPDESK_FAKE_SCREEN_MODE: 'probe' } : {};
    const env = { ...process.env, ...base, ...roleEnv, ...extraEnv };
    for (const k of Object.keys(env)) if (env[k] === undefined || env[k] === null) delete env[k];
    const proc = spawn(EXE, ['--hidden'], { env, stdio: ['ignore', 'ignore', 'pipe'] });
    this.stderr = [];
    proc.stderr.on('data', (d) => {
      for (const line of String(d).split('\n')) {
        if (process.env.E2E_VERBOSE && line.trim()) console.log(`  [${this.name}] ` + line);
        if (/ (ERROR|WARN) /.test(line)) this.stderr.push(line.slice(0, 300));
      }
    });
    this.proc = proc;
    this.cmdId = 0;
    cleanups.push(() => proc.exitCode === null && proc.kill('SIGTERM'));
    const st = await waitFor(() => {
      if (proc.exitCode !== null) throw new Error(`${this.name} 进程已退出 code=` + proc.exitCode);
      const s = this.state();
      return s && s.online && /^\d{9}$/.test(s.deviceId || '') ? s : null;
    }, `${this.name} 注册上线`, 30000);
    log(`${this.name} pid=${proc.pid} ID ${st.deviceId}`);
    return st;
  }
  async stop() {
    const p = this.proc;
    if (!p || p.exitCode !== null) return;
    p.kill('SIGTERM');
    await waitFor(() => p.exitCode !== null || p.signalCode !== null, `${this.name} 退出`, 8000).catch(() => p.kill('SIGKILL'));
  }
  async raw(cmd, timeout = 10000) {
    const id = ++this.cmdId;
    fs.appendFileSync(path.join(this.e2e, 'cmd.jsonl'), JSON.stringify({ id, ...cmd }) + '\n');
    const r = await waitFor(() => readLines(path.join(this.e2e, 'result.jsonl')).find((x) => x && x.id === id), `${this.name}#${id}`, timeout, 30);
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
}

// ---------------------------------------------------------------- CPU / 内存（控制端进程 + 它的 WebKit 子进程）
function webkitPids() {
  if (IS_WIN) return [];
  const out = execFileSync('ps', ['-axo', 'pid=,comm='], { encoding: 'utf8' });
  return out.split('\n').filter((l) => /com\.apple\.WebKit\./.test(l)).map((l) => Number(l.trim().split(/\s+/)[0]));
}
function cpuTimeSec(s) {
  // ps time=：[[dd-]hh:]mm:ss.ss
  const [d, rest] = s.includes('-') ? s.split('-') : [0, s];
  const parts = rest.split(':').map(Number);
  let sec = 0;
  for (const p of parts) sec = sec * 60 + p;
  return Number(d) * 86400 + sec;
}
/** Windows：控制端进程及其所有子孙进程（WebView2 的 msedgewebview2.exe）的 CPU 时间与工作集 */
function winSnapshot(rootPid) {
  const out = {};
  let list = [];
  try {
    const txt = execFileSync('powershell', ['-NoProfile', '-Command',
      'Get-CimInstance Win32_Process | select ProcessId,ParentProcessId,Name,KernelModeTime,UserModeTime,WorkingSetSize | ConvertTo-Json -Compress'], { encoding: 'utf8', maxBuffer: 32 << 20 });
    list = JSON.parse(txt);
  } catch (_) {
    return out;
  }
  const keep = new Set([rootPid]);
  for (let changed = true; changed;) {
    changed = false;
    for (const p of list) if (keep.has(p.ParentProcessId) && !keep.has(p.ProcessId)) { keep.add(p.ProcessId); changed = true; }
  }
  for (const p of list) {
    if (keep.has(p.ProcessId)) out[p.ProcessId] = { cpu: (Number(p.KernelModeTime) + Number(p.UserModeTime)) / 1e7, rssMB: Number(p.WorkingSetSize) / 1048576, comm: p.Name };
  }
  return out;
}
function procSnapshot(pids) {
  const out = {};
  if (IS_WIN) return pids.length ? winSnapshot(pids[0]) : out;
  if (!pids.length) return out;
  let txt = '';
  try {
    txt = execFileSync('ps', ['-o', 'pid=,time=,rss=,comm=', '-p', pids.join(',')], { encoding: 'utf8' });
  } catch (e) {
    txt = e.stdout || '';
  }
  for (const l of txt.split('\n').filter(Boolean)) {
    const m = l.trim().match(/^(\d+)\s+(\S+)\s+(\d+)\s+(.*)$/);
    if (m) out[m[1]] = { cpu: cpuTimeSec(m[2]), rssMB: Number(m[3]) / 1024, comm: path.basename(m[4]) };
  }
  return out;
}
function cpuMem(a, b, sec) {
  const per = {};
  let cpu = 0;
  let rss = 0;
  for (const pid of Object.keys(b)) {
    const d = b[pid].cpu - (a[pid] ? a[pid].cpu : 0);
    cpu += d;
    rss += b[pid].rssMB;
    const k = b[pid].comm.replace(/^com\.apple\.WebKit\./, 'WebKit.');
    per[k] = per[k] || { cpu: 0, rssMB: 0 };
    per[k].cpu += d / sec;
    per[k].rssMB += b[pid].rssMB;
  }
  for (const k of Object.keys(per)) {
    per[k].cpu = r1(per[k].cpu * 100);
    per[k].rssMB = r1(per[k].rssMB);
  }
  return { cpuPct: r1((cpu / sec) * 100), rssMB: r1(rss), per };
}

// ---------------------------------------------------------------- 页面里的测量代码
// 连接前注入：记下页面的 RTCPeerConnection（WebView 播放时取 getStats）
const HARNESS_PRE = `
if (!window.__rl) {
  window.__rl = { pcs: [], trial: null, frames: 0 };
  const P = window.RTCPeerConnection && window.RTCPeerConnection.prototype;
  if (P && !P.__rlWrapped) {
    const srd = P.setRemoteDescription;
    P.setRemoteDescription = function () { if (!window.__rl.pcs.includes(this)) window.__rl.pcs.push(this); return srd.apply(this, arguments); };
    P.__rlWrapped = true;
  }
}
return 'ok';`;

// 出画面后注入：rVFC 循环（WebView 播放）、试验函数、统计
function harnessMain(probe, barcode) {
  return `
const L = window.__rl;
L.probe = ${JSON.stringify(probe)};
L.barcode = ${barcode ? 'true' : 'false'};
L.native = document.documentElement.classList.contains('ppdesk-native');
const v = document.getElementById('video');
const cls = (lum) => (lum < 60 ? 'black' : lum > 195 ? 'white' : 'mid');
L.cls = cls;
const abs = (t) => performance.timeOrigin + t;
if (!L.native && !L.rvfc) {
  L.rvfc = true;
  const cv = document.createElement('canvas');
  cv.width = 1100; cv.height = 40;
  const g = cv.getContext('2d', { willReadFrequently: true });
  const onFrame = (now, md) => {
    L.frames++;
    L.lastMd = { pf: md.presentedFrames, edt: md.expectedDisplayTime, rt: md.receiveTime, ct: md.captureTime };
    const tr = L.trial;
    if (tr && !tr.hit && v.videoWidth) {
      const W = v.videoWidth, H = v.videoHeight;
      const [px, py, pw, ph] = L.probe;
      g.drawImage(v, px * W, py * H, Math.max(1, pw * W), Math.max(1, ph * H), 0, 0, 12, 12);
      const d = g.getImageData(0, 0, 12, 12).data;
      let s = 0;
      for (let i = 0; i < d.length; i += 4) s += 0.2126 * d[i] + 0.7152 * d[i + 1] + 0.0722 * d[i + 2];
      const lum = s / (d.length / 4);
      const tCb = abs(now);
      (tr.lums = tr.lums || []).push(Math.round(lum));
      if (cls(lum) === tr.expect && tCb > tr.tEvt) {
        const hit = { tDisp: md.expectedDisplayTime ? abs(md.expectedDisplayTime) : tCb, tCb, lum: Math.round(lum),
          recv: md.receiveTime ? abs(md.receiveTime) : null, capture: null };
        if (L.barcode) {
          // 测试画面顶部时间条码（被控端抓屏时刻）：16 + i*16 + 8, y 24；画面按 1280 宽缩放
          const k = W / 1280;
          g.drawImage(v, 0, 0, Math.min(W, 1040 * k), 40 * k, 0, 0, 1040, 40);
          const b = g.getImageData(0, 0, 1040, 40).data;
          let val = 0n;
          for (let i = 0; i < 64; i++) {
            const o = (24 * 1040 + 16 + i * 16 + 8) * 4;
            val = (val << 1n) | (0.2126 * b[o] + 0.7152 * b[o + 1] + 0.0722 * b[o + 2] > 128 ? 1n : 0n);
          }
          const c = Number(val);
          if (c > Date.now() - 60000 && c <= Date.now() + 1000) hit.capture = c;
        }
        tr.hit = hit;
      }
    }
    v.requestVideoFrameCallback(onFrame);
  };
  v.requestVideoFrameCallback(onFrame);
}
const inv = (c, a) => window.__TAURI__.core.invoke(c, a || {});
L.clientAt = (nx, ny) => {
  const r = v.getBoundingClientRect();
  const p = window.EDRtc && window.EDRtc.videoToElement ? window.EDRtc.videoToElement(nx, ny, r, v.videoWidth, v.videoHeight) : null;
  return p ? { x: r.left + p.left, y: r.top + p.top } : { x: r.left + r.width * nx, y: r.top + r.height * ny };
};
L.move = (nx, ny) => {
  const p = L.clientAt(nx, ny);
  window.dispatchEvent(new MouseEvent('mousemove', { clientX: p.x, clientY: p.y, bubbles: true, cancelable: true }));
};
L.run = async (o) => {
  const tr = { i: o.i, expect: o.expect, tEvt: 0, hit: null };
  if (L.native) await inv('native_lat', { on: true, probe: L.probe });
  const p = L.clientAt(o.nx, o.ny);
  L.trial = tr;
  tr.tEvt = abs(performance.now());
  window.dispatchEvent(new MouseEvent('mousemove', { clientX: p.x, clientY: p.y, bubbles: true, cancelable: true }));
  const end = performance.now() + o.timeout;
  while (performance.now() < end && !tr.hit) {
    await new Promise((r) => setTimeout(r, L.native ? 20 : 10));
    if (L.native) {
      const s = await inv('native_lat');
      const h = s.find((x) => x.probe != null && x.presented >= Math.floor(tr.tEvt) && cls(x.probe) === tr.expect);
      if (h) tr.hit = { tDisp: h.presented, recv: h.recv, decoded: h.decoded, capture: h.capture || null, lum: h.probe, est: !!h.est };
      else tr.dbg = { n: s.length, last: s.slice(-2) };
    }
  }
  L.trial = null;
  tr.vis = document.visibilityState + (document.hasFocus() ? '+focus' : '');
  if (!tr.hit) tr.raf = await new Promise((ok) => { requestAnimationFrame(() => ok(true)); setTimeout(() => ok(false), 300); });
  const t = (document.getElementById('st-rtt') || {}).textContent || '';
  tr.rttApp = parseInt(t, 10) || null;
  return tr;
};
L.stats = async () => {
  let list = [];
  if (L.native) list = await inv('native_stats');
  else {
    const pc = L.pcs[L.pcs.length - 1];
    if (pc) (await pc.getStats()).forEach((s) => list.push(s));
  }
  const inb = list.find((s) => s.type === 'inbound-rtp' && (s.kind || s.mediaType) === 'video') || {};
  const tr = list.find((s) => s.type === 'transport');
  let pair = tr && list.find((s) => s.id === tr.selectedCandidatePairId);
  if (!pair) pair = list.find((s) => s.type === 'candidate-pair' && (s.nominated || s.selected) && s.state === 'succeeded');
  const lc = pair && list.find((s) => s.id === pair.localCandidateId);
  const rc = pair && list.find((s) => s.id === pair.remoteCandidateId);
  return {
    at: Date.now(), rvfcFrames: L.frames,
    framesDecoded: inb.framesDecoded, framesRendered: inb.framesRendered, framesDropped: inb.framesDropped,
    freezeCount: inb.freezeCount, totalFreezesDuration: inb.totalFreezesDuration, totalDecodeTime: inb.totalDecodeTime,
    frameWidth: inb.frameWidth, frameHeight: inb.frameHeight, decoder: inb.decoderImplementation,
    packetsLost: inb.packetsLost, nackCount: inb.nackCount, pliCount: inb.pliCount, jitterBufferDelay: inb.jitterBufferDelay,
    jitterBufferEmittedCount: inb.jitterBufferEmittedCount, bytesReceived: inb.bytesReceived,
    native: inb.ppdeskNative ? { avgDecodeMs: inb.ppdeskNative.avgDecodeMs, avgPresentMs: inb.ppdeskNative.avgPresentMs, missing: inb.ppdeskNative.missing,
      recovered: inb.ppdeskNative.recovered, giveups: inb.ppdeskNative.giveups, rttMs: inb.ppdeskNative.rttMs, rttSource: inb.ppdeskNative.rttSource, codec: inb.ppdeskNative.codec, drawable: inb.ppdeskNative.drawable, viewport: inb.ppdeskNative.viewport, presentDiag: inb.ppdeskNative.presentDiag } : null,
    rttPair: pair && pair.currentRoundTripTime != null ? Math.round(pair.currentRoundTripTime * 1000) : null,
    path: lc ? (lc.candidateType || lc.candidate_type) + '/' + (rc ? (rc.candidateType || rc.candidate_type) : '?') + ' ' + (lc.protocol || '') : null,
    codec: (list.find((s) => s.type === 'codec' && s.id === inb.codecId) || {}).mimeType || null,
  };
};
return { native: L.native, size: v.videoWidth + 'x' + v.videoHeight };`;
}

// ---------------------------------------------------------------- gwin（跨公网）
let gwin = null;
async function remoteHost() {
  gwin = await import(path.join(ROOT, 'test', 'latency', 'gwin.mjs'));
  if (opt.devHost) gwin.useDevHost();
  if (opt.rsHost) return rsHostStart();
  for (let i = 0; ; i++) {
    const s = await gwin.activeSession(opt.ssh);
    if (!s.active) break;
    if (i === 0) log(`被控端正在被 ${s.peer} 连接（${s.since} 起），等它结束……`);
    if (i > 60) throw new Error('等了 30 分钟还在连接，放弃');
    await sleep(30000);
  }
  if (opt.devHost) log('启动开发版被控端', (await gwin.startDevHost(opt.ssh, '')).trim());
  const c = await gwin.readCode(opt.ssh);
  return { id: c.id, code: c.code, screen: [1920, 1080] };
}
// gwin 上的 Rust 被控端（%USERPROFILE%\\cc-m3\\lat：独立 userData、正式服务器；用完停掉）
const RS_DIR = '$env:USERPROFILE\\cc-m3\\lat';
async function rsHostStart() {
  const exe = '$env:USERPROFILE\\cc-m3\\ppdesk-rel.exe';
  const script = `
$d = "${RS_DIR}"; New-Item -ItemType Directory -Force -Path "$d\\ud","$d\\e2e" | Out-Null
Get-CimInstance Win32_Process -Filter "Name='ppdesk.exe'" | ? { $_.CommandLine -like '*cc-m3*' } | % { Stop-Process -Id $_.ProcessId -Force }
Remove-Item "$d\\e2e\\state.json" -ErrorAction SilentlyContinue
[IO.File]::WriteAllText("$d\\ud\\config.json", '{"allowRemote":true,"verifyMode":"temp"}', (New-Object Text.UTF8Encoding $false))
$cmd = "@echo off\`r\`nset PPDESK_USER_DATA=$d\\ud\`r\`nset PPDESK_E2E_DIR=$d\\e2e\`r\`nset PPDESK_SERVER=wss://desk.prompt2app.dev\`r\`nset PPDESK_AUTO_ACCEPT=1\`r\`nstart \`"\`" \`"${exe}\`" --hidden\`r\`n"
[IO.File]::WriteAllText("$d\\start.cmd", $cmd, (New-Object Text.UTF8Encoding $false))
$a = New-ScheduledTaskAction -Execute 'cmd.exe' -Argument "/c \`"$d\\start.cmd\`""
$p = New-ScheduledTaskPrincipal -UserId 'ppadmin' -LogonType Interactive
Register-ScheduledTask -TaskName 'pp-lat-rs' -Action $a -Principal $p -Force | Out-Null
Start-ScheduledTask -TaskName 'pp-lat-rs'
for ($i = 0; $i -lt 60; $i++) { Start-Sleep -Milliseconds 500; if (Test-Path "$d\\e2e\\state.json") { $s = Get-Content "$d\\e2e\\state.json" -Raw | ConvertFrom-Json; if ($s.online) { break } } }
Get-Content "$d\\e2e\\state.json" -Raw
`;
  const out = await gwin.ps(opt.ssh, script, 90000);
  const st = JSON.parse(out.trim().replace(/^﻿/, ''));
  if (!st.online) throw new Error('gwin 上的 Rust 被控端没有上线：' + out);
  log('gwin Rust 被控端', st.deviceId);
  return { id: st.deviceId, code: st.tempCode, screen: [1920, 1080] };
}
async function rsHostStop() {
  if (!opt.rsHost || !gwin) return;
  const out = await gwin.ps(opt.ssh, `Get-CimInstance Win32_Process -Filter "Name='ppdesk.exe'" | ? { $_.CommandLine -like '*cc-m3*' } | % { Stop-Process -Id $_.ProcessId -Force; 'stopped ' + $_.ProcessId }
Unregister-ScheduledTask -TaskName 'pp-lat-rs' -Confirm:$false -ErrorAction SilentlyContinue`);
  log('停 gwin Rust 被控端', out.trim());
}

/** mac 锁屏时窗口不上屏（Metal 的 presentedHandler、rAF、rVFC 都停），测不了：等解锁 */
function screenLocked() {
  if (process.platform !== 'darwin') return false;
  try {
    return /CGSSessionScreenIsLocked<\/key>\s*<true\/>/.test(execFileSync('ioreg', ['-n', 'Root', '-d1', '-a'], { encoding: 'utf8' }));
  } catch (_) {
    return false;
  }
}
async function waitUnlocked() {
  if (!screenLocked()) return;
  log('本机屏幕已锁定，等解锁……');
  const limit = Number(process.env.LAT_LOCK_WAIT_MIN || 240);
  await waitFor(() => !screenLocked(), '本机屏幕解锁', limit * 60000, 10000);
  log('已解锁');
  await sleep(3000);
}

// ---------------------------------------------------------------- 一种播放方式的一轮测量
async function runMode(mode, server, target) {
  await waitUnlocked();
  const viewerData = REMOTE ? path.join(os.tmpdir(), 'ppdesk-rs-lat-viewer') : path.join(TMP, 'ctl-' + mode);
  const C = new RustApp('ctl-' + mode, 'ctl', viewerData);
  const wk0 = new Set(webkitPids());
  await C.start(server, { PPDESK_VIEWER: mode === 'webview' ? 'webview' : undefined });
  const res = { mode, trials: [], errors: [] };
  try {
    await C.wait('main', `document.getElementById('self-id') && /\\d/.test(document.getElementById('self-id').textContent)`, '控制端主界面就绪', 20000);
    await C.eval('main', `
      const i = document.getElementById('partner-id');
      i.value = ${JSON.stringify(target.id)};
      i.dispatchEvent(new Event('input', { bubbles: true }));
      document.getElementById('btn-connect').click();`);
    await C.wait('viewer', `location.pathname.endsWith('/viewer/viewer.html') && document.readyState === 'complete'`, '打开控制端窗口');
    await C.eval('viewer', HARNESS_PRE);
    await C.wait('viewer', `document.getElementById('code-input').offsetParent !== null`, '验证码输入框出现');
    const tConnect = Date.now();
    await C.eval('viewer', `
      const i = document.getElementById('code-input');
      i.value = ${JSON.stringify(target.code)};
      i.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 50));
      document.getElementById('code-submit').click();`);
    await C.wait('viewer', `document.getElementById('video').videoWidth > 0 && /state-streaming/.test(document.body.className)`, '出画面', 60000);
    res.connectMs = Date.now() - tConnect;
    // 窗口改小、置顶（不抢焦点）：用户在用电脑时测试窗口会被别的窗口盖住，Metal 不上屏、rAF 暂停
    await C.raw({ window: 'viewer', resize: [opt.winW || 960, opt.winH || 600] });
    // 先提到前台一次（WKWebView 在从未激活过的窗口里可能一直报 hidden），再浮到所有桌面 / 全屏应用之上，之后用户切走也保持可见
    await C.eval('viewer', 'return 1;', 5000, true);
    await C.raw({ window: 'viewer', onTop: true, position: [40, 60] });
    await sleep(500);
    // viewer.js 用 requestAnimationFrame 发鼠标移动；窗口不可见（被全屏应用 / 其它桌面挡住）时 rAF 不触发，测不了
    const vis = await C.eval('viewer', `return await new Promise((ok) => { let done = false; requestAnimationFrame(() => { done = true; ok({ raf: true, vis: document.visibilityState }); }); setTimeout(() => { if (!done) ok({ raf: false, vis: document.visibilityState, focus: document.hasFocus() }); }, 2000); });`);
    if (!vis.raf) throw new Error('控制端窗口不可见（requestAnimationFrame 不触发）：' + JSON.stringify(vis));
    const [sw, sh] = target.screen;
    const probe = [140 / sw, 100 / sh, 40 / sw, 40 / sh];
    const info = await C.eval('viewer', harnessMain(probe, !REMOTE));
    log(`[${mode}] 出画面 ${info.size}（${res.connectMs}ms），页面模式 ${info.native ? '原生' : 'WebView'}`);
    if ((mode === 'native') !== info.native) throw new Error(`模式不对：要 ${mode}，实际 ${info.native ? 'native' : 'webview'}`);
    if (opt.quality) {
      await C.eval('viewer', `const b = document.querySelector('[data-quality="${opt.quality}"]'); if (b) b.click();`);
    }
    const wk = webkitPids().filter((p) => !wk0.has(p));
    const pids = [C.proc.pid, ...wk];
    await C.eval('viewer', `window.__rl.move(0.3, 0.55);`);
    await sleep(opt.warmup * 1000);

    // 1) 鼠标事件 → 画面变化：左右交替，每次都跨半屏
    const s0 = await C.eval('viewer', 'return await window.__rl.stats();');
    const p0 = procSnapshot(pids);
    const tA = Date.now();
    for (let i = 0; i < opt.n; i++) {
      const right = i % 2 === 0;
      const tr = await C.eval('viewer', `return await window.__rl.run(${JSON.stringify({ i, nx: right ? 0.7 : 0.3, ny: 0.55, expect: right ? 'white' : 'black', timeout: 2500 })});`, 10000);
      res.trials.push(tr);
      if ((i + 1) % 20 === 0) {
        const ok = res.trials.filter((t) => t.hit).map((t) => t.hit.tDisp - t.tEvt);
        log(`[${mode}] ${i + 1}/${opt.n}：p50 ${r1(pct(ok, 50))}ms（命中 ${ok.length}）`);
      }
      await sleep(150 + Math.random() * 350); // 打散与抓屏周期的相位
    }
    const tB = Date.now();
    const s1 = await C.eval('viewer', 'return await window.__rl.stats();');
    const p1 = procSnapshot(pids);
    res.statsTrials = { s0, s1 };
    res.resTrials = cpuMem(p0, p1, (tB - tA) / 1000);

    // 2) 连续移动（每 16ms 一次，来回划过半屏）：帧率、卡顿、CPU
    const s2 = await C.eval('viewer', 'return await window.__rl.stats();');
    const p2 = procSnapshot(pids);
    const tC = Date.now();
    await C.eval('viewer', `
      const end = performance.now() + ${opt.motion * 1000};
      let k = 0;
      while (performance.now() < end) {
        const ph = (k++ % 120) / 120;
        window.__rl.move(0.15 + 0.7 * (ph < 0.5 ? ph * 2 : 2 - ph * 2), 0.5 + 0.2 * Math.sin(k / 9));
        await new Promise((r) => setTimeout(r, 16));
      }
      return k;`, opt.motion * 1000 + 15000);
    const tD = Date.now();
    const s3 = await C.eval('viewer', 'return await window.__rl.stats();');
    const p3 = procSnapshot(pids);
    res.statsMotion = { s0: s2, s1: s3 };
    res.resMotion = cpuMem(p2, p3, (tD - tC) / 1000);
    res.motionSec = (tD - tC) / 1000;
    res.trialSec = (tB - tA) / 1000;
    res.pids = { viewer: C.proc.pid, webkit: wk };
    if (screenLocked()) res.errors.push('测量期间本机屏幕被锁定，结果无效');
    await C.eval('viewer', `document.getElementById('btn-disconnect').click();`).catch(() => {});
    await sleep(1500);
  } catch (e) {
    res.errors.push(String(e.message || e));
    log(`[${mode}] 出错：${e.message}`);
  } finally {
    res.viewerWarn = (C.stderr || []).slice(-20);
    await C.stop();
  }
  res.summary = summarizeMode(res);
  return res;
}

function summarizeMode(r) {
  // 不到 5ms 就「变色」= 事件前画面已是目标颜色（上一轮没变过去），不算
  const hits = r.trials.filter((t) => t.hit && t.hit.tDisp - t.tEvt >= 5);
  const out0 = { invalid: r.trials.filter((t) => t.hit && t.hit.tDisp - t.tEvt < 5).length };
  const lat = hits.map((t) => t.hit.tDisp - t.tEvt);
  const out = { mode: r.mode, n: r.trials.length, hits: hits.length, ...out0, connectMs: r.connectMs };
  out.p50 = r1(pct(lat, 50));
  out.p90 = r1(pct(lat, 90));
  out.max = r1(Math.max(...lat));
  out.mean = r1(lat.reduce((a, b) => a + b, 0) / (lat.length || 1));
  // 原生：上屏时刻是估计值（机器不报告上屏时刻，用命令缓冲完成 / 可等待对象置位，偏早）的样本单独统计，不混进主数字
  const est = hits.filter((t) => t.hit.est);
  if (est.length) {
    out.estimated = est.length;
    const real = hits.filter((t) => !t.hit.est).map((t) => t.hit.tDisp - t.tEvt);
    out.p50Real = real.length ? r1(pct(real, 50)) : null;
    out.p50Est = r1(pct(est.map((t) => t.hit.tDisp - t.tEvt), 50));
  }
  const cap = hits.filter((t) => t.hit.capture);
  if (cap.length) {
    out.inputP50 = r1(pct(cap.map((t) => t.hit.capture - t.tEvt), 50)); // 事件 → 被控端抓到（含等下一次抓屏）
    out.videoP50 = r1(pct(cap.map((t) => t.hit.tDisp - t.hit.capture), 50)); // 抓屏 → 上屏
    out.videoP90 = r1(pct(cap.map((t) => t.hit.tDisp - t.hit.capture), 90));
  }
  const rtts = r.trials.map((t) => t.rttApp).filter((x) => x != null);
  out.rttApp = rtts.length ? { p50: pct(rtts, 50), min: Math.min(...rtts), max: Math.max(...rtts) } : null;
  const fr = (st, sec) => {
    if (!st || !st.s0 || !st.s1) return null;
    const a = st.s0;
    const b = st.s1;
    const rendered = r.mode === 'native' ? b.framesRendered - a.framesRendered : b.rvfcFrames - a.rvfcFrames;
    return {
      fps: r1(rendered / sec),
      decodedFps: r1((b.framesDecoded - a.framesDecoded) / sec),
      freezes: (b.freezeCount || 0) - (a.freezeCount || 0),
      freezeMs: r1(((b.totalFreezesDuration || 0) - (a.totalFreezesDuration || 0)) * 1000),
      dropped: (b.framesDropped || 0) - (a.framesDropped || 0),
      decodeMs: b.framesDecoded > a.framesDecoded ? r1((((b.totalDecodeTime || 0) - (a.totalDecodeTime || 0)) * 1000) / (b.framesDecoded - a.framesDecoded)) : null,
      jbMs: b.jitterBufferEmittedCount > a.jitterBufferEmittedCount
        ? r1((((b.jitterBufferDelay || 0) - (a.jitterBufferDelay || 0)) * 1000) / (b.jitterBufferEmittedCount - a.jitterBufferEmittedCount)) : null,
      lost: (b.packetsLost || 0) - (a.packetsLost || 0),
      kbps: r1((((b.bytesReceived || 0) - (a.bytesReceived || 0)) * 8) / sec / 1000),
      size: `${b.frameWidth}x${b.frameHeight}`,
      decoder: b.decoder,
      codec: b.codec || (b.native && b.native.codec),
      rttPair: b.rttPair,
      rttNative: b.native ? b.native.rttMs : null,
      rttSource: b.native ? b.native.rttSource : null,
      path: b.path,
    };
  };
  out.trialsStats = fr(r.statsTrials, r.trialSec);
  out.motion = fr(r.statsMotion, r.motionSec);
  out.resTrials = r.resTrials;
  out.resMotion = r.resMotion;
  out.errors = r.errors;
  return out;
}

// ---------------------------------------------------------------- 主流程
async function main() {
  if (!fs.existsSync(EXE)) throw new Error('找不到控制端程序 ' + EXE + '（先 CARGO_TARGET_DIR=target/rel-devflags cargo build --release -p ppdesk --features dev-flags）');
  if (opt.name) {
    const dir = path.join(TMP, 'bin');
    fs.mkdirSync(dir, { recursive: true });
    const p = path.join(dir, opt.name + (IS_WIN ? '.exe' : ''));
    fs.copyFileSync(EXE, p);
    fs.chmodSync(p, 0o755);
    EXE = p;
    log('控制端程序复制为', p);
  }
  const result = { label: opt.label, remote: opt.ssh || null, hostKind: REMOTE ? (opt.rsHost ? 'rust' : opt.devHost ? 'electron-dev' : 'electron-installed') : 'rust-local-fake',
    startedAt: new Date().toISOString(), exe: EXE, n: opt.n, quality: opt.quality, modes: [] };
  let server;
  let target;
  let H = null;
  let probeLog = '';
  try {
    if (REMOTE) {
      server = opt.server || 'wss://desk.prompt2app.dev';
      target = await remoteHost();
      if (!opt.noProbe) {
        await gwin.startProbe(opt.ssh, path.join(ROOT, 'test', 'latency', 'probe.ps1'), { minutes: 40 });
        log('gwin 探针已启动');
      }
    } else {
      server = await startServer();
      H = new RustApp('host', 'host');
      const hs = await H.start(server);
      target = { id: hs.deviceId, code: hs.tempCode, screen: [1280, 720] };
    }
    for (const mode of opt.modes.split(',').map((s) => s.trim()).filter(Boolean)) {
      if (REMOTE && !opt.rsHost) {
        // 安装版每次会话后可能换临时码
        const c = await gwin.readCode(opt.ssh);
        target.code = c.code;
      }
      if (H) target.code = H.state().tempCode;
      const r = await runMode(mode, server, target);
      result.modes.push(r);
      const s = r.summary;
      log(`[${mode}] 结果：p50 ${s.p50} / p90 ${s.p90} / max ${s.max}ms（${s.hits}/${s.n}），RTT ${JSON.stringify(s.rttApp)}`);
      await sleep(2000);
    }
  } finally {
    if (REMOTE && !opt.noProbe && gwin) {
      probeLog = await gwin.stopProbe(opt.ssh).catch((e) => { log('停探针失败', e.message); return ''; });
      log('gwin 探针已关闭');
    }
    if (REMOTE) await rsHostStop().catch((e) => log('停 Rust 被控端失败', e.message));
    if (REMOTE && opt.devHost && gwin) log('停开发版被控端', (await gwin.stopDevHost(opt.ssh).catch((e) => e.message)).trim());
    if (H) await H.stop();
    for (const c of cleanups.reverse()) {
      try { c(); } catch (_) { /* ignore */ }
    }
  }
  if (probeLog) result.probeEvents = gwin.parseProbeLog(probeLog).length;
  const out = opt.out || path.join(DESKTOP, 'tests', 'results', `${new Date().toISOString().replace(/[:.]/g, '-')}${opt.label ? '-' + opt.label : ''}.json`);
  fs.mkdirSync(path.dirname(out), { recursive: true });
  fs.writeFileSync(out, JSON.stringify(result, null, 1));
  console.log('\n==== 汇总 ====');
  for (const m of result.modes) console.log(JSON.stringify(m.summary, null, 1));
  log('结果已写入', out);
  if (process.env.GITHUB_STEP_SUMMARY) {
    const rows = result.modes.map((m) => {
      const s = m.summary;
      const t = s.trialsStats || {};
      const mo = s.motion || {};
      const res = s.resMotion || {};
      return `| ${m.mode} | ${s.hits}/${s.n} | ${s.p50} | ${s.p90} | ${s.max} | ${s.inputP50 ?? '-'} / ${s.videoP50 ?? '-'} | ${mo.fps ?? '-'} | ${(t.freezes ?? 0) + (mo.freezes ?? 0)} | ${res.cpuPct ?? '-'}% / ${res.rssMB ?? '-'}MB | ${t.size || ''} ${t.codec || ''} ${t.decoder || ''} | ${s.rttApp ? s.rttApp.p50 : '-'} |`;
    });
    fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, [
      `### 鼠标事件 → 画面变化（${result.label || process.platform}，${result.hostKind}）`, '',
      '| 播放 | 命中 | p50 ms | p90 ms | max ms | 事件→抓到 / 抓屏→上屏 p50 | 连续移动 fps | 卡顿 | CPU / 内存 | 画面 | RTT |',
      '|---|---|---|---|---|---|---|---|---|---|---|', ...rows, ''].join('\n'));
  }
  // Windows 上 WebView2 子进程退出稍晚，临时目录可能还被占用：重试，仍删不掉只提示（不影响测量结果）
  if (!process.env.LAT_KEEP) {
    try {
      fs.rmSync(TMP, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 });
    } catch (e) {
      console.warn(`临时目录没删掉（${e.code}）：${TMP}`);
    }
  }
  else log("临时目录保留", TMP);
  const bad = result.modes.filter((m) => m.errors.length || m.summary.hits < m.summary.n * 0.8);
  if (bad.length) {
    console.error('测量不完整：' + bad.map((m) => `${m.mode} 命中 ${m.summary.hits}/${m.summary.n} ${m.errors.join('；')}`).join('；'));
    process.exitCode = 1;
  }
}

main().catch((e) => {
  console.error(e);
  for (const c of cleanups.reverse()) {
    try { c(); } catch (_) { /* ignore */ }
  }
  process.exit(1);
});
