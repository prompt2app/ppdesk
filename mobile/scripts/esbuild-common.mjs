// SPDX-License-Identifier: AGPL-3.0-only
// 打包桌面端 Node 模块（src/main/auth.js、signaling.js）给 WebView 用的公共配置：
// require('crypto') → src/shims/crypto.js（@noble/hashes + WebCrypto 随机数），全局 Buffer → buffer 包，events → events 包。
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const MOBILE = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const ROOT = path.resolve(MOBILE, '..');

export function nodeShimOptions() {
  return {
    bundle: true,
    platform: 'browser',
    target: ['chrome100'],
    alias: { crypto: path.join(MOBILE, 'src', 'shims', 'crypto.js') },
    inject: [path.join(MOBILE, 'src', 'shims', 'buffer-global.js')],
    // 桌面端源码在 mobile/ 外面，依赖（buffer / events / @noble/hashes）从 mobile/node_modules 解析
    nodePaths: [path.join(MOBILE, 'node_modules')],
    legalComments: 'eof',
    logLevel: 'warning',
  };
}
