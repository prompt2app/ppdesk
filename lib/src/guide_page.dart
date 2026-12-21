// 操控指南（V0.2）
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'l10n.dart';

const _bg = Color(0xFF0B0B0D);
const _card = Color(0xFF1C1C1E);
const _card2 = Color(0xFF2C2C2E);
const _blue = Color(0xFF0A84FF);

class GuidePage extends StatelessWidget {
  const GuidePage({super.key});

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
          title: Text(tr('操控指南'), style: const TextStyle(color: Colors.white, fontSize: 17, fontWeight: FontWeight.w600)),
        ),
        body: ListView(
          padding: const EdgeInsets.fromLTRB(16, 4, 16, 32),
          children: [
            _SecLabel(tr('鼠标模式手势操作')),
            Row(children: [
              Expanded(child: _GestureCard(icon: Icons.pan_tool_alt_outlined, title: tr('按下拖动'))),
              const SizedBox(width: 10),
              Expanded(child: _GestureCard(icon: Icons.pinch_outlined, title: tr('双指放大'))),
              const SizedBox(width: 10),
              Expanded(child: _GestureCard(icon: Icons.swap_vert, title: tr('双指滚动'))),
            ]),
            _GuideItem(
              icon: Icons.touch_app_outlined,
              title: tr('轻点与长按'),
              sub: tr('单指轻点 = 左键；双指轻点 = 右键；长按不动再移动 = 按下拖动'),
            ),
            _GuideItem(
              icon: Icons.ads_click,
              title: tr('屏幕触控模式'),
              sub: tr('点哪里就点击哪里，拖动即拖拽，双指轻点发送右键'),
            ),
            _GuideItem(
              icon: Icons.keyboard_alt_outlined,
              title: tr('电脑键盘与组合键'),
              sub: tr('点【键盘】打开完整电脑键盘，支持组合键模式与 F1–F12'),
            ),
            _GuideItem(
              icon: Icons.mouse_outlined,
              title: tr('悬浮鼠标按键'),
              sub: tr('在【操作】里打开「显示鼠标按键」：底部左键/右键，右侧滚轮轨道与按住拖动'),
            ),
            const SizedBox(height: 16),
            SizedBox(
              height: 46,
              child: FilledButton(
                style: FilledButton.styleFrom(backgroundColor: _blue, shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(12))),
                onPressed: () => Navigator.of(context).pop(),
                child: Text(tr('知道了'), style: const TextStyle(fontSize: 15, fontWeight: FontWeight.w600)),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _SecLabel extends StatelessWidget {
  final String text;
  const _SecLabel(this.text);

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(4, 8, 4, 8),
        child: Text(text, style: const TextStyle(color: Colors.white54, fontSize: 13)),
      );
}

class _GestureCard extends StatelessWidget {
  final IconData icon;
  final String title;
  const _GestureCard({required this.icon, required this.title});

  @override
  Widget build(BuildContext context) => Container(
        height: 140,
        decoration: BoxDecoration(color: _card, borderRadius: BorderRadius.circular(16)),
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Container(
              width: 56,
              height: 56,
              decoration: BoxDecoration(color: _card2, shape: BoxShape.circle),
              child: Icon(icon, color: _blue, size: 28),
            ),
            const SizedBox(height: 12),
            Text(title, style: const TextStyle(color: Colors.white, fontSize: 13)),
          ],
        ),
      );
}

class _GuideItem extends StatelessWidget {
  final IconData icon;
  final String title;
  final String sub;
  const _GuideItem({required this.icon, required this.title, required this.sub});

  @override
  Widget build(BuildContext context) => Container(
        margin: const EdgeInsets.only(top: 12),
        padding: const EdgeInsets.all(14),
        decoration: BoxDecoration(color: _card, borderRadius: BorderRadius.circular(16)),
        child: Row(children: [
          Container(
            width: 42,
            height: 42,
            decoration: BoxDecoration(color: _card2, borderRadius: BorderRadius.circular(12)),
            child: Icon(icon, color: Colors.white, size: 22),
          ),
          const SizedBox(width: 12),
          Expanded(
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Text(title, style: const TextStyle(color: Colors.white, fontSize: 15, fontWeight: FontWeight.w600)),
              const SizedBox(height: 3),
              Text(sub, style: const TextStyle(color: Colors.white54, fontSize: 12.5, height: 1.4)),
            ]),
          ),
        ]),
      );
}
