# PP远程 PPDesk —— Rust 版桌面端设计（SPEC-RS）

> 分支 `feat/rust`，代码放 `desktop/`。本文是 Rust 版的设计规格，**协议层以根目录 `SPEC.md` 和 Electron 版源码为准**，本文只规定 Rust 版怎么实现、怎么验证。两者冲突时先改 SPEC.md 和 Electron 版，再改这里。
>
> 依据：三份调研（抓屏/编码、WebRTC 选型、协议字节级提取），测试向量 `desktop/testdata/auth-vectors.json`。

> **当前进度（2026-12-02）**：M1 完成；M2 被控端主体完成——webrtc-rs 建连 + H.264 视频轨、mac SCK/VT、Windows DXGI/GDI + MF（同步软件 MFT）、
> 画质档位、丢包自适应码率、PLI/FIR→IDR、静止画面重复帧、多显示器切换、键鼠注入（mac CGEvent / Windows SendInput）、剪贴板双向、文件接收。
> 与本文原设计的差异：capture/codec 合成一个 `ppdesk-media` crate；ABR 只用丢包规则（未用 GCC）；每个会话自己开抓屏（还没有 CaptureHub 共享）；
> Windows 显示器 id 直接用设备名 `\\.\DISPLAYn`。
> Windows 被控端在 CI 虚拟机上已跑通 Electron 控制端互通全流程（软件 MFT 编码）。
> 尚未做：真实 SCK 抓屏和真实 CGEvent 注入的真机验证（开发机未授权屏幕录制 / 辅助功能；CI 上 SCK 抓屏可用）；Windows 硬件异步 MFT、openh264 兜底、UAC 提示、
> Windows 真机测试；弱网降 fps / 降宽度；`latency.mjs` 真实屏幕版。
>
> **下一阶段 M3（用户 2026-12-02 定）：控制端原生收流与显示**——Rust 自己收流（webrtc-rs）、硬件解码、直接渲染、收到完整一帧立即显示，界面仍由 WebView 叠加，设计见 §18。
> 原计划的 M3（键鼠/剪贴板/文件真机完整）顺延为 M4，原 M4（Windows）为 M5，原 M5（打包发布）为 M6（§15）。M3 的 A 段先修 M2 遗留问题（§18.15）。
>
> **M3-A 段完成（2026-12-02）**：许可改 AGPL-3.0-only + 依赖许可检查进 CI；main 的 `src/` 等按文件同步（不 merge）；release `panic="unwind"`，
> 抓屏 / 编码 / 注入 / 写盘 / 光标线程与 SCK 回调都捕获 panic，出错只结束本会话（`host-crashed`）或只丢弃该事件；连接与任务由 Teardown 守卫释放；
> 视频按包限速发送（独立任务）、NACK 缓冲 4096；文件接收积压计入数据通道排队、32MB 硬上限；长文件名按字节截断；SCK queueDepth 6；
> 被控端抓屏不带光标，`cur` / `cur-caps` 同步位置与形状（mac NSCursor 比对、Windows GetCursorInfo），`input` 通道 + `q` 序号；
> 注入线程不在 UI 线程，主线程卡 4 秒时注入、光标照常（`tests/robustness.mjs`）。未做：VT 普通码控压小 IDR（需真机对比）、gwin 真机验收（见 §18.15 A 段说明）。

## 0. 目标与约束

| 项 | 目标 | Electron 0.1.2 现状（参考） |
|---|---|---|
| 安装包 | mac 单架构 dmg ≤ 15MB，universal ≤ 25MB；Windows NSIS ≤ 15MB | dmg / exe 约 100MB 级 |
| 内存 | 托盘待机 ≤ 30MB；被控 1080p30 会话 ≤ 80MB（不含控制端 WebView） | 多进程合计 250MB+ |
| 被控端 CPU | mac 硬件编码 1080p30 ≤ 8%（实测原型约 3%） | Chromium 编码 |
| 延迟 | 局域网端到端（画面变化到对端显示）中位数 ≤ 70ms，hd 档 60fps 时争取 ≤ 50ms | 未系统测量 |
| 兼容 | 与 Electron 版、线上信令服务器 `wss://desk.prompt2app.dev`、未来手机端（WebView 里的 JS WebRTC）**完全互通**，不改服务器 | — |
| 许可 | **AGPL-3.0-only**（main 自 aaf4eab 起；`desktop/` 的 Cargo 许可字段与 README 在 M3-A1 同步修改）。新依赖必须与之兼容（MIT/Apache-2.0/BSD/ISC/Zlib/MPL-2.0 等）。**不参考、不复制 RustDesk（AGPL）与 CrossDesk（GPL）的代码**，也不用 RustDesk 的 `scrap`、`hbb_common` 等 crate（用户尚未决定是否放开），可以参考公开设计文档和 Parsec 等公开资料 | — |

**延迟参照（回答「UU 延迟多长时间」）**：网易 UU 远程官方没有公布画面延迟的毫秒数，只说「超低延迟」「毫秒级响应」。第三方媒体测出的数据是：千兆局域网端到端最低约 10ms，50Mbps 宽带加 5GHz Wi-Fi 下 30ms 以内，媒体转述的「官方声音延迟 ≤15ms」没有核实到原文（来源：[凤凰网科技评测](https://tech.ifeng.com/c/8xFLAjFzHFR)、[七款远程软件横评](https://tech.ifeng.com/c/8y9M9LURAy1)、[App Store 页面](https://apps.apple.com/cn/app/1642306791)）。这些都是第三方在理想环境下的数字，不能当成规格。我们的预算见 §4.7：局域网约 40–70ms；要接近 30ms 需要 60fps、接收端不攒帧（viewer.js 已设 `jitterBufferTarget=0`），M2 用 §12.2 的 latency.mjs（FakeScreen 时间条码）实测。

## 1. 总体架构

```
┌──────────────────────── 控制端（Rust 版）────────────────────────┐        ┌──────────────── 被控端（Rust 版）────────────────┐
│ WebView（WKWebView / WebView2）                                  │        │ Rust 进程（无需 WebView，主窗口可关到托盘）      │
│  ui/viewer  viewer.js + rtc-common.js（原样复用）                │        │                                                  │
│  JS RTCPeerConnection：answerer，收 H.264 视频，ctrl/file 通道 ◀═╪═ WebRTC ═╪═▶ webrtc-rs PeerConnection：offerer             │
│  ppdesk-bridge.js：window.ppdesk → invoke / listen               │ (P2P / │   ▲ 视频轨 H.264         ▲ ctrl / file 通道    │
│        │ Tauri IPC                                               │  TURN) │   │                      │                     │
│ Rust 核心（同一进程）                                            │        │ 抓屏 → (色彩转换) → 编码   输入注入 / 剪贴板 / │
│  SessionManager（控制端会话）  Auth(SPAKE2, fmac)  Store  Log    │        │  SCK / DXGI / GDI  VT / MF / openh264  文件落盘   │
│  SignalClient ───────────────────────────────┐                   │        │  SessionManager（被控端会话） Auth  Store  Log   │
└──────────────────────────────────────────────┼───────────────────┘        └──────────────────┬───────────────────────────────┘
                                               │  WebSocket JSON（wss）                          │
                                               └──────────▶ server/（Node，线上不改）◀───────────┘
```

- 一个 Rust 进程同时承担「控制端」和「被控端」，和 Electron 版一样，主窗口里既能看本机 ID/验证码，又能连别人。
- **控制端（M1/M2）**：看画面这件事完全交给 WebView 里的 JS WebRTC（复用 `viewer.js`），Rust 只负责信令、认证、fmac、剪贴板/窗口等原生能力。这样 Rust 控制端天然能连 Electron 被控端（Chromium 默认发 VP8，WKWebView/WebView2 都能解）。
  **M3 起默认改为原生模式**：PeerConnection 移到 Rust（webrtc-rs answerer），Rust 收流、解码（VideoToolbox / Media Foundation / libvpx）、Metal / D3D11 直接渲染在 WebView 下面，viewer.js 经 bridge 的 NativePeer 垫片原样复用；上面这种 WebView 播放保留为兼容模式和降级路径（§18）。
- **被控端**：抓屏、编码、WebRTC、注入全部原生 Rust，不再需要 Electron 的隐藏 host 窗口。被控时主窗口可以关掉（销毁 WebView），只剩 Rust 进程。
- **信令和认证**都在 Rust 核心，渲染层拿不到会话密钥 K，与 Electron 版「都在主进程」的安全边界一致。

### 1.1 四种组合都必须能连

| 控制端 \ 被控端 | Electron 被控端 | Rust 被控端 |
|---|---|---|
| Electron 控制端 | 现状 | Chromium 解 Rust 发的 H.264（M1 通认证，M2 出画面） |
| Rust 控制端（WKWebView / WebView2） | M1 即可全功能（画面由 Electron 发） | M2 起 |
| 手机端（Capacitor WebView，以后） | 同上 | 同上 |

## 2. 目录与 crate 划分

```
desktop/
  SPEC-RS.md
  Cargo.toml                # workspace，统一锁版本（webrtc = "=0.21.2" 等 0.x 依赖一律用 = 锁定）
  Cargo.lock                # 提交
  rust-toolchain.toml       # 固定 stable 版本，CI 与本机一致
  package.json              # 只放 @tauri-apps/cli 2.13.x 和 scripts（sync-ui、e2e），不引入前端框架
  testdata/
    auth-vectors.json       # 已有：由 src/main/auth.js 真实导出生成
    gen-auth-vectors.js     # 已有
    gen-misc-vectors.js     # 新增：文件名清理、keymap 码表、ABR 规则、剪贴板限长的向量（同样直接调 Electron 源码生成）
    misc-vectors.json
  crates/
    ppdesk-proto/           # 纯数据：信令消息、signal.data、DataChannel 消息的 serde 类型；结束原因常量；各种上限常量
    ppdesk-auth/            # SPAKE2、normalizeCode、sdpFingerprints、fingerprintMac、safeEqualHex；无 IO
    ppdesk-signal/          # WebSocket 信令客户端：连接/心跳/指数退避重连/pendingByes/presence/ice-refresh
    ppdesk-capture/         # trait Capturer + mac::Sck、win::Dxgi、win::Gdi、fake::FakeScreen；显示器枚举
    ppdesk-codec/           # trait Encoder + mac::VideoToolbox、win::MediaFoundation、soft::OpenH264；color（yuv crate）
    ppdesk-input/           # trait Injector + mac::CgEvent、win::SendInput、fake::FakeInput（写 input-log.jsonl）；keymap
    ppdesk-host/            # 被控端会话：webrtc-rs PC、视频发送任务（限速）、ctrl/file/input 通道处理、光标同步、ABR、剪贴板轮询、文件接收
    ppdesk-core/            # Store(config.json)、AppState、SessionManager（控制端 + 被控端会话路由、计时器、锁定）、日志、devflags
  src-tauri/                # Tauri 2 应用壳：commands.rs（桥接全表）、windows.rs、tray.rs、overlay.rs、confirm.rs、build.rs、tauri.conf.json、capabilities/*.json
  ui/                       # 前端：由 scripts/sync-ui.mjs 从 ../src/renderer 同步，加 bridge/ppdesk-bridge.js；生成物不手改
    bridge/ppdesk-bridge.js # 唯一手写的前端文件：按窗口类型实现 window.ppdesk
  scripts/
    sync-ui.mjs             # 复制 app/viewer/overlay/common/assets，给每个 html 在业务脚本前插入 bridge 脚本
    check-size.mjs          # CI 体积检查
  tests/e2e/                # 互通 e2e（node + playwright 驱动 Electron 一侧；Rust 一侧用 §12.2 的 e2e 钩子）
```

原则：
- `ppdesk-proto`、`ppdesk-auth` 不依赖 tokio、不依赖平台，`cargo test` 在任何机器上都能跑。
- 平台代码只出现在 `capture`、`codec`、`input` 和 `src-tauri` 的少量权限/窗口代码里，用 `#[cfg(target_os = ...)]` 隔开；每个 trait 都有 fake 实现，供测试模式和单测使用。
- 过渡期 `ui/` 是生成物：Electron 和 Rust 共用 `src/renderer` 一份源码。M6 下线 Electron 后再把 `src/renderer` 移进 `desktop/ui` 作为唯一源码。
- 对 `src/renderer` 的改动只允许「两边都兼容」的小改（例如 WebKit 统计字段兼容），不允许为 Rust 版分叉业务逻辑。

### 2.1 主要依赖（版本以调研时为准，落地时用 `=` 锁定）

| 用途 | crate | 备注 |
|---|---|---|
| 应用壳 | tauri 2.13（features: tray-icon）、tauri-build | 不用 Tauri 3 alpha |
| 插件 | tauri-plugin-single-instance 2.5、autostart 2.7、dialog 2.9；updater 2.14（M6 之后可选） | |
| 异步 | tokio（与 Tauri 共用 `tauri::async_runtime`） | |
| WebRTC | webrtc 0.21.2（tokio + ring） | 实验：两端互连、DataChannel 16KB 消息、fmac 一致 |
| 信令 | tokio-tungstenite + rustls + rustls-platform-verifier | 走系统证书，兼容企业代理根证书 |
| 认证 | num-bigint（modpow）、sha2、hmac、subtle、rand/getrandom | 不用任何 spake2 crate |
| mac 抓屏 | screencapturekit 12（macos_13_0 特性）；备选 objc2-screen-capture-kit 0.3.2 | 最低 macOS 12.3 |
| mac 编码 | objc2-video-toolbox / objc2-core-video / objc2-core-media 0.3.2 | |
| Windows | windows 0.101（Dxgi、Direct3D11、Gdi、MediaFoundation、Com、RemoteDesktop、HiDpi、Input_KeyboardAndMouse 等特性） | 微软官方，MIT |
| 软件编码 | openh264 0.9.10，**libloading 特性**，不开 source 特性 | 专利原因，见 §4.3 |
| 色彩转换 | yuv 0.8 | 只在 GDI/openh264 路径用 |
| 剪贴板 | arboard | 只做文本 |
| 日志 | tracing + tracing-subscriber + 自写滚动文件 writer | §11 |
| 其它 | serde/serde_json、uuid、regex、dirs | |

注入不用 enigo：现有协议按 `KeyboardEvent.code` 注入，还需要控制 mac 的 clickState 和修饰键 flags，直接调 CGEvent / SendInput 更准、依赖更少（§6）。

## 3. 线程与异步模型

```
主线程（Tauri/tao 事件循环，AppKit / Win32 消息）
  窗口、托盘、菜单、对话框、悬浮条；mac 的 TCC 权限查询
tokio 多线程运行时（tauri::async_runtime，worker 数 = min(4, CPU 核数)）
  SignalClient 任务（1 个）：读写 WebSocket，心跳 25s、60s 无消息断开重连
  SessionManager 任务（1 个，actor）：唯一持有全部会话状态，所有事件经 mpsc 投递给它，避免锁
  每个被控会话：
    HostSession 任务：webrtc-rs PC 回调 → 会话 actor；计时器（ice-timeout 45s、network-lost 10s…）
    VideoSender 任务：从编码器 mpsc 收 EncodedFrame → TrackLocalStaticSample::write_sample
    Rtcp 任务：收 PLI/FIR → 请求 IDR；读 GCC 目标码率 / RR 丢包与 RTT → ABR
    Ctrl 通道任务、File 通道任务（文件写盘用 tokio::fs，按 1MB 批量）
  剪贴板轮询任务（被控会话存在时每 1s 一次，arboard 调用放 spawn_blocking）
专用 OS 线程（不放进 tokio，避免阻塞 worker）
  抓屏：mac 由 SCK 自己的 dispatch queue 回调；Windows 每个显示器一个线程（COM MTA，AcquireNextFrame 阻塞等待）
  编码：每个被控会话一个编码线程（VT 是回调式，回调在 VT 内部线程；MF 异步 MFT 用事件循环线程；openh264 同步调用）
  注入：一个注入线程 + 有界队列；队列中连续的 mm 合并只留最后一个（与 input.js 一致）
```

- **帧传递一律「最新帧优先」**：抓屏 → 编码之间用容量 1 的槽（`tokio::sync::watch` 或 `ArcSwapOption`），编码跟不上就丢旧帧，绝不排队累积延迟。编码 → 发送用容量 4 的 mpsc，满了丢非关键帧并请求 IDR。
- **抓屏按显示器共享，编码按会话独立**：最多 3 个被控会话可能看同一块屏，`CaptureHub` 按 displayId 引用计数，每个会话有自己的编码器（码率、关键帧按各自网络调）。
- 跨线程的原生对象（CVPixelBuffer、ID3D11Texture2D）用带 `unsafe impl Send` 的薄包装，生命周期由引用计数（CFRetain / COM AddRef）保证，写清楚安全前提。
- SessionManager 是 actor：外部（Tauri command、信令、PC 回调、计时器）都只发消息，不直接改状态。这对应 Electron 版 `session-manager.js` 单线程事件循环的语义，便于逐条对照移植。

## 4. 被控端视频管线

```
Capturer ──Frame{pixel, w, h, ts, display}──▶ [latest 槽] ──▶ Encoder ──EncodedFrame{nalus, key, ts}──▶ VideoSender ──RTP──▶ 对端
   ▲ 显示器切换 / 分辨率 / fps                        ▲ set_bitrate / force_idr                      ▲ PLI/FIR、GCC、RR
   └──────────────────────── HostSession（画质档位、ABR、显示器选择）────────────────────────────────┘
```

### 4.1 抓屏

**macOS：ScreenCaptureKit**
- 每个被抓显示器一个 `SCStream`，`SCContentFilter(display, excludingWindows: [])`；显示器切换用 `update_content_filter`，失败再重建 stream。
- 像素格式 `420v`（NV12，video range），直接交给 VideoToolbox，**全程不做颜色转换**。
- `width/height` 直接设成按画质档位缩放后的像素尺寸（GPU 缩放，免费），`scalesToFit = true`；HiDPI：按显示器原生像素计算，长边上限由档位决定。
- `minimumFrameInterval = 1/fps`（smooth/balanced 30，hd 60），`queueDepth = 3`（**M3-A 改为 6**，见 §18.15 A3），`showsCursor = true`（光标画进画面；**M3-A 改为 false**，光标经 `cur` 消息同步，见 §18.9）。
- 画面静止时 SCK 只回调 `Idle` 状态、不带图像：保留最后一帧的 CVPixelBuffer（retain），用于 PLI 到来或新会话加入时补发 IDR；静止期间不发帧（浏览器保持最后一帧）。
- 权限：启动抓屏前 `CGPreflightScreenCaptureAccess()`；拒绝时会话以 `capture-failed` 结束，并给控制端 toast 说明原因。
- 链接：screencapturekit 内部桥接 Swift。`src-tauri/build.rs` 在检测到只有 Command Line Tools 时补：
  ```
  cargo:rustc-link-search=native=/Library/Developer/CommandLineTools/usr/lib/swift/macosx
  cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift
  ```
  有 Xcode 时（CI）按 Xcode 工具链路径处理；两种都做存在性判断。

**Windows：DXGI Desktop Duplication，GDI 兜底**
- 进程 DPI 感知设为 Per-Monitor V2（Tauri/tao 默认如此，启动时再确认一次），所有坐标用物理像素。
- 主路径：枚举 `IDXGIOutput1` → `DuplicateOutput` → `AcquireNextFrame(timeout=1/fps)`；GPU 纹理用 D3D11 Video Processor 一步完成缩放 + BGRA→NV12，直接喂硬件 MFT，不回读 CPU。
- 错误处理：`WAIT_TIMEOUT` 视为画面静止；`DXGI_ERROR_ACCESS_LOST`（UAC、锁屏、切换桌面、分辨率变化）重建 duplication；连续失败 3 秒切 GDI。
- 光标：Desktop Duplication 不带光标。用 `GetFramePointerShape` 取形状，原设计是合成进帧（GDI 路径 `DrawIconEx`），M2 实现为 CPU 合成；**M3-A 改为不合成**：抓屏不带光标，位置与形状经 `cur` 消息同步（§18.9，协议不变）。
- GDI 兜底条件：`GetSystemMetrics(SM_REMOTESESSION)` 为真，或 `DuplicateOutput` 失败。`BitBlt(SRCCOPY|CAPTUREBLT)` 抓目标显示器区域 → yuv 转 I420/NV12 → MF 或 openh264。GDI 路径自动把 fps 降到 15、宽度上限 1280（CPU 预算）。
- **RDP 已知坑**：RDP 断开或最小化后没有桌面可抓。检测到「当前会话是 RDP 且处于断开状态」或 BitBlt 全黑/失败时，会话以 `capture-failed` 结束，toast 提示「对方通过远程桌面登录且已断开，无可抓取的画面」；主界面「检查权限」给出 `tscon <会话id> /dest:console` 的说明（需要管理员，PP远程不自动执行）。
- UAC 安全桌面、登录界面抓不到（需要 SYSTEM 服务），第一期不做，沿用 Electron 版的 UAC 提示 toast。

**测试模式 FakeScreen**（等价于 `PPDESK_FAKE_SCREEN=1`）
- 不抓真实屏幕，生成 1280×720 NV12 帧，30fps：画时间戳文字、移动方块，**左上角画一行 64 位「时间条码」**（被控端单调时钟毫秒数，黑白块编码），供延迟测量。
- `displays` 返回一个假显示器 `{id:'fake-1', name:'Fake Display', width:1280, height:720, primary:true}`，与 Electron 版字段完全相同（现有 e2e 断言 `displayId === 'fake-1'`、中心点 `px=640, py=360`）。
- FakeScreen 走真实编码器（mac VT、win MF/openh264），这样测试模式也覆盖编码和发送。

### 4.2 编码

统一接口：

```rust
trait Encoder: Send {
    fn encode(&mut self, frame: &Frame, force_idr: bool) -> Result<()>;   // 输出经回调/通道异步给出
    fn set_rate(&mut self, bitrate_bps: u32, fps: u32);
    fn reconfigure(&mut self, width: u32, height: u32);                    // 显示器切换、画质换档
    fn info(&self) -> EncoderInfo;                                         // 名称、硬件与否、profile
}
```

- 输出统一为 Annex-B NAL 序列；每个 IDR 前必须带 SPS/PPS（VT 的 avcC 参数集要自己转成 Annex-B 插在 IDR 前）。
- **GOP 无限长**，只在以下情况出 IDR：会话开始、收到 PLI/FIR、显示器切换、分辨率变化、编码器重建。IDR 最多 500ms 一次（合并重复请求）。不做周期关键帧（与 Chromium 行为一致，省带宽）。
- **macOS：VideoToolbox**：`kCMVideoCodecType_H264`，`ProfileLevel = ConstrainedBaseline_AutoLevel`，`RealTime = true`，`AllowFrameReordering = false`，编码器规格里开 `EnableLowLatencyRateControl` 和 `RequireHardwareAcceleratedVideoEncoder`（失败再去掉硬件要求重试，VT 软件编码兜底）。`AverageBitRate` + `DataRateLimits` 控码率和关键帧尺寸（原型首帧约 330KB，用 DataRateLimits 把单秒峰值压到目标码率 1.5 倍以内）。**M2 实测（`examples/encperf.rs idr`，合成文字桌面）：低延迟码控下 DataRateLimits / MinAllowedFrameQP / MaxAllowedFrameQP 都压不住 IDR，IDR 大小几乎不随目标码率变化**——720p 在 300k / 2M / 5M 时分别为 107 / 147 / 196KB，1080p 为 154 / 168 / 230KB（关掉低延迟码控时 300k 下只有 25–40KB，编码耗时相近，但没有真实屏幕验证，暂不改）；所以 PLI 引起的 IDR 另按大小限流（§4.6）。`PrioritizeEncodingSpeedOverQuality` 在低延迟码控下返回 -12900，不设。原型实测 1080p30：编码中位 5.8ms、p95 6.3ms，进程 CPU 约 3%。
- **Windows：Media Foundation**：`MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE|SORTANDFILTER)` 找 NVENC/QSV/AMF；硬件 MFT 是异步的，先设 `MF_TRANSFORM_ASYNC_UNLOCK`，用 `IMFMediaEventGenerator` 事件循环收发；`ICodecAPI` 设 `AVLowLatencyMode=TRUE`、`AVEncCommonRateControlMode=CBR`、`AVEncMPVGOPSize=0`、`AVEncVideoForceKeyFrame`（强制 IDR）、`AVEncCommonMeanBitRate`（动态改码率）；profile 优先 Constrained Baseline，厂商不支持时用 Main/High 并在 offer 里声明（§4.5）。
- **编码器选择顺序**：mac：VT 硬件 → VT 软件。Windows：硬件 MFT → Microsoft 软件 MFT（Windows N/Server 可能没有）→ openh264（按需下载）。选择结果和失败原因写日志，并在 `abr` 之外的 toast 里不打扰用户。

### 4.3 软件编码兜底 openh264 与专利

- `openh264` crate 用 `libloading` 特性：首次需要时从 `ciscobinary.openh264.org` 下载 Cisco 官方二进制到 `<userData>/codecs/`，用 crate 内置的 sha256 校验；**CI 和发布包都不开 `source` 特性**，安装包里不带 openh264。
- 原因：OpenH264 源码是 BSD-2，与 MIT 兼容；但 Cisco 代付 H.264 专利费只覆盖用户从 Cisco 服务器下载的那份二进制。把源码编进安装包等于发行方自己承担 AVC 专利池风险。硬件编码器（VT、GPU 厂商 MFT）的专利费已由系统/厂商覆盖，所以优先硬件。
- 参数：`usage = ScreenContentRealTime`，单线程；1080p 转换 + 编码约 9ms/帧（M5 Max），老机器可能翻倍，因此 openh264 路径默认宽度上限 1280、fps 上限 30。
- 测试代码（dev-dependencies）可以开 `source` 特性做解码校验，不进发布包。

### 4.4 色彩

- mac 路径全程 NV12 video range（BT.709 limited），VT 写 VUI；Windows GPU 路径由 Video Processor 指定输出色彩空间 BT.709 limited，MFT 写 VUI。
- CPU 路径（GDI、openh264）用 `yuv` crate：BGRA→I420 1080p 约 0.7ms。矩阵和范围必须与编码器写进 VUI 的一致（BT.709 limited），单测用色块帧编码后解码比对（误差 ≤ 3）。

### 4.5 WebRTC 发送（webrtc-rs 0.21.2）

- **被控端始终是 offerer**（与 host.js:701 一致）。顺序：先 `add_transceiver_from_track(video, direction=sendonly)`（不用 `add_track`，它会生成 sendrecv，浏览器可能回空的反向流），再按顺序建 `ctrl`、`file` 两个 DataChannel（ordered、可靠、带内协商，即不设 negotiated/id）。
- **只注册 H.264**：PT 102，`level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f`。编码器只能出 Main/High 时改为 `640c1f`（同样 packetization-mode=1）。offer 前就确定编码器，offer 里只放编码器能出的规格。分辨率超过 level 3.1 时依赖 `level-asymmetry-allowed`，M2 在 Chromium、WKWebView、WebView2 上实测 1080p/1440p 能解；不行就按分辨率改 level（1080p30 用 `42e028`，1080p60 用 `42e02a`）。
- 不提供 VP8（Rust 端没有 VP8 编码器，加 libvpx 会增加体积）；Windows N 版缺 H.264 解码时的处理见 §16。
- 拦截器：`register_default_interceptors`（NACK、RTCP 报告、TWCC 接收端）+ `configure_congestion_control(Gcc, Twcc)` + 自写的 `KeyframeRequestInterceptor`（参照官方 rtcp-processing 示例，把 PLI 和 FIR 都标记 DeliverToApplication；WebKit 有时只发 FIR）。RTX 第一期不依赖，靠 NACK 普通重传。
- 写帧：`TrackLocalStaticSample::write_sample(ssrc, pt, &Sample{data, timestamp, duration, ..}, &[])`，RTP 时间戳取抓屏时间（90kHz），不是编码完成时间。
- mDNS 保持默认 `MulticastDnsMode::QueryOnly`：WKWebView/WebView2/Chromium 都把本机地址隐藏成 `.local`，Rust 端必须能解析，局域网才能直连。
- ICE 服务器：用服务器下发的 `iceServers`（最多 16 条）。**webrtc-rs 不支持 TURN over TCP/TLS**（`turn_relayer.rs` 会跳过 `turns:` 和 `transport=tcp`），被控端只用 `stun:` 和 `turn:...?transport=udp`；控制端 WebView 照常用全部地址（含 `turns:443`）。风险见 §16。
- 候选：`{kind:'ice', candidate}` 按 `RTCIceCandidateInit` 驼峰 JSON 发（`candidate, sdpMid, sdpMLineIndex, usernameFragment`）；end-of-candidates 不发；setRemoteDescription 之前到达的远端候选先排队。

### 4.6 帧率、码率、关键帧、多显示器、弱网

**画质档位**（与 rtc-common.js 完全相同，常量放 ppdesk-proto 并由 misc-vectors 校验）：

| 档位 | 码率上限 | fps | 宽度上限 | 实现 |
|---|---|---|---|---|
| smooth | 2 Mbps | 30 | 1280 | 抓屏即按宽度缩放；码控偏帧率 |
| balanced | 5 Mbps | 30 | 1920 | |
| hd | 12 Mbps | 60 | 不限 | SCK minimumFrameInterval=1/60 |

- 默认档位来自 getSession 的 `quality`（即 config 的 defaultQuality），控制端在 ctrl 打开时会先发一次 `{t:'quality'}`。
- **目标码率 = min(档位上限, GCC 估计, 丢包规则码率)**，每 500ms 设给编码器（变化 <5% 不设）。
  *实现现状*：只用了下面的丢包规则（webrtc-rs 的 GCC 未启用），读 OutboundRtp.packets_sent 和 RemoteInboundRtp.packets_lost；`PPDESK_FAKE_LOSS` 可在发送端模拟丢帧验证。
- **丢包规则**（照搬 host.js，2s 一次，作为 GCC 之外的兜底，保证弱网表现不差于 Electron 版）：用 RTCP RR 的累计丢包和发送包数算区间丢包率，发包 <20 个不判断；丢包 >5% 降到 ×0.7，下限 `min(ceiling, max(300k, ceiling×10%))`；<1% 持续 10s 后每次回升 ceiling×10%；1%–5% 保持并重新计时。用户换档从新上限重新开始；切换显示器保留当前码率。
- 码率变化时发 `{t:'abr', auto: bitrate<ceiling, bitrate, ceiling, loss: 三位小数|null, rtt: ms|null}`，字段与 host.js 一致；用户换档时若之前处于自动降码率也发一次。
- **关键帧请求**：PLI/FIR → `request_idr_throttled`：除 500ms 内合并外，距上一个 IDR 还要过「上一个 IDR 按当前目标码率发完的时间」（封顶 3s）。否则弱网下码率已降到 300k 时每 500ms 一个上百 KB 的 IDR，实测实际码率是目标的 6 倍（噪声画面 19 倍），降码率无效；连上、切换抓屏、本地丢了编码帧仍立即出 IDR；新会话第一帧、显示器切换、换档导致分辨率变化都强制 IDR。画面静止时收到 PLI，用保留的最后一帧编 IDR。
- **多显示器**：ctrl 打开时发 `{t:'displays', list:[{id, name, width, height, primary}], current}`，宽高为物理像素，主显示器排第一，没有抓屏源的显示器过滤掉。收到 `{t:'switch-display', id}`：先 release-all，切换 CaptureHub 订阅，编码器 reconfigure + IDR，再发一次 displays。mac 的 id 用 CGDirectDisplayID 的十进制字符串；Windows 用输出设备名的稳定哈希；只要求会话内一致。
- **弱网**：除码率外，丢包 >10% 持续 6s 时把 fps 降到档位的一半、宽度降一档（1920→1280）；恢复条件同码率回升。这一条是 Rust 版新增的行为，不改协议，只影响 `abr` 数值。

### 4.7 延迟预算与优化

| 环节 | 30fps | 60fps（hd） |
|---|---|---|
| 抓屏等待（帧间隔内随机） | 0–33ms | 0–16ms |
| 编码（VT 硬件 / openh264） | ~6ms / ~9ms | 同左 |
| 发送排队（pacer） | 0–5ms（要实测，大 IDR 时更高） | 同左 |
| 网络单程 | 局域网 1–5ms | 同左 |
| 接收抖动缓冲（viewer.js 已设 0） | 10–30ms | 10–20ms |
| 解码 + 显示 | 10–20ms | 8–16ms |
| **合计（局域网）** | **约 40–70ms** | **约 30–50ms** |

优化项：RTP 时间戳用抓屏时刻；编码完成立即写 track，不攒帧；GCC pacer 的突发系数调大或关键帧时允许突发；IDR 尺寸用 DataRateLimits 限制。M2 用时间条码测「被控端抓屏时刻 → 控制端画面出现」的中位数和 p95，和 Electron 版同场对比。

## 5. 控制端：WebView 复用 viewer.js 与 Tauri 桥接

### 5.1 复用方式

- `scripts/sync-ui.mjs` 把 `src/renderer/{app,viewer,overlay,common,assets}` 复制到 `desktop/ui/`，在每个 html 的第一个业务脚本前插入 `<script src="/bridge/ppdesk-bridge.js"></script>`。不改 viewer.js/app.js/overlay.js 的业务代码。
- Tauri 配置 `withGlobalTauri: true`（不引入打包器），bridge 用 `window.__TAURI__.core.invoke` 和 `window.__TAURI__.event.listen`。
- 同步属性（`platform`、窗口类型、connId、peerId、isFakeScreen）由 Rust 在创建窗口时用 `initialization_script` 注入 `window.__PPDESK_BOOT__`，bridge 据此组装 `window.ppdesk`，保证页面脚本执行时就能读到。
- 窗口 label：`main`、`viewer-<connId>`（connId 是 UUID，字符合法）、`overlay`、`confirm-<connId>`。事件一律 `emit_to(label, ...)` 定向发送，不广播。
- **安全边界**：Tauri capabilities 按 label 授权命令——`main` 只能调 `app_*`；`viewer-*` 只能调 `viewer_*`、`session_*`、`clip_*`；`overlay` 只能调 `overlay_*`。所有命令在 Rust 里按 Electron 主进程的规则校验参数（长度、类型、允许的 kind）。CSP 与 Electron 版相同：`default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob: mediastream:; style-src 'self' 'unsafe-inline'`（另加 Tauri IPC 需要的 `connect-src ipc: http://ipc.localhost`）。
- 文件拖放：viewer 窗口设 `dragDropEnabled: false`，让 HTML5 drop 拿到 `File` 对象。rtc-common.js 用 `file.slice().arrayBuffer()` 读文件，不需要路径，`getPathForFile` 返回 `''`（现有页面代码没有用到它的返回值）。
- WebKit 兼容：rtc-common.js 的统计代码在 WKWebView 上字段较少（如 `remote-inbound-rtp`、`framesDecoded`），缺失时显示 `—`，不能抛异常。这是对 `src/renderer` 的兼容小改，Electron 版行为不变。`<video>` 保持 `muted playsinline autoplay`。

### 5.2 window.ppdesk 桥接全表

**主窗口（对应 app-preload.js）**

| window.ppdesk | Tauri 实现 | 说明 / 校验 |
|---|---|---|
| `platform` | boot 注入 | `'mac'\|'win'\|'linux'` |
| `getState()` | `invoke('app_get_state')` | 返回 AppState，字段与 Electron 完全一致：`deviceId, deviceName, platform, online, serverUrl, serverUrlLocked, serverInsecure, serverSecure, serverError, allowRemote, verifyMode, tempCode, hasFixedPassword, refreshAfterSession, requireConfirm, launchAtLogin, defaultQuality, activeSessions[{connId, role, peerId, peerName, startedAt}], hostLockedUntil, version` |
| `onState(cb)` | `listen('app:state')` | 返回取消订阅函数；Rust 端同一 tick 内多次变化合并成一次推送（16ms 去抖） |
| `setAllowRemote(bool)` | `invoke('app_set_allow_remote')` | 关闭时按 SPEC 结束会话（host-disabled / disabled） |
| `setVerifyMode(mode)` | `invoke('app_set_verify_mode')` | `temp\|fixed\|both` |
| `refreshTempCode()` | `invoke('app_refresh_temp_code')` | 8 位，字符集 `ABCDEFGHJKLMNPQRSTUVWXYZ23456789`，OsRng 均匀取 |
| `setFixedPassword(pw)` | `invoke('app_set_fixed_password')` | 返回 `{ok, error?}`；空串清除；6–32 位 `[\x21-\x7e]`；只设固定密码时把 verifyMode 改为 both（与 0.1.1 行为一致） |
| `setSettings(obj)` | `invoke('app_set_settings')` | 非法参数 reject（等价于抛异常）；deviceName 截 64 且非空；serverUrl 必须 ws/wss，变化则重连（PPDESK_SERVER 锁定时不重连）；改名在线时发 rename；launchAtLogin 调 autostart 插件 |
| `connect(id)` | `invoke('app_connect')` | 返回 `{ok, error?}`，错误文案逐字照搬（「设备 ID 应为 9 位数字」等）；同一 peer 已有窗口则聚焦 |
| `getDevices()` | `invoke('app_get_devices')` | 先发 presence，最多等 1.5s |
| `setDeviceFavorite / setDeviceRemark / removeDevice` | `invoke('app_device_*')` | remark ≤200 字符输入，trim 后截 64 |
| `copyText(text)` | `invoke('app_copy_text')` | ≤4MB |
| `openExternal(url)` | `invoke('app_open_external')` | 只允许 https |
| `checkPermissions()` | `invoke('app_check_permissions')` | mac `{screen, accessibility}`；Windows 真抓一帧：`{screen:'granted'\|'denied', accessibility:true, captureOk}` |
| `openPermissionSettings(kind)` | `invoke('app_open_permission_settings')` | mac 打开「隐私与安全性」对应面板 |
| `quit()` | `invoke('app_quit')` | |

**控制端窗口（对应 viewer-preload.js）**

| window.ppdesk | Tauri 实现 | 说明 |
|---|---|---|
| `platform` | boot 注入 | |
| `getSession()` | `invoke('viewer_get_session')` | `{connId, peerId, peerName, peerPlatform, iceServers, defaultQuality}`，按调用窗口的 label 找会话 |
| `submitCode(code)` | `invoke('viewer_submit_code')` | ≤64 字符、trim 非空；Rust 算 viewerRespond 后清空 nonce（每个 challenge 只能交一次） |
| `sendSignal(data)` | `invoke('session_send_signal')` | 只允许 `answer/ice/hangup`，序列化 ≤60KB，kind ≤32；answer 由 Rust 附加 fmac |
| `onSignal(cb)` | `listen('session:signal')` 之后 `invoke('session_subscribe')` | 先注册监听再通知 Rust 开始投递，补发订阅前缓存的消息（最多 500 条）；返回取消函数 |
| `close(reason)` | `invoke('viewer_close')` | 远控进行中用户关窗先弹确认（dialog 插件） |
| `ended(reason)` | `invoke('viewer_ended')` | Rust 发 bye，窗口保留 |
| `setCaptureKeys(bool)` | `invoke('viewer_set_capture_keys')` | true 时重建 mac 应用菜单，去掉 ⌘Q/⌘W/⌘H/⌘M 等加速键，让按键进到页面；false 恢复 |
| `setTitle(str)` | `invoke('viewer_set_title')` | ≤200 |
| `readClipboard() / writeClipboard(text)` | `invoke('clip_read' / 'clip_write')` | arboard；读取超 4MB 返回 '' |
| `setFullScreen(bool) / isFullScreen()` | `invoke('viewer_set_full_screen' / 'viewer_is_full_screen')` | |
| `onWindowFocus(cb)` | `listen('viewer:focus')` | Rust 在 WindowEvent::Focused(true) 时定向发送 |
| `rememberDevice(dev)` | `invoke('viewer_remember')` | 最多 200 台，收藏优先保留 |
| `getPathForFile(file)` | 本地返回 `''` | 见 5.1 |

- **重新连接**：viewer.js 的「重新连接」靠页面重新加载。Rust 用 `on_page_load(PageLoadEvent::Finished)` 给每个 viewer 窗口计数，第二次及以后完成加载时：旧会话发 bye `reconnect`，用新 connId 重新 connect，并更新 boot 信息（窗口 label 不变，内部维护 label→当前 connId 映射）。

**悬浮条（对应 overlay-preload.js）**

| window.ppdesk | Tauri 实现 |
|---|---|
| `onSessions(cb)` | `listen('overlay:sessions')`，内容 `[{connId, peerId, peerName, peerPlatform, startedAt}]` |
| `getSessions()` | `invoke('overlay_get_sessions')` |
| `disconnect(connId\|'all')` | `invoke('overlay_disconnect')`，结束原因 `host-disconnected` |

悬浮条窗口：560×48，屏幕顶部居中，y = 工作区顶部 + 8；无边框、透明（mac 需 `macOSPrivateApi: true`）、置顶、不进任务栏、所有桌面空间可见；只列 active 且 ready 的会话。

**被控端隐藏窗口（host-preload）**：Rust 版不再需要，语义由 `ppdesk-host` 原生实现：`getDisplays`、`input`、`saveFile*`、`sessionReady`（显示悬浮条；Windows 首次 ready 且非管理员时发 UAC 提示 toast）、`isFakeScreen`。

**被控端确认框**（requireConfirm）：用一个小的置顶 Tauri 窗口 `confirm-<connId>`（自带 30 秒倒计时，超时按拒绝），而不是系统对话框，因为系统对话框没法在超时后自动关闭。文案「设备 XXX 请求远程控制本机，是否允许？」。测试模式 `PPDESK_AUTO_ACCEPT=1` 时直接同意。

## 6. 信令与认证（字节级兼容要点）

完整协议见调研的「协议精确提取」，下面只列 Rust 实现最容易出错的地方。实现以 Electron 源码为准，逐函数对照移植：`signaling.js → ppdesk-signal`，`auth.js → ppdesk-auth`，`session-manager.js → ppdesk-core::session`。

### 6.1 信令客户端
- 地址优先级：`PPDESK_SERVER` 环境变量 > config.json `serverUrl` > `wss://desk.prompt2app.dev`；环境变量生效时 `serverUrlLocked=true`。
- 只发 JSON 文本帧；序列化后 UTF-8 >64KB 的消息丢弃并记日志。连接超时 15s。
- `register` 只在 deviceId 和 deviceKey 都有时才带；收到 `registered` 时 id/key 变了就写回 config.json；退避重置为 1s。
- 心跳：25s 发 `{type:'ping'}`；60s 内没收到任何消息就主动断开重连。重连退避 1s→2s→4s…上限 30s。
- `kicked`：不再重连，状态「本机 ID 已在其他地方登录」，结束全部会话（reason `kicked`，不发 bye）。
- presence：每 30s、注册成功后、getDevices 时各发一次（≤200 个）。ice-refresh：只在有 iceTtl 时安排，延迟 `max(60s, iceTtl×1000/2)`。
- 断线时：未 active 的控制端会话给 viewer 投递 `{kind:'connect-error', reason:'server-offline'}` 并结束；未 active 的被控会话直接结束（不发 bye）；active 会话保留。离线期间的 bye 进 pendingByes（≤100），重新注册后补发，再对每个进行中的被控会话补发 `session-active`。
- 收到 `signal` 时校验 `msg.from` 等于会话对端 ID，不等就丢弃。
- JSON 解析用 serde 的「宽松」模式：未知字段忽略，缺字段按 Electron 的默认值处理；**发出的 JSON 字段名、取值与 Electron 完全相同**（ppdesk-proto 的类型用 `#[serde(rename_all = "camelCase")]` 并逐个核对，例如 `deviceId`、`connId`、`iceTtl`、`sdpMLineIndex`）。

### 6.2 SPAKE2（ppdesk-auth）
- 群：RFC 3526 group 14 的 p，q=(p−1)/2，g=2。`hashToGroup(label)`：`sha512(utf8(label+'|'+i))`，i=0..4 拼成 320 字节，大端整数 mod p 再平方 mod p。M、N 的标签为 `PPDesk SPAKE2 M v1` / `PPDesk SPAKE2 N v1`，结果与向量 `group.M/N` 比对。
- `normalizeCode`：temp 去掉所有 JS `\s` 空白（Rust 用 `char::is_whitespace` 并补上 JS `\s` 有而 Rust 没有的 `\u{FEFF}`，以向量为准）后 `to_uppercase()`（ß→SS）；fixed 只去首尾 JS 空白，区分大小写。
- `w = BE(sha512(utf8('PPDesk-pw|'+type+'|'+code))) mod q`。随机标量 = BE(40 个 OsRng 字节) mod q，≤1 重取。
- `X = g^x·M^w`，`Y = g^y·N^w`，控制端 `Z = (Y·N^(q−w))^x`，被控端 `Z = (X·M^(q−w))^y`，全部 mod p。
- `K = sha256(utf8(join('|', ['PPDesk-SPAKE2-v1', type, nonce, hostId, viewerId, hex512(X), hex512(Y), hex512(Z), hex(w)])))`：**群元素一律重新编码成 512 字符小写 hex（左补 0），w 是不补零的小写 hex**（向量 `temp-ok-short-w` 专测这一点）；nonce 原样使用（控制端用收到的字符串）；hostId/viewerId 缺失为空串。
- `tag = hex(HMAC(K,'viewer-confirm'))`，`confirm = hex(HMAC(K,'host-confirm'))`，`fmac = hex(HMAC(K,'fp|'+role+'|'+fps))`，都是 64 字符小写 hex。
- `parseElement`：正好 512 字符、`/^[0-9a-f]+$/i`、1 < x < p−1、x^q mod p == 1。
- `hostVerify`：按 `['temp','fixed']` 顺序遍历被控端有秘密的类型，X 不合法跳过，第一个 tag 匹配的胜出；命中后再确认该码仍在当前可用列表且值未变。
- `safeEqualHex`：两边都是字符串、长度相同、a 是 hex；转小写后用 `subtle::ConstantTimeEq` 比较（对方发大写 tag 也能过）。
- `num-bigint` 的 modpow 不是常数时间；y 每次握手都重新生成，风险可接受，在代码注释里写明。
- 失败计数与锁定：每 connId 最多 5 次；同一控制端 ID 10 分钟失败 10 次锁 10 分钟；全局 10 分钟失败 20 次暂停所有连接 10 分钟（AppState.hostLockedUntil）；成功清该 ID 计数。时钟通过 trait 注入，单测可快进。

### 6.3 fmac 与 SDP
- 指纹提取用与 auth.js 相同的正则（Rust `regex` 多行模式）：`(?m)^a=fingerprint:([A-Za-z0-9-]+)\s+([0-9A-Fa-f:]+)\s*$`，注意 Rust 的 `\s` 与 JS 的差异只影响行尾 `\r`，向量里有 CRLF/LF 用例。
- 每项 `algo小写 + ' ' + 指纹大写`，去重，按字节序排序，`,` 连接；没有指纹返回空，`fingerprintMac` 返回 None（offer 不发、以 `insecure` 结束）。
- 被控端发 offer 时附 fmac（role `offer`）；控制端 Rust 只在 active 状态校验 offer 的 fmac，通过才把 `{kind:'offer', sdp}` 交给 viewer；viewer 的 answer 由 Rust 附 fmac（role `answer`），被控端校验。任一失败 bye `insecure`。
- webrtc-rs 把 `a=fingerprint` 放在会话级，正则同样能取到（实验已验证 Rust 与 Node 计算的 fmac 逐字节一致）。

### 6.4 会话状态机与计时器
逐条照搬调研「二、端到端 signal.data」的时序、名额、计时器和结束原因全集，不在此重复。Rust 实现要求：
- 结束原因用 `ppdesk-proto::Reason` 常量，字符串与 Electron 完全相同（viewer.js 按字符串显示中文文案）。
- 控制端认证通过前只把 `challenge`（去掉 ys）和 `auth-result`（去掉 via/confirm）交给 viewer；`connect-error`、`bye` 本地伪事件照发。
- 每条规则在 `ppdesk-core` 里配一个单测（名额淘汰、2 分钟超时、5 次尝试、锁定、busy、disabled、requireConfirm 超时、kicked、pendingByes）。

## 7. 输入注入与键码映射（ppdesk-input）

- 队列：注入线程 + 有界队列（256），连续 `mm` 合并只留最后一个；注入前补上当前 `displayId`。
- 坐标：`px = bounds.x + min(x·bounds.width, width−1)`，y 同理，四舍五入。mac 的 bounds 用逻辑点（`CGDisplayBounds`），Windows 直接用物理像素矩形（Per-Monitor V2 下不需要 Electron 的 dipToScreenPoint）。
- **macOS（CGEvent）**：`CGEventCreateMouseEvent` / `CGEventCreateKeyboardEvent` + `CGEventPost(kCGHIDEventTap)`。自己维护修饰键状态并设置 `CGEventFlags`。双击：`md` 带 `n≥2` 时给按下和抬起都设 `kCGMouseEventClickState = n`（比 Electron 版「发一次完整双击并吞掉下一个 mu」更准确，但 e2e 观察到的结果相同）。拖动时发 `LeftMouseDragged`。滚轮：`CGEventCreateScrollWheelEvent(pixel)`，量 = `max(1, round(|d|))`，方向保持 `dy>0` 向下。需要「辅助功能」权限，`AXIsProcessTrusted()` 为假时首次注入 toast 提示。
- **Windows（SendInput）**：键盘用扫描码 `KEYEVENTF_SCANCODE`（扩展键加 `KEYEVENTF_EXTENDEDKEY`），与键盘布局无关；多媒体键用 VK。鼠标用 `MOUSEEVENTF_ABSOLUTE|MOUSEEVENTF_VIRTUALDESK`，坐标换算到 0..65535 的虚拟桌面范围。滚轮 `MOUSEEVENTF_WHEEL/HWHEEL`，单位换算 M4 在 win188 上实测，对齐 Electron 版（libnut）的滚动距离。UIPI：非管理员进程无法操作管理员窗口和 UAC 桌面，沿用 UAC 提示 toast。
- **Ctrl+Alt+Del**：被控端是 Windows 且 combo 含 Ctrl+Alt+Delete（或 NumpadDecimal）时忽略，toast「Windows 系统限制，无法远程发送 Ctrl+Alt+Del」。
- **键码表**：`keymap.rs` 是一张静态表 `code → (mac kVK, win scancode+ext, win VK, nut 名)`，覆盖 keymap.js 的全部 code（字母、数字、Numpad、F1–F24、方向、左右修饰键、CapsLock、Fn、编辑键、标点、Numpad 运算、多媒体）。`nut 名` 只用于 FAKE_INPUT 日志的 `mapped` 字段（现有 e2e 断言 `KeyA → 'A'`、`MetaLeft → 'LeftSuper'`）。`gen-misc-vectors.js` 从 keymap.js 导出全部 code 和 nut 名，单测保证一一对应。
- **跨平台修饰键**：控制端 mac → 被控端 win/linux：`MetaLeft/Right → ControlLeft/Right`；反之 `ControlLeft/Right → MetaLeft/Right`。来源平台：combo 用 `evt.fromPlatform`，其它输入用会话的 peerPlatform。
- **combo**：最多 8 个键，顺序按下、逆序抬起。**release-all**：逆序抬起所有按着的键，再抬起所有鼠标键；切换显示器前、ctrl 关闭、会话结束时自动执行。
- **FakeInput**（`PPDESK_FAKE_INPUT=1`）：不注入，逐行追加 JSON 到 `<userData>/input-log.jsonl`，字段与 input.js 的 fakeLog 完全一致：`{ts, connId, t, ...}`，mm 带 `x, y, displayId, px, py`，md/mu 带 `b`（和 `n`），wh 带 `dx, dy`，kd/ku 带 `code, key, mapped`，combo 带 `keys, mapped`（被忽略的带 `ignored:true`），release-all 带 `keys, buttons`。

## 8. 剪贴板（arboard，仅文本）

- 被控端：会话存在时每 1s 读剪贴板；初始值不发；空不发；与上次相同不发；发送成功才记为已同步。
- 控制端：viewer.js 在 ctrl 打开和窗口获得焦点时通过 `readClipboard()` 读并发送，逻辑在页面里，Rust 只提供读写命令。
- 限制：`CLIP_MAX = 204800`。发送前要求字符数 ≤ CLIP_MAX 且 `{t:'clip',text}` 序列化后 UTF-8 ≤ CLIP_MAX，超了 toast 一次「…过大…未同步」；接收方 UTF-8 字节数超限忽略；写入时同步更新 lastClip，防止回声。
- mac 上 arboard 读写放在 spawn_blocking；Windows 剪贴板被别的程序占用时重试 3 次、间隔 50ms。

## 9. 文件传输（file 通道，只做控制端 → 被控端）

- 控制端发送逻辑在 rtc-common.js（WebView 里），不变：`file-start` → 16KB 二进制分片（每次读 1MB，bufferedAmount >1MB 等 low=256KB）→ `file-end`；收到 `file-pause/file-resume` 暂停/继续；多文件串行。
- 被控端 Rust 接收：
  - 新 `file-start` 到达时中止当前未完成的文件。
  - 分片攒到约 1MB（1MB−16KB）批量写盘；待写入超过 8MB 回 `{t:'file-pause'}`，降到 2MB 以下回 `{t:'file-resume'}`。
  - 完成回 `{t:'file-done', id, path}`，失败回 `{t:'file-done', id, path:'', error}`，错误文案照搬（「数据长度超出声明大小」「文件不完整」「被控端无法创建文件」「传输中断」）。
  - 落盘：下载目录（`dirs::download_dir()`，测试模式 `PPDESK_DOWNLOAD_DIR` 覆盖）；文件名清理逐条移植 filename.js（只取最后一段、控制字符和 `<>:"|?*` 换 `_`、去首尾点和空白、Windows 保留名前加 `_`、空名「未命名文件」、UTF-8 超 200 字节截成前 80 字符加扩展名），用 misc-vectors 校验；`create_new` 独占创建，重名依次试 `base (i)ext`（i=1..999）。
  - 同时最多 8 个打开的文件；size ≤100GiB；单分片 ≤1MB；写入量超过声明大小立即中止并删除；会话结束或 file 通道关闭时删除未完成文件。

## 10. 托盘、单实例、开机自启、权限引导、配置

- **托盘**：Tauri 核心 tray-icon。菜单与 tray.js 一致：「显示主窗口」「本机 ID：xxx xxx xxx（点击复制）」「允许远程协助」（勾选）「退出PP远程」；左键单击显示主窗口。mac 用模板图标（build/trayTemplate.png），Windows 用 tray.png。
- **主窗口关闭**：隐藏到托盘时**销毁 WebView**（下次显示再建），托盘待机内存才能压到 30MB 以内；mac 点 Dock 图标重建主窗口。
- **单实例**：tauri-plugin-single-instance，第二个实例启动时聚焦已有主窗口；设置了 `PPDESK_USER_DATA` 时不加锁（同机跑两个实例做测试，与 Electron 一致）。
- **开机自启**：tauri-plugin-autostart（mac LaunchAgent，Windows 注册表 Run），对应 `launchAtLogin`。以后做 Windows 服务模式时再处理计划任务启动的情况。
- **权限引导（mac）**：屏幕录制 `CGPreflightScreenCaptureAccess / CGRequestScreenCaptureAccess`，辅助功能 `AXIsProcessTrustedWithOptions`；「打开设置」跳 `x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture` / `?Privacy_Accessibility`。Info.plist 写入与 Electron 版相同的三条用途说明。TCC 授权绑定代码签名：开发期用一个固定的本机自签证书签名，避免每次编译都要重新授权；macOS 15 起系统会定期再次确认屏幕录制，属于正常现象。
- **权限引导（Windows）**：`checkPermissions` 真抓一帧；RDP 断开等情况给出说明（§4.1）。
- **userData 与配置迁移**：~~沿用 Electron 的 userData 目录~~（**2026-12-03 改**：Rust 先以「PP远程 Rust预览版」与 Electron 版并存发布，
  userData 改为预览版自己的 `<配置目录>/dev.prompt2app.ppdesk.rs`，不读写 Electron 的 `PP远程` 目录，预览版有自己的设备 ID，见 §19；
  以后 Rust 版接替 Electron 版时再决定是否做一次性导入。以下是原设计，供接替时参考）**沿用 Electron 的 userData 目录**（mac `~/Library/Application Support/PP远程`，Windows `%APPDATA%\PP远程`，M1 在两台真机上确认实际路径），直接读写同一个 `config.json`，升级后**设备 ID、deviceKey、历史设备、设置都不变**。字段与默认值完全相同。
  - `fixedPassword` 为 `plain:` 前缀时直接用；为 `enc:`（Electron safeStorage 加密）时 Rust 不解密，视为未设置，主界面提示「升级后请重新设置固定密码」。Rust 写入时用系统凭据存储（mac Keychain、Windows DPAPI），在 config 里记 `kc:` / `dpapi:` 前缀；降级回 Electron 时它不认这两个前缀，相当于没有固定密码（临时码不受影响）。
  - WebView 自己的数据目录放 `<userData>/webview/`，不和 Electron 的 Chromium 数据混在一起。

## 11. 日志

- 文件 `<userData>/logs/ppdesk.log`，超过 5MB 改名为 `ppdesk.old.log` 后重新开始，与 filelog.js 相同；行格式 `ISO时间 LEVEL 内容`（LEVEL 为 INFO/WARN/ERROR/FATAL/PAGE）。
- 用 `tracing`，自写一个滚动 writer layer；默认级别 INFO，环境变量 `PPDESK_LOG=debug,webrtc=warn` 覆盖。webrtc-rs 默认只记 WARN 以上。
- 页面日志：bridge 包装 `console.log/info/warn/error`，经 `invoke('log_page', {level, msg})` 写成 `PAGE [viewer] level msg`（Rust 端按窗口 label 打 tag，每窗口每秒最多 50 条）。
- panic hook 写 `FATAL`；启动时记录版本、系统版本、userData、编码器选择结果、FAKE 开关。
- 不记验证码、固定密码、会话密钥、deviceKey；SDP 只记 m 行和候选类型摘要。

## 12. 测试方案

### 12.1 Rust 单元测试（`cargo test --workspace`，任何平台都能跑）
- **ppdesk-auth**：逐组跑 `auth-vectors.json`：M/N、w、用固定随机字节重算 x/y/X/Y、两侧 Z、K 的原始拼接串和 K、tag、confirm、fmacOffer/fmacAnswer；normalize（Unicode 空白、ß）、sdpFingerprints（CRLF/LF、大小写、重复、坏行）、fmacFixedKey、parseElement（g、1、p−1、非二次剩余、过短、大写 M）。另做 host/viewer 双方用 Rust 自己互跑 1000 次随机握手。
- **ppdesk-proto**：用 Electron 实际发出的消息样本做 serde 往返（样本由 gen-misc-vectors.js 或抓日志得到），确保字段名、可选字段的有无一致。
- **misc-vectors**：文件名清理、keymap 全表、ABR 规则序列（输入丢包序列 → 期望码率序列，由 rtc-common.js 的 createAbrState 生成）、剪贴板限长判断。
- **ppdesk-core**：会话状态机全部规则（§6.4），时钟注入快进。
- **codec**：每个可用编码器编 30 帧色块 + 移动方块，用 openh264 解码器（dev-dependency，source 特性仅测试用）解回来比对 PSNR ≥ 35dB、首帧为 IDR、force_idr 生效。
- **ppdesk-host 集成测试**：Rust 写的「假 viewer」（webrtc-rs answerer，同进程）连 FakeScreen 被控端：收到视频轨并解码出帧、ctrl 收到 displays、发 mm 后 FakeInput 日志正确、发文件落盘内容一致。端口不用（同进程 + 本地 host 候选）。
- **ppdesk-signal 集成测试**（`#[ignore]`，CI 显式开）：在 127.0.0.1:8877 起 `server/`，测 register、重连、kicked、presence、pendingByes。

### 12.2 与 Electron 版互通的 e2e（`desktop/tests/e2e/`）

复用现有 `test/e2e/run.mjs` 的结构和断言：本地信令服务器跑在 **127.0.0.1:8877**，两个实例各用独立的 `PPDESK_USER_DATA` 临时目录，只停自己启动的 PID。

| 用例 | 控制端 | 被控端 | 覆盖 |
|---|---|---|---|
| `electron-to-rs.mjs` | Electron（playwright `_electron` 驱动，与 run.mjs 相同） | Rust（`PPDESK_FAKE_SCREEN=1 PPDESK_FAKE_INPUT=1 PPDESK_AUTO_ACCEPT=1 PPDESK_DOWNLOAD_DIR=...`） | 认证（temp、fixed、码错、锁定）、画面 `videoWidth>0`、input-log 断言（与 run.mjs 相同：mm 中心点 640,360、md/mu/wh/kd/ku、双击 n=2、combo 映射 `LeftSuper`）、剪贴板双向、文件传输、显示器列表、画质切换、断开原因、重连 |
| `rs-to-electron.mjs` | Rust（WKWebView/WebView2 里的 viewer.js） | Electron（FAKE_SCREEN/FAKE_INPUT） | 同上，验证 WebView 接收 VP8/H.264、WebKit 统计兼容、桥接全表 |
| `rs-to-rs.mjs` | Rust | Rust | 同上 |
| `latency.mjs` | Electron 或 Rust | Rust（FakeScreen 时间条码） | 控制端每帧读 `<video>` 画到 canvas 解条码，算「抓屏 → 显示」中位数 / p95（两端同机，时钟一致） |

- **Rust 一侧怎么驱动**：Rust 被控端只需读状态：开发特性下 `PPDESK_E2E_DIR=<目录>` 时，Rust 把每次 AppState 变化原子写到 `<目录>/state.json`（含 deviceId、tempCode），测试脚本读它拿 ID 和验证码；预先在 userData 写好 `config.json`（allowRemote=true 等）。
- Rust 控制端需要「操作页面」：同样在 `PPDESK_E2E_DIR` 下，Rust 轮询 `cmd.jsonl`，每条 `{id, window, js}` 用 `webview.eval` 在指定窗口执行（包一层 async 函数，结果经 `invoke('e2e_result')` 写到 `result.jsonl`）。测试脚本里封装成与 playwright 相近的 `evaluate / click / fill / waitFor`，尽量复用 run.mjs 的步骤代码。不开端口（只用 8877 给信令服务器）。Windows 上也可以用 tauri-driver（WebDriver），mac 上 tauri-driver 不支持，所以统一用文件钩子。
- 这些开关只在 `dev-flags` cargo 特性下编译进去（§13），发布包没有。

### 12.3 测试模式环境变量（与 Electron 同名同义）

| 变量 | Rust 版行为 |
|---|---|
| `PPDESK_SERVER` | 信令地址（正式包也生效，界面标「由环境变量锁定」） |
| `PPDESK_USER_DATA` | 覆盖 userData，且不加单实例锁（正式包也生效） |
| `PPDESK_FAKE_SCREEN=1` | FakeScreen（§4.1）；`=2` 再加一块 1920×1080 的 fake-2（测显示器切换） |
| `PPDESK_FAKE_LOSS=15` | Rust 新增：被控端发送前随机丢掉 15% 的视频帧（测自适应码率） |
| `PPDESK_FAKE_INPUT=1` | FakeInput（§7） |
| `PPDESK_AUTO_ACCEPT=1` | requireConfirm 自动同意 |
| `PPDESK_DOWNLOAD_DIR` | 文件保存目录 |
| `PPDESK_SHOW_HOST` | Rust 版无 host 窗口，忽略 |
| `PPDESK_E2E_DIR` | Rust 新增：state.json / cmd.jsonl / result.jsonl 钩子 |
| `PPDESK_LOG` | Rust 新增：日志级别 |

除 `PPDESK_SERVER`、`PPDESK_USER_DATA`、`PPDESK_LOG` 外，其余只在 `dev-flags` 特性编译时存在，正式安装包里不认（与 Electron「app.isPackaged 时忽略」同等效果，防止本机其它程序用环境变量绕过确认或替换输入）。

### 12.4 真机测试
- **mac 真实抓屏**：给终端（或签名后的 app）授予屏幕录制权限后，跑 `latency.mjs` 的真实屏幕版本和 CPU/内存采样（`ps -o rss,%cpu`，每秒一次，60 秒）。
- **Windows（win188）**：CI 产物 scp 到 win188；用 `schtasks /Create /SC ONCE /IT /RU Administrator /TR <wrapper.cmd>` + `schtasks /Run` 在用户的交互会话里启动 GUI（wrapper.cmd 里设环境变量，参考 `test/e2e/connect-remote.mjs` 的思路）；本机在 0.0.0.0:8877 起测试信令服务器，win188 连 `ws://<本机局域网IP>:8877`，不碰线上服务器。分别测：RDP 连着（预期 GDI 路径）、RDP 断开（预期 capture-failed + 提示）、`tscon` 切回控制台（预期 DXGI 路径）；硬件 MFT / 软件 MFT / openh264 三条编码路径都要各跑一次（用 `PPDESK_ENCODER=mf-hw|mf-sw|openh264` 开发开关强制）。
- **手机端互通**：手机端出来后补一个用例（Capacitor WebView 当控制端连 Rust 被控端），协议上不需要任何新东西。

## 13. 构建、打包与体积预算

- Cargo profile：
  ```toml
  [profile.release]
  opt-level = "s"
  lto = "fat"
  codegen-units = 1
  strip = true
  panic = "abort"
  ```
  `dev-flags` 特性默认关；CI 的 e2e 用 `--features dev-flags` 另编一份，发布包不带。
- **mac**：分架构出 `aarch64-apple-darwin`、`x86_64-apple-darwin` 两个 dmg（与 Electron 版一样分架构，下载更小）；文件名沿用 `PPDesk-${version}-mac-arm64.dmg` / `-mac-x64.dmg`，网站下载页无需改规则（**预览版并存发布期间改用 `PPDeskRS-<版本>-preview-…`，见 §19**）。universal dmg 作为可选产物。最低系统 macOS 12.3（SCK 要求）。签名：有 Developer ID 就签名 + 公证，否则沿用 Electron 版的 ad-hoc（`identity: "-"`）并在 README 说明首次打开方法；hardened runtime + entitlements 与 build/entitlements.mac.plist 对齐。
- **Windows**：NSIS（`PPDesk-${version}-win-x64.exe`，每用户安装、可改目录、桌面和开始菜单快捷方式，与现有 nsis 配置一致）；WebView2 用 `embedBootstrapper`（+约 1.8MB，Win10 没装 WebView2 时自动装，需联网）；MSI 作为可选产物给企业部署。
- **体积预算**（CI 强制检查，超了失败）：

| 组成 | 预算 |
|---|---|
| Rust 可执行文件（tauri + webrtc-rs + tokio + rustls + 编码/抓屏绑定） | ≤ 14MB / 架构（原型：webrtc 实验 3.7MB，SCK+VT+openh264 实验 2.0MB） |
| ui 资源（html/css/js/svg） | ≤ 0.5MB |
| 图标等 | ≤ 0.5MB |
| openh264 | 0（按需下载） |
| **mac 单架构 dmg** | **≤ 15MB** |
| **mac universal dmg** | **≤ 25MB** |
| **Windows NSIS（含 WebView2 引导器）** | **≤ 15MB** |

  超预算时用 `cargo bloat --release --crates` 定位；可选手段：webrtc-rs 关掉不用的特性、ring 换 aws-lc-rs 对比体积、去掉 regex 改手写解析。
- **内存预算**（M2/M3/M6 验收时测）：托盘待机 ≤ 30MB；主窗口打开 ≤ 120MB（含 WebView 进程）；被控 1080p30 ≤ 80MB；控制端观看 1080p ≤ 200MB（含 WebView 解码；M3 原生模式目标 ≤ 150MB）。

## 14. CI（GitHub Actions）

新增 `.github/workflows/desktop-rs.yml`，**不改现有 release.yml**（它只在 `v*` tag 触发，本分支不打 tag）：

```
on: push 到 feat/rust（paths: desktop/**, src/renderer/**, src/main/auth.js, .github/workflows/desktop-rs.yml）；workflow_dispatch
jobs:
  vectors   (ubuntu)        node desktop/testdata/gen-*.js 重新生成，git diff --exit-code（Electron 源码变了而向量没更新就失败）
  rust-test (macos-latest)  cargo fmt --check、clippy -D warnings、cargo test --workspace、signal 集成测试（起 server/ 于 8877）
  rust-test (windows-latest) cargo test --workspace（覆盖 DXGI/MF 编译和链接、keymap、文件名）
  build-mac (macos-latest)  tauri build --target aarch64-apple-darwin 与 x86_64-apple-darwin → dmg；check-size.mjs；上传 artifact
  build-win (windows-latest) tauri build（nsis）；check-size.mjs；上传 artifact
  e2e-mac   (macos-latest)  dev-flags 构建 + npm ci（Electron）+ electron-to-rs / rs-to-electron / rs-to-rs（FakeScreen，无需权限）
  e2e-win   (windows-latest) 同上（electron-to-rs、rs-native、rs-to-electron 原生 / webview 两种）
```

- Windows 只能在 CI 编译链接（本机缺 MSVC）；推送 `git push origin feat/rust` 后用 `gh run watch` / `gh run view --log-failed` 看结果。
- 缓存：`Swatinem/rust-cache`；Tauri CLI 用 npm 的 `@tauri-apps/cli@2.13.x`（比 cargo install 快）。

## 15. 分阶段里程碑

每个里程碑结束都要：本机 `cargo test` 全绿、CI 全绿、互通 e2e 对应用例通过、更新本文的「实测数据」小节、提交到 `feat/rust`（不合并 main、不打 tag）。

**M1 骨架 + 信令 + 认证互通**
- workspace、Tauri 壳、sync-ui、bridge 全表（主窗口、viewer、overlay）、Store（沿用 config.json）、日志、托盘、单实例。
- ppdesk-auth 通过全部向量；ppdesk-signal 连本地 server（8877）和线上服务器只读验证（只注册、不改服务器）。
- **Rust 控制端连 Electron 被控端全功能可用**（画面、输入、剪贴板、文件都由现有 JS 完成）：`rs-to-electron.mjs` 通过。
- Rust 被控端完成认证流程和 webrtc-rs 建连（只有 ctrl/file 通道，ctrl 能 ping/pong、发 displays）：`electron-to-rs.mjs` 的认证部分通过（temp/fixed/码错/锁定/disabled/busy）。
- 验收：mac 单架构 dmg 体积、托盘待机内存第一次实测记录。

**M2 被控端 mac 抓屏编码出画面**
- FakeScreen + VT 编码 + 视频轨；SCK 真实抓屏；画质档位、GCC + 丢包规则 ABR、`abr` 消息、PLI/FIR→IDR、静止画面、多显示器切换、HiDPI。
- 验收：`electron-to-rs.mjs` 画面部分通过；Rust 控制端（WKWebView）解 Rust 被控端的 H.264；`latency.mjs` 局域网中位数 ≤ 70ms（hd 60fps 目标 ≤ 50ms，并与 Electron 版对比）；被控 1080p30 CPU ≤ 8%、RSS ≤ 80MB。

**M3 控制端原生收流与显示（用户 2026-12-02 定）**
- 控制端 PeerConnection 移到 Rust，webrtc-rs 收视频轨，自写组帧与 NACK/PLI，VideoToolbox / Media Foundation 硬件解码（VP8 用 libvpx），Metal / D3D11 直接渲染在透明 WebView 下面，收到完整一帧立即显示；被控端不再把光标画进画面，本机系统光标即对方指针、形状同步。
- 分三段：A 许可改 AGPL + M2 遗留必修项（含 release 版出错整个程序退出）+ 被控端去光标与形状同步 + 注入线程核查；B mac 原生收流解码渲染 + 本地指针 + 测量钩子；C Windows 原生解码渲染 + CI。步骤与验收见 §18.15。
- 验收以 main `docs/field-notes.md` 顶部「最终目标与验收标准」为准（鼠标 → 画面中位数 ≤ RTT + 80ms 等），并与 Electron 控制端、Rust webview 模式同场对比。
- 进度（2026-12-03）：A、B、C 三段代码完成，CI 两平台原生模式 e2e 通过；审查问题已处理（§18.17）。**验收数据未齐**：真实桌面、跨公网的成对延迟数据还没有（§17 末行），
  「端到端延迟质的下降」目前只在测试画面、同机条件下成立。

**M4 键鼠 / 剪贴板 / 文件真机完整**（原 M3）
- 主体已在 M2 完成（CGEvent / SendInput 注入、keymap 全表、修饰键互换、双击、滚轮、combo、release-all；FakeInput 日志；剪贴板同步；文件接收与落盘；确认窗口；悬浮条）。剩下的是真机验证与补漏：UAC 之外的全部 toast、mac 真机手动验收（打字、快捷键、拖动、双击、滚动方向）、Windows 滚轮单位对齐。
- 验收：`electron-to-rs.mjs` 与 run.mjs 等价的全部断言通过；mac、Windows 真机手动验收记录。

**M5 Windows**（原 M4）
- DXGI 抓屏、GDI 兜底、MF 硬件/软件编码、openh264 按需下载、SendInput 扫描码、DPI、RDP 检测与提示、UAC 提示、WebView2 兼容模式控制端（原生控制端在 M3-C 完成）。
- 验收：CI windows 构建和单测全绿；win188 / gwin 上：Electron（mac）控制 Rust（win）三种 RDP 状态的结果符合 §12.4；Rust（win）控制 Electron/Rust（mac）；三条编码路径各跑通一次。

**M6 打包发布，替换 Electron**（原 M5）
- 签名/公证（有证书时）、dmg/NSIS 产物命名、体积检查、开机自启、配置迁移验证（Electron 0.1.2 装过的机器升级后 ID 不变）、README 更新。
- 先作为「Rust 预览版」与 Electron 版并行提供一个版本周期；互通矩阵（§1.1）全部通过、没有阻断问题后再把下载页默认指向 Rust 版。合并 main 和打 tag 需用户确认。

## 16. 风险与回退方案

| # | 风险 | 影响 | 应对 / 回退 |
|---|---|---|---|
| 1 | webrtc-rs 0.21 仍是 0.x，接口会变；发送节奏、拥塞控制不如 libwebrtc 成熟 | 弱网画质、延迟不如 Electron 版 | 用 `=` 锁版本；GCC 表现不好就关掉，只用 §4.6 的丢包规则（与 Electron 版现有逻辑同等）；仍不行评估 str0m（需自写候选收集和 TURN 客户端）。不选 libwebrtc 绑定（体积多几十 MB） |
| 2 | webrtc-rs 不支持 TURN over TCP/TLS | 被控端所在网络完全封 UDP 时连不上（Electron 版能连） | 第一期接受；连接失败原因里提示「对方网络限制 UDP」；后续给 webrtc-rs 补 TURN-TCP/TLS 客户端（或提上游 PR）；过渡期这类用户继续用 Electron 版 |
| 3 | WKWebView 的 WebRTC 差异（统计字段少、H.264 level、只发 FIR、mDNS）；jitter buffer 在重传后多等约一个 RTT 且 WKWebView 无法用 field trial 关掉 | Rust 控制端在 mac 上画面或统计异常、延迟高 | M1 就测 rs-to-electron，M2 测 rs-to-rs；统计做兼容；FIR 和 PLI 都处理；**M3 改为原生解码显示（VT + Metal / MF + D3D11），WebView 播放只作兼容模式**（§18，风险另见 §18.16） |
| 4 | Windows N/KN 版 WebView2 没有 H.264 解码 | 这类 Windows 作控制端看不到 Rust 被控端画面（看 Electron 被控端的 VP8 正常） | 检测解码失败时提示安装「媒体功能包」；后续可选给 Rust 被控端加 VP8（libvpx，约 +1MB）并在 offer 里同时提供 |
| 5 | WebView2 未安装（老 Win10、离线环境） | 程序打不开界面 | NSIS 用 embedBootstrapper 自动安装；离线环境文档说明手动装 WebView2 Runtime |
| 6 | screencapturekit crate 依赖 Swift 运行时，链接/运行时找不到库 | 构建失败或启动崩溃 | build.rs 补路径（§4.1）；不行就换纯 objc2 的 objc2-screen-capture-kit 0.3.2（已验证可编译） |
| 7 | mac TCC 与签名绑定；macOS 15 起定期再次确认 | 开发期反复授权；用户偶尔被要求重新确认 | 开发用固定自签证书；发布尽量用 Developer ID；权限引导页说明 |
| 8 | Windows 硬件 MFT 异步模型复杂、厂商参数支持不一 | 编码失败或延迟高 | 三级兜底：硬件 MFT → 软件 MFT → openh264；`PPDESK_ENCODER` 开关便于真机逐条验证；各厂商问题记入日志 |
| 9 | openh264 需从 Cisco 下载，中国大陆可能慢或不通 | 软件兜底不可用 | 它是第三顺位，mac 不需要，Windows 绝大多数机器有 MFT；下载失败时提示并降为不可用；不自建镜像（专利覆盖只限 Cisco 分发的二进制） |
| 10 | RDP 断开/最小化无桌面可抓；GDI 路径 CPU 高 | win 被控端黑屏或卡 | 检测并给出明确的结束原因和 tscon 说明；GDI 路径自动降到 15fps/1280 宽；长期方案是 Windows 服务模式（SYSTEM，可抓登录界面和 UAC），不在 M1–M6 范围 |
| 11 | 协议漂移：以后改 Electron 版协议忘了改 Rust 版 | 两版互不通 | 向量由 Electron 源码生成，CI 检查向量与源码一致；互通 e2e 进 CI；协议改动必须同时改 SPEC.md、两版代码和向量 |
| 12 | 体积或内存超预算 | 目标落空 | CI 体积门槛；cargo bloat；主窗口关闭即销毁 WebView；被控端不建 WebView |
| 13 | AGPL 污染 | 许可证风险 | 不复制 RustDesk 代码、不依赖其 crate；PR 自查清单写入 desktop/README；参考思路时只写自己的实现 |
| 14 | H.264 专利 | 分发风险 | 安装包不含 openh264 源码编译产物；优先系统硬件编码 |
| 15 | `enc:` 固定密码无法迁移 | 升级后固定密码失效 | 明确提示重新设置；临时码不受影响 |

**整体回退**：Electron 版代码在 main 分支完整保留，Rust 版只在 `feat/rust` 开发；M6 前不替换任何已发布产物。两版共用 config.json（除加密的固定密码外双向兼容），用户随时可以装回 Electron 版且设备 ID 不变。协议不改，信令服务器不改，任何时候两版都能互连。

## 17. 实测数据（随里程碑更新）

| 项 | 数值 | 条件 | 来源 |
|---|---|---|---|
| VT 编码延迟 | 中位 5.8ms，p95 6.3ms，首帧 54ms | 1080p30 合成画面，M5 Max | capenc 原型 |
| VT 进程 CPU / 码率 | 约 3% / 约 2.2Mbps | 同上 | capenc 原型 |
| openh264 | 1080p 约 9ms/帧（含转换），720p 约 4.4ms；0.9–1.4Mbps | 单线程 | capenc 原型 |
| 色彩转换 | BGRA→I420 1080p 0.70ms，→NV12 0.53ms | yuv 0.8 | capenc 原型 |
| webrtc-rs 实验程序 | 3.7MB，两对端同进程内存峰值 8.5MB | release，opt-level=s+lto+strip | wrtc-try 原型 |
| SCK+VT+openh264 实验程序 | 约 2.0MB | release | capenc 原型 |
| Rust 可执行文件（正式配置） | 6.94MB（6943328 字节） | `cargo build --release -p ppdesk --features custom-protocol`，aarch64，未打 dmg | M2 第 6 步 |
| Electron → Rust 端到端延迟 | p50 27ms，p90 30ms，max 35ms（60 个样本） | 测试画面时间条码，同机，release + dev-flags | electron-to-rs.mjs |
| Rust 被控端 CPU / RSS | 4.8% / 132MB（debug 构建 5.5–10% / 153–172MB） | 测试画面 1280×720 30fps 推流中，release + dev-flags，`ps` 采样 | electron-to-rs.mjs |
| 帧率 / 码率 | 30–33fps；smooth 173Kbps、hd 1080p 788Kbps（测试画面变化少） | 同上 | electron-to-rs.mjs |
| 文件传输 | 24MB 0.6s（38.8MB/s），触发背压暂停/恢复 | 本机回环 | electron-to-rs.mjs |
| 真实屏幕抓取、真实键鼠注入 | 未测 | 开发机没给终端/开发版授屏幕录制、辅助功能权限 | 授权后跑 `cargo run -p ppdesk-media --example probe 3` |
| Windows（CI 虚拟机） | 显示器枚举 1024×768；抓屏出帧；MF「H264 Encoder MFT」15 帧进 15 帧出（含 IDR+SPS）；electron-to-rs 17 步全部通过：30–32fps、延迟 p50 38ms / p90 52ms、弱网降码率生效 | windows-latest，debug + dev-flags，测试画面 | CI interop-win |
| macOS CI 虚拟机 | 有屏幕录制权限，SCK 真实抓屏可用；VideoToolbox 只有约 10fps | macos-latest | CI interop-mac（帧率门槛设为 8） |
| VP8 / H.264 编解码（类屏幕 1080p，5Mbps，单线程） | libvpx VP8 编码 3.7ms、解码 1.42ms；ffmpeg vp8 解码 1.20ms；x264 ultrafast 编码 3.1ms；H.264 软解 0.43ms；VT 编码 5.7ms、VT 解码（ffmpeg 管线）2.3ms | M5 Max，ffmpeg 9.0.2，300 帧滚动文字 + 移动窗口 | `scripts/exp/codec-bench`（§18.12） |
| Chromium 被控端编码（参考） | VP8 约 8ms，OpenH264 约 19ms（1080p） | gwin 4 核无 GPU | main `docs/field-notes.md` |
| Chromium 回环编解码（Electron 45） | 未测（运行时 Mac 锁屏，窗口渲染暂停） | — | `scripts/exp/chromium-codec`，M3-B1 补 |
| Windows 真机 | 未测 | 硬件异步 MFT、RDP 场景、真实 SendInput 都要在真机上验 | M5 补 |
| M3-A：Electron → Rust 端到端延迟 | p50 26ms，p90 35ms，max 43ms | 测试画面，同机，debug + dev-flags（限速发送之后） | electron-to-rs.mjs |
| M3-A：主线程卡住时注入 / 光标 | 卡住后约 310ms 内点击、按键注入完成，光标形状同步到控制端 | `blockMainMs: 4000`，debug 与 release 构建都测 | robustness.mjs |
| M3-A：反复断开资源 | 9 次在不同阶段突然断开（输完码即关、出画面后关、传 64MB 文件中途关）：线程 30 → 34（峰值 39），RSS 144 → 146MB；无半截文件 | release + dev-flags（panic=unwind） | robustness.mjs |
| M3-A：大文件接收内存 | 128MB 接收期间 RSS +1MB；控制端发送约 6.7MB/s，没触发背压（M2 时 24MB 38.8MB/s，同步 main 的控制端后约 5.5MB/s，待查） | 同上 | robustness.mjs |
| M3-A：mac 光标形状 | 13 种标准光标 + macOS 15 起 24 个窗口边框调整光标按热点 / 尺寸 / 图像摘要比对；箭头与「禁止」同尺寸同热点靠图像区分；没有 NSApplication 的进程取不到（单测里不同步形状） | M5 Max，macOS 27 | `examples/cursor.rs` |
| M3-B：原生控制端回环（同进程） | 抓屏 → 上屏 中位约 10ms（NullPresenter，不含合成）；VT 解码 1280×720 平均约 2ms；建立原生会话约 130ms | Rust 被控端测试画面 ↔ 原生控制端，debug | `ppdesk-viewer/tests/loopback.rs` |
| M3-B：被控端出口丢包下的恢复 | 5%：缺 15 包全部经 NACK 补回、放弃 0、冻结 0；20%：缺 72 包补回 69、放弃 3 次（PLI）、冻结 1 次 | 同上，`fake_net_loss` | 同上 |
| M3-B：原生 vs WebView 播放延迟（GUI；**仅测试画面、同机**，不代表真实桌面 / 跨公网） | 抓屏 → 显示：原生 p50 22ms / p95 57ms（42 帧；首包 14、组帧 0、解码 3、提交 → 完成 2）；WebView 播放（rVFC）p50 45ms / p95 56ms（90 帧）；原生在被控端出口丢包 5% 时 p50 20ms / p95 45ms | macos-latest 虚拟机，同机，测试画面 1280×720 约 10fps，debug + dev-flags；本机测时 Mac 锁屏未取得 | `tests/rs-native.mjs`（CI interop-mac） |
| M3-B：CI 虚拟机上的 Metal 呈现 | `presentedTime` 恒为 0，presentedHandler 晚到约 1s 且之后不再回调；整屏截图确认画面层在透明 WebView 下正常显示 | macos-latest | 这类机器改用命令缓冲完成时刻作「上屏」时刻（比真正上屏早不到一个刷新周期），真机仍用 presentedTime |
| M3-C：Windows 原生控制端回环（同进程） | MF 软件 H.264 解码；抓屏 → 上屏中位 5ms（NullPresenter；首包 3、解码 2）；被控端出口丢包 5%：4 秒 120 帧、缺 33 包恢复 32、PLI 0、冻结 0；20%：缺 156 恢复 152、放弃 1、PLI 2、冻结 5 | windows-latest，无 GPU，debug | `ppdesk-viewer/tests/loopback.rs` |
| M3-C：Windows 原生 vs WebView2 播放延迟（GUI；**仅测试画面、同机**；原生的「上屏」当时取可等待对象置位时刻，比 rVFC 的预计显示时刻早约一个刷新周期，§18.17 已改） | 抓屏 → 显示：原生（MF 软件解码 + D3D11 WARP + DComp）p50 26ms / p95 36ms（123 帧；首包 3、组帧 0、解码 2、解码 → 上屏 20）；WebView2 播放（rVFC）p50 36ms / p95 50ms；原生在丢包 5% 时 p50 27ms / p95 59ms，NACK 恢复平均 0.8ms | windows-latest（Server 2025，Basic Render Driver），同机，测试画面 1280×720 约 30fps，debug + dev-flags | `tests/rs-native.mjs`（CI interop-win） |
| M3-C：C1 实验（H-W1） | DComp 视觉 `topmost=FALSE` + 窗口模糊透明（默认 `dcomp`）、不做模糊透明（`dcomp-noblur`）：读合成后的屏幕像素，画面层时间条码与页面品红方块都读得到；子窗口方案（`child`）：页面可见、画面层不可见（黑） | windows-latest；gwin（Server 2022）整屏截图同样确认画面透出、工具栏把手在画面上方 | 默认用 `dcomp`；`PPDESK_WIN_SURFACE` 保留三种方式便于真机排查 |
| M3-C：gwin 原生控制端（真机，无 GPU） | Rust 被控端测试画面（H.264，MF 软件解码）：抓屏 → 上屏 p50 32ms / p95 48ms（185 帧；首包 7、解码 5、解码 → 上屏 18），同机 WebView2 播放 p50 54ms / p95 70ms，`PPDESK_VSYNC=0` 时原生 p50 28ms / p95 52ms；控制端 CPU 约 1.1 核（1280×720 30fps）。Electron 被控端真实桌面 1920×1080（VP8 → libvpx）：约 27–29fps，解码平均 8–11ms，解码 → 上屏平均 45–50ms，约 20% 的帧在 50ms 内没等到合成（不计入已上屏），控制端 CPU 约 1.4 核 | gwin：Windows Server 2022、4 核、无 GPU（D3D11 用 Basic Render Driver），同机经正式信令直连；需先装 WebView2 运行时（gwin 原本没有，见 §18.15 C 段完成情况） | CI 产物 `ppdesk-rs-windows-devflags`（debug + dev-flags），经 cmd.jsonl 驱动 |
| M3 审查后：本机鼠标 → 画面（latency-rs，探针块） | 原生：改前 p50 44ms / p90 59ms（17 次有效），改后 p50 44ms / p90 62ms（22 次有效），inputP50 14–19ms、抓屏 → 上屏 p50 28–29ms；同场 WebView 播放 p50 73ms / p90 105ms（25 次有效）；原生组帧器 RTT 由默认 100ms 变为实测 1ms（来源 ICE） | 本机，Rust 被控端测试画面（探针模式）1280×720 30fps，release + dev-flags；测量时用户在用电脑，测试窗口多数时间不可见（rAF 停），有效次数少、只能说明没有退化，不能作为验收数据 | `tests/latency-rs.mjs`（`tests/results/*before-local*`、`*after-local*`） |
| 尚缺的成对数据（验收必需） | gwin Electron 被控端真实桌面 1080p（VP8）的 WebView2 与原生对比；跨公网 gwin ↔ Mac 三组（Electron 控制端、Rust WebView、Rust 原生）各 ≥ 60 次，探针 60fps；限速放宽前后真实桌面滚动 / 拖窗口的鼠标 → 画面 | — | 待 gwin 空闲 / 用户不用电脑时补测 |

## 18. M3 原生收流与显示（控制端）

> 用户 2026-12-02 定的第三阶段。控制端不再用 WebView（WKWebView / WebView2）里的 WebRTC 播放画面，改成 Rust 自己收流、
> 硬件解码、直接渲染：收到完整一帧立即显示，接收缓冲由我们自己控制（参考 Parsec 公开资料：不为平滑设延迟缓冲，丢包靠 NACK，补不回来请求关键帧）。
> 工具栏、菜单等界面仍由 WebView 画，叠加在画面上。目标是端到端延迟质的下降，考核以 `docs/field-notes.md`（main）顶部「最终目标与验收标准」为准：
> 鼠标移动 → 画面跟上中位数 ≤ RTT + 80ms、p90 ≤ RTT + 150ms，只显示一个指针且形状与远端一致，操作 ≥ 30fps 不卡，丢包恢复 ≤ 1 秒。
> 本节是设计，实现分 A/B/C 三段（§18.15），每段结束更新 §17 的实测数据。

### 18.0 结论摘要

| 问题 | 决定 | 主要理由 |
|---|---|---|
| PeerConnection 放哪里 | **原生模式下整个 PC 在 Rust**（webrtc-rs answerer：视频轨 + ctrl/file/input 三个数据通道），WebView 里不再有 RTCPeerConnection | 视频和数据通道同在一条 DTLS/ICE 连接上，拆不开；媒体离开 WebView 后，窗口最小化/隐藏也不会挂起会话，代理规则能按 Rust 进程名匹配 |
| viewer.js 怎么复用 | **不分叉 viewer.js**：bridge 在原生模式下提供 `NativePeer` 垫片（实现 viewer.js 用到的 RTCPeerConnection / RTCDataChannel 子集，背后是 invoke/事件），`<video>` 元素保留但透明，尺寸和就绪事件由垫片补上 | 1857 行的界面与业务逻辑（验证码、工具栏、指针模式、input 通道、文件、统计、重连）零改动复用，main 上的新功能同步过来就能用 |
| SDP 走不走页面 | 原生模式下 **offer/answer/ICE 只在 Rust 内部流转**，页面只拿到状态、数据通道消息和统计 | 页面拿不到 SDP 和 DTLS 指纹，安全边界比 WebView 模式更紧 |
| 组帧与缓冲 | 自写组帧器（按 RTP 时间戳 + 序号，H.264 STAP-A/FU-A、VP8 分片），**完整且前序已解码就立即解码、立即呈现**；不用 RTP 时间戳排期，不做平滑缓冲；连续解出多帧只呈现最后一帧 | 去掉 WebView jitter buffer 在重传后多等的约一个 RTT（field-notes 画面与延迟第 5 条，WKWebView 无法用 field trial 关掉） |
| 丢包 | **发现缺口立即 NACK**（自写，不用 webrtc-rs 100ms 周期的 NACK 生成器），按 RTT 重发 NACK，超过期限放弃并 PLI；关键帧到达前冻结在最后一帧 | 一次重传只让受影响的那几帧晚一个 RTT，之后立刻追上 |
| 解码 | mac：VideoToolbox（硬件，失败退软件）；Windows：Media Foundation H.264 解码 MFT（DXVA + D3D11，低延迟模式；无 GPU 时软件）；VP8：libvpx 解码器（BSD-3，静态链接、只编 VP8 解码） | 都是系统自带或宽松许可；零拷贝到 GPU 纹理 |
| VP8 | **两种都支持**：answer 按 offer 里的顺序选第一个我们能解的编码（Electron 被控端 → VP8，Rust 被控端 → H.264）；libvpx 编不进来的构建退成只接受 H.264 | 实测见 §18.12：libvpx 解码 1080p 1.4ms/帧，而让 Chromium 被控端改 H.264 在无 GPU 的 Windows 上编码从 8ms 涨到 19ms |
| 渲染 | 不用 wgpu，直接 Metal（mac）/ D3D11 + DirectComposition（Windows）；**画面层在 WebView 下面，WebView 背景透明** | 零拷贝（CVPixelBuffer → Metal 纹理、解码器纹理 → D3D11 着色器），不多带 2–4MB 的 wgpu |
| 键鼠捕获 | **仍由 WebView 里的 viewer.js 捕获**（坐标换算、input/ctrl 分流、120ms 补发、滚轮前补发全部沿用），经 invoke 交给 Rust 发出 | 零改动复用已在真机验证过的逻辑；捕获路径的耗时用测量钩子单独量，超过阈值再做原生捕获（§18.10） |
| 本地指针 | 本机系统光标就是「对方的指针」：被控端不把光标画进画面（cur-caps inFrame:false），形状经 `cur.s` 同步，WebView 用 CSS cursor 设置系统光标形状 | 系统硬件光标零延迟；与 Electron 控制端兼容（它连 Rust 被控端时一样只显示本机指针并跟随形状） |
| 降级 | 原生能力检测不过、解码/渲染初始化失败、反复解码失败、只有 TCP/TLS 中转能通时，**自动以 WebView 模式重连**；`PPDESK_VIEWER=webview` 强制兼容模式 | 任何时候都不比 M2 的 WebView 控制端差 |

### 18.1 现状：M1/M2 的控制端是什么结构

- **M1/M2 的 Rust 控制端是「浏览器 WebRTC」**：viewer 窗口里的 viewer.js `new RTCPeerConnection()` 做 answerer，收视频、开 ctrl/file 通道；
  Rust 只做信令、SPAKE2 认证、fmac 校验与附加（`ppdesk-core::session` 的 `viewer_send_signal` / offer 校验后 `deliver_viewer`）、剪贴板和窗口。
  webrtc-rs 只在被控端（`ppdesk-host`）用。
- 因此 Rust 控制端的画面延迟由 WKWebView / WebView2 的 libwebrtc 决定：jitter buffer 在 60 秒内有 3 帧靠重传补齐后会把 min(0.9×RTT, 200ms) 加进播放延迟，
  Electron 版用 `--force-fieldtrials=WebRTC-JitterEstimatorConfig/nack_limit:1000/` 关掉了，**WKWebView 没有办法传 field trial**，WebView2 可以经 AdditionalBrowserArguments 传（可作为兼容模式的低成本改进，见 §18.13）。
  另外 WKWebView 的媒体流量走 `com.apple.WebKit.Networking` 进程，Clash 的 PROCESS-NAME 规则对不上（field-notes 网络第 3 条）。
- 还要注意：feat/rust 的 `src/renderer` 停在 0.1.2，main 上 0.1.7 之后的 viewer.js（指针模式、input 通道、cur-caps、分辨率菜单、统计日志）还没同步过来，M3-A 第一步先同步（§18.15）。

### 18.2 总体结构

```
┌────────────────────────────── 控制端窗口 viewer-<connId>（原生模式）────────────────────────────────┐
│  WebView（透明背景，在最上层）：viewer.js + rtc-common.js 原样；bridge 提供 NativePeer 垫片          │
│    鼠标/键盘/滚轮事件 → viewer.js（坐标换算、input/ctrl 分流）→ NativePeer.send → invoke(native_dc_send)
│    工具栏、菜单、toast、对方指针叠加层、统计（getStats 由 Rust 合成）                                 │
├──────────────────────────────────────────────────────────────────────────────────────────────────┤
│  原生画面层（在 WebView 下面）：mac NSView + CAMetalLayer；Windows DirectComposition 视觉 + 交换链     │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
Rust（同一进程）
  ppdesk-core SessionManager ── 原生模式：offer 交给 ViewerMedia（不进页面），answer 附 fmac 后发出
  ppdesk-viewer（新 crate）
    ViewerMedia 会话 actor（tokio）：webrtc-rs answerer、ICE、ctrl/file/input 通道 ⇄ 页面、统计合成、计时器
    RTP 泵（tokio）：TrackRemote::poll → 打到达时刻 → 有界队列 → 视频线程
    视频线程（OS 线程）：重排、组帧、NACK/PLI 决策、解包 → 解码器提交（VT / MF / libvpx）
    呈现线程（OS 线程）：最新帧槽 → YUV→RGB 着色 → present；测量钩子
```

**两种显示模式**（每个连接开始时定，连接中不切换）：

| 模式 | PC 在哪 | 画面 | 何时用 |
|---|---|---|---|
| `native`（默认） | Rust（webrtc-rs answerer） | Rust 解码 + Metal / D3D11 | 能力检测通过（§18.13） |
| `webview`（兼容） | WebView（与 M2 相同） | `<video>` | 能力检测不过、自动降级、`PPDESK_VIEWER=webview`、用户在偏好里选「兼容显示模式」 |

模式选择结果经 boot 脚本注入页面（`__PPDESK_BOOT__.media = 'native'|'webview'`），bridge 据此决定是否安装 NativePeer 垫片。偏好存 `<userData>/rs-prefs.json`（Rust 版独有，不写进与 Electron 共用的 config.json）。

### 18.3 线程模型（绝不阻塞 UI 线程）

```
主线程（tao 事件循环，AppKit / Win32）
  只做：创建窗口；把原生画面视图/视觉插到 WebView 下面（一次，run_on_main_thread）；
  WindowEvent::Resized / ScaleFactorChanged / 全屏 / 最小化 → 写原子量并唤醒呈现线程（不做任何渲染、解码、网络、锁等待）
tokio 运行时
  ViewerMedia actor（每个原生会话 1 个）：PC 事件、ICE、数据通道收发、统计、ice-timeout 等计时器
  RTP 泵任务（每会话 1 个）：while let Some(ev) = track.poll()：OnRtpPacket → 记 Instant → try_send 到视频线程队列（容量 4096 包）；
    只做这一件事，不 await 任何慢操作（webrtc-rs 驱动到轨道的队列只有 256，满了直接丢 RTP）
  RTCP 任务：从视频线程收 NACK / PLI 请求 → track.write_rtcp
视频线程「ppdesk-vrecv-<n>」（std::thread，每会话 1 个）
  包缓冲（按序号的环形数组 2048）→ 组帧 → 可解码判定 → NACK/PLI 决策（定时器用 recv_timeout 实现，最小 2ms 粒度）
  → 解包成 Annex-B / VP8 帧 → 同步提交解码（VT 同步解码、MF ProcessInput/ProcessOutput、libvpx decode）
  → 解出的帧放进「最新帧槽」（容量 1，新帧覆盖旧帧，被覆盖的计为 skipped）
呈现线程「ppdesk-present-<n>」（std::thread，每会话 1 个）
  等槽或尺寸变化 → 取最新帧 → 着色 → present；记 presented 时刻；窗口最小化/被遮挡时只更新槽不 present
```

- 视频线程和呈现线程之间只有「最新帧槽」（Mutex<Option<Frame>> + Condvar），解码永远不等呈现；呈现等 drawable / 交换链时不影响解码和收包。
- 原生对象跨线程用带 `unsafe impl Send` 的薄包装（CVPixelBuffer retain、ID3D11Texture2D AddRef），沿用 §3 的约定。
- 线程入口和所有 FFI 回调都包 `catch_unwind`（§18.15 A2），一个会话的解码/渲染出错只结束这个会话，不影响进程。
- 被控端同样遵守：注入在独立的「ppdesk-input」线程（M2 已是如此，A5 核查并补真机用例）；光标轮询新开「ppdesk-cursor」线程；信令心跳在 tokio，不依赖主线程。

### 18.4 会话与 PeerConnection

**建连流程（原生模式）**
1. SessionManager 校验 offer 的 fmac 通过后，不再 `deliver_viewer({kind:'offer'})`，改为发 `Effect::NativeOffer{label, conn_id, sdp, ice_servers}`；
   壳层交给 `ppdesk-viewer` 建会话。页面同时收到一个不带 SDP 的伪事件 `{kind:'offer', sdp:'native'}`，viewer.js 照常走 onOffer，构造的是 NativePeer。
2. **offer 指纹二次核对**（对应 M2 被控端对 answer 的核对，3aa1588）：用 webrtc-rs（rtc-sdp）解析结果核对，所有 `a=fingerprint` 都必须在 fmac 覆盖的集合里，否则以 `insecure` 结束。
3. webrtc-rs `set_remote_description(offer)` → `create_answer` → `set_local_description`，answer 经 `viewer_send_signal` 同一路径附 fmac 发出；本地候选直接发信令，远端候选直接喂给 Rust PC（不经页面）。
4. 页面里 viewer.js 调 `ED.sendSignal({kind:'answer'|'ice'})` 时，bridge 在原生模式下吞掉（Rust 已发），只保留 `hangup`。

**MediaEngine 与 answer 内容**
- 注册 VP8（编进了 libvpx 时）和 H.264（`packetization-mode=1`，profile 42e01f / 42001f / 4d001f / 640c1f 都接受：VT/MF 都能解 Main/High）。PT 跟随 offer。
  answer 里**按 offer 的顺序选第一个能解的**：Electron 被控端（Chromium 把 VP8 排第一）→ VP8；Rust 被控端只 offer H.264 → H.264。
- 不注册 RTX、RED、ulpfec、flexfec：Chromium 在没协商 RTX 时用原 SSRC 直接重传，接收端逻辑最简单；FEC 以后按需再加（§18.16 风险 3）。
- rtcp-fb：`nack`、`nack pli`、`ccm fir`、`transport-cc`；头扩展：transport-wide-cc（Chromium 发送端的带宽估计靠它；不协商就退化成只按丢包估计）。
- 拦截器：**不用** `register_default_interceptors` 里的 NACK 生成器（100ms 周期，见 §18.6），只注册 RTCP 接收报告（Rust 被控端的丢包 ABR 读 RR）和 TWCC 接收端。
- 数据通道：offer 里由被控端带内创建 `ctrl`、`file`、`input`；Rust 端 `on_data_channel` 按 label 接住，转成页面里的 NativeDataChannel。
- ICE：沿用 `ice_servers()` 过滤（webrtc-rs 不支持 TURN over TCP/TLS）；mDNS QueryOnly（能解析 WKWebView / WebView2 被控端的 `.local`；Electron 被控端不隐藏地址）。
  本端候选是明文 IP，局域网直连比 WKWebView 控制端更容易成功。只有 TCP/TLS 中转能通的网络见 §18.13 的降级规则。
- 共享代码：`ppdesk-host::rtc_conn` 里的 ICE 过滤、KeyframeRequestInterceptor、指纹核对挪到新 crate `ppdesk-rtc`，被控端和控制端共用。

**NativePeer 垫片（bridge，原生模式才安装）**

| viewer.js / rtc-common.js 用到的 | 垫片实现 |
|---|---|
| `new RTCPeerConnection(cfg)` | `NativePeer`，`invoke('native_attach')` 绑定到本窗口的原生会话 |
| `setRemoteDescription / createAnswer / setLocalDescription / addIceCandidate` | 立即 resolve（Rust 已处理）；`localDescription` 返回 `{type:'answer', sdp:''}` |
| `connectionState / iceConnectionState / iceGatheringState` 及对应 `on*change` | Rust 推 `native:state` 事件 |
| `ondatachannel` | Rust 通道打开时推 `native:dc-open{label}`，垫片构造 `NativeDataChannel` 后触发 |
| `NativeDataChannel.send(str|ArrayBuffer)` / `readyState` / `bufferedAmount` / `bufferedAmountLowThreshold` / `onbufferedamountlow` / `onopen/onclose/onmessage` / `binaryType` | 文本走 `invoke('native_dc_send')`；二进制走 Tauri 原始请求体（`invoke` 传 `Uint8Array`，不做 JSON/base64），垫片把 16KB 分片攒到 256KB 一次提交；`bufferedAmount` = 垫片未提交 + Rust 报告的 SCTP 待发 |
| `getStats()` | `invoke('native_stats')` 返回按 W3C 字段名合成的报告（inbound-rtp、candidate-pair、local/remote-candidate、codec），viewer.js 的统计栏和每 10 秒视频日志照常工作 |
| `close()` | `invoke('native_close')` |
| `ontrack` | 不触发；`#video` 元素由垫片接管：实例上定义 `videoWidth/videoHeight` getter（返回解码尺寸），收到首帧/尺寸变化时派发 `loadeddata`、`playing`、`resize` |

- 垫片只暴露数据通道收发和统计，**不暴露 SDP、指纹、会话密钥**。
- viewer.js 以后若用到垫片没有的 API，垫片对未实现的属性访问记 `PAGE warn`，并在 CI 的原生模式 e2e 里断言没有这类日志（§18.16 风险 4）。

### 18.5 RTP 收包与组帧

- **包缓冲**：按 16 位序号展开成 64 位（处理回绕）的环形数组（2048），每项存负载、到达时刻、marker、RTP 时间戳；重复包丢弃；超过 2048 的旧包丢弃。
- **帧边界**：同一 RTP 时间戳为一帧，marker 为帧尾。帧头判定：
  - H.264：单 NAL / STAP-A 里第一个 VCL NAL 的 `first_mb_in_slice == 0`（读 slice header 第一个 ue(v)），或 FU-A 的 S 位且内层 NAL 是 VCL、`first_mb_in_slice == 0`；SPS/PPS/AUD/SEI 归入后面的帧。
  - VP8：负载描述符 S=1 且 PID=0 为帧头；负载头 P 位为 0 是关键帧；有 T/TL0PICIDX 时记录时间层（Chromium 屏幕共享默认不开时间层，但不假设）。
  - 前一帧尾的下一个序号也可作为帧头的辅助判定（两种依据冲突时以负载解析为准）。
- **完整**：帧头到帧尾序号连续齐全。解包用 webrtc-rs 自带的 `rtc::rtp::codec::{h264::H264Packet, vp8::Vp8Packet}`（MIT/Apache-2.0）按序号顺序喂，H.264 输出 Annex-B（STAP-A 拆开、FU-A 拼回）；
  每帧独立 depacketizer 状态，避免前一帧残留的 FU-A 污染。
- **可解码判定**（无 B 帧、单参考链：Rust 被控端 VT/MF 关了重排，Chromium 实时编码同样没有 B 帧）：
  - 关键帧（H.264 IDR 且已有 SPS/PPS，或本帧自带；VP8 P=0）：总是可解码，并清掉它之前所有待解码帧。
  - 非关键帧：上一帧（按序号紧邻的那一帧）已成功解码才可解码。VP8 有时间层时，TL>0 的帧缺了不阻塞 TL0 链。
- **立即显示规则**：
  1. 可解码就马上解码，不看 RTP 时间戳、不等播放时刻、不理会 playout-delay 扩展；
  2. 解码完成就放进最新帧槽，呈现线程立即 present（受 §18.8 的 vsync 设置约束）；
  3. 缺口补齐后积压的多帧一次解完（追帧），中间帧只解码不呈现，只呈现最后一帧；
  4. 等待期间画面停在最后一帧，统计里计一次冻结（freeze：两次呈现间隔 > max(3×帧间隔, 150ms)）。
- 积压上限：待解码帧 ≤ 120 帧或 ≤ 16MB，超了按放弃处理（§18.6）。

### 18.6 NACK / PLI 策略

| 参数 | 取值 | 说明 |
|---|---|---|
| 首次 NACK | 发现缺口**立即**发（收到序号 > 期望值的包时） | 互联网乱序很少，乱序导致的多余重传只花一点带宽；不等 webrtc-rs 默认生成器的 100ms 周期 |
| 重发 NACK | 距上次 NACK ≥ 1.25×RTT + 10ms 仍缺，最多 10 次（参照 Chrome NackRequester；12% 随机丢包线路上 3 次不够，见下） | RTT 取 ICE 候选对 RTT 与 ctrl ping/pong RTT 的较小值（Rust 能看到 pong），没有时按 100ms |
| 单次 NACK 上限 | 一个缺口最多请求 256 个包；更大的缺口直接放弃（PLI） | 大面积丢包时重传比关键帧更慢 |
| 放弃期限 | 有已知缺包：最早的缺包等了 `clamp(12×RTT + 100ms, 500ms, 1500ms)`，或 10 次 NACK 都没补回；没有已知缺包（尾包丢了、之后没新包）：`clamp(2.5×RTT + 30ms, 80ms, 700ms)` | 原来是 2.5×RTT/3 次：win188↔gwin（12% 随机丢包、RTT 43ms）上 R→R 2 分钟放弃 27 次，每次 PLI → 大关键帧 → 冻结，E→R（Chrome 耐心补包）PLI 0。仿真（12%、RTT 45、重传也限速，5×120s）：放弃 338→0、冻结 183s→25s；`PPDESK_ASM_TRIES` / `PPDESK_ASM_GIVEUP_MS` 可临时覆盖 |
| 放弃后 | 清空待解码的非关键帧，发 PLI（同时发 FIR 给只认 FIR 的端），画面冻结在最后一帧直到关键帧 | 不解码残缺链，避免花屏 |
| PLI 重发 | 发出后 `max(2×RTT + 200ms, 500ms)` 内没等到关键帧就再发一次 | 被控端有 IDR 限流（§4.6），重复 PLI 会被合并，不会形成关键帧风暴 |
| 其它触发 PLI | 会话开始 300ms 没有可解码的关键帧；解码器报错；分辨率/编码参数变化后解码器重建失败；RTP 队列溢出 | |

- NACK 和 PLI 都由视频线程决策、经 RTCP 任务 `write_rtcp` 发出；统计里记 nackCount、pliCount、firCount、重传补回的包数与补回耗时。
- 被控端（Rust）对应调整（A3）：NACK 响应缓冲从默认 1024 包加到 4096（12Mbps 时约 3 秒），否则大 IDR 后的 NACK 可能已经找不到包。

### 18.7 解码

**统一接口**（`ppdesk-viewer::decode`）

```rust
trait Decoder: Send {
    /// 同步解一帧；Ok(Some) 为可呈现的帧，Ok(None) 为解码器还没出帧（不应发生，低延迟模式下计为告警）
    fn decode(&mut self, frame: &EncodedFrame) -> Result<Option<DecodedFrame>, DecodeError>;
    fn info(&self) -> DecoderInfo; // 名称、硬件与否、输出格式
}
enum DecodedFrame { CvPixelBuffer(..), D3d11Texture{tex, subresource}, I420{planes, strides}, .. } // 带色彩信息（矩阵、范围）
```

**macOS：VideoToolbox**
- H.264：从 SPS/PPS 建 `CMVideoFormatDescription`（`CMVideoFormatDescriptionCreateFromH264ParameterSets`），Annex-B 转长度前缀后包成 CMSampleBuffer；
  `VTDecompressionSessionCreate`，解码器规格开 `EnableHardwareAcceleratedVideoDecoder`（不要求必须硬件：没有时退软件），
  `kVTDecompressionPropertyKey_RealTime = true`；输出属性 `420v`/`420f`（跟随码流 VUI 的范围）、`kCVPixelBufferMetalCompatibilityKey = true`、IOSurface。
- **同步解码**：不传 `kVTDecodeFrame_EnableAsynchronousDecompression`，输出回调在 `VTDecompressionSessionDecodeFrame` 返回前触发，回调里只 retain CVPixelBuffer 放进本线程的单槽，不做别的。
- SPS 变化（分辨率、profile）：`VTDecompressionSessionCanAcceptFormatDescription` 不接受就重建会话。
- 错误（`kVTVideoDecoderBadDataErr` 等）→ 本帧失败、请求关键帧；10 秒内连续失败 5 次且期间有过关键帧 → 触发降级（§18.13）。
- VP8：libvpx 软件解码（§18.12）→ I420 → 呈现线程用 `MTLTexture.replaceRegion` 上传三个平面（1080p 约 3MB，< 1ms）。

**Windows：Media Foundation + D3D11**
- 一个 `ID3D11Device`（硬件；失败用 WARP），开 `ID3D10Multithread::SetMultithreadProtected(TRUE)`，解码和呈现共用，纹理不出 GPU。
- H.264：`CLSID_MSH264DecoderMFT`（系统自带，同步 MFT），`MFT_MESSAGE_SET_D3D_MANAGER` 交 `IMFDXGIDeviceManager` 开 DXVA；
  **必须在开始流之前设 `CODECAPI_AVLowLatencyMode = TRUE`**，否则 MS 解码器会为重排攒帧；输出 NV12 `IMFDXGIBuffer` → `ID3D11Texture2D`（纹理数组的一片）。
  没有 GPU（gwin、CI）时 DXVA 不可用，同一个 MFT 走软件解码，输出系统内存 NV12 → `UpdateSubresource` 上传。
- Windows N/KN 没有 H.264 解码 MFT：只能接受 VP8（Electron 被控端可以），连 Rust 被控端时降级到 WebView 模式（WebView2 在 N 版同样缺 H.264，届时提示安装「媒体功能包」，与 §16 风险 4 一致）。
- VP8：libvpx → I420 → `UpdateSubresource`。

**色彩**：H.264 按 VUI（Rust 被控端写 BT.709 limited）；VP8 码流没有色彩信息，按 Chromium 的约定 BT.601 limited；着色器按帧携带的矩阵和范围转换，不写死。

### 18.8 渲染与 WebView 叠加

**macOS（Metal）**
- viewer 窗口建好后在主线程执行一次：取 `contentView`（`WebviewWindow::ns_view`）和 WKWebView（`with_webview`），新建 `PPVideoView`（layer-backed，`makeBackingLayer` 返回 CAMetalLayer），
  `addSubview:positioned:NSWindowBelow relativeTo:wkWebView`，autoresizingMask 宽高可变；WKWebView 设 `drawsBackground = NO`（透明），页面背景由 bridge 注入的 CSS 改成透明。
- CAMetalLayer：`pixelFormat = BGRA8Unorm`，`framebufferOnly = YES`，`maximumDrawableCount = 2`，`presentsWithTransaction = NO`，`colorspace = ITU-R 709`（交给系统做显示器色彩匹配），
  `contentsScale = backingScaleFactor`（主线程在 ScaleFactorChanged 时更新）。
- 呈现线程：`CVMetalTextureCacheCreateTextureFromImage` 把 CVPixelBuffer 的 Y / UV 平面直接映射成 `R8Unorm` / `RG8Unorm` 纹理（零拷贝），一个全屏三角形的片元着色器做 YUV→RGB 并按视口采样；
  着色器源码运行时 `newLibraryWithSource` 编译（启动一次约 1ms，不依赖构建机的 Metal 工具链）。`commandBuffer.addPresentedHandler` 记录真实上屏时刻（测量钩子）。
- `displaySyncEnabled` 默认 YES（不撕裂）；开发开关 `PPDESK_VSYNC=0` 对比关掉的延迟。画面层在透明 WKWebView 下面，由 WindowServer 合成，整窗全屏时也拿不到直接扫描输出，这部分开销在 B5 实测（§18.16 风险 9）。

**Windows（D3D11 + DirectComposition）**
- 拿 viewer 窗口 HWND（`WebviewWindow::hwnd`），`DCompositionCreateDevice` + `CreateTargetForHwnd(hwnd, topmost = FALSE)`：**视觉树画在子窗口（WebView2）下面**；
  交换链 `CreateSwapChainForComposition`（`FLIP_SEQUENTIAL`、BGRA8、`FRAME_LATENCY_WAITABLE_OBJECT`，`SetMaximumFrameLatency(1)`）挂到视觉上；WebView2 背景设透明（`DefaultBackgroundColor` alpha=0）。
- 这是 M3 最大的未验证假设（H-W1：透明 WebView2 能透出父窗口 DComp 视觉），C 段第一步在 gwin 和 CI 上做小实验（§18.15 C1），不通过时的方案见 §18.16 风险 1。
- 尺寸变化：主线程收 WM_SIZE（Tauri Resized）只写原子量，呈现线程 `ResizeBuffers` 后用最后一帧重画。

**几何、DPI、黑边、坐标**
- 默认「适应窗口」：呈现线程自己按「窗口内容区 − 页面报告的内边距」做等比缩放居中（与 `object-fit: contain` 相同公式），黑边填黑；窗口拖动缩放时不必等页面布局，画面始终贴合。
- 「原始大小」：页面每次布局/滚动后报告 `#video` 的 `getBoundingClientRect()` 与 `devicePixelRatio`（`invoke('native_layout')`，rAF 合并），呈现线程按这个矩形画（超出部分裁掉），缩放正好 1 个设备像素时用最近邻采样保证文字锐利；缩小超过 0.75 倍时用 4 点平均降采样，避免文字发虚闪烁。
- viewer.js 的坐标换算（`R.mapToVideo`）用的是 `#video` 的矩形和 videoWidth/Height（垫片提供），与原生画面用同一套几何，点击位置与画面一致；黑边上的事件 viewer.js 照旧不发送。
- 多显示器之间拖动窗口（缩放比例变化）：ScaleFactorChanged → 更新 contentsScale / 交换链尺寸并重画。
- 全屏：沿用 `viewer_set_full_screen`，画面视图随内容区自动变大，呈现线程按新尺寸重画。
- 最小化 / 完全遮挡：呈现线程停止 present（不取 drawable），视频线程照常收包解码，维持参考链；恢复时立即画槽里最新帧。会话的网络、数据通道都在 Rust，WebView 被系统挂起也不影响连接（field-notes「被控端最小化后卡死」的教训）。
- 静止画面：只在新帧、尺寸变化、模式切换时 present，静止时不耗 GPU。

### 18.9 指针

**被控端（A4，Rust 被控端）**
- 抓屏不带光标：SCK `showsCursor = false`；DXGI 去掉现在的 CPU 合成（`cursor::draw`），GDI 兜底路径同样不画。ctrl 打开时发 `{t:'cur-caps', inFrame:false}`。
- 新线程「ppdesk-cursor」每 16ms 取一次光标位置和形状，**位置或形状变化才发** `{t:'cur', x, y, s?}`（0..1，四位小数，`s` 只在变化时带），不在当前显示器上发 `{t:'cur', hide:true}`，字段与 host.js 完全一致：
  - mac：位置 `CGEventGetLocation(CGEventCreate(NULL))`（任意线程可用）；形状 `NSCursor.currentSystemCursor` 与标准光标（箭头、I 形、手形、十字、左右/上下调整、禁止、拖动）的图像和热点比对得到名称，未知按 `arrow`。
    `currentSystemCursor` 能否在非主线程调用要在 A4 实测；不能的话改成异步派发到主线程取形状（200ms 拿不到就跳过这一轮），**位置始终在 cursor 线程取**，主线程卡住只影响形状更新。
  - Windows：`GetCursorInfo`（任意线程），`hCursor` 与 `LoadCursor(IDC_*)` 的句柄比对得到名称（与 `src/main/cursor-shape.js` 同一张表，每 3 秒刷新一次句柄），`flags` 没有 `CURSOR_SHOWING` 时发 `s:'none'`。
- 兼容：Electron 控制端连 Rust 被控端时，看到 `inFrame:false` 就只能「显示本机指针」，CSS cursor 跟随 `s` —— 不用改 Electron。
- 自定义位图光标（应用自己画的光标）暂时按 `arrow` 发。以后要同步位图，需要新消息（草案：`{t:'cur-img', i, w, h, hx, hy, png}` + `cur.i` 引用，旧版控制端忽略），按 §0 的规则先改 SPEC.md 和 Electron 版，不在 M3 范围。

**控制端**
- 本机指针 = 本机系统光标：viewer.js 在 `inFrame:false` 时显示本机指针，`#video` 的 CSS cursor 设成 `R.cursorCss(s)`，WebView 据此设置系统光标形状 —— 系统硬件光标，零延迟、跟手。原生画面层不画本机指针。
- 对方自己移动鼠标（被控端有人在操作）时，viewer.js 现有的「对方指针」叠加层照常画（位置按 `R.videoToElement` 换算，与原生画面几何一致）。
- 连 Electron 被控端时画面里带指针（inFrame:true），行为与现在一样：默认「只显示对方的指针」。

### 18.10 键鼠事件从哪里捕获

- **原生模式仍由 WebView 捕获**：鼠标、滚轮、键盘事件进 viewer.js，沿用全部已在真机验证的规则（rAF 合并、`q` 序号、没按键时走 `input` 通道、停下 120ms 经 ctrl 补发、按键/拖动走 ctrl、滚轮前补发、失焦 release-all、mac CapsLock 处理）。
  NativeDataChannel 把消息交给 Rust：`input` 通道 `try_send`（不排序不重传），`ctrl` 可靠有序。
- 代价：WebView 进程收事件 → JS → invoke 回 Rust，预计 1–3ms，B5 用测量钩子单独量「DOM 事件时刻 → Rust 交给 SCTP 的时刻」。
- **触发原生捕获的条件**：该段 p50 > 4ms 或 p90 > 10ms，或 mac 全屏时透明 WebView 让合成多一帧（§18.16 风险 9）且需要把 WebView 隐藏。届时在原生层截获事件（mac `NSEvent addLocalMonitorForEventsMatchingMask`、Windows 子类化窗口过程），
  命中工具栏等界面区域（页面报告矩形）时放行给 WebView，其余按 viewer.js 同样的规则在 Rust 里发出。这是可选项，不在 B 段默认范围。
- 被控端注入线程模型不变（§7、§18.3）。

### 18.11 统计与延迟测量钩子（同一把尺子）

**统计**（`native_stats` 合成 W3C 字段，另每 10 秒在 ppdesk.log 记一行原生专有字段）
- inbound-rtp：`framesPerSecond`（按呈现计）、`framesDecoded`、`framesDropped`（追帧跳过 + 放弃）、`frameWidth/Height`、`bytesReceived`、`packetsReceived`、`packetsLost`、`nackCount`、`pliCount`、`firCount`、
  `freezeCount`、`totalFreezesDuration`、`totalDecodeTime`、`decoderImplementation`（如 `VideoToolbox(hw)`、`MF-DXVA`、`libvpx`）、`jitterBufferDelay`（填组帧等待时间，原生模式下正常应接近 0）。
- candidate-pair / local-candidate / remote-candidate：类型、协议、地址、`currentRoundTripTime`（webrtc-rs stats）——viewer.js 的「直连/中转」与局域网提示照常工作。
- 原生专有（日志）：组帧等待 p50/p90、解码 p50/p90、提交→上屏 p50/p90、重传补回数与耗时、放弃次数、关键帧数、RTP 队列溢出数、呈现模式（vsync 开关）。

**延迟测量**（dev-flags 构建才有，正式包没有）
- 测量方法与 main 的 `test/latency` 相同：被控端开探针窗口（`probe.ps1`；mac/测试画面用 FakeScreen 的探针模式），按鼠标位置变色；控制端逐帧看探针区域，记「鼠标事件 → 发出 mm → 收到 cur → 新帧到达 → 探针变色上屏」。
- 原生模式没有 DOM 画面可读，钩子放在原生路径：
  - 视频线程解码后，若有「已布置的试验」（`native_lat_arm{probe矩形, 期望颜色}`），读解码帧上探针区域的亮度：mac 锁 CVPixelBuffer 读 Y 平面（只读锁，几十 μs）；Windows `CopySubresourceRegion` 拷 40×40 到 staging 再 Map；VP8 直接读 I420。
  - 记录 `rt`（该帧第一个包到达）、`ct`（组帧完成）、`dt`（解码完成）、`st`（提交 present）、`pt`（mac `addPresentedHandler` 的上屏时刻；Windows 用 `GetFrameStatistics` / DComp 帧统计折算），与 harness.js 的 `{rt, now, pt}` 一一对应。
  - mm 的发出时刻 `tSend` 记在 Rust 把消息交给 SCTP 的时刻（等价于 harness 包装 `RTCDataChannel.send`），收到 cur 的时刻 `tCur` 记在 Rust 收到 ctrl 消息时。
  - 时钟：Rust 记单调时钟，导出时附同一时刻的系统时间；页面侧（DOM 事件时刻）用 `performance.timeOrigin + performance.now()` 的系统时间，两者在同机上误差 < 1ms。
- `harness-native.js`（注入 Rust viewer 页面，经 `PPDESK_E2E_DIR` 的 cmd.jsonl 执行）输出与 harness.js **相同格式的 trials**，`report.mjs` 直接复用；
  新脚本 `desktop/tests/latency-rs.mjs` 复用 `gwin.mjs`（探针、验证码、占用检查），`--viewer native|webview` 选模式，`--viewer electron` 时直接调用 main 的 measure.mjs 做基线。
- 鼠标移动用同一种方式产生：两边都在页面里派发合成的 `mousemove`（Electron 基线也加 `--synth-events` 选项改用同样的派发），事件时刻都取捕获阶段监听器的时刻。
- 校准（可选）：用一次外部尺子（本机 SCK 录控制端窗口探针区域，或 240fps 手机慢动作）同时测原生和 WebView，确认两种钩子测得的上屏时刻差 < 1 帧。

### 18.12 VP8 方案与实验数据

两条路：(a) 控制端 answer 只接受 H.264，让 Chromium 被控端改编 H.264；(b) 控制端加 VP8 软件解码（libvpx，BSD-3）。

**实验 1（本机 M5 Max，ffmpeg 9.0.2，1920×1080 类屏幕画面：浅底等宽文字以 240px/s 滚动 + 移动的窗口，300 帧，5Mbps）**，脚本在 `desktop/scripts/exp/codec-bench/`：

| 项 | 每帧耗时 | 说明 |
|---|---|---|
| libvpx VP8 编码（realtime，cpu-used −6，单线程） | 3.7ms | 速度档与 Chromium 桌面端 VP8 相近（未逐项核对 Chromium 参数） |
| libx264 编码（ultrafast + zerolatency，baseline，单线程） | 3.1ms | 只作参照：Chromium 用的是 OpenH264，比 x264 ultrafast 慢得多 |
| VideoToolbox H.264 编码（realtime，baseline） | 5.7ms（吞吐） | 与 §17 的 5.8ms 一致 |
| **libvpx VP8 解码（单线程）** | **1.42ms** | 2 线程无提升（单 token 分区的 VP8 码流只能单线程解） |
| ffmpeg 自带 vp8 解码（单线程） | 1.20ms | LGPL，只作参照 |
| H.264 软件解码（ffmpeg，单线程） | 0.43ms | x264 码流 |
| VideoToolbox H.264 解码（ffmpeg hwaccel） | 2.3ms（吞吐，含 ffmpeg 管线） | B 段用自己的同步解码再测单帧延迟 |

**实验 2（已有数据，gwin 谷歌云 4 核无 GPU，field-notes 画面与延迟第 8 条）**：Chromium 被控端 libvpx VP8 1080p 编码约 8ms，改 H.264（OpenH264）约 19ms。

**实验 3（未完成）**：用 Electron 45 回环 PeerConnection 直接量 Chromium 自己的 VP8 / H.264 编解码耗时与实现名（`desktop/scripts/exp/chromium-codec/`），
本次运行时 Mac 处于锁屏，窗口渲染暂停，测不出来；B1 解锁后补测并记入 §17（预期 mac 上 H.264 走 VideoToolbox 硬件，与 VP8 相近）。

**结论：选 (b)，同时保留 (a) 作为退路。**
- 无 GPU 的 Windows 被控端（gwin 这类云主机正是常见被控端）改 H.264 每帧多 11ms 编码时间、CPU 翻倍，60fps 时 19ms 已经超出 16.7ms 帧间隔；而 VP8 软件解码只要约 1.4ms（老机器按 3 倍估也 < 5ms）。
- libvpx：BSD-3 + Google 的 VP8 专利免费授权，与 AGPL-3.0-only 兼容；只编 VP8 解码器（`--disable-vp9 --disable-vp8-encoder --enable-realtime-only --disable-examples --disable-tools --disable-docs --disable-unit-tests`），
  静态库预计 +0.3–0.5MB/架构。FFI 只有 5 个函数（`vpx_codec_dec_init_ver`、`vpx_codec_decode`、`vpx_codec_get_frame`、`vpx_codec_destroy`、`vpx_codec_vp8_dx`），手写绑定，不引入 bindgen。
- 构建：mac 由 build.rs 从固定版本的源码包（校验 sha256）编译（arm64 用 NEON；x86_64 需要 nasm，CI 里 brew 安装），产物按版本缓存；Windows 用 vcpkg `libvpx:x64-windows-static`（MSVC 构建，同为 BSD）。cargo 特性 `vp8` 默认开。
- 退路：`vp8` 特性关掉或 libvpx 初始化失败时，answer 只接受 H.264（Electron 被控端会改用 OpenH264 / 硬件 H.264，能用但在无 GPU 机器上慢约 11ms），日志写明。

### 18.13 降级路径

| 情况 | 处理 |
|---|---|
| 启动时能力检测（进程内缓存）：mac 无 Metal 设备；Windows 建不了 D3D11 设备（含 WARP）；Windows 没有 H.264 解码 MFT 且没有 libvpx | 新连接直接用 webview 模式 |
| 原生会话初始化失败（解码器建不起来、画面视图插不进窗口、交换链失败） | 发 bye `reconnect`，以 webview 模式自动重连一次，toast「已切换到兼容显示模式」 |
| 运行中 10 秒内解码连续失败 5 次（期间收到过关键帧）、设备丢失恢复失败 | 同上 |
| 原生模式 ICE 失败，且服务器下发的 iceServers 里有 `turns:` 或 `transport=tcp`（webrtc-rs 用不了） | 以 webview 模式重连一次（WebView 支持 TCP/TLS 中转），日志写明「UDP 不通，改用兼容模式」 |
| 用户偏好「兼容显示模式」或环境变量 `PPDESK_VIEWER=webview`（正式包也认，便于远程排障） | webview 模式 |

- 降级只影响这一次连接；同一进程内同一原因连续触发 3 次后，本次运行内默认 webview（防止反复重连），日志与统计栏显示当前模式。
- webview 模式就是 M2 现在的控制端，行为不变；Windows 上可以顺带给 WebView2 加 `--force-fieldtrials=WebRTC-JitterEstimatorConfig/nack_limit:1000/`（AdditionalBrowserArguments），mac 的 WKWebView 做不到。

### 18.14 安全

- 原生模式下 SDP、DTLS 指纹、会话密钥都不进页面；页面能调用的原生命令只有 `native_attach/dc_send/stats/layout/close`（dev-flags 下多 `native_lat_*`），capabilities 只授权给 `viewer-*` 窗口，按窗口 label 找会话。
- `native_dc_send`：只允许本会话已打开的 `ctrl/file/input`；文本 ≤ 256KB（SCTP 上限），二进制单次 ≤ 4MB（垫片把多个 ≤ 256KB 的文件分片合并成一次 invoke，Rust 侧按 16KB 再切开发送）；`input` 通道只放行 `{t:'mm'}`。
- offer 指纹二次核对（§18.4）；被控端对 answer 的核对（M2）不变。
- 新增依赖：objc2-metal、objc2-quartz-core、objc2-app-kit（MIT/Apache-2.0/Zlib 系）、windows crate 的 DirectComposition / Direct3D11 / MediaFoundation 特性（MIT/Apache-2.0）、libvpx（BSD-3）；都与 AGPL-3.0-only 兼容。不参考、不复制 RustDesk（AGPL）和 CrossDesk（GPL）的代码。

### 18.15 实现步骤与验收

**A 段：许可、M2 遗留必修项、被控端去光标与形状同步、注入线程核查**

| 步骤 | 内容 |
|---|---|
| A0 | 按文件把 main 的 `src/renderer`、`SPEC.md`、`docs/field-notes.md`、`test/latency/` 同步到 feat/rust（`git checkout origin/main -- <路径>`，不做 merge 提交，不把发布线的其它改动带进来；用户要整体 merge 时另议），跑 `sync-ui.mjs`，修好互通测试 |
| A1 | 许可改 AGPL-3.0-only：workspace `license`、README「许可与自查」、本文 §0、打包元数据；加依赖许可检查脚本（`cargo metadata` 列出许可，不在白名单 MIT/Apache-2.0/BSD/ISC/Zlib/MPL-2.0/Unicode/CC0 的就失败），进 CI |
| A2 | **release 版出错不退出（必修）**：release `panic = "unwind"`；每个工作线程入口、所有 FFI 回调（VT 输出、SCK 输出/代理、MF、注入线程、文件写盘线程）包 `catch_unwind`，panic 时记 `FATAL` 与位置、只结束对应会话（抓屏/编码 → `capture-failed`，注入 → toast 后丢弃该事件并继续，原生解码/渲染 → 降级重连）；objc2 开 `catch-all`，把 ObjC 异常变成可捕获的 panic；清理非测试代码里的 `unwrap/expect`；dev-flags 加 `PPDESK_FAKE_PANIC=capture|encode|input|file` |
| A3 | M2 其它遗留：① 发送节奏：视频按包 pacing（速率 = max(2.5×目标码率, 2Mbps)，允许 10ms 的突发），弱网（目标码率 < 1.5Mbps）时试 VT 普通码控以压小 IDR（§4.2 实测 300k 时 IDR 25–40KB 对 107KB），真机比较延迟后再定；NACK 响应缓冲 4096；② 文件接收内存：以「已收未落盘字节」为准 pause/resume，webrtc-rs 数据通道事件积压也计入，内存有上限；③ 长文件名：按 UTF-8 字节截断（文件名 ≤ 255 字节，扩展名 ≤ 32 字节，给 ` (999)` 留位），普通情况与 filename.js 结果相同（misc-vectors 补用例）；④ 连接中途出错资源释放：HostSession 统一 teardown（Drop 守卫），任一阶段失败都停抓屏、编码、任务、通道、文件；⑤ SCK `queueDepth` 3 → 6（编码在途 + 最新帧槽 + IDR 保留帧会占住缓冲，3 个时 SCK 丢帧） |
| A4 | 被控端去光标与形状同步（§18.9）；创建 `input` 通道（不排序、`maxRetransmits:0`，与 host.js 同序：ctrl、file、input）并处理 `q` 序号（丢迟到的旧位置）；FakeScreen 默认不画指针（inFrame:false），保留画指针的模式覆盖 inFrame:true 分支 |
| A5 | 线程核查：注入在「ppdesk-input」线程（已是）；确认 Core 锁不跨 UI 调用持有、主线程对话框回调里不同步等待会话；光标、信令心跳都不依赖主线程；Info.plist 补 `NSLocalNetworkUsageDescription`；README 写 Clash 规则 `PROCESS-NAME,PPDesk`（Windows `PPDesk.exe`）→ DIRECT |

A 段验收：
- `cargo test`、clippy、CI 全绿；依赖许可检查通过。
- electron-to-rs 新增断言：收到 `cur-caps inFrame:false`；Electron 控制端被强制「显示本机指针」，CSS cursor 随 FakeScreen 模拟的形状变化；mm 经 `input` 通道到达、`q` 递增、迟到的旧位置被丢弃；滚轮前一条是 ctrl 上的 mm。
- `PPDESK_FAKE_PANIC` 四种各跑一次：进程不退出，对应会话以正确原因结束，紧接着的新连接正常出画面。
- 文件：1GB 文件接收期间 RSS 增量 ≤ 32MB；200 字节以上的中文长文件名能落盘；连接 50 次、每次在不同阶段（认证后、建连中、出画面后）强制失败，线程数和 RSS 回到基线（±5MB）。
- 真机（gwin，Rust 被控端安装到开发目录 `C:\Users\ppadmin\ppdev`，用前查占用）：控制端远程拖动被控端 PP远程 自己窗口的标题栏、点它的按钮，会话不卡死；最小化 PP远程 主窗口后画面、统计、光标照常；被控端光标形状变化在 Electron 控制端上 100ms 内跟随。

A 段完成情况（2026-12-02）：
- 与上表的差异：抓屏 / 编码中途出错的结束原因用 `host-crashed`（控制端已有文案「对方会话异常退出」），不用 `capture-failed`（那条文案是「授予屏幕录制权限」，会误导）；
  启动阶段失败仍是 `capture-failed` / `host-error`。panic 钩子先记 `FATAL panic（线程 …）`，随后被 catch_unwind 接住时再记一条 ERROR。
- objc2 只开 `exception`（光标形状查询用 `objc2::exception::catch`），没开 `catch-all`（会给每个 msg_send 加开销）；SCK 回调、编码、抓屏线程是 Rust 侧 catch_unwind。
- 验收覆盖：electron-to-rs 新增 cur-caps / 本机指针 / 形状跟随 / input 通道计数断言；迟到的旧位置丢弃与「滚轮前 ctrl 补发」由单测（`accept_move_seq`）和日志计数覆盖
  （本机回环不会乱序，端到端测不出丢弃）；`PPDESK_FAKE_PANIC` 四种、主线程阻塞、反复断开、大文件内存见 `tests/robustness.mjs`（连接次数 9 次、文件 128MB，比验收写的 50 次 / 1GB 少，CI 时间考虑）。
- 未做：VT 普通码控压小 IDR（要真机弱网对比）；gwin 真机（拖被控端自己窗口标题栏、最小化主窗口、真实光标形状 100ms 跟随）；Windows 光标形状只在交叉编译 / CI 上验证过。

**B 段：mac 原生收流、解码、渲染、本地指针、测量钩子**

| 步骤 | 内容 |
|---|---|
| B1 | 三个小实验（每个 ≤ 半天，结论写进 §17）：① viewer 窗口里透明 WKWebView 叠在 CAMetalLayer 视图上，事件都到页面、画面可见；② webrtc-rs answerer 与 Chromium offer（Electron 被控端）互通：VP8/H.264 选择、三个数据通道、TWCC、无 RTX 时的普通重传；③ RTP 泵在 12Mbps / 1440p 下不丢包（驱动到轨道队列 256 不溢出）；补测 §18.12 实验 3 |
| B2 | 新 crate `ppdesk-rtc`（从 ppdesk-host 挪出共享部分）和 `ppdesk-viewer`：包缓冲、组帧、H.264/VP8 解包、可解码判定、NACK/PLI 状态机 —— 纯逻辑，用模拟丢包/乱序/重复/迟到重传的单测覆盖（含 webrtc-rs 打包器生成的包与录下的 Chromium 包） |
| B3 | ViewerMedia 会话（§18.4）、SessionManager 的 NativeOffer 效果、NativePeer 垫片与 CSS、VT 同步解码、Metal 呈现、几何与 DPI、最小化处理、模式选择与降级（§18.13）、偏好文件 |
| B4 | libvpx VP8 解码（build.rs、CI 缓存、许可声明进「关于」与 README） |
| B5 | 统计合成、测量钩子、`harness-native.js`、`latency-rs.mjs`；FakeScreen 时间条码的同机延迟测试进 CI；`PPDESK_FAKE_RTP_LOSS`（接收端按比例随机丢 RTP，测恢复） |

B 段验收：
- 原生模式下 `rs-to-rs`（H.264）与 `rs-to-electron`（VP8）跑通现有全部断言（认证、画面、键鼠、剪贴板双向、24MB 文件、显示器切换、画质、断开、重连），且没有垫片「未实现」日志；强制解码器初始化失败时自动以 webview 模式重连成功。
- 同机 FakeScreen 时间条码：原生模式「抓屏 → 上屏」p50 比 webview 模式低（CI 记录两者），解码 p50 ≤ 4ms、提交 → 上屏 p50 ≤ 1 个刷新周期 + 2ms。
- `PPDESK_FAKE_RTP_LOSS=5`：没有 > 1 秒的冻结，PLI 每分钟 ≤ 10 次，组帧等待 p50 < 5ms；`=20`：画面持续更新（不定格），恢复 ≤ 1 秒。
- 真机（gwin 被控端 → 用户的 Mac 控制端，跨公网，同一 RTT 状态下三组对比：Electron 控制端、Rust webview 模式、Rust 原生模式，各 60 次）：原生模式鼠标 → 画面 p50 ≤ RTT + 80ms、p90 ≤ RTT + 150ms；
  RTT ~200ms 有丢包的状态下，原生模式不再出现「多等一个 RTT」（组帧等待 p50 < 10ms），p50 比 Rust webview 模式至少低 RTT 的一半；只显示一个指针、形状跟随；拖窗口、滚网页 ≥ 30fps，冻结次数在统计里可见。
- 连续 30 分钟原生会话：不掉线，RSS 增长 < 20MB，控制端 CPU（1080p60）记录在 §17。

B 段完成情况（2026-12-02，mac）：
- 代码：`crates/ppdesk-viewer`（组帧 / 解包 / NACK-PLI 状态机、`pipeline.rs` 解码线程 + 呈现线程 + 最新帧槽、`session.rs` webrtc-rs answerer、`mac/vt.rs` VT 同步解码、`mac/render.rs` Metal、`vpx.rs` libvpx FFI）；
  `ppdesk-core` 的 `NativeOffer / NativeSignal / NativeStop` 效果与 `NativeState`；`src-tauri/src/native.rs`（画面视图插入、命令）；bridge 里的 `NativePeer` / `NativeDataChannel` 垫片（viewer.js 零改动）。
- 与设计的差异：
  - 降级：建立前任一步失败（能力检测、插画面视图、建解码器、协商）都在发 answer 之前，offer 直接交给页面走 WebView 播放（不需要 bye + 重连，用户无感）；
    运行中失败（连续 3 个关键帧都解不出、解码线程 panic）发 bye `viewer-error`、结束并提示「本机画面解码出错，已改用兼容播放模式，请点击「重新连接」」，
    该窗口之后一直用 WebView（`no_native`）；「自动重连一次」没做，因为重连要重新输验证码（信任设备可以自动的情况留到 M4 与偏好文件一起做）。
  - 丢包测试开关改成 `PPDESK_FAKE_NET_LOSS`（被控端在 NACK 缓冲之后丢 RTP，等价于网络丢包，能被重传补回），没做接收端丢包的 `PPDESK_FAKE_RTP_LOSS`：
    接收端在 SRTP 解密前丢包时，重传包会被 SRTP 重放保护拒绝，测不出 NACK。
  - 统计：webrtc-rs 的统计按 W3C 改了单位与 id（timestamp 毫秒、jitter 秒、候选 id 去前缀），页面统计栏的「直连 / 中转」才对得上；入站视频统计由管线合成，另有 `ppdeskNative` 字段
    （编码、平均解码 / 上屏耗时、缺包 / 恢复 / 放弃、可绘制区域与画面落点）。
  - 测量钩子是 dev-flags 无关的 `native_lat` 命令（只读时间条码，不开就不读）；`harness-native.js` / `latency-rs.mjs` 合进 `tests/rs-native.mjs` 的延迟对比步骤。
  - 指针：沿用 A 段（系统光标即对方指针，cur-caps inFrame:false），原生模式不另画指针；键鼠仍由 viewer.js 捕获，经垫片 `native_dc_send` 发出（input 通道不排序、带 q；ctrl 补发与滚轮前补位置不变）。
- 测试：单测（组帧、解包、NACK、几何、统计合成、codec 选择、条码）；`tests/loopback.rs`：同进程 Rust 被控端 ↔ 原生控制端（60 帧、数据通道、文件、延迟样本），
  被控端出口丢包 5%：120 帧中缺 15 包全部 NACK 补回、无冻结；20%：缺 72 包补回 69、放弃 3、冻结 1 次；
  `tests/rs-native.mjs`（GUI 全流程，见 README）与 `rs-to-electron.mjs` 的原生（VP8 + libvpx）/ webview 两种模式进 CI interop-mac。
- 未做：真机（gwin → 用户 Mac 跨公网）三组对比、30 分钟长测、偏好文件「兼容显示模式」、最小化时停止呈现（现在拿不到 drawable 时直接跳过这一帧）。

**C 段：Windows 原生解码渲染 + CI**

| 步骤 | 内容 |
|---|---|
| C1 | 小实验（先做，决定方案）：DComp `topmost=FALSE` 视觉 + 透明 WebView2，在 gwin 和 CI 截图验证画面透出、事件仍到页面；不通过就按 §18.16 风险 1 的备选方案重新评估，C 段其余步骤推迟 |
| C2 | MF H.264 解码（DXVA / 软件、低延迟模式）、D3D11 着色呈现（交换链 waitable、最大延迟 1）、DComp 叠加、WM_SIZE / DPI / 全屏 / 最小化；libvpx 经 vcpkg |
| C3 | CI：windows-latest 原生模式 e2e（WARP + 软件 MFT）、mac 原生模式 e2e、两平台时间条码延迟冒烟、体积检查（单架构 dmg ≤ 15MB 不变）、依赖许可检查 |

C 段验收：
- CI 两平台原生模式 e2e 全绿（Rust 被控端 H.264、Electron 被控端 VP8 两种都跑）。
- gwin 作控制端（无 GPU：软件解码 + WARP）连 Rust 被控端（FakeScreen 探针模式）和 Electron 被控端：画面、键鼠、文件、降级都正常；鼠标 → 画面 p50 ≤ RTT + 80ms；1080p60 控制端 CPU 记录在 §17。
- Windows N 版行为符合 §18.7（VP8 可用，H.264 降级并提示）——没有真机时用卸载 H.264 MFT 的方式在 CI 模拟能力检测分支。

C 段完成情况（2026-12-03，Windows）：
- 代码：`ppdesk-viewer/src/win/`（`mod.rs` 共享 D3D11 设备与能力检测、`mf.rs` Media Foundation H.264 解码、`render.rs` D3D11 着色呈现 + DirectComposition 画面层）；
  `decode.rs` 新增 `Planes::Nv12` 与 `Planes::Texture`（DXVA 输出的 D3D11 纹理不回读 CPU）；`present.rs` 的 `color_rows` 由 mac / Windows 共用；
  `src-tauri/src/native.rs` 的 Windows 分支（主线程挂画面层、WebView2 背景设为透明）；libvpx 经 vcpkg `libvpx:x64-windows-static-md`（CI 缓存）。
- C1 结论（H-W1 通过）：DComp 视觉 `CreateTargetForHwnd(topmost=FALSE)` 放在窗口内容下面，窗口用 DWM 模糊透明（空区域）去掉 GDI 背景，WebView2 背景色 A=0，
  页面内容（工具栏、菜单、提示）照常盖在画面上，事件都到页面；CI 上读合成后的屏幕像素同时读出画面层条码和页面方块，gwin 整屏截图同样。
  备选的子窗口方案画面不可见（WebView2 自己的 DComp 视觉盖住），不用；`dcomp-noblur` 在 CI 上也可见，保留作排查开关。
- 与上表 / 设计的差异：
  - 解码：先试 DXVA（`IMFDXGIDeviceManager`，只在硬件适配器上），不行用软件 MFT；`CODECAPI_AVLowLatencyMode` 在设类型前打开；输出 NV12，
    DXVA 输出拷进自己的 4 个 NV12 纹理环（解码器的纹理数组不直接绑着色器），软件输出按 `MF_MT_MINIMUM_DISPLAY_APERTURE` 裁掉对齐行（1080 → 1088）。
    色彩按 `MF_MT_YUV_MATRIX` / `MF_MT_VIDEO_NOMINAL_RANGE`，缺省按 720p 以上 BT.709、limited。
  - 「上屏」时刻：Present 之后等交换链可等待对象置位（最多 50ms，DWM 已取走这一帧），没等到的帧不计入已上屏（统计里 `notShown`）；
    渲染前也等可等待对象（最多 100ms，超时这一帧不画，窗口最小化 / 被遮住时不空转）。
  - 能力检测在临时线程里做：主线程如果先被 Media Foundation 初始化成 MTA，tao 之后在主线程 `OleInitialize`（拖放）会失败（RPC_E_CHANGED_MODE）。
  - 垫片修正（mac 同样受益）：页面晚接上原生会话时，排队的 `dc-open` 之后紧跟的消息原来会被丢掉（通道下一轮事件循环才 open），CI 上偶发收不到显示器列表；现在先攒着、open 后按序补发。
  - Windows N 模拟用 `PPDESK_FAKE_NATIVE_FAIL=no-h264`（能力检测当作没有 H.264 MFT）：Rust 被控端只给 H.264 时 answer 前改用 WebView2 播放；真 N 版没测。
  - 测试：`tests/rs-native.mjs` 在 Windows 上跑全流程，另用 e2e 命令 `screenPixels`（一次 BitBlt 读合成后的屏幕）验证两层都可见；`rs-to-electron.mjs` 原生（VP8 + libvpx）与 webview 两种都进 CI interop-win（不再 continue-on-error）。
- gwin 真机（2026-12-03，先查占用：本机无测量进程、gwin 上别的任务的 pp019 已停 10 分钟后才开始；只启停自己的进程，测完全部停掉）：
  - gwin（Windows Server 2022）原本没有 WebView2 运行时，Rust 版直接 panic「Could not find the webview runtime」；装了微软签名的 Evergreen 独立安装包（158.0.4370.45）后正常。
    正式安装包 `webviewInstallMode = embedBootstrapper` 会自动装；单独拷 exe 的情况（便携版 / 测试）启动时应给出提示而不是 panic —— 留到 M6 打包时做。
  - Rust 原生控制端 → gwin 上的 Electron 被控端（开发运行时，独立 userData，真实桌面 1920×1080）：VP8 → libvpx，原生画面 + 工具栏正常，鼠标移动到达被控端，断开正常；
    → Rust 被控端（测试画面）：H.264 → MF 软件解码，键鼠经 input 通道到达（10 条，迟到丢弃 0），延迟见 §17。
  - 没测：跨公网（gwin ↔ 用户 Mac）、鼠标 → 画面的外部尺子测量、文件 / 剪贴板（CI 覆盖）、DXVA 硬件解码路径（CI 与 gwin 都没有 GPU）、真 Windows N、1080p60 的真实动态画面。

### 18.16 风险清单

| # | 风险 | 影响 | 应对 |
|---|---|---|---|
| 1 | 透明 WebView2 透不出父窗口的 DComp 视觉（H-W1） | Windows 原生画面被 WebView 盖住 | **已验证不成立（C1 通过，见 C 段完成情况）**。C1 先验证。备选 ①：画面放在 WebView2 上方的子窗口，用 `SetWindowRgn` 挖出工具栏等界面区域（页面报告矩形），画面区的键鼠改原生捕获（§18.10 的可选项提前做）；备选 ②：Windows 暂用 webview 模式（加 field trial），mac 先上原生 |
| 2 | webrtc-rs 接收侧不够成熟：轨道事件队列 256 满了丢 RTP、与 Chromium offer 的协商细节（extmap、RTX/RED 的拒绝方式）、控制端也不支持 TCP/TLS 中转 | 丢包变多、连不上 | B1 实验；RTP 泵只做转发；溢出计数并 PLI；ICE 失败按 §18.13 用 webview 模式重连；必要时给 webrtc-rs 提 PR 或在 `=` 锁版本下打补丁 |
| 3 | 不再有 libwebrtc 的平滑、FEC、RTX、成熟的接收端带宽反馈 | 网络抖动时画面「一顿一顿」，高丢包时恢复慢 | 远程桌面以低延迟优先（Parsec 同样不做平滑缓冲）；冻结、追帧、恢复时间都进统计，B5 真机评估；需要时加 FlexFEC（webrtc-rs 有实现）或一个用户可选的「平滑」档（≤ 1 帧缓冲） |
| 4 | NativePeer 垫片跟不上 viewer.js 的变化 | 原生模式下某个功能失效 | 垫片对未实现属性记日志；CI 原生模式 e2e 断言没有这类日志；同步 main 的 renderer 时必跑 |
| 5 | 解码器差异：MS H.264 解码器不开低延迟会攒帧；VM 上没有硬件解码；SPS 变化；Chromium 硬件编码器出 High profile | 延迟高或花屏 | 低延迟模式在开始流之前设置并断言「一进一出」；软件退路；SPS 变化重建会话；Main/High 都接受 |
| 6 | libvpx 三个目标的构建复杂（nasm、MSVC、交叉编译 x86_64 mac） | CI 变慢或失败 | 固定版本 + 缓存；`vp8` 特性可关，关掉时退成只接受 H.264 |
| 7 | 两种钩子（rVFC 与 Metal presentedHandler）测得的「上屏」不完全等价 | 对比失真 | 同一套 trial 格式与事件派发方式；用外部尺子校准一次（§18.11） |
| 8 | Tauri / wry 升级改变窗口视图层级，插视图的代码失效 | 原生画面不显示 | 插视图封装在一个函数里、失败即降级；CI e2e 检查呈现帧数 > 0；Tauri 仍 `=` 锁版本 |
| 9 | mac 上透明 WKWebView 叠在画面上，全屏时拿不到直接扫描输出，可能多一帧合成 | 延迟多约 1 个刷新周期 | B5 实测；必要时做原生捕获后在工具栏收起时隐藏 WebView |
| 10 | 色彩：VP8 无色彩信息（按 BT.601），H.264 按 VUI；范围（limited/full）弄错会发灰或过饱和 | 画面颜色不对 | 着色器按帧参数转换；单测用色块帧比对误差 ≤ 3 |
| 11 | 呈现线程等 drawable / 交换链时阻塞 | 呈现变慢 | 解码不等呈现（最新帧槽）；`maximumDrawableCount = 2`、waitable 交换链；超时记日志 |
| 12 | 原生模式的代理问题：Clash TUN 下 Rust 进程同样会被代理 | RTT 变大、丢包 | 文档写 `PROCESS-NAME,PPDesk` 规则；选中候选对是 198.18.0.0/15（fake-ip）或经 TCP 时在统计栏提示「流量被代理」 |
| 13 | `panic = "unwind"` 增加体积 | 安装包变大 | 预计 +5–10%，在 14MB 可执行文件预算内；超了再看 `cargo bloat` |
| 14 | gwin 被多个任务共用、Mac 锁屏时窗口不刷新 | 真机测试结果不可信或卡住 | 测前查占用（本机 measure.mjs / connect-remote、gwin 日志、探针窗口），占用就等；锁屏就等解锁或改用 CI，不误判为代码问题 |

### 18.17 审查问题处理（2026-12-03）

M3 完成后的代码审查列出 14 条（含 1 blocker、6 major），逐条核实后处理如下。

| # | 问题 | 结论 | 处理 |
|---|---|---|---|
| 1 | 组帧器把「还在按序陆续到达」的大帧当成卡住：超过 `giveup_after` 就放弃参考链并 PLI（blocker；两条审查重复） | 成立（单测复现：200 包的 P 帧 4ms/包按序到达 → 0 帧输出、PLI） | 只在**确实缺包**时计时：起点是最早缺包的发现时刻；没有已知缺口却组不成帧（尾包丢失）时按「最后一个新包之后没有进展」计。新增单测：RTT 2/5/50ms 下 200 包 P 帧、150 包 IDR 慢速到齐都输出且不发 PLI；尾包丢失后 80ms 放弃。「give_up 时保留后面参考链连续的帧」不做：H.264 / VP8 的 RTP 里没有帧依赖信息，缺了一帧之后的 P 帧都不能保证可解，只有关键帧可以接上（原逻辑已会跳到后面完整的关键帧） |
| 2 | 组帧器的 RTT 从没设置过，一直按默认 100ms | 成立（webrtc-rs 候选对 RTT 常报 0，ctrl ping/pong 没接） | Actor 解析页面 ctrl 通道上的 `pong`（页面每 2 秒 ping）算往返，取最近 4 次最小值，再与候选对 RTT（>0 时）取小；统计加 `ppdeskNative.rttSource`（default / ice / ctrl），`rs-native.mjs` 断言来源不是 default 且同机 < 100ms |
| 3 | VT：SPS/PPS 变了而会话「能接受」时没换格式描述，新码流按旧参数集解码；-12911 等错误不重建会话 | 成立（代码逻辑；本机 VT 对改尺寸 / 改 level 都回答不能接受，复现不了，但 Chromium 同样先换格式再判断） | 能接受时换上新的格式描述；任何解码错误（调用失败或回调状态非 0）都丢掉会话，下一个关键帧重建。单测：同一解码器依次解 640×360 / 1280×720 / 不同码率 / 640×360 的 IDR、坏数据之后再解 320×240，尺寸都对；改 level 后会话里的格式描述是最新的 |
| 4 | 呈现线程先取帧再阻塞等 drawable / 可等待对象，画的是等待前的旧帧；超时后帧已取走、不再重画 | 成立 | `Presenter` 拆成 `prepare`（拿 drawable / 等可等待对象）和 `present`：先准备、再从槽里取最新帧；准备失败时帧留在槽里、稍后再试 |
| 5 | 被控端限速只按目标码率（2.5×，突发 10ms），带宽充足时大帧被人为拉长、后续帧排队 | 成立 | 加链路估计：从 2.5×目标码率起步，RTCP RR 2 秒内无丢包（< 1%）就 ×1.5，上限 50Mbps；有丢包退回 2.5×目标码率。局域网约 8 秒放到上限，100KB 的帧 16ms 发完（原来 5Mbps 档 64ms）。「积压时丢未发送的 P 帧」没做：丢了就要补更大的 IDR，放宽速率后排队已大幅缩短；真实桌面滚动的前后对比待 gwin 补测 |
| 6 | 「端到端延迟质的下降」结论数据不足 | 成立 | §17 相关行注明「仅测试画面、同机」，§15 M3 写明验收数据未齐；补测清单见 §17 末行 |
| 7 | VP8 不限分辨率：恶意对端发 16383×16383 关键帧可让控制端分配数 GB | 成立 | 解码前解析 VP8 关键帧头，超过 8192 或面积超过 8192×4352 按解码失败（PLI，连续 3 次结束会话），不交给 libvpx；所有解码结果再查一次；mac 的 libvpx 加 `--size-limit=8192x8192`（Windows 的 vcpkg 版靠 Rust 侧检查）；收包队列改为有界（4096 包，满了丢包、由组帧器 NACK） |
| 8 | 解码跟不上时积压无上限、延迟一路上涨 | 成立 | 视频线程每批记最老的包排队了多久：≥ 150ms 且手里不止一帧时不追了——非关键帧全跳、请求关键帧（Parsec 的做法）；一批里有关键帧时之前的帧不解；统计 `backlogResyncs / backlogSkipped / queueDrops`。libvpx 线程数仍为 1（§18.12 实验 1：单 token 分区的 VP8 码流多线程没有收益） |
| 9 | `native_result` 先清状态再核对 conn_id，旧连接的结果会丢掉新连接 Pending 的 offer / ice；NativeStop 只按窗口删会话 | 成立 | 先核对 conn_id 与 Pending 再取走状态；`NativeStop` 带 conn_id，`NativeManager::stop` 只删同一连接的会话；会话建好时先问 `native_pending`，不是当前连接就直接关掉、不进表。新增 core 单测 |
| 10 | 原生 Windows 的「上屏」取可等待对象置位时刻（比显示早），mac 的完成时刻回退样本与 presentedTime 混在一起 | 成立 | Windows：置位后按 `DwmGetCompositionTimingInfo`（上次垂直同步 + 刷新周期）推到下一次垂直同步，作为显示时刻（与 rVFC expectedDisplayTime 同义），取不到节拍时标为估计值；样本加 `est`，latency-rs 把估计值样本单独统计（`estimated / p50Real / p50Est`）。DComp 交换链不支持 `GetFrameStatistics`，没用 |
| 11 | 测量钩子在解码后、进槽前同步回读显存（DXVA 路径），拖慢被测路径 | 成立（只影响有 GPU 的 Windows 真机） | 读像素挪到呈现线程、这一帧交出去之后；Windows 只拷包含采样点的最小矩形，暂存纹理按尺寸复用 |
| 12 | VP8 输出每帧分配并清零、再整帧上传 | 部分成立 | 去掉清零、行宽等于 stride 时整块拷贝；「解码线程直接写进轮转的 GPU 纹理」涉及两平台呈现器的纹理所有权，留到 M3 收尾的性能项（1080p60 实测后再定） |
| 13 | libvpx 等静态链接的原生库不在许可检查范围，安装包没附第三方声明 | 成立 | `check-licenses.mjs` 登记原生依赖（版本须与构建脚本一致），`--native-dir` 核对实际链接的 libvpx（vcpkg 看 spdx 的版本与许可）；生成 `THIRD_PARTY_NOTICES.txt`（libvpx LICENSE / PATENTS + 全部 Rust 依赖的许可文本，相同文本合并）提交进仓库，`bundle.resources` 打进安装包，依赖变了没重新生成时 CI 失败。vcpkg 端口仍未锁版本（manifest baseline 要改 CI 的 vcpkg 用法，留到 M6） |
| 14 | RTP 通道无界（与 #7、#8 同源） | 成立 | 见 #7、#8 |
| 15 | （处理后 CI 新发现）Windows 原生 5% 丢包步骤 30 秒不出画面：接收 30fps、解码 0 | 成立 | 开局关键帧第一个包（SPS/PPS）丢了时，组帧器会从 IDR slice 组出没有参数集的关键帧；新建的 MF 解码器只会一直要输入、不报错，也没人再请求关键帧（VT 会报错所以 mac 能恢复）。解码前检查：H.264 解码器还没见过参数集时，缺 SPS/PPS 的关键帧按解码失败请求关键帧；任何解码器连续 30 帧没有输出也请求关键帧。CI 复跑：Windows 丢包 5 秒解码 155 帧、恢复 35 包、放弃 0 |
| 16 | （预览版真机测试，win188）Rust 被控端在 win188（Win11 22000，GTX 1050 Ti 未接显示器，另有 GameViewer 虚拟显卡）上一直不出画面：控制端停在「验证通过，正在等待对方画面」 | 成立（`probe` 复现：DuplicateOutput 成功，AcquireNextFrame 一直超时，4 秒 0 帧；Electron 被控端在同一台机器有画面） | 抓屏线程记录 DXGI 建好的时刻，1 秒内一帧都没给就本次抓屏改用 GDI、不再重试 DXGI（log `DXGI 1000ms 内没有给出画面…改用 GDI 抓屏`）。修复后同一台机器 `probe` 4 秒 41 帧（GDI 2560×1440 约 13fps）。正常机器上 DXGI 第一次取帧就给整屏，不受影响 |
| 17 | （0.2.0 用户实测）Mac 控制端 ↔ 局域网 Windows 被控端（直连 RTT 5–10ms）接收帧率一直 8–11fps，光标每秒移动 26 次也不变 | 成立（根因：#16 的「DXGI 建好 1 秒内没帧就本次改用 GDI」在**有显示器的正常机器**上误判——画面静止时 AcquireNextFrame 本来就超时，有的驱动连首帧也要等到下一次画面变化；被当成没显示器，永久切到 GDI，BitBlt 1920×1200 一帧约 100ms） | 抓屏路径改成状态机 `ppdesk-media::capture_policy`（平台无关、单测覆盖）：DXGI 建好还没给过画面时 GDI 同时出画面（不黑屏）；DXGI 一给出画面更新（LastPresentTime≠0，只有光标的帧不算）就只用 DXGI；只有 GDI 比对到画面在变（≥3 次、≥2 秒）而 DXGI 仍一帧不给才降级 GDI，每 30 秒重建 DXGI 再试；静止超时不算失败。GDI 按帧率间隔抓、画面没变不出帧。路径变化写日志「抓屏路径 A → B」；被控端每 10 秒记「视频 抓屏 DXGI 28fps 编码 …」，并经 ctrl `host-stats` 发给控制端写进它的 [视频] 日志。档位上限不变（均衡 30fps / 5Mbps，码率从上限起步，低码率是画面静止所致） |
| 18 | （0.2.0 用户实测）Mac 上 Rust 版反复「连接失败 wss://desk.prompt2app.dev IO error: tls handshake eof」，同机 Electron 版少见（用户开着 Clash TUN fake-ip + 系统代理） | 部分成立（本机 2026-12-03 复测直连 / 经代理各 5 次都成功，握手 3–4s，与 curl 相同；没能复现 EOF） | 差别在 Electron（Chromium）走系统代理（HTTP CONNECT 到 Clash），Rust 版直连 fake-ip 经 TUN。`ppdesk-signal::net`：读环境变量 / mac `scutil --proxy` / Windows 注册表的 HTTP(S) 代理与例外列表，有代理先经代理连，失败下一次直连（反之亦然），通了的优先；直连 IPv4 优先、每地址 5s；TLS 带 ALPN http/1.1；退避上限 30s→10s 加 ±20% 抖动；心跳 25/60s→15/45s；失败日志写明路线、地址、错误原因链。`cargo run -p ppdesk-signal --example probe` 排障 |
| 19 | 断开后查看窗口行为不一致（跨机直接关窗，回环留在断开页） | 成立 | 统一：自己点「断开」或对方正常结束（peer-closed / host-closed / host-disconnected）都关窗、显示主界面并提示「已断开与设备 … 的远程控制」/「设备 … 已结束远程控制」（日志「回到主界面：…」）；出错结束（网络中断、解码出错、对方未开启远程协助等）仍留在断开页，有原因和「重新连接」 |
| 20 | 控制端工具栏：鼠标碰到窗口顶部（远端浏览器标签 / 地址栏）就弹出挡住操作 | 成立 | 与 Electron 版 d5b7065 相同：去掉顶部整条热区，只有停在中间把手 200ms 或点击才展开；rs-to-electron 加断言（顶部把手以外停留不展开、快速划过把手不展开） |
| 21 | 被控端「正在远程控制本机」提示条 560×48 固定在屏幕顶部正中、一直完整显示，挡内容 | 成立 | 行为与 Electron 版 94634f2 / 4d0a33f 一致：`src-tauri/src/overlay_logic.rs`（纯函数 + 单测）+ `overlay.rs`（每 100ms 读全局鼠标）：完整显示 3 秒 → 顶部偏右 96×22 半透明小标签、点击穿透 → 停留 600ms 展开、离开 1s 缩回；拖动后记住位置（`<userData>/overlay-pos.json`，显示器变了回默认）；「隐藏」后托盘提示「远控中」、菜单「显示提示条」；远程输入后 1.5s 内的隐藏不生效；新会话接入重新完整显示 3 秒；会话中不能被 Alt+F4 / Cmd+W 关掉。未移植：设置项「被远程控制时显示顶部提示条」、隐藏时的系统通知 |
| 22 | 图标、窗口标题和 Electron 版分不清；mac 授权提示里写「PP远程」 | 成立 | 新图标由 `scripts/build-rs-icons.mjs` 从 build/icon.svg 派生（下半个 P 改橙色 + 右下角「RS」角标，Windows 底板铺满），icns / ico / png / 托盘全换；壳把 `brand::PRODUCT_NAME` 注入页面（`__PPDESK_BOOT__.appName`），查看窗口标题、mac 授权提示用它。`package-check.mjs --static`（CI vectors 任务）核对图标与 Electron 版不同且是橙色版、界面用壳提供的名字；dmg 检查核对 .app 里的 icns |
| 23 | 同一局域网却走了中转时（mac 本地网络权限被关）只在工具栏小字提示 | 成立 | rtc-common `localNetworkPrompt`（单测在 test/unit/network.test.js，CI interop-mac 跑）：mac 上弹系统提示框（每次运行一次），「打开系统设置」→ `x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork`（与 Electron 版 openPermissionSettings('localNetwork') 同一链接） |
| 24 | Windows libvpx 声明写 1.17.0，实际 vcpkg 给的是 1.16.0；静默安装 /S 也建桌面快捷方式 | 成立 | `check-licenses.mjs` 分别登记 mac 1.17.0 / Windows 1.16.0（vcpkg spdx 版本不符时 CI 失败，提示改登记）；NSIS `installerHooks`（`src-tauri/windows/hooks.nsh`）：/S 安装默认不新建桌面快捷方式（`/DESKTOP` 可要），覆盖安装保留原有的；package-check 核对 |
| 25 | （0.2.1 用户决定）产品显示名去掉「预览版」 | — | 产品名「PP远程 Rust」（brand.rs / tauri.conf / Info.plist / 托盘 / 窗口标题）；主界面左上角「PP远程」后加橙色「Rust」小标（app.js 按壳注入的 appName 显示，Electron 版没有），左下角版本「v0.2.1 Rust」；安装包名去掉 `-preview`。identifier、可执行名、userData **不变**（保住已授权的权限和设备 ID）。Windows 安装目录 / 卸载项随产品名变，`hooks.nsh`（带 UTF-8 BOM，NSIS 才按 UTF-8 读中文旧名）在 PREINSTALL 里读旧卸载项 `PP远程 Rust预览版` 的 InstallLocation，`uninstall.exe /S _?=<目录>` 就地静默卸载（不加 /DELETEAPPDATA）并删旧注册表项；mac 旧 .app 由用户删。图标改用用户选定的方案 A：原图标不动、右下角橙色「RS」角标（package-check 核对右下角橙色占比） |
| 26 | （0.2.1 用户需求）被控端提示条加右键菜单 | — | 与 Electron 版 3577447 / 6c525c7 一致：`overlay_logic::context_menu_items`（纯函数 + 单测）给「隐藏提示条（本次远控期间）/ 断开此远程控制 / 全部断开」，`overlay.rs context_menu` 用 Tauri 原生菜单 `popup_menu`，点击在 `on_menu_event` 按 `ovm:` 前缀分派；隐藏仍走 `OverlayMgr::hide`（远程输入后 1.5s 内拒绝）。Tauri 版拖动用 `startDragging`（只在左键），右键照常触发页面 contextmenu，不需要 Electron e435ddc 的 system-context-menu 拦截 |
| 27 | （0.2.1 用户需求）控制端「记住密码」，与 Electron 0.1.10（5782dbd）互通 | — | 协议见仓库 docs/protocol.md（main 分支）：被控端成功回包加 `matched`（同 via）；控制端 `auth::remember_decision`（勾了 + via=fixed + matched 缺省或一致才保存，临时码不存，没勾则清除）；第一个带 `ys.fixed` 的 challenge 且有保存的密码 → 只回应 fixed 份额自动认证，viewer 不弹框（challenge 带 `autoAuth`）；bad-code → 清除并 `savedInvalid` 提示；每个会话只试一次，「重新连接」重置。存储 `ppdesk-core::vault`：mac 钥匙串里一把随机主密钥 + AES-256-GCM（AAD=设备 ID，`kc:`），Windows DPAPI（附加熵含设备 ID，`dpapi:`），Linux 不保存；config.json `devices[].savedPw` 只认这些前缀，界面只拿 `savedPassword` 布尔值。测试：ppdesk-auth / store / vault 单测、ppdesk-core/tests/session.rs 3 个流程、rs-to-electron e2e 4 步（PPDESK_FAKE_SAFESTORAGE=1 不碰钥匙串）、mac 真钥匙串 `--ignored` 测试 |
| 28 | （0.2.1 真机验证，gwin）Windows 上右键展开的提示条弹出的是系统窗口菜单（还原 / 移动 / 大小 / 最小化 / 最大化 / 关闭 Alt+F4），不是「隐藏 / 断开」菜单 | 成立 | overlay.css（从 Electron 同步）里 `.bar` / `.mini` 是 `-webkit-app-region: drag`，WebView2 把它当标题栏，右键走系统菜单、页面收不到 contextmenu；拖动其实已由 bridge 的 `startDragging`（只在左键）实现。bridge 在提示条窗口里加样式把 app-region 改成 no-drag；electron-to-rs 加断言（提示条 `#bar` / `#text` 的计算样式不是 drag） |

## 19. 预览版发布：与 Electron 版并存（2026-12-03）

用户要求：Rust 版先以预览版发布，**和已安装的 Electron 版 PP远程 必须能并存、互不覆盖**；发 GitHub Release 时是 prerelease、不能成为 latest。

### 19.1 名字与标识（`src-tauri/src/brand.rs`，单测核对与 tauri.conf.json 一致、与根目录 package.json 的 Electron 配置不同）

| 项 | Electron 版 | Rust 预览版 | 由什么决定 |
|---|---|---|---|
| productName | `PP远程` | `PP远程 Rust`（0.2.0 为 `PP远程 Rust预览版`） | mac .app 名 / CFBundleName / 菜单名；NSIS 安装目录、卸载项键名、开始菜单与桌面快捷方式名 |
| identifier | `dev.prompt2app.ppdesk` | `dev.prompt2app.ppdesk.rs` | CFBundleIdentifier（TCC 授权、~/Library/WebKit 与 Caches）、单实例锁（mac `/tmp/<id>_…_si.sock`，Windows 互斥量 `<id>-sim`）、快捷方式 AppUserModelID |
| mainBinaryName | `PP远程(.exe)` | `PPDeskRS(.exe)` | 进程名（Clash PROCESS-NAME 规则）、NSIS 安装 / 卸载时检查「程序是否在运行」 |
| userData | `<配置目录>/PP远程` | `<配置目录>/dev.prompt2app.ppdesk.rs` | config.json（设备 ID、deviceKey、历史设备、设置）、`logs/ppdesk.log`、WebView2 数据 `webview/`；NSIS 卸载勾「删除应用数据」删的正是它 |
| Windows 安装 | `%LOCALAPPDATA%\Programs\ppdesk`，`HKCU\…\Uninstall\{GUID}` | `%LOCALAPPDATA%\PP远程 Rust`，`HKCU\…\Uninstall\PP远程 Rust`、`HKCU\Software\prompt2app\PP远程 Rust`（0.2.1 安装时 hooks.nsh 静默卸载 0.2.0 的「PP远程 Rust预览版」并删它的注册表项，数据保留） | Tauri NSIS 模板（currentUser） |
| 开机自启 | Login Items / Run | **未实现**（`launchAtLogin` 只记设置），默认关 | — |
| URL scheme / 计划任务 | 无 | 无 | — |
| 界面显示的版本 | `0.1.9` | `0.2.1 Rust`（也上报信令 `register.version`，≤ 32 字符） | `brand::display_version` |

托盘提示、主窗口 / 悬浮条标题、mac 应用菜单（关于 / 隐藏 / 退出）都用 productName；Info.plist 的权限用途说明以「PP远程 Rust」开头，系统授权弹窗里能分清两个版本。
界面（`ui/`，从 Electron 同步的生成物）里的「PP远程」文案大多不改；查看窗口标题、mac 授权提示用壳注入的 `__PPDESK_BOOT__.appName`（0.2.1 起，§18.17 #22）。环境变量 `PPDESK_SERVER` / `PPDESK_USER_DATA` 与 Electron 版同名（只在显式设置时生效）。

### 19.2 打包与发布（`.github/workflows/release-rs.yml`）

- 触发：`rs-v*` tag（**不用 `v*`**，那会触发 Electron 的 release.yml）→ 打包 + 建 Release；在分支上 workflow_dispatch、或改了 release-rs.yml 推到 feat/rust → 试运行，只产出 artifacts；
  在 tag 上 workflow_dispatch（push 事件丢了时补跑）= 正式发布。
- 构建：mac arm64、mac x64（arm64 runner 交叉编译，libvpx 用 nasm）、Windows x64；`PPDESK_REQUIRE_VPX=1` 找不到 libvpx 就失败；`check-licenses.mjs --native-dir` 核对第三方声明是最新的；
  `cargo test -p ppdesk brand`；`tauri build --target … --bundles dmg|nsis`；文件名改成 ASCII `PPDeskRS-<版本>-preview-{mac-arm64,mac-x64}.dmg`、`…-win-x64-setup.exe`，各附 `.sha256`。
- 检查（`tests/package-check.mjs`）：mac 挂载 dmg 核对 .app 名、Info.plist、`Resources/THIRD_PARTY_NOTICES.txt`（含 libvpx LICENSE / PATENTS）与 `LICENSE`、架构、ad-hoc 签名，
  复制到临时目录启动一次（`--hidden`，信令指向不存在的本机端口，不在线上注册设备），核对日志写在新 userData、Electron 的 config.json 没被改；
  Windows 静默安装到临时目录 → 核对文件、卸载项、快捷方式名、Electron 卸载项不变 → 启动一次 → 静默卸载 → 核对删干净。
- Release：`gh release create --prerelease --latest=false`，说明取 `RELEASE-NOTES-RS.md` + SHA256SUMS；发布前后各查一次 `releases/latest`，变了就报错。
  Electron 0.1.9 自身没有在线检查更新（src/main 里没有 releases/latest、api.github.com），受影响的只会是指向 latest 的网页链接，`--latest=false` 保证不变。
- 签名：与 Electron 版一致（mac ad-hoc，Windows 不签名）。ad-hoc 签名下 TCC 按代码签名记授权，每次更新预览版可能要重新勾选屏幕录制 / 辅助功能。
