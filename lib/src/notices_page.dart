// 通知页（V0.2.1）：远程会话开始 / 结束记录，未读圆点 + 全部已读
import 'package:flutter/material.dart';

import 'app_ui.dart';
import 'l10n.dart';
import 'notices.dart';
import 'theme.dart';

class NoticesPage extends StatefulWidget {
  final String backLabel;
  const NoticesPage({super.key, this.backLabel = ''});

  @override
  State<NoticesPage> createState() => _NoticesPageState();
}

class _NoticesPageState extends State<NoticesPage> {
  List<AppNotice> _list = [];

  @override
  void initState() {
    super.initState();
    _list = Notices.load();
  }

  void _markAll() {
    Notices.markAllRead();
    setState(() => _list = Notices.load());
  }

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    final unread = Notices.unread(_list);
    final now = DateTime.now();
    final today = _list.where((n) => Notices.isSameDay(n.ts, now)).toList();
    final earlier = _list.where((n) => !Notices.isSameDay(n.ts, now)).toList();
    return Scaffold(
      backgroundColor: p.bg,
      body: Column(children: [
        LightNavBar(
          title: tr('通知'),
          backLabel: widget.backLabel,
          trailing: navAction(tr('全部已读'), _markAll, enabled: unread > 0),
        ),
        Expanded(
          child: _list.isEmpty
              ? const _EmptyNotices()
              : ListView(
                  padding: EdgeInsets.fromLTRB(16, 4, 16, 20 + MediaQuery.paddingOf(context).bottom),
                  children: [
                    if (today.isNotEmpty) ...[
                      _GroupLabel(tr('今天')),
                      _groupCard(today),
                    ],
                    if (earlier.isNotEmpty) ...[
                      _GroupLabel(today.isEmpty ? tr('通知') : tr('更早')),
                      _groupCard(earlier),
                    ],
                    Padding(
                      padding: const EdgeInsets.fromLTRB(4, 16, 4, 0),
                      child: Text(tr('会话开始 / 结束记录保存在本机，最多保留 50 条；点「全部已读」清掉未读标记。'),
                          style: TextStyle(fontSize: 12, color: p.sub2, height: 1.6)),
                    ),
                  ],
                ),
        ),
      ]),
    );
  }

  Widget _groupCard(List<AppNotice> items) {
    final p = P.of(context);
    return Container(
      margin: const EdgeInsets.only(top: 6),
      padding: const EdgeInsets.symmetric(horizontal: 14),
      decoration: BoxDecoration(color: p.card, borderRadius: BorderRadius.circular(16)),
      child: Column(children: [
        for (var i = 0; i < items.length; i++) ...[
          if (i > 0) Divider(height: 1, thickness: 1, color: p.hairline),
          _row(items[i]),
        ],
      ]),
    );
  }

  Widget _row(AppNotice n) {
    final p = P.of(context);
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 13),
      child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Container(
          width: 36,
          height: 36,
          decoration: BoxDecoration(color: p.noticeIconBg, borderRadius: BorderRadius.circular(10)),
          child: Icon(n.kind == 'ended' ? Icons.power_settings_new_rounded : Icons.monitor_outlined, size: 18, color: p.blue),
        ),
        const SizedBox(width: 12),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(noticeText(n), style: TextStyle(fontSize: 14.5, color: p.ink, height: 1.4)),
            const SizedBox(height: 4),
            Text(Notices.timeAgo(n.ts), style: TextStyle(fontSize: 12, color: p.sub2)),
          ]),
        ),
        if (!n.read)
          Container(
            width: 8,
            height: 8,
            margin: const EdgeInsets.only(left: 8, top: 6),
            decoration: BoxDecoration(color: p.blue, shape: BoxShape.circle),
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

class _EmptyNotices extends StatelessWidget {
  const _EmptyNotices();

  @override
  Widget build(BuildContext context) {
    final p = P.of(context);
    return Center(
      child: Padding(
        padding: const EdgeInsets.only(bottom: 60),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          Icon(Icons.notifications_none_rounded, size: 56, color: p.chevron),
          const SizedBox(height: 10),
          Text(tr('暂无通知'), style: TextStyle(fontSize: 15, color: p.sub)),
          const SizedBox(height: 4),
          Text(tr('远程会话开始 / 结束时会记录在这里'), style: TextStyle(fontSize: 12.5, color: p.sub2)),
        ]),
      ),
    );
  }
}
