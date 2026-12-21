// 自定义弹窗（V0.2.2）：iOS 风格 Alert（圆角卡片 + 分隔线按钮 + 横排/竖排）+ 输入弹窗
import 'package:flutter/material.dart';

import 'l10n.dart';
import 'theme.dart';

class AppDialogAction {
  final String label;
  final bool primary;
  final bool destructive;
  final Object? value;
  final VoidCallback? onTap;

  const AppDialogAction(this.label, {this.primary = false, this.destructive = false, this.value, this.onTap});
}

/// 自定义 iOS 风格弹窗；返回被点按钮的 value
Future<T?> showAppDialog<T>(
  BuildContext context, {
  required String title,
  String? message,
  Widget? content,
  bool messageLeft = false,
  bool dismissible = false,
  List<AppDialogAction>? actions,
  P? forcePalette,
}) {
  final p0 = forcePalette ?? P.of(context);
  final acts = actions ?? [AppDialogAction(tr('知道了'), primary: true, value: true)];
  return showDialog<T>(
    context: context,
    barrierDismissible: dismissible,
    barrierColor: p0.dim,
    builder: (c) {
      final p = forcePalette ?? P.of(c);
      Widget btn(AppDialogAction a, double height) => Expanded(
            child: Material(
              color: Colors.transparent,
              child: InkWell(
                onTap: () {
                  Navigator.pop(c, a.value);
                  a.onTap?.call();
                },
                child: SizedBox(
                  height: height,
                  child: Center(
                    child: Text(
                      a.label,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 17,
                        fontWeight: a.primary ? FontWeight.w600 : FontWeight.w400,
                        color: a.destructive ? p.danger : p.blue,
                      ),
                    ),
                  ),
                ),
              ),
            ),
          );
      final Widget buttons;
      if (acts.length == 2) {
        buttons = Row(children: [
          btn(acts[0], 50),
          Container(width: 1, height: 50, color: p.divider),
          btn(acts[1], 50),
        ]);
      } else {
        buttons = Column(children: [
          for (var i = 0; i < acts.length; i++) ...[
            if (i > 0) Divider(height: 1, thickness: 1, color: p.divider),
            Row(children: [btn(acts[i], 50)]),
          ],
        ]);
      }
      return Dialog(
        backgroundColor: Colors.transparent,
        elevation: 0,
        insetPadding: const EdgeInsets.symmetric(horizontal: 44, vertical: 24),
        child: Container(
          width: 300,
          decoration: BoxDecoration(color: p.dialog, borderRadius: BorderRadius.circular(20)),
          clipBehavior: Clip.antiAlias,
          child: Material(
            color: Colors.transparent,
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              Padding(
                padding: EdgeInsets.fromLTRB(20, 20, 20, content != null ? 14 : 20),
                child: Column(mainAxisSize: MainAxisSize.min, children: [
                  Text(title, textAlign: TextAlign.center, style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: p.ink, height: 1.3)),
                  if (message != null)
                    Padding(
                      padding: const EdgeInsets.only(top: 8),
                      child: Text(message, textAlign: messageLeft ? TextAlign.start : TextAlign.center, style: TextStyle(fontSize: 13.5, color: p.sub, height: 1.5)),
                    ),
                  if (content != null) Padding(padding: const EdgeInsets.only(top: 14), child: content),
                ]),
              ),
              Container(height: 1, color: p.divider),
              buttons,
            ]),
          ),
        ),
      );
    },
  );
}

/// 只有「知道了」的信息弹窗
Future<void> showAppInfo(
  BuildContext context, {
  required String title,
  String? message,
  Widget? content,
  String? buttonLabel,
  bool messageLeft = false,
  P? forcePalette,
}) async {
  await showAppDialog<void>(
    context,
    title: title,
    message: message,
    content: content,
    messageLeft: messageLeft,
    forcePalette: forcePalette,
    actions: [AppDialogAction(buttonLabel ?? tr('知道了'), primary: true)],
  );
}

/// 自定义输入弹窗（如「修改备注」）；返回输入内容，取消返回 null
Future<String?> showAppInputDialog(
  BuildContext context, {
  required String title,
  String initial = '',
  String hint = '',
  String? message,
}) async {
  final ctl = TextEditingController(text: initial);
  final p0 = P.of(context);
  final res = await showDialog<String>(
    context: context,
    barrierDismissible: false,
    barrierColor: p0.dim,
    builder: (c) {
      final p = P.of(c);
      return Dialog(
        backgroundColor: Colors.transparent,
        elevation: 0,
        insetPadding: const EdgeInsets.symmetric(horizontal: 40, vertical: 24),
        child: Container(
          width: 300,
          decoration: BoxDecoration(color: p.dialog, borderRadius: BorderRadius.circular(20)),
          clipBehavior: Clip.antiAlias,
          child: Material(
            color: Colors.transparent,
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 20, 20, 16),
                child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                  Text(title, textAlign: TextAlign.center, style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: p.ink, height: 1.3)),
                  if (message != null)
                    Padding(
                      padding: const EdgeInsets.only(top: 6),
                      child: Text(message, textAlign: TextAlign.center, style: TextStyle(fontSize: 13, color: p.sub, height: 1.4)),
                    ),
                  const SizedBox(height: 14),
                  TextField(
                    controller: ctl,
                    autofocus: true,
                    style: TextStyle(fontSize: 15.5, color: p.ink),
                    cursorColor: p.blue,
                    decoration: InputDecoration(
                      hintText: hint,
                      hintStyle: TextStyle(fontSize: 15, color: p.sub2),
                      filled: true,
                      fillColor: p.field,
                      isDense: true,
                      contentPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 11),
                      border: OutlineInputBorder(borderRadius: BorderRadius.circular(10), borderSide: BorderSide.none),
                    ),
                    onSubmitted: (s) => Navigator.pop(c, s.trim()),
                  ),
                ]),
              ),
              Container(height: 1, color: p.divider),
              SizedBox(
                height: 50,
                child: Row(children: [
                  Expanded(
                    child: InkWell(
                      onTap: () => Navigator.pop(c),
                      child: Center(child: Text(tr('取消'), style: TextStyle(fontSize: 17, color: p.blue))),
                    ),
                  ),
                  Container(width: 1, height: 50, color: p.divider),
                  Expanded(
                    child: InkWell(
                      onTap: () => Navigator.pop(c, ctl.text.trim()),
                      child: Center(child: Text(tr('保存'), style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: p.blue))),
                    ),
                  ),
                ]),
              ),
            ]),
          ),
        ),
      );
    },
  );
  ctl.dispose();
  return res;
}
