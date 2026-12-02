// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：触控手势识别（纯逻辑，不碰 DOM；单元测试见 test/gestures.test.js）。
//
// 输入：feed(type, t, touches) —— type 为 'start' | 'move' | 'end' | 'cancel'，t 为毫秒时间戳，
//       touches 为事件之后屏幕上**仍按着**的全部手指 [{id, x, y}]（舞台内 CSS 像素）；
//       长按靠定时器：界面层在 nextDeadline() 时调 tick(t)。
// 输出：与触控模式无关的手势动作数组（由 touch-driver.js 换成远端鼠标事件 / 本地缩放）：
//   {a:'tap', x, y, n}                         单指轻点（n = 连击次数 1..3）
//   {a:'longpress', x, y}                      单指按住不动超过 longPressMs
//   {a:'drag-start', x, y, x0, y0}             单指开始滑动（x0/y0 为按下位置）
//   {a:'drag-move', x, y, dx, dy, dt}          单指滑动（相对上次的位移）
//   {a:'drag-end', x, y}
//   {a:'hold-move', x, y, dx, dy, dt} / {a:'hold-end', x, y}   长按之后的滑动 / 抬起
//   {a:'two-tap', x, y}                        双指轻点（x/y 为两指中点）
//   {a:'scroll-start', x, y} / {a:'scroll', x, y, dx, dy} / {a:'scroll-end'}   双指同向滑动
//   {a:'pinch', scale, cx, cy, dx, dy} / {a:'pinch-end'}                        双指捏合（scale 为相对上次的倍数）
//   {a:'pan', dx, dy}                          三指滑动（平移画面）
//   {a:'three-tap'}                            三指轻点
//   {a:'cancel'}                               系统取消了触摸（来电、手势导航等）：界面应抬起所有按着的键
'use strict';

const DEFAULTS = {
  slop: 10, // 移动超过这么多像素才算滑动
  longPressMs: 450,
  tapMaxMs: 450, // 轻点最长按住时间（超过就是长按，由 tick 触发）
  multiTapMs: 350, // 两次轻点间隔在这之内算双击
  multiTapSlop: 36, // 双击两次位置相差不超过这么多像素
  multiTapMaxMs: 320, // 双指/三指轻点最长时长
  pinchSlop: 18, // 两指距离变化超过这么多像素算捏合
};

function centroid(list) {
  let x = 0;
  let y = 0;
  for (const p of list) {
    x += p.x;
    y += p.y;
  }
  return { x: x / list.length, y: y / list.length };
}

function dist(a, b) {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

function createRecognizer(options) {
  const o = Object.assign({}, DEFAULTS, options || {});
  let st = 'idle';
  let g = null; // 当前手势的数据
  let lastTap = null; // {t, x, y, n} 上一次单指轻点（判断双击）

  function reset() {
    st = 'idle';
    g = null;
  }

  function pts(touches) {
    return (touches || []).map((p) => ({ id: p.id, x: p.x, y: p.y }));
  }

  function find(list, id) {
    for (const p of list) if (p.id === id) return p;
    return null;
  }

  function beginMulti(t, list) {
    const c = centroid(list.slice(0, 2));
    st = 'multi';
    g = {
      t0: g && g.t0 != null ? Math.min(g.t0, t) : t,
      max: list.length,
      start: list.slice(0, 2),
      ids: list.slice(0, 2).map((p) => p.id),
      c0: c,
      c: c,
      d0: list.length >= 2 ? dist(list[0], list[1]) : 0,
      d: list.length >= 2 ? dist(list[0], list[1]) : 0,
      moved: false,
    };
  }

  function feed(type, t, touches) {
    const list = pts(touches);
    const out = [];
    if (type === 'cancel') {
      if (st !== 'idle') out.push({ a: 'cancel' });
      reset();
      lastTap = null;
      return out;
    }
    switch (st) {
      case 'idle':
        if (type === 'start' && list.length === 1) {
          st = 'one';
          g = { t0: t, id: list[0].id, x0: list[0].x, y0: list[0].y, x: list[0].x, y: list[0].y, tl: t };
        } else if (type === 'start' && list.length >= 2) {
          beginMulti(t, list);
        }
        return out;

      case 'one': {
        // 单指按下、还没滑动也没到长按
        if (type === 'start' && list.length >= 2) {
          beginMulti(t, list);
          return out;
        }
        const p = find(list, g.id);
        if (type === 'move' && p) {
          if (Math.hypot(p.x - g.x0, p.y - g.y0) > o.slop) {
            st = 'drag';
            out.push({ a: 'drag-start', x: p.x, y: p.y, x0: g.x0, y0: g.y0 });
            out.push({ a: 'drag-move', x: p.x, y: p.y, dx: p.x - g.x, dy: p.y - g.y, dt: Math.max(1, t - g.tl) });
            g.x = p.x;
            g.y = p.y;
            g.tl = t;
          }
          return out;
        }
        if (type === 'end' && !p) {
          if (t - g.t0 <= o.tapMaxMs) {
            let n = 1;
            if (lastTap && t - lastTap.t <= o.multiTapMs + o.tapMaxMs && g.t0 - lastTap.t <= o.multiTapMs &&
              Math.hypot(g.x0 - lastTap.x, g.y0 - lastTap.y) <= o.multiTapSlop) {
              n = Math.min(3, lastTap.n + 1);
            }
            lastTap = { t, x: g.x0, y: g.y0, n };
            out.push({ a: 'tap', x: g.x0, y: g.y0, n });
          }
          reset();
        }
        return out;
      }

      case 'drag':
      case 'hold': {
        const p = find(list, g.id);
        const pre = st === 'drag' ? 'drag' : 'hold';
        if (type === 'start' && st === 'drag' && list.length >= 2) {
          // 滑动指针时又落下一指：结束滑动，改为双指手势
          out.push({ a: 'drag-end', x: g.x, y: g.y });
          beginMulti(t, list);
          return out;
        }
        if (type === 'move' && p) {
          if (p.x !== g.x || p.y !== g.y) {
            out.push({ a: pre + '-move', x: p.x, y: p.y, dx: p.x - g.x, dy: p.y - g.y, dt: Math.max(1, t - g.tl) });
            g.x = p.x;
            g.y = p.y;
            g.tl = t;
          }
          return out;
        }
        if (type === 'end' && !p) {
          out.push({ a: pre + '-end', x: g.x, y: g.y });
          lastTap = null;
          if (list.length) st = 'ignore';
          else reset();
        }
        return out;
      }

      case 'multi': {
        // 两 / 三指：还没决定是轻点、滚动还是捏合
        if (type === 'start') {
          g.max = Math.max(g.max, list.length);
          if (list.length >= 2 && g.start.length < 2) {
            g.start = list.slice(0, 2);
            g.ids = g.start.map((p) => p.id);
            g.c0 = g.c = centroid(g.start);
            g.d0 = g.d = dist(g.start[0], g.start[1]);
          }
          if (list.length >= 3) {
            g.c3 = centroid(list);
          }
          return out;
        }
        if (type === 'move') {
          if (list.length >= 3) {
            const c = centroid(list);
            if (g.c3 && Math.hypot(c.x - g.c3.x, c.y - g.c3.y) > o.slop) {
              st = 'pan';
              g.c = c;
              g.moved = true;
            }
            return out;
          }
          const a = find(list, g.ids[0]);
          const b = find(list, g.ids[1]);
          if (!a || !b) return out;
          const c = centroid([a, b]);
          const d = dist(a, b);
          if (Math.abs(d - g.d0) > o.pinchSlop) {
            st = 'pinch';
            g.moved = true;
            out.push({ a: 'pinch', scale: g.d > 0 ? d / g.d : 1, cx: c.x, cy: c.y, dx: c.x - g.c.x, dy: c.y - g.c.y });
            g.c = c;
            g.d = d;
          } else if (Math.hypot(c.x - g.c0.x, c.y - g.c0.y) > o.slop) {
            st = 'scroll';
            g.moved = true;
            out.push({ a: 'scroll-start', x: g.c0.x, y: g.c0.y });
            out.push({ a: 'scroll', x: c.x, y: c.y, dx: c.x - g.c.x, dy: c.y - g.c.y });
            g.c = c;
            g.d = d;
          }
          return out;
        }
        if (type === 'end') {
          if (!list.length) {
            if (!g.moved && t - g.t0 <= o.multiTapMaxMs) {
              if (g.max >= 3) out.push({ a: 'three-tap' });
              else out.push({ a: 'two-tap', x: g.c0.x, y: g.c0.y });
            }
            lastTap = null;
            reset();
          }
          // 还有手指按着：等全部抬起再判断是不是轻点
        }
        return out;
      }

      case 'scroll':
      case 'pinch': {
        const a = find(list, g.ids[0]);
        const b = find(list, g.ids[1]);
        if (type === 'move' && a && b) {
          const c = centroid([a, b]);
          const d = dist(a, b);
          if (st === 'scroll') {
            if (c.x !== g.c.x || c.y !== g.c.y) out.push({ a: 'scroll', x: c.x, y: c.y, dx: c.x - g.c.x, dy: c.y - g.c.y });
          } else {
            out.push({ a: 'pinch', scale: g.d > 0 ? d / g.d : 1, cx: c.x, cy: c.y, dx: c.x - g.c.x, dy: c.y - g.c.y });
          }
          g.c = c;
          g.d = d;
          return out;
        }
        if (type === 'end' && (!a || !b)) {
          out.push({ a: st + '-end' });
          lastTap = null;
          if (list.length) st = 'ignore';
          else reset();
        }
        return out;
      }

      case 'pan': {
        if (type === 'move' && list.length >= 3) {
          const c = centroid(list);
          out.push({ a: 'pan', dx: c.x - g.c.x, dy: c.y - g.c.y });
          g.c = c;
          return out;
        }
        if (type === 'end' || type === 'start') {
          if (list.length < 3) st = list.length ? 'ignore' : 'idle';
          if (!list.length) reset();
          else if (list.length >= 3) g.c = centroid(list);
        }
        return out;
      }

      case 'ignore':
        // 一个手势结束后还有手指没抬起：全部抬起前不再识别，免得残留的手指误触发移动 / 点击
        if (!list.length) reset();
        return out;

      default:
        reset();
        return out;
    }
  }

  /** 定时检查长按；返回动作数组 */
  function tick(t) {
    if (st === 'one' && t - g.t0 >= o.longPressMs) {
      st = 'hold';
      lastTap = null;
      return [{ a: 'longpress', x: g.x, y: g.y }];
    }
    return [];
  }

  /** 下一次需要调 tick 的时间（毫秒时间戳），不需要返回 null */
  function nextDeadline() {
    return st === 'one' ? g.t0 + o.longPressMs : null;
  }

  return { feed, tick, nextDeadline, state: () => st, options: o };
}

module.exports = { createRecognizer, DEFAULTS };
