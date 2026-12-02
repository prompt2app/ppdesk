// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：手势动作 → 远端鼠标事件 + 本地画面缩放（纯逻辑；单元测试见 test/touch-driver.test.js）。
//
// 输出的远端事件就是桌面端 viewer 鼠标处理函数发给被控端的格式（经 viewer.js 的 EDViewer.input 发出，
// 由 viewer.js 统一加序号 q / fromPlatform、选通道）：
//   {t:'mm', x, y}     指针移动（0..1）；按下 / 抬起 / 滚动前总是先给出当前位置（viewer 会经 ctrl 可靠发出）
//   {t:'md', b, n}     按下（b: 0 左 1 中 2 右；n 连击次数）
//   {t:'mu', b}        抬起
//   {t:'wh', dx, dy}   滚轮（像素，正 dy = 向下滚，与浏览器 wheel 的 deltaY 同向）
//
// 两种触控模式：
//   touchpad（触控板，默认）：单指滑动移动指针（相对移动，带加速）、单击 = 左键、双击 = 双击、双指单击 = 右键、
//     双指上下 / 左右滑 = 滚轮、长按后拖动 = 按住左键拖动；指针位置由本地维护，画面放大时视图跟着指针走。
//   direct（直接点按）：点哪就是点哪；单指拖动 = 按住左键拖动；长按 = 右键；双指单击 = 右键；双指滑 = 滚轮。
//     画面放大时双指拖动先平移画面：一次拖动开始时画面还能往手指方向移动就整次都是平移，已经到边了才是滚轮
//     （小米 / OPPO / vivo / 华为等默认「三指下滑截屏」，三指平移在这些手机上用不了，直接点按模式又没有指针带着画面走）。
// 两种模式通用：双指捏合 = 缩放画面（同时可平移），三指滑动 = 平移画面，三指单击 = 显示 / 隐藏工具栏。
'use strict';

const V = require('./view.js');

const SCROLL_GAIN = 2; // 手指移动 1 像素 → 滚轮 2 像素
const POINTER_GAIN = 1.25; // 触控板基础灵敏度（相对屏幕上画面宽度）
const POINTER_ACCEL = 0.9; // 速度加成：手指越快指针走得越远
const POINTER_MAX_GAIN = 4;

function clamp01(v) {
  return Math.min(1, Math.max(0, v));
}

/** 触控板加速：速度 v（像素/毫秒）→ 倍数 */
function pointerGain(dx, dy, dt) {
  const v = Math.hypot(dx, dy) / Math.max(1, dt || 16);
  return Math.min(POINTER_MAX_GAIN, POINTER_GAIN * (1 + POINTER_ACCEL * v));
}

/**
 * @param {object} opts
 *   mode: 'touchpad' | 'direct'
 *   geom(): { W, H, vw, vh }   舞台尺寸（CSS 像素）与远端画面分辨率；画面还没出来时 vw/vh 为 0
 */
function createTouchDriver(opts) {
  let mode = opts.mode === 'direct' ? 'direct' : 'touchpad';
  const geom = opts.geom;
  let view = { s: 1, tx: 0, ty: 0 };
  let pointer = { x: 0.5, y: 0.5 }; // 远端坐标（0..1）
  let held = null; // 当前按着的鼠标键（0 / 2），只会有一个
  let scrolling = false;
  let scrollKind = null; // 本次双指拖动：'wheel' 滚轮 | 'pan' 平移画面 | null 还没定（直接点按 + 已放大时由第一次移动决定）
  let scrollFrom = null; // 双指拖动开始的位置（舞台像素）
  let lastLocalMove = 0; // 本地最后一次移动指针的时刻（与对方光标同步用）
  let ignoreUntilUp = false;

  function g() {
    const x = geom();
    return x && x.W > 0 && x.H > 0 ? x : null;
  }

  function at(x, y) {
    return { t: 'mm', x: clamp01(x), y: clamp01(y) };
  }

  /** 屏幕点 → 远端坐标；不在画面内容上（黑边）返回 null */
  function remoteAt(sx, sy, allowOutside) {
    const k = g();
    if (!k || !k.vw || !k.vh) return null;
    const r = V.toRemote(view, k.W, k.H, k.vw, k.vh, sx, sy);
    if (!r) return null;
    if (!r.inside && !allowOutside) return null;
    return { x: clamp01(r.x), y: clamp01(r.y) };
  }

  function setPointer(p, now) {
    pointer = { x: clamp01(p.x), y: clamp01(p.y) };
    lastLocalMove = now == null ? Date.now() : now;
  }

  function followPointer() {
    const k = g();
    if (!k || !k.vw || !k.vh) return false;
    const nv = V.follow(view, pointer.x, pointer.y, k.W, k.H, k.vw, k.vh);
    if (nv === view) return false;
    view = nv;
    return true;
  }

  function release(out) {
    if (held !== null) {
      out.push(at(pointer.x, pointer.y), { t: 'mu', b: held });
      held = null;
    }
  }

  /** 直接点按：滚轮作用在指针所在的窗口，先把指针移到两指按下时的中点 */
  function wheelPointer(out, now) {
    if (mode !== 'direct' || !scrollFrom) return;
    const p = remoteAt(scrollFrom.x, scrollFrom.y);
    if (!p) return;
    setPointer(p, now);
    out.events.push(at(p.x, p.y));
    out.pointer = true;
  }

  /** 触控板：相对移动指针 */
  function moveRelative(a, now) {
    const k = g();
    if (!k || !k.vw || !k.vh) return null;
    const c = V.contentRect(view, k.W, k.H, k.vw, k.vh);
    const gain = pointerGain(a.dx, a.dy, a.dt);
    setPointer({ x: pointer.x + (a.dx * gain) / c.width, y: pointer.y + (a.dy * gain) / c.height }, now);
    return at(pointer.x, pointer.y);
  }

  /**
   * 处理一个手势动作。返回 { events: [...远端事件], view: 视图是否变了, pointer: 指针是否变了, ui?: 'toggle-toolbar' }
   */
  function handle(a, now) {
    const out = { events: [], view: false, pointer: false };
    const ev = out.events;
    const k = g();
    switch (a.a) {
      case 'cancel':
        release(ev);
        scrolling = false;
        ignoreUntilUp = false;
        return out;

      case 'pinch': {
        if (!k || !k.vw) return out;
        const s2 = view.s * (a.scale || 1);
        let nv = V.zoomAt(view, s2, a.cx, a.cy, k.W, k.H, k.vw, k.vh);
        nv = V.panBy(nv, a.dx || 0, a.dy || 0, k.W, k.H, k.vw, k.vh);
        out.view = nv.s !== view.s || nv.tx !== view.tx || nv.ty !== view.ty;
        view = nv;
        return out;
      }
      case 'pan': {
        if (!k || !k.vw) return out;
        const nv = V.panBy(view, a.dx, a.dy, k.W, k.H, k.vw, k.vh);
        out.view = nv.tx !== view.tx || nv.ty !== view.ty;
        view = nv;
        return out;
      }
      case 'pinch-end':
        return out;
      case 'three-tap':
        out.ui = 'toggle-toolbar';
        return out;

      case 'scroll-start':
        scrolling = true;
        scrollFrom = { x: a.x, y: a.y };
        scrollKind = mode === 'direct' && view.s > 1.0001 ? null : 'wheel';
        if (scrollKind === 'wheel') wheelPointer(out, now);
        return out;
      case 'scroll': {
        if (!scrolling) return out;
        if (scrollKind === null) {
          // 直接点按 + 已放大：画面还能顺着手指主方向移动 → 这次拖动是平移；已经到边 → 滚轮
          const nv = k && k.vw ? V.panBy(view, a.dx, a.dy, k.W, k.H, k.vw, k.vh) : view;
          const vertical = Math.abs(a.dy) >= Math.abs(a.dx);
          const moves = vertical ? nv.ty !== view.ty : nv.tx !== view.tx;
          scrollKind = moves ? 'pan' : 'wheel';
          if (scrollKind === 'wheel') wheelPointer(out, now);
        }
        if (scrollKind === 'pan') {
          if (!k || !k.vw) return out;
          const nv = V.panBy(view, a.dx, a.dy, k.W, k.H, k.vw, k.vh);
          out.view = nv.tx !== view.tx || nv.ty !== view.ty;
          view = nv;
          return out;
        }
        // 手指往上推（dy < 0）= 内容往上走 = 向下滚（与手机上滑动网页一致）
        ev.push({ t: 'wh', dx: -a.dx * SCROLL_GAIN, dy: -a.dy * SCROLL_GAIN });
        return out;
      }
      case 'scroll-end':
        scrolling = false;
        scrollKind = null;
        scrollFrom = null;
        return out;

      case 'two-tap': {
        let p = pointer;
        if (mode === 'direct') {
          p = remoteAt(a.x, a.y);
          if (!p) return out;
          setPointer(p, now);
          out.pointer = true;
        }
        ev.push(at(p.x, p.y), { t: 'md', b: 2, n: 1 }, at(p.x, p.y), { t: 'mu', b: 2 });
        return out;
      }

      case 'tap': {
        let p = pointer;
        if (mode === 'direct') {
          p = remoteAt(a.x, a.y);
          if (!p) return out;
          setPointer(p, now);
          out.pointer = true;
        }
        ev.push(at(p.x, p.y), { t: 'md', b: 0, n: Math.max(1, Math.min(3, a.n || 1)) }, at(p.x, p.y), { t: 'mu', b: 0 });
        return out;
      }

      case 'longpress':
        if (mode === 'direct') {
          // 直接点按：长按 = 右键（菜单），之后这次触摸不再产生事件
          const p = remoteAt(a.x, a.y);
          ignoreUntilUp = true;
          if (!p) return out;
          setPointer(p, now);
          out.pointer = true;
          ev.push(at(p.x, p.y), { t: 'md', b: 2, n: 1 }, at(p.x, p.y), { t: 'mu', b: 2 });
          return out;
        }
        // 触控板：长按 = 按住左键，之后滑动就是拖动
        held = 0;
        ev.push(at(pointer.x, pointer.y), { t: 'md', b: 0, n: 1 });
        out.held = true;
        return out;

      case 'hold-move':
        if (mode === 'direct' || ignoreUntilUp) return out;
        {
          const m = moveRelative(a, now);
          if (m) {
            ev.push(m);
            out.pointer = true;
            out.view = followPointer();
          }
        }
        return out;
      case 'hold-end':
        ignoreUntilUp = false;
        release(ev);
        return out;

      case 'drag-start':
        if (mode === 'direct') {
          // 直接点按：从按下的位置开始按住左键拖动
          const p = remoteAt(a.x0, a.y0);
          if (!p) {
            ignoreUntilUp = true;
            return out;
          }
          setPointer(p, now);
          held = 0;
          out.pointer = true;
          ev.push(at(p.x, p.y), { t: 'md', b: 0, n: 1 });
        }
        return out;
      case 'drag-move':
        if (ignoreUntilUp) return out;
        if (mode === 'direct') {
          const p = remoteAt(a.x, a.y, true);
          if (!p) return out;
          setPointer(p, now);
          out.pointer = true;
          ev.push(at(p.x, p.y));
          return out;
        }
        {
          const m = moveRelative(a, now);
          if (m) {
            ev.push(m);
            out.pointer = true;
            out.view = followPointer();
          }
        }
        return out;
      case 'drag-end':
        if (ignoreUntilUp) {
          ignoreUntilUp = false;
          return out;
        }
        if (mode === 'direct') release(ev);
        return out;

      default:
        return out;
    }
  }

  return {
    handle,
    getView: () => view,
    setView(v) {
      const k = g();
      view = k && k.vw ? V.clampView(v, k.W, k.H, k.vw, k.vh) : { s: 1, tx: 0, ty: 0 };
    },
    resetView() {
      view = { s: 1, tx: 0, ty: 0 };
    },
    /** 舞台尺寸 / 画面分辨率变了（转屏、对方切换分辨率）：重新限制视图 */
    relayout() {
      const k = g();
      if (k && k.vw) view = V.clampView(view, k.W, k.H, k.vw, k.vh);
    },
    getPointer: () => pointer,
    /** 对方自己（或对方程序）移动了指针：触控板模式下本地指针跟过去，之后从那里继续相对移动 */
    syncPointer(p) {
      if (held !== null || !p) return false;
      pointer = { x: clamp01(p.x), y: clamp01(p.y) };
      return true;
    },
    lastLocalMove: () => lastLocalMove,
    isHeld: () => held !== null,
    /** 抬起按着的键（失焦、切到后台、断开前调用） */
    releaseAll() {
      const ev = [];
      release(ev);
      return ev;
    },
    /** 当前双指拖动是滚轮还是平移画面（测试用） */
    scrollKind: () => scrollKind,
    getMode: () => mode,
    setMode(m) {
      mode = m === 'direct' ? 'direct' : 'touchpad';
    },
  };
}

module.exports = { createTouchDriver, pointerGain, SCROLL_GAIN };
