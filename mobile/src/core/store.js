// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：本机配置（相当于桌面端 src/main/store.js），存在 WebView 的 localStorage。
// 只存：设备 ID / deviceKey（信令服务器分配，等同桌面端 config.json）、设备名、服务器地址、画质、
// 触控模式、语言、最近连接的设备。**验证码和协商出的会话密钥从不写盘**（只在内存里、用完即丢）。
'use strict';

const KEY = 'ppdesk.mobile.config';
const MAX_DEVICES = 50;
const PROD_SERVER = 'wss://desk.prompt2app.dev';
// 本地联调构建（node scripts/sync.mjs --dev --server=ws://10.0.2.2:8878）在打包时把 __PPDESK_DEV_SERVER__ 换成测试服务器地址，
// 新装的 App 一启动就连它（不会先注册到正式服务器）；正式构建不定义它，默认永远是正式服务器。
/* global __PPDESK_DEV_SERVER__ */
const DEV_SERVER = typeof __PPDESK_DEV_SERVER__ === 'string' ? __PPDESK_DEV_SERVER__ : '';
const DEFAULT_SERVER = DEV_SERVER || PROD_SERVER;
// 本地联调构建（sync.mjs --dev，打包时定义 __PPDESK_DEV_BUILD__ = true）才接受明文 ws:// 信令服务器与 ?server= 测试入口；
// 正式包只认 wss://（明文信令能被同一网络里的人看到 / 篡改设备 ID 与认证往来），以前存下的 ws:// 地址读出时换回默认服务器。
/* global __PPDESK_DEV_BUILD__ */
const DEV_BUILD = (typeof __PPDESK_DEV_BUILD__ === 'boolean' && __PPDESK_DEV_BUILD__) || !!DEV_SERVER;

const DEFAULTS = {
  deviceId: null,
  deviceKey: null,
  deviceName: '',
  serverUrl: DEFAULT_SERVER,
  defaultQuality: 'balanced',
  touchMode: 'touchpad', // touchpad（触控板模式，默认）| direct（直接点按）
  lang: '', // 空 = 跟随系统
  devices: [],
};

function validServerUrl(u) {
  if (typeof u !== 'string') return false;
  const s = u.trim();
  return /^wss?:\/\/[^\s/?#]+(\/[^\s]*)?$/i.test(s) && (DEV_BUILD || /^wss:/i.test(s));
}

/**
 * @param {{getItem(k), setItem(k, v)}} storage localStorage 或测试替身
 */
function createStore(storage) {
  let data = Object.assign({}, DEFAULTS);
  try {
    const raw = storage.getItem(KEY);
    if (raw) {
      const o = JSON.parse(raw);
      if (o && typeof o === 'object') data = Object.assign({}, DEFAULTS, o);
    }
  } catch (_) {
    /* 损坏就用默认值 */
  }
  if (!Array.isArray(data.devices)) data.devices = [];
  if (!validServerUrl(data.serverUrl)) data.serverUrl = DEFAULT_SERVER;

  function save() {
    try {
      storage.setItem(KEY, JSON.stringify(data));
    } catch (_) {
      /* 空间满等：忽略 */
    }
  }

  return {
    DEFAULT_SERVER,
    get(k) {
      return data[k];
    },
    set(partial) {
      for (const [k, v] of Object.entries(partial || {})) {
        if (!Object.prototype.hasOwnProperty.call(DEFAULTS, k) || k === 'devices') continue;
        if (k === 'serverUrl' && !validServerUrl(v)) continue;
        data[k] = typeof v === 'string' ? v.trim() : v;
      }
      save();
    },
    getDevices() {
      return data.devices.slice().sort((a, b) => (b.lastConnectedAt || 0) - (a.lastConnectedAt || 0));
    },
    upsertDevice(dev) {
      if (!dev || !/^\d{9}$/.test(dev.id)) return;
      const old = data.devices.find((d) => d.id === dev.id);
      const rec = Object.assign({}, old || {}, {
        id: dev.id,
        name: String(dev.name || (old && old.name) || '').slice(0, 64),
        platform: dev.platform || (old && old.platform) || '',
        lastConnectedAt: Date.now(),
      });
      data.devices = [rec].concat(data.devices.filter((d) => d.id !== dev.id)).slice(0, MAX_DEVICES);
      save();
    },
    removeDevice(id) {
      data.devices = data.devices.filter((d) => d.id !== id);
      save();
    },
  };
}

module.exports = { createStore, validServerUrl, DEFAULT_SERVER, PROD_SERVER, DEV_BUILD };
