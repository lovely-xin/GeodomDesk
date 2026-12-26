use super::Interface;
use hbb_common::{config::Config, tokio::time::Instant, Stream};
use std::{
    net::{IpAddr, SocketAddr},
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(target_os = "linux")]
mod linux_route;

#[derive(Clone, Copy, Debug)]
pub(super) enum RelayReason {
    Forced,
    ApplicationProxy,
    WebSocketMode,
    PeerRequested,
    NoDirectCandidate,
    DirectTransportFailed,
    DirectWindowElapsed,
    DirectSignalTimedOut,
    HandshakeFailed,
    IceRelay,
}

impl RelayReason {
    pub(super) fn for_peer(self, interface: &impl Interface) -> Self {
        if !interface.is_force_relay() {
            self
        } else if !interface.is_policy_relay() {
            Self::WebSocketMode
        } else if Config::is_proxy() {
            Self::ApplicationProxy
        } else {
            Self::Forced
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Forced => "Relay requested by settings",
            Self::ApplicationProxy => "Relay required by application proxy",
            Self::WebSocketMode => "Relay required by WebSocket mode",
            Self::PeerRequested => "Peer or rendezvous requested relay",
            Self::NoDirectCandidate => "No usable direct endpoint",
            Self::DirectTransportFailed => "Direct connection failed",
            Self::DirectWindowElapsed => "Direct connection exceeded its wait time",
            Self::DirectSignalTimedOut => "Direct signaling did not receive a response",
            Self::HandshakeFailed => "Direct handshake failed",
            Self::IceRelay => "ICE selected a relayed route",
        }
    }
}

pub struct ConnectionDiagnostics {
    pub transport: &'static str,
    pub direct: bool,
    pub egress_interface: Option<String>,
    pub relay_reason: Option<&'static str>,
}

impl ConnectionDiagnostics {
    pub(super) async fn from_stream(
        stream: &Stream,
        stream_type: &'static str,
        direct: bool,
        relay_reason: Option<RelayReason>,
    ) -> Self {
        // A proxy hides its egress. On Linux a UDP socket bound to a host
        // candidate can send via a *different* interface (VPN, policy routes).
        let egress_interface = if Config::is_proxy() {
            None
        } else {
            let by_address = |addr: SocketAddr| {
                if addr.ip().is_unspecified() {
                    return None;
                }
                socket_interface(addr, if_addrs::get_if_addrs().ok()?)
            };
            match stream {
                #[cfg(target_os = "linux")]
                Stream::WebRTC(stream) => stream
                    .selected_host_endpoints()
                    .await
                    .and_then(|(src, dst)| linux_route::udp_interface(src, dst?)),
                #[cfg(not(target_os = "linux"))]
                Stream::WebRTC(stream) => {
                    stream.selected_local_host_addr().await.and_then(by_address)
                }
                _ => by_address(stream.local_addr()),
            }
        };

        Self {
            transport: match (stream, stream_type) {
                (Stream::WebRTC(_), _) => stream_type,
                (Stream::WebSocket(_), _) => "WebSocket",
                (_, "LAN") => "LAN/TCP",
                (_, "UDP") => "UDP/KCP",
                (_, "IPv6") => "UDP/KCP (IPv6)",
                _ => "TCP",
            },
            direct,
            egress_interface,
            relay_reason: relay_reason.map(RelayReason::message),
        }
    }
}

pub(crate) fn socket_interface(
    addr: SocketAddr,
    interfaces: impl IntoIterator<Item = if_addrs::Interface>,
) -> Option<String> {
    let scope = match addr {
        SocketAddr::V6(addr) => addr.scope_id(),
        SocketAddr::V4(_) => 0,
    };
    let ip = match addr.ip() {
        IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4),
        ip => ip,
    };
    let mut matching = interfaces
        .into_iter()
        .filter(|interface| (scope == 0 || interface.index == Some(scope)) && interface.ip() == ip);
    let interface = matching.next()?;
    if interface.name.is_empty() || matching.next().is_some() {
        return None;
    }
    Some(interface.name)
}

pub(super) struct FirstFrameTimer {
    start: Instant,
    completed: AtomicBool,
}

impl FirstFrameTimer {
    pub(super) fn new() -> Self {
        Self {
            start: Instant::now(),
            completed: AtomicBool::new(false),
        }
    }

    pub(super) fn complete(&self) -> Option<u128> {
        (!self.completed.swap(true, Ordering::Relaxed)).then(|| self.start.elapsed().as_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::tokio;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn records_first_frame_once_per_attempt() {
        let attempt = FirstFrameTimer::new();
        tokio::time::advance(Duration::from_millis(123)).await;
        assert_eq!(attempt.complete(), Some(123));
        assert_eq!(attempt.complete(), None);

        let reconnect = FirstFrameTimer::new();
        tokio::time::advance(Duration::from_millis(45)).await;
        assert_eq!(reconnect.complete(), Some(45));
    }
}
