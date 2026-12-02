# PP远程 Rust 版桌面端（Tauri 2）

设计见 [SPEC-RS.md](SPEC-RS.md)。协议以根目录 `SPEC.md` 和 Electron 版源码为准，Rust 版与 Electron 版、线上信令服务器完全互通。

## 目录

| 路径 | 内容 |
|---|---|
| `crates/ppdesk-auth` | SPAKE2 验证码认证、fmac（与 `src/main/auth.js` 字节级一致，`testdata/auth-vectors.json` 校验） |
| `crates/ppdesk-signal` | 信令客户端（tokio-tungstenite + rustls + 系统证书），移植自 `signaling.js` |
| `crates/ppdesk-core` | 配置（沿用 Electron 的 `config.json`）、日志 `logs/ppdesk.log`、会话状态机（移植自 `session-manager.js`）、运行时 |
| `src-tauri` | Tauri 应用壳：窗口、托盘、菜单、对话框、`window.ppdesk` 桥接命令 |
| `ui/` | 由 `scripts/sync-ui.mjs` 从 `src/renderer` 同步的界面（生成物，勿手改）；`ui/bridge/ppdesk-bridge.js` 是唯一手写的前端文件 |
| `tests/interop-auth.mjs` | 与 Electron 版的认证互通测试（本地信令服务器 127.0.0.1:8877） |

## 常用命令（在 `desktop/` 下）

```bash
cargo test --workspace                                   # 单元测试（含全部认证向量）
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p ppdesk                                      # 开发运行（用正式 userData，会和已安装的 Electron 版共用设备 ID，测试请设 PPDESK_USER_DATA）
PPDESK_USER_DATA=/tmp/pp-a PPDESK_SERVER=ws://127.0.0.1:8877 cargo run -p ppdesk --features dev-flags
node scripts/sync-ui.mjs                                 # 改了 src/renderer 之后同步界面
node tests/interop-auth.mjs                              # 互通测试（先在仓库根目录 npm ci、npm ci --prefix server）
cargo build --release -p ppdesk --features custom-protocol   # 正式配置的可执行文件
npx tauri build --bundles dmg                            # 打安装包（M5 完善签名与体积检查）
```

环境变量：`PPDESK_SERVER`、`PPDESK_USER_DATA`、`PPDESK_LOG`（如 `debug,webrtc=warn`）正式包也认；
`PPDESK_AUTO_ACCEPT`、`PPDESK_FAKE_SCREEN`、`PPDESK_FAKE_INPUT`、`PPDESK_E2E_DIR` 只在 `--features dev-flags` 构建里生效。

## 许可与自查

本项目 MIT。可以参考 RustDesk 的思路，但它是 AGPL-3.0：**不得复制 RustDesk 代码，也不依赖它的 crate（scrap、hbb_common 等）**。
提交前自查：新增依赖的许可证（MIT / Apache-2.0 / BSD 等宽松许可）、没有从 AGPL 项目粘贴的代码、openh264 只走按需下载（不开 `source` 特性）。
