// 首页 / 我的 / 设置 等页面共用的 UI 组件（V0.2.1；V0.2.2 支持深浅主题与国际化）
import 'package:flutter/material.dart';

import 'app_dialog.dart';
import 'l10n.dart';
import 'notices.dart';
import 'rust/api/app.dart' as api;
import 'theme.dart';
import 'viewer_page.dart' show fmtId, platformIcon;

/// 把 Rust 的 anyhow 错误转成给用户看的一行文字
String errText(Object e) {
  final s = e.toString();
  final m = RegExp(r'AnyhowException\((.*?)\)', dotAll: true).firstMatch(s);
  if (m != null) return m.group(1)!.trim();
  return s.replaceFirst(RegExp(r'^\w*Exception\(:?\s*'), '').replaceFirst(RegExp(r'\)$'), '').trim();
}

String platformName(String p) => switch (p) {
      'mac' || 'macos' => 'macOS',
      'win' || 'windows' => 'Windows',
      'linux' => 'Linux',
      'ios' => 'iOS',
      'android' => 'Android',
      _ => p.isEmpty ? tr('未知系统') : p,
    };

/// 设备显示名：备注 > 设备名 > 格式化 ID
String deviceTitle(Map<String, dynamic> d) {
  final remark = (d['remark'] ?? '').toString();
  final name = (d['name'] ?? '').toString();
  final id = (d['id'] ?? '').toString();
  return remark.isNotEmpty ? remark : (name.isNotEmpty ? name : fmtId(id));
}

/// 语言设置值（'' | zh-CN | en）→ 显示文字
String languageLabel(String setting, String effective) {
  if (setting == 'zh-CN') return tr('简体中文');
  if (setting == 'en') return 'English';
  return effective == 'en' ? tr('跟随系统（English）') : tr('跟随系统（简体中文）');
}

/// 外观设置值（system | light | dark）→ 显示文字
String themeLabel(String setting) {
  switch (setting) {
    case 'light':
      return tr('浅色');
    case 'dark':
      return tr('深色');
    default:
      return tr('跟随系统');
  }
}

/// 设备图标：圆角方块 + 平台图标 + 在线状态小圆点
class DeviceIconTile extends StatelessWidget {
  final String platform;
  final bool? online;
  final double size;
  final double radius;
  final Color? bg;
  final Color? fg;
  final double iconSize;

  const DeviceIconTile({
    super.key,
    required this.platform,
    this.online,
    this.size = 42,
    this.radius = 11,
    this.bg,
    this.fg,
    this.iconSize = 20,
  });

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    return SizedBox(
      width: size,
      height: size,
      child: Stack(clipBehavior: Clip.none, children: [
        Container(
          width: size,
          height: size,
          decoration: BoxDecoration(color: bg ?? p.tile, borderRadius: BorderRadius.circular(radius)),
          child: Icon(platformIcon(platform), size: iconSize, color: fg ?? p.blue),
        ),
        if (online != null)
          Positioned(
            right: -2,
            bottom: -2,
            child: Container(
              width: 12,
              height: 12,
              decoration: BoxDecoration(
                color: online! ? const Color(0xFF34C759) : const Color(0xFFC7CBD2),
                shape: BoxShape.circle,
                border: Border.all(color: p.dark ? const Color(0xFF1C1C1E) : Colors.white, width: 2),
              ),
            ),
          ),
      ]),
    );
  }
}

/// 设备列表行（远程协助首页 / 全部设备页）
class DeviceRow extends StatelessWidget {
  final Map<String, dynamic> device;
  final VoidCallback onTap;
  final VoidCallback onMore;

  const DeviceRow({super.key, required this.device, required this.onTap, required this.onMore});

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final d = device;
    final id = (d['id'] ?? '').toString();
    final online = d['online'] == true;
    final fav = d['favorite'] == true;
    final sub = '${fmtId(id)} · ${tr(online ? '在线' : '离线')}${d['savedPassword'] == true ? ' · ${tr('已保存密码')}' : ''}';
    return InkWell(
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 11),
        child: Row(children: [
          DeviceIconTile(platform: (d['platform'] ?? '').toString(), online: online),
          const SizedBox(width: 12),
          Expanded(
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Row(children: [
                Flexible(
                  child: Text(deviceTitle(d),
                      maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 15.5, fontWeight: FontWeight.w500, color: p.ink)),
                ),
                if (fav) const Padding(padding: EdgeInsets.only(left: 4), child: Icon(Icons.star_rounded, size: 16, color: Color(0xFFFFB300))),
              ]),
              const SizedBox(height: 2),
              Text(sub, style: TextStyle(fontSize: 12, color: p.sub)),
            ]),
          ),
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: onMore,
            child: Padding(padding: const EdgeInsets.all(6), child: Icon(Icons.more_horiz, color: p.sub2, size: 20)),
          ),
        ]),
      ),
    );
  }
}

/// 通知文字（按当前界面语言）
String noticeText(AppNotice n) {
  final name = n.name.isNotEmpty ? n.name : fmtId(n.id);
  final suffix = n.id.isEmpty ? '' : (isEn ? ' (${fmtId(n.id)})' : '（${fmtId(n.id)}）');
  if (n.kind == 'ended') return tf('与设备 {0}{1}的远程会话已结束（时长 {2}）', [name, suffix, n.dur]);
  return tf('已连接到设备 {0}{1}', [name, suffix]);
}

// ---------------------------------------------------------------- 页面导航栏（iOS 风格，撑满宽度）

class LightNavBar extends StatelessWidget {
  final String title;
  final String backLabel;
  final Widget? trailing;

  const LightNavBar({super.key, required this.title, this.backLabel = '', this.trailing});

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final top = MediaQuery.paddingOf(context).top;
    final canPop = Navigator.of(context).canPop();
    return Padding(
      padding: EdgeInsets.only(top: top),
      child: SizedBox(
        width: double.infinity,
        height: 44,
        child: Stack(alignment: Alignment.center, children: [
          if (canPop)
            Positioned(
              left: 0,
              top: 0,
              bottom: 0,
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: () => Navigator.of(context).maybePop(),
                child: Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 8),
                  child: Row(mainAxisSize: MainAxisSize.min, children: [
                    Icon(Icons.chevron_left_rounded, size: 28, color: p.blue),
                    if (backLabel.isNotEmpty) Text(backLabel, style: TextStyle(color: p.blue, fontSize: 15.5), maxLines: 1),
                  ]),
                ),
              ),
            ),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 92),
            child: Text(title,
                maxLines: 1, overflow: TextOverflow.ellipsis, textAlign: TextAlign.center, style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: p.ink)),
          ),
          if (trailing != null) Positioned(right: 6, top: 0, bottom: 0, child: Center(child: trailing!)),
        ]),
      ),
    );
  }
}

/// 导航栏右侧文字按钮
Widget navAction(String text, VoidCallback? onTap, {bool enabled = true}) => Builder(builder: (context) {
      final p = P.of(context);
      return GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: enabled ? onTap : null,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 8),
          child: Text(text, style: TextStyle(fontSize: 15.5, color: enabled ? p.blue : p.disabledFg)),
        ),
      );
    });

// ---------------------------------------------------------------- iOS 主流 ActionSheet（浅色 / 深色）

class SheetAction {
  final String label;
  final IconData? icon;
  final Color? iconColor;
  final Color? iconBg;
  final bool danger;
  final bool checked;
  final VoidCallback? onTap;

  const SheetAction({
    required this.label,
    this.icon,
    this.iconColor,
    this.iconBg,
    this.danger = false,
    this.checked = false,
    this.onTap,
  });
}

Widget _sheetCard(BuildContext context, List<Widget> children) {
  final p = P.of(context);
  return Container(
    margin: const EdgeInsets.only(top: 10),
    decoration: BoxDecoration(
      color: p.sheet,
      borderRadius: BorderRadius.circular(20),
      border: Border.all(color: p.dark ? const Color(0x14FFFFFF) : const Color(0x0A000000), width: 0.5),
      boxShadow: [BoxShadow(color: p.shadow, blurRadius: 28, offset: const Offset(0, 10))],
    ),
    clipBehavior: Clip.antiAlias,
    child: Material(color: Colors.transparent, child: Column(mainAxisSize: MainAxisSize.min, children: children)),
  );
}

Widget _sheetRow(BuildContext context, SheetAction a, VoidCallback onTap, {bool radio = false}) {
  final p = P.of(context);
  final selected = a.checked;
  final tile = a.iconBg ?? p.sheetIconBg;
  final iconColor = a.iconColor ?? p.blue;
  return Material(
    color: Colors.transparent,
    child: InkWell(
      onTap: onTap,
      child: SizedBox(
        height: (a.icon != null || radio) ? 58 : 54,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: Row(children: [
            if (a.icon != null) ...[
              Container(
                width: 32,
                height: 32,
                decoration: BoxDecoration(color: tile, borderRadius: BorderRadius.circular(9)),
                child: Icon(a.icon, size: 18, color: iconColor),
              ),
              const SizedBox(width: 12),
            ],
            Expanded(
              child: Text(a.label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 16,
                    color: a.danger ? p.danger : (selected ? p.blue : p.ink),
                    fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
                  )),
            ),
            if (radio)
              Container(
                width: 22,
                height: 22,
                decoration: BoxDecoration(
                  color: selected ? p.blue : Colors.transparent,
                  shape: BoxShape.circle,
                  border: Border.all(color: selected ? p.blue : p.chevron, width: 1.6),
                ),
                child: selected ? const Icon(Icons.check_rounded, size: 15, color: Colors.white) : null,
              )
            else if (selected)
              Icon(Icons.check_rounded, size: 21, color: p.blue),
          ]),
        ),
      ),
    ),
  );
}

/// 弹出 iOS 风格 ActionSheet：可选顶部信息卡 / 标题 + 操作组 + 危险操作组 + 取消
Future<void> showIosSheet(
  BuildContext context, {
  Widget? header,
  String? title,
  required List<SheetAction> actions,
  List<SheetAction>? destructive,
  String? cancel,
}) {
  return showModalBottomSheet<void>(
    context: context,
    backgroundColor: Colors.transparent,
    isScrollControlled: true,
    barrierColor: P.of(context).dim,
    builder: (c) {
      final p = P.of(c);
      final pad = MediaQuery.paddingOf(c).bottom;
      final radio = actions.any((a) => a.checked);
      final hasIcons = radio || actions.any((a) => a.icon != null);
      final indent = hasIcons ? 60.0 : 16.0;
      return Padding(
        padding: EdgeInsets.fromLTRB(10, 0, 10, pad > 0 ? pad + 6 : 12),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: () => Navigator.pop(c),
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 8, horizontal: 40),
              child: Container(
                width: 36,
                height: 5,
                decoration: BoxDecoration(
                  color: p.dark ? const Color(0x4DFFFFFF) : const Color(0x33000000),
                  borderRadius: BorderRadius.circular(3),
                ),
              ),
            ),
          ),
          if (header != null) _sheetCard(c, [header]),
          if (actions.isNotEmpty)
            _sheetCard(c, [
              if (title != null) ...[
                Padding(
                  padding: const EdgeInsets.fromLTRB(18, 16, 18, 12),
                  child: Text(title, style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: p.ink, letterSpacing: -0.2)),
                ),
                Divider(height: 1, thickness: 0.5, color: p.divider),
              ],
              for (var i = 0; i < actions.length; i++) ...[
                if (i > 0) Divider(height: 1, thickness: 0.5, color: p.divider, indent: indent),
                _sheetRow(c, actions[i], () {
                  Navigator.pop(c);
                  actions[i].onTap?.call();
                }, radio: radio),
              ],
            ]),
          if (destructive != null && destructive.isNotEmpty)
            _sheetCard(c, [
              for (var i = 0; i < destructive.length; i++) ...[
                if (i > 0) Divider(height: 1, thickness: 0.5, color: p.divider, indent: indent),
                _sheetRow(c, destructive[i], () {
                  Navigator.pop(c);
                  destructive[i].onTap?.call();
                }),
              ],
            ]),
          _sheetCard(c, [
            InkWell(
              onTap: () => Navigator.pop(c),
              child: SizedBox(height: 54, child: Center(child: Text(cancel ?? tr('取消'), style: TextStyle(color: p.blue, fontSize: 17, fontWeight: FontWeight.w600)))),
            ),
          ]),
        ]),
      );
    },
  );
}

/// 语言选择 ActionSheet：跟随系统 / 简体中文 / English
Future<void> showLanguageSheet(BuildContext context, String current, ValueChanged<String> onPick) {
  final p = P.of(context);
  final opts = [
    ('', tr('跟随系统'), Icons.language_rounded, p.blue, p.noticeIconBg),
    ('zh-CN', tr('简体中文'), Icons.translate_rounded, const Color(0xFF34C759), p.dark ? const Color(0xFF1C3A24) : const Color(0xFFE8F8EC)),
    ('en', 'English', Icons.text_fields_rounded, const Color(0xFF5856D6), p.dark ? const Color(0xFF2A2748) : const Color(0xFFECEBFF)),
  ];
  return showIosSheet(context, title: tr('语言'), actions: [
    for (final (v, t, icon, fg, bg) in opts)
      SheetAction(label: t, icon: icon, iconColor: fg, iconBg: bg, checked: v == current, onTap: () => onPick(v)),
  ]);
}

/// 外观选择 ActionSheet：跟随系统 / 浅色 / 深色
Future<void> showThemeSheet(BuildContext context, String current, ValueChanged<String> onPick) {
  final p = P.of(context);
  final opts = [
    ('system', tr('跟随系统'), Icons.contrast_rounded, p.blue, p.noticeIconBg),
    ('light', tr('浅色'), Icons.light_mode_rounded, const Color(0xFFFF9F0A), p.amberBg),
    ('dark', tr('深色'), Icons.dark_mode_rounded, const Color(0xFF5E5CE6), p.dark ? const Color(0xFF2A2748) : const Color(0xFFECEBFF)),
  ];
  return showIosSheet(context, title: tr('外观'), actions: [
    for (final (v, t, icon, fg, bg) in opts)
      SheetAction(label: t, icon: icon, iconColor: fg, iconBg: bg, checked: v == current, onTap: () => onPick(v)),
  ]);
}

/// 设备操作菜单（iOS 主流 ActionSheet）：信息卡 + 收藏 / 修改备注 / 清除密码 + 删除 + 取消
Future<void> showDeviceMenu(
  BuildContext context,
  Map<String, dynamic> d, {
  required Future<void> Function() onChanged,
}) async {
  final p = P.of(context);
  final id = (d['id'] ?? '').toString();
  final fav = d['favorite'] == true;
  final online = d['online'] == true;
  final sub = '${fmtId(id)} · ${platformName((d['platform'] ?? '').toString())} · ${tr(online ? '在线' : '离线')}';
  await showIosSheet(context,
      header: Padding(
        padding: const EdgeInsets.fromLTRB(14, 12, 14, 12),
        child: Row(children: [
          DeviceIconTile(platform: (d['platform'] ?? '').toString(), online: online, size: 40, iconSize: 20),
          const SizedBox(width: 12),
          Expanded(
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Text(deviceTitle(d), maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600, color: p.ink)),
              const SizedBox(height: 2),
              Text(sub, style: TextStyle(fontSize: 12.5, color: p.sub)),
            ]),
          ),
        ]),
      ),
      actions: [
        SheetAction(
          label: tr(fav ? '取消收藏' : '收藏'),
          icon: fav ? Icons.star_rounded : Icons.star_outline_rounded,
          iconBg: p.amberBg,
          iconColor: const Color(0xFFFF9F0A),
          onTap: () async {
            try {
              api.setFavorite(id: id, fav: !fav);
            } catch (_) {}
            await onChanged();
          },
        ),
        SheetAction(
          label: tr('修改备注'),
          icon: Icons.edit_outlined,
          onTap: () async {
            final v = await showAppInputDialog(
              context,
              title: tr('修改备注'),
              initial: (d['remark'] ?? '').toString(),
              hint: tr('备注名（留空则用设备名）'),
            );
            if (v == null) return;
            try {
              api.setRemark(id: id, remark: v);
            } catch (_) {}
            await onChanged();
          },
        ),
        if (d['savedPassword'] == true)
          SheetAction(
            label: tr('清除保存的密码'),
            icon: Icons.key_outlined,
            onTap: () async {
              try {
                api.clearPassword(id: id);
              } catch (_) {}
              await onChanged();
            },
          ),
      ],
      destructive: [
        SheetAction(
          label: tr('删除设备'),
          icon: Icons.delete_outline_rounded,
          iconBg: p.dangerBg,
          iconColor: p.danger,
          danger: true,
          onTap: () async {
            try {
              api.removeDevice(id: id);
            } catch (_) {}
            await onChanged();
          },
        ),
      ]);
}
