// 本机通知（V0.2.1）：远程会话开始 / 结束记录，存在 Prefs（prefs.json）里，最多 50 条，不上传
import 'l10n.dart';
import 'prefs.dart';

class AppNotice {
  final int ts;
  final String kind; // connected | ended
  final String name;
  final String id;
  final String dur; // ended：时长，形如 00:00:51
  bool read;

  AppNotice({required this.ts, required this.kind, required this.name, required this.id, this.dur = '', this.read = false});

  Map<String, dynamic> toJson() => {'ts': ts, 'kind': kind, 'name': name, 'id': id, 'dur': dur, 'read': read};

  static AppNotice? fromJson(dynamic v) {
    if (v is! Map) return null;
    final ts = v['ts'];
    final kind = v['kind'];
    if (ts is! num || kind is! String) return null;
    return AppNotice(
      ts: ts.toInt(),
      kind: kind,
      name: (v['name'] ?? '').toString(),
      id: (v['id'] ?? '').toString(),
      dur: (v['dur'] ?? '').toString(),
      read: v['read'] == true,
    );
  }
}

class Notices {
  static const _key = 'notices';
  static const max = 50;

  static List<AppNotice> load() {
    final raw = Prefs.get<List<dynamic>>(_key, const []);
    return raw.map(AppNotice.fromJson).whereType<AppNotice>().toList();
  }

  static void _save(List<AppNotice> l) {
    Prefs.set(_key, l.take(max).map((e) => e.toJson()).toList());
  }

  /// 新增一条未读通知（排在最前）
  static void add({required String kind, required String name, required String id, String dur = ''}) {
    final l = load();
    l.insert(0, AppNotice(ts: DateTime.now().millisecondsSinceEpoch, kind: kind, name: name, id: id, dur: dur));
    _save(l);
  }

  static void markAllRead() {
    final l = load();
    var changed = false;
    for (final n in l) {
      if (!n.read) {
        n.read = true;
        changed = true;
      }
    }
    if (changed) _save(l);
  }

  static int unread(List<AppNotice> l) => l.where((n) => !n.read).length;

  /// 时长 → 00:00:51
  static String clock(Duration d) {
    String two(int v) => v.toString().padLeft(2, '0');
    return '${two(d.inHours)}:${two(d.inMinutes % 60)}:${two(d.inSeconds % 60)}';
  }

  static bool isSameDay(int ts, DateTime now) {
    final t = DateTime.fromMillisecondsSinceEpoch(ts);
    return t.year == now.year && t.month == now.month && t.day == now.day;
  }

  static String timeAgo(int ts, {DateTime? now}) {
    final n = now ?? DateTime.now();
    final t = DateTime.fromMillisecondsSinceEpoch(ts);
    final diff = n.difference(t);
    if (diff.inSeconds < 60) return tr('刚刚');
    if (diff.inMinutes < 60) return tf('{0} 分钟前', [diff.inMinutes]);
    if (isSameDay(ts, n)) return tf('{0} 小时前', [diff.inHours]);
    if (isEn) return t.year == n.year ? '${t.month}/${t.day}' : '${t.year}/${t.month}/${t.day}';
    return t.year == n.year ? '${t.month}月${t.day}日' : '${t.year}年${t.month}月${t.day}日';
  }
}
