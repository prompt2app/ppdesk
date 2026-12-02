//! PP远程被控端会话（SPEC-RS §4、§7–§9）：认证通过后由应用壳启动，原生实现 Electron 版 `src/renderer/host/host.js` 的全部职责：
//! 抓屏 → H.264 → webrtc-rs（被控端发 offer，ctrl/file 两个 DataChannel）、画质档位与弱网自适应码率、
//! 显示器列表与切换、心跳、键鼠注入、剪贴板双向同步、文件接收。协议字段与 host.js 完全一致。

pub mod abr;
pub mod files;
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
    /// 接收文件的保存目录（「下载」，测试时 PPDESK_DOWNLOAD_DIR）
    fn download_dir(&self) -> PathBuf;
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
    pub user_data: PathBuf,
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
        tokio::spawn(session::run(cfg, env, rx));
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
