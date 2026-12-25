// 控制页：一次远程控制会话（照桌面 viewer.js 的流程：信令 → 验证 → 原生 WebRTC → 画面 + 输入）
import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'app_info.dart';
import 'bus.dart';
import 'guide_page.dart';
import 'keys.dart';
import 'app_dialog.dart';
import 'l10n.dart';
import 'theme.dart';
import 'network_page.dart';
import 'notices.dart';
import 'prefs.dart';
import 'reasons.dart';
import 'rust/api/app.dart' as api;
import 'screen_settings_page.dart';

const _connectTimeout = Duration(seconds: 30);
const _verifyTimeout = Duration(seconds: 45);
const _offerTimeout = Duration(seconds: 30);
const _iceTimeout = Duration(seconds: 15);
const _pingEvery = Duration(seconds: 2);
const _moveSettle = Duration(milliseconds: 120);
const _reconnectGrace = Duration(minutes: 3);

List<(String, String)> get _qualities => [('smooth', tr('流畅')), ('balanced', tr('均衡')), ('hd', tr('高清'))];

enum Phase { connecting, auth, waiting, streaming, ended }

class ViewerPage extends StatefulWidget {
  final String label;
  final String peerId;
  final String title;
  const ViewerPage({super.key, required this.label, required this.peerId, required this.title});

  @override
  State<ViewerPage> createState() => _ViewerPageState();
}

class _ViewerPageState extends State<ViewerPage> {
  String get label => widget.label;

  // ---------------------------------------------------------------- 会话状态
  Phase phase = Phase.connecting;
  String peerId = '';
  String hostName = '';
  String hostPlatform = '';
  String quality = 'balanced';
  bool relayFull = false;
  bool autoAuth = false;
  bool verifying = false;
  bool offerSeen = false;
  bool everConnected = false;
  DateTime? lostAt;
  DateTime? streamStart;
  String waitTitle = '正在连接…'; // 显示时翻译（tr）
  String waitSub = '';
  String authMsg = '';
  bool authMsgError = true;
  bool remember = true;
  /// 勾了记住却没保存：画面出来后提示一次原因（提示条只在远程画面里显示）
  bool pwNotSaved = false;
  ReasonInfo? endInfo;
  String endDuration = '';

  final _timers = <String, Timer>{};
  final _subs = <StreamSubscription>[];
  bool _popped = false;
  bool _closing = false;
  bool _endedNoticed = false;

  // 通道
  bool ctrlOpen = false;
  bool inputOpen = false;
  int? rtt;
  final List<int> _rttHist = [];
  List<Map<String, dynamic>> displays = [];
  dynamic currentDisplay;

  // 画面
  ui.Image? image;
  int videoW = 0, videoH = 0;
  bool _decoding = false;
  bool _framePending = false;
  Size _box = Size.zero;
  Rect _base = Rect.zero; // contain 铺满的画面区域
  Rect? _zoomRect; // 缩放后的画面区域（null = 未缩放）
  String _layoutKey = '';

  // 输入
  bool trackpad = true;
  Offset cursor = const Offset(0.5, 0.5); // 远端坐标 0..1
  int _mmSeq = 0;
  Map<String, dynamic>? _unsettledMove;
  final Set<int> _pressed = {};
  final Map<int, Offset> _pointers = {};
  Offset _downPos = Offset.zero;
  DateTime _downAt = DateTime.now();
  bool _moved = false;
  bool _dragging = false;
  bool _multi = false; // 本次手势出现过双指
  bool _pinching = false;
  double _pinchDist = 0;
  Offset _pinchCenter = Offset.zero;
  double _scrollPxX = 0;
  double _scrollPxY = 0;
  DateTime _lastClickAt = DateTime(0);
  Offset _lastClickPos = Offset.zero;
  int _clickCount = 0;
  // 直接模式点击反馈（方案 C 系统风深底点）：按住显示半透明深灰底 + 白点，松开 140ms 略放大淡出
  final Map<int, DateTime> _touchDownAt = {};
  final List<({Offset pos, DateTime start})> _ripples = [];
  Timer? _fxTimer;
  // 触控板抬手防抖：手指停住后触点漂移（抬起瞬间的微小位移）不直接移动光标，累计超过阈值才算真正移动
  DateTime _ptrLastAt = DateTime(0);
  DateTime _ptrActiveAt = DateTime(0);
  Offset _ptrMicro = Offset.zero;
  static const double _microDeadzone = 2.0; // 逻辑像素
  static const double _microPauseMs = 50; // 超过这么久没明显移动视为“停住”

  // 键盘
  final _kbFocus = FocusNode();
  final _kbCtl = TextEditingController(text: _sentinel);
  static const _sentinel = '\u200b\u200b';
  bool keyboardOn = false;
  final Set<String> sticky = {};
  final _codeCtl = TextEditingController();
  final _codeFocus = FocusNode();

  String toast = '';

  // V0.2：剪贴板开关 / 悬浮鼠标按键 / 仅观看 / 自动隐藏工具栏 / 传输清晰度 / 降码率状态
  bool clipSync = true;
  bool showMouseButtons = false;
  bool viewOnly = false;
  String autoHideToolbar = 'none'; // 'mapping' | 'all' | 'none'
  String clarity = 'auto'; // auto | orig | 1080 | 720
  bool bannerDismissed = false;
  Map<String, dynamic>? abrInfo;
  bool _holdDown = false;
  double _knobPos = 0; // 滚轮滑块相对中间位置的偏移（松手回中）
  double _downKnob = 0;
  double _dragAcc = 0;
  bool _knobDrag = false;

  @override
  void initState() {
    super.initState();
    peerId = widget.peerId;
    hostName = widget.title;
    clipSync = Prefs.get('clip_sync', true);
    showMouseButtons = Prefs.get('show_mouse_buttons', false);
    autoHideToolbar = Prefs.get('auto_hide_toolbar', 'none');
    clarity = Prefs.get('clarity_$peerId', 'auto');
    _subs.add(Bus.I.effect.listen(_onEffect));
    _subs.add(Bus.I.native.listen(_onNativeMsg));
    _subs.add(Bus.I.frame.listen((l) {
      if (l == label) _pullFrame();
    }));
    _kbCtl.selection = const TextSelection.collapsed(offset: _sentinel.length);
    _start(first: true);
  }

  @override
  void dispose() {
    _teardown();
    try {
      // 退出控制页时恢复默认方向（首页为竖屏，控制页可旋转）
      SystemChrome.setPreferredOrientations([
        DeviceOrientation.portraitUp,
        DeviceOrientation.landscapeLeft,
        DeviceOrientation.landscapeRight,
      ]);
    } catch (_) {}
    for (final s in _subs) {
      s.cancel();
    }
    if (!_closing) {
      try {
        api.viewerWindowClosed(label: label);
      } catch (_) {}
    }
    image?.dispose();
    _kbFocus.dispose();
    _kbCtl.dispose();
    _codeCtl.dispose();
    _codeFocus.dispose();
    super.dispose();
  }

  // ---------------------------------------------------------------- 生命周期

  /// 页面加载（首次或重试）：照桌面 reload 的顺序，loads>1 时 core 会生成新 connId 重新连接
  void _start({bool first = false}) {
    try {
      api.viewerPageLoadStarted(label: label);
      api.viewerSubscribe(label: label);
      api.viewerPageLoaded(label: label);
    } catch (_) {}
    final s = tryJson(_safe(() => api.viewerGetSession(label: label)));
    if (s is! Map) {
      _end('session-missing', fromPeer: true);
      return;
    }
    peerId = (s['peerId'] ?? peerId).toString();
    final pn = s['peerName'];
    if (pn is String && pn.isNotEmpty) hostName = pn;
    final pp = s['peerPlatform'];
    if (pp is String && pp.isNotEmpty) hostPlatform = pp;
    relayFull = s['relayFull'] == true;
    final dq = s['defaultQuality'];
    if (dq is String && const ['smooth', 'balanced', 'hd'].contains(dq)) quality = dq;
    setState(() {
      phase = Phase.connecting;
      waitTitle = tr('正在连接…');
      waitSub = _fmtId(peerId);
    });
    _setTimer('connect', _connectTimeout, () {
      if (phase == Phase.connecting) _end('timeout');
    });
  }

  String? _safe(String? Function() f) {
    try {
      return f();
    } catch (_) {
      return null;
    }
  }

  void _retry() {
    _teardown();
    image?.dispose();
    setState(() {
      image = null;
      videoW = videoH = 0;
      phase = Phase.connecting;
      endInfo = null;
      autoAuth = false;
      verifying = false;
      offerSeen = false;
      everConnected = false;
      lostAt = null;
      streamStart = null;
      ctrlOpen = inputOpen = false;
      rtt = null;
      displays = [];
      currentDisplay = null;
      authMsg = '';
      _zoomRect = null;
      _layoutKey = '';
    });
    _start();
  }

  void _setTimer(String k, Duration d, VoidCallback f) {
    _timers.remove(k)?.cancel();
    _timers[k] = Timer(d, () {
      _timers.remove(k);
      if (mounted) f();
    });
  }

  void _setPeriodic(String k, Duration d, VoidCallback f) {
    _timers.remove(k)?.cancel();
    _timers[k] = Timer.periodic(d, (_) {
      if (mounted) f();
    });
  }

  void _clearTimer(String k) => _timers.remove(k)?.cancel();

  void _kickFx() {
    _fxTimer ??= Timer.periodic(const Duration(milliseconds: 16), (_) {
      if (!mounted) return;
      final now = DateTime.now();
      _ripples.removeWhere((r) => now.difference(r.start).inMilliseconds >= 160);
      // 清理已经不存在的触点（防御）
      _touchDownAt.removeWhere((k, _) => !_pointers.containsKey(k));
      if (_ripples.isEmpty && _touchDownAt.isEmpty) {
        _fxTimer?.cancel();
        _fxTimer = null;
      }
      setState(() {});
    });
  }

  void _clearFx() {
    _fxTimer?.cancel();
    _fxTimer = null;
    _touchDownAt.clear();
    _ripples.clear();
  }

  void _teardown() {
    if (ctrlOpen) _sendCtrl({'t': 'release-all', 'fromPlatform': _fromPlatform});
    for (final t in _timers.values) {
      t.cancel();
    }
    _timers.clear();
    _pressed.clear();
    _pointers.clear();
    _clearFx();
    sticky.clear();
  }

  void _end(String reason, {bool fromPeer = false, String? extra}) {
    if (phase == Phase.ended) return;
    var r = reason;
    if (relayFull && (r == 'ice-failed' || r == 'ice-timeout')) r = 'relay-full';
    final wasStreaming = streamStart != null;
    if (!fromPeer) {
      try {
        api.viewerSendSignal(label: label, data: jsonEncode({'kind': 'hangup', 'reason': r.isEmpty ? 'viewer-closed' : r}));
        api.viewerEnded(label: label, reason: r);
      } catch (_) {}
    }
    _teardown();
    final info = reasonInfo(r, extra: extra, hostPlatform: hostPlatform);
    String dur = '';
    if (info.normal && wasStreaming) dur = _fmtDur(DateTime.now().difference(streamStart!));
    if (wasStreaming) _noticeEnded();
    _kbFocus.unfocus();
    setState(() {
      phase = Phase.ended;
      endInfo = info;
      endDuration = dur;
      keyboardOn = false;
    });
    if (fromPeer && info.normal) {
      // 对方正常结束：直接回主页，用提示条告知
      final msg = dur.isEmpty ? info.title : tf('{0}（本次时长 {1}）', [info.title, dur]);
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(SnackBar(content: Text(msg)));
      _closing = true;
      try {
        api.viewerClose(label: label, reason: r);
      } catch (_) {}
      _pop();
    }
  }

  void _pop() {
    if (_popped || !mounted) return;
    _popped = true;
    Navigator.of(context).pop();
  }

  /// 本机通知：与设备的远程会话已结束（时长 00:00:51），每次会话只记一条
  void _noticeEnded() {
    if (_endedNoticed || streamStart == null) return;
    _endedNoticed = true;
    Notices.add(
      kind: 'ended',
      name: hostName.isNotEmpty ? hostName : _fmtId(peerId),
      id: peerId,
      dur: Notices.clock(DateTime.now().difference(streamStart!)),
    );
  }

  /// 返回键 / 断开按钮
  Future<void> _requestClose() async {
    if (phase == Phase.ended) {
      _closing = true;
      try {
        api.viewerClose(label: label, reason: 'user');
      } catch (_) {}
      _pop();
      return;
    }
    bool asking = false;
    try {
      asking = api.viewerCloseRequested(label: label);
    } catch (_) {}
    if (!asking) {
      _closing = true;
      _noticeEnded();
      try {
        api.viewerClose(label: label, reason: 'user');
      } catch (_) {}
      _pop();
    }
    // asking = true：core 发了 ask-close 事件，在 _onEffect 里弹确认框
  }

  Future<void> _askClose(String message, String detail) async {
    final ok = await showAppDialog<bool>(
      context,
      title: message.isEmpty ? tr('断开远程控制？') : message,
      message: detail.isEmpty ? null : detail,
      forcePalette: P.darkMode,
      actions: [
        AppDialogAction(tr('取消'), value: false),
        AppDialogAction(tr('断开'), primary: true, destructive: true, value: true),
      ],
    );
    if (ok == true) {
      _closing = true;
      _noticeEnded();
    }
    try {
      api.viewerClosePromptResult(label: label, disconnect: ok == true);
    } catch (_) {}
  }

  // ---------------------------------------------------------------- 事件

  void _onEffect(Map<String, dynamic> m) {
    if (m['label'] != label) return;
    switch (m['kind']) {
      case 'signal':
        final d = m['data'];
        if (d is Map<String, dynamic>) _onSignal(d);
      case 'close':
        _closing = true;
        _pop();
      case 'ask-close':
        _askClose((m['message'] ?? '').toString(), (m['detail'] ?? '').toString());
      case 'reload':
        _retry();
    }
  }

  void _onSignal(Map<String, dynamic> d) {
    switch (d['kind']) {
      case 'challenge':
        if (!(phase == Phase.connecting || phase == Phase.auth || phase == Phase.waiting)) return;
        _clearTimer('connect');
        final hn = d['hostName'];
        if (hn is String && hn.isNotEmpty) hostName = hn;
        final hp = d['hostPlatform'];
        if (hp is String) hostPlatform = hp;
        if (d['autoAuth'] == true) {
          verifying = true;
          autoAuth = true;
          setState(() {
            phase = Phase.waiting;
            waitTitle = tr('正在使用保存的密码连接…');
            waitSub = hostName.isNotEmpty ? hostName : _fmtId(peerId);
          });
          _setTimer('verify', _verifyTimeout, () {
            if (verifying) _end('verify-timeout');
          });
          return;
        }
        verifying = false;
        setState(() => phase = Phase.auth);
        Future.delayed(const Duration(milliseconds: 50), () {
          if (mounted && phase == Phase.auth) _codeFocus.requestFocus();
        });
      case 'auth-result':
        if (!(phase == Phase.connecting || phase == Phase.auth || phase == Phase.waiting)) return;
        _clearTimer('verify');
        verifying = false;
        if (d['ok'] == true) {
          // 勾了记住却没保存：说清原因，否则下次又要输入，看起来像没反应（自动认证时没有 pwSaved）
          pwNotSaved = remember && d['pwSaved'] == false;
          autoAuth = false;
          setState(() {
            phase = Phase.waiting;
            waitTitle = tr('验证通过，正在等待对方画面…');
            waitSub = tr('正在建立点对点连接');
          });
          try {
            api.viewerRemember(
              label: label,
              dev: jsonEncode({'id': peerId, 'name': hostName.isNotEmpty ? hostName : _fmtId(peerId), 'platform': hostPlatform}),
            );
          } catch (_) {}
          _setTimer('offer', _offerTimeout, () {
            if (!offerSeen) _end('no-offer');
          });
          return;
        }
        final reason = (d['reason'] ?? '').toString();
        final wasAuto = autoAuth;
        autoAuth = false;
        if (reason == 'bad-code') {
          final rem = d['remaining'];
          if (rem is num && rem <= 0) {
            _end('too-many', fromPeer: true);
            return;
          }
          setState(() {
            phase = Phase.auth;
            authMsgError = true;
            authMsg = (d['savedInvalid'] == true || wasAuto)
                ? tr('保存的密码已失效（对方可能改了密码），已清除，请重新输入')
                : rem is num
                    ? tf('验证码错误，还可以尝试 {0} 次', [rem.toInt()])
                    : tr('验证码错误，请重新输入');
          });
          _codeCtl.clear();
          _codeFocus.requestFocus();
          return;
        }
        _end(reason.isEmpty ? 'rejected' : reason, fromPeer: true);
      case 'offer':
        if (offerSeen) return;
        offerSeen = true;
        _clearTimer('offer');
        _setTimer('ice', _iceTimeout, () {
          if (!everConnected) _end('ice-failed');
        });
        final replay = tryJson(_safe(() => api.nativeAttach(label: label)));
        if (replay is List) {
          for (final e in replay) {
            if (e is Map && e['e'] is String) _onNative(e['e'] as String, e['d']);
          }
        }
      case 'relay-full':
        relayFull = true;
      case 'connect-error':
        final r = (d['reason'] ?? '').toString();
        _end(r.isEmpty ? 'offline' : r, fromPeer: true);
      case 'bye':
        final r = (d['reason'] ?? '').toString();
        _end(r.isEmpty ? 'peer-closed' : r, fromPeer: true);
      case 'toast':
        final msg = d['msg'];
        if (msg is String && msg.isNotEmpty) _toast(msg);
    }
  }

  void _onNativeMsg(Map<String, dynamic> m) {
    if (m['label'] != label) return;
    final ev = m['event'];
    if (ev is String) _onNative(ev, m['payload']);
  }

  void _onNative(String ev, dynamic p) {
    if (phase == Phase.ended) return;
    final pm = p is Map ? p : const {};
    switch (ev) {
      case 'native:state':
        _onConnState((pm['connectionState'] ?? '').toString());
      case 'native:dc-open':
        final l = pm['label'];
        if (l == 'ctrl') _onCtrlOpen();
        if (l == 'input') inputOpen = true;
      case 'native:dc-close':
        final l = pm['label'];
        if (l == 'input') inputOpen = false;
        if (l == 'ctrl') {
          ctrlOpen = false;
          _setTimer('ctrlClosed', const Duration(milliseconds: 1200), () => _end('peer-closed', fromPeer: true));
        }
      case 'native:dc-msg':
        if (pm['label'] == 'ctrl' && pm['text'] is String) _onCtrlMsg(pm['text'] as String);
      case 'native:video':
        final w = pm['width'], h = pm['height'];
        if (w is num && h is num) {
          videoW = w.toInt();
          videoH = h.toInt();
        }
        _toStreaming();
      case 'native:first-frame':
        _toStreaming();
      case 'native:net-changed':
        break;
    }
  }

  void _onConnState(String s) {
    if (s == 'connected') {
      everConnected = true;
      _clearTimer('ice');
      _clearTimer('grace');
      setState(() {
        lostAt = null;
        if (phase == Phase.waiting) waitTitle = tr('已连接，正在接收画面…');
      });
      return;
    }
    if (s == 'disconnected' || s == 'failed') {
      if (!everConnected) {
        if (s == 'failed') _end('ice-failed');
        return;
      }
      if (lostAt != null) return;
      _releaseAllLocal();
      setState(() => lostAt = DateTime.now());
      _setPeriodic('lostTick', const Duration(seconds: 1), () {
        if (lostAt == null) {
          _clearTimer('lostTick');
        } else {
          setState(() {});
        }
      });
      _setTimer('grace', _reconnectGrace, () => _end('network-lost'));
    }
  }

  void _toStreaming() {
    if (phase != Phase.waiting) return;
    streamStart ??= DateTime.now();
    // 本机通知：已连接到设备
    Notices.add(kind: 'connected', name: hostName.isNotEmpty ? hostName : _fmtId(peerId), id: peerId);
    setState(() => phase = Phase.streaming);
    if (pwNotSaved) {
      pwNotSaved = false;
      _toast(tr('临时验证码每次会变，没有保存。用对方的固定密码连接一次就能记住'), 6000);
    }
  }

  // ---------------------------------------------------------------- 控制通道

  String get _fromPlatform => hostPlatform.isNotEmpty ? hostPlatform : 'win';

  bool _sendCtrl(Map<String, dynamic> obj) {
    if (!ctrlOpen) return false;
    api.nativeDcSend(label: label, ch: 'ctrl', text: jsonEncode(obj)).catchError((_) => BigInt.zero);
    return true;
  }

  /// 输入消息：带 fromPlatform（用对方系统 → 被控端不再做 Meta/Control 互换），重连中暂停；仅观看时丢弃
  bool _sendInput(Map<String, dynamic> obj) {
    if (lostAt != null && obj['t'] != 'release-all') return false;
    if (viewOnly && obj['t'] != 'release-all') return false;
    obj['fromPlatform'] = _fromPlatform;
    return _sendCtrl(obj);
  }

  void _onCtrlOpen() {
    ctrlOpen = true;
    _clearTimer('ctrlClosed');
    _sendCtrl({'t': 'client', 'mobile': true});
    _sendCtrl({'t': 'quality', 'level': quality});
    _sendCtrl({'t': 'clarity', 'v': clarity});
    _sendCtrl({'t': 'clip-caps', 'img': false, 'files': false});
    _sendCtrl({'t': 'net-caps', 'iceRestart': true, 'relayOnly': false});
    _sendCtrl({'t': 'clip-sync', 'on': clipSync});
    _ping();
    _setPeriodic('ping', _pingEvery, _ping);
  }

  void _ping() => _sendCtrl({'t': 'ping', 'ts': DateTime.now().millisecondsSinceEpoch});

  void _onCtrlMsg(String text) {
    final m = tryJson(text);
    if (m is! Map || m['t'] is! String) return;
    switch (m['t']) {
      case 'ping':
        _sendCtrl({'t': 'pong', 'ts': m['ts']});
      case 'pong':
        final ts = m['ts'];
        if (ts is num) {
          _rttHist.add(DateTime.now().millisecondsSinceEpoch - ts.toInt());
          if (_rttHist.length > 5) _rttHist.removeAt(0);
          final sorted = [..._rttHist]..sort();
          setState(() => rtt = sorted[sorted.length ~/ 2]);
        }
      case 'displays':
        final list = m['list'];
        if (list is! List) return;
        final prev = currentDisplay;
        setState(() {
          displays = list.whereType<Map>().map((e) => Map<String, dynamic>.from(e)).toList();
          currentDisplay = m['current'];
        });
        if (prev != null && prev.toString() != m['current'].toString()) {
          _toast(tf('已切换到 {0}', [_displayName(m['current'])]));
        }
      case 'clip':
        if (!clipSync) return;
        final t = m['text'];
        if (t is String && t.isNotEmpty) Clipboard.setData(ClipboardData(text: t));
      case 'abr':
        if (m['bitrate'] is num && m['ceiling'] is num) {
          setState(() => abrInfo = Map<String, dynamic>.from(m));
        }
      case 'toast':
        final t = m['msg'];
        if (t is String && t.isNotEmpty) _toast(t);
    }
  }

  String _displayName(dynamic id) {
    for (var i = 0; i < displays.length; i++) {
      if (displays[i]['id'].toString() == id.toString()) return tf('显示器 {0}', [i + 1]);
    }
    return tr('显示器');
  }

  void _toast(String msg, [int ms = 2500]) {
    setState(() => toast = msg);
    _setTimer('toast', Duration(milliseconds: ms), () => setState(() => toast = ''));
  }

  // ---------------------------------------------------------------- 画面

  void _pullFrame() {
    if (_decoding) {
      _framePending = true;
      return;
    }
    final f = api.takeFrame(label: label);
    if (f == null) return;
    _decoding = true;
    ui.decodeImageFromPixels(f.rgba, f.width, f.height, ui.PixelFormat.rgba8888, (img) {
      _decoding = false;
      if (!mounted) {
        img.dispose();
        return;
      }
      final old = image;
      setState(() {
        image = img;
        if (videoW != f.width || videoH != f.height) {
          videoW = f.width;
          videoH = f.height;
        }
      });
      old?.dispose();
      _toStreaming();
      if (_framePending) {
        _framePending = false;
        _pullFrame();
      }
    });
  }

  Rect get _view => _zoomRect ?? _base;

  void _layout(Size box) {
    _box = box;
    final vw = videoW > 0 ? videoW.toDouble() : 16.0;
    final vh = videoH > 0 ? videoH.toDouble() : 9.0;
    final s = math.min(box.width / vw, box.height / vh);
    final w = vw * s, h = vh * s;
    final base = Rect.fromLTWH((box.width - w) / 2, (box.height - h) / 2, w, h);
    if (base != _base) {
      _base = base;
      _zoomRect = null;
    }
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final key = '${base.left},${base.top},${base.width},${base.height},$dpr';
    if (key != _layoutKey && phase != Phase.ended) {
      _layoutKey = key;
      try {
        api.nativeLayout(
          label: label,
          layout: jsonEncode({
            'x': base.left, 'y': base.top, 'w': base.width, 'h': base.height,
            'vw': box.width, 'vh': box.height, 'dpr': dpr, 'visible': true, 'original': false,
          }),
        );
      } catch (_) {}
    }
  }

  // ---------------------------------------------------------------- 鼠标

  Offset _toRemote(Offset p) {
    final r = _view;
    if (r.width <= 0 || r.height <= 0) return cursor;
    return Offset(((p.dx - r.left) / r.width).clamp(0.0, 1.0), ((p.dy - r.top) / r.height).clamp(0.0, 1.0));
  }

  void _sendMove(Offset p, {bool reliable = false}) {
    if (lostAt != null || viewOnly) return;
    final msg = <String, dynamic>{'t': 'mm', 'x': p.dx, 'y': p.dy, 'q': ++_mmSeq, 'fromPlatform': _fromPlatform};
    final fast = !reliable && _pressed.isEmpty && inputOpen;
    if (fast) {
      api.nativeDcSend(label: label, ch: 'input', text: jsonEncode(msg)).catchError((_) => BigInt.zero);
      _unsettledMove = msg;
      _setTimer('moveSettle', _moveSettle, () {
        final m = _unsettledMove;
        _unsettledMove = null;
        if (m != null) _sendCtrl({...m, 'q': ++_mmSeq});
      });
    } else {
      _unsettledMove = null;
      _clearTimer('moveSettle');
      _sendCtrl(msg);
    }
  }

  void _down(int b, {int n = 1}) {
    _pressed.add(b);
    _sendInput({'t': 'md', 'b': b, 'n': n});
  }

  void _up(int b) {
    _pressed.remove(b);
    _sendInput({'t': 'mu', 'b': b});
  }

  void _click(Offset remote, int b) {
    _sendMove(remote, reliable: true);
    var n = 1;
    final now = DateTime.now();
    if (b == 0 && now.difference(_lastClickAt).inMilliseconds < 350 && (remote - _lastClickPos).distance < 0.03) {
      n = math.min(3, _clickCount + 1);
    }
    _clickCount = b == 0 ? n : 0;
    _lastClickAt = now;
    _lastClickPos = remote;
    _down(b, n: n);
    _up(b);
  }

  void _releaseAllLocal() {
    for (final b in [..._pressed]) {
      _up(b);
    }
    _dragging = false;
    _holdDown = false;
    if (ctrlOpen) _sendCtrl({'t': 'release-all', 'fromPlatform': _fromPlatform});
  }

  void _onPointerDown(PointerDownEvent e) {
    if (phase != Phase.streaming || viewOnly) return;
    _pointers[e.pointer] = e.localPosition;
    if (!trackpad) {
      _touchDownAt[e.pointer] = DateTime.now();
      _kickFx();
    }
    if (_pointers.length == 1) {
      _downPos = e.localPosition;
      _downAt = DateTime.now();
      _moved = false;
      _multi = false;
      _dragging = false;
      _pinching = false;
      _ptrLastAt = DateTime(0);
      _ptrActiveAt = DateTime(0);
      _ptrMicro = Offset.zero;
      if (trackpad) {
        _setTimer('longPress', const Duration(milliseconds: 450), () {
          if (_pointers.length == 1 && !_moved && !_multi) {
            HapticFeedback.mediumImpact();
            _dragging = true;
            _sendMove(cursor, reliable: true);
            _down(0);
          }
        });
      }
    } else if (_pointers.length == 2) {
      _clearTimer('longPress');
      if (_dragging) {
        _up(0);
        _dragging = false;
      }
      _multi = true;
      final ps = _pointers.values.toList();
      _pinchDist = (ps[0] - ps[1]).distance;
      _pinchCenter = (ps[0] + ps[1]) / 2;
      _scrollPxX = 0;
      _scrollPxY = 0;
      _sendMove(cursor, reliable: true);
    }
  }

  void _onPointerMove(PointerMoveEvent e) {
    if (phase != Phase.streaming || !_pointers.containsKey(e.pointer)) return;
    final prev = _pointers[e.pointer]!;
    _pointers[e.pointer] = e.localPosition;
    if (_pointers.length >= 2) {
      _twoFinger();
      return;
    }
    if (_multi) return; // 双指手势中抬起一指：剩下的那根不算单指操作
    if (!_moved && (e.localPosition - _downPos).distance > 8) {
      _moved = true;
      _clearTimer('longPress');
      if (!trackpad && !_dragging) {
        // 直接模式：按下的位置开始拖拽
        _dragging = true;
        _sendMove(_toRemote(_downPos), reliable: true);
        _down(0);
      }
    }
    if (!_moved && !_dragging) return;
    if (trackpad) {
      final r = _view;
      if (r.width <= 0) return;
      final now = DateTime.now();
      var d = e.localPosition - prev;
      final gap = now.difference(_ptrLastAt).inMilliseconds;
      if (gap > 120) _ptrMicro = Offset.zero; // 断档太久重新计数，避免旧抖动累积
      _ptrLastAt = now;
      final idle = now.difference(_ptrActiveAt).inMilliseconds > _microPauseMs;
      if (idle) {
        _ptrMicro += d;
        if (_ptrMicro.distance < _microDeadzone) return; // 停住后的微小漂移（抬手抖动）先忽略
        d = _ptrMicro;
        _ptrMicro = Offset.zero;
      }
      if (d.distance >= 0.6) _ptrActiveAt = now;
      const speed = 1.3;
      cursor = Offset(
        (cursor.dx + d.dx * speed / r.width).clamp(0.0, 1.0),
        (cursor.dy + d.dy * speed / r.height).clamp(0.0, 1.0),
      );
      _followCursor();
      setState(() {});
      _sendMove(cursor);
    } else {
      cursor = _toRemote(e.localPosition);
      setState(() {});
      _sendMove(cursor);
    }
  }

  void _twoFinger() {
    final ps = _pointers.values.take(2).toList();
    final dist = (ps[0] - ps[1]).distance;
    final center = (ps[0] + ps[1]) / 2;
    final ratio = _pinchDist > 0 ? dist / _pinchDist : 1.0;
    if (!_pinching && (ratio - 1).abs() > 0.05) _pinching = true;
    if (_pinching) {
      _zoomBy(ratio, center, center - _pinchCenter);
      _pinchDist = dist;
      _pinchCenter = center;
      _moved = true;
      return;
    }
    final dy = center.dy - _pinchCenter.dy;
    final dx = center.dx - _pinchCenter.dx;
    if (dy.abs() + dx.abs() < 1) return;
    _moved = true;
    _pinchCenter = center;
    _wheelByPixels(-dx * 2, -dy * 2);
  }

  /// 按屏幕像素滚动（双指滑动 / 拖动滚轮条）。
  /// 协议 dy>0 向下滚；被控端换算（ppdesk-input::scroll_amount）：mac 按像素，Windows 1 格 = 120 ≈ 100，Linux 1 格 = 100。
  /// Windows/Linux 必须攒够整格发 100，否则发 1、2 这种零头系统会吞掉（网页完全滚不动）。
  void _wheelByPixels(double dx, double dy) {
    if (viewOnly || lostAt != null) return;
    if (hostPlatform == 'mac') {
      final ex = dx.round(), ey = dy.round();
      if (ex == 0 && ey == 0) return;
      _sendInput({'t': 'wh', 'dx': ex, 'dy': ey});
      return;
    }
    _scrollPxX += dx;
    _scrollPxY += dy;
    const perNotch = 16.0;
    final nx = (_scrollPxX / perNotch).truncate();
    final ny = (_scrollPxY / perNotch).truncate();
    if (nx == 0 && ny == 0) return;
    _scrollPxX -= nx * perNotch;
    _scrollPxY -= ny * perNotch;
    _sendInput({'t': 'wh', 'dx': nx * 100, 'dy': ny * 100});
  }

  void _zoomBy(double ratio, Offset focal, Offset pan) {
    final r = _view;
    final base = _base;
    var scale = (r.width * ratio) / base.width;
    scale = scale.clamp(1.0, 4.0);
    if (scale <= 1.001) {
      setState(() => _zoomRect = null);
      return;
    }
    final k = scale * base.width / r.width;
    var left = focal.dx - (focal.dx - r.left) * k + pan.dx;
    var top = focal.dy - (focal.dy - r.top) * k + pan.dy;
    final w = base.width * scale, h = base.height * scale;
    setState(() => _zoomRect = _clampRect(Rect.fromLTWH(left, top, w, h)));
  }

  /// 缩放后画面不留出多余空白
  Rect _clampRect(Rect r) {
    double fix(double pos, double size, double box) {
      if (size <= box) return (box - size) / 2;
      return pos.clamp(box - size, 0.0);
    }

    return Rect.fromLTWH(fix(r.left, r.width, _box.width), fix(r.top, r.height, _box.height), r.width, r.height);
  }

  /// 触控板模式下放大时，光标靠边就跟着平移
  void _followCursor() {
    final r = _zoomRect;
    if (r == null) return;
    final p = Offset(r.left + cursor.dx * r.width, r.top + cursor.dy * r.height);
    const m = 40.0;
    var dx = 0.0, dy = 0.0;
    if (p.dx < m) dx = m - p.dx;
    if (p.dx > _box.width - m) dx = _box.width - m - p.dx;
    if (p.dy < m) dy = m - p.dy;
    if (p.dy > _box.height - m) dy = _box.height - m - p.dy;
    if (dx != 0 || dy != 0) _zoomRect = _clampRect(r.shift(Offset(dx, dy)));
  }

  void _onPointerUp(PointerEvent e) {
    if (!_pointers.containsKey(e.pointer)) return;
    _pointers.remove(e.pointer);
    if (_touchDownAt.remove(e.pointer) != null) {
      _ripples.add((pos: e.localPosition, start: DateTime.now()));
      _kickFx();
    }
    if (_pointers.isNotEmpty) return;
    _clearTimer('longPress');
    final quick = DateTime.now().difference(_downAt).inMilliseconds < 300;
    if (_multi) {
      if (!_moved && quick) {
        _click(trackpad ? cursor : _toRemote(_downPos), 2);
      }
    } else if (_dragging) {
      _up(0);
    } else if (!_moved && quick && e is PointerUpEvent) {
      if (trackpad) {
        _click(cursor, 0);
      } else {
        cursor = _toRemote(_downPos);
        setState(() {});
        _click(cursor, 0);
      }
    }
    _dragging = false;
    _multi = false;
    _pinching = false;
    _ptrMicro = Offset.zero;
  }

  // ---------------------------------------------------------------- 键盘

  void _toggleKeyboard() {
    if (keyboardOn) {
      _kbFocus.unfocus();
      setState(() => keyboardOn = false);
    } else {
      setState(() => keyboardOn = true);
      _kbFocus.requestFocus();
      SystemChannels.textInput.invokeMethod('TextInput.show');
    }
  }

  void _tap(String code, String key, {bool shift = false}) {
    if (sticky.isNotEmpty || shift) {
      final mods = [...sticky, if (shift && !sticky.contains('ShiftLeft')) 'ShiftLeft'];
      _sendInput({'t': 'combo', 'keys': [...mods, code]});
      if (sticky.isNotEmpty) setState(() => sticky.clear());
      return;
    }
    _sendInput({'t': 'kd', 'code': code, 'key': key});
    _sendInput({'t': 'ku', 'code': code, 'key': key});
  }

  void _pasteText(String s) {
    if (s.isEmpty || viewOnly) return;
    _sendCtrl({'t': 'clip', 'text': s});
    final mac = hostPlatform == 'mac';
    _sendCtrl({'t': 'combo', 'keys': [mac ? 'MetaLeft' : 'ControlLeft', 'KeyV'], 'fromPlatform': _fromPlatform});
  }

  void _onKbChanged(String v) {
    final value = _kbCtl.value;
    if (value.composing.isValid && !value.composing.isCollapsed) return; // 输入法组字中
    if (v == _sentinel) return;
    final text = v.replaceAll('\u200b', '');
    if (text.isEmpty && v.length < _sentinel.length) {
      for (var i = 0; i < _sentinel.length - v.length; i++) {
        _tap('Backspace', 'Backspace');
      }
    } else {
      final buf = StringBuffer();
      void flush() {
        if (buf.isNotEmpty) {
          _pasteText(buf.toString());
          buf.clear();
        }
      }

      for (final ch in text.characters) {
        final k = strokeFor(ch);
        if (k == null) {
          buf.write(ch);
        } else {
          flush();
          _tap(k.code, k.key, shift: k.shift);
        }
      }
      flush();
    }
    _kbCtl.value = const TextEditingValue(text: _sentinel, selection: TextSelection.collapsed(offset: _sentinel.length));
  }

  // ---------------------------------------------------------------- 菜单（V0.2 操作面板 / 键盘 / 屏幕设置）

  Widget _seg(List<(String, String)> items, String cur, ValueChanged<String> on) {
    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(color: const Color(0xFF1C1C1E), borderRadius: BorderRadius.circular(10)),
      child: Row(children: [
        for (final (v, t) in items)
          Expanded(
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: () => on(v),
              child: Container(
                height: 32,
                alignment: Alignment.center,
                decoration: BoxDecoration(
                  color: v == cur ? const Color(0xFF0A84FF) : Colors.transparent,
                  borderRadius: BorderRadius.circular(8),
                ),
                child: Text(t,
                    style: TextStyle(
                      color: v == cur ? Colors.white : Colors.white70,
                      fontSize: 13.5,
                      fontWeight: v == cur ? FontWeight.w600 : FontWeight.w400,
                    )),
              ),
            ),
          ),
      ]),
    );
  }

  /// 触控模式分段：屏幕触控（直接点击） / 触控板（移动鼠标指针）
  Widget _touchSeg(VoidCallback sync) {
    Widget item(bool tp, IconData icon, String label) {
      final on = trackpad == tp;
      return Expanded(
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: () {
            if (trackpad == tp) return;
            HapticFeedback.selectionClick();
            _clearFx();
            setState(() => trackpad = tp);
            _toast(tp ? tr('触控板模式') : tr('直接点击模式'));
            sync();
          },
          child: Container(
            height: 34,
            alignment: Alignment.center,
            decoration: BoxDecoration(color: on ? const Color(0xFF0A84FF) : Colors.transparent, borderRadius: BorderRadius.circular(8)),
            child: Row(mainAxisSize: MainAxisSize.min, children: [
              Icon(icon, size: 15, color: on ? Colors.white : Colors.white70),
              const SizedBox(width: 5),
              Text(label, style: TextStyle(color: on ? Colors.white : Colors.white70, fontSize: 13.5, fontWeight: on ? FontWeight.w600 : FontWeight.w400)),
            ]),
          ),
        ),
      );
    }

    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(color: const Color(0xFF1C1C1E), borderRadius: BorderRadius.circular(10)),
      child: Row(children: [
        item(false, Icons.touch_app_outlined, tr('屏幕触控')),
        item(true, Icons.ads_click, tr('触控板')),
      ]),
    );
  }

  Widget _sheetCard(List<Widget> children) => Container(
        decoration: BoxDecoration(color: const Color(0xFF2C2C2E), borderRadius: BorderRadius.circular(14)),
        clipBehavior: Clip.antiAlias,
        child: Column(children: children),
      );

  Widget _sheetDivider() => const Padding(
        padding: EdgeInsets.symmetric(horizontal: 14),
        child: Divider(height: 1, color: Color(0x14FFFFFF)),
      );

  Widget _panelLabel(String t) => Padding(
        padding: const EdgeInsets.fromLTRB(4, 11, 4, 6),
        child: Text(t, style: const TextStyle(color: Color(0x73FFFFFF), fontSize: 12)),
      );

  Widget _switch(bool on, ValueChanged<bool> onChanged) => GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: () => onChanged(!on),
        child: AnimatedContainer(
          duration: const Duration(milliseconds: 120),
          width: 46,
          height: 28,
          padding: const EdgeInsets.all(3),
          alignment: on ? Alignment.centerRight : Alignment.centerLeft,
          decoration: BoxDecoration(color: on ? const Color(0xFF0A84FF) : const Color(0xFF3A3A3C), borderRadius: BorderRadius.circular(14)),
          child: Container(width: 22, height: 22, decoration: const BoxDecoration(color: Colors.white, shape: BoxShape.circle)),
        ),
      );

  String get _autoHideLabel => switch (autoHideToolbar) {
        'mapping' => tr('按键映射启用时隐藏'),
        'all' => tr('全局隐藏'),
        _ => tr('不隐藏'),
      };

  Widget _sheetRow({
    required IconData icon,
    required String label,
    String? sub,
    Widget? trailing,
    VoidCallback? onTap,
    Color? textColor,
    Color? iconColor,
    bool chevron = false,
  }) {
    return InkWell(
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 11),
        child: Row(children: [
          Icon(icon, size: 20, color: iconColor ?? const Color(0xE6FFFFFF)),
          const SizedBox(width: 10),
          Expanded(
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Text(label, style: TextStyle(color: textColor ?? Colors.white, fontSize: 15)),
              if (sub != null)
                Padding(
                  padding: const EdgeInsets.only(top: 2),
                  child: Text(sub, style: const TextStyle(color: Color(0x70FFFFFF), fontSize: 11.5)),
                ),
            ]),
          ),
          if (trailing != null) trailing,
          if (chevron) const Padding(padding: EdgeInsets.only(left: 4), child: Icon(Icons.chevron_right, size: 20, color: Color(0x48FFFFFF))),
        ]),
      ),
    );
  }

  Widget _quickTile(IconData icon, String label, Color fg, Color bg, VoidCallback onTap, {bool active = false}) => InkWell(
        borderRadius: BorderRadius.circular(14),
        onTap: onTap,
        child: Container(
          height: 62,
          decoration: BoxDecoration(
            color: active ? fg : const Color(0xFF2C2C2E),
            borderRadius: BorderRadius.circular(14),
          ),
          child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
            Container(
              width: 28,
              height: 28,
              decoration: BoxDecoration(color: active ? Colors.white.withValues(alpha: 0.24) : bg, shape: BoxShape.circle),
              child: Icon(icon, size: 16, color: active ? Colors.white : fg),
            ),
            const SizedBox(height: 5),
            Text(label, style: TextStyle(color: active ? Colors.white : const Color(0xFFF2F2F7), fontSize: 12, fontWeight: active ? FontWeight.w600 : FontWeight.w400)),
          ]),
        ),
      );

  String _displaySummary() {
    if (displays.isEmpty) return '';
    final i = displays.indexWhere((d) => d['id'].toString() == currentDisplay.toString());
    if (i < 0) return tf('显示器 {0} 个', [displays.length]);
    final d = displays[i];
    final w = d['width'], h = d['height'];
    final base = tf('显示器 {0}', [i + 1]);
    return (w is num && h is num) ? '$base · ${w.toInt()}×${h.toInt()}' : base;
  }

  void _showPanel() {
    showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      backgroundColor: const Color(0xFF1C1C1E),
      shape: const RoundedRectangleBorder(borderRadius: BorderRadius.vertical(top: Radius.circular(24))),
      builder: (c) => StatefulBuilder(
        builder: (c, setSheet) {
          void sync() => setSheet(() {});
          final curName = _displaySummary();
          return ConstrainedBox(
            constraints: BoxConstraints(maxHeight: MediaQuery.sizeOf(context).height * 0.92),
            child: SafeArea(
              top: false,
              child: SingleChildScrollView(
                padding: EdgeInsets.fromLTRB(16, 10, 16, 16 + MediaQuery.viewInsetsOf(context).bottom),
                child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                  Center(child: Container(width: 38, height: 5, decoration: BoxDecoration(color: const Color(0x40FFFFFF), borderRadius: BorderRadius.circular(3)))),
                  const SizedBox(height: 10),
                  Row(children: [
                    Text(tr('操作'), style: const TextStyle(color: Colors.white, fontSize: 16, fontWeight: FontWeight.w600)),
                    const Spacer(),
                    InkResponse(onTap: () => Navigator.pop(c), radius: 20, child: const Icon(Icons.close, color: Color(0xCCFFFFFF), size: 20)),
                  ]),
                  const SizedBox(height: 10),
                  Builder(builder: (ctx) {
                    final landNow = MediaQuery.of(ctx).orientation == Orientation.landscape;
                    return Row(children: [
                      Expanded(
                          child: _quickTile(Icons.logout, tr('退出远控'), const Color(0xFFFF6961), const Color(0x33FF453A), () {
                        Navigator.pop(c);
                        _requestClose();
                      })),
                      const SizedBox(width: 10),
                      Expanded(
                          child: _quickTile(Icons.screen_rotation, tr('旋转屏幕'), const Color(0xFF4DA3FF), const Color(0x380A84FF), () {
                        Navigator.pop(c);
                        _toggleRotate();
                      }, active: landNow)),
                      const SizedBox(width: 10),
                      Expanded(
                          child: _quickTile(Icons.visibility_outlined, tr(viewOnly ? '仅观看中' : '仅观看'), const Color(0xFFDA8FFF), const Color(0x38BF5AF2), () {
                        Navigator.pop(c);
                        _toggleViewOnly();
                      }, active: viewOnly)),
                    ]);
                  }),
                  _panelLabel(tr('操作')),
                  _sheetCard([
                    Padding(
                      padding: const EdgeInsets.fromLTRB(14, 10, 14, 4),
                      child: Row(children: [
                        const Icon(Icons.touch_app_outlined, size: 18, color: Color(0xE6FFFFFF)),
                        const SizedBox(width: 8),
                        Text(tr('触控模式'), style: const TextStyle(color: Color(0xE6FFFFFF), fontSize: 14.5)),
                      ]),
                    ),
                    Padding(
                      padding: const EdgeInsets.all(10),
                      child: _touchSeg(sync),
                    ),
                    _sheetDivider(),
                    _sheetRow(
                      icon: Icons.mouse_outlined,
                      label: tr('显示鼠标按键'),
                      trailing: _switch(showMouseButtons, (v) {
                        setState(() => showMouseButtons = v);
                        Prefs.set('show_mouse_buttons', v);
                        sync();
                      }),
                    ),
                    _sheetDivider(),
                    _sheetRow(
                      icon: Icons.content_paste_outlined,
                      label: tr('同步剪贴板'),
                      trailing: _switch(clipSync, (v) {
                        setState(() {
                          clipSync = v;
                          if (v) bannerDismissed = true;
                        });
                        Prefs.set('clip_sync', v);
                        _sendCtrl({'t': 'clip-sync', 'on': v});
                        sync();
                      }),
                    ),
                    _sheetDivider(),
                    _sheetRow(icon: Icons.visibility_outlined, label: tr('自动隐藏工具栏'), sub: _autoHideLabel, chevron: true, onTap: () => _pickAutoHide(sync)),
                  ]),
                  _panelLabel(tr('画面')),
                  _sheetCard([
                    Padding(
                      padding: const EdgeInsets.fromLTRB(10, 10, 10, 8),
                      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                        Padding(
                          padding: const EdgeInsets.fromLTRB(4, 0, 4, 6),
                          child: Text(tr('画质'), style: const TextStyle(color: Color(0xB3FFFFFF), fontSize: 13)),
                        ),
                        _seg(_qualities, quality, (v) {
                          setState(() => quality = v);
                          _sendCtrl({'t': 'quality', 'level': v});
                          sync();
                        }),
                      ]),
                    ),
                    _sheetDivider(),
                    Padding(
                      padding: const EdgeInsets.fromLTRB(10, 10, 10, 10),
                      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                        Padding(
                          padding: const EdgeInsets.fromLTRB(4, 0, 4, 6),
                          child: Text(tr('传输清晰度'), style: const TextStyle(color: Color(0xB3FFFFFF), fontSize: 13)),
                        ),
                        _seg([('auto', tr('自动')), ('orig', tr('原画')), ('1080', '1080p'), ('720', '720p')], clarity, (v) {
                          setState(() => clarity = v);
                          Prefs.set('clarity_$peerId', v);
                          _sendCtrl({'t': 'clarity', 'v': v});
                          sync();
                        }),
                      ]),
                    ),
                  ]),
                  const SizedBox(height: 10),
                  _sheetCard([
                    _sheetRow(
                      icon: Icons.monitor_outlined,
                      label: tr('屏幕设置'),
                      trailing: Text(curName, style: const TextStyle(color: Color(0x8CFFFFFF), fontSize: 13)),
                      chevron: true,
                      onTap: () {
                        Navigator.pop(c);
                        _showScreenSettings();
                      },
                    ),
                    _sheetDivider(),
                    _sheetRow(
                      icon: Icons.timeline,
                      label: tr('网络状态'),
                      trailing: Row(mainAxisSize: MainAxisSize.min, children: [
                        Container(
                          width: 7,
                          height: 7,
                          decoration: BoxDecoration(
                            color: rtt == null
                                ? Colors.white38
                                : rtt! < 80
                                    ? const Color(0xFF34C759)
                                    : rtt! < 200
                                        ? const Color(0xFFFFCC00)
                                        : const Color(0xFFFF453A),
                            shape: BoxShape.circle,
                          ),
                        ),
                        const SizedBox(width: 6),
                        Text(rtt == null ? '--' : '$rtt ms', style: const TextStyle(color: Color(0x8CFFFFFF), fontSize: 13)),
                      ]),
                      chevron: true,
                      onTap: () {
                        Navigator.pop(c);
                        _openNetwork();
                      },
                    ),
                    _sheetDivider(),
                    _sheetRow(
                      icon: Icons.touch_app_outlined,
                      label: tr('操控指南'),
                      chevron: true,
                      onTap: () {
                        Navigator.pop(c);
                        _openGuide();
                      },
                    ),
                  ]),
                ]),
              ),
            ),
          );
        },
      ),
    );
  }

  void _pickAutoHide(VoidCallback sync) {
    showModalBottomSheet<void>(
      context: context,
      backgroundColor: const Color(0xFF1C1C1E),
      shape: const RoundedRectangleBorder(borderRadius: BorderRadius.vertical(top: Radius.circular(20))),
      builder: (c) => SafeArea(
        child: Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 16, 16),
          child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(tr('自动隐藏工具栏'), style: const TextStyle(color: Colors.white, fontSize: 16, fontWeight: FontWeight.w600)),
            const SizedBox(height: 8),
            _sheetCard([
              for (final (v, t) in [('mapping', tr('按键映射启用时隐藏')), ('all', tr('全局隐藏')), ('none', tr('不隐藏'))])
                InkWell(
                  onTap: () {
                    Navigator.pop(c);
                    setState(() => autoHideToolbar = v);
                    Prefs.set('auto_hide_toolbar', v);
                    sync();
                  },
                  child: Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 13),
                    child: Row(children: [
                      Container(
                        width: 22,
                        height: 22,
                        decoration: BoxDecoration(
                          shape: BoxShape.circle,
                          color: autoHideToolbar == v ? const Color(0xFF0A84FF) : Colors.transparent,
                          border: Border.all(color: autoHideToolbar == v ? const Color(0xFF0A84FF) : const Color(0x61FFFFFF), width: 1.5),
                        ),
                        child: autoHideToolbar == v ? const Icon(Icons.circle, size: 8, color: Colors.white) : null,
                      ),
                      const SizedBox(width: 10),
                      Text(t, style: const TextStyle(color: Colors.white, fontSize: 15)),
                    ]),
                  ),
                ),
            ]),
          ]),
        ),
      ),
    );
  }

  Future<void> _toggleRotate() async {
    final land = MediaQuery.of(context).orientation == Orientation.landscape;
    if (land) {
      await SystemChrome.setPreferredOrientations([DeviceOrientation.portraitUp]);
    } else {
      await SystemChrome.setPreferredOrientations([DeviceOrientation.landscapeLeft, DeviceOrientation.landscapeRight]);
    }
  }

  void _toggleViewOnly() {
    if (viewOnly) {
      setState(() => viewOnly = false);
      _toast(tr('已恢复控制'));
    } else {
      _releaseAllLocal();
      _clearFx();
      setState(() {
        viewOnly = true;
        _holdDown = false;
      });
      _toast(tr('已进入仅观看'));
    }
  }

  void _showDesktop() {
    if (viewOnly) {
      _toast(tr('仅观看中，无法操作'));
      return;
    }
    final mac = hostPlatform == 'mac';
    final keys = mac ? const ['MetaLeft', 'F3'] : const ['MetaLeft', 'KeyD'];
    if (_sendCtrl({'t': 'combo', 'keys': keys, 'fromPlatform': _fromPlatform})) {
      _toast(mac ? tr('已发送 显示桌面（⌘F3）') : tr('已发送 显示桌面（Win+D）'));
    }
  }

  void _enableClip() {
    setState(() {
      clipSync = true;
      bannerDismissed = true;
    });
    Prefs.set('clip_sync', true);
    _sendCtrl({'t': 'clip-sync', 'on': true});
    _toast(tr('已开启同步剪贴板'));
  }

  void _openNetwork() {
    Navigator.of(context).push(MaterialPageRoute(
      builder: (_) => NetworkStatusPage(
        label: label,
        streamStart: streamStart,
        rttGetter: () => rtt,
        abrGetter: () => abrInfo,
        appVersion: appVersion,
      ),
    ));
  }

  void _openGuide() {
    Navigator.of(context).push(MaterialPageRoute(builder: (_) => const GuidePage()));
  }

  void _showScreenSettings() {
    Navigator.of(context).push(MaterialPageRoute(
      builder: (_) => ScreenSettingsPage(
        displays: displays,
        currentDisplay: currentDisplay,
        quality: quality,
        clarity: clarity,
        onSwitchDisplay: (id) => _sendCtrl({'t': 'switch-display', 'id': id}),
        onQuality: (v) {
          setState(() => quality = v);
          _sendCtrl({'t': 'quality', 'level': v});
        },
        onClarity: (v) {
          setState(() => clarity = v);
          Prefs.set('clarity_$peerId', v);
          _sendCtrl({'t': 'clarity', 'v': v});
        },
      ),
    ));
  }

  // ---------------------------------------------------------------- 电脑键盘（三 Tab 弹层：输入法 / 快捷键 / 电脑键盘）

  void _showKeyboard() {
    final mac = hostPlatform == 'mac';
    String tab = 'pc'; // ime | shortcut | pc
    int kbPage = 0; // 电脑键盘：0 主键区，1 功能键区
    bool comboMode = true;
    bool editSc = false;
    var scList = parseShortcuts(Prefs.get<String>(mac ? 'shortcuts_mac' : 'shortcuts_win', '')) ?? defaultShortcuts(mac);

    void persistSc() => Prefs.set(mac ? 'shortcuts_mac' : 'shortcuts_win', encodeShortcuts(scList));

    var sawImeKb = false;
    showModalBottomSheet<void>(
      context: context,
      isScrollControlled: true,
      backgroundColor: Colors.black,
      shape: const RoundedRectangleBorder(borderRadius: BorderRadius.vertical(top: Radius.circular(24))),
      builder: (sheetCtx) => StatefulBuilder(
        builder: (sheetCtx, setSheet) {
          void sync() {
            if (sheetCtx.mounted) setSheet(() {});
            if (mounted) setState(() {});
          }

          void selectTab(String id) {
            if (tab == id) return;
            tab = id;
            sticky.clear(); // 切页时丢掉还按着的修饰键，避免输入法打字带上 Ctrl/⌘
            if (id == 'ime') {
              // 输入法 Tab：直接拉起系统输入法
              if (!keyboardOn) _toggleKeyboard();
            } else if (keyboardOn) {
              _toggleKeyboard();
            }
            sync();
          }

          Widget tabBtn(String id, String label) {
            final on = tab == id;
            return Expanded(
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: () => selectTab(id),
                child: SizedBox(
                  height: 46,
                  child: Stack(alignment: Alignment.center, children: [
                    Text(label,
                        style: TextStyle(
                          color: on ? const Color(0xFF3A7BFC) : const Color(0xFFF2F2F7),
                          fontSize: 18,
                          fontWeight: on ? FontWeight.w600 : FontWeight.w400,
                        )),
                    if (on)
                      Positioned(
                        bottom: 0,
                        child: Container(width: 62, height: 3, decoration: BoxDecoration(color: const Color(0xFF3A7BFC), borderRadius: BorderRadius.circular(2))),
                      ),
                  ]),
                ),
              ),
            );
          }

          Widget tabsRow() => Container(
                width: double.infinity,
                height: 54,
                decoration: const BoxDecoration(
                  color: Color(0xFF1C1C1E),
                  borderRadius: BorderRadius.vertical(top: Radius.circular(24)),
                  border: Border(bottom: BorderSide(color: Color(0x17FFFFFF), width: 0.5)),
                ),
                child: Stack(alignment: Alignment.center, children: [
                  Padding(
                    padding: const EdgeInsets.only(right: 46),
                    child: Row(children: [tabBtn('ime', tr('输入法')), tabBtn('shortcut', tr('快捷键')), tabBtn('pc', tr('电脑键盘'))]),
                  ),
                  Positioned(
                    right: 14,
                    child: GestureDetector(
                      behavior: HitTestBehavior.opaque,
                      onTap: () => Navigator.of(sheetCtx).pop(),
                      child: Container(
                        width: 32,
                        height: 32,
                        decoration: const BoxDecoration(color: Color(0xFFF2F2F7), shape: BoxShape.circle),
                        child: const Icon(Icons.close, size: 19, color: Color(0xFF1C1C1E)),
                      ),
                    ),
                  ),
                ]),
              );

          // ---------------------------------------------------------------- 电脑键盘页

          Widget kKeyBox({required Widget child, required VoidCallback onTap, int flex = 1, bool on = false}) => Expanded(
                flex: flex,
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: onTap,
                  child: Container(
                    height: 52,
                    alignment: Alignment.center,
                    decoration: BoxDecoration(color: on ? const Color(0xFF3A7BFC) : const Color(0xFF2C2C2E), borderRadius: BorderRadius.circular(10)),
                    child: child,
                  ),
                ),
              );

          Widget kKey(String label, {int flex = 1, double fontSize = 19, bool fn = false}) {
            final active = modifierKeys.containsKey(label) && comboMode && sticky.contains(modifierKeys[label]!.$1);
            return kKeyBox(
              flex: flex,
              on: active,
              onTap: () => _pcKeyTap(label, comboMode, sync),
              child: Text(label, maxLines: 1, overflow: TextOverflow.clip, style: TextStyle(color: Colors.white, fontSize: fn ? 14 : fontSize, height: 1.05)),
            );
          }

          Widget kChild(String label, Widget child) => kKeyBox(
                onTap: () => _pcKeyTap(label, comboMode, sync),
                child: child,
              );

          // 符号键：与 UU 一致，最左两键上下排列（上档 / 下档），其余左右并排
          Widget symKeyV(String top, String bottom, String key) => kKeyBox(
                onTap: () => _pcKeyTap(key, comboMode, sync),
                child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                  Text(top, style: const TextStyle(color: Colors.white, fontSize: 17, height: 1.05)),
                  const SizedBox(height: 2),
                  Text(bottom, style: const TextStyle(color: Colors.white, fontSize: 18, height: 1.05)),
                ]),
              );

          Widget symKeyH(String left, String right, String key) => kKeyBox(
                onTap: () => _pcKeyTap(key, comboMode, sync),
                child: Row(mainAxisSize: MainAxisSize.min, mainAxisAlignment: MainAxisAlignment.center, children: [
                  Text(left, style: const TextStyle(color: Colors.white, fontSize: 18, height: 1.05)),
                  const SizedBox(width: 3),
                  Text(right, style: const TextStyle(color: Colors.white, fontSize: 18, height: 1.05)),
                ]),
              );

          Widget krow(List<Widget> keys) => Padding(
                padding: const EdgeInsets.only(bottom: 5),
                child: Row(children: [
                  for (var i = 0; i < keys.length; i++) ...[if (i > 0) const SizedBox(width: 5), keys[i]],
                ]),
              );

          Widget modRow() {
            Widget mod(String canonical) {
              final pair = modifierKeys[canonical]!;
              final on = comboMode && sticky.contains(pair.$1);
              final Widget content;
              if (mac) {
                final (sym, name) = switch (canonical) {
                  'Ctrl' => ('⌃', 'Control'),
                  'Shift' => ('⇧', 'Shift'),
                  'Alt' => ('⌥', 'Option'),
                  _ => ('⌘', 'Command'),
                };
                content = Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                  Text(sym, style: const TextStyle(color: Colors.white, fontSize: 16, height: 1.05)),
                  Text(name, style: TextStyle(color: on ? Colors.white : const Color(0xB8FFFFFF), fontSize: 9.5, height: 1.15)),
                ]);
              } else if (canonical == 'Win') {
                content = const _WinLogo(size: 18, color: Colors.white);
              } else {
                content = Text(canonical, style: const TextStyle(color: Colors.white, fontSize: 16, height: 1.05));
              }
              return Expanded(
                flex: 4,
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTap: () => _pcKeyTap(canonical, comboMode, sync),
                  child: Container(
                    height: 46,
                    alignment: Alignment.center,
                    decoration: BoxDecoration(color: on ? const Color(0xFF3A7BFC) : const Color(0xFF2C2C2E), borderRadius: BorderRadius.circular(10)),
                    child: content,
                  ),
                ),
              );
            }

            return Padding(
              padding: const EdgeInsets.only(bottom: 10),
              child: Row(children: [
                Expanded(
                  flex: 8,
                  child: GestureDetector(
                    behavior: HitTestBehavior.opaque,
                    onTap: () {
                      comboMode = !comboMode;
                      if (!comboMode) sticky.clear();
                      HapticFeedback.selectionClick();
                      sync();
                    },
                    child: Row(children: [
                      const SizedBox(width: 6),
                      Container(
                        width: 19,
                        height: 19,
                        decoration: BoxDecoration(
                          color: comboMode ? const Color(0xFF3A7BFC) : Colors.transparent,
                          border: Border.all(color: comboMode ? const Color(0xFF3A7BFC) : const Color(0xE6F2F2F7), width: 1.6),
                          borderRadius: BorderRadius.circular(5),
                        ),
                        child: comboMode ? const Icon(Icons.check, size: 14, color: Colors.white) : null,
                      ),
                      const SizedBox(width: 10),
                      Flexible(
                        child: Text(tr('组合键模式'),
                            maxLines: 1, overflow: TextOverflow.clip, style: const TextStyle(color: Color(0xFFF2F2F7), fontSize: 17)),
                      ),
                    ]),
                  ),
                ),
                mod('Ctrl'),
                const SizedBox(width: 5),
                mod('Shift'),
                const SizedBox(width: 5),
                mod('Alt'),
                const SizedBox(width: 5),
                mod('Win'),
              ]),
            );
          }

          Widget pcMain() {
            return Column(children: [
              krow([
                symKeyV('_', '-', '-'),
                symKeyV('+', '=', '='),
                symKeyH('[', '{', '['),
                symKeyH(']', '}', ']'),
                symKeyH('|', r'\', r'\'),
                symKeyH(';', ':', ';'),
                symKeyH('"', "'", "'"),
                symKeyH('<', ',', ','),
                symKeyH('>', '.', '.'),
                symKeyH('?', '/', '/'),
              ]),
              krow([for (final c in '1234567890'.split('')) kKey(c, fontSize: 20)]),
              krow([for (final c in 'QWERTYUIOP'.split('')) kKey(c, fontSize: 20)]),
              krow([
                for (final c in 'ASDFGHJKL'.split('')) kKey(c, fontSize: 20),
                kChild('⌫', const Icon(Icons.arrow_back_rounded, size: 24, color: Colors.white)),
              ]),
              krow([
                for (final c in 'ZXCVBNM'.split('')) kKey(c, flex: 2, fontSize: 20),
                kKey('Space', flex: 3, fontSize: 15.5),
                kKey('Enter', flex: 3, fontSize: 15.5),
              ]),
            ]);
          }

          Widget pcFn() => Column(children: [
                krow([for (final t in const ['Esc', 'Tab', '~ `', 'PrtScr', 'ScrLk', 'Pause']) kKey(t, fn: true)]),
                krow([for (final t in const ['F1', 'F2', 'F3', 'Ins', 'Home', 'PgUp']) kKey(t, fn: true)]),
                krow([for (final t in const ['F4', 'F5', 'F6', 'Del', 'End', 'PgDn']) kKey(t, fn: true)]),
                krow([
                  for (final t in const ['F7', 'F8', 'F9', 'Caps']) kKey(t, fn: true),
                  kKey('▲', flex: 2, fontSize: 15),
                ]),
                krow([for (final t in const ['F10', 'F11', 'F12', '◀', '▼', '▶']) kKey(t, fn: true)]),
              ]);

          Widget pcKeyboard() {
            final body = kbPage == 0 ? pcMain() : pcFn();
            return GestureDetector(
              behavior: HitTestBehavior.opaque,
              onHorizontalDragEnd: (d) {
                final v = d.primaryVelocity ?? 0;
                if (v < -150 && kbPage == 0) {
                  kbPage = 1;
                  HapticFeedback.selectionClick();
                  sync();
                } else if (v > 150 && kbPage == 1) {
                  kbPage = 0;
                  HapticFeedback.selectionClick();
                  sync();
                }
              },
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(2, 0, 2, 0),
                  child: Column(children: [modRow(), body]),
                ),
                Padding(
                  padding: const EdgeInsets.only(top: 6, bottom: 10),
                  child: Row(mainAxisAlignment: MainAxisAlignment.center, children: [
                    for (var i = 0; i < 2; i++)
                      GestureDetector(
                        behavior: HitTestBehavior.opaque,
                        onTap: () {
                          if (kbPage != i) {
                            kbPage = i;
                            sync();
                          }
                        },
                        child: Padding(
                          padding: const EdgeInsets.symmetric(horizontal: 3, vertical: 6),
                          child: Container(
                            width: 22,
                            height: 4,
                            decoration: BoxDecoration(color: kbPage == i ? Colors.white : const Color(0x47FFFFFF), borderRadius: BorderRadius.circular(2)),
                          ),
                        ),
                      ),
                  ]),
                ),
              ]),
            );
          }

          // ---------------------------------------------------------------- 快捷键卡片页

          Widget shortcutsPage() {
            Widget card(PcShortcut s, int idx, double w) => SizedBox(
                  width: w,
                  height: 68,
                  child: GestureDetector(
                    behavior: HitTestBehavior.opaque,
                    onTap: () {
                      if (editSc) return;
                      HapticFeedback.selectionClick();
                      _sendShortcut(s);
                    },
                    child: Stack(children: [
                      Container(
                        width: w,
                        height: 68,
                        padding: const EdgeInsets.symmetric(horizontal: 4),
                        decoration: BoxDecoration(color: const Color(0xFF2C2C2E), borderRadius: BorderRadius.circular(12)),
                        child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                          Text(comboLabel(s.keys, mac),
                              maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: Colors.white, fontSize: 15, height: 1.25)),
                          Text(tr(s.name), maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: Colors.white, fontSize: 15, height: 1.25)),
                        ]),
                      ),
                      if (editSc)
                        Positioned(
                          top: 3,
                          right: 3,
                          child: GestureDetector(
                            behavior: HitTestBehavior.opaque,
                            onTap: () {
                              scList.removeAt(idx);
                              persistSc();
                              sync();
                            },
                            child: Container(
                              width: 22,
                              height: 22,
                              decoration: const BoxDecoration(color: Color(0xFFFF453A), shape: BoxShape.circle),
                              child: const Icon(Icons.remove, size: 15, color: Colors.white),
                            ),
                          ),
                        ),
                    ]),
                  ),
                );

            Widget editCard(double w) => SizedBox(
                  width: w,
                  height: 68,
                  child: GestureDetector(
                    behavior: HitTestBehavior.opaque,
                    onTap: () {
                      editSc = !editSc;
                      HapticFeedback.selectionClick();
                      sync();
                    },
                    child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                      Icon(editSc ? Icons.check_circle_outline : Icons.edit_outlined, size: 20, color: const Color(0xFF4DA3FF)),
                      const SizedBox(height: 2),
                      Text(editSc ? tr('完成') : tr('编辑'), style: const TextStyle(color: Color(0xFF4DA3FF), fontSize: 15)),
                    ]),
                  ),
                );

            Widget addCard(double w) => SizedBox(
                  width: w,
                  height: 68,
                  child: GestureDetector(
                    behavior: HitTestBehavior.opaque,
                    onTap: () async {
                      final s = await _shortcutDialog(mac);
                      if (s == null) return;
                      scList.add(s);
                      persistSc();
                      sync();
                    },
                    child: Container(
                      decoration: BoxDecoration(color: const Color(0xFF2C2C2E), borderRadius: BorderRadius.circular(12)),
                      child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                        const Icon(Icons.add, size: 22, color: Color(0xFF4DA3FF)),
                        const SizedBox(height: 2),
                        Text(tr('添加快捷键'), style: const TextStyle(color: Color(0xFF4DA3FF), fontSize: 14)),
                      ]),
                    ),
                  ),
                );

            return Column(mainAxisSize: MainAxisSize.min, children: [
              Padding(
                padding: const EdgeInsets.only(top: 10),
                child: LayoutBuilder(builder: (c2, cons) {
                  final w = (cons.maxWidth - 16) / 3;
                  return Wrap(spacing: 8, runSpacing: 8, children: [
                    editCard(w),
                    for (var i = 0; i < scList.length; i++) card(scList[i], i, w),
                    if (editSc) addCard(w),
                  ]);
                }),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(4, 12, 4, 6),
                child: Text(
                  editSc ? tr('点卡片右上角 － 删除，点「添加快捷键」新增；修改会自动保存') : tf('点卡片发送组合键 · 被控端：{0}', [mac ? 'macOS' : 'Windows']),
                  textAlign: TextAlign.center,
                  style: const TextStyle(color: Color(0x73FFFFFF), fontSize: 12),
                ),
              ),
              if (editSc)
                TextButton(
                  onPressed: () {
                    scList = defaultShortcuts(mac);
                    persistSc();
                    sync();
                  },
                  child: Text(tr('恢复默认快捷键'), style: const TextStyle(color: Color(0xFF4DA3FF), fontSize: 13)),
                ),
              const SizedBox(height: 6),
            ]);
          }

          final inset = MediaQuery.viewInsetsOf(sheetCtx).bottom;
          final safeBottom = MediaQuery.paddingOf(sheetCtx).bottom;
          if (tab == 'ime' && inset > 0) sawImeKb = true;
          if (tab == 'ime' && sawImeKb && inset == 0) {
            // 系统输入法被用户收起（下滑/收起键）→ 连同面板一起关闭
            WidgetsBinding.instance.addPostFrameCallback((_) {
              if (sheetCtx.mounted) Navigator.of(sheetCtx).maybePop();
            });
          }
          return Padding(
            padding: EdgeInsets.only(bottom: inset > 0 ? inset : safeBottom),
            child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.stretch, children: [
              tabsRow(),
              // 输入法页：面板只留顶栏，下面直接是系统输入法（与 UU 一致）
              if (tab != 'ime')
                Flexible(
                  child: SingleChildScrollView(
                    padding: const EdgeInsets.fromLTRB(10, 10, 10, 0),
                    child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                      if (tab == 'pc') pcKeyboard(),
                      if (tab == 'shortcut') shortcutsPage(),
                    ]),
                  ),
                ),
            ]),
          );
        },
      ),
    ).whenComplete(() {
      // 关闭弹层时收起系统输入法，清掉还按着的修饰键
      if (!mounted) return;
      if (sticky.isNotEmpty) setState(() => sticky.clear());
      if (keyboardOn) _toggleKeyboard();
    });
  }

  void _pcKeyTap(String label, bool comboMode, VoidCallback sync) {
    final mod = modifierKeys[label];
    if (mod != null) {
      HapticFeedback.selectionClick();
      if (comboMode) {
        setState(() => sticky.contains(mod.$1) ? sticky.remove(mod.$1) : sticky.add(mod.$1));
      } else {
        _tap(mod.$1, mod.$2);
      }
      sync();
      return;
    }
    final k = pcKeyFor(label);
    if (k == null) return;
    HapticFeedback.selectionClick();
    _tap(k.code, k.key, shift: k.shift);
    sync();
  }

  void _sendShortcut(PcShortcut s) {
    if (viewOnly) return;
    _sendInput({'t': 'combo', 'keys': s.keys});
  }

  /// 添加快捷键：名称 + 修饰键多选 + 一个按键
  Future<PcShortcut?> _shortcutDialog(bool mac) async {
    final nameCtl = TextEditingController();
    final keyCtl = TextEditingController(text: 'C');
    final mods = <String>{mac ? 'MetaLeft' : 'ControlLeft'};
    const order = ['ControlLeft', 'AltLeft', 'ShiftLeft', 'MetaLeft'];

    List<String> buildKeys() {
      final code = keyCodeForToken(keyCtl.text);
      if (code == null) return const [];
      return [...order.where(mods.contains), code];
    }

    InputDecoration deco(String label) => InputDecoration(
          labelText: label,
          labelStyle: const TextStyle(color: Color(0x80FFFFFF), fontSize: 13),
          filled: true,
          fillColor: const Color(0xFF2C2C2E),
          border: OutlineInputBorder(borderRadius: BorderRadius.circular(10), borderSide: BorderSide.none),
          isDense: true,
          contentPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 12),
        );

    final res = await showDialog<PcShortcut>(
      context: context,
      builder: (dctx) => StatefulBuilder(
        builder: (dctx, setD) {
          final keys = buildKeys();
          final ok = keys.isNotEmpty && nameCtl.text.trim().isNotEmpty;
          Widget chip(String code, String label) {
            final on = mods.contains(code);
            return GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: () => setD(() => on ? mods.remove(code) : mods.add(code)),
              child: Container(
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
                decoration: BoxDecoration(color: on ? const Color(0xFF0A84FF) : const Color(0xFF2C2C2E), borderRadius: BorderRadius.circular(8)),
                child: Text(label, style: const TextStyle(color: Colors.white, fontSize: 13.5)),
              ),
            );
          }

          return Dialog(
            backgroundColor: Colors.transparent,
            insetPadding: const EdgeInsets.symmetric(horizontal: 36),
            child: Container(
              decoration: BoxDecoration(color: const Color(0xFF1C1C1E), borderRadius: BorderRadius.circular(20)),
              clipBehavior: Clip.antiAlias,
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(20, 20, 20, 10),
                  child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Center(child: Text(tr('添加快捷键'), style: const TextStyle(color: Colors.white, fontSize: 17, fontWeight: FontWeight.w600))),
                    const SizedBox(height: 16),
                    TextField(
                      controller: nameCtl,
                      autofocus: true,
                      style: const TextStyle(color: Colors.white, fontSize: 15),
                      decoration: deco(tr('名称（如：复制）')),
                      onChanged: (_) => setD(() {}),
                    ),
                    const SizedBox(height: 14),
                    Text(tr('修饰键（可多选）'), style: const TextStyle(color: Color(0x80FFFFFF), fontSize: 12)),
                    const SizedBox(height: 6),
                    Wrap(spacing: 6, runSpacing: 6, children: mac
                        ? [chip('MetaLeft', '⌘ Command'), chip('AltLeft', '⌥ Option'), chip('ControlLeft', '⌃ Control'), chip('ShiftLeft', '⇧ Shift')]
                        : [chip('ControlLeft', 'Ctrl'), chip('AltLeft', 'Alt'), chip('ShiftLeft', 'Shift'), chip('MetaLeft', 'Win')]),
                    const SizedBox(height: 14),
                    TextField(
                      controller: keyCtl,
                      style: const TextStyle(color: Colors.white, fontSize: 15),
                      decoration: deco(tr('按键：字母 / 数字 / 符号，或 Space、Tab、Esc、F1')),
                      onChanged: (_) => setD(() {}),
                    ),
                    const SizedBox(height: 10),
                    Text(
                      keys.isEmpty ? tr('无法识别该按键') : tf('将发送：{0}', [comboLabel(keys, mac)]),
                      style: TextStyle(color: keys.isEmpty ? const Color(0xFFFF453A) : const Color(0xFF4DA3FF), fontSize: 13),
                    ),
                  ]),
                ),
                Container(height: 0.5, color: const Color(0x33FFFFFF)),
                SizedBox(
                  height: 50,
                  child: Row(children: [
                    Expanded(
                      child: InkWell(
                        onTap: () => Navigator.pop(dctx),
                        child: Center(child: Text(tr('取消'), style: const TextStyle(color: Color(0x99FFFFFF), fontSize: 17))),
                      ),
                    ),
                    Container(width: 0.5, height: 50, color: const Color(0x33FFFFFF)),
                    Expanded(
                      child: InkWell(
                        onTap: ok ? () => Navigator.pop(dctx, PcShortcut(keys, nameCtl.text.trim())) : null,
                        child: Center(
                          child: Text(
                            tr('添加'),
                            style: TextStyle(
                              color: ok ? const Color(0xFF0A84FF) : const Color(0x66FFFFFF),
                              fontSize: 17,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ]),
                ),
              ]),
            ),
          );
        },
      ),
    );
    nameCtl.dispose();
    keyCtl.dispose();
    return res;
  }

  // ---------------------------------------------------------------- 界面（等待 / 验证 / 结束 / build）

  @override
  Widget build(BuildContext context) {
    final dark = phase == Phase.streaming;
    final p = P.of(context);
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, _) {
        if (!didPop) _requestClose();
      },
      child: AnnotatedRegion<SystemUiOverlayStyle>(
        value: dark ? SystemUiOverlayStyle.light : overlayStyleOf(context),
        child: Scaffold(
          backgroundColor: dark ? Colors.black : p.bg,
          resizeToAvoidBottomInset: true,
          body: switch (phase) {
            Phase.streaming => _streamView(),
            Phase.ended => _endedView(),
            Phase.auth => _authView(),
            _ => _waitView(),
          },
        ),
      ),
    );
  }

  Widget _topBack() => Align(
        alignment: Alignment.centerLeft,
        child: TextButton.icon(
          onPressed: _requestClose,
          icon: const Icon(Icons.chevron_left),
          label: Text(tr('返回')),
        ),
      );

  Widget _deviceHead() {
    final p = P.of(context);
    return Column(children: [
      Container(
        width: 72,
        height: 72,
        decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(20)),
        child: Icon(_platformIcon(hostPlatform), size: 36, color: p.blue),
      ),
      const SizedBox(height: 14),
      Text(hostName.isNotEmpty ? hostName : _fmtId(peerId), style: TextStyle(fontSize: 20, fontWeight: FontWeight.w600, color: p.ink)),
      const SizedBox(height: 4),
      Text(_fmtId(peerId), style: TextStyle(color: p.sub, fontSize: 14, letterSpacing: 1)),
    ]);
  }

  Widget _waitView() {
    final p = P.of(context);
    return SafeArea(
      child: Column(children: [
        _topBack(),
        const Spacer(flex: 2),
        _deviceHead(),
        const SizedBox(height: 40),
        SizedBox(width: 28, height: 28, child: CircularProgressIndicator(strokeWidth: 2.5, color: p.blue)),
        const SizedBox(height: 20),
        Text(waitTitle, style: TextStyle(fontSize: 16, color: p.ink)),
        if (waitSub.isNotEmpty && waitSub != _fmtId(peerId)) ...[
          const SizedBox(height: 6),
          Text(waitSub, style: TextStyle(color: p.sub)),
        ],
        const Spacer(flex: 3),
        Padding(
          padding: const EdgeInsets.fromLTRB(24, 0, 24, 24),
          child: SizedBox(
            width: double.infinity,
            height: 48,
            child: OutlinedButton(onPressed: _requestClose, child: Text(tr('取消'))),
          ),
        ),
      ]),
    );
  }

  void _submitCode() {
    final code = _codeCtl.text.trim();
    if (code.isEmpty || verifying) return;
    try {
      api.viewerSubmitCode(label: label, code: code, remember: remember);
    } catch (e) {
      setState(() => authMsg = tf('提交失败：{0}', [e]));
      return;
    }
    setState(() {
      verifying = true;
      authMsg = tr('正在验证…');
      authMsgError = false;
    });
    _setTimer('confirmHint', const Duration(milliseconds: 2500), () {
      if (verifying) setState(() => authMsg = tr('验证码已提交，正在等待对方确认…'));
    });
    _setTimer('verify', _verifyTimeout, () {
      if (verifying) _end('verify-timeout');
    });
  }

  Widget _authView() {
    final p = P.of(context);
    return SafeArea(
      child: SingleChildScrollView(
        child: Column(children: [
          _topBack(),
          const SizedBox(height: 32),
          _deviceHead(),
          const SizedBox(height: 32),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 24),
            child: Container(
              padding: const EdgeInsets.all(20),
              decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(tr('请输入对方的验证码'), style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600, color: p.ink)),
                const SizedBox(height: 4),
                Text(tr('验证码显示在对方PP远程的「开始协助」页'), style: TextStyle(color: p.sub, fontSize: 13)),
                const SizedBox(height: 16),
                TextField(
                  controller: _codeCtl,
                  focusNode: _codeFocus,
                  enabled: !verifying,
                  autocorrect: false,
                  enableSuggestions: false,
                  textAlign: TextAlign.center,
                  style: TextStyle(fontSize: 26, letterSpacing: 6, fontWeight: FontWeight.w500, color: p.ink),
                  cursorColor: p.blue,
                  decoration: InputDecoration(
                    hintText: tr('验证码'),
                    hintStyle: TextStyle(fontSize: 18, letterSpacing: 2, color: p.sub2),
                    filled: true,
                    fillColor: p.field,
                    border: OutlineInputBorder(borderRadius: BorderRadius.circular(12), borderSide: BorderSide.none),
                  ),
                  onSubmitted: (_) => _submitCode(),
                  onChanged: (_) => setState(() {}),
                ),
                const SizedBox(height: 8),
                if (authMsg.isNotEmpty)
                  Text(authMsg, style: TextStyle(color: authMsgError ? p.danger : p.sub, fontSize: 13)),
                Row(children: [
                  Checkbox(value: remember, activeColor: p.blue, onChanged: verifying ? null : (v) => setState(() => remember = v == true)),
                  Expanded(
                    child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                      Text(tr('记住密码（下次自动连接）'), style: TextStyle(fontSize: 14, color: p.ink)),
                      Text(tr('只能记住对方的固定密码，临时验证码不保存'), style: TextStyle(fontSize: 12, color: p.sub)),
                    ]),
                  ),
                ]),
                const SizedBox(height: 8),
                SizedBox(
                  width: double.infinity,
                  height: 48,
                  child: FilledButton(
                    style: FilledButton.styleFrom(backgroundColor: p.blue, disabledBackgroundColor: p.blueDisabled),
                    onPressed: verifying || _codeCtl.text.trim().isEmpty ? null : _submitCode,
                    child: Text(verifying ? tr('验证中…') : tr('连接')),
                  ),
                ),
              ]),
            ),
          ),
        ]),
      ),
    );
  }

  Widget _endedView() {
    final p = P.of(context);
    final info = endInfo ?? ReasonInfo(tr('连接已断开'), '');
    return SafeArea(
      child: Column(children: [
        _topBack(),
        const Spacer(flex: 2),
        Icon(info.normal ? Icons.check_circle_outline : Icons.link_off, size: 56, color: info.normal ? Colors.green : Colors.orange),
        const SizedBox(height: 16),
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 32),
          child: Text(info.title, textAlign: TextAlign.center, style: TextStyle(fontSize: 20, fontWeight: FontWeight.w600, color: p.ink)),
        ),
        if (info.detail.isNotEmpty) ...[
          const SizedBox(height: 10),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 32),
            child: Text(info.detail, textAlign: TextAlign.center, style: TextStyle(color: p.sub, height: 1.5)),
          ),
        ],
        if (endDuration.isNotEmpty) ...[
          const SizedBox(height: 10),
          Text(tf('本次时长 {0}', [endDuration]), style: TextStyle(color: p.sub)),
        ],
        const Spacer(flex: 3),
        Padding(
          padding: const EdgeInsets.fromLTRB(24, 0, 24, 24),
          child: Column(children: [
            if (info.retry)
              SizedBox(
                width: double.infinity,
                height: 48,
                child: FilledButton(style: FilledButton.styleFrom(backgroundColor: p.blue), onPressed: _retry, child: Text(tr('重新连接'))),
              ),
            const SizedBox(height: 10),
            SizedBox(
              width: double.infinity,
              height: 48,
              child: OutlinedButton(onPressed: _requestClose, child: Text(tr('返回'))),
            ),
          ]),
        ),
      ]),
    );
  }

  // ---------------------------------------------------------------- 控制页（竖屏底部四键栏 / 横屏右侧竖栏 / 悬浮鼠标按键）

  Widget _streamView() {
    final pad = MediaQuery.paddingOf(context);
    final land = MediaQuery.of(context).orientation == Orientation.landscape;
    final hideBar = autoHideToolbar == 'all';
    final barW = land && !hideBar ? 60 + pad.right : 0.0;
    final barH = !land && !hideBar ? 60 + pad.bottom : 0.0;
    return Stack(children: [
      Positioned(
        left: 0,
        top: 0,
        right: barW,
        bottom: barH,
        child: LayoutBuilder(builder: (c, cons) {
          _layout(Size(cons.maxWidth, cons.maxHeight));
          final now = DateTime.now();
          final showFx = !trackpad && !viewOnly;
          final dots = <({Offset pos, double ms})>[];
          if (showFx) {
            for (final kv in _touchDownAt.entries) {
              final pos = _pointers[kv.key];
              if (pos != null) dots.add((pos: pos, ms: now.difference(kv.value).inMilliseconds.toDouble()));
            }
          }
          final ripples = showFx
              ? _ripples
                  .map((r) => (pos: r.pos, p: (now.difference(r.start).inMilliseconds / 140.0).clamp(0.0, 1.0)))
                  .where((r) => r.p < 1.0)
                  .toList()
              : const <({Offset pos, double p})>[];
          return Stack(fit: StackFit.expand, children: [
            Listener(
              behavior: HitTestBehavior.opaque,
              onPointerDown: _onPointerDown,
              onPointerMove: _onPointerMove,
              onPointerUp: _onPointerUp,
              onPointerCancel: _onPointerUp,
              child: CustomPaint(
                size: Size.infinite,
                painter: _ScreenPainter(image, _view, trackpad && !viewOnly ? cursor : null),
              ),
            ),
            if (showFx && (dots.isNotEmpty || ripples.isNotEmpty))
              IgnorePointer(child: CustomPaint(painter: _TouchFxPainter(dots: dots, ripples: ripples))),
          ]);
        }),
      ),
      // 顶部胶囊栏
      Positioned(
        top: pad.top + 8,
        left: 0,
        right: barW,
        child: Center(child: _capsule(land)),
      ),
      if (!clipSync && !bannerDismissed && !land)
        Positioned(top: pad.top + 56, left: 12, right: 12, child: _clipBanner()),
      if (viewOnly)
        Positioned(
          top: land ? 8 + pad.top : pad.top + 100,
          left: 0,
          right: barW,
          child: Center(
            child: GestureDetector(
              onTap: _toggleViewOnly,
              child: _pill(tr('仅观看中 · 点此恢复控制'), color: const Color(0xE60A84FF)),
            ),
          ),
        ),
      if (lostAt != null)
        Positioned(
          top: land ? 48 : pad.top + 56,
          left: 0,
          right: barW,
          child: Center(
            child: _pill(
              tf('网络中断，正在重新连接…  已等待 {0} 秒', [DateTime.now().difference(lostAt!).inSeconds]),
              color: const Color(0xE6FF9500),
            ),
          ),
        ),
      if (toast.isNotEmpty)
        Positioned(bottom: barH + 16, left: 0, right: barW, child: Center(child: _pill(toast))),
      if (showMouseButtons && !viewOnly) ..._mouseOverlay(land, pad, barW, barH),
      if (land && !hideBar) _sideBarLandscape(pad),
      if (!land && !hideBar) Positioned(left: 0, right: 0, bottom: 0, child: _bottomBar(pad)),
      if (hideBar) _miniToolbarHandle(pad),
      // 隐藏输入框：接软键盘（输入法）
      Positioned(
        left: 0,
        bottom: 0,
        width: 1,
        height: 1,
        child: Opacity(
          opacity: 0,
          child: TextField(
            controller: _kbCtl,
            focusNode: _kbFocus,
            autocorrect: false,
            enableSuggestions: false,
            enableIMEPersonalizedLearning: false,
            keyboardType: TextInputType.text,
            textInputAction: TextInputAction.send,
            onChanged: _onKbChanged,
            onSubmitted: (_) {
              _tap('Enter', 'Enter');
              _kbCtl.value = const TextEditingValue(text: _sentinel, selection: TextSelection.collapsed(offset: _sentinel.length));
              _kbFocus.requestFocus();
            },
            onTapOutside: (_) {},
          ),
        ),
      ),
    ]);
  }

  Widget _pill(String text, {Color color = const Color(0xCC1C1C1E)}) => Container(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
        decoration: BoxDecoration(color: color, borderRadius: BorderRadius.circular(20)),
        child: Text(text, style: const TextStyle(color: Colors.white, fontSize: 13)),
      );

  Widget _capsule(bool land) {
    final r = rtt;
    final rc = r == null ? Colors.white54 : r < 80 ? const Color(0xFF34C759) : r < 200 ? const Color(0xFFFFCC00) : const Color(0xFFFF453A);
    final btn = land ? 30.0 : 36.0;
    return Container(
      height: land ? 34 : 40,
      padding: const EdgeInsets.symmetric(horizontal: 6),
      decoration: BoxDecoration(color: const Color(0xCC1C1C1E), borderRadius: BorderRadius.circular(land ? 17 : 20)),
      child: Row(mainAxisSize: MainAxisSize.min, children: [
        _capBtn(Icons.close, _requestClose, color: const Color(0xFFFF453A), size: btn),
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 8),
          child: Row(children: [
            Container(width: 7, height: 7, decoration: BoxDecoration(color: rc, shape: BoxShape.circle)),
            const SizedBox(width: 6),
            Text(r == null ? '--' : '$r ms', style: TextStyle(color: Colors.white, fontSize: land ? 12 : 13)),
          ]),
        ),
        _capBtn(trackpad ? Icons.ads_click : Icons.touch_app_outlined, () {
          _clearFx();
          setState(() => trackpad = !trackpad);
          _toast(trackpad ? tr('触控板模式') : tr('直接点击模式'));
        }, size: btn),
        if (displays.length > 1)
          _capBtn(Icons.monitor, () {
            final i = displays.indexWhere((d) => d['id'].toString() == currentDisplay.toString());
            final next = displays[(i + 1) % displays.length];
            _sendCtrl({'t': 'switch-display', 'id': next['id']});
          }, size: btn),
        _capBtn(Icons.more_horiz, _showPanel, size: btn),
      ]),
    );
  }

  Widget _capBtn(IconData icon, VoidCallback on, {Color color = Colors.white, double size = 36}) => InkResponse(
        onTap: on,
        radius: 20,
        child: SizedBox(width: size, height: size, child: Icon(icon, color: color, size: size > 32 ? 20 : 16)),
      );

  Widget _clipBanner() {
    return Container(
      padding: const EdgeInsets.fromLTRB(12, 10, 6, 10),
      decoration: BoxDecoration(
        color: const Color(0xF00F1426),
        border: Border.all(color: const Color(0x804A74E2)),
        borderRadius: BorderRadius.circular(14),
      ),
      child: Row(children: [
        Expanded(
          child: RichText(
            text: TextSpan(
              style: const TextStyle(color: Colors.white, fontSize: 13.5, height: 1.4),
              children: [
                TextSpan(text: tr('开启同步剪贴板，与被控端互传文字更方便 ')),
                TextSpan(
                  text: tr('去开启'),
                  style: const TextStyle(color: Color(0xFF4DA3FF), fontWeight: FontWeight.w600),
                  recognizer: TapGestureRecognizer()..onTap = _enableClip,
                ),
              ],
            ),
          ),
        ),
        InkResponse(
          onTap: () => setState(() => bannerDismissed = true),
          radius: 18,
          child: const Padding(padding: EdgeInsets.all(6), child: Icon(Icons.close, size: 15, color: Color(0xCCFFFFFF))),
        ),
      ]),
    );
  }

  Widget _bottomBar(EdgeInsets pad) {
    final items = <(IconData, String, VoidCallback)>[
      (Icons.grid_view_rounded, tr('展开所有窗口'), () => _toast(tr('展开所有窗口将在后续版本提供'))),
      (Icons.desktop_windows_outlined, tr('显示桌面'), _showDesktop),
      (Icons.keyboard_alt_outlined, tr('键盘'), _showKeyboard),
      (Icons.tune, tr('操作'), _showPanel),
    ];
    return Container(
      height: 60 + pad.bottom,
      padding: EdgeInsets.only(bottom: pad.bottom, left: 6, right: 6, top: 4),
      color: Colors.black,
      child: Row(children: [
        for (final (icon, label, onTap) in items)
          Expanded(
            child: InkResponse(
              onTap: onTap,
              radius: 30,
              child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                Icon(icon, size: 24, color: Colors.white),
                const SizedBox(height: 4),
                Text(label, style: const TextStyle(color: Color(0xEBFFFFFF), fontSize: 11)),
              ]),
            ),
          ),
      ]),
    );
  }

  Widget _sideBarLandscape(EdgeInsets pad) {
    final items = <(IconData, String, VoidCallback)>[
      (Icons.tune, tr('操作'), _showPanel),
      (Icons.keyboard_alt_outlined, tr('键盘'), _showKeyboard),
      (Icons.desktop_windows_outlined, tr('显示桌面'), _showDesktop),
      (Icons.grid_view_rounded, tr('展开所有\n窗口'), () => _toast(tr('展开所有窗口将在后续版本提供'))),
    ];
    return Positioned(
      top: 0,
      bottom: 0,
      right: 0,
      child: Container(
        width: 60 + pad.right,
        padding: EdgeInsets.only(right: pad.right, top: pad.top + 8, bottom: pad.bottom + 8),
        color: Colors.black,
        child: Column(children: [
          for (final (icon, label, onTap) in items)
            Expanded(
              child: InkResponse(
                onTap: onTap,
                radius: 28,
                child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                  Icon(icon, size: 22, color: Colors.white),
                  const SizedBox(height: 4),
                  Text(label, textAlign: TextAlign.center, style: const TextStyle(color: Color(0xEBFFFFFF), fontSize: 10.5, height: 1.2)),
                ]),
              ),
            ),
        ]),
      ),
    );
  }

  Widget _miniToolbarHandle(EdgeInsets pad) {
    return Positioned(
      right: pad.right + 10,
      bottom: pad.bottom + 12,
      child: InkResponse(
        onTap: _showPanel,
        radius: 24,
        child: Container(
          width: 42,
          height: 42,
          decoration: BoxDecoration(
            color: const Color(0xCC2C2C2E),
            shape: BoxShape.circle,
            border: Border.all(color: const Color(0x33FFFFFF)),
          ),
          child: const Icon(Icons.tune, size: 20, color: Colors.white),
        ),
      ),
    );
  }

  // ---------------------------------------------------------------- 悬浮鼠标按键（显示鼠标按键）

  static const Color _mousePanel = Color(0xFF1B1B1B);
  static const Color _mouseBlue = Color(0xFF3A7BFC);
  static const Color _knobColor = Color(0xFFC7C7CC);

  List<Widget> _mouseOverlay(bool land, EdgeInsets pad, double barW, double barH) {
    return [
      Positioned(
        left: 0,
        right: barW,
        bottom: land ? 14 + pad.bottom : barH + 16,
        child: Row(mainAxisAlignment: MainAxisAlignment.center, children: [
          _mouseBigButton(false),
          const SizedBox(width: 34),
          _mouseBigButton(true),
        ]),
      ),
      Positioned(
        right: barW + 16,
        top: land ? 150 : null,
        bottom: land ? null : barH + 40,
        child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
          _holdMouseButton(),
          const SizedBox(width: 12),
          _scrollTrack(),
        ]),
      ),
    ];
  }

  Widget _mouseBigButton(bool right) => Semantics(
        button: true,
        label: tr(right ? '右键' : '左键'),
        child: GestureDetector(
          onTap: () {
            if (viewOnly) return;
            HapticFeedback.selectionClick();
            _click(cursor, right ? 2 : 0);
          },
          child: Container(
            width: 50,
            height: 50,
            decoration: const BoxDecoration(
              color: _mousePanel,
              shape: BoxShape.circle,
            ),
            child: Center(child: _MouseIcon(left: !right, right: right, width: 22, height: 28)),
          ),
        ),
      );

  /// 圆钮 = 鼠标中键（滚轮键）：轻点发送中键点击，按住可保持按下（高亮滚轮）
  Widget _holdMouseButton() => Semantics(
        button: true,
        label: tr('滚轮键'),
        child: Listener(
          onPointerDown: (_) {
            if (viewOnly || phase != Phase.streaming) return;
            HapticFeedback.selectionClick();
            _sendMove(cursor, reliable: true);
            _down(1);
            setState(() => _holdDown = true);
          },
          onPointerUp: (_) {
            if (_holdDown) {
              _up(1);
              setState(() => _holdDown = false);
            }
          },
          onPointerCancel: (_) {
            if (_holdDown) {
              _up(1);
              setState(() => _holdDown = false);
            }
          },
          child: Container(
            width: 48,
            height: 48,
            decoration: BoxDecoration(
              color: _holdDown ? _mouseBlue : _mousePanel,
              shape: BoxShape.circle,
            ),
            child: const Center(child: _MouseIcon(left: false, right: false, middle: true, width: 20, height: 26)),
          ),
        ),
      );

  /// 滚动条：中间是回弹的滚轮滑块（松手回到中间）；上箭头/上半区上滚、下箭头/下半区下滚、圆点发送中键
  Widget _scrollTrack() {
    const touchW = 40.0;
    const trackW = 26.0;
    const trackH = 96.0;
    const knobW = 20.0;
    const knobH = 34.0;
    const centerTop = (trackH - knobH) / 2;
    const travel = centerTop - 4; // 上下可拖动的余量
    return SizedBox(
      width: touchW,
      height: trackH,
      child: Listener(
        behavior: HitTestBehavior.opaque,
        onPointerDown: (e) {
          if (viewOnly) return;
          HapticFeedback.selectionClick();
          _downKnob = _knobPos;
          _dragAcc = 0;
          _scrollPxX = 0;
          _scrollPxY = 0;
          _sendMove(cursor, reliable: true);
          setState(() => _knobDrag = true);
        },
        onPointerMove: (e) {
          if (viewOnly) return;
          _dragAcc += e.delta.dy;
          _wheelByPixels(0, e.delta.dy * 2.6);
          setState(() => _knobPos = (_downKnob + _dragAcc).clamp(-travel, travel));
        },
        onPointerUp: (e) {
          if (viewOnly) return;
          final dragged = _dragAcc.abs() >= 6;
          final y = e.localPosition.dy;
          final top = centerTop + _knobPos;
          setState(() {
            _knobDrag = false;
            _knobPos = 0;
          });
          _scrollPxX = 0;
          _scrollPxY = 0;
          if (!dragged) {
            final inKnob = y >= top && y <= top + knobH;
            if (inKnob && y > top + knobH * 0.34 && y < top + knobH * 0.66) {
              _overlayClickMiddle();
            } else if (y < top + knobH / 2) {
              _overlayScroll(-1);
            } else {
              _overlayScroll(1);
            }
          }
        },
        onPointerCancel: (_) {
          if (_knobDrag) {
            setState(() {
              _knobDrag = false;
              _knobPos = 0;
            });
          }
          _scrollPxX = 0;
          _scrollPxY = 0;
        },
        child: Stack(alignment: Alignment.topCenter, children: [
          Container(
            width: trackW,
            height: trackH,
            decoration: BoxDecoration(color: _mousePanel, borderRadius: BorderRadius.circular(trackW / 2)),
          ),
          AnimatedPositioned(
            left: (touchW - knobW) / 2,
            width: knobW,
            top: centerTop + _knobPos,
            height: knobH,
            duration: _knobDrag ? Duration.zero : const Duration(milliseconds: 220),
            curve: Curves.easeOutCubic,
            child: Container(
              decoration: BoxDecoration(
                color: _knobColor,
                borderRadius: BorderRadius.circular(knobW / 2),
                boxShadow: const [BoxShadow(color: Color(0x40000000), blurRadius: 4, offset: Offset(0, 2))],
              ),
              child: const Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                _KnobTriangle(up: true),
                SizedBox(height: 4),
                _KnobDot(),
                SizedBox(height: 4),
                _KnobTriangle(up: false),
              ]),
            ),
          ),
        ]),
      ),
    );
  }

  /// 单格滚动（±1 格）：100 → Windows 120 = 1 格、mac 100px、Linux 1 格
  void _overlayScroll(int dir) {
    if (viewOnly) return;
    _sendMove(cursor, reliable: true);
    _sendInput({'t': 'wh', 'dx': 0, 'dy': dir * 100});
  }

  void _overlayClickMiddle() {
    if (viewOnly) return;
    _click(cursor, 1);
  }
}

/// 直接模式点击反馈（系统风深底点）
class _TouchFxPainter extends CustomPainter {
  final List<({Offset pos, double ms})> dots;
  final List<({Offset pos, double p})> ripples;
  const _TouchFxPainter({required this.dots, required this.ripples});

  @override
  void paint(Canvas canvas, Size size) {
    for (final d in dots) {
      final press = (d.ms / 90.0).clamp(0.0, 1.0);
      final scale = 0.86 + 0.14 * Curves.easeOutCubic.transform(press);
      final alpha = press;
      if (alpha <= 0) continue;
      final r = 18.0 * scale;
      canvas.drawCircle(d.pos, r, Paint()..color = Color.fromRGBO(20, 20, 22, 0.376 * alpha));
      canvas.drawCircle(
        d.pos,
        r,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.1
          ..color = Color.fromRGBO(255, 255, 255, 0.251 * alpha),
      );
      final dotR = 5.6 + 0.4 * (d.ms / 120.0).clamp(0.0, 1.0);
      canvas.drawCircle(d.pos, dotR, Paint()..color = Color.fromRGBO(255, 255, 255, 0.96 * alpha));
    }
    for (final rp in ripples) {
      final t = rp.p.clamp(0.0, 1.0);
      final e = 1 - (1 - t) * (1 - t);
      final r = 18.0 + 3.5 * e;
      final a = math.pow(1 - t, 1.4).toDouble();
      if (a <= 0) continue;
      canvas.drawCircle(rp.pos, r, Paint()..color = Color.fromRGBO(20, 20, 22, 0.376 * a));
      canvas.drawCircle(
        rp.pos,
        r,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.1
          ..color = Color.fromRGBO(255, 255, 255, 0.251 * a),
      );
      canvas.drawCircle(rp.pos, 6.0, Paint()..color = Color.fromRGBO(255, 255, 255, 0.96 * a));
    }
  }

  @override
  bool shouldRepaint(_TouchFxPainter old) => true;
}

class _ScreenPainter extends CustomPainter {
  final ui.Image? image;
  final Rect rect;
  final Offset? cursor;
  _ScreenPainter(this.image, this.rect, this.cursor);

  @override
  void paint(Canvas canvas, Size size) {
    final img = image;
    if (img != null) {
      final src = Rect.fromLTWH(0, 0, img.width.toDouble(), img.height.toDouble());
      canvas.drawImageRect(img, src, rect, Paint()..filterQuality = FilterQuality.medium);
    }
    final c = cursor;
    if (c != null && img != null) {
      final p = Offset(rect.left + c.dx * rect.width, rect.top + c.dy * rect.height);
      // 标准箭头光标（缩小到系统尺寸：约 13×8pt，白色填充 + 深色描边 + 轻微阴影），尖端在指针位置
      final arrow = Path()
        ..moveTo(0, 0)
        ..lineTo(0, 12.4)
        ..lineTo(2.9, 9.7)
        ..lineTo(4.8, 13.9)
        ..lineTo(6.6, 13.1)
        ..lineTo(4.7, 8.9)
        ..lineTo(8.3, 8.9)
        ..close();
      canvas.save();
      canvas.translate(p.dx, p.dy);
      canvas.drawPath(
        arrow.shift(const Offset(0.7, 1.0)),
        Paint()
          ..color = const Color(0x45000000)
          ..maskFilter = const MaskFilter.blur(BlurStyle.normal, 1.0),
      );
      canvas.drawPath(arrow, Paint()..color = Colors.white);
      canvas.drawPath(
        arrow,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.15
          ..strokeJoin = StrokeJoin.round
          ..color = const Color(0xFF111111),
      );
      canvas.restore();
    }
  }

  @override
  bool shouldRepaint(_ScreenPainter old) => old.image != image || old.rect != rect || old.cursor != cursor;
}

class _MouseIcon extends StatelessWidget {
  final bool left;
  final bool right;
  final bool middle;
  final double width;
  final double height;
  const _MouseIcon({required this.left, required this.right, this.middle = false, this.width = 24, this.height = 32});

  @override
  Widget build(BuildContext context) =>
      CustomPaint(size: Size(width, height), painter: _MousePainter(left: left, right: right, middle: middle));
}

class _MousePainter extends CustomPainter {
  final bool left;
  final bool right;
  final bool middle;
  _MousePainter({required this.left, required this.right, this.middle = false});

  static const _body = Color(0xFFA4A4A4);
  static const _active = Color(0xFF3A7BFC);
  static const _outline = Color(0xFF0D1420);

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width, h = size.height;
    final cx = w / 2;
    final topW = w * 0.78;
    final botW = w * 0.94;
    final body = Path()
      ..moveTo(cx - topW / 2, h * 0.46)
      ..cubicTo(cx - topW / 2, h * 0.12, cx - topW * 0.30, 0, cx, 0)
      ..cubicTo(cx + topW * 0.30, 0, cx + topW / 2, h * 0.12, cx + topW / 2, h * 0.46)
      ..cubicTo(cx + topW / 2, h * 0.52, cx + botW / 2, h * 0.50, cx + botW / 2, h * 0.66)
      ..cubicTo(cx + botW / 2, h * 0.89, cx + botW * 0.30, h * 0.98, cx, h * 0.98)
      ..cubicTo(cx - botW * 0.30, h * 0.98, cx - botW / 2, h * 0.89, cx - botW / 2, h * 0.66)
      ..cubicTo(cx - botW / 2, h * 0.50, cx - topW / 2, h * 0.52, cx - topW / 2, h * 0.46)
      ..close();
    canvas.drawPath(body, Paint()..color = _body);
    canvas.save();
    canvas.clipPath(body);
    if (middle) {
      final ww = w * 0.17, wh = h * 0.25;
      canvas.drawRRect(
        RRect.fromRectAndRadius(Rect.fromCenter(center: Offset(cx, h * 0.19), width: ww, height: wh), Radius.circular(ww / 2)),
        Paint()..color = _active,
      );
    } else if (left || right) {
      final bw = topW / 2 - w * 0.045;
      final bh = h * 0.33;
      final rect = left
          ? Rect.fromLTWH(cx - topW / 2 - w * 0.02, 0, bw + w * 0.02, bh)
          : Rect.fromLTWH(cx + w * 0.045, 0, bw + w * 0.02, bh);
      canvas.drawRRect(RRect.fromRectAndRadius(rect, Radius.circular(w * 0.09)), Paint()..color = _active);
    }
    canvas.restore();
    canvas.drawPath(
      body,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = w * 0.075
        ..strokeJoin = StrokeJoin.round
        ..color = _outline,
    );
  }

  @override
  bool shouldRepaint(_MousePainter old) => old.left != left || old.right != right || old.middle != middle;
}

/// 滚动条滑块上的三角箭头
class _KnobTriangle extends StatelessWidget {
  final bool up;
  const _KnobTriangle({required this.up});

  @override
  Widget build(BuildContext context) => CustomPaint(size: const Size(9, 6.5), painter: _KnobTrianglePainter(up));
}

class _KnobTrianglePainter extends CustomPainter {
  final bool up;
  _KnobTrianglePainter(this.up);

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width, h = size.height;
    final path = Path();
    if (up) {
      path
        ..moveTo(w / 2, 0)
        ..lineTo(w, h)
        ..lineTo(0, h);
    } else {
      path
        ..moveTo(0, 0)
        ..lineTo(w, 0)
        ..lineTo(w / 2, h);
    }
    path.close();
    canvas.drawPath(
      path,
      Paint()
        ..color = _ViewerPageState._mouseBlue
        ..style = PaintingStyle.fill
        ..strokeJoin = StrokeJoin.round
        ..strokeWidth = 1.6
        ..strokeCap = StrokeCap.round,
    );
    // 描边让三角更圆润精细
    canvas.drawPath(
      path,
      Paint()
        ..color = _ViewerPageState._mouseBlue
        ..style = PaintingStyle.stroke
        ..strokeJoin = StrokeJoin.round
        ..strokeWidth = 1.6,
    );
  }

  @override
  bool shouldRepaint(_KnobTrianglePainter old) => old.up != up;
}

class _KnobDot extends StatelessWidget {
  const _KnobDot();

  @override
  Widget build(BuildContext context) => Container(
        width: 7,
        height: 7,
        decoration: const BoxDecoration(color: _ViewerPageState._mouseBlue, shape: BoxShape.circle),
      );
}

/// Windows 徽标（四格窗），用在电脑键盘的 ⊞ 键上
class _WinLogo extends StatelessWidget {
  final double size;
  final Color color;
  const _WinLogo({this.size = 18, this.color = Colors.white});

  @override
  Widget build(BuildContext context) => CustomPaint(size: Size(size, size), painter: _WinLogoPainter(color));
}

class _WinLogoPainter extends CustomPainter {
  final Color color;
  _WinLogoPainter(this.color);

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width, h = size.height;
    final p = Paint()..color = color;
    final gap = w * 0.09;
    final colW = (w - gap) / 2;
    // 左列略小、右列略大，像 Windows 徽标
    canvas.drawRect(Rect.fromLTWH(0, h * .16, colW, h * .35), p);
    canvas.drawRect(Rect.fromLTWH(0, h * .56, colW, h * .35), p);
    canvas.drawRect(Rect.fromLTWH(colW + gap, 0, colW, h * .44), p);
    canvas.drawRect(Rect.fromLTWH(colW + gap, h * .5, colW, h * .44), p);
  }

  @override
  bool shouldRepaint(_WinLogoPainter old) => old.color != color;
}

IconData _platformIcon(String p) => switch (p) {
      'mac' => Icons.laptop_mac,
      'win' => Icons.desktop_windows,
      'linux' => Icons.computer,
      'ios' || 'android' => Icons.phone_iphone,
      _ => Icons.computer,
    };

String _fmtId(String id) {
  final d = id.replaceAll(RegExp(r'\D'), '');
  if (d.length != 9) return id;
  return '${d.substring(0, 3)} ${d.substring(3, 6)} ${d.substring(6)}';
}

String fmtId(String id) => _fmtId(id);
IconData platformIcon(String p) => _platformIcon(p);

String _fmtDur(Duration d) {
  final h = d.inHours, m = d.inMinutes % 60, s = d.inSeconds % 60;
  if (h > 0) return tf('{0} 小时 {1} 分', [h, m]);
  if (m > 0) return tf('{0} 分 {1} 秒', [m, s]);
  return tf('{0} 秒', [s]);
}
