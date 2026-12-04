'use strict';
// 连接类型判断、弱网自适应码率（纯函数）、TURN 临时凭证续期时机
const test = require('node:test');
const assert = require('node:assert/strict');
const R = require('../../src/renderer/common/rtc-common');
const { iceRefreshDelay, DEFAULT_ICE } = require('../../src/main/signaling');

test('连接类型：本地 host/srflx/prflx 为直连', () => {
  for (const t of ['host', 'srflx', 'prflx']) {
    const p = R.classifyPath({ candidateType: t, protocol: 'udp' }, { candidateType: 'host' });
    assert.equal(p.relay, false);
    assert.equal(p.label, '直连');
    assert.equal(p.localType, t);
    assert.equal(R.pathText(p), '直连');
  }
});

test('连接类型：本地 relay 为中转，显示到 TURN 的协议', () => {
  const tls = R.classifyPath({ candidateType: 'relay', protocol: 'udp', relayProtocol: 'tls' }, { candidateType: 'srflx' });
  assert.equal(tls.relay, true);
  assert.equal(tls.protocol, 'tls');
  assert.equal(R.pathText(tls), '中转 TLS');
  const udp = R.classifyPath({ candidateType: 'relay', relayProtocol: 'udp' }, { candidateType: 'host' });
  assert.equal(R.pathText(udp), '中转 UDP');
  const tcp = R.classifyPath({ candidateType: 'relay', relayProtocol: 'TCP' }, null);
  assert.equal(R.pathText(tcp), '中转 TCP');
  // 对端走中转、本端直连到对端的 relay 地址：仍是中转，协议本端不可见
  const remote = R.classifyPath({ candidateType: 'srflx' }, { candidateType: 'relay' });
  assert.equal(remote.relay, true);
  assert.equal(remote.via, 'remote');
  assert.equal(remote.protocol, null);
  assert.equal(R.pathText(remote), '中转（对方）');
  assert.equal(R.classifyPath(null, null), null);
  assert.equal(R.pathText(null), '');
});

test('丢包率：按两次采样的差值计算，样本不足返回 null', () => {
  assert.equal(R.computeLossRate(null, { packetsSent: 100, packetsLost: 0 }), null);
  assert.equal(R.computeLossRate({ packetsSent: 0, packetsLost: 0 }, { packetsSent: 200, packetsLost: 20 }), 0.1);
  assert.equal(R.computeLossRate({ packetsSent: 100, packetsLost: 5 }, { packetsSent: 110, packetsLost: 9 }), null, '包太少');
  assert.equal(R.computeLossRate({ packetsSent: 100, packetsLost: 9 }, { packetsSent: 300, packetsLost: 5 }), 0, '累计值回退按 0');
  assert.equal(R.computeLossRate({ packetsSent: 0, packetsLost: 0 }, { packetsSent: 100, packetsLost: 500 }), 1);
});

test('自适应码率：丢包 > 5% 降 30%，不低于下限', () => {
  const ceiling = 5000000;
  let s = R.createAbrState(ceiling);
  assert.deepEqual(s, { ceiling, bitrate: ceiling, goodSince: null });
  let r = R.abrStep(s, { loss: 0.08 }, 0);
  assert.equal(r.action, 'down');
  assert.equal(r.changed, true);
  assert.equal(r.state.bitrate, 3500000);
  assert.equal(s.bitrate, ceiling, '不修改入参');
  s = r.state;
  for (let i = 0; i < 50; i++) s = R.abrStep(s, { loss: 0.5 }, i * 2000).state;
  assert.equal(s.bitrate, 500000, '下限为档位上限 10%（且 ≥300Kbps）');
  r = R.abrStep(s, { loss: 0.5 }, 200000);
  assert.equal(r.changed, false);
  // 档位很低时下限 300Kbps
  let low = R.createAbrState(2000000);
  for (let i = 0; i < 50; i++) low = R.abrStep(low, { loss: 0.2 }, i).state;
  assert.equal(low.bitrate, 300000);
});

test('自适应码率：丢包 < 1% 持续 10s 后逐步回升到档位上限', () => {
  const ceiling = 5000000;
  let s = R.abrStep(R.createAbrState(ceiling), { loss: 0.1 }, 0).state; // 3.5M
  s = R.abrStep(s, { loss: 0.1 }, 2000).state; // 2.45M
  assert.equal(s.bitrate, 2450000);
  let t = 4000;
  // 好网络开始计时，10s 内不回升
  for (; t < 14000; t += 2000) {
    const r = R.abrStep(s, { loss: 0.002 }, t);
    assert.equal(r.changed, false, 't=' + t);
    s = r.state;
  }
  let r = R.abrStep(s, { loss: 0 }, t); // 刚满 10s
  assert.equal(r.action, 'up');
  assert.equal(r.state.bitrate, 2950000);
  s = r.state;
  const steps = [];
  for (let i = 0; i < 10; i++) {
    t += 2000;
    r = R.abrStep(s, { loss: 0 }, t);
    s = r.state;
    steps.push(s.bitrate);
  }
  assert.equal(s.bitrate, ceiling, '回升到档位上限为止');
  assert.ok(steps.every((b, i) => i === 0 || b >= steps[i - 1]));
  r = R.abrStep(s, { loss: 0 }, t + 2000);
  assert.equal(r.changed, false, '到上限后不再变化');
});

test('自适应码率：1%~5% 保持并重新计时；样本不足不改变', () => {
  let s = R.abrStep(R.createAbrState(5000000), { loss: 0.1 }, 0).state;
  s = R.abrStep(s, { loss: 0 }, 2000).state;
  assert.equal(s.goodSince, 2000);
  let r = R.abrStep(s, { loss: 0.03 }, 4000);
  assert.equal(r.changed, false);
  assert.equal(r.state.goodSince, null, '中等丢包打断回升计时');
  s = r.state;
  r = R.abrStep(s, { loss: 0 }, 12000);
  assert.equal(r.changed, false, '重新计时，还没到 10s');
  s = r.state;
  assert.equal(R.abrStep(s, { loss: 0 }, 21000).changed, false);
  assert.equal(R.abrStep(s, { loss: 0 }, 22000).changed, true);
  const same = R.abrStep(s, { loss: null }, 50000);
  assert.equal(same.changed, false);
  assert.deepEqual(same.state, s);
});

test('TURN 临时凭证过半时续期；静态凭证不续期；默认不带 Google STUN', () => {
  assert.deepEqual(DEFAULT_ICE, []);
  assert.equal(iceRefreshDelay(undefined), null);
  assert.equal(iceRefreshDelay(0), null);
  assert.equal(iceRefreshDelay(86400), 43200 * 1000);
  assert.equal(iceRefreshDelay(60), 60 * 1000, '最短 60 秒');
});

test('地址类型与掩码：日志只记网段，不记完整 IP', () => {
  assert.equal(R.addrKind('192.168.1.23'), 'lan');
  assert.equal(R.addrKind('10.0.0.8'), 'lan');
  assert.equal(R.addrKind('172.20.48.1'), 'lan');
  assert.equal(R.addrKind('172.32.0.1'), 'public');
  assert.equal(R.addrKind('198.18.0.1'), 'proxy');
  assert.equal(R.addrKind('100.100.1.2'), 'cgnat');
  assert.equal(R.addrKind('abcd-1234.local'), 'mdns');
  assert.equal(R.addrKind('8.8.8.8'), 'public');
  assert.equal(R.addrKind('fdfe:dcba:9876::1'), 'ipv6-lan');
  assert.equal(R.addrKind('2408:8207::1'), 'ipv6');
  assert.equal(R.addrKind(''), 'unknown');
  assert.equal(R.maskAddr('192.168.1.23'), '192.168.1.*');
  assert.equal(R.maskAddr('abcd.local'), '*.local');
  assert.equal(R.maskAddr('2408:8207:1855::1'), '2408:8207:*');
  const d = R.describeCandidate({ candidate: 'candidate:1 1 udp 2122194687 192.168.1.246 54561 typ host generation 0' });
  assert.deepEqual(d, { type: 'host', protocol: 'udp', kind: 'lan', net: '192.168.1.*' });
  assert.equal(R.describeCandidate('garbage'), null);
});

function fakeReport(list) {
  return { forEach: (fn) => list.forEach(fn) };
}

test('ICE 摘要：同一网段却走了中转 → 给出「局域网直连失败」', () => {
  const report = fakeReport([
    { type: 'transport', selectedCandidatePairId: 'p1' },
    { type: 'candidate-pair', id: 'p1', localCandidateId: 'l3', remoteCandidateId: 'r2', state: 'succeeded', currentRoundTripTime: 0.354 },
    { type: 'candidate-pair', id: 'p2', localCandidateId: 'l1', remoteCandidateId: 'r1', state: 'failed' },
    { type: 'local-candidate', id: 'l1', candidateType: 'host', protocol: 'udp', address: '192.168.1.246' },
    { type: 'local-candidate', id: 'l2', candidateType: 'host', protocol: 'udp', address: '198.18.0.1' },
    { type: 'local-candidate', id: 'l3', candidateType: 'relay', protocol: 'udp', relayProtocol: 'udp', address: '47.1.2.3' },
    { type: 'remote-candidate', id: 'r1', candidateType: 'host', protocol: 'udp', address: '192.168.1.188' },
    { type: 'remote-candidate', id: 'r2', candidateType: 'relay', protocol: 'udp', address: '47.1.2.3' }
  ]);
  const sum = R.summarizeIce(report);
  assert.equal(sum.path.relay, true);
  assert.equal(R.pathText(sum.path), '中转 UDP');
  assert.equal(sum.selected.rtt, 354);
  assert.equal(sum.lan.sameSubnet, true);
  assert.equal(sum.lan.proxy, true);
  assert.equal(sum.lanHint, '局域网直连失败');
  assert.equal(sum.path.lanHint, '局域网直连失败');
  assert.deepEqual(sum.pairs, { succeeded: 1, failed: 1 });
  const line = R.formatIceSummary(sum);
  assert.match(line, /选中 中转 UDP：本地 relay\/udp\(public 47\.1\.2\.\*\)/);
  assert.match(line, /同一网段/);
  assert.match(line, /本机有代理 TUN 网卡/);
  assert.doesNotMatch(line, /192\.168\.1\.246|192\.168\.1\.188/, '不记完整局域网地址');
  assert.match(R.lanHintShort(sum.path, 'mac'), /本地网络/);
  assert.match(R.lanHintDetail(sum.path, 'win'), /防火墙/);
  assert.doesNotMatch(R.lanHintDetail(sum.path, 'win'), /本地网络」权限/);
});

test('ICE 摘要：直连或不在同一局域网时不提示；公网出口相同也算同一局域网', () => {
  const direct = R.summarizeIce(fakeReport([
    { type: 'candidate-pair', id: 'p', localCandidateId: 'l', remoteCandidateId: 'r', state: 'succeeded', nominated: true },
    { type: 'local-candidate', id: 'l', candidateType: 'host', protocol: 'udp', address: '192.168.1.246' },
    { type: 'remote-candidate', id: 'r', candidateType: 'host', protocol: 'udp', address: '192.168.1.188' }
  ]));
  assert.equal(direct.path.relay, false);
  assert.equal(direct.lanHint, null);
  const far = R.summarizeIce(fakeReport([
    { type: 'transport', selectedCandidatePairId: 'p' },
    { type: 'candidate-pair', id: 'p', localCandidateId: 'l', remoteCandidateId: 'r', state: 'succeeded' },
    { type: 'local-candidate', id: 'l', candidateType: 'relay', relayProtocol: 'tls', address: '47.1.2.3' },
    { type: 'local-candidate', id: 'h', candidateType: 'host', address: '192.168.1.5' },
    { type: 'remote-candidate', id: 'r', candidateType: 'host', address: '10.0.0.9' }
  ]));
  assert.equal(far.path.relay, true);
  assert.equal(far.lanHint, null);
  const nat = R.summarizeIce(fakeReport([
    { type: 'transport', selectedCandidatePairId: 'p' },
    { type: 'candidate-pair', id: 'p', localCandidateId: 'l', remoteCandidateId: 'r', state: 'succeeded' },
    { type: 'local-candidate', id: 'l', candidateType: 'relay', relayProtocol: 'udp', address: '47.1.2.3' },
    { type: 'local-candidate', id: 's', candidateType: 'srflx', address: '58.1.2.3' },
    { type: 'remote-candidate', id: 'r', candidateType: 'srflx', address: '58.1.2.3' }
  ]));
  assert.equal(nat.lan.sameNat, true);
  assert.equal(nat.lanHint, '局域网直连失败');
  assert.equal(R.summarizeIce(fakeReport([])).selected, null);
  assert.match(R.formatIceSummary(R.summarizeIce(fakeReport([]))), /尚无选中的候选对/);
});

test('mac 同一局域网却走中转：弹本地网络权限提示框（其他平台 / 直连不弹）', () => {
  const path = { relay: true, lanHint: '局域网直连失败', proxy: true };
  const p = R.localNetworkPrompt(path, 'mac', 'PP远程 Rust预览版');
  assert.ok(p);
  assert.match(p.title, /中转/);
  assert.match(p.message, /系统设置 › 隐私与安全性 › 本地网络/);
  assert.match(p.message, /「PP远程 Rust预览版」/);
  assert.match(p.message, /TUN/);
  assert.doesNotMatch(R.localNetworkPrompt({ ...path, proxy: false }, 'mac').message, /TUN/);
  assert.match(R.localNetworkPrompt(path, 'mac').message, /「PP远程」/);
  assert.equal(R.localNetworkPrompt(path, 'win'), null);
  assert.equal(R.localNetworkPrompt({ relay: false }, 'mac'), null);
  assert.equal(R.localNetworkPrompt(null, 'mac'), null);
});

test('ICE 摘要：没有 selectedCandidatePairId 时挑最近在收发的已提名候选对，不取第一个（误显示「中转（对方）」）', () => {
  // WebKit（Rust 版控制端）不给 transport.selectedCandidatePairId；早先提名过的中转候选对排在前面但早已不用
  const sum = R.summarizeIce(fakeReport([
    { type: 'candidate-pair', id: 'old', localCandidateId: 'l', remoteCandidateId: 'rr', state: 'succeeded', nominated: true,
      lastPacketReceivedTimestamp: 1000, bytesReceived: 5000 },
    { type: 'candidate-pair', id: 'cur', localCandidateId: 'l', remoteCandidateId: 'rs', state: 'succeeded', nominated: true,
      lastPacketReceivedTimestamp: 9000, bytesReceived: 900000 },
    { type: 'local-candidate', id: 'l', candidateType: 'host', protocol: 'udp', address: '192.168.1.94' },
    { type: 'remote-candidate', id: 'rr', candidateType: 'relay', protocol: 'udp', address: '34.92.156.98' },
    { type: 'remote-candidate', id: 'rs', candidateType: 'srflx', protocol: 'udp', address: '35.1.2.3' }
  ]));
  assert.equal(sum.path.relay, false);
  assert.equal(R.pathText(sum.path), '直连');
  // 有 selected:true 的优先
  const sel = R.summarizeIce(fakeReport([
    { type: 'candidate-pair', id: 'a', localCandidateId: 'l', remoteCandidateId: 'rs', state: 'succeeded', nominated: true, lastPacketReceivedTimestamp: 9000 },
    { type: 'candidate-pair', id: 'b', localCandidateId: 'l', remoteCandidateId: 'rr', state: 'succeeded', selected: true, lastPacketReceivedTimestamp: 1 },
    { type: 'local-candidate', id: 'l', candidateType: 'host', protocol: 'udp', address: '192.168.1.94' },
    { type: 'remote-candidate', id: 'rr', candidateType: 'relay', protocol: 'udp', address: '34.92.156.98' },
    { type: 'remote-candidate', id: 'rs', candidateType: 'srflx', protocol: 'udp', address: '35.1.2.3' }
  ]));
  assert.equal(R.pathText(sel.path), '中转（对方）');
});

test('ICE 摘要：多个 transport 时用有选中候选对的那个；两端协议对不上的候选对不用', () => {
  const sum = R.summarizeIce(fakeReport([
    { type: 'transport', id: 't0' },
    { type: 'transport', id: 't1', selectedCandidatePairId: 'p' },
    { type: 'candidate-pair', id: 'p', localCandidateId: 'l', remoteCandidateId: 'r', state: 'succeeded', currentRoundTripTime: 0.056 },
    { type: 'local-candidate', id: 'l', candidateType: 'srflx', protocol: 'udp', address: '35.1.2.3' },
    { type: 'remote-candidate', id: 'r', candidateType: 'srflx', protocol: 'udp', address: '111.197.232.1' }
  ]));
  assert.equal(sum.selected.rtt, 56);
  assert.equal(R.pathText(sum.path), '直连');
  // 现场日志「本地 prflx/tcp ⇄ 对方 srflx/udp」：不可能的组合，改用协议一致、在收发的候选对
  const bad = R.summarizeIce(fakeReport([
    { type: 'transport', selectedCandidatePairId: 'x' },
    { type: 'candidate-pair', id: 'x', localCandidateId: 'lt', remoteCandidateId: 'ru', state: 'succeeded' },
    { type: 'candidate-pair', id: 'y', localCandidateId: 'lu', remoteCandidateId: 'ru', state: 'succeeded', nominated: true, bytesSent: 100 },
    { type: 'local-candidate', id: 'lt', candidateType: 'prflx', protocol: 'tcp', address: '198.18.2.5' },
    { type: 'local-candidate', id: 'lu', candidateType: 'srflx', protocol: 'udp', address: '35.1.2.3' },
    { type: 'remote-candidate', id: 'ru', candidateType: 'srflx', protocol: 'udp', address: '111.197.232.1' }
  ]));
  assert.equal(bad.selected.local.type, 'srflx');
  assert.equal(bad.selected.local.protocol, 'udp');
  // 本地和对方候选的 id 相同也不会混（分开查）
  const same = R.summarizeIce(fakeReport([
    { type: 'transport', selectedCandidatePairId: 'p' },
    { type: 'candidate-pair', id: 'p', localCandidateId: 'c1', remoteCandidateId: 'c1', state: 'succeeded' },
    { type: 'local-candidate', id: 'c1', candidateType: 'host', protocol: 'udp', address: '192.168.1.94' },
    { type: 'remote-candidate', id: 'c1', candidateType: 'relay', protocol: 'udp', address: '34.92.156.98' }
  ]));
  assert.equal(same.selected.local.type, 'host');
  assert.equal(same.selected.remote.type, 'relay');
  assert.equal(R.pathText(same.path), '中转（对方）');
});

test('ICE 摘要：对方 prflx 地址是 TURN 服务器地址 → 中转（对方）；普通 prflx 仍是直连；本地 TURN TCP/TLS 显示协议', () => {
  const viaTurn = R.summarizeIce(fakeReport([
    { type: 'transport', selectedCandidatePairId: 'p' },
    { type: 'candidate-pair', id: 'p', localCandidateId: 'l', remoteCandidateId: 'r', state: 'succeeded' },
    { type: 'local-candidate', id: 'l', candidateType: 'srflx', protocol: 'udp', address: '111.197.232.1' },
    { type: 'local-candidate', id: 'lr', candidateType: 'relay', protocol: 'udp', relayProtocol: 'tcp', address: '34.92.156.98' },
    { type: 'remote-candidate', id: 'r', candidateType: 'prflx', protocol: 'udp', address: '34.92.156.98' }
  ]));
  assert.equal(R.pathText(viaTurn.path), '中转（对方）');
  const plain = R.summarizeIce(fakeReport([
    { type: 'transport', selectedCandidatePairId: 'p' },
    { type: 'candidate-pair', id: 'p', localCandidateId: 'l', remoteCandidateId: 'r', state: 'succeeded' },
    { type: 'local-candidate', id: 'l', candidateType: 'srflx', protocol: 'udp', address: '111.197.232.1' },
    { type: 'local-candidate', id: 'lr', candidateType: 'relay', protocol: 'udp', relayProtocol: 'udp', address: '34.92.156.98' },
    { type: 'remote-candidate', id: 'r', candidateType: 'prflx', protocol: 'udp', address: '35.1.2.3' }
  ]));
  assert.equal(R.pathText(plain.path), '直连');
  for (const proto of ['tcp', 'tls']) {
    const s = R.summarizeIce(fakeReport([
      { type: 'transport', selectedCandidatePairId: 'p' },
      { type: 'candidate-pair', id: 'p', localCandidateId: 'l', remoteCandidateId: 'r', state: 'succeeded' },
      { type: 'local-candidate', id: 'l', candidateType: 'relay', protocol: 'udp', relayProtocol: proto, address: '34.92.156.98' },
      { type: 'remote-candidate', id: 'r', candidateType: 'srflx', protocol: 'udp', address: '35.1.2.3' }
    ]));
    assert.equal(R.pathText(s.path), '中转 ' + proto.toUpperCase());
  }
});

test('工具栏 RTT：最近 3 次取中位数，偶发一次重传不跳到 500ms，连续变慢才跟着涨', () => {
  const h = [];
  assert.equal(R.rttDisplay(h), null);
  assert.equal(R.rttDisplay(h, 45), 45);
  assert.equal(R.rttDisplay(h, 520), 45);
  assert.equal(R.rttDisplay(h, 48), 48);
  assert.equal(R.rttDisplay(h, 47), 48);
  assert.equal(R.rttDisplay(h, 300), 48);
  assert.equal(R.rttDisplay(h, 310), 300);
  assert.equal(h.length, 3);
});
