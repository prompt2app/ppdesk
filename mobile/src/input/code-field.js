// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：验证码 / 固定密码输入框。
//
// 普通文本框里，当前键盘是中文拼音时，敲字母会进拼音组合（候选词），数字键还会选词，验证码就打乱了（模拟器上实测）；
// 输入法也可能把敲过的内容记进个人词库。密码框（type=password）在拼音等输入法里会自动切到英文、不组合也不学习，
// 但会把字显示成圆点。这里把输入框换成密码框、字和光标设成透明，上面叠一层同字体、同对齐的明文（含光标、全选高亮）。
// 输入框本身不变：值、事件、焦点、选中都还是它的，页面其它代码不用改。WebView 的自动填充在原生层关掉（MainActivity），
// 系统不会提示「保存密码」。

const STYLE_ID = 'pp-code-field-style';
const CSS = `
.pp-code-field { position: relative; display: block; }
.pp-code-field > input { color: transparent !important; caret-color: transparent !important; }
.pp-code-field > input::selection { background: transparent; }
.pp-code-field-text { position: absolute; inset: 0; display: flex; align-items: center; overflow: hidden; white-space: pre; pointer-events: none; box-sizing: border-box; }
.pp-code-field-text > span { border-radius: 3px; }
.pp-code-field-text.all > span { background: rgba(31,111,255,.22); }
.pp-code-field-text.focus::after { content: ''; display: inline-block; width: 2px; height: 1.1em; margin-left: 1px; background: currentColor; animation: pp-code-caret 1s steps(1) infinite; }
.pp-code-field-text.all::after { display: none; }
@keyframes pp-code-caret { 50% { opacity: 0; } }
`;

function ensureStyle(doc) {
  if (doc.getElementById(STYLE_ID)) return;
  const s = doc.createElement('style');
  s.id = STYLE_ID;
  s.textContent = CSS;
  doc.head.appendChild(s);
}

/** 把 input 变成「密码框 + 明文显示」。可重复调用（只处理一次） */
export function clearTextCodeField(input) {
  if (!input || input.dataset.ppCodeField) return;
  const doc = input.ownerDocument;
  const win = doc.defaultView;
  ensureStyle(doc);
  input.dataset.ppCodeField = '1';
  const cs0 = win.getComputedStyle(input);
  const color = cs0.color; // 设透明之前的字色
  input.type = 'password';
  const wrap = doc.createElement('span');
  wrap.className = 'pp-code-field';
  input.parentNode.insertBefore(wrap, input);
  wrap.appendChild(input);
  const shown = doc.createElement('span');
  shown.className = 'pp-code-field-text';
  shown.setAttribute('aria-hidden', 'true');
  const text = doc.createElement('span');
  shown.appendChild(text);
  wrap.appendChild(shown);

  function layout() {
    // 字体、对齐、内边距跟输入框一致（手机端 / 桌面端样式表里改了字号也能跟上）
    const cs = win.getComputedStyle(input);
    shown.style.font = cs.font;
    shown.style.letterSpacing = cs.letterSpacing;
    shown.style.color = color;
    shown.style.justifyContent = cs.textAlign === 'center' ? 'center' : cs.textAlign === 'right' || cs.textAlign === 'end' ? 'flex-end' : 'flex-start';
    shown.style.paddingLeft = `${parseFloat(cs.paddingLeft) + parseFloat(cs.borderLeftWidth)}px`;
    shown.style.paddingRight = `${parseFloat(cs.paddingRight) + parseFloat(cs.borderRightWidth)}px`;
  }
  let last = null;
  function sync() {
    const v = input.value;
    const focused = doc.activeElement === input;
    const all = focused && v.length > 0 && input.selectionStart === 0 && input.selectionEnd === v.length;
    const key = `${v}|${focused}|${all}`;
    if (key === last) return;
    last = key;
    text.textContent = v;
    shown.classList.toggle('focus', focused && !input.disabled);
    shown.classList.toggle('all', all);
  }
  layout();
  sync();
  input.addEventListener('focus', layout);
  for (const ev of ['input', 'focus', 'blur', 'select', 'keyup', 'change']) input.addEventListener(ev, sync);
  doc.addEventListener('selectionchange', sync);
  win.addEventListener('resize', layout);
  // 页面代码直接改 value（清空、自动填码）不会触发事件：轻量轮询兜底
  win.setInterval(() => { if (wrap.isConnected && input.offsetParent) sync(); }, 250);
}
