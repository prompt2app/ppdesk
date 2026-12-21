// 网络状态页（V0.2）：延时 / 帧延时 / 帧率 / 带宽 / 丢包率 / 连接通道 / 两端 IP / 版本
// 数据来源：nativeStats(label) 返回的 WebRTC 统计 + 管线统计（ppdeskNative），每秒刷新
import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'l10n.dart';
import 'rust/api/app.dart' as api;

const _bg = Color(0xFF0B0B0D);
const _card = Color(0xFF1C1C1E);
const _green = Color(0xFF34C759);
const _orange = Color(0xFFFF9500);
const _red = Color(0xFFFF453A);

class NetworkStatusPage extends StatefulWidget {
  final String label;
  final DateTime? streamStart;
  final int? Function() rttGetter;
  final Map<String, dynamic>? Function() abrGetter;
  final String appVersion;
  const NetworkStatusPage({
    super.key,
    required this.label,
    required this.streamStart,
    required this.rttGetter,
    required this.abrGetter,
    required this.appVersion,
  });

  @override
  State<NetworkStatusPage> createState() => _NetworkStatusPageState();
}

class _NetworkStatusPageState extends State<NetworkStatusPage> {
  Timer? _timer;
  bool _busy = false;
  List _stats = [];

  // 每秒差值算出的实时值
  int? _prevFrames;
  int? _prevBytes;
  DateTime? _prevAt;
  double? _fps;
  double? _kbps;
  double? _lossPct;
  double? _frameMs;
  double? _statsRttMs;
  String _channel = '-';
  String _peerIp = '-';
  String _localIp = '-';
  String _osVersion = '';

  @override
  void initState() {
    super.initState();
    final m = RegExp(r'\d+(\.\d+)+').firstMatch(Platform.operatingSystemVersion);
    _osVersion = '${Platform.isIOS ? 'iOS' : 'Android'} ${m?.group(0) ?? Platform.operatingSystemVersion}';
    _tick();
    _timer = Timer.periodic(const Duration(seconds: 1), (_) => _tick());
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  Future<void> _tick() async {
    if (_busy) return;
    _busy = true;
    try {
      final r = await api.nativeStats(label: widget.label);
      final v = jsonDecode(r);
      if (v is List && mounted) {
        setState(() {
          _stats = v;
          _parse();
        });
      }
    } catch (_) {
      // 会话已结束时保持上次数据
    } finally {
      _busy = false;
    }
    if (mounted) setState(() {});
  }

  Map<String, dynamic>? _first(String type, [bool Function(Map<String, dynamic>)? test]) {
    for (final e in _stats) {
      if (e is Map) {
        final m = Map<String, dynamic>.from(e);
        if (m['type'] == type && (test == null || test(m))) return m;
      }
    }
    return null;
  }

  static double? _num(dynamic v) => v is num ? v.toDouble() : null;

  void _parse() {
    final inbound = _first('inbound-rtp');
    final pairs = <Map<String, dynamic>>[];
    for (final e in _stats) {
      if (e is Map && e['type'] == 'candidate-pair') pairs.add(Map<String, dynamic>.from(e));
    }
    Map<String, dynamic>? pair;
    for (final p in pairs) {
      if (p['nominated'] == true) {
        pair = p;
        break;
      }
    }
    pair ??= pairs.where((p) => p['state'] == 'succeeded').firstOrNull;
    pair ??= pairs.where((p) => ((_num(p['bytesReceived']) ?? 0) + (_num(p['bytesSent']) ?? 0)) > 0).firstOrNull;

    final cands = <String, Map<String, dynamic>>{};
    for (final e in _stats) {
      if (e is Map && (e['type'] == 'local-candidate' || e['type'] == 'remote-candidate')) {
        final m = Map<String, dynamic>.from(e);
        final id = m['id'];
        if (id != null) cands[id.toString()] = m;
      }
    }

    if (pair != null) {
      final local = cands[pair['localCandidateId']?.toString()];
      final remote = cands[pair['remoteCandidateId']?.toString()];
      final relay = local?['candidateType'] == 'relay' || remote?['candidateType'] == 'relay';
      final proto = (local?['relayProtocol'] ?? local?['protocol'] ?? remote?['relayProtocol'] ?? remote?['protocol'] ?? 'udp')
          .toString()
          .toUpperCase();
      final via = local?['candidateType'] == 'relay' && remote?['candidateType'] != 'relay' ? tr('（对方经中转）') : '';
      _channel = relay ? tf('中转 · {0}{1}', [proto, via]) : tf('点对点直连 · {0}', [proto]);
      final ra = remote?['address']?.toString();
      final la = local?['address']?.toString();
      if (ra != null && ra.isNotEmpty) _peerIp = ra;
      if (la != null && la.isNotEmpty) _localIp = la;
      final pairRtt = _num(pair['currentRoundTripTime']);
      if (pairRtt != null && pairRtt > 0) _statsRttMs = pairRtt * 1000;
    }

    if (inbound != null) {
      final dec = _num(inbound['framesDecoded']);
      final bytes = _num(inbound['bytesReceived']);
      final now = DateTime.now();
      if (_prevAt != null && (dec != null || bytes != null)) {
        final dt = now.difference(_prevAt!).inMilliseconds / 1000.0;
        if (dt > 0.2) {
          if (dec != null && _prevFrames != null && dec >= _prevFrames!) {
            _fps = (dec - _prevFrames!) / dt;
          }
          if (bytes != null && _prevBytes != null && bytes >= _prevBytes!) {
            _kbps = (bytes - _prevBytes!) * 8 / dt / 1000.0;
          }
        }
      }
      if (dec != null) _prevFrames = dec.toInt();
      if (bytes != null) _prevBytes = bytes.toInt();
      _prevAt = now;

      final lost = _num(inbound['packetsLost']);
      final recv = _num(inbound['packetsReceived']);
      if (lost != null && recv != null && (lost + recv) > 0) {
        _lossPct = lost / (lost + recv) * 100;
      } else {
        _lossPct = 0;
      }
      final native = inbound['ppdeskNative'];
      if (native is Map) {
        final d = _num(native['avgDecodeMs']);
        final p = _num(native['avgPresentMs']);
        if (d != null || p != null) _frameMs = (d ?? 0) + (p ?? 0);
      }
    }
  }

  int? get _rttMs {
    final r = widget.rttGetter();
    if (r != null) return r;
    final s = _statsRttMs;
    return s == null ? null : s.round();
  }

  String _fmtKbps(double? v) {
    if (v == null) return '-';
    if (v < 1000) return '${v.toStringAsFixed(1)} Kbps';
    return '${(v / 1000).toStringAsFixed(2)} Mbps';
  }

  String _fmtDur(Duration d) {
    final h = d.inHours, m = d.inMinutes % 60, s = d.inSeconds % 60;
    String two(int n) => n.toString().padLeft(2, '0');
    return '${two(h)}:${two(m)}:${two(s)}';
  }

  @override
  Widget build(BuildContext context) {
    final rtt = _rttMs;
    final rttColor = rtt == null ? Colors.white60 : rtt < 80 ? _green : rtt < 200 ? _orange : _red;
    final abr = widget.abrGetter();
    final abrOn = abr != null && abr['auto'] == true && abr['bitrate'] is num;
    final elapsed = widget.streamStart == null ? Duration.zero : DateTime.now().difference(widget.streamStart!);

    return AnnotatedRegion<SystemUiOverlayStyle>(
      value: SystemUiOverlayStyle.light,
      child: Scaffold(
        backgroundColor: _bg,
        appBar: AppBar(
          backgroundColor: _bg,
          surfaceTintColor: Colors.transparent,
          centerTitle: true,
          iconTheme: const IconThemeData(color: Colors.white),
          title: Text(tr('网络状态'), style: const TextStyle(color: Colors.white, fontSize: 17, fontWeight: FontWeight.w600)),
        ),
        body: ListView(
          padding: const EdgeInsets.fromLTRB(16, 4, 16, 32),
          children: [
            Container(
              padding: const EdgeInsets.all(16),
              decoration: BoxDecoration(color: _card, borderRadius: BorderRadius.circular(16)),
              child: Column(children: [
                Row(children: [
                  const _BarsIcon(color: _green),
                  const SizedBox(width: 10),
                  Text(tr('网络延时'), style: const TextStyle(color: Colors.white70, fontSize: 14)),
                  const Spacer(),
                  Text(rtt == null ? '--' : '$rtt ms', style: TextStyle(color: rttColor, fontSize: 28, fontWeight: FontWeight.w700)),
                ]),
                const Padding(padding: EdgeInsets.symmetric(vertical: 12), child: Divider(height: 1, color: Color(0x14FFFFFF))),
                Row(children: [
                  Expanded(child: _GridItem(label: tr('帧延时'), value: _frameMs == null ? '-' : '${_frameMs!.round()} ms')),
                  Expanded(child: _GridItem(label: tr('帧率'), value: _fps == null ? '-' : '${_fps!.round()} fps')),
                ]),
                const SizedBox(height: 12),
                Row(children: [
                  Expanded(child: _GridItem(label: tr('带宽占用'), value: _fmtKbps(_kbps))),
                  Expanded(child: _GridItem(label: tr('丢包率'), value: _lossPct == null ? '-' : '${_lossPct!.toStringAsFixed(1)}%')),
                ]),
              ]),
            ),
            if (abrOn) ...[
              const SizedBox(height: 10),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 9),
                decoration: BoxDecoration(
                  color: _orange.withValues(alpha: 0.13),
                  border: Border.all(color: _orange.withValues(alpha: 0.28)),
                  borderRadius: BorderRadius.circular(12),
                ),
                child: Row(children: [
                  const Icon(Icons.timeline, size: 17, color: Color(0xFFFFB45C)),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      tf('弱网自适应：已自动降码率至 {0} Mbps', [((abr['bitrate'] as num) / 1e6).toStringAsFixed(2)]) +
                          (abr['loss'] is num ? tf('（丢包 {0}%）', [(abr['loss'] as num).toStringAsFixed(1)]) : ''),
                      style: const TextStyle(color: Color(0xFFFFB45C), fontSize: 12.5, height: 1.35),
                    ),
                  ),
                ]),
              ),
            ],
            Padding(
              padding: const EdgeInsets.fromLTRB(4, 16, 4, 8),
              child: Text(tr('连接信息'), style: const TextStyle(color: Colors.white54, fontSize: 13)),
            ),
            Container(
              decoration: BoxDecoration(color: _card, borderRadius: BorderRadius.circular(14)),
              child: Column(children: [
                _Kv(label: tr('连接时间'), value: _fmtDur(elapsed)),
                const _KvDivider(),
                _Kv(
                  label: tr('连接通道'),
                  valueWidget: Row(mainAxisSize: MainAxisSize.min, children: [
                    Container(width: 7, height: 7, decoration: const BoxDecoration(color: _green, shape: BoxShape.circle)),
                    const SizedBox(width: 6),
                    Text(_channel, style: const TextStyle(color: Colors.white, fontSize: 13.5)),
                  ]),
                ),
                const _KvDivider(),
                _Kv(label: tr('被控端 IP'), value: _peerIp),
                const _KvDivider(),
                _Kv(label: tr('控制端 IP'), value: _localIp),
                const _KvDivider(),
                _Kv(label: tr('客户端版本'), value: '${tr('PP远程')} ${widget.appVersion}', dim: true),
                const _KvDivider(),
                _Kv(label: tr('客户端系统'), value: _osVersion, dim: true),
              ]),
            ),
            Padding(
              padding: const EdgeInsets.only(top: 14),
              child: Center(child: Text(tr('数据每秒刷新 · 来自本机 WebRTC 统计'), style: const TextStyle(color: Color(0x48FFFFFF), fontSize: 11))),
            ),
          ],
        ),
      ),
    );
  }
}

class _BarsIcon extends StatelessWidget {
  final Color color;
  const _BarsIcon({required this.color});

  @override
  Widget build(BuildContext context) => SizedBox(
        width: 26,
        height: 22,
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.end,
          mainAxisAlignment: MainAxisAlignment.spaceBetween,
          children: [
            for (final h in [8.0, 12.0, 17.0, 22.0])
              Container(width: 5, height: h, decoration: BoxDecoration(color: color, borderRadius: BorderRadius.circular(1.5))),
          ],
        ),
      );
}

class _GridItem extends StatelessWidget {
  final String label;
  final String value;
  const _GridItem({required this.label, required this.value});

  @override
  Widget build(BuildContext context) => Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(label, style: const TextStyle(color: Colors.white54, fontSize: 12)),
          const SizedBox(height: 3),
          Text(value, style: const TextStyle(color: Colors.white, fontSize: 16, fontWeight: FontWeight.w600)),
        ],
      );
}

class _Kv extends StatelessWidget {
  final String label;
  final String? value;
  final Widget? valueWidget;
  final bool dim;
  const _Kv({required this.label, this.value, this.valueWidget, this.dim = false});

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 13),
        child: Row(children: [
          Text(label, style: const TextStyle(color: Color(0xA6FFFFFF), fontSize: 14)),
          const Spacer(),
          valueWidget ?? Text(value ?? '-', style: TextStyle(color: dim ? Colors.white60 : Colors.white, fontSize: 13.5)),
        ]),
      );
}

class _KvDivider extends StatelessWidget {
  const _KvDivider();

  @override
  Widget build(BuildContext context) => const Padding(
        padding: EdgeInsets.symmetric(horizontal: 14),
        child: Divider(height: 1, color: Color(0x14FFFFFF)),
      );
}
