// SPDX-License-Identifier: AGPL-3.0-only
// 把手机端「主进程」（src/core/index.js，含桌面端 auth.js / signaling.js）按 www/ 的同一套配置打包，
// 放进一个**没有 Node 的 require / crypto / Buffer** 的 vm 沙箱里执行——与 Android WebView 里的运行条件一致
// （只有 WebCrypto 的 getRandomValues、TextEncoder、BigInt）。返回沙箱里的 PPCore。
'use strict';
const vm = require('node:vm');
const path = require('node:path');
const esbuild = require('esbuild');

let cached = null;

function buildCoreSource() {
  const MOBILE = path.resolve(__dirname, '..', '..');
  const r = esbuild.buildSync({
    bundle: true,
    platform: 'browser',
    target: ['chrome100'],
    alias: { crypto: path.join(MOBILE, 'src', 'shims', 'crypto.js') },
    inject: [path.join(MOBILE, 'src', 'shims', 'buffer-global.js')],
    nodePaths: [path.join(MOBILE, 'node_modules')],
    entryPoints: [path.join(MOBILE, 'src', 'core', 'index.js')],
    format: 'iife',
    globalName: 'PPCore',
    write: false,
    logLevel: 'error',
  });
  return r.outputFiles[0].text;
}

function checkedSource() {
  const src = buildCoreSource();
  if (/\brequire\(["'](crypto|buffer|events)["']\)/.test(src)) throw new Error('打包结果里还有 Node 内置模块的 require');
  return src;
}

/**
 * 在当前 realm 里执行，但把 require / module / exports / process / Buffer / global 都遮蔽成 undefined：
 * 打包结果碰不到 Node 的任何能力，只能用 WebView 里也有的全局（globalThis.crypto = WebCrypto、TextEncoder、BigInt）。
 * 同一 realm 便于直接拿桌面端的单元测试（deepStrictEqual 会比较原型）来测。
 */
function loadCore() {
  if (cached) return cached;
  const src = checkedSource();
  // eslint-disable-next-line no-new-func
  const fn = new Function('require', 'module', 'exports', 'process', 'Buffer', 'global', '__dirname', '__filename', src + '\n;return PPCore;');
  cached = fn();
  return cached;
}

/** 在完全隔离的 vm 沙箱里执行（只给 WebCrypto 随机数、TextEncoder、定时器） */
function loadCoreIsolated() {
  const src = checkedSource();
  const sandbox = {
    crypto: { getRandomValues: (a) => globalThis.crypto.getRandomValues(a), randomUUID: () => globalThis.crypto.randomUUID() },
    TextEncoder,
    TextDecoder,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
  };
  vm.createContext(sandbox);
  vm.runInContext(src, sandbox, { filename: 'www/js/core.js' });
  return sandbox.PPCore;
}

module.exports = { loadCore, loadCoreIsolated, buildCoreSource };
