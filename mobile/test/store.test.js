// SPDX-License-Identifier: AGPL-3.0-only
// 默认信令服务器：正式构建永远是 wss://desk.prompt2app.dev；只有本地联调构建（sync.mjs --dev --server=…）才换成测试服务器。
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const esbuild = require('esbuild');

const MOBILE = path.resolve(__dirname, '..');

function bundleStore(define) {
  const src = esbuild.buildSync({
    bundle: true, platform: 'browser', format: 'iife', globalName: 'S', write: false, logLevel: 'error',
    entryPoints: [path.join(MOBILE, 'src', 'core', 'store.js')], define,
  }).outputFiles[0].text;
  // eslint-disable-next-line no-new-func
  return new Function(src + '\n;return S;')();
}

function mem() {
  const m = new Map();
  return { getItem: (k) => (m.has(k) ? m.get(k) : null), setItem: (k, v) => m.set(k, String(v)) };
}

test('正式构建：默认服务器是正式服务器', () => {
  const S = bundleStore({});
  assert.equal(S.DEFAULT_SERVER, 'wss://desk.prompt2app.dev');
  assert.equal(S.createStore(mem()).get('serverUrl'), 'wss://desk.prompt2app.dev');
});

test('本地联调构建：新装 App 默认连测试服务器，用户在设置里改过的仍以用户为准', () => {
  const S = bundleStore({ __PPDESK_DEV_SERVER__: JSON.stringify('ws://10.0.2.2:8879') });
  assert.equal(S.DEFAULT_SERVER, 'ws://10.0.2.2:8879');
  assert.equal(S.PROD_SERVER, 'wss://desk.prompt2app.dev');
  const storage = mem();
  assert.equal(S.createStore(storage).get('serverUrl'), 'ws://10.0.2.2:8879');
  S.createStore(storage).set({ serverUrl: 'wss://example.test' });
  assert.equal(S.createStore(storage).get('serverUrl'), 'wss://example.test');
});
