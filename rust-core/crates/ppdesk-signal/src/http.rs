//! 最小的 HTTP/1.1 GET（新版本提醒读取 latest.json 用，见 ppdesk-core `update.rs`）。
//!
//! 只为一个小 JSON 文件服务，不想为此引入 reqwest/hyper：复用信令的建连（[`crate::net`]：系统 / 环境变量代理、
//! IPv4 优先）和 TLS（rustls + 系统证书校验），支持 `Content-Length` / `chunked`、最多 3 次跳转。
//! 请求只带 Host / User-Agent / Accept / Accept-Encoding: identity / Connection: close，不带 Cookie 或任何设备信息。

use crate::net::{self, HostPort};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const USER_AGENT: &str = "ppdesk-update-check";
const MAX_REDIRECTS: usize = 3;
const MAX_HEAD: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpUrl {
    pub tls: bool,
    pub target: HostPort,
    /// 路径 + 查询，至少是 "/"
    pub path: String,
}

/// http(s)://host[:port][/path][?query] → [`HttpUrl`]；不支持账号密码、片段之后的部分丢掉
pub fn parse_http_url(url: &str) -> Option<HttpUrl> {
    let url = url.trim();
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let (tls, rest) = if lower.starts_with("https://") {
        (true, &url[8..])
    } else if lower.starts_with("http://") {
        (false, &url[7..])
    } else {
        return None;
    };
    let rest = rest.split('#').next().unwrap_or("");
    let cut = rest.find(['/', '?']).unwrap_or(rest.len());
    let (auth, path) = rest.split_at(cut);
    if auth.is_empty() || auth.contains('@') {
        return None;
    }
    let (host, port) = split_host_port(auth, if tls { 443 } else { 80 })?;
    let path = if path.is_empty() {
        "/".to_string()
    } else if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_string()
    };
    Some(HttpUrl { tls, target: HostPort { host: host.to_ascii_lowercase(), port }, path })
}

fn split_host_port(s: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        return Some((h.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && !h.is_empty() => Some((h.to_string(), p.parse().ok()?)),
        None => Some((s.to_string(), default_port)),
        _ => None,
    }
}

/// 跳转地址：绝对地址原样；以 / 开头的按当前站点补全
fn resolve_location(base: &HttpUrl, loc: &str) -> Option<HttpUrl> {
    let loc = loc.trim();
    if loc.starts_with("//") {
        return parse_http_url(&format!("{}:{loc}", if base.tls { "https" } else { "http" }));
    }
    if loc.starts_with('/') {
        let mut u = base.clone();
        u.path = loc.split('#').next().unwrap_or("/").to_string();
        return Some(u);
    }
    parse_http_url(loc)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// 小写的头名 → 值
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// 解析完整的响应（连接已读到结尾）：状态行、头、按 chunked / Content-Length 取正文；正文超过 `max_body` 报错
pub fn parse_response(raw: &[u8], max_body: usize) -> Result<Response, String> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("响应头不完整")?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| "响应头不是 UTF-8")?;
    let rest = &raw[end + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    if !parts.next().unwrap_or("").starts_with("HTTP/1.") {
        return Err(format!("不是 HTTP 响应：{}", status_line.chars().take(40).collect::<String>()));
    }
    let status: u16 = parts.next().and_then(|s| s.parse().ok()).ok_or("状态码无效")?;
    let headers: Vec<(String, String)> =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    let find = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    let body = if find("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        decode_chunked(rest, max_body)?
    } else if let Some(len) = find("content-length") {
        let len: usize = len.parse().map_err(|_| "Content-Length 无效")?;
        if len > max_body {
            return Err("响应过大".into());
        }
        if rest.len() < len {
            return Err("响应不完整".into());
        }
        rest[..len].to_vec()
    } else {
        rest.to_vec()
    };
    if body.len() > max_body {
        return Err("响应过大".into());
    }
    Ok(Response { status, headers, body })
}

fn decode_chunked(mut data: &[u8], max_body: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let eol = data.windows(2).position(|w| w == b"\r\n").ok_or("chunked 格式错误")?;
        let size_line = std::str::from_utf8(&data[..eol]).map_err(|_| "chunked 格式错误")?;
        let size = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16).map_err(|_| "chunked 长度无效")?;
        data = &data[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        if out.len() + size > max_body {
            return Err("响应过大".into());
        }
        if data.len() < size + 2 {
            return Err("响应不完整".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_platform_verifier()
        .map_err(|e| e.to_string())?
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(mut s: S, u: &HttpUrl, max_body: usize) -> Result<Response, String> {
    let default_port = if u.tls { 443 } else { 80 };
    let host = if u.target.host.contains(':') { format!("[{}]", u.target.host) } else { u.target.host.clone() };
    let host = if u.target.port == default_port { host } else { format!("{host}:{}", u.target.port) };
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {USER_AGENT}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
        u.path
    );
    s.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
    s.flush().await.map_err(|e| e.to_string())?;
    let limit = max_body + MAX_HEAD;
    let mut raw = Vec::with_capacity(8192);
    let mut buf = [0u8; 8192];
    loop {
        match s.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > limit {
                    return Err("响应过大".into());
                }
            }
            // 有的服务器不发 TLS close_notify 就断开：已读到的数据照样解析（不完整时 parse_response 会报错）
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.to_string()),
        }
    }
    parse_response(&raw, max_body)
}

async fn get_once(u: &HttpUrl, max_body: usize) -> Result<Response, String> {
    let loopback = u.target.host == "localhost" || u.target.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    let proxy = if loopback {
        None
    } else {
        let h = u.target.host.clone();
        tokio::task::spawn_blocking(move || net::system_proxy(&h)).await.ok().flatten()
    };
    // 与信令一样：有系统代理先经代理，失败再直连
    let tcp = match &proxy {
        Some(p) => match net::connect_via_proxy(p, &u.target).await {
            Ok(s) => s,
            Err(e) => {
                log::info!("[update] 经系统代理 {}:{} 连接失败（{e}），改直连", p.host, p.port);
                net::connect_direct(&u.target).await.map_err(|e| e.to_string())?.0
            }
        },
        None => net::connect_direct(&u.target).await.map_err(|e| e.to_string())?.0,
    };
    if !u.tls {
        return exchange(tcp, u, max_body).await;
    }
    let name = rustls::pki_types::ServerName::try_from(u.target.host.clone()).map_err(|_| "主机名无效".to_string())?;
    let tls = tokio_rustls::TlsConnector::from(tls_config()?).connect(name, tcp).await.map_err(|e| format!("TLS 握手失败：{e}"))?;
    exchange(tls, u, max_body).await
}

/// GET `url`（跟随最多 3 次跳转），整体超时 `timeout`；非 2xx 返回 Err("HTTP 404") 之类
pub async fn get(url: &str, max_body: usize, timeout: Duration) -> Result<Vec<u8>, String> {
    let fut = async {
        let mut u = parse_http_url(url).ok_or("地址无效")?;
        for _ in 0..=MAX_REDIRECTS {
            let r = get_once(&u, max_body).await?;
            if matches!(r.status, 301 | 302 | 303 | 307 | 308) {
                let loc = r.header("location").ok_or("跳转没有 Location")?;
                let next = resolve_location(&u, loc).ok_or("跳转地址无效")?;
                // 不从 https 降到 http
                if u.tls && !next.tls {
                    return Err("拒绝从 https 跳转到 http".into());
                }
                u = next;
                continue;
            }
            if !(200..300).contains(&r.status) {
                return Err(format!("HTTP {}", r.status));
            }
            return Ok(r.body);
        }
        Err("跳转次数过多".into())
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| "超时".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn urls() {
        let u = parse_http_url("https://prompt2app.dev/apps/ppdesk/latest.json").unwrap();
        assert!(u.tls);
        assert_eq!(u.target, HostPort { host: "prompt2app.dev".into(), port: 443 });
        assert_eq!(u.path, "/apps/ppdesk/latest.json");
        let u = parse_http_url("http://127.0.0.1:8000").unwrap();
        assert_eq!((u.tls, u.target.port, u.path.as_str()), (false, 8000, "/"));
        assert_eq!(parse_http_url("HTTP://Example.COM?x=1#f").unwrap().path, "/?x=1");
        assert_eq!(parse_http_url("http://[::1]:9/a").unwrap().target.host, "::1");
        for bad in ["ftp://x/", "https://", "https://u:p@x/", "https://x:abc/", "https://x /", "x.json", "https://a:1:2/"] {
            assert!(parse_http_url(bad).is_none(), "{bad}");
        }
        let base = parse_http_url("https://prompt2app.dev/a/b.json").unwrap();
        assert_eq!(resolve_location(&base, "/c.json").unwrap().path, "/c.json");
        assert_eq!(resolve_location(&base, "//cdn.prompt2app.dev/x").unwrap().target.host, "cdn.prompt2app.dev");
        assert!(resolve_location(&base, "http://x/").is_some_and(|u| !u.tls));
    }

    #[test]
    fn responses() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX-A: b\r\n\r\n{}extra", 100).unwrap();
        assert_eq!((r.status, r.body.as_slice(), r.header("x-a")), (200, &b"{}"[..], Some("b")));
        let r = parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;ext\r\nde\r\n0\r\n\r\n", 100).unwrap();
        assert_eq!(r.body, b"abcde");
        assert_eq!(parse_response(b"HTTP/1.0 404 Not Found\r\n\r\nnope", 100).unwrap().status, 404);
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n", 100).unwrap_err().contains("过大"));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nab", 100).unwrap_err().contains("不完整"));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nff\r\nab", 100).unwrap_err().contains("过大"));
        assert!(parse_response(b"SSH-2.0\r\n\r\n", 100).is_err());
        assert!(parse_response(b"HTTP/1.1 200", 100).is_err());
    }

    /// 本机起一个 HTTP 服务：/r 跳到 /j，/j 返回 chunked JSON；记录收到的请求头
    #[tokio::test]
    async fn get_follows_redirect_and_sends_plain_request() {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                seen2.lock().unwrap().push(req.clone());
                let resp: &[u8] = if req.starts_with("GET /r ") {
                    b"HTTP/1.1 302 Found\r\nLocation: /j\r\nContent-Length: 0\r\n\r\n"
                } else if req.starts_with("GET /j ") {
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n"
                } else {
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"
                };
                s.write_all(resp).await.unwrap();
            }
        });
        let body = get(&format!("http://127.0.0.1:{port}/r"), 1024, Duration::from_secs(5)).await.unwrap();
        assert_eq!(body, br#"{"a":1}"#);
        let e = get(&format!("http://127.0.0.1:{port}/missing"), 1024, Duration::from_secs(5)).await.unwrap_err();
        assert_eq!(e, "HTTP 404");
        let reqs = seen.lock().unwrap().clone();
        let first = &reqs[0];
        assert!(first.starts_with("GET /r HTTP/1.1\r\n"), "{first}");
        let names: Vec<String> =
            first.split("\r\n").skip(1).filter_map(|l| l.split_once(':')).map(|(k, _)| k.to_ascii_lowercase()).collect();
        assert_eq!(names, ["host", "user-agent", "accept", "accept-encoding", "connection"], "只带这几个头，不带 Cookie / 设备信息");
        assert!(first.contains("User-Agent: ppdesk-update-check\r\n"));
        // 连不上 / 超时
        assert!(get("http://127.0.0.1:9/x", 1024, Duration::from_secs(5)).await.is_err());
    }
}
