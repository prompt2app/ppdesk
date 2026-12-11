// 安装包检查（SPEC-RS §19）：PP远程 Rust 的 dmg / NSIS 安装包与 Electron 版 PP远程 并存、互不覆盖，第三方声明在包里。
//   mac：node desktop/tests/package-check.mjs --dmg <文件> [--arch arm64|x64] [--launch]
//     挂载 dmg（只读、不弹 Finder）→ 核对 .app 名、Info.plist（CFBundleIdentifier / CFBundleName / CFBundleExecutable / 版本、权限用途说明）、
//     THIRD_PARTY_NOTICES.txt（含 libvpx LICENSE / PATENTS）与 LICENSE、可执行文件架构、ad-hoc 签名、dmg 里的 /Applications 链接；
//     --launch：把 .app 复制到临时目录后启动一次（--hidden，信令指向不存在的本机端口，不在线上服务器注册设备），
//     核对日志写在新的配置目录 ~/Library/Application Support/dev.prompt2app.ppdesk.rs、Electron 版的 PP远程 目录没被改动，然后只停自己启动的进程。
//   Windows：node desktop/tests/package-check.mjs --nsis <文件> [--launch]
//     静默安装到临时目录（/S /D=）→ 核对 PPDeskRS.exe、THIRD_PARTY_NOTICES.txt、LICENSE、卸载项（HKCU …\Uninstall\PP远程 Rust）、
//     快捷方式名；--launch 同上（配置目录 %APPDATA%\dev.prompt2app.ppdesk.rs）；最后静默卸载，核对卸载项与程序文件都已删除。
//     不碰已安装的 Electron 版（它的安装目录、卸载项、%APPDATA%\PP远程 只读不写）。
//   静态：node desktop/tests/package-check.mjs --static（只查 tauri.conf、图标与 Electron 版不同且带橙色「RS」角标、界面里的应用名）
// 退出码 0 = 全部通过。结果追加到 $GITHUB_STEP_SUMMARY（若有）。
import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import zlib from 'node:zlib';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const CONF = JSON.parse(fs.readFileSync(path.join(DESKTOP, 'src-tauri', 'tauri.conf.json'), 'utf8'));
const PRODUCT = CONF.productName;
const ID = CONF.identifier;
const BIN = CONF.mainBinaryName;
const VERSION = CONF.version;
// Electron 版（根目录 package.json 的 build 段）
const EL = JSON.parse(fs.readFileSync(path.join(DESKTOP, '..', 'package.json'), 'utf8')).build;

const args = process.argv.slice(2);
const opt = (k) => {
  const i = args.indexOf(k);
  return i >= 0 ? args[i + 1] : undefined;
};
const LAUNCH = args.includes('--launch');
const results = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function check(cond, msg) {
  results.push([!!cond, msg]);
  console.log(`${cond ? '  ✓' : '  ✗'} ${msg}`);
}
function sh(cmd, a, o = {}) {
  const r = spawnSync(cmd, a, { encoding: 'utf8', ...o });
  if (r.error) throw r.error;
  return r;
}
async function waitFor(fn, timeout, interval = 250) {
  const start = Date.now();
  while (Date.now() - start < timeout) {
    const v = fn();
    if (v) return v;
    await sleep(interval);
  }
  return null;
}
function readOr(p) {
  try {
    return fs.readFileSync(p, 'utf8');
  } catch (_) {
    return '';
  }
}
function mtime(p) {
  try {
    return fs.statSync(p).mtimeMs;
  } catch (_) {
    return null;
  }
}

check(PRODUCT !== EL.productName && ID !== EL.appId && BIN !== EL.productName, `tauri.conf.json：${PRODUCT} / ${ID} / ${BIN} 与 Electron 版 ${EL.productName} / ${EL.appId} 都不同`);

// ---------------------------------------------------------------- 图标与界面里的应用名（与 Electron 版区分）
const sha = (p) => crypto.createHash('sha256').update(fs.readFileSync(p)).digest('hex');

/** 解 8 位 RGBA 非交错 PNG（tauri icon 的输出就是这种），返回 {w, h, px} */
function decodePng(buf) {
  let off = 8;
  let w = 0, h = 0, depth = 0, ctype = 0;
  const idat = [];
  while (off < buf.length) {
    const len = buf.readUInt32BE(off);
    const type = buf.toString('latin1', off + 4, off + 8);
    const data = buf.subarray(off + 8, off + 8 + len);
    if (type === 'IHDR') { w = data.readUInt32BE(0); h = data.readUInt32BE(4); depth = data[8]; ctype = data[9]; }
    if (type === 'IDAT') idat.push(data);
    off += 12 + len;
  }
  if (depth !== 8 || ctype !== 6) throw new Error(`只支持 8 位 RGBA PNG（depth ${depth} type ${ctype}）`);
  const raw = zlib.inflateSync(Buffer.concat(idat));
  const stride = w * 4;
  const px = Buffer.alloc(h * stride);
  for (let y = 0; y < h; y++) {
    const f = raw[y * (stride + 1)];
    const line = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    for (let x = 0; x < stride; x++) {
      const a = x >= 4 ? px[y * stride + x - 4] : 0;
      const b = y > 0 ? px[(y - 1) * stride + x] : 0;
      const c = x >= 4 && y > 0 ? px[(y - 1) * stride + x - 4] : 0;
      let v = line[x];
      if (f === 1) v += a;
      else if (f === 2) v += b;
      else if (f === 3) v += (a + b) >> 1;
      else if (f === 4) { const p = a + b - c; const pa = Math.abs(p - a), pb = Math.abs(p - b), pc = Math.abs(p - c); v += pa <= pb && pa <= pc ? a : pb <= pc ? b : c; }
      px[y * stride + x] = v & 255;
    }
  }
  return { w, h, px };
}
/** 橙色像素占比；corner = 只看右下角（x ≥ 一半、y ≥ 60%，「RS」角标所在） */
function orangeRatio(file, corner = false) {
  const { w, h, px } = decodePng(fs.readFileSync(file));
  let n = 0, all = 0;
  for (let i = 0; i < w * h; i++) {
    if (corner && ((i % w) < w / 2 || Math.floor(i / w) < h * 0.6)) continue;
    const [r, g, b, a] = [px[i * 4], px[i * 4 + 1], px[i * 4 + 2], px[i * 4 + 3]];
    if (a < 128) continue;
    all++;
    if (r > 200 && g > 60 && g < 170 && b < 90) n++;
  }
  return all ? n / all : 0;
}

function checkBranding() {
  const ICONS = path.join(DESKTOP, 'src-tauri', 'icons');
  const EL_BUILD = path.join(DESKTOP, '..', 'build');
  const elIcons = fs.readdirSync(EL_BUILD).filter((f) => /\.(png|icns|ico)$/.test(f)).map((f) => sha(path.join(EL_BUILD, f)));
  const mine = ['icon.png', '32x32.png', '128x128.png', '128x128@2x.png', 'icon.icns', 'icon.ico'];
  check(mine.every((f) => fs.existsSync(path.join(ICONS, f)) && !elIcons.includes(sha(path.join(ICONS, f)))), `PP远程 Rust 图标（${mine.join(' / ')}）与 Electron 版 build/ 下的图标都不同`);
  for (const f of ['32x32.png', '128x128.png']) {
    const r = orangeRatio(path.join(ICONS, f), true);
    check(r > 0.2, `${f} 右下角有橙色「RS」角标（右下角橙色像素 ${(r * 100).toFixed(0)}%）`);
  }
  check(orangeRatio(path.join(EL_BUILD, 'icon.png'), true) < 0.02, 'Electron 版图标右下角没有橙色（两者一眼能区分）');
  const ui = (f) => fs.readFileSync(path.join(DESKTOP, 'ui', f), 'utf8');
  check(/ED\.appName/.test(ui('viewer/viewer.js')) && /appName: boot\.appName/.test(ui('bridge/ppdesk-bridge.js')), '查看窗口标题用壳提供的应用名（显示「' + PRODUCT + '」）');
  check(!/为PP远程开启|勾选「PP远程」/.test(ui('app/app.js')) && /APP_NAME/.test(ui('app/app.js')), 'mac 授权提示里的应用名用壳提供的名字');
  check(/"appName": crate::brand::DISPLAY_NAME/.test(fs.readFileSync(path.join(DESKTOP, 'src-tauri', 'src', 'ui.rs'), 'utf8')), '壳把 brand::DISPLAY_NAME（中文为主）注入页面（__PPDESK_BOOT__.appName）');
}
checkBranding();

function checkNotices(dir) {
  const notices = readOr(path.join(dir, 'THIRD_PARTY_NOTICES.txt'));
  check(/libvpx 1\.\d+\.\d+/.test(notices) && notices.includes('[PATENTS]') && notices.includes('The WebM Project'), `THIRD_PARTY_NOTICES.txt 在包里且含 libvpx LICENSE / PATENTS（${(notices.length / 1024).toFixed(0)} KB）`);
  check(readOr(path.join(dir, 'LICENSE')).includes('GNU AFFERO GENERAL PUBLIC LICENSE'), 'LICENSE（AGPL-3.0）在包里');
}

/** 可执行文件里链接了 libvpx（VP8 解码，原生控制端看 Electron 被控端的画面要用） */
function checkVpx(exe) {
  const m = fs.readFileSync(exe).toString('latin1').match(/WebM Project VP8 Decoder v[\d.]+/);
  check(!!m, `可执行文件链接了 libvpx：${m ? m[0] : '没找到'}`);
}

/** 最低系统 12.3 上没有的系统框架（macOS 13+ 才有）必须弱链接，否则 12.x 一启动就被 dyld 杀掉（issue #1）。
 *  构建机是新系统，--launch 测不出来，只能静态看加载命令 */
const MAC13_FRAMEWORKS = ['MetalFX', 'AppIntents', 'SwiftData', 'Charts'];
function checkMacLinks(exe) {
  const lines = sh('otool', ['-L', exe]).stdout.split('\n');
  const bad = lines.filter((l) => MAC13_FRAMEWORKS.some((f) => l.includes(`/${f}.framework/`)) && !/, weak\)/.test(l)).map((l) => l.trim().split(' ')[0]);
  check(bad.length === 0, bad.length ? `这些框架 macOS 12 没有却是强链接：${bad.join(', ')}` : '没有强链接 macOS 13+ 才有的系统框架');
}

/** 启动一次（--hidden），等新配置目录里的日志出现启动行；Electron 的配置目录不变；只停自己的进程 */
async function launchOnce(exe, configBase) {
  const dataDir = path.join(configBase, ID);
  const logFile = path.join(dataDir, 'logs', 'ppdesk.log');
  const elConfig = path.join(configBase, EL.productName, 'config.json');
  const elBefore = mtime(elConfig);
  const logBefore = readOr(logFile).length;
  const env = { ...process.env, PPDESK_SERVER: process.env.PKG_SERVER || 'ws://127.0.0.1:9' };
  delete env.PPDESK_USER_DATA;
  const p = spawn(exe, ['--hidden'], { env, stdio: 'ignore' });
  let exited = null;
  p.on('exit', (c, s) => (exited = `${c ?? s}`));
  const re = new RegExp(`${PRODUCT} ${VERSION.replace(/\./g, '\\.')}（${ID.replace(/\./g, '\\.')}）启动`);
  const line = await waitFor(() => readOr(logFile).slice(logBefore).split('\n').find((l) => re.test(l)), 30000);
  check(!!line, `启动后日志写在新配置目录 ${logFile}${line ? '：' + line.slice(0, 160) : exited ? `（进程已退出 ${exited}）` : '（30 秒内没有启动行）'}`);
  check(line && line.includes(dataDir), 'userData 是 Rust 版自己的目录（' + ID + '）');
  await sleep(2000);
  check(exited === null, `启动 2 秒后进程仍在运行${exited ? `（已退出 ${exited}）` : ''}`);
  check(fs.existsSync(path.join(dataDir, 'config.json')), '新配置目录里生成了 config.json');
  check(mtime(elConfig) === elBefore, `Electron 版配置 ${elConfig} 未被改动${elBefore === null ? '（本机没有）' : ''}`);
  if (exited === null) {
    if (process.platform === 'win32') sh('taskkill', ['/PID', String(p.pid), '/T', '/F']);
    else p.kill('SIGTERM');
    await waitFor(() => exited !== null, 10000);
    if (exited === null) p.kill('SIGKILL');
  }
}

async function checkDmg(dmg) {
  const arch = opt('--arch') || (process.arch === 'arm64' ? 'arm64' : 'x64');
  const mnt = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-dmg-'));
  const sla = /Software License Agreement: true/.test(sh('hdiutil', ['imageinfo', dmg]).stdout);
  check(!sla, 'dmg 没有「软件许可协议」点击同意（与 Electron 版一致）');
  // 万一带了许可协议：PAGER=cat + 输入 Y 让 hdiutil 继续，后面的检查照做
  const r = sh('hdiutil', ['attach', '-nobrowse', '-readonly', '-noautoopen', '-mountpoint', mnt, dmg], { input: 'Y\n', env: { ...process.env, PAGER: 'cat' } });
  if (r.status !== 0) throw new Error('hdiutil attach 失败：' + r.stderr);
  let tmpApp = null;
  try {
    const apps = fs.readdirSync(mnt).filter((f) => f.endsWith('.app'));
    check(apps.length === 1 && apps[0] === `${PRODUCT}.app`, `dmg 里只有「${PRODUCT}.app」（不是 ${EL.productName}.app）：${apps.join(', ')}`);
    const link = path.join(mnt, 'Applications');
    check(fs.existsSync(link) && fs.lstatSync(link).isSymbolicLink(), 'dmg 里有 /Applications 链接');
    const app = path.join(mnt, apps[0] || '');
    const plist = path.join(app, 'Contents', 'Info.plist');
    const pl = (k) => sh('plutil', ['-extract', k, 'raw', '-o', '-', plist]).stdout.trim();
    check(pl('CFBundleIdentifier') === ID && ID !== EL.appId, `CFBundleIdentifier = ${pl('CFBundleIdentifier')}（Electron 版 ${EL.appId}）`);
    check(pl('CFBundleName') === PRODUCT && pl('CFBundleName') !== EL.productName, `CFBundleName = ${pl('CFBundleName')}`);
    const icns = path.join(app, 'Contents', 'Resources', pl('CFBundleIconFile').replace(/(\.icns)?$/, '.icns'));
    check(fs.existsSync(icns) && sha(icns) === sha(path.join(DESKTOP, 'src-tauri', 'icons', 'icon.icns')), `App 图标是带橙色「RS」角标的 Rust 版图标（${path.basename(icns)}）`);
    check(pl('CFBundleExecutable') === BIN, `CFBundleExecutable = ${pl('CFBundleExecutable')}`);
    check(pl('CFBundleShortVersionString') === VERSION, `版本 ${pl('CFBundleShortVersionString')}`);
    // 用途说明用界面显示名（用户定：中文「PP远程」为主）
    check(pl('NSScreenCaptureUsageDescription').startsWith('PP远程'), `屏幕录制用途说明：${pl('NSScreenCaptureUsageDescription')}`);
    check(pl('LSMinimumSystemVersion') === '12.3', `最低系统 ${pl('LSMinimumSystemVersion')}`);
    const exe = path.join(app, 'Contents', 'MacOS', BIN);
    const archs = sh('lipo', ['-archs', exe]).stdout.trim();
    check(archs.split(/\s+/).includes(arch === 'x64' ? 'x86_64' : 'arm64'), `可执行文件架构 ${archs}（期望 ${arch}）`);
    checkVpx(exe);
    checkMacLinks(exe);
    const cs = sh('codesign', ['-dv', app]).stderr;
    check(/Signature=adhoc/.test(cs) || /Authority=/.test(cs), `签名：${(cs.match(/Signature=\S+|Authority=[^\n]+/) || ['?'])[0]}`);
    check(sh('codesign', ['--verify', '--deep', '--strict', app]).status === 0, 'codesign --verify --deep --strict 通过');
    checkNotices(path.join(app, 'Contents', 'Resources'));
    const sizeMb = fs.statSync(dmg).size / 1048576;
    check(sizeMb < 40, `dmg 体积 ${sizeMb.toFixed(1)} MB`);
    if (LAUNCH) {
      if (arch === 'x64' && process.arch === 'arm64' && sh('arch', ['-x86_64', '/usr/bin/true']).status !== 0) {
        console.log('  - 本机没有 Rosetta，跳过 x64 启动');
      } else {
        const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-app-'));
        tmpApp = path.join(dir, `${PRODUCT}.app`);
        sh('ditto', [app, tmpApp]);
        await launchOnce(path.join(tmpApp, 'Contents', 'MacOS', BIN), path.join(os.homedir(), 'Library', 'Application Support'));
      }
    }
  } finally {
    sh('hdiutil', ['detach', mnt, '-quiet']);
    if (tmpApp) fs.rmSync(path.dirname(tmpApp), { recursive: true, force: true });
  }
}

/** PowerShell（UTF-8 输出；脚本经 -EncodedCommand 传，中文不乱码） */
function ps(script) {
  const full = `[Console]::OutputEncoding = [Text.Encoding]::UTF8; $ErrorActionPreference = 'Stop'; ${script}`;
  const r = sh('powershell', ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(full, 'utf16le').toString('base64')]);
  if (r.status !== 0) throw new Error('PowerShell 失败：' + r.stderr);
  return r.stdout.trim();
}
const UNINST = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall';
function uninstallEntries() {
  const out = ps(`@(Get-ChildItem '${UNINST}' -ErrorAction SilentlyContinue | % { $p = Get-ItemProperty $_.PSPath; [pscustomobject]@{ key = $_.PSChildName; name = $p.DisplayName; dir = $p.InstallLocation; uninst = $p.UninstallString } }) | ConvertTo-Json -Compress`);
  if (!out) return [];
  const v = JSON.parse(out);
  return Array.isArray(v) ? v : [v];
}

async function checkNsis(exe) {
  const sizeMb = fs.statSync(exe).size / 1048576;
  check(sizeMb < 40, `安装包体积 ${sizeMb.toFixed(1)} MB`);
  const before = uninstallEntries();
  const deskLnk = path.join(ps(`[Environment]::GetFolderPath('Desktop')`), `${PRODUCT}.lnk`);
  const hadDeskLnk = fs.existsSync(deskLnk);
  const elEntries = before.filter((e) => e.name && e.name.startsWith(EL.productName) && !e.name.includes('Rust'));
  const inst = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-nsis-'));
  const target = path.join(inst, PRODUCT);
  // NSIS 的 /D= 必须是最后一个参数、不加引号
  const r = spawnSync(exe, ['/S', `/D=${target}`], { stdio: 'inherit', windowsVerbatimArguments: true });
  check(r.status === 0, `静默安装退出码 ${r.status}`);
  const exePath = path.join(target, `${BIN}.exe`);
  check(await waitFor(() => fs.existsSync(exePath), 60000), `安装出 ${exePath}`);
  check(!fs.existsSync(path.join(target, `${EL.productName}.exe`)), `安装目录里没有 ${EL.productName}.exe`);
  if (fs.existsSync(exePath)) checkVpx(exePath);
  checkNotices(target);
  const after = uninstallEntries();
  const mine = after.filter((e) => e.name && e.name.includes(PRODUCT));
  check(mine.length === 1 && mine[0].key === PRODUCT, `卸载项 HKCU\\…\\Uninstall\\${mine[0]?.key}（DisplayName ${mine[0]?.name}）`);
  const elAfter = after.filter((e) => e.name && e.name.startsWith(EL.productName) && !e.name.includes('Rust'));
  check(JSON.stringify(elAfter) === JSON.stringify(elEntries), `Electron 版卸载项未变（${elEntries.length} 个：${elEntries.map((e) => e.key).join(', ') || '本机没装'}）`);
  const lnk = ps(`@(Get-ChildItem ([Environment]::GetFolderPath('Programs')), ([Environment]::GetFolderPath('Desktop')) -Recurse -Filter *.lnk -ErrorAction SilentlyContinue | ? { $_.Name -like '*${PRODUCT}*' -or $_.Name -like '*Rust*' } | % { $_.FullName }) -join ';'`);
  console.log(`  快捷方式：${lnk || '（无）'}`);
  check(!lnk || lnk.split(';').every((f) => path.basename(f) === `${PRODUCT}.lnk`), '快捷方式名不与 Electron 版的「PP远程.lnk」相同');
  check(hadDeskLnk || !fs.existsSync(deskLnk), `静默安装（/S）没有新建桌面快捷方式${hadDeskLnk ? '（本来就有，保留）' : ''}（installerHooks：windows/hooks.nsh）`);
  if (LAUNCH) await launchOnce(exePath, process.env.APPDATA);
  // 静默卸载（卸载程序把自己复制到临时目录后异步执行）
  const un = path.join(target, 'uninstall.exe');
  check(fs.existsSync(un), '有 uninstall.exe');
  spawnSync(un, ['/S'], { stdio: 'inherit' });
  check(await waitFor(() => !fs.existsSync(exePath), 60000), '卸载后程序文件已删除');
  check(await waitFor(() => !uninstallEntries().some((e) => e.name && e.name.includes(PRODUCT)), 30000), '卸载后卸载项已删除');
  const elFinal = uninstallEntries().filter((e) => e.name && e.name.startsWith(EL.productName) && !e.name.includes('Rust'));
  check(JSON.stringify(elFinal) === JSON.stringify(elEntries), 'Electron 版卸载项仍在且未变');
  fs.rmSync(inst, { recursive: true, force: true });
}

async function main() {
  if (opt('--dmg')) await checkDmg(path.resolve(opt('--dmg')));
  else if (opt('--nsis')) await checkNsis(path.resolve(opt('--nsis')));
  else if (!args.includes('--static')) throw new Error('用法：--dmg <文件> [--arch arm64|x64] [--launch] | --nsis <文件> [--launch] | --static（只查配置、图标、界面应用名）');
  const bad = results.filter(([ok]) => !ok);
  const summary = `### 安装包检查 ${path.basename(opt('--dmg') || opt('--nsis') || 'static')}：${results.length - bad.length}/${results.length} 通过\n\n` +
    results.map(([ok, m]) => `- ${ok ? '✓' : '✗'} ${m}`).join('\n') + '\n';
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary);
  console.log(bad.length ? `失败 ${bad.length} 项` : '全部通过');
  process.exit(bad.length ? 1 : 0);
}
main().catch((e) => {
  console.error(e);
  process.exit(1);
});
