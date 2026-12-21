//! 信令连接的 TCP 建连：系统 / 环境变量代理（HTTP CONNECT）、IPv4 优先逐个地址尝试。
//!
//! 背景（SPEC-RS §18.17 #18）：用户 Mac 开着 Clash（TUN fake-ip + 系统代理），Rust 版反复「tls handshake eof」，
//! 同机 Electron 版少见。差别在于 Electron（Chromium）**走系统代理**（HTTP CONNECT 到 Clash，由 Clash 按规则直连，
//! 用它自己的 DNS），而 Rust 版直接 `TcpStream::connect(域名)`：系统 DNS 给出 fake-ip，流量再经 TUN 网卡被 Clash 接管，
//! 多一层映射，TUN 侧连接被提前关掉时就是 TLS 握手读到 EOF。现在与 Electron 一样：有系统 / 环境变量 HTTP(S) 代理就经代理连，
//! 经代理失败的下一次直连（反之亦然），哪条路通了就记住优先用它。
//!
//! - 代理来源：环境变量 `HTTPS_PROXY` / `https_proxy` / `ALL_PROXY` / `all_proxy`（只认 http://），`NO_PROXY`；
//!   mac `scutil --proxy`（HTTPSEnable / HTTPSProxy / HTTPSPort / ExceptionsList）；
//!   Windows 注册表 Internet Settings（ProxyEnable / ProxyServer / ProxyOverride）。
//! - 直连：自己解析域名，IPv4 在前，每个地址最多等 [`ADDR_TIMEOUT`]（IPv6 不通时不会把整个 15 秒耗在它上面）。

use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// 直连时每个地址的建连超时
pub const ADDR_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPort {
    pub host: String,
    pub port: u16,
}

/// ws(s)://host[:port]/... → (host, port, 是否 TLS)
pub fn parse_ws_url(url: &str) -> Option<(HostPort, bool)> {
    let lower = url.to_ascii_lowercase();
    let (tls, rest) = if lower.starts_with("wss://") {
        (true, &url[6..])
    } else if lower.starts_with("ws://") {
        (false, &url[5..])
    } else {
        return None;
    };
    let auth = rest.split(['/', '?', '#']).next()?;
    let auth = auth.rsplit('@').next()?;
    let (host, port) = split_host_port(auth, if tls { 443 } else { 80 })?;
    Some((HostPort { host, port }, tls))
}

fn split_host_port(s: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = s.strip_prefix('[') {
        // [v6]:port
        let (h, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        return Some((h.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Some((h.to_string(), p.parse().ok()?)),
        _ if !s.is_empty() => Some((s.to_string(), default_port)),
        _ => None,
    }
}

/// http://[user@]host:port[/] → 代理地址；不是 http 代理（socks 等）返回 None
pub fn parse_proxy_url(v: &str) -> Option<HostPort> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    let lower = v.to_ascii_lowercase();
    let rest = if lower.starts_with("http://") {
        &v[7..]
    } else if lower.contains("://") {
        return None;
    } else {
        v
    };
    let auth = rest.split('/').next()?;
    let auth = auth.rsplit('@').next()?;
    let (host, port) = split_host_port(auth, 80)?;
    (!host.is_empty()).then_some(HostPort { host, port })
}

/// 是否不走代理：`list` 里的条目（逗号 / 分号 / 空白分隔）支持 `*`、`*.example.com`、`.example.com`、`example.com`
/// （也匹配子域）、`<local>`（不含点的主机名）、`localhost` / 127.* 一律直连
pub fn bypass(host: &str, list: &[String]) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost" || h.starts_with("127.") || h == "::1" {
        return true;
    }
    list.iter().any(|e| {
        let e = e.trim().to_ascii_lowercase();
        if e.is_empty() {
            return false;
        }
        if e == "*" {
            return true;
        }
        if e == "<local>" {
            return !h.contains('.');
        }
        if let Some(suffix) = e.strip_prefix("*.") {
            return h == suffix || h.ends_with(&format!(".{suffix}"));
        }
        if let Some(p) = e.strip_suffix('*') {
            return h.starts_with(p);
        }
        if let Some(suffix) = e.strip_prefix('.') {
            return h.ends_with(&format!(".{suffix}"));
        }
        h == e || h.ends_with(&format!(".{e}"))
    })
}

fn split_list(s: &str) -> Vec<String> {
    s.split([',', ';', ' ', '\t', '\n']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

/// 环境变量里的代理（`get` 便于测试）
pub fn proxy_from_env(get: impl Fn(&str) -> Option<String>, target: &str) -> Option<HostPort> {
    let no = ["NO_PROXY", "no_proxy"].iter().filter_map(|k| get(k)).map(|v| split_list(&v)).next().unwrap_or_default();
    if bypass(target, &no) {
        return None;
    }
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"].iter().filter_map(|k| get(k)).find_map(|v| parse_proxy_url(&v))
}

/// mac `scutil --proxy` 的输出 → HTTPS 代理（未开启返回 None）
pub fn parse_scutil(text: &str, target: &str) -> Option<HostPort> {
    let mut enable = false;
    let mut host = None;
    let mut port = None;
    let mut exceptions = vec![];
    let mut in_exc = false;
    for line in text.lines() {
        let l = line.trim();
        if in_exc {
            if l.starts_with('}') {
                in_exc = false;
            } else if let Some((_, v)) = l.split_once(" : ") {
                exceptions.push(v.trim().to_string());
            }
            continue;
        }
        if l.starts_with("ExceptionsList") && l.ends_with('{') {
            in_exc = true;
            continue;
        }
        let Some((k, v)) = l.split_once(" : ") else { continue };
        match k.trim() {
            "HTTPSEnable" => enable = v.trim() == "1",
            "HTTPSProxy" => host = Some(v.trim().to_string()),
            "HTTPSPort" => port = v.trim().parse::<u16>().ok(),
            _ => {}
        }
    }
    if !enable || bypass(target, &exceptions) {
        return None;
    }
    Some(HostPort { host: host.filter(|h| !h.is_empty())?, port: port? })
}

/// Windows `reg query "HKCU\...\Internet Settings"` 的输出 → HTTPS 代理（未开启返回 None）。
/// ProxyServer 可以是 `host:port`，也可以是 `http=a:1;https=b:2`
pub fn parse_win_reg(text: &str, target: &str) -> Option<HostPort> {
    let mut enable = false;
    let mut server = String::new();
    let mut overrides = String::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let val = parts[2..].join(" ");
        match parts[0] {
            "ProxyEnable" => enable = val == "0x1",
            "ProxyServer" => server = val,
            "ProxyOverride" => overrides = val,
            _ => {}
        }
    }
    if !enable || server.is_empty() || bypass(target, &split_list(&overrides)) {
        return None;
    }
    let pick = if server.contains('=') {
        let map: Vec<(String, String)> = server
            .split(';')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        let get = |k: &str| map.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
        get("https").or_else(|| get("http"))?
    } else {
        server
    };
    parse_proxy_url(&pick)
}

/// 当前系统 / 环境变量配置的、对 `target` 生效的 HTTP 代理
pub fn system_proxy(target: &str) -> Option<HostPort> {
    if let Some(p) = proxy_from_env(|k| std::env::var(k).ok(), target) {
        return Some(p);
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/scutil").arg("--proxy").output().ok()?;
        parse_scutil(&String::from_utf8_lossy(&out.stdout), target)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("reg")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        parse_win_reg(&String::from_utf8_lossy(&out.stdout), target)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

/// 解析结果排序：IPv4 在前（保持各自原来的顺序）
pub fn order_addrs(mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    addrs.sort_by_key(|a| a.is_ipv6());
    addrs
}

/// 直连：解析域名，IPv4 优先逐个尝试
pub async fn connect_direct(t: &HostPort) -> std::io::Result<(TcpStream, SocketAddr)> {
    let addrs = order_addrs(tokio::net::lookup_host((t.host.as_str(), t.port)).await?.collect());
    let mut last = std::io::Error::new(std::io::ErrorKind::NotFound, format!("{} 没有解析到地址", t.host));
    for a in addrs {
        match tokio::time::timeout(ADDR_TIMEOUT, TcpStream::connect(a)).await {
            Ok(Ok(s)) => return Ok((s, a)),
            Ok(Err(e)) => last = std::io::Error::new(e.kind(), format!("{a}：{e}")),
            Err(_) => last = std::io::Error::new(std::io::ErrorKind::TimedOut, format!("{a}：连接超时")),
        }
    }
    Err(last)
}

/// 经 HTTP 代理 CONNECT 到目标，返回打通的隧道
pub async fn connect_via_proxy(proxy: &HostPort, t: &HostPort) -> std::io::Result<TcpStream> {
    let (mut s, _) = connect_direct(proxy).await?;
    let host = if t.host.contains(':') { format!("[{}]", t.host) } else { t.host.clone() };
    let req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Connection: Keep-Alive\r\n\r\n", port = t.port);
    s.write_all(req.as_bytes()).await?;
    // 读到响应头结束（\r\n\r\n）；不能多读，后面就是 TLS 数据
    let mut head = Vec::with_capacity(256);
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 {
            return Err(std::io::Error::other("代理响应头过长"));
        }
        if s.read(&mut b).await? == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "代理在 CONNECT 响应前关闭了连接"));
        }
        head.push(b[0]);
    }
    let line = String::from_utf8_lossy(&head);
    let status = line.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(std::io::Error::other(format!("代理拒绝 CONNECT：{}", line.lines().next().unwrap_or(""))));
    }
    Ok(s)
}

/// 本次建连走哪条路（经代理失败的下一次直连，反之亦然；连上的那条下次优先）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Proxy,
    Direct,
}

#[derive(Debug, Default)]
pub struct RoutePicker {
    /// 上次连通的路
    good: Option<Route>,
    /// 连续失败次数
    fails: u32,
}

impl RoutePicker {
    /// 有代理时：上次通的那条优先；连续失败就在两条之间轮换。没有代理只能直连
    pub fn pick(&self, has_proxy: bool) -> Route {
        if !has_proxy {
            return Route::Direct;
        }
        let first = self.good.unwrap_or(Route::Proxy);
        if self.fails.is_multiple_of(2) {
            first
        } else if first == Route::Proxy {
            Route::Direct
        } else {
            Route::Proxy
        }
    }

    pub fn ok(&mut self, r: Route) {
        self.good = Some(r);
        self.fails = 0;
    }

    pub fn failed(&mut self) {
        self.fails += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url() {
        let hp = |h: &str, p| HostPort { host: h.into(), port: p };
        assert_eq!(parse_ws_url("wss://desk.prompt2app.dev"), Some((hp("desk.prompt2app.dev", 443), true)));
        assert_eq!(parse_ws_url("WSS://desk.prompt2app.dev/ws?x=1"), Some((hp("desk.prompt2app.dev", 443), true)));
        assert_eq!(parse_ws_url("ws://127.0.0.1:8877"), Some((hp("127.0.0.1", 8877), false)));
        assert_eq!(parse_ws_url("ws://[::1]:7788/"), Some((hp("::1", 7788), false)));
        assert_eq!(parse_ws_url("https://x"), None);
        assert_eq!(parse_ws_url("ws://h:bad"), None);
    }

    #[test]
    fn proxy_urls_and_env() {
        assert_eq!(parse_proxy_url("http://127.0.0.1:7890"), Some(HostPort { host: "127.0.0.1".into(), port: 7890 }));
        assert_eq!(parse_proxy_url("127.0.0.1:7890/"), Some(HostPort { host: "127.0.0.1".into(), port: 7890 }));
        assert_eq!(parse_proxy_url("http://u:p@proxy:3128"), Some(HostPort { host: "proxy".into(), port: 3128 }));
        assert_eq!(parse_proxy_url("socks5://127.0.0.1:7891"), None, "只支持 HTTP 代理");
        assert_eq!(parse_proxy_url(""), None);
        let env =
            |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(x, _)| *x == k).map(|(_, v)| v.to_string());
        let t = "desk.prompt2app.dev";
        assert_eq!(proxy_from_env(env(&[("https_proxy", "http://127.0.0.1:7890")]), t).map(|p| p.port), Some(7890));
        assert_eq!(proxy_from_env(env(&[("ALL_PROXY", "socks5://x:1"), ("all_proxy", "http://y:2")]), t).map(|p| p.port), Some(2));
        assert_eq!(proxy_from_env(env(&[("HTTPS_PROXY", "http://a:1"), ("NO_PROXY", "localhost,.prompt2app.dev")]), t), None);
        assert_eq!(proxy_from_env(env(&[]), t), None);
        assert_eq!(proxy_from_env(env(&[("HTTPS_PROXY", "http://a:1")]), "127.0.0.1"), None, "本机地址不走代理");
    }

    #[test]
    fn bypass_rules() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(bypass("a.example.com", &l(&["*.example.com"])));
        assert!(bypass("example.com", &l(&["example.com"])));
        assert!(bypass("x.example.com", &l(&["example.com"])));
        assert!(!bypass("badexample.com", &l(&["example.com"])));
        assert!(bypass("intranet", &l(&["<local>"])));
        assert!(!bypass("desk.prompt2app.dev", &l(&["<local>", "192.168.*", "*.local"])));
        assert!(bypass("192.168.1.5", &l(&["192.168.*"])));
        assert!(bypass("anything", &l(&["*"])));
    }

    #[test]
    fn mac_scutil() {
        let on = "<dictionary> {\n  ExceptionsList : <array> {\n    0 : 127.0.0.1\n    1 : localhost\n    2 : *.local\n  }\n  HTTPEnable : 1\n  HTTPPort : 7890\n  HTTPProxy : 127.0.0.1\n  HTTPSEnable : 1\n  HTTPSPort : 7890\n  HTTPSProxy : 127.0.0.1\n  SOCKSEnable : 1\n}\n";
        assert_eq!(parse_scutil(on, "desk.prompt2app.dev"), Some(HostPort { host: "127.0.0.1".into(), port: 7890 }));
        assert_eq!(parse_scutil(on, "printer.local"), None);
        let off = on.replace("HTTPSEnable : 1", "HTTPSEnable : 0");
        assert_eq!(parse_scutil(&off, "desk.prompt2app.dev"), None);
        assert_eq!(parse_scutil("<dictionary> {\n  HTTPEnable : 0\n}\n", "x"), None);
    }

    #[test]
    fn windows_registry() {
        let on = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\r\n    ProxyEnable    REG_DWORD    0x1\r\n    ProxyServer    REG_SZ    127.0.0.1:7890\r\n    ProxyOverride    REG_SZ    localhost;127.*;192.168.*;<local>\r\n";
        assert_eq!(parse_win_reg(on, "desk.prompt2app.dev"), Some(HostPort { host: "127.0.0.1".into(), port: 7890 }));
        assert_eq!(parse_win_reg(on, "192.168.1.188"), None);
        assert_eq!(parse_win_reg(&on.replace("0x1", "0x0"), "desk.prompt2app.dev"), None);
        let multi = on.replace("127.0.0.1:7890", "http=10.0.0.1:80;https=10.0.0.2:443");
        assert_eq!(parse_win_reg(&multi, "desk.prompt2app.dev"), Some(HostPort { host: "10.0.0.2".into(), port: 443 }));
    }

    #[test]
    fn ipv4_first() {
        let a: Vec<SocketAddr> =
            ["[2001:db8::1]:443", "1.2.3.4:443", "[2001:db8::2]:443", "5.6.7.8:443"].iter().map(|s| s.parse().unwrap()).collect();
        let o = order_addrs(a);
        assert_eq!(
            o.iter().map(|x| x.to_string()).collect::<Vec<_>>(),
            ["1.2.3.4:443", "5.6.7.8:443", "[2001:db8::1]:443", "[2001:db8::2]:443"]
        );
    }

    #[test]
    fn route_alternates_on_failure() {
        let mut r = RoutePicker::default();
        assert_eq!(r.pick(false), Route::Direct);
        assert_eq!(r.pick(true), Route::Proxy, "有系统代理时先与 Electron 一样走代理");
        r.failed();
        assert_eq!(r.pick(true), Route::Direct, "代理失败下一次直连");
        r.ok(Route::Direct);
        assert_eq!(r.pick(true), Route::Direct, "直连通了就优先直连");
        r.failed();
        assert_eq!(r.pick(true), Route::Proxy);
        r.failed();
        assert_eq!(r.pick(true), Route::Direct);
    }

    #[tokio::test]
    async fn http_connect_tunnel() {
        // 本地假代理：校验 CONNECT 请求、回 200，然后把隧道里的数据原样回显
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.starts_with("CONNECT desk.prompt2app.dev:443 HTTP/1.1\r\n"), "{req}");
            s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\nhello").await.unwrap();
            let n = s.read(&mut buf).await.unwrap();
            s.write_all(&buf[..n]).await.unwrap();
        });
        let proxy = HostPort { host: "127.0.0.1".into(), port };
        let mut s = connect_via_proxy(&proxy, &HostPort { host: "desk.prompt2app.dev".into(), port: 443 }).await.unwrap();
        let mut got = [0u8; 5];
        s.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"hello", "响应头之后的数据留在隧道里");
        s.write_all(b"ping").await.unwrap();
        let mut echo = [0u8; 4];
        s.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"ping");

        // 代理拒绝
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
        });
        let e =
            connect_via_proxy(&HostPort { host: "127.0.0.1".into(), port }, &HostPort { host: "x".into(), port: 443 }).await.unwrap_err();
        assert!(e.to_string().contains("403"), "{e}");
    }
}
