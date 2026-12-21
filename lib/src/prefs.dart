// 本机设置（V0.2 新增：剪贴板开关、显示鼠标按键、自动隐藏工具栏、按设备的传输清晰度）
import 'dart:convert';
import 'dart:io';

import 'package:path_provider/path_provider.dart';

class Prefs {
  static Map<String, dynamic> _data = {};
  static File? _file;

  static Future<void> load() async {
    try {
      final dir = await getApplicationSupportDirectory();
      _file = File('${dir.path}/prefs.json');
      if (await _file!.exists()) {
        final v = jsonDecode(await _file!.readAsString());
        if (v is Map<String, dynamic>) _data = v;
      }
    } catch (_) {
      _data = {};
    }
  }

  static T get<T>(String key, T def) {
    final v = _data[key];
    if (v is T) return v;
    return def;
  }

  static void set(String key, dynamic value) {
    _data[key] = value;
    _save();
  }

  static Future<void> _save() async {
    try {
      await _file?.writeAsString(jsonEncode(_data));
    } catch (_) {}
  }
}
