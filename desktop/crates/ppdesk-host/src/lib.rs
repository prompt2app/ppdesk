//! PP远程被控端会话（SPEC-RS §4、§7–§9、§18.9）：认证通过后由应用壳启动，原生实现 Electron 版 `src/renderer/host/host.js` 的全部职责：
//! 抓屏 → H.264 → webrtc-rs（被控端发 offer，ctrl / file / input 三个 DataChannel）、画质档位与弱网自适应码率、
//! 显示器列表与切换、心跳、键鼠注入、光标位置与形状同步、剪贴板双向同步、文件接收。协议字段与 host.js 完全一致。
//!
//! 线程：会话 actor、视频发送在 tokio；抓屏、编码、注入（ppdesk-input）、光标轮询（ppdesk-cursor）、文件写盘各自独立线程，
//! **都不依赖 UI 主线程**——主线程卡在模态循环里（远程拖被控端自己窗口的标题栏）时会话照常工作。
//! 出错不让程序退出：会话任务 panic 时由外层捕获，以 `host-crashed`（控制端显示「对方会话异常退出」）结束该会话并释放资源；
//! 各工作线程自己捕获（见各模块）。

pub mod abr;
pub mod clip;
pub mod cursor;
pub mod drop_dir;
pub mod files;
pub mod resolution;
pub mod rtc_conn;
pub mod session;
pub mod video;

use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

/// 被控端会话需要应用壳提供的能力（由 src-tauri 用 Core 实现；单测里用假的）
pub trait HostEnv: Send + Sync + 'static {
    /// 经 SessionManager 发给控制端（offer 由它附 fmac）：`{kind:'offer'|'ice'|'hangup', ...}`
    fn send_signal(&self, conn_id: &str, data: Value);
    /// ctrl 通道打开（显示悬浮条）
    fn session_ready(&self, conn_id: &str);
    /// 被控端主动结束会话（SessionManager 发 bye 并回调 HostStop）
    fn close(&self, conn_id: &str, reason: &str);
    /// 读系统剪贴板文本（阻塞调用，会在 spawn_blocking 里执行）；读不到返回空串
    fn read_clipboard(&self) -> String;
    /// 写系统剪贴板文本（阻塞调用）
    fn write_clipboard(&self, text: &str);
    /// 剪贴板序号（内容每变一次就变；macOS changeCount、Windows 剪贴板序号）和类型，只看类型不读内容（很快，每秒调一次）。
    /// 默认 (0, None) = 不支持图片 / 文件同步
    fn clip_probe(&self) -> (u64, clip::ClipKind) {
        (0, clip::ClipKind::None)
    }
    /// 读剪贴板里的图片（RGBA）或文件路径（阻塞调用）。Err 是要提示给用户的原因
    fn read_clip_media(&self, kind: clip::ClipKind) -> Result<clip::ClipMedia, String> {
        let _ = kind;
        Err("不支持剪贴板图片 / 文件".into())
    }
    /// 把图片（RGBA）或文件列表放进剪贴板（阻塞调用），返回写入后的剪贴板序号
    fn write_clip_media(&self, m: clip::ClipMedia) -> Result<u64, String> {
        let _ = m;
        Err("不支持剪贴板图片 / 文件".into())
    }
    /// 接收文件的保存目录（「下载」，测试时 PPDESK_DOWNLOAD_DIR）
    fn download_dir(&self) -> PathBuf;
    /// 控制端在会话里请求 SSH 配对（name = 对方自填的名字，key = 对方公钥）。由应用弹窗问本机用户，
    /// 结果经 [`HostSession::signal`] 的 `{kind:"ssh-pair-result", result}` 发回。默认不支持：直接拒绝
    fn ssh_pair_request(&self, conn_id: &str, peer_id: &str, name: &str, key: &str) -> Result<(), String> {
        let _ = (conn_id, peer_id, name, key);
        Err("unsupported".into())
    }
}

#[derive(Clone, Debug)]
pub struct HostConfig {
    pub conn_id: String,
    pub peer_id: String,
    /// 控制端系统：'mac' | 'win' | 'linux' | ''
    pub peer_platform: String,
    /// 信令服务器下发的 iceServers（RTCIceServer 数组）
    pub ice_servers: Value,
    /// 默认画质档位（config 的 defaultQuality）
    pub quality: String,
    /// 本机系统：'mac' | 'win' | 'linux'
    pub host_platform: String,
    /// 测试画面的假显示器个数（0 = 抓真实屏幕）
    pub fake_screens: u32,
    pub fake_input: bool,
    /// 测试用：随机丢弃的视频 RTP 包比例（0~0.5）
    pub fake_loss: f64,
    /// 测试：在网络出口处随机丢弃 RTP（0–0.5），丢的包可经 NACK 重传恢复（PPDESK_FAKE_NET_LOSS）
    pub fake_net_loss: f64,
    /// 测试用（PPDESK_FAKE_PANIC）：在某个工作线程里故意 panic，验证出错只结束 / 影响本会话
    pub fake_panic: FakePanic,
    /// 测试画面里把光标画进画面（PPDESK_FAKE_SCREEN_MODE=cursor，cur-caps inFrame:true）
    pub fake_cursor_in_frame: bool,
    pub user_data: PathBuf,
}

/// PPDESK_FAKE_PANIC 的取值
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FakePanic {
    #[default]
    None,
    /// 抓屏回调里（第 30 帧）
    Capture,
    /// 编码线程里（第 30 帧）
    Encode,
    /// 注入线程处理第一个鼠标按下时
    Input,
    /// 写盘线程写第一批数据时
    File,
}

impl FakePanic {
    pub fn parse(s: &str) -> FakePanic {
        match s {
            "capture" => FakePanic::Capture,
            "encode" => FakePanic::Encode,
            "input" => FakePanic::Input,
            "file" => FakePanic::File,
            _ => FakePanic::None,
        }
    }
}

/// panic 负载 → 文字
pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    ppdesk_media::panic_message(p)
}

enum Cmd {
    Signal(Value),
    Stop,
}

/// 一个被控端会话的句柄（会话本身在 tokio 任务里跑）
pub struct HostSession {
    tx: mpsc::UnboundedSender<Cmd>,
}

impl HostSession {
    /// 在当前 tokio 运行时里启动会话
    pub fn start(cfg: HostConfig, env: Arc<dyn HostEnv>) -> HostSession {
        let (tx, rx) = mpsc::unbounded_channel();
        let conn_id = cfg.conn_id.clone();
        let inner = tokio::spawn(session::run(cfg, env.clone(), rx));
        // 会话任务 panic（release 是 unwind）：会话内的资源随栈展开释放（见 session::Teardown），这里只负责结束会话
        tokio::spawn(async move {
            if let Err(e) = inner.await {
                if e.is_panic() {
                    let msg = panic_message(e.into_panic().as_ref());
                    log::error!("[host] 会话 {conn_id} 出错：{msg}，结束会话");
                    env.close(&conn_id, "host-crashed");
                }
            }
        });
        HostSession { tx }
    }

    /// SessionManager 转来的信令：answer / ice / hangup / toast
    pub fn signal(&self, data: Value) {
        let _ = self.tx.send(Cmd::Signal(data));
    }

    /// 会话已在 SessionManager 里结束：清理（不再回调 close）
    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }
}

/// 测试画面里画延迟探针块（PPDESK_FAKE_SCREEN_MODE=probe，见 ppdesk_media::fake）
pub fn set_fake_probe(v: bool) {
    ppdesk_media::cursor::set_fake_probe(v);
}
