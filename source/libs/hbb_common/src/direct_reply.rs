//! Authentication of device replies received on a different signaling address.
use std::net::{IpAddr, SocketAddr};

pub const CHALLENGE_LEN: usize = 32;

pub fn signing_bytes(message: &[u8], challenge: &[u8]) -> Vec<u8> {
    let mut payload = b"geodomdesk/rendezvous-reply/v2\0".to_vec();
    payload.extend_from_slice(challenge);
    payload.extend_from_slice(message);
    payload
}

pub fn is_lan_endpoint(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip() {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
            || ip.segments()[0] & 0xff00 == 0xfd00,
            |ip| ip.is_private(),
        ),
    }
}
