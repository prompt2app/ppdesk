// Rust ppdesk-auth 与 Electron 版 src/main/auth.js 的随机交叉验证（不需要网络和端口）。
//   1. 真随机数互跑 SPAKE2 握手：Rust 被控端 ↔ JS 控制端、JS 被控端 ↔ Rust 控制端，
//      比对双方会话密钥、确认值，以及「码对 / 码错」的判定；
//   2. 随机输入比对 normalizeCode + w、sdpFingerprints + fmac、parseElement、safeEqualHex。
// 用法：node tests/auth-crosscheck.mjs [握手轮数，默认 200]
import { spawn, execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { createInterface } from 'node:readline';
import crypto from 'node:crypto';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const ROOT = path.resolve(DESKTOP, '..');
const auth = createRequire(import.meta.url)(path.join(ROOT, 'src/main/auth.js'));
const ROUNDS = Number(process.argv[2] || 200);

execFileSync('cargo', ['build', '-q', '-p', 'ppdesk-auth', '--example', 'auth_oracle'], { cwd: DESKTOP, stdio: 'inherit' });
const exe = path.join(DESKTOP, 'target', 'debug', 'examples', process.platform === 'win32' ? 'auth_oracle.exe' : 'auth_oracle');
const child = spawn(exe, [], { stdio: ['pipe', 'pipe', 'inherit'] });
const rl = createInterface({ input: child.stdout });
const waiters = [];
rl.on('line', (l) => waiters.shift()(JSON.parse(l)));
function rs(req) {
  return new Promise((resolve, reject) => {
    waiters.push((r) => (r.ok ? resolve(r) : reject(new Error('oracle: ' + r.error))));
    child.stdin.write(JSON.stringify(req) + '\n');
  });
}

let checks = 0;
function eq(a, b, what) {
  checks++;
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    console.error('不一致：', what, '\n  JS  =', JSON.stringify(b), '\n  Rust=', JSON.stringify(a));
    process.exitCode = 1;
    throw new Error('mismatch: ' + what);
  }
}

const rnd = (n) => crypto.randomInt(n);
const pick = (a) => a[rnd(a.length)];
const CODE_CHARS = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
const tempCode = () => Array.from({ length: 8 }, () => pick(CODE_CHARS)).join('');
const ascii = () => Array.from({ length: 6 + rnd(27) }, () => String.fromCharCode(0x21 + rnd(94))).join('');
// JS \s 全集 + 几个容易出错的字符（U+0085 不是 JS 空白，U+180E 早已不是空白）
const SPACES = ['\t', '\n', '\v', '\f', '\r', ' ', ' ', ' ', ' ', ' ', ' ', ' ', ' ', ' ', ' ', '　', '﻿'];
const ODD = ['\u0085', '᠎', '​', 'ß', 'ﬀ', 'ŉ', 'ı', 'İ', 'ς', 'ǅ', 'é', 'é', '密', '😀', 'Ⓐ', 'ᾳ'];
const fuzzStr = () =>
  Array.from({ length: rnd(14) }, () => {
    const k = rnd(4);
    return k === 0 ? pick(SPACES) : k === 1 ? pick(ODD) : String.fromCharCode(0x21 + rnd(94));
  }).join('');
const digits9 = () => String(100000000 + rnd(900000000));
const ctx = () => ({ nonce: crypto.randomBytes(16).toString('hex'), hostId: rnd(10) ? digits9() : '', viewerId: rnd(10) ? digits9() : '' });
const spaced = (c) => c.split('').map((ch) => (rnd(4) ? ch : ch + pick([' ', '\t', '　']))).join('');

function scenario() {
  const t = tempCode();
  const f = rnd(5) ? ascii() : pick(SPACES) + fuzzStr() + 'x' + pick(SPACES);
  const mode = pick(['temp', 'fixed', 'both']);
  const candidates = [];
  if (mode !== 'fixed') candidates.push({ type: 'temp', code: t });
  if (mode !== 'temp') candidates.push({ type: 'fixed', code: f });
  const viewerCode = pick([
    t, t.toLowerCase(), spaced(t.toLowerCase()), f, ' ' + f + '　', f.toUpperCase(), tempCode(), ascii(),
  ]);
  return { candidates, viewerCode };
}

// JS 规则下应得的结果：按 temp、fixed 顺序第一个规整后相等的类型
function expectVia(candidates, code) {
  for (const type of auth.VERIFY_TYPES) {
    const c = candidates.find((x) => x.type === type);
    if (c && auth.normalizeCode(type, c.code) === auth.normalizeCode(type, code)) return type;
  }
  return null;
}

async function handshakes() {
  let ok = 0;
  for (let i = 0; i < ROUNDS; i++) {
    const { candidates, viewerCode } = scenario();
    const want = expectVia(candidates, viewerCode);
    const c = ctx();
    // A：Rust 被控端 ↔ JS 控制端
    {
      const hs = await rs({ op: 'hostStart', candidates });
      const vr = auth.viewerRespond(hs.ys, viewerCode, c);
      const hv = await rs({ op: 'hostVerify', sid: hs.sid, msg: vr.msg, ctx: c });
      eq(hv.verified ? hv.type : null, want, `A#${i} 判定`);
      if (hv.verified) {
        eq(hv.key, vr.keys[hv.type].toString('hex'), `A#${i} 会话密钥`);
        const k = auth.viewerFinish(vr.keys, hv.type, hv.confirm);
        eq(k && k.toString('hex'), hv.key, `A#${i} JS 校验 Rust 确认值`);
        ok++;
      }
    }
    // B：JS 被控端 ↔ Rust 控制端
    {
      const hs = auth.hostStart(candidates);
      const vr = await rs({ op: 'viewerRespond', ys: hs.ys, code: viewerCode, ctx: c });
      const hv = auth.hostVerify(hs.secrets, vr.resp.msg, c);
      eq(hv.ok ? hv.type : null, want, `B#${i} 判定`);
      if (hv.ok) {
        eq(vr.resp.keys[hv.type], hv.key.toString('hex'), `B#${i} 会话密钥`);
        const fin = await rs({ op: 'viewerFinish', keys: vr.resp.keys, via: hv.type, confirm: auth.hostConfirm(hv.key) });
        eq(fin.key, hv.key.toString('hex'), `B#${i} Rust 校验 JS 确认值`);
        const bad = await rs({ op: 'viewerFinish', keys: vr.resp.keys, via: hv.type, confirm: '0'.repeat(64) });
        eq(bad.key, null, `B#${i} 错误确认值被拒`);
      }
    }
  }
  return ok;
}

async function normalizeFuzz() {
  for (let i = 0; i < 2000; i++) {
    const type = pick(['temp', 'fixed']);
    const code = fuzzStr();
    const r = await rs({ op: 'normalize', type, code });
    eq([r.out, r.w], [auth.normalizeCode(type, code), wOf(type, code)], `normalize ${type} ${JSON.stringify(code)}`);
  }
}
function wOf(type, code) {
  const d = crypto.createHash('sha512').update(`PPDesk-pw|${type}|${auth.normalizeCode(type, code)}`, 'utf8').digest();
  return (BigInt('0x' + d.toString('hex')) % auth._internals.Q).toString(16);
}

async function sdpFuzz() {
  const parts = ['a=fingerprint:', 'a=fingerprint:sha-256 ', 'sha-256', 'SHA-1', 'x_y', ' ', '  ', '\t', '\r\n', '\n', '\r', ' ', ' ',
    'AB:cd:EF', '0f', ':', 'zz', 'a=setup:actpass', 'v=0', 'm=video 9 UDP', '=', '-'];
  const key = crypto.randomBytes(32);
  for (let i = 0; i < 3000; i++) {
    const sdp = Array.from({ length: 1 + rnd(16) }, () => pick(parts)).join('');
    const role = pick(['offer', 'answer']);
    const r = await rs({ op: 'sdp', sdp, role, key: key.toString('hex') });
    eq([r.fps, r.fmac], [auth.sdpFingerprints(sdp), auth.fingerprintMac(key, role, sdp)], `sdp ${JSON.stringify(sdp)}`);
  }
}

async function parseFuzz() {
  const { P, Q, G, M, N, modPow } = auth._internals;
  const hex512 = (x) => x.toString(16).padStart(512, '0');
  const samples = [G, M, N, P - 1n, P - 2n, 1n, 0n, P, modPow(G, BigInt('0x' + crypto.randomBytes(40).toString('hex')) % Q, P)];
  for (let i = 0; i < 30; i++) samples.push(BigInt('0x' + crypto.randomBytes(256).toString('hex')) % P);
  const hexes = [];
  for (const s of samples) {
    const h = hex512(s);
    hexes.push(h, h.toUpperCase(), h.slice(1), h + '0', h.slice(0, 511) + 'g');
  }
  for (const h of hexes) {
    const r = await rs({ op: 'parse', hex: h });
    eq(r.valid, auth.parseElement(h) !== null, 'parseElement ' + h.slice(0, 16));
  }
}

async function safeEqualFuzz() {
  // 只比偶数长度：JS 的 Buffer.from(奇数长度 hex) 会悄悄截掉最后半个字节（Rust 更严格，直接判不等；实际 tag/confirm/fmac 都是 64 位）
  const alphabet = '0123456789abcdefABCDEFxz';
  for (let i = 0; i < 2000; i++) {
    const n = 2 * rnd(5);
    const a = Array.from({ length: n }, () => pick(alphabet)).join('');
    const b = rnd(2) ? a.split('').map((ch) => (rnd(3) ? ch : ch.toUpperCase())).join('') : Array.from({ length: n + (rnd(4) ? 0 : 2) }, () => pick(alphabet)).join('');
    const r = await rs({ op: 'safeEqual', a, b });
    // JS 不校验 b 是否为 hex，Buffer.from 遇到非法字符就截断；只在 b 是合法 hex 时比对
    if (!/^[0-9a-f]*$/i.test(b)) continue;
    eq(r.eq, safeEqualJs(a, b), `safeEqualHex ${a} ${b}`);
  }
}
// auth.js 没有导出 safeEqualHex，这里逐字照抄
function safeEqualJs(a, b) {
  if (a.length !== b.length || !/^[0-9a-f]+$/i.test(a)) return false;
  const x = Buffer.from(a.toLowerCase(), 'hex');
  const y = Buffer.from(b.toLowerCase(), 'hex');
  return x.length === y.length && crypto.timingSafeEqual(x, y);
}

try {
  const t0 = Date.now();
  const ok = await handshakes();
  await normalizeFuzz();
  await sdpFuzz();
  await parseFuzz();
  await safeEqualFuzz();
  console.log(`交叉验证通过：${ROUNDS} 轮 × 2 个方向握手（其中 ${ok} 轮应通过且通过），共 ${checks} 项比对，用时 ${((Date.now() - t0) / 1000).toFixed(1)}s`);
} catch (e) {
  console.error(e.message);
  process.exitCode = 1;
} finally {
  child.stdin.end();
}
