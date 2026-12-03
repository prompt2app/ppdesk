// 安装包检查（SPEC-RS §19）：Rust 预览版的 dmg / NSIS 安装包与 Electron 版 PP远程 并存、互不覆盖，第三方声明在包里。
//   mac：node desktop/tests/package-check.mjs --dmg <文件> [--arch arm64|x64] [--launch]
//     挂载 dmg（只读、不弹 Finder）→ 核对 .app 名、Info.plist（CFBundleIdentifier / CFBundleName / CFBundleExecutable / 版本、权限用途说明）、
//     THIRD_PARTY_NOTICES.txt（含 libvpx LICENSE / PATENTS）与 LICENSE、可执行文件架构、ad-hoc 签名、dmg 里的 /Applications 链接；
//     --launch：把 .app 复制到临时目录后启动一次（--hidden，信令指向不存在的本机端口，不在线上服务器注册设备），
//     核对日志写在新的配置目录 ~/Library/Application Support/dev.prompt2app.ppdesk.rs、Electron 版的 PP远程 目录没被改动，然后只停自己启动的进程。
//   Windows：node desktop/tests/package-check.mjs --nsis <文件> [--launch]
//     静默安装到临时目录（/S /D=）→ 核对 PPDeskRS.exe、THIRD_PARTY_NOTICES.txt、LICENSE、卸载项（HKCU …\Uninstall\PP远程 Rust预览版）、
//     快捷方式名；--launch 同上（配置目录 %APPDATA%\dev.prompt2app.ppdesk.rs）；最后静默卸载，核对卸载项与程序文件都已删除。
//     不碰已安装的 Electron 版（它的安装目录、卸载项、%APPDATA%\PP远程 只读不写）。
// 退出码 0 = 全部通过。结果追加到 $GITHUB_STEP_SUMMARY（若有）。
import { spawn, spawnSync } from 'node:child_process';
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
  const re = new RegExp(`${PRODUCT} ${VERSION.replace(/\./g, '\\.')} Rust预览版（${ID.replace(/\./g, '\\.')}）启动`);
  const line = await waitFor(() => readOr(logFile).slice(logBefore).split('\n').find((l) => re.test(l)), 30000);
  check(!!line, `启动后日志写在新配置目录 ${logFile}${line ? '：' + line.slice(0, 160) : exited ? `（进程已退出 ${exited}）` : '（30 秒内没有启动行）'}`);
  check(line && line.includes(dataDir), 'userData 是预览版自己的目录');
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
    check(pl('CFBundleExecutable') === BIN, `CFBundleExecutable = ${pl('CFBundleExecutable')}`);
    check(pl('CFBundleShortVersionString') === VERSION, `版本 ${pl('CFBundleShortVersionString')}`);
    check(pl('NSScreenCaptureUsageDescription').startsWith(PRODUCT), `屏幕录制用途说明：${pl('NSScreenCaptureUsageDescription')}`);
    check(pl('LSMinimumSystemVersion') === '12.3', `最低系统 ${pl('LSMinimumSystemVersion')}`);
    const exe = path.join(app, 'Contents', 'MacOS', BIN);
    const archs = sh('lipo', ['-archs', exe]).stdout.trim();
    check(archs.split(/\s+/).includes(arch === 'x64' ? 'x86_64' : 'arm64'), `可执行文件架构 ${archs}（期望 ${arch}）`);
    checkVpx(exe);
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
  const lnk = ps(`@(Get-ChildItem ([Environment]::GetFolderPath('Programs')), ([Environment]::GetFolderPath('Desktop')) -Recurse -Filter *.lnk -ErrorAction SilentlyContinue | ? { $_.Name -like '*Rust*' } | % { $_.FullName }) -join ';'`);
  console.log(`  快捷方式：${lnk || '（无）'}`);
  check(!lnk || lnk.split(';').every((f) => path.basename(f) === `${PRODUCT}.lnk`), '快捷方式名不与 Electron 版的「PP远程.lnk」相同');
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
  else throw new Error('用法：--dmg <文件> [--arch arm64|x64] [--launch] | --nsis <文件> [--launch]');
  const bad = results.filter(([ok]) => !ok);
  const summary = `### 安装包检查 ${path.basename(opt('--dmg') || opt('--nsis'))}：${results.length - bad.length}/${results.length} 通过\n\n` +
    results.map(([ok, m]) => `- ${ok ? '✓' : '✗'} ${m}`).join('\n') + '\n';
  if (process.env.GITHUB_STEP_SUMMARY) fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary);
  console.log(bad.length ? `失败 ${bad.length} 项` : '全部通过');
  process.exit(bad.length ? 1 : 0);
}
main().catch((e) => {
  console.error(e);
  process.exit(1);
});
