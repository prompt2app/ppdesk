// 临时：Electron 控制端 → 远端，按画面比例点击 + 拖动（排查点击不准/拖不动），用完删除
import { _electron as electron } from 'playwright';
import fs from 'node:fs'; import os from 'node:os'; import path from 'node:path'; import { fileURLToPath } from 'node:url';
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const [id, code] = process.argv.slice(2);
const userData = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-ctl-'));
const env = { ...process.env, PPDESK_SERVER: 'wss://desk.prompt2app.dev', PPDESK_USER_DATA: userData }; delete env.ELECTRON_RUN_AS_NODE;
const app = await electron.launch({ args: [ROOT], cwd: ROOT, env, timeout: 60000 });
const t0 = Date.now(); const log = (...a) => console.log(`[${((Date.now() - t0) / 1000).toFixed(1)}s]`, ...a);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
try {
  const main = await app.firstWindow();
  await main.waitForFunction(() => /\d{3} \d{3} \d{3}/.test(document.body.innerText), null, { timeout: 20000 });
  await main.click('#partner-id'); await main.keyboard.type(id, { delay: 10 });
  const vp = app.waitForEvent('window', { timeout: 15000 }); await main.click('#btn-connect');
  const v = await vp;
  await v.waitForSelector('#code-input', { state: 'visible', timeout: 20000 });
  await v.fill('#code-input', code); await v.click('#code-submit');
  await v.waitForFunction(() => document.getElementById('video')?.videoWidth > 0, null, { timeout: 40000 });
  await sleep(3000);
  const rect = await v.evaluate(() => { const e = document.getElementById('video'); const r = e.getBoundingClientRect(); return { l: r.left, t: r.top, w: r.width, h: r.height, vw: e.videoWidth, vh: e.videoHeight }; });
  // object-fit: contain 的内容区
  const s = Math.min(rect.w / rect.vw, rect.h / rect.vh); const cw = rect.vw * s, ch = rect.vh * s;
  const cl = rect.l + (rect.w - cw) / 2, ct = rect.t + (rect.h - ch) / 2;
  const at = (fx, fy) => [cl + fx * cw, ct + fy * ch];
  log('video', JSON.stringify(rect), 'content', cl, ct, cw, ch);
  { const [x1, y1] = at(0.0725, 0.035), [x2, y2] = at(0.35, 0.55); await v.mouse.move(x1, y1, { steps: 3 }); await sleep(400); await v.mouse.down(); await sleep(200);
    await v.mouse.move(x2, y2, { steps: 40 }); await sleep(400); await v.mouse.up(); log('icon drag'); }
  await sleep(1500);
  await v.screenshot({ path: '/tmp/w188-ctl.png' });
} finally { await app.close().catch(() => {}); }
