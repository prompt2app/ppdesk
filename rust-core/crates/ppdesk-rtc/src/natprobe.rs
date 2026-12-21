//! NAT 类型探测：同一个 UDP 套接字分别问两台不同 IP 的 STUN 服务器「我的公网地址是什么」。
//! 两次映射出的公网端口相同 = 锥形（可以打洞）；不同 = 对称型（基本打不通，只能走中转）。
//! 只用于日志和诊断（被控端把结果发给控制端，排查「为什么走了中转」），不影响连接本身。

use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 内置的公共 STUN（官方/自建服务器只配一个 STUN 时用来凑出第二个 IP）。后面是备用 IP：
/// 代理软件 fake-ip 模式会把域名解析成 198.18/15 假地址，绑物理网卡发不过去，这时用备用 IP（2026-12-12 实测都有响应）
pub(crate) const FALLBACK: [(&str, &str); 4] = [
    ("stun.miwifi.com:3478", "111.206.174.3:3478"),
    ("stun.chat.bilibili.com:3478", "106.12.251.193:3478"),
    ("stun.hitv.com:3478", "116.162.157.196:3478"),
    ("stun.cloudflare.com:3478", "162.159.207.0:3478"),
];
const CACHE_TTL: Duration = Duration::from_secs(180);
pub(crate) const MAGIC: u32 = 0x2112_A442;

/// 从 iceServers 里取 stun: / turn: 的主机（coturn 同时提供 STUN），再补上内置的
pub(crate) fn servers(ice: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in ice.as_array().into_iter().flatten() {
        let urls: Vec<&str> = match &s["urls"] {
            Value::String(u) => vec![u.as_str()],
            Value::Array(a) => a.iter().filter_map(|u| u.as_str()).collect(),
            _ => vec![],
        };
        for u in urls {
            let Some(rest) = u.strip_prefix("stun:").or_else(|| u.strip_prefix("turn:")) else { continue };
            let host = rest.split('?').next().unwrap_or("");
            let hp = if host.starts_with('[') || host.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
                host.to_string()
            } else {
                format!("{host}:3478")
            };
            if !host.is_empty() && !out.contains(&hp) {
                out.push(hp);
            }
        }
    }
    out.extend(FALLBACK.iter().map(|(h, _)| h.to_string()));
    out
}

fn request(tx: &[u8; 12]) -> [u8; 20] {
    let mut b = [0u8; 20];
    b[0..2].copy_from_slice(&1u16.to_be_bytes()); // Binding Request
    b[4..8].copy_from_slice(&MAGIC.to_be_bytes());
    b[8..20].copy_from_slice(tx);
    b
}

/// 解析 Binding 成功响应里的 XOR-MAPPED-ADDRESS（没有就用 MAPPED-ADDRESS），只认 IPv4
fn parse_mapped(b: &[u8], tx: &[u8; 12]) -> Option<SocketAddr> {
    if b.len() < 20 || b[0..2] != [0x01, 0x01] || b[4..8] != MAGIC.to_be_bytes() || &b[8..20] != tx {
        return None;
    }
    let len = (u16::from_be_bytes([b[2], b[3]]) as usize).min(b.len() - 20);
    let (mut i, mut plain) = (20, None);
    while i + 4 <= 20 + len {
        let t = u16::from_be_bytes([b[i], b[i + 1]]);
        let l = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        let v = b.get(i + 4..i + 4 + l)?;
        if l >= 8 && v[1] == 0x01 {
            let port = u16::from_be_bytes([v[2], v[3]]);
            let ip = [v[4], v[5], v[6], v[7]];
            if t == 0x0020 {
                let m = MAGIC.to_be_bytes();
                let ip = [ip[0] ^ m[0], ip[1] ^ m[1], ip[2] ^ m[2], ip[3] ^ m[3]];
                return Some(SocketAddr::from((ip, port ^ (MAGIC >> 16) as u16)));
            }
            if t == 0x0001 {
                plain = Some(SocketAddr::from((ip, port)));
            }
        }
        i += 4 + ((l + 3) & !3);
    }
    plain
}

pub(crate) fn ask(sock: &UdpSocket, server: SocketAddr) -> Option<SocketAddr> {
    let tx: [u8; 12] = std::array::from_fn(|i| (rand_u64() >> (i % 8 * 8)) as u8);
    let mut buf = [0u8; 512];
    for _ in 0..3 {
        sock.send_to(&request(&tx), server).ok()?;
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            match sock.recv_from(&mut buf) {
                Ok((n, from)) if from == server => {
                    if let Some(a) = parse_mapped(&buf[..n], &tx) {
                        return Some(a);
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
    None
}

pub(crate) fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    // RandomState 每次都是新的随机种子，够当 STUN 事务号
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(std::process::id() as u64);
    h.finish()
}

pub(crate) fn is_proxy(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v) if v.octets()[0] == 198 && (v.octets()[1] & 0xfe) == 18)
}

/// 本机网卡地址：可用的 IPv4（跳过回环、链路本地、代理 TUN 的 198.18/15）和是否有公网 IPv6
pub(crate) fn local_addrs() -> (Vec<IpAddr>, bool) {
    let list = rtc::shared::ifaces::ifaces().unwrap_or_default();
    let ips: Vec<IpAddr> = list.iter().filter_map(|i| i.addr.map(|a| a.ip())).collect();
    let v4 = ips.iter().copied().filter(|ip| ip.is_ipv4() && crate::ifbind::wants_binding(*ip) && !is_proxy(*ip)).collect();
    let v6 = ips.iter().any(|ip| matches!(ip, IpAddr::V6(v) if v.segments()[0] & 0xe000 == 0x2000));
    (v4, v6)
}

fn mask(a: SocketAddr) -> String {
    match a.ip() {
        IpAddr::V4(v) => {
            let o = v.octets();
            format!("{}.{}.{}.*:{}", o[0], o[1], o[2], a.port())
        }
        IpAddr::V6(_) => format!("[v6]:{}", a.port()),
    }
}

/// 根据两次映射结果判断类型
fn classify(local: Option<IpAddr>, a: Option<SocketAddr>, b: Option<SocketAddr>) -> (&'static str, &'static str) {
    match (a, b) {
        (None, None) => ("blocked", "UDP 不通（只能走 TCP 中转）"),
        (Some(x), _) | (_, Some(x)) if local == Some(x.ip()) && (a.is_none() || b.is_none() || a == b) => ("open", "公网 IP，无 NAT"),
        (Some(x), Some(y)) if x == y => ("cone", "锥形 NAT（可打洞）"),
        (Some(x), Some(y)) if x.ip() == y.ip() => ("symmetric", "对称型 NAT（端口会变，基本打不通）"),
        (Some(_), Some(_)) => ("symmetric", "多出口 NAT（公网 IP 会变，基本打不通）"),
        _ => ("unknown", "未知（只有一个 STUN 服务器有响应）"),
    }
}

/// 从一个本机地址出发问两台不同 IP 的 STUN 服务器
fn probe_from(local: IpAddr, targets: &[SocketAddr]) -> Option<Vec<SocketAddr>> {
    let sock = UdpSocket::bind(SocketAddr::new(local, 0)).ok()?;
    // 和 WebRTC 的套接字一样钉在这块网卡上，绕开代理软件的 TUN（否则测到的是代理节点）
    crate::ifbind::pin_to_interface(&sock);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let mut got = Vec::new();
    for &t in targets {
        if got.len() >= 2 {
            break;
        }
        if let Some(m) = ask(&sock, t) {
            got.push(m);
        } else if got.is_empty() && t == targets[targets.len().min(2) - 1] {
            break; // 前两台都没回：这块网卡多半不通外网，换下一块
        }
    }
    Some(got)
}

fn run(ice: &Value) -> Value {
    let (locals, ipv6) = local_addrs();
    // 目标服务器去重到不同 IP，否则测不出「换目的地址后端口变不变」
    let mut targets: Vec<SocketAddr> = Vec::new();
    for hp in servers(ice) {
        // fake-ip 假地址发不过去：内置服务器换备用 IP，其他跳过（iceServers 里的地址调用方已换成真实 IP）
        let backup = FALLBACK.iter().find(|(h, _)| *h == hp).and_then(|(_, ip)| ip.parse::<SocketAddr>().ok());
        let real = hp.to_socket_addrs().ok().and_then(|mut it| it.find(|a| a.is_ipv4() && !is_proxy(a.ip())));
        if let Some(a) = real.or(backup) {
            if !targets.iter().any(|t| t.ip() == a.ip()) {
                targets.push(a);
            }
        }
    }
    if targets.is_empty() {
        return json!({"kind": "unknown", "label": "未知（STUN 服务器域名解析失败）", "ipv6": ipv6});
    }
    let mut best: Option<(IpAddr, Vec<SocketAddr>)> = None;
    for &ip in locals.iter().take(4) {
        let Some(got) = probe_from(ip, &targets) else { continue };
        let n = got.len();
        if best.as_ref().is_none_or(|b| n > b.1.len()) {
            best = Some((ip, got));
        }
        if n >= 2 {
            break;
        }
    }
    let (local, got) = best.map_or((None, vec![]), |(ip, g)| (Some(ip), g));
    let (kind, label) = classify(local, got.first().copied(), got.get(1).copied());
    let mapped: Vec<String> = got.iter().map(|a| mask(*a)).collect();
    json!({"kind": kind, "label": label, "ipv6": ipv6, "mapped": mapped})
}

/// 一行中文摘要（写日志用）
pub fn summary(v: &Value) -> String {
    format!(
        "{}；映射 {}；IPv6 {}",
        v["label"].as_str().unwrap_or("未知"),
        v["mapped"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" / "))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "无".into()),
        if v["ipv6"] == true { "有公网地址" } else { "无" }
    )
}

/// 阻塞调用（最多约 3 秒，请放在 spawn_blocking 里）；3 分钟内重复调用直接用上次结果
pub fn probe(ice: &Value) -> Value {
    static CACHE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
    if let Some((t, v)) = CACHE.lock().ok().and_then(|c| c.clone()) {
        if t.elapsed() < CACHE_TTL {
            return v;
        }
    }
    let v = run(ice);
    if let Ok(mut c) = CACHE.lock() {
        *c = Some((Instant::now(), v.clone()));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_list_takes_ice_hosts_then_fallbacks() {
        let ice = json!([{"urls": "stun:a.example.com:3479"}, {"urls": ["turn:b.example.com?transport=udp", "turns:c.example.com:5349"]}]);
        let s = servers(&ice);
        assert_eq!(&s[..2], &["a.example.com:3479", "b.example.com:3478"]);
        assert_eq!(s.len(), 2 + FALLBACK.len());
    }

    #[test]
    fn parses_xor_mapped_address() {
        let tx = [7u8; 12];
        let (ip, port) = ([115u8, 171, 169, 172], 9578u16);
        let m = MAGIC.to_be_bytes();
        let mut b = vec![0x01, 0x01, 0, 12];
        b.extend(MAGIC.to_be_bytes());
        b.extend(tx);
        b.extend([0x00, 0x20, 0, 8, 0, 1]);
        b.extend((port ^ (MAGIC >> 16) as u16).to_be_bytes());
        b.extend([ip[0] ^ m[0], ip[1] ^ m[1], ip[2] ^ m[2], ip[3] ^ m[3]]);
        assert_eq!(parse_mapped(&b, &tx), Some(SocketAddr::from((ip, port))));
        assert_eq!(parse_mapped(&b, &[8u8; 12]), None, "事务号不符");
    }

    #[test]
    fn classifies() {
        let a: SocketAddr = "1.2.3.4:100".parse().unwrap();
        let b: SocketAddr = "1.2.3.4:200".parse().unwrap();
        let c: SocketAddr = "1.2.3.5:100".parse().unwrap();
        let lan = Some("192.168.1.2".parse().unwrap());
        assert_eq!(classify(lan, Some(a), Some(a)).0, "cone");
        assert_eq!(classify(lan, Some(a), Some(b)).0, "symmetric");
        assert_eq!(classify(lan, Some(a), Some(c)).0, "symmetric");
        assert_eq!(classify(lan, None, None).0, "blocked");
        assert_eq!(classify(lan, Some(a), None).0, "unknown");
        assert_eq!(classify(Some(a.ip()), Some(a), Some(a)).0, "open");
    }

    #[test]
    #[ignore = "需要联网"]
    fn live_probe() {
        let v = run(&json!([{"urls": "stun:124.156.182.38:3478"}]));
        println!("{}", summary(&v));
    }
}
