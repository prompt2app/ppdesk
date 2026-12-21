//! 新版本提醒：解析官网的 latest.json，判断有没有比本机新的 Rust 版（移植自 Electron 版 `src/main/update.js`，规则相同）。
//!
//! - Rust 版读 `parts.rs.version` / `parts.rs.downloads`（Electron 版读顶层 version / downloads）；
//!   `parts.rs` 里没单独写 notes / page 时用顶层的
//! - 版本号按数字逐段比较（0.2.10 > 0.2.9），`v` 前缀和 `-beta` 之类后缀忽略，格式不对就当没有新版本
//! - 下载 / 介绍页只放行 https 的 prompt2app.dev、github.com、gitee.com（及子域名），否则改开默认介绍页
//! - 读取（[`fetch`]）只发普通 GET，不带 Cookie、查询参数或设备信息
//!
//! 定时（启动 15 秒后、之后每 12 小时）、菜单「检查更新…」和界面命令在 src-tauri `update.rs`。

use serde_json::{json, Value};
use std::time::Duration;

pub const DEFAULT_URL: &str = "https://prompt2app.dev/apps/ppdesk/latest.json";
pub const DEFAULT_PAGE: &str = "https://prompt2app.dev/apps/ppdesk/";
pub const FIRST_DELAY: Duration = Duration::from_secs(15);
pub const INTERVAL: Duration = Duration::from_secs(12 * 3600);
pub const TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_BYTES: usize = 256 * 1024;
const MAX_NOTES: usize = 3;
const MAX_NOTE_CHARS: usize = 200;
const LANGS: [&str; 3] = ["zh", "en", "ja"];
const ALLOWED_HOSTS: [&str; 3] = ["prompt2app.dev", "github.com", "gitee.com"];

/// 哪个版本：Electron 版用顶层字段，Rust 版用 parts.rs
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edition {
    Main,
    Rs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub current: String,
    pub newer: bool,
    pub date: String,
    /// 界面语言的要点（没有就中文），最多 3 条
    pub notes: Vec<String>,
    /// 本平台的安装包；没有时 None（「下载更新」改开介绍页）
    pub download_url: Option<String>,
    pub page_url: String,
}

impl UpdateInfo {
    /// 发给界面的内容（不带链接：打开链接由壳按这里保存的地址做）
    pub fn to_ui_json(&self) -> Value {
        json!({
            "version": self.version,
            "current": self.current,
            "date": self.date,
            "notes": self.notes,
            "hasDownload": self.download_url.is_some(),
        })
    }

    pub fn open_url(&self, download: bool) -> &str {
        if download {
            self.download_url.as_deref().unwrap_or(&self.page_url)
        } else {
            &self.page_url
        }
    }
}

/// "0.2.2" / "v0.2.2" / "0.2.2-beta" / "0.2.2 Rust" → [0,2,2]；格式不对返回 None
pub fn parse_version(v: &str) -> Option<Vec<u64>> {
    let v = v.trim();
    let v = v.strip_prefix(['v', 'V']).unwrap_or(v);
    let core = v.split(['-', '+', ' ']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    parts
        .iter()
        .map(|p| if !p.is_empty() && p.len() <= 15 && p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None })
        .collect()
}

/// a 比 b 新返回 Greater；任一格式不对返回 None。缺的段当 0
pub fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let (x, y) = (parse_version(a)?, parse_version(b)?);
    for i in 0..x.len().max(y.len()) {
        let (p, q) = (x.get(i).copied().unwrap_or(0), y.get(i).copied().unwrap_or(0));
        if p != q {
            return Some(p.cmp(&q));
        }
    }
    Some(std::cmp::Ordering::Equal)
}

/// 安装包的平台键：`std::env::consts::{OS, ARCH}` → mac-arm64 / mac-x64 / win-x64 / win-arm64；其它 None
pub fn platform_key(os: &str, arch: &str) -> Option<String> {
    let os = match os {
        "macos" | "mac" | "darwin" => "mac",
        "windows" | "win" | "win32" => "win",
        _ => return None,
    };
    let arch = match arch {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "x64" => "x64",
        _ => return None,
    };
    Some(format!("{os}-{arch}"))
}

/// 只接受 https、无账号密码、无端口、站点在白名单里的链接
pub fn safe_url(u: &str) -> Option<String> {
    let u = u.trim();
    if u.len() > 2048 || u.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return None;
    }
    let rest = u.get(..8).filter(|s| s.eq_ignore_ascii_case("https://")).map(|_| &u[8..])?;
    let auth = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if auth.is_empty() || auth.contains(['@', ':', '[']) {
        return None;
    }
    let host = auth.to_ascii_lowercase();
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        return None;
    }
    if !ALLOWED_HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}"))) {
        return None;
    }
    let path = &rest[auth.len()..];
    Some(format!("https://{host}{}", if path.is_empty() { "/" } else { path }))
}

fn pick_lang<'a>(obj: &'a Value, lang: &str) -> Option<&'a Value> {
    let o = obj.as_object()?;
    o.get(lang).or_else(|| o.get("zh"))
}

/// 界面语言的要点（没有或为空就用中文），最多 3 条、每条最多 200 字
pub fn pick_notes(notes: &Value, lang: &str) -> Vec<String> {
    let mut list = pick_lang(notes, lang).and_then(|v| v.as_array());
    if list.is_none_or(|l| l.is_empty()) && lang != "zh" {
        list = pick_lang(notes, "zh").and_then(|v| v.as_array());
    }
    let Some(list) = list else { return vec![] };
    list.iter()
        .filter_map(|v| v.as_str())
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .take(MAX_NOTES)
        .map(
            |s| {
                if s.chars().count() > MAX_NOTE_CHARS {
                    format!("{}…", s.chars().take(MAX_NOTE_CHARS - 1).collect::<String>())
                } else {
                    s
                }
            },
        )
        .collect()
}

/// 解析 latest.json；格式不对、不是 ppdesk、版本号无效时返回 None
pub fn evaluate(doc: &Value, edition: Edition, current: &str, lang: &str, platform_key: Option<&str>) -> Option<UpdateInfo> {
    let o = doc.as_object()?;
    if o.get("slug").is_some_and(|s| s != "ppdesk") {
        return None;
    }
    let lang = if LANGS.contains(&lang) { lang } else { "zh" };
    let src = match edition {
        Edition::Main => doc,
        Edition::Rs => doc.get("parts")?.get("rs").filter(|v| v.is_object())?,
    };
    let version = src.get("version")?.as_str()?.trim();
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version).to_string();
    let newer = compare_versions(&version, current)? == std::cmp::Ordering::Greater;
    let notes = pick_notes(src.get("notes").unwrap_or_else(|| doc.get("notes").unwrap_or(&Value::Null)), lang);
    let page = |v: Option<&Value>| v.and_then(|p| pick_lang(p, lang)).and_then(|s| s.as_str()).and_then(safe_url);
    let page_url = page(src.get("page")).or_else(|| page(doc.get("page"))).unwrap_or_else(|| DEFAULT_PAGE.into());
    let download_url = platform_key.and_then(|k| src.get("downloads")?.get(k)?.as_str()).and_then(safe_url);
    let date = o.get("date").and_then(|d| d.as_str()).map(|d| d.chars().take(32).collect()).unwrap_or_default();
    Some(UpdateInfo { version, current: current.into(), newer, date, notes, download_url, page_url })
}

/// 读取并解析 latest.json（普通 GET，见 ppdesk-signal `http.rs`）
pub async fn fetch(url: &str, edition: Edition, current: &str, lang: &str, platform_key: Option<&str>) -> Result<UpdateInfo, String> {
    let body = ppdesk_signal::http::get(url, MAX_BYTES, TIMEOUT).await?;
    let doc: Value = serde_json::from_slice(&body)
        .map_err(|e| format!("{}{e}", crate::i18n::pick("版本信息不是 JSON：", "Version info is not valid JSON: ")))?;
    evaluate(&doc, edition, current, lang, platform_key)
        .ok_or_else(|| crate::i18n::pick("版本信息格式不对", "Unexpected version info format").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering::*;

    fn sample() -> Value {
        json!({
            "slug": "ppdesk", "name": "PP远程", "version": "0.1.12", "date": "2026-12-10",
            "notes": {"zh": ["要点一", "  要点  二 ", "要点三", "要点四"], "en": ["Point one"], "ja": []},
            "page": {"zh": "https://prompt2app.dev/apps/ppdesk/", "en": "https://prompt2app.dev/en/apps/ppdesk/"},
            "downloads": {"mac-arm64": "https://prompt2app.dev/downloads/PPDesk-0.1.12-mac-arm64.dmg", "win-x64": "https://prompt2app.dev/downloads/PPDesk-0.1.12-win-x64.exe"},
            "parts": {"rs": {"version": "0.2.3", "downloads": {
                "mac-arm64": "https://prompt2app.dev/downloads/PPDeskRS-0.2.3-aarch64.dmg",
                "win-x64": "https://prompt2app.dev/downloads/PPDeskRS-0.2.3-x64-setup.exe"
            }}}
        })
    }

    #[test]
    fn versions() {
        assert_eq!(parse_version("0.2.2"), Some(vec![0, 2, 2]));
        assert_eq!(parse_version(" v0.2.2 "), Some(vec![0, 2, 2]));
        assert_eq!(parse_version("0.2.2 Rust"), Some(vec![0, 2, 2]));
        assert_eq!(parse_version("1.2.3-beta.1"), Some(vec![1, 2, 3]));
        for bad in ["", "abc", "1..2", "1.x", ".1", "1.2.3.4.5", "99999999999999999999"] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
        assert_eq!(compare_versions("0.2.10", "0.2.9"), Some(Greater));
        assert_eq!(compare_versions("0.2.9", "0.2.10"), Some(Less));
        assert_eq!(compare_versions("0.2", "0.2.0"), Some(Equal));
        assert_eq!(compare_versions("0.2.2.1", "0.2.2"), Some(Greater));
        assert_eq!(compare_versions("1.0.0", "0.99.99"), Some(Greater));
        assert_eq!(compare_versions("latest", "0.2.2"), None);
    }

    #[test]
    fn platform_keys() {
        assert_eq!(platform_key("macos", "aarch64").as_deref(), Some("mac-arm64"));
        assert_eq!(platform_key("macos", "x86_64").as_deref(), Some("mac-x64"));
        assert_eq!(platform_key("windows", "x86_64").as_deref(), Some("win-x64"));
        assert_eq!(platform_key("windows", "aarch64").as_deref(), Some("win-arm64"));
        assert_eq!(platform_key("linux", "x86_64"), None);
        assert_eq!(platform_key("windows", "x86"), None);
    }

    #[test]
    fn url_allowlist() {
        assert_eq!(safe_url("https://prompt2app.dev/apps/ppdesk/").as_deref(), Some("https://prompt2app.dev/apps/ppdesk/"));
        assert_eq!(safe_url("HTTPS://Prompt2App.dev").as_deref(), Some("https://prompt2app.dev/"));
        assert!(safe_url("https://dl.prompt2app.dev/x.dmg").is_some());
        assert!(safe_url("https://github.com/prompt2app/ppdesk/releases").is_some());
        assert!(safe_url("https://gitee.com/prompt2app/ppdesk").is_some());
        for bad in [
            "http://prompt2app.dev/x",
            "https://evil.com/x",
            "https://prompt2app.dev.evil.com/",
            "https://evilprompt2app.dev/",
            "https://user:pw@prompt2app.dev/",
            "https://prompt2app.dev:8443/",
            "https://prompt2app.dev\\@evil.com/",
            "javascript:alert(1)",
            "https://prompt2app.dev/a b",
            "",
            "https://",
        ] {
            assert_eq!(safe_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn notes() {
        let n = &sample()["notes"];
        assert_eq!(pick_notes(n, "zh"), ["要点一", "要点 二", "要点三"]);
        assert_eq!(pick_notes(n, "en"), ["Point one"]);
        assert_eq!(pick_notes(n, "ja"), ["要点一", "要点 二", "要点三"], "ja 为空 → 中文");
        assert!(pick_notes(&json!({"en": ["x"]}), "zh").is_empty());
        assert_eq!(pick_notes(&json!({"zh": ["a", 3, null, "", "b"]}), "zh"), ["a", "b"]);
        assert_eq!(pick_notes(&json!({"zh": ["长".repeat(500)]}), "zh")[0].chars().count(), 200);
        assert!(pick_notes(&Value::Null, "zh").is_empty());
    }

    #[test]
    fn rust_edition_uses_parts_rs() {
        let i = evaluate(&sample(), Edition::Rs, "0.2.2", "zh", Some("win-x64")).unwrap();
        assert_eq!(i.version, "0.2.3");
        assert!(i.newer);
        assert_eq!(i.download_url.as_deref(), Some("https://prompt2app.dev/downloads/PPDeskRS-0.2.3-x64-setup.exe"));
        assert_eq!(i.notes, ["要点一", "要点 二", "要点三"]);
        assert_eq!(i.page_url, "https://prompt2app.dev/apps/ppdesk/");
        assert_eq!(i.date, "2026-12-10");
        assert!(!evaluate(&sample(), Edition::Rs, "0.2.3", "zh", None).unwrap().newer);
        assert!(!evaluate(&sample(), Edition::Rs, "0.3.0", "zh", None).unwrap().newer);
        // 没有本平台的包 → 下载改开介绍页
        let i = evaluate(&sample(), Edition::Rs, "0.2.2", "en", Some("mac-x64")).unwrap();
        assert_eq!(i.download_url, None);
        assert_eq!(i.open_url(true), "https://prompt2app.dev/en/apps/ppdesk/");
        // Electron 版字段
        let m = evaluate(&sample(), Edition::Main, "0.1.11", "zh", Some("mac-arm64")).unwrap();
        assert_eq!((m.version.as_str(), m.newer), ("0.1.12", true));
        let ui = i.to_ui_json();
        assert_eq!(ui["hasDownload"], false);
        assert!(ui.get("downloadUrl").is_none() && ui.get("pageUrl").is_none(), "界面拿不到链接");
    }

    #[test]
    fn rejects_bad_docs() {
        let mut d = sample();
        assert!(evaluate(&json!([]), Edition::Rs, "0.2.2", "zh", None).is_none());
        assert!(evaluate(&json!({"slug": "100mail", "parts": {"rs": {"version": "9.9.9"}}}), Edition::Rs, "0.2.2", "zh", None).is_none());
        assert!(evaluate(&json!({"version": "0.1.12"}), Edition::Rs, "0.2.2", "zh", None).is_none(), "没有 parts.rs");
        d["parts"]["rs"]["version"] = json!("next");
        assert!(evaluate(&d, Edition::Rs, "0.2.2", "zh", None).is_none());
        let mut d = sample();
        d["parts"]["rs"]["downloads"]["win-x64"] = json!("http://prompt2app.dev/x.exe");
        d["page"] = json!({"zh": "https://evil.com/"});
        let i = evaluate(&d, Edition::Rs, "0.2.2", "zh", Some("win-x64")).unwrap();
        assert_eq!(i.download_url, None);
        assert_eq!(i.page_url, DEFAULT_PAGE);
    }

    /// 本机 HTTP 服务上的 latest.json：成功、404、非 JSON
    #[tokio::test]
    async fn fetch_from_local_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let body = sample().to_string();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp = if req.starts_with("GET /latest.json ") {
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                } else if req.starts_with("GET /html ") {
                    "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n<html>".to_string()
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                s.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        let i = fetch(&format!("{base}/latest.json"), Edition::Rs, "0.2.2", "zh", Some("mac-arm64")).await.unwrap();
        assert_eq!((i.version.as_str(), i.newer), ("0.2.3", true));
        assert_eq!(fetch(&format!("{base}/nope.json"), Edition::Rs, "0.2.2", "zh", None).await.unwrap_err(), "HTTP 404");
        assert!(fetch(&format!("{base}/html"), Edition::Rs, "0.2.2", "zh", None).await.unwrap_err().contains("JSON"));
    }
}
