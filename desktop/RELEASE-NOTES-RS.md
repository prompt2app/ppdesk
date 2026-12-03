**PP远程 Rust预览版**（Tauri 2 + Rust 重写的桌面端，预览版，不是正式版）。

和已经安装的「PP远程」（Electron 版）**可以同时安装、同时运行，互不覆盖**；两者完全互通（Rust 版可以连 Electron 版，Electron 版也可以连 Rust 版）。
正式版仍是「PP远程」，下载请到 [最新正式版](https://github.com/prompt2app/ppdesk/releases/latest)。

## 0.2.1 更新

- **Windows 被控端帧率**：有显示器的正常电脑上，画面静止时不再被误判成「没显示器」而一直用 GDI 抓屏（约 10fps）；
  现在 DXGI 等到画面变化就接管（均衡档上限 30fps），只有画面在变而 DXGI 一直不出帧时才用 GDI，并每 30 秒重试 DXGI。
  没接显示器的电脑（虚拟显卡）照样有画面，且连上时立刻出画面。被控端每 10 秒记一行抓屏路径和帧率，控制端日志里也能看到。
- **控制端工具栏不再误弹**：收起后只有鼠标停在顶部中间的小把手上（约 0.2 秒）或点它才展开，操作远端浏览器标签栏、地址栏时不会再弹出来挡住。
- **被控端提示条变小、不挡操作**：3 秒后缩成屏幕顶部偏右的半透明小标签「● 00:12:34」，鼠标点击直接穿过；停留约 0.6 秒展开，
  可拖到别处（下次记住位置），也可以「隐藏」（托盘显示「远控中」，菜单里可重新显示）；对方刚操作过时不能替你隐藏。
- **同一局域网却走了中转（mac）**：弹出提示框，一键打开「系统设置 › 隐私与安全性 › 本地网络」给预览版开权限。
- **信令连接更稳**：与正式版一样走系统代理（如 Clash 的 7890 端口），失败时下一次直连；重连等待最长 10 秒，心跳 15 秒，日志写明失败原因。
- **和正式版一眼分清**：新图标（橙色「RS」角标，Dock / 任务栏 / 托盘都换了），查看窗口标题和 mac 授权提示里写「PP远程 Rust预览版」。
- 断开后统一关掉查看窗口回到主界面，并提示「已断开与设备 … 的远程控制」/「设备 … 已结束远程控制」（出错断开仍留在断开页，可「重新连接」）。
- Windows 静默安装（`/S`）不再在桌面建快捷方式（需要时加 `/DESKTOP`）；第三方声明里 Windows 的 libvpx 版本更正为 1.16.0。

## 和「PP远程」的区别

| | PP远程（正式版） | PP远程 Rust预览版 |
|---|---|---|
| 应用名 / 进程名 | `PP远程.app` / `PP远程.exe` | `PP远程 Rust预览版.app` / `PPDeskRS.exe` |
| 标识（Bundle ID） | `dev.prompt2app.ppdesk` | `dev.prompt2app.ppdesk.rs` |
| 配置与日志目录 | mac `~/Library/Application Support/PP远程`，Windows `%APPDATA%\PP远程` | mac `~/Library/Application Support/dev.prompt2app.ppdesk.rs`，Windows `%APPDATA%\dev.prompt2app.ppdesk.rs` |
| Windows 安装位置 | `%LOCALAPPDATA%\Programs\ppdesk` | `%LOCALAPPDATA%\PP远程 Rust预览版` |

- 预览版有**自己的设备 ID 和验证码**，历史设备、固定密码、设置都不和正式版共用；
- 开机自启：预览版暂未实现（设置里的开关不生效），默认不自启；
- 控制端画面由 Rust 原生解码显示（mac VideoToolbox + Metal，Windows Media Foundation + D3D11；与正式版的延迟对比还在实测中）；出问题时会自动退回 WebView 播放。

## 安装

**macOS**（Apple 芯片下载 `mac-arm64`，Intel 下载 `mac-x64`；需要 macOS 12.3 及以上）：打开 dmg，把「PP远程 Rust预览版」拖到「应用程序」。
安装包没有 Apple 开发者签名（ad-hoc 签名，与正式版一样），第一次打开会提示「无法验证开发者」：
在「应用程序」里**右键 → 打开 → 打开**；或在「系统设置 → 隐私与安全性」底部点「仍要打开」；也可以在终端运行
`xattr -dr com.apple.quarantine "/Applications/PP远程 Rust预览版.app"`。
被控时需要**单独**给「PP远程 Rust预览版」开「屏幕录制」和「辅助功能」权限（系统按应用分别记录，正式版已授权不代表预览版已授权）；
每次更新预览版后可能需要重新勾选一次。

**Windows**（x64，Windows 10 / 11）：运行 `setup.exe`，装到当前用户（不需要管理员）。没有微软签名，SmartScreen 提示时点「更多信息 → 仍要运行」。
没装 WebView2 的电脑（部分 Windows 10）安装时会自动安装 WebView2 运行时（需要联网）。
卸载：「设置 → 应用」里卸载「PP远程 Rust预览版」，不影响正式版。

**用 Clash 等代理时**：请让预览版直连，规则加 `PROCESS-NAME,PPDeskRS,DIRECT`（Windows 写 `PROCESS-NAME,PPDeskRS.exe,DIRECT`）。

## 校验

各文件的 SHA-256 见附件 `SHA256SUMS.txt`。安装包里附带第三方软件声明 `THIRD_PARTY_NOTICES.txt`（含 libvpx 的 LICENSE / PATENTS）与 `LICENSE`（AGPL-3.0）。
