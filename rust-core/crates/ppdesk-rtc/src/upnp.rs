//! UPnP 端口映射（被控端用）：让路由器把一个外部 UDP 端口固定转发到 ICE 的 IPv4 套接字，
//! 再把「外网 IP:外部端口」作为 srflx 候选发给控制端。
//!
//! 场景：控制端在对称 NAT 后（每个目的地址换一个出口端口），被控端是端口限制锥形 NAT。
//! 被控端 NAT 只放行自己先发过包的 IP:端口，而控制端的出口端口猜不到，所以打不通。
//! 有了端口映射，发到外部端口的包不论来源都会被转发进来，控制端直接连这个地址即可。
//!
//! 路由器没开 UPnP、多层 NAT（映射出来的外网 IP 是内网地址）时放弃，不影响原有流程。

use igd_next::aio::tokio::{search_gateway, Tokio};
use igd_next::aio::Gateway;
use igd_next::{PortMappingProtocol, SearchOptions};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;

/// 映射租期（秒）；会话期间每隔一半时间续一次
pub const LEASE_SECS: u32 = 3600;
const DESC: &str = "PPDesk";

/// 已建立的映射（结束时调用 [`Mapping::remove`]）
#[derive(Clone)]
pub struct Mapping {
    gateway: Gateway<Tokio>,
    /// 内网地址（本机 IP : ICE 端口）
    pub local: SocketAddrV4,
    /// 外网地址（路由器 WAN IP : 外部端口）
    pub external: SocketAddrV4,
}

/// 外网 IP 是否真是公网（多层 NAT 时路由器 WAN 口拿到的是内网 / 运营商级 NAT 地址，映射了也没用）
fn is_public(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64/10 运营商级 NAT
        || (o[0] == 198 && (o[1] & 0xfe) == 18)) // 198.18/15（Clash 等 TUN 用）
}

/// 本机去往网关时用的 IPv4 地址（只做路由查询，不发包）
fn local_ip_towards(gw: SocketAddr) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(gw).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// 发现网关并把 ICE 套接字映射出去：`port_of(本机通往网关的 IP)` 给出该网卡上 ICE 套接字的本地端口。
/// 外部端口优先用相同端口，冲突再让路由器挑。
pub async fn map_udp(port_of: impl Fn(Ipv4Addr) -> Option<u16>) -> Result<Mapping, String> {
    let opts = {
        let mut o = SearchOptions::default();
        o.timeout = Some(Duration::from_secs(3));
        o.single_search_timeout = Some(Duration::from_secs(2));
        o
    };
    let gateway = search_gateway(opts).await.map_err(|e| format!("没找到支持 UPnP 的路由器（{e}）"))?;
    let ext_ip = match gateway.get_external_ip().await.map_err(|e| format!("路由器 {} 不给外网 IP（{e}）", gateway.addr))? {
        IpAddr::V4(ip) => ip,
        IpAddr::V6(ip) => return Err(format!("路由器外网地址是 IPv6 {ip}")),
    };
    if !is_public(ext_ip) {
        return Err(format!("路由器 {} 的外网 IP {ext_ip} 不是公网地址（多层 NAT），映射无效", gateway.addr));
    }
    let lan = local_ip_towards(gateway.addr).ok_or_else(|| format!("找不到通往路由器 {} 的本机地址", gateway.addr))?;
    let port = port_of(lan).ok_or_else(|| format!("本机地址 {lan} 上没有 ICE 套接字"))?;
    let local = SocketAddrV4::new(lan, port);
    let ext_port = match gateway.add_port(PortMappingProtocol::UDP, port, local.into(), LEASE_SECS, DESC).await {
        Ok(()) => port,
        Err(e1) => {
            log::info!("[upnp] 同端口 {port} 映射失败（{e1}），改让路由器分配");
            gateway
                .add_any_port(PortMappingProtocol::UDP, local.into(), LEASE_SECS, DESC)
                .await
                .map_err(|e| format!("路由器 {} 拒绝映射（{e}）", gateway.addr))?
        }
    };
    Ok(Mapping { gateway, local, external: SocketAddrV4::new(ext_ip, ext_port) })
}

impl Mapping {
    /// 续租（同参数重新添加）
    pub async fn renew(&self) -> Result<(), String> {
        self.gateway
            .add_port(PortMappingProtocol::UDP, self.external.port(), self.local.into(), LEASE_SECS, DESC)
            .await
            .map_err(|e| e.to_string())
    }

    /// 删除映射（最多等 2 秒）
    pub async fn remove(&self) {
        let r =
            tokio::time::timeout(Duration::from_secs(2), self.gateway.remove_port(PortMappingProtocol::UDP, self.external.port())).await;
        match r {
            Ok(Ok(())) => log::info!("[upnp] 已删除映射 {} → {}", self.external, self.local),
            Ok(Err(e)) => log::info!("[upnp] 删除映射 {} 失败：{e}", self.external),
            Err(_) => log::info!("[upnp] 删除映射 {} 超时", self.external),
        }
    }

    /// 作为 srflx 候选的字符串（raddr/rport 填内网地址，和 webrtc 自己收集的 srflx 一样）
    pub fn candidate(&self) -> String {
        candidate_line(self.external, self.local)
    }
}

fn candidate_line(external: SocketAddrV4, local: SocketAddrV4) -> String {
    // 优先级按 srflx 的类型偏好 100、本地偏好 65535、组件 1 计算
    let priority: u32 = (100 << 24) | (65535 << 8) | 255;
    format!(
        "candidate:upnp{} 1 udp {priority} {} {} typ srflx raddr {} rport {}",
        external.port(),
        external.ip(),
        external.port(),
        local.ip(),
        local.port()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 公网判断() {
        assert!(is_public("120.227.44.10".parse().unwrap()));
        assert!(!is_public("192.168.1.1".parse().unwrap()));
        assert!(!is_public("10.0.0.1".parse().unwrap()));
        assert!(!is_public("100.72.3.4".parse().unwrap()));
        assert!(!is_public("198.18.0.1".parse().unwrap()));
        assert!(is_public("100.128.0.1".parse().unwrap()));
    }

    #[test]
    fn 候选格式() {
        let c = candidate_line("1.2.3.4:50000".parse::<SocketAddrV4>().unwrap(), "192.168.1.5:50000".parse::<SocketAddrV4>().unwrap());
        assert_eq!(c, "candidate:upnp50000 1 udp 1694498815 1.2.3.4 50000 typ srflx raddr 192.168.1.5 rport 50000");
    }
}
