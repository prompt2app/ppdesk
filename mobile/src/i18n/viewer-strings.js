// SPDX-License-Identifier: AGPL-3.0-only
// 共享的远程画面页（桌面端 viewer.html / viewer.js，界面文字为中文）在手机上的翻译表：中文原文 → 英 / 日。
// 只收手机上能看到的文字（连接 / 验证 / 断开面板、提示条、组合键）；桌面端工具栏在手机上是隐藏的。
// 桌面端改了文案而这里没跟上时，界面会显示中文原文，不影响功能。
'use strict';

// [中文, English, 日本語]
const EXACT = [
  // 连接面板
  ['正在连接', 'Connecting to', '接続中'],
  ['正在通过服务器联系对方设备', 'Reaching the device through the server', 'サーバー経由で相手に接続しています'],
  ['取消', 'Cancel', 'キャンセル'],
  ['远程设备', 'Remote device', 'リモートデバイス'],
  ['请输入对方提供的验证码', 'Enter the code from your partner', '相手から伝えられた確認コードを入力'],
  ['8 位验证码', '8-character code', '8 桁のコード'],
  ['临时验证码不区分大小写；也可以输入对方的固定密码（固定密码区分大小写）',
    'The one-time code is not case-sensitive. You can also enter the fixed password (case-sensitive).',
    '一時コードは大文字・小文字を区別しません。固定パスワード（大文字・小文字を区別）も入力できます。'],
  ['连接', 'Connect', '接続'],
  ['验证中…', 'Verifying…', '確認中…'],
  ['验证通过，正在等待对方画面…', 'Verified. Waiting for the screen…', '確認しました。画面を待っています…'],
  ['正在建立点对点连接', 'Setting up a peer-to-peer connection', 'P2P 接続を確立しています'],
  ['已连接，正在接收画面…', 'Connected. Receiving the screen…', '接続しました。画面を受信中…'],
  ['连接已断开', 'Disconnected', '切断されました'],
  ['关闭窗口', 'Back', '戻る'],
  ['重新连接', 'Reconnect', '再接続'],
  ['请输入 8 位验证码', 'Enter the 8-character code', '8 桁のコードを入力してください'],
  ['验证码错误，请重新输入', 'Wrong code, please try again', 'コードが違います。もう一度入力してください'],
  ['连接中断后对方的临时验证码可能已更新，请向对方确认新的验证码',
    'The connection dropped and the one-time code may have changed. Ask your partner for the new code.',
    '接続が切れた間に一時コードが更新された可能性があります。相手に新しいコードを確認してください。'],
  ['验证码已提交，正在等待对方确认…', 'Code sent. Waiting for confirmation…', 'コードを送信しました。確認を待っています…'],
  ['网络不稳定，正在尝试恢复连接…', 'Unstable network, trying to recover…', 'ネットワークが不安定です。復旧を試みています…'],
  // 断开原因
  ['对方设备不在线', 'The device is offline', '相手のデバイスはオフラインです'],
  ['请确认对方已打开PP远程，并且设备 ID 输入正确。', 'Make sure PPDesk is running on the other computer and the ID is correct.', '相手が PPリモート を起動していて、ID が正しいことを確認してください。'],
  ['不能远程控制本机', 'You cannot control this device itself', 'この端末自身は操作できません'],
  ['请输入远控伙伴的设备 ID。', "Enter your partner's device ID.", '相手のデバイス ID を入力してください。'],
  ['连接请求过于频繁', 'Too many connection attempts', '接続要求が多すぎます'],
  ['请稍等一分钟后再试。', 'Please wait a minute and try again.', '1 分ほど待ってから再試行してください。'],
  ['设备 ID 无效', 'Invalid device ID', 'デバイス ID が無効です'],
  ['请检查伙伴的 9 位设备 ID。', "Check your partner's 9-digit ID.", '相手の 9 桁の ID を確認してください。'],
  ['对方未开启远程协助', 'Remote assistance is turned off on the other side', '相手がリモートアシスタンスをオフにしています'],
  ['请让对方在「开始协助」页打开「允许他人远程协助」开关。', 'Ask your partner to turn on "Allow remote assistance".', '相手に「リモートアシスタンスを許可」をオンにしてもらってください。'],
  ['对方拒绝了本次远程控制请求', 'Your partner declined the request', '相手がリクエストを拒否しました'],
  ['免费服务器使用人数已满', 'The free server is full', '無料サーバーが満員です'],
  ['官方免费服务器同时使用的人数已达上限，请稍后再试。\n也可以自己搭建服务器（免费开源，一条命令部署），搭好后在主界面「设置 → 信令服务器地址」里填入自己的地址。',
    'The official free server has reached its limit of simultaneous users. Please try again later.\nYou can also run your own server (free and open source, one command to deploy), then enter its address under Settings → Signaling server.',
    '公式の無料サーバーは同時利用者数の上限に達しました。しばらくしてからもう一度お試しください。\n自分でサーバーを立てることもできます（無料・オープンソース、コマンド 1 行で構築）。構築後、「設定 → シグナリングサーバー」にアドレスを入力してください。'],
  ['自建教程', 'How to self-host', '構築方法'],
  ['记住密码（下次自动连接）', 'Remember password (connect automatically next time)', 'パスワードを保存（次回は自動接続）'],
  ['只保存对方的固定密码（系统加密），临时验证码每次会变，不保存。可在设备列表「更多」里清除',
    'Only the fixed password is saved (encrypted by the system); one-time codes change every time and are not saved. You can clear it from “More” in the device list.',
    '保存されるのは相手の固定パスワードだけです（システムで暗号化）。一時コードは毎回変わるため保存しません。デバイス一覧の「その他」から削除できます。'],
  ['对方未在 30 秒内同意，或点击了拒绝。', 'It was not accepted within 30 seconds, or was declined.', '30 秒以内に承認されなかったか、拒否されました。'],
  ['验证失败次数过多', 'Too many failed attempts', '確認の失敗が多すぎます'],
  ['为保障安全，请 10 分钟后再试。', 'For security, try again in 10 minutes.', '安全のため、10 分後に再試行してください。'],
  ['验证码错误次数过多', 'Too many wrong codes', 'コードの誤りが多すぎます'],
  ['本次连接已结束，请向对方确认验证码后重新连接。', 'This attempt has ended. Check the code with your partner and reconnect.', 'この接続は終了しました。相手にコードを確認して再接続してください。'],
  ['无法建立点对点连接', 'Could not establish a peer-to-peer connection', 'P2P 接続を確立できませんでした'],
  ['无法建立点对点连接，可能需要配置 TURN 服务器。', 'Could not connect directly; a TURN server may be needed.', '直接接続できませんでした。TURN サーバーが必要な可能性があります。'],
  ['无法建立点对点连接，可能需要配置 TURN 服务器。\n双方网络可能都处于严格的 NAT / 防火墙之后。',
    'Could not connect directly; a TURN server may be needed.\nBoth networks may be behind strict NAT or firewalls.',
    '直接接続できませんでした。TURN サーバーが必要な可能性があります。\n双方が厳しい NAT / ファイアウォールの内側にある可能性があります。'],
  ['网络连接已中断', 'Network connection lost', 'ネットワーク接続が切れました'],
  ['与对方的连接已断开，请检查网络后重新连接。', 'The connection was lost. Check your network and reconnect.', '接続が切れました。ネットワークを確認して再接続してください。'],
  ['对方已离线', 'The device went offline', '相手がオフラインになりました'],
  ['对方设备与服务器的连接已断开。', 'The device lost its connection to the server.', '相手のデバイスとサーバーの接続が切れました。'],
  ['对方已结束远程控制', 'Remote control ended', '遠隔操作が終了しました'],
  ['对方无法共享屏幕', 'The other computer cannot share its screen', '相手は画面を共有できません'],
  ['Mac 需要授予「屏幕录制」权限；Windows 通过远程桌面登录时，断开或最小化远程桌面窗口后也无法抓屏。',
    'On a Mac, grant Screen Recording permission. On Windows signed in via Remote Desktop, the screen cannot be captured once that window is closed or minimized.',
    'Mac では「画面収録」の許可が必要です。リモートデスクトップでログインした Windows では、その画面を閉じるか最小化すると取り込めません。'],
  ['对方 Mac 尚未给 PP远程 授予「屏幕录制」权限。', 'The Mac has not granted Screen Recording permission to PPDesk.', '相手の Mac が PPリモート に「画面収録」を許可していません。'],
  ['对方电脑没有可显示的桌面', 'The other computer has no desktop to show', '相手のパソコンに表示できるデスクトップがありません'],
  ['对方电脑是通过远程桌面（RDP）登录的，远程桌面断开后 Windows 会停止输出画面。\n请对方重新打开远程桌面；以后断开时，改用 PP远程 托盘菜单里的「断开远程桌面（保持可被远控）」。',
    'The other computer is signed in through Remote Desktop (RDP), and Windows stops drawing the screen once Remote Desktop disconnects.\nAsk your partner to reopen Remote Desktop, and next time disconnect with "Disconnect Remote Desktop (stay controllable)" in the PPDesk tray menu.',
    '相手のパソコンはリモートデスクトップ（RDP）でログインしているため、リモートデスクトップを切断すると Windows は画面を出力しなくなります。\n相手にリモートデスクトップを開き直してもらい、今後は PPリモート のトレイメニューの「リモートデスクトップを切断（遠隔操作を維持）」で切断してください。'],
  ['对方屏幕共享已停止', 'Screen sharing stopped', '画面共有が停止しました'],
  ['对方会话启动失败', 'The session failed to start on the other side', '相手側でセッションを開始できませんでした'],
  ['请稍后重新连接。', 'Please reconnect later.', 'しばらくしてから再接続してください。'],
  ['连接超时', 'Connection timed out', '接続がタイムアウトしました'],
  ['服务器长时间没有响应，请检查网络后重试。', 'The server did not respond. Check your network and try again.', 'サーバーから応答がありません。ネットワークを確認して再試行してください。'],
  ['验证超时', 'Verification timed out', '確認がタイムアウトしました'],
  ['对方长时间没有响应。', 'The other side did not respond.', '相手から応答がありません。'],
  ['对方没有响应', 'No response', '応答がありません'],
  ['验证已通过，但对方没有发送画面。', 'Verified, but no screen was sent.', '確認は完了しましたが、画面が送られてきませんでした。'],
  ['会话已结束', 'Session ended', 'セッションは終了しました'],
  ['请回到主界面重新发起连接。', 'Go back and connect again.', 'ホームに戻って接続し直してください。'],
  ['本机已在其他地方登录', 'This device signed in elsewhere', 'この端末は別の場所でログインしました'],
  ['未连接到服务器', 'Not connected to the server', 'サーバーに接続していません'],
  ['本机与信令服务器的连接已断开，请检查网络或服务器地址。', 'Lost the connection to the signaling server. Check your network or server address.', 'シグナリングサーバーとの接続が切れました。ネットワークまたはサーバーアドレスを確認してください。'],
  ['连接存在安全风险，已中止', 'Connection stopped: security risk', 'セキュリティ上の危険があるため接続を中止しました'],
  ['对方的身份或加密指纹校验失败，可能有人在中间拦截或篡改连接。\n请确认网络和信令服务器可信后再试。',
    'The identity or encryption fingerprint check failed; someone may be intercepting the connection.\nMake sure the network and signaling server are trustworthy, then try again.',
    '相手の身元または暗号化フィンガープリントの確認に失敗しました。通信が傍受・改ざんされている可能性があります。\nネットワークとシグナリングサーバーが信頼できることを確認してから再試行してください。'],
  ['对方已关闭远程协助', 'Remote assistance was turned off', '相手がリモートアシスタンスをオフにしました'],
  ['对方关闭了「允许他人远程协助」，本次远程控制已结束。', 'Your partner turned off "Allow remote assistance", so this session ended.', '相手が「リモートアシスタンスを許可」をオフにしたため、遠隔操作は終了しました。'],
  ['同时控制的设备过多', 'Controlling too many devices', '同時に操作しているデバイスが多すぎます'],
  ['请先断开一些正在进行的远程控制后再试。', 'End some active sessions and try again.', 'ほかの遠隔操作を終了してから再試行してください。'],
  ['对方正忙', 'The device is busy', '相手は取り込み中です'],
  ['对方同时被远程控制的会话已达上限，请稍后再试。', 'The device has reached its session limit. Try again later.', '相手の同時接続数が上限に達しています。しばらくしてから再試行してください。'],
  ['对方在悬浮条上点击了「断开」。', 'Your partner clicked "Disconnect".', '相手が「切断」をクリックしました。'],
  ['对方会话异常退出', 'The session on the other side crashed', '相手側のセッションが異常終了しました'],
  ['请重新连接。', 'Please reconnect.', '再接続してください。'],
  // 连接状态
  ['直连', 'Direct', '直接接続'],
  ['中转', 'Relay', '中継'],
  // 提示
  ['正在切换显示器…', 'Switching display…', 'ディスプレイを切り替えています…'],
  ['剪贴板同步已开启', 'Clipboard sync on', 'クリップボード同期をオンにしました'],
  ['剪贴板同步已关闭', 'Clipboard sync off', 'クリップボード同期をオフにしました'],
  ['画面已平静，已恢复清晰度', 'Screen settled, resolution restored', '画面が落ち着いたので解像度を戻しました'],
  ['画面变化太快，已临时降低清晰度，停下后自动恢复', 'Screen changing too fast, resolution lowered for now. It recovers when you stop',
    '画面の変化が速いため一時的に解像度を下げました。止まると自動で戻ります'],
  // 组合键（桌面端快捷键菜单）
  ['Win 键（开始菜单）', 'Win key (Start menu)', 'Win キー（スタートメニュー）'],
  ['Win + D 显示桌面', 'Win + D Show desktop', 'Win + D デスクトップを表示'],
  ['Win + E 文件资源管理器', 'Win + E File Explorer', 'Win + E エクスプローラー'],
  ['Win + L 锁定电脑', 'Win + L Lock', 'Win + L ロック'],
  ['Win + R 运行', 'Win + R Run', 'Win + R ファイル名を指定して実行'],
  ['Alt + Tab 切换窗口', 'Alt + Tab Switch windows', 'Alt + Tab ウィンドウ切り替え'],
  ['Alt + F4 关闭窗口', 'Alt + F4 Close window', 'Alt + F4 ウィンドウを閉じる'],
  ['Ctrl + Shift + Esc 任务管理器', 'Ctrl + Shift + Esc Task Manager', 'Ctrl + Shift + Esc タスクマネージャー'],
  ['PrintScreen 截屏', 'PrintScreen Screenshot', 'PrintScreen スクリーンショット'],
  ['Cmd 键', 'Cmd key', 'Cmd キー'],
  ['Cmd + Space 聚焦搜索', 'Cmd + Space Spotlight', 'Cmd + Space Spotlight'],
  ['Cmd + Tab 切换应用', 'Cmd + Tab Switch apps', 'Cmd + Tab アプリ切り替え'],
  ['Cmd + Q 退出应用', 'Cmd + Q Quit app', 'Cmd + Q アプリを終了'],
  ['Cmd + W 关闭窗口', 'Cmd + W Close window', 'Cmd + W ウィンドウを閉じる'],
  ['Cmd + Option + Esc 强制退出', 'Cmd + Option + Esc Force quit', 'Cmd + Option + Esc 強制終了'],
  ['Ctrl + Cmd + Q 锁定屏幕', 'Ctrl + Cmd + Q Lock screen', 'Ctrl + Cmd + Q 画面をロック'],
  ['Cmd + Shift + 3 截屏', 'Cmd + Shift + 3 Screenshot', 'Cmd + Shift + 3 スクリーンショット'],
  ['Ctrl + ↑ 调度中心', 'Ctrl + ↑ Mission Control', 'Ctrl + ↑ Mission Control'],
];

// 拼接出来的文字：[正则, English, 日本語]（$1… 为捕获内容）
const PATTERNS = [
  [/^验证码错误，还可以尝试 (\d+) 次$/, 'Wrong code. $1 attempts left', 'コードが違います。残り $1 回'],
  [/^原因：(.*)$/s, 'Reason: $1', '理由：$1'],
  [/^已切换到 (.*)$/s, 'Switched to $1', '$1 に切り替えました'],
  [/^画质已切换为「(.*)」$/, 'Quality: $1', '画質：$1'],
  [/^已发送 (.*)$/s, 'Sent $1', '$1 を送信しました'],
  [/^发送到对方（(.*)）$/, 'Send to $1', '$1 に送信'],
  [/^提交失败：(.*)$/s, 'Failed to submit: $1', '送信に失敗しました：$1'],
  [/^剪贴板内容过大（超过 (.*)），未同步到对方$/, 'Clipboard is too large (over $1), not synced', 'クリップボードが大きすぎるため（$1 超）同期しませんでした'],
  [/^画面变化太快，已临时降低清晰度到 (.*)，停下后自动恢复$/, 'Screen changing too fast, resolution lowered to $1 for now. It recovers when you stop',
    '画面の変化が速いため一時的に解像度を $1 に下げました。止まると自動で戻ります'],
  [/^网络不佳，被控端已自动把码率上限降到 (.*)$/s, 'Poor network: bitrate limit lowered to $1', '通信状態が悪いため、ビットレート上限を $1 に下げました'],
  [/^双方在同一局域网，但直连失败，已改走中转（延迟更高）。.*$/s,
    'Both devices are on the same LAN, but the direct connection failed, so traffic is relayed (higher latency). A proxy (TUN mode) or firewall may be blocking LAN connections.',
    '同じ LAN 内ですが直接接続に失敗したため、中継経由で接続しています（遅延が大きくなります）。プロキシ（TUN モード）やファイアウォールが LAN 接続を妨げている可能性があります。'],
];

// 画质名称（rtc-common.js QUALITY.label），用在拼接文字里
const WORDS = [['流畅', 'Smooth', 'なめらか'], ['均衡', 'Balanced', 'バランス'], ['高清', 'HD', '高画質'],
  ['显示器', 'Display ', 'ディスプレイ '], ['（主）', ' (main)', '（メイン）']];

// 中文界面下也要改的几处（手机上没有「窗口」）
const ZH_OVERRIDE = { 关闭窗口: '返回' };

const IDX = { en: 1, ja: 2 };
const exactMap = { en: new Map(), ja: new Map() };
for (const row of EXACT) {
  exactMap.en.set(row[0], row[1]);
  exactMap.ja.set(row[0], row[2]);
}

function words(lang, s) {
  let out = s;
  for (const w of WORDS) out = out.split(w[0]).join(w[IDX[lang]]);
  return out;
}

function translate(lang, text) {
  const s = String(text);
  if (lang === 'zh' || !IDX[lang]) return Object.prototype.hasOwnProperty.call(ZH_OVERRIDE, s) ? ZH_OVERRIDE[s] : s;
  const hit = exactMap[lang].get(s);
  if (hit != null) return hit;
  for (const p of PATTERNS) {
    const m = p[0].exec(s);
    if (m) return p[IDX[lang]].replace(/\$(\d)/g, (_, i) => words(lang, m[Number(i)] || ''));
  }
  return s;
}

module.exports = { translate, EXACT, PATTERNS };
