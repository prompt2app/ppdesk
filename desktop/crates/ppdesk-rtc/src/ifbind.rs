//! 让 WebRTC 的 UDP 套接字「钉」在自己的物理网卡上，绕开代理软件的 TUN 虚拟网卡（不用用户改代理规则）。
//!
//! webrtc-rs 按网卡地址逐个建 UDP 套接字（例如绑 192.168.1.188:0），STUN、打洞、TURN 都走它们。
//! Clash / Mihomo 等开了 TUN（增强模式）时会接管默认路由，这些套接字发往公网的包被系统路由进 TUN，
//! 再被代理软件按规则转发——经代理节点出去时，STUN 探到的「公网地址」是代理服务器的（2026-12-09 win188 实测
//! 45.196.236.x，而不是办公室出口 111.197.232.x），打洞必然失败，只能走中转。
//!
//! 做法：webrtc-rs 建好套接字后交给 [`Runtime::wrap_udp_socket`] 包装，这里包一层 tokio 运行时，
//! 包装前按套接字绑定的地址找到所属网卡，设 `IP_BOUND_IF`（macOS）/ `IP_UNICAST_IF`（Windows）：
//! 之后从这个套接字发出的包一律走这块网卡，不再经系统路由表选到 TUN。代理软件自己也用同样的办法避免流量绕回自己。
//! 绑在通配地址、回环地址，或找不到所属网卡的套接字不动。
//!
//! Windows 上还要关掉 UDP 套接字的「连接重置」报告（[`sys::ignore_udp_resets`]）：UDP 发往不可达的地址
//! （对方 WSL / Hyper-V / Radmin 等虚拟网卡的地址、关掉的端口）时，系统收到 ICMP 后让这个套接字下一次收包报错
//! 10054 / 10052。webrtc-rs 把 10052（WSAENETRESET）当成致命错误直接关掉套接字，之后打洞、STUN、TURN
//! 全部「None tcp/udp socket, drop the packet」，同一局域网也连不上（2026-12-10 issue #2 客户日志）。

use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use webrtc::runtime::{AsyncInterval, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket, JoinHandle, Runtime, TokioRuntime};

/// 带网卡绑定的 tokio 运行时（被控端和原生控制端的 PeerConnection 共用一个）
pub fn runtime() -> Arc<dyn Runtime> {
    static RT: OnceLock<Arc<dyn Runtime>> = OnceLock::new();
    RT.get_or_init(|| Arc::new(IfBoundRuntime { inner: TokioRuntime })).clone()
}

/// 已包装的 IPv4 UDP 套接字（按本地端口登记，弱引用，PeerConnection 关掉后自然失效）。
/// 端口预测打洞要从 ICE 自己的套接字往外发包（见 [`crate::portpredict`]），只能在这里拿到它。
type UdpEntry = (u16, std::sync::Weak<dyn AsyncUdpSocket>);
static UDP_SOCKETS: std::sync::Mutex<Vec<UdpEntry>> = std::sync::Mutex::new(Vec::new());

fn register_udp(port: u16, sock: &Arc<dyn AsyncUdpSocket>) {
    let mut v = UDP_SOCKETS.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|(_, w)| w.strong_count() > 0);
    v.push((port, Arc::downgrade(sock)));
}

/// 按本地端口找 ICE 用的 IPv4 UDP 套接字（找不到或已关闭返回 None）
pub fn udp_socket_by_port(port: u16) -> Option<Arc<dyn AsyncUdpSocket>> {
    let v = UDP_SOCKETS.lock().unwrap_or_else(|e| e.into_inner());
    v.iter().rev().filter(|(p, _)| *p == port).find_map(|(_, w)| w.upgrade())
}

struct IfBoundRuntime {
    inner: TokioRuntime,
}

impl fmt::Debug for IfBoundRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IfBoundRuntime(tokio)")
    }
}

/// 套接字绑定的地址是否需要钉到网卡上（通配、回环、链路本地不处理）
pub fn wants_binding(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !(v.is_unspecified() || v.is_loopback() || v.is_link_local()),
        IpAddr::V6(v) => !(v.is_unspecified() || v.is_loopback() || (v.segments()[0] & 0xffc0) == 0xfe80),
    }
}

pub(crate) fn pin_to_interface(sock: &std::net::UdpSocket) {
    let Ok(local) = sock.local_addr() else { return };
    if !wants_binding(local.ip()) {
        return;
    }
    match sys::interface_index(local.ip()) {
        Some(idx) => match sys::bind_to_index(sock, local.ip(), idx) {
            Ok(()) => log::debug!("[rtc] UDP {local} 已固定走网卡 #{idx}（绕开代理 TUN）"),
            Err(e) => log::warn!("[rtc] UDP {local} 固定网卡 #{idx} 失败：{e}"),
        },
        None => log::debug!("[rtc] UDP {local} 找不到所属网卡，不固定"),
    }
}

impl Runtime for IfBoundRuntime {
    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> Box<dyn JoinHandle> {
        self.inner.spawn(future)
    }

    fn spawn_reactor(&self, reactor_pool_size: usize, future: Pin<Box<dyn Future<Output = ()> + Send>>) -> Box<dyn JoinHandle> {
        self.inner.spawn_reactor(reactor_pool_size, future)
    }

    fn wrap_udp_socket(&self, socket: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
        #[cfg(windows)]
        if let Err(e) = sys::ignore_udp_resets(&socket) {
            log::warn!("[rtc] UDP {:?} 关闭连接重置报告失败：{e}", socket.local_addr().ok());
        }
        pin_to_interface(&socket);
        let local = socket.local_addr().ok();
        let wrapped = self.inner.wrap_udp_socket(socket)?;
        if let Some(a) = local.filter(SocketAddr::is_ipv4) {
            register_udp(a.port(), &wrapped);
        }
        Ok(wrapped)
    }

    fn wrap_tcp_listener(&self, listener: std::net::TcpListener) -> io::Result<Arc<dyn AsyncTcpListener>> {
        self.inner.wrap_tcp_listener(listener)
    }

    fn connect_tcp<'a>(
        &'a self,
        remote_addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Arc<dyn AsyncTcpStream>>> + Send + 'a>> {
        self.inner.connect_tcp(remote_addr)
    }

    fn resolve_host<'a>(&'a self, host: &'a str) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        self.inner.resolve_host(host)
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.inner.sleep(duration)
    }

    fn interval(&self, period: Duration) -> Box<dyn AsyncInterval> {
        self.inner.interval(period)
    }

    fn block_on(&self, future: Pin<Box<dyn Future<Output = ()> + '_>>) {
        self.inner.block_on(future)
    }

    fn yield_now(&self) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        self.inner.yield_now()
    }

    fn name(&self) -> &'static str {
        "tokio+ifbind"
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::os::fd::AsRawFd;

    const IP_BOUND_IF: libc::c_int = 25;
    const IPV6_BOUND_IF: libc::c_int = 125;

    /// getifaddrs 找到持有这个地址的网卡 → if_nametoindex
    pub fn interface_index(ip: IpAddr) -> Option<u32> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: 成功时 head 指向链表，末尾 freeifaddrs 释放
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return None;
        }
        let mut found = None;
        let mut cur = head;
        while !cur.is_null() {
            // SAFETY: 链表节点在 freeifaddrs 之前有效
            let ifa = unsafe { &*cur };
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() {
                continue;
            }
            // SAFETY: ifa_addr 非空，按 sa_family 转成对应结构
            let addr = unsafe {
                match (*ifa.ifa_addr).sa_family as libc::c_int {
                    libc::AF_INET => {
                        let a = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                        Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr))))
                    }
                    libc::AF_INET6 => {
                        let a = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                        Some(IpAddr::V6(Ipv6Addr::from(a.sin6_addr.s6_addr)))
                    }
                    _ => None,
                }
            };
            if addr == Some(ip) {
                // SAFETY: ifa_name 是以 0 结尾的网卡名
                let idx = unsafe { libc::if_nametoindex(ifa.ifa_name) };
                if idx != 0 {
                    found = Some(idx);
                }
                break;
            }
        }
        // SAFETY: 释放 getifaddrs 分配的链表
        unsafe { libc::freeifaddrs(head) };
        found
    }

    pub fn bind_to_index(sock: &std::net::UdpSocket, ip: IpAddr, idx: u32) -> io::Result<()> {
        let (level, opt) = if ip.is_ipv4() { (libc::IPPROTO_IP, IP_BOUND_IF) } else { (libc::IPPROTO_IPV6, IPV6_BOUND_IF) };
        let v: libc::c_int = idx as libc::c_int;
        // SAFETY: 有效的套接字和 int 选项值
        let r = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                level,
                opt,
                &v as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::Networking::WinSock::{
        setsockopt, WSAGetLastError, WSAIoctl, AF_INET, AF_INET6, AF_UNSPEC, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, IP_UNICAST_IF,
        SIO_UDP_CONNRESET, SIO_UDP_NETRESET, SOCKADDR_IN, SOCKADDR_IN6, SOCKET,
    };

    /// 关掉 UDP 套接字的 ICMP 不可达 / TTL 超时报告（SIO_UDP_CONNRESET / SIO_UDP_NETRESET 设为 FALSE），
    /// 否则下一次收包会报 10054 / 10052，webrtc-rs 会把套接字关掉（见文件头）
    pub fn ignore_udp_resets(sock: &std::net::UdpSocket) -> io::Result<()> {
        let s = SOCKET(sock.as_raw_socket() as usize);
        for code in [SIO_UDP_CONNRESET, SIO_UDP_NETRESET] {
            let off: i32 = 0;
            let mut ret = 0u32;
            // SAFETY: 输入缓冲是 4 字节 BOOL，没有输出缓冲，同步调用
            let r = unsafe { WSAIoctl(s, code, Some(&off as *const i32 as *const _), 4, None, 0, &mut ret, None, None) };
            if r != 0 {
                // SAFETY: 读本线程最后的 WinSock 错误
                return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0));
            }
        }
        Ok(())
    }

    /// GetAdaptersAddresses 找到持有这个单播地址的网卡（IPv4 用 IfIndex，IPv6 用 Ipv6IfIndex）
    pub fn interface_index(ip: IpAddr) -> Option<u32> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut size: u32 = 16 * 1024;
        let mut buf: Vec<u64> = vec![];
        for _ in 0..3 {
            buf = vec![0u64; (size as usize).div_ceil(8)];
            // SAFETY: buf 至少 size 字节且按 8 字节对齐
            let r = unsafe {
                GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size)
            };
            if r == 0 {
                break;
            }
            if r != 111 {
                // 111 = ERROR_BUFFER_OVERFLOW：size 已更新，重试
                return None;
            }
        }
        let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !cur.is_null() {
            // SAFETY: 链表节点都在 buf 里
            let a = unsafe { &*cur };
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                // SAFETY: 同上
                let ua = unsafe { &*u };
                let sa = ua.Address.lpSockaddr;
                if !sa.is_null() {
                    // SAFETY: 按地址族转成对应结构
                    let addr = unsafe {
                        match (*sa).sa_family {
                            f if f == AF_INET => {
                                let s = &*(sa as *const SOCKADDR_IN);
                                Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(s.sin_addr.S_un.S_addr))))
                            }
                            f if f == AF_INET6 => {
                                let s = &*(sa as *const SOCKADDR_IN6);
                                Some(IpAddr::V6(Ipv6Addr::from(s.sin6_addr.u.Byte)))
                            }
                            _ => None,
                        }
                    };
                    if addr == Some(ip) {
                        // SAFETY: 联合体里 IfIndex 与 Anonymous 结构共用；读 IfIndex 字段
                        let idx = if ip.is_ipv4() { unsafe { a.Anonymous1.Anonymous.IfIndex } } else { a.Ipv6IfIndex };
                        return (idx != 0).then_some(idx);
                    }
                }
                u = ua.Next;
            }
            cur = a.Next;
        }
        None
    }

    pub fn bind_to_index(sock: &std::net::UdpSocket, ip: IpAddr, idx: u32) -> io::Result<()> {
        // IP_UNICAST_IF 的值是**网络字节序**的网卡序号；IPV6_UNICAST_IF 是主机字节序
        let (level, opt, v) =
            if ip.is_ipv4() { (IPPROTO_IP.0, IP_UNICAST_IF, idx.to_be()) } else { (IPPROTO_IPV6.0, IPV6_UNICAST_IF, idx) };
        let s = SOCKET(sock.as_raw_socket() as usize);
        // SAFETY: 有效的套接字和 4 字节选项值
        let r = unsafe { setsockopt(s, level, opt, Some(&v.to_ne_bytes())) };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0))
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod sys {
    use std::io;
    use std::net::IpAddr;

    pub fn interface_index(_ip: IpAddr) -> Option<u32> {
        None
    }

    pub fn bind_to_index(_sock: &std::net::UdpSocket, _ip: IpAddr, _idx: u32) -> io::Result<()> {
        Ok(())
    }
}

/// 本机能当候选的地址（去掉回环、链路本地、代理 TUN 的 198.18.0.0/15），排序后用于比较网络是否变了
pub fn local_ips() -> Option<Vec<std::net::IpAddr>> {
    let list = rtc::shared::ifaces::ifaces().ok()?;
    let mut ips: Vec<std::net::IpAddr> = list
        .into_iter()
        .filter_map(|i| i.addr.map(|a| a.ip()))
        .filter(|ip| wants_binding(*ip) && !is_fake_tun(ip))
        .collect();
    ips.sort();
    ips.dedup();
    Some(ips)
}

pub fn is_fake_tun(ip: &std::net::IpAddr) -> bool {
    matches!(ip, std::net::IpAddr::V4(v) if v.octets()[0] == 198 && (v.octets()[1] & 0xfe) == 18)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_addresses() {
        assert!(wants_binding("192.168.1.188".parse().unwrap()));
        assert!(wants_binding("198.18.0.1".parse().unwrap()));
        assert!(!wants_binding("0.0.0.0".parse().unwrap()));
        assert!(!wants_binding("127.0.0.1".parse().unwrap()));
        assert!(!wants_binding("169.254.3.4".parse().unwrap()));
        assert!(!wants_binding("fe80::1".parse().unwrap()));
        assert!(wants_binding("2408:8207::1".parse().unwrap()));
    }

    /// 本机任一非回环 IPv4 都能找到网卡并成功设置选项（CI 机器至少有一块网卡；找不到就跳过）
    #[test]
    fn bind_real_interface() {
        let Ok(probe) = std::net::UdpSocket::bind("0.0.0.0:0") else { return };
        // 连一下公网地址只为让系统选出本机出口地址，不发包
        if probe.connect("8.8.8.8:53").is_err() {
            return;
        }
        let Ok(local) = probe.local_addr() else { return };
        if !wants_binding(local.ip()) {
            return;
        }
        let sock = std::net::UdpSocket::bind(SocketAddr::new(local.ip(), 0)).unwrap();
        if let Some(idx) = sys::interface_index(local.ip()) {
            sys::bind_to_index(&sock, local.ip(), idx).unwrap();
        }
    }
}

#[cfg(all(test, windows))]
mod win_tests {
    use std::net::UdpSocket;
    use std::time::Duration;

    /// 往本机没人监听的端口发 UDP：系统收到 ICMP 端口不可达后，下一次收包默认报 10054；关掉后只是超时
    fn recv_after_unreachable(ignore: bool) -> std::io::Result<usize> {
        let closed = UdpSocket::bind("127.0.0.1:0")?;
        let dst = closed.local_addr()?;
        drop(closed);
        let s = UdpSocket::bind("127.0.0.1:0")?;
        if ignore {
            super::sys::ignore_udp_resets(&s)?;
        }
        s.set_read_timeout(Some(Duration::from_millis(300)))?;
        s.send_to(b"x", dst)?;
        std::thread::sleep(Duration::from_millis(100));
        let mut b = [0u8; 16];
        s.recv_from(&mut b).map(|r| r.0)
    }

    #[test]
    fn unreachable_reports_reset_by_default() {
        let e = recv_after_unreachable(false).expect_err("应报错");
        assert_eq!(e.raw_os_error(), Some(10054), "{e}");
    }

    #[test]
    fn ignore_udp_resets_turns_it_into_timeout() {
        let e = recv_after_unreachable(true).expect_err("没有数据，应超时");
        assert!(matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut), "{e}");
    }
}
