use hbb_common::{libc, tcp::FramedStream, tokio::net::TcpSocket, ResultType, Stream};
use std::{
    ffi::CStr,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::AsRawFd,
    ptr,
};

struct Interfaces(*mut libc::ifaddrs);

impl Drop for Interfaces {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // The list is owned by this snapshot.
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

pub(crate) struct LanRoute {
    pub(crate) address: Ipv4Addr,
    index: libc::c_uint,
}

impl LanRoute {
    pub(crate) async fn connect(self, peer: SocketAddr) -> ResultType<Stream> {
        let socket = TcpSocket::new_v4()?;
        // The index identifies the on-link interface selected from getifaddrs.
        let status = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_BOUND_IF,
                (&self.index as *const libc::c_uint).cast(),
                std::mem::size_of_val(&self.index) as libc::socklen_t,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error().into());
        }
        socket.bind(SocketAddr::from((self.address, 0)))?;
        let stream = socket.connect(peer).await?;
        stream.set_nodelay(true)?;
        let local = stream.local_addr()?;
        Ok(Stream::Tcp(FramedStream::from(stream, local)))
    }
}

pub(crate) fn lan_route_from_tunnel(
    signaling: IpAddr,
    destination: Option<IpAddr>,
) -> Option<LanRoute> {
    let destination = match destination {
        Some(IpAddr::V4(ip)) => Some(ip),
        Some(IpAddr::V6(_)) => return None,
        None => None,
    };
    let mut interfaces = Interfaces(ptr::null_mut());
    if unsafe { libc::getifaddrs(&mut interfaces.0) } != 0 {
        return None;
    }
    let mut via_tunnel = false;
    let mut candidates = Vec::new();
    let mut current = interfaces.0;
    // All pointers are borrowed while the getifaddrs snapshot is alive.
    while let Some(entry) = unsafe { current.as_ref() } {
        current = entry.ifa_next;
        if entry.ifa_name.is_null() || entry.ifa_flags & libc::IFF_UP as u32 == 0 {
            continue;
        }
        let name = unsafe { CStr::from_ptr(entry.ifa_name) };
        let Some(ip) = (unsafe { read_ip(entry.ifa_addr) }) else {
            continue;
        };
        if name.to_bytes().starts_with(b"utun") && ip == signaling {
            via_tunnel = true;
        }
        if !name.to_bytes().starts_with(b"en")
            || entry.ifa_flags & libc::IFF_RUNNING as u32 == 0
            || entry.ifa_flags & libc::IFF_POINTOPOINT as u32 != 0
        {
            continue;
        }
        let (IpAddr::V4(address), Some(IpAddr::V4(mask))) =
            (ip, unsafe { read_ip(entry.ifa_netmask) })
        else {
            continue;
        };
        let mask = u32::from(mask);
        if address.is_unspecified() || address.is_link_local() || mask == 0 || mask == u32::MAX {
            continue;
        }
        if let Some(peer) = destination {
            if u32::from(peer) & mask != u32::from(address) & mask {
                continue;
            }
        }
        let index = unsafe { libc::if_nametoindex(entry.ifa_name) };
        if index != 0
            && !candidates
                .iter()
                .any(|route: &LanRoute| route.index == index)
        {
            candidates.push(LanRoute { address, index });
        }
    }
    if via_tunnel && candidates.len() == 1 {
        candidates.pop()
    } else {
        None
    }
}

unsafe fn read_ip(address: *const libc::sockaddr) -> Option<IpAddr> {
    let sa = address.as_ref()?;
    match (sa.sa_family as libc::c_int, sa.sa_len as usize) {
        (libc::AF_INET, len) if len >= std::mem::size_of::<libc::sockaddr_in>() => {
            let address = &*address.cast::<libc::sockaddr_in>();
            Some(Ipv4Addr::from(address.sin_addr.s_addr.to_ne_bytes()).into())
        }
        (libc::AF_INET6, len) if len >= std::mem::size_of::<libc::sockaddr_in6>() => {
            let address = &*address.cast::<libc::sockaddr_in6>();
            Some(Ipv6Addr::from(address.sin6_addr.s6_addr).into())
        }
        _ => None,
    }
}
