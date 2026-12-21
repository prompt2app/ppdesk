# PP远程 移动端（PPDesk Mobile）

[PP远程（PPDesk）](https://github.com/prompt2app/ppdesk) 的移动端控制端（iOS / Android），基于 **Flutter + Rust** 构建：界面层使用 Flutter，底层使用本项目内置的 Rust 核心（`ppdesk-core`、`ppdesk-viewer`、`ppdesk-rtc`），通过 `flutter_rust_bridge` 桥接。

- 官网：[prompt2app.cn](https://prompt2app.cn) · 仓库：<https://github.com/prompt2app/ppdesk> · 许可证：AGPL-3.0
- 端到端加密：SPAKE2 口令认证 + DTLS-SRTP 媒体加密，支持点对点直连与自建信令/中转服务器
- 移动端目前作为**控制端**，用于手机远程连接并控制 Windows / macOS 电脑

## 界面预览

<table>
  <tr>
    <td align="center"><img src="docs/images/home.png" width="210" alt="远程协助首页" /><br /><sub>远程协助首页</sub></td>
    <td align="center"><img src="docs/images/viewer.png" width="210" alt="远程控制画面" /><br /><sub>远程控制画面</sub></td>
    <td align="center"><img src="docs/images/mouse-overlay.png" width="210" alt="悬浮鼠标按键与滚轮" /><br /><sub>悬浮鼠标按键与滚轮</sub></td>
    <td align="center"><img src="docs/images/panel.png" width="210" alt="操作面板" /><br /><sub>操作面板</sub></td>
  </tr>
</table>

## 功能特性

| 模块 | 说明 |
|---|---|
| 首页与设备管理 | 本机 9 位 ID（在线状态、一键复制）、输入伙伴设备 ID 发起远控、最近连接 / 收藏设备 / 全部设备、设备备注与删除、iOS 风格底部操作菜单 |
| 记住密码 | iOS 端使用系统 Keychain 存储主密钥 + AES-256-GCM 加密保存设备验证码，不以明文落盘 |
| 远程控制 | 支持**触控板模式**（带抬手防抖与指针显示）与**屏幕触控模式**（直接点击，带系统风触点反馈），支持双指缩放、双指滚动、长按拖拽、仅观看、横竖屏旋转 |
| 悬浮鼠标按键 | 独立的左键 / 右键 / 中键圆钮与居中回弹滚轮轨道（支持拖动滚动、轻点单格滚与中键点击，适配 Windows / macOS 滚轮换算） |
| 键盘与快捷键 | 三 Tab 底部键盘：系统输入法（收起时自动关闭）、快捷键卡片（Win / Mac 自适应，支持增删与持久化）、完整电脑键盘（组合键模式、主键区 / 功能键区切换） |
| 画面与网络 | 流畅 / 均衡 / 高清三档画质、自动 / 原画 / 1080p / 720p 传输清晰度、多显示器切换、实时网络状态（延时、帧率、带宽、丢包、直连/中转信息） |
| 剪贴板与通知 | 双向文本剪贴板同步（可开关）；本机会话开始 / 结束通知记录（最多保留 50 条） |
| 外观与多语言 | 支持浅色 / 深色 / 跟随系统主题；支持简体中文 / English / 跟随系统（含系统输入框菜单本地化） |
| 设置与反馈 | 自定义设备名（自动读取系统设备名）、自定义信令服务器地址（支持自建）、问题反馈与关于页 |

更多迭代规划见 [docs/版本规划.md](docs/版本规划.md)。

## 架构与目录

```
Flutter (Dart UI)  ──flutter_rust_bridge──▶  rust/ (桥接层 + OpenH264 软解 + iOS Keychain)
                                                    │
                                                    ▼
                                    rust-core/crates/{ppdesk-core, ppdesk-viewer, ppdesk-rtc}
```

```text
lib/
  main.dart                    入口、底部两 Tab（远程协助 / 我的）与主框架
  src/
    viewer_page.dart           远程控制页（画面渲染、手势、键盘、悬浮鼠标、操作面板）
    screen_settings_page.dart  屏幕设置（多显示器 / 画质 / 传输清晰度）
    network_page.dart          实时网络状态与连接信息
    guide_page.dart            操控指南
    settings_page.dart         设置（设备名、语言、外观、信令服务器、默认画质）
    favorites_page.dart        收藏设备与全部设备页
    notices_page.dart          本机通知记录页
    about_page.dart            关于、检查更新、隐私说明、开源许可
    feedback_page.dart         问题反馈
    app_ui.dart                导航栏、设备列表项、底部 ActionSheet
    app_dialog.dart            自定义弹窗与输入弹窗组件
    theme.dart                 浅色 / 深色 / 跟随系统调色板
    l10n.dart                  中英文国际化词典
    keys.dart                  PC 键位与 Win/Mac 默认快捷键定义
    reasons.dart               断线 / 连接失败原因提示
    bus.dart / prefs.dart      Rust 事件总线与本地偏好存储
    rust/                      flutter_rust_bridge 自动生成的 Dart 绑定
rust/
  src/
    api/app.rs                 暴露给 Dart 的 FRB API
    native.rs                  NativeManager（对接 ppdesk-viewer）
    h264.rs / presenter.rs     OpenH264 解码与帧提交
    vault.rs                   iOS Keychain + AES-256-GCM 密钥存储
    bus.rs                     事件流推送
rust-core/                     移动端所需的核心库和 WebRTC 补丁源码
rust_builder/                  cargokit 原生库构建插件（自动编 iOS/Android 动态/静态库）
ios/ / android/                原生工程配置与系统设备名通道（ppdesk/device）
docs/                          版本规划与界面截图
```

## 环境要求

- **Flutter** 3.47+（Dart 3.13.5+）
- **Rust** toolchain（含对应目标平台）
  - iOS：`aarch64-apple-ios`（真机）、`aarch64-apple-ios-sim`（模拟器）
  - Android：`aarch64-linux-android`、`armv7-linux-androideabi`、`x86_64-linux-android`
- **iOS 构建**：macOS + Xcode + CocoaPods
- **Android 构建**：Android SDK + NDK + JDK 17
- **核心源码**：已内置于 `rust-core/`，不需要桌面工程或其他分支。首次构建仍需联网下载 Flutter、Cargo 和平台依赖。iOS 真机运行前请在 Xcode 选择自己的签名团队。

### 核心维护

`rust-core/` 取自 PPDesk 的 `e31692970f3ba600028b20dc9acd2b2461ee8ce3`，保留 auth、signal、core、rtc、viewer 五个库及三份 vendor 源码，移除了依赖桌面被控端的回环和编码测试。后续升级需手动同步并重新验证两端。移动端依赖版本以 `rust/Cargo.lock` 为准：当前 `rtc` 和 `webrtc` 使用本地补丁，`rtc-sctp` 使用 crates.io 的 0.21.4，未启用 0.21.2 补丁。

## 开发与构建

```bash
# 1. 拉取 Dart 依赖
flutter pub get

# 2. 静态检查
flutter analyze

# 3. 运行（调试）
flutter run
```

### 构建 iOS Release 并安装到真机

```bash
flutter build ios --release
flutter install -d <DEVICE_UDID>
```

### 构建 Android Release APK

```bash
flutter build apk --release
# 输出：build/app/outputs/flutter-apk/app-release.apk
```

> 默认 `release` 构建使用 debug 签名以便直接安装测试，正式发版前请在 `android/app/build.gradle.kts` 中配置正式签名。

### 重新生成 Rust 桥接代码

修改 `rust/src/api/` 下的导出接口后执行：

```bash
flutter_rust_bridge_codegen generate
```
