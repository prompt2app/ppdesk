// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：远程画面页的手机外壳（触控、本地指针、缩放平移、软键盘、快捷键栏、工具菜单、多语言）。
//
// 本脚本加载在桌面端 viewer.js 之后（构建时插入 viewer.html），连接、认证、WebRTC、画面、剪贴板同步、
// 断线提示全部沿用 viewer.js；这里只做手机专有的部分，输入经 viewer.js 的可插拔点 EDViewer.input 发出，
// 发送规则（input 通道 + ctrl 补发、按下抬起前刷新位置、DTLS 核对通过前不发）与桌面端鼠标键盘完全相同。
import { createRecognizer } from '../input/gestures.js';
import { createTouchDriver } from '../input/touch-driver.js';
import * as K from '../input/keys.js';
import * as P from '../input/pointer.js';
import * as V from '../input/view.js';
import { clearTextCodeField } from '../input/code-field.js';

const ED = window.ppdesk;
const EV = window.EDViewer;
const M = ED && ED.mobile;
const $ = (id) => document.getElementById(id);

if (ED && EV && M) init();

function init() {
  const t = (k, v) => M.t(k, v);
  const video = $('video');
  const stage = $('stage');
  // 验证码框换成密码框 + 明文显示：拼音键盘下敲验证码不进组合输入（见 code-field.js）
  clearTextCodeField($('code-input'));

  // ================================================================ 翻译共享页面上的中文
  const SKIP = new Set(['SCRIPT', 'STYLE', 'TEXTAREA', 'INPUT']);
  function translateText(node) {
    const raw = node.nodeValue;
    if (!raw || !/[一-鿿（]/.test(raw)) return;
    const trimmed = raw.trim();
    const out = M.tv(trimmed);
    if (out !== trimmed) node.nodeValue = raw.replace(trimmed, out);
  }
  function translateTree(root) {
    if (!root) return;
    if (root.nodeType === 3) { translateText(root); return; }
    if (root.nodeType !== 1 || SKIP.has(root.tagName) || (root.id && root.id.startsWith('m-'))) return;
    for (const a of ['placeholder', 'title', 'aria-label']) {
      const v = root.getAttribute && root.getAttribute(a);
      if (v && /[一-鿿]/.test(v)) {
        const o = M.tv(v);
        if (o !== v) root.setAttribute(a, o);
      }
    }
    for (let c = root.firstChild; c; c = c.nextSibling) translateTree(c);
  }
  translateTree(document.body);
  new MutationObserver((list) => {
    for (const m of list) {
      if (m.type === 'characterData') translateText(m.target);
      else if (m.type === 'attributes') translateTree(m.target);
      else m.addedNodes.forEach(translateTree);
    }
  }).observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ['placeholder', 'title'] });

  // ================================================================ 手机外壳的元素
  const ui = document.createElement('div');
  ui.id = 'm-ui';
  ui.innerHTML = `
    <div id="m-touch"></div>
    <div id="m-pointer" aria-hidden="true"><svg viewBox="0 0 16 22"><path d="M1 1v17l4.2-4.1 2.9 6.6 2.6-1.1-2.9-6.5H14z"/></svg></div>
    <div id="m-top">
      <button class="m-btn" data-act="disconnect"><svg viewBox="0 0 24 24"><path d="M12 3v9"/><path d="M6.3 7.5a8 8 0 1011.4 0"/></svg><span>${t('tb_disconnect')}</span></button>
      <div class="m-peer"><span class="m-dot"></span><span id="m-peer-name"></span><span id="m-stats"></span></div>
      <button class="m-btn" data-act="keyboard"><svg viewBox="0 0 24 24"><rect x="2" y="6" width="20" height="12" rx="2"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10"/></svg><span>${t('tb_keyboard')}</span></button>
      <button class="m-btn" data-act="mode"><svg viewBox="0 0 24 24"><rect x="4" y="3" width="16" height="18" rx="3"/><path d="M4 14h16"/></svg><span id="m-mode-label"></span></button>
      <button class="m-btn" data-act="more"><svg viewBox="0 0 24 24"><path d="M5 12h.01M12 12h.01M19 12h.01"/></svg><span>${t('tb_more')}</span></button>
    </div>
    <button id="m-fab" data-act="toolbar" aria-label="${t('tb_more')}"><svg viewBox="0 0 24 24"><path d="M7 10l5 5 5-5"/></svg></button>
    <div id="m-keybar">
      <div class="m-keys" id="m-keys"></div>
    </div>
    <textarea id="m-ime" autocomplete="off" autocorrect="off" autocapitalize="off" spellcheck="false" aria-hidden="true"></textarea>
    <div id="m-sheet-layer" hidden><div id="m-sheet"></div></div>
    <div id="m-dialog-layer" hidden><div id="m-dialog"><div id="m-dialog-text"></div><div class="m-dialog-actions"><button data-dlg="cancel"></button><button data-dlg="ok" class="primary"></button></div></div></div>
  `;
  document.body.appendChild(ui);
  const touchEl = $('m-touch');
  const pointerEl = $('m-pointer');
  const ime = $('m-ime');

  // ================================================================ 状态
  const st = {
    phase: 'connecting',
    toolbar: false,
    keybar: false,
    lookTimer: 0,
    tapTimer: 0,
    queue: Promise.resolve(),
    composing: false,
    lastComposed: null,
  };
  const rec = createRecognizer();
  const drv = createTouchDriver({ mode: M.settings().touchMode, geom });
  const mods = K.createModifiers();

  function geom() {
    return { W: stage.clientWidth, H: stage.clientHeight, vw: video.videoWidth, vh: video.videoHeight };
  }

  function send(ev) {
    return EV.input(ev);
  }

  // ================================================================ 画面缩放 / 平移
  function applyView() {
    const v = drv.getView();
    video.style.transformOrigin = '0 0';
    video.style.transform = v.s === 1 && !v.tx && !v.ty ? '' : `translate(${v.tx}px, ${v.ty}px) scale(${v.s})`;
    renderPointer();
  }
  function relayout() {
    drv.relayout();
    applyView();
  }
  window.addEventListener('resize', () => setTimeout(relayout, 50));
  video.addEventListener('resize', relayout);

  // ================================================================ 本地指针
  function renderPointer() {
    const s = EV.state();
    const look = P.pointerLook({
      mode: drv.getMode(),
      phase: st.phase,
      curInFrame: s.curInFrame,
      remoteShape: s.remoteShape,
      held: drv.isHeld(),
      lastLocalMove: drv.lastLocalMove(),
      now: Date.now(),
      remoteCursorShown: $('remote-cursor').classList.contains('show'),
    });
    const g = geom();
    const p = look.show && g.vw ? V.toScreen(drv.getView(), g.W, g.H, g.vw, g.vh, drv.getPointer().x, drv.getPointer().y) : null;
    if (!p) {
      pointerEl.className = '';
    } else {
      pointerEl.className = 'show ' + look.style + (drv.isHeld() ? ' held' : '') + (look.shape ? ' shape-' + look.shape : '');
      pointerEl.style.transform = `translate(${Math.round(p.x)}px, ${Math.round(p.y)}px)`;
    }
    clearTimeout(st.lookTimer);
    const next = P.nextLookChange({ mode: drv.getMode(), held: drv.isHeld(), lastLocalMove: drv.lastLocalMove(), now: Date.now() });
    if (next) st.lookTimer = setTimeout(renderPointer, next - Date.now() + 20);
  }

  EV.on((what) => {
    if (what === 'phase') onPhase();
    if (what === 'cursor') {
      const s = EV.state();
      if (drv.getMode() === 'touchpad' && P.shouldSync({ remoteCur: s.remoteCur, pointer: drv.getPointer(), held: drv.isHeld(), lastLocalMove: drv.lastLocalMove(), now: Date.now() })) {
        drv.syncPointer(s.remoteCur);
      }
      renderPointer();
    }
    if (what === 'displays' && st.sheet === 'more') renderMore();
  });

  // ================================================================ 触控
  function touches(list) {
    const r = stage.getBoundingClientRect();
    return Array.from(list).map((tp) => ({ id: tp.identifier, x: tp.clientX - r.left, y: tp.clientY - r.top }));
  }

  function runActions(acts) {
    let viewChanged = false;
    for (const a of acts) {
      const r = drv.handle(a, Date.now());
      for (const ev of r.events) {
        send(ev);
        if (ev.t === 'mu') afterAction();
      }
      if (r.view) viewChanged = true;
      if (r.ui === 'toggle-toolbar') setToolbar(!st.toolbar);
      if (r.held && navigator.vibrate) navigator.vibrate(15);
    }
    if (viewChanged) applyView();
    else if (acts.length) renderPointer();
  }

  function scheduleTick() {
    clearTimeout(st.tapTimer);
    const d = rec.nextDeadline();
    if (d == null) return;
    st.tapTimer = setTimeout(() => runActions(rec.tick(Date.now())), Math.max(0, d - Date.now()) + 5);
  }

  function onTouch(type) {
    return (e) => {
      if (st.phase !== 'streaming') return;
      // 阻止浏览器把触摸再变成鼠标事件 / 滚动 / 缩放（远端事件只由这里产生）
      if (e.cancelable) e.preventDefault();
      closeSheet();
      runActions(rec.feed(type, Date.now(), touches(e.touches)));
      scheduleTick();
    };
  }
  touchEl.addEventListener('touchstart', onTouch('start'), { passive: false });
  touchEl.addEventListener('touchmove', onTouch('move'), { passive: false });
  touchEl.addEventListener('touchend', onTouch('end'), { passive: false });
  touchEl.addEventListener('touchcancel', onTouch('cancel'), { passive: false });

  // ================================================================ 键盘
  function afterAction() {
    const ev = mods.afterAction();
    ev.forEach(send);
    if (ev.length) renderKeybar();
  }

  /** 发送一段文字（软键盘 / 输入法上屏）：ASCII 按键、其它走剪贴板粘贴；按顺序排队 */
  function sendText(text) {
    if (!text) return;
    const steps = K.textToSteps(text, { mods: mods.active() });
    st.queue = st.queue.then(async () => {
      for (const step of steps) {
        if (step.events) {
          step.events.forEach(send);
        } else if (step.paste) {
          if (!EV.sendClip(step.paste)) {
            toast(t('textTooLong'));
            continue;
          }
          await sleep(K.PASTE_DELAY_MS);
          send(K.pasteCombo(EV.state().hostPlatform));
          await sleep(30);
        }
      }
      afterAction();
    }).catch((e) => console.error('[mobile] 发送文字失败', e && e.message));
  }

  function tapKey(code) {
    const key = K.SPECIAL_KEYS[code] || code;
    K.tapKey(code, key).forEach(send);
    afterAction();
  }

  // 软键盘 / 输入法的事件留给本脚本；外接实体键盘（有真实 code）照旧由 viewer.js 转发
  EV.setKeyFilter((e) => {
    if (e.target !== ime) return true;
    const soft = e.isComposing || e.keyCode === 229 || !e.code || e.code === 'Unidentified';
    return !soft;
  });
  window.addEventListener('keyup', (e) => {
    // 实体键盘按完一个普通键：松开粘滞的修饰键
    if (st.phase === 'streaming' && e.code && !/^(Shift|Control|Alt|Meta)/.test(e.code) && mods.active().length) afterAction();
  });

  ime.addEventListener('keydown', (e) => {
    if (st.phase !== 'streaming') return;
    if (e.isComposing || e.keyCode === 229) return;
    if (e.code && e.code !== 'Unidentified') return; // 实体键盘：viewer.js 已处理
    const map = { Enter: 'Enter', Backspace: 'Backspace', Tab: 'Tab', Delete: 'Delete', Escape: 'Escape',
      ArrowUp: 'ArrowUp', ArrowDown: 'ArrowDown', ArrowLeft: 'ArrowLeft', ArrowRight: 'ArrowRight' };
    if (map[e.key]) {
      e.preventDefault();
      tapKey(map[e.key]);
    }
  });
  ime.addEventListener('compositionstart', () => { st.composing = true; });
  ime.addEventListener('compositionend', (e) => {
    st.composing = false;
    const text = e.data || '';
    st.lastComposed = { text, at: Date.now() };
    sendText(text);
    setTimeout(clearIme, 0);
  });
  ime.addEventListener('input', (e) => {
    if (st.phase !== 'streaming') { clearIme(); return; }
    if (e.isComposing || st.composing) return;
    const type = e.inputType || 'insertText';
    if (type === 'insertCompositionText' || type === 'insertFromComposition') { setTimeout(clearIme, 0); return; }
    const r = K.fromInputEvent(type, e.data);
    if (r && r.text) {
      // 有的输入法在 compositionend 之后再补一个同样内容的 insertText，去重
      const lc = st.lastComposed;
      if (!(lc && lc.text === r.text && Date.now() - lc.at < 80)) sendText(r.text);
    } else if (r && r.key) {
      tapKey(r.key);
    } else if (!r && !e.data && type === 'insertText') {
      // 没有 data 的插入（少数输入法）：按框里的内容发
      sendText(ime.value);
    }
    clearIme();
  });
  function clearIme() {
    if (!st.composing && ime.value) ime.value = '';
  }

  function setKeybar(on, withSoftKeyboard) {
    st.keybar = !!on;
    document.body.classList.toggle('m-keybar-on', st.keybar);
    if (st.keybar) {
      renderKeybar();
      if (withSoftKeyboard) ime.focus({ preventScroll: true });
    } else {
      ime.blur();
      M.hideKeyboard();
    }
    setTimeout(relayout, 60);
  }

  const KEYBAR = [
    ['Escape', 'Esc'], ['Tab', 'Tab'], ['ArrowLeft', '←'], ['ArrowUp', '↑'], ['ArrowDown', '↓'], ['ArrowRight', '→'],
    ['Backspace', '⌫'], ['Delete', 'Del'], ['Enter', '↵'], ['Home', 'Home'], ['End', 'End'], ['PageUp', 'PgUp'], ['PageDown', 'PgDn'],
    ['F1'], ['F2'], ['F3'], ['F4'], ['F5'], ['F6'], ['F7'], ['F8'], ['F9'], ['F10'], ['F11'], ['F12'], ['Insert', 'Ins'], ['PrintScreen', 'PrtSc'],
  ];

  function renderKeybar() {
    const box = $('m-keys');
    const host = EV.state().hostPlatform;
    const metaLabel = host === 'mac' ? '⌘' : host === 'win' ? 'Win' : 'Win/⌘';
    const altLabel = host === 'mac' ? '⌥' : 'Alt';
    let html = '';
    for (const [name, label] of [['ctrl', 'Ctrl'], ['alt', altLabel], ['shift', 'Shift'], ['meta', metaLabel]]) {
      const s = mods.get(name);
      html += `<button class="m-key mod ${s}" data-mod="${name}">${label}</button>`;
    }
    html += `<button class="m-key accent" data-combos="1">${t('combos')}</button>`;
    for (const [code, label] of KEYBAR) html += `<button class="m-key" data-key="${code}">${label || code}</button>`;
    html += `<button class="m-key" data-softkb="1" aria-label="${t('tb_keyboard')}">⌨</button><button class="m-key" data-hidekeys="1">${t('hideKeys')}</button>`;
    box.innerHTML = html;
  }

  // 按键栏的按钮不抢输入框焦点（否则软键盘会收起）
  $('m-keybar').addEventListener('pointerdown', (e) => { if (e.target.closest('button')) e.preventDefault(); });
  $('m-keybar').addEventListener('mousedown', (e) => e.preventDefault());
  $('m-keybar').addEventListener('click', (e) => {
    const b = e.target.closest('button');
    if (!b || st.phase !== 'streaming') return;
    if (b.dataset.mod) {
      mods.tap(b.dataset.mod).forEach(send);
      renderKeybar();
    } else if (b.dataset.key) {
      tapKey(b.dataset.key);
    } else if (b.dataset.combos) {
      openSheet('combos');
    } else if (b.dataset.softkb) {
      if (document.activeElement === ime) { ime.blur(); M.hideKeyboard(); } else ime.focus({ preventScroll: true });
    } else if (b.dataset.hidekeys) {
      setKeybar(false);
    }
  });

  // ================================================================ 工具栏 / 菜单
  function setToolbar(on) {
    st.toolbar = !!on;
    document.body.classList.toggle('m-toolbar-on', st.toolbar);
  }

  function modeLabel() {
    return drv.getMode() === 'direct' ? t('mode_direct') : t('mode_touchpad');
  }

  function renderTop() {
    $('m-mode-label').textContent = modeLabel();
    const s = EV.state();
    const name = ($('tb-peer-name') && $('tb-peer-name').textContent) || '';
    $('m-peer-name').textContent = name;
    void s;
  }

  function renderStats() {
    const rtt = $('st-rtt') ? $('st-rtt').textContent : '';
    const fps = $('st-fps') ? $('st-fps').textContent : '';
    const path = $('st-path') ? $('st-path').textContent : '';
    $('m-stats').textContent = [rtt, fps, path].filter((x) => x && !/^--/.test(x)).map((x) => M.tv(x.trim())).join(' · ');
    const warn = document.querySelector('.tb-peer.warn');
    document.body.classList.toggle('m-warn', !!warn);
  }
  setInterval(() => { if (st.phase === 'streaming') renderStats(); }, 1000);

  ui.addEventListener('click', (e) => {
    const b = e.target.closest('[data-act]');
    if (!b) return;
    switch (b.dataset.act) {
      case 'toolbar':
        setToolbar(!st.toolbar);
        break;
      case 'disconnect':
        confirmDisconnect();
        break;
      case 'keyboard':
        setKeybar(!st.keybar, true);
        break;
      case 'mode':
        setMode(drv.getMode() === 'direct' ? 'touchpad' : 'direct');
        break;
      case 'more':
        openSheet('more');
        break;
      default:
    }
  });

  function setMode(m) {
    const released = drv.releaseAll();
    released.forEach(send);
    drv.setMode(m);
    M.setTouchMode(m);
    renderTop();
    renderPointer();
    toast(t('modeSwitched', { mode: modeLabel() }));
  }

  function confirmDisconnect() {
    const name = ($('tb-peer-name') && $('tb-peer-name').textContent) || '';
    dialog(t('disconnectConfirm', { name }), t('tb_disconnect'), () => {
      releaseEverything();
      const btn = $('btn-disconnect');
      if (btn) btn.click(); // 桌面端工具栏的「断开」：releaseAll + ED.close('user')
      else ED.close('user');
    });
  }

  function dialog(text, okLabel, onOk) {
    $('m-dialog-text').textContent = text;
    const layer = $('m-dialog-layer');
    layer.querySelector('[data-dlg="cancel"]').textContent = t('cancel');
    layer.querySelector('[data-dlg="ok"]').textContent = okLabel || t('ok');
    layer.hidden = false;
    layer.onclick = (e) => {
      const b = e.target.closest('[data-dlg]');
      if (!b && e.target !== layer) return;
      layer.hidden = true;
      if (b && b.dataset.dlg === 'ok') onOk();
    };
  }

  // ---------------------------------------------------------------- 底部菜单
  function openSheet(kind) {
    st.sheet = kind;
    if (kind === 'more') renderMore();
    else renderCombos();
    $('m-sheet-layer').hidden = false;
  }
  function closeSheet() {
    if (!st.sheet) return false;
    st.sheet = null;
    $('m-sheet-layer').hidden = true;
    return true;
  }
  $('m-sheet-layer').addEventListener('click', (e) => {
    if (e.target === $('m-sheet-layer')) { closeSheet(); return; }
    const b = e.target.closest('button');
    if (!b) return;
    if (b.dataset.click) {
      // 共享页面工具栏里对应的按钮（画质 / 显示器 / 剪贴板同步 / 组合键），点它 = 走桌面端同一段逻辑
      const target = document.querySelector(b.dataset.click);
      if (target) target.click();
      closeSheet();
    } else if (b.dataset.mode) {
      setMode(b.dataset.mode);
      closeSheet();
    } else if (b.dataset.orient) {
      st.orient = b.dataset.orient;
      M.orientation(st.orient);
      closeSheet();
    } else if (b.dataset.do === 'send-clip') {
      closeSheet();
      M.readClipboard().then((text) => {
        if (!text) { toast(t('clipEmpty')); return; }
        toast(EV.sendClip(text) ? t('clipSent') : t('textTooLong'));
      });
    } else if (b.dataset.do === 'reset-zoom') {
      drv.resetView();
      applyView();
      closeSheet();
    } else if (b.dataset.do === 'help') {
      st.sheet = 'help';
      renderHelp();
    } else if (b.dataset.do === 'disconnect') {
      closeSheet();
      confirmDisconnect();
    }
  });

  function esc(s) {
    return String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
  }
  function opt(attrs, label, on, small) {
    const a = Object.entries(attrs).map(([k, v]) => `data-${k}="${esc(v)}"`).join(' ');
    return `<button class="m-opt${on ? ' on' : ''}" ${a}><span>${esc(label)}</span>${small ? `<small>${esc(small)}</small>` : ''}</button>`;
  }

  function renderMore() {
    const s = EV.state();
    let h = '';
    if (s.displays.length > 1) {
      h += `<div class="m-sheet-title">${t('display')}</div><div class="m-opts">`;
      s.displays.forEach((d, i) => {
        h += opt({ click: `[data-display-id="${String(d.id).replace(/"/g, '')}"]` }, t('displayN', { n: i + 1 }) + (d.primary ? t('primary') : ''),
          String(d.id) === String(s.currentDisplay), `${d.width || '?'}×${d.height || '?'}`);
      });
      h += '</div>';
    }
    h += `<div class="m-sheet-title">${t('quality')}</div><div class="m-opts">`;
    for (const q of ['smooth', 'balanced', 'hd']) h += opt({ click: `[data-quality="${q}"]` }, t('q_' + q), s.quality === q);
    h += `</div><div class="m-sheet-title">${t('touchMode')}</div><div class="m-opts">`;
    h += opt({ mode: 'touchpad' }, t('mode_touchpad'), drv.getMode() === 'touchpad', t('mode_touchpad_desc'));
    h += opt({ mode: 'direct' }, t('mode_direct'), drv.getMode() === 'direct', t('mode_direct_desc'));
    h += `</div><div class="m-sheet-title">${t('rotate')}</div><div class="m-opts">`;
    for (const o of ['auto', 'landscape', 'portrait']) h += opt({ orient: o }, t('rotate_' + o), (st.orient || 'auto') === o);
    h += `</div><div class="m-sheet-title">${t('clipboard')}</div><div class="m-opts">`;
    h += opt({ click: '#btn-clip' }, t('clipSync'), s.clipSync, s.clipSync ? t('on') : t('off'));
    h += opt({ do: 'send-clip' }, t('sendClip'));
    h += `</div><div class="m-opts m-opts-row">`;
    h += opt({ do: 'reset-zoom' }, t('resetZoom'));
    h += opt({ do: 'help' }, t('help'));
    h += opt({ do: 'disconnect' }, t('tb_disconnect'));
    h += '</div>';
    $('m-sheet').innerHTML = h;
  }

  function renderCombos() {
    // 组合键列表用桌面端快捷键菜单（按对方系统给出，viewer.js renderKeysMenu），点它就走桌面端 sendCombo
    let h = `<div class="m-sheet-title">${t('combos')}</div><div class="m-opts">`;
    document.querySelectorAll('#keys-list [data-combo]').forEach((b) => {
      h += opt({ click: `#keys-list [data-combo="${b.dataset.combo}"]` }, b.textContent.trim());
    });
    h += '</div>';
    $('m-sheet').innerHTML = h;
  }

  function renderHelp() {
    const lines = ['help_tap', 'help_double', 'help_move', 'help_drag', 'help_right', 'help_scroll', 'help_zoom', 'help_pan', 'help_three', 'help_direct', 'help_text'];
    $('m-sheet').innerHTML = `<div class="m-sheet-title">${t('help')}</div><ul class="m-help">${lines.map((k) => `<li>${esc(t(k))}</li>`).join('')}</ul>`;
  }

  // ---------------------------------------------------------------- 提示
  function toast(msg, ms) {
    const box = $('toasts');
    if (!box) return;
    const el = document.createElement('div');
    el.className = 'toast';
    el.textContent = msg;
    box.appendChild(el);
    while (box.children.length > 3) box.removeChild(box.firstChild);
    setTimeout(() => el.remove(), ms || 2500);
  }

  // ================================================================ 阶段
  let autoCodeTried = false;
  function onPhase() {
    const s = EV.state();
    const prev = st.phase;
    st.phase = s.phase;
    if (s.phase === 'auth' && !autoCodeTried) {
      autoCodeTried = true;
      const code = M.takeCode();
      if (code) setTimeout(() => autoSubmit(code), 0);
    }
    if (s.phase === 'streaming' && prev !== 'streaming') {
      M.streaming(true);
      drv.resetView();
      applyView();
      renderTop();
      renderStats();
      setToolbar(true);
      setTimeout(() => { if (st.phase === 'streaming' && !st.sheet) setToolbar(false); }, 3000);
    }
    if (s.phase !== 'streaming' && prev === 'streaming') {
      releaseEverything();
      setKeybar(false);
      closeSheet();
      setToolbar(false);
      M.streaming(false);
    }
    renderPointer();
  }

  /** 主界面填了验证码（或断线自动重连）：收到 challenge 后自动提交；被拒就清掉，让用户自己输入 */
  function autoSubmit(code) {
    const input = $('code-input');
    if (!input || EV.state().phase !== 'auth') return;
    const reconnecting = !!(M.reconnecting && M.reconnecting());
    input.value = code;
    input.dispatchEvent(new Event('input', { bubbles: true }));
    const watch = new MutationObserver(() => {
      if (input.classList.contains('invalid')) {
        M.codeRejected();
        watch.disconnect();
        // 断线重连沿用的是上次的码：对方默认在会话结束后换新的临时验证码，只显示「验证码错误」会让人以为自己输错了
        if (reconnecting) {
          const msg = $('auth-error');
          if (msg) msg.textContent = '连接中断后对方的临时验证码可能已更新，请向对方确认新的验证码';
        }
      }
    });
    watch.observe(input, { attributes: true, attributeFilter: ['class'] });
    setTimeout(() => watch.disconnect(), 60000);
    const form = $('card-auth');
    if (form.requestSubmit) form.requestSubmit();
    else $('code-submit').click();
  }

  function releaseEverything() {
    drv.releaseAll().forEach(send);
    mods.clear();
    send({ t: 'release-all' });
  }

  // 切到后台 / 来电：抬起所有按着的键（viewer.js 在 visibilitychange 时也会发 release-all）
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      drv.releaseAll();
      mods.clear();
      if (st.keybar) renderKeybar();
    }
  });

  /** 安卓返回键：依次关对话框 / 菜单 / 按键栏，远控中问是否断开；返回 false = 外层直接回主界面 */
  function onBackKey() {
    if (!$('m-dialog-layer').hidden) { $('m-dialog-layer').hidden = true; return true; }
    if (closeSheet()) return true;
    if (st.keybar) { setKeybar(false); return true; }
    if (st.phase === 'streaming') { confirmDisconnect(); return true; }
    return false; // 其它阶段：外层直接关闭远程画面回到主界面
  }
  M.onBack(onBackKey);

  function sleep(ms) {
    return new Promise((r) => setTimeout(r, ms));
  }

  renderTop();
  onPhase();
  // 调试 / e2e 用：只读状态
  window.PPMobileViewer = { back: onBackKey, state: () => ({ phase: st.phase, mode: drv.getMode(), view: drv.getView(), pointer: drv.getPointer(), mods: mods.state(), keybar: st.keybar, toolbar: st.toolbar }) };
}
