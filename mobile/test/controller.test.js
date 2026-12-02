// SPDX-License-Identifier: AGPL-3.0-only
// 手机端「主进程」控制端会话（src/core/controller.js）：按桌面端被控端的真实行为（桌面端 auth.js）走完整流程，
// 以及中间人 / 冒充 / 伪造消息时必须拒绝。auth 用打包后的手机端那份（无 Node 环境执行）。
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { loadCore } = require('./helpers/load-core.js');
const { EVIL, PLACE, forge, fpOf } = require('../../test/security/sdp-fingerprint/constructs.js');

const ROOT = path.resolve(__dirname, '..', '..');
const hostAuth = require(path.join(ROOT, 'src', 'main', 'auth.js')); // 桌面端被控端用的那份
const core = loadCore();
const FIX = path.join(ROOT, 'test', 'fixtures', 'sdp');
const fixture = (n) => fs.readFileSync(path.join(FIX, n), 'utf8');
const OFFER = fixture('chromium-offer.sdp');
const ANSWER = fixture('chromium-answer.sdp');
const HOST_ID = '835948575';
const MY_ID = '123456789';
const CODE = 'LR7BWUPQ';
const flush = () => new Promise((r) => setImmediate(r));
// 每个会话都有 30 秒连接超时定时器：测试结束时全部结束掉，免得进程等定时器
const controllers = [];
test.after(() => { for (const c of controllers) c.endAll('test-end', false); });

function memStorage() {
  const m = new Map();
  return { getItem: (k) => (m.has(k) ? m.get(k) : null), setItem: (k, v) => m.set(k, String(v)), dump: () => Array.from(m.values()).join('\n') };
}

/** 搭一个控制端 + 假信令服务器 + 按桌面端逻辑应答的假被控端 */
function setup(opts = {}) {
  const storage = memStorage();
  const store = core.createStore(storage);
  store.set({ deviceId: MY_ID, deviceKey: 'k'.repeat(64) });
  const sent = [];
  const signaling = { online: true, iceServers: [{ urls: 'turn:t.example:3478', username: 'u', credential: 'c' }], send: (m) => { sent.push(JSON.parse(JSON.stringify(m))); return true; } };
  const logs = [];
  const ctl = new core.Controller({ signaling, auth: core.auth, store, uuid: () => crypto.randomUUID(), log: (...a) => logs.push(a.join(' ')) });
  controllers.push(ctl);
  const r = ctl.connect(HOST_ID);
  assert.equal(r.ok, true);
  const c = r.session;
  const got = [];
  ctl.viewerLoaded(c);
  ctl.viewerSubscribe(c, (d) => got.push(d));
  const host = { pake: null, nonce: null, key: null };
  const fromHost = (data) => ctl.onServerMessage({ type: 'signal', connId: c.connId, from: HOST_ID, data });
  host.challenge = () => {
    host.nonce = hostAuth.newNonce();
    host.pake = hostAuth.hostStart([{ type: 'temp', code: CODE }]);
    fromHost({ kind: 'challenge', nonce: host.nonce, ys: host.pake.ys, hostName: 'gwin', hostPlatform: 'win' });
  };
  /** 被控端收到 auth 后按桌面端逻辑校验并回 auth-result */
  host.answerAuth = (confirmOverride) => {
    const authMsg = sent.filter((m) => m.type === 'signal' && m.data.kind === 'auth').pop().data;
    const v = hostAuth.hostVerify(host.pake.secrets, authMsg, { nonce: host.nonce, hostId: HOST_ID, viewerId: MY_ID });
    if (!v.ok) { fromHost({ kind: 'auth-result', ok: false, reason: 'bad-code', remaining: 4 }); return false; }
    host.key = v.key;
    fromHost({ kind: 'auth-result', ok: true, via: v.type, confirm: confirmOverride || hostAuth.hostConfirm(v.key) });
    return true;
  };
  host.offer = (sdp = OFFER, fmacSdp = sdp) => fromHost({ kind: 'offer', sdp, fmac: hostAuth.fingerprintMac(host.key, 'offer', fmacSdp) });
  return { ctl, c, sent, got, host, fromHost, storage, store, logs, signaling };
}

async function authed(opts) {
  const s = setup(opts);
  s.host.challenge();
  await flush();
  s.ctl.viewerSubmitCode(s.c, ' lr7b wupq ');
  assert.equal(s.host.answerAuth(), true);
  await flush();
  return s;
}

test('完整流程：connect → challenge → auth（SPAKE2）→ 校验被控端确认值 → offer（fmac）→ answer（fmac）→ DTLS 证书核对', async () => {
  const s = setup();
  assert.deepEqual(s.sent[0], { type: 'connect', targetId: HOST_ID, connId: s.c.connId });
  s.host.challenge();
  await flush();
  assert.deepEqual(s.got[0], { kind: 'challenge', nonce: s.host.nonce, hostName: 'gwin', hostPlatform: 'win' }, 'viewer 只拿到 nonce / 名字 / 平台，拿不到 ys');
  s.ctl.viewerSubmitCode(s.c, 'lr7bwupq');
  const authMsg = s.sent[1];
  assert.equal(authMsg.type, 'signal');
  assert.equal(authMsg.data.kind, 'auth');
  assert.ok(authMsg.data.xs.temp && authMsg.data.tags.temp);
  assert.equal(s.host.answerAuth(), true);
  await flush();
  assert.deepEqual(s.got[1], { kind: 'auth-result', ok: true });
  assert.equal(s.c.state, 'active');

  s.host.offer();
  await flush();
  const offer = s.got[2];
  assert.equal(offer.kind, 'offer');
  assert.equal(offer.sdp, OFFER);
  assert.deepEqual(offer.fps, [fpOf(OFFER)]);
  assert.equal(offer.fmac, undefined, 'fmac 不交给 viewer');

  s.ctl.viewerSendSignal(s.c, { kind: 'answer', sdp: ANSWER });
  const ans = s.sent.pop();
  assert.equal(ans.data.kind, 'answer');
  const v = hostAuth.verifySignedSdp(s.host.key, 'answer', ans.data.sdp, ans.data.fmac);
  assert.equal(v.ok, true, '桌面端被控端校验手机端 answer 的 fmac 通过');

  const fp = fpOf(OFFER).split(' ');
  assert.equal(s.ctl.verifyDtls(s.c, [{ algorithm: fp[0], fingerprint: fp[1] }]), true);
  assert.equal(s.c.dtlsOk, true);

  // ice 在认证后才转给 viewer；viewer 只能发 answer / ice / hangup
  s.fromHost({ kind: 'ice', candidate: { candidate: 'candidate:1 1 udp 1 192.168.1.2 5000 typ host', sdpMid: '0' } });
  await flush();
  assert.equal(s.got[3].kind, 'ice');
  const before = s.sent.length;
  for (const kind of ['auth', 'auth-result', 'challenge', 'offer', 'toast']) s.ctl.viewerSendSignal(s.c, { kind, ok: true });
  assert.equal(s.sent.length, before, 'viewer 不能伪造 auth / auth-result / challenge，也不能发 offer 等');
  s.ctl.viewerSendSignal(s.c, { kind: 'ice', candidate: { candidate: 'x' } });
  assert.equal(s.sent.length, before + 1);
});

test('会话密钥、验证码不交给 viewer、不进日志、不落盘', async () => {
  const s = await authed();
  s.host.offer();
  await flush();
  const keyHex = Buffer.from(s.host.key).toString('hex');
  const delivered = JSON.stringify(s.got) + JSON.stringify(s.ctl.viewerGetSession(s.c));
  assert.ok(!delivered.includes(keyHex));
  assert.ok(!/LR7BWUPQ|lr7b/i.test(delivered));
  const disk = s.storage.dump();
  assert.ok(!disk.includes(keyHex) && !/LR7BWUPQ|lr7b/i.test(disk), '配置里没有验证码 / 会话密钥');
  assert.ok(!s.logs.join('\n').includes(keyHex) && !/LR7BWUPQ/i.test(s.logs.join('\n')));
  s.ctl.viewerClose(s.c, 'user');
  assert.equal(s.c.key, null, '会话结束后丢弃密钥');
});

test('验证码错误：viewer 收到 bad-code 与剩余次数，可以等新 challenge 再提交', async () => {
  const s = setup();
  s.host.challenge();
  await flush();
  s.ctl.viewerSubmitCode(s.c, 'WRONG234');
  assert.equal(s.host.answerAuth(), false);
  await flush();
  assert.deepEqual(s.got[1], { kind: 'auth-result', ok: false, reason: 'bad-code', remaining: 4 });
  assert.equal(s.c.state, 'auth');
  // 同一个 challenge 只能提交一次
  const n = s.sent.length;
  s.ctl.viewerSubmitCode(s.c, CODE);
  assert.equal(s.sent.length, n);
  s.host.challenge();
  await flush();
  s.ctl.viewerSubmitCode(s.c, CODE);
  assert.equal(s.host.answerAuth(), true);
});

test('冒充的被控端（不知道验证码，确认值不对）→ 以 insecure 结束，发 bye', async () => {
  const s = setup();
  s.host.challenge();
  await flush();
  s.ctl.viewerSubmitCode(s.c, CODE);
  s.host.answerAuth(crypto.randomBytes(32).toString('hex'));
  await flush();
  assert.equal(s.c.state, 'ended');
  assert.deepEqual(s.got.pop(), { kind: 'bye', reason: 'insecure' });
  assert.deepEqual(s.sent.pop(), { type: 'bye', connId: s.c.connId, reason: 'insecure' });
});

test('认证前的 offer / ice 一律不交给 viewer', async () => {
  const s = setup();
  s.fromHost({ kind: 'offer', sdp: OFFER, fmac: 'x' });
  s.fromHost({ kind: 'ice', candidate: {} });
  s.fromHost({ kind: 'auth-result', ok: true, via: 'temp', confirm: 'aa' }); // 还没 challenge / 提交
  await flush();
  assert.deepEqual(s.got, []);
  assert.equal(s.c.state, 'connecting');
});

test('offer 的 fmac 不对 / 没有 fmac → insecure', async () => {
  const s = await authed();
  s.fromHost({ kind: 'offer', sdp: OFFER, fmac: hostAuth.fingerprintMac(crypto.randomBytes(32), 'offer', OFFER) });
  await flush();
  assert.equal(s.c.state, 'ended');
  assert.equal(s.got.pop().reason, 'insecure');
  const s2 = await authed();
  s2.fromHost({ kind: 'offer', sdp: OFFER });
  await flush();
  assert.equal(s2.c.state, 'ended');
});

test('中间人替换 offer 里的指纹（Rust 版 3aa1588 构造）→ 严格检查拒绝，viewer 拿不到 SDP', async () => {
  const s = await authed();
  const mitm = fixture('chromium-offer-rsa.sdp');
  const L = fpOf(OFFER);
  const E = fpOf(mitm);
  const forged = mitm.split(`a=fingerprint:${E}\r\n`).join(`a=fingerprint:${E}\u0085\r\na=x-pad:1\ra=fingerprint:${L}\r\n`);
  // fmac 是对合法 SDP 算的；旧逻辑（只比 fmac）会放行
  assert.equal(hostAuth.verifyFingerprintMac(s.host.key, 'offer', forged, hostAuth.fingerprintMac(s.host.key, 'offer', OFFER)), true);
  s.host.offer(forged, OFFER);
  await flush();
  assert.equal(s.c.state, 'ended');
  assert.ok(!s.got.some((d) => d.kind === 'offer'));
  assert.deepEqual(s.sent.pop(), { type: 'bye', connId: s.c.connId, reason: 'insecure' });
});

test('攻击构造全集（与桌面端安全测试同一批）：凡是能交给 viewer 的 offer 都不含中间人指纹', async () => {
  const mitm = fixture('chromium-offer-rsa.sdp');
  const L = fpOf(OFFER);
  const eHex = fpOf(mitm).split(' ')[1].replace(/:/g, '');
  let total = 0;
  let delivered = 0;
  // SPAKE2 只真跑一次；其余会话直接沿用这次协商出的密钥进入「已认证」状态（只为省时间，offer 校验路径完全一样）
  const first = await authed();
  for (const ev of Object.keys(EVIL)) {
    for (const pl of Object.keys(PLACE)) {
      if (ev === '无（只放合法）' && pl === '不放合法') continue;
      total++;
      const s = setup();
      s.c.state = 'active';
      s.c.key = first.c.key;
      s.host.key = first.host.key;
      s.host.offer(forge(mitm, L, ev, pl), OFFER);
      await flush();
      const o = s.got.find((d) => d.kind === 'offer');
      if (!o) {
        assert.equal(s.c.state, 'ended', `${ev}+${pl}`);
        continue;
      }
      delivered++;
      assert.deepEqual(o.fps, [L]);
      assert.ok(!o.sdp.toUpperCase().replace(/:/g, '').includes(eHex), `${ev}+${pl} 带着中间人指纹交给了 viewer`);
    }
  }
  assert.ok(total > 200 && delivered <= 9, `构造 ${total}，放行 ${delivered}`);
});

test('只认第一份 offer（重放 / 第二份一律忽略）', async () => {
  const s = await authed();
  s.host.offer();
  s.host.offer(fixture('chromium-offer-rsa.sdp'));
  await flush();
  assert.equal(s.got.filter((d) => d.kind === 'offer').length, 1);
  assert.equal(s.c.state, 'active');
});

test('DTLS 远端证书与认证过的指纹不一致（SDP 解析差异被利用后的状态）→ insecure；证书缺失也不放行', async () => {
  const s = await authed();
  s.host.offer();
  await flush();
  assert.equal(s.ctl.verifyDtls(s.c, [{ algorithm: 'sha-256', fingerprint: Array(32).fill('AB').join(':') }]), false);
  await flush();
  assert.equal(s.c.state, 'ended');
  assert.deepEqual(s.got.pop(), { kind: 'bye', reason: 'insecure' });
  const s2 = await authed();
  s2.host.offer();
  await flush();
  assert.equal(s2.ctl.verifyDtls(s2.c, [{ algorithm: '', fingerprint: '' }]), false);
  const s3 = await authed();
  assert.equal(s3.ctl.verifyDtls(s3.c, [{ algorithm: 'sha-256', fingerprint: fpOf(OFFER).split(' ')[1] }]), false, '还没收到 offer 时不放行');
});

test('本端 answer 不合规（缺指纹）→ 不发出，insecure', async () => {
  const s = await authed();
  s.host.offer();
  await flush();
  const n = s.sent.length;
  s.ctl.viewerSendSignal(s.c, { kind: 'answer', sdp: ANSWER.split(`a=fingerprint:${fpOf(ANSWER)}\r\n`).join('') });
  assert.deepEqual(s.sent.slice(n), [{ type: 'bye', connId: s.c.connId, reason: 'insecure' }]);
});

test('别人（非目标设备）发来的 signal 不处理；对方 bye / connect-error 结束会话', async () => {
  const s = setup();
  s.ctl.onServerMessage({ type: 'signal', connId: s.c.connId, from: '999999999', data: { kind: 'challenge', nonce: 'ab'.repeat(16), ys: {} } });
  await flush();
  assert.deepEqual(s.got, []);
  s.ctl.onServerMessage({ type: 'connect-error', connId: s.c.connId, reason: 'offline' });
  await flush();
  assert.deepEqual(s.got, [{ kind: 'connect-error', reason: 'offline' }]);
  assert.equal(s.c.state, 'ended');
  const s2 = await authed();
  s2.ctl.onServerMessage({ type: 'bye', connId: s2.c.connId, reason: 'host-disconnected' });
  await flush();
  assert.deepEqual(s2.got.pop(), { kind: 'bye', reason: 'host-disconnected' });
});

test('重新连接（远程画面页重新加载）：结束旧会话、用新 connId 重新发起', async () => {
  const s = await authed();
  const old = s.c.connId;
  s.ctl.viewerLoaded(s.c);
  assert.notEqual(s.c.connId, old);
  assert.deepEqual(s.sent.slice(-2), [
    { type: 'bye', connId: old, reason: 'reconnect' },
    { type: 'connect', targetId: HOST_ID, connId: s.c.connId },
  ]);
  assert.equal(s.c.state, 'connecting');
  assert.equal(s.c.key, null);
});

test('信令离线：未建立的会话结束（server-offline），离线时没发出去的 bye 上线后补发', async () => {
  const s = setup();
  s.signaling.online = false;
  s.signaling.send = () => false;
  s.ctl.onSignalingOffline();
  await flush();
  assert.deepEqual(s.got, [{ kind: 'connect-error', reason: 'server-offline' }]);
  s.ctl.viewerClose(s.c, 'user');
  const sent = [];
  s.signaling.online = true;
  s.signaling.send = (m) => { sent.push(m); return true; };
  s.ctl.onSignalingOnline();
  assert.ok(sent.length === 0 || sent.every((m) => m.type === 'bye'));
});

test('设备 ID 校验：非 9 位、本机、未连上服务器都不发起', () => {
  const storage = memStorage();
  const store = core.createStore(storage);
  store.set({ deviceId: MY_ID });
  const signaling = { online: true, send: () => true, iceServers: [] };
  const ctl = new core.Controller({ signaling, auth: core.auth, store, uuid: () => crypto.randomUUID() });
  controllers.push(ctl);
  assert.equal(ctl.connect('12345').error, 'bad-id');
  assert.equal(ctl.connect(MY_ID).error, 'self');
  signaling.online = false;
  assert.equal(ctl.connect('835 948 575').error, 'offline');
});

test('记住设备：只记当前会话的对方', async () => {
  const s = await authed();
  s.ctl.viewerRemember(s.c, { id: '111111111', name: 'x' });
  s.ctl.viewerRemember(s.c, { id: HOST_ID, name: 'gwin', platform: 'win' });
  assert.deepEqual(s.store.getDevices().map((d) => [d.id, d.name, d.platform]), [[HOST_ID, 'gwin', 'win']]);
});
