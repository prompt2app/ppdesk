/* PP远程 主窗口渲染进程脚本
 * 只通过 window.ppdesk（app-preload）与主进程通信。
 * 在普通浏览器中直接打开 index.html 时，注入内存 mock 便于预览和截图。
 * 预览参数：?platform=mac|win|linux  ?allow=1  ?offline=1  ?empty=1  ?perm=denied  ?sessions=1  ?page=all|fav|local  ?lang=en
 */
(function () {
  'use strict';

  /* 界面多语言（common/i18n.js）：文字以中文原文为 key，t('中文', {占位符}) */
  const I18N = window.I18N;
  const { t } = I18N;

  /* ======================= 图标（内联 SVG） ======================= */
  const S = (body, extra) => '<svg class="ic" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"' + (extra || '') + '>' + body + '</svg>';
  const F = (body) => '<svg class="ic" viewBox="0 0 24 24" fill="currentColor">' + body + '</svg>';
  const ICONS = {
    logo: '<svg class="ic" viewBox="0 0 128 128"><defs><linearGradient id="pplPlate" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#2A2D37"/><stop offset="1" stop-color="#101217"/></linearGradient><linearGradient id="pplGold" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#FFE14D"/><stop offset="1" stop-color="#FFC400"/></linearGradient></defs><rect x="4" y="4" width="120" height="120" rx="27" fill="url(#pplPlate)"/><g transform="translate(27.65 27.65) scale(1.398)"><path fill="#fff" fill-rule="evenodd" d="M0 9A9 9 0 0 1 9 0H24A12 12 0 0 1 24 24H12V52H9A9 9 0 0 1 0 43ZM12 8H24A4 4 0 0 1 24 16H12Z"/><path fill="url(#pplGold)" transform="rotate(180 26 26)" d="M0 9A9 9 0 0 1 9 0H24A12 12 0 0 1 24 24H12V52H9A9 9 0 0 1 0 43Z"/></g></svg>',
    chevronDown: S('<path d="M6 9l6 6 6-6"/>'),
    chevronRight: S('<path d="M9 6l6 6-6 6"/>'),
    updown: S('<path d="M8 9l4-4 4 4M8 15l4 4 4-4"/>'),
    devices: S('<rect x="2.5" y="4" width="13" height="10" rx="1.8"/><path d="M6 18h6"/><rect x="17" y="8" width="4.5" height="11" rx="1.2"/>'),
    terminal: S('<rect x="2.5" y="4" width="19" height="16" rx="2.5"/><path d="M6.5 9l3 3-3 3m6 0h5"/>'),
    assist: S('<rect x="3" y="4" width="18" height="12.5" rx="2"/><path d="M8 20h8M12 16.5V20"/><path d="M9.5 10.2l1.8 1.8 3.4-3.6"/>'),
    star: S('<path d="M12 3.5l2.6 5.3 5.9.9-4.3 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.3-4.1 5.9-.9z"/>'),
    starFill: '<svg class="ic" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><path d="M12 3.5l2.6 5.3 5.9.9-4.3 4.1 1 5.8L12 16.9l-5.2 2.7 1-5.8-4.3-4.1 5.9-.9z"/></svg>',
    sessions: S('<rect x="3" y="4.5" width="18" height="12" rx="2"/><path d="M8 20h8"/><path d="M10.5 8.3v4.4l3.8-2.2z" fill="currentColor"/>'),
    bell: S('<path d="M6 16.5V11a6 6 0 0 1 12 0v5.5l1.5 1.5h-15z"/><path d="M10 20.5a2.2 2.2 0 0 0 4 0"/>'),
    user: S('<circle cx="12" cy="8.5" r="3.8"/><path d="M4.5 20c1.2-3.6 4-5.3 7.5-5.3s6.3 1.7 7.5 5.3"/>'),
    menu: S('<path d="M4.5 7h15M4.5 12h15M4.5 17h15"/>'),
    eye: S('<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>'),
    eyeOff: S('<path d="M10.6 5.6c.5-.1.9-.1 1.4-.1 6 0 9.5 6.5 9.5 6.5a17 17 0 0 1-2.6 3.4M6.6 6.6C4 8.3 2.5 12 2.5 12S6 18.5 12 18.5c1.8 0 3.3-.5 4.6-1.3"/><path d="M9.9 9.9a3 3 0 0 0 4.2 4.2M3.5 3.5l17 17"/>'),
    gear: S('<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/>'),
    timer: S('<circle cx="12" cy="13" r="7.5"/><path d="M12 9.5V13l2.5 1.5M9.5 2.5h5"/>'),
    refresh: S('<path d="M20 11a8 8 0 0 0-14.7-4.3L4 8.5"/><path d="M4 4v4.5h4.5"/><path d="M4 13a8 8 0 0 0 14.7 4.3l1.3-1.8"/><path d="M20 20v-4.5h-4.5"/>'),
    lock: S('<rect x="5" y="10.5" width="14" height="10" rx="2"/><path d="M8 10.5V7.5a4 4 0 0 1 8 0v3"/>'),
    shield: S('<path d="M12 3l7.5 3v5.5c0 4.5-3.2 8-7.5 9.5-4.3-1.5-7.5-5-7.5-9.5V6z"/><path d="M9 12l2.2 2.2L15.5 10"/>'),
    check: S('<path d="M5 12.5l4.5 4.5L19 7.5"/>', ' stroke-width="2.2"'),
    checkCircle: S('<circle cx="12" cy="12" r="9"/><path d="M8 12.3l2.8 2.8L16.2 9.6"/>'),
    errorCircle: S('<circle cx="12" cy="12" r="9"/><path d="M12 7.5v5.5M12 16.3v.2"/>'),
    info: S('<circle cx="12" cy="12" r="9"/><path d="M12 11v5.5M12 7.7v.2"/>'),
    warn: S('<path d="M10.3 4.2L2.6 17.5A2 2 0 0 0 4.3 20.5h15.4a2 2 0 0 0 1.7-3L13.7 4.2a2 2 0 0 0-3.4 0z"/><path d="M12 9.5v4.5M12 17.2v.2"/>'),
    more: F('<circle cx="5.5" cy="12" r="1.7"/><circle cx="12" cy="12" r="1.7"/><circle cx="18.5" cy="12" r="1.7"/>'),
    search: S('<circle cx="10.5" cy="10.5" r="6.5"/><path d="M15.5 15.5L20 20"/>'),
    close: S('<path d="M6 6l12 12M18 6L6 18"/>'),
    download: S('<path d="M12 4v11M7.5 10.5L12 15l4.5-4.5"/><path d="M5 19.5h14"/>'),
    edit: S('<path d="M4 20h4L19 9a2.8 2.8 0 0 0-4-4L4 16z"/><path d="M13.5 6.5l4 4"/>'),
    trash: S('<path d="M4 7h16M9.5 7V4.5h5V7M6.5 7l1 13h9l1-13"/><path d="M10 11v5.5M14 11v5.5"/>'),
    copy: S('<rect x="8.5" y="8.5" width="12" height="12" rx="2"/><path d="M15.5 8.5V5.5a2 2 0 0 0-2-2h-8a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h3"/>'),
    link: S('<path d="M10 14a4.5 4.5 0 0 0 6.4 0l3-3a4.5 4.5 0 0 0-6.4-6.4l-1.2 1.2"/><path d="M14 10a4.5 4.5 0 0 0-6.4 0l-3 3a4.5 4.5 0 0 0 6.4 6.4l1.2-1.2"/>'),
    power: S('<path d="M12 3.5v8"/><path d="M6.6 6.8a7.5 7.5 0 1 0 10.8 0"/>'),
    chat: S('<path d="M4.5 5h15a1.5 1.5 0 0 1 1.5 1.5v9a1.5 1.5 0 0 1-1.5 1.5H12l-4.5 3.5V17H4.5A1.5 1.5 0 0 1 3 15.5v-9A1.5 1.5 0 0 1 4.5 5z"/><path d="M8 10h8M8 13h5"/>'),
    settings: S('<path d="M4 6.5h9M17 6.5h3M4 12h3M11 12h9M4 17.5h11M19 17.5h1"/><circle cx="15" cy="6.5" r="2"/><circle cx="9" cy="12" r="2"/><circle cx="17" cy="17.5" r="2"/>'),
    globe: S('<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c2.3 2.4 3.5 5.2 3.5 8.5s-1.2 6.1-3.5 8.5c-2.3-2.4-3.5-5.2-3.5-8.5s1.2-6.1 3.5-8.5z"/>'),
    arrowIn: S('<path d="M14 4h4.5a1.5 1.5 0 0 1 1.5 1.5v13a1.5 1.5 0 0 1-1.5 1.5H14"/><path d="M4 12h11M11 8l4 4-4 4"/>'),
    arrowOut: S('<rect x="3" y="4.5" width="18" height="12" rx="2"/><path d="M8 20h8"/><path d="M10 12.5l4-4M10.5 8.5H14V12"/>'),
    mac: F('<path d="M16.37 12.6c-.02-2.1 1.72-3.12 1.8-3.17-.98-1.43-2.5-1.63-3.04-1.65-1.29-.13-2.52.76-3.18.76-.66 0-1.67-.74-2.75-.72-1.41.02-2.72.82-3.45 2.09-1.47 2.55-.38 6.33 1.06 8.4.7 1.01 1.53 2.15 2.63 2.11 1.06-.04 1.46-.68 2.73-.68 1.28 0 1.64.68 2.75.66 1.14-.02 1.86-1.03 2.55-2.05.8-1.17 1.13-2.31 1.15-2.37-.03-.01-2.21-.85-2.25-3.38zM14.3 6.43c.58-.71.98-1.69.87-2.67-.84.03-1.86.56-2.46 1.27-.54.62-1.01 1.62-.89 2.58.94.07 1.9-.48 2.48-1.18z"/>'),
    win: F('<path d="M3 5.4l7.4-1v7.1H3zM11.3 4.3L21 3v8.5h-9.7zM3 12.4h7.4v7.2L3 18.6zM11.3 12.4H21V21l-9.7-1.3z"/>'),
    linux: S('<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M7 9l2.5 2L7 13M12 13h4M9 20h6"/>'),
    emptyDevices: '<svg viewBox="0 0 120 96" fill="none"><ellipse cx="60" cy="86" rx="44" ry="5" fill="#f0f0f3"/><rect x="18" y="14" width="62" height="44" rx="6" fill="#fff" stroke="#d2d2d7" stroke-width="2"/><rect x="24" y="20" width="50" height="32" rx="3" fill="#f5f5f7"/><path d="M38 66h22M49 58v8" stroke="#d2d2d7" stroke-width="2" stroke-linecap="round"/><rect x="66" y="34" width="38" height="28" rx="5" fill="#e8f0ff" stroke="#1f6fff" stroke-width="2"/><path d="M78 72h14M85 62v10" stroke="#1f6fff" stroke-width="2" stroke-linecap="round"/><path d="M78 48h14" stroke="#1f6fff" stroke-width="2" stroke-linecap="round" stroke-dasharray="2 4"/></svg>',
    emptyStar: '<svg viewBox="0 0 120 96" fill="none"><ellipse cx="60" cy="86" rx="40" ry="5" fill="#f0f0f3"/><path d="M60 12l11 22.3 24.6 3.6-17.8 17.3 4.2 24.5L60 68.1 38 79.7l4.2-24.5-17.8-17.3L49 34.3z" fill="#fff6dc" stroke="#ffb800" stroke-width="2.4" stroke-linejoin="round"/><circle cx="96" cy="18" r="3" fill="#ffd666"/><circle cx="22" cy="26" r="2" fill="#ffd666"/></svg>',
    emptySearch: '<svg viewBox="0 0 120 96" fill="none"><ellipse cx="60" cy="86" rx="40" ry="5" fill="#f0f0f3"/><circle cx="54" cy="42" r="24" fill="#f5f5f7" stroke="#d2d2d7" stroke-width="2.4"/><path d="M71 59l16 16" stroke="#d2d2d7" stroke-width="5" stroke-linecap="round"/><path d="M46 42h16" stroke="#aeaeb2" stroke-width="2.4" stroke-linecap="round"/></svg>'
  };

  function ic(name) { return ICONS[name] || ''; }
  function platIcon(p) { return p === 'mac' ? ICONS.mac : p === 'win' ? ICONS.win : ICONS.linux; }
  function platName(p) { return p === 'mac' ? 'macOS' : p === 'win' ? 'Windows' : p === 'linux' ? 'Linux' : t('未知系统'); }

  /* 语言名各自用本语言写，不翻译 */
  const LANG_NAMES = { 'zh-CN': '简体中文', en: 'English' }; // i18n-ignore

  /* ======================= 浏览器预览 mock ======================= */
  /* i18n-ignore-start */
  function createMock() {
    const qs = new URLSearchParams(location.search);
    const ua = navigator.userAgent || '';
    const platform = qs.get('platform') || (/Mac/i.test(ua) ? 'mac' : /Win/i.test(ua) ? 'win' : 'linux');
    const CHARS = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
    const genCode = () => { let s = ''; for (let i = 0; i < 8; i++) s += CHARS[Math.floor(Math.random() * CHARS.length)]; return s; };
    const now = Date.now();
    const H = 3600e3;
    let fixedPassword = '';
    let screenPerm = qs.get('perm') === 'denied' ? 'denied' : 'granted';
    let accessPerm = qs.get('perm') !== 'denied';
    const state = {
      deviceId: null,
      deviceName: platform === 'mac' ? 'Scott 的 MacBook Pro' : platform === 'win' ? 'DESKTOP-SCOTT' : 'scott-linux',
      platform,
      online: false,
      serverUrl: 'wss://desk.prompt2app.dev',
      serverSecure: false,
      allowRemote: qs.get('allow') === '1',
      verifyMode: 'temp',
      tempCode: 'LR7BWUPQ',
      hasFixedPassword: false,
      refreshAfterSession: true,
      requireConfirm: false,
      launchAtLogin: false,
      defaultQuality: 'balanced',
      updateAutoCheck: true,
      // 语言（Rust 版字段）：language 为设置值（'' 跟随系统），lang 为实际语言
      language: '',
      lang: qs.get('lang') === 'en' ? 'en' : 'zh-CN',
      activeSessions: qs.get('sessions') === '1' ? [
        { connId: 'mock-1', role: 'controller', peerId: '612408337', peerName: '财务部-王会计', startedAt: now - 754e3 },
        { connId: 'mock-2', role: 'host', peerId: '508113920', peerName: 'IT 支持-小李', startedAt: now - 95e3 }
      ] : [],
      version: qs.get('edition') === 'rs' ? '0.2.2 Rust' : '0.1.7'
    };
    const RS = qs.get('edition') === 'rs'; // ?edition=rs：按 Rust 版预览（应用名「PP远程 Rust」）
    let devices = qs.get('empty') === '1' ? [] : [
      { id: '612408337', name: 'DESKTOP-WANG', platform: 'win', remark: '财务部-王会计', favorite: true, lastConnectedAt: now - 2 * H, online: true },
      { id: '508113920', name: '李工的 MacBook Air', platform: 'mac', remark: '', favorite: true, lastConnectedAt: now - 26 * H, online: true },
      { id: '730256481', name: 'MEETING-ROOM-3F', platform: 'win', remark: '三楼会议室', favorite: false, lastConnectedAt: now - 3 * 24 * H, online: false },
      { id: '914702366', name: 'home-imac', platform: 'mac', remark: '家里的 iMac', favorite: false, lastConnectedAt: now - 6 * 24 * H, online: null },
      { id: '275019843', name: 'build-server', platform: 'linux', remark: '', favorite: false, lastConnectedAt: now - 20 * 24 * H, online: false }
    ];
    const listeners = new Set();
    // 新版本提醒预览：?update=1 有新版本（?update=nodl 没有本平台的安装包），其它情况「检查更新」报已是最新
    // （Rust 版的 current 是 Cargo 版本号，不带界面上的「 Rust」）
    const updateListeners = new Set();
    let skippedVersion = '';
    const mockUpdate = qs.get('update') ? {
      version: RS ? '0.2.3' : '0.1.12', current: RS ? '0.2.2' : state.version, date: '2026-12-10', hasDownload: qs.get('update') !== 'nodl',
      // 示例文字（取自 0.2.2 / 0.1.11 的更新说明）
      notes: RS ? ['丢包时控制端不再卡（耐心补包）', 'FlexFEC 纠错，随机丢包不压画质', '连接类型显示更准、手机控制更稳']
        : ['跨网络有丢包时不再卡（快速滚动 4→29 帧/秒）', '画面纠错，清晰度能自动回升', '连接类型显示更准']
    } : null;
    const emitUpdate = (m) => updateListeners.forEach((cb) => cb(m));
    const snap = () => JSON.parse(JSON.stringify(state));
    const emit = () => { const s = snap(); listeners.forEach((cb) => cb(s)); };
    const wait = (ms) => new Promise((r) => setTimeout(r, ms || 60));
    if (qs.get('offline') !== '1') setTimeout(() => { state.deviceId = '835948575'; state.online = true; emit(); }, 400);
    else state.deviceId = '835948575';

    return {
      platform,
      appName: RS ? 'PP远程 Rust' : undefined,
      __mock: true,
      async getState() { await wait(20); return snap(); },
      onState(cb) { listeners.add(cb); return () => listeners.delete(cb); },
      async setAllowRemote(v) { await wait(); state.allowRemote = !!v; emit(); },
      async setVerifyMode(m) { await wait(); if (['temp', 'fixed', 'both'].includes(m)) state.verifyMode = m; emit(); },
      async refreshTempCode() { await wait(); state.tempCode = genCode(); emit(); },
      async setFixedPassword(pw) {
        await wait();
        if (typeof pw !== 'string') return { ok: false, error: '参数无效' };
        if (pw === '') { fixedPassword = ''; state.hasFixedPassword = false; emit(); return { ok: true }; }
        if (pw.length < 6 || pw.length > 32) return { ok: false, error: '固定密码需为 6-32 位' };
        fixedPassword = pw; state.hasFixedPassword = !!fixedPassword; emit();
        return { ok: true };
      },
      async setSettings(p) {
        await wait();
        ['deviceName', 'refreshAfterSession', 'requireConfirm', 'serverUrl', 'launchAtLogin', 'defaultQuality', 'updateAutoCheck'].forEach((k) => { if (p && k in p) state[k] = p[k]; });
        if (p && 'language' in p) {
          // 预览里切换语言：'' 跟随浏览器语言
          state.language = p.language;
          state.lang = p.language === 'en' || (p.language === '' && /^en/i.test(navigator.language || '')) ? 'en' : 'zh-CN';
        }
        emit();
      },
      async connect(targetId) {
        await wait(300);
        const id = String(targetId || '').replace(/\s+/g, '');
        if (!/^\d{9}$/.test(id)) return { ok: false, error: '设备 ID 应为 9 位数字' };
        if (id === state.deviceId) return { ok: false, error: '不能连接本机' };
        const d = devices.find((x) => x.id === id);
        if (d) d.lastConnectedAt = Date.now();
        else devices.push({ id, name: '设备 ' + id.slice(0, 3), platform: 'win', remark: '', favorite: false, lastConnectedAt: Date.now(), online: true });
        return { ok: true };
      },
      async getDevices() { await wait(30); return JSON.parse(JSON.stringify(devices)); },
      async setDeviceFavorite(id, v) { await wait(); const d = devices.find((x) => x.id === id); if (d) d.favorite = !!v; },
      async setDeviceRemark(id, r) { await wait(); const d = devices.find((x) => x.id === id); if (d) d.remark = String(r || ''); },
      async removeDevice(id) { await wait(); devices = devices.filter((x) => x.id !== id); },
      async clearDevicePassword(id) { await wait(); const d = devices.find((x) => x.id === id); if (d) d.savedPassword = false; },
      async copyText(txt) { try { await navigator.clipboard.writeText(txt); } catch (e) { /* 预览环境可能无剪贴板权限 */ } },
      async openExternal(url) { if (/^https:\/\//.test(url)) window.open(url, '_blank', 'noopener'); },
      async checkPermissions() {
        await wait();
        if (platform !== 'mac') return { screen: 'granted', accessibility: true };
        return { screen: screenPerm, accessibility: accessPerm };
      },
      async openPermissionSettings(kind) {
        await wait();
        if (kind === 'screen') screenPerm = 'granted';
        if (kind === 'accessibility') accessPerm = true;
      },
      async getUpdate() { await wait(20); return mockUpdate && mockUpdate.version !== skippedVersion ? Object.assign({}, mockUpdate) : null; },
      async checkUpdate() {
        await wait(500);
        const res = mockUpdate ? { status: 'available', info: Object.assign({}, mockUpdate) } : { status: 'latest', info: null };
        emitUpdate(Object.assign({ manual: true, current: state.version }, res));
        return Object.assign({ current: state.version }, res);
      },
      async skipUpdate(v) { await wait(); skippedVersion = String(v); },
      async openUpdate(kind) { await wait(); console.log('[mock] openUpdate', kind); },
      onUpdate(cb) { updateListeners.add(cb); return () => updateListeners.delete(cb); }
    };
  }
  /* i18n-ignore-end */

  if (!window.ppdesk) window.ppdesk = createMock();
  const api = window.ppdesk;
  // 系统设置里显示的应用名（「PPDesk PP远程」，与 Electron 版的「PP远程」是两个条目）；这是系统里的真实名字，不翻译
  const APP_NAME = (api && api.appName) || 'PP远程'; // i18n-ignore
  const QS = new URLSearchParams(location.search);
  /** 界面上的品牌名：中文「PP远程」，英文「PPDesk」 */
  // 注入的 appName 是窗口创建时的语言下的名字；切回中文后不能沿用英文名
  function brand() { return I18N.isEn ? 'PPDesk' : (api.appName && api.appName !== 'PPDesk' ? api.appName : t('PP远程')); }

  /* ======================= 工具函数 ======================= */
  const $ = (sel, root) => (root || document).querySelector(sel);
  const $$ = (sel, root) => Array.from((root || document).querySelectorAll(sel));
  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }
  function el(html) { const node = document.createElement('template'); node.innerHTML = html.trim(); return node.content.firstElementChild; }
  function fmtId(id) {
    const d = String(id || '').replace(/\D/g, '');
    return d.replace(/(\d{3})(?=\d)/g, '$1 ');
  }
  function pad2(n) { return n < 10 ? '0' + n : String(n); }
  function relTime(ts) {
    if (!ts) return t('从未连接');
    const diff = Date.now() - ts;
    if (diff < 60e3) return t('刚刚');
    if (diff < 3600e3) return t('{n} 分钟前', { n: Math.floor(diff / 60e3) });
    if (diff < 86400e3) return t('{n} 小时前', { n: Math.floor(diff / 3600e3) });
    if (diff < 2 * 86400e3) return t('昨天');
    if (diff < 30 * 86400e3) return t('{n} 天前', { n: Math.floor(diff / 86400e3) });
    const d = new Date(ts);
    return d.getFullYear() + '-' + pad2(d.getMonth() + 1) + '-' + pad2(d.getDate());
  }
  function duration(ms) {
    const s = Math.max(0, Math.floor(ms / 1000));
    return pad2(Math.floor(s / 3600)) + ':' + pad2(Math.floor((s % 3600) / 60)) + ':' + pad2(s % 60);
  }
  /** 对方/设备的显示名：有名字时「名字（ID）」，否则只有 ID */
  function peerLabel(name, id) { return name ? t('{name}（{id}）', { name, id: fmtId(id) }) : fmtId(id); }
  function deviceTitle(d) { return d.remark || d.name || t('设备 {id}', { id: fmtId(d.id) }); }
  function errText(r, fallback) { return (r && r.error) ? String(r.error) : fallback; }
  const FAIL = { failed: true };
  /** 调用 API，异常时提示并返回 FAIL */
  async function safe(promise, failMsg) {
    try { return await promise; } catch (e) { console.error(e); toast(failMsg || t('操作失败：{msg}', { msg: e && e.message ? e.message : e }), 'err'); return FAIL; }
  }

  function fillIcons(root) {
    $$('[data-icon]', root).forEach((n) => { if (!n.firstElementChild) n.innerHTML = ic(n.getAttribute('data-icon')); });
  }

  /* ======================= Toast ======================= */
  function toast(msg, type) {
    type = type || 'ok';
    const iconName = type === 'err' ? 'errorCircle' : type === 'info' ? 'info' : 'checkCircle';
    const node = el('<div class="toast ' + type + '">' + ic(iconName) + '<span>' + esc(msg) + '</span></div>');
    $('#toast-layer').appendChild(node);
    const layer = $('#toast-layer');
    while (layer.children.length > 3) layer.removeChild(layer.firstChild);
    setTimeout(() => { node.classList.add('leave'); setTimeout(() => node.remove(), 220); }, type === 'err' ? 3200 : 2200);
    return node;
  }

  /* ======================= 弹出层 ======================= */
  let currentPop = null;
  function closePopover() {
    if (!currentPop) return;
    const p = currentPop;
    currentPop = null;
    if (p.anchor) p.anchor.classList.remove('open');
    if (p.timer) clearInterval(p.timer);
    p.node.remove();
    if (p.onClose) p.onClose();
  }
  /** 打开锚定在 anchor 下方的弹出层；再次点击同一 anchor 关闭。
   *  opts.rect：锚点位置（父菜单会先被关掉，子菜单要在关掉前取好位置）；opts.side === 'right'：贴在锚点右侧，放不下则翻到左侧 */
  function openPopover(anchor, node, opts) {
    opts = opts || {};
    if (currentPop && currentPop.anchor === anchor) { closePopover(); return null; }
    closePopover();
    node.classList.add('popover');
    const layer = $('#popover-layer');
    layer.appendChild(node);
    const r = opts.rect || anchor.getBoundingClientRect();
    const w = node.offsetWidth;
    const h = node.offsetHeight;
    let left;
    let top;
    if (opts.side === 'over') {
      // 盖在原位置上：右边与 rect 对齐，顶部与 rect 顶部对齐（父菜单已关，子菜单接着出现在原地）
      left = r.right - w;
      top = r.top;
    } else if (opts.side === 'right') {
      left = r.right + 6;
      if (left + w > window.innerWidth - 8) left = r.left - w - 6;
      top = r.top - 6;
    } else {
      left = opts.align === 'right' ? r.right - w : r.left;
      top = r.bottom + 6;
    }
    left = Math.max(8, Math.min(left, window.innerWidth - w - 8));
    if (top + h > window.innerHeight - 8) top = Math.max(8, opts.side === 'right' ? window.innerHeight - h - 8 : r.top - h - 6);
    node.style.left = left + 'px';
    node.style.top = top + 'px';
    anchor.classList.add('open');
    currentPop = { node, anchor, onClose: opts.onClose, timer: null };
    return currentPop;
  }
  document.addEventListener('mousedown', (e) => {
    if (!currentPop) return;
    if (currentPop.node.contains(e.target) || currentPop.anchor.contains(e.target)) return;
    closePopover();
  }, true);
  window.addEventListener('resize', closePopover);
  window.addEventListener('blur', () => { /* 保持弹出层，切回窗口仍可继续操作 */ });

  /** items: [{icon,text,onClick(row),danger,checked,toggle:{value,onChange},sep,title,note,hint,submenu,keepOpen}] */
  function buildMenu(items, extraClass) {
    const root = el('<div class="menu ' + (extraClass || '') + '"></div>');
    items.forEach((it) => {
      if (it.sep) { root.appendChild(el('<div class="menu-sep"></div>')); return; }
      if (it.title) { root.appendChild(el('<div class="menu-title">' + esc(it.title) + '</div>')); return; }
      if (it.note) { root.appendChild(el('<div class="menu-note">' + esc(it.note) + '</div>')); return; }
      if (it.toggle) {
        const row = el('<label class="menu-item toggle"><span class="mi-icon">' + ic(it.icon) + '</span><span class="mi-text">' + esc(it.text) +
          '</span><span class="switch small"><input type="checkbox"' + (it.toggle.value ? ' checked' : '') + '><span class="slider"></span></span></label>');
        const cb = $('input', row);
        cb.addEventListener('change', () => it.toggle.onChange(cb.checked));
        root.appendChild(row);
        return;
      }
      const b = el('<button class="menu-item' + (it.danger ? ' danger' : '') + '" type="button">' +
        (it.icon !== undefined ? '<span class="mi-icon">' + ic(it.icon) + '</span>' : '') +
        '<span class="mi-text">' + esc(it.text) + '</span>' +
        (it.hint ? '<span class="mi-hint">' + esc(it.hint) + '</span>' : '') +
        (it.submenu ? '<span class="mi-arrow">' + ic('chevronRight') + '</span>' : '') +
        (it.checked !== undefined ? '<span class="mi-check">' + (it.checked ? ic('check') : '') + '</span>' : '') + '</button>');
      b.addEventListener('click', () => { if (!it.keepOpen) closePopover(); it.onClick && it.onClick(b); });
      root.appendChild(b);
    });
    return root;
  }

  /* ======================= 对话框 ======================= */
  const modalStack = [];
  /** opts: {title, body(Node|string), wide, keepOnLang, actions:[{text, kind, onClick(close)=>bool|Promise, left}] , onClose} */
  function openModal(opts) {
    closePopover();
    const mask = el('<div class="modal-mask"><div class="modal' + (opts.wide ? ' wide' : '') + '" role="dialog" aria-modal="true">' +
      '<div class="modal-head"><h3>' + esc(opts.title || '') + '</h3><button class="icon-btn modal-x" type="button" title="' + esc(t('关闭')) + '">' + ic('close') + '</button></div>' +
      '<div class="modal-body"></div><div class="modal-foot"></div></div></div>');
    const body = $('.modal-body', mask);
    if (typeof opts.body === 'string') body.innerHTML = opts.body; else if (opts.body) body.appendChild(opts.body);
    const foot = $('.modal-foot', mask);
    let closed = false;
    const close = () => {
      if (closed) return;
      closed = true;
      const i = modalStack.indexOf(close);
      if (i >= 0) modalStack.splice(i, 1);
      mask.remove();
      if (opts.onClose) opts.onClose();
    };
    // 切换语言时不自动关闭的弹窗（SSH 配对请求：关掉会被当作拒绝）
    close.keepOnLang = !!opts.keepOnLang;
    const left = (opts.actions || []).filter((a) => a.left);
    const right = (opts.actions || []).filter((a) => !a.left);
    left.concat([{ spacer: true }]).concat(right).forEach((a) => {
      if (a.spacer) { foot.appendChild(el('<span class="spacer"></span>')); return; }
      const cls = a.kind === 'primary' ? 'btn btn-primary' : a.kind === 'danger' ? 'btn btn-danger-fill' : a.kind === 'link-danger' ? 'btn btn-danger' : 'btn';
      const b = el('<button class="' + cls + '" type="button">' + esc(a.text) + '</button>');
      if (a.id) b.id = a.id;
      b.addEventListener('click', async () => {
        if (!a.onClick) { close(); return; }
        b.disabled = true;
        try {
          const keep = await a.onClick(close);
          if (keep !== false) close();
        } finally { b.disabled = false; }
      });
      foot.appendChild(b);
    });
    $('.modal-x', mask).addEventListener('click', close);
    mask.addEventListener('mousedown', (e) => { if (e.target === mask) mask.dataset.down = '1'; });
    mask.addEventListener('mouseup', (e) => { if (e.target === mask && mask.dataset.down === '1') close(); mask.dataset.down = ''; });
    $('#modal-layer').appendChild(mask);
    modalStack.push(close);
    const first = $('input', body);
    if (first) setTimeout(() => { first.focus(); first.select && first.select(); }, 30);
    return { close, root: mask, body };
  }

  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    if (currentPop) { closePopover(); return; }
    if (modalStack.length) modalStack[modalStack.length - 1]();
  });

  /* ======================= 状态 ======================= */
  let state = null;
  let devices = [];
  let perms = null;
  let page = 'assist';
  let codeVisible = true;
  let pendingVerifyMode = null;
  let editingName = false;
  let lastSessionIds = null;
  const search = { all: '', fav: '' };

  const NOTICE_KEY = 'ppdesk.notices';
  let notices = [];
  try { notices = JSON.parse(localStorage.getItem(NOTICE_KEY) || '[]') || []; } catch (e) { notices = []; }
  if (!Array.isArray(notices)) notices = [];
  if (!localStorage.getItem('ppdesk.welcomed')) {
    notices.unshift({ ts: Date.now(), kind: 'welcome', read: false });
    try { localStorage.setItem('ppdesk.welcomed', '1'); } catch (e) { /* 忽略 */ }
  }
  function saveNotices() {
    notices = notices.slice(0, 50);
    try { localStorage.setItem(NOTICE_KEY, JSON.stringify(notices)); } catch (e) { /* 忽略 */ }
    renderBadges();
  }
  /** 通知只存原始数据（名字、ID、时长等），显示时才翻译，切换语言后仍是当前语言 */
  function addNotice(kind, extra) { notices.unshift(Object.assign({ ts: Date.now(), kind, read: false }, extra)); saveNotices(); }
  function noticeText(n) {
    if (n.text !== undefined) return n.text; // 旧版本存下的中文文字
    switch (n.kind) {
      case 'welcome': return t('欢迎使用PP远程！把「设备 ID」和「验证码」发给伙伴，对方即可远程协助你。');
      case 'host': return t('设备 {who} 开始远程控制本机', { who: peerLabel(n.name, n.id) });
      case 'controller': return t('已连接到设备 {who}', { who: peerLabel(n.name, n.id) });
      case 'end': return t('与设备 {who} 的远程会话已结束（时长 {dur}）', { who: peerLabel(n.name, n.id), dur: n.dur });
      case 'recent': return t('连接了设备 {name}（{id}）', { name: n.name, id: fmtId(n.id) });
      default: return '';
    }
  }

  /** 以下文字随语言变化，用函数现取（切换语言后整体重新渲染） */
  function verifyLabel(m) {
    return { temp: t('仅使用临时验证码'), fixed: t('仅使用固定密码'), both: t('临时验证码和固定密码') }[m] || t('仅使用临时验证码');
  }
  function qualityLabel(q) { return { smooth: t('流畅'), balanced: t('均衡'), hd: t('高清') }[q]; }
  function pageTitle(p) { return { assist: t('远程协助'), all: t('全部设备'), fav: t('收藏设备'), local: t('本机') }[p]; }
  const PAGES = ['assist', 'all', 'fav', 'local'];

  /* ======================= 页面切换 ======================= */
  function setPage(p) {
    if (!PAGES.includes(p)) p = 'assist';
    page = p;
    closePopover();
    $$('.nav-item').forEach((n) => n.classList.toggle('active', n.dataset.page === p));
    $$('.page').forEach((n) => n.classList.toggle('active', n.id === 'page-' + p));
    $('#page-title').textContent = pageTitle(p);
    $('#content').scrollTop = 0;
    if (p === 'all' || p === 'fav') loadDevices();
    if (p === 'local') { checkPerms(); renderLocal(); }
    if (p === 'assist') renderRecent();
  }

  /* ======================= 数据加载 ======================= */
  async function loadDevices() {
    try {
      const list = await api.getDevices();
      devices = Array.isArray(list) ? list : [];
    } catch (e) { console.error(e); devices = []; }
    renderDevicePages();
    renderRecent();
  }

  async function checkPerms() {
    try { perms = await api.checkPermissions(); } catch (e) { console.error(e); perms = null; }
    renderPermBanner();
    if (page === 'local') renderLocal();
    return perms;
  }

  function onState(s) {
    if (!s) return;
    const prev = state;
    state = s;
    // 语言：Rust 版 state.lang 是解析后的实际语言；和当前不同就切换（I18N.onChange 会调 relocalize 重新渲染）
    if (s.lang && s.lang !== I18N.lang) I18N.setLang(s.lang);
    trackSessions(prev, s);
    renderAll();
    if (prev && prev.allowRemote !== s.allowRemote && s.allowRemote) checkPerms();
  }

  /** 语言切换后：关掉弹窗和菜单，整体重新渲染（静态 HTML 文字由 i18n.js 自己更新） */
  function relocalize() {
    closePopover();
    modalStack.slice().forEach((close) => { if (!close.keepOnLang) close(); });
    syncTitle();
    $('#page-title').textContent = pageTitle(page);
    renderAll();
    renderDevicePages();
    renderRecent();
    renderUpdate();
    if (sshMounted) mountSsh();
  }

  function syncTitle() { document.title = brand(); }

  // 对方（正在远程控制本机的人）请求 SSH 配对：本机用户决定拒绝 / 24 小时 / 一直允许，60 秒不选算拒绝
  if (api && typeof api.onSshPair === 'function') {
    api.onSshPair((m) => {
      if (!m || !m.connId) return;
      let left = 60, answered = false, timer = 0;
      const who = m.name ? t('{name}（设备 {id}）', { name: m.name, id: fmtId(m.peerId) }) : t('设备 {id}', { id: fmtId(m.peerId) });
      const body = el('<div><p class="modal-text"></p><p class="modal-text">' + t('允许后，对方用这台电脑专用的密钥就能通过 SSH 登录本机当前账户，不需要密码，也不需要 PP远程 验证码。只有这一把钥匙能登录，换电脑或换钥匙都登不上；可以随时在「管理授权」里撤销。') + '</p><p class="form-help"></p><p class="form-help ssh-pair-left"></p></div>');
      $$('p', body)[0].textContent = t('{who} 请求通过 SSH 连接这台电脑，用来帮你安装软件、排查环境问题。', { who });
      $$('p', body)[2].textContent = t('密钥指纹：{fp}', { fp: m.fingerprint || '' });
      const reply = async (decision) => {
        if (answered) return;
        answered = true;
        clearInterval(timer);
        const r = await safe(api.sshPairReply(m.connId, decision));
        if (r === FAIL || decision === 'deny') return;
        if (r && r.ok) {
          toast(decision === 'always' ? t('已允许对方通过 SSH 登录本机') : t('已允许对方通过 SSH 登录本机，24 小时后自动失效'));
          if (!r.running) toast(t('本机 SSH 还没开启，对方暂时连不上，请点「开启 SSH」'), 'err');
          refreshSshRow();
        } else if (r) {
          toast(t('配对没有完成：{reason}', { reason: r.reason || t('未知原因') }), 'err');
        }
      };
      const dlg = openModal({ title: t('SSH 配对请求'), keepOnLang: true, body, actions: [
        { text: t('拒绝'), left: true, onClick: () => reply('deny') },
        { text: t('仅 24 小时'), onClick: () => reply('temp') },
        { text: t('一直允许'), kind: 'primary', onClick: () => reply('always') },
      ] });
      const tick = () => {
        $('.ssh-pair-left', body).textContent = t('{n} 秒后自动拒绝', { n: left });
        if (left-- <= 0) dlg.close();
      };
      tick();
      timer = setInterval(tick, 1000);
    });
  }
  if (api && typeof api.onToast === 'function') {
    api.onToast((m) => { if (m && m.text) toast(String(m.text).slice(0, 200), m.type === 'error' ? 'err' : 'info'); });
  // 菜单栏「反馈问题…」
  if (typeof api.onFeedback === 'function') api.onFeedback(() => feedbackAction());
  }

  function trackSessions(prev, s) {
    const list = Array.isArray(s.activeSessions) ? s.activeSessions : [];
    const ids = new Set(list.map((x) => x.connId));
    if (lastSessionIds === null) { lastSessionIds = new Map(list.map((x) => [x.connId, x])); return; }
    list.forEach((x) => {
      if (lastSessionIds.has(x.connId)) return;
      if (x.role === 'host') {
        addNotice('host', { name: x.peerName, id: x.peerId });
        toast(t('设备 {who} 正在远程控制本机', { who: peerLabel(x.peerName, x.peerId) }), 'info');
      } else {
        addNotice('controller', { name: x.peerName, id: x.peerId });
        loadDevices(); // 新设备刚写入历史，立即刷新「最近连接」
      }
    });
    lastSessionIds.forEach((x, id) => {
      if (ids.has(id)) return;
      addNotice('end', { name: x.peerName, id: x.peerId, dur: duration(Date.now() - (x.startedAt || Date.now())) });
      if (x.role === 'controller') loadDevices();
    });
    lastSessionIds = new Map(list.map((x) => [x.connId, x]));
  }

  /* ======================= 渲染 ======================= */
  function renderAll() {
    if (!state) return;
    renderSidebar();
    renderAssist();
    renderBadges();
    renderPermBanner();
    if (page === 'local' && !editingName) renderLocal();
  }

  function renderSidebar() {
    $('#nav-local-icon').innerHTML = platIcon(state.platform || api.platform);
    $('#nav-local-name').textContent = state.deviceName || t('本机');
    const dot = $('#foot-dot');
    dot.className = 'status-dot' + (state.online ? ' on' : '');
    const foot = $('#foot-status');
    const enc = state.serverSecure ? ' · ' + t('已加密') : state.serverInsecure ? ' · ' + t('未加密') : '';
    foot.textContent = (state.online ? t('已连接服务器') : t('正在连接服务器…')) + enc;
    foot.title = state.serverSecure ? t('信令经 wss://（TLS）加密传输') : state.serverInsecure ? t('ws:// 是明文连接，建议服务器配置 TLS 后改用 wss://') : '';
    $('#foot-version').textContent = state.version ? 'v' + state.version : '';
  }

  function renderBadges() {
    const n = state && Array.isArray(state.activeSessions) ? state.activeSessions.length : 0;
    const bs = $('#badge-sessions');
    bs.textContent = String(n);
    bs.classList.toggle('hidden', n === 0);
    const unread = notices.filter((x) => !x.read).length;
    const bn = $('#badge-notice');
    bn.textContent = unread > 99 ? '99+' : String(unread);
    bn.classList.toggle('hidden', unread === 0);
  }

  function renderAssist() {
    const s = state;
    $('#sw-allow').checked = !!s.allowRemote;
    $('#self-body').classList.toggle('disabled', !s.allowRemote);

    const idEl = $('#self-id');
    if (s.online && s.deviceId) { idEl.textContent = fmtId(s.deviceId); idEl.classList.remove('muted'); }
    else { idEl.textContent = t('连接服务器中…'); idEl.classList.add('muted'); }

    $('#verify-label').textContent = verifyLabel(s.verifyMode);

    const codeEl = $('#self-code');
    const eye = $('#btn-eye');
    const usesTemp = s.verifyMode !== 'fixed';
    eye.classList.toggle('hidden', !usesTemp);
    if (usesTemp) {
      codeEl.textContent = codeVisible ? (s.tempCode || '--------') : '••••••••';
      codeEl.classList.toggle('masked', !codeVisible);
      codeEl.classList.remove('muted');
      eye.innerHTML = ic(codeVisible ? 'eye' : 'eyeOff');
      eye.title = codeVisible ? t('隐藏验证码') : t('显示验证码');
    } else {
      codeEl.textContent = s.hasFixedPassword ? t('已设置固定密码') : t('未设置固定密码');
      codeEl.classList.add('muted');
      codeEl.classList.remove('masked');
    }

    let hint;
    if (s.verifyMode === 'fixed') hint = s.hasFixedPassword ? t('伙伴需输入你设置的固定密码才能连接') : t('请先通过右侧齿轮设置固定密码');
    else {
      hint = s.refreshAfterSession ? t('每次远控结束刷新') : t('验证码不会自动刷新，可通过齿轮菜单手动刷新');
      if (s.verifyMode === 'both') hint += ' · ' + (s.hasFixedPassword ? t('也可使用固定密码') : t('尚未设置固定密码'));
    }
    if (s.requireConfirm) hint += ' · ' + t('连接前需本机确认');
    if (s.hostLockedUntil && s.hostLockedUntil > Date.now()) {
      const until = new Date(s.hostLockedUntil);
      const hhmm = String(until.getHours()).padStart(2, '0') + ':' + String(until.getMinutes()).padStart(2, '0');
      hint = t('验证失败次数过多，已暂停接受远程连接至 {time}', { time: hhmm }) + ' · ' + hint;
    }
    $('#code-hint').textContent = hint;
    $('#btn-share').disabled = !s.deviceId;
    updateConnectBtn();
  }

  function renderPermBanner() {
    const b = $('#perm-banner');
    const platform = (state && state.platform) || api.platform;
    const need = platform === 'mac' && state && state.allowRemote && perms &&
      (perms.screen !== 'granted' || !perms.accessibility);
    b.classList.toggle('hidden', !need);
    if (!need) return;
    const noScreen = perms.screen !== 'granted';
    const noAccess = !perms.accessibility;
    $('#perm-btn-screen').classList.toggle('hidden', !noScreen);
    $('#perm-btn-access').classList.toggle('hidden', !noAccess);
    const parts = [];
    if (noScreen) parts.push(t('「屏幕录制」权限（伙伴才能看到本机画面）'));
    if (noAccess) parts.push(t('「辅助功能」权限（伙伴才能操作鼠标键盘）'));
    $('#perm-banner-desc').textContent = t('请在系统设置中为「{app}」开启{perms}，授权后可能需要重启应用。', { app: APP_NAME, perms: parts.join(t('和')) });
  }

  /* ---------- 最近连接 ---------- */
  function sortedRecent() {
    return devices.filter((d) => d.lastConnectedAt).sort((a, b) => b.lastConnectedAt - a.lastConnectedAt).slice(0, 6);
  }
  function renderRecent() {
    const list = $('#recent-list');
    const items = sortedRecent();
    list.innerHTML = '';
    if (!items.length) {
      list.appendChild(el('<div class="recent-empty">' + t('还没有连接记录，输入伙伴的设备 ID 开始第一次远程协助吧') + '</div>'));
      $('#recent-more').classList.add('hidden');
      return;
    }
    $('#recent-more').classList.remove('hidden');
    items.forEach((d) => {
      const b = el('<button class="recent-item" type="button" title="' + esc(t('连接 {id}', { id: fmtId(d.id) })) + '">' +
        '<span class="plat ' + esc(d.platform) + '">' + platIcon(d.platform) + '<span class="dot' + (d.online ? ' on' : '') + '"></span></span>' +
        '<span class="r-text"><div class="r-name">' + esc(deviceTitle(d)) + '</div><div class="r-id">' + esc(fmtId(d.id)) + '</div></span></button>');
      b.addEventListener('click', () => { $('#partner-id').value = fmtId(d.id); updateConnectBtn(); doConnect(d.id); });
      list.appendChild(b);
    });
  }

  /* ---------- 设备页 ---------- */
  function renderDevicePages() {
    $('#nav-all-count').textContent = devices.length ? String(devices.length) : '';
    const favCount = devices.filter((d) => d.favorite).length;
    $('#nav-fav-count').textContent = favCount ? String(favCount) : '';
    renderGrid('all');
    renderGrid('fav');
  }

  function matchSearch(d, q) {
    if (!q) return true;
    q = q.toLowerCase().replace(/\s+/g, '');
    return [d.name, d.remark, d.id].some((v) => String(v || '').toLowerCase().replace(/\s+/g, '').includes(q));
  }

  function renderGrid(kind) {
    const grid = $('#grid-' + kind);
    const base = kind === 'fav' ? devices.filter((d) => d.favorite) : devices.slice();
    base.sort((a, b) => (Number(!!b.favorite) - Number(!!a.favorite)) || (b.lastConnectedAt || 0) - (a.lastConnectedAt || 0));
    const q = search[kind];
    const list = base.filter((d) => matchSearch(d, q));
    const online = base.filter((d) => d.online).length;
    $('#count-' + kind).textContent = base.length ? t('共 {n} 台 · {m} 台在线', { n: base.length, m: online }) : '';
    grid.innerHTML = '';
    if (!base.length) {
      const isFav = kind === 'fav';
      const empty = el('<div class="empty"><div class="empty-art">' + ic(isFav ? 'emptyStar' : 'emptyDevices') + '</div>' +
        '<div class="empty-title">' + (isFav ? t('还没有收藏设备') : t('暂无设备')) + '</div>' +
        '<div class="empty-desc">' + (isFav ? t('在「全部设备」中点击星标，常用设备会出现在这里') : t('远程连接过的设备会自动出现在这里')) + '</div>' +
        '<button class="btn btn-primary" type="button">' + (isFav ? t('查看全部设备') : t('去连接伙伴设备')) + '</button></div>');
      $('button', empty).addEventListener('click', () => {
        if (isFav) setPage('all'); else { setPage('assist'); setTimeout(() => $('#partner-id').focus(), 50); }
      });
      grid.appendChild(empty);
      return;
    }
    if (!list.length) {
      grid.appendChild(el('<div class="empty"><div class="empty-art">' + ic('emptySearch') + '</div><div class="empty-title">' + t('没有找到匹配的设备') + '</div><div class="empty-desc">' + t('试试搜索设备名、备注或设备 ID') + '</div></div>'));
      return;
    }
    list.forEach((d) => grid.appendChild(deviceCard(d)));
  }

  function deviceCard(d) {
    const onlineText = d.online === true ? t('在线') : d.online === false ? t('离线') : t('状态未知');
    const card = el('<div class="device-card">' +
      '<div class="dc-top">' +
      '<span class="plat ' + esc(d.platform) + '">' + platIcon(d.platform) + '</span>' +
      '<div class="dc-main"><div class="dc-name" title="' + esc(deviceTitle(d)) + '">' + esc(deviceTitle(d)) + '</div>' +
      '<div class="dc-id">' + esc(fmtId(d.id)) +
      (d.savedPassword ? ' <span class="dc-saved-pw" title="' + esc(t('已记住密码，连接时自动验证（可在「更多」里清除）')) + '">' + ic('lock') + '</span>' : '') + '</div>' +
      (d.remark && d.name ? '<div class="dc-sub">' + esc(d.name) + ' · ' + esc(platName(d.platform)) + '</div>' : '<div class="dc-sub">' + esc(platName(d.platform)) + '</div>') +
      '</div>' +
      '<div class="dc-actions">' +
      '<button class="icon-btn star-btn' + (d.favorite ? ' on' : '') + '" type="button" title="' + esc(d.favorite ? t('取消收藏') : t('收藏')) + '">' + ic(d.favorite ? 'starFill' : 'star') + '</button>' +
      '<button class="icon-btn more-btn" type="button" title="' + esc(t('更多')) + '">' + ic('more') + '</button>' +
      '</div></div>' +
      '<div class="dc-bottom"><div class="dc-meta"><span class="status-dot ' + (d.online === true ? 'on' : 'off') + '"></span>' + onlineText + ' · ' + esc(relTime(d.lastConnectedAt)) + '</div>' +
      '<button class="btn btn-small btn-primary" type="button">' + t('连接') + '</button></div></div>');
    $('.star-btn', card).addEventListener('click', async () => {
      if (await safe(api.setDeviceFavorite(d.id, !d.favorite)) === FAIL) return;
      toast(d.favorite ? t('已取消收藏') : t('已加入收藏'));
      loadDevices();
    });
    $('.more-btn', card).addEventListener('click', (e) => {
      const menu = buildMenu([
        { icon: 'link', text: t('连接'), onClick: () => doConnect(d.id) },
        { icon: 'edit', text: t('修改备注'), onClick: () => remarkDialog(d) },
        { icon: 'copy', text: t('复制设备 ID'), onClick: async () => { if (await safe(api.copyText(fmtId(d.id))) === FAIL) return; toast(t('设备 ID 已复制')); } },
      ].concat(d.savedPassword && typeof api.clearDevicePassword === 'function' ? [
        { icon: 'lock', text: t('清除保存的密码'), onClick: async () => {
          if (await safe(api.clearDevicePassword(d.id)) === FAIL) return;
          toast(t('已清除保存的密码，下次连接需要重新输入'));
          loadDevices();
        } },
      ] : []).concat([
        { sep: true },
        { icon: 'trash', text: t('删除记录'), danger: true, onClick: () => removeDialog(d) }
      ]));
      openPopover(e.currentTarget, menu, { align: 'right' });
    });
    $('.dc-bottom .btn', card).addEventListener('click', () => doConnect(d.id));
    card.addEventListener('dblclick', (e) => { if (!e.target.closest('button')) doConnect(d.id); });
    return card;
  }

  function remarkDialog(d) {
    const body = el('<div><div class="form-row"><label>' + t('备注名') + '</label><input class="input" maxlength="40" placeholder="' + esc(t('例如：财务部-王会计')) + '"></div>' +
      '<div class="form-help">' + esc(d.name ? t('设备 {id}（{name}），备注只保存在本机', { id: fmtId(d.id), name: d.name }) : t('设备 {id}，备注只保存在本机', { id: fmtId(d.id) })) + '</div></div>');
    const input = $('input', body);
    input.value = d.remark || '';
    const save = async () => {
      if (await safe(api.setDeviceRemark(d.id, input.value.trim())) === FAIL) return;
      toast(t('备注已保存'));
      loadDevices();
    };
    const m = openModal({ title: t('修改备注'), body, actions: [{ text: t('取消') }, { text: t('保存'), kind: 'primary', onClick: save }] });
    input.addEventListener('keydown', async (e) => { if (e.key === 'Enter' && !e.isComposing) { await save(); m.close(); } });
  }

  function removeDialog(d) {
    openModal({
      title: t('删除设备记录'),
      body: '<p class="modal-text">' + esc(t('确定从设备列表中删除「{name}」（{id}）吗？删除后可通过设备 ID 重新连接。', { name: deviceTitle(d), id: fmtId(d.id) })) + '</p>',
      actions: [{ text: t('取消') }, {
        text: t('删除'), kind: 'danger', onClick: async () => {
          if (await safe(api.removeDevice(d.id)) === FAIL) return;
          toast(t('已删除设备记录'));
          loadDevices();
        }
      }]
    });
  }

  /* ---------- 本机页 ---------- */
  function permTag(ok, unknown) {
    if (unknown) return '<span class="tag">' + t('未知') + '</span>';
    return ok ? '<span class="tag ok">' + ic('check').replace('class="ic"', 'class="ic" style="width:12px;height:12px"') + t('已授权') + '</span>' : '<span class="tag bad">' + t('未授权') + '</span>';
  }
  function screenText(sc) {
    return { granted: t('已授权'), denied: t('已拒绝'), 'not-determined': t('未授权'), restricted: t('受限制'), unknown: t('未知') }[sc];
  }

  function renderLocal() {
    const root = $('#local-root');
    if (!state) { root.innerHTML = ''; return; }
    const s = state;
    const platform = s.platform || api.platform;
    const sessions = Array.isArray(s.activeSessions) ? s.activeSessions : [];
    let permRows = '';
    if (platform === 'mac') {
      const sc = perms ? perms.screen : 'unknown';
      const scOk = sc === 'granted';
      permRows =
        '<li class="info-row"><span class="info-key">' + t('屏幕录制') + '</span><span class="info-val">' +
        (perms ? (scOk ? permTag(true) : '<span class="tag bad">' + esc(screenText(sc) || t('未授权')) + '</span>') : permTag(false, true)) +
        (perms && !scOk ? '<button class="btn btn-small" data-perm="screen" type="button">' + t('去授权') + '</button>' : '') +
        '<span class="sub">' + t('伙伴查看本机画面需要') + '</span></span></li>' +
        '<li class="info-row"><span class="info-key">' + t('辅助功能') + '</span><span class="info-val">' +
        (perms ? permTag(!!perms.accessibility) : permTag(false, true)) +
        (perms && !perms.accessibility ? '<button class="btn btn-small" data-perm="accessibility" type="button">' + t('去授权') + '</button>' : '') +
        '<span class="sub">' + t('伙伴操作鼠标键盘需要') + '</span></span></li>';
    } else {
      permRows = '<li class="info-row"><span class="info-key">' + t('系统权限') + '</span><span class="info-val">' + permTag(true) + '<span class="sub">' + esc(t('{os} 无需额外授权', { os: platName(platform) })) + '</span></span></li>';
    }
    const sessionsHtml = sessions.length ? sessions.map((x) =>
      '<div class="session-line"><span class="tag ' + (x.role === 'host' ? 'warn' : 'ok') + '">' + (x.role === 'host' ? t('被控制') : t('控制中')) + '</span>' +
      '<span>' + esc(x.peerName || t('未知设备')) + '</span><span class="sub mono">' + esc(fmtId(x.peerId)) + '</span>' +
      '<span class="sub" data-started="' + esc(x.startedAt || '') + '">' + esc(duration(Date.now() - (x.startedAt || Date.now()))) + '</span></div>').join('') :
      '<span class="sub">' + t('当前没有进行中的远程会话') + '</span>';

    root.innerHTML =
      '<div class="card"><div class="local-hero">' +
      '<span class="plat ' + esc(platform) + '">' + platIcon(platform) + '</span>' +
      '<div style="flex:1;min-width:0">' +
      (editingName ?
        '<div class="local-name-edit"><input class="input" id="local-name-input" maxlength="40"><button class="btn btn-primary btn-small" id="local-name-save" type="button">' + t('保存') + '</button><button class="btn btn-small" id="local-name-cancel" type="button">' + t('取消') + '</button></div>' :
        '<div class="local-name-row"><span class="local-name">' + esc(s.deviceName || t('未命名设备')) + '</span><button class="icon-btn" id="local-name-edit" type="button" title="' + esc(t('修改设备名')) + '">' + ic('edit') + '</button></div>') +
      '<div class="local-sub">' + t('伙伴连接你时会看到这个名字') + '</div></div>' +
      '</div></div>' +

      '<div class="card"><h3 class="section-title">' + t('设备信息') + '</h3><ul class="info-list">' +
      '<li class="info-row"><span class="info-key">' + t('设备 ID') + '</span><span class="info-val"><span class="mono">' + (s.deviceId ? esc(fmtId(s.deviceId)) : t('尚未分配')) + '</span>' +
      (s.deviceId ? '<button class="icon-btn" id="local-copy-id" type="button" title="' + esc(t('复制设备 ID')) + '">' + ic('copy') + '</button>' : '') + '</span></li>' +
      '<li class="info-row"><span class="info-key">' + t('操作系统') + '</span><span class="info-val">' + esc(platName(platform)) + '</span></li>' +
      '<li class="info-row"><span class="info-key">' + t('应用版本') + '</span><span class="info-val">' + esc(t('PP远程 v{v}', { v: s.version || '0.0.0' })) + '</span></li>' +
      '<li class="info-row"><span class="info-key">' + t('信令服务器') + '</span><span class="info-val">' +
      (s.online ? '<span class="tag ok"><span class="status-dot on"></span>' + t('已连接') + '</span>' : '<span class="tag warn"><span class="status-dot"></span>' + t('连接中…') + '</span>') +
      '<span class="sub" title="' + esc(s.serverUrl) + '">' + esc(s.serverUrl || '') + '</span>' +
      (s.serverSecure ? '<span class="tag ok" title="' + esc(t('信令经 wss://（TLS）加密传输')) + '">' + t('已加密') + '</span>' : '') +
      (s.serverInsecure ? '<span class="tag warn" title="' + esc(t('ws:// 是明文连接，建议服务器配置 TLS 后改用 wss://')) + '">' + t('未加密') + '</span>' : '') +
      (s.serverUrlLocked ? '<span class="sub">' + t('（由环境变量 PPDESK_SERVER 锁定）') + '</span>' : '') + '</span></li>' +
      '<li class="info-row"><span class="info-key">' + t('允许远程协助') + '</span><span class="info-val"><span class="switch"><input type="checkbox" id="local-allow"' + (s.allowRemote ? ' checked' : '') + '><span class="slider"></span></span>' +
      '<span class="sub">' + (s.allowRemote ? t('伙伴可凭设备 ID 和验证码连接本机') : t('已关闭，任何人都无法连接本机')) + '</span></span></li>' +
      '</ul></div>' +

      '<div class="card"><div class="card-head"><h3 class="section-title">' + t('系统权限') + '</h3><button class="btn btn-small" id="local-recheck" type="button">' + ic('refresh') + t('检查权限') + '</button></div><ul class="info-list">' + permRows + '</ul></div>' +

      '<div class="card"><h3 class="section-title">' + t('当前会话') + '</h3>' + sessionsHtml + '</div>';

    if (editingName) {
      const input = $('#local-name-input');
      input.value = s.deviceName || '';
      input.focus();
      input.select();
      const save = async () => {
        const v = input.value.trim();
        if (!v) { input.classList.add('invalid'); toast(t('设备名不能为空'), 'err'); return; }
        editingName = false;
        if (await safe(api.setSettings({ deviceName: v })) === FAIL) return;
        toast(t('设备名已修改'));
        renderLocal();
      };
      $('#local-name-save').addEventListener('click', save);
      $('#local-name-cancel').addEventListener('click', () => { editingName = false; renderLocal(); });
      input.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && !e.isComposing) save();
        if (e.key === 'Escape') { e.stopPropagation(); editingName = false; renderLocal(); }
      });
    } else {
      $('#local-name-edit').addEventListener('click', () => { editingName = true; renderLocal(); });
    }
    const copyBtn = $('#local-copy-id');
    if (copyBtn) copyBtn.addEventListener('click', async () => { if (await safe(api.copyText(fmtId(s.deviceId))) === FAIL) return; toast(t('设备 ID 已复制')); });
    $('#local-allow').addEventListener('change', (e) => setAllow(e.target.checked));
    $('#local-recheck').addEventListener('click', async () => { await checkPerms(); toast(t('权限状态已更新'), 'info'); });
    $$('[data-perm]', root).forEach((b) => b.addEventListener('click', () => openPerm(b.dataset.perm)));
  }

  /* ======================= 交互：开始协助 ======================= */
  async function setAllow(v) {
    if (await safe(api.setAllowRemote(!!v)) === FAIL) { if (state) renderAssist(); return; }
    if (v) {
      const p = await checkPerms();
      const platform = (state && state.platform) || api.platform;
      if (platform === 'mac' && p && (p.screen !== 'granted' || !p.accessibility)) toast(t('已开启远程协助，还需授予系统权限'), 'info');
      else toast(t('已允许他人远程协助'));
    } else toast(t('已关闭远程协助'), 'info');
  }

  async function openPerm(kind) {
    if (await safe(api.openPermissionSettings(kind)) === FAIL) return;
    toast(t('请在系统设置中勾选「{app}」，完成后回到本窗口', { app: APP_NAME }), 'info');
    setTimeout(checkPerms, 1500);
  }

  function shareText() {
    const s = state;
    const id = fmtId(s.deviceId);
    if (s.verifyMode === 'fixed') return t('我的PP远程设备 ID：{id}，验证方式：固定密码（请向我索取）', { id });
    return t('我的PP远程设备 ID：{id}，验证码：{code}', { id, code: s.tempCode });
  }

  function verifyMenu(anchor) {
    const choose = async (m) => {
      if ((m === 'fixed' || m === 'both') && !state.hasFixedPassword) {
        pendingVerifyMode = m;
        fixedPasswordDialog(true);
        return;
      }
      if (await safe(api.setVerifyMode(m)) === FAIL) return;
      toast(t('验证方式已切换为「{mode}」', { mode: verifyLabel(m) }));
    };
    const menu = buildMenu(['temp', 'fixed', 'both'].map((m) => ({
      text: verifyLabel(m), checked: state.verifyMode === m, onClick: () => choose(m)
    })));
    menu.style.minWidth = '220px';
    openPopover(anchor, menu);
  }

  function gearMenu(anchor) {
    const menu = buildMenu([
      { icon: 'refresh', text: t('刷新验证码'), onClick: async () => { if (await safe(api.refreshTempCode()) === FAIL) return; codeVisible = true; renderAssist(); toast(t('验证码已刷新')); } },
      { icon: 'lock', text: state.hasFixedPassword ? t('修改固定密码') : t('设置固定密码'), onClick: () => fixedPasswordDialog(false) },
      { sep: true },
      { icon: 'timer', text: t('每次远控结束刷新'), toggle: { value: !!state.refreshAfterSession, onChange: (v) => safe(api.setSettings({ refreshAfterSession: v })) } },
      { icon: 'shield', text: t('需要本机确认'), toggle: { value: !!state.requireConfirm, onChange: (v) => safe(api.setSettings({ requireConfirm: v })) } },
      { note: t('开启「需要本机确认」后，伙伴验证通过还需你在本机点「允许」才能开始控制。') }
    ]);
    menu.style.width = '260px';
    openPopover(anchor, menu);
  }

  function fixedPasswordDialog(fromVerifySwitch) {
    const has = state.hasFixedPassword;
    const body = el('<div>' +
      (fromVerifySwitch ? '<p class="modal-text">' + t('切换到该验证方式前，需要先设置一个固定密码。') + '</p>' : '') +
      '<div class="form-row"><label>' + (has ? t('新密码') : t('固定密码')) + '</label><div class="pw-wrap"><input class="input" id="fp-1" type="password" maxlength="32" autocomplete="new-password" placeholder="' + esc(t('6-32 位')) + '"><button class="icon-btn" type="button" id="fp-eye" title="' + esc(t('显示密码')) + '">' + ic('eye') + '</button></div></div>' +
      '<div class="form-row"><label>' + t('确认密码') + '</label><input class="input" id="fp-2" type="password" maxlength="32" autocomplete="new-password" placeholder="' + esc(t('再次输入密码')) + '"></div>' +
      '<div class="form-error" id="fp-err"></div>' +
      '<div class="form-help">' + t('固定密码长期有效，适合远程连接自己的设备。请不要告诉陌生人，验证时区分大小写。建议使用 10 位以上并同时开启「需要本机确认」，这样即使密码泄露，也需要你在本机点「允许」才能被控制。') + '</div></div>');
    const p1 = $('#fp-1', body);
    const p2 = $('#fp-2', body);
    const err = $('#fp-err', body);
    $('#fp-eye', body).addEventListener('click', (e) => {
      const show = p1.type === 'password';
      p1.type = p2.type = show ? 'text' : 'password';
      e.currentTarget.innerHTML = ic(show ? 'eyeOff' : 'eye');
    });
    const submit = async () => {
      const a = p1.value;
      const b = p2.value;
      p1.classList.remove('invalid'); p2.classList.remove('invalid');
      if (a.length < 6 || a.length > 32) { err.textContent = t('密码长度需为 6-32 位'); p1.classList.add('invalid'); p1.focus(); return false; }
      if (a !== b) { err.textContent = t('两次输入的密码不一致'); p2.classList.add('invalid'); p2.focus(); return false; }
      const r = await safe(api.setFixedPassword(a));
      if (!r || !r.ok) { err.textContent = errText(r, t('设置失败，请重试')); return false; }
      if (pendingVerifyMode) {
        const m = pendingVerifyMode;
        pendingVerifyMode = null;
        if (await safe(api.setVerifyMode(m)) === FAIL) return;
        toast(t('固定密码已设置，验证方式已切换为「{mode}」', { mode: verifyLabel(m) }));
      } else if (state.verifyMode === 'temp') {
        // 只设了密码、验证方式还是「仅临时验证码」时固定密码不会生效，自动改为两者都可用
        if (await safe(api.setVerifyMode('both')) === FAIL) return;
        toast(t('固定密码已设置，验证方式已改为「{mode}」', { mode: verifyLabel('both') }));
      } else toast(has ? t('固定密码已修改') : t('固定密码已设置'));
      return true;
    };
    const actions = [];
    if (has) {
      actions.push({
        text: t('清除固定密码'), kind: 'link-danger', left: true, onClick: async () => {
          const r = await safe(api.setFixedPassword(''));
          if (!r || !r.ok) { err.textContent = errText(r, t('清除失败，请重试')); return false; }
          if (state.verifyMode !== 'temp' && await safe(api.setVerifyMode('temp')) === FAIL) return true;
          toast(t('固定密码已清除，验证方式已改为「{mode}」', { mode: verifyLabel('temp') }), 'info');
          return true;
        }
      });
    }
    actions.push({ text: t('取消') }, { text: t('保存'), kind: 'primary', onClick: submit });
    const m = openModal({ title: has ? t('修改固定密码') : t('设置固定密码'), body, actions, onClose: () => { pendingVerifyMode = null; } });
    [p1, p2].forEach((inp) => inp.addEventListener('keydown', async (e) => {
      if (e.key === 'Enter' && !e.isComposing) { if (await submit()) m.close(); }
    }));
    p1.addEventListener('input', () => { err.textContent = ''; });
  }

  /* ---------- 伙伴 ID 输入与连接 ---------- */
  function partnerDigits() { return $('#partner-id').value.replace(/\D/g, ''); }
  function updateConnectBtn() {
    const b = $('#btn-connect');
    if (b.dataset.busy === '1') return;
    b.disabled = partnerDigits().length !== 9;
  }
  function formatPartnerInput() {
    const input = $('#partner-id');
    const caret = input.selectionStart == null ? input.value.length : input.selectionStart;
    const digitsBefore = input.value.slice(0, caret).replace(/\D/g, '').length;
    const digits = input.value.replace(/\D/g, '').slice(0, 9);
    const formatted = fmtId(digits);
    input.value = formatted;
    let pos = 0;
    let seen = 0;
    while (pos < formatted.length && seen < digitsBefore) { if (/\d/.test(formatted[pos])) seen++; pos++; }
    try { input.setSelectionRange(pos, pos); } catch (e) { /* 忽略 */ }
    input.classList.remove('invalid');
    updateConnectBtn();
  }

  async function doConnect(rawId) {
    const id = String(rawId || '').replace(/\s+/g, '');
    if (!/^\d{9}$/.test(id)) { toast(t('请输入 9 位数字的设备 ID'), 'err'); $('#partner-id').classList.add('invalid'); return; }
    if (state && id === state.deviceId) { toast(t('不能远程连接本机，请输入伙伴的设备 ID'), 'err'); return; }
    const btn = $('#btn-connect');
    btn.dataset.busy = '1';
    btn.disabled = true;
    btn.textContent = t('连接中…');
    try {
      const r = await api.connect(id);
      if (r && r.ok) { toast(t('正在连接 {id}，请在新窗口中输入验证码', { id: fmtId(id) }), 'info'); loadDevices(); }
      else toast(errText(r, t('连接失败，请稍后重试')), 'err');
    } catch (e) {
      console.error(e);
      toast(t('连接失败：{msg}', { msg: e && e.message ? e.message : e }), 'err');
    } finally {
      btn.dataset.busy = '';
      btn.textContent = t('连接');
      updateConnectBtn();
    }
  }

  /* ======================= 顶部按钮弹出层 ======================= */
  function sessionsPanel(anchor) {
    const panel = el('<div class="pop-panel"><div class="pop-head"><strong>' + t('远程会话') + '</strong><span class="sub" style="color:#86868b;font-size:12px"></span></div><div class="pop-list"></div></div>');
    const listEl = $('.pop-list', panel);
    const draw = () => {
      const list = (state && state.activeSessions) || [];
      $('.pop-head .sub', panel).textContent = list.length ? t('{n} 个进行中', { n: list.length }) : '';
      if (!list.length) { listEl.innerHTML = '<div class="pop-empty">' + t('暂无进行中的远程会话') + '</div>'; return; }
      listEl.innerHTML = list.map((x) =>
        '<div class="pop-item"><span class="pi-icon">' + ic(x.role === 'host' ? 'arrowIn' : 'arrowOut') + '</span><div class="pi-text">' +
        (x.role === 'host' ? esc(t('{name} 正在控制本机', { name: x.peerName || t('未知设备') })) : esc(t('正在控制 {name}', { name: x.peerName || t('未知设备') }))) +
        '<div class="pi-time">' + esc(t('{id} · 已持续 {dur}', { id: fmtId(x.peerId), dur: duration(Date.now() - (x.startedAt || Date.now())) })) + '</div></div></div>').join('');
    };
    draw();
    const pop = openPopover(anchor, panel, { align: 'right' });
    if (pop) pop.timer = setInterval(draw, 1000);
  }

  function noticePanel(anchor) {
    const panel = el('<div class="pop-panel"><div class="pop-head"><strong>' + t('通知') + '</strong><button class="link-btn" type="button">' + t('全部已读') + '</button></div><div class="pop-list"></div></div>');
    const recent = sortedRecent().map((d) => ({ ts: d.lastConnectedAt, kind: 'recent', name: deviceTitle(d), id: d.id, read: true }));
    const all = notices.concat(recent.filter((r) => !notices.some((n) => n.kind === 'controller' && Math.abs(n.ts - r.ts) < 120e3)))
      .sort((a, b) => b.ts - a.ts).slice(0, 30);
    const listEl = $('.pop-list', panel);
    if (!all.length) listEl.innerHTML = '<div class="pop-empty">' + t('暂无通知') + '</div>';
    else listEl.innerHTML = all.map((n) => {
      const iconName = n.kind === 'host' ? 'arrowIn' : n.kind === 'controller' || n.kind === 'recent' ? 'arrowOut' : n.kind === 'end' ? 'power' : 'bell';
      return '<div class="pop-item' + (n.read ? '' : ' unread') + '"><span class="pi-icon">' + ic(iconName) + '</span><div class="pi-text">' + esc(noticeText(n)) +
        '<div class="pi-time">' + esc(relTime(n.ts)) + '</div></div>' + (n.read ? '' : '<span class="unread-dot"></span>') + '</div>';
    }).join('');
    $('.pop-head .link-btn', panel).addEventListener('click', () => {
      notices.forEach((n) => { n.read = true; });
      saveNotices();
      $$('.unread-dot', panel).forEach((d) => d.remove());
    });
    openPopover(anchor, panel, {
      align: 'right',
      onClose: () => { notices.forEach((n) => { n.read = true; }); saveNotices(); }
    });
  }

  function accountPanel(anchor) {
    const s = state || {};
    const platform = s.platform || api.platform;
    const panel = el('<div class="pop-panel">' +
      '<div class="account-card"><span class="avatar">' + platIcon(platform) + '</span><div style="min-width:0">' +
      '<div class="account-name">' + esc(s.deviceName || t('本机')) + '</div>' +
      '<div class="account-id">' + esc(t('设备 ID {id} · {os}', { id: s.deviceId ? fmtId(s.deviceId) : t('分配中…'), os: platName(platform) })) + '</div></div></div>' +
      '<div class="account-note">' + t('PP远程无需注册登录，设备 ID 就是这台电脑的身份。设备列表和收藏只保存在本机。') + '</div>' +
      '</div>');
    panel.appendChild(buildMenu([
      { icon: 'devices', text: t('本机设备信息'), onClick: () => setPage('local') },
      { icon: 'copy', text: t('复制设备 ID'), onClick: async () => { if (!s.deviceId) { toast(t('设备 ID 尚未分配'), 'err'); return; } if (await safe(api.copyText(fmtId(s.deviceId))) === FAIL) return; toast(t('设备 ID 已复制')); } }
    ]));
    openPopover(anchor, panel, { align: 'right' });
  }

  function mainMenu(anchor) {
    // 语言入口只在 Rust 版显示（state.language 存在才有）
    const langRow = state && state.language !== undefined
      ? { icon: 'globe', text: '语言 Language', hint: LANG_NAMES[I18N.lang], submenu: true, keepOpen: true, onClick: languageMenu } // i18n-ignore
      : null;
    const menu = buildMenu([
      { icon: 'settings', text: t('设置'), onClick: settingsDialog },
      langRow,
      { icon: 'info', text: t('关于PP远程'), onClick: aboutDialog },
      { icon: 'chat', text: t('反馈问题'), onClick: feedbackAction },
      typeof api.checkUpdate === 'function' ? { icon: 'download', text: t('检查更新'), onClick: checkUpdateAction } : null,
      { icon: 'shield', text: t('检查权限'), onClick: permissionCheckAction },
      { sep: true },
      { icon: 'power', text: t('退出'), danger: true, onClick: quitApp }
    ].filter(Boolean));
    // 有「语言 Language ›」这一行时加宽，免得它折成两行
    menu.style.width = langRow ? '236px' : '200px';
    openPopover(anchor, menu, { align: 'right' });
  }

  /** 语言子菜单（Rust 版）：父菜单会先关掉，子菜单就在父菜单原来的位置打开（右边对齐父菜单，顶部对齐「语言」行），
   *  免得主菜单靠窗口右边时子菜单翻到左外侧、离点击处太远。位置用点击时取到的 rect */
  function languageMenu(row) {
    const r = row.getBoundingClientRect();
    const parent = row.closest('.menu');
    const pr = parent ? parent.getBoundingClientRect() : r;
    const rect = { left: pr.left, right: pr.right, top: r.top - 6, bottom: r.bottom };
    const cur = state.language || '';
    const choose = async (v) => {
      if (await safe(api.setSettings({ language: v })) === FAIL) return;
      toast(t('语言已切换'));
    };
    const menu = buildMenu([
      { text: t('跟随系统（{lang}）', { lang: LANG_NAMES[I18N.lang] }), checked: cur === '', onClick: () => choose('') },
      { text: LANG_NAMES['zh-CN'], checked: cur === 'zh-CN', onClick: () => choose('zh-CN') },
      { text: LANG_NAMES.en, checked: cur === 'en', onClick: () => choose('en') }
    ]);
    menu.style.minWidth = '200px';
    openPopover(row, menu, { side: 'over', rect });
  }

  async function permissionCheckAction() {
    const p = await checkPerms();
    if (!p) { toast(t('无法检查权限'), 'err'); return; }
    const platform = (state && state.platform) || api.platform;
    if (platform === 'win' && p.captureOk === false) toast(t('现在抓不到屏幕：通过远程桌面登录时，断开远程桌面后无法被远控。断开时请用托盘菜单「断开远程桌面（保持可被远控）」'), 'err');
    else if (platform !== 'mac' || (p.screen === 'granted' && p.accessibility)) toast(t('系统权限正常，可以被远程协助'));
    else { toast(t('缺少系统权限，请按提示授权'), 'info'); setPage('local'); }
  }

  function quitApp() {
    const hasSessions = !!(state && state.activeSessions && state.activeSessions.length);
    openModal({
      title: t('退出PP远程'),
      body: '<p class="modal-text">' + esc(hasSessions ? t('退出后伙伴将无法再远程连接这台电脑，当前进行中的会话也会断开。确定退出吗？') : t('退出后伙伴将无法再远程连接这台电脑。确定退出吗？')) + '</p>',
      actions: [{ text: t('取消') }, {
        text: t('退出'), kind: 'danger', onClick: () => {
          // app-preload 若提供 quit() 则调用；否则关闭窗口（主进程会隐藏到托盘，可从托盘菜单退出）
          if (typeof api.quit === 'function') api.quit();
          else window.close();
        }
      }]
    });
  }

  /* ======================= 新版本提醒 ======================= */
  // 主进程（Electron：src/main/update.js；Rust 版：ppdesk-core update.rs）定时读取官网 latest.json，
  // 有新版本时推送 {status:'available', info}；手动「检查更新」的结果（已是最新 / 失败）也经 onUpdate 推送。
  // info = {version, current, date, notes: [最多 3 条], hasDownload}；链接由主进程打开，界面不接触地址
  let updateInfo = null;
  let updateDismissed = ''; // 点了 × 的版本：本次运行不再显示（手动检查会重新显示）
  let updateChecking = false;

  function renderUpdate() {
    const box = $('#update-banner');
    if (!box) return;
    const show = !!(updateInfo && updateInfo.version && updateInfo.version !== updateDismissed);
    box.classList.toggle('hidden', !show);
    if (!show) { box.innerHTML = ''; return; }
    const notes = (Array.isArray(updateInfo.notes) ? updateInfo.notes : []).slice(0, 3);
    box.innerHTML =
      '<span class="update-banner-icon">' + ic('download') + '</span>' +
      '<div class="update-banner-body">' +
        '<div class="update-banner-title"><strong>' + esc(t('{app} v{v} 已发布', { app: brand(), v: updateInfo.version })) + '</strong>' +
        (updateInfo.current ? '<span class="update-banner-cur">' + esc(t('当前 v{v}', { v: updateInfo.current })) + '</span>' : '') + '</div>' +
        (notes.length ? '<ul class="update-banner-notes">' + notes.map((n) => '<li>' + esc(n) + '</li>').join('') + '</ul>' : '') +
        '<div class="update-banner-actions">' +
          '<button class="btn btn-small btn-primary" type="button" data-update="download"' + (updateInfo.hasDownload ? '' : ' title="' + esc(t('打开下载页')) + '"') + '>' + t('下载更新') + '</button>' +
          '<button class="btn btn-small" type="button" data-update="page">' + t('更新内容') + '</button>' +
          '<button class="link-btn" type="button" data-update="skip">' + t('跳过此版本') + '</button>' +
        '</div>' +
      '</div>' +
      '<button class="icon-btn update-banner-x" type="button" data-update="close" title="' + esc(t('暂时关闭')) + '">' + ic('close') + '</button>';
  }

  function onUpdateMsg(m) {
    if (!m) return;
    if (m.status === 'available' && m.info) {
      updateInfo = m.info;
      if (m.manual) { updateDismissed = ''; $('#content').scrollTop = 0; }
      renderUpdate();
    } else if (m.manual && m.status === 'latest') {
      updateInfo = null;
      renderUpdate();
      toast(m.current ? t('已是最新版本（v{v}）', { v: m.current }) : t('已是最新版本'));
    } else if (m.manual && m.status === 'error') {
      toast(t('检查更新失败，请检查网络后再试'), 'err');
    }
  }

  async function checkUpdateAction() {
    if (updateChecking) return;
    updateChecking = true;
    const pending = toast(t('正在检查更新…'), 'info');
    // 结果经 onUpdate 推送（菜单栏「检查更新…」也走同一条路）
    try { await api.checkUpdate(); } catch (e) { console.error(e); toast(t('检查更新失败，请检查网络后再试'), 'err'); }
    finally { updateChecking = false; pending.remove(); }
  }

  async function onUpdateAction(act) {
    const info = updateInfo;
    if (!info) return;
    if (act === 'download' || act === 'page') {
      safe(api.openUpdate(act), t('无法打开浏览器，请稍后再试'));
    } else if (act === 'skip') {
      if (await safe(api.skipUpdate(info.version)) === FAIL) return;
      updateInfo = null;
      renderUpdate();
      toast(t('已跳过 v{v}，有更新的版本时会再提醒', { v: info.version }), 'info');
    } else if (act === 'close') {
      updateDismissed = info.version;
      renderUpdate();
    }
  }

  /* ======================= 设置 / 关于 ======================= */
  function aboutHtml(center) {
    const v = (state && state.version) || '0.0.0';
    return '<div class="about' + (center ? ' about-center' : '') + '"><span class="about-logo">' + ic('logo') + '</span><div>' +
      '<div class="about-name">' + t('PP远程') + '<span class="brand-zh">PPDesk</span></div>' +
      '<div class="about-sub">' + esc(t('版本 v{v} · 支持 macOS 与 Windows', { v })) + '<br>' + t('点对点加密传输画面，服务器只负责牵线，不保存验证码。') + '</div></div></div>';
  }

  // 地址写死在这里，不从状态或网络读取；主进程 app_open_external 只放行 https 链接（软件里不放 GitHub 链接）
  const P2A_URL = 'https://prompt2app.cn/?ref=ppdesk';
  function aboutDialog() {
    const m = openModal({
      title: t('关于'),
      body: aboutHtml(true) +
        '<p class="modal-text about-license">' + t('开源协议 AGPL-3.0 · 可自由获取、修改和分发源代码') + '</p>' +
        '<p class="modal-text about-license">' + t('PPDesk（PP远程）由 Prompt2App 生成') + '<br>' + t('你也可以做一个自己的软件') + ' <button type="button" class="link-btn" id="about-p2a" title="' + esc(P2A_URL) + '">' + t('去试试 →') + '</button></p>' +
        '<p class="modal-text about-license">' + t('官网：') + '<button type="button" class="link-btn" id="about-site" title="' + esc(P2A_URL) + '">prompt2app.cn</button></p>',
      actions: [
        { text: t('反馈问题…'), onClick: () => { feedbackAction(); } },
        { text: t('好的'), kind: 'primary' }
      ]
    });
    $('#about-p2a', m.body).addEventListener('click', () => { safe(api.openExternal(P2A_URL), t('无法打开浏览器，请手动访问 {url}', { url: P2A_URL })); });
    $('#about-site', m.body).addEventListener('click', () => { safe(api.openExternal(P2A_URL), t('无法打开浏览器，请手动访问 {url}', { url: P2A_URL })); });
  }

  /* ======================= 反馈问题（feedback-sdk） ======================= */
  // 弹窗由 p2a-feedback.js 提供（index.html 里 type=module 引入，挂在 window.P2AFeedback）
  function feedbackAction() {
    const P = window.P2AFeedback;
    if (!P) { toast(t('反馈模块还没加载，请稍后再试'), 'err'); return; }
    P.open({ app: 'ppdesk', version: (state && state.version) || 'unknown', lang: I18N.isEn ? 'en' : 'zh', theme: 'auto' });
  }

  // Windows 系统 OpenSSH 与应用内信任表相互独立，不能混用授权状态。
  // 文字随语言变化，所以用函数现取
  function winSshStates() {
    return {
      missing: [t('未安装'), t('安装 OpenSSH'), 'install', t('通过 Windows 可选功能安装 OpenSSH 服务器。需要管理员确认和 Windows 更新源，系统可能创建入站防火墙规则。安装后请单独启动。')],
      stopped: [t('已停止'), t('启动 SSH'), 'start', t('启动后，符合 Windows SSH 登录策略的账户可远程登录，不限于 PP远程 已配对设备。退出 PP远程 不会停止该服务。')],
      running: [t('运行中'), t('停止 SSH'), 'stop', t('停止后整台电脑将不再接受新的 SSH 登录，可能影响其他用户。不会撤销已有密钥或更改开机启动设置。')],
      pending: [t('正在切换'), t('刷新状态'), 'status', t('Windows 正在处理服务状态变更，请稍后刷新。')],
      unknown: [t('检测失败'), t('重新检测'), 'status', t('无法读取系统服务状态，请检查系统权限。')]
    };
  }
  let winSshState = 'unknown', winSshBusy = false;
  function drawWinSsh() {
    const [label, button, action] = winSshStates()[winSshState];
    // 后台刷新状态（窗口获得焦点时）不显示「处理中…」，避免每次切回窗口都闪一下
    $('.assist-ssh .ssh-off').textContent = winSshBusy && winSshBusy !== 'status' ? t('处理中…') : label;
    $('#assist-ssh').textContent = button;
    $('#assist-ssh').disabled = winSshBusy;
    const running = winSshState === 'running';
    $('.assist-ssh').classList.toggle('ssh-running', running);
    $('#ssh-trust').hidden = !running || (winSshBusy && winSshBusy !== 'status');
    $('#ssh-help').hidden = !running || (winSshBusy && winSshBusy !== 'status');
    $('#assist-ssh').classList.toggle('btn-primary', !running);
    $('#assist-ssh').classList.toggle('btn-danger', running);
    return action;
  }
  async function runWinSsh(action) {
    if (winSshBusy) return;
    winSshBusy = action;
    drawWinSsh();
    try {
      winSshState = await api.windowsSsh(action);
      if (action !== 'status') toast(t('系统 SSH：{state}', { state: winSshStates()[winSshState][0] }));
      if (action !== 'status' && action !== 'stop' && winSshState === 'running') setTimeout(connectionHelp, 0);
    } catch (e) {
      // 取消授权、远程控制中被拒、需重启等情况服务状态并没坏：重新读一次真实状态，读不到才算「检测失败」
      winSshState = 'unknown';
      if (action !== 'status') {
        try { winSshState = await api.windowsSsh('status'); } catch (_) { /* 保持 unknown */ }
      }
      if (action !== 'status') openModal({ title: t('操作未完成'), body: '<p class="modal-text">' + esc(e.message || String(e)) + '</p>', actions: [{ text: t('关闭') }] });
    } finally {
      winSshBusy = false;
      drawWinSsh();
    }
  }
  function windowsSshDialog() {
    const [, button, action, message] = winSshStates()[winSshState];
    if (action === 'status') return runWinSsh('status');
    if (state && (state.activeSessions || []).some(s => s.role === 'host')) {
      toast(t('请先结束远程控制，再由本机用户操作'), 'err');
      return;
    }
    openModal({ title: t('{action}？', { action: button }), body: '<p class="modal-text">' + message + '</p>' +
      '<p class="form-help">' + t('此操作针对 Windows 系统服务，不会添加任何支持方密钥。') + '</p>',
      actions: [{ text: t('取消') }, { text: button, kind: action === 'stop' ? 'danger' : 'primary', onClick: close => {
        close(); runWinSsh(action);
      } }] });
  }

  let macSshOn = null, macBusy = false, macQuery = 0;
  let refreshSshRow = () => {};
  async function connectionHelp() {
    if ($('.ssh-lines')) return;
    const body = el('<div class="ssh-guide">' +
      '<p class="modal-text">' + t('在另一台电脑的终端或 PowerShell 中运行命令。同一局域网优先使用内网地址。') + '</p>' +
      '<div class="ssh-lines" aria-live="polite"></div>' +
      '<p class="modal-text">' + (api.platform === 'win' ? t('首次连接请核对主机指纹。使用获准的 Windows 账户验证，不是 PP远程 验证码。') : t('首次连接请核对主机指纹。使用获准的 Mac 账户验证，不是 PP远程 验证码。')) + '</p>' +
      '<p>' + t('只分享命令，不分享密码。协助结束后，请在本机关闭 SSH。') + '</p></div>');
    const lines = $('.ssh-lines', body);
    async function refresh() {
      const labels = { lan: t('局域网'), public4: t('公网 IPv4'), public6: t('公网 IPv6') };
      lines.textContent = t('正在检测本机 IP 和 SSH 监听端口…');
      const rows = await safe(api.platform === 'win' ? api.windowsSsh('connections') : api.macSsh('connections'));
      if (rows === FAIL || !rows.length) {
        lines.textContent = api.platform === 'win' ? t('未检测到可用的 SSH 地址和端口，请检查网络、SSH 服务和 Windows 防火墙。') : t('未检测到可用的 SSH 地址和端口，请检查网络与远程登录设置。');
        return false;
      }
      lines.replaceChildren();
      for (const {kind, command} of rows) {
        const row = el('<div class="ssh-example"><div><small></small><code></code></div><button type="button" class="link-btn"></button></div>');
        $('small', row).textContent = kind === 'lan' ? labels[kind] : labels[kind] + ' · ' + t('外网可达性未验证');
        $('code', row).textContent = command;
        $('button', row).textContent = t('复制命令');
        $('button', row).onclick = async () => { if (await safe(api.copyText(command)) !== FAIL) toast(t('已复制连接命令')); };
        lines.appendChild(row);
      }
      const note = el('<p class="modal-text"></p>');
      note.textContent = rows.some(r => r.kind === 'public4') ? t('公网连接需要网络和防火墙允许。') : t('未发现直接绑定的公网 IPv4。若使用路由器端口映射，请以路由器的公网地址和外部端口为准。');
      lines.appendChild(note);
      return false;
    }
    openModal({ title: api.platform === 'win' ? t('连接这台电脑') : t('连接这台 Mac'), body, actions: [{ text: t('重新检测'), left: true, onClick: refresh }, { text: t('完成') }] });
    await refresh();
  }
  function renderMacSsh() {
    const help = $('#ssh-help');
    if (help) help.hidden = macSshOn !== true || macBusy;
    $('#ssh-trust').hidden = macSshOn !== true || macBusy;
    $$('.mac-ssh-status').forEach(n => {
      n.textContent = macBusy ? t('处理中…') : macSshOn === null ? t('状态未知') : macSshOn ? t('已开启') : t('未开启');
    });
    $$('.mac-ssh-action').forEach(b => {
      b.disabled = macBusy;
      b.textContent = macSshOn === null ? t('打开共享设置') : macSshOn ? t('关闭 SSH') : t('开启 SSH');
      b.classList.toggle('btn-primary', !macSshOn);
      b.classList.toggle('btn-danger', !!macSshOn);
    });
  }
  async function refreshMacSsh() {
    if (macBusy) return;
    const request = ++macQuery;
    const v = await safe(api.macSsh('status'));
    if (request !== macQuery) return;
    const wasOff = macSshOn === false;
    macSshOn = typeof v === 'boolean' ? v : null;
    renderMacSsh();
    if (wasOff && macSshOn) connectionHelp();
  }
  function toggleMacSsh() {
    if (macBusy) return;
    const settings = () => safe(api.macSsh('settings'));
    function guide(on) {
      const hint = on === null ? t('查看「远程登录」右侧的开关') : on ? t('打开「远程登录」右侧的开关') : t('关闭「远程登录」右侧的开关');
      openModal({
        title: on === null ? t('查看 SSH 状态') : on ? t('开启 SSH') : t('关闭 SSH'),
        body: '<div class="ssh-guide">' +
          '<ol><li>' + t('在「共享」页面向下滚动到「高级」') + '</li>' +
          '<li>' + hint + '</li></ol>' +
          '<div class="ssh-example">' + ic('terminal') + '<strong>' + t('远程登录') + '</strong>' +
            '<span>' + t('示意') + '</span><i class="' + (on === null ? 'unknown' : on ? 'on' : 'off') + '" aria-hidden="true"></i>' +
          '</div>' +
          '<p>' + t('无需操作「远程管理」。返回后会自动更新状态。') + '</p>' +
        '</div>',
        actions: [{ text: t('取消') }, { text: t('前往共享设置'), kind: 'primary', onClick: settings }]
      });
    }
    if (macSshOn === null) return guide(null);
    const stop = macSshOn;
    const text = stop ? t('关闭 SSH') : t('开启 SSH');
    const message = stop ? t('这会关闭整台 Mac 的「远程登录」，可能影响其他用户的 SSH 连接。') :
      t('这会开启 macOS 的「远程登录」。系统允许的账户可通过 SSH 登录，不限于 PP远程 已配对设备。退出 PP远程 后仍然有效。');
    openModal({ title: t('{action}？', { action: text }), body: '<p class="modal-text">' + message + '</p>', actions: [{ text: t('取消') }, {
      text, kind: stop ? 'danger' : 'primary', onClick: async close => {
        close();
        if (macBusy) return;
        if (stop !== macSshOn) { toast(t('SSH 状态已变化，请看当前状态后再操作'), 'err'); renderMacSsh(); return; }
        macQuery++;
        macBusy = true;
        renderMacSsh();
        try {
          macSshOn = await api.macSsh(stop ? 'stop' : 'start');
          if (macSshOn) connectionHelp(); else toast(t('SSH 已关闭'));
        } catch (e) {
          const msg = e.message || String(e);
          if (msg === 'mac-ssh-settings-required') guide(!stop);
          else toast(msg, 'err');
        } finally { macBusy = false; refreshMacSsh(); }
      }
    }] });
  }
  function sshDialog() {
    const body = el('<div class="ssh-panel">' +
      '<p class="form-help">' + t('这里只管理 PP远程 的本机授权记录。撤销记录不会关闭系统 SSH 或移除系统登录权限。') + '</p>' +
      '<div class="form-row"><div class="form-inline"><b>' + t('已授权设备') + '</b><button class="link-btn" type="button" id="ssh-refresh">' + t('刷新') + '</button></div>' +
      '<div id="ssh-list" aria-live="polite"></div></div>' +
      '<div class="form-row"><label for="ssh-key">' + t('核对支持方公钥') + '</label>' +
      '<div class="form-inline"><input class="input" spellcheck="false" autocomplete="off" id="ssh-key" maxlength="4096" placeholder="' + esc(t('粘贴 ssh-ed25519 公钥')) + '"><button type="button" class="btn" id="ssh-check">' + t('核对指纹') + '</button></div>' +
      '<div class="form-help" id="ssh-result" aria-live="polite">' + t('只在本机计算指纹，不会添加授权。请勿粘贴私钥。') + '</div></div></div>');
    const list = $('#ssh-list', body);
    async function refresh() {
      list.textContent = t('正在读取…');
      const devices = await safe(api.sshDevices());
      list.textContent = devices === FAIL ? t('无法读取本机授权记录') : devices.length ? '' : t('暂无授权设备');
      if (devices === FAIL) return;
      devices.forEach(d => {
        const row = el('<div class="ssh-device"><div class="form-inline"><b></b><button type="button" class="btn btn-danger">' + t('撤销') + '</button></div><small></small><code></code></div>');
        $('b', row).textContent = d.name;
        $('small', row).textContent = d.expiresAt ? t('临时授权 · {time} 到期', { time: new Date(d.expiresAt).toLocaleString(I18N.lang) }) : t('一直信任');
        $('code', row).textContent = d.fingerprint;
        $('button', row).onclick = () => openModal({ title: t('撤销 SSH 授权？'), body: '<p class="modal-text">' + esc(t('将从本机移除「{name}」的授权记录。', { name: d.name })) + '</p>', actions: [{ text: t('取消') }, { text: t('撤销'), kind: 'danger', onClick: async () => {
          if (await safe(api.sshRevoke(d.fingerprint)) === FAIL) return false;
          await refresh();
        } }] });
        list.appendChild(row);
      });
    }
    $('#ssh-refresh', body).onclick = refresh;
    const key = $('#ssh-key', body), result = $('#ssh-result', body);
    key.oninput = () => { result.textContent = ''; };
    $('#ssh-check', body).onclick = async () => {
      const text = key.value.trim();
      if (!text || text.includes('PRIVATE KEY')) { key.value = ''; result.textContent = t('请提供 Ed25519 公钥，不要使用私钥。'); return; }
      try { const fp = await api.sshFingerprint(text); if (text === key.value.trim()) result.textContent = fp; }
      catch (e) { if (text === key.value.trim()) result.textContent = t('无法识别，请检查 Ed25519 公钥是否完整。'); }
    };
    openModal({ title: t('管理 SSH 授权'), wide: true, body, actions: [{ text: t('完成') }] });
    refresh();
  }

  function settingsDialog() {
    const s = state;
    let quality = s.defaultQuality || 'balanced';
    // 语言（Rust 版才有 state.language）：下拉选项；选项文字各自用本语言写
    const hasLang = s.language !== undefined;
    const langOptions = [['', t('跟随系统（{lang}）', { lang: LANG_NAMES[I18N.lang] })], ['zh-CN', LANG_NAMES['zh-CN']], ['en', LANG_NAMES.en]];
    let language = s.language || '';
    const body = el('<div>' +
      '<div class="form-row"><label>' + t('设备名称') + '</label><input class="input" id="st-name" maxlength="40"><div class="form-help">' + t('伙伴连接你时看到的名字') + '</div></div>' +
      (hasLang ? '<div class="form-row"><label>语言 / Language</label><button type="button" class="input select-btn" id="st-lang"><span class="sb-text"></span><span class="sb-arrow">' + ic('chevronDown') + '</span></button><div class="form-help">' + t('界面、菜单栏和托盘立即切换；已打开的远程控制窗口下次打开时生效') + '</div></div>' : '') + // i18n-ignore
      '<div class="form-row"><label>' + t('信令服务器地址') + '</label><input class="input" id="st-server" spellcheck="false" placeholder="wss://ppdesk.example.com"><div class="form-help"><span id="st-server-note">' + t('默认使用官方服务器，也可自行搭建。') + '</span> <button type="button" class="link-btn" id="st-server-guide">' + t('如何自己搭建？') + '</button></div></div>' +
      '<div class="form-row"><span class="form-label">' + t('默认画质') + '</span><div class="segmented" id="st-quality">' +
      ['smooth', 'balanced', 'hd'].map((q) => '<button type="button" data-q="' + q + '">' + qualityLabel(q) + '</button>').join('') + '</div></div>' +
      '<div class="form-row form-inline"><div><span class="form-label">' + t('开机自动启动') + '</span><div class="form-help" style="margin-top:0">' + t('登录系统后在后台运行，随时可被协助') + '</div></div>' +
      '<span class="switch"><input type="checkbox" id="st-login"><span class="slider"></span></span></div>' +
      (api.platform === 'win' && api.lockControl ? '<div class="form-row form-inline"><div><span class="form-label">' + t('锁屏后也能远程控制') + '</span><div class="form-help" style="margin-top:0">' + t('电脑锁屏后，对方仍能看到锁屏界面并输入密码解锁。需要安装一个系统服务，会弹出管理员授权。') + '</div><div class="form-help" id="st-lock-note"></div></div>' +
      '<button type="button" class="btn" id="st-lock" disabled>' + t('检测中…') + '</button></div>' : '') +
      '<div class="form-row form-inline"><div><span class="form-label">' + t('自动检查更新') + '</span><div class="form-help" style="margin-top:0">' + t('启动时及之后每 12 小时检查一次，有新版时提醒你。只读取版本号，不上传任何信息。') + '</div></div>' +
      '<span class="switch"><input type="checkbox" id="st-update"><span class="slider"></span></span></div>' +
      '<div class="form-error" id="st-err"></div>' +
      '<div class="form-row"><span class="form-label">' + t('关于') + '</span>' + aboutHtml(false) + '</div>' +
      '</div>');
    $('#st-name', body).value = s.deviceName || '';
    $('#st-server', body).value = s.serverUrl || '';
    const guideUrl = 'https://prompt2app.cn/apps/ppdesk/#self-host';
    $('#st-server-guide', body).onclick = () => safe(api.openExternal(guideUrl), t('请在浏览器中打开 {url}', { url: guideUrl }));
    const serverNote = $('#st-server-note', body);
    if (s.serverUrlLocked) {
      $('#st-server', body).disabled = true;
      serverNote.textContent = t('地址由环境变量 PPDESK_SERVER 指定。');
    }
    else if (s.serverInsecure) serverNote.textContent = t('当前连接未加密，建议改用 wss://。');
    // 语言下拉：不用原生 <select>（macOS 弹出的是系统样式），改用和其他菜单一致的弹出层，宽度与输入框对齐
    if (hasLang) {
      const btn = $('#st-lang', body);
      const draw = () => { $('.sb-text', btn).textContent = (langOptions.find((o) => o[0] === language) || langOptions[0])[1]; };
      draw();
      btn.onclick = () => {
        const menu = buildMenu(langOptions.map((o) => ({ text: o[1], checked: o[0] === language, onClick: () => { language = o[0]; draw(); } })), 'select-menu');
        menu.style.width = btn.offsetWidth + 'px';
        menu.style.maxWidth = 'none';
        openPopover(btn, menu);
      };
    }
    $('#st-login', body).checked = !!s.launchAtLogin;
    // 锁屏控制：装 / 卸系统服务，点了立即生效，不随「保存」
    const lockBtn = $('#st-lock', body);
    if (lockBtn) {
      const note = $('#st-lock-note', body);
      let lockState = '';
      const drawLock = () => {
        lockBtn.disabled = !lockState;
        lockBtn.textContent = !lockState ? t('检测中…') : lockState === 'running' ? t('停用') : lockState === 'missing' ? t('启用') : t('修复');
        note.textContent = lockState === 'running' ? t('已开启') : lockState === 'outdated' ? t('软件已更新，请点「修复」更新系统服务') : lockState === 'stopped' ? t('系统服务没有运行，请点「修复」') : '';
      };
      const runLock = async (action) => {
        const r = await safe(api.lockControl(action));
        if (r !== FAIL) lockState = r;
        drawLock();
      };
      runLock('status');
      lockBtn.onclick = () => {
        const action = lockState === 'running' ? 'uninstall' : 'install';
        lockBtn.disabled = true;
        lockBtn.textContent = t('请在弹出的窗口中授权…');
        runLock(action);
      };
    }
    $('#st-update', body).checked = s.updateAutoCheck !== false;
    const seg = $('#st-quality', body);
    const drawSeg = () => $$('button', seg).forEach((b) => b.classList.toggle('on', b.dataset.q === quality));
    drawSeg();
    seg.addEventListener('click', (e) => { const b = e.target.closest('button'); if (b) { quality = b.dataset.q; drawSeg(); } });
    const err = $('#st-err', body);
    const m = openModal({
      title: t('设置'), wide: true, body,
      actions: [{ text: t('取消') }, {
        text: t('保存'), kind: 'primary', onClick: async () => {
          const name = $('#st-name', body).value.trim();
          const server = $('#st-server', body).value.trim();
          const login = $('#st-login', body).checked;
          const updateAutoCheck = $('#st-update', body).checked;
          if (!name) { err.textContent = t('设备名称不能为空'); $('#st-name', body).classList.add('invalid'); return false; }
          if (!/^wss?:\/\/[^\s/]+/i.test(server)) { err.textContent = t('服务器地址需以 ws:// 或 wss:// 开头'); $('#st-server', body).classList.add('invalid'); return false; }
          const partial = {};
          if (name !== s.deviceName) partial.deviceName = name;
          if (server !== s.serverUrl) partial.serverUrl = server;
          if (login !== !!s.launchAtLogin) partial.launchAtLogin = login;
          if (quality !== s.defaultQuality) partial.defaultQuality = quality;
          if (updateAutoCheck !== (s.updateAutoCheck !== false)) partial.updateAutoCheck = updateAutoCheck;
          if (hasLang) {
            if (language !== (s.language || '')) partial.language = language;
          }
          if (Object.keys(partial).length && await safe(api.setSettings(partial)) === FAIL) return false;
          toast(t('设置已保存'));
          return true;
        }
      }]
    });
    // 公司官网固定在底栏左下角（不随内容滚动，不会被「取消 / 保存」挡住）
    const site = el('<div class="modal-foot-site">' + t('官网：') + '<button type="button" class="link-btn" title="' + esc(t('公司官网，软件介绍、更新和帮助都在这里')) + '">prompt2app.cn</button></div>');
    $('.modal-foot', m.root).prepend(site);
    $('.link-btn', site).addEventListener('click', () => { safe(api.openExternal(P2A_URL), t('无法打开浏览器，请手动访问 {url}', { url: P2A_URL })); });
  }

  /* ======================= SSH 行（mac：远程登录；Windows：OpenSSH 服务） ======================= */
  let sshMounted = false;
  /** 生成/重建「开始协助」卡片里的 SSH 行。语言切换时会重建（文字随语言变化） */
  function mountSsh() {
    const macSsh = api.platform === 'mac' && api.macSsh;
    if (!(macSsh || (api.platform === 'win' && api.windowsSsh))) return;
    const again = sshMounted;
    sshMounted = true;
    $$('.assist-ssh, .ssh-purpose').forEach((n) => n.remove());
    const row = el('<div class="assist-ssh">' + ic('terminal') + '<span>' + t('SSH 支持') + '</span>' +
      '<span class="ssh-off mac-ssh-status">' + t('检测中…') + '</span>' +
      '<button type="button" class="link-btn" id="ssh-help" hidden>' + t('如何连接？') + '</button>' +
      '<button type="button" class="link-btn" id="ssh-trust" aria-haspopup="dialog" hidden>' + t('管理授权') + '</button>' +
      '<button type="button" id="assist-ssh" class="btn btn-primary ' + (macSsh ? 'mac-ssh-action' : '') + '" disabled>' + t('开启 SSH') + '</button></div>');
    $('#card-self').appendChild(row);
    $('#ssh-trust', row).onclick = sshDialog;
    $('#ssh-help', row).onclick = connectionHelp;
    $('#assist-ssh', row).onclick = macSsh ? toggleMacSsh : windowsSshDialog;
    $('#card-self .assist-ssh').after(el('<div class="hint ssh-purpose">' + t('开启后，协助你的人可以通过 AI 工具或命令行连接，帮你快速安装软件、排查环境问题。') + '</div>'));
    const refresh = macSsh ? refreshMacSsh : () => runWinSsh('status');
    refreshSshRow = refresh;
    if (again) { if (macSsh) renderMacSsh(); else drawWinSsh(); }
    refresh();
  }

  /* ======================= 事件绑定 ======================= */
  function bind() {
    fillIcons(document);
    $$('.nav-item').forEach((n) => n.addEventListener('click', () => setPage(n.dataset.page)));
    mountSsh();
    window.addEventListener('focus', () => refreshSshRow());
    $$('[data-toggle-group]').forEach((h) => h.addEventListener('click', () => {
      $('#' + h.dataset.toggleGroup).classList.toggle('collapsed');
    }));

    $('#sw-allow').addEventListener('change', (e) => setAllow(e.target.checked));
    $('#btn-verify').addEventListener('click', (e) => verifyMenu(e.currentTarget));
    $('#btn-eye').addEventListener('click', () => { codeVisible = !codeVisible; renderAssist(); });
    $('#btn-gear').addEventListener('click', (e) => gearMenu(e.currentTarget));
    $('#btn-share').addEventListener('click', async () => {
      if (!state || !state.deviceId) { toast(t('设备 ID 尚未分配，请稍候'), 'err'); return; }
      if (await safe(api.copyText(shareText())) === FAIL) return;
      toast(t('已复制，发给伙伴即可'));
    });

    const input = $('#partner-id');
    input.addEventListener('input', formatPartnerInput);
    input.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !e.isComposing) doConnect(partnerDigits()); });
    $('#btn-connect').addEventListener('click', () => doConnect(partnerDigits()));
    $('#recent-more').addEventListener('click', () => setPage('all'));

    ['all', 'fav'].forEach((k) => {
      $('#search-' + k).addEventListener('input', (e) => { search[k] = e.target.value.trim(); renderGrid(k); });
      $('#btn-refresh-' + k).addEventListener('click', async () => { await loadDevices(); toast(t('在线状态已刷新'), 'info'); });
    });

    $('#perm-btn-screen').addEventListener('click', () => openPerm('screen'));
    $('#perm-btn-access').addEventListener('click', () => openPerm('accessibility'));
    $('#perm-btn-recheck').addEventListener('click', async () => {
      const p = await checkPerms();
      if (p && p.screen === 'granted' && p.accessibility) toast(t('权限已全部授予'));
      else toast(t('仍缺少权限，授权后可能需要重启应用'), 'info');
    });

    $('#btn-sessions').addEventListener('click', (e) => sessionsPanel(e.currentTarget));
    $('#btn-notice').addEventListener('click', (e) => noticePanel(e.currentTarget));
    $('#btn-account').addEventListener('click', (e) => accountPanel(e.currentTarget));
    $('#btn-menu').addEventListener('click', (e) => mainMenu(e.currentTarget));
    // 左下角「设置」：打开和 ⋮ 菜单里同一套设置弹窗
    const footSettings = $('#btn-foot-settings');
    if (footSettings) {
      footSettings.innerHTML = ic('gear');
      footSettings.addEventListener('click', settingsDialog);
    }
    $('#update-banner').addEventListener('click', (e) => {
      const b = e.target.closest('[data-update]');
      if (b) onUpdateAction(b.dataset.update);
    });

    window.addEventListener('focus', () => {
      const platform = (state && state.platform) || api.platform;
      if (platform === 'mac') checkPerms();
    });
  }

  /* ======================= 启动 ======================= */
  async function init() {
    const platform = api.platform || 'win';
    document.body.classList.add('is-' + platform);
    syncTitle();
    bind();
    renderBadges();
    if (typeof api.onState === 'function') api.onState(onState);
    try { onState(await api.getState()); } catch (e) { console.error(e); toast(t('无法读取应用状态'), 'err'); }
    if (typeof api.onUpdate === 'function') api.onUpdate(onUpdateMsg);
    if (typeof api.getUpdate === 'function') {
      // 界面打开前（如开机自启隐藏启动）已经查到的新版本
      try { const u = await api.getUpdate(); if (u && !updateInfo) { updateInfo = u; renderUpdate(); } } catch (e) { console.error(e); }
    }
    await Promise.all([loadDevices(), checkPerms()]);
    // 定时刷新设备在线状态（主进程 getDevices 时会发 presence）和相对时间
    setInterval(() => { if (page === 'all' || page === 'fav' || page === 'assist') loadDevices(); }, 30e3);
    setInterval(() => {
      if (page !== 'local') return;
      $$('[data-started]').forEach((n) => { const started = Number(n.dataset.started); if (started) n.textContent = duration(Date.now() - started); });
    }, 1000);
    const startPage = QS.get('page');
    if (startPage && PAGES.includes(startPage)) setPage(startPage);
  }

  I18N.onChange(relocalize);
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
  else init();
})();
