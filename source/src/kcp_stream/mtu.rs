use hbb_common::{tokio::net::UdpSocket, ResultType};
use kcp_sys::packet_def::KcpPacketHeader;
use std::net::SocketAddr;

// ikcp_setmtu rejects values below 50 bytes.
const MIN_KCP_MTU: i32 = 50;

pub(super) fn kcp_payload_limit(socket: &UdpSocket) -> ResultType<Option<i32>> {
    let Ok(peer) = socket.peer_addr() else {
        return Ok(None);
    };
    let Some(mtu) = path_mtu(socket, peer) else {
        return Ok(None);
    };
    Ok(Some(payload_limit(mtu, peer)?))
}

fn payload_limit(path_mtu: i32, peer: SocketAddr) -> ResultType<i32> {
    let ip_header = if peer.ip().to_canonical().is_ipv4() {
        20
    } else {
        40
    };
    let udp_header = 8;
    let limit = path_mtu - ip_header - udp_header - std::mem::size_of::<KcpPacketHeader>() as i32;
    hbb_common::anyhow::ensure!(limit >= MIN_KCP_MTU, "Path MTU {path_mtu} is too small for KCP");
    Ok(limit)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn path_mtu(socket: &UdpSocket, peer: SocketAddr) -> Option<i32> {
    use hbb_common::libc;
    use std::os::fd::AsRawFd;

    let (level, name) = if peer.ip().to_canonical().is_ipv4() {
        (libc::IPPROTO_IP, libc::IP_MTU)
    } else {
        (libc::IPPROTO_IPV6, libc::IPV6_MTU)
    };
    let mut mtu = 0i32;
    let size = std::mem::size_of_val(&mtu) as libc::socklen_t;
    let mut len = size;
    let status = unsafe {
        libc::getsockopt(socket.as_raw_fd(), level, name, (&mut mtu as *mut i32).cast(), &mut len)
    };
    (status == 0 && len == size && mtu > 0).then_some(mtu)
}

#[cfg(windows)]
fn path_mtu(socket: &UdpSocket, peer: SocketAddr) -> Option<i32> {
    use std::os::windows::io::AsRawSocket;
    use winapi::{
        shared::ws2def::{IPPROTO_IP, IPPROTO_IPV6},
        um::winsock2::getsockopt,
    };

    // Winsock socket options from ws2ipdef.h, absent from winapi.
    const IP_MTU: i32 = 73;
    const IPV6_MTU: i32 = 72;

    let (level, name) = if peer.ip().to_canonical().is_ipv4() {
        (IPPROTO_IP, IP_MTU)
    } else {
        (IPPROTO_IPV6 as i32, IPV6_MTU)
    };
    let mut mtu = 0i32;
    let size = std::mem::size_of_val(&mtu) as i32;
    let mut len = size;
    let status = unsafe {
        getsockopt(socket.as_raw_socket() as _, level, name, (&mut mtu as *mut i32).cast(), &mut len)
    };
    (status == 0 && len == size && mtu > 0).then_some(mtu)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn path_mtu(socket: &UdpSocket, _peer: SocketAddr) -> Option<i32> {
    use hbb_common::libc;
    use std::os::fd::AsRawFd;

    // Darwin SIOCGIFMTU is _IOWR('i', 51, struct ifreq).
    const SIOCGIFMTU: libc::c_ulong =
        0xc000_0000 | ((std::mem::size_of::<libc::ifreq>() as libc::c_ulong) << 16)
            | ((b'i' as libc::c_ulong) << 8) | 51;

    let interface = crate::client::connection_diagnostics::socket_interface(
        socket.local_addr().ok()?,
        if_addrs::get_if_addrs().ok()?,
    )?;
    let name = std::ffi::CString::new(interface).ok()?;
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    let bytes = name.as_bytes_with_nul();
    let dst = request.ifr_name.get_mut(..bytes.len())?;
    for (byte, out) in bytes.iter().zip(dst) {
        *out = *byte as libc::c_char;
    }
    let status = unsafe { libc::ioctl(socket.as_raw_fd(), SIOCGIFMTU, &mut request) };
    if status != 0 {
        return None;
    }
    let mtu = unsafe { request.ifr_ifru.ifru_mtu };
    (mtu > 0).then_some(mtu)
}

#[cfg(not(any(target_os = "linux", target_os = "android", windows, target_os = "macos", target_os = "ios")))]
fn path_mtu(_socket: &UdpSocket, _peer: SocketAddr) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_budget_accounts_for_ip_udp_and_kcp_headers() {
        let v4 = "192.0.2.1:21116".parse().unwrap();
        let mapped = "[::ffff:192.0.2.1]:21116".parse().unwrap();
        let v6 = "[2001:db8::1]:21116".parse().unwrap();
        assert_eq!(payload_limit(1200, v4).unwrap(), 1158);
        assert_eq!(payload_limit(1200, mapped).unwrap(), 1158);
        assert_eq!(payload_limit(1280, v6).unwrap(), 1218);
        assert!(payload_limit(80, v4).is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "android", windows))]
    #[tokio::test]
    async fn connected_loopback_exposes_a_usable_mtu() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.connect(socket.local_addr().unwrap()).await.unwrap();
        assert!(kcp_payload_limit(&socket)
            .unwrap()
            .is_some_and(|mtu| mtu >= 1200));
    }
}
