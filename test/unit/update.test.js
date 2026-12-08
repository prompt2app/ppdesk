'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');
const u = require('../../src/main/update');
const { Store } = require('../../src/main/store');

const SAMPLE = {
  slug: 'ppdesk',
  name: 'PP远程',
  version: '0.1.12',
  date: '2026-12-10',
  notes: { zh: ['要点一', '  要点二  ', '要点三', '要点四'], en: ['Point one'], ja: [] },
  page: { zh: 'https://prompt2app.dev/apps/ppdesk/', en: 'https://prompt2app.dev/en/apps/ppdesk/', ja: 'https://prompt2app.dev/ja/apps/ppdesk/' },
  downloads: {
    'mac-arm64': 'https://prompt2app.dev/downloads/PPDesk-0.1.12-mac-arm64.dmg',
    'mac-x64': 'https://prompt2app.dev/downloads/PPDesk-0.1.12-mac-x64.dmg',
    'win-x64': 'https://prompt2app.dev/downloads/PPDesk-0.1.12-win-x64.exe',
  },
  parts: {
    rs: {
      version: '0.2.3',
      downloads: {
        'mac-arm64': 'https://prompt2app.dev/downloads/PPDeskRS-0.2.3-aarch64.dmg',
        'win-x64': 'https://prompt2app.dev/downloads/PPDeskRS-0.2.3-x64-setup.exe',
      },
    },
  },
};

test('版本号解析：去掉 v 前缀和预发布后缀，非数字返回 null', () => {
  assert.deepEqual(u.parseVersion('0.1.11'), [0, 1, 11]);
  assert.deepEqual(u.parseVersion(' v0.2.2 '), [0, 2, 2]);
  assert.deepEqual(u.parseVersion('1.2.3-beta.1'), [1, 2, 3]);
  assert.deepEqual(u.parseVersion('0.2.2 Rust'), [0, 2, 2]);
  assert.deepEqual(u.parseVersion('2'), [2]);
  for (const bad of ['', 'abc', '1..2', '1.x.3', '.1', null, undefined, 12, '1.2.3.4.5', '99999999999999999999']) {
    assert.equal(u.parseVersion(bad), null, String(bad));
  }
});

test('版本比较按数字逐段：0.1.10 > 0.1.9，缺的段当 0', () => {
  assert.equal(u.compareVersions('0.1.10', '0.1.9'), 1);
  assert.equal(u.compareVersions('0.1.9', '0.1.10'), -1);
  assert.equal(u.compareVersions('0.1.11', '0.1.11'), 0);
  assert.equal(u.compareVersions('0.2', '0.2.0'), 0);
  assert.equal(u.compareVersions('0.2.0.1', '0.2.0'), 1);
  assert.equal(u.compareVersions('1.0.0', '0.99.99'), 1);
  assert.equal(u.compareVersions('v0.1.12', '0.1.11'), 1);
  assert.equal(u.compareVersions('garbage', '0.1.11'), null);
  assert.equal(u.compareVersions('0.1.11', ''), null);
});

test('平台键：只给 mac / Windows 的 arm64 / x64', () => {
  assert.equal(u.platformKey('darwin', 'arm64'), 'mac-arm64');
  assert.equal(u.platformKey('darwin', 'x64'), 'mac-x64');
  assert.equal(u.platformKey('win32', 'x64'), 'win-x64');
  assert.equal(u.platformKey('win32', 'arm64'), 'win-arm64');
  assert.equal(u.platformKey('win32', 'ia32'), null);
  assert.equal(u.platformKey('linux', 'x64'), null);
});

test('链接白名单：只放行 https 的官网 / GitHub / Gitee', () => {
  assert.equal(u.safeUrl('https://prompt2app.dev/apps/ppdesk/'), 'https://prompt2app.dev/apps/ppdesk/');
  assert.ok(u.safeUrl('https://dl.prompt2app.dev/x.dmg'));
  assert.ok(u.safeUrl('https://github.com/prompt2app/ppdesk/releases'));
  assert.ok(u.safeUrl('https://gitee.com/prompt2app/ppdesk'));
  for (const bad of [
    'http://prompt2app.dev/x', 'https://evil.com/x', 'https://prompt2app.dev.evil.com/x', 'https://evilprompt2app.dev/',
    'https://user:pw@prompt2app.dev/', 'https://prompt2app.dev:8443/', 'javascript:alert(1)', 'file:///etc/passwd', '', null, 42,
  ]) {
    assert.equal(u.safeUrl(bad), null, String(bad));
  }
});

test('更新要点：界面语言优先，没有就用中文；最多 3 条，去空白', () => {
  assert.deepEqual(u.pickNotes(SAMPLE.notes, 'zh'), ['要点一', '要点二', '要点三']);
  assert.deepEqual(u.pickNotes(SAMPLE.notes, 'en'), ['Point one']);
  assert.deepEqual(u.pickNotes(SAMPLE.notes, 'ja'), ['要点一', '要点二', '要点三']); // ja 为空 → 中文
  assert.deepEqual(u.pickNotes({ en: ['x'] }, 'zh'), []);
  assert.deepEqual(u.pickNotes({ zh: ['a', 3, null, '', 'b'] }, 'zh'), ['a', 'b']);
  assert.deepEqual(u.pickNotes(null, 'zh'), []);
  assert.equal(u.pickNotes({ zh: ['长'.repeat(500)] }, 'zh')[0].length, 200);
});

test('Electron 版用顶层 version / downloads', () => {
  const i = u.evaluate(SAMPLE, { edition: 'main', current: '0.1.11', lang: 'zh', platformKey: 'mac-arm64' });
  assert.equal(i.version, '0.1.12');
  assert.equal(i.newer, true);
  assert.equal(i.date, '2026-12-10');
  assert.deepEqual(i.notes, ['要点一', '要点二', '要点三']);
  assert.equal(i.downloadUrl, SAMPLE.downloads['mac-arm64']);
  assert.equal(i.pageUrl, SAMPLE.page.zh);
  assert.equal(u.evaluate(SAMPLE, { edition: 'main', current: '0.1.12', lang: 'zh', platformKey: 'win-x64' }).newer, false);
  assert.equal(u.evaluate(SAMPLE, { edition: 'main', current: '0.1.13', lang: 'zh', platformKey: 'win-x64' }).newer, false);
  // 没有本平台的安装包 → downloadUrl 为空（界面改开介绍页）
  assert.equal(u.evaluate(SAMPLE, { edition: 'main', current: '0.1.11', lang: 'zh', platformKey: 'win-arm64' }).downloadUrl, null);
  assert.equal(u.evaluate(SAMPLE, { edition: 'main', current: '0.1.11', lang: 'zh', platformKey: null }).downloadUrl, null);
  // en 页面
  assert.equal(u.evaluate(SAMPLE, { edition: 'main', current: '0.1.11', lang: 'en', platformKey: null }).pageUrl, SAMPLE.page.en);
});

test('Rust 版用 parts.rs（notes / page 没单独写时用顶层的）', () => {
  const i = u.evaluate(SAMPLE, { edition: 'rs', current: '0.2.2', lang: 'zh', platformKey: 'win-x64' });
  assert.equal(i.version, '0.2.3');
  assert.equal(i.newer, true);
  assert.equal(i.downloadUrl, SAMPLE.parts.rs.downloads['win-x64']);
  assert.deepEqual(i.notes, ['要点一', '要点二', '要点三']);
  assert.equal(i.pageUrl, SAMPLE.page.zh);
  assert.equal(u.evaluate(SAMPLE, { edition: 'rs', current: '0.2.2', lang: 'zh', platformKey: 'mac-x64' }).downloadUrl, null);
  assert.equal(u.evaluate({ ...SAMPLE, parts: {} }, { edition: 'rs', current: '0.2.2', lang: 'zh' }), null);
});

test('格式不对 / 不是 ppdesk / 链接不在白名单', () => {
  const opts = { edition: 'main', current: '0.1.11', lang: 'zh', platformKey: 'mac-arm64' };
  assert.equal(u.evaluate(null, opts), null);
  assert.equal(u.evaluate([], opts), null);
  assert.equal(u.evaluate({ ...SAMPLE, slug: '100mail' }, opts), null);
  assert.equal(u.evaluate({ ...SAMPLE, version: 'latest' }, opts), null);
  assert.equal(u.evaluate({ ...SAMPLE, version: 12 }, opts), null);
  const evil = u.evaluate({ ...SAMPLE, page: { zh: 'https://evil.com/' }, downloads: { 'mac-arm64': 'http://prompt2app.dev/x.dmg' } }, opts);
  assert.equal(evil.downloadUrl, null);
  assert.equal(evil.pageUrl, u.DEFAULT_PAGE);
  // 发给界面的内容不带链接
  const r = u.forRenderer(u.evaluate(SAMPLE, opts));
  assert.deepEqual(Object.keys(r).sort(), ['current', 'date', 'hasDownload', 'notes', 'version']);
  assert.equal(r.hasDownload, true);
  assert.equal(u.forRenderer(null), null);
});

function fakeTimers() {
  const q = [];
  return {
    q,
    setTimeout: (fn, ms) => { const t = { fn, ms }; q.push(t); return t; },
    clearTimeout: (t) => { const i = q.indexOf(t); if (i >= 0) q.splice(i, 1); },
    async fire() { const t = q.shift(); await t.fn(); return t.ms; },
  };
}

test('定时检查：15 秒后第一次，之后每 12 小时；关掉自动检查时不请求', async () => {
  const timers = fakeTimers();
  let auto = true;
  let fetched = 0;
  const results = [];
  const c = u.createUpdateChecker({
    url: 'https://example.invalid/latest.json', current: '0.1.11', edition: 'main', lang: 'zh', platformKey: 'win-x64',
    fetchJson: async () => { fetched++; return SAMPLE; },
    getAutoCheck: () => auto, getSkipVersion: () => '', onResult: (r) => results.push(r),
    setTimeout: timers.setTimeout, clearTimeout: timers.clearTimeout,
  });
  c.start();
  assert.equal(timers.q.length, 1);
  assert.equal(timers.q[0].ms, 15e3);
  assert.equal(await timers.fire(), 15e3);
  assert.equal(fetched, 1);
  assert.equal(results[0].status, 'available');
  assert.equal(results[0].manual, false);
  assert.equal(timers.q[0].ms, 12 * 3600e3);
  auto = false;
  await timers.fire();
  assert.equal(fetched, 1, '关掉自动检查后不再请求');
  assert.equal(timers.q.length, 1, '仍保持定时（重新打开后继续）');
  c.stop();
  assert.equal(timers.q.length, 0);
});

test('跳过此版本只影响自动检查；手动检查照样提示；失败不抛异常', async () => {
  const results = [];
  let fail = false;
  const c = u.createUpdateChecker({
    url: 'x', current: '0.1.11', edition: 'main', lang: 'zh', platformKey: 'mac-arm64',
    fetchJson: async () => { if (fail) throw new Error('HTTP 404'); return SAMPLE; },
    getAutoCheck: () => true, getSkipVersion: () => '0.1.12', onResult: (r) => results.push(r),
    setTimeout: () => null, clearTimeout: () => {},
  });
  assert.equal((await c.check(false)).status, 'skipped');
  assert.equal(c.latest().version, '0.1.12', '跳过的版本仍记着（「更新内容」等按钮要用）');
  assert.equal((await c.check(true)).status, 'available');
  fail = true;
  const r = await c.check(true);
  assert.equal(r.status, 'error');
  assert.match(r.error, /404/);
  assert.equal(results.length, 3);
});

test('已是最新：status latest，latest() 清空', async () => {
  const c = u.createUpdateChecker({
    url: 'x', current: '0.1.12', edition: 'main', lang: 'zh', platformKey: 'mac-arm64',
    fetchJson: async () => SAMPLE, getAutoCheck: () => true, getSkipVersion: () => '',
    setTimeout: () => null, clearTimeout: () => {},
  });
  assert.equal((await c.check(true)).status, 'latest');
  assert.equal(c.latest(), null);
});

test('fetchJsonWith：普通 GET，不带 Cookie；非 2xx / 过大 / 非 JSON 都算失败', async () => {
  let seen;
  const ok = async (url, init) => { seen = { url, init }; return { ok: true, status: 200, text: async () => JSON.stringify(SAMPLE) }; };
  assert.deepEqual(await u.fetchJsonWith(ok, 'https://prompt2app.dev/apps/ppdesk/latest.json'), SAMPLE);
  assert.equal(seen.url, 'https://prompt2app.dev/apps/ppdesk/latest.json', '不加查询参数');
  assert.equal(seen.init.method, 'GET');
  assert.equal(seen.init.credentials, 'omit');
  assert.deepEqual(Object.keys(seen.init.headers).sort(), ['Accept', 'User-Agent']);
  assert.equal(seen.init.headers['User-Agent'], 'ppdesk-update-check');
  await assert.rejects(u.fetchJsonWith(async () => ({ ok: false, status: 404, text: async () => '' }), 'x'), /404/);
  await assert.rejects(u.fetchJsonWith(async () => ({ ok: true, status: 200, text: async () => 'x'.repeat(300 * 1024) }), 'x'), /过大/);
  await assert.rejects(u.fetchJsonWith(async () => ({ ok: true, status: 200, text: async () => '<html>' }), 'x'));
});

test('配置：自动检查默认开，跳过的版本可保存，非法值用默认', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ppdesk-upd-'));
  const s = new Store(dir, { log: () => {} });
  assert.equal(s.get('updateAutoCheck'), true);
  assert.equal(s.get('updateSkipVersion'), '');
  s.set({ updateAutoCheck: false, updateSkipVersion: '0.1.12' });
  const s2 = new Store(dir, { log: () => {} });
  assert.equal(s2.get('updateAutoCheck'), false);
  assert.equal(s2.get('updateSkipVersion'), '0.1.12');
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ updateAutoCheck: 'no', updateSkipVersion: '<script>' }));
  const s3 = new Store(dir, { log: () => {} });
  assert.equal(s3.get('updateAutoCheck'), true);
  assert.equal(s3.get('updateSkipVersion'), '');
});
