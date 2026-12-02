// SPDX-License-Identifier: AGPL-3.0-only
// 用桌面端的图标（src/renderer/assets/logo.svg）生成安卓启动图标（各密度的 ic_launcher / 圆形 / 自适应图标前景）。
// 图标改了再跑一次：node scripts/icons.mjs（需要仓库根目录装好 playwright，用无界面浏览器把 SVG 渲染成 PNG）
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { MOBILE, ROOT } from './esbuild-common.mjs';

const { chromium } = createRequire(path.join(ROOT, 'package.json'))('playwright');
const svg = fs.readFileSync(path.join(ROOT, 'src', 'renderer', 'assets', 'logo.svg'), 'utf8');
const RES = path.join(MOBILE, 'android', 'app', 'src', 'main', 'res');
const DENS = { mdpi: 1, hdpi: 1.5, xhdpi: 2, xxhdpi: 3, xxxhdpi: 4 };
const BG = '#101217'; // 自适应图标背景：与图标底板深色一致

const browser = await chromium.launch({ headless: true });
const page = await browser.newPage();
async function render(file, size, html) {
  await page.setViewportSize({ width: size, height: size });
  await page.setContent(`<!DOCTYPE html><html><body style="margin:0;background:transparent">${html}</body></html>`);
  await page.screenshot({ path: file, omitBackground: true, clip: { x: 0, y: 0, width: size, height: size } });
}
const img = (px, extra = '') => `<div style="width:${px}px;height:${px}px;${extra}">${svg.replace('<svg ', `<svg style="width:${px}px;height:${px}px;display:block" `)}</div>`;
for (const [d, k] of Object.entries(DENS)) {
  const dir = path.join(RES, `mipmap-${d}`);
  const s = Math.round(48 * k);
  await render(path.join(dir, 'ic_launcher.png'), s, img(s));
  await render(path.join(dir, 'ic_launcher_round.png'), s, img(s, 'border-radius:50%;overflow:hidden'));
  // 自适应图标：108dp 画布，安全区是中间 66dp；图标底板本身是深色圆角方块，放大到铺满安全区外一圈
  const f = Math.round(108 * k);
  const inner = Math.round(f * 0.74);
  const off = Math.round((f - inner) / 2);
  await render(path.join(dir, 'ic_launcher_foreground.png'), f, `<div style="position:absolute;left:${off}px;top:${off}px">${img(inner)}</div>`);
}
// 启动画面（drawable*/splash.png，替换 Capacitor 默认图）：浅灰底 + 居中图标，尺寸沿用原文件
const SPLASH_BG = '#f5f5f7';
for (const dir of fs.readdirSync(RES).filter((n) => /^drawable/.test(n))) {
  const file = path.join(RES, dir, 'splash.png');
  if (!fs.existsSync(file)) continue;
  const b = fs.readFileSync(file);
  const w = b.readUInt32BE(16);
  const h = b.readUInt32BE(20);
  const icon = Math.round(Math.min(w, h) * 0.28);
  await page.setViewportSize({ width: w, height: h });
  await page.setContent(`<!DOCTYPE html><html><body style="margin:0;width:${w}px;height:${h}px;background:${SPLASH_BG};display:flex;align-items:center;justify-content:center">${img(icon)}</body></html>`);
  await page.screenshot({ path: file, clip: { x: 0, y: 0, width: w, height: h } });
}
await browser.close();
fs.writeFileSync(path.join(RES, 'values', 'ic_launcher_background.xml'),
  `<?xml version="1.0" encoding="utf-8"?>\n<resources>\n    <color name="ic_launcher_background">${BG}</color>\n</resources>\n`);
console.log('[icons] 已生成安卓启动图标');
