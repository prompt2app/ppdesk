// SPDX-License-Identifier: AGPL-3.0-only
// 手机端认证（桌面端 src/main/auth.js 原样打包 + crypto 替身，在无 Node 环境的沙箱里执行）：
//   1) 与桌面端（Node crypto）互通：同样的输入算出同样的会话密钥 / fmac；
//   2) 桌面端的认证与 SDP / DTLS 安全单元测试（test/unit/auth.test.js、sdp-guard.test.js）原样再跑一遍，
//      只是其中的 auth 换成手机端的这份——证明手机端同样拒绝中间人构造。
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const path = require('node:path');
const Module = require('node:module');
const { loadCore, loadCoreIsolated } = require('./helpers/load-core.js');

const ROOT = path.resolve(__dirname, '..', '..');
const nodeAuth = require(path.join(ROOT, 'src', 'main', 'auth.js'));
const webAuth = loadCore().auth;
const hex = (b) => Buffer.from(b).toString('hex');

test('手机端控制端 ↔ 桌面端被控端：临时码 / 固定密码协商出相同的会话密钥，确认值互相校验通过', () => {
  // 第一遍在完全隔离的 vm 沙箱（没有 Node 的任何东西）里跑，第二遍在遮蔽了 Node 全局的当前 realm 里跑
  for (const A of [loadCoreIsolated().auth, webAuth]) interop(A);
});

function interop(webAuth) {
  for (const [type, code, typed] of [['temp', 'LR7BWUPQ', ' lr7b wupq '], ['fixed', 'Pass-Word9', 'Pass-Word9']]) {
    const host = nodeAuth.hostStart([{ type, code }]);
    const ctx = { nonce: nodeAuth.newNonce(), hostId: '835948575', viewerId: '123456789' };
    const v = webAuth.viewerRespond(host.ys, typed, ctx);
    assert.ok(v && v.msg.xs[type] && v.msg.tags[type]);
    const h = nodeAuth.hostVerify(host.secrets, v.msg, ctx);
    assert.equal(h.ok, true, type);
    const k = webAuth.viewerFinish(v.keys, h.type, nodeAuth.hostConfirm(h.key));
    assert.ok(k, '控制端校验被控端确认值');
    assert.equal(hex(k), hex(h.key), '会话密钥一致');
  }
}

test('手机端被控端 ↔ 桌面端控制端（反方向）也互通；验证码错误时双方都失败', () => {
  const host = webAuth.hostStart([{ type: 'temp', code: 'ABCD2345' }]);
  const ctx = { nonce: webAuth.newNonce(), hostId: '835948575', viewerId: '123456789' };
  const good = nodeAuth.viewerRespond(host.ys, 'abcd2345', ctx);
  const h = webAuth.hostVerify(host.secrets, good.msg, ctx);
  assert.equal(h.ok, true);
  assert.equal(hex(nodeAuth.viewerFinish(good.keys, 'temp', webAuth.hostConfirm(h.key))), hex(h.key));
  const bad = nodeAuth.viewerRespond(host.ys, 'ABCD2346', ctx);
  assert.equal(webAuth.hostVerify(host.secrets, bad.msg, ctx).ok, false);
  // 中间人冒充被控端（不知道验证码）：确认值对不上，控制端拒绝
  const v = webAuth.viewerRespond(host.ys, 'abcd2345', ctx);
  assert.equal(webAuth.viewerFinish(v.keys, 'temp', crypto.randomBytes(32).toString('hex')), null);
});

test('fmac / 指纹提取与桌面端逐字节一致', () => {
  const fs = require('node:fs');
  const dir = path.join(ROOT, 'test', 'fixtures', 'sdp');
  const key = crypto.randomBytes(32);
  for (const f of fs.readdirSync(dir).filter((x) => x.endsWith('.sdp'))) {
    const sdp = fs.readFileSync(path.join(dir, f), 'utf8');
    for (const role of ['offer', 'answer']) {
      assert.equal(webAuth.fingerprintMac(key, role, sdp), nodeAuth.fingerprintMac(key, role, sdp), f);
    }
    assert.deepEqual(webAuth.inspectSdp(sdp), nodeAuth.inspectSdp(sdp), f);
  }
});

test('crypto 替身的哈希 / HMAC 与 Node 一致（含 DTLS 证书换算用到的 sha-1/224/384）', () => {
  const data = crypto.randomBytes(1000);
  // 沙箱里的 auth 用替身；这里直接对照替身模块本身
  const shim = require('../src/shims/crypto.js');
  for (const alg of ['sha1', 'sha224', 'sha256', 'sha384', 'sha512']) {
    assert.equal(shim.createHash(alg).update(data).digest('hex'), crypto.createHash(alg).update(data).digest('hex'), alg);
  }
  assert.equal(shim.createHash('sha256').update('验证码|ab', 'utf8').digest('hex'), crypto.createHash('sha256').update('验证码|ab', 'utf8').digest('hex'));
  const key = crypto.randomBytes(32);
  assert.equal(shim.createHmac('sha256', key).update('fp|offer|x').digest('hex'), crypto.createHmac('sha256', key).update('fp|offer|x').digest('hex'));
  assert.equal(shim.randomBytes(70000).length, 70000);
  assert.equal(shim.timingSafeEqual(Buffer.from('ab'), Buffer.from('ab')), true);
  assert.equal(shim.timingSafeEqual(Buffer.from('ab'), Buffer.from('ac')), false);
  assert.throws(() => shim.timingSafeEqual(Buffer.from('a'), Buffer.from('ab')));
});

// ---- 桌面端安全单元测试原样再跑：把它们 require 的 src/main/auth.js 换成手机端这份 ----
const authPath = require.resolve(path.join(ROOT, 'src', 'main', 'auth.js'));
function withWebAuth(file) {
  const saved = require.cache[authPath];
  const m = new Module(authPath);
  m.filename = authPath;
  m.loaded = true;
  // 桌面端测试断言 Buffer.isBuffer(key)：沙箱里的 Buffer 是 buffer 包的实现（与 Node 的 Buffer 不是同一个类），
  // 这里只把返回的会话密钥换成 Node Buffer 再交给测试，算法本身不变
  const nb = (b) => (b ? Buffer.from(b) : b);
  m.exports = Object.assign({}, webAuth, {
    hostVerify: (...a) => { const r = webAuth.hostVerify(...a); return r && r.key ? Object.assign({}, r, { key: nb(r.key) }) : r; },
    viewerRespond: (...a) => {
      const r = webAuth.viewerRespond(...a);
      if (!r) return r;
      const keys = {};
      for (const k of Object.keys(r.keys)) keys[k] = nb(r.keys[k]);
      return { msg: r.msg, keys };
    },
    viewerFinish: (...a) => nb(webAuth.viewerFinish(...a)),
  });
  require.cache[authPath] = m;
  try {
    // 用一个新路径别名加载，避免与桌面端 npm test 共用 require 缓存
    delete require.cache[require.resolve(file)];
    require(file);
  } finally {
    if (saved) require.cache[authPath] = saved;
    else delete require.cache[authPath];
  }
}
withWebAuth(path.join(ROOT, 'test', 'unit', 'auth.test.js'));
withWebAuth(path.join(ROOT, 'test', 'unit', 'sdp-guard.test.js'));
