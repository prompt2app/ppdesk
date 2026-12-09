//! 代理软件假 IP 时，把 iceServers 里 STUN / TURN 的域名换成真实 IP。
//!
//! Clash / Mihomo 等的 fake-ip 模式把域名解析成 198.18.0.0/15 的假地址，靠 TUN 网卡接管发往假地址的流量。
//! WebRTC 的 ICE 收集器是**绑定在物理网卡地址上**发 STUN 的（例如从 192.168.1.94 发出），
//! 发往假地址的包到不了代理，STUN 一直超时，拿不到公网地址（server-reflexive 候选），
//! 两台机器不在同一个局域网时就没法打洞直连，只能走中转（2026-12-09 实测：同一台 Mac 绑定网卡地址发到假 IP 超时、
//! 发到真实 IP 立刻有回应）。
//!
//! 做法：系统解析结果是假 IP 时，用加密 DNS（DoH，HTTPS 不会被代理的 DNS 劫持改掉）查真实 IPv4，
//! 把 `stun:` / `turn:` 地址里的域名换成它。`turns:` 不换（TLS 要按域名校验证书，且 webrtc-rs 本来就不用它）。
//! 查到的结果缓存起来，TURN 凭证续期时直接用缓存同步改写。

use serde_json::Value;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::time::Duration;

/// 加密 DNS（JSON 接口），按顺序试：阿里公共 DNS、Google 公共 DNS（证书都含 IP，可以直接按 IP 校验）
const DOH: [&str; 2] = ["https://223.5.5.5/resolve?type=1&name=", "https://8.8.8.8/resolve?type=1&name="];
const DOH_TIMEOUT: Duration = Duration::from_secs(4);

static CACHE: Mutex<Option<HashMap<String, Ipv4Addr>>> = Mutex::new(None);

/// 代理软件常用的假 IP 段 198.18.0.0/15（RFC 2544 基准测试保留段，公网上不会出现）
pub fn is_fake(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            o[0] == 198 && (o[1] == 18 || o[1] == 19)
        }
        IpAddr::V6(_) => false,
    }
}

/// `stun:host:port?x` / `turn:host` → host（IPv6 字面量或已是 IP 的返回 None）
pub fn url_host(url: &str) -> Option<&str> {
    let lower = url.to_ascii_lowercase();
    let rest = if lower.starts_with("stun:") || lower.starts_with("turn:") { &url[5..] } else { return None };
    if rest.starts_with('[') {
        return None;
    }
    let end = rest.find([':', '?']).unwrap_or(rest.len());
    let host = &rest[..end];
    if host.is_empty() || host.parse::<IpAddr>().is_ok() {
        return None;
    }
    Some(host)
}

/// 把一条 iceServers 里所有能换的 URL 按 `map` 改写；返回是否有改动
fn rewrite_with(list: &mut Value, map: &HashMap<String, Ipv4Addr>) -> bool {
    let mut changed = false;
    let mut fix = |u: &mut Value| {
        let Some(s) = u.as_str() else { return };
        let Some(host) = url_host(s) else { return };
        let Some(ip) = map.get(&host.to_ascii_lowercase()) else { return };
        let new = format!("{}{}{}", &s[..5], ip, &s[5 + host.len()..]);
        *u = Value::String(new);
        changed = true;
    };
    for server in list.as_array_mut().into_iter().flatten() {
        match server.get_mut("urls") {
            Some(Value::Array(a)) => a.iter_mut().for_each(&mut fix),
            Some(u @ Value::String(_)) => fix(u),
            _ => {}
        }
    }
    changed
}

/// 只用缓存改写（同步，收到 iceServers 时立刻做）
pub fn rewrite_cached(list: &mut Value) -> bool {
    let g = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    match g.as_ref() {
        Some(m) if !m.is_empty() => rewrite_with(list, m),
        _ => false,
    }
}

/// 解析 DoH JSON 回答里的第一个真实 IPv4
pub fn parse_doh(body: &[u8]) -> Option<Ipv4Addr> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v["Answer"]
        .as_array()?
        .iter()
        .filter(|a| a["type"].as_u64() == Some(1))
        .filter_map(|a| a["data"].as_str()?.parse::<Ipv4Addr>().ok())
        .find(|ip| !is_fake(IpAddr::V4(*ip)))
}

async fn doh_lookup(host: &str) -> Option<Ipv4Addr> {
    for base in DOH {
        match crate::http::get(&format!("{base}{host}"), 64 * 1024, DOH_TIMEOUT).await {
            Ok(body) => {
                if let Some(ip) = parse_doh(&body) {
                    return Some(ip);
                }
                log::warn!("[signaling] 加密 DNS 没有给出 {host} 的地址（{}）", base.split('/').nth(2).unwrap_or(""));
            }
            Err(e) => log::warn!("[signaling] 加密 DNS 查询 {host} 失败（{}）：{e}", base.split('/').nth(2).unwrap_or("")),
        }
    }
    None
}

/// 检查 iceServers 里的域名：系统解析成假 IP 的，用加密 DNS 查真实地址并改写。
/// 返回改写后的列表；没有假 IP（或查不到真实地址）时返回 None。
pub async fn rewrite(list: &Value) -> Option<Value> {
    let mut hosts: Vec<String> = vec![];
    for server in list.as_array().into_iter().flatten() {
        let urls: Vec<&str> = match server.get("urls") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
            Some(Value::String(s)) => vec![s.as_str()],
            _ => vec![],
        };
        for u in urls {
            if let Some(h) = url_host(u) {
                let h = h.to_ascii_lowercase();
                if !hosts.contains(&h) {
                    hosts.push(h);
                }
            }
        }
    }
    let mut found: HashMap<String, Ipv4Addr> = HashMap::new();
    for h in hosts {
        let addrs: Vec<IpAddr> = match tokio::net::lookup_host((h.as_str(), 3478)).await {
            Ok(it) => it.map(|a| a.ip()).collect(),
            Err(_) => continue,
        };
        if !addrs.iter().copied().any(is_fake) {
            continue;
        }
        if let Some(ip) = doh_lookup(&h).await {
            log::info!(
                "[signaling] {h} 被代理软件解析成假 IP（{}），STUN / TURN 改用真实地址 {ip}（否则拿不到公网地址、跨网络无法直连）",
                addrs[0]
            );
            found.insert(h, ip);
        }
    }
    if found.is_empty() {
        return None;
    }
    CACHE.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).extend(found.clone());
    let mut out = list.clone();
    rewrite_with(&mut out, &found).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fake_range() {
        assert!(is_fake("198.18.1.85".parse().unwrap()));
        assert!(is_fake("198.19.255.1".parse().unwrap()));
        assert!(!is_fake("198.20.0.1".parse().unwrap()));
        assert!(!is_fake("34.150.105.173".parse().unwrap()));
        assert!(!is_fake("::1".parse().unwrap()));
    }

    #[test]
    fn hosts_in_urls() {
        assert_eq!(url_host("stun:desk.prompt2app.dev:3478"), Some("desk.prompt2app.dev"));
        assert_eq!(url_host("turn:desk.prompt2app.dev:3478?transport=udp"), Some("desk.prompt2app.dev"));
        assert_eq!(url_host("turn:desk.prompt2app.dev"), Some("desk.prompt2app.dev"));
        assert_eq!(url_host("turns:desk.prompt2app.dev:443?transport=tcp"), None, "turns 要按域名校验证书，不换");
        assert_eq!(url_host("stun:1.2.3.4:3478"), None);
        assert_eq!(url_host("stun:[::1]:3478"), None);
    }

    #[test]
    fn rewrite_urls() {
        let mut list = json!([
            {"urls": "stun:desk.prompt2app.dev:3478"},
            {"urls": ["turn:desk.prompt2app.dev:3478?transport=udp", "turn:DESK.prompt2app.dev:3478?transport=tcp", "turns:desk.prompt2app.dev:443?transport=tcp"],
             "username": "u", "credential": "c"},
            {"urls": "stun:other.example:3478"}
        ]);
        let map = HashMap::from([("desk.prompt2app.dev".to_string(), "34.150.105.173".parse().unwrap())]);
        assert!(rewrite_with(&mut list, &map));
        assert_eq!(list[0]["urls"], "stun:34.150.105.173:3478");
        assert_eq!(list[1]["urls"][0], "turn:34.150.105.173:3478?transport=udp");
        assert_eq!(list[1]["urls"][1], "turn:34.150.105.173:3478?transport=tcp");
        assert_eq!(list[1]["urls"][2], "turns:desk.prompt2app.dev:443?transport=tcp");
        assert_eq!(list[1]["username"], "u");
        assert_eq!(list[2]["urls"], "stun:other.example:3478");
        let mut none = json!([{"urls": "stun:1.2.3.4:3478"}]);
        assert!(!rewrite_with(&mut none, &map));
    }

    #[test]
    fn doh_answer() {
        let body = br#"{"Status":0,"Answer":[{"name":"desk.prompt2app.dev.","type":5,"data":"x."},{"name":"x.","type":1,"TTL":60,"data":"34.150.105.173"}]}"#;
        assert_eq!(parse_doh(body), Some("34.150.105.173".parse().unwrap()));
        assert_eq!(parse_doh(br#"{"Status":0,"Answer":[{"type":1,"data":"198.18.0.5"}]}"#), None);
        assert_eq!(parse_doh(br#"{"Status":3}"#), None);
        assert_eq!(parse_doh(b"not json"), None);
    }
}
