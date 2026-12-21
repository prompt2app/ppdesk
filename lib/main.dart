import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:path_provider/path_provider.dart';

import 'src/about_page.dart';
import 'src/app_info.dart';
import 'src/app_ui.dart';
import 'src/bus.dart';
import 'src/favorites_page.dart';
import 'src/feedback_page.dart';
import 'src/l10n.dart';
import 'src/notices.dart';
import 'src/notices_page.dart';
import 'src/prefs.dart';
import 'src/rust/api/app.dart' as api;
import 'src/rust/frb_generated.dart';
import 'src/settings_page.dart';
import 'src/theme.dart';
import 'src/viewer_page.dart';

final messengerKey = GlobalKey<ScaffoldMessengerState>();
final navKey = GlobalKey<NavigatorState>();

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  await RustLib.init();
  await Prefs.load();
  loadTheme();
  Bus.I.start();
  final dir = await getApplicationSupportDirectory();
  api.init(userData: dir.path, version: appVersion, platform: Platform.isIOS ? 'ios' : 'android');
  await _syncSystemDeviceName();
  final s = tryJson(api.state());
  if (s is Map<String, dynamic>) syncLangFromState(s);
  runApp(const PPDeskApp());
}

const _deviceChannel = MethodChannel('ppdesk/device');

/// 系统设备名（iOS：设置 → 通用 → 关于本机 → 名称；Android：设备名称 / 型号）
Future<String> _systemDeviceName() async {
  try {
    final n = await _deviceChannel.invokeMethod<String>('deviceName');
    return (n ?? '').trim();
  } catch (_) {
    return '';
  }
}

/// 首次启动或旧版本存的设备名是 localhost / 空 / 通用名时，换成系统设备名（用户自己改过的不动）
Future<void> _syncSystemDeviceName() async {
  final sys = await _systemDeviceName();
  if (sys.isEmpty) return;
  final s = tryJson(api.state());
  if (s is! Map) return;
  final dn = (s['deviceName'] ?? '').toString().trim();
  final low = dn.toLowerCase();
  final generic = dn.isEmpty ||
      low == 'localhost' ||
      low == 'iphone' ||
      low == 'ipad' ||
      low == 'android' ||
      low == 'unknown' ||
      dn == '我的电脑';
  if (!generic || dn == sys) return;
  try {
    api.setSettings(partial: jsonEncode({'deviceName': sys}));
  } catch (_) {}
}

class PPDeskApp extends StatelessWidget {
  const PPDeskApp({super.key});

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<ThemeMode>(
      valueListenable: themeModeNotifier,
      builder: (_, mode, __) => ValueListenableBuilder<String>(
        valueListenable: appLang,
        builder: (_, __, ___) => MaterialApp(
          title: 'PP远程',
          debugShowCheckedModeBanner: false,
          navigatorKey: navKey,
          scaffoldMessengerKey: messengerKey,
          theme: buildLightTheme(),
          darkTheme: buildDarkTheme(),
          themeMode: mode,
          locale: isEn ? const Locale('en') : const Locale('zh', 'CN'),
          supportedLocales: const [Locale('zh', 'CN'), Locale('en')],
          localizationsDelegates: const [
            GlobalMaterialLocalizations.delegate,
            GlobalWidgetsLocalizations.delegate,
            GlobalCupertinoLocalizations.delegate,
          ],
          home: const HomePage(),
        ),
      ),
    );
  }
}

class HomePage extends StatefulWidget {
  const HomePage({super.key});

  @override
  State<HomePage> createState() => _HomePageState();
}

class _HomePageState extends State<HomePage> {
  Map<String, dynamic> st = {};
  List<Map<String, dynamic>> devices = [];
  List<AppNotice> notices = [];
  final _idCtl = TextEditingController();
  final _focus = FocusNode();
  final _scroll = ScrollController();
  final _devKey = GlobalKey();
  final _subs = <StreamSubscription>[];
  Timer? _reload;
  bool connecting = false;
  String? connectError;
  final Set<String> _openLabels = {};
  int tab = 0; // 0 远程协助，1 我的

  @override
  void initState() {
    super.initState();
    _readState();
    notices = Notices.load();
    _loadDevices();
    _subs.add(Bus.I.state.listen((s) {
      syncLangFromState(s);
      setState(() => st = s);
      _reload?.cancel();
      _reload = Timer(const Duration(milliseconds: 400), _loadDevices);
    }));
    _subs.add(Bus.I.effect.listen(_onEffect));
  }

  @override
  void dispose() {
    for (final s in _subs) {
      s.cancel();
    }
    _reload?.cancel();
    _idCtl.dispose();
    _focus.dispose();
    _scroll.dispose();
    super.dispose();
  }

  void _readState() {
    final s = tryJson(api.state());
    if (s is Map<String, dynamic>) {
      st = s;
      syncLangFromState(s);
    }
  }

  Future<void> _loadDevices() async {
    final r = tryJson(await api.getDevices());
    if (!mounted || r is! List) return;
    setState(() => devices = r.whereType<Map>().map((e) => Map<String, dynamic>.from(e)).toList());
  }

  /// 刷新状态 + 通知 + 设备（从二级页面 / 控制页返回时调用）
  void _refresh() {
    _readState();
    setState(() => notices = Notices.load());
    _loadDevices();
  }

  void _onEffect(Map<String, dynamic> m) {
    if (m['kind'] != 'open') return;
    final label = (m['label'] ?? '').toString();
    if (label.isEmpty || _openLabels.contains(label)) return;
    _openLabels.add(label);
    setState(() => connecting = false);
    FocusManager.instance.primaryFocus?.unfocus();
    navKey.currentState
        ?.push(MaterialPageRoute(
          builder: (_) => ViewerPage(
            label: label,
            peerId: (m['peerId'] ?? '').toString(),
            title: (m['title'] ?? '').toString(),
          ),
        ))
        .then((_) {
      _openLabels.remove(label);
      _refresh();
    });
  }

  void _connect(String raw) {
    final id = raw.replaceAll(RegExp(r'\s'), '');
    if (id.isEmpty) return;
    FocusManager.instance.primaryFocus?.unfocus();
    final r = tryJson(api.connect(target: jsonEncode(id)));
    if (r is Map && r['ok'] == true) {
      setState(() {
        connectError = null;
        connecting = true;
      });
      // open 事件来了就会跳控制页；兜底复位按钮
      Timer(const Duration(seconds: 3), () {
        if (mounted) setState(() => connecting = false);
      });
    } else {
      setState(() => connectError = _connectErr(r is Map ? (r['error'] ?? '').toString() : ''));
    }
  }

  String _connectErr(String e) => switch (e) {
        'self' => tr('不能连接本机'),
        'invalid-id' || 'bad-id' => tr('设备 ID 格式不对（9 位数字）'),
        'offline' || 'server-offline' => tr('服务器未连接，请检查网络'),
        '' => tr('连接失败'),
        _ => tf('连接失败：{0}', [e]),
      };

  void _snack(String msg) {
    final bottom = MediaQuery.paddingOf(context).bottom;
    messengerKey.currentState?.showSnackBar(SnackBar(
      content: Text(msg, textAlign: TextAlign.center, style: const TextStyle(color: Colors.white, fontSize: 14)),
      backgroundColor: const Color(0xEB1C1C1E),
      elevation: 0,
      behavior: SnackBarBehavior.floating,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(22)),
      margin: EdgeInsets.fromLTRB(40, 0, 40, bottom + 92),
      duration: const Duration(milliseconds: 1800),
    ));
  }

  void _copyId() {
    final myId = (st['deviceId'] ?? '').toString();
    if (myId.isEmpty) return;
    Clipboard.setData(ClipboardData(text: myId));
    HapticFeedback.selectionClick();
    _snack(tr('已复制本机 ID'));
  }

  void _scrollToDevices() {
    FocusManager.instance.primaryFocus?.unfocus();
    final ctx = _devKey.currentContext;
    if (ctx != null) {
      Scrollable.ensureVisible(ctx, duration: const Duration(milliseconds: 250), curve: Curves.easeOut);
    }
  }

  void _switchTab(int i) {
    if (tab == i) return;
    HapticFeedback.selectionClick();
    FocusManager.instance.primaryFocus?.unfocus();
    setState(() => tab = i);
    _refresh();
  }

  // ---------------------------------------------------------------- 二级页面

  Future<void> _openNotices() async {
    await Navigator.of(context).push(MaterialPageRoute(builder: (_) => NoticesPage(backLabel: tab == 1 ? tr('我的') : tr('返回'))));
    _refresh();
  }

  /// 从设备列表 / 收藏页点「连接」：先关掉列表页，再回首页发起连接
  void _connectFromList(String id) {
    Navigator.of(context).pop();
    _connect(id);
  }

  Future<void> _openFavorites() async {
    await Navigator.of(context).push(MaterialPageRoute(
      builder: (_) => FavoritesPage(backLabel: tab == 1 ? tr('我的') : tr('返回'), onConnect: _connectFromList),
    ));
    _refresh();
  }

  Future<void> _openAllDevices() async {
    await Navigator.of(context).push(MaterialPageRoute(
      builder: (_) => AllDevicesPage(backLabel: tr('返回'), onConnect: _connectFromList),
    ));
    _refresh();
  }

  Future<void> _openSettings() async {
    final ok = await Navigator.of(context).push<bool>(MaterialPageRoute(builder: (_) => SettingsPage(state: st)));
    _refresh();
    if (ok == true) _snack(tr('已保存'));
  }

  Future<void> _openAbout() async {
    await Navigator.of(context).push(MaterialPageRoute(builder: (_) => AboutPage(coreVersion: (st['version'] ?? '').toString())));
    _refresh();
  }

  Future<void> _openFeedback() async {
    await Navigator.of(context).push(MaterialPageRoute(builder: (_) => FeedbackPage(coreVersion: (st['version'] ?? '').toString())));
    _refresh();
  }

  Future<void> _pickLanguage() async {
    final cur = (st['language'] ?? '').toString();
    await showLanguageSheet(context, cur, (v) {
      if (v == cur) return;
      try {
        api.setSettings(partial: jsonEncode({'language': v}));
        _refresh();
        _snack(v == '' ? tr('语言：跟随系统') : (v == 'en' ? tr('语言：English') : tr('语言：简体中文')));
      } catch (e) {
        _snack(errText(e));
      }
    });
  }

  Future<void> _pickTheme() async {
    final cur = themeSetting();
    await showThemeSheet(context, cur, (v) {
      if (v == cur) return;
      setThemeSetting(v);
    });
  }

  void _checkUpdate() {
    showCheckUpdateDialog(context, coreVersion: (st['version'] ?? '').toString());
  }

  // ---------------------------------------------------------------- build

  @override
  Widget build(BuildContext context) {
    final pad = MediaQuery.paddingOf(context);
    final p = P.of(context);
    return AnnotatedRegion<SystemUiOverlayStyle>(
      value: overlayStyleOf(context),
      child: Scaffold(
        backgroundColor: p.bg,
        resizeToAvoidBottomInset: false,
        body: GestureDetector(
          behavior: HitTestBehavior.translucent,
          onTap: () => FocusManager.instance.primaryFocus?.unfocus(),
          child: Stack(children: [
            IndexedStack(index: tab, children: [_remoteTab(pad), _meTab(pad)]),
            Positioned(left: 0, right: 0, bottom: pad.bottom + 6, child: Center(child: _tabBar())),
          ]),
        ),
      ),
    );
  }

  // ---------------------------------------------------------------- Tab 1：远程协助

  Widget _remoteTab(EdgeInsets pad) {
    return RefreshIndicator(
      onRefresh: _loadDevices,
      child: ListView(
        controller: _scroll,
        physics: const AlwaysScrollableScrollPhysics(),
        keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
        padding: EdgeInsets.fromLTRB(16, pad.top + 6, 16, 110 + pad.bottom),
        children: [
          _remoteHeader(),
          const SizedBox(height: 12),
          _thisCard(),
          _connectCard(),
          KeyedSubtree(key: _devKey, child: _devicesSection()),
        ],
      ),
    );
  }

  Widget _remoteHeader() {
    final p = P.of(context);
    final unread = Notices.unread(notices);
    return Row(children: [
      Text(tr('远程协助'), style: TextStyle(fontSize: 30, fontWeight: FontWeight.bold, letterSpacing: -0.3, color: p.ink)),
      const Spacer(),
      GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: _openNotices,
        child: Container(
          width: 38,
          height: 38,
          decoration: BoxDecoration(
            color: p.card,
            shape: BoxShape.circle,
            boxShadow: [BoxShadow(color: p.dark ? const Color(0x33000000) : const Color(0x14101828), blurRadius: 8, offset: const Offset(0, 2))],
          ),
          child: Stack(alignment: Alignment.center, children: [
            Icon(Icons.notifications_none_rounded, size: 21, color: p.tabInk),
            if (unread > 0)
              Positioned(
                top: 8,
                right: 9,
                child: Container(
                  width: 8,
                  height: 8,
                  decoration: BoxDecoration(color: p.danger, shape: BoxShape.circle, border: Border.all(color: p.card, width: 1.5)),
                ),
              ),
          ]),
        ),
      ),
    ]);
  }

  Widget _thisCard() {
    final p = P.of(context);
    final online = st['online'] == true;
    final serverError = (st['serverError'] ?? '').toString();
    final myId = (st['deviceId'] ?? '').toString();
    return Container(
      padding: const EdgeInsets.fromLTRB(16, 14, 16, 14),
      decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          Container(
            width: 8,
            height: 8,
            decoration: BoxDecoration(color: online ? const Color(0xFF34C759) : Colors.orange, shape: BoxShape.circle),
          ),
          const SizedBox(width: 6),
          Text(tr(online ? '已连接服务器 · 已加密' : '正在连接服务器…'), style: TextStyle(color: p.grey, fontSize: 12.5)),
          const Spacer(),
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: myId.isEmpty ? null : _copyId,
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 4),
              child: Row(children: [
                Icon(Icons.copy_rounded, size: 13, color: p.sub),
                const SizedBox(width: 3),
                Text(tr('复制'), style: TextStyle(color: p.sub, fontSize: 12)),
              ]),
            ),
          ),
        ]),
        const SizedBox(height: 10),
        Text(tr('本机 ID'), style: TextStyle(color: p.sub, fontSize: 12, letterSpacing: 0.3)),
        const SizedBox(height: 1),
        GestureDetector(
          onLongPress: myId.isEmpty ? null : _copyId,
          child: Text(myId.isEmpty ? '——' : fmtId(myId),
              style: TextStyle(fontSize: 28, fontWeight: FontWeight.w600, letterSpacing: 2, color: p.ink)),
        ),
        if (serverError.isNotEmpty)
          Padding(padding: const EdgeInsets.only(top: 8), child: Text(serverError, style: TextStyle(color: p.danger, fontSize: 13))),
      ]),
    );
  }

  Widget _connectCard() {
    final p = P.of(context);
    final canGo = _idCtl.text.trim().isNotEmpty && !connecting;
    return Container(
      margin: const EdgeInsets.only(top: 12),
      padding: const EdgeInsets.all(16),
      decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Text(tr('远控伙伴设备'), style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: p.ink)),
        const SizedBox(height: 4),
        Text(tr('通过其他设备的【设备 ID】及【设备验证码】启动远程控制'), style: TextStyle(fontSize: 12.5, color: p.sub, height: 1.5)),
        const SizedBox(height: 14),
        Text(tr('伙伴的设备 ID'), style: TextStyle(fontSize: 13, fontWeight: FontWeight.w500, color: p.grey)),
        const SizedBox(height: 8),
        TextField(
          controller: _idCtl,
          focusNode: _focus,
          keyboardType: TextInputType.number,
          textInputAction: TextInputAction.go,
          style: TextStyle(fontSize: 16, color: p.ink),
          cursorColor: p.blue,
          inputFormatters: [FilteringTextInputFormatter.allow(RegExp(r'[0-9 ]'))],
          decoration: InputDecoration(
            hintText: tr('请输入设备 ID'),
            hintStyle: TextStyle(fontSize: 16, color: p.sub2),
            filled: true,
            fillColor: p.field,
            isDense: true,
            contentPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 13),
            border: OutlineInputBorder(borderRadius: BorderRadius.circular(12), borderSide: BorderSide.none),
          ),
          onSubmitted: _connect,
          onTapOutside: (_) => _focus.unfocus(),
          onChanged: (_) => setState(() => connectError = null),
        ),
        const SizedBox(height: 12),
        SizedBox(
          height: 48,
          child: FilledButton(
            style: FilledButton.styleFrom(
              backgroundColor: p.blue,
              disabledBackgroundColor: p.blueDisabled,
              shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(12)),
              textStyle: const TextStyle(fontSize: 16, fontWeight: FontWeight.w600),
            ),
            onPressed: canGo ? () => _connect(_idCtl.text) : null,
            child: connecting
                ? const SizedBox(width: 20, height: 20, child: CircularProgressIndicator(strokeWidth: 2, color: Colors.white))
                : Text(tr('开始远控')),
          ),
        ),
        if (connectError != null)
          Padding(
            padding: const EdgeInsets.only(top: 8),
            child: Text(connectError!, textAlign: TextAlign.center, style: TextStyle(color: p.danger, fontSize: 13)),
          ),
        const SizedBox(height: 14),
        Row(mainAxisAlignment: MainAxisAlignment.center, children: [
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: _scrollToDevices,
            child: Padding(padding: const EdgeInsets.symmetric(vertical: 4), child: Text(tr('最近连接'), style: TextStyle(color: p.blue, fontSize: 14))),
          ),
          Container(width: 1, height: 13, margin: const EdgeInsets.symmetric(horizontal: 16), color: p.chevron),
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: _openFavorites,
            child: Padding(padding: const EdgeInsets.symmetric(vertical: 4), child: Text(tr('收藏设备'), style: TextStyle(color: p.blue, fontSize: 14))),
          ),
        ]),
      ]),
    );
  }

  Widget _devicesSection() {
    final p = P.of(context);
    final list = _sorted;
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Padding(
        padding: const EdgeInsets.fromLTRB(4, 18, 4, 8),
        child: Row(children: [
          Text(list.isEmpty ? tr('我的设备') : tf('我的设备（{0}）', [list.length]), style: TextStyle(fontSize: 13, color: p.sub)),
          const Spacer(),
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: _openAllDevices,
            child: Padding(padding: const EdgeInsets.symmetric(vertical: 2), child: Text(tr('全部 ›'), style: TextStyle(fontSize: 13.5, color: p.blue))),
          ),
        ]),
      ),
      Container(
        padding: const EdgeInsets.symmetric(horizontal: 14),
        decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
        child: list.isEmpty
            ? Padding(
                padding: const EdgeInsets.symmetric(vertical: 28),
                child: Center(child: Text(tr('连接过的电脑会出现在这里'), style: TextStyle(color: p.sub2))),
              )
            : Column(children: [
                for (var i = 0; i < list.length; i++) ...[
                  if (i > 0) Divider(height: 1, thickness: 1, color: p.hairline),
                  DeviceRow(
                    device: list[i],
                    onTap: () => _connect((list[i]['id'] ?? '').toString()),
                    onMore: () => showDeviceMenu(context, list[i], onChanged: _loadDevices),
                  ),
                ],
              ]),
      ),
    ]);
  }

  List<Map<String, dynamic>> get _sorted {
    final l = [...devices];
    l.sort((a, b) {
      final f = (b['favorite'] == true ? 1 : 0) - (a['favorite'] == true ? 1 : 0);
      if (f != 0) return f;
      return ((b['lastConnectedAt'] ?? 0) as num).compareTo((a['lastConnectedAt'] ?? 0) as num);
    });
    return l;
  }

  // ---------------------------------------------------------------- Tab 2：我的

  Widget _meTab(EdgeInsets pad) {
    final p = P.of(context);
    final online = st['online'] == true;
    final myId = (st['deviceId'] ?? '').toString();
    final name = (st['deviceName'] ?? '').toString();
    final unread = Notices.unread(notices);
    final favCount = devices.where((d) => d['favorite'] == true).length;
    final lang = languageLabel((st['language'] ?? '').toString(), (st['lang'] ?? 'zh-CN').toString());
    final theme = themeLabel(themeSetting());
    return ListView(
      keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
      padding: EdgeInsets.fromLTRB(16, pad.top + 6, 16, 110 + pad.bottom),
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(2, 2, 2, 4),
          child: Text(tr('我的'), style: TextStyle(fontSize: 30, fontWeight: FontWeight.bold, letterSpacing: -0.3, color: p.ink)),
        ),
        GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: _openSettings,
          child: Container(
            margin: const EdgeInsets.only(top: 12),
            padding: const EdgeInsets.all(16),
            decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
            child: Row(children: [
              Container(
                decoration: BoxDecoration(
                  borderRadius: BorderRadius.circular(14),
                  boxShadow: [BoxShadow(color: p.dark ? const Color(0x66000000) : const Color(0x2E101828), blurRadius: 10, offset: const Offset(0, 4))],
                ),
                clipBehavior: Clip.antiAlias,
                child: Image.asset('assets/app_icon.png', width: 56, height: 56, fit: BoxFit.cover),
              ),
              const SizedBox(width: 14),
              Expanded(
                child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                  Text(name.isNotEmpty ? name : tr('PP远程'),
                      maxLines: 2, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 18, fontWeight: FontWeight.w600, color: p.ink, height: 1.25)),
                  const SizedBox(height: 3),
                  Text('${tr('本机 ID')} ${myId.isEmpty ? '——' : fmtId(myId)} · ${tr(online ? '已连接服务器' : '正在连接服务器…')}',
                      maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 12.5, color: p.sub)),
                ]),
              ),
              const SizedBox(width: 6),
              Icon(Icons.chevron_right_rounded, size: 20, color: p.chevron),
            ]),
          ),
        ),
        const SizedBox(height: 16),
        _groupCard([
          _gRow(Icons.star_rounded, const Color(0xFFFF9F0A), tr('收藏设备'), value: tf('{0} 台', [favCount]), onTap: _openFavorites),
          _gRow(
            Icons.notifications_none_rounded,
            const Color(0xFF5856D6),
            tr('通知'),
            valueWidget: unread > 0
                ? Container(
                    constraints: const BoxConstraints(minWidth: 20),
                    height: 20,
                    padding: const EdgeInsets.symmetric(horizontal: 6),
                    alignment: Alignment.center,
                    decoration: BoxDecoration(color: p.danger, borderRadius: BorderRadius.circular(10)),
                    child: Text('$unread', style: const TextStyle(color: Colors.white, fontSize: 12, fontWeight: FontWeight.w600)),
                  )
                : null,
            onTap: _openNotices,
          ),
        ]),
        _groupCard([
          _gRow(Icons.tune_rounded, const Color(0xFF8E8E93), tr('设置'), onTap: _openSettings),
          _gRow(Icons.language_rounded, const Color(0xFF007AFF), tr('语言'), value: lang, onTap: _pickLanguage),
          _gRow(Icons.contrast_rounded, const Color(0xFF5E5CE6), tr('外观'), value: theme, onTap: _pickTheme),
          _gRow(Icons.download_rounded, const Color(0xFF32ADE6), tr('检查更新'), value: tr('已是最新'), onTap: _checkUpdate),
        ]),
        _groupCard([
          _gRow(Icons.chat_bubble_outline_rounded, const Color(0xFF34C759), tr('反馈问题'), onTap: _openFeedback),
          _gRow(Icons.info_outline_rounded, const Color(0xFF8E8E93), tr('关于 PP远程'), value: 'v$appVersion', onTap: _openAbout),
        ]),
        Padding(
          padding: const EdgeInsets.only(top: 18),
          child: Text(tr('PP远程 · 官网 prompt2app.cn'), textAlign: TextAlign.center, style: TextStyle(fontSize: 12, color: p.sub2)),
        ),
      ],
    );
  }

  Widget _groupCard(List<Widget> rows) {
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

  Widget _gRow(IconData icon, Color bg, String label, {String? value, Widget? valueWidget, required VoidCallback onTap}) {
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
          ?valueWidget,
          if (value != null) Text(value, style: TextStyle(fontSize: 14, color: p.sub)),
          const SizedBox(width: 4),
          Icon(Icons.chevron_right_rounded, size: 20, color: p.chevron),
        ]),
      ),
    );
  }

  // ---------------------------------------------------------------- 底部悬浮胶囊 tabBar（两个 Tab）

  Widget _tabBar() {
    final p = P.of(context);
    final unread = Notices.unread(notices);
    Widget item(int idx, String label, Widget icon) {
      final on = tab == idx;
      final color = on ? p.tabActive : p.tabInk;
      return GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: () => _switchTab(idx),
        child: Container(
          width: 98,
          height: 52,
          decoration: BoxDecoration(color: on ? p.tabPill : Colors.transparent, borderRadius: BorderRadius.circular(26)),
          child: Stack(alignment: Alignment.center, children: [
            Column(mainAxisAlignment: MainAxisAlignment.center, children: [
              IconTheme(data: IconThemeData(color: color), child: icon),
              const SizedBox(height: 2),
              Text(label, style: TextStyle(fontSize: 11.5, fontWeight: FontWeight.w500, color: color)),
            ]),
            if (idx == 1 && unread > 0)
              Positioned(
                top: 6,
                right: 22,
                child: Container(
                  width: 9,
                  height: 9,
                  decoration: BoxDecoration(color: p.danger, shape: BoxShape.circle, border: Border.all(color: p.dark ? const Color(0xFF1C1C1E) : Colors.white, width: 1.5)),
                ),
              ),
          ]),
        ),
      );
    }

    return Container(
      height: 64,
      padding: const EdgeInsets.all(6),
      decoration: BoxDecoration(
        color: p.tabBar,
        borderRadius: BorderRadius.circular(32),
        border: Border.all(color: p.tabBorder),
        boxShadow: [
          BoxShadow(color: p.dark ? const Color(0x66000000) : const Color(0x21101828), blurRadius: 28, offset: const Offset(0, 10)),
          BoxShadow(color: p.dark ? const Color(0x33000000) : const Color(0x0D101828), blurRadius: 6, offset: const Offset(0, 2)),
        ],
      ),
      child: Row(mainAxisSize: MainAxisSize.min, children: [
        item(0, tr('远程协助'), _RemoteTabIcon(size: 24, color: tab == 0 ? p.tabActive : p.tabInk)),
        item(1, tr('我的'), const Icon(Icons.person_outline_rounded, size: 24)),
      ]),
    );
  }
}

class _RemoteTabIcon extends StatelessWidget {
  final double size;
  final Color color;
  const _RemoteTabIcon({required this.size, required this.color});

  @override
  Widget build(BuildContext context) => CustomPaint(size: Size.square(size), painter: _RemoteTabPainter(color));
}

class _RemoteTabPainter extends CustomPainter {
  final Color color;
  _RemoteTabPainter(this.color);

  @override
  void paint(Canvas canvas, Size size) {
    final s = size.width / 24.0;
    final fill = Paint()..color = color..style = PaintingStyle.fill;
    final stroke = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1.9 * s
      ..strokeCap = StrokeCap.round;
    canvas.drawRRect(RRect.fromRectAndRadius(Rect.fromLTWH(4 * s, 4 * s, 7 * s, 7 * s), Radius.circular(2 * s)), fill);
    canvas.drawRRect(RRect.fromRectAndRadius(Rect.fromLTWH(13 * s, 13 * s, 7 * s, 7 * s), Radius.circular(2 * s)), fill);
    final p1 = Path()
      ..moveTo(15.5 * s, 4.5 * s)
      ..arcToPoint(Offset(19.5 * s, 8.5 * s), radius: Radius.circular(4.5 * s));
    final p2 = Path()
      ..moveTo(8.5 * s, 19.5 * s)
      ..arcToPoint(Offset(4.5 * s, 15.5 * s), radius: Radius.circular(4.5 * s));
    canvas.drawPath(p1, stroke);
    canvas.drawPath(p2, stroke);
  }

  @override
  bool shouldRepaint(_RemoteTabPainter old) => old.color != color;
}
