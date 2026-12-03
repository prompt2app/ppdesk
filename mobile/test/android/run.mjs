// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端安卓验收（完整使用流程）：安装调试版 APK，在安卓里用真实触摸 / 按键（adb input，多指手势直接写模拟器触摸屏）操作，
// 被控端是本机的桌面端开发版 Electron（假屏幕「桌面 + 可拖动窗口」、两台假显示器、假输入：注入的事件写进 input-log.jsonl），
// 信令服务器在本机（模拟器经 10.0.2.2 访问）。页面状态经 WebView 调试接口读取；每一步截图到 mobile/test/screenshots/android-*.png。
//
// 前提：已启动一个模拟器（或连着一台打开 USB 调试的手机，adb devices 只有一台），已构建联调 APK：
//   PPDESK_DEV_SERVER=ws://10.0.2.2:8879 npm run android:dev
// 运行：node test/android/run.mjs        端口只用 8877–8879 里空闲的（信令一个、调试转发一个）
//   PPDESK_ANDROID_SKIP_NET=1  跳过「飞行模式断网 → 自动重连」（要 20～40 秒）
//   PPDESK_ANDROID_SKIP_BG=1   跳过「切到后台超过 1 分钟 → 自动断开」（要 65 秒）
// 验收签名正式包（只认 wss://，连正式服务器；页面状态仍经 WebView 调试接口读取——正式包关了 WebView 调试，
// 只有 userdebug 系统的模拟器（Google APIs 镜像）会对所有 App 打开，真机上没有）：
//   PPDESK_ANDROID_APK=android/app/build/outputs/apk/release/app-release.apk PPDESK_ANDROID_SERVER=wss://desk.prompt2app.dev node test/android/run.mjs
// 会临时切到手势导航（测边缘滑动不触发返回），结束时还原。
// 多指手势（双指右键 / 滚动、捏合缩放、三指平移 / 轻点）要能写触摸屏设备：模拟器上脚本会 adb root；做不到就跳过这几项。
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {
  APK, EXTERNAL_SERVER, PKG, SHOTS, adb, apkDevServer, assert, createDevice, freePorts, launchApp, log, screencap, sleep, startHost, waitFor,
} from './lib.mjs';

const TMP = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-android-'));
const cleanups = [];
const results = []; // [步骤, 结果, 截图]
const metrics = {};
let step = 0;
let current = '';
function stepLog(s) {
  current = s;
  log(`步骤 ${++step}：${s}`);
}
function pass(note, shot) {
  results.push([current, note || '通过', shot ? path.basename(shot) : '']);
  log('  ✓', note || '通过');
}

async function main() {
  const devs = adb('devices').split('\n').slice(1).filter((l) => /\tdevice$/.test(l));
  assert(devs.length === 1, '需要正好一台 adb 设备：' + devs.join(', '));
  assert(fs.existsSync(APK), '先构建 APK：PPDESK_DEV_SERVER=ws://10.0.2.2:8879 npm run android:dev');
  const emulator = /^1$/.test(adb('shell', 'getprop', 'ro.kernel.qemu')) || /^1$/.test(adb('shell', 'getprop', 'ro.boot.qemu'));

  // APK 里写进去的联调服务器端口优先（新装 App 直接连本机，不用进设置改）
  const devServer = apkDevServer();
  const devPort = devServer && Number((/:(\d+)$/.exec(devServer) || [])[1]);
  let port = 0;
  let cdpPort;
  let serverInApk;
  if (EXTERNAL_SERVER) {
    // 外部服务器（正式服务器）：只要一个调试转发端口；APK 默认服务器就是它时不用进设置改
    [cdpPort] = await freePorts(1);
    serverInApk = (devServer || 'wss://desk.prompt2app.dev') === EXTERNAL_SERVER;
  } else {
    [port, cdpPort] = await freePorts(2, devPort);
    serverInApk = devPort === port;
  }
  const appServer = EXTERNAL_SERVER || `ws://10.0.2.2:${port}`;
  log('安装包', path.relative(process.cwd(), APK), '信令服务器', EXTERNAL_SERVER || `本机 ${port}`);

  // 多指手势要直接写触摸屏设备：模拟器上切到 root adbd（只影响模拟器；要在接调试接口之前做，adbd 会重启）
  if (emulator) {
    try {
      if (adb('shell', 'id', '-u') !== '0') {
        adb('root');
        await sleep(1500);
        adb('wait-for-device');
      }
    } catch (e) {
      log('adb root 失败（多指手势会跳过）：', e.message);
    }
    // 模拟器的虚拟触摸屏声明了触控笔：关掉手写输入，免得输入法弹「试用触控笔」引导（只改模拟器设置）
    try { adb('shell', 'settings', 'put', 'secure', 'stylus_handwriting_enabled', '0'); } catch (_) { /* ignore */ }
  }
  adb('shell', 'settings', 'put', 'system', 'accelerometer_rotation', '0');
  adb('shell', 'settings', 'put', 'system', 'user_rotation', '0');

  stepLog(`${EXTERNAL_SERVER ? '信令服务器 ' + EXTERNAL_SERVER : `本机信令服务器（端口 ${port}）`} + 桌面端被控端（假屏幕 desktop-cursor、两台显示器、假输入）`);
  const H = await startHost({ port, tmp: TMP, cleanups, server: EXTERNAL_SERVER });
  pass(`被控端 ID ${H.id}`);
  let before = 0;
  const since = () => H.readInputLog().slice(before);
  const mark = () => { before = H.readInputLog().length; };
  const got = (pred, desc, ms = 5000) => waitFor(() => since().some(pred), desc, ms);

  stepLog('安装 APK、清数据、冷启动');
  const P = await launchApp({ cdpPort, cleanups });
  const D = createDevice(P);
  const ua = await P.js('return navigator.userAgent');
  log('WebView', /Chrome\/[\d.]+/.exec(ua)[0], '安卓', adb('shell', 'getprop', 'ro.build.version.release'));
  await sleep(1500); // 启动画面淡出
  await D.calibrate(false);
  const fjs = P.fjs;
  const phase = () => fjs('return w.EDViewer ? w.EDViewer.state().phase : null');
  const mstate = () => fjs('return w.PPMobileViewer.state()');
  const homeShown = () => P.js("return !document.getElementById('home').hidden");
  if (!serverInApk) {
    // APK 不是按这个端口构建的：进设置改成本机测试服务器
    await waitFor(async () => {
      if (await P.js("return !document.getElementById('settings').hidden")) return true;
      await D.tapEl(false, '#btn-settings');
      return P.js("return !document.getElementById('settings').hidden");
    }, '打开设置', 8000, 500);
    await P.js(`document.getElementById('set-server').value = ${JSON.stringify(appServer)};`);
    await D.tapEl(false, '#btn-save');
  }
  await waitFor(async () => String(await P.js("return document.getElementById('status-id').textContent")).replace(/\D/g, '').length === 9, '手机注册上本机服务器');
  const idLines = await P.js("return document.getElementById('status-id').getClientRects().length");
  assert(idLines === 1, '底部「我的 ID」不应折行：' + idLines);
  pass(EXTERNAL_SERVER ? (serverInApk ? '默认就连 ' + EXTERNAL_SERVER : '设置里改成 ' + EXTERNAL_SERVER) : serverInApk ? '联调构建直接连本机服务器' : '设置里改成本机服务器', screencap('01-home'));

  stepLog('错误验证码：主界面填 ID + 错误验证码 → 自动提交被拒，提示剩余次数');
  await D.tapEl(false, '#partner-id');
  adb('shell', 'input', 'text', H.id);
  await D.tapEl(false, '#partner-code');
  adb('shell', 'input', 'text', 'WRONG234');
  await sleep(300);
  assert((await P.js("return document.getElementById('partner-id').value")) === H.id.replace(/(\d{3})(\d{3})(\d{3})/, '$1 $2 $3'), 'ID 输入时按 3-3-3 分组');
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK');
  await sleep(500);
  await D.tapEl(false, '#btn-connect');
  const err = await waitFor(async () => {
    const t = await fjs("return d.getElementById('auth-error') && d.getElementById('auth-error').textContent");
    return t && /尝试|attempts|残り/.test(t) ? t : null;
  }, '验证码错误提示', 20000);
  assert(/4/.test(err), '剩余 4 次：' + err);
  pass(err, screencap('02-bad-code'));

  stepLog('在验证码页输入正确验证码 → 出画面（首帧时间）');
  const code1 = await H.currentCode();
  await waitFor(() => fjs("return d.activeElement && d.activeElement.id === 'code-input'"), '验证码框获得焦点', 3000);
  adb('shell', 'input', 'text', code1); // 原来的错码是全选状态，直接输入即替换
  await sleep(300);
  const typed = await fjs("return d.getElementById('code-input').value.replace(/\\s/g, '').toUpperCase()");
  assert(typed === code1, '验证码框内容：' + typed);
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK');
  await sleep(500);
  await fjs("w.__t = { submit: 0, stream: 0, frame: 0 }; const v = d.getElementById('video'); (function poll() { const p = w.EDViewer.state().phase; if (!w.__t.stream && p === 'streaming') w.__t.stream = performance.now(); if (!w.__t.frame && v.videoWidth > 0) { w.__t.frame = performance.now(); return; } requestAnimationFrame(poll); })();");
  await fjs("d.getElementById('code-submit').addEventListener('click', () => { w.__t.submit = performance.now(); }, { capture: true, once: true })");
  await D.tapEl(true, '#code-submit');
  await waitFor(async () => (await phase()) === 'streaming', '进入 streaming', 40000);
  const tt = await waitFor(() => fjs('return w.__t.frame ? w.__t : null'), '首帧', 15000);
  metrics.firstFrameMs = Math.round(tt.frame - tt.submit);
  metrics.streamingMs = Math.round(tt.stream - tt.submit);
  await sleep(2500);
  pass(`点「连接」→ streaming ${metrics.streamingMs}ms，→ 首帧 ${metrics.firstFrameMs}ms`, screencap('03-streaming'));

  // 全屏后 WebView 位置变了：重新校准（这一下在对方点一次左键，假屏幕也因此重画）
  await D.calibrate(true);
  await sleep(800);
  const rtts = [];
  for (let i = 0; i < 6; i++) {
    const r = parseFloat(await fjs("return (d.getElementById('st-rtt') || {}).textContent"));
    if (isFinite(r)) rtts.push(r);
    await sleep(1000);
  }
  metrics.rtt = rtts.length ? `${Math.min(...rtts)}–${Math.max(...rtts)} ms` : '未知';
  metrics.path = await fjs("return (d.getElementById('st-path') || {}).textContent");
  metrics.res = await fjs("return (d.getElementById('st-res') || {}).textContent");
  log('连接', metrics.rtt, metrics.path, metrics.res);

  const W = D.W;
  const HH = D.H;
  const mt = D.canMultitouch();
  if (!mt) log('不能直接写触摸屏设备：多指手势各项跳过');

  stepLog('触控板模式：单指滑动移动指针');
  assert((await mstate()).mode === 'touchpad', '默认触控板模式');
  const p0 = (await mstate()).pointer;
  mark();
  D.swipe(W * 0.3, HH * 0.5, W * 0.6, HH * 0.55, 300);
  await got((e) => e.t === 'mm', '被控端收到移动');
  const p1 = (await mstate()).pointer;
  assert(p1.x > p0.x, `指针右移：${p0.x.toFixed(3)} → ${p1.x.toFixed(3)}`);
  pass(`指针 ${p0.x.toFixed(3)},${p0.y.toFixed(3)} → ${p1.x.toFixed(3)},${p1.y.toFixed(3)}，被控端 mm ${since().filter((e) => e.t === 'mm').length} 条`);

  stepLog('触控板：轻点 = 左键单击，快速点两下 = 双击');
  mark();
  D.tap(W / 2, HH / 2);
  await got((e) => e.t === 'mu' && e.b === 0, '左键单击');
  await sleep(600);
  if (mt) {
    // adb input tap 每次要起一个进程（几百毫秒），点不出双击；直接写触摸屏：按 50ms、隔 100ms、再按 50ms
    mark();
    const c = [W / 2, HH / 2];
    D.multitouch([{ f: [c], ms: 50 }, { f: [null], ms: 100 }, { f: [c], ms: 50 }, { f: [null] }]);
    await got((e) => e.t === 'md' && e.n === 2, '双击（第二下 n=2）', 5000);
    pass(`单击左键；双击 md 连击数 ${since().filter((e) => e.t === 'md').map((e) => e.n || 1).join(',')}`);
  } else {
    pass('单击左键（双击要多指注入，跳过）');
  }

  stepLog('触控板：长按后拖动 = 按住左键拖动');
  mark();
  const y0 = String(HH * 0.5 | 0);
  adb('shell', 'input', 'motionevent', 'DOWN', String(W * 0.4 | 0), y0);
  await sleep(700);
  for (let i = 1; i <= 6; i++) {
    adb('shell', 'input', 'motionevent', 'MOVE', String((W * (0.4 + i * 0.05)) | 0), y0);
    await sleep(30);
  }
  adb('shell', 'input', 'motionevent', 'UP', String(W * 0.7 | 0), y0);
  await got((e) => e.t === 'mu' && e.b === 0, '长按拖动结束', 8000);
  const evDrag = since();
  const iMd = evDrag.findIndex((e) => e.t === 'md' && e.b === 0);
  assert(iMd >= 0 && evDrag.slice(iMd).filter((e) => e.t === 'mm').length >= 2, '长按后拖动 = 按住左键移动：' + evDrag.map((e) => e.t).join(','));
  pass(`按下后移动 ${evDrag.slice(iMd).filter((e) => e.t === 'mm').length} 次再抬起`);

  stepLog('手势导航：从屏幕左 / 右边缘滑进来 = 移动指针，不触发系统「返回」（不中断、不弹断开确认）');
  {
    // 切到手势导航（只改模拟器 / 测试机设置，结束时还原）
    const overlays = adb('shell', 'cmd', 'overlay', 'list');
    const navOrig = (/\[x\] (com\.android\.internal\.systemui\.navbar\.\S+)/.exec(overlays) || [])[1];
    const gestural = 'com.android.internal.systemui.navbar.gestural';
    let navOk = navOrig === gestural;
    if (!navOk) {
      try {
        adb('shell', 'cmd', 'overlay', 'enable-exclusive', '--category', gestural);
        navOk = true;
        cleanups.push(() => { try { if (navOrig) adb('shell', 'cmd', 'overlay', 'enable-exclusive', '--category', navOrig); } catch (_) { /* ignore */ } });
        await sleep(2500);
      } catch (e) {
        log('切换手势导航失败：', e.message);
      }
    }
    if (!navOk) {
      pass('这台设备不能切到手势导航，跳过');
    } else {
      const edgeSwipe = (x0, x1, y) => {
        if (mt) D.fingers([[x0, y]], [[x1, y]], { steps: 14, ms: 18 });
        else D.swipe(x0, y, x1, y, 300);
      };
      const y = HH * 0.5;
      const dlg = () => fjs("return !d.getElementById('m-dialog-layer').hidden");
      mark();
      edgeSwipe(1, W * 0.55, y); // 左边缘 → 右
      await got((e) => e.t === 'mm', '左边缘滑入：被控端收到指针移动', 5000);
      await sleep(1200);
      assert(!(await dlg()) && (await phase()) === 'streaming', '左边缘滑入不应触发返回');
      const nLeft = since().filter((e) => e.t === 'mm').length;
      mark();
      edgeSwipe(W - 2, W * 0.45, y); // 右边缘 → 左
      await got((e) => e.t === 'mm', '右边缘滑入：被控端收到指针移动', 5000);
      await sleep(1200);
      assert(!(await dlg()) && (await phase()) === 'streaming', '右边缘滑入不应触发返回');
      const edgeShot = screencap('06a-edge-swipe');
      // 对照：临时关掉边缘手势排除（= 修复前），同样从左边缘滑 → 系统返回 → 弹出「断开连接？」（证明上面不是因为这台设备没有返回手势）
      await P.js('await Capacitor.Plugins.PPDeskNative.setRemoteMode({ on: false }); return 1');
      await sleep(500);
      edgeSwipe(1, W * 0.55, y);
      const backWithout = await waitFor(dlg, '不排除时边缘滑动触发返回', 4000).then(() => true, () => false);
      if (backWithout) {
        await D.tapEl(true, '#m-dialog [data-dlg="cancel"]');
        await waitFor(async () => !(await dlg()), '取消断开', 3000);
      }
      // 恢复远控时的设置（关掉排除时是 BEHAVIOR_DEFAULT，边缘滑动滑出的系统栏会一直留着，重新隐藏）
      await P.js('await Capacitor.Plugins.PPDeskNative.setRemoteMode({ on: true }); await Capacitor.Plugins.SystemBars.hide(); return 1');
      await sleep(500);
      assert(backWithout, '对照：关掉排除后边缘滑动应触发系统返回（否则这一项没有测到东西）');
      assert((await phase()) === 'streaming', '仍在远控');
      pass(`左边缘滑入 → 指针移动 ${nLeft} 次，右边缘滑入 → 指针移动，都没有触发返回；对照：关掉排除后同样的滑动触发返回、弹出断开确认（已取消）`, edgeShot);
    }
  }

  if (mt) {
    stepLog('触控板：双指轻点 = 右键，双指上滑 = 滚轮');
    mark();
    D.multitouch([{ f: [[W * 0.4, HH * 0.5], [W * 0.6, HH * 0.5]], ms: 80 }, { f: [null, null] }]);
    await got((e) => e.t === 'mu' && e.b === 2, '右键');
    await sleep(400);
    mark();
    D.fingers([[W * 0.4, HH * 0.6], [W * 0.6, HH * 0.6]], [[W * 0.4, HH * 0.4], [W * 0.6, HH * 0.4]], { steps: 12, ms: 20 });
    await got((e) => e.t === 'wh', '滚轮');
    await sleep(400);
    const wh = since().filter((e) => e.t === 'wh');
    assert(wh.every((e) => e.dy > 0), '手指上滑 = 向下滚（dy > 0）：' + wh.map((e) => e.dy).join(','));
    pass(`右键 b=2；滚轮 ${wh.length} 次，合计 dy=${wh.reduce((a, e) => a + e.dy, 0)}`);

    stepLog('双指捏合放大画面、三指平移、三指轻点显示工具栏、「重置缩放」');
    const cx = W / 2;
    const cy = HH / 2;
    mark();
    D.fingers([[cx - 100, cy], [cx + 100, cy]], [[cx - 350, cy], [cx + 350, cy]], { steps: 14, ms: 20 });
    await sleep(500);
    const v1 = (await mstate()).view;
    assert(v1.s > 1.5, '捏合后放大：' + JSON.stringify(v1));
    assert(!since().some((e) => e.t === 'md' || e.t === 'wh'), '捏合不发点击 / 滚轮到对方');
    screencap('04-zoomed');
    D.fingers([[cx - 150, cy], [cx, cy], [cx + 150, cy]], [[cx - 150 + 250, cy], [cx + 250, cy], [cx + 150 + 250, cy]], { steps: 10, ms: 20 });
    await sleep(400);
    const v2 = (await mstate()).view;
    assert(v2.tx !== v1.tx, '三指平移：' + JSON.stringify([v1, v2]));
    const tb0 = (await mstate()).toolbar;
    D.multitouch([{ f: [[cx - 150, cy], [cx, cy], [cx + 150, cy]], ms: 80 }, { f: [null, null, null] }]);
    await waitFor(async () => (await mstate()).toolbar !== tb0, '三指轻点切换工具栏', 3000);
    if (tb0) {
      D.multitouch([{ f: [[cx - 150, cy], [cx, cy], [cx + 150, cy]], ms: 80 }, { f: [null, null, null] }]);
      await waitFor(async () => (await mstate()).toolbar, '三指轻点显示工具栏', 3000);
    }
    await D.tapEl(true, '[data-act="more"]');
    await D.tapEl(true, '[data-do="reset-zoom"]');
    await sleep(400);
    const v3 = (await mstate()).view;
    assert(v3.s === 1, '重置缩放：' + JSON.stringify(v3));
    pass(`放大到 ${v1.s.toFixed(2)} 倍；三指平移 tx ${v1.tx.toFixed(0)} → ${v2.tx.toFixed(0)}；三指轻点出工具栏；重置后 1 倍`, screencap('05-zoom-reset'));
  }

  async function showToolbar() {
    if ((await mstate()).toolbar) return;
    if (mt) {
      D.multitouch([{ f: [[W * 0.35, HH / 2], [W * 0.5, HH / 2], [W * 0.65, HH / 2]], ms: 80 }, { f: [null, null, null] }]);
    } else {
      await D.tapEl(true, '#m-fab');
    }
    await waitFor(async () => (await mstate()).toolbar, '显示工具栏', 3000);
  }
  // 远端画面坐标（0..1）→ 屏幕坐标：按 video 的显示区域（object-fit: contain）换算
  async function remoteToScreen(rx, ry) {
    const r = await fjs("const v = d.getElementById('video'); const b = v.getBoundingClientRect(); return [b.left, b.top, b.width, b.height, v.videoWidth, v.videoHeight]");
    const s = Math.min(r[2] / r[4], r[3] / r[5]);
    const cw = r[4] * s;
    const ch = r[5] * s;
    return D.toScreen(r[0] + (r[2] - cw) / 2 + rx * cw, r[1] + (r[3] - ch) / 2 + ry * ch);
  }

  stepLog('切到「直接点按」：点哪是哪（坐标映射）、拖动窗口标题栏（帧率）、长按 = 右键');
  await showToolbar();
  await D.tapEl(true, '[data-act="mode"]');
  await waitFor(async () => (await mstate()).mode === 'direct', '直接点按模式', 3000);
  await sleep(500);
  // 假桌面的测试窗口标题栏在 (0.15..0.79, 0.12..0.17) 左右（1280×720 画面）；点 (0.3, 0.15)
  mark();
  const [tx1, ty1] = await remoteToScreen(0.3, 0.15);
  D.tap(tx1, ty1);
  await got((e) => e.t === 'mu', '直接点按单击');
  const mm1 = since().filter((e) => e.t === 'mm').pop();
  assert(Math.abs(mm1.x - 0.3) < 0.02 && Math.abs(mm1.y - 0.15) < 0.02, `点按位置映射：期望 0.30,0.15 实际 ${mm1.x.toFixed(3)},${mm1.y.toFixed(3)}`);
  const dirNote = `点 (0.30,0.15) → 对方 (${mm1.x.toFixed(3)},${mm1.y.toFixed(3)})`;
  await sleep(400);
  // 拖动标题栏 3 秒：期间采样帧率（被控端假桌面只在有输入时重画，拖动时连续出帧）
  mark();
  const [tx2, ty2] = await remoteToScreen(0.55, 0.6);
  const q0 = await fjs("const q = d.getElementById('video').getVideoPlaybackQuality(); return [q.totalVideoFrames, performance.now()]");
  const fpsSamples = [];
  const swipe = D.swipeAsync(tx1, ty1, tx2, ty2, 3000);
  for (let i = 0; i < 6; i++) {
    await sleep(500);
    const f = parseFloat(await fjs("return (d.getElementById('st-fps') || {}).textContent"));
    if (isFinite(f)) fpsSamples.push(f);
  }
  await swipe;
  const q1 = await fjs("const q = d.getElementById('video').getVideoPlaybackQuality(); return [q.totalVideoFrames, performance.now()]");
  metrics.dragFps = ((q1[0] - q0[0]) / ((q1[1] - q0[1]) / 1000)).toFixed(1);
  metrics.dragFpsStat = fpsSamples.length ? Math.max(...fpsSamples) : null;
  await got((e) => e.t === 'mu' && e.b === 0, '拖动结束', 5000);
  const drag = since();
  assert(drag.findIndex((e) => e.t === 'md' && e.b === 0) >= 0 && drag.filter((e) => e.t === 'mm').length >= 10, '直接点按拖动 = 按住左键移动');
  await sleep(800);
  const dragShot = screencap('06-direct-drag');
  mark();
  const [tx3, ty3] = await remoteToScreen(0.85, 0.85);
  adb('shell', 'input', 'swipe', String(tx3 | 0), String(ty3 | 0), String(tx3 | 0), String(ty3 | 0), '900'); // 原地按住 = 长按
  await got((e) => e.t === 'mu' && e.b === 2, '长按 = 右键');
  pass(`${dirNote}；拖动 ${drag.filter((e) => e.t === 'mm').length} 次移动，拖动期间解码 ${metrics.dragFps} fps（状态栏最高 ${metrics.dragFpsStat}）；长按右键`, dragShot);

  if (mt) {
    stepLog('直接点按 + 放大：双指拖动平移画面（不用三指，避开厂商的三指截屏），到边后双指拖动才是滚轮');
    const cx = W / 2;
    const cy = HH / 2;
    D.fingers([[cx - 100, cy], [cx + 100, cy]], [[cx - 380, cy], [cx + 380, cy]], { steps: 14, ms: 20 });
    await sleep(500);
    const z1 = (await mstate()).view;
    assert(z1.s > 1.5, '放大：' + JSON.stringify(z1));
    mark();
    D.fingers([[cx - 120, cy], [cx + 120, cy]], [[cx - 120 + 200, cy], [cx + 120 + 200, cy]], { steps: 10, ms: 20 });
    await sleep(500);
    const z2 = (await mstate()).view;
    assert(z2.tx !== z1.tx, '双指拖动平移了画面：' + JSON.stringify([z1, z2]));
    assert(!since().some((e) => e.t === 'wh' || e.t === 'md'), '平移不发滚轮 / 点击：' + since().map((e) => e.t).join(','));
    const panShot = screencap('06b-direct-zoom-pan');
    // 一直往右拖到边，再拖就是滚轮
    for (let i = 0; i < 4; i++) D.fingers([[cx - 120, cy], [cx + 120, cy]], [[cx - 120 + 400, cy], [cx + 120 + 400, cy]], { steps: 8, ms: 16 });
    await sleep(300);
    mark();
    D.fingers([[cx - 120, cy], [cx + 120, cy]], [[cx - 120 + 200, cy], [cx + 120 + 200, cy]], { steps: 10, ms: 20 });
    await got((e) => e.t === 'wh', '到边后双指拖动 = 滚轮', 5000);
    await showToolbar();
    await D.tapEl(true, '[data-act="more"]');
    await D.tapEl(true, '[data-do="reset-zoom"]');
    pass(`放大 ${z1.s.toFixed(2)} 倍后双指拖动 tx ${z1.tx.toFixed(0)} → ${z2.tx.toFixed(0)}（不发滚轮）；到边后双指拖动发滚轮`, panShot);
  }

  stepLog('横屏：画面铺满、两侧没有浅色边、点按坐标仍然准确');
  adb('shell', 'settings', 'put', 'system', 'user_rotation', '1');
  await waitFor(async () => { const s = await fjs('return [w.innerWidth, w.innerHeight]'); return s[0] > s[1]; }, '横屏', 6000);
  await sleep(1500);
  D.refreshSize();
  await D.calibrate(true);
  await sleep(500);
  // 左侧是刘海让出的区域（模拟器 Pixel 机型）：应是黑色（转屏后 SystemBars 插件会重设窗口背景，App 要涂回来）
  const edge = D.pixel(20, D.H / 2);
  assert(edge[0] < 40 && edge[1] < 40 && edge[2] < 40, '横屏刘海一侧应为黑色：' + edge);
  mark();
  const [lx, ly] = await remoteToScreen(0.5, 0.5);
  D.tap(lx, ly);
  await got((e) => e.t === 'mu', '横屏点按');
  const mmL = since().filter((e) => e.t === 'mm').pop();
  assert(Math.abs(mmL.x - 0.5) < 0.02 && Math.abs(mmL.y - 0.5) < 0.02, `横屏点按映射：${mmL.x.toFixed(3)},${mmL.y.toFixed(3)}`);
  pass(`视口 ${(await fjs('return [w.innerWidth, w.innerHeight]')).join('×')}，边缘像素 ${edge}，点 (0.5,0.5) → (${mmL.x.toFixed(3)},${mmL.y.toFixed(3)})`, screencap('07-landscape'));
  adb('shell', 'settings', 'put', 'system', 'user_rotation', '0');
  await waitFor(async () => { const s = await fjs('return [w.innerWidth, w.innerHeight]'); return s[0] < s[1]; }, '竖屏', 6000);
  await sleep(1500);
  D.refreshSize();
  await D.calibrate(true);
  await sleep(500);

  // 当前软键盘是不是拼音（中文）：敲一个 a——英文键盘直接发给对方；Gboard 拼音把拼音留在自己的候选区（不进输入框，也没有
  // compositionstart），对方什么也收不到。然后删掉（拼音下删的是候选区，英文下对方收到退格）
  async function imeIsPinyin() {
    const n0 = H.readInputLog().length;
    adb('shell', 'input', 'text', 'a');
    await sleep(800);
    const sent = H.readInputLog().slice(n0).some((e) => e.t === 'kd' && e.code === 'KeyA');
    adb('shell', 'input', 'keyevent', 'KEYCODE_DEL');
    await sleep(500);
    return !sent;
  }
  // 切换键盘语言：点 Gboard 底行的地球键（模拟器竖屏布局；Gboard 在最近用过的两种语言之间切换）
  async function toggleIme() {
    adb('shell', 'input', 'tap', String(Math.round(D.W * 0.3)), String(Math.round(D.H * 0.908)));
    await sleep(900);
  }
  async function ensureIme(pinyin) {
    for (let i = 0; i < 3; i++) {
      const now = await imeIsPinyin();
      log(`  键盘${now ? '是拼音' : '不是拼音'}（要${pinyin ? '拼音' : '英文'}）`);
      if (process.env.PPDESK_ANDROID_DEBUG) screencap(`debug-ime-${pinyin ? 'zh' : 'en'}-${i}`);
      if (now === pinyin) return true;
      await toggleIme();
    }
    return false;
  }

  stepLog('软键盘：英文逐键发送、修饰键（单次 / 锁定）、F 键、组合键菜单');
  await showToolbar();
  await D.tapEl(true, '[data-act="keyboard"]');
  await waitFor(() => fjs("return d.activeElement && d.activeElement.id === 'm-ime'"), '输入框获得焦点', 3000);
  await sleep(800);
  assert(await ensureIme(false), '切到英文键盘');
  mark();
  adb('shell', 'input', 'text', 'Hello');
  await got((e) => e.t === 'kd' && e.code === 'KeyO', '被控端收到 Hello', 5000);
  await sleep(300);
  const keys = since().filter((e) => e.t === 'kd').map((e) => e.code);
  assert(keys.filter((c) => c === 'KeyL').length === 2 && keys.includes('ShiftLeft'), '每个字只发一次、大写带 Shift：' + keys.join(','));
  // 修饰键单次：点 Ctrl 再敲 a → Ctrl+A，之后 Ctrl 自动松开
  mark();
  await D.tapEl(true, '[data-mod="ctrl"]');
  adb('shell', 'input', 'text', 'a');
  await got((e) => e.t === 'ku' && /^Control/.test(e.code), 'Ctrl 用完自动松开', 5000);
  const ca = since().filter((e) => e.t === 'kd').map((e) => e.code);
  assert(ca.indexOf('ControlLeft') >= 0 && ca.indexOf('ControlLeft') < ca.indexOf('KeyA'), 'Ctrl+A：' + ca.join(','));
  // 锁定：连点两下 Shift，敲两个字母都带 Shift，再点一下解锁
  mark();
  await D.tapEl(true, '[data-mod="shift"]');
  await D.tapEl(true, '[data-mod="shift"]');
  const locked = await fjs("return d.querySelector('[data-mod=\"shift\"]').className");
  adb('shell', 'input', 'text', 'xy');
  await got((e) => e.t === 'kd' && e.code === 'KeyY', 'x y', 5000);
  await sleep(300);
  assert(!since().some((e) => e.t === 'ku' && /^Shift/.test(e.code)), 'Shift 锁定期间不松开');
  await D.tapEl(true, '[data-mod="shift"]');
  await got((e) => e.t === 'ku' && /^Shift/.test(e.code), '再点一下解锁 Shift', 3000);
  mark();
  await D.tapEl(true, '[data-key="F5"]');
  await got((e) => e.t === 'kd' && e.code === 'F5', 'F5');
  await D.tapEl(true, '[data-key="Escape"]');
  await got((e) => e.t === 'kd' && e.code === 'Escape', 'Esc');
  await sleep(500);
  const kbShot = screencap('08-keyboard');
  // 组合键菜单（按对方系统给出；被控端是 mac 时第一项一般是 ⌘ 开头）
  mark();
  await D.tapEl(true, '[data-combos="1"]');
  await waitFor(() => fjs("return !d.getElementById('m-sheet-layer').hidden && d.querySelectorAll('#m-sheet [data-click]').length > 0"), '组合键菜单', 3000);
  const comboLabel = await fjs("return d.querySelector('#m-sheet [data-click]').textContent");
  screencap('09-combos');
  await D.tapEl(true, '#m-sheet [data-click]');
  await got((e) => e.t === 'combo', '组合键发出', 5000);
  const combo = since().find((e) => e.t === 'combo');
  pass(`Hello → ${keys.length} 个 kd；Ctrl+A；Shift 锁定（${locked.trim()}）；F5、Esc；组合键「${comboLabel}」→ ${combo.keys.join('+')}（${combo.mapped.join('+')}）`, kbShot);

  stepLog('中文：拼音输入法组合输入（组合中不发字母）→ 上屏的中文经剪贴板 + 粘贴发给对方');
  await D.tapEl(true, '[data-softkb="1"]').catch(() => null);
  await waitFor(() => fjs("return d.activeElement && d.activeElement.id === 'm-ime'"), '输入框获得焦点', 3000);
  await sleep(800);
  const w0 = (await H.clipWrites()).length;
  let zhNote;
  if (await ensureIme(true)) {
    // 真的拼音键盘：敲 nihao（进组合输入、出候选），空格上屏第一个候选
    mark();
    adb('shell', 'input', 'text', 'nihao');
    await sleep(800);
    assert(!since().some((e) => e.t === 'kd' && /^Key[NIHAO]$/.test(e.code)), '组合输入过程中不把拼音字母发给对方');
    screencap('10-pinyin-composing');
    adb('shell', 'input', 'keyevent', 'KEYCODE_SPACE');
    zhNote = '真实拼音键盘 nihao + 空格';
  } else {
    // 拼音键盘不可用（没装中文 / 切不过去）：用调试接口模拟输入法组合输入
    log('拼音键盘不可用，改用调试接口模拟组合输入');
    mark();
    await P.cdp('Input.imeSetComposition', { text: 'nihao', selectionStart: 5, selectionEnd: 5 });
    await sleep(200);
    assert(!since().some((e) => e.t === 'kd' && /^Key[NIHAO]$/.test(e.code)), '组合输入过程中不把拼音字母发给对方');
    await P.cdp('Input.insertText', { text: '你好' });
    zhNote = '调试接口模拟组合输入';
  }
  const zh = await waitFor(async () => (await H.clipWrites()).slice(w0).find((t) => /[\u4e00-\u9fff]/.test(t)), '对方剪贴板收到中文', 5000);
  await got((e) => e.t === 'combo' && e.keys.includes('KeyV'), '对方收到粘贴组合键', 5000);
  const paste = since().find((e) => e.t === 'combo' && e.keys.includes('KeyV'));
  pass(`${zhNote} → 对方剪贴板写入「${zh}」，再按 ${paste.keys.join('+')}`, screencap('10-chinese'));

  if (zhNote.startsWith('真实拼音')) {
    stepLog('拼音键盘 + 按键栏 Ctrl：c 不进拼音组合，直接发 Ctrl+C（修饰键按着时软键盘换到密码框）');
    await sleep(500);
    mark();
    await D.tapEl(true, '[data-mod="ctrl"]');
    await waitFor(() => fjs("return d.activeElement && d.activeElement.id === 'm-ime-raw'"), 'Ctrl 按着时焦点在密码框', 3000);
    await sleep(1000);
    const rawShot = screencap('10b-ctrl-raw-keyboard');
    adb('shell', 'input', 'text', 'c');
    await got((e) => e.t === 'ku' && /^Control/.test(e.code), 'Ctrl+C 发出后 Ctrl 自动松开', 5000);
    const cc = since().filter((e) => e.t === 'kd' || e.t === 'ku').map((e) => e.t + ':' + e.code);
    assert(cc.indexOf('kd:ControlLeft') >= 0 && cc.indexOf('kd:ControlLeft') < cc.indexOf('kd:KeyC'), '拼音键盘下 Ctrl+C：' + cc.join(','));
    await waitFor(() => fjs("return d.activeElement && d.activeElement.id === 'm-ime'"), 'Ctrl 松开后焦点回到普通输入框', 3000);
    await sleep(800);
    const backToPinyin = await imeIsPinyin();
    pass(`${cc.join(' ')}；松开后键盘${backToPinyin ? '回到拼音' : '是英文'}`, rawShot);
  }
  await ensureIme(false); // 换回英文，免得影响后面的步骤
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK'); // 收起软键盘
  await sleep(600);
  if ((await mstate()).keybar) {
    adb('shell', 'input', 'keyevent', 'KEYCODE_BACK'); // 第二下收起按键栏
    await waitFor(async () => !(await mstate()).keybar, '返回键收起按键栏', 3000);
  }

  stepLog('剪贴板：对方复制 → 手机剪贴板；手机「发送剪贴板」→ 对方');
  await H.setClip('来自电脑 PC-clip-1');
  await waitFor(async () => (await P.js("return (await Capacitor.Plugins.Clipboard.read()).value")) === '来自电脑 PC-clip-1', '手机剪贴板收到对方复制的文字', 8000);
  await P.js("await Capacitor.Plugins.Clipboard.write({ string: '来自手机 phone-clip-2' })");
  const w1 = (await H.clipWrites()).length;
  await showToolbar();
  await D.tapEl(true, '[data-act="more"]');
  await D.tapEl(true, '[data-do="send-clip"]');
  await waitFor(async () => (await H.clipWrites()).slice(w1).includes('来自手机 phone-clip-2'), '对方剪贴板收到手机的文字', 5000);
  pass('两个方向都到了', screencap('11-clipboard'));

  stepLog('切到后台 5 秒再回来：后台时画面暂停、请对方降到流畅档；回来恢复原画质，连接不断');
  {
    const q0 = await fjs('return w.EDViewer.state().quality');
    assert(q0 !== 'smooth', '当前画质不是流畅：' + q0);
    const nSmooth = H.logLines(/画质 smooth .*控制端选择/).length;
    const nBack = H.logLines(new RegExp(`画质 ${q0} .*控制端选择`)).length;
    adb('shell', 'input', 'keyevent', 'KEYCODE_HOME');
    await waitFor(() => H.logLines(/画质 smooth .*控制端选择/).length > nSmooth, '被控端降到流畅档', 8000);
    const paused = await fjs("return d.getElementById('video').paused");
    await sleep(5000);
    adb('shell', 'am', 'start', '-n', `${PKG}/.MainActivity`);
    await waitFor(() => H.logLines(new RegExp(`画质 ${q0} .*控制端选择`)).length > nBack, `回来后恢复 ${q0}`, 8000);
    await waitFor(async () => (await phase()) === 'streaming' && !(await fjs("return d.getElementById('video').paused")), '回来后继续出画面', 8000);
    assert((await fjs('return w.EDViewer.state().quality')) === q0, '界面上的画质选择不变');
    await sleep(800);
    pass(`后台：画面暂停=${paused}，被控端「画质 smooth（控制端选择）」；回来恢复「${q0}」，连接未断`, screencap('11b-resumed'));
    await D.calibrate(true);
  }

  stepLog('切换显示器（显示器 2，1920×1080）和画质（流畅）');
  await showToolbar();
  await D.tapEl(true, '[data-act="more"]');
  await sleep(300);
  screencap('12-more');
  await D.tapEl(true, '#m-sheet [data-click*="fake-2"]');
  await waitFor(async () => (await fjs('return w.EDViewer.state().currentDisplay')) === 'fake-2', '当前显示器 fake-2', 8000);
  await waitFor(() => H.logLines(/已切换到显示器 fake-2/).length > 0, '被控端日志：已切换到显示器 fake-2', 5000);
  D.tap(W / 2, HH / 2); // 假屏幕有输入才重画
  await waitFor(() => fjs("return d.getElementById('video').videoWidth === 1920"), '画面变成 1920 宽', 8000);
  const dispShot = screencap('13-display2');
  await showToolbar();
  await D.tapEl(true, '[data-act="more"]');
  await D.tapEl(true, '#m-sheet [data-click*="smooth"]');
  await waitFor(async () => (await fjs('return w.EDViewer.state().quality')) === 'smooth', '画质 smooth', 5000);
  await waitFor(() => H.logLines(/画质 smooth .*控制端选择/).length > 0, '被控端日志：画质 smooth（控制端选择）', 5000);
  await showToolbar();
  await D.tapEl(true, '[data-act="more"]');
  await D.tapEl(true, '#m-sheet [data-click*="fake-1"]');
  await waitFor(async () => (await fjs('return w.EDViewer.state().currentDisplay')) === 'fake-1', '切回 fake-1', 8000);
  pass(`显示器 2 画面 1920×1080；被控端：${H.logLines(/画质 smooth .*控制端选择/).pop().replace(/^.*?画质/, '画质').slice(0, 80)}`, dispShot);

  if (!process.env.PPDESK_ANDROID_SKIP_NET) {
    stepLog('飞行模式断网 → 中断提示 → 恢复网络后自动重连（对方已换验证码 → 提示向对方确认新码）');
    adb('shell', 'cmd', 'connectivity', 'airplane-mode', 'enable');
    cleanups.push(() => { try { adb('shell', 'cmd', 'connectivity', 'airplane-mode', 'disable'); } catch (_) { /* ignore */ } });
    const tLost = Date.now();
    await waitFor(async () => (await phase()) === 'ended', '检测到断网', 40000, 500);
    metrics.netLostDetectS = ((Date.now() - tLost) / 1000).toFixed(1);
    const lostShot = screencap('14-net-lost');
    adb('shell', 'cmd', 'connectivity', 'airplane-mode', 'disable');
    const tBack = Date.now();
    const hint = await waitFor(async () => {
      const t = await fjs("return w.EDViewer && w.EDViewer.state().phase === 'auth' ? d.getElementById('auth-error').textContent : null");
      return t || null;
    }, '自动重连到验证码页', 60000, 500);
    metrics.autoReconnectS = ((Date.now() - tBack) / 1000).toFixed(1);
    assert(/已更新|changed|更新/.test(hint), '旧验证码被拒时提示对方可能已换码：' + hint);
    screencap('15-reconnect-hint');
    const code2 = await H.currentCode();
    adb('shell', 'input', 'text', code2);
    await sleep(300);
    adb('shell', 'input', 'keyevent', 'KEYCODE_ENTER');
    await waitFor(async () => (await phase()) === 'streaming', '输入新验证码后重新出画面', 30000);
    pass(`断网 ${metrics.netLostDetectS}s 后提示中断；恢复网络 ${metrics.autoReconnectS}s 后自动重连到验证码页，提示「${hint}」；输入新码后恢复`, lostShot);
    await sleep(1500);
    await D.calibrate(true);
  }

  stepLog('返回键 → 断开确认 → 回到主界面，最近连接里有这台电脑（在线）');
  adb('shell', 'input', 'keyevent', 'KEYCODE_BACK');
  await waitFor(() => fjs("return !d.getElementById('m-dialog-layer').hidden"), '返回键弹出断开确认', 4000);
  screencap('16-back-confirm');
  mark();
  await D.tapEl(true, '#m-dialog [data-dlg="ok"]');
  await waitFor(homeShown, '回到主界面', 8000);
  // 被控端收到 release-all（或会话结束时自己松开）；这次会话没发过任何输入时被控端没有输入状态，不会记这一条
  const relOk = await got((e) => e.t === 'release-all', '被控端松开所有键', 3000).then(() => true, () => false);
  await D.calibrate(false);
  await waitFor(() => P.js(`const r = document.querySelector('#recent-list .device[data-id="${H.id}"]'); return r && !!r.querySelector('.presence.on')`), '最近连接显示在线', 10000);
  pass(relOk ? '被控端松开所有键' : '（这次会话没有发过输入，被控端没有要松开的键）', screencap('17-recent'));

  stepLog('从最近连接重新连接：输入对方新的验证码 → 出画面');
  await D.tapEl(false, `#recent-list .device[data-id="${H.id}"] .device-name`);
  await waitFor(async () => (await phase()) === 'auth', '验证码页', 20000);
  const code3 = await H.currentCode();
  await waitFor(() => fjs("return d.activeElement && d.activeElement.id === 'code-input'"), '验证码框获得焦点', 3000).catch(() => D.tapEl(true, '#code-input'));
  adb('shell', 'input', 'text', code3);
  await sleep(300);
  adb('shell', 'input', 'keyevent', 'KEYCODE_ENTER');
  await waitFor(async () => (await phase()) === 'streaming', '重新连接出画面', 30000);
  await sleep(1500);
  pass('', screencap('18-reconnected'));

  if (!process.env.PPDESK_ANDROID_SKIP_BG) {
    stepLog('远控中切到后台超过 1 分钟 → 自动断开；回到前台是主界面，并提示原因');
    adb('shell', 'input', 'keyevent', 'KEYCODE_HOME');
    const tBg = Date.now();
    await sleep(65 * 1000);
    adb('shell', 'am', 'start', '-n', `${PKG}/.MainActivity`);
    await waitFor(homeShown, '回到前台是主界面', 10000);
    const tip = await waitFor(async () => {
      const t = await P.js("const el = document.getElementById('toast'); return el.classList.contains('show') ? el.textContent : null");
      return t || null;
    }, '提示在后台太久已断开', 5000);
    assert(/后台|background|バックグラウンド/.test(tip), '提示：' + tip);
    metrics.bgDisconnectS = ((Date.now() - tBg) / 1000).toFixed(0);
    pass(`后台 ${metrics.bgDisconnectS}s 回来：主界面提示「${tip}」`, screencap('19-bg-disconnected'));
  } else {
    await D.calibrate(true);
    await showToolbar();
    await D.tapEl(true, '[data-act="disconnect"]');
    await D.tapEl(true, '#m-dialog [data-dlg="ok"]');
    await waitFor(homeShown, '断开后回到主界面', 8000);
  }

  // Capacitor 的 SystemBars 插件冷启动时页面还没有 document 就注入 safe area 变量，会打一条错误（框架自身，无影响）
  // 剪贴板是空的时 Capacitor 的 Clipboard.read 会被拒绝，调试版会把这次拒绝打成 console.error（platform.readClipboard 已按空串处理）
  const errs = P.errors.filter((e) => !/favicon|Error injecting safe area CSS|There is no data on the clipboard/.test(e));
  assert(!errs.length, '页面错误：' + errs.join('; '));
}

let failed = false;
try {
  await main();
  log(`安卓 APK 验收通过（${step} 个步骤），截图在 ${path.join(SHOTS, "android-*.png")}`);
} catch (e) {
  failed = true;
  console.error(`安卓验收失败（步骤 ${step}：${current}）：`, e && e.stack ? e.stack : e);
  screencap('failure');
} finally {
  console.log('\n结果：');
  for (const [s, r, shot] of results) console.log(`  - ${s}：${r}${shot ? `（${shot}）` : ''}`);
  console.log('实测：', JSON.stringify(metrics));
  try { adb('shell', 'settings', 'put', 'system', 'user_rotation', '0'); } catch (_) { /* ignore */ }
  for (const c of cleanups.reverse()) { try { await c(); } catch (_) { /* ignore */ } }
  fs.rmSync(TMP, { recursive: true, force: true });
}
process.exit(failed ? 1 : 0);
