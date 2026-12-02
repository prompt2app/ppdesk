<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# PP远程 手机端（控制端）

用手机远程控制电脑。基于 Capacitor，这一版只做安卓（`android/`），以后加 iOS 只需 `npx cap add ios` 并补 `src/platform/` 与本地插件。
手机只做控制端，不做被控端。

## 结构

| 位置 | 作用 |
| --- | --- |
| `www/index.html`（`src/app/`） | 主界面 +「主进程」：桌面端 `src/main/auth.js`、`signaling.js` 原样打包（`crypto` / `Buffer` 换成 `@noble/hashes` / `buffer` 垫片），加上 `src/core/controller.js`（桌面端 session-manager 控制端部分的移植）。验证码、会话密钥只在这一层的内存里。 |
| `www/viewer/viewer.html` | 桌面端控制端页面（`viewer.html` / `viewer.js` / `rtc-common.js`）构建时原样拷贝，放在 iframe 里；`bridge.js` 提供与桌面端 viewer-preload 相同的 `window.ppdesk`。 |
| `src/viewer/mobile-viewer.*` | 手机外壳：触控（触控板 / 直接点按）、本地指针、捏合缩放、软键盘与输入法、快捷键栏、工具菜单、多语言。输入经 `viewer.js` 的可插拔点 `EDViewer.input` 发出，与桌面端鼠标键盘走同一套发送规则。 |
| `src/input/` | 纯逻辑：手势识别、触控 → 远端事件、本地指针、按键 / 文字 → 按键事件（有单元测试） |
| `src/platform/` | 平台相关（剪贴板、返回键、亮屏、沉浸式、转屏、本地网络权限），网页里自动降级 |
| `android/` | Capacitor 安卓工程；本地插件 `PPDeskNativePlugin.java` |

共享代码只在构建时引用，不复制进仓库：桌面端改了 viewer / auth / signaling，重新 `npm run build` 就跟着变；
viewer.html 结构变了导致插入点找不到时构建直接失败。

## 常用命令

```bash
npm ci
npm test                 # 单元测试（含与桌面端 auth 互通、中间人构造）
npm run build            # 生成 www/（含三语缺失检查）
npm run android:debug    # 正式配置的调试版 APK：android/app/build/outputs/apk/debug/
npm run android:dev      # 本地联调 APK：允许 ws://（模拟器用 ws://10.0.2.2:端口），可 chrome://inspect
PPDESK_DEV_SERVER=ws://10.0.2.2:8879 npm run android:dev  # 同上，并把新装 App 的默认信令服务器设成本机测试服务器（不会先注册到正式服务器）
npm run e2e              # 端到端：本地信令 + 桌面端假屏幕被控端 + 无界面 Chromium 模拟手机（需先在仓库根目录 npm ci）
npm run test:security    # 400+ 种 SDP 篡改构造，验证手机端打包的 auth.js 同样拒绝中间人
node test/android/run.mjs  # 模拟器 / 真机验收（先 npm run android:dev，adb 只连一台设备）
node scripts/icons.mjs   # 由桌面端 logo 重新生成安卓图标与启动画面
```

构建 APK 需要 JDK 21+ 与 Android SDK（compileSdk 37）。
