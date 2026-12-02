// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端外层页面：主界面 +「主进程」。
//
// 结构与桌面端一一对应：
//   桌面端主进程（signaling.js + session-manager.js + auth.js）  ⇔  本页面（PPCore：同一份 signaling.js / auth.js + controller.js）
//   viewer 窗口（viewer.html + viewer-preload 暴露的 window.ppdesk） ⇔  iframe 里的 viewer.html（bridge.js 向本页取 window.ppdesk）
// 会话密钥、验证码只在本页的内存里；iframe 拿到的 API 与桌面端 viewer-preload 一致，拿不到密钥。
import { createPlatform } from '../platform/index.js';
import { createI18n, detectLang } from '../i18n/index.js';
import { clearTextCodeField } from '../input/code-field.js';

const Core = window.PPCore;
const $ = (id) => document.getElementById(id);
const VERSION = '0.1.0';
const PRESENCE_MS = 30000;
const AUTO_RECONNECT_REASONS = new Set(['network-lost']);
const AUTO_RECONNECT_MAX = 3;

const platform = createPlatform();
const store = Core.createStore(window.localStorage);

// 开发 / 测试：?server=ws://10.0.2.2:8878 指定信令服务器（与设置里修改等价，会记住）
try {
  const q = new URLSearchParams(location.search);
  if (q.get('server') && Core.validServerUrl(q.get('server'))) store.set({ serverUrl: q.get('server') });
  if (q.get('lang')) store.set({ lang: q.get('lang') });
} catch (_) { /* ignore */ }

let i18n = createI18n(store.get('lang') || detectLang(navigator.languages || [navigator.language]));
const t = (k, v) => i18n.t(k, v);

function log(...a) {
  console.log('[ppdesk]', ...a);
}

function fmtId(id) {
  return String(id || '').replace(/\D/g, '').replace(/(\d{3})(?=\d)/g, '$1 ').trim();
}

// ================================================================ 「主进程」：信令 + 控制端会话

const signaling = new Core.Signaling({
  getUrl: () => store.get('serverUrl'),
  getRegisterInfo: () => ({
    deviceId: store.get('deviceId'),
    deviceKey: store.get('deviceKey'),
    name: store.get('deviceName') || t('defaultDeviceName'),
    platform: 'android', // 服务器只认 mac/win/linux，其它记为 unknown；被控端据此不做 Meta/Control 互换
    version: 'mobile-' + VERSION,
  }),
  log: (...a) => log('[signaling]', ...a),
});

const controller = new Core.Controller({
  signaling,
  auth: Core.auth,
  store,
  uuid: Core.uuid,
  platform: 'android',
  log: (...a) => log('[session]', ...a),
});

const presence = Object.create(null);

signaling.on('registered', (info) => {
  store.set({ deviceId: info.deviceId, deviceKey: info.deviceKey });
  controller.onSignalingOnline();
  pollPresence();
  renderStatus();
});
signaling.on('state', (s) => {
  if (!s.online) controller.onSignalingOffline();
  renderStatus();
  if (s.online && viewer.pendingReconnect) tryAutoReconnect();
});
signaling.on('message', (msg) => {
  if (msg.type === 'presence' && msg.online && typeof msg.online === 'object') {
    for (const [id, v] of Object.entries(msg.online)) if (/^\d{9}$/.test(id)) presence[id] = v === true;
    renderRecent();
    return;
  }
  controller.onServerMessage(msg);
});

function pollPresence() {
  const ids = store.getDevices().map((d) => d.id).slice(0, 200);
  if (ids.length && signaling.online) signaling.send({ type: 'presence', ids });
}
setInterval(() => { if (!viewer.session) pollPresence(); }, PRESENCE_MS);

// ================================================================ 远程画面（iframe）

const viewer = {
  session: null, // controller 会话
  frame: null,
  code: null, // 本次连接用的验证码：只在内存里，用于自动提交 / 断线自动重连；回到主界面即清除
  codeUsed: false,
  backHandler: null,
  pendingReconnect: false,
  reconnects: 0,
  wasStreaming: false,
};

function openViewer(session, code) {
  closeViewerFrame();
  viewer.session = session;
  viewer.code = code || null;
  viewer.codeUsed = false;
  viewer.reconnects = 0;
  viewer.pendingReconnect = false;
  viewer.wasStreaming = false;
  const layer = $('viewer-layer');
  const f = document.createElement('iframe');
  f.className = 'viewer-frame';
  f.setAttribute('allow', 'autoplay; clipboard-read; clipboard-write; fullscreen');
  f.src = `viewer/viewer.html?connId=${encodeURIComponent(session.connId)}&peerId=${encodeURIComponent(session.peerId)}`;
  viewer.frame = f;
  layer.appendChild(f);
  layer.hidden = false;
  $('home').hidden = true;
  platform.keepAwake(true);
}

function closeViewerFrame() {
  if (viewer.frame && viewer.frame.parentNode) viewer.frame.parentNode.removeChild(viewer.frame);
  viewer.frame = null;
}

function backToHome() {
  closeViewerFrame();
  viewer.session = null;
  viewer.code = null;
  viewer.backHandler = null;
  viewer.pendingReconnect = false;
  $('viewer-layer').hidden = true;
  $('home').hidden = false;
  platform.keepAwake(false);
  platform.immersive(false);
  platform.orientation('auto');
  renderRecent();
  pollPresence();
}

controller.on('closed', (c) => {
  if (viewer.session === c) backToHome();
});
controller.on('devices', () => renderRecent());

/** 断网 / 切网导致连接中断：信令恢复后自动重新连接（重新加载远程画面页 = 新的 connId，验证码自动提交） */
function tryAutoReconnect() {
  const c = viewer.session;
  if (!c || !viewer.frame || !viewer.pendingReconnect || document.hidden) return;
  if (!signaling.online) return; // 等信令上线（state 事件里会再调用）
  viewer.pendingReconnect = false;
  viewer.reconnects++;
  log('自动重新连接，第', viewer.reconnects, '次');
  try { viewer.frame.contentWindow.location.reload(); } catch (_) { /* ignore */ }
}

/**
 * iframe 里的 bridge.js 在 viewer 脚本之前调用：返回桌面端 viewer-preload 同样的 window.ppdesk。
 * 每次（重新）加载都会调用一次：第二次起 = 「重新连接」，controller 换新 connId 重新发起。
 */
function attachViewer(win) {
  const c = viewer.session;
  if (!c || !viewer.frame || win !== viewer.frame.contentWindow) return null;
  controller.viewerLoaded(c);
  const alive = () => viewer.session === c;
  let focusCb = null;
  const api = {
    platform: 'android',
    getSession: () => Promise.resolve(controller.viewerGetSession(c)),
    submitCode: (code) => {
      // 用户在验证码框里输入的码：记在内存里，断线重连时自动提交
      if (typeof code === 'string' && code) viewer.code = code;
      controller.viewerSubmitCode(c, code);
    },
    sendSignal: (data) => controller.viewerSendSignal(c, data),
    onSignal: (cb) => controller.viewerSubscribe(c, (d) => { if (alive()) cb(d); }),
    close: (reason) => controller.viewerClose(c, typeof reason === 'string' ? reason : 'closed'),
    ended: (reason) => {
      controller.viewerEnded(c, typeof reason === 'string' ? reason : 'closed');
      if (AUTO_RECONNECT_REASONS.has(reason) && viewer.wasStreaming && viewer.code && viewer.reconnects < AUTO_RECONNECT_MAX) {
        viewer.pendingReconnect = true;
        setTimeout(tryAutoReconnect, 1500);
      }
    },
    setCaptureKeys: () => {},
    setTitle: (title) => { document.title = String(title); },
    verifyDtls: (certs) => Promise.resolve(controller.verifyDtls(c, certs)),
    readClipboard: () => platform.readClipboard(),
    writeClipboard: (text) => platform.writeClipboard(text),
    setFullScreen: (on) => { platform.immersive(!!on); },
    isFullScreen: () => Promise.resolve(false),
    onWindowFocus: (cb) => { focusCb = cb; return () => { if (focusCb === cb) focusCb = null; }; },
    rememberDevice: (dev) => controller.viewerRemember(c, dev),
    getPathForFile: () => '',
    // ---- 以下为手机端外壳专用（桌面端 viewer.js 不用） ----
    mobile: {
      t: (k, v) => i18n.t(k, v),
      tv: (s) => i18n.tv(s),
      lang: () => i18n.lang,
      settings: () => ({ touchMode: store.get('touchMode'), defaultQuality: store.get('defaultQuality') }),
      setTouchMode: (m) => store.set({ touchMode: m === 'direct' ? 'direct' : 'touchpad' }),
      /** 自动提交的验证码（主界面填的，或断线重连时沿用上次的）；每次加载只给一次 */
      takeCode: () => {
        if (viewer.codeUsed || !viewer.code) return null;
        viewer.codeUsed = true;
        return viewer.code;
      },
      /** 这次加载是不是断线后的自动重连（被控端默认在会话结束后刷新临时验证码，沿用的旧码多半会被拒） */
      reconnecting: () => viewer.reconnects > 0,
      /** 自动提交的码被拒（码已刷新 / 输错）：清掉，改由用户输入 */
      codeRejected: () => { viewer.code = null; },
      streaming: (on) => {
        if (on) { viewer.wasStreaming = true; viewer.reconnects = 0; }
        platform.immersive(!!on);
      },
      onBack: (fn) => { viewer.backHandler = typeof fn === 'function' ? fn : null; },
      orientation: (m) => platform.orientation(m),
      hideKeyboard: () => platform.hideKeyboard(),
      readClipboard: () => platform.readClipboard(),
      onFocus: (v) => { if (focusCb) focusCb(!!v); },
    },
  };
  viewer.codeUsed = false;
  return api;
}

window.PPMobileHost = Object.freeze({ attachViewer });

platform.onPause(() => {
  const w = viewer.frame && viewer.frame.contentWindow;
  try { if (w && w.ppdesk && w.ppdesk.mobile) w.ppdesk.mobile.onFocus(false); } catch (_) { /* ignore */ }
});
platform.onResume(() => {
  if (!signaling.online) signaling.restart();
  const w = viewer.frame && viewer.frame.contentWindow;
  try { if (w && w.ppdesk && w.ppdesk.mobile) w.ppdesk.mobile.onFocus(true); } catch (_) { /* ignore */ }
  if (viewer.pendingReconnect) tryAutoReconnect();
});

platform.onBack(() => {
  log('返回键', viewer.session ? '远程画面' : '主界面');
  if (!$('settings').hidden) { closeSettings(); return true; }
  if (viewer.session) {
    if (viewer.backHandler && viewer.backHandler()) return true;
    controller.viewerClose(viewer.session, 'user');
    return true;
  }
  return false;
});

// ================================================================ 主界面

const idInput = $('partner-id');
const codeInput = $('partner-code');
clearTextCodeField(codeInput); // 密码框：拼音键盘下不进组合输入（见 code-field.js）

function applyI18n(root) {
  document.documentElement.lang = i18n.lang === 'zh' ? 'zh-CN' : i18n.lang;
  (root || document).querySelectorAll('[data-t]').forEach((el) => { el.textContent = t(el.dataset.t); });
  (root || document).querySelectorAll('[data-t-ph]').forEach((el) => { el.placeholder = t(el.dataset.tPh); });
  (root || document).querySelectorAll('[data-t-aria]').forEach((el) => { el.setAttribute('aria-label', t(el.dataset.tAria)); });
}

let toastTimer = null;
function toast(msg, ms) {
  const el = $('toast');
  el.textContent = msg;
  el.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('show'), ms || 2500);
}

function renderStatus() {
  const online = signaling.online;
  const el = $('status');
  el.classList.toggle('online', online);
  const url = store.get('serverUrl') || '';
  let text;
  if (online) text = t('serverOnline') + ' · ' + (/^wss:/i.test(url) ? t('encrypted') : t('unencrypted'));
  else if (signaling.kicked) text = t('kicked');
  else text = t('serverOffline');
  $('status-text').textContent = text;
  const id = store.get('deviceId');
  $('status-id').textContent = online && id ? t('myId', { id: fmtId(id) }) : '';
  refreshConnect();
}

function refreshConnect() {
  const id = idInput.value.replace(/\D/g, '');
  $('btn-connect').disabled = id.length !== 9;
}

function formatIdInput() {
  const digits = idInput.value.replace(/\D/g, '').slice(0, 9);
  const v = fmtId(digits);
  if (idInput.value !== v) idInput.value = v;
  $('connect-error').textContent = '';
  refreshConnect();
}
idInput.addEventListener('input', formatIdInput);
codeInput.addEventListener('input', () => {
  const v = codeInput.value.replace(/\s+/g, '');
  if (v !== codeInput.value) codeInput.value = v;
});

const ERR_KEYS = { 'bad-id': 'errBadId', self: 'errSelf', offline: 'errOffline' };

function startConnect(id, code) {
  const r = controller.connect(id);
  if (!r.ok) {
    $('connect-error').textContent = t(ERR_KEYS[r.error] || 'errOffline');
    return false;
  }
  codeInput.value = ''; // 验证码不留在输入框里
  openViewer(r.session, code);
  return true;
}

let localNetAsked = false;
async function connectWithPermission(id, code) {
  if (!localNetAsked) {
    localNetAsked = true;
    const ok = await platform.ensureLocalNetwork();
    if (!ok) toast(t('localNetDenied'), 4000);
  }
  startConnect(id, code);
}

$('connect-form').addEventListener('submit', (e) => {
  e.preventDefault();
  const id = idInput.value.replace(/\D/g, '');
  if (id.length !== 9) return;
  codeInput.blur();
  idInput.blur();
  connectWithPermission(id, codeInput.value.trim() || null);
});

function timeAgo(ts) {
  if (!ts) return '';
  const s = Math.max(0, (Date.now() - ts) / 1000);
  if (s < 60) return t('justNow');
  if (s < 3600) return t('minutesAgo', { n: Math.floor(s / 60) });
  if (s < 86400) return t('hoursAgo', { n: Math.floor(s / 3600) });
  return t('daysAgo', { n: Math.floor(s / 86400) });
}

const PLATFORM_ICON = { mac: 'assets/platform-mac.svg', win: 'assets/platform-win.svg', linux: 'assets/platform-linux.svg' };

function renderRecent() {
  const list = $('recent-list');
  const devices = store.getDevices().slice(0, 20);
  list.innerHTML = '';
  $('recent-empty').hidden = devices.length > 0;
  for (const d of devices) {
    const row = document.createElement('div');
    row.className = 'device';
    row.dataset.id = d.id;
    const icon = document.createElement('img');
    icon.className = 'device-icon';
    icon.alt = '';
    icon.src = PLATFORM_ICON[d.platform] || PLATFORM_ICON.win;
    const main = document.createElement('div');
    main.className = 'device-main';
    const name = document.createElement('div');
    name.className = 'device-name';
    name.textContent = d.name || fmtId(d.id);
    const sub = document.createElement('div');
    sub.className = 'device-sub';
    const on = signaling.online && Object.prototype.hasOwnProperty.call(presence, d.id) ? presence[d.id] : null;
    const dot = document.createElement('span');
    dot.className = 'presence' + (on === true ? ' on' : on === false ? ' off' : '');
    sub.appendChild(dot);
    sub.appendChild(document.createTextNode(fmtId(d.id) + ' · ' + timeAgo(d.lastConnectedAt)));
    main.appendChild(name);
    main.appendChild(sub);
    const del = document.createElement('button');
    del.type = 'button';
    del.className = 'icon-btn small';
    del.dataset.remove = d.id;
    del.setAttribute('aria-label', t('remove'));
    del.innerHTML = '<svg viewBox="0 0 24 24"><path d="M6 6l12 12M18 6L6 18"/></svg>';
    row.appendChild(icon);
    row.appendChild(main);
    row.appendChild(del);
    list.appendChild(row);
  }
}

$('recent-list').addEventListener('click', (e) => {
  const rm = e.target.closest('[data-remove]');
  if (rm) {
    const d = store.getDevices().find((x) => x.id === rm.dataset.remove);
    if (d && window.confirm(t('removeConfirm', { name: d.name || fmtId(d.id) }))) {
      store.removeDevice(d.id);
      renderRecent();
    }
    return;
  }
  const row = e.target.closest('.device');
  if (!row) return;
  idInput.value = fmtId(row.dataset.id);
  formatIdInput();
  // 有验证码就直接连；没有也直接连（连上后在验证码页输入）
  connectWithPermission(row.dataset.id, codeInput.value.trim() || null);
});

// ---------------------------------------------------------------- 设置

function segValue(id) {
  const b = $(id).querySelector('button.on');
  return b ? b.dataset.v : '';
}
function setSeg(id, v) {
  $(id).querySelectorAll('button').forEach((b) => b.classList.toggle('on', b.dataset.v === v));
}
['set-quality', 'set-mode', 'set-lang'].forEach((id) => {
  $(id).addEventListener('click', (e) => {
    const b = e.target.closest('button');
    if (b) setSeg(id, b.dataset.v);
  });
});

function openSettings() {
  $('set-name').value = store.get('deviceName') || t('defaultDeviceName');
  $('set-server').value = store.get('serverUrl');
  setSeg('set-quality', store.get('defaultQuality'));
  setSeg('set-mode', store.get('touchMode'));
  setSeg('set-lang', store.get('lang') || '');
  $('settings-error').textContent = '';
  $('settings').hidden = false;
}
function closeSettings() {
  $('settings').hidden = true;
}
$('btn-settings').addEventListener('click', openSettings);
$('settings').addEventListener('click', (e) => {
  if (e.target === $('settings') || e.target.closest('[data-close]')) closeSettings();
});
$('btn-save').addEventListener('click', () => {
  const url = $('set-server').value.trim();
  if (!Core.validServerUrl(url)) {
    $('settings-error').textContent = t('serverInvalid');
    return;
  }
  const oldUrl = store.get('serverUrl');
  const oldName = store.get('deviceName');
  const name = $('set-name').value.trim().slice(0, 64);
  const lang = segValue('set-lang');
  store.set({ serverUrl: url, deviceName: name, defaultQuality: segValue('set-quality') || 'balanced', touchMode: segValue('set-mode') || 'touchpad', lang });
  i18n = createI18n(lang || detectLang(navigator.languages || [navigator.language]));
  applyI18n();
  closeSettings();
  if (url !== oldUrl) {
    // 换服务器：设备 ID 是那台服务器分配的，换了就重新注册
    store.set({ deviceId: null, deviceKey: null });
    signaling.restart();
  } else if (name && name !== oldName && signaling.online) {
    signaling.send({ type: 'rename', name });
  }
  renderStatus();
  renderRecent();
  toast(t('saved'));
});
$('link-source').addEventListener('click', (e) => {
  e.preventDefault();
  platform.openUrl('https://github.com/prompt2app/ppdesk');
});

// ================================================================ 启动

applyI18n();
platform.initWindow();
renderRecent();
renderStatus();
platform.appVersion().then((v) => { $('about-version').textContent = t('version', { v: v || VERSION }); });
$('about-version').textContent = t('version', { v: VERSION });
signaling.start();
log('启动', platform.name, '服务器', store.get('serverUrl'));
