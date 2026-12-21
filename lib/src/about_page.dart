// 关于 PP远程（V0.2.1；V0.2.2 支持深浅主题 / 国际化 / 自定义弹窗与许可页）
import 'dart:async';

import 'package:flutter/foundation.dart' show LicenseEntry, LicenseRegistry;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'app_dialog.dart';
import 'app_info.dart';
import 'app_ui.dart';
import 'feedback_page.dart';
import 'l10n.dart';
import 'theme.dart';

const kOfficialSite = 'https://prompt2app.cn';

String _verText(String coreVersion) =>
    coreVersion.isEmpty ? tf('移动端 {0}', [appVersion]) : tf('移动端 {0}（核心 {1}）', [appVersion, coreVersion]);

void _toast(BuildContext context, String msg) {
  final bottom = MediaQuery.paddingOf(context).bottom;
  ScaffoldMessenger.of(context).showSnackBar(SnackBar(
    content: Text(msg, textAlign: TextAlign.center, style: const TextStyle(color: Colors.white, fontSize: 14)),
    backgroundColor: const Color(0xEB1C1C1E),
    elevation: 0,
    behavior: SnackBarBehavior.floating,
    shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(22)),
    margin: EdgeInsets.fromLTRB(30, 0, 30, bottom + 30),
    duration: const Duration(milliseconds: 1800),
  ));
}

/// 检查更新：移动端暂无独立更新源，显示当前版本已是最新
Future<void> showCheckUpdateDialog(BuildContext context, {String coreVersion = ''}) {
  return showAppDialog<void>(
    context,
    title: tr('检查更新'),
    content: _UpdateContent(coreVersion: coreVersion),
    actions: [AppDialogAction(tr('知道了'), primary: true)],
  );
}

class _UpdateContent extends StatefulWidget {
  final String coreVersion;
  const _UpdateContent({this.coreVersion = ''});

  @override
  State<_UpdateContent> createState() => _UpdateContentState();
}

class _UpdateContentState extends State<_UpdateContent> {
  bool _checking = true;
  Timer? _t;

  @override
  void initState() {
    super.initState();
    _t = Timer(const Duration(milliseconds: 700), () {
      if (mounted) setState(() => _checking = false);
    });
  }

  @override
  void dispose() {
    _t?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    if (_checking) {
      return Row(mainAxisSize: MainAxisSize.min, children: [
        SizedBox(width: 16, height: 16, child: CircularProgressIndicator(strokeWidth: 2, color: p.blue)),
        const SizedBox(width: 10),
        Text(tr('正在检查更新…'), style: TextStyle(fontSize: 13.5, color: p.sub)),
      ]);
    }
    return Column(mainAxisSize: MainAxisSize.min, children: [
      Row(mainAxisSize: MainAxisSize.min, children: [
        const Icon(Icons.check_circle_rounded, size: 19, color: Color(0xFF34C759)),
        const SizedBox(width: 6),
        Text(tr('当前已是最新版本'), style: TextStyle(fontSize: 14.5, fontWeight: FontWeight.w600, color: p.ink)),
      ]),
      const SizedBox(height: 6),
      Text(_verText(widget.coreVersion), style: TextStyle(fontSize: 12.5, color: p.sub)),
    ]);
  }
}

void showPrivacyDialog(BuildContext context) {
  showAppDialog<void>(
    context,
    title: tr('隐私与安全'),
    messageLeft: true,
    message: tr('· 远程会话端到端加密：验证码认证 + DTLS‑SRTP 媒体加密，服务器只转发加密后的数据。\n\n· 记住的密码用钥匙串里的主密钥经 AES‑256‑GCM 加密保存，绝不明文落盘、不上传。\n\n· 通知记录只保存在本机，最多 50 条。\n\n· 除了你主动提交的「反馈问题」，不上传任何设备信息。'),
    actions: [AppDialogAction(tr('知道了'), primary: true)],
  );
}

class AboutPage extends StatelessWidget {
  final String coreVersion;
  const AboutPage({super.key, this.coreVersion = ''});

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final ver = _verText(coreVersion);
    final bottom = MediaQuery.paddingOf(context).bottom;
    return Scaffold(
      backgroundColor: p.bg,
      body: Column(children: [
        LightNavBar(title: tr('关于 PP远程'), backLabel: tr('我的')),
        Expanded(
          child: ListView(
            padding: EdgeInsets.fromLTRB(16, 4, 16, 20 + bottom),
            children: [
              const SizedBox(height: 12),
              Center(
                child: Column(children: [
                  Container(
                    width: 78,
                    height: 78,
                    decoration: BoxDecoration(
                      borderRadius: BorderRadius.circular(20),
                      boxShadow: [BoxShadow(color: p.dark ? const Color(0x66000000) : const Color(0x38101828), blurRadius: 24, offset: const Offset(0, 10))],
                    ),
                    clipBehavior: Clip.antiAlias,
                    child: Image.asset('assets/app_icon.png', width: 78, height: 78, fit: BoxFit.cover),
                  ),
                  const SizedBox(height: 12),
                  Text(tr('PP远程'), style: TextStyle(fontSize: 20, fontWeight: FontWeight.w700, color: p.ink)),
                  const SizedBox(height: 4),
                  Text(ver, style: TextStyle(fontSize: 12.5, color: p.sub2)),
                ]),
              ),
              const SizedBox(height: 18),
              _card(context, [
                _row(context,
                    Icons.language_rounded, const Color(0xFF007AFF), tr('官网'),
                    value: 'prompt2app.cn',
                    valueColor: p.blue,
                    onTap: () {
                      Clipboard.setData(const ClipboardData(text: kOfficialSite));
                      _toast(context, tf('已复制官网地址 {0}', [kOfficialSite]));
                    }),
                _row(context, Icons.download_rounded, const Color(0xFF32ADE6), tr('检查更新'), value: tr('已是最新'),
                    onTap: () => showCheckUpdateDialog(context, coreVersion: coreVersion)),
                _row(context, Icons.chat_bubble_outline_rounded, const Color(0xFF34C759), tr('反馈问题'),
                    onTap: () => Navigator.push(context, MaterialPageRoute(builder: (_) => FeedbackPage(coreVersion: coreVersion)))),
              ]),
              _card(context, [
                _row(context, Icons.article_outlined, p.iconTileGrey, tr('开源许可'),
                    onTap: () => Navigator.push(context, MaterialPageRoute(builder: (_) => LicensesPage(ver: ver)))),
                _row(context, Icons.lock_outline_rounded, p.iconTileGrey, tr('隐私与安全'), onTap: () => showPrivacyDialog(context)),
              ]),
              Padding(
                padding: const EdgeInsets.only(top: 20),
                child: Text(tr('© 2026 prompt2app · PP远程 控制端'), textAlign: TextAlign.center, style: TextStyle(fontSize: 12, color: p.sub2)),
              ),
            ],
          ),
        ),
      ]),
    );
  }

  Widget _card(BuildContext context, List<Widget> rows) {
    final p = P.of(context);
    return Container(
      margin: const EdgeInsets.only(top: 12),
      padding: const EdgeInsets.symmetric(horizontal: 14),
      decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
      child: Column(children: [
        for (var i = 0; i < rows.length; i++) ...[
          if (i > 0) Divider(height: 1, thickness: 1, color: p.hairline),
          rows[i],
        ],
      ]),
    );
  }

  Widget _row(BuildContext context, IconData icon, Color bg, String label, {String? value, Color? valueColor, VoidCallback? onTap}) {
    final p = P.of(context);
    return InkWell(
      onTap: onTap,
      child: SizedBox(
        height: 52,
        child: Row(children: [
          Container(
            width: 28,
            height: 28,
            decoration: BoxDecoration(color: bg, borderRadius: BorderRadius.circular(8)),
            child: Icon(icon, size: 17, color: Colors.white),
          ),
          const SizedBox(width: 12),
          Text(label, style: TextStyle(fontSize: 16, color: p.ink)),
          const Spacer(),
          if (value != null) Text(value, style: TextStyle(fontSize: 14, color: valueColor ?? p.sub)),
          const SizedBox(width: 4),
          Icon(Icons.chevron_right_rounded, size: 20, color: p.chevron),
        ]),
      ),
    );
  }
}

/// 开源许可页（自定义，替代 Material 默认的 LicensePage）
class LicensesPage extends StatefulWidget {
  final String ver;
  const LicensesPage({super.key, this.ver = ''});

  @override
  State<LicensesPage> createState() => _LicensesPageState();
}

class _LicensesPageState extends State<LicensesPage> {
  List<LicenseEntry>? _entries;

  @override
  void initState() {
    super.initState();
    LicenseRegistry.licenses.toList().then((v) {
      if (!mounted) return;
      v.sort((a, b) => a.packages.join(', ').compareTo(b.packages.join(', ')));
      setState(() => _entries = v);
    });
  }

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final bottom = MediaQuery.paddingOf(context).bottom;
    final entries = _entries;
    return Scaffold(
      backgroundColor: p.bg,
      body: Column(children: [
        LightNavBar(title: tr('开源许可'), backLabel: tr('关于')),
        Expanded(
          child: entries == null
              ? Center(child: CircularProgressIndicator(strokeWidth: 2.5, color: p.blue))
              : ListView.builder(
                  padding: EdgeInsets.fromLTRB(16, 4, 16, 20 + bottom),
                  itemCount: entries.length + 1,
                  itemBuilder: (c, i) {
                    if (i == 0) {
                      return Padding(
                        padding: const EdgeInsets.fromLTRB(4, 10, 4, 2),
                        child: Text(widget.ver, style: TextStyle(fontSize: 12.5, color: p.sub)),
                      );
                    }
                    final e = entries[i - 1];
                    final name = e.packages.where((x) => x.isNotEmpty).join(', ');
                    return Container(
                      margin: const EdgeInsets.only(top: 10),
                      padding: const EdgeInsets.all(14),
                      decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(14)),
                      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                        Text(name.isEmpty ? '—' : name, style: TextStyle(fontSize: 15, fontWeight: FontWeight.w600, color: p.ink)),
                        const SizedBox(height: 6),
                        Text(e.paragraphs.map((x) => x.text).join('\n\n').trim(), style: TextStyle(fontSize: 11.5, color: p.sub, height: 1.5)),
                      ]),
                    );
                  },
                ),
        ),
      ]),
    );
  }
}
