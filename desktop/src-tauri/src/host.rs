//! 被控端会话的应用壳一侧：把 SessionManager 的 HostStart / HostSignal / HostStop 副作用接到 ppdesk-host，
//! 并把会话的回调（发信令、ctrl 就绪、主动结束）交回 SessionManager。

use ppdesk_core::Core;
use ppdesk_host::{HostConfig, HostEnv, HostSession};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

struct Env {
    core: Core,
}

impl HostEnv for Env {
    fn send_signal(&self, conn_id: &str, data: Value) {
        self.core.with(|a| a.sm.host_send_signal(conn_id, &data));
    }

    fn session_ready(&self, conn_id: &str) {
        self.core.with(|a| a.sm.host_session_ready(conn_id));
    }

    fn close(&self, conn_id: &str, reason: &str) {
        self.core.with(|a| a.sm.host_close(conn_id, reason));
    }

    fn read_clipboard(&self) -> String {
        crate::commands::read_clipboard()
    }

    fn write_clipboard(&self, text: &str) {
        crate::commands::write_clipboard(text);
    }

    fn clip_probe(&self) -> (u64, ppdesk_host::clip::ClipKind) {
        crate::clip_media::probe()
    }

    fn read_clip_media(&self, kind: ppdesk_host::clip::ClipKind) -> Result<ppdesk_host::clip::ClipMedia, String> {
        crate::clip_media::read_media(kind)
    }

    fn write_clip_media(&self, m: ppdesk_host::clip::ClipMedia) -> Result<u64, String> {
        crate::clip_media::write_media(m)
    }

    fn download_dir(&self) -> std::path::PathBuf {
        crate::devflags::download_dir()
            .or_else(dirs::download_dir)
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(std::env::temp_dir).join("Downloads"))
    }
}

static FAKE_PANIC_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Default)]
pub struct HostManager {
    sessions: Mutex<HashMap<String, HostSession>>,
}

impl HostManager {
    pub fn start(&self, core: &Core, conn_id: String, peer_id: String, peer_platform: String, ice_servers: Value, quality: String) {
        let cfg = HostConfig {
            conn_id: conn_id.clone(),
            peer_id,
            peer_platform,
            ice_servers,
            quality,
            host_platform: ppdesk_core::platform_name().into(),
            fake_screens: crate::devflags::fake_screen_count(),
            fake_input: crate::devflags::fake_input(),
            fake_loss: crate::devflags::fake_loss(),
            fake_net_loss: crate::devflags::fake_net_loss(),
            // 只在本进程的第一个会话里模拟出错，之后的连接应恢复正常（验证出错不影响后续会话）
            fake_panic: if FAKE_PANIC_USED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                ppdesk_host::FakePanic::None
            } else {
                crate::devflags::fake_panic()
            },
            fake_cursor_in_frame: crate::devflags::fake_cursor_in_frame(),
            user_data: core.user_data().clone(),
        };
        let env = Arc::new(Env { core: core.clone() });
        let _guard = core.runtime().enter();
        ppdesk_host::set_fake_probe(crate::devflags::fake_probe());
        let s = HostSession::start(cfg, env);
        if let Some(old) = self.sessions.lock().unwrap_or_else(|p| p.into_inner()).insert(conn_id, s) {
            old.stop();
        }
    }

    pub fn signal(&self, conn_id: &str, data: Value) {
        if let Some(s) = self.sessions.lock().unwrap_or_else(|p| p.into_inner()).get(conn_id) {
            s.signal(data);
        }
    }

    pub fn stop(&self, conn_id: &str) {
        if let Some(s) = self.sessions.lock().unwrap_or_else(|p| p.into_inner()).remove(conn_id) {
            s.stop();
        }
    }
}
