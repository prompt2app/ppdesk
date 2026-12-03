// Rust 预览版独立图标（与 Electron 版「PP远程」一眼区分）：同一个「对扣双P」，下半个 P 由电光黄改成**橙色**，
// 右下角加白边橙底的「RS」角标。由 build/icon.svg 派生，生成：
//   desktop/src-tauri/icons/icon.png（512）、128x128.png、128x128@2x.png、32x32.png、icon.icns（mac）、icon.ico（Windows，底板铺满）
// 托盘图标用 default_window_icon，跟着变。用法（仓库根目录 npm ci 之后）：node desktop/scripts/build-rs-icons.mjs
import { chromium } from 'playwright';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const ROOT = path.resolve(DESKTOP, '..');
const OUT = path.join(DESKTOP, 'src-tauri', 'icons');
const base = fs.readFileSync(path.join(ROOT, 'build', 'icon.svg'), 'utf8');

export const ORANGE_A = '#FF9A3C';
export const ORANGE_B = '#F2541B';

/** 把电光黄换成橙色，返回 { defs, body }（去掉外层 svg） */
function rsMark() {
  const svg = base
    .replace('<stop offset="0" stop-color="#FFE14D"/>', `<stop offset="0" stop-color="${ORANGE_A}"/>`)
    .replace('<stop offset="1" stop-color="#FFC400"/>', `<stop offset="1" stop-color="${ORANGE_B}"/>`);
  if (svg === base) throw new Error('build/icon.svg 里找不到电光黄渐变');
  return svg.replace(/^[\s\S]*?<svg[^>]*>/, '').replace(/<\/svg>\s*$/, '');
}

/** 「RS」角标：白边橙底圆角条 */
function badge(x, y, w, h) {
  const r = h / 2;
  const fs = Math.round(h * 0.62);
  return `<g>
    <rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${r}" fill="#FFFFFF"/>
    <rect x="${x + h * 0.08}" y="${y + h * 0.08}" width="${w - h * 0.16}" height="${h * 0.84}" rx="${r * 0.84}" fill="${ORANGE_B}"/>
    <text x="${x + w / 2}" y="${y + h / 2}" text-anchor="middle" dominant-baseline="central" fill="#FFFFFF"
      font-family="'Arial Black', 'Helvetica Neue', Arial, sans-serif" font-weight="900" font-size="${fs}" letter-spacing="${Math.round(fs * 0.04)}">RS</text>
  </g>`;
}

// mac：保留 Apple 网格边距，角标压在底板右下角、伸出一点
const iconMac = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">${rsMark()}${badge(548, 772, 420, 210)}</svg>`;
// Windows：底板铺满画布（与 Electron 版 icon-win 相同做法），角标在右下角画布内
const iconWin = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024"><g transform="scale(1.2427) translate(-100 -100)">${rsMark()}</g>${badge(524, 744, 480, 260)}</svg>`;

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-rs-icons-'));
const b64 = (s) => 'data:image/svg+xml;base64,' + Buffer.from(s).toString('base64');
const browser = await chromium.launch();
const page = await browser.newPage({ deviceScaleFactor: 1 });
async function render(svg, size, out) {
  await page.setViewportSize({ width: size, height: size });
  await page.setContent(`<html><body style="margin:0;background:transparent"><img id="i" src="${b64(svg)}" width="${size}" height="${size}" style="display:block"></body></html>`);
  await page.waitForFunction(() => document.getElementById('i').complete);
  await page.screenshot({ path: out, omitBackground: true, clip: { x: 0, y: 0, width: size, height: size } });
}
await render(iconMac, 1024, path.join(tmp, 'mac.png'));
await render(iconWin, 1024, path.join(tmp, 'win.png'));
await browser.close();

function tauriIcon(src, dir) {
  const r = spawnSync('npx', ['--no-install', 'tauri', 'icon', src, '-o', dir], { cwd: DESKTOP, stdio: 'inherit' });
  if (r.status !== 0) throw new Error('tauri icon 失败');
}
tauriIcon(path.join(tmp, 'mac.png'), path.join(tmp, 'mac'));
tauriIcon(path.join(tmp, 'win.png'), path.join(tmp, 'win'));
for (const f of ['icon.png', '32x32.png', '128x128.png', '128x128@2x.png', 'icon.icns']) {
  fs.copyFileSync(path.join(tmp, 'mac', f), path.join(OUT, f));
}
fs.copyFileSync(path.join(tmp, 'win', 'icon.ico'), path.join(OUT, 'icon.ico'));
console.log('已生成 Rust 预览版图标 →', path.relative(ROOT, OUT));
