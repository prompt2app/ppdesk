// 屏幕设置页（V0.2）：多显示屏管理 + 传输清晰度 + 画质
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'l10n.dart';

const _bg = Color(0xFF0B0B0D);
const _card = Color(0xFF2C2C2E);
const _blue = Color(0xFF0A84FF);

class ScreenSettingsPage extends StatefulWidget {
  final List<Map<String, dynamic>> displays;
  final dynamic currentDisplay;
  final String quality;
  final String clarity;
  final void Function(dynamic id) onSwitchDisplay;
  final ValueChanged<String> onQuality;
  final ValueChanged<String> onClarity;
  const ScreenSettingsPage({
    super.key,
    required this.displays,
    required this.currentDisplay,
    required this.quality,
    required this.clarity,
    required this.onSwitchDisplay,
    required this.onQuality,
    required this.onClarity,
  });

  @override
  State<ScreenSettingsPage> createState() => _ScreenSettingsPageState();
}

class _ScreenSettingsPageState extends State<ScreenSettingsPage> {
  late dynamic _current;
  late String _quality;
  late String _clarity;

  @override
  void initState() {
    super.initState();
    _current = widget.currentDisplay;
    _quality = widget.quality;
    _clarity = widget.clarity;
  }

  @override
  Widget build(BuildContext context) {
    return AnnotatedRegion<SystemUiOverlayStyle>(
      value: SystemUiOverlayStyle.light,
      child: Scaffold(
        backgroundColor: _bg,
        appBar: AppBar(
          backgroundColor: _bg,
          surfaceTintColor: Colors.transparent,
          centerTitle: true,
          iconTheme: const IconThemeData(color: Colors.white),
          title: Text(tr('屏幕'), style: const TextStyle(color: Colors.white, fontSize: 17, fontWeight: FontWeight.w600)),
        ),
        body: ListView(
          padding: const EdgeInsets.fromLTRB(16, 4, 16, 32),
          children: [
            _SecLabel(tr('多显示屏管理')),
            Container(
              decoration: BoxDecoration(color: const Color(0xFF1C1C1E), borderRadius: BorderRadius.circular(14)),
              child: widget.displays.isEmpty
                  ? Padding(
                      padding: const EdgeInsets.all(16),
                      child: Text(tr('对方未上报显示器列表，或只有单个显示器'), style: const TextStyle(color: Colors.white38, fontSize: 13)),
                    )
                  : Column(children: [
                      for (var i = 0; i < widget.displays.length; i++) ...[
                        if (i > 0) const Divider(height: 1, indent: 14, color: Color(0x14FFFFFF)),
                        _displayRow(i, widget.displays[i]),
                      ],
                    ]),
            ),
            _SecLabel(tr('画面')),
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 10),
              decoration: BoxDecoration(color: _card, borderRadius: BorderRadius.circular(14)),
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Padding(
                  padding: const EdgeInsets.fromLTRB(4, 2, 4, 6),
                  child: Text(tr('传输清晰度'), style: const TextStyle(color: Colors.white70, fontSize: 13)),
                ),
                _Seg(
                  items: [('auto', tr('自动')), ('orig', tr('原画')), ('1080', '1080p'), ('720', '720p')],
                  value: _clarity,
                  onChanged: (v) {
                    setState(() => _clarity = v);
                    widget.onClarity(v);
                  },
                ),
                const Padding(padding: EdgeInsets.symmetric(vertical: 10), child: Divider(height: 1, color: Color(0x14FFFFFF))),
                Padding(
                  padding: const EdgeInsets.fromLTRB(4, 2, 4, 6),
                  child: Text(tr('画质'), style: const TextStyle(color: Colors.white70, fontSize: 13)),
                ),
                _Seg(
                  items: [('smooth', tr('流畅')), ('balanced', tr('均衡')), ('hd', tr('高清'))],
                  value: _quality,
                  onChanged: (v) {
                    setState(() => _quality = v);
                    widget.onQuality(v);
                  },
                ),
              ]),
            ),
            Padding(
              padding: const EdgeInsets.fromLTRB(6, 12, 6, 0),
              child: Text(
                tr('传输清晰度只影响编码尺寸，不改变对方屏幕设置；修改对方分辨率、显示缩放在后续版本提供。'),
                style: const TextStyle(color: Colors.white38, fontSize: 11.5, height: 1.55),
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _displayRow(int i, Map<String, dynamic> d) {
    final id = d['id'];
    final on = id != null && id.toString() == _current.toString();
    final w = d['width'], h = d['height'];
    final sub = [
      if (d['primary'] == true) tr('主屏'),
      if (w is num && h is num) '${w.toInt()}×${h.toInt()}',
    ].join(' · ');
    return InkWell(
      onTap: () {
        if (!on) {
          setState(() => _current = id);
          widget.onSwitchDisplay(id);
        }
      },
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 13),
        child: Row(children: [
          Container(
            width: 22,
            height: 22,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: on ? _blue : Colors.transparent,
              border: Border.all(color: on ? _blue : Colors.white38, width: 1.5),
            ),
            child: on ? const Icon(Icons.circle, size: 8, color: Colors.white) : null,
          ),
          const SizedBox(width: 10),
          Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(tf('显示屏 {0}', [i + 1]), style: const TextStyle(color: Colors.white, fontSize: 15)),
            if (sub.isNotEmpty) Padding(padding: const EdgeInsets.only(top: 2), child: Text(sub, style: const TextStyle(color: Color(0xA6FFFFFF), fontSize: 11.5))),
          ]),
          const Spacer(),
          if (on)
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
              decoration: BoxDecoration(color: const Color(0xFF34C759).withValues(alpha: 0.2), borderRadius: BorderRadius.circular(5)),
              child: Text(tr('当前'), style: const TextStyle(color: Color(0xFF5EE07B), fontSize: 10.5)),
            ),
        ]),
      ),
    );
  }
}

class _SecLabel extends StatelessWidget {
  final String text;
  const _SecLabel(this.text);

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(4, 14, 4, 8),
        child: Text(text, style: const TextStyle(color: Colors.white54, fontSize: 13)),
      );
}

class _Seg extends StatelessWidget {
  final List<(String, String)> items;
  final String value;
  final ValueChanged<String> onChanged;
  const _Seg({required this.items, required this.value, required this.onChanged});

  @override
  Widget build(BuildContext context) => Container(
        padding: const EdgeInsets.all(3),
        decoration: BoxDecoration(color: const Color(0xFF1C1C1E), borderRadius: BorderRadius.circular(10)),
        child: Row(children: [
          for (final (v, t) in items)
            Expanded(
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: () => onChanged(v),
                child: Container(
                  height: 32,
                  alignment: Alignment.center,
                  decoration: BoxDecoration(
                    color: v == value ? _blue : Colors.transparent,
                    borderRadius: BorderRadius.circular(8),
                  ),
                  child: Text(t, style: TextStyle(color: v == value ? Colors.white : Colors.white70, fontSize: 13.5, fontWeight: v == value ? FontWeight.w600 : FontWeight.w400)),
                ),
              ),
            ),
        ]),
      );
}
