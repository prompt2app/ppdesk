/*
 * PP远程 Rust 版：window.ppdesk 桥接（唯一手写的前端文件）。
 * 按窗口类型（window.__PPDESK_BOOT__.kind，由 Rust 在创建窗口时注入）实现与 Electron preload 相同的接口：
 *   app     → src/preload/app-preload.js
 *   viewer  → src/preload/viewer-preload.js
 *   overlay → src/preload/overlay-preload.js
 * 全部经 window.__TAURI__.core.invoke / 当前窗口的 listen 与 Rust 通信；参数校验在 Rust 里做。
 */
(function () {
  'use strict';
  var T = window.__TAURI__;
  var boot = window.__PPDESK_BOOT__ || {};
  if (!T || !T.core) {
    console.error('[bridge] Tauri API 不可用');
    return;
  }
  var kind = boot.kind || 'app';
  var platform = boot.platform || 'mac';

  function toError(e) {
    if (e instanceof Error) return e;
    return new Error(typeof e === 'string' ? e : (e && e.message) || String(e));
  }
  /** 等价于 ipcRenderer.invoke：返回 Promise，失败时 reject 一个 Error */
  function call(cmd, args) {
    return T.core.invoke(cmd, args || {}).catch(function (e) { throw toError(e); });
  }
  /** 等价于 ipcRenderer.send：不等结果 */
  function fire(cmd, args) {
    T.core.invoke(cmd, args || {}).catch(function (e) { origError('[bridge] ' + cmd + ' 失败：', e); });
  }
  function currentWin() {
    return T.webviewWindow && T.webviewWindow.getCurrentWebviewWindow ? T.webviewWindow.getCurrentWebviewWindow() : null;
  }
  /** 只收发给本窗口的事件；返回同步的取消函数（与 Electron preload 一致） */
  function subscribe(event, cb, onReady) {
    if (typeof cb !== 'function') return function () {};
    var cancelled = false;
    var unlisten = null;
    var w = currentWin();
    var p = w ? w.listen(event, function (e) { cb(e.payload); }) : T.event.listen(event, function (e) { cb(e.payload); });
    p.then(function (u) {
      if (cancelled) { u(); return; }
      unlisten = u;
      if (onReady) onReady();
    }).catch(function (e) { origError('[bridge] 订阅 ' + event + ' 失败：', e); });
    return function () {
      cancelled = true;
      if (unlisten) { unlisten(); unlisten = null; }
    };
  }

  // ---- 页面日志写进 logs/ppdesk.log（PAGE [kind] level msg） ----
  var origError = console.error.bind(console);
  ['log', 'info', 'warn', 'error'].forEach(function (level) {
    var orig = console[level].bind(console);
    console[level] = function () {
      orig.apply(null, arguments);
      try {
        var msg = Array.prototype.map.call(arguments, function (a) {
          if (a instanceof Error) return a.stack || a.message;
          if (typeof a === 'object') { try { return JSON.stringify(a); } catch (_) { return String(a); } }
          return String(a);
        }).join(' ');
        T.core.invoke('log_page', { level: level, msg: msg.slice(0, 4000) }).catch(function () {});
      } catch (_) { /* ignore */ }
    };
  });
  window.addEventListener('error', function (e) { console.error('pageerror', e.message, e.filename + ':' + e.lineno); });
  window.addEventListener('unhandledrejection', function (e) { console.error('unhandledrejection', e.reason && (e.reason.message || e.reason)); });

  // ---- .drag 区域 / 提示条拖动窗口（对应 Electron 的 -webkit-app-region: drag）：只在左键按下时 startDragging ----
  document.addEventListener('mousedown', function (e) {
    if (e.button !== 0 || !e.target || !e.target.closest) return;
    var d = e.target.closest('.drag, #bar');
    if (!d || e.target.closest('button, input, label, select, textarea, a, .pill-group')) return;
    var w = currentWin();
    if (w && w.startDragging) w.startDragging().catch(function () {});
  });
  // 提示条：Windows 的 WebView2 会把 overlay.css 里的 -webkit-app-region: drag 当成标题栏，
  // 在上面右键弹出系统窗口菜单（还原 / 移动 / 大小 / 关闭 Alt+F4），收不到页面的 contextmenu（我们的「隐藏 / 断开」菜单）。
  // 拖动已由上面的 startDragging 实现，这里把提示条的 app-region 关掉（overlay.css 是从 Electron 同步的生成物，不能手改）
  if (kind === 'overlay') {
    var noDrag = document.createElement('style');
    noDrag.textContent = '.bar, .mini, .bar * { -webkit-app-region: no-drag !important; }';
    (document.head || document.documentElement).appendChild(noDrag);
  }


  // ---- 原生控制端（SPEC-RS §18）：页面里的 RTCPeerConnection / RTCDataChannel 垫片 ----
  // 收到 {kind:'offer', native:true} 时（Rust 已用 webrtc-rs 建好连接、发了 answer），把 window.RTCPeerConnection 换成 NativePeer：
  // viewer.js 不用改，它照常 new RTCPeerConnection、设描述、绑定 DataChannel；画面由 Rust 用 Metal 画在透明 WebView 下面，
  // #video 元素只负责占位（尺寸、事件），页面按它的位置报告布局。收到普通 offer（含 SDP）时恢复浏览器自己的实现（WebView 播放）。
  function createNativeShim() {
    var OrigPC = window.RTCPeerConnection;
    var mode = false;
    var current = null;
    var CHUNK_FLUSH = 256 * 1024;
    var EVENTS = ['native:state', 'native:ice', 'native:dc-open', 'native:dc-msg', 'native:dc-close', 'native:video', 'native:first-frame', 'native:net-changed'];

    var style = document.createElement('style');
    style.textContent =
      'html.ppdesk-native:has(body.state-streaming),' +
      'html.ppdesk-native body.state-streaming,' +
      'html.ppdesk-native body.state-streaming #stage,' +
      'html.ppdesk-native body.state-streaming #video{background:transparent!important}';
    (document.head || document.documentElement).appendChild(style);

    function b64ToBuf(b64) {
      var bin = atob(b64);
      var u = new Uint8Array(bin.length);
      for (var i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
      return u.buffer;
    }
    function fireHandler(target, name, ev) {
      try { target.dispatchEvent(ev); } catch (e) { origError('[native] 事件处理出错', e); }
      var h = target['on' + name];
      if (typeof h === 'function') {
        try { h.call(target, ev); } catch (e) { origError('[native] on' + name + ' 出错', e); }
      }
    }

    class NativeDataChannel extends EventTarget {
      constructor(peer, info) {
        super();
        this._peer = peer;
        this.label = String(info.label || '');
        this.id = info.id;
        this.ordered = info.ordered !== false;
        this.maxRetransmits = info.maxRetransmits == null ? null : info.maxRetransmits;
        this.maxPacketLifeTime = null;
        this.protocol = '';
        this.negotiated = false;
        this.readyState = 'connecting';
        this.binaryType = 'arraybuffer';
        this.bufferedAmountLowThreshold = 0;
        this.onopen = this.onmessage = this.onclose = this.onerror = this.onbufferedamountlow = null;
        this._chain = Promise.resolve();
        this._inflight = 0;      // 已交给 Rust、还没返回的字节
        this._rust = 0;          // Rust 侧（SCTP）报告的缓冲字节
        this._bin = [];
        this._binBytes = 0;
        this._binTimer = 0;
        this._lowTimer = 0;
      }
      get bufferedAmount() { return this._inflight + this._rust + this._binBytes; }
      _open() {
        if (this.readyState !== 'connecting') return;
        this.readyState = 'open';
        fireHandler(this, 'open', new Event('open'));
        // 页面晚接上时，dc-open 与随后的消息一起排队交来：open 在下一轮事件循环才触发，之间的消息先攒着，这里按序补发
        var pend = this._pending || [];
        this._pending = null;
        for (var i = 0; i < pend.length && this.readyState === 'open'; i++) this._message(pend[i]);
      }
      _closed() {
        if (this.readyState === 'closed') return;
        this.readyState = 'closed';
        this._bin = [];
        this._binBytes = 0;
        clearInterval(this._lowTimer);
        fireHandler(this, 'close', new Event('close'));
      }
      _message(d) {
        if (this.readyState === 'connecting') { (this._pending = this._pending || []).push(d); return; }
        if (this.readyState !== 'open') return;
        var data = typeof d.text === 'string' ? d.text : b64ToBuf(d.b64 || '');
        fireHandler(this, 'message', new MessageEvent('message', { data: data }));
      }
      _queue(bytes, fn) {
        var ch = this;
        ch._inflight += bytes;
        // ctrl / file 有序可靠：一个接一个交给 Rust，保证顺序；input 无序不可靠，直接发
        var run = function () {
          return fn().then(function (n) {
            ch._inflight -= bytes;
            if (typeof n === 'number') ch._rust = n;
            ch._checkLow();
          }, function (e) {
            ch._inflight -= bytes;
            if (ch.readyState === 'open') console.warn('[native] 通道 ' + ch.label + ' 发送失败', e && e.message ? e.message : e);
          });
        };
        if (!this.ordered) { run(); return; }
        this._chain = this._chain.then(run);
      }
      _flushBin() {
        clearTimeout(this._binTimer);
        this._binTimer = 0;
        if (!this._binBytes) return;
        var total = this._binBytes;
        var out = new Uint8Array(total);
        var off = 0;
        this._bin.forEach(function (b) { out.set(new Uint8Array(b), off); off += b.byteLength; });
        this._bin = [];
        this._binBytes = 0;
        var label = this.label;
        this._queue(total, function () {
          return T.core.invoke('native_dc_send_bin', out, { headers: { 'ppdesk-ch': label } });
        });
      }
      send(data) {
        if (this.readyState !== 'open') throw new DOMException('RTCDataChannel.readyState is not \'open\'', 'InvalidStateError');
        var label = this.label;
        if (typeof data === 'string') {
          this._flushBin();
          this._queue(data.length, function () { return T.core.invoke('native_dc_send', { ch: label, text: data }); });
          return;
        }
        var buf = null;
        if (data instanceof ArrayBuffer) buf = data;
        else if (ArrayBuffer.isView(data)) buf = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength);
        if (!buf) throw new TypeError('NativeDataChannel 只支持字符串和 ArrayBuffer');
        this._bin.push(buf);
        this._binBytes += buf.byteLength;
        if (this._binBytes >= CHUNK_FLUSH) this._flushBin();
        else if (!this._binTimer) {
          var ch = this;
          this._binTimer = setTimeout(function () { ch._binTimer = 0; ch._flushBin(); }, 0);
        }
      }
      close() { this._closed(); }
      /** 缓冲降到阈值以下时发 bufferedamountlow（Rust 侧的缓冲靠轮询更新） */
      _checkLow() {
        var ch = this;
        if (ch.bufferedAmount <= ch.bufferedAmountLowThreshold) {
          if (ch._wasHigh) {
            ch._wasHigh = false;
            clearInterval(ch._lowTimer);
            ch._lowTimer = 0;
            fireHandler(ch, 'bufferedamountlow', new Event('bufferedamountlow'));
          }
          return;
        }
        ch._wasHigh = true;
        if (ch._lowTimer || ch.readyState !== 'open') return;
        ch._lowTimer = setInterval(function () {
          if (ch.readyState !== 'open') { clearInterval(ch._lowTimer); ch._lowTimer = 0; return; }
          T.core.invoke('native_dc_buffered', { ch: ch.label }).then(function (n) {
            ch._rust = n;
            ch._checkLow();
          }).catch(function () { /* ignore */ });
        }, 30);
      }
    }

    class NativePeer extends EventTarget {
      constructor() {
        super();
        var self = this;
        current = this;
        this.connectionState = 'new';
        this.iceConnectionState = 'new';
        this.iceGatheringState = 'complete';
        this.signalingState = 'stable';
        this.localDescription = null;
        this.remoteDescription = null;
        this.onconnectionstatechange = this.oniceconnectionstatechange = this.onicegatheringstatechange = null;
        this.onicecandidate = this.onicecandidateerror = this.ondatachannel = this.ontrack = null;
        this._channels = {};
        this._closedFlag = false;
        this._attached = false;
        this._early = [];
        this._size = null;
        this._stats = null;
        this._video = document.getElementById('video');
        this._layoutKey = '';
        var ready = EVENTS.map(function (ev) {
          return new Promise(function (resolve) {
            self._unsubs = self._unsubs || [];
            self._unsubs.push(subscribe(ev, function (d) { self._live(ev, d); }, resolve));
          });
        });
        Promise.all(ready).then(function () { return call('native_attach'); }).then(function (queued) {
          if (self._closedFlag) return;
          (queued || []).forEach(function (q) { self._handle(q.e, q.d); });
          self._attached = true;
          var early = self._early;
          self._early = [];
          early.forEach(function (x) { self._handle(x[0], x[1]); });
        }).catch(function (e) { console.error('[native] 接入原生会话失败', e && e.message ? e.message : e); });
        this._startLayout();
      }
      _live(ev, d) {
        if (this._closedFlag) return;
        if (!this._attached) { this._early.push([ev, d]); return; }
        this._handle(ev, d);
      }
      _handle(ev, d) {
        if (this._closedFlag) return;
        var self = this;
        d = d || {};
        if (ev === 'native:state') {
          this.connectionState = String(d.connectionState || this.connectionState);
          fireHandler(this, 'connectionstatechange', new Event('connectionstatechange'));
        } else if (ev === 'native:ice') {
          this.iceConnectionState = String(d.iceConnectionState || this.iceConnectionState);
          fireHandler(this, 'iceconnectionstatechange', new Event('iceconnectionstatechange'));
        } else if (ev === 'native:dc-open') {
          if (this._channels[d.label]) return;
          var ch = new NativeDataChannel(this, d);
          this._channels[ch.label] = ch;
          var e = new Event('datachannel');
          e.channel = ch;
          fireHandler(this, 'datachannel', e);
          setTimeout(function () { if (!self._closedFlag) ch._open(); }, 0);
        } else if (ev === 'native:dc-msg') {
          var c = this._channels[d.label];
          if (c) c._message(d);
        } else if (ev === 'native:dc-close') {
          var c2 = this._channels[d.label];
          if (c2) { delete this._channels[d.label]; c2._closed(); }
        } else if (ev === 'native:video') {
          this._setVideoSize(d.width | 0, d.height | 0);
        } else if (ev === 'native:net-changed') {
          // 本机换了网络：原生侧已请被控端重新协商，页面据此显示「本机网络已切换，正在重新连接…」
          window.dispatchEvent(new CustomEvent('ppdesk-net-changed', { detail: d }));
        }
      }
      _setVideoSize(w, h) {
        var v = this._video;
        if (!v || !w || !h) return;
        var first = !this._size;
        this._size = { w: w, h: h };
        if (first) {
          var self = this;
          Object.defineProperty(v, 'videoWidth', { configurable: true, get: function () { return self._size ? self._size.w : 0; } });
          Object.defineProperty(v, 'videoHeight', { configurable: true, get: function () { return self._size ? self._size.h : 0; } });
          Object.defineProperty(v, 'getVideoPlaybackQuality', {
            configurable: true,
            value: function () {
              var s = self._stats || {};
              return { totalVideoFrames: s.framesDecoded || 0, droppedVideoFrames: s.framesDropped || 0, corruptedVideoFrames: 0, creationTime: performance.now() };
            },
          });
          ['loadedmetadata', 'loadeddata', 'playing'].forEach(function (n) { v.dispatchEvent(new Event(n)); });
        }
        v.dispatchEvent(new Event('resize'));
        this._scheduleLayout();
      }
      _restoreVideo() {
        var v = this._video;
        if (!v) return;
        delete v.videoWidth;
        delete v.videoHeight;
        delete v.getVideoPlaybackQuality;
      }
      // ---- 布局：#video 的位置交给 Rust（画面按 object-fit: contain 画在这个框里） ----
      _startLayout() {
        var self = this;
        var v = this._video;
        if (!v) return;
        this._ro = new ResizeObserver(function () { self._scheduleLayout(); });
        this._ro.observe(v);
        this._ro.observe(document.documentElement);
        this._mo = new MutationObserver(function () { self._scheduleLayout(); });
        this._mo.observe(document.body, { attributes: true, attributeFilter: ['class'] });
        var stage = document.getElementById('stage');
        if (stage) this._mo.observe(stage, { attributes: true, attributeFilter: ['class', 'style'] });
        this._mo.observe(v, { attributes: true, attributeFilter: ['style', 'class'] });
        this._onScroll = function () { self._scheduleLayout(); };
        document.addEventListener('scroll', this._onScroll, true);
        window.addEventListener('resize', this._onScroll);
        this._layoutTimer = setInterval(function () { self._sendLayout(); }, 500);
        this._scheduleLayout();
      }
      _scheduleLayout() {
        var self = this;
        if (this._raf || this._closedFlag) return;
        this._raf = requestAnimationFrame(function () { self._raf = 0; self._sendLayout(); });
        // 窗口在后台时 rAF 不跑：兜底
        setTimeout(function () { if (self._raf) { cancelAnimationFrame(self._raf); self._raf = 0; self._sendLayout(); } }, 100);
      }
      _sendLayout() {
        if (this._closedFlag || !this._video) return;
        var r = this._video.getBoundingClientRect();
        var stage = document.getElementById('stage');
        var l = {
          x: r.left, y: r.top, w: r.width, h: r.height,
          vw: window.innerWidth, vh: window.innerHeight, dpr: window.devicePixelRatio || 1,
          visible: document.body.classList.contains('state-streaming') && !!this._size,
          original: !!(stage && stage.classList.contains('original')),
        };
        var key = JSON.stringify(l);
        if (key === this._layoutKey) return;
        this._layoutKey = key;
        T.core.invoke('native_layout', { v: l }).catch(function () { /* 会话已结束 */ });
      }
      _stopLayout() {
        if (this._ro) this._ro.disconnect();
        if (this._mo) this._mo.disconnect();
        if (this._onScroll) {
          document.removeEventListener('scroll', this._onScroll, true);
          window.removeEventListener('resize', this._onScroll);
        }
        clearInterval(this._layoutTimer);
        if (this._raf) cancelAnimationFrame(this._raf);
      }
      // ---- RTCPeerConnection 接口（SDP 和 ICE 由 Rust 处理，这里都是空操作） ----
      setRemoteDescription(d) { this.remoteDescription = { type: (d && d.type) || 'offer', sdp: '' }; return Promise.resolve(); }
      createAnswer() { return Promise.resolve({ type: 'answer', sdp: '' }); }
      setLocalDescription() { this.localDescription = { type: 'answer', sdp: '' }; return Promise.resolve(); }
      addIceCandidate() { return Promise.resolve(); }
      getReceivers() { return []; }
      getSenders() { return []; }
      getTransceivers() { return []; }
      getStats() {
        var self = this;
        return call('native_stats').then(function (list) {
          var m = new Map();
          (list || []).forEach(function (s) {
            if (s && s.id) m.set(s.id, s);
            if (s && s.type === 'inbound-rtp') self._stats = s;
          });
          return m;
        });
      }
      close() {
        if (this._closedFlag) return;
        this._closedFlag = true;
        this.connectionState = 'closed';
        this.iceConnectionState = 'closed';
        (this._unsubs || []).forEach(function (u) { try { u(); } catch (e) { /* ignore */ } });
        this._stopLayout();
        var chs = this._channels;
        this._channels = {};
        Object.keys(chs).forEach(function (k) { chs[k]._closed(); });
        this._restoreVideo();
        if (current === this) current = null;
        fire('native_close');
      }
    }

    return {
      /** 收到 offer 时选择模式：native=true 用垫片，否则恢复浏览器实现 */
      select: function (on) {
        mode = !!on;
        if (OrigPC) window.RTCPeerConnection = mode ? NativePeer : OrigPC;
        document.documentElement.classList.toggle('ppdesk-native', mode);
        console.log('[native] 控制端画面：' + (mode ? '原生（Rust 收流 + ' + (platform === 'win' ? 'D3D11' : 'Metal') + '）' : 'WebView 播放'));
      },
      active: function () { return mode; },
    };
  }

  var api;
  if (kind === 'app') {
    api = {
      platform: platform,
      appName: boot.appName || 'PP远程',
      getState: function () { return call('app_get_state'); },
      macSsh: function (action) { return call('app_mac_ssh', { action: action }); },
      windowsSsh: function (action) { return call('app_windows_ssh', { action: action }); },
      lockControl: function (action) { return call('app_lock_control', { action: action }); },
      sshDevices: function () { return call('app_ssh_devices'); },
      sshRevoke: function (fingerprint) { return call('app_ssh_revoke', { fingerprint: fingerprint }); },
      sshFingerprint: function (key) { return call('app_ssh_fingerprint', { key: key }); },
      // 控制端在会话里请求 SSH 配对 → 本机弹窗；答复 deny / temp / always
      onSshPair: function (cb) { return subscribe('app:ssh-pair', cb); },
      sshPairReply: function (connId, decision) { return call('app_ssh_pair_reply', { connId: connId, decision: decision }); },
      onState: function (cb) { return subscribe('app:state', cb); },
      onToast: function (cb) { return subscribe('app:toast', cb); },
      setAllowRemote: function (v) { return call('app_set_allow_remote', { v: v }); },
      setVerifyMode: function (mode) { return call('app_set_verify_mode', { v: mode }); },
      refreshTempCode: function () { return call('app_refresh_temp_code'); },
      setFixedPassword: function (pw) { return call('app_set_fixed_password', { v: pw }); },
      setSettings: function (partial) { return call('app_set_settings', { v: partial }); },
      connect: function (targetId) { return call('app_connect', { v: targetId }); },
      getDevices: function () { return call('app_get_devices'); },
      setDeviceFavorite: function (id, fav) { return call('app_set_device_favorite', { id: id, v: fav }); },
      setDeviceRemark: function (id, remark) { return call('app_set_device_remark', { id: id, v: remark }); },
      removeDevice: function (id) { return call('app_remove_device', { id: id }); },
      clearDevicePassword: function (id) { return call('app_clear_device_password', { id: id }); },
      copyText: function (text) { return call('app_copy_text', { v: text }); },
      openExternal: function (url) { return call('app_open_external', { v: url }); },
      checkPermissions: function () { return call('app_check_permissions'); },
      openPermissionSettings: function (k) { return call('app_open_permission_settings', { v: k }); },
      quit: function () { return call('app_quit'); },
      // 新版本提醒（src-tauri/src/update.rs）：结果经 app:update 事件推送
      getUpdate: function () { return call('app_get_update'); },
      checkUpdate: function () { return call('app_check_update'); },
      skipUpdate: function (version) { return call('app_skip_update', { v: version }); },
      openUpdate: function (k) { return call('app_open_update', { v: k }); },
      onUpdate: function (cb) { return subscribe('app:update', cb); },
      // 菜单栏「反馈问题…」：主进程发 app:feedback，页面弹出反馈弹窗
      onFeedback: function (cb) { return subscribe('app:feedback', cb); },
    };
  } else if (kind === 'viewer') {
    var nativeShim = createNativeShim();
    api = {
      platform: platform,
      appName: boot.appName || 'PP远程',
      // mac 同一局域网却走了中转：系统提示框 +「打开系统设置」按钮（本地网络权限），每次运行只弹一次
      promptLocalNetwork: function (title, message) { fire('viewer_local_network_prompt', { v: { title: String(title), message: String(message) } }); },
      getSession: function () { return call('viewer_get_session'); },
      // SSH 配对：给这台对方电脑准备专用密钥（第一次生成），返回 {publicKey, keyPath, name}
      sshKey: function (peerId) { return call('viewer_ssh_key', { peerId: String(peerId) }); },
      // remember：验证框里勾了「记住密码（下次自动连接）」
      submitCode: function (code, remember) { fire('viewer_submit_code', { v: code, remember: remember === true }); },
      sendSignal: function (data) {
        // 原生控制端：answer / ice 由 Rust 发，垫片产生的空 SDP 不发出去
        if (nativeShim.active() && data && (data.kind === 'answer' || data.kind === 'ice')) return;
        fire('session_send_signal', { v: data });
      },
      // 先注册监听再通知 Rust 开始投递（订阅前收到的 challenge 等会排队补发）
      onSignal: function (cb) {
        return subscribe('session:signal', function (d) {
          if (d && d.kind === 'offer') nativeShim.select(d.native === true);
          cb(d);
        }, function () { fire('session_subscribe'); });
      },
      close: function (reason) { fire('viewer_close', { v: typeof reason === 'string' ? reason : 'closed' }); },
      // 对方正常结束（对方断开）时也关窗回到主界面并提示（与自己点「断开」一致）；出错结束仍留在「已断开」页（有原因和「重新连接」）
      backToMainOnEnd: true,
      ended: function (reason) { fire('viewer_ended', { v: typeof reason === 'string' ? reason : 'closed' }); },
      setCaptureKeys: function (v) { fire('viewer_set_capture_keys', { v: !!v }); },
      setTitle: function (title) { fire('viewer_set_title', { v: String(title) }); },
      readClipboard: function () { return call('clip_read'); },
      writeClipboard: function (text) { return call('clip_write', { v: text }); },
      // 剪贴板图片 / 文件（issue #3）：探测序号和类型 → 准备一批 → 分段读出来发；收到的字节分段写进暂存目录 → 攒齐后放进剪贴板
      clipProbe: function () { return call('clip_probe'); },
      clipPrepare: function () { return call('clip_prepare'); },
      clipReadRange: function (bid, index, offset, len) { return call('clip_read_range', { bid: bid, index: index, offset: offset, len: len }); },
      clipPut: function (bid, index, offset, bytes) {
        // Tauri 按整个底层 ArrayBuffer 发原始请求体，子视图要先拷贝成独立的一块
        if (ArrayBuffer.isView(bytes) && (bytes.byteOffset !== 0 || bytes.byteLength !== bytes.buffer.byteLength)) bytes = bytes.slice();
        return T.core.invoke('clip_put', bytes, { headers: { 'ppdesk-clip-bid': bid, 'ppdesk-clip-index': String(index), 'ppdesk-clip-offset': String(offset) } });
      },
      clipApply: function (bid, kind, names) { return call('clip_apply', { bid: bid, kind: kind, names: names }); },
      setFullScreen: function (v) { fire('viewer_set_full_screen', { v: !!v }); },
      isFullScreen: function () { return call('viewer_is_full_screen'); },
      onWindowFocus: function (cb) { return subscribe('viewer:focus', cb); },
      rememberDevice: function (dev) {
        if (!dev || typeof dev !== 'object') return;
        fire('viewer_remember', { v: { id: dev.id, name: dev.name, platform: dev.platform } });
      },
      // WebView 里拿不到本地路径；rtc-common.js 用 File.slice().arrayBuffer() 读文件，不需要路径
      getPathForFile: function () { return ''; },
    };
  } else if (kind === 'overlay') {
    // 形态 / 位置由 Rust 管（desktop/src-tauri/src/overlay.rs）：展开前发 overlay:prepare（排版方向、能否隐藏），
    // 页面排好后量出完整条宽度报回去；会话变化后也重新量。小标签半透明用 body.dim
    var reportWidth = function () {
      setTimeout(function () {
        try {
          if (typeof window.__ppOverlayMeasure === 'function') fire('overlay_width', { v: window.__ppOverlayMeasure() });
        } catch (e) { console.error('[overlay] measure', e); }
      }, 0);
    };
    subscribe('overlay:prepare', function (o) {
      try {
        if (typeof window.__ppOverlayPrepare === 'function') fire('overlay_width', { v: window.__ppOverlayPrepare(o || {}) });
      } catch (e) { console.error('[overlay] prepare', e); }
    });
    subscribe('overlay:notice', function (o) {
      if (o && typeof window.__ppOverlayNotice === 'function') window.__ppOverlayNotice(o.msg, o.ms);
    });
    subscribe('overlay:dim', function (on) { document.body && document.body.classList.toggle('dim', !!on); });
    api = {
      platform: platform,
      onSessions: function (cb) { return subscribe('overlay:sessions', function (list) { cb(list); reportWidth(); }); },
      getSessions: function () { return call('overlay_get_sessions').then(function (list) { reportWidth(); return list; }); },
      disconnect: function (target) { fire('overlay_disconnect', { v: target === undefined ? 'all' : target }); },
      hide: function () { fire('overlay_hide'); },
      // 小标签（overlay.js 的 pointer 逻辑）：点一下展开；按住移动超过 4px 后由系统拖动窗口，松开即结束
      expand: function () { fire('overlay_expand'); },
      dragStart: function () {
        var w = currentWin();
        if (w && w.startDragging) w.startDragging().catch(function (e) { console.error('[overlay] 拖动失败', e); });
      },
      dragEnd: function () { /* 系统拖动随鼠标松开自然结束 */ },
      // 右键提示条弹出原生菜单（隐藏 / 断开），见 overlay.rs context_menu
      contextMenu: function (connId) { fire('overlay_context_menu', { v: typeof connId === 'string' ? connId : '' }); },
    };
  } else {
    api = { platform: platform };
  }
  Object.freeze(api);
  Object.defineProperty(window, 'ppdesk', { value: api, writable: false, configurable: false, enumerable: true });
})();
