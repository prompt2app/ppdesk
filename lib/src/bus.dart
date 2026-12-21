// Rust 事件总线：event_stream 推来的 JSON 按类型分发
// {"t":"state","state":{...}}
// {"t":"effect","kind":"open|signal|focus|reload|close|ask-close", "label":..., ...}
// {"t":"native","label":...,"event":"native:xxx","payload":{...}}
// {"t":"frame","label":...}
import 'dart:async';
import 'dart:convert';

import 'rust/api/app.dart' as api;

class Bus {
  Bus._();
  static final Bus I = Bus._();

  final _state = StreamController<Map<String, dynamic>>.broadcast();
  final _effect = StreamController<Map<String, dynamic>>.broadcast();
  final _native = StreamController<Map<String, dynamic>>.broadcast();
  final _frame = StreamController<String>.broadcast();
  StreamSubscription<String>? _sub;

  /// 最近一次状态
  Map<String, dynamic> lastState = const {};

  Stream<Map<String, dynamic>> get state => _state.stream;
  Stream<Map<String, dynamic>> get effect => _effect.stream;
  Stream<Map<String, dynamic>> get native => _native.stream;
  Stream<String> get frame => _frame.stream;

  void start() {
    _sub ??= api.eventStream().listen(_on);
  }

  void _on(String raw) {
    Map<String, dynamic> m;
    try {
      final v = jsonDecode(raw);
      if (v is! Map<String, dynamic>) return;
      m = v;
    } catch (_) {
      return;
    }
    switch (m['t']) {
      case 'state':
        final s = m['state'];
        if (s is Map<String, dynamic>) {
          lastState = s;
          _state.add(s);
        }
      case 'effect':
        _effect.add(m);
      case 'native':
        _native.add(m);
      case 'frame':
        final l = m['label'];
        if (l is String) _frame.add(l);
    }
  }
}

/// 解析 JSON，失败返回 null
dynamic tryJson(String? s) {
  if (s == null) return null;
  try {
    return jsonDecode(s);
  } catch (_) {
    return null;
  }
}
