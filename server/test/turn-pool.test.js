'use strict';

// 多台中转（TURN_POOL）：每次连接只给两端一台中转，按顺序挑第一台还有名额的
const { test, after } = require('node:test');
const assert = require('node:assert/strict');
const { startServer, TestClient, httpGet } = require('./helpers');
const { buildIceConfig, buildTurnPool } = require('../lib/config');

const ENV = { TURN_POOL: 'hk.example.com:1,gg.example.com', TURN_SECRET: 'pool-secret', TURNS_PORT: '5349' };
let server;

const turnOf = (list) => list.find((s) => s.username);
const hostOf = (list) => String([].concat(turnOf(list).urls)[0]).replace(/^turns?:([^:]+).*/, '$1');

test('TURN_POOL 解析', () => {
  const pool = buildTurnPool(ENV);
  assert.equal(pool.length, 2);
  assert.deepEqual(pool.map((e) => [e.host, e.slots]), [['hk.example.com', 1], ['gg.example.com', 0]]);
  assert.deepEqual(pool[0].urls, ['turn:hk.example.com:3478?transport=udp', 'turn:hk.example.com:3478?transport=tcp', 'turns:hk.example.com:5349?transport=tcp']);
  assert.deepEqual(pool[0].stun, ['stun:hk.example.com:3478']);
  assert.throws(() => buildTurnPool({ TURN_POOL: 'a b:x' }), /格式不对/);
  assert.throws(() => buildIceConfig({ TURN_POOL: 'a' }, { warn() {} }), /TURN_SECRET/);
});

test('多台中转按名额分配', async (t) => {
  const cfg = buildIceConfig(ENV, { warn() {} });
  server = await startServer({ iceServers: cfg.iceServers, turn: cfg.turn });

  const a = new TestClient();
  const b = new TestClient();
  const c = new TestClient();
  const regA = await a.register();
  const regB = await b.register();
  await c.register();

  await t.test('注册时只给最后一台（兜底），STUN 也只有这一台', () => {
    assert.equal(hostOf(regA.iceServers), 'gg.example.com');
    assert.deepEqual(regA.iceServers.filter((s) => !s.username), [{ urls: 'stun:gg.example.com:3478' }]);
    assert.equal(regA.iceTtl, cfg.turn.ttl);
  });

  await t.test('连接开始时两端都收到这次用的那台（第一台有名额），且在 incoming 之前', async () => {
    a.send({ type: 'connect', targetId: regB.deviceId, connId: 'c1' });
    const iceA = await a.next('ice-servers');
    assert.equal(hostOf(iceA.iceServers), 'hk.example.com');
    assert.deepEqual(iceA.iceServers.filter((s) => !s.username), [{ urls: 'stun:hk.example.com:3478' }]);
    assert.ok(turnOf(iceA.iceServers).username.endsWith(':' + regA.deviceId));
    await b.next('incoming');
    const ice = b.queue.findIndex((m) => m.type === 'ice-servers');
    // 收到 incoming 时 ice-servers 必须已经到了（同一条 WebSocket 按发送顺序到达）
    assert.ok(ice >= 0, 'b 应收到 ice-servers');
    const iceB = b.queue.splice(ice, 1)[0];
    assert.equal(hostOf(iceB.iceServers), 'hk.example.com');
    assert.ok(turnOf(iceB.iceServers).username.endsWith(':' + regB.deviceId));
  });

  await t.test('第一台名额被中转会话占满后，新连接给下一台', async () => {
    b.send({ type: 'session-relay', connId: 'c1', on: true });
    await new Promise((r) => setTimeout(r, 50));
    const h = JSON.parse((await httpGet('/health')).body);
    assert.deepEqual(h.relayByServer, { 'hk.example.com': 1, 'gg.example.com': 0 });
    c.send({ type: 'connect', targetId: regB.deviceId, connId: 'c2' });
    assert.equal(hostOf((await c.next('ice-servers')).iceServers), 'gg.example.com');
    await b.next('incoming');
  });

  await t.test('直连的会话不占名额；中转会话结束后名额释放', async () => {
    b.send({ type: 'session-relay', connId: 'c1', on: false });
    await new Promise((r) => setTimeout(r, 50));
    c.send({ type: 'connect', targetId: regA.deviceId, connId: 'c3' });
    assert.equal(hostOf((await c.next('ice-servers')).iceServers), 'hk.example.com');
  });

  await a.close();
  await b.close();
  await c.close();
});

after(async () => {
  if (server) await server.close();
});
