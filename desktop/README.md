# PP远程 Rust 版桌面端（Tauri 2）

设计见 [SPEC-RS.md](SPEC-RS.md)。协议以根目录 `SPEC.md` 和 Electron 版源码为准，Rust 版与 Electron 版、线上信令服务器完全互通。

## 目录

| 路径 | 内容 |
|---|---|
| `crates/ppdesk-auth` | SPAKE2 验证码认证、fmac（与 `src/main/auth.js` 字节级一致，`testdata/auth-vectors.json` 校验） |
| `crates/ppdesk-signal` | 信令客户端（tokio-tungstenite + rustls + 系统证书），移植自 `signaling.js` |
| `crates/ppdesk-core` | 配置（沿用 Electron 的 `config.json`）、日志 `logs/ppdesk.log`、会话状态机（移植自 `session-manager.js`）、运行时 |
| `crates/ppdesk-media` | 抓屏 + 编码（设计里的 capture/codec 合成一个 crate）：mac ScreenCaptureKit + VideoToolbox；Windows DXGI（GDI 兜底）+ Media Foundation；测试画面 FakeScreen；NV12 转换；抓屏不带光标，`cursor.rs` 取光标位置与形状（mac NSCursor 比对 / Windows GetCursorInfo）；`examples/probe.rs` 探测本机抓屏/编码，`examples/cursor.rs` 打印光标 |
| `crates/ppdesk-input` | 键鼠注入（独立线程，不在 UI 线程；单个事件出错只丢弃该事件）：mac CGEvent、Windows SendInput、测试模式写 `input-log.jsonl`（格式与 Electron 版相同）；keymap 移植自 `keymap.js` |
| `crates/ppdesk-host` | 被控端会话：webrtc-rs 建连、H.264 视频轨（限速发送、NACK 缓冲 4096）、ctrl/file/input 通道、光标同步（cur / cur-caps）、画质档位、丢包自适应码率、剪贴板轮询、文件接收；出错只结束本会话 |
| `crates/ppdesk-rtc` | 被控端与原生控制端共用的 webrtc-rs 配置：SCTP 消息上限、DTLS 指纹核对 |
| `crates/ppdesk-viewer` | 原生控制端（SPEC-RS §18，mac + Windows）：webrtc-rs answerer 收流、自写组帧（H.264 FU-A/STAP-A、VP8）+ 立即 NACK / PLI、libvpx 解 VP8、统计与延迟测量钩子；mac：VideoToolbox 解 H.264、Metal 画在透明 WKWebView 下面；Windows（`src/win`）：Media Foundation 解 H.264（有硬件时 DXVA）、D3D11 着色、组合交换链经 DirectComposition 画在透明 WebView2 下面；`tests/loopback.rs` 同进程 Rust 被控端 ↔ 原生控制端（含被控端出口丢包 5% / 20%，两个平台） |
| `src-tauri` | Tauri 应用壳：窗口、托盘、菜单、对话框、`window.ppdesk` 桥接命令；`update.rs` 新版本提醒（启动 15 秒后、每 12 小时读 latest.json 的 `parts.rs`，主界面提示；mac 菜单「检查更新…」；解析在 `ppdesk-core/src/update.rs`，HTTPS GET 在 `ppdesk-signal/src/http.rs`，不带任何设备信息） |
| `ui/` | 由 `scripts/sync-ui.mjs` 从 `src/renderer` 同步的界面（生成物，勿手改）；`ui/bridge/ppdesk-bridge.js` 是唯一手写的前端文件 |
| `tests/interop-auth.mjs` | Electron 控制端 → Rust 被控端的认证互通测试（本地信令服务器 127.0.0.1:8877） |
| `tests/electron-to-rs.mjs` | Electron 控制端 → Rust 被控端：画面、ping、端到端延迟、键鼠、剪贴板双向、24MB 文件、显示器切换、画质、资源占用、断开、弱网降码率（16 步） |
| `tests/rs-to-electron.mjs` | Rust 控制端 → Electron 被控端：认证、画面、输入、剪贴板、文件、断开（经 `PPDESK_E2E_DIR` 的 cmd.jsonl 驱动 WebView） |
| `tests/rs-native.mjs` | Rust 原生控制端 ↔ Rust 被控端全流程（mac / Windows）：原生模式出画面（VideoToolbox + Metal / MF + D3D11；Windows 另从屏幕像素读出画面层上的时间条码，验证画面透出 WebView2，并对比三种叠加方式）、键鼠、剪贴板、3MB 文件、显示器切换、画质、改窗口大小 / 全屏、丢包 5% NACK 恢复、断开 / 重连、原生与 WebView 播放延迟对比、两种回退 |
| `tests/robustness.mjs` | 健壮性：`PPDESK_FAKE_PANIC` 四种出错只影响本会话、主线程卡住时注入与光标照常、不同阶段反复突然断开后线程 / 内存回到基线 |
| `scripts/check-licenses.mjs` | 依赖许可检查（全部平台的 cargo 依赖与静态链接的 libvpx 都须与 AGPL-3.0-only 兼容）；生成 / 核对 `THIRD_PARTY_NOTICES.txt`（CI 里跑） |
| `THIRD_PARTY_NOTICES.txt`、`licenses/` | 第三方版权与许可声明（libvpx 的 LICENSE / PATENTS + 每个 Rust 依赖的许可文本），由 `check-licenses.mjs --notices` 生成，经 `bundle.resources` 打进安装包 |
| `tests/latency-rs.mjs` | 鼠标事件 → 画面变化延迟（WebView 播放与原生同一把尺子：探针块亮度 + rVFC / 原生上屏时刻）；本机或 `--ssh gwin` |
| `tests/package-check.mjs` | 安装包检查：dmg（挂载核对 Info.plist、第三方声明、签名、架构）/ NSIS（静默安装 → 文件、卸载项、快捷方式 → 静默卸载），`--launch` 启动一次核对用的是 Rust 版自己的配置目录、Electron 版配置没被动；`release-rs.yml` 里跑 |
| `RELEASE-NOTES-RS.md` | GitHub Release 说明（与 Electron 版的区别、安装与首次打开方法） |
| `tests/auth-crosscheck.mjs` | `ppdesk-auth` 与 `auth.js` 的随机交叉验证（真随机握手双向互跑 + 随机输入比对，不需要网络） |

## 常用命令（在 `desktop/` 下）

```bash
cargo test --workspace                                   # 单元测试（含全部认证向量）
cargo clippy --workspace --all-targets --features ppdesk/dev-flags -- -D warnings
cargo xwin clippy --target x86_64-pc-windows-msvc --workspace --all-targets --features ppdesk/dev-flags -- -D warnings   # 在 mac 上检查 Windows 代码
node scripts/check-licenses.mjs --list                   # 依赖许可检查
cargo run -p ppdesk                                      # 开发运行（用 Rust 版的 userData dev.prompt2app.ppdesk.rs，不与 Electron 版共用；会与已安装的 Rust 版共用，测试请设 PPDESK_USER_DATA）
PPDESK_USER_DATA=/tmp/pp-a PPDESK_SERVER=ws://127.0.0.1:8877 cargo run -p ppdesk --features dev-flags
node scripts/sync-ui.mjs                                 # 改了 src/renderer 之后同步界面
node tests/interop-auth.mjs                              # 互通测试（先在仓库根目录 npm ci、npm ci --prefix server）
node tests/rs-to-electron.mjs                            # Rust 控制端连 Electron 被控端（同上）
node tests/electron-to-rs.mjs                            # Electron 控制端连 Rust 被控端（E2E_PORT=8879 换端口，PPDESK_EXE 指定要测的可执行文件）
node tests/rs-native.mjs                                 # 原生控制端全流程（mac / Windows；E2E_PORT 换端口，mac 锁屏时跳过延迟测量）
bash scripts/build-libvpx.sh                             # 编 libvpx（只含 VP8 解码器）到 target/libvpx/，原生控制端才能解 Electron 被控端的 VP8
vcpkg install libvpx:x64-windows-static-md               # Windows 的 libvpx（设 VCPKG_ROOT 或 PPDESK_LIBVPX_DIR=<vcpkg>/installed/x64-windows-static-md）
node tests/robustness.mjs                                # 健壮性（同上；E2E_ROUNDS 断开轮数）
cargo run -p ppdesk-media --example probe 3              # 探测本机屏幕录制权限、显示器、真实抓屏 + 编码 3 秒
cargo run -p ppdesk-media --example cursor 5             # 打印光标位置与形状 5 秒（mac 另打印标准光标特征）
node tests/auth-crosscheck.mjs 300                       # 与 auth.js 随机交叉验证
cargo build --release -p ppdesk --features custom-protocol   # 正式配置的可执行文件
PPDESK_REQUIRE_VPX=1 npx tauri build --bundles dmg       # 打安装包（发版用 release-rs.yml，见下面「发布」）
node tests/package-check.mjs --dmg target/release/bundle/dmg/*.dmg --launch   # 检查安装包
```

环境变量：`PPDESK_SERVER`、`PPDESK_USER_DATA`、`PPDESK_LOG`（如 `debug,webrtc=warn`）、`PPDESK_UPDATE_URL`（新版本信息地址，默认 `https://prompt2app.dev/apps/ppdesk/latest.json`，Rust 版读其中的 `parts.rs`；本地测试可指向 `python3 -m http.server` 提供的 JSON）、`PPDESK_VIEWER=webview`（控制端不用原生播放，回到 WebView 播放）正式包也认；
`PPDESK_AUTO_ACCEPT`、`PPDESK_FAKE_SCREEN`（`1` 一块测试画面，`2` 再加一块 1920×1080）、`PPDESK_FAKE_INPUT`、
`PPDESK_FAKE_LOSS`（发送端随机丢视频帧的百分比，测自适应码率）、`PPDESK_FAKE_PANIC`（`capture` / `encode` / `input` / `file`：
本进程第一个会话里在对应线程故意出错一次）、`PPDESK_FAKE_SCREEN_MODE=cursor`（测试画面里画光标，cur-caps inFrame:true）、
`PPDESK_FAKE_NET_LOSS`（被控端在 NACK 缓冲之后随机丢 RTP 的百分比，能被重传补回，测原生控制端的 NACK）、
`PPDESK_FAKE_NATIVE_FAIL`（`init` / `decoder`：原生控制端建立前失败 → 改用 WebView 播放；`decode`：运行中解码失败 → 结束会话并提示；
`no-h264`：模拟没有 H.264 解码器的 Windows N）、
`PPDESK_DOWNLOAD_DIR`、`PPDESK_E2E_DIR` 只在 `--features dev-flags` 构建里生效。
Windows 原生控制端的排障变量（正式包也认）：`PPDESK_WIN_SURFACE`（画面层叠加方式 `dcomp` 默认 / `dcomp-noblur` / `child`）、
`PPDESK_MF_DXVA`（`0` 关掉硬件解码，`force` 在软件适配器上也试 DXVA）、`PPDESK_D3D=warp`（强制软件渲染）、`PPDESK_VSYNC=0`（Present 不等垂直同步）。
`PPDESK_E2E_DIR` 下：`state.json`（AppState）、`cmd.jsonl` → `result.jsonl`（在指定窗口执行脚本；`{"id":1,"blockMainMs":3000}` 让主线程卡住；
`{"window":"viewer","screenPixels":[[x,y],…]}` 读屏幕上该窗口客户区的像素，Windows）、
`clipboard.txt` / `clipboard-writes.jsonl`（剪贴板打桩，测试不碰系统剪贴板）。

## 代理软件

开了 Clash 等代理（尤其 TUN / 增强模式）时，PP远程的 UDP 直连会被代理接管，表现为连不上或只能走中转、延迟高。
请在代理规则里让 PP远程直连：Rust 版安装后的进程名是 `PPDeskRS`，Clash 规则加 `PROCESS-NAME,PPDeskRS,DIRECT`
（Windows 写 `PROCESS-NAME,PPDeskRS.exe,DIRECT`；Electron 版是 `PP远程` / `PP远程.exe`；开发版进程名是 `ppdesk` / `ppdesk.exe`），放在其它规则前面。

## 发布（PP远程 Rust，0.2.0 时叫「Rust预览版」，SPEC-RS §19）

与已安装的 Electron 版「PP远程」**并存、互不覆盖**：

| | Electron 版 | Rust 版 |
|---|---|---|
| productName（.app 名、Windows 安装目录 / 快捷方式 / 卸载项） | `PP远程` | `PP远程 Rust`（0.2.0 为 `PP远程 Rust预览版`，hooks.nsh 升级时卸载旧名字的安装、保留数据） |
| identifier（Bundle ID、单实例锁、mac 权限、WebKit 数据、AppUserModelID） | `dev.prompt2app.ppdesk` | `dev.prompt2app.ppdesk.rs` |
| 可执行文件 / 进程名 | `PP远程` / `PP远程.exe` | `PPDeskRS` / `PPDeskRS.exe` |
| userData（config.json、logs/ppdesk.log、WebView 数据） | `<配置目录>/PP远程` | `<配置目录>/dev.prompt2app.ppdesk.rs` |
| Windows 安装位置 / 卸载项 | `%LOCALAPPDATA%\Programs\ppdesk`、`Uninstall\{GUID}` | `%LOCALAPPDATA%\PP远程 Rust`、`Uninstall\PP远程 Rust` |
| 开机自启 | Login Items / 注册表 Run | 未实现（默认关） |

名字集中在 `src-tauri/src/brand.rs`，单测核对它与 `tauri.conf.json` 一致、与根目录 `package.json` 的 Electron 配置都不同。
不注册 URL scheme、不建计划任务。mac 的屏幕录制 / 辅助功能按新 Bundle ID 单独授权；ad-hoc 签名下每次更新可能要重新勾选。

- 版本号取 `tauri.conf.json` 的 `version`（与 Cargo 工作区一致），界面与信令里显示为 `0.2.4 Rust`；
- **tag 用 `rs-v<版本>`（例如 `rs-v0.2.1`），不能用 `v*`**（会触发 Electron 版的 `release.yml`）；
- `.github/workflows/release-rs.yml`：rs-v* tag → 打 mac arm64 / x64 dmg、Windows x64 NSIS（内嵌 WebView2 引导器），文件名
  `PPDeskRS-<版本>-{mac-arm64,mac-x64}.dmg`、`PPDeskRS-<版本>-win-x64-setup.exe`（0.2.0 带 `-preview`），各附 `.sha256`，
  `package-check.mjs` 检查后建 GitHub Release：**`--prerelease --latest=false`**，发布后核对 latest 没变（Electron 版的 latest 链接不受影响）；
- 在分支上 `gh workflow run release-rs.yml --ref feat/rust` = 试运行，只产出 artifacts；推 tag 后 2 分钟没看到运行就 `gh workflow run release-rs.yml --ref rs-v0.2.1` 补跑；
- CI 里 mac 包是 ad-hoc 签名（签名私钥不进 CI），Windows 不签名。
- **mac 包发布前在本机换成公司 Developer ID 签名 + 苹果公证**（CI 跑完后重签、覆盖 Release），步骤见 `~/Code/gitcode-prompt2app/docs/Mac安装包打包签名发布.md`。`src-tauri/Entitlements.plist` 声明 AppleScript 权限，不能删。
- 签名身份变了，老用户第一次升级到公司签名版要重新勾选「屏幕录制」「辅助功能」；之后升级不用。

## 许可与自查

0.1.7 及以前按 MIT 发布，之后整个仓库（含本目录）按 **AGPL-3.0-only** 发布，见根目录 [LICENSE](../LICENSE)；
各 crate 的 `license` 字段、安装包（`tauri.conf.json` 的 `bundle.license` / `licenseFile`）一致。

- 新增依赖只接受与 AGPL-3.0 兼容的许可（MIT / Apache-2.0 / BSD / ISC / Zlib / MPL-2.0 等），`node scripts/check-licenses.mjs` 检查全部平台的依赖，CI 里跑；
- **不得复制 RustDesk（AGPL）、CrossDesk（GPL）的代码，也不依赖 RustDesk 的 crate（scrap、hbb_common 等）**——
  这条在改为 AGPL 后**暂时保留**，是否放宽（例如在保留版权声明的前提下引用 AGPL 代码）待用户决定；可以参考公开的设计文档与 Parsec 等公开资料；
- openh264 只走按需下载（不开 `source` 特性）。
- libvpx（mac 1.17.0、Windows vcpkg 1.16.0；BSD-3-Clause，© The WebM project authors）由 `scripts/build-libvpx.sh` 从官方源码编成只含 VP8 解码器的静态库链接进可执行文件
  （`--size-limit=8192x8192`；Windows 用 vcpkg 的 libvpx，版本没锁，CI 用 `check-licenses.mjs --native-dir` 核对它的版本与许可）。
  没编 libvpx 的构建原生控制端只在 offer 里选 H.264，offer 里没有可解的编码时回到 WebView 播放。
- **第三方声明**：BSD / MIT / Apache 要求二进制分发时附带版权与许可声明。`THIRD_PARTY_NOTICES.txt`（libvpx 的 LICENSE / PATENTS 和全部 Rust 依赖的许可文本）
  由 `node scripts/check-licenses.mjs --notices` 生成并提交，`tauri.conf.json` 的 `bundle.resources` 把它打进 dmg / NSIS；
  依赖变了没重新生成时检查脚本失败（CI 拦住），不靠发版时记得手动加。「关于」页里的入口留到 M6。
