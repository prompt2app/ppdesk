'use strict';
// 生成 SPAKE2 / fmac 测试向量：替换 crypto.randomBytes 为确定性字节流，然后调用 auth.js 的真实导出函数。
const crypto = require('crypto');
const path = require('path');
const fs = require('fs');
const ROOT = process.argv[2];
const OUT = process.argv[3];

const realRandomBytes = crypto.randomBytes;
let rngLog = [];
let rngSeed = '';
let rngCounter = 0;
function detBytes(n) {
  const out = [];
  let len = 0;
  while (len < n) {
    const h = crypto.createHash('sha512').update(`${rngSeed}|${rngCounter++}`).digest();
    out.push(h);
    len += h.length;
  }
  const b = Buffer.concat(out).subarray(0, n);
  rngLog.push(b.toString('hex'));
  return Buffer.from(b);
}
crypto.randomBytes = function (n, cb) {
  if (cb) throw new Error('async not supported');
  return detBytes(n);
};
function seed(s) { rngSeed = s; rngCounter = 0; rngLog = []; }
function takeLog() { const l = rngLog; rngLog = []; return l; }

const auth = require(path.join(ROOT, 'src/main/auth.js'));
const { P, Q, G, M, N, modPow } = auth._internals;
const hex512 = (x) => x.toString(16).padStart(512, '0');
const bigFromHex = (h) => BigInt('0x' + h);
const sha512mod = (s, m) => BigInt('0x' + crypto.createHash('sha512').update(s, 'utf8').digest('hex')) % m;
function w(type, code) { return sha512mod(`PPDesk-pw|${type}|${auth.normalizeCode(type, code)}`, Q); }
function scalarFromBytes(h) { return bigFromHex(h) % Q; }
function keyInput(ctx, type, X, Y, Z, wv) {
  return ['PPDesk-SPAKE2-v1', type, ctx.nonce, ctx.hostId || '', ctx.viewerId || '', hex512(X), hex512(Y), hex512(Z), wv.toString(16)].join('|');
}

const SDP_OFFER = [
  'v=0', 'o=- 4611731400430051336 2 IN IP4 127.0.0.1', 's=-', 't=0 0',
  'a=group:BUNDLE 0 1', 'a=msid-semantic: WMS stream',
  'm=video 9 UDP/TLS/RTP/SAVPF 96', 'c=IN IP4 0.0.0.0',
  'a=fingerprint:sha-256 6c:4d:8e:3a:1b:2c:9f:00:aa:bb:cc:dd:ee:ff:01:23:45:67:89:ab:cd:ef:10:32:54:76:98:ba:dc:fe:00:11',
  'a=setup:actpass', 'a=mid:0',
  'm=application 9 UDP/DTLS/SCTP webrtc-datachannel', 'c=IN IP4 0.0.0.0',
  'a=fingerprint:sha-256 6C:4D:8E:3A:1B:2C:9F:00:AA:BB:CC:DD:EE:FF:01:23:45:67:89:AB:CD:EF:10:32:54:76:98:BA:DC:FE:00:11',
  'a=setup:actpass', 'a=mid:1', 'a=sctp-port:5000', ''
].join('\r\n');
const SDP_ANSWER = [
  'v=0', 'o=- 99 2 IN IP4 127.0.0.1', 's=-', 't=0 0',
  'a=fingerprint:SHA-256 01:02:03:04:05:06:07:08:09:0A:0B:0C:0D:0E:0F:10:11:12:13:14:15:16:17:18:19:1A:1B:1C:1D:1E:1F:20',
  'a=fingerprint:sha-1 ff:ee:dd:cc:bb:aa:99:88:77:66:55:44:33:22:11:00:12:34:56:78',
  'm=video 9 UDP/TLS/RTP/SAVPF 96', 'a=setup:active', ''
].join('\n');

const cases = [
  { name: 'temp-ok-normalized', hostId: '835948575', viewerId: '123456789', nonce: '00112233445566778899aabbccddeeff',
    candidates: [{ type: 'temp', code: 'LR7BWUPQ' }], viewerCode: 'lr7b wupq' },
  { name: 'both-ok-via-fixed', hostId: '835948575', viewerId: '987654321', nonce: 'a1b2c3d4e5f60718293a4b5c6d7e8f90',
    candidates: [{ type: 'temp', code: 'ABCDEFGH' }, { type: 'fixed', code: 'MyPass!23' }], viewerCode: 'MyPass!23' },
  { name: 'both-ok-via-temp', hostId: '100000001', viewerId: '999999999', nonce: 'ffeeddccbbaa99887766554433221100',
    candidates: [{ type: 'temp', code: 'ZZZZ2222' }, { type: 'fixed', code: 'secret123' }], viewerCode: 'zzzz2222' },
  { name: 'temp-wrong-code', hostId: '835948575', viewerId: '123456789', nonce: '0f0e0d0c0b0a09080706050403020100',
    candidates: [{ type: 'temp', code: 'LR7BWUPQ' }], viewerCode: 'LR7BWUPX' },
  { name: 'fixed-case-sensitive-mismatch', hostId: '200000002', viewerId: '300000003', nonce: '1234567890abcdef1234567890abcdef',
    candidates: [{ type: 'fixed', code: 'Abcdef12' }], viewerCode: 'abcdef12' },
  // w 的 hex 只有 126 位（高位为 0，toString(16) 不补零），检查 K 输入里 w 不补零
  { name: 'temp-ok-short-w', hostId: '835948575', viewerId: '123456789', nonce: 'DEADBEEFDEADBEEFDEADBEEFDEADBEEF',
    candidates: [{ type: 'temp', code: 'NGAAAAAA' }], viewerCode: 'ngaaaaaa' },
  // 固定密码首尾的 Unicode 空白（全角空格、NBSP、BOM）要去掉、中间的保留；hostId/viewerId 为空串
  { name: 'fixed-unicode-trim-empty-ids', hostId: '', viewerId: '', nonce: '5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a',
    candidates: [{ type: 'fixed', code: '\u3000Pä ss!密\u3000' }], viewerCode: '\u00a0Pä ss!密\ufeff' },
  // ß 大写成 SS：临时码 STRASSE 与输入 straße 规整后相同；两种方式都能匹配时 temp 优先
  { name: 'both-match-eszett-temp-first', hostId: '400000004', viewerId: '500000005', nonce: '0123456789abcdef0123456789abcdef',
    candidates: [{ type: 'temp', code: 'STRASSE' }, { type: 'fixed', code: 'straße' }], viewerCode: ' straße ' },
];

const vectors = [];
for (const c of cases) {
  seed('ppdesk-vector|' + c.name + '|host');
  const hs = auth.hostStart(c.candidates);
  const hostRand = takeLog();
  seed('ppdesk-vector|' + c.name + '|viewer');
  const ctxV = { nonce: c.nonce, hostId: c.hostId, viewerId: c.viewerId };
  const vr = auth.viewerRespond(hs.ys, c.viewerCode, ctxV);
  const viewerRand = takeLog();
  const ctxH = { nonce: c.nonce, hostId: c.hostId, viewerId: c.viewerId };
  const hv = auth.hostVerify(hs.secrets, vr.msg, ctxH);
  const types = {};
  let ri = 0;
  for (const cand of c.candidates) {
    const s = hs.secrets[cand.type];
    types[cand.type] = {
      hostCode: cand.code,
      normalizedHostCode: auth.normalizeCode(cand.type, cand.code),
      wHost: s.w.toString(16),
      yRandomBytes: hostRand[ri++],
      y: s.y.toString(16),
      Y: hs.ys[cand.type],
    };
  }
  let vi = 0;
  for (const type of auth.VERIFY_TYPES) {
    if (!types[type]) continue;
    const t = types[type];
    const wv = w(type, c.viewerCode);
    const xb = viewerRand[vi++];
    const x = scalarFromBytes(xb);
    const X = bigFromHex(vr.msg.xs[type]);
    const Y = bigFromHex(t.Y);
    // 控制端视角的 Z 与 K
    const Zv = modPow((Y * modPow(N, Q - wv, P)) % P, x, P);
    // 被控端视角的 Z 与 K
    const s = hs.secrets[type];
    const Zh = modPow((X * modPow(M, Q - s.w, P)) % P, s.y, P);
    const kinV = keyInput(ctxV, type, X, Y, Zv, wv);
    const kinH = keyInput(ctxH, type, X, Y, Zh, s.w);
    Object.assign(t, {
      viewerNormalizedCode: auth.normalizeCode(type, c.viewerCode),
      wViewer: wv.toString(16),
      xRandomBytes: xb,
      x: x.toString(16),
      X: vr.msg.xs[type],
      Zviewer: hex512(Zv),
      Zhost: hex512(Zh),
      keyInputViewer: kinV,
      keyViewer: vr.keys[type].toString('hex'),
      keyHost: crypto.createHash('sha256').update(kinH).digest('hex'),
      tagViewer: vr.msg.tags[type],
      expectedTagHost: crypto.createHmac('sha256', crypto.createHash('sha256').update(kinH).digest()).update('viewer-confirm').digest('hex'),
    });
  }
  const v = {
    name: c.name, hostId: c.hostId, viewerId: c.viewerId, nonce: c.nonce,
    candidates: c.candidates.map((x) => x.type), viewerCode: c.viewerCode,
    types,
    challenge: { kind: 'challenge', nonce: c.nonce, ys: hs.ys },
    auth: { kind: 'auth', xs: vr.msg.xs, tags: vr.msg.tags },
    hostVerifyOk: hv.ok, via: hv.ok ? hv.type : null,
  };
  if (hv.ok) {
    const key = hv.key;
    v.sessionKey = key.toString('hex');
    v.hostConfirm = auth.hostConfirm(key);
    v.authResult = { kind: 'auth-result', ok: true, via: hv.type, confirm: v.hostConfirm };
    v.viewerFinishOk = !!auth.viewerFinish(vr.keys, hv.type, v.hostConfirm);
    v.fmacOffer = auth.fingerprintMac(key, 'offer', SDP_OFFER);
    v.fmacAnswer = auth.fingerprintMac(key, 'answer', SDP_ANSWER);
    v.fmacOfferInput = 'fp|offer|' + auth.sdpFingerprints(SDP_OFFER);
    v.fmacAnswerInput = 'fp|answer|' + auth.sdpFingerprints(SDP_ANSWER);
    if (!auth.verifyFingerprintMac(key, 'offer', SDP_OFFER, v.fmacOffer.toUpperCase())) throw new Error('fmac upper verify');
  } else {
    v.authResult = { kind: 'auth-result', ok: false, reason: 'bad-code', remaining: 4 };
  }
  vectors.push(v);
}
crypto.randomBytes = realRandomBytes;

const normalize = [
  ['temp', 'lr7b wupq'], ['temp', ' Ab\tcD\nef 12 '], ['temp', 'ab　cd ef'], ['temp', 'straße'],
  ['fixed', '  MyPass!23  '], ['fixed', 'My Pass'], ['fixed', '　pw　'], ['temp', ''], ['fixed', ''],
].map(([type, input]) => ({ type, input, output: auth.normalizeCode(type, input), w: w(type, input).toString(16) }));

const sdpCases = [
  { name: 'offer-dup-case', sdp: SDP_OFFER },
  { name: 'answer-two-algos-lf', sdp: SDP_ANSWER },
  { name: 'no-fingerprint', sdp: 'v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n' },
  { name: 'trailing-space-and-bad-line', sdp: 'a=fingerprint:sha-256 AA:BB  \r\na=fingerprint:sha-256 zz:yy\r\n a=fingerprint:sha-1 CC\r\na=fingerprint:sha-512 dd:EE' },
].map((x) => ({ name: x.name, sdp: x.sdp, fingerprints: auth.sdpFingerprints(x.sdp) }));
const fixedKey = Buffer.alloc(32, 7);
const fmacFixedKey = sdpCases.map((x) => ({ name: x.name, keyHex: fixedKey.toString('hex'),
  offer: auth.fingerprintMac(fixedKey, 'offer', x.sdp), answer: auth.fingerprintMac(fixedKey, 'answer', x.sdp) }));

// 群元素校验
const parseCases = [
  { name: 'g', hex: hex512(G) },
  { name: 'one', hex: hex512(1n) },
  { name: 'p-1', hex: hex512(P - 1n) },
  { name: 'non-residue-3', hex: hex512(P - 2n) },
  { name: 'short', hex: 'ab' },
  { name: 'uppercase-M', hex: hex512(M).toUpperCase() },
].map((x) => ({ ...x, valid: auth.parseElement(x.hex) !== null }));

const out = {
  _doc: 'PPDesk SPAKE2/fmac 测试向量，由 src/main/auth.js 实际函数生成（crypto.randomBytes 被替换为确定性字节流：sha512(seed|counter) 拼接截断；随机标量 = BE(40字节) mod q，若 <=1 重取）。所有 hex 小写；群元素 512 hex 字符左补 0；w 为不补零的小写 hex。',
  group: { p: P.toString(16), q: Q.toString(16), g: '2', M: hex512(M), N: hex512(N),
    hashToGroup: "M = (BE(sha512('PPDesk SPAKE2 M v1|0')||...||sha512('PPDesk SPAKE2 M v1|4')) mod p)^2 mod p；N 同理，标签 'PPDesk SPAKE2 N v1'" },
  formulas: {
    w: "BE(sha512(utf8('PPDesk-pw|' + type + '|' + normalizeCode(type, code)))) mod q",
    Y: 'g^y * N^w mod p', X: 'g^x * M^w mod p',
    Zviewer: '(Y * N^(q-w))^x mod p', Zhost: '(X * M^(q-w))^y mod p',
    K: "sha256(utf8(['PPDesk-SPAKE2-v1', type, nonce, hostId, viewerId, hex512(X), hex512(Y), hex512(Z), hex(w)].join('|')))",
    tag: "hex(HMAC-SHA256(K, 'viewer-confirm'))", confirm: "hex(HMAC-SHA256(K, 'host-confirm'))",
    fmac: "hex(HMAC-SHA256(K, 'fp|' + role + '|' + sdpFingerprints(sdp)))，role = offer | answer",
  },
  vectors, normalize, sdpFingerprints: sdpCases, fmacFixedKey, parseElement: parseCases,
};
fs.writeFileSync(OUT, JSON.stringify(out, null, 2) + '\n');
console.log('ok', vectors.map((v) => `${v.name}:${v.hostVerifyOk}/${v.via}`).join(' '));
console.log(JSON.stringify(normalize.map((n) => [n.input, n.output])));
console.log(JSON.stringify(sdpCases.map((s) => [s.name, s.fingerprints])));
console.log(JSON.stringify(parseCases.map((s) => [s.name, s.valid])));
