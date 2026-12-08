'use strict';
// 新版本提醒：读取官网的 latest.json，有新版本时在主界面提示（不自动下载、不自动安装）。
//
// - 只发一个普通 GET（不带 Cookie、设备 ID、版本号、查询参数），不上报任何信息
// - 启动 15 秒后查一次，之后每 12 小时一次；设置里可关掉自动检查，菜单「检查更新」随时手动查
// - 地址可用环境变量 PPDESK_UPDATE_URL 覆盖（本地测试：python3 -m http.server + 本地 JSON）
// - 下载 / 介绍页链接只放行 https 的官网与代码托管站点，其它一律改开默认介绍页
//
// latest.json：
// { slug:'ppdesk', name, version, date, notes:{zh:[],en:[],ja:[]}, page:{zh,en,ja},
//   downloads:{'mac-arm64','mac-x64','win-x64'}, parts:{ rs:{ version, downloads:{…} } } }
// Electron 版用顶层的 version / downloads；Rust 版用 parts.rs（见 feat/rust 分支 desktop/crates/ppdesk-core/src/update.rs）

const DEFAULT_URL = 'https://prompt2app.dev/apps/ppdesk/latest.json';
const DEFAULT_PAGE = 'https://prompt2app.dev/apps/ppdesk/';
const FIRST_DELAY_MS = 15e3;
const INTERVAL_MS = 12 * 3600e3;
const TIMEOUT_MS = 15e3;
const MAX_BYTES = 256 * 1024;
const MAX_NOTES = 3;
const MAX_NOTE_LEN = 200;
const LANGS = ['zh', 'en', 'ja'];
// 下载 / 介绍页只允许这些站点（及子域名）的 https 链接
const ALLOWED_HOSTS = ['prompt2app.dev', 'github.com', 'gitee.com'];

/** '0.1.11' / 'v0.1.11' / '0.1.11-beta' → [0,1,11]；格式不对返回 null */
function parseVersion(v) {
  if (typeof v !== 'string') return null;
  const core = v.trim().replace(/^v/i, '').split(/[-+\s]/)[0];
  if (!/^\d+(\.\d+){0,3}$/.test(core)) return null;
  const parts = core.split('.').map(Number);
  if (parts.some((n) => !Number.isSafeInteger(n))) return null;
  return parts;
}

/** a 比 b 新返回 1，相同 0，旧 -1；任一格式不对返回 null。按段比较数字（0.1.10 > 0.1.9），缺的段当 0 */
function compareVersions(a, b) {
  const x = parseVersion(a);
  const y = parseVersion(b);
  if (!x || !y) return null;
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const p = x[i] || 0;
    const q = y[i] || 0;
    if (p !== q) return p > q ? 1 : -1;
  }
  return 0;
}

/** 安装包的平台键：mac-arm64 / mac-x64 / win-x64 / win-arm64；其它平台 null */
function platformKey(platform, arch) {
  const os = platform === 'darwin' || platform === 'mac' ? 'mac' : platform === 'win32' || platform === 'win' ? 'win' : null;
  if (!os) return null;
  const a = arch === 'arm64' || arch === 'aarch64' ? 'arm64' : arch === 'x64' || arch === 'x86_64' ? 'x64' : null;
  return a ? os + '-' + a : null;
}

/** 只接受 https、无账号密码、无端口、站点在白名单里的链接；否则 null */
function safeUrl(u) {
  if (typeof u !== 'string' || u.length > 2048) return null;
  let p;
  try {
    p = new URL(u.trim());
  } catch (_) {
    return null;
  }
  if (p.protocol !== 'https:' || p.username || p.password || p.port) return null;
  const host = p.hostname.toLowerCase();
  if (!ALLOWED_HOSTS.some((h) => host === h || host.endsWith('.' + h))) return null;
  return p.toString();
}

function pickLang(obj, lang) {
  if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return undefined;
  if (lang && obj[lang] !== undefined) return obj[lang];
  return obj.zh;
}

/** 界面语言的更新要点（没有就用中文），最多 3 条、每条最多 200 字 */
function pickNotes(notes, lang) {
  let list = pickLang(notes, lang);
  if ((!Array.isArray(list) || !list.length) && lang !== 'zh') list = pickLang(notes, 'zh');
  if (!Array.isArray(list)) return [];
  return list
    .filter((s) => typeof s === 'string')
    .map((s) => s.replace(/\s+/g, ' ').trim())
    .filter(Boolean)
    .slice(0, MAX_NOTES)
    .map((s) => (s.length > MAX_NOTE_LEN ? s.slice(0, MAX_NOTE_LEN - 1) + '…' : s));
}

/**
 * 解析 latest.json，算出本版本该提示的内容。格式不对返回 null。
 * opts: { edition: 'main'|'rs', current, lang, platformKey }
 * 返回 { version, current, newer, date, notes, downloadUrl, pageUrl }（downloadUrl 没有本平台的包时为 null）
 */
function evaluate(doc, opts) {
  if (!doc || typeof doc !== 'object' || Array.isArray(doc)) return null;
  if (doc.slug !== undefined && doc.slug !== 'ppdesk') return null;
  const lang = LANGS.includes(opts.lang) ? opts.lang : 'zh';
  let src = doc;
  if (opts.edition === 'rs') {
    src = doc.parts && doc.parts.rs;
    if (!src || typeof src !== 'object') return null;
  }
  const version = typeof src.version === 'string' ? src.version.trim().replace(/^v/i, '') : '';
  const cmp = compareVersions(version, opts.current);
  if (cmp === null) return null;
  // 各版本自己的 notes / page 优先（parts.rs 里可以单独写），没有就用顶层的
  const notes = pickNotes(src.notes !== undefined ? src.notes : doc.notes, lang);
  const pageUrl = safeUrl(pickLang(src.page, lang)) || safeUrl(pickLang(doc.page, lang)) || DEFAULT_PAGE;
  const downloads = src.downloads && typeof src.downloads === 'object' ? src.downloads : {};
  const downloadUrl = opts.platformKey ? safeUrl(downloads[opts.platformKey]) : null;
  const date = typeof doc.date === 'string' ? doc.date.slice(0, 32) : '';
  return { version, current: opts.current, newer: cmp > 0, date, notes, downloadUrl, pageUrl };
}

/** 发给界面的内容（不带链接：打开链接由主进程按保存的信息做） */
function forRenderer(info) {
  if (!info) return null;
  return { version: info.version, current: info.current, date: info.date, notes: info.notes, hasDownload: !!info.downloadUrl };
}

/**
 * 定时检查。opts:
 *   url, current, edition, lang, platformKey,
 *   fetchJson(url) → Promise<object>（失败 reject）,
 *   getAutoCheck() → bool, getSkipVersion() → string,
 *   onResult({ status:'available'|'latest'|'error', info, manual, error }),
 *   log, setTimeout / clearTimeout（测试可替换）
 */
function createUpdateChecker(opts) {
  const log = opts.log || (() => {});
  const st = opts.setTimeout || setTimeout;
  const ct = opts.clearTimeout || clearTimeout;
  let timer = null;
  let latest = null; // 最近一次查到的（比当前新的）版本信息
  let stopped = false;

  async function check(manual) {
    let res;
    try {
      const doc = await opts.fetchJson(opts.url);
      const info = evaluate(doc, { edition: opts.edition, current: opts.current, lang: opts.lang, platformKey: opts.platformKey });
      if (!info) throw new Error('版本信息格式不对');
      latest = info.newer ? info : null;
      log('[update] 当前 ' + opts.current + '，最新 ' + info.version + (info.newer ? '（有新版本）' : ''));
      if (!info.newer) res = { status: 'latest', info: null, manual };
      // 「跳过此版本」只对自动检查生效；手动检查照样提示
      else if (!manual && info.version === opts.getSkipVersion()) res = { status: 'skipped', info, manual };
      else res = { status: 'available', info, manual };
    } catch (e) {
      // 地址还没上线（404）、断网等：自动检查时不打扰用户，只记日志
      const msg = String((e && e.message) || e);
      log('[update] 检查失败：' + msg);
      res = { status: 'error', info: null, manual, error: msg };
    }
    if (!stopped && opts.onResult) opts.onResult(res);
    return res;
  }

  function schedule(ms) {
    if (stopped) return;
    timer = st(async () => {
      timer = null;
      if (opts.getAutoCheck()) await check(false);
      schedule(INTERVAL_MS);
    }, ms);
    if (timer && typeof timer.unref === 'function') timer.unref();
  }

  return {
    start() { stopped = false; if (!timer) schedule(FIRST_DELAY_MS); },
    stop() { stopped = true; if (timer) ct(timer); timer = null; },
    check: (manual) => check(!!manual),
    /** 最近一次查到、比当前新的版本（跳过的也算；由调用方决定是否显示） */
    latest: () => latest,
  };
}

/** 读取 JSON：最多 256KB、15 秒超时；非 2xx 视为失败 */
async function fetchJsonWith(fetchImpl, url) {
  const ac = new AbortController();
  const t = setTimeout(() => ac.abort(), TIMEOUT_MS);
  try {
    const res = await fetchImpl(url, {
      method: 'GET',
      signal: ac.signal,
      redirect: 'follow',
      cache: 'no-store',
      credentials: 'omit',
      headers: { Accept: 'application/json', 'User-Agent': 'ppdesk-update-check' },
    });
    if (!res.ok) throw new Error('HTTP ' + res.status);
    const text = await res.text();
    if (text.length > MAX_BYTES) throw new Error('版本信息过大');
    return JSON.parse(text);
  } finally {
    clearTimeout(t);
  }
}

module.exports = {
  DEFAULT_URL,
  DEFAULT_PAGE,
  FIRST_DELAY_MS,
  INTERVAL_MS,
  parseVersion,
  compareVersions,
  platformKey,
  safeUrl,
  pickNotes,
  evaluate,
  forRenderer,
  createUpdateChecker,
  fetchJsonWith,
};
