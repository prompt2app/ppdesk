/*
 * PP远程 PPDesk — 控制端会话窗口
 * 连接中 → 验证码 → 等待画面 → 远程画面（工具栏/输入转发/剪贴板/文件）→ 断开
 */
(function () {
  'use strict';

  // 界面文字翻译（见 common/i18n.js）：t('中文') 查英文词典，tc('语境', '中文') 按语境查
  const { t, tc } = window.I18N;

  var ED = window.ppdesk;
  var R = window.EDRtc;
  var $ = function (id) { return document.getElementById(id); };

  var CONNECT_TIMEOUT = 30000;   // 迟迟收不到 challenge
  var VERIFY_TIMEOUT = 45000;    // 提交验证码后迟迟没有结果（含对方确认 30s）
  var OFFER_TIMEOUT = 30000;     // 验证通过后迟迟收不到 offer
  var ICE_TIMEOUT = 15000;       // 15s 未建立点对点连接 → 提示 TURN
  // 连上以后网络中断：被控端会重启 ICE（先试直连、再走中转），这么久还没恢复才结束（与被控端 RECONNECT_WINDOW 一致）
  var RECONNECT_GRACE = 180000;
  var NETDOWN_CARD_MS = 10000;   // 本机断网超过这么久：顶部胶囊换成居中的「本机网络已断开」卡片
  var PEER_SUSPECT_MS = 10000;   // 本机网络稳定、断开超过这么久仍没恢复：多半是对方的网络问题
  var LOCAL_RECENT_MS = 15000;   // 断开前这么久内本机网络变过：算本机网络切换导致的
  // 本机网络切换导致断开、有网后这么久（约两轮 ICE 重启）还没恢复：自动整条会话重连（新建连接、重新收集候选），
  // 不再等被控端在旧连接上一轮轮重启 ICE（旧连接可能一直绑在已消失的网卡上）
  var AUTO_RECONNECT_MS = 20000;
  var AUTO_RECONNECT_MAX = 2;          // 这段时间内最多自动重连几次，免得来回循环
  var AUTO_RECONNECT_WINDOW = 600000;
  var PING_INTERVAL = 2000;
  // 远端光标：本地鼠标刚动过（这么多毫秒内）时，对方光标的移动是我们自己造成的，不另画
  var CURSOR_OWN_MS = 500;
  // 对方光标与本地最后发出的位置相差超过这个比例（0..1 坐标）才算对方自己动了
  var CURSOR_TOLERANCE = 0.003;
  // 鼠标移动走「input」通道（不排序、不重传，丢了就丢了，下一次移动会补上；不会像 ctrl 通道那样丢一个包就堵住后面所有消息）。
  // 停下这么久后再经 ctrl 可靠地补发一次最后的位置，免得最后一个移动恰好丢了、对方指针停在半路
  var MOVE_SETTLE_MS = 120;
  // ctrl 通道打开后这么久还没收到 res-list：对方是不支持分辨率功能的旧版本
  var RES_OLD_MS = 4000;
  var RES_BUSY_MS = 20000;       // 修改分辨率迟迟没有结果时解除「修改中」
  var CLARITY_KEY = 'ppdesk.viewer.clarity.';  // + 对方 ID：记住每台设备选的传输清晰度
  var CURSOR_MODE_KEY = 'ppdesk.viewer.cursorMode'; // 指针显示方式（rtc-common CURSOR_MODES），所有设备共用

  var ICONS = {
    mac: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M2 20h20"/></svg>',
    win: '<svg viewBox="0 0 24 24"><path d="M3 5.5l7.5-1v7H3zM12.5 4.2L21 3v8.5h-8.5zM3 13h7.5v6.8L3 18.8zM12.5 13H21v8l-8.5-1.2z"/></svg>',
    other: '<svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/></svg>',
    error: '<svg viewBox="0 0 24 24"><path d="M12 8v5M12 16.5v.01"/><circle cx="12" cy="12" r="9"/></svg>',
    info: '<svg viewBox="0 0 24 24"><path d="M12 11v5M12 7.5v.01"/><circle cx="12" cy="12" r="9"/></svg>',
    power: '<svg viewBox="0 0 24 24"><path d="M12 3v8"/><path d="M6.3 7.5a8 8 0 1 0 11.4 0"/></svg>',
    wifiOff: '<svg viewBox="0 0 24 24"><path d="M3 3l18 18"/><path d="M8.5 16.4a5 5 0 0 1 7 0"/><path d="M5 12.9a10 10 0 0 1 5.2-2.7"/><path d="M14.2 10.3A10 10 0 0 1 19 12.9"/><path d="M2 9.3a15 15 0 0 1 4.3-2.8"/><path d="M10.7 5.1A15 15 0 0 1 22 9.3"/><path d="M12 20h.01"/></svg>',
    peerOff: '<svg viewBox="0 0 24 24"><path d="M3 3l18 18"/><path d="M7 4h12a2 2 0 0 1 2 2v9a2 2 0 0 1-1 1.7"/><path d="M15 17H5a2 2 0 0 1-2-2V6a2 2 0 0 1 1-1.7"/><path d="M8 21h8M12 17v4"/></svg>'
  };

  var query = R.getQuery();
  var myPlatform = (ED && ED.platform) || R.detectPlatform();

  var st = {
    phase: 'connecting',     // connecting | auth | waiting | streaming | ended
    session: null,
    sessionPromise: null,
    peerId: query.peerId || '',
    hostName: '',
    hostPlatform: '',
    hasChallenge: false,
    verifying: false,
    autoAuth: false,         // 正在用保存的密码自动认证（不弹验证框）
    pc: null,
    iceQueue: null,
    earlyIce: [],
    ctrl: null,
    file: null,
    input: null,             // 被控端新版本才有：鼠标移动专用的不可靠通道（旧版被控端没有，全走 ctrl）
    mmSeq: 0,                // 鼠标移动序号（被控端据此丢掉迟到的旧移动）
    unsettledMove: null,     // 最后一次经 input 通道发出、还没经 ctrl 补发的移动
    connected: false,
    endedByPeer: false,
    quality: 'balanced',
    scale: 'fit',
    clipSync: true,
    lastClip: null,
    peerClip: false,         // 被控端报过 clip-caps：能收发剪贴板图片 / 文件（旧版本只同步文字）
    clipSeq: null,           // 上次处理过的本机剪贴板序号（图片 / 文件用，避免重复发送、收到的内容发回去）
    displays: [],
    currentDisplay: null,
    fullscreen: false,
    rttApp: null,
    rttHist: [],
    sampler: null,
    timers: {},
    pressedKeys: new Set(),
    pressedButtons: new Set(),
    pendingMove: null,
    wheelX: 0,
    wheelY: 0,
    rafId: 0,
    pan: { vx: 0, vy: 0 },
    remoteCur: null,         // 对方光标 {x,y}（0..1），不在当前显示器时为 null
    lastSentMove: null,      // 本地最后发出的鼠标位置 {x,y}
    lastMoveAt: 0,
    curCount: 0,             // 收到的光标更新数（视频日志用）
    cursorMode: R.CURSOR_MODE_DEFAULT, // remote：只看画面里对方的指针（隐藏本机指针）| local：显示本机指针（形状跟随对方）
    curInFrame: true,        // 对方画面里是否带指针（被控端 cur-caps 告知；旧版被控端不发，真实抓屏都带）
    remoteShape: null,       // 对方当前指针形状（'arrow' / 'text' / 'hand' / …，被控端支持时才有）
    pointerOnPicture: true,  // 本机鼠标是否在画面内容上（object-fit 留出的黑边、原始大小时窗口外的部分不算）
    vlog: null,
    // 对方屏幕分辨率：status unknown（还没收到）| loading | ok | unsupported | old（对方旧版本）
    res: { status: 'unknown', data: null, busy: false },
    clarity: 'auto'          // 传输清晰度（rtc-common CLARITY）
  };

  // 连上后断开的重连状态：lostAt 断开时刻（0 = 没在重连）；online/offlineSince/changedAt 来自原生「本机网络变化」事件（只有 Rust 版有）
  var rc = { lostAt: 0, online: true, offlineSince: 0, changedAt: 0 };

  // ================================================================ 工具

  function setTimer(name, fn, ms) {
    clearTimer(name);
    st.timers[name] = setTimeout(function () { st.timers[name] = null; fn(); }, ms);
  }
  function clearTimer(name) {
    if (st.timers[name]) { clearTimeout(st.timers[name]); clearInterval(st.timers[name]); st.timers[name] = null; }
  }
  function clearAllTimers() { Object.keys(st.timers).forEach(clearTimer); }

  function toast(msg, ms) {
    var box = $('toasts');
    // 和最后一条相同且还在显示：不叠加新的一条，只把它的显示时间重新算
    var el = box.lastChild;
    if (!el || el.textContent !== msg) {
      el = document.createElement('div');
      el.className = 'toast';
      el.textContent = msg;
      box.appendChild(el);
      while (box.children.length > 4) box.removeChild(box.firstChild);
    }
    clearTimeout(el._timer);
    el._timer = setTimeout(function () { if (el.parentNode) el.parentNode.removeChild(el); }, ms || 3000);
  }

  /**
   * 被控端发来的提示（toast、文件保存结果、分辨率结果、SSH 配对结果）：新版带 code（和可选 args）时，
   * 英文界面若词典里有 peer::code 词条就用英文；否则用 fallback（中文原文；旧版被控端只发 msg）。
   */
  function peerText(code, args, fallback) {
    return code && window.I18N.isEn && window.I18N.has('peer::' + code) ? tc('peer', code, args) : fallback;
  }
  /** 工具栏 / 菜单里的短标签（画质、清晰度等）：含中文才查词典，纯英文或数字原样显示 */
  function tl(s) { return /[㐀-鿿]/.test(String(s)) ? t(s) : s; }

  function banner(msg) {
    var b = $('banner');
    if (msg) { b.textContent = msg; b.classList.add('show'); }
    else { b.textContent = ''; b.classList.remove('show'); }
  }

  function setPhase(phase) {
    var wasStreaming = st.phase === 'streaming';
    st.phase = phase;
    if (wasStreaming !== (phase === 'streaming')) {
      try { if (ED && ED.setCaptureKeys) ED.setCaptureKeys(phase === 'streaming'); } catch (e) { /* ignore */ }
    }
    document.body.className = document.body.className.replace(/\bstate-\w+\b/g, '').trim() + ' state-' + phase;
    if (phase !== 'streaming') { closeMenus(); document.body.classList.remove('dragging'); }
  }

  /** 工具栏只放设备名（没有名字时放 ID），完整的名字和 ID 在悬停提示里 */
  function renderPeerName() {
    $('tb-peer-name').textContent = st.hostName || R.formatId(st.peerId);
    $('tb-peer').title = t('对方设备：{name}', { name: peerLabel() });
  }

  function peerLabel() {
    var id = R.formatId(st.peerId);
    return st.hostName ? t('{name}（{id}）', { name: st.hostName, id: id }) : id;
  }

  function updateTitle(prefix) {
    // 应用名由壳提供（Rust 版为「PP远程 Rust」，窗口标题与 Electron 版区分开）
    var title = (prefix ? prefix + ' - ' : '') + peerLabel() + ' - ' + ((ED && ED.appName) || t('PP远程'));
    try { ED.setTitle(title); } catch (e) { /* ignore */ }
    document.title = title;
  }

  function sendCtrl(obj) { return R.sendJson(st.ctrl, obj); }

  /** 输入消息统一带 fromPlatform，主进程据此做 Meta/Control 跨平台映射 */
  function sendInput(obj) {
    // 重连中暂停输入（release-all 除外：断开前按住的键要能松开）
    if (rc.lostAt && obj.t !== 'release-all') return false;
    obj.fromPlatform = myPlatform;
    return sendCtrl(obj);
  }

  // ================================================================ 结束原因

  /** 结束原因：标题和说明在显示时才 t()（映射表放在函数里求值，切换语言后取到的是当前语言） */
  function reasonInfo(reason, extra) {
    var r = String(reason || '');
    var map = {
      offline: [t('对方设备不在线'), t('请确认对方已打开PP远程，并且设备 ID 输入正确。')],
      self: [t('不能远程控制本机'), t('请输入远控伙伴的设备 ID。'), 'noretry'],
      'rate-limited': [t('连接请求过于频繁'), t('请稍等一分钟后再试。')],
      invalid: [t('设备 ID 无效'), t('请检查伙伴的 9 位设备 ID。'), 'noretry'],
      disabled: [t('对方未开启远程协助'), t('请让对方在「开始协助」页打开「允许他人远程协助」开关。')],
      rejected: [t('对方拒绝了本次远程控制请求'), t('对方未在 30 秒内同意，或点击了拒绝。')],
      locked: [t('验证失败次数过多'), t('为保障安全，请 10 分钟后再试。')],
      'too-many': [t('验证码错误次数过多'), t('本次连接已结束，请向对方确认验证码后重新连接。')],
      'ice-failed': [t('无法建立连接'), t('已尝试所有连接方式，均未成功')],
      'ice-timeout': [t('无法建立连接'), t('已尝试所有连接方式，均未成功')],
      'network-lost': [t('网络连接已中断'), t('已等待 3 分钟仍未恢复连接')],
      'local-network-lost': [t('本机网络中断，连接已断开'), t('已等待 3 分钟，本机仍无法连接服务器')],
      'peer-offline': [t('对方网络中断或已离线'), t('对方电脑已 30 秒没有响应')],
      'peer-closed': [t('对方已结束远程控制'), ''],
      'host-closed': [t('对方已结束远程控制'), ''],
      'capture-failed': [t('对方无法共享屏幕'), t('Mac 需要授予「屏幕录制」权限；Windows 通过远程桌面登录时，断开或最小化远程桌面窗口后也无法抓屏。')],
      'capture-ended': [t('对方屏幕共享已停止'), ''],
      'host-error': [t('对方会话启动失败'), t('请稍后重新连接。')],
      timeout: [t('连接超时'), t('服务器长时间没有响应，请检查网络后重试。')],
      'verify-timeout': [t('验证超时'), t('对方长时间没有响应。')],
      'no-offer': [t('对方没有响应'), t('验证已通过，但对方没有发送画面。')],
      'session-missing': [t('会话已结束'), t('请回到主界面重新发起连接。'), 'noretry'],
      kicked: [t('本机已在其他地方登录'), ''],
      'server-offline': [t('未连接到服务器'), t('本机与信令服务器的连接已断开，请检查网络或服务器地址。')],
      insecure: [t('连接存在安全风险，已中止'), t('对方的身份或加密指纹校验失败，可能有人在中间拦截或篡改连接。\n请确认网络和信令服务器可信后再试。')],
      'host-disabled': [t('对方已关闭远程协助'), t('对方关闭了「允许他人远程协助」，本次远程控制已结束。')],
      'too-many-sessions': [t('同时控制的设备过多'), t('请先断开一些正在进行的远程控制后再试。')],
      'relay-full': [t('免费服务器使用人数已满'), t('双方网络无法直接连通，需要经服务器中转，而官方免费服务器的中转名额已满，请稍后再试。\n也可以自己搭建服务器（免费开源，一条命令部署），搭好后在主界面「设置 → 信令服务器地址」里填入自己的地址。')],
      'server-full': [t('免费服务器使用人数已满'), t('官方免费服务器同时使用的人数已达上限，请稍后再试。\n也可以自己搭建服务器（免费开源，一条命令部署），搭好后在主界面「设置 → 信令服务器地址」里填入自己的地址')],
      busy: [t('对方正忙'), t('对方同时被远程控制的会话已达上限，请稍后再试。')],
      'host-disconnected': [t('对方已结束远程控制'), t('对方在悬浮条上点击了「断开」。')],
      'host-crashed': [t('对方会话异常退出'), t('请重新连接。')],
      closed: [t('对方已结束远程控制'), '']
    };
    if (r === 'capture-failed' && st.hostPlatform === 'win') {
      map[r] = [t('对方电脑没有可显示的桌面'), t('对方电脑是通过远程桌面（RDP）登录的，远程桌面断开后 Windows 会停止输出画面。\n请对方重新打开远程桌面；以后断开时，改用 PP远程 托盘菜单里的「断开远程桌面（保持可被远控）」。')];
    } else if (r === 'capture-failed' && st.hostPlatform === 'mac') {
      map[r] = [t('对方无法共享屏幕'), t('对方 Mac 尚未给 PP远程 授予「屏幕录制」权限。')];
    }
    var hit = map[r];
    if (!hit) {
      if (/user|disconnect|closed|hangup|bye/i.test(r)) hit = [t('对方已结束远程控制'), ''];
      else hit = [t('连接已断开'), r ? t('原因：{reason}', { reason: r }) : ''];
    }
    var out = { title: hit[0], detail: extra || hit[1], retry: hit[2] !== 'noretry', icon: 'error', tone: '', tips: null, code: '', diag: false };
    if (/^(peer-closed|host-closed|host-disconnected|closed)$/.test(r)) {
      out.icon = 'power'; out.tone = 'mute';
      if (!out.detail) out.detail = t('对方结束了本次会话');
    } else if (r === 'local-network-lost') {
      out.icon = 'wifiOff'; out.tone = 'warn';
      out.tips = [t('检查 Wi‑Fi / 网线是否正常'), t('开了代理或 VPN 时，试试关掉后重连')];
    } else if (r === 'network-lost') {
      out.icon = 'wifiOff'; out.tone = 'warn';
      out.tips = [t('检查本机和对方的网络是否正常'), t('开了代理或 VPN 时，试试关掉后重连')];
    } else if (r === 'peer-offline') {
      out.icon = 'peerOff';
      out.tips = [t('对方可能断网、休眠或关机'), t('对方恢复后，可以重新发起连接')];
    } else if (/^ice-(failed|timeout)$/.test(r)) {
      out.tips = [t('双方网络可能都处于严格的 NAT / 防火墙之后'), t('开了代理或 VPN 时，试试关掉后重试')];
      out.code = r.toUpperCase();
      out.diag = true;
    }
    return out;
  }

  /** 本次远控时长（画面出来到现在），不足 1 分钟按 1 分钟 */
  function durationText(ms) {
    var m = Math.max(1, Math.round(ms / 60000));
    var h = Math.floor(m / 60);
    m = m % 60;
    if (!h) return t('{m} 分钟', { m: m });
    return m ? t('{h} 小时 {m} 分', { h: h, m: m }) : t('{h} 小时', { h: h });
  }

  /**
   * 进入「已结束」状态。opts.fromPeer=true 表示是对方/服务器结束的（不需要再通知对方）。
   */
  function end(reason, opts) {
    opts = opts || {};
    if (st.phase === 'ended') return;
    // 服务器中转已满、这次只试了直连：直连失败时说明是人数已满，而不是笼统的「无法建立点对点连接」
    if (st.relayFull && /^ice-(failed|timeout)$/.test(String(reason))) reason = 'relay-full';
    var wasStreaming = st.phase === 'streaming';
    if (!opts.fromPeer) {
      // 本地判定的结束（ICE 失败、超时等）：告知对方，并让主进程结束会话（发 bye，释放双方名额）
      try { ED.sendSignal({ kind: 'hangup', reason: String(reason || 'viewer-closed') }); } catch (e) { /* ignore */ }
      try { if (ED.ended) ED.ended(String(reason || 'viewer-closed')); } catch (e) { /* ignore */ }
    }
    reconnectEnd(false);
    teardown();
    setPhase('ended');
    banner('');
    var info = reasonInfo(reason, opts.detail);
    st.endReason = String(reason || '');
    $('ended-title').textContent = info.title;
    $('ended-reason').textContent = info.detail;
    var normalEnd = /^(peer-closed|host-closed|host-disconnected|closed)$/.test(String(reason));
    $('ended-icon').innerHTML = ICONS[info.icon] || ICONS.error;
    $('ended-icon').className = 'ended-icon' + (info.tone ? ' ' + info.tone : '');
    var tips = info.tips ? info.tips.slice() : [];
    if (normalEnd && wasStreaming && st.streamStartAt) tips = [t('本次时长 {d}', { d: durationText(Date.now() - st.streamStartAt) })];
    var box = $('ended-tips');
    box.innerHTML = '';
    if (tips.length || info.code) {
      var ul = document.createElement('ul');
      if (normalEnd) ul.className = 'plain';
      tips.forEach(function (x) { var li = document.createElement('li'); li.textContent = x; ul.appendChild(li); });
      if (tips.length) box.appendChild(ul);
      if (info.code) {
        var c = document.createElement('div');
        c.className = 'ended-code';
        c.textContent = t('错误码 {code} · 可复制给客服', { code: info.code });
        box.appendChild(c);
      }
    }
    box.style.display = box.childNodes.length ? '' : 'none';
    $('btn-diag').style.display = info.diag ? '' : 'none';
    $('btn-reconnect').textContent = info.diag ? t('重试') : t('重新连接');
    $('btn-reconnect').style.display = info.retry ? '' : 'none';
    updateTitle(wasStreaming ? t('已断开') : info.title);
    if (st.fullscreen) setFullScreen(false);
    // Rust 版：对方正常结束时关窗回到主界面（主界面提示「对方已结束远程控制」），与自己点「断开」的行为一致
    if (opts.fromPeer && normalEnd && ED.backToMainOnEnd) {
      try { ED.close(String(reason)); } catch (e) { /* ignore */ }
    }
  }

  function teardown() {
    clearAllTimers();
    st.unsettledMove = null;
    releaseAll();
    if (st.sampler) { st.sampler.stop(); st.sampler = null; }
    renderPath(null);
    onAbr({ auto: false });
    st.remoteCur = null;
    renderRemoteCursor();
    cancelAnimationFrame(st.rafId);
    st.rafId = 0;
    failPendingTransfers(t('连接已断开'));
    var pc = st.pc;
    st.pc = null;
    if (pc) {
      pc.onconnectionstatechange = null;
      pc.oniceconnectionstatechange = null;
      try { pc.close(); } catch (e) { /* ignore */ }
    }
    st.ctrl = null;
    st.file = null;
    var v = $('video');
    if (v.srcObject) {
      v.srcObject.getTracks().forEach(function (t) { t.stop(); });
      v.srcObject = null;
    }
  }

  // ================================================================ 验证码

  var codeInput = $('code-input');
  var codeSubmit = $('code-submit');

  // 只去空白、不转大小写：临时码不区分大小写（主进程处理），固定密码区分大小写
  function normalizeCode(v) {
    return String(v || '').replace(/\s+/g, '');
  }

  /** 从粘贴的整段分享文字里提取验证码，如「…验证码：LR7BWUPQ」 */
  function extractCode(text) {
    var m = /验证码\s*[:：]\s*(\S{6,32})/.exec(String(text || ''));
    if (m) return m[1].replace(/[，,。.；;]+$/, '');
    return null;
  }

  function setAuthMsg(msg, neutral) {
    var el = $('auth-error');
    el.textContent = msg || '';
    el.style.color = neutral ? '#86868b' : '';
    codeInput.classList.toggle('invalid', !!msg && !neutral);
  }

  function refreshSubmit() {
    var code = normalizeCode(codeInput.value);
    codeSubmit.disabled = st.verifying || !st.hasChallenge || code.length < 6;
    codeSubmit.textContent = st.verifying ? t('验证中…') : t('连接');
    codeInput.disabled = st.verifying;
  }

  codeInput.addEventListener('input', function () {
    var start = codeInput.selectionStart;
    var v = normalizeCode(codeInput.value).slice(0, 32);
    if (codeInput.value !== v) {
      codeInput.value = v;
      try { codeInput.setSelectionRange(start, start); } catch (e) { /* ignore */ }
    }
    if (codeInput.classList.contains('invalid')) setAuthMsg('');
    refreshSubmit();
  });

  codeInput.addEventListener('paste', function (e) {
    var text = e.clipboardData ? e.clipboardData.getData('text') : '';
    var code = extractCode(text);
    if (!code) return;
    e.preventDefault();
    codeInput.value = code.slice(0, 32);
    if (codeInput.classList.contains('invalid')) setAuthMsg('');
    refreshSubmit();
  });

  $('card-auth').addEventListener('submit', function (e) {
    e.preventDefault();
    submitCode();
  });

  function submitCode() {
    var code = normalizeCode(codeInput.value);
    if (st.verifying || !st.hasChallenge) return;
    if (code.length < 6) { setAuthMsg(t('请输入 8 位验证码')); return; }
    st.verifying = true;
    st.hasChallenge = false;   // 每个 challenge 只能用一次，失败后对方会发新的
    setAuthMsg('');
    refreshSubmit();
    try {
      var rp = $('remember-pw');
      ED.submitCode(code, !!(rp && rp.checked));
    } catch (err) {
      st.verifying = false;
      st.hasChallenge = true;
      setAuthMsg(t('提交失败：{msg}', { msg: err && err.message ? err.message : err }));
      refreshSubmit();
      return;
    }
    setTimer('confirmHint', function () {
      if (st.verifying) setAuthMsg(t('验证码已提交，正在等待对方确认…'), true);
    }, 2500);
    setTimer('verify', function () { if (st.verifying) end('verify-timeout'); }, VERIFY_TIMEOUT);
  }

  function onChallenge(data) {
    clearTimer('connect');
    st.hasChallenge = true;
    if (typeof data.hostName === 'string' && data.hostName) st.hostName = data.hostName;
    if (typeof data.hostPlatform === 'string') st.hostPlatform = data.hostPlatform;
    renderPeerName();
    renderKeysMenu();
    if (data.autoAuth) {
      // 正在用保存的密码自动认证：不弹输入框，显示等待；失败时会收到 auth-result（savedInvalid）和新的 challenge
      st.hasChallenge = false;
      st.verifying = true;
      st.autoAuth = true;
      setPhase('waiting');
      $('waiting-title').textContent = t('正在使用保存的密码连接…');
      $('waiting-sub').textContent = st.hostName || R.formatId(st.peerId);
      updateTitle(t('连接中'));
      setTimer('verify', function () { if (st.verifying) end('verify-timeout'); }, VERIFY_TIMEOUT);
      return;
    }
    if (st.phase === 'connecting' || st.phase === 'waiting') {
      setPhase('auth');
      $('auth-host-name').textContent = st.hostName || t('远程设备');
      $('auth-platform-icon').innerHTML = ICONS[st.hostPlatform] || ICONS.other;
      updateTitle(t('输入验证码'));
      setTimeout(function () { codeInput.focus(); }, 30);
    }
    // 收到新 challenge（首次或验证失败后）都允许再次提交
    if (st.phase === 'auth' && !st.verifying) {
      refreshSubmit();
      codeInput.focus();
      codeInput.select();
    }
  }

  function onAuthResult(data) {
    clearTimer('verify');
    clearTimer('confirmHint');
    st.verifying = false;
    if (data.ok) {
      st.autoAuth = false;
      setPhase('waiting');
      $('waiting-title').textContent = t('验证通过，正在等待对方画面…');
      $('waiting-sub').textContent = t('正在建立点对点连接');
      updateTitle(t('连接中'));
      try {
        ED.rememberDevice({ id: st.peerId, name: st.hostName || R.formatId(st.peerId), platform: st.hostPlatform || '' });
      } catch (e) { /* ignore */ }
      setTimer('offer', function () { if (!st.pc) end('no-offer'); }, OFFER_TIMEOUT);
      return;
    }
    var reason = data.reason;
    var wasAuto = st.autoAuth;
    st.autoAuth = false;
    if (reason === 'bad-code') {
      var remaining = Number(data.remaining);
      if (isFinite(remaining) && remaining <= 0) { end('too-many', { fromPeer: true }); return; }
      if (st.phase !== 'auth') {
        setPhase('auth');
        $('auth-host-name').textContent = st.hostName || t('远程设备');
        $('auth-platform-icon').innerHTML = ICONS[st.hostPlatform] || ICONS.other;
        updateTitle(t('输入验证码'));
      }
      if (data.savedInvalid || wasAuto) setAuthMsg(t('保存的密码已失效（对方可能改了密码），已清除，请重新输入'));
      else setAuthMsg(isFinite(remaining) ? t('验证码错误，还可以尝试 {n} 次', { n: remaining }) : t('验证码错误，请重新输入'));
      refreshSubmit();
      codeInput.focus();
      codeInput.select();
      return;
    }
    end(reason || 'rejected', { fromPeer: true });
  }

  // ================================================================ WebRTC

  // 连接排障日志（写进 logs/ppdesk.log）：关键时间点相对收到 offer 的时间，候选只记类型和网段
  var iceDiag = { t0: 0, key: '', firstFrame: false, lanHintShown: false };
  function vlog() {
    var args = Array.prototype.slice.call(arguments);
    console.log.apply(console, ['[viewer]'].concat(args));
  }
  function since() { return '+' + (Date.now() - iceDiag.t0) + 'ms'; }
  /** iceServers 摘要：只记协议和传输方式（turn:udp turns:tcp stun），不记主机名和凭证 */
  function iceServersText(list) {
    var out = [];
    list.forEach(function (s) {
      [].concat((s && s.urls) || []).forEach(function (u) {
        var m = /^(stuns?|turns?):[^?]*(?:\?transport=(\w+))?/i.exec(String(u));
        if (m) out.push(m[1].toLowerCase() + (m[2] ? ':' + m[2].toLowerCase() : ''));
      });
    });
    return out.join(' ') || '无'; // i18n-ignore
  }

  async function onOffer(data) {
    if (st.phase === 'ended') return;
    if (st.pc) { onRestartOffer(data); return; }
    clearTimer('offer');
    iceDiag.t0 = Date.now();
    var session = await st.sessionPromise;
    if (st.phase === 'ended') return;
    var iceServers = session && Array.isArray(session.iceServers) ? session.iceServers : [];
    if (session && session.relayFull) st.relayFull = true;
    if (st.relayFull) iceServers = R.withoutTurn(iceServers);
    vlog('收到 offer，开始建立连接；ICE 服务器', iceServersText(iceServers)); // i18n-ignore
    var pcCfg = { iceServers: iceServers };
    st.relayOnly = !!(session && session.iceTransportPolicy === 'relay');
    if (st.relayOnly) pcCfg.iceTransportPolicy = 'relay'; // 测试开关 PPDESK_RELAY_ONLY
    var pc = new RTCPeerConnection(pcCfg);
    st.pc = pc;
    st.iceQueue = R.createIceQueue(pc);
    st.earlyIce.forEach(function (c) { st.iceQueue.add(c); });
    st.earlyIce = [];

    pc.ontrack = function (e) {
      try { e.receiver.jitterBufferTarget = 0; } catch (err) { /* 旧版本 */ }
      try { e.receiver.playoutDelayHint = 0; } catch (err) { /* ignore */ }
      var v = $('video');
      v.srcObject = (e.streams && e.streams[0]) || new MediaStream([e.track]);
      v.play().catch(function () { /* muted autoplay，忽略 */ });
    };
    pc.ondatachannel = function (e) {
      var ch = e.channel;
      if (ch.label === 'ctrl') bindCtrl(ch);
      else if (ch.label === 'file') bindFile(ch);
      else if (ch.label === 'input') bindInput(ch);
    };
    var gathered = [];
    pc.onicecandidate = function (e) {
      if (e.candidate) {
        var d = R.describeCandidate(e.candidate);
        if (d) gathered.push(d.type + '/' + d.protocol + ':' + d.kind);
        ED.sendSignal({ kind: 'ice', candidate: e.candidate.toJSON() });
      }
    };
    pc.onicegatheringstatechange = function () {
      if (pc.iceGatheringState === 'complete') vlog('[ICE] 本地候选收集完成', since(), gathered.join(' ') || '无'); // i18n-ignore
    };
    var iceErrors = 0;
    pc.onicecandidateerror = function (e) {
      if (++iceErrors > 6) return;
      vlog('[ICE] 候选收集出错', since(), (e && e.url) || '', (e && e.errorCode) || '', (e && e.errorText) || ''); // i18n-ignore
    };
    pc.oniceconnectionstatechange = function () { vlog('iceConnectionState', pc.iceConnectionState, since()); };
    pc.onconnectionstatechange = onConnectionState;

    setTimer('ice', function () {
      if (st.pc !== pc || st.connected) return;
      logIceNow(pc, '连接超时'); // i18n-ignore
      end('ice-failed');
    }, ICE_TIMEOUT);

    try {
      await pc.setRemoteDescription(R.toDescription('offer', data.sdp));
      await st.iceQueue.flush();
      var answer = await pc.createAnswer();
      await pc.setLocalDescription(answer);
      ED.sendSignal({ kind: 'answer', sdp: pc.localDescription.sdp });
      vlog('已发送 answer', since()); // i18n-ignore
    } catch (e) {
      console.error('[viewer] 处理 offer 失败', e);
      if (st.pc === pc) end('ice-failed', { detail: t('协商失败：{msg}', { msg: e && e.message ? e.message : e }) });
    }
  }

  /**
   * 连上以后再来的 offer：被控端网络中断后重启 ICE，或走中转时试着切回直连。
   * 原生控制端的重启 offer 由 Rust 处理，不会到页面；这里只处理 WebView 里的 RTCPeerConnection
   */
  async function onRestartOffer(data) {
    var pc = st.pc;
    if (data && data.native) { console.warn('[viewer] 重复的 offer，忽略'); return; }
    try {
      await pc.setRemoteDescription(R.toDescription('offer', data.sdp));
      await st.iceQueue.flush();
      var answer = await pc.createAnswer();
      await pc.setLocalDescription(answer);
      if (st.pc !== pc || st.phase === 'ended') return;
      ED.sendSignal({ kind: 'answer', sdp: pc.localDescription.sdp });
      vlog('被控端重启 ICE，已回 answer', since()); // i18n-ignore
    } catch (e) {
      // 回不了 answer 被控端会接着重试，到重连时限后结束会话；这里只记日志
      console.warn('[viewer] 处理 ICE 重启的 offer 失败', e && e.message ? e.message : e);
    }
  }

  function onRemoteIce(candidate) {
    if (!candidate) return;
    if (!st.iceQueue) { st.earlyIce.push(candidate); return; }
    st.iceQueue.add(candidate);
  }

  /** 立即读一次 getStats 记 ICE 摘要（连接失败/超时时用，此时统计采样还没启动） */
  function logIceNow(pc, tag) {
    pc.getStats().then(function (report) {
      vlog('[ICE]', tag, since(), R.formatIceSummary(R.summarizeIce(report)));
    }).catch(function () { /* ignore */ });
  }

  function onConnectionState() {
    var pc = st.pc;
    if (!pc) return;
    var s = pc.connectionState;
    vlog('connectionState', s, since());
    if (s === 'connected') {
      st.connected = true;
      reconnectEnd(true);
      clearTimer('ice');
      clearTimer('disconnect');
      banner('');
      document.querySelector('.tb-peer').classList.remove('warn');
      if (st.phase === 'waiting') $('waiting-sub').textContent = t('已连接，正在接收画面…');
      if (!st.sampler) {
        st.sampler = R.createStatsSampler(pc, 'inbound', onStats, 1000);
        st.sampler.start();
      }
    } else if (s === 'disconnected' || s === 'failed') {
      if (s === 'failed') logIceNow(pc, '连接失败'); // i18n-ignore
      if (!st.connected) { if (s === 'failed') end('ice-failed'); return; }
      // 连上过：被控端会重启 ICE 重连（先直连、不行走中转），等它恢复；旧版被控端放弃时会发 bye 结束
      reconnectStart();
      if (!st.timers.disconnect) {
        setTimer('disconnect', function () {
          if (st.pc && st.pc.connectionState !== 'connected') end(rc.online ? 'network-lost' : 'local-network-lost');
        }, RECONNECT_GRACE);
      }
    }
  }

  // ================================================================ 断线重连提示（顶部胶囊 / 本机断网卡片）

  /** 断开原因：offline 本机没网 | local 本机网络刚切换 | peer 本机网络稳定、多半是对方 | net 不确定 */
  function reconnectCause() {
    if (!rc.online) return 'offline';
    var localChanged = rc.changedAt && rc.changedAt >= rc.lostAt - LOCAL_RECENT_MS;
    var stableFor = Date.now() - Math.max(rc.lostAt, localChanged ? rc.changedAt : 0);
    if (stableFor >= PEER_SUSPECT_MS) return 'peer';
    return localChanged ? 'local' : 'net';
  }

  function reconnectStart() {
    if (rc.lostAt) return;
    rc.lostAt = Date.now();
    st.pathKind = null;
    // 断开后选中的候选对已经过时（比如还显示「直连 · IPv6」），清掉；恢复后按新的候选对重新显示、重新上报是否走中转
    iceDiag.key = '';
    renderPath(null);
    releaseAll();
    document.body.classList.add('reconnecting');
    document.querySelector('.tb-peer').classList.add('warn');
    renderRtt();
    renderReconnect();
    clearTimer('rc-tick');
    st.timers['rc-tick'] = setInterval(renderReconnect, 1000);
  }

  function renderReconnect() {
    if (!rc.lostAt) return;
    var now = Date.now();
    var pill = $('reconnect-pill');
    var card = $('netdown');
    if (!rc.online && rc.offlineSince && now - rc.offlineSince >= NETDOWN_CARD_MS) {
      pill.classList.remove('show');
      card.classList.add('show');
      $('netdown-for').textContent = t('本机没有可用网络（已断开 {n} 秒）', { n: Math.round((now - rc.offlineSince) / 1000) });
      return;
    }
    card.classList.remove('show');
    if (maybeAutoReconnect(now)) return;
    var cause = reconnectCause();
    $('rc-text').textContent = cause === 'local' ? t('本机网络已切换，正在重新连接…')
      : cause === 'peer' ? t('对方网络不稳定，正在等待对方…')
        : t('网络中断，正在重新连接…');
    $('rc-wait').textContent = t('已等待 {n} 秒', { n: Math.round((now - rc.lostAt) / 1000) });
    pill.classList.add('show');
  }

  /** 最近自动重连的时刻（存 sessionStorage，页面重新加载后还在） */
  function autoReconnectLog(now) {
    var list = [];
    try { list = JSON.parse(sessionStorage.getItem('ppdesk-auto-reconnect') || '[]'); } catch (e) { /* ignore */ }
    return (Array.isArray(list) ? list : []).filter(function (t0) { return typeof t0 === 'number' && now - t0 < AUTO_RECONNECT_WINDOW; });
  }

  /**
   * 本机网络切换后 ICE 重启迟迟恢复不了：自动重连（同「重新连接」按钮，整条会话重建）。
   * 只在本机网络确实变过、现在有网时做；对方的网络问题仍按原来的方式等被控端恢复。返回 true = 已开始重连
   */
  function maybeAutoReconnect(now) {
    if (!rc.lostAt || !rc.online || !rc.changedAt || st.phase === 'ended') return false;
    if (rc.changedAt < rc.lostAt - LOCAL_RECENT_MS) return false;
    if (now - Math.max(rc.lostAt, rc.changedAt) < AUTO_RECONNECT_MS) return false;
    var log = autoReconnectLog(now);
    if (log.length >= AUTO_RECONNECT_MAX) return false;
    log.push(now);
    try { sessionStorage.setItem('ppdesk-auto-reconnect', JSON.stringify(log)); } catch (e) { /* ignore */ }
    vlog('本机网络切换后迟迟没恢复，自动重新连接', since(), '第 ' + log.length + ' 次'); // i18n-ignore
    $('rc-text').textContent = t('正在重新建立连接…');
    clearTimer('rc-tick');
    setTimeout(reconnect, 300);
    return true;
  }

  /** 结束重连提示。ok=true：连接恢复，提示断开了多久 */
  function reconnectEnd(ok) {
    if (!rc.lostAt) return;
    var secs = Math.max(1, Math.round((Date.now() - rc.lostAt) / 1000));
    rc.lostAt = 0;
    clearTimer('rc-tick');
    document.body.classList.remove('reconnecting');
    $('reconnect-pill').classList.remove('show');
    $('netdown').classList.remove('show');
    renderRtt();
    if (ok) toast('✓ ' + t('已恢复连接 · 断开 {n} 秒', { n: secs }), 2000);
  }

  // 原生（Rust 版）报告本机网络变化：记下时刻和有没有网，重连中时刷新提示
  window.addEventListener('ppdesk-net-changed', function (e) {
    var d = e && e.detail;
    var online = !(d && d.online === false);
    rc.changedAt = Date.now();
    if (!online && rc.online) rc.offlineSince = rc.changedAt;
    if (online) rc.offlineSince = 0;
    rc.online = online;
    renderReconnect();
  });

  function onReconnectUi(e) {
    var b = e.target.closest('[data-rc]');
    if (!b) return;
    var a = b.getAttribute('data-rc');
    if (a === 'disconnect') disconnect();
    else if (a === 'close') { releaseAll(); ED.close('user'); }
    else if (a === 'retry') {
      try { ED.sendSignal({ kind: 'renegotiate', reason: 'user-retry' }); } catch (err) { /* ignore */ }
      toast(t('正在重试…'), 2000);
    }
  }
  $('reconnect-pill').addEventListener('click', onReconnectUi);
  $('netdown').addEventListener('click', onReconnectUi);

  function onVideoReady() {
    if (st.phase !== 'waiting') return;
    setPhase('streaming');
    st.streamStartAt = Date.now();
    updateTitle('');
    applyScale();
    focusStage();
    tbOnStreaming();
  }

  var video = $('video');
  video.addEventListener('loadeddata', onVideoReady);
  video.addEventListener('playing', onVideoReady);
  video.addEventListener('resize', function () {
    if (st.scale === 'original') applyScale();
    renderRemoteCursor();
  });
  $('stage').addEventListener('scroll', renderRemoteCursor, { passive: true });

  // ================================================================ ctrl 通道

  function bindCtrl(ch) {
    st.ctrl = ch;
    ch.onopen = function () {
      // 手机控制端：告诉被控端（新版据此限制分辨率 / 码率；旧版被控端不认识，忽略）。要在 quality 之前发
      if (R.isMobilePlatform(myPlatform)) sendCtrl({ t: 'client', mobile: true });
      sendCtrl({ t: 'quality', level: st.quality });
      if (st.clarity !== 'auto') sendCtrl({ t: 'clarity', v: st.clarity });
      setTimer('resOld', function () {
        if (st.res.status !== 'unknown') return;
        st.res.status = 'old';
        renderResMenu();
      }, RES_OLD_MS);
      // 剪贴板图片 / 文件能力（旧版被控端不认识，忽略）；被控端报了 clip-caps 才会发
      sendCtrl({ t: 'clip-caps', img: true, files: true });
      // 网络中断后能处理被控端的 ICE 重启 offer（旧版被控端不认识，忽略；收不到这条的被控端不会重启 ICE）
      sendCtrl({ t: 'net-caps', iceRestart: true, relayOnly: !!st.relayOnly });
      sendCtrl({ t: 'clip-sync', on: !!st.clipSync });
      syncClipboardToPeer();
      clearTimer('ping');
      st.timers.ping = setInterval(function () { sendCtrl({ t: 'ping', ts: Date.now() }); }, PING_INTERVAL);
      sendCtrl({ t: 'ping', ts: Date.now() });
      videoLogTick(true);
      clearTimer('vlog');
      st.timers.vlog = setInterval(videoLogTick, R.VIDEO_LOG_INTERVAL);
    };
    ch.onmessage = function (e) {
      var msg = R.parseJson(e.data);
      if (!msg || typeof msg.t !== 'string') return;
      switch (msg.t) {
        case 'displays': onDisplays(msg); break;
        case 'clip': onRemoteClip(msg.text); break;
        case 'clip-caps': st.peerClip = true; break;
        case 'toast': if (msg.msg) toast(peerText(msg.code, msg.args, String(msg.msg)), 4000); break;
        case 'abr': if (typeof msg.bitrate === 'number' && typeof msg.ceiling === 'number') onAbr(msg); break;
        // Rust 被控端每 10 秒发一次：抓屏路径（DXGI / GDI…）与抓屏、编码帧率，写进下一行 [视频] 日志方便排查帧率低
        case 'host-stats': st.hostStats = msg; break;
        case 'ssh-pair-result': onSshPairResult(msg); break;
        // 被控端的 NAT 类型（锥形可打洞 / 对称型打不通 / 有没有公网 IPv6），排查「为什么走了中转」
        case 'nat': if (msg.nat && typeof msg.nat === 'object') { st.peerNat = msg.nat; vlog('[ICE] 对方网络', String(msg.nat.label || msg.nat.kind || '未知'), '映射', (msg.nat.mapped || []).join(' / ') || '无', 'IPv6', msg.nat.ipv6 ? '有公网地址' : '无'); } break; // i18n-ignore
        case 'cur': onRemoteCursor(msg); break;
        case 'cur-caps': onCursorCaps(msg); break;
        case 'res-list': onResList(msg); break;
        case 'res-result': onResResult(msg); break;
        case 'ping': sendCtrl({ t: 'pong', ts: msg.ts }); break;
        case 'pong':
          if (typeof msg.ts === 'number') { st.rttApp = R.rttDisplay(st.rttHist, Date.now() - msg.ts); renderRtt(); }
          break;
        default: break;
      }
    };
    ch.onclose = function () {
      if (st.ctrl !== ch || st.phase === 'ended') return;
      // 稍等片刻，通常 bye 会带着更准确的原因先到
      setTimer('ctrlClosed', function () {
        if (st.phase !== 'ended') end('peer-closed', { fromPeer: true });
      }, 1200);
    };
  }

  /** 每 10 秒记一行：接收/解码帧率、码率、分辨率、卡顿、丢包、对方光标更新频率（写进 logs/ppdesk.log） */
  function videoLogTick(baseline) {
    var pc = st.pc;
    if (!pc) return;
    pc.getStats().then(function (report) {
      if (st.pc !== pc) return;
      var cur = R.pickVideoStats(report, 'inbound');
      var prev = st.vlog;
      st.vlog = { stats: cur, cursor: st.curCount };
      if (baseline === true || !prev || !prev.stats.has) return;
      var hs = st.hostStats;
      var hostPart = hs ? '被控端 抓屏 ' + String(hs.cap || '?') + ' ' + hs.capFps + 'fps 编码 ' + hs.encFps + 'fps ' + String(hs.encoder || '') + // i18n-ignore
        (hs.latAvg != null ? ' 发送延迟 平均 ' + hs.latAvg + 'ms 最大 ' + hs.latMax + 'ms' : '') : ''; // i18n-ignore
      var line = R.formatVideoLog(prev.stats, cur, 'inbound', { cursor: st.curCount - prev.cursor });
      vlog('[视频]', line, '画质', st.quality, hostPart); // i18n-ignore
      // 同一行也发给被控端记进它的日志（手机上的日志不好取；旧版被控端不认识 vdiag，忽略）
      sendCtrl({ t: 'vdiag', line: String(line).slice(0, R.VDIAG_MAX) });
    }).catch(function () { /* ignore */ });
  }

  function onDisplays(msg) {
    if (!Array.isArray(msg.list)) return;
    var prev = st.currentDisplay;
    st.displays = msg.list;
    st.currentDisplay = msg.current;
    renderDisplays();
    renderResMenu();
    if (prev != null && String(prev) !== String(msg.current)) toast(t('已切换到 {name}', { name: displayName(msg.current) }));
  }

  // ================================================================ 分辨率

  /** 分辨率失败原因（显示时才 t()，不在模块加载时求值） */
  function resReasonLabel(reason) {
    switch (reason) {
      case 'rdp': return t('对方正在被远程桌面（RDP）登录，分辨率由远程桌面决定，无法修改');
      case 'old': return t('对方版本过旧，不支持');
      case 'no-device': return t('找不到对方的这个显示器，无法修改分辨率');
      case 'error': return t('读取对方支持的分辨率失败');
      case 'bad-mode': return t('对方显示器不支持这个分辨率');
      case 'failed': return t('对方系统拒绝了修改');
      case 'busy': return t('对方正在修改分辨率，请稍候再试');
      default: return t('对方系统不支持修改分辨率');
    }
  }

  function resReasonText(reason, msg) {
    var text = resReasonLabel(reason);
    if (!msg || (reason !== 'failed' && reason !== 'error')) return text;
    // msg 可能是 PowerShell 的原始报错（英文、带路径），菜单 / 提示里只露个开头，完整内容在对方日志里
    msg = String(msg).replace(/\s+/g, ' ').trim();
    if (msg.length > 60) msg = msg.slice(0, 60) + '…';
    return t('{text}（{msg}）', { text: text, msg: msg });
  }

  function sizeText(o) { return o ? o.w + '×' + o.h : ''; }

  function onResList(msg) {
    clearTimer('resOld');
    if (!msg.loading) clearTimer('resRetry');
    if (msg.loading) {
      if (st.res.status === 'unknown') st.res.status = 'loading';
    } else {
      st.res.data = {
        supported: !!msg.supported,
        reason: typeof msg.reason === 'string' ? msg.reason : '',
        msg: typeof msg.msg === 'string' ? msg.msg.slice(0, 200) : '',
        // 对方发来的数据只取整数宽高、最多 80 档（与被控端发送上限一致），防止异常数据拖垮菜单
        modes: Array.isArray(msg.modes) ? msg.modes.slice(0, 80).filter(function (m) {
          return m && Number.isInteger(m.w) && Number.isInteger(m.h) && m.w > 0 && m.h > 0 && m.w <= 16384 && m.h <= 16384;
        }).map(function (m) { return { w: m.w, h: m.h, cur: !!m.cur, rec: !!m.rec }; }) : [],
        current: msg.current && msg.current.w > 0 ? msg.current : null,
        original: msg.original && msg.original.w > 0 ? msg.original : null
      };
      st.res.status = msg.supported ? 'ok' : 'unsupported';
    }
    renderResMenu();
  }

  function onResResult(msg) {
    clearTimer('resBusy');
    st.res.busy = false;
    if (msg.ok) {
      toast(msg.reset ? t('已恢复对方原来的分辨率') : t('已把对方分辨率改为 {size}，断开连接后会自动恢复', { size: msg.w + '×' + msg.h }), 4000);
    } else {
      var why = resReasonText(msg.reason, peerText(msg.code, msg.args, msg.msg));
      toast(msg.reset ? t('恢复对方分辨率失败：{msg}', { msg: why }) : t('修改对方分辨率失败：{msg}', { msg: why }), 5000);
    }
    renderResMenu();
  }

  /** 「匹配本地窗口」的目标：不超过本窗口（放不下时用本地屏幕）尺寸、宽高比最接近的一档 */
  function resMatchTarget() {
    var d = st.res.data;
    if (!d || !d.modes.length) return null;
    return R.pickMatch(d.modes, window.innerWidth, window.innerHeight) ||
      R.pickMatch(d.modes, window.screen.width, window.screen.height) ||
      d.modes.reduce(function (a, b) { return a.w * a.h <= b.w * b.h ? a : b; });
  }

  function menuEl(tag, cls, text) {
    var el = document.createElement(tag);
    el.className = cls;
    if (text != null) el.textContent = text;
    return el;
  }

  function menuItem(attrs, label, small, opts) {
    opts = opts || {};
    var b = menuEl('button', 'menu-item' + (opts.selected ? ' selected' : ''));
    Object.keys(attrs).forEach(function (k) { b.dataset[k] = attrs[k]; });
    b.appendChild(menuEl('span', 'check'));
    b.appendChild(document.createTextNode(label));
    if (small) b.appendChild(menuEl('small', opts.smallClass || '', small));
    if (opts.disabled) b.disabled = true;
    if (opts.title) b.title = opts.title;
    return b;
  }

  function currentDisplayInfo() {
    for (var i = 0; i < st.displays.length; i++) {
      if (String(st.displays[i].id) === String(st.currentDisplay)) return st.displays[i];
    }
    return null;
  }

  /** 工具栏分辨率按钮只显示短写法（1080p / 1440p…），完整值在悬停提示里 */
  function shortRes(w, h) {
    if (!w || !h) return t('分辨率');
    var map = { 720: '720p', 1080: '1080p', 1440: '1440p', 2160: '2160p' };
    return Object.prototype.hasOwnProperty.call(map, h) ? map[h] : w + '×' + h;
  }

  function renderResMenu() {
    var list = $('res-list');
    if (!list) return;
    list.innerHTML = '';
    var r = st.res;
    var d = r.data;
    list.appendChild(menuEl('div', 'menu-title', t('对方屏幕分辨率（修改对方系统设置）')));
    if (r.status === 'unknown' || r.status === 'loading') {
      list.appendChild(menuEl('div', 'menu-note', t('正在读取对方支持的分辨率…')));
    } else if (r.status === 'old') {
      list.appendChild(menuEl('div', 'menu-note warn', resReasonLabel('old')));
    } else if (r.status === 'unsupported') {
      list.appendChild(menuEl('div', 'menu-note warn', resReasonText(d && d.reason, d && d.msg)));
      // 读取失败 / 一时没对上显示器可能是临时的（如首次运行 PowerShell 超时），给个重试入口
      if (d && (d.reason === 'error' || d.reason === 'no-device')) {
        list.appendChild(menuItem({ res: 'retry' }, t('重新读取'), null, {}));
      }
    } else {
      var match = resMatchTarget();
      list.appendChild(menuItem({ res: 'match' }, t('匹配本地窗口'), match ? sizeText(match) : t('无合适的档位'), {
        disabled: r.busy || !match,
        title: t('选一个不超过本窗口大小、宽高比最接近的分辨率，画面不用缩放')
      }));
      if (d.original) {
        list.appendChild(menuItem({ res: 'reset' }, t('恢复原分辨率'), sizeText(d.original), { disabled: r.busy }));
      }
      list.appendChild(menuEl('div', 'menu-sep'));
      var cur = d.modes.find(function (m) { return m.cur; }) || null;
      var resBtn = $('menu-res').querySelector('.tb-btn');
      $('tb-res-label').textContent = shortRes(cur ? cur.w : (st.res && st.res.current ? st.res.current.w : 0), cur ? cur.h : (st.res && st.res.current ? st.res.current.h : 0));
      resBtn.title = cur ? t('分辨率：当前 {size}（点击修改对方屏幕分辨率 / 传输清晰度）', { size: cur.w + ' × ' + cur.h }) : t('分辨率：修改对方屏幕分辨率 / 传输清晰度');
      d.modes.forEach(function (m) {
        var tags = [];
        if (m.cur) tags.push(t('当前'));
        if (m.rec) tags.push(t('推荐'));
        list.appendChild(menuItem({ res: m.w + 'x' + m.h }, m.w + ' × ' + m.h, tags.join(' · '), {
          selected: !!m.cur,
          disabled: r.busy,
          smallClass: m.cur ? 'tag-cur' : m.rec ? 'tag-rec' : ''
        }));
      });
      list.appendChild(menuEl('div', 'menu-note', r.busy ? t('正在修改对方分辨率…') : t('断开连接后自动恢复对方原来的分辨率')));
    }

    list.appendChild(menuEl('div', 'menu-sep'));
    list.appendChild(menuEl('div', 'menu-title', t('传输清晰度（只影响画面传输，不改对方系统）')));
    var old = r.status === 'old';
    if (old) list.appendChild(menuEl('div', 'menu-note warn', resReasonLabel('old')));
    var q = R.QUALITY[st.quality] || R.QUALITY.balanced;
    var src = currentDisplayInfo();
    var smalls = {
      auto: q.maxWidth ? t('跟随画质「{q}」，最宽 {w}', { q: tl(q.label), w: q.maxWidth }) : t('跟随画质「{q}」，不缩小', { q: tl(q.label) }),
      orig: src && src.width ? src.width + '×' + src.height : t('不缩小'),
      '1080': t('最高 1920×1080'),
      '720': t('最高 1280×720')
    };
    ['auto', 'orig', '1080', '720'].forEach(function (v) {
      list.appendChild(menuItem({ clarity: v }, tl(R.CLARITY[v].label), smalls[v], { selected: st.clarity === v, disabled: old }));
    });
  }

  function requestResolution(w, h) {
    if (st.res.busy || st.res.status !== 'ok') return;
    var cur = st.res.data && st.res.data.current;
    if (cur && cur.w === w && cur.h === h) { toast(t('对方已经是 {size}', { size: w + '×' + h })); return; }
    if (!sendCtrl({ t: 'res-set', w: w, h: h })) return;
    st.res.busy = true;
    setTimer('resBusy', function () { st.res.busy = false; renderResMenu(); }, RES_BUSY_MS);
    toast(t('正在把对方分辨率改为 {size}…', { size: w + '×' + h }), 2500);
    renderResMenu();
  }

  function onResMenuClick(key) {
    if (key === 'retry') {
      if (st.res.status !== 'unsupported' || !sendCtrl({ t: 'res-get' })) return;
      st.res.status = 'loading';
      // 对方没回（理论上不会）就回到原来的失败说明，避免一直「正在读取」
      setTimer('resRetry', function () {
        if (st.res.status === 'loading' && st.res.data) { st.res.status = 'unsupported'; renderResMenu(); }
      }, RES_BUSY_MS);
      toast(t('正在重新读取对方支持的分辨率…'), 2000);
      renderResMenu();
    } else if (key === 'match') {
      var m = resMatchTarget();
      if (m) requestResolution(m.w, m.h);
    } else if (key === 'reset') {
      if (st.res.busy || !sendCtrl({ t: 'res-reset' })) return;
      st.res.busy = true;
      setTimer('resBusy', function () { st.res.busy = false; renderResMenu(); }, RES_BUSY_MS);
      renderResMenu();
    } else {
      var p = /^(\d+)x(\d+)$/.exec(key);
      if (p) requestResolution(Number(p[1]), Number(p[2]));
    }
  }

  function setClarity(v, send) {
    if (!R.isClarity(v)) return;
    st.clarity = v;
    if (send) {
      sendCtrl({ t: 'clarity', v: v });
      try { localStorage.setItem(CLARITY_KEY + st.peerId, v); } catch (e) { /* ignore */ }
    }
    renderResMenu();
  }

  function loadClarity() {
    var v = null;
    try { v = localStorage.getItem(CLARITY_KEY + st.peerId); } catch (e) { /* ignore */ }
    setClarity(R.isClarity(v) ? v : 'auto', false);
  }

  function displayName(id) {
    for (var i = 0; i < st.displays.length; i++) {
      if (String(st.displays[i].id) === String(id)) return t('显示器 {n}', { n: i + 1 });
    }
    return t('显示器');
  }

  function renderDisplays() {
    var list = $('display-list');
    list.innerHTML = '';
    var title = document.createElement('div');
    title.className = 'menu-title';
    title.textContent = t('选择要查看的显示器');
    list.appendChild(title);
    if (!st.displays.length) {
      var em = document.createElement('div');
      em.className = 'menu-empty';
      em.textContent = t('暂无显示器信息');
      list.appendChild(em);
    }
    st.displays.forEach(function (d, i) {
      var b = document.createElement('button');
      b.className = 'menu-item' + (String(d.id) === String(st.currentDisplay) ? ' selected' : '');
      b.dataset.displayId = String(d.id);
      var check = document.createElement('span');
      check.className = 'check';
      b.appendChild(check);
      b.appendChild(document.createTextNode(d.primary ? t('显示器 {n}（主）', { n: i + 1 }) : t('显示器 {n}', { n: i + 1 })));
      var small = document.createElement('small');
      small.textContent = (d.width || '?') + '×' + (d.height || '?');
      b.appendChild(small);
      b.title = d.name || '';
      list.appendChild(b);
    });
    $('tb-display-label').textContent = st.displays.length > 1 ? displayName(st.currentDisplay) : t('显示器');
    // 只有一个显示器时不占工具栏位置
    $('menu-display').hidden = st.displays.length < 2;
  }

  // ================================================================ 剪贴板

  var clipTooBig = null; // 上次因过大没同步的内容，避免反复提示

  function syncClipboardToPeer() {
    if (!st.clipSync || !st.ctrl || st.ctrl.readyState !== 'open') return;
    ED.readClipboard().then(function (text) {
      // 文字为空：看看是不是图片或文件（截图、Finder / 资源管理器里复制的文件）
      if (typeof text !== 'string' || !text) { syncMediaToPeer(); return; }
      if (text === st.lastClip) return;
      if (!R.clipFits(text)) {
        if (clipTooBig !== text) toast(t('剪贴板内容过大（超过 {size}），未同步到对方', { size: R.formatBytes(R.CLIP_MAX) }));
        clipTooBig = text;
        return;
      }
      // 发送成功后才记为已同步，失败的下次还会再试
      if (sendCtrl({ t: 'clip', text: text })) st.lastClip = text;
    }).catch(function () { /* ignore */ });
  }

  /**
   * 本机剪贴板是图片或文件（文字为空时才看）：序号变了才读出来准备一批，排进发送队列（pumpFiles 里按顺序发，
   * 与用户选的文件共用 file 通道，不能交错）。对方没报 clip-caps（旧版本）或本端没有 Tauri 桥接时什么都不做。
   */
  function syncMediaToPeer() {
    if (clipApplying || !st.peerClip || !st.clipSync || !st.ctrl || st.ctrl.readyState !== 'open') return;
    if (typeof ED.clipProbe !== 'function') return;
    ED.clipProbe().then(function (p) {
      if (!p || p.seq === st.clipSeq) return;
      st.clipSeq = p.seq;
      if (!p.kind) return;
      return ED.clipPrepare().then(function (batch) {
        if (batch.skipped) toast(t('剪贴板里的 {n} 个文件夹暂不支持同步，已跳过', { n: Number(batch.skipped) }));
        clipJobs.push(batch);
        pumpFiles();
      }, function (err) {
        toast(t('剪贴板内容未同步：{msg}', { msg: (err && err.message) || err }));
      });
    }).catch(function () { /* ignore */ });
  }

  function onRemoteClip(text) {
    if (!st.clipSync || typeof text !== 'string') return;
    // 窗口在后台：先不动本机剪贴板（用户可能正在本机复制粘贴），切回来再定
    if (holdClip()) { clipPending = { text: text }; return; }
    applyRemoteText(text);
  }

  function applyRemoteText(text) {
    st.lastClip = text;
    ED.writeClipboard(text).catch(function () { /* ignore */ });
  }

  // ---- 失焦暂存：窗口在后台时收到对方的剪贴板，只留最新一份；切回时本机剪贴板没变才放进去，变了以本机为准
  var winFocused = document.hasFocus();
  var blurSeq = null;     // 失焦那一刻本机剪贴板序号
  var clipPending = null; // { text } 或 { batch }
  var focusChain = Promise.resolve();

  function holdClip() { return !winFocused && typeof ED.clipProbe === 'function'; }

  function probeSeq() {
    return ED.clipProbe().then(function (p) { return p ? p.seq : null; }, function () { return null; });
  }

  function onBlurClip() {
    if (typeof ED.clipProbe !== 'function') return;
    focusChain = focusChain.then(function () {
      return probeSeq().then(function (seq) { blurSeq = seq; });
    });
  }

  function onFocusClip() {
    focusChain = focusChain.then(async function () {
      var pend = clipPending;
      clipPending = null;
      if (pend && st.clipSync) {
        var seq = typeof ED.clipProbe === 'function' ? await probeSeq() : null;
        // 本机剪贴板在后台期间没变（或无法判断）：放进对方最新那份，只提示一次
        if (blurSeq == null || seq == null || seq === blurSeq) {
          if (pend.text != null) applyRemoteText(pend.text);
          else await finishClipBatch(pend.batch).catch(function (e) {
            toast(t('对方的剪贴板内容接收失败：{msg}', { msg: (e && e.message) || e }), 4000);
          });
          return;
        }
        // 本机复制过东西：丢掉暂存，下面把本机内容同步给对方
      }
      syncClipboardToPeer();
    }).catch(function () { /* ignore */ });
  }

  function setClipSync(on) {
    st.clipSync = !!on;
    $('btn-clip').classList.toggle('on', st.clipSync);
    $('btn-clip').title = st.clipSync ? t('剪贴板同步：已开启（点击关闭）') : t('剪贴板同步：已关闭（点击开启）');
    // 告诉被控端：关着就不发图片 / 文件（旧版本忽略）
    sendCtrl({ t: 'clip-sync', on: st.clipSync });
    if (st.clipSync) syncClipboardToPeer();
  }

  // ================================================================ 统计

  function renderRtt(statsRtt) {
    var rtt = st.rttApp != null ? st.rttApp : statsRtt;
    var el = $('st-rtt');
    if (rc.lostAt) { el.textContent = t('重连中'); el.className = 'warn'; return; }
    if (rtt == null) { el.textContent = '-- ms'; el.className = ''; return; }
    el.textContent = rtt + ' ms';
    el.className = rttTone(rtt);
  }

  /** 延迟颜色：<80 绿、80–150 黄、>150 红 */
  function rttTone(rtt) { return rtt < 80 ? 'good' : rtt <= 150 ? 'mid' : 'bad'; }

  /** 选中候选对对方地址的协议族：'IPv6' / 'IPv4' / '' */
  function pathFamily(s) {
    var sel = s && s.ice && s.ice.selected;
    var addr = (sel && sel.remote && sel.remote._addr) || (sel && sel.local && sel.local._addr) || '';
    return !addr ? '' : String(addr).indexOf(':') >= 0 ? 'IPv6' : 'IPv4';
  }

  /** 线路切换（直连 ↔ 中转）时提示一下；重连期间不提示 */
  function notePathSwitch(s, fam, rtt) {
    var kind = s.path ? (s.path.relay ? 'relay' : 'direct') : null;
    if (!kind || rc.lostAt) return;
    var prev = st.pathKind;
    st.pathKind = kind;
    if (!prev || prev === kind) return;
    var ms = rtt != null ? ' · ' + rtt + ' ms' : '';
    toast('⇄ ' + (kind === 'direct' ? t('已切换到直连') + (fam ? ' · ' + fam : '') : t('已切换到中转') + ' · ' + t('更稳定')) + ms, 3000);
  }

  /** 悬停工具栏延迟处弹出的线路详情 */
  function renderNetPop(s, fam, rtt) {
    var pop = $('net-pop');
    var rows = [];
    var sel = s.ice && s.ice.selected;
    if (s.path) {
      var how = s.path.relay ? t('服务器中转') + (s.path.protocol ? ' · ' + s.path.protocol.toUpperCase() : '') : t('点对点直连');
      rows.push([t('连接方式'), how + (fam ? ' · ' + fam : '')]);
    }
    rows.push([t('延迟'), rtt != null ? '<b class="' + rttTone(rtt) + '">' + rtt + ' ms</b>' : '--', true]);
    // 网络层 RTT（ICE 候选对的 STUN 往返，不经过两端程序排队）：和上面的延迟差得多，说明慢在程序里而不是网络
    if (s.rtt != null && s.rtt !== rtt) rows.push([t('网络往返'), s.rtt + ' ms']);
    var hs = st.hostStats;
    if (hs && hs.latAvg != null) rows.push([t('对方编码发送'), t('平均 {a} ms · 最大 {m} ms', { a: hs.latAvg, m: hs.latMax })]);
    if (sel && sel.local) rows.push([t('本机'), sel.local.net || sel.local.type]);
    if (sel && sel.remote) rows.push([t('对方'), sel.remote.net || sel.remote.type]);
    rows.push(null);
    rows.push([t('码率'), $('st-bitrate').textContent]);
    rows.push([t('画面'), $('st-res').textContent + ' · ' + $('st-fps').textContent]);
    pop.innerHTML = rows.map(function (r) {
      if (!r) return '<hr>';
      return '<div><span>' + esc(r[0]) + '</span><span>' + (r[2] ? r[1] : esc(r[1])) + '</span></div>';
    }).join('');
  }

  function onStats(s) {
    renderRtt(s.rtt);
    $('st-bitrate').textContent = R.formatBitrate(s.bitrate);
    $('st-res').textContent = s.width && s.height ? s.width + '×' + s.height : '--';
    $('st-fps').textContent = (s.fps || 0) + ' fps';
    // 工具栏只显示 连接方式 · 协议 · 延迟，其余放悬停弹出的详情
    var fam = pathFamily(s);
    var rtt = st.rttApp != null ? st.rttApp : s.rtt;
    // 重连中的统计还是旧候选对的，不显示
    renderPath(rc.lostAt ? null : s.path, s.rtt, fam);
    renderNetPop(s, fam, rtt);
    notePathSwitch(s, fam, rtt);
    logIceStats(s);
  }

  /** mac「同一局域网却走了中转」的系统提示框文案（标题、正文）；与 rtc-common 的 localNetworkPrompt 内容对应，这里用可翻译的模板拼 */
  function localNetworkDialog(path, appName) {
    var name = appName || t('PP远程');
    var paras = [
      t('你和对方的地址在同一网段（像在同一局域网），但本次连接走了中转服务器（延迟更高、画质受限）。'),
      t('如果两台电脑连的其实不是同一个网络（例如不同的 Wi-Fi），走中转是正常的，可以忽略这条提示。'),
      t('如果确实在同一网络，最常见的原因是 macOS 没有给「{name}」本地网络权限（重装或更新后系统会重新询问，点过「不允许」就会一直走中转）。', { name: name }),
      t('请在「系统设置 › 隐私与安全性 › 本地网络」里打开「{name}」，然后断开重新连接。', { name: name })
    ];
    if (path.proxy) paras.push(t('如果已经打开，可能是代理软件的 TUN / 增强模式（如 Clash）接管了局域网流量。'));
    return { title: t('局域网直连失败，已改走中转'), message: paras.join('\n\n') };
  }

  /** 同一局域网却走中转的一句话提示（与 rtc-common 的 lanHintShort 内容对应，分段翻译） */
  function lanHintToast(platform) {
    return t('双方地址在同一网段，但直连失败，已改走中转（延迟更高）。可能两台电脑不在同一个网络（如连了不同的 Wi-Fi）；') +
      (platform === 'mac' ?
        t('如果确实在同一网络，请在「系统设置 › 隐私与安全性 › 本地网络」里打开 PP远程，或关闭代理软件的 TUN 模式后重新连接') :
        t('如果确实在同一网络，可能是代理软件（TUN 模式）或防火墙拦截了局域网连接'));
  }

  /** 选中的候选对变化时记日志；首帧解码记时间；同一局域网却走中转时提示一次原因 */
  function logIceStats(s) {
    var key = R.selectedKey(s.ice);
    if (key && key !== iceDiag.key) {
      vlog('[ICE]', iceDiag.key ? '候选对变化' : '已连接', since(), R.formatIceSummary(s.ice)); // i18n-ignore
      iceDiag.key = key;
      // 告诉服务器这次是否走中转（服务器只统计走中转的会话，满了以后新连接只试直连）
      try { ED.sendSignal({ kind: 'relay', on: R.usesRelay(s.ice) }); } catch (e) { /* ignore */ }
    }
    if (!iceDiag.firstFrame && s.frames > 0) {
      iceDiag.firstFrame = true;
      vlog('首帧已解码', since(), (s.width || 0) + '×' + (s.height || 0)); // i18n-ignore
    }
    if (s.path && s.path.lanHint && !iceDiag.lanHintShown) {
      iceDiag.lanHintShown = true;
      toast(lanHintToast(R.detectPlatform()), 12000);
      vlog('[ICE] 同一局域网却走了中转', R.formatIceSummary(s.ice)); // i18n-ignore
      // mac：弹明显的提示框，带按钮直接打开「系统设置 › 隐私与安全性 › 本地网络」（Rust 版提供；Electron 版只有上面的小字提示）
      var lp = R.localNetworkPrompt(s.path, R.detectPlatform(), ED.appName);
      if (lp && typeof ED.promptLocalNetwork === 'function') {
        var dlg = localNetworkDialog(s.path, ED.appName);
        try { ED.promptLocalNetwork(dlg.title, dlg.message); } catch (e) { console.error(e); }
      }
    }
  }

  /** 连接类型短写法（工具栏）：直连 / 中转 / 中转 UDP；英文为 Direct / Relay / Relay UDP */
  function pathLabel(path) {
    var txt = R.pathText(path);
    var m = /^中转 (\w+)$/.exec(txt);
    return m ? t('中转') + ' ' + m[1] : t(txt);
  }

  /** 连接类型：直连（本地 host/srflx/prflx）或 中转（relay，附到 TURN 的协议 udp/tcp/tls） */
  function renderPath(path, rtt, fam) {
    var el = $('st-path');
    if (!path) { el.textContent = ''; el.className = 'path'; el.removeAttribute('title'); return; }
    // 原因写在悬停提示里；工具栏只放 ⚠，免得文字太长把「收起」等按钮挤到第二行
    el.textContent = pathLabel(path) + (fam ? ' · ' + fam : '') + (path.lanHint ? ' ⚠' : '');
    el.className = 'path ' + (path.relay ? 'relay' : 'direct');
    var tip = path.relay ?
      t('经 TURN 服务器中转') + (path.protocol ? t('（{proto}）', { proto: path.protocol.toUpperCase() }) : path.via === 'remote' ? t('（对方经中转）') : '') :
      t('点对点直连');
    tip += '\n' + t('本地候选：{local}，对方候选：{remote}', { local: path.localType || '?', remote: path.remoteType || '?' });
    if (rtt != null) tip += '\nRTT：' + rtt + ' ms';
    // 平时由悬停详情（#net-pop）展示；局域网异常时才用原生提示把原因说清楚
    if (path.lanHint) el.title = tip + '\n\n' + R.lanHintDetail(path, R.detectPlatform());
    else el.removeAttribute('title');
  }

  /** host 的弱网自适应码率状态：{auto, bitrate, ceiling, loss, rtt} */
  function onAbr(msg) {
    var el = $('st-abr');
    if (!msg.auto) { el.hidden = true; el.removeAttribute('title'); return; }
    el.hidden = false;
    var tip = t('网络不佳，被控端已自动把码率上限降到 {now}（当前画质上限 {cap}）', { now: R.formatBitrate(msg.bitrate), cap: R.formatBitrate(msg.ceiling) });
    if (typeof msg.loss === 'number') tip += '\n' + t('丢包率：{v}%', { v: (msg.loss * 100).toFixed(1) });
    if (typeof msg.rtt === 'number') tip += '\nRTT：' + msg.rtt + ' ms';
    tip += '\n' + t('网络恢复后会自动回升');
    el.title = tip;
  }

  // ================================================================ 坐标换算与鼠标

  /** 客户端坐标 → 远端显示器 0..1 坐标；考虑 object-fit:contain 黑边与原始大小滚动 */
  function mapPoint(clientX, clientY) {
    var p = R.mapToVideo(clientX, clientY, video.getBoundingClientRect(), video.videoWidth, video.videoHeight);
    if (!p) return null;
    // 只认可见区域（原始大小模式下画面可能超出窗口）
    var stageRect = $('stage').getBoundingClientRect();
    var visible = clientX >= stageRect.left && clientX < stageRect.right && clientY >= stageRect.top && clientY < stageRect.bottom;
    return { x: p.x, y: p.y, inside: visible && p.inside };
  }

  function clamp01(v) { return Math.min(1, Math.max(0, v)); }

  function isOverUi(target) {
    return !!(target && target.closest && target.closest('#toolbar-wrap, #transfers, #toasts, .panel-layer'));
  }

  function scheduleFlush() {
    if (!st.rafId) st.rafId = requestAnimationFrame(flushInput);
  }

  function flushInput() {
    st.rafId = 0;
    var wheel = !!(st.wheelX || st.wheelY);
    if (st.pendingMove) {
      // 滚轮作用在指针所在的窗口上：要滚动时位置经 ctrl 可靠发出，免得这次移动恰好丢了、滚到别的窗口
      sendMove(st.pendingMove, wheel);
      st.pendingMove = null;
    } else if (wheel) {
      settleMoveNow();
    }
    if (wheel) {
      sendInput({ t: 'wh', dx: Math.round(st.wheelX), dy: Math.round(st.wheelY) });
      st.wheelX = 0;
      st.wheelY = 0;
    }
    if (st.pan.vx || st.pan.vy) {
      var stage = $('stage');
      stage.scrollLeft += st.pan.vx;
      stage.scrollTop += st.pan.vy;
      st.rafId = requestAnimationFrame(flushInput);
    }
  }

  /** 按下 / 抬起鼠标键之前：把没发的移动经 ctrl 可靠发出，保证点击落在正确位置 */
  function flushMoveNow() {
    if (st.pendingMove) {
      sendMove(st.pendingMove, true);
      st.pendingMove = null;
    }
  }

  /** 最后一次经 input 通道发出的移动还没经 ctrl 补发过：现在补发（停下 MOVE_SETTLE_MS 后 / 滚轮前） */
  function settleMoveNow() {
    var msg = st.unsettledMove;
    st.unsettledMove = null;
    clearTimer('moveSettle');
    if (msg && st.mmSeq === msg.q) sendCtrl(msg);
  }

  function bindInput(ch) {
    st.input = ch;
    ch.onclose = function () { if (st.input === ch) st.input = null; };
  }

  /**
   * 发一次鼠标移动。没按着键时走 input 通道（快，可能丢），停下后经 ctrl 补发最后的位置；
   * 拖动中（按着键）和点击前走 ctrl（可靠、有序，拖动轨迹不缺点）。
   */
  function sendMove(p, reliable) {
    if (rc.lostAt) return;
    var seq = ++st.mmSeq;
    var msg = { t: 'mm', x: p.x, y: p.y, q: seq, fromPlatform: myPlatform };
    var fast = !reliable && st.pressedButtons.size === 0 && st.input && st.input.readyState === 'open';
    if (fast && R.sendJson(st.input, msg)) {
      st.unsettledMove = msg;
      setTimer('moveSettle', settleMoveNow, MOVE_SETTLE_MS);
    } else {
      st.unsettledMove = null;
      clearTimer('moveSettle');
      sendCtrl(msg);
    }
    st.lastSentMove = { x: p.x, y: p.y };
    st.lastMoveAt = Date.now();
    renderRemoteCursor();
  }

  // ================================================================ 对方光标

  function onRemoteCursor(msg) {
    st.curCount++;
    if (R.isCursorShape(msg.s) && msg.s !== st.remoteShape) {
      st.remoteShape = msg.s;
      applyPointer();
    }
    if (msg.hide) st.remoteCur = null;
    else if (isFinite(msg.x) && isFinite(msg.y)) st.remoteCur = { x: clamp01(Number(msg.x)), y: clamp01(Number(msg.y)) };
    else return;
    renderRemoteCursor();
  }

  // ================================================================ 本机指针

  /**
   * 画面上本机指针的样子：「只显示对方的指针」时隐藏（只看画面里对方的指针，一个指针）；
   * 「显示本机指针」或对方画面里不带指针时显示，形状跟随对方当前的指针形状（对方支持时）。
   */
  function applyPointer() {
    var hide = R.hideLocalPointer(st.cursorMode, st.curInFrame);
    // 黑边上：鼠标移动不发给对方、画面里的指针停在边上，这时再藏本机指针用户就找不到鼠标了，按普通箭头显示
    video.style.cursor = !st.pointerOnPicture ? 'default' : hide ? 'none' : R.cursorCss(st.remoteShape);
    document.body.classList.toggle('pointer-hidden', hide);
    renderCursorMenu();
  }

  function renderCursorMenu() {
    var forced = st.curInFrame === false;
    Array.prototype.forEach.call(document.querySelectorAll('[data-cursor-mode]'), function (b) {
      var m = b.dataset.cursorMode;
      b.classList.toggle('selected', (forced ? 'local' : st.cursorMode) === m);
      b.disabled = forced && m === 'remote';
    });
    var note = $('cursor-note');
    if (!note) return;
    if (forced) {
      note.textContent = t('对方画面里没有指针，只能显示本机指针。');
    } else if (st.cursorMode === 'remote') {
      note.textContent = t('只看画面里对方的指针（它就是你的鼠标），形状和对方一致；会比手上慢一个网络来回。');
    } else {
      note.textContent = st.remoteShape ?
        t('本机指针立即响应，形状跟随对方；画面里对方的指针会稍晚跟上，看起来是两个指针。') :
        t('本机指针立即响应；画面里对方的指针会稍晚跟上，看起来是两个指针。');
    }
  }

  function setCursorMode(mode, save) {
    if (!R.isCursorMode(mode)) return;
    st.cursorMode = mode;
    if (save) { try { localStorage.setItem(CURSOR_MODE_KEY, mode); } catch (e) { /* ignore */ } }
    applyPointer();
  }

  function onCursorCaps(msg) {
    st.curInFrame = msg.inFrame !== false;
    applyPointer();
  }

  /** 对方光标是否是对方自己（或对方的程序）移动的：离本地最后发出的位置较远，且本地鼠标最近没在动 */
  function remoteCursorIsTheirs() {
    var c = st.remoteCur;
    if (!c) return false;
    var m = st.lastSentMove;
    if (m && Math.abs(c.x - m.x) <= CURSOR_TOLERANCE && Math.abs(c.y - m.y) <= CURSOR_TOLERANCE) return false;
    var wait = st.lastMoveAt + CURSOR_OWN_MS - Date.now();
    if (wait > 0) {
      // 本地刚动过：先不画，等这段时间过去再看（期间可能没有新的光标消息）
      setTimer('cursorRecheck', renderRemoteCursor, wait + 20);
      return false;
    }
    return true;
  }

  /**
   * 画对方光标：抓屏画面不一定带光标（Windows 上常见），只动鼠标时画面也不会更新，
   * 所以对方自己移动鼠标时由控制端按被控端发来的坐标画出来；本地在操作时本地鼠标就是对方光标，不另画。
   */
  function renderRemoteCursor() {
    var el = $('remote-cursor');
    var show = st.phase === 'streaming' && remoteCursorIsTheirs();
    if (show) {
      var r = video.getBoundingClientRect();
      var p = R.videoToElement(st.remoteCur.x, st.remoteCur.y, r, video.videoWidth, video.videoHeight);
      var sr = $('stage').getBoundingClientRect();
      var x = p ? r.left + p.left : -1;
      var y = p ? r.top + p.top : -1;
      if (!p || x < sr.left || x >= sr.right || y < sr.top || y >= sr.bottom) {
        show = false;
      } else {
        el.style.transform = 'translate(' + Math.round(x) + 'px,' + Math.round(y) + 'px)';
      }
    }
    el.classList.toggle('show', show);
  }

  function updatePan(e) {
    st.pan.vx = 0;
    st.pan.vy = 0;
    if (st.scale !== 'original') return;
    var stage = $('stage');
    var r = stage.getBoundingClientRect();
    var edge = 28;
    var speed = 14;
    if (stage.scrollWidth > stage.clientWidth) {
      if (e.clientX - r.left < edge) st.pan.vx = -speed;
      else if (r.left + stage.clientWidth - e.clientX < edge) st.pan.vx = speed;
    }
    if (stage.scrollHeight > stage.clientHeight) {
      if (e.clientY - r.top < edge && !isOverUi(e.target)) st.pan.vy = -speed;
      else if (r.top + stage.clientHeight - e.clientY < edge) st.pan.vy = speed;
    }
    if (st.pan.vx || st.pan.vy) scheduleFlush();
  }

  window.addEventListener('mousemove', function (e) {
    if (st.phase !== 'streaming') return;
    var dragging = st.pressedButtons.size > 0;
    if (!dragging && isOverUi(e.target)) { st.pan.vx = st.pan.vy = 0; return; }
    updatePan(e);
    var p = mapPoint(e.clientX, e.clientY);
    var onPicture = !!(p && p.inside);
    if (onPicture !== st.pointerOnPicture) { st.pointerOnPicture = onPicture; applyPointer(); }
    if (!p) return;
    if (!p.inside && !dragging) return;
    st.pendingMove = { x: clamp01(p.x), y: clamp01(p.y) };
    scheduleFlush();
  });

  video.addEventListener('mousedown', function (e) {
    if (st.phase !== 'streaming' || e.button > 2) return;
    var p = mapPoint(e.clientX, e.clientY);
    if (!p || !p.inside) return;
    e.preventDefault();
    closeMenus();
    focusStage();
    st.pendingMove = { x: clamp01(p.x), y: clamp01(p.y) };
    flushMoveNow();
    st.pressedButtons.add(e.button);
    // n：连击次数（mac 被控端据此设置 clickState，才能识别双击）
    sendInput({ t: 'md', b: e.button, n: Math.max(1, Math.min(3, e.detail || 1)) });
  });

  window.addEventListener('mouseup', function (e) {
    if (!st.pressedButtons.has(e.button)) return;
    st.pressedButtons.delete(e.button);
    if (st.phase !== 'streaming') return;
    var p = mapPoint(e.clientX, e.clientY);
    if (p) st.pendingMove = { x: clamp01(p.x), y: clamp01(p.y) };
    flushMoveNow();
    sendInput({ t: 'mu', b: e.button });
  });

  // 鼠标侧键（后退/前进）会让页面导航，屏蔽
  window.addEventListener('auxclick', function (e) { if (st.phase === 'streaming') e.preventDefault(); });
  // 只在远程画面阶段屏蔽右键菜单（验证码输入框需要右键粘贴）
  window.addEventListener('contextmenu', function (e) {
    if (st.phase === 'streaming' || !(e.target && e.target.closest && e.target.closest('input'))) e.preventDefault();
  });

  video.addEventListener('wheel', function (e) {
    if (st.phase !== 'streaming') return;
    e.preventDefault();
    var p = mapPoint(e.clientX, e.clientY);
    if (!p || !p.inside) return;
    var k = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? window.innerHeight : 1;
    st.wheelX += e.deltaX * k;
    st.wheelY += e.deltaY * k;
    scheduleFlush();
  }, { passive: false });

  // ================================================================ 键盘

  var MODIFIER_CODES = { ShiftLeft: 1, ShiftRight: 1, ControlLeft: 1, ControlRight: 1, AltLeft: 1, AltRight: 1, MetaLeft: 1, MetaRight: 1, CapsLock: 1, Fn: 1 };

  function capturingKeys() {
    return st.phase === 'streaming';
  }

  window.addEventListener('keydown', function (e) {
    if (!capturingKeys()) return;
    e.preventDefault();
    e.stopPropagation();
    if (!e.code || e.code === 'Unidentified') return;
    closeMenus();
    if (isMacCapsLock(e)) { tapCapsLock(); return; }
    st.pressedKeys.add(e.code);
    sendInput({ t: 'kd', code: e.code, key: e.key || '' });
  }, true);

  // macOS 上 Chromium 对 CapsLock 只在开启时发 keydown、关闭时发 keyup，
  // 原样转发会让对方大小写状态错乱。每次都当成「按一下」发送，且不记入按下的键。
  function isMacCapsLock(e) {
    return myPlatform === 'mac' && e.code === 'CapsLock';
  }
  var lastCapsTap = 0;
  function tapCapsLock() {
    // 若这一版 Chromium 一次按键同时给了 keydown 和 keyup，只算一次
    var now = Date.now();
    if (now - lastCapsTap < 600) return;
    lastCapsTap = now;
    sendInput({ t: 'kd', code: 'CapsLock', key: 'CapsLock' });
    sendInput({ t: 'ku', code: 'CapsLock', key: 'CapsLock' });
  }

  window.addEventListener('keyup', function (e) {
    if (!capturingKeys()) return;
    e.preventDefault();
    e.stopPropagation();
    if (!e.code || e.code === 'Unidentified') return;
    if (isMacCapsLock(e)) { tapCapsLock(); return; }
    st.pressedKeys.delete(e.code);
    sendInput({ t: 'ku', code: e.code, key: e.key || '' });
    // macOS：按住 Cmd 时普通键不会触发 keyup，Cmd 抬起时补发
    if (myPlatform === 'mac' && (e.code === 'MetaLeft' || e.code === 'MetaRight')) {
      Array.from(st.pressedKeys).forEach(function (code) {
        if (MODIFIER_CODES[code]) return;
        st.pressedKeys.delete(code);
        sendInput({ t: 'ku', code: code, key: '' });
      });
    }
  }, true);

  function releaseAll() {
    var had = st.pressedKeys.size || st.pressedButtons.size;
    st.pressedKeys.clear();
    st.pressedButtons.clear();
    st.pan.vx = st.pan.vy = 0;
    if (st.ctrl && st.ctrl.readyState === 'open') sendInput({ t: 'release-all' });
    return had;
  }

  function onFocusChange(focused) {
    // window 的 focus/blur 和 ED.onWindowFocus 会各报一次，状态没变就不重复处理
    if (focused === winFocused) return;
    winFocused = focused;
    if (!focused) {
      releaseAll();
      onBlurClip();
    } else {
      onFocusClip();
    }
  }

  window.addEventListener('blur', function () { onFocusChange(false); });
  window.addEventListener('focus', function () { onFocusChange(true); });
  // 兜底：焦点事件漏报时，用户在窗口里点了鼠标 / 按了键就当作已回到前台
  window.addEventListener('pointerdown', function () { onFocusChange(true); }, true);
  window.addEventListener('keydown', function () { onFocusChange(true); }, true);
  document.addEventListener('visibilitychange', function () { if (document.hidden) releaseAll(); });
  if (ED && typeof ED.onWindowFocus === 'function') {
    ED.onWindowFocus(function (focused) { onFocusChange(!!focused); });
  }

  function focusStage() {
    if (document.activeElement && document.activeElement !== document.body && document.activeElement.blur) {
      document.activeElement.blur();
    }
  }

  // ================================================================ 工具栏

  function closeMenus() {
    var had = false;
    Array.prototype.forEach.call(document.querySelectorAll('.tb-item.open, .sub.open'), function (el) { el.classList.remove('open'); had = true; });
    if (had && typeof tbScheduleHide === 'function') tbScheduleHide();
  }

  function setQuality(level) {
    if (!R.isQuality(level)) return;
    st.quality = level;
    $('tb-quality-label').textContent = tl(R.QUALITY[level].label);
    Array.prototype.forEach.call(document.querySelectorAll('[data-quality]'), function (b) {
      b.classList.toggle('selected', b.dataset.quality === level);
    });
    renderResMenu();
  }

  function applyScale() {
    var stage = $('stage');
    stage.classList.toggle('original', st.scale === 'original');
    stage.classList.toggle('fit', st.scale === 'fit');
    $('tb-scale-label').textContent = st.scale === 'fit' ? t('适应窗口') : t('原始大小');
    $('btn-scale').classList.toggle('active', st.scale === 'original');
    if (st.scale === 'original' && video.videoWidth) {
      var dpr = window.devicePixelRatio || 1;
      video.style.width = Math.round(video.videoWidth / dpr) + 'px';
      video.style.height = Math.round(video.videoHeight / dpr) + 'px';
    } else {
      video.style.width = '';
      video.style.height = '';
      stage.scrollLeft = 0;
      stage.scrollTop = 0;
    }
    renderRemoteCursor();
  }

  function setFullScreen(on) {
    try { ED.setFullScreen(!!on); } catch (e) { /* ignore */ }
    st.fullscreen = !!on;
    document.body.classList.toggle('fullscreen', st.fullscreen);
    setTimeout(syncFullScreen, 400);
  }

  function syncFullScreen() {
    if (!ED || typeof ED.isFullScreen !== 'function') return;
    ED.isFullScreen().then(function (fs) {
      st.fullscreen = !!fs;
      document.body.classList.toggle('fullscreen', st.fullscreen);
      $('btn-fullscreen').title = st.fullscreen ? t('退出全屏') : t('全屏');
    }).catch(function () { /* ignore */ });
  }
  window.addEventListener('resize', function () {
    renderRemoteCursor();
    clearTimer('fsSync');
    st.timers.fsSync = setTimeout(syncFullScreen, 200);
  });

  // 快捷键菜单：按被控端系统给出常用组合（函数里求值，显示时才 t()，切换语言后取到的是当前语言）
  function comboGroups() {
    return {
      win: [
        { label: 'Ctrl + Alt + Del', keys: ['ControlLeft', 'AltLeft', 'Delete'] },
        { label: t('Win 键（开始菜单）'), keys: ['MetaLeft'] },
        { label: t('Win + D 显示桌面'), keys: ['MetaLeft', 'KeyD'] },
        { label: t('Win + E 文件资源管理器'), keys: ['MetaLeft', 'KeyE'] },
        { label: t('Win + L 锁定电脑'), keys: ['MetaLeft', 'KeyL'] },
        { label: t('Win + R 运行'), keys: ['MetaLeft', 'KeyR'] },
        { label: t('Alt + Tab 切换窗口'), keys: ['AltLeft', 'Tab'] },
        { label: t('Alt + F4 关闭窗口'), keys: ['AltLeft', 'F4'] },
        { label: t('Ctrl + Shift + Esc 任务管理器'), keys: ['ControlLeft', 'ShiftLeft', 'Escape'] },
        { label: t('PrintScreen 截屏'), keys: ['PrintScreen'] }
      ],
      mac: [
        { label: t('Cmd 键'), keys: ['MetaLeft'] },
        { label: t('Cmd + Space 聚焦搜索'), keys: ['MetaLeft', 'Space'] },
        { label: t('Cmd + Tab 切换应用'), keys: ['MetaLeft', 'Tab'] },
        { label: t('Cmd + Q 退出应用'), keys: ['MetaLeft', 'KeyQ'] },
        { label: t('Cmd + W 关闭窗口'), keys: ['MetaLeft', 'KeyW'] },
        { label: t('Cmd + Option + Esc 强制退出'), keys: ['MetaLeft', 'AltLeft', 'Escape'] },
        { label: t('Ctrl + Cmd + Q 锁定屏幕'), keys: ['ControlLeft', 'MetaLeft', 'KeyQ'] },
        { label: t('Cmd + Shift + 3 截屏'), keys: ['MetaLeft', 'ShiftLeft', 'Digit3'] },
        { label: t('Ctrl + ↑ 调度中心'), keys: ['ControlLeft', 'ArrowUp'] }
      ]
    };
  }

  function renderKeysMenu() {
    var list = $('keys-list');
    list.innerHTML = '';
    var combos = comboGroups();
    var groups = st.hostPlatform === 'win' ? ['win'] : st.hostPlatform === 'mac' ? ['mac'] : ['win', 'mac'];
    groups.forEach(function (g) {
      var title = document.createElement('div');
      title.className = 'menu-title';
      title.textContent = t('发送到对方（{platform}）', { platform: tl(R.platformLabel(g)) });
      list.appendChild(title);
      combos[g].forEach(function (c, i) {
        var b = document.createElement('button');
        b.className = 'menu-item';
        b.dataset.combo = g + ':' + i;
        var check = document.createElement('span');
        check.className = 'check';
        b.appendChild(check);
        b.appendChild(document.createTextNode(c.label));
        list.appendChild(b);
      });
    });
  }

  function sendCombo(group, idx) {
    var groups = comboGroups();
    var c = groups[group] && groups[group][idx];
    if (!c) return;
    // 菜单里的组合键本来就是按对方系统写的，fromPlatform 用对方系统，主进程就不会再做 Meta/Control 互换
    if (sendCtrl({ t: 'combo', keys: c.keys.slice(), fromPlatform: group })) toast(t('已发送 {label}', { label: c.label.split(' ').slice(0, 5).join(' ') }));
  }

  var toolbar = $('toolbar-wrap');
  // 工具栏按钮不抢焦点（保持键盘转发）
  toolbar.addEventListener('mousedown', function (e) { e.preventDefault(); });

  // ---------------------------------------------------------------- 工具栏自动收起
  // 出画面约 3 秒后自动收起成顶部中间的小把手；只有鼠标在把手上停一下（或点它）才展开——
  // 不再用「窗口顶部一整条」做热区，免得操作远端顶部（标签页、地址栏、菜单栏）时工具栏老是弹出来挡住（与 Electron 版 d5b7065 相同）。
  // 离开工具栏 1.5 秒后再收起；下拉菜单打开期间不收起；「固定工具栏」后不自动收起（记在 localStorage）。
  var TB_FIRST_HIDE_MS = 3000;
  var TB_LEAVE_HIDE_MS = 1500;
  var TB_HANDLE_DWELL_MS = 200; // 鼠标只是快速划过把手不展开
  var TB_PIN_KEY = 'ppdesk.viewer.toolbarPinned';
  var tbHover = false;
  var tbPinned = false;
  try { tbPinned = localStorage.getItem(TB_PIN_KEY) === '1'; } catch (e) { /* ignore */ }

  function tbCollapsed() { return toolbar.classList.contains('collapsed'); }
  function tbMenuOpen() { return !!document.querySelector('.tb-item.open'); }

  function tbShow() {
    clearTimer('tbHotzone');
    toolbar.classList.remove('collapsed');
  }
  function tbHide() {
    clearTimer('tbHide');
    clearTimer('tbHotzone');
    toolbar.classList.add('collapsed');
    closeMenus();
  }
  /** 稍后自动收起（固定、菜单打开、鼠标在工具栏上时不收） */
  function tbScheduleHide(ms) {
    clearTimer('tbHide');
    if (tbPinned || st.phase !== 'streaming' || tbCollapsed()) return;
    setTimer('tbHide', function () {
      if (tbPinned || tbHover || tbMenuOpen() || st.phase !== 'streaming') return;
      tbHide();
    }, ms || TB_LEAVE_HIDE_MS);
  }
  function tbSetPinned(on) {
    tbPinned = !!on;
    try { localStorage.setItem(TB_PIN_KEY, tbPinned ? '1' : '0'); } catch (e) { /* ignore */ }
    var b = $('btn-pin');
    b.classList.toggle('active', tbPinned);
    b.setAttribute('aria-pressed', tbPinned ? 'true' : 'false');
    b.title = tbPinned ? t('取消固定（工具栏会自动收起）') : t('固定工具栏（不自动收起）');
    if (tbPinned) clearTimer('tbHide');
    else if (!tbHover) tbScheduleHide();
  }
  /** 进入远程画面：先完整显示，约 3 秒后收起 */
  function tbOnStreaming() {
    tbShow();
    tbScheduleHide(TB_FIRST_HIDE_MS);
  }
  tbSetPinned(tbPinned);
  (function () {
    var m = null;
    try { m = localStorage.getItem(CURSOR_MODE_KEY); } catch (e) { /* ignore */ }
    setCursorMode(R.isCursorMode(m) ? m : R.CURSOR_MODE_DEFAULT, false);
  })();

  ['toolbar', 'toolbar-handle'].forEach(function (id) {
    $(id).addEventListener('mouseenter', function () {
      tbHover = true;
      clearTimer('tbHide');
      if (id === 'toolbar-handle') {
        setTimer('tbHotzone', function () {
          if (st.phase !== 'streaming' || !tbCollapsed()) return;
          tbShow();
        }, TB_HANDLE_DWELL_MS);
      }
    });
    $(id).addEventListener('mouseleave', function () {
      tbHover = false;
      if (id === 'toolbar-handle') clearTimer('tbHotzone');
      tbScheduleHide();
    });
  });
  // 鼠标离开窗口（比如移到别的程序）：mouseleave 不一定触发，补一次
  document.addEventListener('mouseleave', function () {
    if (tbHover) { tbHover = false; tbScheduleHide(); }
  });


  toolbar.addEventListener('click', function (e) {
    // 「更多」里的子菜单标题：点一下展开 / 收起（鼠标移上去也会展开），菜单本身不关
    var subHead = e.target.closest('[data-sub]');
    if (subHead) {
      var sub = subHead.parentElement;
      var subOpen = sub.classList.contains('open');
      Array.prototype.forEach.call(document.querySelectorAll('.sub.open'), function (el) { el.classList.remove('open'); });
      if (!subOpen) sub.classList.add('open');
      return;
    }
    var menuBtn = e.target.closest('[data-menu]');
    if (menuBtn) {
      var item = menuBtn.parentElement;
      var wasOpen = item.classList.contains('open');
      closeMenus();
      if (!wasOpen) { item.classList.add('open'); clearTimer('tbHide'); }
      return;
    }
    var q = e.target.closest('[data-quality]');
    if (q) {
      closeMenus();
      setQuality(q.dataset.quality);
      sendCtrl({ t: 'quality', level: st.quality });
      toast(t('画质已切换为「{name}」', { name: tl(R.QUALITY[st.quality].label) }));
      return;
    }
    var cm = e.target.closest('[data-cursor-mode]');
    if (cm) {
      closeMenus();
      if (cm.disabled) return;
      if (cm.dataset.cursorMode !== st.cursorMode) {
        setCursorMode(cm.dataset.cursorMode, true);
        toast(st.cursorMode === 'remote' ? t('已改为只显示对方的指针') : t('已改为显示本机指针'));
      }
      return;
    }
    var rs = e.target.closest('[data-res]');
    if (rs) {
      closeMenus();
      onResMenuClick(rs.dataset.res);
      return;
    }
    var cl = e.target.closest('[data-clarity]');
    if (cl) {
      closeMenus();
      if (cl.dataset.clarity !== st.clarity) {
        setClarity(cl.dataset.clarity, true);
        toast(t('传输清晰度已切换为「{name}」', { name: tl(R.CLARITY[st.clarity].label) }));
      }
      return;
    }
    var d = e.target.closest('[data-display-id]');
    if (d) {
      closeMenus();
      if (String(d.dataset.displayId) !== String(st.currentDisplay)) {
        // 显示器 id 可能是数字或字符串，按 displays 列表里原始类型发回
        var target = st.displays.find(function (x) { return String(x.id) === d.dataset.displayId; });
        sendCtrl({ t: 'switch-display', id: target ? target.id : d.dataset.displayId });
        toast(t('正在切换显示器…'), 1500);
      }
      return;
    }
    var combo = e.target.closest('[data-combo]');
    if (combo) {
      closeMenus();
      var parts = combo.dataset.combo.split(':');
      sendCombo(parts[0], Number(parts[1]));
      return;
    }
    var act = e.target.closest('[data-action]');
    if (!act) return;
    closeMenus();
    switch (act.dataset.action) {
      case 'scale':
        st.scale = st.scale === 'fit' ? 'original' : 'fit';
        applyScale();
        break;
      case 'fullscreen':
        setFullScreen(!st.fullscreen);
        break;
      case 'clip':
        setClipSync(!st.clipSync);
        toast(st.clipSync ? t('剪贴板同步已开启') : t('剪贴板同步已关闭'));
        break;
      case 'file':
        $('file-input').click();
        break;
      case 'ssh':
        sshPair();
        break;
      case 'disconnect':
        disconnect();
        break;
      case 'collapse':
        tbHide();
        break;
      case 'expand':
        tbShow();
        break;
      case 'pin':
        tbSetPinned(!tbPinned);
        toast(tbPinned ? t('工具栏已固定，不再自动收起') : t('已取消固定，工具栏会自动收起'), 1500);
        break;
      default:
        break;
    }
  });

  document.addEventListener('mousedown', function (e) {
    if (!e.target.closest || !e.target.closest('.tb-item')) closeMenus();
  });

  /* ---------- SSH 配对：给对方电脑一把专用密钥，配对后直接用 ssh 命令登录 ---------- */
  var sshKeyInfo = null, sshWait = 0;
  if (ED.sshKey && $('btn-ssh')) $('btn-ssh').hidden = false;

  function sshDialog(title, html, buttons) {
    var old = document.querySelector('.ssh-dlg-mask');
    if (old) old.remove();
    var mask = document.createElement('div');
    mask.className = 'ssh-dlg-mask';
    mask.innerHTML = '<div class="ssh-dlg" role="dialog" aria-modal="true"><h3></h3><div class="ssh-dlg-body"></div><div class="ssh-dlg-foot"></div></div>';
    mask.querySelector('h3').textContent = title;
    mask.querySelector('.ssh-dlg-body').innerHTML = html;
    var foot = mask.querySelector('.ssh-dlg-foot');
    (buttons || [{ text: t('关闭') }]).forEach(function (b) {
      var el = document.createElement('button');
      el.className = 'ssh-btn' + (b.primary ? ' primary' : '');
      el.textContent = b.text;
      el.onclick = function () { if (!b.keep) mask.remove(); if (b.onClick) b.onClick(); };
      foot.appendChild(el);
    });
    document.body.appendChild(mask);
    return mask;
  }
  function esc(s) { return String(s).replace(/[&<>"]/g, function (c) { return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]; }); }

  function sshPair() {
    if (!st.ctrl || st.ctrl.readyState !== 'open') { toast(t('连接建立后才能配对')); return; }
    ED.sshKey(st.peerId).then(function (k) {
      sshKeyInfo = k;
      sendCtrl({ t: 'ssh-pair', name: k.name || '', key: k.publicKey });
      sshDialog(t('SSH 配对'), '<p>' + t('已向对方发送配对请求，请对方在电脑上弹出的窗口里选择「仅 24 小时」或「一直允许」。') + '</p>' +
        '<p class="ssh-note">' + t('私钥只保存在你这台电脑上，不会发给对方。') + '</p>', [{ text: t('取消'), onClick: function () { clearTimeout(sshWait); } }]);
      clearTimeout(sshWait);
      sshWait = setTimeout(function () {
        sshDialog(t('SSH 配对'), '<p>' + t('对方没有回应。可能对方没有在 60 秒内选择，或者对方的 PP远程 版本较旧、不支持 SSH 配对。') + '</p>');
      }, 95000);
    }, function (e) {
      toast(t('准备密钥失败：{msg}', { msg: (e && e.message) || e }), 4000);
    });
  }

  function onSshPairResult(m) {
    clearTimeout(sshWait);
    if (!m.ok) {
      var why = peerText(m.code, m.args, m.reason === 'denied' ? t('对方拒绝了 SSH 配对。') :
        m.reason === 'unsupported' ? t('对方的 PP远程 不支持 SSH 配对（需要新版，且对方是 Windows 或 Mac）。') :
        m.reason === 'invalid' ? t('密钥格式不正确，请重试。') : t('配对没有完成：{reason}', { reason: m.reason || t('未知原因') }));
      sshDialog(t('SSH 配对'), '<p>' + esc(why) + '</p>');
      return;
    }
    var key = sshKeyInfo ? sshKeyInfo.keyPath : '';
    var labels = { lan: t('局域网'), public4: t('公网 IPv4'), public6: t('公网 IPv6') };
    var rows = (m.rows || []).map(function (r) {
      var cmd = String(r.command || '').replace(/^ssh /, 'ssh -i "' + key + '" ');
      return '<div class="ssh-row"><small>' + esc(labels[r.kind] || r.kind) + '</small><code>' + esc(cmd) + '</code>' +
        '<button class="ssh-btn" data-copy="' + esc(cmd) + '">' + t('复制') + '</button></div>';
    }).join('');
    var valid = m.expiresAt ? t('授权 24 小时内有效，到期自动失效。') : t('对方选择了一直允许，可以随时在对方电脑上撤销。');
    var html = '<p>' + t('配对成功。{valid}', { valid: valid }) + '</p>' + (m.running ?
      (rows ? '<p>' + t('在终端里运行下面的命令即可登录（同一局域网优先用内网地址）：') + '</p>' + rows : '<p>' + t('没有检测到可用的地址，请确认双方网络能直接互通。') + '</p>') :
      '<p>' + t('对方电脑还没开启 SSH。请让对方在 PP远程 首页点「开启 SSH」，再重新配对一次即可拿到连接命令。') + '</p>') +
      '<p class="ssh-note">' + t('私钥：{key}', { key: esc(key) }) + '</p>';
    var dlg = sshDialog(t('SSH 配对成功'), html);
    Array.prototype.forEach.call(dlg.querySelectorAll('[data-copy]'), function (b) {
      b.onclick = function () {
        Promise.resolve(ED.writeClipboard(b.getAttribute('data-copy'))).then(function () { toast(t('已复制')); });
      };
    });
  }

  function disconnect() {
    releaseAll();
    try { ED.close('user'); } catch (e) { /* ignore */ }
  }

  // 连接流程卡片里的按钮
  $('panel').addEventListener('click', function (e) {
    var act = e.target.closest('[data-action]');
    if (!act) return;
    if (act.dataset.action === 'close') {
      try { ED.close(st.phase === 'ended' ? 'ended' : 'user-cancel'); } catch (err) { /* ignore */ }
    } else if (act.dataset.action === 'reconnect') {
      reconnect();
    } else if (act.dataset.action === 'diag') {
      copyDiag();
    }
  });

  /** 复制诊断信息（发给客服排查连接失败） */
  function copyDiag() {
    var lines = [
      'PPDesk viewer diag',
      'time: ' + new Date().toISOString(),
      'reason: ' + (st.endReason || ''),
      'app: ' + ((ED && ED.appName) || ''),
      'platform: ' + myPlatform + ' / ' + (navigator.userAgent || ''),
      'peer: ' + (query.peerId || '') + ' (' + (st.hostPlatform || '?') + ')',
      'online: ' + rc.online + ', relayFull: ' + !!st.relayFull
    ];
    var p = ED && ED.writeClipboard ? ED.writeClipboard(lines.join('\n')) : null;
    Promise.resolve(p).then(function () { toast(t('诊断信息已复制'), 2000); }, function () { toast(t('复制失败'), 2000); });
  }

  /**
   * 重新连接：重新加载本窗口。主进程监听到 viewer 页面再次加载后，会结束旧会话、
   * 生成新的 connId 并重新发起 connect（URL 里的旧 connId 不再使用，以 getSession 为准）。
   * 如果主进程已不认识这个窗口，getSession 会失败，页面提示用户回主界面重新连接。
   */
  function reconnect() {
    $('btn-reconnect').disabled = true;
    window.location.reload();
  }

  // ================================================================ 文件发送

  var transfers = [];
  var sendingFiles = false;

  function bindFile(ch) {
    st.file = ch;
    ch.binaryType = 'arraybuffer';
    ch.onopen = function () { pumpFiles(); };
    ch.onmessage = function (e) {
      if (typeof e.data !== 'string') { clipRecvBytes(e.data); return; }
      var msg = R.parseJson(e.data);
      if (!msg) return;
      // 被控端发来的剪贴板图片 / 文件（带 clip 字段的 file-start / file-end）
      if (msg.t === 'file-start' && msg.clip) { clipRecvStart(msg); return; }
      if (msg.t === 'file-end' && clipIn && msg.id === clipIn.id) { clipRecvEnd(); return; }
      if (msg.t === 'file-pause' || msg.t === 'file-resume') { R.setFilePaused(ch, msg.t === 'file-pause'); return; }
      if (msg.t !== 'file-done') return;
      var tf = transfers.find(function (x) { return x.id === msg.id; });
      if (!tf) return;
      vlog('file-done', tf.name, msg.path ? 'ok' : 'fail ' + (msg.code || msg.error || '')); // i18n-ignore
      if (msg.path) {
        tf.status = 'done';
        tf.path = msg.path;
        toast(t('「{name}」已发送到对方', { name: tf.name }));
      } else {
        tf.status = 'failed';
        tf.error = peerText(msg.code, msg.args, msg.error || t('对方保存失败'));
      }
      renderTransfer(tf);
    };
    ch.onclose = function () { failPendingTransfers(t('连接已断开')); };
  }

  /** drop：拖进远程画面时松开的位置（当前显示器上 0..1），被控端按它找落点处的文件夹；点「发送文件」选的没有 */
  function enqueueFiles(fileList, drop) {
    var files = Array.prototype.slice.call(fileList || []);
    vlog('file-enqueue n=' + files.length, 'phase=' + st.phase, 'ch=' + (st.file ? st.file.readyState : '-')); // i18n-ignore
    if (st.phase !== 'streaming') return;
    if (!files.length) return;
    files.forEach(function (f) {
      var tf = { id: R.uuid(), file: f, name: f.name, size: f.size, sent: 0, status: 'queued', path: '', error: '', el: null, drop: drop || null };
      transfers.push(tf);
      renderTransfer(tf);
    });
    $('transfers').classList.add('show');
    pumpFiles();
  }

  // ================================================================ 剪贴板图片 / 文件（与被控端互相同步）
  // 发：syncMediaToPeer 准备好一批 → clipJobs → pumpFiles 里和用户选的文件一样走 file 通道（file-start 带 clip 字段）。
  // 收：被控端的文件按 file-start 的 clip 攒在内存里，file-end 时交给 Rust 存进暂存目录；整批齐了 clipApply 放进本机剪贴板。

  /** 等待发送的批次（clipPrepare 的结果：{bid, kind, items:[{name,size}]}） */
  var clipJobs = [];
  /** 正在收的一个文件：{id, index, name, size, parts, got, drop} */
  var clipIn = null;
  /** 正在收的一批：{bid, kind, count, total, names, done, failed} */
  var clipBatch = null;
  /** 收完的文件逐个交给 Rust 存盘（串行） */
  var clipPutChain = Promise.resolve();
  /** 正在把收到的内容写进本机剪贴板：这段时间不检查剪贴板（否则会把刚写进去的当成新内容发回去） */
  var clipApplying = false;
  /** 单次 clipPut 的字节数（Tauri 请求体大小的保守上限） */
  var CLIP_PUT_PIECE = 4 * 1024 * 1024;

  /** 把 Rust 端暂存的第 index 个文件伪装成 File（R.sendFile 只用 name / size / slice().arrayBuffer()），字节按需从 Rust 读 */
  function clipFileLike(batch, index) {
    var it = batch.items[index];
    return {
      name: it.name,
      size: it.size,
      slice: function (a, b) {
        return { arrayBuffer: function () { return ED.clipReadRange(batch.bid, index, a, b - a); } };
      }
    };
  }

  async function sendClipBatch(batch, ch) {
    var n = batch.items.length;
    toast(batch.kind === 'img' ? t('正在把剪贴板图片发送到对方…') : t('正在把剪贴板文件发送到对方…'), 2000);
    for (var i = 0; i < n; i++) {
      try {
        await R.sendFile(ch, clipFileLike(batch, i), {
          id: R.uuid(),
          extra: { clip: { bid: batch.bid, kind: batch.kind, index: i, count: n } }
        });
      } catch (e) {
        toast(t('剪贴板内容发送失败：{msg}', { msg: (e && e.message) || e }), 4000);
        return;
      }
    }
  }

  /** 收到被控端的 file-start（带 clip）：同一批的文件共用一个 clipBatch；超过上限或同步已关闭的整批丢弃 */
  function clipRecvStart(msg) {
    var m = msg.clip || {};
    var size = Number(msg.size) || 0;
    if (!clipBatch || clipBatch.bid !== String(m.bid)) {
      clipBatch = { bid: String(m.bid), kind: m.kind, count: Number(m.count) || 0, total: 0, names: [], done: 0, failed: false };
    }
    clipBatch.total += size;
    var limit = m.kind === 'img' ? R.CLIP_IMG_MAX : R.CLIP_FILES_MAX;
    var drop = !st.clipSync || clipBatch.failed;
    if (!drop && clipBatch.total > limit) {
      clipBatch.failed = true;
      drop = true;
      toast(m.kind === 'img' ? t('对方的剪贴板图片过大（超过 10 MB），未同步') : t('对方的剪贴板文件总大小超过 100 MB，未同步'), 4000);
    }
    clipIn = { id: msg.id, index: Number(m.index) || 0, name: String(msg.name || ''), size: size, parts: [], got: 0, drop: drop };
  }

  function clipRecvBytes(buf) {
    if (!clipIn || clipIn.drop) return;
    clipIn.parts.push(buf);
    clipIn.got += buf.byteLength;
    if (clipIn.got > clipIn.size) {
      clipIn.drop = true;
      if (clipBatch) clipBatch.failed = true;
      toast(t('对方的剪贴板内容数据异常，未同步'), 4000);
    }
  }

  function clipRecvEnd() {
    var cur = clipIn;
    clipIn = null;
    if (!cur || !clipBatch || cur.drop) return;
    var batch = clipBatch;
    if (cur.got !== cur.size) {
      batch.failed = true;
      toast(t('对方的剪贴板内容接收不完整，未同步'), 4000);
      return;
    }
    var all = new Uint8Array(cur.got);
    var off = 0;
    cur.parts.forEach(function (p) { all.set(new Uint8Array(p), off); off += p.byteLength; });
    cur.parts = null;
    // 按顺序一个个交给 Rust 存盘（前一个没完成不开始下一个）
    clipPutChain = clipPutChain.then(function () { return clipPutItem(batch, cur.index, cur.name, all); });
  }

  async function clipPutItem(batch, index, name, bytes) {
    if (batch.failed) return;
    try {
      var len = bytes.byteLength;
      var off = 0;
      do {
        var piece = bytes.subarray(off, Math.min(len, off + CLIP_PUT_PIECE));
        await ED.clipPut(batch.bid, index, off, piece);
        off += piece.byteLength;
      } while (off < len);
      batch.names[index] = name;
      batch.done++;
      if (batch.done === batch.count) {
        // 窗口在后台：先暂存（Rust 那边的暂存目录只留最新一批，正好对应），切回来再定
        if (holdClip()) clipPending = { batch: batch };
        else await finishClipBatch(batch);
      }
    } catch (e) {
      batch.failed = true;
      toast(t('对方的剪贴板内容接收失败：{msg}', { msg: (e && e.message) || e }), 4000);
    }
  }

  /** 整批收齐：放进本机剪贴板（图片 / 文件列表），记下序号，避免又被当成新内容发回去 */
  async function finishClipBatch(batch) {
    if (!st.clipSync) return;
    clipApplying = true;
    try {
      st.clipSeq = await ED.clipApply(batch.bid, batch.kind, batch.names);
    } finally {
      clipApplying = false;
    }
    toast(batch.kind === 'img' ? t('已把对方的图片放进本机剪贴板，可直接粘贴') : t('已把对方的文件放进本机剪贴板，可直接粘贴'), 3000);
  }

  async function pumpFiles() {
    if (sendingFiles) return;
    sendingFiles = true;
    try {
      for (;;) {
        // 剪贴板图片 / 文件排在前面（通常是用户刚做的事）；和用户选的文件共用一个通道，必须串行
        if (clipJobs.length && st.file && st.file.readyState === 'open') {
          await sendClipBatch(clipJobs.shift(), st.file);
          continue;
        }
        var tf = transfers.find(function (x) { return x.status === 'queued'; });
        if (!tf) break;
        var ch = st.file;
        if (!ch || ch.readyState !== 'open') break;
        tf.status = 'sending';
        renderTransfer(tf);
        vlog('file-send', tf.name, tf.size); // i18n-ignore
        try {
          await R.sendFile(ch, tf.file, {
            id: tf.id,
            // 老版被控端不认 drop，照旧存「下载」
            extra: tf.drop ? { drop: tf.drop } : null,
            onProgress: function (sent) { tf.sent = sent; renderTransfer(tf); }
          });
          if (tf.status === 'sending') {
            tf.status = 'waiting';
            renderTransfer(tf);
          }
          vlog('file-sent', tf.name); // i18n-ignore
        } catch (e) {
          tf.status = 'failed';
          tf.error = (e && e.message) || t('发送失败');
          renderTransfer(tf);
          vlog('file-send-failed', tf.name, (e && e.message) || e); // i18n-ignore
        }
        tf.file = null;
      }
    } finally {
      sendingFiles = false;
    }
  }

  function failPendingTransfers(why) {
    clipJobs.length = 0;
    transfers.forEach(function (tf) {
      if (tf.status === 'queued' || tf.status === 'sending' || tf.status === 'waiting') {
        tf.status = 'failed';
        tf.error = why;
        tf.file = null;
        renderTransfer(tf);
      }
    });
  }

  function renderTransfer(tf) {
    if (!tf.el) {
      tf.el = document.createElement('div');
      tf.el.className = 'tf';
      tf.el.innerHTML = '<div class="tf-row"><span class="tf-name"></span><span class="tf-size"></span></div>' +
        '<div class="tf-bar"><span></span></div><div class="tf-status"></div>';
      tf.el.querySelector('.tf-name').textContent = tf.name;
      tf.el.querySelector('.tf-name').title = tf.name;
      tf.el.querySelector('.tf-size').textContent = R.formatBytes(tf.size);
      $('transfers-list').appendChild(tf.el);
    }
    var pct = tf.size ? Math.floor((tf.sent / tf.size) * 100) : (tf.status === 'queued' ? 0 : 100);
    if (tf.status === 'done') pct = 100;
    tf.el.className = 'tf ' + tf.status;
    tf.el.querySelector('.tf-bar span').style.width = pct + '%';
    var text;
    switch (tf.status) {
      case 'queued': text = t('等待发送…'); break;
      case 'sending': text = t('发送中 {pct}%（{sent} / {size}）', { pct: pct, sent: R.formatBytes(tf.sent), size: R.formatBytes(tf.size) }); break;
      case 'waiting': text = t('等待对方保存…'); break;
      case 'done': text = t('已保存到对方：{path}', { path: tf.path }); break;
      case 'failed': text = t('失败：{error}', { error: tf.error }); break;
      default: text = '';
    }
    var s = tf.el.querySelector('.tf-status');
    s.textContent = text;
    s.title = text;
  }

  $('transfers-clear').addEventListener('click', function () {
    transfers = transfers.filter(function (tf) {
      if (tf.status === 'done' || tf.status === 'failed') {
        if (tf.el && tf.el.parentNode) tf.el.parentNode.removeChild(tf.el);
        return false;
      }
      return true;
    });
    if (!transfers.length) $('transfers').classList.remove('show');
  });

  $('file-input').addEventListener('change', function (e) {
    enqueueFiles(e.target.files);
    e.target.value = '';
  });

  // 拖拽发送
  var dragDepth = 0;
  var dragIdle = null;
  function hasFiles(e) {
    var types = e.dataTransfer && e.dataTransfer.types;
    return !!types && Array.prototype.indexOf.call(types, 'Files') >= 0;
  }
  function dragOff() {
    dragDepth = 0;
    clearTimeout(dragIdle);
    document.body.classList.remove('dragging');
  }
  window.addEventListener('dragenter', function (e) {
    e.preventDefault();
    if (st.phase !== 'streaming' || !hasFiles(e)) return;
    dragDepth++;
    document.body.classList.add('dragging');
  });
  window.addEventListener('dragover', function (e) {
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = st.phase === 'streaming' ? 'copy' : 'none';
    // 拖动中 dragover 会不停地来；一段时间没来了（拖拽被取消、拖到窗口外但没收到 dragleave）就收起提示，免得一直挡着画面
    clearTimeout(dragIdle);
    dragIdle = setTimeout(dragOff, 1000);
  });
  window.addEventListener('dragleave', function (e) {
    e.preventDefault();
    dragDepth = Math.max(0, dragDepth - 1);
    if (!dragDepth) dragOff();
  });
  window.addEventListener('drop', function (e) {
    e.preventDefault();
    dragOff();
    var dt = e.dataTransfer;
    vlog('drop phase=' + st.phase, 'ch=' + (st.file ? st.file.readyState : '-'), // i18n-ignore
      'types=' + (dt ? Array.prototype.join.call(dt.types || [], ',') : '-'), // i18n-ignore
      'files=' + (dt && dt.files ? dt.files.length : '-'), 'items=' + (dt && dt.items ? dt.items.length : '-')); // i18n-ignore
    if (st.phase !== 'streaming' || !dt) return;
    var files = [];
    var skippedDir = false;
    var items = dt.items;
    var list = dt.files;
    for (var i = 0; i < list.length; i++) {
      var entry = items && items[i] && items[i].webkitGetAsEntry ? items[i].webkitGetAsEntry() : null;
      if (entry && entry.isDirectory) { skippedDir = true; continue; }
      files.push(list[i]);
    }
    // 有的来源 files 是空的、文件只在 items 里
    if (!files.length && !skippedDir && items) {
      for (var j = 0; j < items.length; j++) {
        if (items[j].kind !== 'file') continue;
        var f = items[j].getAsFile && items[j].getAsFile();
        if (f) files.push(f);
      }
    }
    if (skippedDir) toast(t('暂不支持发送文件夹，请压缩后再发送'));
    if (!files.length) {
      if (!skippedDir) toast(t('没有拿到拖入的文件，请从访达拖入，或点工具栏的「发送文件」'), 4000);
      return;
    }
    if (!st.file || st.file.readyState !== 'open') { toast(t('文件通道尚未就绪，请稍后再试')); return; }
    // 松开的位置在远程画面上：对方把文件存到那里的文件夹（资源管理器窗口 / 桌面），鼠标也移过去
    var p = mapPoint(e.clientX, e.clientY);
    var drop = p && p.inside ? { x: clamp01(p.x), y: clamp01(p.y) } : null;
    if (drop) sendMove(drop, true);
    vlog('drop-at', drop ? drop.x.toFixed(3) + ',' + drop.y.toFixed(3) : '-'); // i18n-ignore
    enqueueFiles(files, drop);
  });

  // ================================================================ 信令

  function onSignal(data) {
    if (!data || typeof data !== 'object') return;
    switch (data.kind) {
      case 'challenge':
        if (st.phase === 'connecting' || st.phase === 'auth' || (st.phase === 'waiting' && st.autoAuth)) onChallenge(data);
        break;
      case 'auth-result':
        // 用保存的密码自动认证时 viewer 停在「等待」页
        if (st.phase === 'auth' || st.phase === 'connecting' || (st.phase === 'waiting' && st.autoAuth)) onAuthResult(data);
        break;
      case 'offer':
        onOffer(data).catch(function (e) { console.error(e); });
        break;
      case 'ice':
        onRemoteIce(data.candidate);
        break;
      case 'relay-full':
        st.relayFull = true;
        vlog('服务器中转名额已满，本次只试直连'); // i18n-ignore
        break;
      case 'connect-error':
        end(data.reason || 'offline', { fromPeer: true });
        break;
      case 'bye':
        end(data.reason || 'peer-closed', { fromPeer: true });
        break;
      case 'toast':
        if (data.msg) toast(String(data.msg), 4000);
        break;
      default:
        break;
    }
  }

  // ================================================================ 启动

  function init() {
    Array.prototype.forEach.call(document.querySelectorAll('.peer-id-text'), function (el) {
      el.textContent = R.formatId(st.peerId);
    });
    renderPeerName();
    setPhase('connecting');
    setClipSync(true);
    setQuality('balanced');
    renderKeysMenu();
    renderDisplays();
    renderResMenu();
    refreshSubmit();

    if (!ED) {
      end('session-missing', { fromPeer: true, detail: t('窗口缺少 ppdesk 接口。') });
      return;
    }
    // 先订阅信令，避免 challenge 在 getSession 返回前到达而丢失
    ED.onSignal(onSignal);
    updateTitle(t('正在连接'));
    setTimer('connect', function () { if (st.phase === 'connecting') end('timeout'); }, CONNECT_TIMEOUT);

    st.sessionPromise = Promise.resolve().then(function () { return ED.getSession(); }).then(function (s) {
      if (!s || !s.connId) throw new Error('no session');
      st.session = s;
      if (s.peerId) st.peerId = String(s.peerId);
      if (s.peerName && !st.hostName) st.hostName = String(s.peerName);
      if (R.isQuality(s.defaultQuality)) setQuality(s.defaultQuality);
      loadClarity();
      Array.prototype.forEach.call(document.querySelectorAll('.peer-id-text'), function (el) {
        el.textContent = R.formatId(st.peerId);
      });
      renderPeerName();
      updateTitle(st.phase === 'connecting' ? t('正在连接') : '');
      return s;
    }).catch(function (e) {
      console.error('[viewer] getSession 失败', e);
      end('session-missing', { fromPeer: true });
      return null;
    });
    syncFullScreen();
  }

  init();
})();
