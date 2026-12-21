// 收藏设备页 + 全部设备页（V0.2.1；V0.2.2 支持深浅主题 / 国际化）
import 'package:flutter/material.dart';

import 'app_ui.dart';
import 'bus.dart';
import 'l10n.dart';
import 'rust/api/app.dart' as api;
import 'theme.dart';
import 'viewer_page.dart' show fmtId;

Future<List<Map<String, dynamic>>> _fetchDevices() async {
  final r = tryJson(await api.getDevices());
  if (r is! List) return [];
  return r.whereType<Map>().map((e) => Map<String, dynamic>.from(e)).toList();
}

// ---------------------------------------------------------------- 收藏设备

class FavoritesPage extends StatefulWidget {
  final String backLabel;
  final ValueChanged<String> onConnect;
  const FavoritesPage({super.key, this.backLabel = '', required this.onConnect});

  @override
  State<FavoritesPage> createState() => _FavoritesPageState();
}

class _FavoritesPageState extends State<FavoritesPage> {
  List<Map<String, dynamic>> _all = [];
  bool _loading = true;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    final list = await _fetchDevices();
    if (!mounted) return;
    setState(() {
      _loading = false;
      _all = list;
    });
  }

  List<Map<String, dynamic>> get _favs {
    final l = _all.where((d) => d['favorite'] == true).toList();
    l.sort((a, b) => ((b['lastConnectedAt'] ?? 0) as num).compareTo((a['lastConnectedAt'] ?? 0) as num));
    return l;
  }

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final favs = _favs;
    return Scaffold(
      backgroundColor: p.bg,
      body: Column(children: [
        LightNavBar(title: tr('收藏设备'), backLabel: widget.backLabel),
        Expanded(
          child: _loading
              ? Center(child: CircularProgressIndicator(strokeWidth: 2.5, color: p.blue))
              : favs.isEmpty
                  ? _empty()
                  : RefreshIndicator(
                      onRefresh: _load,
                      child: ListView(
                        padding: EdgeInsets.fromLTRB(16, 4, 16, 20 + MediaQuery.paddingOf(context).bottom),
                        children: [
                          Padding(
                            padding: const EdgeInsets.fromLTRB(4, 10, 4, 0),
                            child: Text(tf('已收藏 {0} 台 · 收藏的设备置顶显示在「我的设备」', [favs.length]), style: TextStyle(fontSize: 12.5, color: p.sub)),
                          ),
                          for (final d in favs) _favCard(d),
                          Padding(
                            padding: const EdgeInsets.fromLTRB(4, 16, 4, 0),
                            child: Text(tr('在「远程协助」设备列表点设备右侧「⋯」可收藏 / 取消收藏。'), style: TextStyle(fontSize: 12, color: p.sub2, height: 1.6)),
                          ),
                        ],
                      ),
                    ),
        ),
      ]),
    );
  }

  Widget _favCard(Map<String, dynamic> d) {
    final p = P.of(context);
    final id = (d['id'] ?? '').toString();
    final online = d['online'] == true;
    final sub = '${fmtId(id)} · ${platformName((d['platform'] ?? '').toString())}';
    return Container(
      margin: const EdgeInsets.only(top: 10),
      padding: const EdgeInsets.fromLTRB(14, 12, 12, 12),
      decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
      child: Row(children: [
        DeviceIconTile(platform: (d['platform'] ?? '').toString(), online: online, size: 44, iconSize: 21),
        const SizedBox(width: 12),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(deviceTitle(d), maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600, color: p.ink)),
            const SizedBox(height: 2),
            Text(sub, style: TextStyle(fontSize: 12, color: p.sub)),
          ]),
        ),
        GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: () async {
            try {
              api.setFavorite(id: id, fav: false);
            } catch (_) {}
            await _load();
          },
          child: const Padding(padding: EdgeInsets.all(4), child: Icon(Icons.star_rounded, size: 22, color: Color(0xFFFFB300))),
        ),
        const SizedBox(width: 4),
        GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: online ? () => widget.onConnect(id) : null,
          child: Container(
            height: 32,
            padding: const EdgeInsets.symmetric(horizontal: 14),
            alignment: Alignment.center,
            decoration: BoxDecoration(color: online ? p.blue : p.disabledBg, borderRadius: BorderRadius.circular(16)),
            child: Text(tr('连接'),
                style: TextStyle(color: online ? Colors.white : p.disabledFg, fontSize: 13.5, fontWeight: FontWeight.w600)),
          ),
        ),
      ]),
    );
  }

  Widget _empty() {
    final p = P.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(32, 0, 32, 60),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          const Icon(Icons.star_rounded, size: 76, color: Color(0xFFFFB300)),
          const SizedBox(height: 10),
          Text(tr('还没有收藏设备'), style: TextStyle(fontSize: 17, fontWeight: FontWeight.w600, color: p.ink)),
          const SizedBox(height: 6),
          Text(tr('在「我的设备」中点设备右侧「⋯」可收藏，\n常用设备会出现在这里'),
              textAlign: TextAlign.center, style: TextStyle(fontSize: 13, color: p.sub, height: 1.5)),
          const SizedBox(height: 18),
          FilledButton(
            style: FilledButton.styleFrom(
              backgroundColor: p.blue,
              shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(20)),
              padding: const EdgeInsets.symmetric(horizontal: 22, vertical: 12),
            ),
            onPressed: () => Navigator.of(context).maybePop(),
            child: Text(tr('查看我的设备'), style: const TextStyle(fontSize: 14.5, fontWeight: FontWeight.w600)),
          ),
        ]),
      ),
    );
  }
}

// ---------------------------------------------------------------- 全部设备

class AllDevicesPage extends StatefulWidget {
  final String backLabel;
  final ValueChanged<String> onConnect;
  const AllDevicesPage({super.key, this.backLabel = '', required this.onConnect});

  @override
  State<AllDevicesPage> createState() => _AllDevicesPageState();
}

class _AllDevicesPageState extends State<AllDevicesPage> {
  List<Map<String, dynamic>> _all = [];
  bool _loading = true;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    final list = await _fetchDevices();
    if (!mounted) return;
    setState(() {
      _loading = false;
      _all = list;
    });
  }

  List<Map<String, dynamic>> get _sorted {
    final l = [..._all];
    l.sort((a, b) {
      final f = (b['favorite'] == true ? 1 : 0) - (a['favorite'] == true ? 1 : 0);
      if (f != 0) return f;
      return ((b['lastConnectedAt'] ?? 0) as num).compareTo((a['lastConnectedAt'] ?? 0) as num);
    });
    return l;
  }

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final list = _sorted;
    return Scaffold(
      backgroundColor: p.bg,
      body: Column(children: [
        LightNavBar(title: tr('全部设备'), backLabel: widget.backLabel),
        Expanded(
          child: _loading
              ? Center(child: CircularProgressIndicator(strokeWidth: 2.5, color: p.blue))
              : RefreshIndicator(
                  onRefresh: _load,
                  child: ListView(
                    padding: EdgeInsets.fromLTRB(16, 4, 16, 20 + MediaQuery.paddingOf(context).bottom),
                    children: [
                      Padding(
                        padding: const EdgeInsets.fromLTRB(4, 10, 4, 6),
                        child: Text(tf('共 {0} 台 · 收藏置顶，其余按最近连接排序', [list.length]), style: TextStyle(fontSize: 12.5, color: p.sub)),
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
                                    onTap: () => widget.onConnect((list[i]['id'] ?? '').toString()),
                                    onMore: () => showDeviceMenu(context, list[i], onChanged: _load),
                                  ),
                                ],
                              ]),
                      ),
                    ],
                  ),
                ),
        ),
      ]),
    );
  }
}
