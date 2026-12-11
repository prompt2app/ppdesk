// 中转名额已满（MAX_RELAY_SESSIONS）的端到端测试：本地信令服务器（中转上限 1）+ Rust 被控端（测试画面）+ Rust 控制端（只走中转）。
//   1. 中转没满：控制端只走中转、本地没有 TURN → 连不上，提示「无法建立点对点连接」（对照）
//   2. 先用两个 WebSocket 假设备占住唯一的中转名额（session-relay on:true）→ 控制端收到 relay-full，
//      连不上时提示「免费服务器使用人数已满」
// 运行：node desktop/tests/relay-full.mjs --server-dir <含 MAX_RELAY_SESSIONS 的 server 目录>
//   （控制端用 target/rel-devflags/release/ppdesk，需 dev-flags 构建）。只停自己启动的进程（按 PID）。
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith('--') ? a.concat([[v.slice(2), all[i + 1] && !all[i + 1].startsWith('--') ? all[i + 1] : '1']]) : a), []));
const SERVER_DIR = path.resolve(args['server-dir'] || path.join(DESKTOP, '..', 'server'));
const EXE = args.exe || path.join(DESKTOP, 'target/rel-devflags/release/ppdesk');
const PORT = Number(process.env.E2E_PORT || 8878);
const URL = `ws://127.0.0.1:${PORT}`;
const DATA = path.join(os.tmpdir(), 'ppdesk-relay-full');

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);
const procs = [];
const results = [];
function check(name, ok, detail) {
  results.push(ok);
  log(`${ok ? '✓' : '✗'} ${name}${detail ? '：' + detail : ''}`);
}

async function waitFor(fn, desc, timeout = 15000, interval = 150) {
  const end = Date.now() + timeout;
  let last;
  while (Date.now() < end) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      last = e;
    }
    await sleep(interval);
  }
  throw new Error(`等待超时：${desc}${last ? '（' + last.message + '）' : ''}`);
}
const readLines = (f) => (fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => { try { return JSON.parse(l); } catch (_) { return null; } }) : []);
const readJson = (f) => { try { return JSON.parse(fs.readFileSync(f, 'utf8')); } catch (_) { return null; } };

class Inst {
  constructor(name, env) {
    this.name = name;
    this.dir = path.join(DATA, name);
    this.e2e = path.join(this.dir, 'e2e');
    this.env = env;
    this.cmdId = 0;
  }
  async start(config) {
    fs.rmSync(this.dir, { recursive: true, force: true });
    fs.mkdirSync(path.join(this.dir, 'ud'), { recursive: true });
    fs.mkdirSync(this.e2e, { recursive: true });
    fs.writeFileSync(path.join(this.dir, 'ud', 'config.json'), JSON.stringify(config));
    const env = { ...process.env, PPDESK_SERVER: URL, PPDESK_USER_DATA: path.join(this.dir, 'ud'), PPDESK_E2E_DIR: this.e2e, PPDESK_LOG_STDERR: '1', ...this.env };
    this.proc = spawn(EXE, ['--hidden'], { env, stdio: ['ignore', 'ignore', fs.openSync(path.join(this.dir, 'stderr.log'), 'w')] });
    procs.push(this.proc);
    return waitFor(() => { const s = readJson(path.join(this.e2e, 'state.json')); return s && s.online && s.deviceId && s; }, `${this.name} 上线`, 30000);
  }
  state() { return readJson(path.join(this.e2e, 'state.json')); }
  async ev(win, js, timeout = 10000) {
    const id = ++this.cmdId;
    fs.appendFileSync(path.join(this.e2e, 'cmd.jsonl'), JSON.stringify({ id, window: win, js, focus: false }) + '\n');
    const r = await waitFor(() => readLines(path.join(this.e2e, 'result.jsonl')).find((x) => x && x.id === id), `${this.name} 命令 #${id}`, timeout, 30);
    if (!r.ok) throw new Error(`${this.name} 命令 #${id} 失败：${r.error}`);
    return r.value;
  }
  waitEval(win, expr, desc, timeout = 15000) {
    return waitFor(async () => { try { return await this.ev(win, `return (${expr});`, 3000); } catch (e) { if (/窗口不存在/.test(e.message)) return null; throw e; } }, desc, timeout, 200);
  }
}

/** 一个注册过的假设备（WebSocket） */
async function fakeDevice() {
  const ws = new WebSocket(URL);
  const inbox = [];
  ws.onmessage = (e) => inbox.push(JSON.parse(e.data));
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  ws.send(JSON.stringify({ type: 'register', name: 'fake', platform: 'mac', version: '0.2.7' }));
  const reg = await waitFor(() => inbox.find((m) => m.type === 'registered'), '假设备注册');
  return { ws, inbox, id: reg.deviceId, send: (o) => ws.send(JSON.stringify(o)) };
}

async function health() {
  const r = await fetch(`http://127.0.0.1:${PORT}/health`);
  return r.json();
}

/** 控制端连被控端，等结束页，返回结束标题和说明 */
async function connectOnce(ctl, host) {
  const hs = host.state();
  await ctl.waitEval('main', `document.getElementById('partner-id')`, '主界面就绪', 20000);
  await ctl.ev('main', `const i = document.getElementById('partner-id'); i.value = ${JSON.stringify(hs.deviceId)}; i.dispatchEvent(new Event('input', { bubbles: true })); document.getElementById('btn-connect').click();`);
  await ctl.waitEval('viewer', `document.getElementById('code-input') && document.getElementById('code-input').offsetParent !== null`, '验证码输入框', 20000);
  await ctl.ev('viewer', `const i = document.getElementById('code-input'); i.value = ${JSON.stringify(hs.tempCode)}; i.dispatchEvent(new Event('input', { bubbles: true })); await new Promise((r) => setTimeout(r, 50)); document.getElementById('code-submit').click();`);
  await ctl.waitEval('viewer', `/state-ended/.test(document.body.className)`, '连接结束页', 60000);
  return ctl.ev('viewer', `return { title: document.getElementById('ended-title').textContent, reason: document.getElementById('ended-reason').textContent };`);
}

async function main() {
  fs.rmSync(DATA, { recursive: true, force: true });
  fs.mkdirSync(DATA, { recursive: true });
  const srv = spawn(process.execPath, [path.join(SERVER_DIR, 'index.js')], {
    env: { ...process.env, PORT: String(PORT), HOST: '127.0.0.1', DATA_FILE: path.join(DATA, 'devices.json'), MAX_RELAY_SESSIONS: '1' },
    stdio: ['ignore', fs.openSync(path.join(DATA, 'server.log'), 'w'), fs.openSync(path.join(DATA, 'server.err'), 'w')],
  });
  procs.push(srv);
  await waitFor(() => health().then((h) => h.ok), '信令服务器启动');

  const host = new Inst('host', { PPDESK_AUTO_ACCEPT: '1', PPDESK_FAKE_SCREEN: '1', PPDESK_FAKE_INPUT: '1' });
  const ctl = new Inst('ctl', { PPDESK_RELAY_ONLY: '1' });
  await host.start({ allowRemote: true, verifyMode: 'temp' });
  await ctl.start({ allowRemote: false });
  log('被控端', host.state().deviceId, '控制端', ctl.state().deviceId);

  // 1. 中转没满（对照）
  let r = await connectOnce(ctl, host);
  check('中转没满、只走中转又没有 TURN：提示无法建立点对点连接', /无法建立点对点连接/.test(r.title), r.title);

  // 2. 占满中转名额
  const fa = await fakeDevice();
  const fb = await fakeDevice();
  fa.send({ type: 'connect', targetId: fb.id, connId: 'fake-relay-1' });
  await waitFor(() => fb.inbox.find((m) => m.type === 'incoming'), '假会话建立');
  fb.send({ type: 'session-relay', connId: 'fake-relay-1', on: true });
  await waitFor(() => health().then((h) => h.relaySessions === 1), '服务器统计到 1 个中转会话');
  log('中转名额已占满', JSON.stringify(await health()));

  await ctl.ev('viewer', 'window.close(); return 1;').catch(() => {});
  await sleep(1500);
  r = await connectOnce(ctl, host);
  check('中转已满：提示免费服务器使用人数已满', /使用人数已满/.test(r.title), `${r.title}｜${r.reason.split('\n')[0]}`);
  const ctlLog = fs.readFileSync(path.join(ctl.dir, 'ud', 'logs', 'ppdesk.log'), 'utf8');
  check('控制端日志：收到中转已满、只试直连', /中转名额已满/.test(ctlLog));
  const hostLog = fs.readFileSync(path.join(host.dir, 'ud', 'logs', 'ppdesk.log'), 'utf8');
  const lastIce = (ctlLog.match(/ICE 服务器 [^\n]*/g) || []).pop() || '';
  check('控制端这次没有 TURN', lastIce && !/turn/.test(lastIce), lastIce);
  check('被控端会话已启动', /被控会话已建立/.test(hostLog));
}

main()
  .catch((e) => { log('出错：', e.message); results.push(false); })
  .finally(() => {
    for (const p of procs) if (p.exitCode === null) p.kill('SIGTERM');
    const fail = results.filter((x) => !x).length;
    log(fail ? `失败 ${fail} 项` : '全部通过', `（日志 ${DATA}）`);
    process.exit(fail ? 1 : 0);
  });
