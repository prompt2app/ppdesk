// 反馈问题（V0.2.1）：直接 POST 到 Prompt2App 反馈接口（与 PC 端 feedback-sdk 同一接口）
import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';

import 'app_dialog.dart';
import 'app_info.dart';
import 'app_ui.dart';
import 'l10n.dart';
import 'prefs.dart';
import 'theme.dart';

const _endpoints = ['https://prompt2app.cn/api/app-feedback', 'https://prompt2app.dev/api/app-feedback'];

class FeedbackPage extends StatefulWidget {
  final String coreVersion;
  const FeedbackPage({super.key, this.coreVersion = ''});

  @override
  State<FeedbackPage> createState() => _FeedbackPageState();
}

class _FeedbackPageState extends State<FeedbackPage> {
  final _textCtl = TextEditingController();
  late final TextEditingController _contactCtl;
  bool _sending = false;
  String? _error;

  @override
  void initState() {
    super.initState();
    _contactCtl = TextEditingController(text: Prefs.get<String>('feedback_contact', ''));
  }

  @override
  void dispose() {
    _textCtl.dispose();
    _contactCtl.dispose();
    super.dispose();
  }

  String get _os {
    final v = Platform.operatingSystemVersion.replaceFirst('Version ', '');
    final name = Platform.isIOS ? 'iOS' : (Platform.isAndroid ? 'Android' : Platform.operatingSystem);
    final s = '$name $v';
    return s.length > 100 ? s.substring(0, 100) : s;
  }

  /// 成功返回 null；失败返回错误文案或 NETWORK / TIMEOUT / FATAL
  Future<String?> _post(String url, Map<String, dynamic> body) async {
    final client = HttpClient()..connectionTimeout = const Duration(seconds: 15);
    try {
      final req = await client.postUrl(Uri.parse(url)).timeout(const Duration(seconds: 15));
      req.headers.set('Content-Type', 'application/json');
      req.headers.set('Accept-Language', isEn ? 'en-US,en;q=0.9' : 'zh-CN,zh;q=0.9');
      req.headers.set('User-Agent', 'PPRemote-Mobile/$appVersion');
      final bytes = utf8.encode(jsonEncode(body));
      req.contentLength = bytes.length;
      req.add(bytes);
      final res = await req.close().timeout(const Duration(seconds: 15));
      final text = await res.transform(utf8.decoder).join().timeout(const Duration(seconds: 15));
      Map<String, dynamic>? data;
      try {
        final v = jsonDecode(text);
        if (v is Map<String, dynamic>) data = v;
      } catch (_) {}
      if (res.statusCode >= 200 && res.statusCode < 300 && data?['ok'] == true) return null;
      if (res.statusCode == 429) return 'FATAL:${tr('提交太频繁，请稍后再试')}';
      final err = data?['error'];
      if (res.statusCode >= 400 && res.statusCode < 500 && err is String && err.isNotEmpty) return 'FATAL:$err';
      if (res.statusCode >= 400 && res.statusCode < 500) return 'FATAL:${tf('提交失败（{0}），请稍后再试', [res.statusCode])}';
      return 'SERVER';
    } on TimeoutException {
      return 'TIMEOUT';
    } catch (_) {
      return 'NETWORK';
    } finally {
      client.close(force: true);
    }
  }

  Future<void> _submit() async {
    final text = _textCtl.text.trim();
    if (text.characters.length < 2) {
      setState(() => _error = tr('问题描述至少需要 2 个字'));
      return;
    }
    final contact = _contactCtl.text.trim();
    FocusManager.instance.primaryFocus?.unfocus();
    setState(() {
      _sending = true;
      _error = null;
    });
    if (contact.isNotEmpty) Prefs.set('feedback_contact', contact);
    final body = {
      'app': 'ppdesk',
      'version': appVersion,
      'platform': Platform.isIOS ? 'ios' : 'android',
      'os': _os,
      'lang': isEn ? 'en' : 'zh',
      'text': text,
      'contact': contact,
      'website': '',
    };
    String? err;
    for (final url in _endpoints) {
      err = await _post(url, body);
      if (err == null) break;
      // 4xx（含限流）不换地址，直接提示
      if (err.startsWith('FATAL:')) break;
    }
    if (!mounted) return;
    if (err == null) {
      setState(() => _sending = false);
      await showAppDialog<void>(
        context,
        title: tr('已收到'),
        message: tr('谢谢你的反馈！'),
        actions: [AppDialogAction(tr('关闭'), primary: true, value: true)],
      );
      if (mounted) Navigator.of(context).maybePop(true);
      return;
    }
    final msg = switch (err) {
      'NETWORK' => tr('网络错误，请检查网络后重试'),
      'TIMEOUT' => tr('请求超时，请稍后重试'),
      'SERVER' => tf('提交失败（{0}），请稍后再试', ['5xx']),
      _ => err.startsWith('FATAL:') ? err.substring(6) : err,
    };
    setState(() {
      _sending = false;
      _error = msg;
    });
  }

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final ver = widget.coreVersion.isEmpty ? tf('移动端 {0}', [appVersion]) : tf('移动端 {0}（核心 {1}）', [appVersion, widget.coreVersion]);
    final bottom = MediaQuery.paddingOf(context).bottom;
    return Scaffold(
      backgroundColor: p.bg,
      body: Column(children: [
        LightNavBar(title: tr('反馈问题'), backLabel: tr('我的')),
        Expanded(
          child: ListView(
            keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
            padding: EdgeInsets.fromLTRB(16, 8, 16, 20 + bottom),
            children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(4, 4, 4, 10),
                child: Text(tr('请描述你遇到的问题、复现步骤或建议；联系方式选填，方便我们回复。'), style: TextStyle(fontSize: 13, color: p.sub, height: 1.5)),
              ),
              Container(
                decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 4),
                child: TextField(
                  controller: _textCtl,
                  enabled: !_sending,
                  minLines: 5,
                  maxLines: 9,
                  maxLength: 2000,
                  style: TextStyle(fontSize: 15, color: p.ink, height: 1.5),
                  cursorColor: p.blue,
                  decoration: InputDecoration(
                    hintText: tr('请描述你遇到的问题、复现步骤或建议'),
                    hintStyle: TextStyle(fontSize: 15, color: p.sub2),
                    border: InputBorder.none,
                    counterStyle: TextStyle(fontSize: 11, color: p.sub2),
                  ),
                  onChanged: (_) {
                    if (_error != null) setState(() => _error = null);
                  },
                ),
              ),
              const SizedBox(height: 12),
              Container(
                decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 2),
                child: TextField(
                  controller: _contactCtl,
                  enabled: !_sending,
                  maxLength: 100,
                  style: TextStyle(fontSize: 15, color: p.ink),
                  cursorColor: p.blue,
                  decoration: InputDecoration(
                    hintText: tr('联系方式：邮箱 / 微信 / 手机（选填）'),
                    hintStyle: TextStyle(fontSize: 15, color: p.sub2),
                    border: InputBorder.none,
                    counterText: '',
                  ),
                ),
              ),
              if (_error != null)
                Padding(
                  padding: const EdgeInsets.fromLTRB(4, 10, 4, 0),
                  child: Text(_error!, style: TextStyle(fontSize: 13, color: p.danger)),
                ),
              const SizedBox(height: 16),
              SizedBox(
                height: 48,
                child: FilledButton(
                  style: FilledButton.styleFrom(
                    backgroundColor: p.blue,
                    disabledBackgroundColor: p.blueDisabled,
                    shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(12)),
                    textStyle: const TextStyle(fontSize: 16, fontWeight: FontWeight.w600),
                  ),
                  onPressed: _sending ? null : _submit,
                  child: _sending
                      ? const SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2, color: Colors.white))
                      : Text(tr('提交')),
                ),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(4, 14, 4, 0),
                child: Text(tf('提交时会附带：{0}、系统 {1}、语言 {2}；不会上传其他信息。', [ver, _os, isEn ? 'English' : '中文']),
                    style: TextStyle(fontSize: 12, color: p.sub2, height: 1.5)),
              ),
            ],
          ),
        ),
      ]),
    );
  }
}
