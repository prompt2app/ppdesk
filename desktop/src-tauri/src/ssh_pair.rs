//! SSH 一键配对（系统自带 OpenSSH）。
//!
//! - 协助方（控制端）：每台对方电脑一组专用 ed25519 密钥，第一次配对时用系统 ssh-keygen 生成，之后复用；
//!   私钥只留在本机 `<userData>/ssh/keys/<对方设备ID>`，公钥经远程会话发给对方。
//! - 被控端：本机用户在弹窗里选「仅 24 小时 / 一直允许」后，记进信任列表并同步到系统 authorized_keys
//!   （只增删带 ppdesk-trust 标记的行，见 [`ppdesk_sshd::authkeys`]）。
//!   Windows 管理员账户的授权文件在 `%ProgramData%\ssh\administrators_authorized_keys`，普通权限读写不了，
//!   由本程序以管理员身份再启动一次（`--ssh-admin-keys <文件>`）完成，会弹 UAC。

use ppdesk_core::Core;
use ppdesk_sshd::{authkeys, trust::TrustStore};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const TEMP_TRUST: Duration = Duration::from_secs(24 * 3600);
/// 配对请求在本机弹窗里最多等多久（超时算拒绝）
const PENDING_TTL: Duration = Duration::from_secs(90);

pub struct Pending {
    pub peer_id: String,
    pub name: String,
    pub key: String,
    at: Instant,
}

static PENDING: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);

pub fn add_pending(conn_id: &str, peer_id: &str, name: &str, key: &str) {
    let mut g = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    let m = g.get_or_insert_with(HashMap::new);
    m.retain(|_, p| p.at.elapsed() < PENDING_TTL);
    m.insert(conn_id.into(), Pending { peer_id: peer_id.into(), name: name.into(), key: key.into(), at: Instant::now() });
}

pub fn take_pending(conn_id: &str) -> Option<Pending> {
    let mut g = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    g.as_mut()?.remove(conn_id).filter(|p| p.at.elapsed() < PENDING_TTL)
}

pub fn trust_path(core: &Core) -> PathBuf {
    core.user_data().join("ssh/trust.json")
}

fn local_expiry(ms: u64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms as i64).single().map(|t| t.format("%Y%m%d%H%M").to_string()).unwrap_or_else(|| "19700101".into())
}

/// 信任列表里有效的授权 → authorized_keys 行
fn wanted_lines(core: &Core) -> Result<Vec<String>, String> {
    let store = TrustStore::open(&trust_path(core))?;
    Ok(store.list().iter().map(|e| authkeys::line(e, &local_expiry)).collect())
}

/// 把信任列表同步到系统 authorized_keys（阻塞；Windows 管理员账户会弹 UAC）。
/// `interactive=false`（启动时清理过期行）不弹 UAC，需要管理员权限的情况跳过（过期行由 sshd 的 expiry-time 自己拒绝）。
pub fn sync(core: &Core, interactive: bool) -> Result<(), String> {
    let lines = wanted_lines(core)?;
    #[cfg(windows)]
    if let Some(admin_file) = windows::admin_keys_file() {
        if !interactive {
            return Ok(());
        }
        // 管理员文件普通权限读不了：记下上次写进去的内容，没变化就不弹 UAC
        let record = core.user_data().join("ssh/admin-synced.json");
        let last: Vec<String> = std::fs::read(&record).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if last == lines {
            return Ok(());
        }
        windows::write_admin_keys(core, &admin_file, &lines)?;
        let _ = std::fs::write(&record, serde_json::to_vec(&lines).unwrap_or_default());
        return Ok(());
    }
    let _ = interactive;
    let home = dirs::home_dir().ok_or(ppdesk_core::i18n::pick("找不到用户目录", "Cannot find the user folder"))?;
    authkeys::sync_file(&home.join(".ssh").join("authorized_keys"), &lines).map(|_| ())
}

/// 信任列表里显示的名字「设备名（ID）」：去掉控制字符，设备名过长时截断，总长不超过信任列表上限 64 字
fn trust_name(name: &str, peer_id: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return format!("设备 {peer_id}");
    }
    let room = 64usize.saturating_sub(peer_id.chars().count() + 2);
    let short: String = if clean.chars().count() > room {
        clean.chars().take(room.saturating_sub(1)).collect::<String>() + "…"
    } else {
        clean.to_string()
    };
    format!("{}（{peer_id}）", short.trim_end())
}

/// 本机用户答复配对请求后：写信任 + 同步授权文件 + 读连接方式（阻塞）
pub fn authorize(core: &Core, p: &Pending, always: bool) -> Value {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let expires = if always { 0 } else { now + TEMP_TRUST.as_millis() as u64 };
    let name = trust_name(&p.name, &p.peer_id);
    let added = TrustStore::open(&trust_path(core)).and_then(|mut s| s.add(&name, &p.key, expires));
    // reason 发给控制端（旧版也显示它），固定用中文；英文版按 code 显示，detail 是本机的原因
    if let Err(e) = added {
        return json!({"ok": false, "reason": format!("保存配对信息失败：{e}"), "code": "ssh-trust-failed", "args": {"detail": e}});
    }
    if let Err(e) = sync(core, true) {
        // 授权文件没写成：信任列表里也撤掉，免得显示「已授权」却登录不了
        if let Ok(mut s) = TrustStore::open(&trust_path(core)) {
            let _ = s.remove(&p.key);
        }
        return json!({"ok": false, "reason": format!("写入 SSH 授权文件失败：{e}"), "code": "ssh-auth-failed", "args": {"detail": e}});
    }
    let (running, rows) = connections();
    json!({"ok": true, "expiresAt": expires, "running": running, "rows": rows})
}

/// 本机 SSH 是否在运行 + 「如何连接」的命令
fn connections() -> (bool, Vec<Value>) {
    #[cfg(target_os = "macos")]
    {
        if crate::mac_ssh::run("status", false).ok().flatten() != Some(true) {
            return (false, vec![]);
        }
        (true, crate::mac_ssh::connections().unwrap_or_default())
    }
    #[cfg(windows)]
    {
        use crate::windows_ssh::{native, Status};
        if native::status().ok() != Some(Status::Running) {
            return (false, vec![]);
        }
        (true, native::connections().unwrap_or_default())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        (false, vec![])
    }
}

/// 协助方：取（没有就生成）给 `peer_id` 用的密钥，返回公钥和私钥路径
pub fn supporter_key(core: &Core, peer_id: &str) -> Result<Value, String> {
    if peer_id.is_empty() || peer_id.len() > 16 || !peer_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ppdesk_core::i18n::pick("设备 ID 无效", "Invalid device ID").into());
    }
    let dir = core.user_data().join("ssh/keys");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let key = dir.join(format!("ppdesk_{peer_id}"));
    let pubf = dir.join(format!("ppdesk_{peer_id}.pub"));
    if !key.exists() || !pubf.exists() {
        let _ = std::fs::remove_file(&key);
        let _ = std::fs::remove_file(&pubf);
        let keygen = if cfg!(windows) {
            std::env::var("SystemRoot")
                .map(|r| PathBuf::from(r).join(r"System32\OpenSSH\ssh-keygen.exe"))
                .unwrap_or_else(|_| "ssh-keygen".into())
        } else {
            PathBuf::from("/usr/bin/ssh-keygen")
        };
        let mut cmd = std::process::Command::new(&keygen);
        cmd.args(["-q", "-t", "ed25519", "-N", "", "-C", &format!("ppdesk-{peer_id}"), "-f"]).arg(&key);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let out = cmd.output().map_err(|_| {
            ppdesk_core::i18n::pick(
                "没有找到系统的 ssh-keygen，请先安装 OpenSSH 客户端",
                "ssh-keygen was not found. Install the OpenSSH client first.",
            )
            .to_string()
        })?;
        if !out.status.success() {
            return Err(format!(
                "{}{}",
                ppdesk_core::i18n::pick("生成密钥失败：", "Failed to generate the key: "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    let public = std::fs::read_to_string(&pubf).map_err(|e| e.to_string())?.trim().to_string();
    let name = core.with(|a| a.sm.store.data.device_name.clone());
    Ok(json!({"publicKey": public, "keyPath": key.to_string_lossy(), "name": name}))
}

#[cfg(windows)]
pub mod windows {
    use super::*;

    /// 当前账户是管理员，且 sshd_config 让管理员用公共授权文件（Windows 默认配置）时返回该文件路径
    pub fn admin_keys_file() -> Option<PathBuf> {
        // SAFETY: 无参数的只读查询
        if unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } == 0 {
            return None;
        }
        let data = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
        let cfg = std::fs::read_to_string(PathBuf::from(&data).join(r"ssh\sshd_config")).unwrap_or_default();
        let uses_admin_file = cfg.lines().any(|l| {
            let l = l.trim().to_ascii_lowercase();
            !l.starts_with('#') && l.starts_with("match") && l.contains("group") && l.contains("administrators")
        });
        // 没有配置文件（服务还没装）时按 Windows 默认配置处理
        (uses_admin_file || cfg.is_empty()).then(|| PathBuf::from(data).join(r"ssh\administrators_authorized_keys"))
    }

    pub fn write_admin_keys(core: &Core, _target: &std::path::Path, lines: &[String]) -> Result<(), String> {
        let tmp = core.user_data().join("ssh/admin-keys.txt");
        std::fs::write(&tmp, lines.join("\n")).map_err(|e| e.to_string())?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let args = format!("--ssh-admin-keys \"{}\"", tmp.display());
        let code = crate::windows_ssh::native::elevated_path(&exe, &args);
        let _ = std::fs::remove_file(&tmp);
        match code? {
            0 => Ok(()),
            c => Err(format!(
                "{}{c}{}",
                ppdesk_core::i18n::pick("写入 SSH 授权文件失败（", "Failed to write the SSH authorized_keys file ("),
                ppdesk_core::i18n::pick("）", ")")
            )),
        }
    }

    /// 以管理员身份运行的那一次：校验每一行都是 PP远程 的 ed25519 授权，合并进管理员授权文件并收紧权限
    pub fn admin_helper(list: &std::path::Path) -> i32 {
        let Ok(text) = std::fs::read_to_string(list) else { return 2 };
        let lines: Vec<String> = text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        if !lines.iter().all(|l| valid_line(l)) {
            return 3;
        }
        let data = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
        let target = PathBuf::from(data).join(r"ssh\administrators_authorized_keys");
        let existed = target.exists();
        let existing = std::fs::read_to_string(&target).unwrap_or_default();
        if let Some(dir) = target.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&target, authkeys::merge(&existing, &lines)).is_err() {
            return 4;
        }
        if !existed {
            // sshd 要求这个文件只有 Administrators 和 SYSTEM 能访问，否则整份文件都不认
            let mut c = std::process::Command::new("icacls.exe");
            c.arg(&target).args(["/inheritance:r", "/grant", "*S-1-5-32-544:F", "/grant", "*S-1-5-18:F"]);
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
            if !c.status().map(|s| s.success()).unwrap_or(false) {
                return 5;
            }
        }
        0
    }

    fn valid_line(l: &str) -> bool {
        super::valid_line(l)
    }
}

/// 只接受 `[expiry-time="数字"] ssh-ed25519 <合法公钥> ppdesk-trust`
#[cfg_attr(not(windows), allow(dead_code))]
pub fn valid_line(l: &str) -> bool {
    let mut f: Vec<&str> = l.split_whitespace().collect();
    if f.last() != Some(&authkeys::MARK) {
        return false;
    }
    f.pop();
    if let Some(opt) = f.first().and_then(|s| s.strip_prefix("expiry-time=\"")) {
        let Some(t) = opt.strip_suffix('"') else { return false };
        if t.len() != 12 || !t.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        f.remove(0);
    }
    f.len() == 2 && f[0] == "ssh-ed25519" && ppdesk_sshd::trust::public_fingerprint(&f.join(" ")).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    const K: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB";
    #[test]
    fn trust_name_fits_store_limit() {
        assert_eq!(trust_name("", "123"), "设备 123");
        assert_eq!(trust_name("老王\n的电脑", "123"), "老王的电脑（123）");
        let long = trust_name(&"很".repeat(100), "1234567890123456");
        assert_eq!(long.chars().count(), 64);
        assert!(long.ends_with("…（1234567890123456）"));
    }
    #[test]
    fn admin_lines_are_strict() {
        assert!(valid_line(&format!("{K} ppdesk-trust")));
        assert!(valid_line(&format!("expiry-time=\"202612141530\" {K} ppdesk-trust")));
        assert!(!valid_line(&format!("command=\"x\" {K} ppdesk-trust")));
        assert!(!valid_line(&format!("expiry-time=\"2026\" {K} ppdesk-trust")));
        assert!(!valid_line(&format!("{K} other")));
        assert!(!valid_line("ssh-rsa AAAAB3 ppdesk-trust"));
        assert!(!valid_line(&format!("{K} {K} ppdesk-trust")));
    }
    #[test]
    fn expiry_is_local_minutes() {
        assert_eq!(local_expiry(1_700_000_000_000).len(), 12);
    }
}
