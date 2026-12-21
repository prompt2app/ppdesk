// 结束原因 → 标题、说明（照搬桌面 viewer.js reasonInfo；显示时按当前界面语言翻译）
import 'l10n.dart';

class ReasonInfo {
  final String title;
  final String detail;
  final bool retry;
  final bool normal;
  const ReasonInfo(this.title, this.detail, {this.retry = true, this.normal = false});
}

final _normalEnd = RegExp(r'^(peer-closed|host-closed|host-disconnected|closed)$');

bool isNormalEnd(String r) => _normalEnd.hasMatch(r);

ReasonInfo reasonInfo(String r, {String? extra, String hostPlatform = ''}) {
  final map = <String, List<Object>>{
    'offline': ['对方设备不在线', '请确认对方已打开PP远程，并且设备 ID 输入正确。'],
    'self': ['不能远程控制本机', '请输入远控伙伴的设备 ID。', false],
    'rate-limited': ['连接请求过于频繁', '请稍等一分钟后再试。'],
    'invalid': ['设备 ID 无效', '请检查伙伴的 9 位设备 ID。', false],
    'disabled': ['对方未开启远程协助', '请让对方在「开始协助」页打开「允许他人远程协助」开关。'],
    'rejected': ['对方拒绝了本次远程控制请求', '对方未在 30 秒内同意，或点击了拒绝。'],
    'locked': ['验证失败次数过多', '为保障安全，请 10 分钟后再试。'],
    'too-many': ['验证码错误次数过多', '本次连接已结束，请向对方确认验证码后重新连接。'],
    'ice-failed': ['无法建立连接', '已尝试所有连接方式，均未成功'],
    'ice-timeout': ['无法建立连接', '已尝试所有连接方式，均未成功'],
    'network-lost': ['网络连接已中断', '已等待 3 分钟仍未恢复连接'],
    'local-network-lost': ['本机网络中断，连接已断开', '已等待 3 分钟，本机仍无法连接服务器'],
    'peer-offline': ['对方网络中断或已离线', '对方电脑已 30 秒没有响应'],
    'peer-closed': ['对方已结束远程控制', ''],
    'host-closed': ['对方已结束远程控制', ''],
    'capture-failed': hostPlatform == 'win'
        ? ['对方电脑没有可显示的桌面', '对方电脑是通过远程桌面（RDP）登录的，远程桌面断开后 Windows 会停止输出画面。\n请对方重新打开远程桌面；以后断开时，改用 PP远程 托盘菜单里的「断开远程桌面（保持可被远控）」。']
        : hostPlatform == 'mac'
            ? ['对方无法共享屏幕', '对方 Mac 尚未给 PP远程 授予「屏幕录制」权限。']
            : ['对方无法共享屏幕', 'Mac 需要授予「屏幕录制」权限；Windows 通过远程桌面登录时，断开或最小化远程桌面窗口后也无法抓屏。'],
    'capture-ended': ['对方屏幕共享已停止', ''],
    'host-error': ['对方会话启动失败', '请稍后重新连接。'],
    'timeout': ['连接超时', '服务器长时间没有响应，请检查网络后重试。'],
    'verify-timeout': ['验证超时', '对方长时间没有响应。'],
    'no-offer': ['对方没有响应', '验证已通过，但对方没有发送画面。'],
    'session-missing': ['会话已结束', '请回到主界面重新发起连接。', false],
    'kicked': ['本机已在其他地方登录', ''],
    'server-offline': ['未连接到服务器', '本机与信令服务器的连接已断开，请检查网络或服务器地址。'],
    'insecure': ['连接存在安全风险，已中止', '对方的身份或加密指纹校验失败，可能有人在中间拦截或篡改连接。\n请确认网络和信令服务器可信后再试。'],
    'host-disabled': ['对方已关闭远程协助', '对方关闭了「允许他人远程协助」，本次远程控制已结束。'],
    'too-many-sessions': ['同时控制的设备过多', '请先断开一些正在进行的远程控制后再试。'],
    'relay-full': ['免费服务器使用人数已满', '双方网络无法直接连通，需要经服务器中转，而官方免费服务器的中转名额已满，请稍后再试。\n也可以自己搭建服务器（免费开源，一条命令部署），搭好后在「设置 → 信令服务器地址」里填入自己的地址。'],
    'server-full': ['免费服务器使用人数已满', '官方免费服务器同时使用的人数已达上限，请稍后再试。\n也可以自己搭建服务器（免费开源，一条命令部署），搭好后在「设置 → 信令服务器地址」里填入自己的地址。'],
    'busy': ['对方正忙', '对方同时被远程控制的会话已达上限，请稍后再试。'],
    'host-disconnected': ['对方已结束远程控制', '对方在悬浮条上点击了「断开」。'],
    'host-crashed': ['对方会话异常退出', '请重新连接。'],
    'closed': ['对方已结束远程控制', ''],
  };
  var hit = map[r];
  if (hit == null) {
    if (RegExp(r'user|disconnect|closed|hangup|bye', caseSensitive: false).hasMatch(r)) {
      hit = ['对方已结束远程控制', ''];
    } else {
      hit = ['连接已断开', r.isNotEmpty ? tf('原因：{0}', [r]) : ''];
    }
  }
  return ReasonInfo(
    tr(hit[0] as String),
    (extra != null && extra.isNotEmpty) ? extra : tr(hit[1] as String),
    retry: hit.length < 3 || hit[2] != false,
    normal: isNormalEnd(r),
  );
}
