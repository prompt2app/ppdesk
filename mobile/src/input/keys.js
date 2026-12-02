// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：软键盘文字 / 快捷键栏 → 远端键盘事件（纯逻辑；单元测试见 test/keys.test.js）。
//
// 协议里键盘只有「按键」（{t:'kd'|'ku', code, key}，code 为 KeyboardEvent.code，被控端按物理键注入）和组合键
// （{t:'combo', keys}），没有「输入一段文字」。所以：
//   - ASCII 可打印字符按美式键盘换成按键（'A' = Shift + KeyA，'!' = Shift + Digit1），被控端是其它键盘布局时符号可能不同；
//   - 中文等非 ASCII 文字（含输入法上屏的整段文字）走剪贴板：先发 {t:'clip', text} 写进对方剪贴板，
//     再发粘贴组合键（对方是 Mac 用 ⌘V，否则 Ctrl+V）。会覆盖对方剪贴板，界面上有说明。
// 修饰键（Ctrl / Alt / Shift / Win(⌘)）用「粘滞键」：点一下 = 只对下一个键 / 下一次点击生效，再点一下 = 锁定，
// 再点 = 松开。生效时立即给对方发按下（kd），释放时发抬起（ku），所以「Ctrl + 点击」「Shift + 拖选」也能用。
'use strict';

// 美式键盘：字符 → [code, 是否要按 Shift]
const CHAR_KEYS = (() => {
  const m = {};
  for (let i = 0; i < 26; i++) {
    const lo = String.fromCharCode(97 + i);
    const code = 'Key' + lo.toUpperCase();
    m[lo] = [code, false];
    m[lo.toUpperCase()] = [code, true];
  }
  const digits = ')!@#$%^&*(';
  for (let i = 0; i < 10; i++) {
    m[String(i)] = ['Digit' + i, false];
    m[digits[i]] = ['Digit' + i, true];
  }
  const pairs = [
    ['Minus', '-', '_'], ['Equal', '=', '+'], ['BracketLeft', '[', '{'], ['BracketRight', ']', '}'],
    ['Backslash', '\\', '|'], ['Semicolon', ';', ':'], ['Quote', "'", '"'], ['Backquote', '`', '~'],
    ['Comma', ',', '<'], ['Period', '.', '>'], ['Slash', '/', '?'],
  ];
  for (const [code, a, b] of pairs) {
    m[a] = [code, false];
    m[b] = [code, true];
  }
  m[' '] = ['Space', false];
  m['\n'] = ['Enter', false];
  m['\t'] = ['Tab', false];
  return m;
})();

// 快捷键栏的特殊键（code → 发给对方的 key 名）
const SPECIAL_KEYS = {
  Escape: 'Escape', Tab: 'Tab', Enter: 'Enter', Backspace: 'Backspace', Delete: 'Delete', Insert: 'Insert',
  ArrowUp: 'ArrowUp', ArrowDown: 'ArrowDown', ArrowLeft: 'ArrowLeft', ArrowRight: 'ArrowRight',
  Home: 'Home', End: 'End', PageUp: 'PageUp', PageDown: 'PageDown', Space: ' ', PrintScreen: 'PrintScreen',
  CapsLock: 'CapsLock',
};
for (let i = 1; i <= 12; i++) SPECIAL_KEYS['F' + i] = 'F' + i;

const MODIFIERS = {
  ctrl: { code: 'ControlLeft', key: 'Control' },
  alt: { code: 'AltLeft', key: 'Alt' },
  shift: { code: 'ShiftLeft', key: 'Shift' },
  meta: { code: 'MetaLeft', key: 'Meta' },
};
const MOD_ORDER = ['ctrl', 'alt', 'shift', 'meta'];

const PASTE_DELAY_MS = 120; // 发 clip 后等对方写好剪贴板再粘贴

function keyEvent(type, code, key) {
  return { t: type, code, key: key == null ? '' : key };
}

function isPrintableAscii(ch) {
  return Object.prototype.hasOwnProperty.call(CHAR_KEYS, ch);
}

/**
 * 修饰键状态机（粘滞键）。
 * 每个修饰键状态：'off' | 'once'（下一次按键 / 点击后自动松开）| 'lock'
 */
function createModifiers() {
  const state = { ctrl: 'off', alt: 'off', shift: 'off', meta: 'off' };

  /** 点一下修饰键：off → once（发按下）→ lock → off（发抬起）。返回要发给对方的事件 */
  function tap(name) {
    const m = MODIFIERS[name];
    if (!m) return [];
    const s = state[name];
    if (s === 'off') {
      state[name] = 'once';
      return [keyEvent('kd', m.code, m.key)];
    }
    if (s === 'once') {
      state[name] = 'lock';
      return [];
    }
    state[name] = 'off';
    return [keyEvent('ku', m.code, m.key)];
  }

  /** 一个普通键 / 一次点击之后：松开所有 once 状态的修饰键 */
  function afterAction() {
    const out = [];
    for (const name of MOD_ORDER.slice().reverse()) {
      if (state[name] === 'once') {
        state[name] = 'off';
        out.push(keyEvent('ku', MODIFIERS[name].code, MODIFIERS[name].key));
      }
    }
    return out;
  }

  /** 全部松开（断开、切后台）：只改本地状态，对方由 release-all 抬起 */
  function clear() {
    for (const k of MOD_ORDER) state[k] = 'off';
  }

  function active() {
    return MOD_ORDER.filter((k) => state[k] !== 'off');
  }

  return { tap, afterAction, clear, active, get: (k) => state[k], state: () => Object.assign({}, state) };
}

/** 单个键「按一下」 */
function tapKey(code, key) {
  return [keyEvent('kd', code, key), keyEvent('ku', code, key)];
}

/** 一个 ASCII 字符的按键序列；shiftHeld 表示 Shift 已经按着（修饰键栏锁定了 Shift） */
function charEvents(ch, shiftHeld) {
  const k = CHAR_KEYS[ch];
  if (!k) return null;
  const [code, shift] = k;
  const key = ch === '\n' ? 'Enter' : ch === '\t' ? 'Tab' : ch;
  if (shift && !shiftHeld) {
    return [keyEvent('kd', 'ShiftLeft', 'Shift'), keyEvent('kd', code, key), keyEvent('ku', code, key), keyEvent('ku', 'ShiftLeft', 'Shift')];
  }
  return tapKey(code, key);
}

/** 粘贴组合键：按对方系统写（fromPlatform 用对方系统，被控端不会再做 Meta/Control 互换） */
function pasteCombo(hostPlatform) {
  return hostPlatform === 'mac'
    ? { t: 'combo', keys: ['MetaLeft', 'KeyV'], fromPlatform: 'mac' }
    : { t: 'combo', keys: ['ControlLeft', 'KeyV'], fromPlatform: 'win' };
}

/**
 * 一段文字 → 发送步骤。每一步是 { events: [...] }（按键）或 { paste: text }（经剪贴板粘贴）。
 * 修饰键处于按下状态时（Ctrl+C 之类）只发按键，非 ASCII 字符丢弃（组合键里用不上）。
 * @param {string} text
 * @param {{mods: string[]}} opts mods 为当前生效的修饰键（createModifiers().active()）
 */
function textToSteps(text, opts) {
  const mods = (opts && opts.mods) || [];
  const shiftHeld = mods.indexOf('shift') >= 0;
  const chord = mods.some((m) => m !== 'shift');
  const steps = [];
  let pending = '';
  const flushPaste = () => {
    if (pending) steps.push({ paste: pending });
    pending = '';
  };
  const s = String(text == null ? '' : text).replace(/\r\n?/g, '\n');
  for (const ch of s) {
    let ev = charEvents(chord ? ch.toLowerCase() : ch, shiftHeld);
    if (chord && !ev) continue;
    if (!ev && !chord) {
      pending += ch;
      continue;
    }
    flushPaste();
    const last = steps[steps.length - 1];
    if (last && last.events) last.events.push(...ev);
    else steps.push({ events: ev.slice() });
  }
  flushPaste();
  return steps;
}

/**
 * Android 软键盘 / 输入法的 beforeinput / input 事件 → 要发送的文字或特殊键。
 * inputType 见 https://w3c.github.io/input-events/#interface-InputEvent-Attributes
 * @returns {{text?: string, key?: string} | null}
 */
function fromInputEvent(inputType, data) {
  switch (inputType) {
    case 'insertText':
    case 'insertReplacementText':
    case 'insertFromPaste':
    case 'insertFromComposition':
    case 'insertCompositionText':
      return data ? { text: String(data) } : null;
    case 'insertLineBreak':
    case 'insertParagraph':
      return { key: 'Enter' };
    case 'deleteContentBackward':
    case 'deleteWordBackward':
    case 'deleteSoftLineBackward':
    case 'deleteHardLineBackward':
      return { key: 'Backspace' };
    case 'deleteContentForward':
    case 'deleteWordForward':
      return { key: 'Delete' };
    default:
      return null;
  }
}

module.exports = {
  CHAR_KEYS,
  SPECIAL_KEYS,
  MODIFIERS,
  PASTE_DELAY_MS,
  createModifiers,
  tapKey,
  charEvents,
  pasteCombo,
  textToSteps,
  fromInputEvent,
  isPrintableAscii,
};
