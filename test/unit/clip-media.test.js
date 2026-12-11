'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const R = require('../../src/renderer/common/rtc-common');

// 假的 DataChannel：记下发出的消息（字符串是 JSON 头，二进制是分片）
function fakeChannel() {
  const sent = [];
  return { readyState: 'open', bufferedAmount: 0, bufferedAmountLowThreshold: 0, sent, send(d) { sent.push(d); } };
}

// 假的文件：只需要 name / size / slice().arrayBuffer()
function fakeFile(name, bytes) {
  return {
    name,
    size: bytes.length,
    slice(a, b) { return { arrayBuffer: async () => bytes.slice(a, b).buffer }; },
  };
}

test('剪贴板文件：file-start 带上 clip 字段，分片和 file-end 与普通文件相同', async () => {
  const dc = fakeChannel();
  const bytes = new Uint8Array(40 * 1024 + 7).map((_, i) => i & 255);
  const clip = { bid: 'b1', kind: 'files', index: 1, count: 3 };
  const id = await R.sendFile(dc, fakeFile('a.bin', bytes), { id: 'f-1', extra: { clip } });
  assert.equal(id, 'f-1');
  const head = JSON.parse(dc.sent[0]);
  assert.deepEqual(head, { t: 'file-start', id: 'f-1', name: 'a.bin', size: bytes.length, clip });
  const pieces = dc.sent.slice(1, -1);
  assert.equal(pieces.reduce((n, p) => n + p.byteLength, 0), bytes.length, '分片加起来是整个文件');
  assert.ok(pieces.every((p) => p.byteLength <= R.CHUNK_SIZE), '每片不超过 16KB');
  assert.deepEqual(JSON.parse(dc.sent[dc.sent.length - 1]), { t: 'file-end', id: 'f-1' });
});

test('普通文件（没有 extra）的 file-start 不带 clip 字段', async () => {
  const dc = fakeChannel();
  await R.sendFile(dc, fakeFile('x.txt', new Uint8Array([1, 2, 3])), { id: 'f-2' });
  assert.deepEqual(JSON.parse(dc.sent[0]), { t: 'file-start', id: 'f-2', name: 'x.txt', size: 3 });
});

test('剪贴板图片 / 文件的上限常量与被控端 Rust 版一致', () => {
  assert.equal(R.CLIP_IMG_MAX, 10 * 1024 * 1024);
  assert.equal(R.CLIP_FILES_MAX, 100 * 1024 * 1024);
});
