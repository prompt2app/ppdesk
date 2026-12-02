# PP远程 Rust 版桌面端（Tauri 2）

设计见 [SPEC-RS.md](SPEC-RS.md)。协议以根目录 `SPEC.md` 和 Electron 版源码为准，Rust 版与 Electron 版、线上信令服务器完全互通。

## 目录

| 路径 | 内容 |
|---|---|
| `crates/ppdesk-auth` | SPAKE2 验证码认证、fmac（与 `src/main/auth.js` 字节级一致，`testdata/auth-vectors.json` 校验） |
| `crates/ppdesk-signal` | 信令客户端（tokio-tungstenite + rustls + 系统证书），移植自 `signaling.js` |
| `crates/ppdesk-core` | 配置（沿用 Electron 的 `config.json`）、日志 `logs/ppdesk.log`、会话状态机（移植自 `session-manager.js`）、运行时 |
| `crates/ppdesk-media` | 抓屏 + 编码（设计里的 capture/codec 合成一个 crate）：mac ScreenCaptureKit + VideoToolbox；Windows DXGI（GDI 兜底）+ Media Foundation；测试画面 FakeScreen；NV12 转换、光标合成；`examples/probe.rs` 探测本机抓屏/编码 |
| `crates/ppdesk-input` | 键鼠注入：mac CGEvent、Windows SendInput、测试模式写 `input-log.jsonl`（格式与 Electron 版相同）；keymap 移植自 `keymap.js` |
| `crates/ppdesk-host` | 被控端会话：webrtc-rs 建连、H.264 视频轨、ctrl/file 通道、画质档位、丢包自适应码率、剪贴板轮询、文件接收 |
| `src-tauri` | Tauri 应用壳：窗口、托盘、菜单、对话框、`window.ppdesk` 桥接命令 |
| `ui/` | 由 `scripts/sync-ui.mjs` 从 `src/renderer` 同步的界面（生成物，勿手改）；`ui/bridge/ppdesk-bridge.js` 是唯一手写的前端文件 |
| `tests/interop-auth.mjs` | Electron 控制端 → Rust 被控端的认证互通测试（本地信令服务器 127.0.0.1:8877） |
| `tests/electron-to-rs.mjs` | Electron 控制端 → Rust 被控端：画面、ping、端到端延迟、键鼠、剪贴板双向、24MB 文件、显示器切换、画质、资源占用、断开、弱网降码率（16 步） |
| `tests/rs-to-electron.mjs` | Rust 控制端 → Electron 被控端：认证、画面、输入、剪贴板、文件、断开（经 `PPDESK_E2E_DIR` 的 cmd.jsonl 驱动 WebView） |
| `tests/auth-crosscheck.mjs` | `ppdesk-auth` 与 `auth.js` 的随机交叉验证（真随机握手双向互跑 + 随机输入比对，不需要网络） |

## 常用命令（在 `desktop/` 下）

```bash
cargo test --workspace                                   # 单元测试（含全部认证向量）
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p ppdesk                                      # 开发运行（用正式 userData，会和已安装的 Electron 版共用设备 ID，测试请设 PPDESK_USER_DATA）
PPDESK_USER_DATA=/tmp/pp-a PPDESK_SERVER=ws://127.0.0.1:8877 cargo run -p ppdesk --features dev-flags
node scripts/sync-ui.mjs                                 # 改了 src/renderer 之后同步界面
node tests/interop-auth.mjs                              # 互通测试（先在仓库根目录 npm ci、npm ci --prefix server）
node tests/rs-to-electron.mjs                            # Rust 控制端连 Electron 被控端（同上）
node tests/electron-to-rs.mjs                            # Electron 控制端连 Rust 被控端（E2E_PORT=8878 换端口，PPDESK_EXE 指定要测的可执行文件）
cargo run -p ppdesk-media --example probe 3              # 探测本机屏幕录制权限、显示器、真实抓屏 + 编码 3 秒
node tests/auth-crosscheck.mjs 300                       # 与 auth.js 随机交叉验证
cargo build --release -p ppdesk --features custom-protocol   # 正式配置的可执行文件
npx tauri build --bundles dmg                            # 打安装包（M6 完善签名与体积检查）
```

环境变量：`PPDESK_SERVER`、`PPDESK_USER_DATA`、`PPDESK_LOG`（如 `debug,webrtc=warn`）正式包也认；
`PPDESK_AUTO_ACCEPT`、`PPDESK_FAKE_SCREEN`（`1` 一块测试画面，`2` 再加一块 1920×1080）、`PPDESK_FAKE_INPUT`、
`PPDESK_FAKE_LOSS`（发送端随机丢视频帧的百分比，测自适应码率）、`PPDESK_DOWNLOAD_DIR`、`PPDESK_E2E_DIR` 只在 `--features dev-flags` 构建里生效。
`PPDESK_E2E_DIR` 下：`state.json`（AppState）、`cmd.jsonl` → `result.jsonl`（在指定窗口执行脚本）、
`clipboard.txt` / `clipboard-writes.jsonl`（剪贴板打桩，测试不碰系统剪贴板）。

## 许可与自查

本项目 MIT。可以参考 RustDesk 的思路，但它是 AGPL-3.0：**不得复制 RustDesk 代码，也不依赖它的 crate（scrap、hbb_common 等）**。
提交前自查：新增依赖的许可证（MIT / Apache-2.0 / BSD 等宽松许可）、没有从 AGPL 项目粘贴的代码、openh264 只走按需下载（不开 `source` 特性）。
