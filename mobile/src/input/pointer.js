// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：本地指针与画面里对方指针怎么共存（纯逻辑；单元测试见 test/pointer.test.js）。
//
// 桌面端的做法（viewer.js，含 3f94d67）：默认只显示画面里对方的指针（一个指针，形状天然正确）；
// 对方自己动指针时另画一个带蓝光晕的箭头，对方指针静止就不另画（画面里那个就够了）。
// 手机触控板模式下手指不在指针上，必须有个本地指针告诉用户「指针现在在哪」，又不能一直和画面里的指针叠成两个：
//   - 画面里带指针（cur-caps inFrame 不为 false，Electron 抓屏总是带）：本地只在**用户正在推指针**时（滑动中、
//     按住拖动中，以及停下后 LINGER_MS 内）画一个空心圆环标出目标位置——画面里的指针稍后会追到圆环里；
//     停下后圆环淡出，只剩画面里那一个指针。对方自己移动指针时（viewer 画蓝光晕箭头）本地圆环不画。
//   - 画面里没有指针（inFrame:false）：本地一直画箭头，形状跟随对方（cur.s），它就是唯一的指针。
//   - 直接点按模式：手指就是指针，不画本地指针。
// 本地指针的位置：对方自己（或对方程序）移动了指针、且本地最近没在推指针时，跟到对方指针的位置，
// 之后触控板的相对移动从那里继续（否则一推指针会从旧位置跳过去）。
'use strict';

const LINGER_MS = 700;
const OWN_MS = 500; // 本地刚推过指针（这么多毫秒内）时对方指针的变化是我们自己造成的
const TOLERANCE = 0.003; // 与桌面端 CURSOR_TOLERANCE 一致

/**
 * @returns {{show: boolean, style: 'ring'|'arrow', shape: string|null}}
 */
function pointerLook(s) {
  if (s.mode !== 'touchpad' || s.phase !== 'streaming') return { show: false, style: 'ring', shape: null };
  if (s.curInFrame === false) return { show: true, style: 'arrow', shape: s.remoteShape || null };
  if (s.remoteCursorShown) return { show: false, style: 'ring', shape: null };
  const active = s.held || (s.lastLocalMove > 0 && s.now - s.lastLocalMove < LINGER_MS);
  return { show: !!active, style: 'ring', shape: null };
}

/** 对方指针是否「对方自己动的」、本地指针应跟过去 */
function shouldSync(s) {
  const c = s.remoteCur;
  if (!c || s.held) return false;
  const p = s.pointer;
  if (p && Math.abs(c.x - p.x) <= TOLERANCE && Math.abs(c.y - p.y) <= TOLERANCE) return false;
  return !(s.lastLocalMove > 0 && s.now - s.lastLocalMove < OWN_MS);
}

/** 下次需要重新计算外观的时刻（圆环淡出），不需要返回 null */
function nextLookChange(s) {
  if (s.mode !== 'touchpad' || s.held || !(s.lastLocalMove > 0)) return null;
  const t = s.lastLocalMove + LINGER_MS;
  return t > s.now ? t : null;
}

module.exports = { pointerLook, shouldSync, nextLookChange, LINGER_MS, OWN_MS, TOLERANCE };
