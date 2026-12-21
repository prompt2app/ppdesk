//! 配置存储：`<userData>/config.json`，字段与默认值与 Electron 版 `src/main/store.js` 完全相同，原子写（tmp + rename）。
//!
//! 固定密码：`plain:` 前缀（base64 明文）直接用；`enc:`（Electron safeStorage 加密）Rust 版解不开，视为未设置，
//! 主界面会提示重新设置。Rust 版写入时 M1 先用 `plain:`（与 Electron 在 safeStorage 不可用时的格式相同，
//! 降级回 Electron 版也能读），系统凭据存储（Keychain / DPAPI）留到 M5。

use crate::vault::{self, NoVault, Vault};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const CODE_CHARS: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const DEFAULT_SERVER: &str = "wss://desk.prompt2app.dev";
pub const LEGACY_DEFAULT_SERVERS: [&str; 1] = ["ws://127.0.0.1:7788"];
pub const QUALITIES: [&str; 3] = ["smooth", "balanced", "hd"];
pub const VERIFY_MODES: [&str; 3] = ["temp", "fixed", "both"];
pub const MAX_DEVICES: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub remark: String,
    pub favorite: bool,
    pub last_connected_at: f64,
    /// 控制端「记住密码」：对方固定密码经系统加密后的字符串（[`crate::vault`]），空 = 没保存。不交给界面
    pub saved_pw: String,
}

impl Device {
    /// 写进 config.json 的形式（含加密后的 savedPw）
    pub fn to_json(&self) -> Value {
        let mut v = self.to_ui_json();
        v.as_object_mut().map(|o| o.remove("savedPassword"));
        if !self.saved_pw.is_empty() {
            v["savedPw"] = json!(self.saved_pw);
        }
        v
    }

    /// 给界面的形式：只告诉有没有保存密码，密码本身不出 Rust（与 Electron 版 savedPassword 相同）
    pub fn to_ui_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "platform": self.platform,
            "remark": self.remark,
            "favorite": self.favorite,
            "lastConnectedAt": num(self.last_connected_at),
            "savedPassword": !self.saved_pw.is_empty(),
        })
    }
}

/// 与 JS 一致：整数值输出成整数（1733123456789 而不是 1733123456789.0）
fn num(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub device_id: Option<String>,
    pub device_key: Option<String>,
    pub device_name: String,
    pub allow_remote: bool,
    pub verify_mode: String,
    pub temp_code: String,
    pub fixed_password: String,
    pub refresh_after_session: bool,
    pub require_confirm: bool,
    pub server_url: String,
    pub launch_at_login: bool,
    pub default_quality: String,
    /// 自动检查新版本（启动 15 秒后、之后每 12 小时，见 update.rs）
    pub update_auto_check: bool,
    /// 「跳过此版本」记下的版本号：自动检查不再提示这个版本
    pub update_skip_version: String,
    /// 界面语言：`""` 跟随系统 / `"zh-CN"` / `"en"`（Rust 版新增，Electron 版没有这个字段，见 i18n.rs）
    pub language: String,
    pub devices: Vec<Device>,
}

pub fn gen_temp_code() -> String {
    ppdesk_auth::gen_temp_code()
}

fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: buf 有效且长度正确；gethostname 保证以 NUL 结尾或截断
        let r = unsafe { libc_gethostname(buf.as_mut_ptr() as *mut _, buf.len()) };
        if r == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
        String::new()
    }
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
    #[cfg(not(any(unix, windows)))]
    {
        String::new()
    }
}

#[cfg(unix)]
extern "C" {
    #[link_name = "gethostname"]
    fn libc_gethostname(name: *mut std::os::raw::c_char, len: usize) -> std::os::raw::c_int;
}

/// 与 `(os.hostname() || '我的电脑').replace(/\.local$/i, '').slice(0, 64)` 相同
pub fn default_device_name() -> String {
    let mut h = hostname();
    if h.is_empty() {
        h = "我的电脑".into();
    }
    if h.len() >= 6 && h[h.len() - 6..].eq_ignore_ascii_case(".local") {
        h.truncate(h.len() - 6);
    }
    js_slice(&h, 64)
}

/// JS `String.prototype.slice(0, n)`：按 UTF-16 码元截断（不切开代理对时与按字符一致）
pub fn js_slice(s: &str, n: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in s.chars() {
        let len = c.len_utf16();
        if units + len > n {
            break;
        }
        units += len;
        out.push(c);
    }
    out
}

/// JS 字符串长度（UTF-16 码元数）
pub fn js_len(s: &str) -> usize {
    s.chars().map(|c| c.len_utf16()).sum()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            device_id: None,
            device_key: None,
            device_name: default_device_name(),
            allow_remote: false,
            verify_mode: "temp".into(),
            temp_code: gen_temp_code(),
            fixed_password: String::new(),
            refresh_after_session: true,
            require_confirm: false,
            server_url: DEFAULT_SERVER.into(),
            launch_at_login: false,
            default_quality: "balanced".into(),
            update_auto_check: true,
            update_skip_version: String::new(),
            language: String::new(),
            devices: vec![],
        }
    }
}

fn is_digits9(s: &str) -> bool {
    s.len() == 9 && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn is_device_id(s: &str) -> bool {
    is_digits9(s)
}

fn sanitize_device(d: &Value) -> Option<Device> {
    let o = d.as_object()?;
    let id = o.get("id")?.as_str()?;
    if !is_digits9(id) {
        return None;
    }
    let st = |k: &str, n: usize| o.get(k).and_then(|v| v.as_str()).map(|s| js_slice(s, n)).unwrap_or_default();
    Some(Device {
        id: id.into(),
        name: st("name", 64),
        platform: st("platform", 16),
        remark: st("remark", 64),
        favorite: o.get("favorite") == Some(&Value::Bool(true)),
        last_connected_at: o.get("lastConnectedAt").and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(0.0),
        // 只认本机系统加密过的格式（kc: / dpapi: / fake:）；Electron 的 enc: 和其它形式一律丢弃
        saved_pw: o.get("savedPw").and_then(|v| v.as_str()).filter(|s| vault::is_token(s)).unwrap_or("").to_string(),
    })
}

impl Config {
    /// 按 store.js `_load` 的规则从任意 JSON 读取，非法字段用默认值
    pub fn from_json(raw: &Value) -> Config {
        let mut d = Config::default();
        let Some(o) = raw.as_object() else { return d };
        let s = |k: &str| o.get(k).and_then(|v| v.as_str());
        let b = |k: &str| o.get(k).and_then(|v| v.as_bool());
        if let Some(v) = s("deviceId").filter(|v| is_digits9(v)) {
            d.device_id = Some(v.into());
        }
        if let Some(v) = s("deviceKey").filter(|v| (16..=128).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_hexdigit())) {
            d.device_key = Some(v.into());
        }
        if let Some(v) = s("deviceName") {
            let t = v.trim_matches(ppdesk_auth::is_js_space);
            if !t.is_empty() {
                d.device_name = js_slice(t, 64);
            }
        }
        if let Some(v) = b("allowRemote") {
            d.allow_remote = v;
        }
        if let Some(v) = s("verifyMode").filter(|v| VERIFY_MODES.contains(v)) {
            d.verify_mode = v.into();
        }
        if let Some(v) = s("tempCode").filter(|v| v.len() == 8 && v.bytes().all(|c| c.is_ascii_uppercase() || (b'2'..=b'9').contains(&c))) {
            d.temp_code = v.into();
        }
        if let Some(v) = s("fixedPassword") {
            d.fixed_password = v.into();
        }
        if let Some(v) = b("refreshAfterSession") {
            d.refresh_after_session = v;
        }
        if let Some(v) = b("requireConfirm") {
            d.require_confirm = v;
        }
        if let Some(v) = s("serverUrl") {
            let lower = v.to_ascii_lowercase();
            if (lower.starts_with("ws://") || lower.starts_with("wss://")) && !LEGACY_DEFAULT_SERVERS.contains(&v) {
                d.server_url = v.into();
            }
        }
        if let Some(v) = b("launchAtLogin") {
            d.launch_at_login = v;
        }
        if let Some(v) = s("defaultQuality").filter(|v| QUALITIES.contains(v)) {
            d.default_quality = v.into();
        }
        if let Some(v) = b("updateAutoCheck") {
            d.update_auto_check = v;
        }
        if let Some(v) =
            s("updateSkipVersion").filter(|v| v.len() <= 32 && v.bytes().all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c)))
        {
            d.update_skip_version = v.into();
        }
        if let Some(v) = s("language").filter(|v| crate::i18n::SETTINGS.contains(v)) {
            d.language = v.into();
        }
        if let Some(list) = o.get("devices").and_then(|v| v.as_array()) {
            d.devices = list.iter().filter_map(sanitize_device).take(MAX_DEVICES).collect();
        }
        d
    }

    /// 序列化：字段顺序与 store.js defaults() 相同
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("deviceId".into(), self.device_id.clone().map(Value::String).unwrap_or(Value::Null));
        m.insert("deviceKey".into(), self.device_key.clone().map(Value::String).unwrap_or(Value::Null));
        m.insert("deviceName".into(), json!(self.device_name));
        m.insert("allowRemote".into(), json!(self.allow_remote));
        m.insert("verifyMode".into(), json!(self.verify_mode));
        m.insert("tempCode".into(), json!(self.temp_code));
        m.insert("fixedPassword".into(), json!(self.fixed_password));
        m.insert("refreshAfterSession".into(), json!(self.refresh_after_session));
        m.insert("requireConfirm".into(), json!(self.require_confirm));
        m.insert("serverUrl".into(), json!(self.server_url));
        m.insert("launchAtLogin".into(), json!(self.launch_at_login));
        m.insert("defaultQuality".into(), json!(self.default_quality));
        m.insert("updateAutoCheck".into(), json!(self.update_auto_check));
        m.insert("updateSkipVersion".into(), json!(self.update_skip_version));
        m.insert("language".into(), json!(self.language));
        m.insert("devices".into(), Value::Array(self.devices.iter().map(|d| d.to_json()).collect()));
        Value::Object(m)
    }
}

pub struct Store {
    dir: PathBuf,
    file: PathBuf,
    pub data: Config,
    /// 读取时遇到 Electron 加密（enc:）的固定密码，Rust 版无法解密
    pub legacy_encrypted_password: bool,
    /// 「记住密码」用的系统加密；默认不可用（[`NoVault`]），运行时由 [`Store::set_vault`] 换成本平台的
    vault: Arc<dyn Vault>,
}

impl Store {
    pub fn open(dir: &Path) -> Store {
        let file = dir.join("config.json");
        let raw = match std::fs::read_to_string(&file) {
            Ok(t) => match serde_json::from_str::<Value>(&t) {
                Ok(v) => Some(v),
                Err(e) => {
                    log::warn!("[store] 读取配置失败，使用默认值：{e}");
                    None
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                log::warn!("[store] 读取配置失败，使用默认值：{e}");
                None
            }
        };
        let data = raw.as_ref().map(Config::from_json).unwrap_or_default();
        let legacy = data.fixed_password.starts_with("enc:");
        let st = Store { dir: dir.to_path_buf(), file, data, legacy_encrypted_password: legacy, vault: Arc::new(NoVault) };
        st.save();
        st
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// 原子写：tmp + rename；Windows 上被占用时重试，最后退回直接写
    pub fn save(&self) {
        let text = match serde_json::to_string_pretty(&self.data.to_json()) {
            Ok(t) => t,
            Err(e) => {
                log::error!("[store] 序列化失败：{e}");
                return;
            }
        };
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            log::error!("[store] 保存配置失败：{e}");
            return;
        }
        let tmp = self.dir.join(format!("config.json.{}.tmp", std::process::id()));
        if let Err(e) = write_private(&tmp, text.as_bytes()) {
            log::error!("[store] 保存配置失败：{e}");
            return;
        }
        let mut i = 0;
        loop {
            match std::fs::rename(&tmp, &self.file) {
                Ok(()) => return,
                Err(e) => {
                    let retry = matches!(e.kind(), std::io::ErrorKind::PermissionDenied) || e.raw_os_error() == Some(32);
                    if retry && i < 5 {
                        i += 1;
                        std::thread::sleep(std::time::Duration::from_millis(30 * i));
                        continue;
                    }
                    log::warn!("[store] 替换配置文件失败，改为直接写入：{e}");
                    if let Err(e2) = write_private(&self.file, text.as_bytes()) {
                        log::error!("[store] 保存配置失败：{e2}");
                    }
                    let _ = std::fs::remove_file(&tmp);
                    return;
                }
            }
        }
    }

    pub fn refresh_temp_code(&mut self) -> String {
        self.data.temp_code = gen_temp_code();
        self.save();
        self.data.temp_code.clone()
    }

    pub fn has_fixed_password(&self) -> bool {
        !self.get_fixed_password().is_empty()
    }

    pub fn set_fixed_password(&mut self, pw: &str) {
        self.data.fixed_password = if pw.is_empty() { String::new() } else { format!("plain:{}", b64_encode(pw.as_bytes())) };
        self.legacy_encrypted_password = false;
        self.save();
    }

    pub fn get_fixed_password(&self) -> String {
        let v = &self.data.fixed_password;
        if let Some(rest) = v.strip_prefix("plain:") {
            return b64_decode(rest).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        }
        // enc:（Electron safeStorage）解不开，视为未设置
        String::new()
    }

    pub fn set_vault(&mut self, v: Arc<dyn Vault>) {
        self.vault = v;
    }

    // ---- 控制端「记住密码」：对方的固定密码，系统加密后存在历史设备里（不可用就不存，绝不明文） ----

    pub fn can_save_passwords(&self) -> bool {
        self.vault.available()
    }

    /// 保存某台设备的密码；设备不在历史里、密码不合法或加密不可用返回 false（不保存）
    pub fn set_device_password(&mut self, id: &str, pw: &str) -> bool {
        if pw.is_empty() || js_len(pw) > vault::MAX_PW_CHARS || !self.vault.available() {
            return false;
        }
        if !self.data.devices.iter().any(|x| x.id == id) {
            return false;
        }
        let Some(token) = self.vault.seal(id, pw) else { return false };
        if let Some(d) = self.data.devices.iter_mut().find(|x| x.id == id) {
            d.saved_pw = token;
        }
        self.save();
        true
    }

    /// 解密保存的密码；没有、或解不开（换了系统账户 / 钥匙串）返回 None（解不开顺带清掉）
    pub fn get_device_password(&mut self, id: &str) -> Option<String> {
        let token = self.data.devices.iter().find(|x| x.id == id).map(|d| d.saved_pw.clone()).filter(|t| !t.is_empty())?;
        if let Some(pw) = self.vault.open(id, &token).filter(|p| !p.is_empty()) {
            return Some(pw);
        }
        log::warn!("[store] 保存的设备密码解不开，已清除");
        self.clear_device_password(id);
        None
    }

    pub fn has_device_password(&self, id: &str) -> bool {
        self.find_device(id).is_some_and(|d| !d.saved_pw.is_empty())
    }

    /// 清除保存的密码；原来有才返回 true
    pub fn clear_device_password(&mut self, id: &str) -> bool {
        let Some(d) = self.data.devices.iter_mut().find(|x| x.id == id && !x.saved_pw.is_empty()) else { return false };
        d.saved_pw.clear();
        self.save();
        true
    }

    pub fn find_device(&self, id: &str) -> Option<&Device> {
        self.data.devices.iter().find(|d| d.id == id)
    }

    /// 与 store.js upsertDevice 相同：刚连接的放最前，超过 200 台时淘汰最旧的非收藏设备
    pub fn upsert_device(&mut self, id: &str, name: &str, platform: &str, now_ms: f64) {
        let list = &mut self.data.devices;
        let idx = match list.iter().position(|x| x.id == id) {
            Some(i) => i,
            None => {
                list.insert(
                    0,
                    Device {
                        id: id.into(),
                        name: String::new(),
                        platform: String::new(),
                        remark: String::new(),
                        favorite: false,
                        last_connected_at: now_ms,
                        saved_pw: String::new(),
                    },
                );
                0
            }
        };
        let mut d = list.remove(idx);
        if !name.is_empty() {
            d.name = js_slice(name, 64);
        }
        if !platform.is_empty() {
            d.platform = js_slice(platform, 16);
        }
        d.last_connected_at = now_ms;
        list.insert(0, d);
        list.sort_by(|a, b| b.last_connected_at.partial_cmp(&a.last_connected_at).unwrap_or(std::cmp::Ordering::Equal));
        while list.len() > MAX_DEVICES {
            let idx = list.iter().rposition(|x| !x.favorite).unwrap_or(list.len() - 1);
            list.remove(idx);
        }
        self.save();
    }

    pub fn set_device_favorite(&mut self, id: &str, fav: bool) -> bool {
        let Some(d) = self.data.devices.iter_mut().find(|x| x.id == id) else { return false };
        d.favorite = fav;
        self.save();
        true
    }

    pub fn set_device_remark(&mut self, id: &str, remark: &str) -> bool {
        let Some(d) = self.data.devices.iter_mut().find(|x| x.id == id) else { return false };
        d.remark = remark.into();
        self.save();
        true
    }

    pub fn remove_device(&mut self, id: &str) {
        let before = self.data.devices.len();
        self.data.devices.retain(|x| x.id != id);
        if self.data.devices.len() != before {
            self.save();
        }
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    // mode 只在新建时生效：文件已存在（残留的 tmp、直接写入的回退路径）时也收紧成仅本人可读写
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(data)?;
    f.sync_all().ok();
    Ok(())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

/// 宽松解码（与 Node Buffer.from(s, 'base64') 一样忽略非法字符和填充）
pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_device_password_encrypted_and_hidden_from_ui() {
        let dir = tmpdir("savedpw");
        let mut s = Store::open(&dir);
        // 默认没有系统加密：不保存
        s.upsert_device("987654321", "对方", "win", 1.0);
        assert!(!s.can_save_passwords());
        assert!(!s.set_device_password("987654321", "Fixed#123"));
        s.set_vault(Arc::new(vault::FakeVault));
        assert!(!s.set_device_password("111111111", "Fixed#123"), "不在历史里的设备不保存");
        assert!(!s.set_device_password("987654321", ""), "空密码不保存");
        assert!(!s.set_device_password("987654321", &"x".repeat(65)), "超过 64 字符不保存");
        assert!(s.set_device_password("987654321", "Fixed#123"));
        assert!(s.has_device_password("987654321"));
        let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(!text.contains("Fixed#123"), "不明文落盘");
        assert!(text.contains("\"savedPw\": \"fake:"));
        // 界面只拿布尔值
        let ui = s.find_device("987654321").unwrap().to_ui_json();
        assert_eq!(ui["savedPassword"], json!(true));
        assert!(ui.get("savedPw").is_none());
        // 重启后还能解出来
        let mut s2 = Store::open(&dir);
        s2.set_vault(Arc::new(vault::FakeVault));
        assert_eq!(s2.get_device_password("987654321").as_deref(), Some("Fixed#123"));
        // 解不开（换了加密后端）：清除
        let mut s3 = Store::open(&dir);
        s3.set_vault(Arc::new(NoVault));
        assert_eq!(s3.get_device_password("987654321"), None);
        assert!(!s3.has_device_password("987654321"));
        assert!(!Store::open(&dir).has_device_password("987654321"), "清除已写盘");
        // 清除 / 删除设备
        s2.set_device_password("987654321", "Fixed#123");
        assert!(s2.clear_device_password("987654321"));
        assert!(!s2.clear_device_password("987654321"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_pw_sanitized_on_load() {
        let raw = json!({"devices": [
            {"id": "111111111", "savedPw": "enc:QUJDREVG"},
            {"id": "222222222", "savedPw": "Fixed#123"},
            {"id": "333333333", "savedPw": "kc:QUJDREVG"},
        ]});
        let c = Config::from_json(&raw);
        assert_eq!(c.devices[0].saved_pw, "", "Electron 的 enc: 解不开，丢弃");
        assert_eq!(c.devices[1].saved_pw, "", "明文一律丢弃");
        assert_eq!(c.devices[2].saved_pw, "kc:QUJDREVG");
        assert_eq!(c.to_json()["devices"][2]["savedPw"], json!("kc:QUJDREVG"));
        assert!(c.to_json()["devices"][0].get("savedPw").is_none());
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ppdesk-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn defaults_and_roundtrip() {
        let dir = tmpdir("rt");
        let mut s = Store::open(&dir);
        assert_eq!(s.data.verify_mode, "temp");
        assert_eq!(s.data.server_url, DEFAULT_SERVER);
        assert!(!s.data.allow_remote);
        assert_eq!(s.data.temp_code.len(), 8);
        s.data.device_id = Some("123456789".into());
        s.set_fixed_password("MyPass!23");
        s.upsert_device("987654321", "对方", "win", 1733123456789.0);
        let s2 = Store::open(&dir);
        assert_eq!(s2.data, s.data);
        assert_eq!(s2.get_fixed_password(), "MyPass!23");
        let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(text.contains("\"lastConnectedAt\": 1733123456789"));
        assert!(text.find("\"deviceId\"").unwrap() < text.find("\"devices\"").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_settings_roundtrip() {
        let d = Config::default();
        assert!(d.update_auto_check, "自动检查默认开");
        assert_eq!(d.update_skip_version, "");
        let c = Config::from_json(&json!({"updateAutoCheck": false, "updateSkipVersion": "0.2.3"}));
        assert!(!c.update_auto_check);
        assert_eq!(c.update_skip_version, "0.2.3");
        assert_eq!(Config::from_json(&c.to_json()), c);
        let bad = Config::from_json(&json!({"updateAutoCheck": "no", "updateSkipVersion": "<script>"}));
        assert!(bad.update_auto_check);
        assert_eq!(bad.update_skip_version, "");
    }

    /// 界面语言：默认跟随系统（""），只认 zh-CN / en，旧配置（没有这个字段）读进来不变
    #[test]
    fn language_roundtrip() {
        assert_eq!(Config::default().language, "");
        for v in ["zh-CN", "en", ""] {
            let c = Config::from_json(&json!({ "language": v }));
            assert_eq!(c.language, v);
            assert_eq!(Config::from_json(&c.to_json()).language, v);
        }
        assert_eq!(Config::from_json(&json!({"language": "fr"})).language, "");
        assert_eq!(Config::from_json(&json!({"language": 1})).language, "");
        assert_eq!(Config::from_json(&json!({"deviceName": "x"})).language, "");
    }

    #[test]
    fn electron_config_compat() {
        let raw = json!({
            "deviceId": "835948575", "deviceKey": "0123456789abcdef0123456789abcdef",
            "deviceName": "  scott-mbp  ", "allowRemote": true, "verifyMode": "both", "tempCode": "LR7BWUPQ",
            "fixedPassword": "plain:TXlQYXNzITIz", "refreshAfterSession": false, "requireConfirm": true,
            "serverUrl": "ws://127.0.0.1:7788", "launchAtLogin": true, "defaultQuality": "hd",
            "devices": [{"id": "123456789", "name": "x", "favorite": true, "lastConnectedAt": 5}, {"id": "bad"}],
            "unknown": 1
        });
        let c = Config::from_json(&raw);
        assert_eq!(c.device_id.as_deref(), Some("835948575"));
        assert_eq!(c.device_name, "scott-mbp");
        assert_eq!(c.verify_mode, "both");
        assert_eq!(c.temp_code, "LR7BWUPQ");
        assert_eq!(c.server_url, DEFAULT_SERVER, "旧默认地址迁移到新默认服务器");
        assert_eq!(c.devices.len(), 1);
        assert!(c.devices[0].favorite);
        // 非法值回落默认
        let c = Config::from_json(&json!({"verifyMode": "x", "tempCode": "lr7bwupq", "deviceId": "12", "defaultQuality": 3}));
        assert_eq!(c.verify_mode, "temp");
        assert_ne!(c.temp_code, "lr7bwupq");
        assert!(c.device_id.is_none());
        assert_eq!(c.default_quality, "balanced");
    }

    #[test]
    fn enc_password_is_unset() {
        let dir = tmpdir("enc");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"fixedPassword":"enc:AAAA","verifyMode":"both"}"#).unwrap();
        let s = Store::open(&dir);
        assert!(s.legacy_encrypted_password);
        assert!(!s.has_fixed_password());
        assert_eq!(s.get_fixed_password(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64() {
        for t in ["", "a", "ab", "abc", "MyPass!23", "密码"] {
            assert_eq!(b64_decode(&b64_encode(t.as_bytes())).unwrap(), t.as_bytes());
        }
        assert_eq!(b64_encode(b"MyPass!23"), "TXlQYXNzITIz");
    }

    #[test]
    fn device_list_limits() {
        let dir = tmpdir("dev");
        let mut s = Store::open(&dir);
        s.upsert_device("100000000", "fav", "mac", 1.0);
        s.set_device_favorite("100000000", true);
        for i in 0..205u32 {
            s.upsert_device(&format!("2{:08}", i), "", "", 10.0 + i as f64);
        }
        assert_eq!(s.data.devices.len(), MAX_DEVICES);
        assert!(s.find_device("100000000").is_some(), "收藏的设备保留");
        assert_eq!(s.data.devices[0].id, "200000204");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
