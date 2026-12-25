// 设置页「锁屏后也能远程控制」：真的点「启用」「停用」，核对系统服务装上、卸掉（Windows，管理员；只在一次性测试机上跑）。
// 用法：node tests/lock-settings.mjs <dev-flags 构建的 ppdesk.exe>
import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const exe = path.resolve(process.argv[2]);
const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-lockset-'));
const e2e = path.join(dir, 'e2e');
fs.mkdirSync(e2e);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const service = () => spawnSync('sc.exe', ['query', 'PPDeskLock'], { encoding: 'utf8' }).stdout.includes('RUNNING');
const app = spawn(exe, [], {
  env: { ...process.env, PPDESK_USER_DATA: path.join(dir, 'ud'), PPDESK_E2E_DIR: e2e, PPDESK_SERVER: 'ws://127.0.0.1:9' }, stdio: 'inherit',
});
let id = 0;
async function run(js, timeout = 60000) {
  const n = ++id;
  const f = path.join(e2e, 'result.jsonl');
  fs.appendFileSync(path.join(e2e, 'cmd.jsonl'), JSON.stringify({ id: n, window: 'main', js }) + '\n');
  for (let t = Date.now(); Date.now() - t < timeout; await sleep(100)) {
    const r = fs.existsSync(f) && fs.readFileSync(f, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)).find((x) => x.id === n);
    if (r) {
      if (!r.ok) throw new Error(r.error);
      return r.value;
    }
  }
  throw new Error('页面没有回应');
}
async function until(what, js, timeout = 60000) {
  for (let t = Date.now(); Date.now() - t < timeout; await sleep(300)) {
    if (await run(`return (${js});`).catch(() => false)) return console.log('✓', what);
  }
  throw new Error(`等不到：${what}（按钮「${await run("return document.getElementById('st-lock')?.textContent").catch(String)}」，页面提示「${await run("return document.querySelector('.toast')?.textContent").catch(String)}」）`);
}
const btn = "document.getElementById('st-lock')";
let code = 0;
try {
  if (service()) throw new Error('开始时不应有服务');
  await until('主界面就绪', "document.getElementById('self-id')");
  // 主界面数据加载完之前点「设置」打不开，没打开就再点
  await until('设置已打开', `${btn} || (document.getElementById('btn-foot-settings').click(), ${btn})`);
  await until('按钮是「启用」', `${btn} && !${btn}.disabled && /启用|Turn On/.test(${btn}.textContent)`);
  await run(`${btn}.click()`);
  await until('按钮变成「停用」', `!${btn}.disabled && /停用|Turn Off/.test(${btn}.textContent)`);
  if (!service()) throw new Error('服务没有运行');
  await run(`${btn}.click()`);
  await until('按钮变回「启用」', `!${btn}.disabled && /启用|Turn On/.test(${btn}.textContent)`);
  if (service()) throw new Error('服务没有卸掉');
  console.log('设置页开关通过');
} catch (e) {
  code = 1;
  console.error('失败：', e.message);
} finally {
  app.kill();
}
process.exit(code);
