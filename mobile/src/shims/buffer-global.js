// SPDX-License-Identifier: AGPL-3.0-only
// esbuild inject：给打包进来的桌面端模块（auth.js / signaling.js）提供 Node 的全局 Buffer
export { Buffer } from 'buffer';
