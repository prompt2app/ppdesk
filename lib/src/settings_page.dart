// 设置页（V0.2.1）：对齐 PC 设置弹窗 —— 设备名称 / 语言 / 外观 / 信令服务器 / 默认画质 / 自动检查更新
import 'dart:convert';

import 'package:flutter/cupertino.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'about_page.dart';
import 'app_dialog.dart';
import 'app_ui.dart';
import 'l10n.dart';
import 'rust/api/app.dart' as api;
import 'theme.dart';

class SettingsPage extends StatefulWidget {
  final Map<String, dynamic> state;
  const SettingsPage({super.key, required this.state});

  @override
  State<SettingsPage> createState() => _SettingsPageState();
}

class _SettingsPageState extends State<SettingsPage> {
  late final TextEditingController _nameCtl;
  late final TextEditingController _serverCtl;
  late String _quality;
  late bool _autoCheck;
  late String _language;
  late bool _locked;
  late bool _insecure;
  late String _langNow;
  bool _saving = false;

  @override
  void initState() {
    super.initState();
    final s = widget.state;
    _nameCtl = TextEditingController(text: (s['deviceName'] ?? '').toString());
    _serverCtl = TextEditingController(text: (s['serverUrl'] ?? '').toString());
    _quality = (s['defaultQuality'] ?? 'balanced').toString();
    _autoCheck = s['updateAutoCheck'] != false;
    _language = (s['language'] ?? '').toString();
    _locked = s['serverUrlLocked'] == true;
    _insecure = s['serverInsecure'] == true;
    _langNow = (s['lang'] ?? 'zh-CN').toString();
  }

  @override
  void dispose() {
    _nameCtl.dispose();
    _serverCtl.dispose();
    super.dispose();
  }

  void _snack(String msg) {
    final bottom = MediaQuery.paddingOf(context).bottom;
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(
      content: Text(msg, textAlign: TextAlign.center, style: const TextStyle(color: Colors.white, fontSize: 14)),
      backgroundColor: const Color(0xEB1C1C1E),
      elevation: 0,
      behavior: SnackBarBehavior.floating,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(22)),
      margin: EdgeInsets.fromLTRB(40, 0, 40, bottom + 30),
      duration: const Duration(milliseconds: 1800),
    ));
  }

  Future<void> _pickLanguage() async {
    await showLanguageSheet(context, _language, (v) => setState(() => _language = v));
  }

  Future<void> _pickTheme() async {
    await showThemeSheet(context, themeSetting(), (v) => setThemeSetting(v));
  }

  Future<void> _save() async {
    if (_saving) return;
    final name = _nameCtl.text.trim();
    if (name.isEmpty) {
      _snack(tr('设备名称不能为空'));
      return;
    }
    final partial = <String, dynamic>{
      'deviceName': name,
      'defaultQuality': _quality,
      'updateAutoCheck': _autoCheck,
      'language': _language,
    };
    if (!_locked) partial['serverUrl'] = _serverCtl.text.trim();
    setState(() => _saving = true);
    try {
      api.setSettings(partial: jsonEncode(partial));
      if (mounted) Navigator.of(context).pop(true);
    } catch (e) {
      if (!mounted) return;
      setState(() => _saving = false);
      _snack(errText(e));
    }
  }

  void _showSelfHostHelp() {
    showAppDialog<void>(
      context,
      title: tr('如何自己搭建？'),
      messageLeft: true,
      message: tr('在电脑或云服务器上部署 PP远程 服务端后，把 ws:// 或 wss:// 地址填在这里即可。\n\n官方服务器：wss://desk.prompt2app.dev\n官网：prompt2app.cn'),
      actions: [
        AppDialogAction(tr('复制官网'), onTap: () {
          Clipboard.setData(const ClipboardData(text: kOfficialSite));
          _snack(tf('已复制官网地址 {0}', [kOfficialSite]));
        }),
        AppDialogAction(tr('知道了'), primary: true),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final langText = languageLabel(_language, _langNow);
    final themeText = themeLabel(themeSetting());
    final bottom = MediaQuery.paddingOf(context).bottom;
    return Scaffold(
      backgroundColor: p.bg,
      body: Column(children: [
        LightNavBar(title: tr('设置'), backLabel: tr('我的'), trailing: navAction(tr('保存'), _save, enabled: !_saving)),
        Expanded(
          child: ListView(
            keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
            padding: EdgeInsets.fromLTRB(16, 2, 16, 24 + bottom),
            children: [
              _GroupLabel(tr('设备')),
              _card([
                _field(
                  label: tr('设备名称'),
                  child: _input(_nameCtl),
                  caption: Text(tr('伙伴连接你时看到的名字'), style: TextStyle(fontSize: 12, color: p.sub2)),
                ),
                _Hair(),
                _navRow(label: tr('语言 / Language'), value: langText, onTap: _pickLanguage),
                _Hair(),
                _navRow(label: tr('外观 / Appearance'), value: themeText, onTap: _pickTheme),
                _Hair(),
                _field(
                  label: tr('信令服务器地址'),
                  child: _input(_serverCtl, readOnly: _locked, grey: _locked),
                  caption: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Wrap(children: [
                      Text(_locked ? tr('该地址由启动参数指定，不可修改。') : tr('默认使用官方服务器，也可自行搭建。 '),
                          style: TextStyle(fontSize: 12, color: p.sub2, height: 1.45)),
                      if (!_locked)
                        GestureDetector(
                          behavior: HitTestBehavior.opaque,
                          onTap: _showSelfHostHelp,
                          child: Text(tr('如何自己搭建？'), style: TextStyle(fontSize: 12, color: p.blue, height: 1.45)),
                        ),
                    ]),
                    if (_insecure && !_locked)
                      Padding(
                        padding: const EdgeInsets.only(top: 4),
                        child: Text(tf('当前使用不加密的 ws:// 连接，建议改用 wss://', const []), style: const TextStyle(fontSize: 12, color: Color(0xFFFF9500))),
                      ),
                  ]),
                ),
              ]),
              _GroupLabel(tr('画质与更新')),
              _card([
                _field(
                  label: tr('默认画质'),
                  labelStyle: TextStyle(fontSize: 15.5, fontWeight: FontWeight.w500, color: p.ink),
                  child: _seg([('smooth', tr('流畅')), ('balanced', tr('均衡')), ('hd', tr('高清'))], _quality, (v) => setState(() => _quality = v)),
                  caption: Text(tr('新连接时默认使用的画质'), style: TextStyle(fontSize: 12, color: p.sub2)),
                ),
                _Hair(),
                Padding(
                  padding: const EdgeInsets.symmetric(vertical: 12),
                  child: Row(crossAxisAlignment: CrossAxisAlignment.center, children: [
                    Expanded(
                      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                        Text(tr('自动检查更新'), style: TextStyle(fontSize: 15.5, fontWeight: FontWeight.w500, color: p.ink)),
                        const SizedBox(height: 3),
                        Text(tr('启动时及之后每 12 小时检查一次，有新版本时提醒你。只读取版本号，不上传任何信息。'),
                            style: TextStyle(fontSize: 12, color: p.sub2, height: 1.45)),
                      ]),
                    ),
                    const SizedBox(width: 12),
                    CupertinoSwitch(value: _autoCheck, onChanged: _saving ? null : (v) => setState(() => _autoCheck = v)),
                  ]),
                ),
              ]),
              Container(
                margin: const EdgeInsets.only(top: 12),
                padding: const EdgeInsets.symmetric(horizontal: 14),
                decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
                child: InkWell(
                  onTap: () => Navigator.push(context, MaterialPageRoute(builder: (_) => AboutPage(coreVersion: (widget.state['version'] ?? '').toString()))),
                  child: SizedBox(
                    height: 50,
                    child: Row(children: [
                      Container(
                        width: 28,
                        height: 28,
                        decoration: BoxDecoration(color: p.iconTileGrey, borderRadius: BorderRadius.circular(8)),
                        child: const Icon(Icons.info_outline_rounded, size: 17, color: Colors.white),
                      ),
                      const SizedBox(width: 12),
                      Text(tr('关于 PP远程'), style: TextStyle(fontSize: 16, color: p.ink)),
                      const Spacer(),
                      Text('v${(widget.state['version'] ?? '').toString()}', style: TextStyle(fontSize: 14, color: p.sub)),
                      const SizedBox(width: 4),
                      Icon(Icons.chevron_right_rounded, size: 20, color: p.chevron),
                    ]),
                  ),
                ),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(4, 14, 4, 0),
                child: Text(tr('移动端目前只作为控制端，PC 端的「开机自动启动」「检查权限」不适用，不在此显示。'),
                    style: TextStyle(fontSize: 12, color: p.sub2, height: 1.55)),
              ),
            ],
          ),
        ),
      ]),
    );
  }

  Widget _navRow({required String label, required String value, required VoidCallback onTap}) {
    final p = P.of(context);
    return InkWell(
      onTap: onTap,
      child: SizedBox(
        height: 52,
        child: Row(children: [
          Text(label, style: TextStyle(fontSize: 16, color: p.ink)),
          const Spacer(),
          Text(value, style: TextStyle(fontSize: 14, color: p.sub)),
          const SizedBox(width: 4),
          Icon(Icons.chevron_right_rounded, size: 20, color: p.chevron),
        ]),
      ),
    );
  }

  Widget _card(List<Widget> children) {
    final p = P.of(context);
    return Container(
      margin: const EdgeInsets.only(top: 6),
      padding: const EdgeInsets.symmetric(horizontal: 16),
      decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
      child: Column(children: children),
    );
  }

  Widget _field({required String label, required Widget child, Widget? caption, TextStyle? labelStyle}) {
    final p = P.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 12),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Text(label, style: labelStyle ?? TextStyle(fontSize: 12.5, color: p.grey)),
        const SizedBox(height: 6),
        child,
        if (caption != null) Padding(padding: const EdgeInsets.only(top: 6), child: caption),
      ]),
    );
  }

  Widget _input(TextEditingController ctl, {bool readOnly = false, bool grey = false}) {
    final p = P.of(context);
    return TextField(
      controller: ctl,
      readOnly: readOnly,
      enabled: !_saving,
      style: TextStyle(fontSize: 15.5, color: grey ? p.sub : p.ink),
      cursorColor: p.blue,
      decoration: InputDecoration(
        filled: true,
        fillColor: p.field,
        isDense: true,
        contentPadding: const EdgeInsets.symmetric(horizontal: 12, vertical: 12),
        border: OutlineInputBorder(borderRadius: BorderRadius.circular(10), borderSide: BorderSide.none),
      ),
    );
  }

  Widget _seg(List<(String, String)> items, String cur, ValueChanged<String> on) {
    final p = P.of(context);
    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(color: p.field, borderRadius: BorderRadius.circular(9)),
      child: Row(children: [
        for (final (v, t) in items)
          Expanded(
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTap: _saving ? null : () => on(v),
              child: Container(
                height: 32,
                alignment: Alignment.center,
                decoration: BoxDecoration(
                  color: v == cur ? p.selectedSeg : Colors.transparent,
                  borderRadius: BorderRadius.circular(7),
                  boxShadow: v == cur ? const [BoxShadow(color: Color(0x1F000000), blurRadius: 3, offset: Offset(0, 1))] : null,
                ),
                child: Text(t,
                    style: TextStyle(
                        fontSize: 14, color: v == cur ? p.ink : p.unselectedSegFg, fontWeight: v == cur ? FontWeight.w600 : FontWeight.w400)),
              ),
            ),
          ),
      ]),
    );
  }
}

class _GroupLabel extends StatelessWidget {
  final String text;
  const _GroupLabel(this.text);

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(4, 14, 4, 0),
        child: Text(text, style: TextStyle(fontSize: 12.5, color: P.of(context).sub)),
      );
}

class _Hair extends StatelessWidget {
  @override
  Widget build(BuildContext context) => Divider(height: 1, thickness: 1, color: P.of(context).hairline);
}
