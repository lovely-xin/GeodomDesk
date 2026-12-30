//! A VPN or policy route can send through a device that does not own
//! the source address. Look up the selected flow once at connection time.
use hbb_common::{libc, Stream};
use std::{
    fs::File,
    io::{Read, Write},
    net::{IpAddr, SocketAddr},
    os::fd::FromRawFd,
};

// Linux UAPI: nlmsghdr followed by rtmsg, then aligned rtattr records.
const HEADER: usize = 16 + 12;
const SEQ: u32 = 1;
const RTA_IP_PROTO: u16 = 27;
const RTA_SPORT: u16 = 28;
const RTA_DPORT: u16 = 29;

pub(super) async fn egress_interface(
    stream: &Stream,
    kcp_peer: Option<SocketAddr>,
) -> Option<String> {
    let (src, dst) = match stream {
        Stream::WebRTC(ice) => {
            let (src, dst) = ice.selected_host_endpoints().await?;
            return interface(src, dst?, libc::IPPROTO_UDP);
        }
        Stream::Tcp(tcp) => {
            if let Some(dst) = kcp_peer {
                return interface(tcp.local_addr(), dst, libc::IPPROTO_UDP);
            }
            tcp.tcp_endpoints()?
        }
        Stream::WebSocket(ws) => ws.tcp_endpoints()?,
        Stream::Detached(..) => return None,
    };
    interface(src, dst, libc::IPPROTO_TCP)
}

fn query(src: SocketAddr, dst: SocketAddr, protocol: i32) -> Option<Vec<u8>> {
    fn attr(buf: &mut Vec<u8>, kind: u16, data: &[u8]) {
        buf.extend_from_slice(&((data.len() + 4) as u16).to_ne_bytes());
        buf.extend_from_slice(&kind.to_ne_bytes());
        buf.extend_from_slice(data);
        buf.resize((buf.len() + 3) & !3, 0);
    }
    let a = src.ip().to_canonical();
    let b = dst.ip().to_canonical();
    if a.is_unspecified() || b.is_unspecified() || src.port() == 0 || dst.port() == 0 {
        return None;
    }
    let mut buf = vec![0; HEADER];
    buf[4..6].copy_from_slice(&libc::RTM_GETROUTE.to_ne_bytes());
    buf[6..8].copy_from_slice(&(libc::NLM_F_REQUEST as u16).to_ne_bytes());
    buf[8..12].copy_from_slice(&SEQ.to_ne_bytes());
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            buf[16..19].copy_from_slice(&[libc::AF_INET as u8, 32, 32]);
            attr(&mut buf, libc::RTA_SRC, &a.octets());
            attr(&mut buf, libc::RTA_DST, &b.octets());
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            if a.segments()[0] & 0xffc0 == 0xfe80 || b.segments()[0] & 0xffc0 == 0xfe80 {
                let SocketAddr::V6(peer) = dst else {
                    return None;
                };
                if peer.scope_id() == 0 {
                    return None;
                }
                attr(&mut buf, libc::RTA_OIF, &peer.scope_id().to_ne_bytes());
            }
            buf[16..19].copy_from_slice(&[libc::AF_INET6 as u8, 128, 128]);
            attr(&mut buf, libc::RTA_SRC, &a.octets());
            attr(&mut buf, libc::RTA_DST, &b.octets());
        }
        _ => return None,
    }
    attr(&mut buf, RTA_IP_PROTO, &[protocol as u8]);
    attr(&mut buf, RTA_SPORT, &src.port().to_be_bytes());
    attr(&mut buf, RTA_DPORT, &dst.port().to_be_bytes());
    let length = buf.len() as u32;
    buf[..4].copy_from_slice(&length.to_ne_bytes());
    Some(buf)
}

fn output_index(reply: &[u8]) -> Option<u32> {
    let size = u32::from_ne_bytes(reply.get(..4)?.try_into().ok()?) as usize;
    let mut attrs = reply.get(HEADER..size)?;
    if reply[4..6] != libc::RTM_NEWROUTE.to_ne_bytes() || reply[8..12] != SEQ.to_ne_bytes() {
        return None;
    }
    while attrs.len() >= 4 {
        let n = u16::from_ne_bytes([attrs[0], attrs[1]]) as usize;
        let value = attrs.get(4..n)?;
        if attrs[2..4] == libc::RTA_OIF.to_ne_bytes() {
            let index = u32::from_ne_bytes(value.try_into().ok()?);
            return (index != 0).then_some(index);
        }
        attrs = attrs.get(((n + 3) & !3)..)?;
    }
    None
}

fn interface(src: SocketAddr, dst: SocketAddr, protocol: i32) -> Option<String> {
    let msg = query(src, dst, protocol)?;
    // SAFETY: no pointer arguments. A successful descriptor is uniquely
    // transferred to File and closed even on short writes or a missing reply.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut socket = unsafe { File::from_raw_fd(fd) };
    if socket.write(&msg).ok()? != msg.len() {
        return None;
    }
    // Single route lookups normally complete in the send syscall. Never
    // delay signaling for diagnostics if a reply is not immediately available.
    let mut reply = [0u8; 4096];
    let n = socket.read(&mut reply).ok()?;
    let index = output_index(&reply[..n])?;
    if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find(|iface| iface.index == Some(index) && !iface.name.is_empty())
        .map(|iface| iface.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_route_lengths_sequence_and_index() {
        let mut msg = vec![0u8; HEADER + 8];
        msg[..4].copy_from_slice(&((HEADER + 8) as u32).to_ne_bytes());
        msg[4..6].copy_from_slice(&libc::RTM_NEWROUTE.to_ne_bytes());
        msg[8..12].copy_from_slice(&SEQ.to_ne_bytes());
        msg[HEADER..HEADER + 2].copy_from_slice(&8u16.to_ne_bytes());
        msg[HEADER + 2..HEADER + 4].copy_from_slice(&libc::RTA_OIF.to_ne_bytes());
        msg[HEADER + 4..].copy_from_slice(&3u32.to_ne_bytes());
        assert_eq!(output_index(&msg), Some(3));
        for n in 0..msg.len() {
            assert_eq!(output_index(&msg[..n]), None);
        }
        msg[8] ^= 1;
        assert_eq!(output_index(&msg), None);
        msg[8] ^= 1;
        for n in [0u16, 3, 4, 7, 9, u16::MAX] {
            msg[HEADER..HEADER + 2].copy_from_slice(&n.to_ne_bytes());
            assert_eq!(output_index(&msg), None);
        }
    }

    #[test]
    fn matches_linux_loopback_and_rejects_ambiguous_scope() {
        let local = "127.0.0.1:64210".parse().unwrap();
        let peer = "127.0.0.1:63456".parse().unwrap();
        for protocol in [libc::IPPROTO_UDP, libc::IPPROTO_TCP] {
            assert_eq!(interface(local, peer, protocol).as_deref(), Some("lo"));
            let mapped = "[::ffff:127.0.0.1]:64210".parse().unwrap();
            assert_eq!(query(local, peer, protocol), query(mapped, peer, protocol));
        }
        let scoped = "[fe80::1]:63456".parse().unwrap();
        assert!(query(local, scoped, libc::IPPROTO_TCP).is_none());
        assert!(query(scoped, scoped, libc::IPPROTO_UDP).is_none());
        let peer = "[fe80::2%3]:63456".parse().unwrap();
        let mut route = query(scoped, peer, libc::IPPROTO_TCP).unwrap();
        // Requests and replies use the same route attributes.
        route[4..6].copy_from_slice(&libc::RTM_NEWROUTE.to_ne_bytes());
        assert_eq!(output_index(&route), Some(3));
    }
}
