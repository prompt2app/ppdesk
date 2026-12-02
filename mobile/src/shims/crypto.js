// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：Node `crypto` 的最小替身（只实现 src/main/auth.js 用到的部分）。
//
// 手机上没有主进程，认证（SPAKE2、fmac、SDP 严格检查、DTLS 证书核对）在 WebView 里跑。
// 为了和桌面端用「同一份」 auth.js，构建时（scripts/build.mjs）把 auth.js 打包进 www/，
// 其中的 require('crypto') 由这里接管：哈希 / HMAC 用 @noble/hashes（同步、纯 JS、经过审计），
// 随机数用 WebCrypto 的 crypto.getRandomValues（CSPRNG）。WebCrypto 的 subtle 是异步的，
// auth.js 是同步接口，所以不用 subtle。
'use strict';
const { Buffer } = require('buffer');
const { sha1 } = require('@noble/hashes/legacy.js');
const { sha224, sha256, sha384, sha512 } = require('@noble/hashes/sha2.js');
const { hmac } = require('@noble/hashes/hmac.js');

const HASHES = { sha1, sha224, sha256, sha384, sha512 };

function pickHash(alg) {
  const h = HASHES[String(alg).toLowerCase().replace('-', '')];
  if (!h) throw new Error('crypto 替身不支持的哈希算法：' + alg);
  return h;
}

function toBytes(data, enc) {
  if (typeof data === 'string') return Buffer.from(data, enc || 'utf8');
  // ArrayBuffer.isView 跨 realm 也成立（iframe / 测试沙箱传进来的 Uint8Array 不是本 realm 的实例）
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  if (Object.prototype.toString.call(data) === '[object ArrayBuffer]') return new Uint8Array(data);
  throw new TypeError('crypto 替身：不支持的数据类型');
}

function wrapDigest(bytes, enc) {
  const b = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return enc ? b.toString(enc) : b;
}

/** 与 Node 一样的流式接口：update(...) 可多次调用，digest(enc?) 只能调一次 */
function createHash(alg) {
  const ctx = pickHash(alg).create();
  let done = false;
  const obj = {
    update(data, enc) {
      if (done) throw new Error('Digest already called');
      ctx.update(toBytes(data, enc));
      return obj;
    },
    digest(enc) {
      if (done) throw new Error('Digest already called');
      done = true;
      return wrapDigest(ctx.digest(), enc);
    },
  };
  return obj;
}

function createHmac(alg, key) {
  const ctx = hmac.create(pickHash(alg), toBytes(key));
  let done = false;
  const obj = {
    update(data, enc) {
      if (done) throw new Error('Digest already called');
      ctx.update(toBytes(data, enc));
      return obj;
    },
    digest(enc) {
      if (done) throw new Error('Digest already called');
      done = true;
      return wrapDigest(ctx.digest(), enc);
    },
  };
  return obj;
}

function webCrypto() {
  const c = typeof globalThis !== 'undefined' ? globalThis.crypto : null;
  if (!c || typeof c.getRandomValues !== 'function') throw new Error('当前环境没有安全随机数（crypto.getRandomValues）');
  return c;
}

/** CSPRNG：getRandomValues 单次最多 65536 字节 */
function randomBytes(n) {
  const out = Buffer.alloc(n);
  const c = webCrypto();
  for (let off = 0; off < n; off += 65536) c.getRandomValues(out.subarray(off, Math.min(n, off + 65536)));
  return out;
}

/** 常数时间比较（长度不同与 Node 一样抛错） */
function timingSafeEqual(a, b) {
  if (a.length !== b.length) throw new RangeError('Input buffers must have the same byte length');
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

function randomUUID() {
  const c = webCrypto();
  if (typeof c.randomUUID === 'function') return c.randomUUID();
  const b = randomBytes(16);
  b[6] = (b[6] & 0x0f) | 0x40;
  b[8] = (b[8] & 0x3f) | 0x80;
  const h = b.toString('hex');
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
}

module.exports = { createHash, createHmac, randomBytes, timingSafeEqual, randomUUID };
