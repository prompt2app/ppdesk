// 远程控制 Windows 被控端的自测（模拟用户在控制端画面上操作，到被控端核对结果）：
//   1) 按住被控端 PP远程主窗口的标题栏拖动 → 窗口真的移动了；
//   2) 点最小化按钮 → 窗口真的最小化了；
//   3) 拖动期间画面在更新（控制端解码帧数增加；被控端日志里的抓屏路径 / 帧率）。
// 被控端窗口位置、是否最小化、最小化按钮坐标由 win188 上的 wininfo.ps1 读（/tmp/w188run.sh 在桌面会话里跑它）。
//
// 用法：node desktop/tests/win-selftest.mjs --id 586700889 --code <固定验证码> [--exe <dev-flags 构建的 ppdesk>]
// 控制端用独立的 userData（不影响用户装的 PP远程），经正式服务器连接；结束时只停自己启动的进程。
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const args = Object.fromEntries(process.argv.slice(2).reduce((a, v, i, all) => (v.startsWith("--") ? a.concat([[v.slice(2), all[i + 1] && !all[i + 1].startsWith("--") ? all[i + 1] : "1"]]) : a), []));
const EXE = args.exe || path.join(DESKTOP, 'target/rel-devflags/release/ppdesk');
const SERVER = args.server || 'wss://desk.prompt2app.dev';
const TARGET = { id: args.id, code: args.code };
const SCREEN = (args.screen || '2560x1440').split('x').map(Number);
const W188 = args.helper || path.join(DESKTOP, 'tests/win188/run.sh');
const DATA = path.join(os.tmpdir(), 'ppdesk-win-selftest');
const E2E = path.join(DATA, 'e2e');

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.log(new Date().toISOString().slice(11, 19), ...a);
let proc = null;
let cmdId = 0;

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
const readLines = (f) => (fs.existsSync(f) ? fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => { try { return JSON.parse(l); } catch (_) { return null; } }) : []);

async function raw(cmd, timeout = 10000) {
  const id = ++cmdId;
  fs.appendFileSync(path.join(E2E, 'cmd.jsonl'), JSON.stringify({ id, ...cmd }) + '\n');
  const r = await waitFor(() => readLines(path.join(E2E, 'result.jsonl')).find((x) => x && x.id === id), `命令 #${id}`, timeout, 30);
  if (!r.ok) throw new Error(`命令 #${id} 失败：${r.error}`);
  return r.value;
}
const ev = (win, js, timeout, focus = false) => raw({ window: win, js, focus }, timeout);
const waitEval = (win, expr, desc, timeout = 15000) =>
  waitFor(async () => { try { return await ev(win, `return (${expr});`, 3000); } catch (e) { if (/窗口不存在/.test(e.message)) return null; throw e; } }, desc, timeout, 200);

function hostWin(action = 'info') {
  const out = execFileSync(W188, [action], { encoding: 'utf8', timeout: 60000 }).trim();
  return JSON.parse(out);
}

// 控制端页面里的操作：远端屏幕像素坐标 → 页面坐标，按真实顺序派发 mousemove / mousedown / mouseup
const HELPER = `
  const R = window.EDRtc, video = document.getElementById('video');
  const SW = ${SCREEN[0]}, SH = ${SCREEN[1]};
  const pt = (sx, sy) => { const r = video.getBoundingClientRect(); const p = R.videoToElement(sx / SW, sy / SH, r, video.videoWidth, video.videoHeight); return { x: r.left + p.left, y: r.top + p.top }; };
  const fire = (el, type, sx, sy, extra) => { const p = pt(sx, sy); el.dispatchEvent(new MouseEvent(type, Object.assign({ clientX: p.x, clientY: p.y, bubbles: true, cancelable: true, button: 0, buttons: type === 'mouseup' ? 0 : 1, detail: 1 }, extra || {}))); };
  const frame = () => new Promise((r) => setTimeout(r, 20));
  window.__st = {
    async move(sx, sy) { fire(window, 'mousemove', sx, sy, { buttons: 0 }); await frame(); },
    async down(sx, sy) { fire(video, 'mousedown', sx, sy); await frame(); },
    async up(sx, sy) { fire(window, 'mouseup', sx, sy); await frame(); },
    async drag(x0, y0, x1, y1, steps, ms) {
      await this.move(x0, y0); await new Promise((r) => setTimeout(r, 150));
      await this.down(x0, y0); await new Promise((r) => setTimeout(r, 120));
      for (let i = 1; i <= steps; i++) { fire(window, 'mousemove', x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps); await new Promise((r) => setTimeout(r, ms / steps)); }
      await new Promise((r) => setTimeout(r, 150));
      await this.up(x1, y1);
    },
    async click(sx, sy) { await this.move(sx, sy); await new Promise((r) => setTimeout(r, 200)); await this.down(sx, sy); await new Promise((r) => setTimeout(r, 80)); await this.up(sx, sy); },
    decoded() { const q = video.getVideoPlaybackQuality ? video.getVideoPlaybackQuality() : null; return q ? q.totalVideoFrames : -1; },
  };
  return { vw: video.videoWidth, vh: video.videoHeight, rect: video.getBoundingClientRect().toJSON() };`;

const results = [];
function check(name, ok, detail) {
  results.push({ name, ok, detail });
  log(`${ok ? '✓' : '✗'} ${name}${detail ? '：' + detail : ''}`);
}

async function main() {
  if (!TARGET.id || !TARGET.code) throw new Error('需要 --id 和 --code');
  fs.rmSync(E2E, { recursive: true, force: true });
  fs.mkdirSync(E2E, { recursive: true });
  fs.mkdirSync(path.join(DATA, 'ud'), { recursive: true });
  fs.writeFileSync(path.join(DATA, 'ud', 'config.json'), JSON.stringify({ allowRemote: false }));
  const env = { ...process.env, PPDESK_SERVER: SERVER, PPDESK_USER_DATA: path.join(DATA, 'ud'), PPDESK_E2E_DIR: E2E, PPDESK_LOG_STDERR: '1', ...(args.relay ? { PPDESK_RELAY_ONLY: '1' } : {}) };
  proc = spawn(EXE, ['--hidden'], { env, stdio: ['ignore', 'ignore', fs.openSync(path.join(DATA, 'ctl.log'), 'w')] });
  await waitFor(() => { if (proc.exitCode !== null) throw new Error('控制端进程已退出'); try { const s = JSON.parse(fs.readFileSync(path.join(E2E, 'state.json'), 'utf8')); return s.online && s.deviceId; } catch (_) { return null; } }, '控制端上线', 30000);
  log('控制端已上线，连接', TARGET.id);

  const w0 = hostWin(args.keep ? 'info' : 'restore');
  log('被控端窗口复位', JSON.stringify(w0));

  await waitEval('main', `document.getElementById('partner-id')`, '主界面就绪', 20000);
  await ev('main', `const i = document.getElementById('partner-id'); i.value = ${JSON.stringify(TARGET.id)}; i.dispatchEvent(new Event('input', { bubbles: true })); document.getElementById('btn-connect').click();`);
  await waitEval('viewer', `location.pathname.endsWith('/viewer/viewer.html') && document.readyState === 'complete'`, '打开控制端窗口');
  await waitEval('viewer', `document.getElementById('code-input').offsetParent !== null`, '验证码输入框');
  await ev('viewer', `const i = document.getElementById('code-input'); i.value = ${JSON.stringify(TARGET.code)}; i.dispatchEvent(new Event('input', { bubbles: true })); await new Promise((r) => setTimeout(r, 50)); document.getElementById('code-submit').click();`);
  await waitEval('viewer', `document.getElementById('video').videoWidth > 0 && /state-streaming/.test(document.body.className)`, '出画面', 60000);
  await raw({ window: 'viewer', resize: [1280, 800] });
  await ev('viewer', 'return 1;', 5000, true);
  await raw({ window: 'viewer', onTop: true, position: [40, 60] });
  await sleep(2500);
  const info = await ev('viewer', HELPER);
  log('画面', JSON.stringify(info));

  // --align：在页面里按「页面认为的」远端坐标画红色十字（被控端 PP远程 窗口四角），截本机屏幕看与画面里的窗口角是否重合
  // （原生画面层与页面坐标换算不一致时，点击 / 光标会偏，issue #4）
  // --clip：剪贴板图片 / 文件双向同步（issue #3）。会改动本机剪贴板（先自己备份）；Mac 剪贴板用 tests/win188/pb.swift 编译的 /tmp/pbtool
  if (args.clip) {
    const PB = args.pbtool || '/tmp/pbtool';
    const pb = (...a) => JSON.parse(execFileSync(PB, a, { encoding: 'utf8' }));
    const focusViewer = () => ev('viewer', `window.dispatchEvent(new Event('focus')); return 1;`, 5000, true);
    const dir = path.join(DATA, 'clip');
    fs.rmSync(dir, { recursive: true, force: true });
    fs.mkdirSync(dir, { recursive: true });
    // 1. Mac → Windows 图片
    const png = path.join(dir, 'mac.png');
    execFileSync('python3', ['-c', `from PIL import Image; Image.new('RGB', (400, 300), (220, 40, 40)).save(${JSON.stringify(png)})`]);
    pb('setimg', png);
    await focusViewer();
    let got = await waitFor(() => { const c = hostWin('clip-info'); return c.image && c.image[0] === 400 && c.image[1] === 300 && c; }, 'Windows 剪贴板出现 400×300 图片', 30000, 1000).catch((e) => ({ err: e.message }));
    check('Mac → Windows 图片', !got.err, JSON.stringify(got));
    // 2. Mac → Windows 文件
    const fa = path.join(dir, 'mac-a.txt');
    const fb = path.join(dir, 'mac-b.bin');
    fs.writeFileSync(fa, 'hello from mac');
    fs.writeFileSync(fb, Buffer.alloc(300 * 1024, 7));
    pb('setfiles', fa, fb);
    await focusViewer();
    got = await waitFor(() => { const c = hostWin('clip-info'); const f = c.files || []; return f.length === 2 && f.some((x) => /mac-a\.txt$/.test(x.path) && x.size === 14) && f.some((x) => /mac-b\.bin$/.test(x.path) && x.size === 300 * 1024) && c; }, 'Windows 剪贴板出现两个文件', 40000, 1000).catch((e) => ({ err: e.message }));
    check('Mac → Windows 文件（2 个，含 300KB）', !got.err, JSON.stringify(got));
    // 3. Windows → Mac 图片
    hostWin('clip-setimg');
    got = await waitFor(() => { const c = pb('info'); return c.image && c.image[0] === 320 && c.image[1] === 200 && c; }, 'Mac 剪贴板出现 320×200 图片', 30000, 1000).catch((e) => ({ err: e.message }));
    check('Windows → Mac 图片', !got.err, JSON.stringify(got));
    // 4. Windows → Mac 文件
    hostWin('clip-setfiles');
    got = await waitFor(() => { const c = pb('info'); const f = c.files || []; return f.length === 2 && f.some((x) => /win-a\.txt$/.test(x.path) && x.size === 19) && f.some((x) => /win-b\.bin$/.test(x.path) && x.size === 200) && c; }, 'Mac 剪贴板出现两个文件', 40000, 1000).catch((e) => ({ err: e.message }));
    if (!got.err) {
      const a = got.files.find((x) => /win-a\.txt$/.test(x.path));
      got.content = fs.readFileSync(a.path, 'utf8').trim();
    }
    check('Windows → Mac 文件（2 个）', !got.err && got.content === 'hello from win188', JSON.stringify(got));
    return;
  }

  if (args.align) {
    const [L, T, Rr, B] = w0.rect;
    await ev('viewer', `
      document.querySelectorAll('.__mk').forEach((e) => e.remove());
      const pts = ${JSON.stringify([[L + 8, T], [Rr - 8, T], [L + 8, B - 8], [Rr - 8, B - 8]])};
      const R = window.EDRtc, video = document.getElementById('video'), r = video.getBoundingClientRect();
      for (const [sx, sy] of pts) {
        const q = R.videoToElement(sx / ${SCREEN[0]}, sy / ${SCREEN[1]}, r, video.videoWidth, video.videoHeight);
        for (const [w, h] of [[41, 1], [1, 41]]) {
          const d = document.createElement('div'); d.className = '__mk';
          d.style.cssText = 'position:fixed;z-index:99999;pointer-events:none;background:red;left:' + (r.left + q.left - (w - 1) / 2) + 'px;top:' + (r.top + q.top - (h - 1) / 2) + 'px;width:' + w + 'px;height:' + h + 'px';
          document.body.appendChild(d);
        }
      }
      return { inner: [innerWidth, innerHeight], rect: r.toJSON(), vw: video.videoWidth, vh: video.videoHeight };`, 5000, true);
    await sleep(1500);
    const out = path.join(DATA, 'align.png');
    execFileSync('screencapture', ['-x', out]);
    log('对齐截图', out);
    return;
  }

  let w1 = w0;
  if (!args['only-min']) {
  // 1) 拖标题栏
  const [cx, cy] = w0.caption;
  const f0 = await ev('viewer', 'return window.__st.decoded();');
  const t0 = Date.now();
  // 控制端窗口失焦会松开所有按键（正常行为），拖动前重新聚焦，避免本机别的窗口抢焦点打断拖动
  await ev('viewer', 'return 1;', 5000, true);
  await ev('viewer', `await window.__st.drag(${cx}, ${cy}, ${cx + 400}, ${cy + 250}, 30, 1500); return 1;`, 20000);
  const f1 = await ev('viewer', 'return window.__st.decoded();');
  const fps = f0 >= 0 ? ((f1 - f0) / ((Date.now() - t0) / 1000)).toFixed(1) : '?';
  await sleep(800);
  w1 = hostWin('info');
  const dx = w1.rect[0] - w0.rect[0];
  const dy = w1.rect[1] - w0.rect[1];
  check('拖标题栏移动窗口', Math.abs(dx - 400) <= 30 && Math.abs(dy - 250) <= 30, `窗口左上角 (${w0.rect[0]},${w0.rect[1]}) → (${w1.rect[0]},${w1.rect[1]})，期望移动 (400,250)，实际 (${dx},${dy})`);
  check('拖动时画面在更新', fps === '?' || Number(fps) >= 15, `控制端拖动期间解码 ${f1 - f0} 帧，约 ${fps} fps`);

  }
  // 2) 点最小化
  if (!w1.min) {
    check('找到最小化按钮', false, JSON.stringify(w1));
  } else {
    await ev('viewer', 'return 1;', 5000, true);
    await ev('viewer', `await window.__st.click(${w1.min[0]}, ${w1.min[1]}); return 1;`, 10000);
    await sleep(3000);
    const w2 = hostWin('info');
    check('点最小化按钮', w2.iconic === true, `点 (${w1.min[0]},${w1.min[1]})，之后 ${JSON.stringify(w2)}`);
  }
  if (!args.keep) hostWin('restore');
  await sleep(3000);
  // 3) 被控端日志：本次会话的抓屏路径与抓屏帧率（画面冻住时抓屏 0fps，控制端看到的是「静止补帧」）
  const lf = path.join(DATA, 'host.log');
  execFileSync('scp', ['-q', 'win188:C:/Users/Administrator/AppData/Roaming/dev.prompt2app.ppdesk.rs/logs/ppdesk.log', lf], { timeout: 60000 });
  const all = fs.readFileSync(lf, 'utf8').split('\n');
  const start = all.map((l) => /抓屏路径 （开始）/.test(l)).lastIndexOf(true);
  const hostLog = all.slice(Math.max(0, start)).join('\n');
  const sess = hostLog.split('\n').filter((l) => /抓屏路径|host\] 视频 抓屏/.test(l)).slice(0, 12);
  sess.forEach((l) => log('  被控端', l.slice(0, 200)));
  const fpsLines = sess.filter((l) => /host\] 视频 抓屏/.test(l)).map((l) => Number((l.match(/抓屏 \S+ ([\d.]+)fps/) || [])[1]));
  check('被控端抓屏帧率', fpsLines.length > 0 && Math.max(...fpsLines) >= 15, `本次会话各 10 秒抓屏帧率 ${fpsLines.join(' / ')}`);
}

main()
  .catch((e) => { console.error('出错：', e.message); results.push({ name: '运行', ok: false, detail: e.message }); })
  .finally(async () => {
    if (proc && proc.exitCode === null) {
      proc.kill('SIGTERM');
      await sleep(1500);
      if (proc.exitCode === null) proc.kill('SIGKILL');
    }
    const bad = results.filter((r) => !r.ok);
    log(bad.length ? `失败 ${bad.length} 项` : '全部通过', `（控制端日志 ${path.join(DATA, 'ctl.log')}）`);
    process.exit(bad.length ? 1 : 0);
  });
