// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：控制端会话管理（相当于桌面端主进程 src/main/session-manager.js 的「控制端（viewer）」部分）。
//
// 桌面端的认证、fmac、SDP 严格检查、DTLS 证书核对都在主进程做，渲染进程（viewer 窗口）拿不到会话密钥 K。
// 手机上没有主进程：外层页面（www/index.html）扮演主进程，远程画面页（www/viewer.html，桌面端 viewer 原样打包）
// 放在 iframe 里扮演 viewer 窗口，两者之间只经 viewerApi（= 桌面端 viewer-preload 暴露的 window.ppdesk）交互。
// K 只存在本模块的会话对象里，不交给 viewer，不落盘，不进日志。
//
// 协议与桌面端完全一致（见 SPEC.md 第 4 节）：
//   connect → challenge → auth（SPAKE2，auth.viewerRespond）→ auth-result（校验被控端 confirm，auth.viewerFinish）
//   → offer（auth.verifySignedSdp 严格检查 + fmac，只认第一份）→ viewer setRemoteDescription 后核对解析出的指纹
//   → answer（自己也先过 inspectSdp，再附 fmac）→ connected 后 viewer 用 getStats 取 DTLS 远端证书经 verifyDtls 核对。
// 本模块不依赖 DOM / Capacitor，可在 Node 里单元测试（test/controller.test.js）。
'use strict';

const { EventEmitter } = require('events');

const CONNECT_TIMEOUT_MS = 30 * 1000;
const MAX_QUEUE = 500;
const MAX_SIGNAL_BYTES = 60 * 1024;
// 渲染进程（viewer）不能伪造的 signal 类型（由「主进程」生成）
const RESERVED_KINDS = new Set(['challenge', 'auth', 'auth-result']);
// viewer 允许发出的 signal 类型
const VIEWER_KINDS = new Set(['answer', 'ice', 'hangup']);

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}
function strOr(v, max, def = '') {
  return typeof v === 'string' ? v.slice(0, max) : def;
}
function validPeerPlatform(p) {
  return p === 'mac' || p === 'win' || p === 'linux' ? p : '';
}
function byteLength(s) {
  if (typeof TextEncoder === 'function') return new TextEncoder().encode(s).length;
  return Buffer.byteLength(s);
}
/** 跨 iframe 传递的数据都复制一份（与桌面端 IPC 的结构化克隆语义一致，对方改不到这边的对象） */
function clone(v) {
  return v === undefined ? undefined : JSON.parse(JSON.stringify(v));
}

class Controller extends EventEmitter {
  /**
   * @param {object} opts
   *  signaling: { send(msg): boolean, online: boolean, iceServers: [] }（src/main/signaling.js 的 Signaling 实例）
   *  auth: src/main/auth.js（手机上是打包进来的同一份代码）
   *  store: { get(key), getDevices(), upsertDevice(dev) }
   *  uuid(): string
   *  log(...args)
   *  platform: 本机平台标识（发给被控端的 fromPlatform；手机为 'android'，被控端不做 Meta/Control 互换）
   */
  constructor(opts) {
    super();
    this.signaling = opts.signaling;
    this.auth = opts.auth;
    this.store = opts.store;
    this.uuid = opts.uuid;
    this.log = opts.log || (() => {});
    this.platform = opts.platform || 'android';
    this.sessions = new Map(); // connId -> 会话
    this.pendingByes = []; // 信令离线时没发出去的 bye，重新上线后补发
  }

  // =================== 状态 ===================

  /** 当前（唯一）进行中的会话；手机上同时只开一个远程画面 */
  current() {
    for (const c of this.sessions.values()) if (c.state !== 'ended' || c.attached) return c;
    return null;
  }

  _changed() {
    this.emit('change');
  }

  _sendSignal(connId, data) {
    return this.signaling.send({ type: 'signal', connId, data });
  }

  _sendBye(connId, reason) {
    const msg = { type: 'bye', connId, reason: reason || 'closed' };
    if (this.signaling.send(msg)) return true;
    if (this.pendingByes.length < 100) this.pendingByes.push(msg);
    return false;
  }

  // =================== 服务器消息入口 ===================

  onServerMessage(msg) {
    if (!isPlainObject(msg)) return;
    switch (msg.type) {
      case 'connect-error':
        this._onConnectError(msg);
        break;
      case 'signal':
        this._onSignal(msg);
        break;
      case 'bye':
        this._onBye(msg);
        break;
      case 'kicked':
        this.endAll('kicked', false);
        break;
      default:
    }
  }

  /** 信令断开：还没建立的会话无法继续，直接结束；已建立的走点对点，保留 */
  onSignalingOffline() {
    for (const c of Array.from(this.sessions.values())) {
      if (c.state !== 'ended' && c.state !== 'active') {
        this._deliverViewer(c, { kind: 'connect-error', reason: 'server-offline' });
        this._endController(c, 'server-offline', false);
      }
    }
  }

  /** 信令重新上线（已注册）：补发离线期间的 bye */
  onSignalingOnline() {
    const byes = this.pendingByes;
    this.pendingByes = [];
    for (const m of byes) this.signaling.send(m);
  }

  endAll(reason, sendBye) {
    for (const c of Array.from(this.sessions.values())) {
      if (c.state !== 'ended') {
        if (sendBye) this._sendBye(c.connId, reason);
        this._endController(c, reason, true);
      }
    }
  }

  // =================== 发起连接 ===================

  /**
   * 发起连接：生成 connId、发 connect。返回 { ok, error?, session? }。
   * 界面随后为 session 打开远程画面页（viewer），viewer 经 viewerApi(session) 接入。
   */
  connect(targetId) {
    const id = String(targetId == null ? '' : targetId).replace(/\s+/g, '');
    if (!/^\d{9}$/.test(id)) return { ok: false, error: 'bad-id' };
    if (id === this.store.get('deviceId')) return { ok: false, error: 'self' };
    if (!this.signaling.online) return { ok: false, error: 'offline' };
    // 手机上同时只控制一台：先结束之前的会话
    for (const old of Array.from(this.sessions.values())) this.viewerClose(old, 'closed');

    const known = (this.store.getDevices() || []).find((d) => d.id === id);
    const c = {
      connId: this.uuid(),
      peerId: id,
      peerName: known ? known.name || '' : '',
      peerPlatform: known ? validPeerPlatform(known.platform) : '',
      state: 'connecting',
      nonce: null,
      ys: null, // 被控端 SPAKE2 份额
      pakeKeys: null, // 提交验证码后按验证方式算出的候选会话密钥
      key: null, // 认证通过后确定的会话密钥（只用于校验 DTLS 指纹）
      peerFps: null, // 对方 offer 里经 fmac 认证的 DTLS 指纹（只认第一份 offer）
      dtlsOk: false,
      startedAt: 0,
      queue: [],
      listener: null,
      loads: 0,
      attached: true, // 远程画面页还开着（关闭后才从表里删除）
      timer: null,
    };
    this.sessions.set(c.connId, c);
    this._startControllerConnect(c);
    this._changed();
    return { ok: true, session: c };
  }

  _startControllerConnect(c) {
    c.state = 'connecting';
    c.nonce = null;
    c.ys = null;
    c.pakeKeys = null;
    c.key = null;
    c.peerFps = null;
    c.dtlsOk = false;
    c.startedAt = 0;
    clearTimeout(c.timer);
    c.timer = setTimeout(() => {
      if (c.state === 'connecting') {
        this._sendBye(c.connId, 'timeout');
        this._deliverViewer(c, { kind: 'connect-error', reason: 'timeout' });
        this._endController(c, 'timeout', false);
      }
    }, CONNECT_TIMEOUT_MS);
    if (!this.signaling.send({ type: 'connect', targetId: c.peerId, connId: c.connId })) {
      this._deliverViewer(c, { kind: 'connect-error', reason: 'server-offline' });
      this._endController(c, 'server-offline', false);
    }
  }

  /** 远程画面页重新加载（「重新连接」）→ 用新 connId 重新发起 */
  _restartController(c) {
    if (c.state !== 'ended') this._sendBye(c.connId, 'reconnect');
    this.sessions.delete(c.connId);
    c.connId = this.uuid();
    c.queue = [];
    c.listener = null;
    this.sessions.set(c.connId, c);
    if (!this.signaling.online) {
      c.state = 'ended';
      this._deliverViewer(c, { kind: 'connect-error', reason: 'server-offline' });
      this._changed();
      return;
    }
    this._startControllerConnect(c);
    this._changed();
  }

  _deliverViewer(c, data) {
    if (c.listener) {
      const cb = c.listener;
      const copy = clone(data);
      // 异步投递（桌面端是 IPC，本来就是异步的；也避免在 viewer 回调里重入）
      Promise.resolve().then(() => {
        if (c.listener === cb) cb(copy);
      });
    } else if (c.queue.length < MAX_QUEUE) {
      c.queue.push(data);
    }
  }

  _endController(c, reason, notify) {
    if (c.state === 'ended') return;
    c.state = 'ended';
    c.key = null;
    c.pakeKeys = null;
    clearTimeout(c.timer);
    if (notify) this._deliverViewer(c, { kind: 'bye', reason: reason || 'closed' });
    this.emit('ended', c, reason);
    this._changed();
  }

  _onConnectError(msg) {
    const c = this.sessions.get(msg.connId);
    if (!c || c.state === 'ended') return;
    const reason = strOr(msg.reason, 32, 'invalid');
    this._deliverViewer(c, { kind: 'connect-error', reason });
    this._endController(c, reason, false);
  }

  _onSignal(msg) {
    if (!isPlainObject(msg.data) || typeof msg.data.kind !== 'string') return;
    const c = this.sessions.get(msg.connId);
    if (!c) return;
    if (msg.from && msg.from !== c.peerId) return;
    this._onControllerSignal(c, msg.data);
  }

  _onBye(msg) {
    const reason = strOr(msg.reason, 64, 'peer-closed') || 'peer-closed';
    const c = this.sessions.get(msg.connId);
    if (c) this._endController(c, reason, true);
  }

  _onControllerSignal(c, data) {
    if (c.state === 'ended') return;
    const auth = this.auth;
    switch (data.kind) {
      case 'challenge': {
        if (typeof data.nonce !== 'string' || !/^[0-9a-f]{16,128}$/i.test(data.nonce)) return;
        if (c.state !== 'connecting' && c.state !== 'auth') return;
        clearTimeout(c.timer);
        c.nonce = data.nonce;
        c.ys = isPlainObject(data.ys) ? data.ys : null;
        c.pakeKeys = null;
        if (typeof data.hostName === 'string' && data.hostName) c.peerName = data.hostName.slice(0, 64);
        const pf = validPeerPlatform(data.hostPlatform);
        if (pf) c.peerPlatform = pf;
        if (c.state === 'connecting') c.state = 'auth';
        this._deliverViewer(c, { kind: 'challenge', nonce: data.nonce, hostName: c.peerName, hostPlatform: c.peerPlatform });
        this._changed();
        return;
      }
      case 'auth-result': {
        const out = { kind: 'auth-result', ok: data.ok === true };
        if (!out.ok) {
          out.reason = strOr(data.reason, 32, 'bad-code');
          if (Number.isFinite(data.remaining)) out.remaining = data.remaining;
          c.pakeKeys = null;
        } else {
          if (c.state !== 'auth') return;
          // 被控端必须证明自己也知道验证码（SPAKE2 确认值），否则可能是冒充的被控端
          const key = auth.viewerFinish(c.pakeKeys, data.via, data.confirm);
          c.pakeKeys = null;
          if (!key) {
            this.log('被控端确认值校验失败，可能遭到中间人攻击');
            this._sendBye(c.connId, 'insecure');
            this._endController(c, 'insecure', true);
            return;
          }
          c.key = key;
          c.state = 'active';
          c.startedAt = Date.now();
          this._changed();
        }
        this._deliverViewer(c, out);
        return;
      }
      case 'offer': {
        if (c.state !== 'active' || !c.key) return;
        if (c.peerFps) return; // 每个会话只认第一份 offer
        const r = auth.verifySignedSdp(c.key, 'offer', data.sdp, data.fmac);
        if (!r.ok) {
          this.log('offer 的 SDP / DTLS 指纹校验失败，可能遭到中间人攻击', r.reason);
          this._sendBye(c.connId, 'insecure');
          this._endController(c, 'insecure', true);
          return;
        }
        c.peerFps = r.fingerprints;
        this._deliverViewer(c, { kind: 'offer', sdp: r.sdp, fps: r.fingerprints });
        return;
      }
      default:
        // 其余消息（ice / hangup / toast 等）只在认证通过后转给 viewer
        if (c.state !== 'active') return;
        this._deliverViewer(c, data);
    }
  }

  // =================== viewer 接口（桌面端 viewer IPC 的等价物） ===================

  viewerGetSession(c) {
    return {
      connId: c.connId,
      peerId: c.peerId,
      peerName: c.peerName,
      peerPlatform: c.peerPlatform,
      iceServers: clone(this.signaling.iceServers || []),
      defaultQuality: this.store.get('defaultQuality') || 'balanced',
    };
  }

  /** viewer 订阅信令；之前排队的消息按顺序补发 */
  viewerSubscribe(c, cb) {
    c.listener = typeof cb === 'function' ? cb : null;
    const q = c.queue;
    c.queue = [];
    for (const d of q) this._deliverViewer(c, d);
    return () => {
      if (c.listener === cb) c.listener = null;
    };
  }

  /** 远程画面页（重新）加载：第一次正常接入，之后的加载 = 「重新连接」 */
  viewerLoaded(c) {
    c.loads++;
    c.listener = null;
    if (c.loads > 1) {
      // 重新加载时丢弃旧会话还没投递的消息
      c.queue = [];
      this._restartController(c);
    }
  }

  viewerSubmitCode(c, code) {
    if (c.state !== 'auth' || !c.nonce) return;
    const ctx = { nonce: c.nonce, hostId: c.peerId, viewerId: this.store.get('deviceId') || '' };
    const r = this.auth.viewerRespond(c.ys, String(code == null ? '' : code), ctx);
    c.nonce = null; // 每个 challenge 只提交一次，失败后被控端会发新的
    c.pakeKeys = r ? r.keys : null;
    this._sendSignal(c.connId, { kind: 'auth', xs: r ? r.msg.xs : {}, tags: r ? r.msg.tags : {} });
  }

  _validOutgoing(data) {
    if (!isPlainObject(data) || typeof data.kind !== 'string' || data.kind.length > 32) return false;
    if (RESERVED_KINDS.has(data.kind)) return false;
    if (!VIEWER_KINDS.has(data.kind)) return false;
    let size;
    try {
      size = byteLength(JSON.stringify(data));
    } catch (_) {
      return false;
    }
    return size <= MAX_SIGNAL_BYTES;
  }

  viewerSendSignal(c, data) {
    if (c.state === 'ended') return;
    data = clone(data);
    if (!this._validOutgoing(data)) return;
    if (data.kind === 'answer') {
      if (c.state !== 'active' || !c.key) return;
      // 自己的 answer 也过一遍严格检查：对方会检查，不合规的发出去也会被拒
      const r = this.auth.inspectSdp(this.auth.sdpText(data.sdp, 'answer'));
      const fmac = r.ok ? this.auth.fingerprintMac(c.key, 'answer', r.sdp) : null;
      if (!fmac) {
        this.log('本端 answer 的 SDP 不合规或缺少 DTLS 指纹，已中止', r.reason || '');
        this._sendBye(c.connId, 'insecure');
        this._endController(c, 'insecure', true);
        return;
      }
      data = { kind: 'answer', sdp: r.sdp, fmac };
    } else if (data.kind !== 'hangup' && c.state !== 'active') {
      return;
    }
    this._sendSignal(c.connId, data);
  }

  /**
   * 连接建立后 viewer 用 getStats 读出 DTLS 实际握手的远端证书，交给这里核对：
   * 必须是对方 offer 里经 fmac 认证过的指纹。不一致 → 以 insecure 结束。
   */
  verifyDtls(c, certs) {
    if (!c || c.state !== 'active' || !c.peerFps) return false;
    certs = clone(certs);
    if (this.auth.dtlsCertMatches(c.peerFps, certs)) {
      if (!c.dtlsOk) this.log('DTLS 远端证书核对通过');
      c.dtlsOk = true;
      return true;
    }
    this.log('DTLS 远端证书与认证过的指纹不一致，可能遭到中间人攻击');
    c.dtlsOk = false;
    this._sendBye(c.connId, 'insecure');
    this._endController(c, 'insecure', true);
    return false;
  }

  /** viewer 自己判定会话结束（ICE 失败、超时等）：通知对方并结束，页面保留以便「重新连接」 */
  viewerEnded(c, reason) {
    if (c.state === 'ended') return;
    this._sendBye(c.connId, reason || 'closed');
    this._endController(c, reason, false);
  }

  /** 关闭远程画面：发 bye、结束会话、从表里删除（界面收到 'closed' 后移除页面） */
  viewerClose(c, reason) {
    if (c.state !== 'ended') {
      this._sendBye(c.connId, reason || 'closed');
      this._endController(c, reason, false);
    }
    clearTimeout(c.timer);
    c.listener = null;
    c.queue = [];
    if (c.attached) {
      c.attached = false;
      this.sessions.delete(c.connId);
      this.emit('closed', c);
      this._changed();
    }
  }

  viewerRemember(c, dev) {
    if (!isPlainObject(dev) || dev.id !== c.peerId) return;
    this.store.upsertDevice({
      id: dev.id,
      name: strOr(dev.name, 64) || c.peerName,
      platform: validPeerPlatform(dev.platform) || c.peerPlatform,
    });
    this.emit('devices');
  }
}

module.exports = { Controller, RESERVED_KINDS, VIEWER_KINDS, MAX_SIGNAL_BYTES };
