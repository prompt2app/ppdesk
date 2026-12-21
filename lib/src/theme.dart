// 主题（V0.2.2）：浅色 / 深色 / 跟随系统 + 调色板 P
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'prefs.dart';

const kLightBlue = Color(0xFF007AFF);
const kDarkBlue = Color(0xFF0A84FF);

/// 主题设置：'system'（默认）| 'light' | 'dark'，存在 Prefs
final ValueNotifier<ThemeMode> themeModeNotifier = ValueNotifier<ThemeMode>(ThemeMode.system);

ThemeMode _parseTheme(String v) => switch (v) {
      'light' => ThemeMode.light,
      'dark' => ThemeMode.dark,
      _ => ThemeMode.system,
    };

String themeSetting() => Prefs.get<String>('theme', 'system');

void loadTheme() => themeModeNotifier.value = _parseTheme(themeSetting());

void setThemeSetting(String v) {
  Prefs.set('theme', v);
  themeModeNotifier.value = _parseTheme(v);
}

ThemeData buildLightTheme() => ThemeData(
      brightness: Brightness.light,
      colorScheme: ColorScheme.fromSeed(seedColor: kLightBlue, brightness: Brightness.light, primary: kLightBlue, surface: Colors.white),
      scaffoldBackgroundColor: const Color(0xFFF2F2F7),
      useMaterial3: true,
      appBarTheme: const AppBarTheme(backgroundColor: Color(0xFFF2F2F7), surfaceTintColor: Colors.transparent),
    );

ThemeData buildDarkTheme() => ThemeData(
      brightness: Brightness.dark,
      colorScheme: ColorScheme.fromSeed(seedColor: kDarkBlue, brightness: Brightness.dark, primary: kDarkBlue, surface: const Color(0xFF1C1C1E)),
      scaffoldBackgroundColor: const Color(0xFF000000),
      useMaterial3: true,
      appBarTheme: const AppBarTheme(backgroundColor: Color(0xFF000000), surfaceTintColor: Colors.transparent),
    );

SystemUiOverlayStyle overlayStyleOf(BuildContext context) =>
    Theme.of(context).brightness == Brightness.dark ? SystemUiOverlayStyle.light : SystemUiOverlayStyle.dark;

/// 浅色 / 深色两套颜色
class P {
  final bool dark;
  const P(this.dark);
  static P of(BuildContext c) => P(Theme.of(c).brightness == Brightness.dark);
  static const P light = P(false);
  static const P darkMode = P(true);

  Color get bg => dark ? const Color(0xFF000000) : const Color(0xFFF2F2F7);
  Color get card => dark ? const Color(0xFF1C1C1E) : Colors.white;
  Color get ink => dark ? const Color(0xFFF5F5F7) : const Color(0xFF111111);
  Color get sub => dark ? const Color(0x99FFFFFF) : const Color(0xFF8A909A);
  Color get sub2 => dark ? const Color(0x80FFFFFF) : const Color(0xFF9AA0AA);
  Color get grey => dark ? const Color(0x99FFFFFF) : const Color(0xFF6B7280);
  Color get hairline => dark ? const Color(0x17FFFFFF) : const Color(0xFFF0F0F3);
  Color get field => dark ? const Color(0xFF2C2C2E) : const Color(0xFFF2F2F7);
  Color get tile => dark ? const Color(0xFF2C2C2E) : const Color(0xFFF2F2F7);
  Color get chevron => dark ? const Color(0x4DFFFFFF) : const Color(0xFFC7CBD2);
  Color get blue => dark ? kDarkBlue : kLightBlue;
  Color get blueDisabled => dark ? const Color(0xFF1D3A5C) : const Color(0xFFA9C7FF);
  Color get tabBar => dark ? const Color(0xE61C1C1E) : const Color(0xE6FFFFFF);
  Color get tabBorder => dark ? const Color(0x1AFFFFFF) : const Color(0x0F000000);
  Color get tabInk => dark ? const Color(0xFFF5F5F7) : const Color(0xFF1C1C1E);
  Color get tabActive => dark ? const Color(0xFF4DA3FF) : const Color(0xFF2E7DF7);
  Color get tabPill => dark ? const Color(0x3D767680) : const Color(0x29767680);
  Color get sheet => dark ? const Color(0xF22C2C2E) : const Color(0xF2FFFFFF);
  Color get sheetIconBg => dark ? const Color(0xFF3A3A3C) : const Color(0xFFE3EEFF);
  Color get divider => dark ? const Color(0x17FFFFFF) : const Color(0xFFE5E5EA);
  Color get dialog => dark ? const Color(0xFF2C2C2E) : const Color(0xFFF7F7FA);
  Color get danger => const Color(0xFFFF3B30);
  Color get dangerBg => dark ? const Color(0xFF3A1D1C) : const Color(0xFFFFE8E6);
  Color get amberBg => dark ? const Color(0xFF3A2E16) : const Color(0xFFFFF1D6);
  Color get noticeIconBg => dark ? const Color(0xFF1C3252) : const Color(0xFFE8F1FF);
  Color get dim => dark ? const Color(0x99000000) : const Color(0x57000000);
  Color get disabledBg => dark ? const Color(0xFF2C2C2E) : const Color(0xFFE5E5EA);
  Color get disabledFg => dark ? const Color(0x61FFFFFF) : const Color(0xFF9AA0AA);
  Color get iconTileGrey => dark ? const Color(0xFF636366) : const Color(0xFF8E8E93);
  Color get selectedSeg => dark ? const Color(0xFF48484A) : Colors.white;
  Color get unselectedSegFg => dark ? const Color(0xCCFFFFFF) : const Color(0xFF3A3F47);
  Color get shadow => dark ? const Color(0x66000000) : const Color(0x21101828);
}
