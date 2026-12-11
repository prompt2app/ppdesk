// 来自 prompt2app/feedback-sdk，请勿直接修改，版本号 0.1.1
// 同步脚本：scripts/sync.sh。改动请到 feedback-sdk 仓库做，再重新同步。
/*!
 * p2a-feedback.js：Prompt2App「反馈问题」SDK（JS 版）
 * 来源：github.com/prompt2app/feedback-sdk（MIT License）
 *
 * 零依赖、无需构建。ES module 导出，同时挂到 window.P2AFeedback。
 * 用户填写的内容直接发到 Prompt2App 后台，不上报其他任何数据。
 */

export const VERSION = '0.1.1';

/** 按顺序尝试，前一个失败（网络错误 / 超时 / 5xx / 413）再换下一个 */
export const ENDPOINTS = Object.freeze([
  'https://prompt2app.cn/api/app-feedback',
  'https://prompt2app.dev/api/app-feedback',
]);

const TEXT_MIN = 2;
const TEXT_MAX = 2000;
const CONTACT_MAX = 100;
const OS_MAX = 100;
const IMAGE_MAX_SIDE = 1600;
const IMAGE_MAX_BYTES = 900 * 1000; // 解码后字节数上限，按 900KB 的较小口径计算
const DEFAULT_TIMEOUT = 15000;
const CLOSE_DELAY = 1600;
const CONTACT_KEY = 'p2a-feedback-contact';
const HOST_ID = 'p2a-feedback-host';

const APP_NAMES = {
  '100bot': '百工 100bot',
  '100shot': '百截 100shot',
  ppdesk: 'PP远程 ppdesk',
  '100pass': '百密 100pass',
  '100mail': '百邮 100mail',
  localblock: 'LocalBlock',
  '100night': '百夜 100night',
  quickswitch: '开关栏 QuickSwitch',
  'weblink-launcher': '网页快开 weblink-launcher',
};

const I18N = {
  zh: {
    title: '反馈问题',
    desc: '问题描述',
    descPh: '请描述你遇到的问题、复现步骤或建议',
    required: '必填',
    optional: '选填',
    contact: '联系方式',
    contactPh: '邮箱 / 微信 / 手机，方便我们回复',
    shot: '截图',
    pick: '选择图片',
    pasteHint: '也可以直接粘贴截图（⌘/Ctrl + V）',
    remove: '移除截图',
    cancel: '取消',
    submit: '提交',
    submitting: '提交中…',
    success: '已收到，谢谢你的反馈！',
    close: '关闭',
    tooShort: '问题描述至少需要 2 个字',
    tooLong: '问题描述最多 2000 个字',
    contactLong: '联系方式最多 100 个字',
    network: '网络错误，请检查网络后重试',
    timeout: '请求超时，请稍后重试',
    generic: '提交失败，请稍后重试',
    imageType: '请选择图片文件',
    imageFail: '图片无法处理，请换一张图片',
    imageTooBig: '图片太大，请换一张更小的图片',
  },
  en: {
    title: 'Send Feedback',
    desc: 'Description',
    descPh: 'Describe the problem, steps to reproduce, or your suggestion',
    required: 'Required',
    optional: 'Optional',
    contact: 'Contact',
    contactPh: 'Email / WeChat / phone, so we can reply',
    shot: 'Screenshot',
    pick: 'Choose image',
    pasteHint: 'You can also paste a screenshot (⌘/Ctrl + V)',
    remove: 'Remove screenshot',
    cancel: 'Cancel',
    submit: 'Submit',
    submitting: 'Submitting…',
    success: 'Received. Thank you for your feedback!',
    close: 'Close',
    tooShort: 'Please enter at least 2 characters',
    tooLong: 'Please keep it under 2000 characters',
    contactLong: 'Contact must be 100 characters or fewer',
    network: 'Network error. Please check your connection and try again.',
    timeout: 'The request timed out. Please try again later.',
    generic: 'Failed to submit. Please try again later.',
    imageType: 'Please choose an image file',
    imageFail: 'Could not process this image. Try another one.',
    imageTooBig: 'This image is too large. Try a smaller one.',
  },
  ja: {
    title: 'フィードバックを送る',
    desc: '内容',
    descPh: '発生した問題、再現手順、ご要望などをご記入ください',
    required: '必須',
    optional: '任意',
    contact: '連絡先',
    contactPh: 'メール / WeChat / 電話番号（ご返信用）',
    shot: 'スクリーンショット',
    pick: '画像を選択',
    pasteHint: 'スクリーンショットを貼り付けることもできます（⌘/Ctrl + V）',
    remove: '画像を削除',
    cancel: 'キャンセル',
    submit: '送信',
    submitting: '送信中…',
    success: '受け付けました。ご協力ありがとうございます！',
    close: '閉じる',
    tooShort: '2文字以上で入力してください',
    tooLong: '2000文字以内で入力してください',
    contactLong: '連絡先は100文字以内で入力してください',
    network: 'ネットワークエラーです。接続を確認して再度お試しください。',
    timeout: 'タイムアウトしました。しばらくしてから再度お試しください。',
    generic: '送信に失敗しました。しばらくしてから再度お試しください。',
    imageType: '画像ファイルを選択してください',
    imageFail: '画像を処理できませんでした。別の画像をお試しください。',
    imageTooBig: '画像が大きすぎます。小さい画像をお試しください。',
  },
};

const ACCEPT_LANGUAGE = { zh: 'zh-CN,zh;q=0.9', en: 'en-US,en;q=0.9', ja: 'ja-JP,ja;q=0.9' };

/** 调用方出错或服务端/网络出错时抛出；code 与 I18N 的 key 对应时界面直接用本地文案 */
export class FeedbackError extends Error {
  constructor(code, message = '', status = 0) {
    super(message || code);
    this.name = 'FeedbackError';
    this.code = code;
    this.status = status;
  }
}

/* ------------------------------------------------------------------ */
/* 环境探测                                                            */
/* ------------------------------------------------------------------ */

function normalizeLang(value) {
  const s = String(value || '').toLowerCase();
  if (s.startsWith('zh')) return 'zh';
  if (s.startsWith('ja')) return 'ja';
  return 'en';
}

function detectLang() {
  return normalizeLang((typeof navigator !== 'undefined' && (navigator.language || navigator.userLanguage)) || 'en');
}

function isExtensionContext() {
  try {
    if (typeof chrome !== 'undefined' && chrome.runtime && chrome.runtime.id) return true;
    if (typeof browser !== 'undefined' && browser.runtime && browser.runtime.id) return true;
  } catch (_) { /* 非扩展页面访问 chrome.runtime 可能抛错 */ }
  return false;
}

function detectPlatform() {
  const ua = navigator.userAgent || '';
  if (isExtensionContext()) {
    if (/Firefox\//.test(ua)) return 'firefox';
    if (/Edg\//.test(ua)) return 'edge';
    return 'chrome';
  }
  const p = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || '';
  if (/Mac|iPhone|iPad/i.test(p) || /Macintosh/.test(ua)) return 'macos';
  if (/Win/i.test(p) || /Windows/.test(ua)) return 'windows';
  return 'linux';
}

function windowsName(version) {
  const major = parseInt(String(version).split('.')[0], 10);
  if (!Number.isFinite(major)) return 'Windows';
  return major >= 13 ? 'Windows 11' : 'Windows 10';
}

/** 同步版系统描述：从 UA 解析（Chromium 会冻结 macOS 版本号，异步版会覆盖它） */
function osDescriptionFromUA() {
  const ua = navigator.userAgent || '';
  const m = ua.match(/Mac OS X ([\d_]+)/);
  if (/Windows/.test(ua)) {
    const w = ua.match(/Windows NT ([\d.]+)/);
    return { name: 'Windows', version: w ? ({ '10.0': '10/11', '6.3': '8.1', '6.1': '7' }[w[1]] || w[1]) : '' };
  }
  // Safari/WKWebView（Tauri）和 Chromium 的 UA 都把 macOS 版本号冻结成 10.15.7，不是真实版本，不显示
  if (m) { const v = m[1].replace(/_/g, '.'); return { name: 'macOS', version: v === '10.15.7' ? '' : v }; }
  if (/Android/.test(ua)) {
    const a = ua.match(/Android ([\d.]+)/);
    return { name: 'Android', version: a ? a[1] : '' };
  }
  if (/Linux/.test(ua)) return { name: 'Linux', version: '' };
  return { name: navigator.platform || 'Unknown', version: '' };
}

/** 异步版系统描述：Chromium 支持 userAgentData 时能拿到真实系统版本（UA 里的 macOS 版本号会被冻结） */
async function resolveOs() {
  const sync = osDescriptionFromUA();
  try {
    const uad = navigator.userAgentData;
    if (uad && typeof uad.getHighEntropyValues === 'function') {
      const { platform, platformVersion } = await uad.getHighEntropyValues(['platform', 'platformVersion']);
      if (platform === 'Windows' && platformVersion) return truncate(windowsName(platformVersion), OS_MAX);
      if (platform && platformVersion) return truncate(`${platform} ${platformVersion}`, OS_MAX);
    }
  } catch (_) { /* 拿不到就用 UA 解析的结果 */ }
  return truncate([sync.name, sync.version].filter(Boolean).join(' '), OS_MAX);
}

/* ------------------------------------------------------------------ */
/* 文本、图片工具                                                      */
/* ------------------------------------------------------------------ */

function truncate(str, max) {
  const arr = Array.from(String(str ?? ''));
  return arr.length > max ? arr.slice(0, max).join('') : arr.join('');
}

function charCount(str) {
  return Array.from(String(str ?? '')).length;
}

function safeStringify(v) {
  if (typeof v === 'string') return v;
  try { return JSON.stringify(v); } catch (_) { return String(v); }
}

/** 把 extra 拼到正文末尾（诊断信息），总长不超过 2000 字 */
function composeText(text, extra) {
  if (!extra || typeof extra !== 'object' || Object.keys(extra).length === 0) return text;
  const lines = Object.entries(extra).map(([k, v]) => `${k}: ${safeStringify(v)}`);
  const diag = `--- 诊断信息 ---\n${lines.join('\n')}`;
  const room = TEXT_MAX - charCount(text) - 2;
  if (room < 20) return text;
  return `${text}\n\n${truncate(diag, room)}`;
}

function dataUrlBytes(url) {
  const i = url.indexOf(',');
  if (i < 0) return Infinity;
  const b64 = url.length - i - 1;
  const pad = url.endsWith('==') ? 2 : url.endsWith('=') ? 1 : 0;
  return Math.floor((b64 * 3) / 4) - pad;
}

/**
 * 把图片压缩成 JPEG data URL：长边不超过 1600px，解码后不超过 900KB。
 * 先降质量，不够再逐步缩小尺寸。
 * @param {Blob|File} blob
 * @returns {Promise<string>} data:image/jpeg;base64,...
 */
export async function prepareImage(blob) {
  if (!blob || !String(blob.type || '').startsWith('image/')) throw new FeedbackError('imageType');
  let src = null;
  let objectUrl = null;
  try {
    if (typeof createImageBitmap === 'function') {
      try { src = await createImageBitmap(blob); } catch (_) { src = null; }
    }
    if (!src) {
      objectUrl = URL.createObjectURL(blob);
      const img = new Image();
      img.src = objectUrl;
      try { await img.decode(); } catch (_) { throw new FeedbackError('imageFail'); }
      src = img;
    }
    const w0 = src.naturalWidth || src.width;
    const h0 = src.naturalHeight || src.height;
    if (!w0 || !h0) throw new FeedbackError('imageFail');
    let scale = Math.min(1, IMAGE_MAX_SIDE / Math.max(w0, h0));
    for (let attempt = 0; attempt < 6; attempt++) {
      const w = Math.max(1, Math.round(w0 * scale));
      const h = Math.max(1, Math.round(h0 * scale));
      const canvas = document.createElement('canvas');
      canvas.width = w;
      canvas.height = h;
      const ctx = canvas.getContext('2d');
      ctx.fillStyle = '#ffffff'; // 透明 PNG 转 JPEG 时底色填白
      ctx.fillRect(0, 0, w, h);
      ctx.drawImage(src, 0, 0, w, h);
      for (const q of [0.92, 0.85, 0.78, 0.7, 0.6, 0.5, 0.4]) {
        const url = canvas.toDataURL('image/jpeg', q);
        if (url.startsWith('data:image/jpeg;base64,') && dataUrlBytes(url) <= IMAGE_MAX_BYTES) return url;
      }
      scale *= 0.7;
    }
    throw new FeedbackError('imageTooBig');
  } finally {
    if (objectUrl) URL.revokeObjectURL(objectUrl);
  }
}

/* ------------------------------------------------------------------ */
/* 发送                                                                */
/* ------------------------------------------------------------------ */

function normalizeEndpoints(endpoint) {
  if (!endpoint) return [...ENDPOINTS];
  return (Array.isArray(endpoint) ? endpoint : [endpoint]).filter(Boolean);
}

async function postOnce(url, body, lang, timeout) {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeout);
  try {
    const res = await fetch(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'Accept-Language': ACCEPT_LANGUAGE[lang] || 'en' },
      body: JSON.stringify(body),
      signal: ctrl.signal,
      mode: 'cors',
      credentials: 'omit',
      cache: 'no-store',
    });
    let data = null;
    try { data = await res.json(); } catch (_) { data = null; }
    return { res, data };
  } finally {
    clearTimeout(timer);
  }
}

async function postWithFallback(body, lang, options) {
  const endpoints = normalizeEndpoints(options.endpoint);
  const timeout = options.timeout || DEFAULT_TIMEOUT;
  let last = new FeedbackError('network');
  for (const url of endpoints) {
    let result;
    try {
      result = await postOnce(url, body, lang, timeout);
    } catch (e) {
      last = new FeedbackError(e && e.name === 'AbortError' ? 'timeout' : 'network');
      continue; // 网络错误 / 超时 → 换下一个地址
    }
    const { res, data } = result;
    if (res.ok && data && data.ok) return data;
    const message = data && typeof data.error === 'string' ? data.error : '';
    const err = new FeedbackError(res.status === 429 ? 'rate' : 'server', message, res.status);
    // 5xx、413、2xx 但响应异常 → 换下一个地址；其他 4xx（含 429）直接报给用户
    if (res.ok || res.status === 413 || res.status >= 500) {
      last = err;
      continue;
    }
    throw err;
  }
  throw last;
}

/**
 * 只发送，不出界面。
 * @param {{app:string, version?:string, platform?:string, os?:string, lang?:string,
 *          text:string, contact?:string, image?:string, extra?:object}} payload
 * @param {{endpoint?:string|string[], timeout?:number}} [options] 调试用：覆盖地址 / 超时毫秒
 * @returns {Promise<{ok:true, id:string|number}>}
 */
export async function send(payload = {}, options = {}) {
  const { app, version = 'unknown', contact = '', image, extra } = payload;
  if (!app) throw new FeedbackError('bad-request', 'app is required');
  const text = String(payload.text ?? '').trim();
  const n = charCount(text);
  if (n < TEXT_MIN) throw new FeedbackError('tooShort');
  if (n > TEXT_MAX) throw new FeedbackError('tooLong');
  if (image && (!String(image).startsWith('data:image/jpeg;base64,') || dataUrlBytes(image) > IMAGE_MAX_BYTES)) {
    throw new FeedbackError('imageTooBig');
  }
  const lang = normalizeLang(payload.lang || detectLang());
  const body = {
    app: String(app),
    version: truncate(version, 100),
    platform: payload.platform || detectPlatform(),
    os: truncate(payload.os || (await resolveOs()), OS_MAX),
    lang,
    text: composeText(text, extra),
    contact: truncate(String(contact || '').trim(), CONTACT_MAX),
    website: '',
  };
  if (image) body.image = image;
  return postWithFallback(body, lang, options);
}

/* ------------------------------------------------------------------ */
/* 弹窗                                                                */
/* ------------------------------------------------------------------ */

const STYLE_TEXT = `
.p2a-root{position:fixed;inset:0;z-index:2147483646;display:flex;align-items:center;justify-content:center;
  font-family:-apple-system,BlinkMacSystemFont,"Segoe UI","PingFang SC","Hiragino Sans","Yu Gothic","Noto Sans JP","Microsoft YaHei",sans-serif;
  font-size:14px;line-height:1.5;color:var(--fg);box-sizing:border-box}
.p2a-root *{box-sizing:border-box}
.p2a-root[data-theme="light"]{--bg:#ffffff;--fg:#1f2328;--muted:#6b7280;--line:#d5d9df;--input:#f6f7f9;--primary:#1f2328;--primary-fg:#ffffff;--focus:#4f7cd6;--err:#c62828;--ok:#1e7d3a;--overlay:rgba(16,18,21,.36);--shadow:0 16px 44px rgba(0,0,0,.22)}
.p2a-root[data-theme="dark"]{--bg:#1f2226;--fg:#e6e8eb;--muted:#9aa1ab;--line:#3a3f46;--input:#2a2e34;--primary:#e6e8eb;--primary-fg:#1f2226;--focus:#7aa2f0;--err:#ff8a80;--ok:#7fd69a;--overlay:rgba(0,0,0,.55);--shadow:0 16px 44px rgba(0,0,0,.5)}
@media (prefers-color-scheme: dark){
  .p2a-root[data-theme="auto"]{--bg:#1f2226;--fg:#e6e8eb;--muted:#9aa1ab;--line:#3a3f46;--input:#2a2e34;--primary:#e6e8eb;--primary-fg:#1f2226;--focus:#7aa2f0;--err:#ff8a80;--ok:#7fd69a;--overlay:rgba(0,0,0,.55);--shadow:0 16px 44px rgba(0,0,0,.5)}
}
@media (prefers-color-scheme: light){
  .p2a-root[data-theme="auto"]{--bg:#ffffff;--fg:#1f2328;--muted:#6b7280;--line:#d5d9df;--input:#f6f7f9;--primary:#1f2328;--primary-fg:#ffffff;--focus:#4f7cd6;--err:#c62828;--ok:#1e7d3a;--overlay:rgba(16,18,21,.36);--shadow:0 16px 44px rgba(0,0,0,.22)}
}
[hidden]{display:none !important}
.ov{position:absolute;inset:0;background:var(--overlay)}
.dialog{position:relative;width:min(440px,calc(100vw - 32px));max-height:calc(100vh - 40px);overflow:auto;
  background:var(--bg);color:var(--fg);border:1px solid var(--line);border-radius:12px;box-shadow:var(--shadow);padding:18px 20px 16px}
.head{display:flex;align-items:center;justify-content:space-between;margin:0}
.title{font-size:15px;font-weight:600;margin:0}
.x{width:26px;height:26px;border:0;border-radius:6px;background:transparent;color:var(--muted);font-size:18px;line-height:1;cursor:pointer;padding:0}
.x:hover{background:var(--input);color:var(--fg)}
.meta{color:var(--muted);font-size:12px;margin:2px 0 14px;word-break:break-all}
.field{margin-top:12px}
.label{display:flex;align-items:baseline;justify-content:space-between;font-weight:500;margin-bottom:6px}
.tag{color:var(--muted);font-weight:400;font-size:12px}
.count{color:var(--muted);font-size:12px;font-variant-numeric:tabular-nums}
.count.over{color:var(--err)}
.input{width:100%;font:inherit;color:var(--fg);background:var(--input);border:1px solid var(--line);border-radius:8px;padding:8px 10px;outline:none;display:block}
textarea.input{min-height:120px;resize:vertical;overflow-x:hidden;overflow-y:auto;white-space:pre-wrap;overflow-wrap:anywhere;word-break:break-word}
.input::placeholder{color:var(--muted);opacity:.9}
.input:focus{border-color:var(--focus);box-shadow:0 0 0 3px rgba(79,124,214,.25)}
.shot{display:flex;align-items:center;gap:10px;flex-wrap:wrap;border:1px dashed var(--line);border-radius:8px;padding:8px 10px}
.shot.drag{border-color:var(--focus)}
.hint{color:var(--muted);font-size:12px}
.btn{font:inherit;font-size:14px;color:var(--fg);background:var(--input);border:1px solid var(--line);border-radius:8px;padding:6px 14px;cursor:pointer;white-space:nowrap}
.btn:hover:not(:disabled){border-color:var(--muted)}
.btn.primary{background:var(--primary);color:var(--primary-fg);border-color:transparent;font-weight:500}
.btn:disabled{opacity:.5;cursor:default}
.btn:focus-visible,.x:focus-visible{outline:2px solid var(--focus);outline-offset:2px}
.thumb{position:relative;width:96px;height:64px;border-radius:6px;overflow:hidden;border:1px solid var(--line);background:var(--input)}
.thumb img{width:100%;height:100%;object-fit:cover;display:block}
.rm{position:absolute;top:4px;right:4px;width:20px;height:20px;border:0;border-radius:50%;background:rgba(0,0,0,.62);color:#fff;font-size:13px;line-height:20px;text-align:center;cursor:pointer;padding:0}
.msg{min-height:20px;margin-top:12px;font-size:13px}
.msg.err{color:var(--err)}
.msg.ok{color:var(--ok)}
.foot{display:flex;justify-content:flex-end;gap:10px;margin-top:6px}
`;

function applyStyles(shadow) {
  try {
    if (typeof CSSStyleSheet === 'function' && 'replaceSync' in CSSStyleSheet.prototype && 'adoptedStyleSheets' in shadow) {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(STYLE_TEXT);
      shadow.adoptedStyleSheets = [...shadow.adoptedStyleSheets, sheet];
      return;
    }
  } catch (_) { /* 退回到 <style> 元素 */ }
  const style = document.createElement('style');
  style.textContent = STYLE_TEXT;
  shadow.appendChild(style);
}

function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : String(v));
  }
  for (const c of children.flat()) {
    if (c === undefined || c === null || c === false) continue;
    el.append(c.nodeType ? c : document.createTextNode(String(c)));
  }
  return el;
}

function loadContact() {
  try { return localStorage.getItem(CONTACT_KEY) || ''; } catch (_) { return ''; }
}

function saveContact(value) {
  try {
    if (value) localStorage.setItem(CONTACT_KEY, value);
    else localStorage.removeItem(CONTACT_KEY);
  } catch (_) { /* 无痕 / 受限环境忽略 */ }
}

function messageFor(err, t) {
  if (err instanceof FeedbackError) {
    if (err.code && t[err.code]) return t[err.code];
    return err.message || t.generic; // server / rate：用服务端按 Accept-Language 返回的文案
  }
  return t.generic;
}

let currentHandle = null;

/**
 * 弹出「反馈问题」窗口。
 * @param {{app:string, version:string, platform?:string, os?:string, lang?:string, contact?:string,
 *          theme?:'auto'|'light'|'dark', endpoint?:string|string[], timeout?:number, extra?:object,
 *          onSuccess?:(res:object)=>void, onClose?:()=>void}} options
 * @returns {{close:()=>void}}
 */
export function open(options = {}) {
  if (currentHandle) currentHandle.close();
  if (typeof document === 'undefined') throw new Error('P2AFeedback.open 只能在浏览器 / WebView 中调用');

  const lang = normalizeLang(options.lang || detectLang());
  const t = I18N[lang];
  const theme = ['light', 'dark', 'auto'].includes(options.theme) ? options.theme : 'auto';
  const app = String(options.app || '');
  const version = String(options.version || '');
  const appName = APP_NAMES[app] || app;
  const prevFocus = document.activeElement;

  document.getElementById(HOST_ID)?.remove();
  const host = document.createElement('div');
  host.id = HOST_ID;
  document.body.appendChild(host);
  const shadow = host.attachShadow({ mode: 'open' });
  applyStyles(shadow);

  let closed = false;
  let busy = false;
  let pendingImage = null;
  const osState = { value: truncate([osDescriptionFromUA().name, osDescriptionFromUA().version].filter(Boolean).join(' '), OS_MAX) };

  const metaEl = h('div', { class: 'meta' });
  const renderMeta = () => {
    const left = [appName, version].filter(Boolean).join(' ');
    metaEl.textContent = [left, osState.value].filter(Boolean).join(' · ');
  };

  const ta = h('textarea', { class: 'input', rows: '5', placeholder: t.descPh, 'aria-required': 'true', 'aria-labelledby': 'l-desc' });
  const counter = h('span', { class: 'count' }, `0 / ${TEXT_MAX}`);
  const contactInput = h('input', { class: 'input', type: 'text', maxlength: String(CONTACT_MAX), placeholder: t.contactPh, autocomplete: 'off', 'aria-labelledby': 'l-contact' });
  contactInput.value = options.contact != null ? String(options.contact) : loadContact();

  const fileInput = h('input', { type: 'file', accept: 'image/*', hidden: true });
  const pickBtn = h('button', { class: 'btn', type: 'button', onclick: () => fileInput.click() }, t.pick);
  const thumbImg = h('img', { alt: '' });
  const thumb = h('div', { class: 'thumb', hidden: true }, thumbImg,
    h('button', { class: 'rm', type: 'button', 'aria-label': t.remove, title: t.remove, onclick: () => clearImage() }, '×'));
  const shotRow = h('div', { class: 'shot' }, pickBtn, thumb, h('span', { class: 'hint' }, t.pasteHint));

  const msg = h('div', { class: 'msg', role: 'status', 'aria-live': 'polite' });
  const cancelBtn = h('button', { class: 'btn', type: 'button', onclick: () => close() }, t.cancel);
  const submitBtn = h('button', { class: 'btn primary', type: 'button', onclick: () => submit() }, t.submit);

  const dialog = h('div', { class: 'dialog', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'p2a-title' },
    h('div', { class: 'head' },
      h('h2', { class: 'title', id: 'p2a-title' }, t.title),
      h('button', { class: 'x', type: 'button', 'aria-label': t.close, title: t.close, onclick: () => close() }, '×')),
    metaEl,
    h('div', { class: 'field' },
      h('div', { class: 'label' },
        h('span', { id: 'l-desc' }, t.desc, h('span', { class: 'tag' }, ` · ${t.required}`)),
        counter),
      ta),
    h('div', { class: 'field' },
      h('div', { class: 'label' }, h('span', { id: 'l-contact' }, t.contact), h('span', { class: 'tag' }, t.optional)),
      contactInput),
    h('div', { class: 'field' },
      h('div', { class: 'label' }, h('span', null, t.shot), h('span', { class: 'tag' }, t.optional)),
      shotRow, fileInput),
    msg,
    h('div', { class: 'foot' }, cancelBtn, submitBtn),
  );
  const overlay = h('div', { class: 'ov' });
  const root = h('div', { class: 'p2a-root', 'data-theme': theme, lang }, overlay, dialog);
  shadow.appendChild(root);

  function showMsg(text, kind) {
    msg.textContent = text || '';
    msg.className = kind ? `msg ${kind}` : 'msg';
  }

  function updateCounter() {
    const n = charCount(ta.value.trim());
    counter.textContent = `${charCount(ta.value)} / ${TEXT_MAX}`;
    counter.classList.toggle('over', n > TEXT_MAX);
  }
  ta.addEventListener('input', updateCounter);

  function setBusy(v) {
    busy = v;
    submitBtn.disabled = v;
    cancelBtn.disabled = false;
    submitBtn.textContent = v ? t.submitting : t.submit;
  }

  function clearImage() {
    pendingImage = null;
    thumbImg.removeAttribute('src');
    thumb.hidden = true;
    fileInput.value = '';
  }

  async function setImage(file) {
    if (!file || !String(file.type || '').startsWith('image/')) {
      showMsg(t.imageType, 'err');
      return;
    }
    showMsg('');
    pickBtn.disabled = true;
    try {
      const url = await prepareImage(file);
      if (closed) return;
      pendingImage = url;
      thumbImg.src = url;
      thumb.hidden = false;
    } catch (e) {
      if (!closed) showMsg(messageFor(e, t), 'err');
    } finally {
      pickBtn.disabled = false;
    }
  }

  fileInput.addEventListener('change', () => {
    const f = fileInput.files && fileInput.files[0];
    if (f) setImage(f);
    fileInput.value = '';
  });

  // 粘贴截图：整个弹窗内生效；纯文字粘贴保持原样
  dialog.addEventListener('paste', (e) => {
    const items = (e.clipboardData && e.clipboardData.items) || [];
    for (const item of items) {
      if (item.kind === 'file' && String(item.type).startsWith('image/')) {
        const f = item.getAsFile();
        if (f) {
          e.preventDefault();
          setImage(f);
        }
        return;
      }
    }
  });

  // 拖放截图
  shotRow.addEventListener('dragover', (e) => { e.preventDefault(); shotRow.classList.add('drag'); });
  shotRow.addEventListener('dragleave', () => shotRow.classList.remove('drag'));
  shotRow.addEventListener('drop', (e) => {
    e.preventDefault();
    shotRow.classList.remove('drag');
    const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
    if (f) setImage(f);
  });

  async function submit() {
    if (busy || closed) return;
    const text = ta.value.trim();
    const n = charCount(text);
    if (n < TEXT_MIN) { showMsg(t.tooShort, 'err'); ta.focus(); return; }
    if (n > TEXT_MAX) { showMsg(t.tooLong, 'err'); ta.focus(); return; }
    const contact = contactInput.value.trim();
    if (charCount(contact) > CONTACT_MAX) { showMsg(t.contactLong, 'err'); contactInput.focus(); return; }

    showMsg('');
    setBusy(true);
    try {
      const res = await send({
        app,
        version,
        platform: options.platform,
        os: osState.value,
        lang,
        text,
        contact,
        image: pendingImage || undefined,
        extra: options.extra,
      }, { endpoint: options.endpoint, timeout: options.timeout });
      saveContact(contact);
      if (closed) return;
      setBusy(false);
      submitBtn.disabled = true;
      showMsg(t.success, 'ok');
      if (typeof options.onSuccess === 'function') options.onSuccess(res);
      setTimeout(() => close(), CLOSE_DELAY);
    } catch (e) {
      if (closed) return;
      setBusy(false);
      showMsg(messageFor(e, t), 'err');
    }
  }

  function onKey(e) {
    if (e.key === 'Escape') {
      e.preventDefault();
      close();
    } else if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
      e.preventDefault();
      submit();
    }
  }

  function close() {
    if (closed) return;
    closed = true;
    document.removeEventListener('keydown', onKey, true);
    host.remove();
    if (currentHandle === handle) currentHandle = null;
    if (prevFocus && typeof prevFocus.focus === 'function') {
      try { prevFocus.focus(); } catch (_) { /* 忽略 */ }
    }
    if (typeof options.onClose === 'function') options.onClose();
  }

  const handle = { close };
  currentHandle = handle;

  renderMeta();
  resolveOs().then((os) => {
    osState.value = os;
    if (!closed) renderMeta();
  }).catch(() => { /* 用同步结果 */ });

  document.addEventListener('keydown', onKey, true);
  setTimeout(() => ta.focus(), 0);
  return handle;
}

/* ------------------------------------------------------------------ */

export { detectPlatform, normalizeLang };

const P2AFeedback = { open, send, prepareImage, FeedbackError, ENDPOINTS, VERSION, detectPlatform, normalizeLang };
export default P2AFeedback;

if (typeof window !== 'undefined') {
  window.P2AFeedback = P2AFeedback;
}
