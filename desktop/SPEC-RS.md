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

## 0. 目标与约束

| 项 | 目标 | Electron 0.1.2 现状（参考） |
|---|---|---|
| 安装包 | mac 单架构 dmg ≤ 15MB，universal ≤ 25MB；Windows NSIS ≤ 15MB | dmg / exe 约 100MB 级 |
| 内存 | 托盘待机 ≤ 30MB；被控 1080p30 会话 ≤ 80MB（不含控制端 WebView） | 多进程合计 250MB+ |
| 被控端 CPU | mac 硬件编码 1080p30 ≤ 8%（实测原型约 3%） | Chromium 编码 |
| 延迟 | 局域网端到端（画面变化到对端显示）中位数 ≤ 70ms，hd 档 60fps 时争取 ≤ 50ms | 未系统测量 |
| 兼容 | 与 Electron 版、线上信令服务器 `wss://desk.prompt2app.dev`、未来手机端（WebView 里的 JS WebRTC）**完全互通**，不改服务器 | — |
| 许可 | 本项目 MIT。可以参考 RustDesk 的思路，**不得复制 RustDesk 代码**（AGPL-3.0），也不用它的 `scrap`、`hbb_common` 等 crate | — |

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
- **控制端**：看画面这件事完全交给 WebView 里的 JS WebRTC（复用 `viewer.js`），Rust 只负责信令、认证、fmac、剪贴板/窗口等原生能力。这样 Rust 控制端天然能连 Electron 被控端（Chromium 默认发 VP8，WKWebView/WebView2 都能解）。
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
    ppdesk-host/            # 被控端会话：webrtc-rs PC、视频发送任务、ctrl/file 通道处理、ABR、剪贴板轮询、文件接收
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
- 过渡期 `ui/` 是生成物：Electron 和 Rust 共用 `src/renderer` 一份源码。M5 下线 Electron 后再把 `src/renderer` 移进 `desktop/ui` 作为唯一源码。
- 对 `src/renderer` 的改动只允许「两边都兼容」的小改（例如 WebKit 统计字段兼容），不允许为 Rust 版分叉业务逻辑。

### 2.1 主要依赖（版本以调研时为准，落地时用 `=` 锁定）

| 用途 | crate | 备注 |
|---|---|---|
| 应用壳 | tauri 2.13（features: tray-icon）、tauri-build | 不用 Tauri 3 alpha |
| 插件 | tauri-plugin-single-instance 2.5、autostart 2.7、dialog 2.9；updater 2.14（M5 之后可选） | |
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
- `minimumFrameInterval = 1/fps`（smooth/balanced 30，hd 60），`queueDepth = 3`，`showsCursor = true`（光标画进画面）。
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
- 光标：Desktop Duplication 不带光标。用 `GetFramePointerShape` 取形状，在 GPU 上合成进帧（或 GDI 路径 `DrawIconEx`）；M4 先做合成，进画面即可，不另开光标通道（保持协议不变）。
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
- **userData 与配置迁移**：**沿用 Electron 的 userData 目录**（mac `~/Library/Application Support/PP远程`，Windows `%APPDATA%\PP远程`，M1 在两台真机上确认实际路径），直接读写同一个 `config.json`，升级后**设备 ID、deviceKey、历史设备、设置都不变**。字段与默认值完全相同。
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
- **mac**：分架构出 `aarch64-apple-darwin`、`x86_64-apple-darwin` 两个 dmg（与 Electron 版一样分架构，下载更小）；文件名沿用 `PPDesk-${version}-mac-arm64.dmg` / `-mac-x64.dmg`，网站下载页无需改规则。universal dmg 作为可选产物。最低系统 macOS 12.3（SCK 要求）。签名：有 Developer ID 就签名 + 公证，否则沿用 Electron 版的 ad-hoc（`identity: "-"`）并在 README 说明首次打开方法；hardened runtime + entitlements 与 build/entitlements.mac.plist 对齐。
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
- **内存预算**（M2/M3/M5 验收时测）：托盘待机 ≤ 30MB；主窗口打开 ≤ 120MB（含 WebView 进程）；被控 1080p30 ≤ 80MB；控制端观看 1080p ≤ 200MB（含 WebView 解码）。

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
  e2e-win   (windows-latest) 同上（M4 起）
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

**M3 输入 / 剪贴板 / 文件**
- CGEvent 注入、keymap 全表、修饰键互换、双击、滚轮、combo、release-all；FakeInput 日志；剪贴板同步；文件接收与落盘；requireConfirm 确认窗口；悬浮条；UAC 之外的全部 toast。
- 验收：`electron-to-rs.mjs` 与 run.mjs 等价的全部断言通过；mac 真机手动验收（打字、快捷键、拖动、双击、滚动方向）。

**M4 Windows**
- DXGI 抓屏 + 光标合成、GDI 兜底、MF 硬件/软件编码、openh264 按需下载、SendInput 扫描码、DPI、RDP 检测与提示、UAC 提示、WebView2 控制端。
- 验收：CI windows 构建和单测全绿；win188 上：Electron（mac）控制 Rust（win）三种 RDP 状态的结果符合 §12.4；Rust（win）控制 Electron/Rust（mac）；三条编码路径各跑通一次。

**M5 打包发布，替换 Electron**
- 签名/公证（有证书时）、dmg/NSIS 产物命名、体积检查、开机自启、配置迁移验证（Electron 0.1.2 装过的机器升级后 ID 不变）、README 更新。
- 先作为「Rust 预览版」与 Electron 版并行提供一个版本周期；互通矩阵（§1.1）全部通过、没有阻断问题后再把下载页默认指向 Rust 版。合并 main 和打 tag 需用户确认。

## 16. 风险与回退方案

| # | 风险 | 影响 | 应对 / 回退 |
|---|---|---|---|
| 1 | webrtc-rs 0.21 仍是 0.x，接口会变；发送节奏、拥塞控制不如 libwebrtc 成熟 | 弱网画质、延迟不如 Electron 版 | 用 `=` 锁版本；GCC 表现不好就关掉，只用 §4.6 的丢包规则（与 Electron 版现有逻辑同等）；仍不行评估 str0m（需自写候选收集和 TURN 客户端）。不选 libwebrtc 绑定（体积多几十 MB） |
| 2 | webrtc-rs 不支持 TURN over TCP/TLS | 被控端所在网络完全封 UDP 时连不上（Electron 版能连） | 第一期接受；连接失败原因里提示「对方网络限制 UDP」；后续给 webrtc-rs 补 TURN-TCP/TLS 客户端（或提上游 PR）；过渡期这类用户继续用 Electron 版 |
| 3 | WKWebView 的 WebRTC 差异（统计字段少、H.264 level、只发 FIR、mDNS） | Rust 控制端在 mac 上画面或统计异常 | M1 就测 rs-to-electron，M2 测 rs-to-rs；统计做兼容；FIR 和 PLI 都处理；最坏情况下 mac 控制端用原生解码（VT 解码 + Metal 显示），工作量大，只作最后手段 |
| 4 | Windows N/KN 版 WebView2 没有 H.264 解码 | 这类 Windows 作控制端看不到 Rust 被控端画面（看 Electron 被控端的 VP8 正常） | 检测解码失败时提示安装「媒体功能包」；后续可选给 Rust 被控端加 VP8（libvpx，约 +1MB）并在 offer 里同时提供 |
| 5 | WebView2 未安装（老 Win10、离线环境） | 程序打不开界面 | NSIS 用 embedBootstrapper 自动安装；离线环境文档说明手动装 WebView2 Runtime |
| 6 | screencapturekit crate 依赖 Swift 运行时，链接/运行时找不到库 | 构建失败或启动崩溃 | build.rs 补路径（§4.1）；不行就换纯 objc2 的 objc2-screen-capture-kit 0.3.2（已验证可编译） |
| 7 | mac TCC 与签名绑定；macOS 15 起定期再次确认 | 开发期反复授权；用户偶尔被要求重新确认 | 开发用固定自签证书；发布尽量用 Developer ID；权限引导页说明 |
| 8 | Windows 硬件 MFT 异步模型复杂、厂商参数支持不一 | 编码失败或延迟高 | 三级兜底：硬件 MFT → 软件 MFT → openh264；`PPDESK_ENCODER` 开关便于真机逐条验证；各厂商问题记入日志 |
| 9 | openh264 需从 Cisco 下载，中国大陆可能慢或不通 | 软件兜底不可用 | 它是第三顺位，mac 不需要，Windows 绝大多数机器有 MFT；下载失败时提示并降为不可用；不自建镜像（专利覆盖只限 Cisco 分发的二进制） |
| 10 | RDP 断开/最小化无桌面可抓；GDI 路径 CPU 高 | win 被控端黑屏或卡 | 检测并给出明确的结束原因和 tscon 说明；GDI 路径自动降到 15fps/1280 宽；长期方案是 Windows 服务模式（SYSTEM，可抓登录界面和 UAC），不在 M1–M5 范围 |
| 11 | 协议漂移：以后改 Electron 版协议忘了改 Rust 版 | 两版互不通 | 向量由 Electron 源码生成，CI 检查向量与源码一致；互通 e2e 进 CI；协议改动必须同时改 SPEC.md、两版代码和向量 |
| 12 | 体积或内存超预算 | 目标落空 | CI 体积门槛；cargo bloat；主窗口关闭即销毁 WebView；被控端不建 WebView |
| 13 | AGPL 污染 | 许可证风险 | 不复制 RustDesk 代码、不依赖其 crate；PR 自查清单写入 desktop/README；参考思路时只写自己的实现 |
| 14 | H.264 专利 | 分发风险 | 安装包不含 openh264 源码编译产物；优先系统硬件编码 |
| 15 | `enc:` 固定密码无法迁移 | 升级后固定密码失效 | 明确提示重新设置；临时码不受影响 |

**整体回退**：Electron 版代码在 main 分支完整保留，Rust 版只在 `feat/rust` 开发；M5 前不替换任何已发布产物。两版共用 config.json（除加密的固定密码外双向兼容），用户随时可以装回 Electron 版且设备 ID 不变。协议不改，信令服务器不改，任何时候两版都能互连。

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
| Windows 真机 | 未测 | 硬件异步 MFT、RDP 场景、真实 SendInput 都要在真机上验 | M4 补 |
