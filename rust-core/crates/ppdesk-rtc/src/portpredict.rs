//! 端口预测打洞（对称型 / 多出口 NAT 兜底，只在没有直连时用）。
//!
//! 场景：控制端在运营商级对称 NAT 后（每换一个目的地址就分配一个新端口，端口号基本递增，
//! 而且按目的 IP 选不同的公网出口），被控端是锥形 NAT。正常 ICE 下控制端发出的检查包
//! 会被被控端 NAT 当成陌生来源丢掉（被控端从没往这个新端口发过包）。
//!
//! 做法：
//! 1. 控制端用临时套接字问几台不同 IP 的 STUN，得到每个公网出口「现在」分到的 (IP, 端口)
//!    —— [`probe_exits`]；通过信令发给被控端（`{"kind":"punch","targets":[...]}`）。
//! 2. 被控端从 ICE 自己的 IPv4 套接字，向「每个出口 IP × 端口附近一段」各发一个 STUN Binding Indication
//!    —— [`spray`]。这样被控端 NAT 就为这些地址开了口子，控制端的检查包能进来，
//!    被控端建立 prflx 候选并回触发检查，ICE 自己完成后面的连通。
//!
//! Binding Indication 不需要回应，对方（或对方 NAT）收到就丢，不会产生额外流量。

use crate::natprobe::{ask, is_proxy, local_addrs, rand_u64, servers, FALLBACK, MAGIC};
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::Duration;
use webrtc::runtime::AsyncUdpSocket;

/// 每轮最多接受的出口数（信令里来的，防止被放大）
pub const MAX_TARGETS: usize = 4;
/// 每个出口往下 / 往上猜多少个端口（ICE 套接字的映射比探测早建立，所以往下猜得多）
pub const BELOW: u16 = 150;
pub const ABOVE: u16 = 50;

/// STUN Binding Indication（20 字节头、无属性）
fn indication() -> [u8; 20] {
    let mut b = [0u8; 20];
    b[0..2].copy_from_slice(&0x0011u16.to_be_bytes());
    b[4..8].copy_from_slice(&MAGIC.to_be_bytes());
    let r = (rand_u64(), rand_u64());
    b[8..16].copy_from_slice(&r.0.to_be_bytes());
    b[16..20].copy_from_slice(&(r.1 as u32).to_be_bytes());
    b
}

/// 端口范围 [port-below, port+above]，夹在 1..=65535 内
fn port_range(port: u16, below: u16, above: u16) -> std::ops::RangeInclusive<u16> {
    port.saturating_sub(below).max(1)..=port.saturating_add(above)
}

/// 要问的 STUN：iceServers 里第一个（自家 TURN），加两台内置的（不同运营商，尽量落到不同出口）
fn exit_servers(ice: &Value) -> Vec<SocketAddr> {
    let mut hosts: Vec<String> = servers(ice).into_iter().take(1).collect();
    hosts.extend(["stun.miwifi.com:3478", "stun.hitv.com:3478"].map(String::from));
    let mut out: Vec<SocketAddr> = Vec::new();
    for hp in hosts {
        let backup = FALLBACK.iter().find(|(h, _)| *h == hp).and_then(|(_, ip)| ip.parse::<SocketAddr>().ok());
        let real = hp.to_socket_addrs().ok().and_then(|mut it| it.find(|a| a.is_ipv4() && !is_proxy(a.ip())));
        if let Some(a) = real.or(backup) {
            if !out.iter().any(|t| t.ip() == a.ip()) {
                out.push(a);
            }
        }
    }
    out
}

/// 阻塞调用（约 1 秒内，请放在 spawn_blocking 里）：各公网出口当前的 (IP, 端口)，按 IP 去重
pub fn probe_exits(ice: &Value) -> Vec<SocketAddrV4> {
    let local = local_addrs().0.into_iter().next().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let handles: Vec<_> = exit_servers(ice)
        .into_iter()
        .map(|server| {
            std::thread::spawn(move || {
                // 每台服务器一个新套接字：对称 NAT 下每个新映射都从计数器取号，正好是「现在」的端口
                let sock = UdpSocket::bind(SocketAddr::new(local, 0)).ok()?;
                crate::ifbind::pin_to_interface(&sock);
                let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
                match ask(&sock, server)? {
                    SocketAddr::V4(a) => Some(a),
                    SocketAddr::V6(_) => None,
                }
            })
        })
        .collect();
    let mut out: Vec<SocketAddrV4> = Vec::new();
    for h in handles {
        if let Ok(Some(a)) = h.join() {
            match out.iter_mut().find(|x| x.ip() == a.ip()) {
                Some(x) if a.port() > x.port() => *x = a,
                Some(_) => {}
                None => out.push(a),
            }
        }
    }
    out
}

/// 信令里的 targets → 地址（只要公网 IPv4，最多 [`MAX_TARGETS`] 个）
pub fn parse_targets(v: &Value) -> Vec<SocketAddrV4> {
    let mut out: Vec<SocketAddrV4> = Vec::new();
    for t in v.as_array().into_iter().flatten() {
        let ip = t["ip"].as_str().and_then(|s| s.parse::<Ipv4Addr>().ok());
        let port = t["port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0);
        if let (Some(ip), Some(port)) = (ip, port) {
            let o = ip.octets();
            let public = !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast())
                && !(o[0] == 100 && (o[1] & 0xc0) == 64); // 100.64/10 运营商内网
            if public && !out.iter().any(|x| x.ip() == &ip) {
                out.push(SocketAddrV4::new(ip, port));
            }
        }
        if out.len() >= MAX_TARGETS {
            break;
        }
    }
    out
}

/// 从 ICE 的套接字向每个出口的端口范围各发一个 Binding Indication，返回发出的包数
pub async fn spray(sock: Arc<dyn AsyncUdpSocket>, targets: Vec<SocketAddrV4>, below: u16, above: u16) -> usize {
    let mut sent = 0usize;
    for t in targets {
        for (i, port) in port_range(t.port(), below, above).enumerate() {
            if sock.send_to(&indication(), SocketAddr::V4(SocketAddrV4::new(*t.ip(), port))).await.is_ok() {
                sent += 1;
            }
            // 别一口气塞满发送缓冲（也别让路由器觉得是洪水）
            if i % 50 == 49 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn range_is_clamped() {
        assert_eq!(port_range(1000, 150, 50), 850..=1050);
        assert_eq!(port_range(100, 150, 50), 1..=150);
        assert_eq!(port_range(65500, 150, 50), 65350..=65535);
    }

    #[test]
    fn indication_format() {
        let b = indication();
        assert_eq!(&b[0..4], &[0x00, 0x11, 0, 0]);
        assert_eq!(&b[4..8], &MAGIC.to_be_bytes());
    }

    #[test]
    fn targets_filtered() {
        let v = json!([
            {"ip": "115.171.169.172", "port": 9578},
            {"ip": "115.171.169.172", "port": 9600},
            {"ip": "192.168.1.2", "port": 1},
            {"ip": "100.64.1.1", "port": 1},
            {"ip": "1.2.3.4", "port": 0},
            {"ip": "::1", "port": 5},
            {"ip": "115.171.167.81", "port": 70000},
            {"ip": "115.171.167.81", "port": 3000},
        ]);
        let t = parse_targets(&v);
        assert_eq!(t, vec!["115.171.169.172:9578".parse::<SocketAddrV4>().unwrap(), "115.171.167.81:3000".parse().unwrap()]);
    }
}
