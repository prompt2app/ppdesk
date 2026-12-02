// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：远程画面页的「preload」。
// 桌面端 viewer 窗口由 viewer-preload.js 经 contextBridge 暴露 window.ppdesk（背后是主进程）；
// 手机上本页面在外层页面（www/index.html，扮演主进程）的 iframe 里，这里向外层要同样的接口。
// 必须在 rtc-common.js / viewer.js 之前加载（构建脚本插入 viewer.html 时保证了顺序）。
(function () {
  'use strict';
  var host = null;
  try {
    host = window.parent && window.parent !== window ? window.parent.PPMobileHost : null;
  } catch (e) {
    host = null;
  }
  var api = host && typeof host.attachViewer === 'function' ? host.attachViewer(window) : null;
  // 拿不到（直接打开了本页面）时不设 window.ppdesk：viewer.js 会显示「会话已结束」
  if (api) window.ppdesk = api;
})();
