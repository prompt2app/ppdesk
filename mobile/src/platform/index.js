// SPDX-License-Identifier: AGPL-3.0-only
// PP远程 手机端：平台相关能力集中在这里（剪贴板、返回键、前后台、常亮、沉浸式、转屏、键盘高度）。
// 这一版只做安卓；以后加 iOS 时只需在这里补 iOS 分支（Capacitor 官方插件本身支持 iOS，
// 常亮用的本地插件 PPDeskNative 要在 iOS 工程里实现同名方法）。在桌面浏览器里（开发 / e2e）全部降级为网页实现。
import { Capacitor, registerPlugin, SystemBars } from '@capacitor/core';
import { App } from '@capacitor/app';
import { Clipboard } from '@capacitor/clipboard';
import { Keyboard } from '@capacitor/keyboard';
import { ScreenOrientation } from '@capacitor/screen-orientation';

// android/app/src/main/java/dev/prompt2app/ppdesk/mobile/PPDeskNativePlugin.java
const PPDeskNative = registerPlugin('PPDeskNative');
const HOME_BG = '#f5f5f7'; // 与 app.css 的 --bg 一致

export function createPlatform() {
  const native = Capacitor.isNativePlatform();
  const name = native ? Capacitor.getPlatform() : 'web';
  const safe = (p) => Promise.resolve().then(() => p).catch((e) => {
    console.warn('[platform]', e && e.message ? e.message : e);
    return null;
  });

  return {
    name, // 'android' | 'ios' | 'web'
    native,

    async readClipboard() {
      if (native) {
        const r = await safe(Clipboard.read());
        return r && typeof r.value === 'string' && (!r.type || /text/.test(r.type)) ? r.value : '';
      }
      try {
        return await navigator.clipboard.readText();
      } catch (_) {
        return '';
      }
    },
    async writeClipboard(text) {
      if (native) {
        await safe(Clipboard.write({ string: String(text) }));
        return;
      }
      try {
        await navigator.clipboard.writeText(String(text));
      } catch (_) {
        /* 浏览器没权限时忽略 */
      }
    },

    /** 返回键（安卓）。cb 返回 true 表示已处理 */
    onBack(cb) {
      if (!native) return;
      App.addListener('backButton', () => {
        let handled = false;
        try {
          handled = cb();
        } catch (e) {
          console.error('[platform] 返回键处理出错', e && e.stack ? e.stack : e);
          handled = true;
        }
        if (!handled) App.minimizeApp().catch(() => App.exitApp());
      });
    },
    onPause(cb) {
      if (native) App.addListener('pause', cb);
      document.addEventListener('visibilitychange', () => { if (document.hidden) cb(); });
    },
    onResume(cb) {
      if (native) App.addListener('resume', cb);
      document.addEventListener('visibilitychange', () => { if (!document.hidden) cb(); });
    },

    /** 远控进行中保持亮屏 */
    keepAwake(on) {
      if (native) return safe(PPDeskNative.setKeepAwake({ on: !!on }));
      return Promise.resolve();
    },
    /** 安卓 17 起与局域网电脑直连要「本地网络」权限；只在第一次连接前问一次，拒绝也照常连接 */
    async ensureLocalNetwork() {
      if (!native) return true;
      const r = await safe(PPDeskNative.requestLocalNetwork());
      return !r || r.granted !== false;
    },
    /**
     * 远程画面全屏：隐藏状态栏 / 导航栏；左右边缘不触发系统返回手势、系统栏只临时滑出（PPDeskNative.setRemoteMode）。
     * 以后做 iOS：iOS 没有边缘返回手势冲突（WKWebView 默认不开），只需隐藏状态栏。
     */
    immersive(on) {
      if (!native) return Promise.resolve();
      safe(PPDeskNative.setWindowColor({ color: on ? '#000000' : HOME_BG }));
      return safe(on ? SystemBars.hide() : SystemBars.show()).then(() => safe(PPDeskNative.setRemoteMode({ on: !!on })));
    },
    /** 启动时：系统栏区域的底色与主界面背景一致 */
    initWindow() {
      if (native) safe(PPDeskNative.setWindowColor({ color: HOME_BG }));
    },
    /** 'auto' | 'landscape' | 'portrait' */
    orientation(mode) {
      if (!native) return Promise.resolve();
      if (mode === 'landscape' || mode === 'portrait') return safe(ScreenOrientation.lock({ orientation: mode }));
      return safe(ScreenOrientation.unlock());
    },
    hideKeyboard() {
      if (native) return safe(Keyboard.hide());
      return Promise.resolve();
    },
    onKeyboard(cb) {
      if (!native) return;
      Keyboard.addListener('keyboardWillShow', (info) => cb(true, info && info.keyboardHeight));
      Keyboard.addListener('keyboardDidHide', () => cb(false, 0));
    },
    async appVersion() {
      if (!native) return '';
      const r = await safe(App.getInfo());
      return r ? r.version : '';
    },
    openUrl(url) {
      if (!/^https:\/\//.test(url)) return;
      window.open(url, '_blank');
    },
  };
}
