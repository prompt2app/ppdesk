//! 应用状态（AppState）与主窗口命令：移植自 Electron 版 `src/main/main.js` 的 buildState 与 `app:*` IPC 处理。
//! 参数校验规则、错误文案与 Electron 版逐字相同。

use crate::i18n::pick;
use crate::session::SessionManager;
use crate::store::{js_len, js_slice, QUALITIES, VERIFY_MODES};
use serde_json::{json, Value};

pub struct AppInfo {
    pub version: String,
    /// 'mac' | 'win' | 'linux'
    pub platform: String,
    /// PPDESK_SERVER 环境变量（设置后锁定服务器地址）
    pub env_server: Option<String>,
}

pub fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(windows) {
        "win"
    } else {
        "linux"
    }
}

/// 信令连接状态（由 SignalClient 提供）
pub trait SignalStatus {
    fn online(&self) -> bool;
    fn error(&self) -> Option<String>;
}

pub struct AppCore {
    pub sm: SessionManager,
    pub info: AppInfo,
}

/// 设置项修改后需要外层执行的动作
#[derive(Default, Debug, PartialEq)]
pub struct SettingsOutcome {
    pub restart_signaling: bool,
    pub rename: Option<String>,
    pub launch_at_login: Option<bool>,
    /// 界面语言变了（已切换全局语言）：原生菜单、托盘要重建
    pub language_changed: bool,
}

fn parse_url_scheme_host(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(stripped) = hostport.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("").to_string()
    } else {
        hostport.split(':').next().unwrap_or("").to_string()
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase()))
}

/// ws:// 连到非本机、非局域网地址时，信令内容是明文，提示用户改用 wss://
pub fn is_insecure_server(url: &str) -> bool {
    let Some((scheme, h)) = parse_url_scheme_host(url) else { return false };
    if scheme != "ws" {
        return false;
    }
    let starts = |p: &str| h.starts_with(p);
    if h == "localhost" || h == "::1" || starts("127.") {
        return false;
    }
    if starts("10.") || starts("192.168.") || starts("169.254.") {
        return false;
    }
    if let Some(rest) = h.strip_prefix("172.") {
        if let Some(n) = rest.split('.').next().and_then(|x| x.parse::<u32>().ok()) {
            if (16..=31).contains(&n) && rest.split('.').next().map(|x| x.len() == 2).unwrap_or(false) {
                return false;
            }
        }
    }
    let b = h.as_bytes();
    if b.len() >= 5
        && b[0] == b'f'
        && (b[1] == b'c' || b[1] == b'd')
        && b[2].is_ascii_hexdigit()
        && b[3].is_ascii_hexdigit()
        && b[4] == b':'
    {
        return false;
    }
    if starts("fe80:") || h.ends_with(".local") {
        return false;
    }
    true
}

/// 合法的 ws:// 或 wss:// 地址（等价于 `new URL(url)` 成功且协议为 ws/wss）
pub fn valid_ws_url(url: &str) -> bool {
    matches!(parse_url_scheme_host(url), Some((s, _)) if s == "ws" || s == "wss") && !url.chars().any(|c| c.is_whitespace())
}

/// 信令层的错误文字（ppdesk-signal 只写中文原句）→ 按当前语言显示；没有对应译文的原样返回
pub fn signal_error_text(s: &str) -> String {
    match s {
        ppdesk_signal::KICKED_ERROR => pick(ppdesk_signal::KICKED_ERROR, "This device ID is signed in somewhere else").into(),
        ppdesk_signal::ERR_BAD_URL => pick(ppdesk_signal::ERR_BAD_URL, "Invalid server address").into(),
        ppdesk_signal::ERR_CONNECT => pick(ppdesk_signal::ERR_CONNECT, "Cannot connect to the signaling server").into(),
        other => other.to_string(),
    }
}

impl AppCore {
    pub fn effective_server_url(&self) -> String {
        self.info.env_server.clone().unwrap_or_else(|| self.sm.store.data.server_url.clone())
    }

    pub fn build_state(&self, sig: &dyn SignalStatus) -> Value {
        let d = &self.sm.store.data;
        let url = self.effective_server_url();
        json!({
            "deviceId": d.device_id,
            "deviceName": d.device_name,
            "platform": self.info.platform,
            "online": sig.online(),
            "serverUrl": url,
            "serverUrlLocked": self.info.env_server.is_some(),
            "serverInsecure": is_insecure_server(&url),
            "serverSecure": url.to_ascii_lowercase().starts_with("wss://"),
            "serverError": sig.error().map(|e| signal_error_text(&e)),
            "allowRemote": d.allow_remote,
            "verifyMode": d.verify_mode,
            "tempCode": d.temp_code,
            "hasFixedPassword": self.sm.store.has_fixed_password(),
            "refreshAfterSession": d.refresh_after_session,
            "requireConfirm": d.require_confirm,
            "launchAtLogin": d.launch_at_login,
            "defaultQuality": d.default_quality,
            "updateAutoCheck": d.update_auto_check,
            // 界面语言：设置值（"" 跟随系统）和实际使用的语言（zh-CN / en）
            "language": d.language,
            "lang": crate::i18n::current().code(),
            "activeSessions": self.sm.get_active_sessions(),
            "hostLockedUntil": self.sm.host_locked_until(),
            "version": self.info.version,
            // Rust 版新增：Electron 加密保存的固定密码无法迁移，界面可据此提示重新设置
            "fixedPasswordNeedsReset": self.sm.store.legacy_encrypted_password,
        })
    }

    pub fn set_allow_remote(&mut self, v: &Value) -> Result<(), String> {
        let v = v.as_bool().ok_or("参数错误")?;
        self.sm.store.data.allow_remote = v;
        self.sm.store.save();
        if !v {
            self.sm.on_allow_remote_disabled();
        }
        Ok(())
    }

    pub fn set_verify_mode(&mut self, mode: &Value) -> Result<(), String> {
        let m = mode.as_str().filter(|m| VERIFY_MODES.contains(m)).ok_or("参数错误")?;
        self.sm.store.data.verify_mode = m.into();
        self.sm.store.save();
        Ok(())
    }

    pub fn refresh_temp_code(&mut self) {
        self.sm.store.refresh_temp_code();
    }

    pub fn set_fixed_password(&mut self, pw: &Value) -> Value {
        let Some(pw) = pw.as_str() else { return json!({"ok": false, "error": "参数错误"}) };
        if pw.is_empty() {
            self.sm.store.set_fixed_password("");
            return json!({"ok": true});
        }
        let n = js_len(pw);
        if !(6..=32).contains(&n) {
            return json!({"ok": false, "error": pick("固定密码需为 6-32 位", "The permanent password must be 6-32 characters")});
        }
        if !pw.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return json!({"ok": false, "error": pick("固定密码只能包含字母、数字和英文符号", "The permanent password can only contain letters, digits and English symbols")});
        }
        self.sm.store.set_fixed_password(pw);
        json!({"ok": true})
    }

    /// app:setSettings：非法参数返回 Err（页面里等价于 reject）
    pub fn set_settings(&mut self, partial: &Value, signal_online: bool) -> Result<SettingsOutcome, String> {
        let p = partial.as_object().ok_or("参数错误")?;
        let bad = || "参数错误".to_string();
        let mut out = SettingsOutcome::default();
        let mut patch = self.sm.store.data.clone();
        if let Some(v) = p.get("deviceName") {
            let s = v.as_str().filter(|s| js_len(s) <= 200).ok_or_else(bad)?;
            let name = js_slice(s.trim_matches(ppdesk_auth::is_js_space), 64);
            if name.is_empty() {
                return Err(pick("设备名不能为空", "Device name cannot be empty").into());
            }
            patch.device_name = name;
        }
        if let Some(v) = p.get("refreshAfterSession") {
            patch.refresh_after_session = v.as_bool().ok_or_else(bad)?;
        }
        if let Some(v) = p.get("requireConfirm") {
            patch.require_confirm = v.as_bool().ok_or_else(bad)?;
        }
        if let Some(v) = p.get("serverUrl") {
            let s = v.as_str().filter(|s| js_len(s) <= 512).ok_or_else(bad)?;
            let url = s.trim_matches(ppdesk_auth::is_js_space);
            if !valid_ws_url(url) {
                return Err(pick("服务器地址需以 ws:// 或 wss:// 开头", "The server address must start with ws:// or wss://").into());
            }
            patch.server_url = url.into();
        }
        if let Some(v) = p.get("launchAtLogin") {
            let b = v.as_bool().ok_or_else(bad)?;
            patch.launch_at_login = b;
            out.launch_at_login = Some(b);
        }
        if let Some(v) = p.get("defaultQuality") {
            let q = v.as_str().filter(|q| QUALITIES.contains(q)).ok_or_else(bad)?;
            patch.default_quality = q.into();
        }
        if let Some(v) = p.get("updateAutoCheck") {
            patch.update_auto_check = v.as_bool().ok_or_else(bad)?;
        }
        if let Some(v) = p.get("language") {
            let l = v.as_str().filter(|l| crate::i18n::SETTINGS.contains(l)).ok_or_else(bad)?;
            patch.language = l.into();
        }
        let prev_url = self.sm.store.data.server_url.clone();
        let prev_name = self.sm.store.data.device_name.clone();
        self.sm.store.data = patch;
        self.sm.store.save();
        let d = &self.sm.store.data;
        if p.contains_key("deviceName") && d.device_name != prev_name && signal_online {
            out.rename = Some(d.device_name.clone());
        }
        if p.contains_key("serverUrl") && d.server_url != prev_url && self.info.env_server.is_none() {
            out.restart_signaling = true;
        }
        if p.contains_key("language") {
            let prev = crate::i18n::current();
            out.language_changed = crate::i18n::apply(&d.language) != prev;
        }
        Ok(out)
    }

    pub fn connect(&mut self, target: &Value) -> Value {
        match target.as_str() {
            Some(s) if js_len(s) <= 32 => self.sm.connect(s),
            _ => json!({"ok": false, "error": pick("设备 ID 应为 9 位数字", "Device ID must be 9 digits")}),
        }
    }

    pub fn set_device_favorite(&mut self, id: &Value, fav: &Value) -> Result<(), String> {
        let (Some(id), Some(fav)) = (id.as_str().filter(|s| crate::store::is_device_id(s)), fav.as_bool()) else {
            return Err("参数错误".into());
        };
        self.sm.store.set_device_favorite(id, fav);
        Ok(())
    }

    pub fn set_device_remark(&mut self, id: &Value, remark: &Value) -> Result<(), String> {
        let (Some(id), Some(r)) = (id.as_str().filter(|s| crate::store::is_device_id(s)), remark.as_str().filter(|s| js_len(s) <= 200))
        else {
            return Err("参数错误".into());
        };
        self.sm.store.set_device_remark(id, &js_slice(r.trim_matches(ppdesk_auth::is_js_space), 64));
        Ok(())
    }

    pub fn remove_device(&mut self, id: &Value) -> Result<(), String> {
        let id = id.as_str().filter(|s| crate::store::is_device_id(s)).ok_or("参数错误")?;
        self.sm.store.remove_device(id);
        Ok(())
    }

    /// 清除「记住密码」保存的对方密码；原来有才返回 true
    pub fn clear_device_password(&mut self, id: &Value) -> Result<bool, String> {
        let id = id.as_str().filter(|s| crate::store::is_device_id(s)).ok_or("参数错误")?;
        let had = self.sm.store.clear_device_password(id);
        if had {
            log::info!("[app] 已清除保存的设备密码");
        }
        Ok(had)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insecure_rules() {
        assert!(!is_insecure_server("wss://desk.prompt2app.dev"));
        assert!(is_insecure_server("ws://desk.prompt2app.dev"));
        assert!(!is_insecure_server("ws://127.0.0.1:8877"));
        assert!(!is_insecure_server("ws://localhost:8877"));
        assert!(!is_insecure_server("ws://192.168.1.10:7788"));
        assert!(!is_insecure_server("ws://172.16.0.1"));
        assert!(is_insecure_server("ws://172.32.0.1"));
        assert!(!is_insecure_server("ws://[fd12::1]:80"));
        assert!(!is_insecure_server("ws://[::1]:80"));
        assert!(!is_insecure_server("ws://mac.local"));
        assert!(is_insecure_server("ws://8.8.8.8"));
    }

    #[test]
    fn ws_url_validation() {
        assert!(valid_ws_url("ws://127.0.0.1:8877"));
        assert!(valid_ws_url("WSS://desk.prompt2app.dev/x"));
        assert!(!valid_ws_url("http://x"));
        assert!(!valid_ws_url("ws://"));
        assert!(!valid_ws_url("desk.prompt2app.dev"));
    }
}
