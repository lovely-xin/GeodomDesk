#[cfg(feature = "webrtc")]
use crate::webrtc::{self, is_webrtc_endpoint};
use crate::{
    config::{Config, NetworkType},
    tcp::FramedStream,
    udp::FramedSocket,
    websocket::{self, check_ws, is_ws_endpoint},
    ResultType, Stream,
};
use anyhow::Context;
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
};
use tokio::net::{ToSocketAddrs, UdpSocket};
use tokio_socks::{IntoTargetAddr, TargetAddr};

#[inline]
pub fn check_port<T: std::string::ToString>(host: T, port: i32) -> String {
    let host = host.to_string();
    if crate::is_ipv6_str(&host) {
        if host.starts_with('[') {
            return host;
        }
        return format!("[{host}]:{port}");
    }
    if !host.contains(':') {
        return format!("{host}:{port}");
    }
    host
}

#[inline]
pub fn increase_port<T: std::string::ToString>(host: T, offset: i32) -> String {
    let host = host.to_string();
    if crate::is_ipv6_str(&host) {
        if host.starts_with('[') {
            let tmp: Vec<&str> = host.split("]:").collect();
            if tmp.len() == 2 {
                let port: i32 = tmp[1].parse().unwrap_or(0);
                if port > 0 {
                    return format!("{}]:{}", tmp[0], port + offset);
                }
            }
        }
    } else if host.contains(':') {
        let tmp: Vec<&str> = host.split(':').collect();
        if tmp.len() == 2 {
            let port: i32 = tmp[1].parse().unwrap_or(0);
            if port > 0 {
                return format!("{}:{}", tmp[0], port + offset);
            }
        }
    }
    host
}

pub fn split_host_port<T: std::string::ToString>(host: T) -> Option<(String, i32)> {
    let host = host.to_string();
    if crate::is_ipv6_str(&host) {
        if host.starts_with('[') {
            let tmp: Vec<&str> = host.split("]:").collect();
            if tmp.len() == 2 {
                let port: i32 = tmp[1].parse().unwrap_or(0);
                if port > 0 {
                    return Some((format!("{}]", tmp[0]), port));
                }
            }
        }
    } else if host.contains(':') {
        let tmp: Vec<&str> = host.split(':').collect();
        if tmp.len() == 2 {
            let port: i32 = tmp[1].parse().unwrap_or(0);
            if port > 0 {
                return Some((tmp[0].to_string(), port));
            }
        }
    }
    None
}

pub fn test_if_valid_server(host: &str, test_with_proxy: bool) -> String {
    let host = check_port(host, 0);
    use std::net::ToSocketAddrs;

    if test_with_proxy && NetworkType::ProxySocks == Config::get_network_type() {
        test_if_valid_server_for_proxy_(&host)
    } else {
        match host.to_socket_addrs() {
            Err(err) => err.to_string(),
            Ok(_) => "".to_owned(),
        }
    }
}

#[inline]
pub fn test_if_valid_server_for_proxy_(host: &str) -> String {
    // `&host.into_target_addr()` is defined in `tokio-socs`, but is a common pattern for testing,
    // it can be used for both `socks` and `http` proxy.
    match &host.into_target_addr() {
        Err(err) => err.to_string(),
        Ok(_) => "".to_owned(),
    }
}

pub trait IsResolvedSocketAddr {
    fn resolve(&self) -> Option<&SocketAddr>;
}

impl IsResolvedSocketAddr for SocketAddr {
    fn resolve(&self) -> Option<&SocketAddr> {
        Some(self)
    }
}

impl IsResolvedSocketAddr for String {
    fn resolve(&self) -> Option<&SocketAddr> {
        None
    }
}

impl IsResolvedSocketAddr for &str {
    fn resolve(&self) -> Option<&SocketAddr> {
        None
    }
}

// This function checks if the target is a websocket endpoint and connects accordingly.
#[inline]
pub async fn connect_tcp<
    't,
    T: IntoTargetAddr<'t> + ToSocketAddrs + IsResolvedSocketAddr + std::fmt::Display,
>(
    target: T,
    ms_timeout: u64,
) -> ResultType<crate::Stream> {
    #[cfg(feature = "webrtc")]
    if is_webrtc_endpoint(&target.to_string()) {
        return Ok(Stream::WebRTC(
            webrtc::WebRTCStream::new(&target.to_string(), false, ms_timeout).await?,
        ));
    }
    let target_str = check_ws(&target.to_string());
    if is_ws_endpoint(&target_str) {
        return Ok(Stream::WebSocket(
            websocket::WsFramedStream::new(target_str, None, ms_timeout).await?,
        ));
    }
    connect_tcp_local(target, None, ms_timeout).await
}

// This function connects directly to the target without checking for websocket endpoints.
pub async fn connect_tcp_local<
    't,
    T: IntoTargetAddr<'t> + ToSocketAddrs + IsResolvedSocketAddr + std::fmt::Display,
>(
    target: T,
    local: Option<SocketAddr>,
    ms_timeout: u64,
) -> ResultType<Stream> {
    if let Some(conf) = Config::get_socks() {
        return Ok(Stream::Tcp(
            FramedStream::connect(target, local, &conf, ms_timeout).await?,
        ));
    }

    if let Some(target_addr) = target.resolve() {
        if let (Some(local_addr @ SocketAddr::V6(_)), SocketAddr::V4(target_addr)) =
            (local, target_addr)
        {
            return crate::timeout(ms_timeout, async {
                let destinations = nat64_destinations(*target_addr).await?;
                use crate::futures::future::{select_ok, FutureExt};
                let attempts = destinations.into_iter().map(|address| {
                    FramedStream::new(address, Some(local_addr), ms_timeout).boxed()
                });
                Ok(Stream::Tcp(select_ok(attempts).await?.0))
            }).await?;
        }
    }

    Ok(Stream::Tcp(
        FramedStream::new(target, local, ms_timeout).await?,
    ))
}

#[inline]
pub fn is_ipv4(target: &TargetAddr<'_>) -> bool {
    match target {
        TargetAddr::Ip(addr) => addr.is_ipv4(),
        _ => true,
    }
}

const NAT64_PREFIX_BYTES: [usize; 6] = [12, 8, 7, 6, 5, 4];
const NAT64_DISCOVERY_IPV4: [Ipv4Addr; 2] = [
    Ipv4Addr::new(192, 0, 0, 170),
    Ipv4Addr::new(192, 0, 0, 171),
];

fn embed_nat64_ipv4(prefix: Ipv6Addr, prefix_len: usize, addr: Ipv4Addr) -> Ipv6Addr {
    let mut encoded = prefix.octets();
    encoded[prefix_len..].fill(0);
    let mut offset = prefix_len;
    for octet in addr.octets() {
        // Prefixes up to /64 reserve byte 8 (the u octet).
        if offset == 8 {
            offset += 1;
        }
        encoded[offset] = octet;
        offset += 1;
    }
    Ipv6Addr::from(encoded)
}

fn nat64_destination(answer: Ipv6Addr, target: SocketAddrV4) -> Option<SocketAddr> {
    if answer.to_ipv4_mapped().is_some() {
        return None;
    }
    let prefix_len = NAT64_PREFIX_BYTES.iter().copied().find(|len| {
        NAT64_DISCOVERY_IPV4
            .iter()
            .any(|probe| embed_nat64_ipv4(answer, *len, *probe) == answer)
    })?;
    Some(SocketAddr::new(
        embed_nat64_ipv4(answer, prefix_len, *target.ip()).into(),
        target.port(),
    ))
}

const DNS64_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(120);
const DNS64_NEGATIVE_TTL: std::time::Duration = std::time::Duration::from_secs(15);

static DNS64_PREFIX_CACHE: std::sync::OnceLock<
    std::sync::Mutex<Option<(std::time::Instant, Vec<std::net::Ipv6Addr>)>>,
> = std::sync::OnceLock::new();

async fn cached_dns64_answers() -> ResultType<Vec<std::net::Ipv6Addr>> {
    let cache = DNS64_PREFIX_CACHE.get_or_init(|| std::sync::Mutex::new(None));
    {
        let guard = cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((cached_at, addrs)) = guard.as_ref() {
            let ttl = if addrs.is_empty() {
                DNS64_NEGATIVE_TTL
            } else {
                DNS64_CACHE_TTL
            };
            if cached_at.elapsed() < ttl {
                return Ok(addrs.clone());
            }
        }
    }
    // Do not negative-cache transient DNS timeouts/errors; only cache completed responses,
    // and keep only answers matching a valid RFC 7050 NAT64 prefix so unrelated AAAA
    // records cannot promote an empty prefix set into the 120s positive cache.
    let probe = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 0);
    let answers = crate::timeout(1_000, tokio::net::lookup_host(("ipv4only.arpa.", 0))).await??;
    let v6_addrs: Vec<std::net::Ipv6Addr> = answers
        .filter_map(|addr| match addr {
            SocketAddr::V6(v6) if nat64_destination(*v6.ip(), probe).is_some() => Some(*v6.ip()),
            _ => None,
        })
        .collect();
    {
        let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some((std::time::Instant::now(), v6_addrs.clone()));
    }
    Ok(v6_addrs)
}

async fn nat64_destinations(target: SocketAddrV4) -> ResultType<Vec<SocketAddr>> {
    // Discover the local resolver's DNS64 prefixes without resolving the peer through a
    // third-party domain (RFC 7050). Try every distinct destination for multi-prefix networks.
    let answers = cached_dns64_answers().await?;
    let mut destinations = Vec::new();
    for answer in answers {
        if let Some(address) = nat64_destination(answer, target) {
            if !destinations.contains(&address) {
                destinations.push(address);
            }
        }
    }
    anyhow::ensure!(!destinations.is_empty(), "No DNS64 prefix advertised by the system resolver");
    Ok(destinations)
}

pub async fn connect_tcp_with_nat64(
    target: String,
    signaling_ipv4: bool,
    ms_timeout: u64,
) -> ResultType<Stream> {
    use crate::futures::future::{select_ok, FutureExt};
    if signaling_ipv4 || Config::is_proxy() {
        return connect_tcp(target, ms_timeout).await;
    }
    let Ok(v4) = target.parse::<SocketAddrV4>() else {
        return connect_tcp(target, ms_timeout).await;
    };
    let translated = async move {
        let addresses = nat64_destinations(v4).await?;
        select_ok(addresses.into_iter().map(|address| connect_tcp(address, ms_timeout).boxed()))
            .await
            .map(|result| result.0)
    };
    crate::timeout(ms_timeout, select_ok(vec![
        connect_tcp(target, ms_timeout).boxed(),
        translated.boxed(),
    ]))
    .await?
    .map(|result| result.0)
}

async fn resolve_target(target: &str) -> ResultType<SocketAddr> {
    crate::timeout(1000, tokio::net::lookup_host(target))
        .await??
        .next()
        .context(format!("Failed to look up host for {target}"))
}

/// Open a UDP socket using DNS address preference. Registration validates the resulting path.
#[inline]
pub async fn new_direct_udp_for(target: &str) -> ResultType<(Arc<UdpSocket>, SocketAddr)> {
    let peer_addr = resolve_target(target).await?;
    let local_addr = Config::get_any_listen_addr(peer_addr.is_ipv4());
    let socket = UdpSocket::bind(local_addr).await?;
    Ok((Arc::new(socket), peer_addr))
}

/// Prefer IPv4 for the controller's native mapping probe. The IPv6 peer path is negotiated
/// separately. A mapping response is required before the controller advertises this port.
async fn resolve_target_v4_first(target: &str) -> ResultType<SocketAddr> {
    let mut fallback = None;
    for addr in tokio::net::lookup_host(target).await? {
        if addr.is_ipv4() {
            return Ok(addr);
        }
        if fallback.is_none() {
            fallback = Some(addr);
        }
    }
    fallback.context(format!("Failed to look up host for {target}"))
}

#[inline]
pub async fn new_direct_udp_for_unverified(
    target: &str,
) -> ResultType<(Arc<UdpSocket>, SocketAddr)> {
    let peer_addr = super::timeout(1000, resolve_target_v4_first(target)).await??;
    let local_addr = Config::get_any_listen_addr(peer_addr.is_ipv4());
    let socket = UdpSocket::bind(local_addr).await?;
    Ok((Arc::new(socket), peer_addr))
}

#[inline]
pub async fn new_udp_for(
    target: &str,
    ms_timeout: u64,
) -> ResultType<(FramedSocket, TargetAddr<'static>)> {
    let (ipv4, target) = if NetworkType::Direct == Config::get_network_type() {
        let addr = resolve_target(target).await?;
        (addr.is_ipv4(), addr.into_target_addr()?)
    } else {
        (true, target.into_target_addr()?)
    };
    Ok((
        new_udp(Config::get_any_listen_addr(ipv4), ms_timeout).await?,
        target.to_owned(),
    ))
}

async fn new_udp<T: ToSocketAddrs>(local: T, ms_timeout: u64) -> ResultType<FramedSocket> {
    match Config::get_socks() {
        None => Ok(FramedSocket::new(local).await?),
        Some(conf) => {
            let socket = FramedSocket::new_proxy(
                conf.proxy.as_str(),
                local,
                conf.username.as_str(),
                conf.password.as_str(),
                ms_timeout,
            )
            .await?;
            Ok(socket)
        }
    }
}

pub async fn rebind_udp_for(
    target: &str,
) -> ResultType<Option<(FramedSocket, TargetAddr<'static>)>> {
    if Config::get_network_type() != NetworkType::Direct {
        return Ok(None);
    }
    let addr = resolve_target(target).await?;
    let v4 = addr.is_ipv4();
    Ok(Some((
        FramedSocket::new(Config::get_any_listen_addr(v4)).await?,
        addr.into_target_addr()?.to_owned(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_nat64_prefix_discovery_and_embedding() {
        let peer = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 19), 21117);
        let cases = [
            ("2001:db8:c000:aa::",       "[2001:db8:cb00:7113::]:21117"),
            ("2001:db8:abc0:0:aa::",     "[2001:db8:abcb:71:13::]:21117"),
            ("2001:db8:abcd:c000:0:aa00::", "[2001:db8:abcd:cb00:71:1300::]:21117"),
            ("2001:db8:abcd:12c0:0:aa::", "[2001:db8:abcd:12cb:0:7113::]:21117"),
            ("2001:db8:abcd:1234:c0:0:aa00:0", "[2001:db8:abcd:1234:cb:71:1300:0]:21117"),
            ("64:ff9b::c000:ab",         "[64:ff9b::cb00:7113]:21117"),
        ];
        for (answer, want) in cases {
            assert_eq!(
                nat64_destination(answer.parse().unwrap(), peer),
                Some(want.parse().unwrap()),
                "{answer}"
            );
        }
        assert!(nat64_destination("::ffff:192.0.0.170".parse().unwrap(), peer).is_none());
        assert!(nat64_destination("2001:db8::1".parse().unwrap(), peer).is_none());
    }

    #[test]
    fn test_test_if_valid_server() {
        assert!(!test_if_valid_server("a", false).is_empty());
        // on Linux, "1" is resolved to "0.0.0.1"
        assert!(test_if_valid_server("1.1.1.1", false).is_empty());
        assert!(test_if_valid_server("1.1.1.1:1", false).is_empty());
        assert!(test_if_valid_server("microsoft.com", false).is_empty());
        assert!(test_if_valid_server("microsoft.com:1", false).is_empty());

        // with proxy
        // `:0` indicates `let host = check_port(host, 0);` is called.
        assert!(test_if_valid_server_for_proxy_("a:0").is_empty());
        assert!(test_if_valid_server_for_proxy_("1.1.1.1:0").is_empty());
        assert!(test_if_valid_server_for_proxy_("1.1.1.1:1").is_empty());
        assert!(test_if_valid_server_for_proxy_("abc.com:0").is_empty());
        assert!(test_if_valid_server_for_proxy_("abcd.com:1").is_empty());
    }

    #[test]
    fn test_check_port() {
        assert_eq!(check_port("[1:2]:12", 32), "[1:2]:12");
        assert_eq!(check_port("1:2", 32), "[1:2]:32");
        assert_eq!(check_port("z1:2", 32), "z1:2");
        assert_eq!(check_port("1.1.1.1", 32), "1.1.1.1:32");
        assert_eq!(check_port("1.1.1.1:32", 32), "1.1.1.1:32");
        assert_eq!(check_port("test.com:32", 0), "test.com:32");
        assert_eq!(increase_port("[1:2]:12", 1), "[1:2]:13");
        assert_eq!(increase_port("1.2.2.4:12", 1), "1.2.2.4:13");
        assert_eq!(increase_port("1.2.2.4", 1), "1.2.2.4");
        assert_eq!(increase_port("test.com", 1), "test.com");
        assert_eq!(increase_port("test.com:13", 4), "test.com:17");
        assert_eq!(increase_port("1:13", 4), "1:13");
        assert_eq!(increase_port("22:1:13", 4), "22:1:13");
        assert_eq!(increase_port("z1:2", 1), "z1:3");
    }
}
