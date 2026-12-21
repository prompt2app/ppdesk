// 软键盘输入 → 被控端按键（KeyboardEvent.code）。被控端只认 code，非 ASCII 文字走剪贴板粘贴
import 'dart:convert';

class KeyStroke {
  final String code;
  final String key;
  final bool shift;
  const KeyStroke(this.code, this.key, {this.shift = false});
}

const _shifted = {
  '!': '1', '@': '2', '#': '3', r'$': '4', '%': '5', '^': '6', '&': '7', '*': '8', '(': '9', ')': '0',
  '_': '-', '+': '=', '{': '[', '}': ']', '|': r'\', ':': ';', '"': "'", '<': ',', '>': '.', '?': '/', '~': '`',
};

const _punct = {
  '-': 'Minus', '=': 'Equal', '[': 'BracketLeft', ']': 'BracketRight', r'\': 'Backslash', ';': 'Semicolon',
  "'": 'Quote', ',': 'Comma', '.': 'Period', '/': 'Slash', '`': 'Backquote', ' ': 'Space',
};

/// 单个字符 → 按键；不是键盘能直接打出的字符返回 null
KeyStroke? strokeFor(String ch) {
  if (ch.length != 1) return null;
  final c = ch.codeUnitAt(0);
  if (ch == '\n') return const KeyStroke('Enter', 'Enter');
  if (ch == '\t') return const KeyStroke('Tab', 'Tab');
  if (c >= 0x61 && c <= 0x7a) return KeyStroke('Key${ch.toUpperCase()}', ch);
  if (c >= 0x41 && c <= 0x5a) return KeyStroke('Key$ch', ch, shift: true);
  if (c >= 0x30 && c <= 0x39) return KeyStroke('Digit$ch', ch);
  final p = _punct[ch];
  if (p != null) return KeyStroke(p, ch);
  final base = _shifted[ch];
  if (base != null) {
    final s = strokeFor(base);
    if (s != null) return KeyStroke(s.code, ch, shift: true);
  }
  return null;
}

/// 扩展键行的按键
class SpecialKey {
  final String label;
  final String code;
  final String key;
  final bool modifier;
  const SpecialKey(this.label, this.code, this.key, {this.modifier = false});
}

const specialKeys = [
  SpecialKey('Esc', 'Escape', 'Escape'),
  SpecialKey('Tab', 'Tab', 'Tab'),
  SpecialKey('Ctrl', 'ControlLeft', 'Control', modifier: true),
  SpecialKey('Alt', 'AltLeft', 'Alt', modifier: true),
  SpecialKey('Shift', 'ShiftLeft', 'Shift', modifier: true),
  SpecialKey('Win', 'MetaLeft', 'Meta', modifier: true),
  SpecialKey('←', 'ArrowLeft', 'ArrowLeft'),
  SpecialKey('↑', 'ArrowUp', 'ArrowUp'),
  SpecialKey('↓', 'ArrowDown', 'ArrowDown'),
  SpecialKey('→', 'ArrowRight', 'ArrowRight'),
  SpecialKey('Del', 'Delete', 'Delete'),
  SpecialKey('Home', 'Home', 'Home'),
  SpecialKey('End', 'End', 'End'),
  SpecialKey('PgUp', 'PageUp', 'PageUp'),
  SpecialKey('PgDn', 'PageDown', 'PageDown'),
  SpecialKey('F1', 'F1', 'F1'),
  SpecialKey('F2', 'F2', 'F2'),
  SpecialKey('F3', 'F3', 'F3'),
  SpecialKey('F4', 'F4', 'F4'),
  SpecialKey('F5', 'F5', 'F5'),
  SpecialKey('F6', 'F6', 'F6'),
  SpecialKey('F7', 'F7', 'F7'),
  SpecialKey('F8', 'F8', 'F8'),
  SpecialKey('F9', 'F9', 'F9'),
  SpecialKey('F10', 'F10', 'F10'),
  SpecialKey('F11', 'F11', 'F11'),
  SpecialKey('F12', 'F12', 'F12'),
];

/// 常用组合键（按被控端系统给出）
List<(String, List<String>)> combosFor(String hostPlatform) {
  final mac = hostPlatform == 'mac';
  final m = mac ? 'MetaLeft' : 'ControlLeft';
  return [
    ('复制', [m, 'KeyC']),
    ('粘贴', [m, 'KeyV']),
    ('剪切', [m, 'KeyX']),
    ('撤销', [m, 'KeyZ']),
    ('全选', [m, 'KeyA']),
    ('保存', [m, 'KeyS']),
    if (mac) ('切换应用', ['MetaLeft', 'Tab']) else ('切换窗口', ['AltLeft', 'Tab']),
    if (mac) ('Spotlight', ['MetaLeft', 'Space']) else ('开始菜单', ['MetaLeft']),
    if (mac) ('强制退出', ['MetaLeft', 'AltLeft', 'Escape']) else ('任务管理器', ['ControlLeft', 'ShiftLeft', 'Escape']),
    if (mac) ('锁屏', ['ControlLeft', 'MetaLeft', 'KeyQ']) else ('锁屏', ['MetaLeft', 'KeyL']),
    if (!mac) ('显示桌面', ['MetaLeft', 'KeyD']),
    if (!mac) ('Ctrl+Alt+Del', ['ControlLeft', 'AltLeft', 'Delete']),
  ];
}

// ---------------------------------------------------------------- 电脑键盘（V0.2 完整键盘页）

class PcKey {
  final String code;
  final String key;
  final bool shift;
  const PcKey(this.code, this.key, {this.shift = false});
}

/// 电脑键盘上不能直接用字符表示的键
const Map<String, PcKey> pcSpecial = {
  'Esc': PcKey('Escape', 'Escape'),
  'Tab': PcKey('Tab', 'Tab'),
  'Caps': PcKey('CapsLock', 'CapsLock'),
  'Enter': PcKey('Enter', 'Enter'),
  '⌫': PcKey('Backspace', 'Backspace'),
  'Del': PcKey('Delete', 'Delete'),
  'Ins': PcKey('Insert', 'Insert'),
  'Home': PcKey('Home', 'Home'),
  'End': PcKey('End', 'End'),
  'PgUp': PcKey('PageUp', 'PageUp'),
  'PgDn': PcKey('PageDown', 'PageDown'),
  '←': PcKey('ArrowLeft', 'ArrowLeft'),
  '↑': PcKey('ArrowUp', 'ArrowUp'),
  '↓': PcKey('ArrowDown', 'ArrowDown'),
  '→': PcKey('ArrowRight', 'ArrowRight'),
  'PrtScr': PcKey('PrintScreen', 'PrintScreen'),
  'ScrLk': PcKey('ScrollLock', 'ScrollLock'),
  'Pause': PcKey('Pause', 'Pause'),
  'Space': PcKey('Space', ' '),
  '~': PcKey('Backquote', '`'),
  '-': PcKey('Minus', '-'),
  '=': PcKey('Equal', '='),
  '[': PcKey('BracketLeft', '['),
  ']': PcKey('BracketRight', ']'),
  r'\': PcKey('Backslash', '\\'),
  ';': PcKey('Semicolon', ';'),
  "'": PcKey('Quote', "'"),
  ',': PcKey('Comma', ','),
  '.': PcKey('Period', '.'),
  '/': PcKey('Slash', '/'),
  'F1': PcKey('F1', 'F1'),
  'F2': PcKey('F2', 'F2'),
  'F3': PcKey('F3', 'F3'),
  'F4': PcKey('F4', 'F4'),
  'F5': PcKey('F5', 'F5'),
  'F6': PcKey('F6', 'F6'),
  'F7': PcKey('F7', 'F7'),
  'F8': PcKey('F8', 'F8'),
  'F9': PcKey('F9', 'F9'),
  'F10': PcKey('F10', 'F10'),
  'F11': PcKey('F11', 'F11'),
  'F12': PcKey('F12', 'F12'),
  '▲': PcKey('ArrowUp', 'ArrowUp'),
  '▼': PcKey('ArrowDown', 'ArrowDown'),
  '◀': PcKey('ArrowLeft', 'ArrowLeft'),
  '▶': PcKey('ArrowRight', 'ArrowRight'),
  '~ `': PcKey('Backquote', '`'),
};

/// 修饰键：界面标签 → (code, key)（Mac 被控端下 Win 键就是 ⌘ Command）
const Map<String, (String, String)> modifierKeys = {
  'Ctrl': ('ControlLeft', 'Control'),
  'Shift': ('ShiftLeft', 'Shift'),
  'Alt': ('AltLeft', 'Alt'),
  'Win': ('MetaLeft', 'Meta'),
};

/// 键盘标签 → 要发送的按键；字母按物理键发小写（组合键模式按 Shift 才出大写）
PcKey? pcKeyFor(String label) {
  final sp = pcSpecial[label];
  if (sp != null) return sp;
  final s = strokeFor(label.length == 1 ? label.toLowerCase() : label);
  if (s != null) return PcKey(s.code, s.key, shift: s.shift);
  return null;
}

// ---------------------------------------------------------------- 快捷键卡片（V0.2）

class PcShortcut {
  final List<String> keys; // KeyboardEvent.code 列表：修饰键在前，依次按下再反序抬起
  final String name;
  const PcShortcut(this.keys, this.name);
  Map<String, dynamic> toJson() => {'k': keys, 'n': name};
  static PcShortcut? fromJson(dynamic v) {
    if (v is! Map) return null;
    final k = v['k'];
    final n = v['n'];
    if (k is! List || n is! String) return null;
    final keys = k.whereType<String>().toList();
    if (keys.isEmpty || n.trim().isEmpty) return null;
    return PcShortcut(keys, n.trim());
  }
}

/// 默认快捷键（按被控端系统）：与设计稿 V0.2-10 / V0.2-11 一致
List<PcShortcut> defaultShortcuts(bool mac) => mac
    ? const [
        PcShortcut(['CapsLock'], '大小写锁定'),
        PcShortcut(['MetaLeft', 'KeyC'], '复制'),
        PcShortcut(['MetaLeft', 'KeyV'], '粘贴'),
        PcShortcut(['MetaLeft', 'KeyX'], '剪切'),
        PcShortcut(['MetaLeft', 'KeyA'], '全选'),
        PcShortcut(['MetaLeft', 'KeyZ'], '撤销'),
        PcShortcut(['MetaLeft', 'KeyS'], '保存'),
        PcShortcut(['MetaLeft', 'Space'], '聚焦搜索'),
        PcShortcut(['MetaLeft', 'Tab'], '切换应用'),
        PcShortcut(['ControlLeft', 'MetaLeft', 'KeyQ'], '锁屏'),
        PcShortcut(['MetaLeft', 'AltLeft', 'Escape'], '强制退出'),
      ]
    : const [
        PcShortcut(['CapsLock'], '大小写锁定'),
        PcShortcut(['ControlLeft', 'KeyC'], '复制'),
        PcShortcut(['ControlLeft', 'KeyV'], '粘贴'),
        PcShortcut(['ControlLeft', 'KeyX'], '剪切'),
        PcShortcut(['ControlLeft', 'KeyA'], '全选'),
        PcShortcut(['ControlLeft', 'KeyZ'], '撤销'),
        PcShortcut(['ControlLeft', 'KeyS'], '保存'),
        PcShortcut(['MetaLeft'], '开始'),
        PcShortcut(['MetaLeft', 'KeyD'], '显示桌面'),
        PcShortcut(['MetaLeft', 'Tab'], '切换窗口'),
        PcShortcut(['MetaLeft', 'KeyL'], '锁屏'),
      ];

/// 单个按键 code 的显示名（按被控端系统）
String codeLabel(String code, bool mac) {
  switch (code) {
    case 'ControlLeft':
    case 'ControlRight':
      return mac ? '⌃' : 'Ctrl';
    case 'ShiftLeft':
    case 'ShiftRight':
      return mac ? '⇧' : 'Shift';
    case 'AltLeft':
    case 'AltRight':
      return mac ? '⌥' : 'Alt';
    case 'MetaLeft':
    case 'MetaRight':
      return mac ? '⌘' : 'Win';
    case 'Space':
      return 'Space';
    case 'Tab':
      return 'Tab';
    case 'Escape':
      return 'Esc';
    case 'Enter':
      return 'Enter';
    case 'Backspace':
      return '⌫';
    case 'Delete':
      return 'Del';
    case 'CapsLock':
      return 'Caps Lock';
    case 'ArrowUp':
      return '↑';
    case 'ArrowDown':
      return '↓';
    case 'ArrowLeft':
      return '←';
    case 'ArrowRight':
      return '→';
    case 'Backquote':
      return '`';
    case 'Minus':
      return '-';
    case 'Equal':
      return '=';
    case 'BracketLeft':
      return '[';
    case 'BracketRight':
      return ']';
    case 'Backslash':
      return r'\';
    case 'Semicolon':
      return ';';
    case 'Quote':
      return "'";
    case 'Comma':
      return ',';
    case 'Period':
      return '.';
    case 'Slash':
      return '/';
  }
  if (code.startsWith('Key') && code.length == 4) return code.substring(3);
  if (code.startsWith('Digit') && code.length == 6) return code.substring(5);
  return code;
}

/// 组合的显示文本：Windows 用 `Ctrl+C`，Mac 用 `⌘C`
String comboLabel(List<String> keys, bool mac) {
  final parts = keys.map((c) => codeLabel(c, mac)).toList();
  return mac ? parts.join() : parts.join('+');
}

/// 新增快捷键时用户输入的按键名 → code（字母/数字/符号，或 Space、Tab、Esc、F1 等）
const Map<String, String> _namedCodes = {
  'space': 'Space', '空格': 'Space',
  'tab': 'Tab',
  'enter': 'Enter', 'return': 'Enter', '回车': 'Enter',
  'esc': 'Escape', 'escape': 'Escape',
  'delete': 'Delete', 'del': 'Delete',
  'backspace': 'Backspace', '退格': 'Backspace',
  'insert': 'Insert', 'ins': 'Insert',
  'home': 'Home', 'end': 'End',
  'pgup': 'PageUp', 'pageup': 'PageUp', 'pgdn': 'PageDown', 'pagedown': 'PageDown',
  'up': 'ArrowUp', '↑': 'ArrowUp', 'down': 'ArrowDown', '↓': 'ArrowDown',
  'left': 'ArrowLeft', '←': 'ArrowLeft', 'right': 'ArrowRight', '→': 'ArrowRight',
  'prtscr': 'PrintScreen', 'printscreen': 'PrintScreen',
  'caps': 'CapsLock', 'capslock': 'CapsLock',
  'f1': 'F1', 'f2': 'F2', 'f3': 'F3', 'f4': 'F4', 'f5': 'F5', 'f6': 'F6',
  'f7': 'F7', 'f8': 'F8', 'f9': 'F9', 'f10': 'F10', 'f11': 'F11', 'f12': 'F12',
};

String? keyCodeForToken(String token) {
  final t = token.trim();
  if (t.isEmpty) return null;
  final named = _namedCodes[t.toLowerCase()];
  if (named != null) return named;
  if (t.length == 1) {
    final s = strokeFor(t.toLowerCase());
    if (s != null) return s.code;
  }
  return null;
}

String encodeShortcuts(List<PcShortcut> list) => jsonEncode(list.map((e) => e.toJson()).toList());

List<PcShortcut>? parseShortcuts(String? raw) {
  if (raw == null || raw.isEmpty) return null;
  try {
    final v = jsonDecode(raw);
    if (v is! List) return null;
    final list = v.map(PcShortcut.fromJson).whereType<PcShortcut>().toList();
    return list.isEmpty ? null : list;
  } catch (_) {
    return null;
  }
}
