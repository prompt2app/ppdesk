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

  // ---- mac：.drag 区域拖动窗口（对应 Electron 的 -webkit-app-region: drag） ----
  document.addEventListener('mousedown', function (e) {
    if (e.button !== 0 || !e.target || !e.target.closest) return;
    var d = e.target.closest('.drag, #bar');
    if (!d || e.target.closest('button, input, label, select, textarea, a, .pill-group')) return;
    var w = currentWin();
    if (w && w.startDragging) w.startDragging().catch(function () {});
  });

  var api;
  if (kind === 'app') {
    api = {
      platform: platform,
      getState: function () { return call('app_get_state'); },
      onState: function (cb) { return subscribe('app:state', cb); },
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
      copyText: function (text) { return call('app_copy_text', { v: text }); },
      openExternal: function (url) { return call('app_open_external', { v: url }); },
      checkPermissions: function () { return call('app_check_permissions'); },
      openPermissionSettings: function (k) { return call('app_open_permission_settings', { v: k }); },
      quit: function () { return call('app_quit'); },
    };
  } else if (kind === 'viewer') {
    api = {
      platform: platform,
      getSession: function () { return call('viewer_get_session'); },
      submitCode: function (code) { fire('viewer_submit_code', { v: code }); },
      sendSignal: function (data) { fire('session_send_signal', { v: data }); },
      // 先注册监听再通知 Rust 开始投递（订阅前收到的 challenge 等会排队补发）
      onSignal: function (cb) { return subscribe('session:signal', cb, function () { fire('session_subscribe'); }); },
      close: function (reason) { fire('viewer_close', { v: typeof reason === 'string' ? reason : 'closed' }); },
      ended: function (reason) { fire('viewer_ended', { v: typeof reason === 'string' ? reason : 'closed' }); },
      setCaptureKeys: function (v) { fire('viewer_set_capture_keys', { v: !!v }); },
      setTitle: function (title) { fire('viewer_set_title', { v: String(title) }); },
      readClipboard: function () { return call('clip_read'); },
      writeClipboard: function (text) { return call('clip_write', { v: text }); },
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
    api = {
      onSessions: function (cb) { return subscribe('overlay:sessions', cb); },
      getSessions: function () { return call('overlay_get_sessions'); },
      disconnect: function (target) { fire('overlay_disconnect', { v: target === undefined ? 'all' : target }); },
    };
  } else {
    api = { platform: platform };
  }
  Object.freeze(api);
  Object.defineProperty(window, 'ppdesk', { value: api, writable: false, configurable: false, enumerable: true });
})();
