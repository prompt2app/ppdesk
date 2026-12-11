// 观看端新工具栏 + 被控端新提示条的界面验收：
//   1) Mac 控制端连上 win188 出画面（新工具栏）
//   2) 等 5 秒（提示条 intro 结束缩成小标签），wininfo ov 找小标签位置 → 应为屏幕底部正中
//   3) 截 win188 桌面 + Mac 控制端窗口区域
//   4) 远程点一下小标签 → 展开成完整条（rect 变宽），再截两张
// 用法：node desktop/tests/ui-check.mjs --id <win188 设备 ID> [--exe <dev-flags ppdesk>] [--out <截图目录>]
// 密码不传参：自动从 win188 的 dev 配置里读（fixedPassword 明文档），不打印。
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith("--") ? a.concat([[v.slice(2), all[i + 1] && !all[i + 1].startsWith("--") ? all[i + 1] : "1"]]) : a), []));
const EXE = args.exe || path.join(DESKTOP, 'target/rel-devflags/release/ppdesk');
const SERVER = args.server || 'wss://desk.prompt2app.dev';
const TARGET = { id: args.id };
const W188 = args.helper || path.join(DESKTOP, 'tests/win188/run.sh');
const DATA = path.join(os.tmpdir(), 'ppdesk-ui-check');
const E2E = path.join(DATA, 'e2e');
const OUT = args.out || path.join(DESKTOP, 'tests/screenshots');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);
let proc = null;
let cmdId = 0;

const readLines = (f) => (fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => { try { return JSON.parse(l); } catch (_) { return null; } }) : []);
async function waitFor(fn, desc, timeout = 15000, interval = 150) {
  const end = Date.now() + timeout;
  let last;
  while (Date.now() < end) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      last = e;
      if (/进程已退出/.test(e.message)) throw e;
    }
    await sleep(interval);
  }
  throw new Error(`等待超时：${desc}${last ? '（' + last.message + '）' : ''}`);
}
async function raw(cmd, timeout = 10000) {
  const id = ++cmdId;
  fs.appendFileSync(path.join(E2E, 'cmd.jsonl'), JSON.stringify({ id, ...cmd }) + '\n');
  const r = await waitFor(() => readLines(path.join(E2E, 'result.jsonl')).find((x) => x && x.id === id), `命令 #${id}`, timeout, 30);
  if (!r.ok) throw new Error(`命令 #${id} 失败：${r.error}`);
  return r.value;
}
const ev = (win, js, timeout, focus = false) => raw({ window: win, js, focus }, timeout);

function hostWin(action = 'info') {
  const out = execFileSync(W188, [action], { encoding: 'utf8', timeout: 90000 }).trim();
  return JSON.parse(out);
}
function hostShot(name) {
  hostWin('shot');
  execFileSync('scp', ['-q', 'win188:C:/Users/Administrator/Downloads/wininfo.png', path.join(OUT, name)], { timeout: 60000 });
  log('被控端截图', path.join(OUT, name));
}
function macShot(name) {
  // 全屏截图（控制端窗口在用户屏幕上；onTop 在 webview 模式会卡主线程，不做定位）
  execFileSync('screencapture', ['-x', path.join(OUT, name)]);
  log('控制端截图', path.join(OUT, name));
}

async function main() {
  if (!TARGET.id) throw new Error('需要 --id');
  // 密码从 win188 的 dev 配置读（不打印）：正式版固定密码是 DPAPI 密文，用不上，改用当前临时码
  const cfg = execFileSync('ssh', ['win188', 'type C:\\Users\\Administrator\\AppData\\Roaming\\dev.prompt2app.ppdesk.rs\\config.json 2>nul'], { encoding: 'utf8', timeout: 30000 });
  let m = cfg.match(/"fixedPassword":\s*"plain:([A-Za-z0-9+/=]+)"/);
  let code = m ? Buffer.from(m[1], 'base64').toString('utf8').trim() : '';
  if (!code) {
    m = cfg.match(/"tempCode":\s*"([A-Z0-9]+)"/);
    if (!m) throw new Error('win188 配置里没有可用密码');
    code = m[1];
  }
  fs.rmSync(E2E, { recursive: true, force: true });
  fs.mkdirSync(E2E, { recursive: true });
  fs.mkdirSync(path.join(DATA, 'ud'), { recursive: true });
  fs.writeFileSync(path.join(DATA, 'ud', 'config.json'), JSON.stringify({ allowRemote: false }));
  // PPDESK_VIEWER=webview：控制端用 WebView 播放（原生收流在用户机器上偶发崩溃，先绕开，见 feat/rust 后续修复）
  const env = { ...process.env, PPDESK_SERVER: SERVER, PPDESK_USER_DATA: path.join(DATA, 'ud'), PPDESK_E2E_DIR: E2E, PPDESK_LOG_STDERR: '1', PPDESK_VIEWER: 'webview' };
  proc = spawn(EXE, ['--hidden'], { env, stdio: ['ignore', 'ignore', fs.openSync(path.join(DATA, 'ctl.log'), 'w')] });
  await waitFor(() => { if (proc.exitCode !== null) throw new Error('控制端进程已退出'); try { const s = JSON.parse(fs.readFileSync(path.join(E2E, 'state.json'), 'utf8')); return s.online && s.deviceId; } catch (_) { return null; } }, '控制端上线', 30000);
  log('控制端已上线，连接', TARGET.id);
  await waitFor(() => { try { return fs.readFileSync(path.join(DATA, 'ctl.log'), 'utf8').match(/([A-Z0-9*]{4,})/); } catch (_) { return null; } }, 'ctl 日志', 3000).catch(() => {});
  await ev('main', `const i = document.getElementById('partner-id'); i.value = ${JSON.stringify(TARGET.id)}; i.dispatchEvent(new Event('input', { bubbles: true })); document.getElementById('btn-connect').click();`);
  await waitFor(async () => { try { return await ev('viewer', `return location.pathname.endsWith('/viewer/viewer.html') && document.readyState === 'complete';`, 2000); } catch (_) { return null; } }, '打开控制端窗口', 20000);
  await waitFor(async () => { try { return await ev('viewer', `return document.getElementById('code-input').offsetParent !== null;`, 2000); } catch (_) { return null; } }, '验证码输入框', 10000);
  await ev('viewer', `const i = document.getElementById('code-input'); i.value = ${JSON.stringify(code)}; i.dispatchEvent(new Event('input', { bubbles: true })); await new Promise((r) => setTimeout(r, 50)); document.getElementById('code-submit').click();`);
  await waitFor(async () => { try { return await ev('viewer', `return document.getElementById('video').videoWidth > 0 && /state-streaming/.test(document.body.className);`, 3000); } catch (_) { return null; } }, '出画面', 60000);
  log('已出画面');
  // 等提示条 intro 3 秒结束缩成小标签
  await sleep(5000);
  const sc = await ev('viewer', `return { vw: document.getElementById('video').videoWidth, vh: document.getElementById('video').videoHeight };`, 5000);
  log('对方屏幕', JSON.stringify(sc));

  const mini = hostWin('ov');
  log('小标签', JSON.stringify(mini));
  const SW2 = mini.screen ? mini.screen[2] : sc.vw;
  const SH2 = mini.screen ? mini.screen[3] : sc.vh;
  const checks = [];
  const tagCx = (mini.rect[0] + mini.rect[2]) / 2;
  const tagBottom = mini.rect[3];
  checks.push(['小标签在底部正中（物理屏）', mini.found && Math.abs(tagCx - SW2 / 2) <= 30 && tagBottom >= SH2 - 80, JSON.stringify(mini)]);
  checks.push(['小标签是 mini 大小', mini.found && (mini.rect[2] - mini.rect[0]) < 140, JSON.stringify(mini)]);
  macShot('ui-01-viewer-toolbar.png');
  hostShot('ui-02-win188-mini.png');

  // 远程点小标签中心：物理坐标按屏幕/视频比例换成视频坐标再点（wininfo 的 rect 是物理像素）
  const cx = Math.round(tagCx * sc.vw / SW2);
  const cy = Math.round(((mini.rect[1] + mini.rect[3]) / 2) * sc.vh / SH2);
  const HELPER = `
    const R = window.EDRtc, video = document.getElementById('video');
    const SW = ${sc.vw}, SH = ${sc.vh};
    const pt = (sx, sy) => { const r = video.getBoundingClientRect(); const p = R.videoToElement(sx / SW, sy / SH, r, video.videoWidth, video.videoHeight); return { x: r.left + p.left, y: r.top + p.top }; };
    const fire = (el, type, sx, sy) => { const p = pt(sx, sy); el.dispatchEvent(new MouseEvent(type, { clientX: p.x, clientY: p.y, bubbles: true, cancelable: true, button: 0, buttons: type === 'mouseup' ? 0 : 1, detail: 1 })); };
    window.__uick = async (sx, sy) => {
      fire(window, 'mousemove', sx, sy, { buttons: 0 }); await new Promise((r) => setTimeout(r, 200));
      fire(video, 'mousedown', sx, sy); await new Promise((r) => setTimeout(r, 80));
      fire(window, 'mouseup', sx, sy); await new Promise((r) => setTimeout(r, 300));
    }; return 1;`;
  await ev('viewer', HELPER, 5000, true);
  await ev('viewer', `await window.__uick(${cx}, ${cy}); return 1;`, 8000);
  await sleep(1500);
  const full = hostWin('ov');
  log('点击后', JSON.stringify(full));
  checks.push(['点小标签后展开成完整条', full.found && (full.rect[2] - full.rect[0]) >= 200, JSON.stringify(full)]);
  macShot('ui-03-viewer-expanded.png');
  hostShot('ui-04-win188-expanded.png');
  // 移走被控端光标（留在条上不会缩回）：只移动不点击，等 1.5 秒后应缩回小标签
  const r2 = await ev('viewer', `const r = document.getElementById('video').getBoundingClientRect(); const p = window.EDRtc.videoToElement(${Math.round(sc.vw / 2)} / ${sc.vw}, ${Math.round(sc.vh / 2)} / ${sc.vh}, r, document.getElementById('video').videoWidth, document.getElementById('video').videoHeight); window.dispatchEvent(new MouseEvent('mousemove', { clientX: r.left + p.left, clientY: r.top + p.top, bubbles: true, cancelable: true })); return 1;`, 5000);
  await sleep(2500);
  const back = hostWin('ov');
  log('离开 1.5 秒后', JSON.stringify(back));
  checks.push(['鼠标离开后自动缩回小标签', back.found && (back.rect[2] - back.rect[0]) < 140, JSON.stringify(back)]);
  hostShot('ui-05-win188-back-mini.png');

  checks.forEach(([n, ok, d]) => log(`${ok ? '✓' : '✗'} ${n}${d ? '：' + d : ''}`));
  const bad = checks.filter((c) => !c[1]);
  if (bad.length) throw new Error(`失败 ${bad.length} 项`);
  log('全部通过');
}

main()
  .catch((e) => { console.error('出错：', e.message); process.exitCode = 1; })
  .finally(async () => {
    if (proc && proc.exitCode === null) {
      proc.kill('SIGTERM');
      await sleep(1500);
      if (proc.exitCode === null) proc.kill('SIGKILL');
    }
  });
