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

共享代码只在构建时引用，不复制进仓库：桌面端改了 viewer / auth / signaling，重新 `npm run build` 就跟着变。
构建时会核对（任何一项不满足都直接失败，免得手机上悄悄失效）：
- viewer.html 的插入点，以及手机外壳依赖的选择器 / 可插拔点（`scripts/build.mjs` 的 `VIEWER_CONTRACT`，外加 `mobile-viewer.js` 用到的每个共享页面元素 id）；
- 手机上能看到的共享页面中文（连接 / 验证 / 断开面板、断开原因、组合键菜单）都有英 / 日译文（`scripts/check-i18n.mjs`）。

`viewer.js`、`rtc-common.js` 打包时按 chrome100 语法降级；系统 WebView 低于 100 时 App 显示 `error.html`（提示更新 Android System WebView），
见 `capacitor.config.json` 的 `android.minWebViewVersion` / `server.errorPath`。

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
# 验收签名正式包（连正式服务器；页面状态靠 WebView 调试接口读，只有 userdebug 系统的模拟器对正式包也开着）
PPDESK_ANDROID_APK=android/app/build/outputs/apk/release/app-release.apk PPDESK_ANDROID_SERVER=wss://desk.prompt2app.dev node test/android/run.mjs
npm run android:release  # 正式包：先做正式同步，再出签名的 AAB 与 APK（需要签名配置，见下文）
node scripts/icons.mjs   # 由桌面端 logo 重新生成安卓图标与启动画面
```

构建 APK 需要 JDK 21+ 与 Android SDK（compileSdk 37）。

**发版只能用 `npm run android:release`。** `android:dev` / `sync --dev` 会把 WebView 远程调试、明文 `ws://`、默认连 `10.0.2.2`
的联调页面写进安卓工程（这些文件在 `.gitignore` 里，`git status` 看不出来）；`app/build.gradle` 的 `checkReleaseWebAssets`
在任何 release 构建前检查，发现联调配置就让构建失败。签名配置不进仓库（见下文「签名与发版」）。
正式构建只认 `wss://` 信令服务器（设置里填 `ws://` 会被拒绝，以前存下的 `ws://` 读出时换回正式服务器）、忽略 `?server=` 测试入口，
主界面的内容安全策略也不允许连 `ws:`；这些只在 `sync --dev` 的联调构建里放开。

**CI 上传的 `ppdesk-mobile-debug-apk` 只用于检查能否构建，不要拿给用户安装**：它是调试版，用每台构建机临时生成的调试证书签名
（每次都不一样，装上后无法覆盖升级到正式包，必须先卸载、本机数据会丢）、可被调试。给人装的只有下面用正式证书签名的包。

## 签名与发版

- 正式证书：`~/.ppdesk-signing/ppdesk-mobile-release.jks`（PKCS12，RSA 4096，别名 `ppdesk`，有效期到 2059 年），
  密码在同目录的 `ppdesk-mobile-release.properties`（目录 700、文件 600）。**两者都不进仓库，务必另外备份**：
  丢了证书以后发的包就不能覆盖升级已装的 App（用户只能卸载重装、丢失本机 ID）；上架应用商店后也换不了。
- 证书指纹（公开信息，可用来核对安装包是不是我们发的）：
  - SHA-256 `83:77:34:9B:48:4D:C5:AC:5F:89:2C:35:C6:67:38:7C:C2:C3:29:90:02:E5:FA:53:FE:4D:FE:AF:FA:CD:6E:01`
  - SHA-1 `9B:FE:1D:F4:27:5F:C9:B1:06:81:02:87:9F:A2:0D:DD:34:32:24:A6`
- `app/build.gradle` 读取签名配置的顺序：环境变量 `PPDESK_KEYSTORE`（证书路径）+ `PPDESK_KEYSTORE_PASSWORD`
  （可选 `PPDESK_KEY_ALIAS`，默认 `ppdesk`；`PPDESK_KEY_PASSWORD`，默认同证书密码）；否则读 `PPDESK_SIGNING_PROPERTIES`
  指向的 properties 文件，默认 `~/.ppdesk-signing/ppdesk-mobile-release.properties`（`storeFile` / `storePassword` / `keyAlias` / `keyPassword`）。
  **找不到就让 release 构建失败**（`checkReleaseSigning`），不会再悄悄打出 `app-release-unsigned.apk`。
- 出包：`npm run android:release` → `android/app/build/outputs/apk/release/app-release.apk`（v2 + v3 签名，minSdk 26 不需要 v1）
  与 `bundle/release/app-release.aab`。核对签名：`apksigner verify --verbose --print-certs app-release.apk`，指纹应与上面一致。
- 版本号在 `app/build.gradle`（`versionCode` 每次发版加 1，`versionName` 与 `package.json` 的 `version` 一致）。
- 正式包：`debuggable=false`、WebView 远程调试关闭、不允许明文流量、不带联调默认服务器、`allowBackup=false`、R8 压缩
  （Capacitor 自带混淆保留规则；正式包已在模拟器上跑完整验收确认插件都能用）。
  - 明文流量：清单里没有 `usesCleartextTraffic`，靠 targetSdk 37 的系统默认（禁止明文），再加上正式构建只认 `wss://`，两道都在。
  - 诊断日志：手机页面的 `log()` 只在联调构建输出；共享 viewer 窗口（和桌面端同一份代码）的 ICE 诊断仍会进 WebView 控制台，
    安卓上可用 logcat 读到，里面是连接类型和地址摘要，不含验证码、会话密钥。
  - `cap sync` 从 Cordova 模板生成的 `res/xml/config.xml` 里 `<access origin="*" />` 在 Capacitor 上不生效，`sync` 脚本会去掉；
    导航白名单只看 `capacitor.config.json` 的 `server.allowNavigation`，发版检查会确认它没配。

## 安全与隐私（手机端特有）

- 不参与系统备份和换机迁移（`allowBackup=false` + `data_extraction_rules.xml`）：localStorage 里的 deviceId / deviceKey 是本机凭证，
  复制到新手机会两台共用一个 ID、互相挤下线。被别处挤下线（kicked）后保持离线，与桌面端一致，点底部状态栏才重新连接。
- 剪贴板与桌面端主进程一样有第二道闸门：DTLS 远端证书核对通过前，远程画面页读不到、写不了手机剪贴板（最大 4 MB）。
- 远控中切到后台：画面暂停、请对方临时降到「流畅」档；在后台超过 1 分钟自动断开（回到前台时补查，进程可能被系统冻结）。
- 远控画面左右边缘中部各 200dp 排除系统返回手势（手势导航下从边上滑进来是移动指针 / 拖窗口），系统栏只临时滑出。
