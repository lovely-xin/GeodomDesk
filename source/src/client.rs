#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::clipboard_listener::{self, ClipboardEvent};
use async_trait::async_trait;
use bytes::Bytes;
#[cfg(not(target_os = "linux"))]
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, Host, StreamConfig,
};
use magnum_opus::{Channels::*, Decoder as AudioDecoder};
#[cfg(not(target_os = "linux"))]
use ringbuf::{ring_buffer::RbBase, Rb};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::SocketAddr,
    ops::Deref,
    str::FromStr,
    sync::{mpsc, Arc, Mutex, RwLock},
};
use uuid::Uuid;

use crate::{
    check_port,
    common::input::{MOUSE_BUTTON_LEFT, MOUSE_BUTTON_RIGHT, MOUSE_TYPE_DOWN, MOUSE_TYPE_UP},
    create_symmetric_key_msg, decode_id_pk, decode_id_pk_dtls, dtls_fingerprint_bound, get_rs_pk,
    is_keyboard_mode_supported,
    kcp_stream::KcpStream,
    secure_tcp_required,
    ui_interface::{get_builtin_option, resolve_avatar_url, use_texture_render},
    ui_session_interface::{InvokeUiSession, Session},
};
#[cfg(feature = "unix-file-copy-paste")]
use crate::{clipboard::check_clipboard_files, clipboard_file::unix_file_clip};
pub use file_trait::FileManager;
#[cfg(not(feature = "flutter"))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use hbb_common::tokio::sync::mpsc::UnboundedSender;
use hbb_common::{
    allow_err,
    anyhow::{anyhow, Context, Error},
    bail,
    config::{
        self, use_ws, Config, LocalConfig, PeerConfig, PeerInfoSerde, Resolution,
        CONNECT_TIMEOUT, READ_TIMEOUT, RELAY_PORT, RENDEZVOUS_PORT, RENDEZVOUS_SERVERS,
    },
    futures::future::{select_ok, FutureExt},
    get_version_number, log,
    protobuf::{Message as _, MessageField},
    rand,
    rendezvous_proto::*,
    sha2::{Digest, Sha256},
    socket_client::{connect_tcp, connect_tcp_local, connect_tcp_with_nat64, new_direct_udp_for_unverified},
    sodiumoxide::{base64, crypto::sign},
    timeout,
    tokio::{
        self,
        net::UdpSocket,
        sync::{
            mpsc::{unbounded_channel, UnboundedReceiver},
            oneshot,
        },
        time::{interval, Duration, Instant},
    },
    webrtc::WebRTCStream,
    AddrMangle, ResultType, Stream,
};
use base::{
    config::keys,
    fs::JobType,
    message_proto::{option_message::BoolOption, *},
};
pub use helper::*;
use scrap::{
    codec::Decoder,
    record::{Recorder, RecorderContext},
    CodecFormat, ImageFormat, ImageRgb, ImageTexture,
};

#[cfg(target_os = "android")]
use crate::clipboard::CLIPBOARD_INTERVAL;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::{check_clipboard, ClipboardSide};
#[cfg(not(feature = "flutter"))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::ui_session_interface::SessionPermissionConfig;

pub use super::lang::*;

mod login_method;
mod audio_queue;

pub(crate) mod adaptive_video;
#[cfg(not(target_os = "linux"))]
mod audio_playback;
#[cfg(target_os = "windows")]
mod audio_playback_recovery;
#[cfg(all(test, not(target_os = "linux")))]
#[path = "client/tests/audio_state_tests.rs"]
mod audio_state_tests;
pub mod file_trait;
pub mod helper;
pub mod connection_diagnostics;
pub mod io_loop;
mod ui_input;
pub mod screenshot;
mod video_queue;
pub(crate) mod voice_call;

use self::video_queue::{VideoData, VideoQueue};

pub const MILLI1: Duration = Duration::from_millis(1);
pub const SEC30: Duration = Duration::from_secs(30);
// Empirical restart reconnect grace window.
const RESTART_REMOTE_DEVICE_GRACE: Duration = Duration::from_secs(5 * 60);
pub const VIDEO_QUEUE_SIZE: usize = 120;
const MAX_DECODE_FAIL_COUNTER: usize = 3;

pub const LOGIN_MSG_PASSWORD_EMPTY: &str = "Empty Password";
pub const LOGIN_MSG_PASSWORD_WRONG: &str = "Wrong Password";
pub const LOGIN_MSG_2FA_WRONG: &str = "Wrong 2FA Code";
pub const REQUIRE_2FA: &'static str = "2FA Required";
pub const LOGIN_MSG_NO_PASSWORD_ACCESS: &str = "No Password Access";
pub const LOGIN_MSG_OFFLINE: &str = "Offline";
// Older clients use "failed" in a CloseReason to stop automatic reconnects.
pub(crate) const FILE_TRANSFER_SERVICE_FAILED: &str =
    "File transfer service failed. Reconnect to try again.";
pub const LOGIN_SCREEN_WAYLAND: &str = "Wayland login screen is not supported";
#[cfg(target_os = "linux")]
pub const SCRAP_UBUNTU_HIGHER_REQUIRED: &str = "ubuntu-21-04-required";
#[cfg(target_os = "linux")]
pub const SCRAP_OTHER_VERSION_OR_X11_REQUIRED: &str =
    "wayland-requires-higher-linux-version";
#[cfg(target_os = "linux")]
pub const SCRAP_XDP_PORTAL_UNAVAILABLE: &str =
    "xdp-portal-unavailable";
pub const SCRAP_X11_REQUIRED: &str = "x11 expected";
pub const SCRAP_X11_REF_URL: &str = "https://github.com/lovely-xin/GeodomDesk/blob/main/USER_GUIDE.md#ubuntu";

#[cfg(not(target_os = "linux"))]
pub const AUDIO_BUFFER_MS: usize = 3000;

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) struct ClientClipboardContext;

#[cfg(not(feature = "flutter"))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) struct ClientClipboardContext {
    pub cfg: SessionPermissionConfig,
    pub tx: UnboundedSender<Data>,
    #[cfg(feature = "unix-file-copy-paste")]
    pub is_file_supported: bool,
}

/// Client of the remote desktop.
pub struct Client;

#[cfg(not(target_os = "ios"))]
struct ClipboardState {
    #[cfg(feature = "flutter")]
    is_text_required: bool,
    #[cfg(all(feature = "flutter", feature = "unix-file-copy-paste"))]
    is_file_required: bool,
    running: bool,
    generation: u64,
}

#[cfg(not(target_os = "linux"))]
lazy_static::lazy_static! {
    static ref AUDIO_HOST: Host = cpal::default_host();
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
lazy_static::lazy_static! {
    static ref ENIGO: Arc<Mutex<enigo::Enigo>> = Arc::new(Mutex::new(enigo::Enigo::new()));
}

#[cfg(not(target_os = "ios"))]
lazy_static::lazy_static! {
    static ref CLIPBOARD_STATE: Mutex<ClipboardState> = Mutex::new(ClipboardState::new());
}

const PUBLIC_SERVER: &str = "public";
const STALE_ACCOUNT: &str =
    "Could not start this session. Close the previous window and try again.";

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn get_key_state(key: enigo::Key) -> bool {
    use enigo::KeyboardControllable;
    #[cfg(target_os = "macos")]
    if key == enigo::Key::NumLock {
        return true;
    }
    ENIGO.lock().unwrap().get_key_state(key)
}

/// Closes an unadopted WebRTC offerer's pc on drop. Without an answer it stays in ICE `New`
/// forever, so its state handler never fires to self-remove it from `SESSIONS`; this covers the
/// early returns and cancelled races that would leak it. `into_inner` disarms on adoption.
struct OffererGuard(Option<WebRTCStream>);

impl OffererGuard {
    fn new(stream: WebRTCStream) -> Self {
        Self(Some(stream))
    }

    fn stream(&self) -> Option<&WebRTCStream> {
        self.0.as_ref()
    }

    fn into_inner(mut self) -> Option<WebRTCStream> {
        self.0.take()
    }
}

impl Drop for OffererGuard {
    fn drop(&mut self) {
        if let Some(stream) = self.0.take() {
            stream.close_detached();
        }
    }
}

mod relay;
mod transport_race;
use connection_diagnostics::RelayReason;
#[cfg(test)]
use transport_race::race_transports_prefer_direct;

// A peer decides how many ICE candidates it sends, and the rendezvous route that carries them is
// reachable without a prior punch, so these sites would otherwise let someone else set how much
// this machine writes to its log file. One line a minute each, carrying the suppressed count.
use hbb_common::log_throttle::LogThrottle;
const ICE_LOG_INTERVAL: Duration = Duration::from_secs(60);
static REJECTED_ICE_LOG: LogThrottle = LogThrottle::new(ICE_LOG_INTERVAL);
static UDP_UAT_ERR_LOG: LogThrottle = LogThrottle::new(ICE_LOG_INTERVAL);
static UNEXPECTED_ICE_LOG: LogThrottle = LogThrottle::new(ICE_LOG_INTERVAL);
static PENDING_ICE_FULL_LOG: LogThrottle = LogThrottle::new(ICE_LOG_INTERVAL);

fn request_allows_tcp_punch(webrtc_sdp_offer: &str) -> bool {
    // WebRTC trickle ICE retains the rendezvous socket as its signaling bridge. Only a request
    // without an offer may close that socket and reuse its local address for TCP punching.
    webrtc_sdp_offer.is_empty()
}

fn lan_candidate_on_local_subnet(address: SocketAddr) -> bool {
    use if_addrs::IfAddr;
    let ip = hbb_common::try_into_v4(address).ip();
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return false;
    };
    !interfaces.iter().any(|interface| interface.ip() == ip)
        && interfaces.iter().any(|interface| match (ip, &interface.addr) {
            (std::net::IpAddr::V4(ip), IfAddr::V4(local)) => {
                let mask = u32::from(local.netmask);
                mask != 0 && u32::from(ip) & mask == u32::from(local.ip) & mask
            }
            (std::net::IpAddr::V6(ip), IfAddr::V6(local)) => {
                let mask = u128::from(local.netmask);
                mask != 0 && u128::from(ip) & mask == u128::from(local.ip) & mask
            }
            _ => false,
        })
}

/// TCP punch is a user option like the other direct transports, but it is also the backstop:
/// with every direct transport switched off there would be nothing left to punch with, so it
/// runs regardless. Only the switches decide that — a transport that is enabled but fails to
/// materialize (no public v6 address, offerer setup error) leaves this alone, because the
/// relay fallback already covers a round that ends up with no usable direct transport.
fn tcp_punch_allowed() -> bool {
    crate::get_tcp_punch_enabled()
        || crate::is_udp_disabled()
        || !(crate::get_udp_punch_enabled()
            || crate::get_ipv6_punch_enabled()
            || crate::get_webrtc_enabled())
}

type Transport = (Stream, bool, Option<Vec<u8>>, Option<KcpStream>, &'static str);
type ServerFeedback = (i32, String);

struct ConnectionAttempt {
    transport: Transport,
    feedback: ServerFeedback,
    update_direct_failures: bool,
    relay_reason: Option<RelayReason>,
}

impl Client {
    const CLIENT_CLIPBOARD_NAME: &'static str = "client-clipboard";

    /// Start a new connection.
    pub async fn start(
        peer: &str,
        key: &str,
        token: &str,
        conn_type: ConnType,
        interface: impl Interface,
    ) -> ResultType<(Transport, ServerFeedback)> {
        Self::start_with_diagnostics(peer, key, token, conn_type, interface)
            .await
            .map(|(transport, feedback, _)| (transport, feedback))
            .map_err(Self::start_error)
    }

    // CLI and forwarding inspect the error chain. Keep their existing public
    // error while letting the UI inspect the original dial failure first.
    fn start_error(err: Error) -> Error {
        let text = err.to_string();
        if text.starts_with("Failed") && !crate::geodomdesk_auth::requires_login(&text) {
            anyhow!(text + ": Please try later")
        } else {
            err
        }
    }

    async fn start_with_diagnostics(
        peer: &str,
        key: &str,
        token: &str,
        conn_type: ConnType,
        interface: impl Interface,
    ) -> ResultType<(Transport, ServerFeedback, Option<RelayReason>)> {
        debug_assert!(peer == interface.get_id());
        interface.update_direct(None);
        interface.update_received(false);
        let relay_deadline = transport_race::ConnectionDeadline::new(Self::relay_fallback_delay_ms());
        let attempt = relay_deadline
            // Keep the concurrent transport probes off the caller's session stack.
            .run(Box::pin(Self::_start(
                peer,
                key,
                token,
                conn_type,
                interface.clone(),
                &relay_deadline,
            )))
            .await?;
        if attempt.update_direct_failures {
            let direct_failures = interface.get_lch().read().unwrap().direct_failures;
            let direct = attempt.transport.1;
            if !interface.is_force_relay() && (direct_failures == 0) != direct {
                let n = if direct { 0 } else { 1 };
                log::info!("direct_failures updated to {}", n);
                interface.get_lch().write().unwrap().set_direct_failure(n);
            }
        }
        Ok((attempt.transport, attempt.feedback, attempt.relay_reason))
    }

    /// Start a new connection.
    async fn _start(
        peer: &str,
        key: &str,
        token: &str,
        conn_type: ConnType,
        interface: impl Interface,
        relay_deadline: &transport_race::ConnectionDeadline,
    ) -> ResultType<ConnectionAttempt> {
        if config::is_incoming_only() && !is_switch_sides_back(conn_type, &interface).await {
            bail!("Incoming only mode");
        }
        // to-do: remember the port for each peer, so that we can retry easier
        if hbb_common::is_ip_str(peer) {
            let endpoint = check_port(peer, config::DIRECT_ACCESS_PORT);
            #[cfg(target_os = "macos")]
            let stream = match endpoint.parse::<SocketAddr>() {
                Ok(addr) => crate::platform::connect_lan(addr, None, CONNECT_TIMEOUT).await?,
                Err(_) => connect_tcp_local(endpoint, None, CONNECT_TIMEOUT).await?,
            };
            #[cfg(not(target_os = "macos"))]
            let stream = connect_tcp_local(endpoint, None, CONNECT_TIMEOUT).await?;
            return Ok(ConnectionAttempt {
                transport: (stream, true, None, None, "TCP"),
                feedback: (0, String::new()),
                update_direct_failures: false,
                relay_reason: None,
            });
        }
        if hbb_common::is_domain_port_str(peer) {
            let stream = connect_tcp_local(peer, None, CONNECT_TIMEOUT).await?;
            return Ok(ConnectionAttempt {
                transport: (stream, true, None, None, "TCP"),
                feedback: (0, String::new()),
                update_direct_failures: false,
                relay_reason: None,
            });
        }

        let other_server = interface.get_lch().read().unwrap().other_server.clone();
        let (peer, other_server, key, token) = if let Some((a, b, c)) = other_server.as_ref() {
            (a.as_ref(), b.as_ref(), c.as_ref(), "")
        } else {
            (peer, "", key, token)
        };
        let (rendezvous_server, servers, contained) = if other_server.is_empty() {
            crate::get_rendezvous_server(1_000).await
        } else {
            if other_server == PUBLIC_SERVER {
                (
                    check_port(RENDEZVOUS_SERVERS[0], RENDEZVOUS_PORT),
                    RENDEZVOUS_SERVERS[1..]
                        .iter()
                        .map(|x| x.to_string())
                        .collect(),
                    true,
                )
            } else {
                (check_port(other_server, RENDEZVOUS_PORT), Vec::new(), true)
            }
        };

        let allow_native_udp = !interface.is_force_relay() && !crate::is_udp_disabled();
        let allow_p2p_v6 = allow_native_udp && crate::get_ipv6_punch_enabled();
        let allow_udp_probe = allow_native_udp && crate::get_udp_punch_enabled();
        let allow_webrtc = Self::should_create_webrtc_offerer(&interface);
        let probe_started_at = tokio::time::Instant::now();
        let ((udp, udp_sent_at), ipv6, webrtc_res, primary_socket, my_nat_type) = tokio::join!(
            async {
                if allow_udp_probe {
                    let (sock, rx, sent_at) = start_udp_probe(&rendezvous_server).await;
                    ((sock, rx), sent_at)
                } else {
                    ((None, None), None)
                }
            },
            async {
                if allow_p2p_v6 {
                    crate::test_ipv6().await;
                    crate::get_ipv6_socket().await
                } else {
                    None
                }
            },
            async {
                if allow_webrtc {
                    // Guard the result inside join!: cancellation while TCP or a probe is
                    // pending must also release an already-created offerer's ICE sockets.
                    Some(
                        WebRTCStream::new("", interface.is_policy_relay(), CONNECT_TIMEOUT)
                            .await
                            .map(OffererGuard::new),
                    )
                } else {
                    None
                }
            },
            connect_tcp(&*rendezvous_server, CONNECT_TIMEOUT),
            async {
                if interface.is_force_relay() {
                    NatType::SYMMETRIC as i32
                } else {
                    crate::get_nat_type(100).await
                }
            },
        );
        let probe_started_at = udp_sent_at.unwrap_or(probe_started_at);
        let has_udp_probe = udp.0.is_some();
        let webrtc_offerer = match webrtc_res {
            Some(Ok(stream)) => Some(stream),
            Some(Err(err)) => {
                log::warn!("webrtc offerer setup failed: {}", err);
                None
            }
            None => None,
        };
        let has_webrtc_offerer = webrtc_offerer.is_some();
        let fut = Self::_start_inner(
            peer.to_owned(),
            key.to_owned(),
            token.to_owned(),
            conn_type,
            interface.clone(),
            udp,
            ipv6,
            webrtc_offerer,
            rendezvous_server.clone(),
            servers.clone(),
            contained,
            relay_deadline,
            probe_started_at,
            Some(primary_socket),
            my_nat_type,
        );
        // The fallback request exists only to carry a TCP punch, so it is pointless once TCP
        // punch is off — it would reach `connect()` with nothing to try and just open a second
        // relay.
        if interface.is_force_relay()
            || (!has_udp_probe && !has_webrtc_offerer)
            || !tcp_punch_allowed()
        {
            return fut.await;
        }
        let preferred_fut = fut.boxed();
        // This is deliberately a pure TCP punch request: its WebRTC argument must stay `None`.
        // TCP punching closes the rendezvous socket before binding a new connection to the same
        // local address; a WebRTC ICE bridge would retain that socket and break the port reuse.
        // The preferred request retains its own socket for WebRTC signaling.
        let fallback_fut = Self::_start_inner(
            peer.to_owned(),
            key.to_owned(),
            token.to_owned(),
            conn_type,
            interface,
            (None, None),
            None,
            None,
            rendezvous_server,
            servers,
            contained,
            relay_deadline,
            probe_started_at,
            None,
            my_nat_type,
        )
        .boxed();
        relay_deadline.race(
            preferred_fut,
            vec![fallback_fut],
            |result| result.transport.1,
        )
        .await
    }

    fn is_expected_webrtc_ice_candidate(ice: &IceCandidate, session_key: &str) -> bool {
        !session_key.is_empty() && ice.session_key == session_key && !ice.candidate.is_empty()
    }

    /// Whether to build a WebRTC offerer for this connection.
    ///
    /// A SOCKS proxy rules it out: ICE binds its own UDP sockets and speaks STUN directly, past
    /// the proxy and with the real IP. Relay-by-policy without TURN rules it out too, since
    /// Relay-only ICE can then gather nothing. WebSocket does not: it tunnels only the signaling
    /// and relay legs, so the offer keeps full ICE and direct is exactly what it is there for.
    fn should_create_webrtc_offerer(interface: &impl Interface) -> bool {
        if !crate::get_webrtc_enabled() || crate::is_udp_disabled() {
            return false;
        }
        if Config::is_proxy() {
            return false;
        }
        if interface.is_policy_relay() && !WebRTCStream::has_turn_server() {
            return false;
        }
        true
    }

    /// Max ICE candidates buffered during the punch window before the answer is applied.
    /// Bounds memory if a misbehaving rendezvous floods candidates. On overflow the oldest is
    /// evicted: gathering order is host, then srflx, then relay, so the newest arrivals are the
    /// ones that traverse NAT.
    const MAX_PENDING_WEBRTC_ICE: usize = 64;

    /// Hold an established relay briefly while a direct attempt is still in flight.
    /// The same value is the floor for a punch-path WebRTC attempt
    /// whose race timeout is tuned for a raw TCP SYN. Long enough for candidate trickle + ICE
    /// checks + DTLS on high-latency links; short enough that UDP-blocked networks settle on
    /// relay without a noticeable wait. The same role RFC 8305 calls a connection attempt delay.
    const RELAY_FALLBACK_DELAY_MS: u64 = 2500;

    /// The delay as the user configured it, falling back to `RELAY_FALLBACK_DELAY_MS`. The
    /// settings field holds seconds, which is what a user reasons about; everything here is
    /// milliseconds. Unparseable, zero or negative all mean "unset", so clearing the field
    /// restores the default instead of collapsing the delay and handing every race to the
    /// relay. Keep manually edited values in the settings field's supported range.
    fn relay_fallback_delay_ms() -> u64 {
        match LocalConfig::get_option(keys::OPTION_RELAY_FALLBACK_DELAY)
            .trim()
            .parse::<f64>()
        {
            Ok(secs) if secs.is_finite() && secs > 0.0 => (secs.clamp(0.1, 99.9) * 1000.0).round() as u64,
            _ => Self::RELAY_FALLBACK_DELAY_MS,
        }
    }

    // The same UDP result is needed regardless of authentication or WebRTC. Wait only
    // for the time left after the signaling handshake and continue immediately on a reply.
    const UDP_NAT_TEST_GRACE: Duration = Duration::from_millis(400);

    /// Delay before re-sending an ICE candidate over the rendezvous route once. The hop to the
    /// peer can be UDP (the controlled side's mediator channel), so a candidate can be lost in
    /// flight; the remote ICE agent dedups repeats, so the second copy is free.
    const WEBRTC_ICE_RESEND_DELAY: Duration = Duration::from_millis(400);

    /// Bridge local ICE candidates to the peer over the punch socket, and feed the peer's back
    /// into the pc.
    ///
    /// Never reconnect this socket: its address *is* the return route (the server mangles it into
    /// `PunchHole.socket_addr` and resolves the echo through `tcp_punch`), so a new address is one
    /// nothing points at. Once it dies, both directions are dead — abandon WebRTC, do not retry.
    fn spawn_webrtc_ice_bridge(
        mut socket: Stream,
        mut local_ice_rx: Option<UnboundedReceiver<String>>,
        mut pending_resend: std::collections::VecDeque<(
            tokio::time::Instant,
            RendezvousMessage,
        )>,
        webrtc: WebRTCStream,
        peer: String,
        session_key: String,
    ) -> oneshot::Sender<()> {
        transport_race::spawn_ice_bridge_task(async move {
            loop {
                let recv_local = async {
                    match local_ice_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                };
                let next_resend = async {
                    match pending_resend.front() {
                        Some((deadline, _)) => tokio::time::sleep_until(*deadline).await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    maybe_candidate = recv_local => {
                        match maybe_candidate {
                            Some(candidate) => {
                                let mut msg = RendezvousMessage::new();
                                msg.set_ice_candidate(IceCandidate {
                                    id: peer.clone(),
                                    session_key: session_key.clone(),
                                    candidate,
                                    ..Default::default()
                                });
                                match timeout(3000, socket.send(&msg)).await {
                                    Ok(Ok(())) => {}
                                    Ok(Err(err)) => {
                                        log::warn!("failed to send WebRTC ICE candidate: {}", err);
                                        return;
                                    }
                                    Err(_) => {
                                        log::warn!("WebRTC ICE candidate send timed out");
                                        return;
                                    }
                                }
                                pending_resend.push_back((
                                    tokio::time::Instant::now() + Self::WEBRTC_ICE_RESEND_DELAY,
                                    msg,
                                ));
                            }
                            None => {
                                local_ice_rx = None;
                            }
                        }
                    }
                    _ = next_resend => {
                        while pending_resend
                            .front()
                            .is_some_and(|(deadline, _)| tokio::time::Instant::now() >= *deadline)
                        {
                            if let Some((_, msg)) = pending_resend.pop_front() {
                                match timeout(3000, socket.send(&msg)).await {
                                    Ok(Ok(())) => {}
                                    Ok(Err(err)) => {
                                        log::warn!("failed to re-send WebRTC ICE candidate: {}", err);
                                        return;
                                    }
                                    Err(_) => {
                                        log::warn!("WebRTC ICE candidate re-send timed out");
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    incoming = socket.next() => {
                        match incoming {
                            None => break,
                            Some(Ok(bytes)) => {
                                if let Ok(msg_in) = RendezvousMessage::parse_from_bytes(&bytes) {
                                    if let Some(rendezvous_message::Union::IceCandidate(ice)) =
                                        msg_in.union
                                    {
                                        if Self::is_expected_webrtc_ice_candidate(
                                            &ice,
                                            &session_key,
                                        ) {
                                            if let Err(err) =
                                                webrtc.add_remote_ice_candidate(&ice.candidate).await
                                            {
                                                if let Some(n) = REJECTED_ICE_LOG.due() {
                                                    log::warn!(
                                                        "failed to add {} WebRTC ICE candidate(s), last: {}",
                                                        n,
                                                        err
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Some(Err(err)) => {
                                log::debug!("WebRTC ICE bridge socket read ended: {}", err);
                                break;
                            }
                        }
                    }
                }
            }
        })
    }

    async fn _start_inner(
        peer: String,
        key: String,
        token: String,
        conn_type: ConnType,
        interface: impl Interface,
        mut udp: (Option<Arc<UdpSocket>>, Option<oneshot::Receiver<UdpMapping>>),
        mut ipv6: Option<(Arc<UdpSocket>, bytes::Bytes)>,
        mut webrtc_offerer: Option<OffererGuard>,
        mut rendezvous_server: String,
        servers: Vec<String>,
        contained: bool,
        relay_deadline: &transport_race::ConnectionDeadline,
        mut probe_started_at: tokio::time::Instant,
        preconnected: Option<ResultType<Stream>>,
        my_nat_type: i32,
    ) -> ResultType<ConnectionAttempt> {
        let mut start = Instant::now();
        let mut socket = match preconnected {
            Some(res) => res,
            None => {
                let socket = connect_tcp(&*rendezvous_server, CONNECT_TIMEOUT).await;
                log::debug!(
                    "TCP connection establishment time used: {:?}",
                    start.elapsed()
                );
                socket
            }
        };
        debug_assert!(!servers.contains(&rendezvous_server));
        if socket.is_err() && !servers.is_empty() {
            log::info!("try the other servers: {:?}", servers);
            for server in servers {
                let server = check_port(server, RENDEZVOUS_PORT);
                socket = connect_tcp(&*server, CONNECT_TIMEOUT).await;
                if socket.is_ok() {
                    // A mapping probed against the failed server may not reach the peer.
                    if udp.0.is_some() {
                        drop(udp.1.take());
                        let (sock, rx, sent_at) = start_udp_probe(&server).await;
                        udp = (sock, rx);
                        if let Some(sent_at) = sent_at {
                            probe_started_at = sent_at;
                        }
                    }
                    rendezvous_server = server;
                    break;
                }
            }
            crate::refresh_rendezvous_server();
        } else if !contained {
            crate::refresh_rendezvous_server();
        }
        log::info!("rendezvous server: {}", rendezvous_server);
        let mut socket = socket?;
        let mut my_addr = socket.local_addr();
        let mut signed_id_pk = Vec::new();
        let mut relay_server = "".to_owned();
        let mut peer_addr = Config::get_any_listen_addr(true);
        let mut peer_nat_type = NatType::UNKNOWN_NAT;
        let mut is_local = false;
        let mut lan_peer = None;
        let mut peer_is_udp = false;
        let mut feedback = 0;
        use hbb_common::protobuf::Enum;
        let switch_code = interface.get_switch_code();
        let needs_secure_signaling = !token.is_empty() || !switch_code.is_empty();
        let carries_offer = webrtc_offerer.as_ref().and_then(|g| g.stream()).is_some();
        // Counted from before the key exchange, so the exchange spends the UDP NAT test's own
        // wait rather than replacing it: the test runs beside both.
        let udp_nat_deadline = probe_started_at + Self::UDP_NAT_TEST_GRACE;
        let mut exchanged = false;
        if carries_offer {
            // An offer puts both sides' ICE candidates, every interface address of both
            // machines, on this socket, so it goes out only once the server's key exchange has
            // encrypted it. When the server does not complete one, an hbbs from before the
            // exchange, the offer is dropped and this becomes a punch without WebRTC, on a fresh
            // socket since the failed exchange may have consumed a message on this one. Degrade
            // to no WebRTC, never to WebRTC signalling in the clear.
            let exchange = if needs_secure_signaling {
                secure_tcp_required(&mut socket, &key).await
            } else {
                crate::common::secure_tcp_with_exchange_timeout(&mut socket, &key).await
            };
            match exchange {
                Ok(()) => exchanged = true,
                Err(err) if needs_secure_signaling => return Err(err),
                Err(err) => {
                    log::warn!(
                        "WebRTC signalling to {} cannot be encrypted, punching without WebRTC: {}",
                        rendezvous_server,
                        err
                    );
                    webrtc_offerer = None;
                    socket = connect_tcp(&*rendezvous_server, CONNECT_TIMEOUT).await?;
                    my_addr = socket.local_addr();
                }
            }
        }
        if !exchanged && needs_secure_signaling {
            secure_tcp_required(&mut socket, &key)
                .await
                .map_err(|e| anyhow!("Failed to secure tcp: {}", e))?;
        }
        let mut udp_mapping = collect_udp_probe(udp.1.take(), udp_nat_deadline).await;
        if !udp_mapping.proof.is_empty() && probe_started_at.elapsed() > Duration::from_secs(8) {
            // A slow broker handshake can consume the proof's useful lifetime.
            let (socket, probe, started) = start_udp_probe(&rendezvous_server).await;
            let deadline = started.unwrap_or_else(tokio::time::Instant::now)
                + Self::UDP_NAT_TEST_GRACE;
            let refreshed = collect_udp_probe(probe, deadline).await;
            if refreshed.port != 0 {
                udp.0 = socket;
                udp_mapping = refreshed;
            }
        }
        // The network policy can change while the broker handshake is in flight.
        let force_relay = interface.is_force_relay();
        let udp_disabled = crate::is_udp_disabled();
        if force_relay || udp_disabled {
            udp.0 = None;
            udp_mapping = UdpMapping::default();
            ipv6 = None;
        }
        if udp_disabled || Config::is_proxy() {
            webrtc_offerer = None;
        }
        let can_request_relay = !force_relay && switch_code.is_empty();
        let nat_type = if force_relay {
            NatType::SYMMETRIC
        } else {
            NatType::from_i32(my_nat_type).unwrap_or(NatType::UNKNOWN_NAT)
        };
        let udp_nat_port = udp_mapping.port;
        let mut msg_out = RendezvousMessage::new();
        let mut ipv6 = ipv6
            .take()
            .map(|(socket, addr)| (Some(socket), Some(addr)))
            .unwrap_or((None, None));
        let webrtc_sdp_offer = webrtc_offerer
            .as_ref()
            .and_then(|g| g.stream())
            .map(|stream| stream.local_endpoint().to_owned())
            .unwrap_or_default();
        let allow_tcp_punch =
            !force_relay && tcp_punch_allowed() && request_allows_tcp_punch(&webrtc_sdp_offer);
        let combined_candidates = (exchanged || needs_secure_signaling)
            && (udp_nat_port > 0 || !webrtc_sdp_offer.is_empty());
        // Every direct transport this round carries, not one of them: a round can carry several
        // at once (a NAT port and an offer and a v6 address), and since the TCP punch became a
        // switch it can carry none — a single name had to misreport both. `relay` is not a punch,
        // it is what a round with nothing to punch with can still end as.
        let mut transports = Vec::new();
        if udp_nat_port > 0 {
            transports.push("UDP");
        }
        if allow_tcp_punch {
            transports.push("TCP");
        }
        if ipv6.1.is_some() {
            transports.push("IPv6");
        }
        if !webrtc_sdp_offer.is_empty() {
            transports.push("WebRTC");
        }
        let punch_type = if transports.is_empty() {
            "Relay".to_owned()
        } else {
            transports.join("+")
        };
        msg_out.set_punch_hole_request(PunchHoleRequest {
            id: peer.to_owned(),
            token: token.to_owned(),
            nat_type: nat_type.into(),
            licence_key: key.to_owned(),
            conn_type: conn_type.into(),
            version: crate::VERSION.to_owned(),
            udp_port: udp_nat_port as _,
            udp_mapping: udp_mapping.proof,
            force_relay,
            socket_addr_v6: ipv6.1.unwrap_or_default(),
            switch_code,
            // The offer's envelope itself declares its ICE policy (`ice_policy: "all"` under
            // pure ws), telling the controlled side its answer may gather every candidate
            // type despite force_relay instead of requiring TURN.
            combined_candidates,
            webrtc_sdp_offer,
            ..Default::default()
        });
        let webrtc_session_key = webrtc_offerer
            .as_ref()
            .and_then(|guard| guard.stream())
            .map(|stream| stream.session_key().to_owned())
            .unwrap_or_default();
        let mut webrtc_sdp_answer = String::new();
        let mut pending_webrtc_ice = Vec::<String>::new();
        let mut early_webrtc_resends = std::collections::VecDeque::<(
            tokio::time::Instant,
            RendezvousMessage,
        )>::new();
        let mut local_webrtc_ice = webrtc_offerer.as_ref()
            .and_then(|guard| guard.stream())
            .and_then(WebRTCStream::take_local_ice_rx);
        let mut unanswered_relay = None;
        'punch_attempts: for i in 1..=3 {
            if i == 3 && can_request_relay {
                let Some(permit) = relay_deadline.reserve_unanswered_relay().await else {
                    bail!("The parallel signaling path established a relay");
                };
                unanswered_relay = Some(permit);
                // Request a fresh broker-selected relay after an unanswered punch.
                // A new connection keeps late direct replies out of the relay round.
                drop(socket);
                socket = connect_tcp(&*rendezvous_server, CONNECT_TIMEOUT).await?;
                if exchanged || needs_secure_signaling {
                    secure_tcp_required(&mut socket, &key).await?;
                }
                my_addr = socket.local_addr();
                let request = msg_out.mut_punch_hole_request();
                request.force_relay = true;
                request.nat_type = NatType::SYMMETRIC.into();
                request.udp_port = 0;
                request.udp_mapping.clear();
                request.socket_addr_v6.clear();
                request.webrtc_sdp_offer.clear();
                request.combined_candidates = false;
                local_webrtc_ice = None;
                drop(webrtc_offerer.take());
                udp.0 = None;
                ipv6.0 = None;
                log::info!("connection event=relay_fallback reason=direct_signal_timeout");
            }
            log::info!(
                "#{} {} punch attempt with {}, id: {}",
                i,
                if unanswered_relay.is_some() { "Relay" } else { &punch_type },
                my_addr,
                peer
            );
            if let Err(err) = socket.send(&msg_out).await {
                if can_request_relay && i < 3 {
                    log::debug!("direct signaling send failed before relay retry: {err}");
                    continue;
                }
                return Err(err);
            }
            let mut wait = Duration::from_millis((i * 3000) as u64);
            if can_request_relay && unanswered_relay.is_none() {
                // Share the configured direct window between two signaling attempts.
                wait = wait.min(relay_deadline.window() / 2);
            }
            let attempt_deadline = Instant::now() + wait;
            loop {
                let remaining = attempt_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let timeout_ms = remaining
                    .as_millis()
                    .clamp(1, u64::MAX as u128) as u64;
                let read_answer = async {
                    let response = crate::get_next_nonkeyexchange_msg(&mut socket, Some(timeout_ms));
                    if can_request_relay && unanswered_relay.is_none() {
                        relay_deadline.before_relay_reserve(response).await.ok().flatten()
                    } else {
                        response.await
                    }
                };
                let response = tokio::select! {
                    answer = read_answer => answer,
                    candidate = async {
                        match local_webrtc_ice.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let Some(candidate) = candidate else {
                            local_webrtc_ice = None;
                            continue;
                        };
                        if candidate.len() <= 4096 {
                            let mut ice = RendezvousMessage::new();
                            ice.set_ice_candidate(IceCandidate {
                                id: peer.clone(),
                                session_key: webrtc_session_key.clone(),
                                candidate,
                                ..Default::default()
                            });
                            if let Err(error) = socket.send(&ice).await {
                                log::debug!("Early ICE signaling stopped: {error}");
                                break;
                            }
                            if early_webrtc_resends.len() >= Self::MAX_PENDING_WEBRTC_ICE {
                                early_webrtc_resends.pop_front();
                            }
                            early_webrtc_resends.push_back((
                                tokio::time::Instant::now() + Self::WEBRTC_ICE_RESEND_DELAY,
                                ice,
                            ));
                        }
                        continue;
                    }
                };
                let Some(msg_in) = response else {
                    break;
                };
                match msg_in.union {
                    Some(rendezvous_message::Union::PunchHoleResponse(ph)) => {
                        if ph.socket_addr.is_empty() {
                            if !ph.other_failure.is_empty() {
                                bail!(ph.other_failure);
                            }
                            match ph.failure.enum_value() {
                                Ok(punch_hole_response::Failure::ID_NOT_EXIST) => {
                                    bail!("ID does not exist");
                                }
                                Ok(punch_hole_response::Failure::OFFLINE) => {
                                    bail!("Remote desktop is offline");
                                }
                                Ok(punch_hole_response::Failure::LICENSE_MISMATCH) => {
                                    bail!("Key mismatch");
                                }
                                Ok(punch_hole_response::Failure::LICENSE_OVERUSE) => {
                                    bail!("Key overuse");
                                }
                                _ => bail!("other punch hole failure"),
                            }
                        } else {
                            peer_nat_type = ph.nat_type();
                            is_local = ph.is_local();
                            let candidate = AddrMangle::decode(&ph.lan_addr);
                            lan_peer = hbb_common::direct_reply::is_lan_endpoint(candidate)
                                .then_some(candidate);
                            peer_is_udp = ph.is_udp;
                            signed_id_pk = ph.pk.into();
                            relay_server = ph.relay_server;
                            peer_addr = AddrMangle::decode(&ph.socket_addr);
                            feedback = ph.feedback;
                            webrtc_sdp_answer = ph.webrtc_sdp_answer;
                            let s = udp.0.take();
                            if udp_nat_port > 0 && ph.is_udp && s.is_some() {
                                if let Some(s) = s {
                                    match s.connect(peer_addr).await {
                                        Ok(()) => udp.0 = Some(s),
                                        Err(err) => log::debug!("UDP peer socket setup failed: {err}"),
                                    }
                                }
                            }
                            let s = ipv6.0.take();
                            if !ph.socket_addr_v6.is_empty() && s.is_some() {
                                let addr = AddrMangle::decode(&ph.socket_addr_v6);
                                if addr.port() > 0 {
                                    if let Some(s) = s {
                                        match s.connect(addr).await {
                                            Ok(()) => ipv6.0 = Some(s),
                                            Err(err) => log::debug!("IPv6 peer socket setup failed: {err}"),
                                        }
                                    }
                                }
                            }
                            log::info!("{} Hole Punched {} = {}", punch_type, peer, peer_addr);
                            break 'punch_attempts;
                        }
                    }
                    Some(rendezvous_message::Union::RelayResponse(rr)) => {
                        if !rr.refuse_reason.is_empty() {
                            bail!(rr.refuse_reason);
                        }
                        log::info!(
                            "relay requested from peer, time used: {:?}, relay_server: {}",
                            start.elapsed(),
                            rr.relay_server
                        );
                        start = Instant::now();
                        let mut connect_futures = Vec::new();
                        if let Some(s) = ipv6.0 {
                            let addr = AddrMangle::decode(&rr.socket_addr_v6);
                            if addr.port() > 0 {
                                if s.connect(addr).await.is_ok() {
                                    connect_futures.push(
                                        async move {
                                            let (conn, kcp, typ) =
                                                udp_nat_connect(s, "IPv6", CONNECT_TIMEOUT).await?;
                                            Ok((conn, kcp, typ, true))
                                        }
                                        .boxed(),
                                    );
                                }
                            }
                        }
                        signed_id_pk = rr.pk().into();
                        let mut webrtc_bridge_stop = None;
                        let mut webrtc_for_connect = None;
                        if !rr.webrtc_sdp_answer.is_empty()
                            && Self::should_create_webrtc_offerer(&interface)
                        {
                            if let Some(guard) = webrtc_offerer.take() {
                                // Run the awaited setup on the guard's borrowed stream so a
                                // cancellation during these awaits still closes the pc via the
                                // guard's drop; take ownership only at the synchronous handoff.
                                let setup_ok = if let Some(webrtc) = guard.stream() {
                                    if let Err(err) =
                                        webrtc.set_remote_endpoint(&rr.webrtc_sdp_answer).await
                                    {
                                        log::warn!("failed to set WebRTC relay answer: {}", err);
                                        false
                                    } else {
                                        for candidate in pending_webrtc_ice.drain(..) {
                                            if let Err(err) =
                                                webrtc.add_remote_ice_candidate(&candidate).await
                                            {
                                                log::warn!(
                                                    "failed to add buffered WebRTC ICE candidate: {}",
                                                    err
                                                );
                                            }
                                        }
                                        true
                                    }
                                } else {
                                    false
                                };
                                if let Some(webrtc) = setup_ok.then(|| guard.into_inner()).flatten()
                                {
                                    let session_key = webrtc.session_key().to_owned();
                                    let local_ice_rx = local_webrtc_ice.take();
                                    webrtc_bridge_stop = Some(Self::spawn_webrtc_ice_bridge(
                                        socket,
                                        local_ice_rx,
                                        std::mem::take(&mut early_webrtc_resends),
                                        webrtc.clone(),
                                        peer.clone(),
                                        session_key,
                                    ));
                                    webrtc_for_connect = Some(webrtc);
                                }
                                // If setup failed, `guard` drops here and closes the pc.
                            }
                        }
                        // An offerer not adopted into the relay race (empty answer) is closed by
                        // the guard's drop here.
                        drop(webrtc_offerer.take());
                        // Keep relay_server for a WebRTC secure-failure fallback: request_relay
                        // coordinates a FRESH uuid via the rendezvous server, so it works even if
                        // the raced create_relay already consumed the original uuid pairing.
                        let relay_server_rr = rr.relay_server.clone();
                        let fut = Self::create_relay(
                            &peer,
                            rr.uuid,
                            rr.relay_server,
                            &key,
                            conn_type,
                            my_addr.is_ipv4(),
                        );
                        connect_futures.push(
                            async move {
                                let conn = fut.await?;
                                Ok((
                                    conn,
                                    None,
                                    if use_ws() { "WebSocket" } else { "Relay" },
                                    false,
                                ))
                            }
                            .boxed(),
                        );
                        let secured = |candidate| {
                            Self::secure_candidate(candidate, &peer, &signed_id_pk, &key).boxed()
                        };
                        let mut connect_futures = connect_futures.into_iter().map(secured).collect::<Vec<_>>();
                        // The guard closes losing and cancelled WebRTC attempts.
                        let mut webrtc_guard = None;
                        let race_result = if let Some(webrtc) = webrtc_for_connect {
                            webrtc_guard = Some(OffererGuard::new(webrtc.clone()));
                            let mut raced = webrtc;
                            let webrtc_fut = secured(async move {
                                raced.wait_connected(CONNECT_TIMEOUT).await?;
                                // Resolve relayed-ness here, not from the label: WebRTC is only a
                                // P2P path when ICE nominated a non-TURN pair, and the race has to
                                // know which it got. Committing a TURN pair as if it were direct
                                // cancels a genuine direct attempt still in flight — the same
                                // inversion the preference window exists to prevent, one level up.
                                let relayed = raced.is_relayed().await.unwrap_or(true);
                                Ok((Stream::WebRTC(raced), None, "WebRTC", !relayed))
                            }
                            .boxed());
                            if interface.is_policy_relay() {
                                // Relay-only WebRTC can use only TURN, so it has no P2P advantage
                                // over the RustDesk relay. Take the first successful relay instead
                                // of delaying an already-ready result for the preference window.
                                // Policy, not force_relay: under ws the offer is full ICE and a
                                // direct path is exactly what the preference window exists for.
                                connect_futures.push(webrtc_fut);
                                select_ok(connect_futures).await.map(|r| r.0)
                            } else {
                                // The peer answered WebRTC: prefer P2P. The relay result is held
                                // for the preference window so WebRTC can win even though a relay
                                // TCP connect completes much faster than ICE + DTLS setup.
                                relay_deadline.race(
                                    webrtc_fut,
                                    connect_futures,
                                    |result| result.1,
                                )
                                .await
                            }
                        } else if connect_futures.len() > 1 {
                            // The IPv6 attempt was added before the relay. Give it the same
                            // direct-connection preference even when there is no WebRTC offer.
                            let ipv6 = connect_futures.remove(0);
                            relay_deadline.race(
                                ipv6,
                                connect_futures,
                                |result| result.1,
                            )
                            .await
                        } else {
                            select_ok(connect_futures).await.map(|r| r.0)
                        };
                        if let Some(stop) = webrtc_bridge_stop {
                            let _ = stop.send(());
                        }
                        feedback = rr.feedback;
                        let mut relay_reason = RelayReason::PeerRequested;
                        let (conn, direct, pk, kcp, typ) = match race_result {
                            Ok(connection) => connection,
                            Err(error) => match error.downcast::<relay::DirectFailure>() {
                                Ok(relay::DirectFailure::Handshake(error, transport, direct))
                                    if transport_race::can_retry_handshake(transport, direct, &error) =>
                                {
                                    relay_reason = RelayReason::HandshakeFailed;
                                    log::warn!(
                                        "{transport} secure handshake failed ({error}), requesting a new relay"
                                    );
                                    drop(webrtc_guard.take());
                                    let mut conn = Self::request_relay(
                                        &peer,
                                        relay_server_rr,
                                        &rendezvous_server,
                                        !signed_id_pk.is_empty(),
                                        &key,
                                        &token,
                                        conn_type,
                                        &interface.get_switch_code(),
                                        None,
                                    )
                                    .await
                                    .map_err(|relay_error| {
                                        transport_race::fallback_failure(transport, error, relay_error)
                                    })?;
                                    let pk = Self::secure_connection(
                                        &peer, signed_id_pk, &key, &mut conn,
                                    ).await?;
                                    (conn, false, pk, None, if use_ws() { "WebSocket" } else { "Relay" })
                                }
                                Ok(error) => return Err(error.into_error()),
                                Err(error) => return Err(error),
                            },
                        };
                        log::info!("{:?} used to establish {typ} connection", start.elapsed());
                        if typ == "WebRTC" {
                            if let Some(guard) = webrtc_guard.take() {
                                let _ = guard.into_inner();
                            }
                        }
                        let direct_signal_timed_out = unanswered_relay.is_some();
                        if let Some(permit) = unanswered_relay.take() {
                            relay_deadline.complete_unanswered_relay(permit);
                        }
                        return Ok(ConnectionAttempt {
                            transport: (conn, direct, pk, kcp, typ),
                            feedback: (feedback, rendezvous_server),
                            update_direct_failures: false,
                            relay_reason: (!direct).then(|| {
                                if direct_signal_timed_out {
                                    RelayReason::DirectSignalTimedOut
                                } else {
                                    relay_reason.for_peer(&interface)
                                }
                            }),
                        });
                    }
                    Some(rendezvous_message::Union::IceCandidate(ice)) => {
                        if Self::is_expected_webrtc_ice_candidate(&ice, &webrtc_session_key) {
                            // Evict the oldest, not the newest. Candidates arrive in gathering
                            // order — host first, then srflx, then relay — so dropping arrivals
                            // would discard exactly the ones that traverse NAT and keep the
                            // host ones that only work on a shared LAN.
                            if pending_webrtc_ice.len() >= Self::MAX_PENDING_WEBRTC_ICE {
                                if let Some(n) = PENDING_ICE_FULL_LOG.due() {
                                    log::warn!(
                                        "WebRTC ICE pending buffer full ({}), evicted {} oldest",
                                        Self::MAX_PENDING_WEBRTC_ICE,
                                        n
                                    );
                                }
                                pending_webrtc_ice.remove(0);
                            }
                            pending_webrtc_ice.push(ice.candidate);
                        } else if let Some(n) = UNEXPECTED_ICE_LOG.due() {
                            log::debug!(
                                "dropped {} ICE candidate(s) for unexpected WebRTC session key, last: {}",
                                n,
                                ice.session_key,
                            );
                        }
                    }
                    _ => {
                        log::error!("Unexpected protobuf msg received: {:?}", msg_in);
                    }
                }
            }
        }
        let mut webrtc_bridge_stop = None;
        let mut webrtc_for_connect = None;
        if !webrtc_sdp_answer.is_empty() && Self::should_create_webrtc_offerer(&interface) {
            if let Some(guard) = webrtc_offerer.take() {
                // Run the awaited setup on the guard's borrowed stream so a cancellation during
                // these awaits still closes the pc via the guard's drop; take ownership only at
                // the synchronous handoff below.
                let setup_ok = if let Some(webrtc) = guard.stream() {
                    if let Err(err) = webrtc.set_remote_endpoint(&webrtc_sdp_answer).await {
                        log::warn!("failed to set WebRTC answer: {}", err);
                        false
                    } else {
                        for candidate in pending_webrtc_ice.drain(..) {
                            if let Err(err) = webrtc.add_remote_ice_candidate(&candidate).await {
                                log::warn!("failed to add buffered WebRTC ICE candidate: {}", err);
                            }
                        }
                        true
                    }
                } else {
                    false
                };
                if let Some(webrtc) = setup_ok.then(|| guard.into_inner()).flatten() {
                    let session_key = webrtc.session_key().to_owned();
                    let local_ice_rx = local_webrtc_ice.take();
                    webrtc_bridge_stop = Some(Self::spawn_webrtc_ice_bridge(
                        socket,
                        local_ice_rx,
                        std::mem::take(&mut early_webrtc_resends),
                        webrtc.clone(),
                        peer.clone(),
                        session_key,
                    ));
                    webrtc_for_connect = Some(webrtc);
                } else {
                    // setup failed (guard dropped -> pc closed) or no stream: release the socket.
                    drop(socket);
                }
            } else {
                drop(socket);
            }
        } else {
            drop(socket);
        }
        // An offerer never adopted into a connection attempt (e.g. the peer returned no WebRTC
        // answer) is closed by the guard's drop here, so its pc does not linger in SESSIONS.
        drop(webrtc_offerer.take());
        if peer_addr.port() == 0 {
            // Bailing before connect(): an offerer already adopted into webrtc_for_connect was
            // disarmed out of its guard, so close it (and stop its bridge) explicitly here.
            if let Some(webrtc) = webrtc_for_connect.take() {
                webrtc.close_detached();
            }
            if let Some(stop) = webrtc_bridge_stop.take() {
                let _ = stop.send(());
            }
            bail!("Failed to connect via rendezvous server");
        }
        let time_used = start.elapsed().as_millis() as u64;
        log::info!(
            "{} ms used to {} punch hole, relay_server: {}, {}",
            time_used,
            punch_type,
            relay_server,
            if is_local {
                "is_local: true".to_owned()
            } else {
                format!("nat_type: {:?}", peer_nat_type)
            }
        );
        let (transport, relay_reason) = Self::connect(
            my_addr,
            peer_addr,
            &peer,
            signed_id_pk,
            &relay_server,
            &rendezvous_server,
            time_used,
            peer_nat_type,
            my_nat_type,
            is_local,
            lan_peer,
            &key,
            &token,
            conn_type,
            interface,
            udp.0,
            ipv6.0,
            webrtc_for_connect,
            webrtc_bridge_stop,
            allow_tcp_punch && (is_local || udp_nat_port == 0) && !peer_is_udp,
            &punch_type,
            relay_deadline,
        )
        .await?;
        if let Some(permit) = unanswered_relay {
            relay_deadline.complete_unanswered_relay(permit);
        }
        Ok(ConnectionAttempt {
            transport,
            feedback: (feedback, rendezvous_server),
            update_direct_failures: true,
            relay_reason,
        })
    }

    /// Connect to the peer.
    async fn connect(
        local_addr: SocketAddr,
        peer: SocketAddr,
        peer_id: &str,
        signed_id_pk: Vec<u8>,
        relay_server: &str,
        rendezvous_server: &str,
        punch_time_used: u64,
        peer_nat_type: NatType,
        my_nat_type: i32,
        is_local: bool,
        lan_peer: Option<SocketAddr>,
        key: &str,
        token: &str,
        conn_type: ConnType,
        interface: impl Interface,
        udp_socket_nat: Option<Arc<UdpSocket>>,
        udp_socket_v6: Option<Arc<UdpSocket>>,
        webrtc_offerer: Option<WebRTCStream>,
        webrtc_bridge_stop: Option<oneshot::Sender<()>>,
        allow_tcp_punch: bool,
        punch_type: &str,
        relay_deadline: &transport_race::ConnectionDeadline,
    ) -> ResultType<(Transport, Option<RelayReason>)> {
        // Guard the offerer for the whole of connect(): any early return — cancellation during the
        // awaits below, the relay override, or a secure_connection failure — closes its pc via the
        // guard's drop. Disarmed only once WebRTC is the confirmed winning, secured transport.
        let mut webrtc_guard = webrtc_offerer.map(OffererGuard::new);
        let direct_failures = interface.get_lch().read().unwrap().direct_failures;
        let mut connect_timeout = 0;
        const MIN: u64 = 1000;
        if is_local || peer_nat_type == NatType::SYMMETRIC {
            connect_timeout = MIN;
        } else {
            if relay_server.is_empty() {
                connect_timeout = CONNECT_TIMEOUT;
            } else {
                if peer_nat_type == NatType::ASYMMETRIC {
                    let mut my_nat_type = my_nat_type;
                    if my_nat_type == NatType::UNKNOWN_NAT as i32 {
                        my_nat_type = Config::get_nat_type();
                    }
                    if my_nat_type == NatType::ASYMMETRIC as i32 {
                        connect_timeout = CONNECT_TIMEOUT;
                        if direct_failures > 0 {
                            connect_timeout = punch_time_used * 6;
                        }
                    } else if my_nat_type == NatType::SYMMETRIC as i32 {
                        connect_timeout = MIN;
                    }
                }
                if connect_timeout == 0 {
                    let n = if direct_failures > 0 { 3 } else { 6 };
                    connect_timeout = punch_time_used * (n as u64);
                }
            }
            if connect_timeout < MIN {
                connect_timeout = MIN;
            }
        }
        log::info!("peer address: {}, timeout: {}", peer, connect_timeout);
        let start = std::time::Instant::now();

        // Each attempt carries whether its path is direct (4th field). TCP/UDP/IPv6 punch are
        // always direct; WebRTC is direct only when ICE nominated a non-TURN pair.
        let mut direct_futures = Vec::new();
        // A server-provided LAN endpoint uses ordinary TCP, independent of WAN TCP punching.
        let native_tcp = (is_local || allow_tcp_punch).then_some((peer, is_local));
        let lan_tcp = lan_peer
            .filter(|_| !signed_id_pk.is_empty())
            .filter(|addr| (*addr != peer || !is_local) && lan_candidate_on_local_subnet(*addr))
            .map(|addr| (addr, true));
        for (peer, is_local) in lan_tcp.into_iter().chain(native_tcp) {
            if interface.is_force_relay() {
                break;
            }
            // Only a WAN punch reuses the rendezvous port. A LAN dial needs the
            // peer's route, since the signaling source may belong to a tunnel.
            let source = (!is_local).then_some(local_addr);
            let fut = async move {
                #[cfg(target_os = "macos")]
                if is_local && !use_ws() {
                    return crate::platform::connect_lan(
                        peer, Some(local_addr.ip()), connect_timeout,
                    ).await;
                }
                connect_tcp_local(peer, source, connect_timeout).await
            };
            direct_futures.push(
                async move {
                    let conn = fut.await?;
                    Ok((conn, None, if is_local { "LAN" } else { "TCP" }, true))
                }
                .boxed(),
            );
        }
        let kcp_timeout = if is_local {
            connect_timeout
        } else {
            connect_timeout.max(Self::relay_fallback_delay_ms())
        };
        if let Some(udp_socket_nat) = udp_socket_nat {
            direct_futures.push(
                async move {
                    let (conn, kcp, typ) =
                        udp_nat_connect(udp_socket_nat, "UDP", kcp_timeout).await?;
                    Ok((conn, kcp, typ, true))
                }
                .boxed(),
            );
        }
        if let Some(udp_socket_v6) = udp_socket_v6 {
            direct_futures.push(
                async move {
                    let (conn, kcp, typ) =
                        udp_nat_connect(udp_socket_v6, "IPv6", kcp_timeout).await?;
                    Ok((conn, kcp, typ, true))
                }
                .boxed(),
            );
        }
        // Race a clone of the offerer; the guard retains its own clone so a losing/cancelled race
        // still closes the pc (select_ok drops the future's clone without closing).
        let webrtc_fut = webrtc_guard
            .as_ref()
            .and_then(|g| g.stream())
            .map(|stream| {
                let mut raced = stream.clone();
                // The punch-tuned timeout can be as low as 1s — enough for a raw TCP SYN but not
                // for candidate trickle + ICE checks + DTLS. Give WebRTC its own floor (prefer-P2P)
                // so a viable P2P path is not abandoned before it can complete; TCP/UDP keep the
                // tighter timeout, so a working direct connection still wins immediately, and the
                // relay fallback only waits the extra time when direct attempts all failed.
                let webrtc_timeout = connect_timeout.max(Self::relay_fallback_delay_ms());
                async move {
                    raced.wait_connected(webrtc_timeout).await?;
                    // Resolve the pair here: a TURN win is relayed, not direct, and must be held
                    // behind still-racing direct attempts rather than committed as P2P.
                    let relayed = raced.is_relayed().await.unwrap_or(true);
                    Ok((Stream::WebRTC(raced), None, "WebRTC", !relayed))
                }
                .boxed()
            });
        use relay::DirectFailure;
        let has_direct_candidate = !direct_futures.is_empty() || webrtc_fut.is_some();
        let try_direct = async {
            let secured = |candidate| {
                Self::secure_candidate(candidate, peer_id, &signed_id_pk, key).boxed()
            };
            let direct_futures: Vec<_> = direct_futures.into_iter().map(secured).collect();
            let result = match (webrtc_fut.map(secured), direct_futures.is_empty()) {
                (Some(webrtc_fut), false) => relay_deadline
                    .race(webrtc_fut, direct_futures, |r| r.1)
                    .await,
                (Some(webrtc_fut), true) => webrtc_fut.await,
                (None, false) => select_ok(direct_futures).await.map(|c| c.0),
                (None, true) => Err(anyhow!("No direct transport available")),
            };
            result.map_err(|error| {
                error.downcast::<DirectFailure>().unwrap_or_else(DirectFailure::Transport)
            })
        };
        let switch_code = interface.get_switch_code();
        let try_direct = async {
            // Dropping the sender stops ICE signaling even if the relay is still pending.
            let _ice_bridge = webrtc_bridge_stop;
            if relay_server.is_empty() {
                try_direct.await
            } else {
                relay_deadline.before_relay_reserve(try_direct).await
                    .unwrap_or_else(|error| Err(DirectFailure::Transport(error.into())))
            }
        };
        let mut try_direct = Box::pin(try_direct);
        let (result, prepared_broker) = if relay_server.is_empty() {
            (Some(try_direct.as_mut().await), None)
        } else {
            let decision = async {
                // Keep role switching ordered so the switch code is used by a single path.
                if switch_code.is_empty() {
                    relay_deadline.wait_for_direct(try_direct.as_mut()).await
                } else {
                    Some(try_direct.as_mut().await)
                }
            };
            Self::prepare_relay_broker_during(
                decision,
                rendezvous_server,
                key,
                !token.is_empty() || !switch_code.is_empty(),
                if switch_code.is_empty() {
                    relay_deadline.window()
                } else {
                    Duration::from_millis(CONNECT_TIMEOUT)
                },
            ).await
        };
        let connect_relay = |prepared_broker| async {
            let mut conn = Self::request_relay(
                peer_id, relay_server.to_owned(), rendezvous_server,
                !signed_id_pk.is_empty(), key, token, conn_type, &switch_code, prepared_broker,
            ).await?;
            let pk = Self::secure_connection(peer_id, signed_id_pk.clone(), key, &mut conn).await?;
            Ok((conn, false, pk, None, "Relay"))
        };
        let mut relay_reason = None;
        let (conn, mut direct, pk, kcp, typ) = match result {
            Some(Ok(result)) => result,
            None if allow_tcp_punch => {
                // The TCP punch reused the signaling port. Close it before requesting a relay
                // so this request cannot leave two competing sessions at the controlled peer.
                drop(try_direct);
                drop(webrtc_guard.take());
                relay_reason = Some(RelayReason::DirectWindowElapsed);
                connect_relay(prepared_broker).await?
            }
            None => {
                relay_reason = Some(RelayReason::DirectWindowElapsed);
                relay_deadline
                    .race_authorized(
                        try_direct
                            .as_mut()
                            .map(|result| result.map_err(DirectFailure::into_error))
                            .boxed(),
                        connect_relay(prepared_broker).boxed(),
                        |result| result.1,
                    )
                    .await?
            }
            Some(Err(error)) => {
                let handshake = match error {
                    DirectFailure::Handshake(error, typ, direct) => {
                        if relay_server.is_empty()
                            || !transport_race::can_retry_handshake(typ, direct, &error)
                        {
                            interface.update_direct(Some(direct));
                            return Err(error);
                        }
                        relay_reason = Some(RelayReason::HandshakeFailed);
                        log::warn!("{typ} secure handshake failed ({error}), falling back to relay");
                        Some((typ, error))
                    }
                    DirectFailure::Transport(error) => {
                        if relay_server.is_empty() {
                            return Err(error.context("Failed to make direct connection to remote desktop"));
                        }
                        relay_reason = Some(if has_direct_candidate {
                            RelayReason::DirectTransportFailed
                        } else {
                            RelayReason::NoDirectCandidate
                        });
                        log::debug!("Direct transport unavailable: {error}");
                        None
                    }
                };
                drop(webrtc_guard.take());
                interface.update_direct(Some(false));
                match (connect_relay(prepared_broker).await, handshake) {
                    (Ok(result), _) => result,
                    (Err(error), Some((typ, handshake))) =>
                        return Err(transport_race::fallback_failure(typ, handshake, error)),
                    (Err(error), None) if crate::geodomdesk_auth::requires_login(&error.to_string()) =>
                        return Err(error),
                    (Err(error), None) => hbb_common::bail!("Failed to connect via relay server: {}", error),
                }
            }
        };
        log::info!(
            "{:?} used to establish {typ} connection with {} punch",
            start.elapsed(), punch_type
        );
        if typ == "WebRTC" {
            // WebRTC through a TURN server (force_relay, or a TURN pair winning under All
            // policy) is relayed traffic; report the direct flag accordingly. An unknown answer
            // counts as relayed — claiming a P2P path needs evidence of one.
            if conn.webrtc_relayed().await.unwrap_or(true) {
                direct = false;
            }
            // Secured: disarm so the returned conn keeps the pc alive.
            if let Some(guard) = webrtc_guard.take() {
                let _ = guard.into_inner();
            }
        }
        log::debug!("{} punch secure_connection ok", punch_type);
        Ok((
            (conn, direct, pk, kcp, typ),
            (!direct).then(|| {
                relay_reason.unwrap_or(RelayReason::IceRelay).for_peer(&interface)
            }),
        ))
    }

    /// Establish secure connection with the server.
    async fn secure_connection(
        peer_id: &str,
        signed_id_pk: Vec<u8>,
        key: &str,
        conn: &mut Stream,
    ) -> ResultType<Option<Vec<u8>>> {
        let rs_pk = get_rs_pk(if key.is_empty() {
            config::RS_PUB_KEY
        } else {
            key
        });
        let is_webrtc = conn.is_webrtc();
        let require_valid_proof = is_webrtc || !key.is_empty();
        let sign_pk = if signed_id_pk.is_empty() {
            None
        } else {
            let verified = rs_pk.and_then(|root| decode_id_pk(&signed_id_pk, &root).ok())
                .filter(|(id, _)| id == peer_id)
                .map(|(_, pk)| sign::PublicKey(pk));
            if verified.is_none() {
                if !key.is_empty() {
                    bail!("Invalid signed peer identity from rendezvous server");
                }
                log::error!("Handshake failed: invalid public key from rendezvous server");
            }
            verified
        };
        let (sign_pk, option_pk) = match sign_pk {
            Some(pk) => {
                let option_pk = Some(pk.0.to_vec());
                (pk, option_pk)
            }
            None => {
                // The official keyless handshake allows a missing signature.
                conn.send(&Message::new()).await?;
                return Ok(None);
            }
        };
        match timeout(READ_TIMEOUT, conn.next()).await? {
            Some(res) => {
                let bytes = res?;
                if let Ok(msg_in) = Message::parse_from_bytes(&bytes) {
                    if let Some(message::Union::SignedId(si)) = msg_in.union {
                        if let Ok((id, their_pk_b, signed_fp, kx_version)) =
                            decode_id_pk_dtls(&si.id, &sign_pk)
                        {
                            if id == peer_id {
                                // WebRTC only: bind the DTLS channel to the verified peer identity.
                                // webrtc-rs already bound the certificate to the remote SDP, so
                                // requiring the peer to have SIGNED that fingerprint defeats a
                                // rendezvous/relay MITM that swaps SDPs. Fail closed.
                                if is_webrtc {
                                    let actual_fp = conn.dtls_fingerprint(false).await.ok_or_else(
                                        || anyhow!("WebRTC DTLS fingerprint unavailable"),
                                    )?;
                                    if !dtls_fingerprint_bound(&signed_fp, &actual_fp) {
                                        bail!("WebRTC DTLS fingerprint not bound to peer identity (possible MITM)");
                                    }
                                }
                                let (asymmetric_value, symmetric_value, key) =
                                    create_symmetric_key_msg(their_pk_b);
                                // A WebRTC stream is encrypted by DTLS and takes no stream
                                // key of its own, split or not, so the pick says what runs: 0.
                                let picked = if is_webrtc {
                                    0
                                } else {
                                    hbb_common::tcp::kx_version_for(kx_version)
                                };
                                let mut msg_out = Message::new();
                                msg_out.set_public_key(PublicKey {
                                    asymmetric_value: asymmetric_value.clone(),
                                    symmetric_value,
                                    kx_version: picked,
                                    ..Default::default()
                                });
                                timeout(CONNECT_TIMEOUT, conn.send(&msg_out)).await??;
                                conn.set_negotiated_key(
                                    key,
                                    true,
                                    &hbb_common::tcp::KxTranscript {
                                        initiator_pk: &asymmetric_value,
                                        responder_pk: &their_pk_b,
                                        advertised: kx_version,
                                        picked,
                                    },
                                )?;
                            } else {
                                if require_valid_proof {
                                    bail!("handshake id mismatch (possible MITM)");
                                }
                                log::error!("Handshake failed: sign failure");
                                conn.send(&Message::new()).await?;
                            }
                        } else {
                            if require_valid_proof {
                                bail!("peer identity could not be verified (refusing unbound channel)");
                            }
                            // fall back to non-secure connection in case pk mismatch
                            log::info!("pk mismatch, fall back to non-secure");
                            let mut msg_out = Message::new();
                            msg_out.set_public_key(PublicKey::new());
                            conn.send(&msg_out).await?;
                        }
                    } else {
                        if require_valid_proof {
                            bail!("handshake received an unexpected message type");
                        }
                        log::error!("Handshake failed: invalid message type");
                        conn.send(&Message::new()).await?;
                    }
                } else {
                    if require_valid_proof {
                        bail!("handshake received a malformed message");
                    }
                    log::error!("Handshake failed: invalid message format");
                    conn.send(&Message::new()).await?;
                }
            }
            None => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof, "Reset by the peer",
                ).into());
            }
        }
        Ok(option_pk)
    }

    #[inline]
    #[cfg(feature = "flutter")]
    #[cfg(not(target_os = "ios"))]
    pub fn set_is_text_clipboard_required(b: bool) {
        CLIPBOARD_STATE.lock().unwrap().is_text_required = b;
    }

    #[inline]
    #[cfg(all(feature = "flutter", feature = "unix-file-copy-paste"))]
    pub fn set_is_file_clipboard_required(b: bool) {
        CLIPBOARD_STATE.lock().unwrap().is_file_required = b;
    }

    #[cfg(not(target_os = "ios"))]
    fn try_stop_clipboard() {
        // Serialize the last-session check and unsubscribe with a reconnect.
        let mut clipboard = CLIPBOARD_STATE.lock().unwrap();
        #[cfg(feature = "flutter")]
        if crate::flutter::sessions::has_connected_sessions_running(ConnType::DEFAULT_CONN) {
            return;
        }
        clipboard.running = false;
        #[cfg(not(target_os = "android"))]
        clipboard_listener::unsubscribe(Self::CLIENT_CLIPBOARD_NAME);
        #[cfg(all(feature = "unix-file-copy-paste", target_os = "linux"))]
        crate::clipboard::try_empty_clipboard_files(crate::clipboard::ClipboardSide::Client, 0);
        #[cfg(all(feature = "unix-file-copy-paste", target_os = "linux"))]
        clipboard::platform::unix::fuse::uninit_fuse_context(true);
    }

    // All desktop sessions in a process share one listener.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn try_start_clipboard(_client_clip_ctx: Option<ClientClipboardContext>) {
        let mut clipboard = CLIPBOARD_STATE.lock().unwrap();
        if clipboard.running {
            return;
        }

        let (events, receiver) = mpsc::channel();
        if let Err(e) =
            clipboard_listener::subscribe(Self::CLIENT_CLIPBOARD_NAME.to_owned(), events)
        {
            log::error!("Failed to subscribe clipboard listener: {}", e);
            return;
        }
        let generation = clipboard.start();
        std::thread::spawn(move || {
            let mut handler = ClientClipboardHandler {
                generation,
                ctx: None,
                #[cfg(not(feature = "flutter"))]
                client_clip_ctx: _client_clip_ctx,
            };
            while let Ok(event) = receiver.recv() {
                if !handler.is_current() {
                    break;
                }
                match event {
                    ClipboardEvent::Changed => handler.check_clipboard(true),
                    #[cfg(all(target_os = "linux", feature = "unix-file-copy-paste"))]
                    ClipboardEvent::InitialSelection => handler.check_clipboard(false),
                    ClipboardEvent::Stop => break,
                    ClipboardEvent::StopWithError(err) => {
                        log::error!("Clipboard listener stopped: {}", err);
                        break;
                    }
                }
            }
            CLIPBOARD_STATE.lock().unwrap().finish(generation);
        });
    }

    #[cfg(target_os = "android")]
    fn try_start_clipboard(_p: Option<()>) {
        let mut clipboard = CLIPBOARD_STATE.lock().unwrap();
        if clipboard.running {
            return;
        }
        let generation = clipboard.start();
        std::thread::spawn(move || loop {
            let required = {
                let state = CLIPBOARD_STATE.lock().unwrap();
                if !state.is_current(generation) {
                    return;
                }
                state.is_text_required
            };
            if required {
                if let Some(msg) = crate::clipboard::get_clipboards_msg(true) {
                    if CLIPBOARD_STATE.lock().unwrap().is_current(generation) {
                        crate::flutter::send_clipboard_msg(msg, false);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(CLIPBOARD_INTERVAL));
        });
    }
}

#[cfg(not(target_os = "ios"))]
impl ClipboardState {
    fn new() -> Self {
        Self {
            #[cfg(feature = "flutter")]
            is_text_required: true,
            #[cfg(all(feature = "flutter", feature = "unix-file-copy-paste"))]
            is_file_required: true,
            running: false,
            generation: 0,
        }
    }

    fn start(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.running = true;
        self.generation
    }

    fn is_current(&self, generation: u64) -> bool {
        self.running && self.generation == generation
    }

    #[cfg(not(target_os = "android"))]
    fn finish(&mut self, generation: u64) {
        if self.is_current(generation) {
            self.running = false;
        }
    }
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
#[test]
fn clipboard_worker_exit_cannot_disable_a_reconnected_session() {
    let mut state = ClipboardState::new();
    let old = state.start();
    state.running = false;
    let current = state.start();
    state.finish(old);
    assert!(state.is_current(current));
    assert!(!state.is_current(old));
    state.finish(current);
    assert!(!state.is_current(current));
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct ClientClipboardHandler {
    generation: u64,
    ctx: Option<crate::clipboard::ClipboardContext>,
    #[cfg(not(feature = "flutter"))]
    client_clip_ctx: Option<ClientClipboardContext>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl ClientClipboardHandler {
    fn is_current(&self) -> bool {
        CLIPBOARD_STATE.lock().unwrap().is_current(self.generation)
    }

    fn is_text_required(&self) -> bool {
        #[cfg(feature = "flutter")]
        {
            CLIPBOARD_STATE.lock().unwrap().is_text_required
        }
        #[cfg(not(feature = "flutter"))]
        {
            self.client_clip_ctx
                .as_ref()
                .map(|ctx| ctx.cfg.is_text_clipboard_required())
                .unwrap_or(false)
        }
    }

    #[cfg(feature = "unix-file-copy-paste")]
    fn is_file_required(&self) -> bool {
        #[cfg(feature = "flutter")]
        {
            CLIPBOARD_STATE.lock().unwrap().is_file_required
        }
        #[cfg(not(feature = "flutter"))]
        {
            self.client_clip_ctx
                .as_ref()
                .map(|ctx| ctx.cfg.is_file_clipboard_required())
                .unwrap_or(false)
        }
    }

    fn check_clipboard(&mut self, check_text: bool) {
        #[cfg(feature = "unix-file-copy-paste")]
        if self.is_file_required() {
            if let Some(urls) = check_clipboard_files(&mut self.ctx, ClipboardSide::Client, false) {
                if !urls.is_empty() && self.is_current() {
                    #[cfg(target_os = "macos")]
                    if crate::clipboard::is_file_url_set_by_rustdesk(&urls) {
                        return;
                    }
                    match clipboard::platform::unix::serv_files::sync_files(&urls) {
                        Ok(()) if self.is_current() => {
                            let msg = crate::clipboard_file::clip_2_msg(
                                unix_file_clip::get_format_list(),
                            );
                            self.send_msg(msg, true);
                        }
                        Ok(()) => {}
                        Err(e) => log::error!("Failed to sync clipboard files: {}", e),
                    }
                    return;
                }
            }
        }
        if check_text && self.is_text_required() {
            if let Some(msg) = check_clipboard(&mut self.ctx, ClipboardSide::Client, false) {
                if self.is_current() {
                    self.send_msg(msg, false);
                }
            }
        }
    }

    #[inline]
    #[cfg(feature = "flutter")]
    fn send_msg(&self, msg: Message, _is_file: bool) {
        crate::flutter::send_clipboard_msg(msg, _is_file);
    }

    #[cfg(not(feature = "flutter"))]
    fn send_msg(&self, msg: Message, _is_file: bool) {
        if let Some(ctx) = &self.client_clip_ctx {
            #[cfg(feature = "unix-file-copy-paste")]
            if _is_file {
                if ctx.is_file_supported {
                    let _ = ctx.tx.send(Data::Message(msg));
                }
                return;
            }

            let pi = ctx.cfg.lc.read().unwrap().peer_info.clone();
            if let Some(pi) = pi.as_ref() {
                if let Some(message::Union::MultiClipboards(multi_clipboards)) = &msg.union {
                    use crate::clipboard::{clipboard_delivery, ClipboardDelivery};
                    if let ClipboardDelivery::Legacy(text) = clipboard_delivery(
                        &pi.version,
                        &pi.platform,
                        multi_clipboards,
                    ) {
                        if let Some(msg_out) = text {
                            let _ = ctx.tx.send(Data::Message(msg_out));
                        }
                        return;
                    }
                }
            }
            let _ = ctx.tx.send(Data::Message(msg));
        }
    }
}

/// Audio handler for the [`Client`].
#[derive(Default)]
pub struct AudioHandler {
    audio_decoder: Option<(AudioDecoder, Vec<f32>)>,
    #[cfg(target_os = "linux")]
    simple: Option<psimple::Simple>,
    #[cfg(not(target_os = "linux"))]
    audio_buffer: AudioBuffer,
    #[cfg(not(target_os = "linux"))]
    audio_resampler: Option<crate::audio_resampler::AudioResampler>,
    sample_rate: (u32, u32),
    #[cfg(not(target_os = "linux"))]
    audio_stream: Option<Box<dyn StreamTrait>>,
    channels: u16,
    #[cfg(not(target_os = "linux"))]
    device_channel: u16,
    #[cfg(not(target_os = "linux"))]
    playback_status: Arc<audio_playback::AudioPlaybackStatus>,
    #[cfg(target_os = "windows")]
    playback_recovery: audio_playback_recovery::PlaybackRecovery,
}

#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy)]
struct DecodedAudioConfig {
    sample_rate: u32,
    input_channels: u16,
    output_channels: u16,
}

#[cfg(not(target_os = "linux"))]
fn create_audio_resampler(
    input_rate: u32,
    output_rate: u32,
    channels: u16,
) -> ResultType<Option<crate::audio_resampler::AudioResampler>> {
    if input_rate == output_rate {
        return Ok(None);
    }
    Ok(Some(crate::audio_resampler::AudioResampler::new(
        crate::audio_resampler::AudioResamplerConfig {
            input_rate,
            output_rate,
            channels,
        },
    )?))
}

#[cfg(not(target_os = "linux"))]
fn prepare_decoded_audio<'a>(
    input: &'a [f32],
    resampler: Option<&mut crate::audio_resampler::AudioResampler>,
    config: DecodedAudioConfig,
) -> Result<std::borrow::Cow<'a, [f32]>, crate::audio_resampler::AudioResamplerError> {
    let mut output = match resampler {
        Some(resampler) => resampler.process(input)?,
        None if config.input_channels == config.output_channels => {
            return Ok(std::borrow::Cow::Borrowed(input));
        }
        None => input.to_owned(),
    };
    if config.input_channels != config.output_channels {
        output = crate::audio_rechannel(
            output,
            config.sample_rate,
            config.sample_rate,
            config.input_channels,
            config.output_channels,
        );
    }
    Ok(std::borrow::Cow::Owned(output))
}

#[cfg(not(target_os = "linux"))]
struct AudioBuffer {
    samples: Arc<Mutex<ringbuf::HeapRb<f32>>>,
    samples_per_second: usize,
    channels: usize,
    occupancy: [usize; 30],
    measured_since: std::time::Instant,
    discontinuity: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(not(target_os = "linux"))]
impl Default for AudioBuffer {
    fn default() -> Self {
        Self {
            samples: Arc::new(Mutex::new(ringbuf::HeapRb::new(
                48000 * 2 * AUDIO_BUFFER_MS / 1000,
            ))),
            samples_per_second: 48000 * 2,
            channels: 2,
            occupancy: [0; 30],
            measured_since: std::time::Instant::now(),
            discontinuity: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl AudioBuffer {
    fn resize(&mut self, sample_rate: usize, channels: usize) {
        let samples_per_second = sample_rate * channels;
        // The playback writer rejects invalid formats before playback starts.
        if samples_per_second == 0
            || (self.samples_per_second == samples_per_second && self.channels == channels)
        {
            return;
        }
        let capacity = samples_per_second * AUDIO_BUFFER_MS / 1000;
        *self.samples.lock().unwrap() = ringbuf::HeapRb::new(capacity);
        self.samples_per_second = samples_per_second;
        self.channels = channels;
        self.occupancy.fill(0);
        self.measured_since = std::time::Instant::now();
    }

    fn try_shrink(&mut self, having: usize) {
        // Each session measures its own queue in 100 ms buckets.
        let bucket = (having * 10 / self.samples_per_second).min(self.occupancy.len() - 1);
        self.occupancy[bucket] += 1;
        if self.measured_since.elapsed() < Duration::from_secs(12) {
            return;
        }
        self.measured_since = std::time::Instant::now();

        // Remove at most a quarter of the modal queue depth. The low water
        // mark limits the cut when playback occasionally catches up.
        let history = std::mem::take(&mut self.occupancy);
        let low = history.iter().position(|&n| n > 0).unwrap_or_default();
        let mode = (0..history.len())
            .rev()
            .max_by_key(|&i| history[i])
            .unwrap_or_default();
        if mode < 6 {
            return;
        }
        let depth = mode.min((low * 2 / 3) * 4);
        let skip = self.samples_per_second * depth / 40 / self.channels * self.channels;
        let mut lock = self.samples.lock().unwrap();
        if skip > 0 && lock.occupied_len() > skip * 3 {
            lock.skip(skip);
            let generation = self.signal_discontinuity();
            drop(lock);
            log::debug!("Audio backlog trimmed: samples={skip}, generation={generation}");
        }
    }

    /// The caller must hold the PCM buffer lock while signaling the discard.
    fn signal_discontinuity(&self) -> usize {
        self.discontinuity
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .wrapping_add(1)
    }

    fn append_pcm(&mut self, buffer: &[f32]) {
        let mut lock = self.samples.lock().unwrap();
        let cap = lock.capacity();
        let having = lock.occupied_len() + buffer.len();
        lock.push_slice_overwrite(buffer);
        let discard = (having > cap).then(|| (having - cap, self.signal_discontinuity()));
        let occupied = lock.occupied_len();
        drop(lock);
        if let Some((discarded, generation)) = discard {
            hbb_common::throttled_log!(
                audio_playback::AUDIO_PLAYBACK_LOG_INTERVAL,
                debug,
                "Audio buffer capacity discard: samples={discarded}, generation={generation}"
            );
        }
        self.try_shrink(occupied);
    }
}

impl AudioHandler {
    #[cfg(target_os = "linux")]
    fn start_audio(&mut self, format0: AudioFormat) -> ResultType<()> {
        use psimple::Simple;
        use pulse::sample::{Format, Spec};
        use pulse::stream::Direction;

        let spec = Spec {
            format: Format::F32le,
            channels: format0.channels as _,
            rate: format0.sample_rate as _,
        };
        if !spec.is_valid() {
            bail!("Invalid audio format");
        }

        self.simple = Some(Simple::new(
            None,                   // Use the default server
            &crate::get_app_name(), // Our application’s name
            Direction::Playback,    // We want a playback stream
            None,                   // Use the default device
            "playback",             // Description of our stream
            &spec,                  // Our sample format
            None,                   // Use default channel map
            None,                   // Use default buffering attributes
        )?);
        self.sample_rate = (format0.sample_rate, format0.sample_rate);
        Ok(())
    }

    /// Start the audio playback.
    #[cfg(not(target_os = "linux"))]
    fn start_audio(&mut self, format0: AudioFormat) -> ResultType<()> {
        let device = AUDIO_HOST
            .default_output_device()
            .with_context(|| "Failed to get default output device")?;
        log::info!(
            "Using default output device: \"{}\"",
            device.name().unwrap_or("".to_owned())
        );
        let config = device.default_output_config().map_err(|e| anyhow!(e))?;
        let sample_format = config.sample_format();
        log::info!("Default output format: {:?}", config);
        log::info!("Remote input format: {:?}", format0);
        #[allow(unused_mut)]
        let mut config: StreamConfig = config.into();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            // this makes ios and android audio output not work
            config.buffer_size = cpal::BufferSize::Fixed(64);
        }

        self.sample_rate = (format0.sample_rate, config.sample_rate.0);
        let audio_resampler = create_audio_resampler(
            format0.sample_rate, config.sample_rate.0, format0.channels as _,
        )?;
        let mut build_output_stream = |config: StreamConfig| match sample_format {
            cpal::SampleFormat::I8 => self.build_output_stream::<i8>(&config, &device),
            cpal::SampleFormat::I16 => self.build_output_stream::<i16>(&config, &device),
            cpal::SampleFormat::I32 => self.build_output_stream::<i32>(&config, &device),
            cpal::SampleFormat::I64 => self.build_output_stream::<i64>(&config, &device),
            cpal::SampleFormat::U8 => self.build_output_stream::<u8>(&config, &device),
            cpal::SampleFormat::U16 => self.build_output_stream::<u16>(&config, &device),
            cpal::SampleFormat::U32 => self.build_output_stream::<u32>(&config, &device),
            cpal::SampleFormat::U64 => self.build_output_stream::<u64>(&config, &device),
            cpal::SampleFormat::F32 => self.build_output_stream::<f32>(&config, &device),
            cpal::SampleFormat::F64 => self.build_output_stream::<f64>(&config, &device),
            f => bail!("unsupported audio format: {:?}", f),
        };
        if config.channels > format0.channels as _ {
            let no_rechannel_config = StreamConfig {
                channels: format0.channels as _,
                ..config.clone()
            };
            if let Err(_) = build_output_stream(no_rechannel_config) {
                build_output_stream(config)?;
            }
        } else {
            build_output_stream(config)?;
        }
        self.audio_resampler = audio_resampler;

        Ok(())
    }

    /// Handle audio format and create an audio decoder.
    pub fn handle_format(&mut self, f: AudioFormat) {
        self.handle_format_with_start(f, Self::start_audio);
    }

    fn handle_format_with_start(
        &mut self,
        f: AudioFormat,
        start: impl FnOnce(&mut Self, AudioFormat) -> ResultType<()>,
    ) {
        if !is_supported_audio_channel_count(f.channels) {
            log::error!("Unsupported audio channel count: {}", f.channels);
            return;
        }
        match AudioDecoder::new(f.sample_rate, if f.channels > 1 { Stereo } else { Mono }) {
            Ok(d) => {
                #[cfg(target_os = "windows")]
                let playback_failed = self.cancel_pending_playback();
                #[cfg(target_os = "linux")]
                let keep_existing_stream = self.simple.is_some()
                    && self.sample_rate.0 == f.sample_rate
                    && u32::from(self.channels) == f.channels;
                #[cfg(not(target_os = "linux"))]
                let keep_existing_stream = self.audio_stream.is_some()
                    && self.sample_rate.0 == f.sample_rate
                    && u32::from(self.channels) == f.channels;
                let buffer = vec![0.; f.sample_rate as usize * f.channels as usize];
                #[cfg(not(target_os = "linux"))]
                let mut previous = std::mem::take(self);
                #[cfg(target_os = "windows")]
                self.prepare_playback(&f);
                self.audio_decoder = Some((d, buffer));
                self.channels = f.channels as _;
                let result = start(self, f);
                #[cfg(target_os = "windows")]
                let keep_existing_stream = keep_existing_stream
                    && !playback_failed
                    && !previous.playback_recovery.report_pending();
                #[cfg(not(target_os = "linux"))]
                if result.is_err() && keep_existing_stream {
                    // The restarted capture has new Opus history even when output startup fails.
                    previous.audio_decoder = self.audio_decoder.take();
                    *self = previous;
                    self.handle_audio_start_result(result, true);
                    return;
                }
                #[cfg(target_os = "windows")]
                self.finish_playback_replacement(result, keep_existing_stream.then_some(previous));
                #[cfg(not(target_os = "windows"))]
                self.handle_audio_start_result(result, keep_existing_stream);
            }
            Err(err) => {
                log::error!("Failed to create audio decoder: {}", err);
            }
        }
    }

    fn handle_audio_start_result(&mut self, result: ResultType<()>, keep_existing_stream: bool) {
        if let Err(error) = result {
            if keep_existing_stream {
                log::error!(
                    "Failed to replace audio playback stream; keeping the existing compatible stream: {error:#}"
                );
            } else {
                *self = Self::default();
                log::error!("Failed to start audio playback: {error:#}");
            }
        }
    }

    /// Handle audio frame and play it.
    #[inline]
    pub fn handle_frame(&mut self, frame: AudioFrame) {
        #[cfg(not(target_os = "linux"))]
        self.playback_status.report_errors();
        #[cfg(not(target_os = "linux"))]
        if self.audio_stream.is_none()
            || !self
                .playback_status
                .ready
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        #[cfg(target_os = "linux")]
        if self.simple.is_none() {
            log::trace!("PulseAudio simple binding does not exists");
            return;
        }
        self.audio_decoder.as_mut().map(|(d, buffer)| {
            let decoded_frames = match d.decode_float(&frame.data, buffer, false) {
                Ok(decoded_frames) => decoded_frames,
                Err(error) => {
                    log::warn!("Failed to decode audio frame: {error:?}");
                    return;
                }
            };
            let channels = self.channels;
            let n = decoded_frames * channels as usize;
            #[cfg(not(target_os = "linux"))]
            {
                let config = DecodedAudioConfig {
                    sample_rate: self.sample_rate.1,
                    input_channels: self.channels,
                    output_channels: self.device_channel,
                };
                let buffer = match prepare_decoded_audio(
                    &buffer[0..n],
                    self.audio_resampler.as_mut(),
                    config,
                ) {
                    Ok(output) => output,
                    Err(error) => {
                        log::error!("Failed to resample decoded audio: {error:#}");
                        return;
                    }
                };
                self.audio_buffer.append_pcm(&buffer);
            }
            #[cfg(target_os = "linux")]
            {
                let data_u8 =
                    unsafe { std::slice::from_raw_parts::<u8>(buffer.as_ptr() as _, n * 4) };
                self.simple.as_mut().map(|x| x.write(data_u8));
            }
        });
    }

    /// Build audio output stream for current device.
    #[cfg(not(target_os = "linux"))]
    fn build_output_stream<T: cpal::Sample + cpal::SizedSample + cpal::FromSample<f32>>(
        &mut self,
        config: &StreamConfig,
        device: &Device,
    ) -> ResultType<()> {
        self.device_channel = config.channels;
        #[cfg(target_os = "windows")]
        let err_fn = self.playback_recovery.new_error_callback();
        #[cfg(not(target_os = "windows"))]
        let err_fn = move |err| {
            // too many errors, will improve later
            log::trace!("an error occurred on stream: {}", err);
        };
        self.audio_buffer
            .resize(config.sample_rate.0 as _, config.channels as _);
        let audio_buffer = self.audio_buffer.samples.clone();
        let discontinuity_generation = self.audio_buffer.discontinuity.clone();
        let mut playback_writer = audio_playback::AudioPlaybackWriter::new(
            audio_playback::AudioPlaybackConfig {
                sample_rate: config.sample_rate.0,
                channels: config.channels as usize,
            },
            audio_buffer,
            discontinuity_generation,
        )?;
        let playback_status = playback_writer.status.clone();
        let timeout = None;
        let stream = device.build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                playback_writer.write_output(data);
            },
            err_fn,
            timeout,
        )?;
        stream.play()?;
        self.audio_stream = Some(Box::new(stream));
        self.playback_status = playback_status;
        Ok(())
    }
}

fn is_supported_audio_channel_count(channels: u32) -> bool {
    (1..=2).contains(&channels)
}

#[cfg(test)]
mod audio_format_tests {
    use super::is_supported_audio_channel_count;

    #[test]
    fn only_mono_and_stereo_are_supported() {
        assert!(is_supported_audio_channel_count(1));
        assert!(is_supported_audio_channel_count(2));
        assert!(!is_supported_audio_channel_count(0));
        assert!(!is_supported_audio_channel_count(u32::MAX));
    }

    #[test]
    fn failed_audio_start_discards_format_state() {
        use super::{anyhow, AudioDecoder, AudioHandler, Stereo};

        const SAMPLE_RATE: u32 = 48_000;
        const CHANNELS: u16 = 2;
        let decoder = AudioDecoder::new(SAMPLE_RATE, Stereo).unwrap();
        let mut handler = AudioHandler {
            audio_decoder: Some((decoder, Vec::new())),
            sample_rate: (SAMPLE_RATE, SAMPLE_RATE),
            channels: CHANNELS,
            ..Default::default()
        };

        handler.handle_audio_start_result(Err(anyhow!("Injected playback startup failure")), false);

        assert!(handler.audio_decoder.is_none());
        assert_eq!(handler.channels, 0);
        assert_eq!(handler.sample_rate, (0, 0));
    }
}

/// Video handler for the [`Client`].
pub struct VideoHandler {
    decoder: Decoder,
    pub rgb: ImageRgb,
    pub texture: ImageTexture,
    recorder: Option<Recorder>,
    _display: usize, // useful for debug
    fail_counter: usize,
    first_frame: bool,
}

impl VideoHandler {
    #[cfg(feature = "flutter")]
    pub fn get_adapter_luid() -> Option<i64> {
        crate::flutter::get_adapter_luid()
    }

    #[cfg(not(feature = "flutter"))]
    pub fn get_adapter_luid() -> Option<i64> {
        None
    }

    /// Create a new video handler.
    pub fn new(format: CodecFormat, _display: usize) -> Self {
        let luid = Self::get_adapter_luid();
        log::info!("new video handler for display #{_display}, format: {format:?}, luid: {luid:?}");
        let rgba_format =
            if cfg!(feature = "flutter") && (cfg!(windows) || cfg!(target_os = "linux")) {
                ImageFormat::ABGR
            } else {
                ImageFormat::ARGB
            };
        VideoHandler {
            decoder: Decoder::new(format, luid),
            rgb: ImageRgb::new(rgba_format, crate::get_dst_align_rgba()),
            texture: Default::default(),
            recorder: None,
            _display,
            fail_counter: 0,
            first_frame: true,
        }
    }

    /// Handle a new video frame.
    #[inline]
    pub fn handle_frame(
        &mut self,
        vf: &VideoFrame,
        pixelbuffer: &mut bool,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        let format = CodecFormat::from(vf);
        if format != self.decoder.format() {
            self.reset(Some(format));
        }
        if vf.has_av1_page() {
            *pixelbuffer = true;
            if self.recorder.is_some()
                || crate::av1_page::render(vf.av1_page(), &mut self.rgb, &mut self.decoder).is_none()
            {
                // The queue discards dependent frames and requests a normal key.
                self.first_frame = true;
                return Err(anyhow!("AV1 page requires a regular keyframe"));
            }
            self.first_frame = false;
            self.fail_counter = 0;
            *chroma = Some(Chroma::I444);
            return Ok(true);
        }
        match &vf.union {
            Some(frame) => {
                let res = self.decoder.handle_video_frame(
                    frame,
                    &mut self.rgb,
                    &mut self.texture,
                    pixelbuffer,
                    chroma,
                );
                if res.as_ref().is_ok_and(|x| *x) {
                    self.fail_counter = 0;
                } else {
                    if self.fail_counter < usize::MAX {
                        if self.first_frame && self.fail_counter < MAX_DECODE_FAIL_COUNTER {
                            log::trace!("decode first frame failed");
                            self.fail_counter = MAX_DECODE_FAIL_COUNTER;
                        } else {
                            self.fail_counter += 1;
                        }
                        hbb_common::throttled_log!(
                            Duration::from_secs(5),
                            warn,
                            "Failed to handle video frame, fail counter: {}",
                            self.fail_counter
                        );
                    }
                }
                self.first_frame = false;
                res
            }
            _ => Ok(false),
        }
    }

    pub fn reset(&mut self, format: Option<CodecFormat>) {
        self.replace_decoder(
            format.unwrap_or(self.decoder.format()),
            Self::get_adapter_luid(),
        );
    }

    fn replace_decoder(&mut self, format: CodecFormat, luid: Option<i64>) {
        log::info!(
            "reset video handler for display #{}, format: {format:?}",
            self._display
        );
        #[cfg(target_os = "macos")]
        self.rgb.set_align(crate::get_dst_align_rgba());
        self.install_decoder(Decoder::new(format, luid));
    }

    fn install_decoder(&mut self, decoder: Decoder) -> Decoder {
        self.texture = Default::default();
        self.fail_counter = 0;
        self.first_frame = true;
        std::mem::replace(&mut self.decoder, decoder)
    }

    /// Start or stop screen record.
    pub fn record_screen(
        &mut self,
        start: bool,
        id: String,
        display_idx: usize,
        camera: bool,
    ) -> ResultType<()> {
        if !start {
            self.recorder = None;
        } else if self.recorder.is_none() {
            self.recorder = Some(Recorder::new(RecorderContext {
                server: false,
                id,
                dir: crate::ui_interface::video_save_directory(false),
                display_idx,
                camera,
                tx: None,
            })?);
        }
        Ok(())
    }
}

// The source of sent password
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum PasswordSource {
    PersonalAb(Vec<u8>),
    SharedAb(String),
    Undefined,
}

impl Default for PasswordSource {
    fn default() -> Self {
        PasswordSource::Undefined
    }
}

impl PasswordSource {
    // Whether the password is personal ab password
    pub fn is_personal_ab(&self, password: &[u8]) -> bool {
        if password.is_empty() {
            return false;
        }
        match self {
            PasswordSource::PersonalAb(p) => p == password,
            _ => false,
        }
    }

    // Whether the password is shared ab password
    pub fn is_shared_ab(&self, password: &[u8], hash: &Hash) -> bool {
        if password.is_empty() {
            return false;
        }
        match self {
            PasswordSource::SharedAb(p) => Self::equal(p, password, hash),
            _ => false,
        }
    }

    //  Whether the password equals to the connected password
    fn equal(password: &str, connected_password: &[u8], hash: &Hash) -> bool {
        let mut hasher = Sha256::new();
        hasher.update(password);
        hasher.update(&hash.salt);
        let res = hasher.finalize();
        connected_password[..] == res[..]
    }
}

#[derive(Serialize, Deserialize)]
struct ConnToken {
    peer: String,
    scope: Option<String>,
    password: Vec<u8>,
    password_source: PasswordSource,
    session_id: u64,
}

/// Login config handler for [`Client`].
#[derive(Default)]
pub struct LoginConfigHandler {
    id: String,
    pub conn_type: ConnType,
    pub is_terminal_admin: bool,
    // A command invocation owns its terminal and cannot resume a GUI session.
    pub(crate) terminal_one_shot: bool,
    // A CLI session outside the desktop account cannot use its saved credentials.
    pub(crate) cli_identity: Option<String>,
    hash: Hash,
    password: Vec<u8>, // remember password for reconnect
    pub remember: bool,
    remember_input: bool,
    login_method: login_method::LoginMethod,
    config: PeerConfig,
    pub port_forward: (String, i32),
    /// This login's `multiplex`, filled with `port_forward` under the turn
    /// lock. `port_forward_mux` says whether a mapping probes for the tunnel;
    /// one the probe latched to the raw pipe logs in without asking, so an
    /// upgraded peer keeps giving it the raw pipe.
    pub(crate) port_forward_multiplex: bool,
    /// Set once per window, before its mappings start: every accept's claim
    /// reads it.
    pub(crate) port_forward_mux: bool,
    /// Held by a port-forward mapping from filling `port_forward` and `hash`
    /// until its login is built from them; a window's mappings log in
    /// concurrently.
    pub(crate) port_forward_login_turn: Arc<hbb_common::tokio::sync::Mutex<()>>,
    pub version: i64,
    features: Option<Features>,
    pub session_id: u64, // used for local <-> server communication
    pub supported_encoding: SupportedEncoding,
    restarting_remote_device: bool,
    // Start time of the restart grace window. On Windows the peer may briefly
    // reconnect before the real reboot disconnect.
    restart_remote_device_at: Option<Instant>,
    // Only the peer preference persists across reconnects. Proxy and WebSocket are local settings.
    pub peer_relay: bool,
    pub direct: Option<bool>,
    pub received: bool,
    switch_uuid: Option<String>,
    #[cfg(feature = "flutter")]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    switch_back_allowed: bool,
    pub save_ab_password_to_recent: bool, // true: connected with ab password
    pub other_server: Option<(String, String, String)>,
    pub custom_fps: Arc<Mutex<Option<usize>>>,
    pub adapter_luid: Option<i64>,
    pub mark_unsupported: Vec<CodecFormat>,
    pub selected_windows_session_id: Option<u32>,
    pub peer_info: Option<PeerInfo>,
    password_source: PasswordSource, // where the sent password comes from
    shared_password: Option<String>, // Store the shared password
    pub enable_trusted_devices: bool,
    pub record_state: bool,
    pub record_permission: bool,
}

impl Deref for LoginConfigHandler {
    type Target = PeerConfig;

    fn deref(&self) -> &Self::Target {
        &self.config
    }
}

impl LoginConfigHandler {
    pub(crate) fn set_hash(&mut self, hash: Hash) {
        self.hash = hash;
    }

    /// Initialize the login config handler.
    ///
    /// # Arguments
    ///
    /// * `id` - id of peer
    /// * `conn_type` - Connection type enum.
    pub fn initialize(
        &mut self,
        id: String,
        conn_type: ConnType,
        switch_uuid: Option<String>,
        mut force_relay: bool,
        adapter_luid: Option<i64>,
        shared_password: Option<String>,
        conn_token: Option<String>,
        login_method: &str,
    ) {
        self.other_server = None;
        let mut id = id;
        if id.contains("@") {
            let mut v = id.split("@");
            let raw_id: &str = v.next().unwrap_or_default();
            let mut server_key = v.next().unwrap_or_default().split('?');
            let server = server_key.next().unwrap_or_default();
            let args = server_key.next().unwrap_or_default();
            let key = if server == PUBLIC_SERVER {
                config::RS_PUB_KEY.to_owned()
            } else {
                let mut args_map: HashMap<String, &str> = HashMap::new();
                for arg in args.split('&') {
                    if let Some(kv) = arg.find('=') {
                        let k = arg[0..kv].to_lowercase();
                        let v = &arg[kv + 1..];
                        args_map.insert(k, v);
                    }
                }
                let key = args_map.remove("key").unwrap_or_default();
                key.to_owned()
            };

            // here we can check <id>/r@server
            let real_id = crate::ui_interface::handle_relay_id(raw_id).to_string();
            if real_id != raw_id {
                force_relay = true;
            }
            self.other_server = Some((real_id.clone(), server.to_owned(), key));
            id = format!("{real_id}@{server}");
        } else {
            let real_id = crate::ui_interface::handle_relay_id(&id);
            if real_id != id {
                force_relay = true;
                id = real_id.to_owned();
            }
        }

        self.id = id;
        self.conn_type = conn_type;
        self.login_method = Default::default();
        if !login_method.is_empty() && !self.set_login_method(login_method) {
            log::warn!("Failed to initialize login method: {}", login_method);
        }
        let config = if self.cli_identity.is_none() {
            let mut config = PeerConfig::load(&self.id);
            crate::geodomdesk_recent::apply_settings(&self.id, &mut config);
            config
        } else {
            PeerConfig::default()
        };
        self.remember = !config.password.is_empty();
        self.remember_input = false;
        self.config = config;

        // A child window can open after an account switch. Reuse the local handoff
        // only for the same device in the profile that issued it.
        let token = conn_token
            .and_then(|raw| serde_json::from_str::<ConnToken>(&raw).ok())
            .filter(|t| self.accepts_token(t));
        self.session_id = if let Some(token) = token {
            self.password = token.password;
            self.password_source = token.password_source;
            token.session_id
        } else {
            self.password.clear();
            self.password_source = Default::default();
            rand::random::<u64>().max(1)
        };
        self.supported_encoding = Default::default();
        self.clear_restarting_remote_device();
        self.peer_relay =
            config::option2bool("force-always-relay", &self.get_option("force-always-relay"))
                || force_relay;
        if let Some((real_id, server, key)) = &self.other_server {
            let other_server_key = self.get_option("other-server-key");
            if !other_server_key.is_empty() && key.is_empty() {
                self.other_server = Some((real_id.to_owned(), server.to_owned(), other_server_key));
            }
        }

        self.direct = None;
        self.received = false;
        #[cfg(feature = "flutter")]
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            self.switch_back_allowed = false;
        }
        self.switch_uuid = switch_uuid;
        self.adapter_luid = adapter_luid;
        self.selected_windows_session_id = None;
        self.shared_password = shared_password;
        self.record_state = false;
        self.record_permission = true;

        // `std::env::remove_var("IS_TERMINAL_ADMIN");` is called in `session_add_sync()` - `flutter_ffi.rs`.
        let is_terminal_admin = conn_type == ConnType::TERMINAL
            && std::env::var("IS_TERMINAL_ADMIN").map_or(false, |v| v == "Y");
        self.is_terminal_admin = is_terminal_admin;
    }

    #[cfg(feature = "flutter")]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn allow_switch_back_once(&mut self) {
        self.switch_back_allowed = true;
    }

    #[cfg(feature = "flutter")]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn consume_switch_back_permission(&mut self) -> bool {
        if self.switch_back_allowed {
            self.switch_back_allowed = false;
            true
        } else {
            false
        }
    }

    pub fn should_auto_login(&self) -> String {
        if !self.lock_after_session_end.v
            || self.get_option("auto-login").is_empty()
            || get_builtin_option(keys::OPTION_HIDE_TOOLBAR_OS_PASSWORD) == "Y"
        {
            return String::new();
        }
        self.get_option("os-password")
    }

    /// Load [`PeerConfig`].
    pub fn load_config(&self) -> PeerConfig {
        debug_assert!(self.id.len() > 0);
        if self.uses_current_profile() {
            let config = PeerConfig::load(&self.id);
            if config.loaded_scope == self.config.loaded_scope {
                return config;
            }
        }
        self.config.clone()
    }

    pub(crate) fn uses_current_profile(&self) -> bool {
        self.cli_identity.is_none() && self.config.is_current_scope()
    }

    fn account_changed(&self) -> bool {
        // Explicit CLI logins have their own credentials and no desktop profile.
        self.cli_identity.is_none() && !self.config.is_current_scope()
    }

    fn accepts_token(&self, token: &ConnToken) -> bool {
        self.uses_current_profile()
            && token.peer == self.id
            && token.scope == self.config.loaded_scope
            && token.session_id != 0
    }

    /// Save a [`PeerConfig`] into the handler.
    ///
    /// # Arguments
    ///
    /// * `config` - [`PeerConfig`] to save.
    pub fn save_config(&mut self, config: PeerConfig) {
        if self.cli_identity.is_none() {
            config.store(&self.id);
        }
        self.config = config;
    }

    /// Set an option for handler's [`PeerConfig`].
    ///
    /// # Arguments
    ///
    /// * `k` - key of option
    /// * `v` - value of option
    pub fn set_option(&mut self, k: String, v: String) {
        let mut config = self.load_config();
        if v == self.get_option(&k) {
            return;
        }
        crate::geodomdesk_recent::mark_preference(&mut config, &k);
        config.options.insert(k, v);
        self.save_config(config);
    }

    //to-do: too many dup code below.

    /// Save view style to the current config.
    ///
    /// # Arguments
    ///
    /// * `value` - The view style to be saved.
    pub fn save_view_style(&mut self, value: String) {
        let mut config = self.load_config();
        config.view_style = value;
        self.save_config(config);
    }

    /// Save keyboard mode to the current config.
    ///
    /// # Arguments
    ///
    /// * `value` - The view style to be saved.
    pub fn save_keyboard_mode(&mut self, value: String) {
        let mut config = self.load_config();
        config.keyboard_mode = value;
        self.save_config(config);
    }

    /// Save reverse mouse wheel ("", "Y") to the current config.
    ///
    /// # Arguments
    ///
    /// * `value` - The reverse mouse wheel ("", "Y").
    pub fn save_reverse_mouse_wheel(&mut self, value: String) {
        let mut config = self.load_config();
        config.reverse_mouse_wheel = value;
        self.save_config(config);
    }

    /// Save "displays_as_individual_windows" ("", "Y") to the current config.
    ///
    /// # Arguments
    ///
    /// * `value` - The "displays_as_individual_windows" value ("", "Y").
    pub fn save_displays_as_individual_windows(&mut self, value: String) {
        let mut config = self.load_config();
        config.displays_as_individual_windows = value;
        self.save_config(config);
    }

    /// Save "use_all_my_displays_for_the_remote_session" ("", "Y") to the current config.
    ///
    /// # Arguments
    ///
    /// * `value` - The "use_all_my_displays_for_the_remote_session" value ("", "Y").
    pub fn save_use_all_my_displays_for_the_remote_session(&mut self, value: String) {
        let mut config = self.load_config();
        config.use_all_my_displays_for_the_remote_session = value;
        self.save_config(config);
    }

    /// Save scroll style to the current config.
    ///
    /// # Arguments
    ///
    /// * `value` - The scroll style to be saved.
    pub fn save_scroll_style(&mut self, value: String) {
        let mut config = self.load_config();
        crate::geodomdesk_recent::mark_preference(&mut config, "scroll_style");
        config.scroll_style = value;
        self.save_config(config);
    }

    /// Save edge scroll edge thickness to the current config.
    ///
    /// # Arguments
    ///
    /// * `value` - The edge thickness to be saved.
    pub fn save_edge_scroll_edge_thickness(&mut self, value: i32) {
        let mut config = self.load_config();
        config.edge_scroll_edge_thickness = value;
        self.save_config(config);
    }

    /// Set a ui config of flutter for handler's [`PeerConfig`].
    ///
    /// # Arguments
    ///
    /// * `k` - key of option
    /// * `v` - value of option
    pub fn save_ui_flutter(&mut self, k: String, v: String) {
        let mut config = self.load_config();
        if v.is_empty() {
            config.ui_flutter.remove(&k);
        } else {
            config.ui_flutter.insert(k, v);
        }
        self.save_config(config);
    }

    pub fn set_direct_failure(&mut self, value: i32) {
        let mut config = self.load_config();
        config.direct_failures = value;
        self.save_config(config);
    }

    /// Get a ui config of flutter for handler's [`PeerConfig`].
    /// Return String if the option is found, otherwise return "".
    ///
    /// # Arguments
    ///
    /// * `k` - key of option
    pub fn get_ui_flutter(&self, k: &str) -> String {
        if let Some(v) = self.config.ui_flutter.get(k) {
            v.clone()
        } else {
            "".to_owned()
        }
    }

    /// Toggle an option in the handler.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the option to toggle.
    ///
    // It's Ok to check the option empty in this function.
    // `toggle_option()` is only called in a session.
    // Custom client advanced settings will not effect this function.
    pub fn toggle_option(&mut self, name: String) -> Option<Message> {
        let mut option = OptionMessage::default();
        let mut config = self.load_config();
        if name == "show-remote-cursor" {
            config.show_remote_cursor.v = !config.show_remote_cursor.v;
            option.show_remote_cursor = (if config.show_remote_cursor.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == "follow-remote-cursor" {
            config.follow_remote_cursor.v = !config.follow_remote_cursor.v;
            option.follow_remote_cursor = (if config.follow_remote_cursor.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == "follow-remote-window" {
            config.follow_remote_window.v = !config.follow_remote_window.v;
            option.follow_remote_window = (if config.follow_remote_window.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == "disable-audio" {
            config.disable_audio.v = !config.disable_audio.v;
            option.disable_audio = (if config.disable_audio.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == "disable-clipboard" {
            config.disable_clipboard.v = !config.disable_clipboard.v;
            option.disable_clipboard = (if config.disable_clipboard.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == "lock-after-session-end" {
            config.lock_after_session_end.v = !config.lock_after_session_end.v;
            option.lock_after_session_end = (if config.lock_after_session_end.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == keys::OPTION_TERMINAL_PERSISTENT {
            config.terminal_persistent.v = !config.terminal_persistent.v;
            option.terminal_persistent = (if config.terminal_persistent.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == "privacy-mode" {
            // try toggle privacy mode
            option.privacy_mode = (if config.privacy_mode.v {
                BoolOption::No
            } else {
                BoolOption::Yes
            })
            .into();
        } else if name == "enable-file-copy-paste" {
            config.enable_file_copy_paste.v = !config.enable_file_copy_paste.v;
            option.enable_file_transfer = (if config.enable_file_copy_paste.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            })
            .into();
        } else if name == "block-input" {
            option.block_input = BoolOption::Yes.into();
        } else if name == "unblock-input" {
            option.block_input = BoolOption::No.into();
        } else if name == "show-quality-monitor" {
            config.show_quality_monitor.v = !config.show_quality_monitor.v;
        } else if name == "allow_swap_key" {
            config.allow_swap_key.v = !config.allow_swap_key.v;
        } else if name == "view-only" {
            config.view_only.v = !config.view_only.v;
            let f = |b: bool| {
                if b {
                    BoolOption::Yes.into()
                } else {
                    BoolOption::No.into()
                }
            };
            if config.view_only.v {
                option.disable_keyboard = f(true);
                option.disable_clipboard = f(true);
                option.show_remote_cursor = f(true);
                option.enable_file_transfer = f(false);
                option.lock_after_session_end = f(false);
            } else {
                option.disable_keyboard = f(false);
                option.disable_clipboard = f(self.get_toggle_option("disable-clipboard"));
                option.show_remote_cursor = f(self.get_toggle_option("show-remote-cursor"));
                option.enable_file_transfer = f(self.config.enable_file_copy_paste.v);
                option.lock_after_session_end = f(self.config.lock_after_session_end.v);
                if config.show_my_cursor.v {
                    config.show_my_cursor.v = false;
                    option.show_my_cursor = BoolOption::No.into();
                }
            }
        } else if name == "show-my-cursor" {
            config.show_my_cursor.v = !config.show_my_cursor.v;
            option.show_my_cursor = if config.show_my_cursor.v {
                BoolOption::Yes
            } else {
                BoolOption::No
            }
            .into();
        } else {
            // Use the freshly loaded profile like the named toggles above.
            // The window's snapshot may predate a removal or password change.
            let is_set = config
                .options
                .get(&name)
                .map(|o| !o.is_empty())
                .unwrap_or(false);
            if is_set {
                config.options.remove(&name);
            } else {
                config.options.insert(name, "Y".to_owned());
            }
            self.save_config(config);
            return None;
        }

        if !name.contains("block-input") {
            self.save_config(config);
        }
        let mut misc = Misc::new();
        misc.set_option(option);
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        Some(msg_out)
    }

    /// Get [`PeerConfig`] of the current [`LoginConfigHandler`].
    ///
    /// # Arguments
    pub fn get_config(&mut self) -> &mut PeerConfig {
        &mut self.config
    }

    /// Get [`OptionMessage`] of the current [`LoginConfigHandler`].
    /// Return `None` if there's no option, for example, when the session is only for file transfer.
    ///
    /// # Arguments
    ///
    /// * `ignore_default` - If `true`, ignore the default value of the option.
    fn get_option_message(&self, ignore_default: bool) -> Option<OptionMessage> {
        if self.conn_type.eq(&ConnType::PORT_FORWARD)
            || self.conn_type.eq(&ConnType::RDP)
            || self.conn_type.eq(&ConnType::FILE_TRANSFER)
        {
            return None;
        }
        let mut msg = OptionMessage::new();
        if self.conn_type.eq(&ConnType::TERMINAL) {
            if !self.terminal_one_shot
                && self.get_toggle_option(keys::OPTION_TERMINAL_PERSISTENT)
            {
                msg.terminal_persistent = BoolOption::Yes.into();
                return Some(msg);
            } else {
                return None;
            }
        }
        let q = self.image_quality.clone();
        if let Some(q) = self.get_image_quality_enum(&q, ignore_default) {
            msg.image_quality = q.into();
        } else if q == "custom" {
            let config = self.load_config();
            let allow_more = !crate::using_public_server() || self.direct == Some(true);
            let quality = if config.custom_image_quality.is_empty() {
                50
            } else {
                let mut quality = config.custom_image_quality[0];
                if !allow_more && quality > 100 {
                    quality = 50;
                }
                quality
            };
            msg.custom_image_quality = quality << 8;
            #[cfg(feature = "flutter")]
            if let Some(custom_fps) = self.options.get("custom-fps") {
                let mut custom_fps = custom_fps.parse().unwrap_or(30);
                if !allow_more && custom_fps > 30 {
                    custom_fps = 30;
                }
                msg.custom_fps = custom_fps;
                *self.custom_fps.lock().unwrap() = Some(custom_fps as _);
            }
        }
        let view_only = self.get_toggle_option("view-only");
        if view_only {
            msg.disable_keyboard = BoolOption::Yes.into();
        }
        if view_only || self.get_toggle_option("show-remote-cursor") {
            msg.show_remote_cursor = BoolOption::Yes.into();
        }
        if view_only && self.get_toggle_option("show-my-cursor") {
            msg.show_my_cursor = BoolOption::Yes.into();
        }
        if self.get_toggle_option("follow-remote-cursor") {
            msg.follow_remote_cursor = BoolOption::Yes.into();
        }
        if self.get_toggle_option("follow-remote-window") {
            msg.follow_remote_window = BoolOption::Yes.into();
        }
        if !view_only && self.get_toggle_option("lock-after-session-end") {
            msg.lock_after_session_end = BoolOption::Yes.into();
        }
        if self.get_toggle_option("disable-audio") {
            msg.disable_audio = BoolOption::Yes.into();
        }
        if !view_only && self.get_toggle_option(keys::OPTION_ENABLE_FILE_COPY_PASTE) {
            msg.enable_file_transfer = BoolOption::Yes.into();
        }
        if view_only || self.get_toggle_option("disable-clipboard") {
            msg.disable_clipboard = BoolOption::Yes.into();
        }
        msg.supported_decoding = MessageField::some(self.get_supported_decoding());
        Some(msg)
    }

    pub fn get_supported_decoding(&self) -> SupportedDecoding {
        Decoder::supported_decodings(
            Some(&self.id),
            use_texture_render(),
            self.adapter_luid,
            &self.mark_unsupported,
        )
    }

    /// Parse the image quality option.
    /// Return [`ImageQuality`] if the option is valid, otherwise return `None`.
    ///
    /// # Arguments
    ///
    /// * `q` - The image quality option.
    /// * `ignore_default` - Ignore the default value.
    fn get_image_quality_enum(&self, q: &str, ignore_default: bool) -> Option<ImageQuality> {
        if q == "low" {
            Some(ImageQuality::Low)
        } else if q == "best" {
            Some(ImageQuality::Best)
        } else if q == "balanced" {
            if ignore_default {
                None
            } else {
                Some(ImageQuality::Balanced)
            }
        } else {
            None
        }
    }

    /// Get the status of a toggle option.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the toggle option.
    ///
    // It's Ok to check the option empty in this function.
    // `get_toggle_option()` is only called in a session.
    // Custom client advanced settings will not effect this function.
    pub fn get_toggle_option(&self, name: &str) -> bool {
        if name == "show-remote-cursor" {
            self.config.show_remote_cursor.v
        } else if name == "lock-after-session-end" {
            self.config.lock_after_session_end.v
        } else if name == keys::OPTION_TERMINAL_PERSISTENT {
            self.config.terminal_persistent.v
        } else if name == "privacy-mode" {
            self.config.privacy_mode.v
        } else if name == keys::OPTION_ENABLE_FILE_COPY_PASTE {
            self.config.enable_file_copy_paste.v
        } else if name == "disable-audio" {
            self.config.disable_audio.v
        } else if name == "disable-clipboard" {
            self.config.disable_clipboard.v
        } else if name == "show-quality-monitor" {
            self.config.show_quality_monitor.v
        } else if name == "allow_swap_key" {
            self.config.allow_swap_key.v
        } else if name == "view-only" {
            self.config.view_only.v
        } else if name == "show-my-cursor" {
            self.config.show_my_cursor.v
        } else if name == "follow-remote-cursor" {
            self.config.follow_remote_cursor.v
        } else if name == "follow-remote-window" {
            self.config.follow_remote_window.v
        } else {
            !self.get_option(name).is_empty()
        }
    }

    pub fn is_privacy_mode_supported(&self) -> bool {
        if let Some(features) = &self.features {
            features.privacy_mode
        } else {
            false
        }
    }

    /// Create a [`Message`] for refreshing video.
    pub fn refresh() -> Message {
        let mut misc = Misc::new();
        misc.set_refresh_video(true);
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        msg_out
    }

    /// Create a [`Message`] for refreshing video.
    pub fn refresh_display(display: usize) -> Message {
        let mut misc = Misc::new();
        misc.set_refresh_video_display(display as _);
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        msg_out
    }

    /// Create a [`Message`] for saving custom image quality.
    ///
    /// # Arguments
    ///
    /// * `bitrate` - The given bitrate.
    /// * `quantizer` - The given quantizer.
    pub fn save_custom_image_quality(&mut self, image_quality: i32) -> Message {
        let mut misc = Misc::new();
        misc.set_option(OptionMessage {
            custom_image_quality: image_quality << 8,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        let mut config = self.load_config();
        crate::geodomdesk_recent::mark_preference(&mut config, "image_quality");
        config.image_quality = "custom".to_owned();
        config.custom_image_quality = vec![image_quality as _];
        self.save_config(config);
        msg_out
    }

    /// Save the given image quality to the config.
    /// Return a [`Message`] that contains image quality, or `None` if the image quality is not valid.
    /// # Arguments
    ///
    /// * `value` - The image quality.
    pub fn save_image_quality(&mut self, value: String) -> Option<Message> {
        let mut res = None;
        if let Some(q) = self.get_image_quality_enum(&value, false) {
            let mut misc = Misc::new();
            misc.set_option(OptionMessage {
                image_quality: q.into(),
                // Reset the wire ceiling together with the preset. A later
                // automatic probe can raise it without touching the saved cap.
                custom_fps: 30,
                ..Default::default()
            });
            let mut msg_out = Message::new();
            msg_out.set_misc(misc);
            res = Some(msg_out);
        }
        let mut config = self.load_config();
        if value != "custom" {
            *self.custom_fps.lock().unwrap() = None;
        }
        crate::geodomdesk_recent::mark_preference(&mut config, "image_quality");
        config.image_quality = value;
        self.save_config(config);
        res
    }

    pub fn save_trackpad_speed(&mut self, speed: i32) {
        let mut config = self.load_config();
        config.trackpad_speed = speed;
        self.save_config(config);
    }

    /// Create a [`Message`] for saving custom fps.
    ///
    /// # Arguments
    ///
    /// * `fps` - The given fps.
    /// * `save_config` - Save the config.
    pub fn set_custom_fps(&mut self, fps: i32, save_config: bool) -> Message {
        let mut misc = Misc::new();
        misc.set_option(OptionMessage {
            custom_fps: fps,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        if save_config {
            let mut config = self.load_config();
            config
                .options
                .insert("custom-fps".to_owned(), fps.to_string());
            self.save_config(config);
        }
        *self.custom_fps.lock().unwrap() = Some(fps as _);
        msg_out
    }

    pub fn get_option(&self, k: &str) -> String {
        if k == "os-password" && !self.uses_current_profile() {
            return String::new();
        }
        if let Some(v) = self.config.options.get(k) {
            v.clone()
        } else {
            "".to_owned()
        }
    }

    #[inline]
    pub fn get_custom_resolution(&self, display: i32) -> Option<(i32, i32)> {
        self.config
            .custom_resolutions
            .get(&display.to_string())
            .map(|r| (r.w, r.h))
    }

    #[inline]
    pub fn set_custom_resolution(&mut self, display: i32, wh: Option<(i32, i32)>) {
        let display = display.to_string();
        let mut config = self.load_config();
        match wh {
            Some((w, h)) => {
                config
                    .custom_resolutions
                    .insert(display, Resolution { w, h });
            }
            None => {
                config.custom_resolutions.remove(&display);
            }
        }
        self.save_config(config);
    }

    /// Get user name.
    /// Return the name of the given peer. If the peer has no name, return the name in the config.
    ///
    /// # Arguments
    ///
    /// * `pi` - peer info.
    pub fn get_username(&self, pi: &PeerInfo) -> String {
        return if pi.username.is_empty() {
            self.info.username.clone()
        } else {
            pi.username.clone()
        };
    }

    /// Handle peer info.
    ///
    /// # Arguments
    ///
    /// * `username` - The name of the peer.
    /// * `pi` - The peer info.
    pub fn handle_peer_info(&mut self, pi: &PeerInfo) {
        if !pi.version.is_empty() {
            self.version = hbb_common::get_version_number(&pi.version);
        }
        self.features = pi.features.clone().into_option();
        self.supported_encoding = pi.encoding.clone().unwrap_or_default();
        log::info!("peer info supported_encoding:{:?}", self.supported_encoding);
        #[cfg(feature = "flutter")]
        let account = crate::geodomdesk_recent::signed_in_account().unwrap_or_default();
        let serde = PeerInfoSerde {
            username: pi.username.clone(),
            hostname: pi.hostname.clone(),
            platform: pi.platform.clone(),
        };
        if !self.uses_current_profile() {
            // A separate CLI session still needs the peer's OS and host name.
            self.config.info = serde;
            return;
        }
        let mut config = self.load_config();
        crate::geodomdesk_recent::mark_new_peer(&mut config);
        crate::geodomdesk_recent::hydrate_for_edit(&self.id, &mut config);
        config.info = serde;
        let password = self.password.clone();
        let password0 = config.password.clone();
        let remember = self.remember;
        let remember_input = std::mem::take(&mut self.remember_input);
        let hash = self.hash.clone();
        if remember && !self.skips_saved_password() {
            // remember is true: use PeerConfig password or ui login
            // not sync shared password to recent
            if !password.is_empty()
                && (remember_input || (password != password0 && password != self.config.password))
                && !self.password_source.is_shared_ab(&password, &hash)
            {
                config.password = password.clone();
                if remember_input {
                    crate::geodomdesk_recent::mark_saved_credential(&mut config);
                }
                log::debug!("remember password of {}", self.id);
            }
        } else if !self.skips_saved_password() {
            if self.password_source.is_personal_ab(&password) {
                // sync personal ab password to recent automatically
                config.password = password.clone();
                log::debug!("save ab password of {} to recent", self.id);
            } else if !password0.is_empty() {
                config.password = Default::default();
                log::debug!("remove password of {}", self.id);
            }
        }
        if !remember_input && config.password != password0 {
            crate::geodomdesk_recent::discard_credential_edit(&mut config);
        }
        if let Some((_, b, c)) = self.other_server.as_ref() {
            if b != PUBLIC_SERVER {
                config
                    .options
                    .insert("other-server-key".to_owned(), c.clone());
            }
        }
        if self.peer_relay {
            config
                .options
                .insert("force-always-relay".to_owned(), "Y".to_owned());
        }
        #[cfg(feature = "flutter")]
        {
            // sync connected password to personal ab automatically if it is not shared password
            if !self.skips_saved_password()
                && !config.password.is_empty()
                && !self.password_source.is_shared_ab(&password, &hash)
                && !self.password_source.is_personal_ab(&password)
            {
                let hash = base64::encode(config.password.clone(), base64::Variant::Original);
                let evt: HashMap<&str, String> = HashMap::from([
                    ("name", "sync_peer_hash_password_to_personal_ab".to_string()),
                    ("account", account),
                    ("id", self.id.clone()),
                    ("hash", hash),
                ]);
                let evt = serde_json::ser::to_string(&evt).unwrap_or("".to_owned());
                crate::flutter::push_global_event(crate::flutter::APP_TYPE_MAIN, evt);
            }
        }
        if config.keyboard_mode.is_empty() {
            if is_keyboard_mode_supported(
                &KeyboardMode::Map,
                get_version_number(&pi.version),
                &pi.platform,
            ) {
                config.keyboard_mode = KeyboardMode::Map.to_string();
            } else {
                config.keyboard_mode = KeyboardMode::Legacy.to_string();
            }
        } else {
            let keyboard_modes =
                crate::get_supported_keyboard_modes(get_version_number(&pi.version), &pi.platform);
            let current_mode = &KeyboardMode::from_str(&config.keyboard_mode).unwrap_or_default();
            if !keyboard_modes.contains(current_mode) {
                config.keyboard_mode = KeyboardMode::Legacy.to_string();
            }
        }
        crate::geodomdesk_recent::mark_visited(&mut config);
        self.save_config(config);
    }

    pub fn get_remote_dir(&self) -> String {
        serde_json::from_str::<HashMap<String, String>>(&self.get_option("remote_dir"))
            .unwrap_or_default()
            .remove(&self.info.username)
            .unwrap_or_default()
    }

    pub fn get_all_remote_dir(&self, path: String) -> String {
        let d = self.get_option("remote_dir");
        let user = self.info.username.clone();
        let mut x = serde_json::from_str::<HashMap<String, String>>(&d).unwrap_or_default();
        if path.is_empty() {
            x.remove(&user);
        } else {
            x.insert(user, path);
        }
        serde_json::to_string::<HashMap<String, String>>(&x).unwrap_or_default()
    }

    fn video_receipt_window(&self) -> u32 {
        if self.conn_type == ConnType::DEFAULT_CONN
            && self.cli_identity.is_none()
            && adaptive_video::mode().enabled
        {
            adaptive_video::RECEIPT_WINDOW
        } else {
            0
        }
    }

    /// Create a [`Message`] for login.
    fn create_login_msg(
        &self,
        os_username: String,
        os_password: String,
        password: Vec<u8>,
    ) -> Message {
        let my_id = Config::get_id();
        let (my_id, pure_id) = if let Some((id, _, _)) = self.other_server.as_ref() {
            let server = Config::get_rendezvous_server();
            (format!("{my_id}@{server}"), id.clone())
        } else {
            (my_id, self.id.clone())
        };
        let mut avatar = get_builtin_option(keys::OPTION_AVATAR);
        let use_profile = self.uses_current_profile();
        if avatar.is_empty() && use_profile {
            avatar = serde_json::from_str::<serde_json::Value>(&LocalConfig::get_option(
                "user_info",
            ))
            .ok()
            .and_then(|x| {
                x.get("avatar")
                    .and_then(|x| x.as_str())
                    .map(|x| x.trim().to_owned())
            })
            .unwrap_or_default();
        }
        avatar = resolve_avatar_url(avatar);
        let mut display_name = get_builtin_option(keys::OPTION_DISPLAY_NAME);
        if let Some(identity) = &self.cli_identity {
            display_name = identity.clone();
        } else if display_name.is_empty() && use_profile {
            display_name =
                serde_json::from_str::<serde_json::Value>(&LocalConfig::get_option("user_info"))
                    .map(|x| {
                        x.get("display_name")
                            .and_then(|x| x.as_str())
                            .map(|x| x.trim())
                            .filter(|x| !x.is_empty())
                            .or_else(|| x.get("name").and_then(|x| x.as_str()))
                            .map(|x| x.to_owned())
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();
        }
        if display_name.is_empty() {
            display_name = crate::username();
        }
        let display_name = display_name
            .split_whitespace()
            .map(|word| {
                word.chars()
                    .enumerate()
                    .map(|(i, c)| {
                        if i == 0 {
                            c.to_uppercase().to_string()
                        } else {
                            c.to_string()
                        }
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(" ");
        #[cfg(not(target_os = "android"))]
        let my_platform = hbb_common::whoami::platform().to_string();
        #[cfg(target_os = "android")]
        let my_platform = "Android".into();
        let hwid = if self.get_option("trust-this-device") == "Y" {
            crate::get_hwid()
        } else {
            Bytes::new()
        };
        let os_login: MessageField<OSLogin> = if self.conn_type == ConnType::TERMINAL {
            Some(OSLogin {
                username: os_username,
                password: os_password,
                ..Default::default()
            })
            .into()
        } else {
            Default::default()
        };
        let mut lr = LoginRequest {
            username: pure_id,
            password: password.into(),
            my_id,
            my_name: display_name,
            my_platform,
            option: self.get_option_message(true).into(),
            session_id: self.session_id,
            version: crate::VERSION.to_string(),
            // Old hosts only understand the boolean. Leave it clear so they
            // continue to release frames on local write completion.
            av1_page_offer: self.video_receipt_window() != 0 && crate::av1_page::enabled(),
            video_receipt_window: self.video_receipt_window(),
            os_login,
            hwid,
            avatar,
            ..Default::default()
        };
        if self.skips_saved_password() {
            lr.password.clear();
        }
        match self.conn_type {
            ConnType::FILE_TRANSFER => lr.set_file_transfer(FileTransfer {
                dir: self.get_remote_dir(),
                show_hidden: !self.get_option("remote_show_hidden").is_empty(),
                ..Default::default()
            }),
            ConnType::VIEW_CAMERA => lr.set_view_camera(Default::default()),
            ConnType::PORT_FORWARD | ConnType::RDP => lr.set_port_forward(PortForward {
                host: self.port_forward.0.clone(),
                port: self.port_forward.1,
                multiplex: self.port_forward_multiplex,
                ..Default::default()
            }),
            ConnType::TERMINAL => {
                let mut terminal = Terminal::new();
                if !self.terminal_one_shot {
                    terminal.service_id = self.get_option(self.get_key_terminal_service_id());
                }
                lr.set_terminal(terminal);
            }
            _ => {}
        }

        let mut msg_out = Message::new();
        msg_out.set_login_request(lr);
        msg_out
    }

    pub fn update_supported_decodings(&self) -> Message {
        let decoding = scrap::codec::Decoder::supported_decodings(
            Some(&self.id),
            use_texture_render(),
            self.adapter_luid,
            &self.mark_unsupported,
        );
        let mut misc = Misc::new();
        misc.set_option(OptionMessage {
            supported_decoding: hbb_common::protobuf::MessageField::some(decoding),
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        msg_out
    }

    pub fn restart_remote_device(&self) -> Message {
        let mut misc = Misc::new();
        misc.set_restart_remote_device(true);
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        msg_out
    }

    pub fn mark_restarting_remote_device(&mut self) {
        self.restarting_remote_device = true;
        self.restart_remote_device_at = Some(Instant::now());
    }

    pub fn clear_restarting_remote_device(&mut self) {
        self.restarting_remote_device = false;
        self.restart_remote_device_at = None;
    }

    pub fn is_restarting_remote_device(&self) -> bool {
        if !self.restarting_remote_device {
            return false;
        }
        // Keep this flag alive for a short grace window instead of clearing it on
        // connection_ready or the first peer bytes. During OS restart the peer can
        // briefly reconnect before the real reboot disconnect, and clearing it too
        // early would let the next disconnect escape the restart flow and fall back
        // to the normal error dialog / manual reconnect path.
        self.restart_remote_device_at
            .map(|started_at| started_at.elapsed() < RESTART_REMOTE_DEVICE_GRACE)
            .unwrap_or(false)
    }

    pub fn get_conn_token(&self) -> Option<String> {
        if self.password.is_empty() || !self.uses_current_profile() {
            return None;
        }
        serde_json::to_string(&ConnToken {
            peer: self.id.clone(),
            scope: self.config.loaded_scope.clone(),
            password: self.password.clone(),
            password_source: self.password_source.clone(),
            session_id: self.session_id,
        })
        .ok()
    }

    pub fn get_id(&self) -> &str {
        &self.id
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn has_terminal_device_password(&self) -> bool {
        !self.password.is_empty()
    }

    pub fn get_key_terminal_service_id(&self) -> &'static str {
        if self.is_terminal_admin {
            "terminal-admin-service-id"
        } else {
            "terminal-service-id"
        }
    }
}

/// Audio data sent to the playback thread.
pub enum MediaData {
    AudioFrame(AudioFrame),
    AudioFormat(AudioFormat),
}

pub(crate) use audio_queue::MediaSender;

/// Start video thread.
///
/// # Arguments
///
/// * `video_callback` - The callback for video frame. Being called when a video frame is ready.
fn start_video_thread<F, T>(
    session: Session<T>,
    round: u32,
    display: usize,
    video_queue: Arc<VideoQueue>,
    fps: Arc<RwLock<Option<usize>>>,
    chroma: Arc<RwLock<Option<Chroma>>>,
    video_callback: F,
) where
    F: 'static
        + FnMut(
            usize,
            &mut VideoHandler,
            bool,
            std::time::Instant,
            std::time::Instant,
        ) -> Result<(), &'static str>
        + Send,
    T: InvokeUiSession,
{
    let mut video_callback = video_callback;
    let mut last_chroma = None;
    let is_view_camera = session.is_view_camera();

    std::thread::spawn(move || {
        get_hwcodec_config();
        let mut video_handler: Option<VideoHandler> = None;
        let mut ram_on_key = false;
        #[cfg(feature = "vram")]
        let mut prepared: Option<(video_queue::FrameStamp, i64, Decoder)> = None;
        let mut rate = DecodeRate::default();
        // The old transport can still be flushing its close reason after a
        // retry has taken over the same views. Its queue may not be closed yet.
        let active = || {
            session
                .connection_round_state
                .lock()
                .is_ok_and(|state| state.is_current_connected(round))
        };
        let stop_recording = |error| {
            log::error!("Outgoing recording stopped on display {display}: {error}");
            // The UI and the peer expose one recording state for this session.
            session.send(Data::RecordScreen(false));
        };
        'video: while let Some((data, drained)) =
            video_queue.recv(video_handler.as_ref().and_then(|handler| {
                #[cfg(feature = "vram")]
                if let Some((source, _, _)) = &prepared {
                    if !video_queue.wait_for_next(source) {
                        prepared = None;
                    }
                }
                if handler.recorder.is_some() || handler.first_frame || handler.fail_counter != 0 {
                    None
                } else {
                    handler.decoder.batch_codec()
                }
            }))
        {
            if !active() {
                break;
            }
            match data {
                VideoData::Frame(vf, stamp) => {
                    let display = vf.display as usize;
                    let start = std::time::Instant::now();
                    let format = CodecFormat::from(&vf);
                    #[cfg(feature = "vram")]
                    let mut prepare = None;
                    // Keep the old RAM decoder on this worker until the first
                    // new picture has been submitted. Its destructor can block.
                    let mut retired: Option<Decoder> = None;
                    if let Some(handler) = video_handler.as_mut() {
                        if stamp.reset_decoder {
                            ram_on_key = false;
                            #[cfg(feature = "vram")]
                            if let Some((source, luid, next)) = prepared.take() {
                                if video_queue.is_current(&source)
                                    && handler.decoder.format() == format
                                    && next.format() == format
                                {
                                    let target = VideoHandler::get_adapter_luid();
                                    if target == Some(luid) && next.can_present_on(luid) {
                                        retired = Some(handler.install_decoder(next));
                                    } else if (target.is_none()
                                        || !scrap::codec::enable_vram_option(false))
                                        && scrap::codec::enable_hwcodec_option()
                                        && handler.decoder.valid()
                                        && handler.fail_counter == 0
                                    {
                                        // The renderer was disabled during preparation.
                                        // Keep the working RAM decoder and retire the unused GPU.
                                        retired = Some(next);
                                    }
                                }
                            }
                            if retired.is_none() {
                                handler.reset(Some(format));
                            }
                            *fps.write().unwrap() = None;
                            rate = DecodeRate::default();
                        }
                    } else {
                        let mut handler = VideoHandler::new(format, display);
                        let recording_id = {
                            let lc = session.lc.read().unwrap();
                            (lc.record_state && lc.record_permission).then(|| lc.id.clone())
                        };
                        if let Some(id) = recording_id {
                            if let Err(error) =
                                handler.record_screen(true, id, display, is_view_camera)
                            {
                                stop_recording(error);
                            }
                        }
                        video_handler = Some(handler);
                    }
                    if let Some(handler) = video_handler.as_mut() {
                        if handler.decoder.format() != format {
                            ram_on_key = false;
                        }
                        #[cfg(feature = "vram")]
                        if !ram_on_key
                            && handler.decoder.format() == format
                            && video_queue.is_current(&stamp)
                        {
                            if let Some(luid) = handler
                                .decoder
                                .take_ready_adapter()
                                .filter(|&id| VideoHandler::get_adapter_luid() == Some(id))
                            {
                                log::info!("Live {format:?} GPU decoder ready for display {display}, adapter {luid}");
                                if stamp.key {
                                    handler.reset(None);
                                    *fps.write().unwrap() = None;
                                    rate = DecodeRate::default();
                                } else if video_queue.reset_decoder_on_key() {
                                    session.send(Data::RecoverVideo(display));
                                    prepare = Some(luid);
                                }
                            }
                        }
                        let mut use_ram = ram_on_key && stamp.key;
                        let (result, pixelbuffer, tmp_chroma, current) = loop {
                            if use_ram || handler.decoder.format() != format {
                                *fps.write().unwrap() = None;
                                rate = DecodeRate::default();
                            }
                            if use_ram {
                                handler.replace_decoder(format, None);
                                ram_on_key = false;
                            }
                            let mut pixelbuffer = true;
                            let mut chroma = None;
                            let mut result =
                                handler.handle_frame(&vf, &mut pixelbuffer, &mut chroma);
                            if !active() {
                                break 'video;
                            }
                            let current = video_queue.is_current(&stamp);
                            if !current || ram_on_key {
                                break (Ok(false), pixelbuffer, chroma, current);
                            }
                            if matches!(result, Ok(true)) {
                                if let Err(reason) = video_callback(
                                    display,
                                    handler,
                                    pixelbuffer,
                                    stamp.arrived,
                                    start,
                                ) {
                                    result = Err(anyhow!(reason));
                                }
                            }
                            drop(retired.take());
                            if pixelbuffer
                                || use_ram
                                || (result.is_ok()
                                    && handler.fail_counter < MAX_DECODE_FAIL_COUNTER)
                            {
                                break (result, pixelbuffer, chroma, current);
                            }

                            // A failed texture does not invalidate the codec. Reuse a key
                            // immediately or keep recording deltas until the requested key.
                            log::warn!(
                                "Display {display} {format:?} GPU output failed ({result:?}), switching to RAM"
                            );
                            if stamp.key {
                                use_ram = true;
                                continue;
                            }
                            if video_queue.request_render_key(&stamp) {
                                session.send(Data::RecoverVideo(display));
                            }
                            // Privacy can invalidate the picture during submission.
                            // Never wait on a request rejected for a previous generation.
                            let current = video_queue.is_current(&stamp);
                            ram_on_key = current;
                            break (Ok(false), pixelbuffer, chroma, current);
                        };
                        let size = if pixelbuffer {
                            (handler.rgb.w, handler.rgb.h)
                        } else {
                            (handler.texture.w, handler.texture.h)
                        };
                        match result {
                            Ok(true) if current => {
                                // chroma
                                if tmp_chroma.is_some() && last_chroma != tmp_chroma {
                                    last_chroma = tmp_chroma;
                                    *chroma.write().unwrap() = tmp_chroma;
                                }

                                if let Some(value) = rate.observe(start.elapsed(), drained) {
                                    *fps.write().unwrap() = Some(value);
                                }
                            }
                            Err(e) if current => {
                                hbb_common::throttled_log!(
                                    Duration::from_secs(5),
                                    warn,
                                    "Failed to decode display {display}: {e}"
                                );
                                if video_queue.recover_after_error(&stamp) {
                                    session.send(Data::RecoverVideo(display));
                                }
                            }
                            _ => {}
                        }
                        // Submit first. Keep muxing in decode order and do not
                        // treat storage failures as decode errors.
                        if vf.has_av1_page() {
                            if let Some(recorder) = &mut handler.recorder {
                                recorder.require_key_frame();
                            }
                        } else if let (Some(recorder), Some(frame)) = (&mut handler.recorder, &vf.union) {
                            if !active() {
                                break;
                            }
                            if !video_queue.can_record(&stamp) {
                                recorder.require_key_frame();
                                if video_queue.request_record_key() {
                                    session.send(Data::RecoverVideo(display));
                                }
                            } else if size.0 != 0 && size.1 != 0 {
                                if let Err(error) = recorder.write_frame(frame, size.0, size.1) {
                                    handler.recorder = None;
                                    stop_recording(error);
                                }
                            }
                        }
                        if !current {
                            if video_queue.request_hidden_frame_replacement() {
                                session.send(Data::RecoverVideo(display));
                            }
                            continue;
                        }
                        if ram_on_key {
                            continue;
                        }
                    }

                    // check invalid decoders
                    let mut should_update_supported = false;
                    if let Some(handler) = video_handler.as_mut() {
                        if !handler.decoder.valid()
                            || handler.fail_counter >= MAX_DECODE_FAIL_COUNTER
                        {
                            let mut lc = session.lc.write().unwrap();
                            if !video_queue.is_current(&stamp) || !active() {
                                continue;
                            }
                            let format = handler.decoder.format();
                            if !lc.mark_unsupported.contains(&format) {
                                lc.mark_unsupported.push(format);
                                should_update_supported = true;
                                log::info!("mark {format:?} decoder as unsupported, valid:{}, fail_counter:{}, all unsupported:{:?}", handler.decoder.valid(), handler.fail_counter, lc.mark_unsupported);
                            }
                        }
                    }
                    #[cfg(feature = "vram")]
                    if let Some(luid) = prepare {
                        // Do not interrupt the current picture or delay a queued key.
                        if !should_update_supported
                            && video_handler.as_ref().is_some_and(|h| h.fail_counter == 0)
                            && video_queue.is_current(&stamp)
                            && video_queue.is_idle()
                        {
                            let next = Decoder::new(format, Some(luid));
                            if next.can_present_on(luid) {
                                prepared = Some((stamp, luid, next));
                            }
                        }
                    }
                    if should_update_supported {
                        session.send(Data::Message(
                            session.lc.read().unwrap().update_supported_decodings(),
                        ));
                    }
                }
                VideoData::Reset => {
                    ram_on_key = false;
                    #[cfg(feature = "vram")]
                    {
                        prepared = None;
                    }
                    if let Some(handler) = video_handler.as_mut() {
                        handler.reset(None);
                        *fps.write().unwrap() = None;
                        rate = DecodeRate::default();
                    }
                }
                VideoData::RecordScreen(start) => {
                    let id = session.lc.read().unwrap().id.clone();
                    if let Some(handler) = video_handler.as_mut() {
                        if let Err(error) =
                            handler.record_screen(start, id, display, is_view_camera)
                        {
                            stop_recording(error);
                        }
                    }
                }
            }
        }
        log::info!("Video decoder loop exits");
    });
}

pub(crate) fn start_audio_thread() -> MediaSender {
    let (audio_sender, audio_receiver) = audio_queue::channel();
    std::thread::spawn(move || {
        let mut audio_handler = AudioHandler::default();
        loop {
            #[cfg(target_os = "windows")]
            let received = audio_handler.receive_audio(&audio_receiver);
            #[cfg(not(target_os = "windows"))]
            let received = audio_receiver.receive(None);
            if let Ok(data) = received {
                match data {
                    MediaData::AudioFrame(af) => {
                        audio_handler.handle_frame(af);
                    }
                    MediaData::AudioFormat(f) => {
                        log::debug!("Audio playback sample rate={}", f.sample_rate);
                        audio_handler.handle_format(f);
                    }
                }
            } else {
                break;
            }
        }
        log::info!("Audio decoder loop exits");
    });
    audio_sender
}

#[derive(Default)]
struct DecodeRate {
    warmup: u8,
    frames: usize,
    elapsed: Duration,
    recovering: bool,
}

impl DecodeRate {
    fn observe(&mut self, elapsed: Duration, drained: usize) -> Option<usize> {
        if self.warmup < 3 {
            self.warmup += 1;
            return None;
        }
        self.frames += drained;
        self.elapsed += elapsed;
        // A stall must affect only one sample. Below 10 fps the normal
        // ten-frame window can take seconds, delaying recovery after a stall.
        // The controller still requires three clean, active status intervals.
        let window = if self.recovering { 3 } else { 10 };
        let micros = self.elapsed.as_micros();
        if self.frames < window || micros == 0 {
            return None;
        }
        let rate = (self.frames as u128 * 1_000_000 / micros).max(1) as usize;
        self.frames = 0;
        self.elapsed = Duration::ZERO;
        self.recovering = rate < 10;
        Some(rate)
    }
}

fn get_hwcodec_config() {
    // for sciter and unilink
    #[cfg(feature = "hwcodec")]
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        use std::sync::Once;
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            // If the first frame overlaps preparation, share that request, even on timeout.
            // A lookup that finished before the frame may have found the service still cold.
            #[cfg(windows)]
            if !EARLY_HWCODEC.is_completed() {
                EARLY_HWCODEC.call_once(query_hwcodec_config);
                return;
            }
            query_hwcodec_config();
        });
    }
}

#[cfg(all(feature = "hwcodec", any(windows, target_os = "linux")))]
fn query_hwcodec_config() {
    let start = std::time::Instant::now();
    if let Err(e) = crate::ipc::get_hwcodec_config_from_server() {
        log::error!(
            "Failed to get hwcodec config: {e:?}, elapsed: {:?}",
            start.elapsed()
        );
    } else {
        log::info!("{:?} used to get hwcodec config", start.elapsed());
    }
}

#[cfg(all(windows, feature = "hwcodec"))]
static EARLY_HWCODEC: std::sync::Once = std::sync::Once::new();

#[cfg(windows)]
fn prepare_video_info() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let task = std::thread::Builder::new().spawn(|| {
            #[cfg(feature = "hwcodec")]
            EARLY_HWCODEC.call_once(query_hwcodec_config);
            do_sync_cpu_usage();
        });
        if let Err(err) = task {
            log::warn!("Failed to start video preparation: {err}");
        }
    });
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
async fn do_sync_cpu_usage() {
    use crate::ipc::{connect, Data};
    let start = std::time::Instant::now();
    match connect(50, "").await {
        Ok(mut conn) => {
            if conn.send(&&Data::SyncWinCpuUsage(None)).await.is_ok() {
                if let Ok(Some(data)) = conn.next_timeout(50).await {
                    match data {
                        Data::SyncWinCpuUsage(cpu_usage) => {
                            base::platform::windows::sync_cpu_usage(cpu_usage);
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    log::info!("{:?} used to sync cpu usage", start.elapsed());
}

/// Handle latency test.
///
/// # Arguments
///
/// * `t` - The latency test message.
/// * `peer` - The peer.
pub async fn handle_test_delay(t: TestDelay, peer: &mut Stream) {
    if !t.from_client {
        let mut msg_out = Message::new();
        msg_out.set_test_delay(t);
        allow_err!(peer.send(&msg_out).await);
    }
}

/// Whether is track pad scrolling.
#[inline]
#[cfg(all(target_os = "macos", not(feature = "flutter")))]
fn check_scroll_on_mac(mask: i32, x: i32, y: i32) -> bool {
    // flutter version we set mask type bit to 4 when track pad scrolling.
    if mask & 7 == crate::input::MOUSE_TYPE_TRACKPAD {
        return true;
    }
    if mask & 3 != crate::input::MOUSE_TYPE_WHEEL {
        return false;
    }
    let btn = mask >> 3;
    if y == -1 {
        btn != 0xff88 && btn != -0x780000
    } else if y == 1 {
        btn != 0x78 && btn != 0x780000
    } else if x != 0 {
        // No mouse support horizontal scrolling.
        true
    } else {
        false
    }
}

/// Send mouse data.
///
/// # Arguments
///
/// * `mask` - Mouse event.
///     * mask = buttons << 3 | type
///     * type, 1: down, 2: up, 3: wheel, 4: trackpad
///     * buttons, 1: left, 2: right, 4: middle
/// * `x` - X coordinate.
/// * `y` - Y coordinate.
/// * `alt` - Whether the alt key is pressed.
/// * `ctrl` - Whether the ctrl key is pressed.
/// * `shift` - Whether the shift key is pressed.
/// * `command` - Whether the command key is pressed.
/// * `interface` - The interface for sending data.
#[inline]
pub fn send_mouse(
    mask: i32,
    x: i32,
    y: i32,
    alt: bool,
    ctrl: bool,
    shift: bool,
    command: bool,
    interface: &impl Interface,
) {
    let mut msg_out = Message::new();
    let mut mouse_event = MouseEvent {
        mask,
        x,
        y,
        ..Default::default()
    };
    if alt {
        mouse_event.modifiers.push(ControlKey::Alt.into());
    }
    if shift {
        mouse_event.modifiers.push(ControlKey::Shift.into());
    }
    if ctrl {
        mouse_event.modifiers.push(ControlKey::Control.into());
    }
    if command {
        mouse_event.modifiers.push(ControlKey::Meta.into());
    }
    #[cfg(all(target_os = "macos", not(feature = "flutter")))]
    if check_scroll_on_mac(mask, x, y) {
        let factor = 3;
        mouse_event.mask = crate::input::MOUSE_TYPE_TRACKPAD;
        mouse_event.x *= factor;
        mouse_event.y *= factor;
    }
    interface.swap_modifier_mouse(&mut mouse_event);
    msg_out.set_mouse_event(mouse_event);
    interface.send(Data::Message(msg_out));
}

#[inline]
pub fn send_pointer_device_event(
    mut evt: PointerDeviceEvent,
    alt: bool,
    ctrl: bool,
    shift: bool,
    command: bool,
    interface: &impl Interface,
) {
    let mut msg_out = Message::new();
    if alt {
        evt.modifiers.push(ControlKey::Alt.into());
    }
    if shift {
        evt.modifiers.push(ControlKey::Shift.into());
    }
    if ctrl {
        evt.modifiers.push(ControlKey::Control.into());
    }
    if command {
        evt.modifiers.push(ControlKey::Meta.into());
    }
    msg_out.set_pointer_device_event(evt);
    interface.send(Data::Message(msg_out));
}

/// Activate OS by sending mouse movement.
///
/// # Arguments
///
/// * `interface` - The interface for sending data.
/// * `send_left_click` - Whether to send a click event.
fn activate_os(interface: &impl Interface, send_left_click: bool) {
    let left_down = MOUSE_BUTTON_LEFT << 3 | MOUSE_TYPE_DOWN;
    let left_up = MOUSE_BUTTON_LEFT << 3 | MOUSE_TYPE_UP;
    let right_down = MOUSE_BUTTON_RIGHT << 3 | MOUSE_TYPE_DOWN;
    let right_up = MOUSE_BUTTON_RIGHT << 3 | MOUSE_TYPE_UP;
    send_mouse(left_up, 0, 0, false, false, false, false, interface);
    std::thread::sleep(Duration::from_millis(50));
    send_mouse(0, 0, 0, false, false, false, false, interface);
    std::thread::sleep(Duration::from_millis(50));
    send_mouse(0, 3, 3, false, false, false, false, interface);
    let (click_down, click_up) = if send_left_click {
        (left_down, left_up)
    } else {
        (right_down, right_up)
    };
    std::thread::sleep(Duration::from_millis(50));
    send_mouse(click_down, 0, 0, false, false, false, false, interface);
    send_mouse(click_up, 0, 0, false, false, false, false, interface);
}

// Older peers accept simulated input instead of an OSLogin message.
pub fn input_os_password(p: String, activate: bool, interface: impl Interface) {
    std::thread::spawn(move || {
        _input_os_password(p, activate, interface);
    });
}

fn _input_os_password(p: String, activate: bool, interface: impl Interface) {
    let input_password = !p.is_empty();
    if activate {
        // Click event is used to bring up the password input box.
        activate_os(&interface, input_password);
        std::thread::sleep(Duration::from_millis(1200));
    }
    if !input_password || interface.get_lch().read().unwrap().account_changed() {
        return;
    }
    let mut key_event = KeyEvent::new();
    key_event.mode = KeyboardMode::Legacy.into();
    key_event.press = true;
    let mut msg_out = Message::new();
    key_event.set_seq(p);
    msg_out.set_key_event(key_event);
    interface.send(Data::Message(msg_out));

    let mut enter = KeyEvent::new();
    enter.mode = KeyboardMode::Legacy.into();
    enter.press = true;
    enter.set_control_key(ControlKey::Return);
    let mut submit = Message::new();
    submit.set_key_event(enter);
    interface.send(Data::Message(submit));
}

/// Auto Login. A peer that can check for its logon or lock screen gets the password and types it
/// itself, only if it is there right then. Keys typed from here land in whatever has focus if the
/// screen is not locked by the time they arrive.
pub fn auto_login(p: String, pi: &PeerInfo, interface: impl Interface) {
    if !is_peer_handling_os_login(pi) {
        input_os_password(p, true, interface);
        return;
    }
    std::thread::spawn(move || {
        activate_os(&interface, true);
        std::thread::sleep(Duration::from_millis(1200));
        if interface.get_lch().read().unwrap().account_changed() {
            return;
        }
        let mut msg_out = Message::new();
        msg_out.set_os_login(OSLogin {
            password: p,
            ..Default::default()
        });
        interface.send(Data::Message(msg_out));
    });
}

/// Windows and macOS peers from the 1.5.1 release handle `os_login`.
fn is_peer_handling_os_login(pi: &PeerInfo) -> bool {
    (pi.platform == crate::common::PLATFORM_WINDOWS || pi.platform == crate::common::PLATFORM_MACOS)
        && hbb_common::get_version_number(&pi.version) >= hbb_common::get_version_number("1.5.1")
}

#[derive(Copy, Clone)]
struct LoginErrorMsgBox {
    msgtype: &'static str,
    title: &'static str,
    text: &'static str,
    link: &'static str,
    try_again: bool,
}

lazy_static::lazy_static! {
    static ref LOGIN_ERROR_MAP: Arc<HashMap<&'static str, LoginErrorMsgBox>> = {
        let map = HashMap::from([(LOGIN_SCREEN_WAYLAND, LoginErrorMsgBox{
            msgtype: "error",
            title: "Login Error",
            text: "Login screen using Wayland is not supported",
            link: "https://github.com/lovely-xin/GeodomDesk/blob/main/USER_GUIDE.md#ubuntu",
            try_again: true,
        }), (LOGIN_MSG_NO_PASSWORD_ACCESS, LoginErrorMsgBox{
            msgtype: "wait-remote-accept-nook",
            title: "Prompt",
            text: "Please wait for the remote side to accept your session request...",
            link: "",
            try_again: true,
        })]);
        Arc::new(map)
    };
}

/// Handle login error.
/// Return true if the password is wrong, return false if there's an actual error.
pub fn handle_login_error(
    lc: Arc<RwLock<LoginConfigHandler>>,
    err: &str,
    interface: &impl Interface,
) -> bool {
    if err == LOGIN_MSG_PASSWORD_EMPTY {
        lc.write().unwrap().password = Default::default();
        interface.msgbox("input-password", "Password Required", "", "");
        true
    } else if err == LOGIN_MSG_PASSWORD_WRONG {
        lc.write().unwrap().password = Default::default();
        interface.msgbox("re-input-password", err, "Do you want to enter again?", "");
        true
    } else if err == LOGIN_MSG_2FA_WRONG || err == REQUIRE_2FA {
        let enabled = lc.read().unwrap().get_option("trust-this-device") == "Y";
        if enabled {
            lc.write()
                .unwrap()
                .set_option("trust-this-device".to_string(), "".to_string());
        }
        interface.msgbox("input-2fa", err, "", "");
        true
    } else if LOGIN_ERROR_MAP.contains_key(err) {
        if let Some(msgbox_info) = LOGIN_ERROR_MAP.get(err) {
            interface.msgbox(
                msgbox_info.msgtype,
                msgbox_info.title,
                msgbox_info.text,
                msgbox_info.link,
            );
            msgbox_info.try_again
        } else {
            // unreachable!
            false
        }
    } else {
        if err.contains(SCRAP_X11_REQUIRED) {
            interface.msgbox("error", "Login Error", err, SCRAP_X11_REF_URL);
        } else {
            interface.msgbox("error", "Login Error", err, "");
        }
        false
    }
}

// "Switch sides" requires the incoming-only client to connect back to its
// controlling peer; verify the local pending uuid before opening the connection.
#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn is_switch_sides_back(conn_type: ConnType, interface: &impl Interface) -> bool {
    if conn_type != ConnType::DEFAULT_CONN {
        return false;
    }
    let (id, uuid) = {
        let lch = interface.get_lch();
        let lc = lch.read().unwrap();
        let Some(uuid) = lc.switch_uuid.as_deref() else {
            return false;
        };
        let Ok(uuid) = Uuid::parse_str(uuid) else {
            return false;
        };
        (lc.id.clone(), uuid)
    };
    if !request_local_switch_sides_uuid(
        &id,
        &uuid,
        crate::ipc::SwitchSidesUuidAction::Check,
    )
    .await
    {
        return false;
    }
    let lch = interface.get_lch();
    let lc = lch.read().unwrap();
    let current_uuid = lc
        .switch_uuid
        .as_deref()
        .and_then(|value| Uuid::parse_str(value).ok());
    lc.id == id && current_uuid.as_ref() == Some(&uuid)
}

#[cfg(not(all(feature = "flutter", not(any(target_os = "android", target_os = "ios")))))]
async fn is_switch_sides_back(_conn_type: ConnType, _interface: &impl Interface) -> bool {
    false
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn request_local_switch_sides_uuid(
    id: &str,
    uuid: &Uuid,
    action: crate::ipc::SwitchSidesUuidAction,
) -> bool {
    let Ok(mut conn) = crate::ipc::connect(1000, "").await else {
        return false;
    };
    let uuid = uuid.to_string();
    if conn
        .send(&crate::ipc::Data::SwitchSidesUuid(
            uuid.clone(),
            id.to_owned(),
            action,
            None,
        ))
        .await
        .is_err()
    {
        return false;
    }
    match conn.next_timeout(1000).await {
        Ok(Some(crate::ipc::Data::SwitchSidesUuid(
            returned_uuid,
            returned_id,
            returned_action,
            Some(true),
        ))) => {
            returned_uuid == uuid && returned_id == id && returned_action == action
        }
        _ => false,
    }
}

/// Handle hash message sent by peer.
/// Hash will be used for login.
///
/// # Arguments
///
/// * `lc` - Login config.
/// * `hash` - Hash sent by peer.
/// * `interface` - [`Interface`] for sending data.
/// * `peer` - [`Stream`] for communicating with peer.
pub async fn handle_hash(
    lc: Arc<RwLock<LoginConfigHandler>>,
    password_preset: &str,
    hash: Hash,
    interface: &impl Interface,
    trust: &mut crate::trusted_devices::client::Session,
    peer: &mut Stream,
) -> bool {
    if lc.read().unwrap().account_changed() {
        interface.on_error(STALE_ACCOUNT);
        return false;
    }
    lc.write().unwrap().hash = hash.clone();

    // switch_uuid
    #[cfg(feature = "flutter")]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let uuid = lc.write().unwrap().switch_uuid.take();
        if let Some(uuid) = uuid {
            if let Ok(uuid) = uuid::Uuid::from_str(&uuid) {
                let id = lc.read().unwrap().id.clone();
                if !request_local_switch_sides_uuid(
                    &id,
                    &uuid,
                    crate::ipc::SwitchSidesUuidAction::Consume,
                )
                .await
                {
                    log::warn!("Ignored untrusted switch_uuid");
                } else {
                    if lc.read().unwrap().account_changed() {
                        interface.on_error(STALE_ACCOUNT);
                        return false;
                    }
                    lc.write().unwrap().allow_switch_back_once();
                    send_switch_login_request(lc.clone(), peer, uuid).await;
                    lc.write().unwrap().password_source = Default::default();
                    return true;
                }
            }
        }
        // Incoming-only may connect out solely for a verified switch-back;
        // never fall through to password login, including on repeated hashes.
        if config::is_incoming_only() {
            interface.msgbox("error", "Connection Error", "Incoming only mode", "");
            let mut misc = Misc::new();
            misc.set_close_reason(
                "Connection not allowed in incoming-only mode".to_owned(),
            );
            let mut msg = Message::new();
            msg.set_misc(misc);
            allow_err!(peer.send(&msg).await);
            return false;
        }
    }
    // last password
    let mut password = lc.read().unwrap().password.clone();
    // preset password
    if password.is_empty() {
        if !password_preset.is_empty() {
            let mut hasher = Sha256::new();
            hasher.update(password_preset);
            hasher.update(&hash.salt);
            let res = hasher.finalize();
            password = res[..].into();
            lc.write().unwrap().password_source = Default::default();
        }
    }
    // shared password
    // Currently it's used only when click shared ab peer card
    let shared_password = lc.write().unwrap().shared_password.take();
    if let Some(shared_password) = shared_password {
        if !shared_password.is_empty() {
            let mut hasher = Sha256::new();
            hasher.update(shared_password.clone());
            hasher.update(&hash.salt);
            let res = hasher.finalize();
            password = res[..].into();
            lc.write().unwrap().password_source = PasswordSource::SharedAb(shared_password);
        }
    }
    // peer config password
    if password.is_empty() && lc.read().unwrap().uses_current_profile() {
        password = lc.read().unwrap().config.password.clone();
        if !password.is_empty() {
            lc.write().unwrap().password_source = Default::default();
        }
    }
    // personal ab password
    if password.is_empty() && lc.read().unwrap().uses_current_profile() {
        try_get_password_from_personal_ab(lc.clone(), &mut password);
    }

    lc.write().unwrap().password = password.clone();

    let request_approval = lc.read().unwrap().skips_saved_password();

    let is_terminal_admin = lc.read().unwrap().is_terminal_admin;
    let is_terminal = lc.read().unwrap().conn_type.eq(&ConnType::TERMINAL);
    if is_terminal && is_terminal_admin {
        if request_approval {
            interface.msgbox("terminal-admin-login-request-approval", "", "", "");
        } else if password.is_empty() {
            interface.msgbox("terminal-admin-login-password", "", "", "");
        } else {
            interface.msgbox("terminal-admin-login", "", "", "");
        }
        lc.write().unwrap().hash = hash;
        return true;
    }

    let password = if password.is_empty() {
        // login without password, the remote side can click accept
        if !request_approval {
            interface.msgbox("input-password", "Password Required", "", "");
        }
        Vec::new()
    } else {
        let mut hasher = Sha256::new();
        hasher.update(&password);
        hasher.update(&hash.challenge);
        hasher.finalize()[..].into()
    };

    if request_approval {
        interface.msgbox(
            "wait-remote-accept-nook",
            "Prompt",
            "Please wait for the remote side to accept your session request...",
            "",
        );
    }

    if let Err(error) = send_login(
        lc.clone(),
        String::new(),
        String::new(),
        password,
        trust,
        peer,
    )
    .await
    {
        interface.on_error(&error.to_string());
        return false;
    }
    lc.write().unwrap().hash = hash;
    true
}

#[inline]
fn try_get_password_from_personal_ab(lc: Arc<RwLock<LoginConfigHandler>>, password: &mut Vec<u8>) {
    let access_token = LocalConfig::get_option("access_token");
    let ab = config::Ab::load();
    if !access_token.is_empty() && access_token == ab.access_token {
        let id = lc.read().unwrap().id.clone();
        if let Some(ab) = ab.ab_entries.iter().find(|a| a.personal()) {
            if let Some(p) = ab
                .peers
                .iter()
                .find_map(|p| if p.id == id { Some(p) } else { None })
            {
                if let Ok(hash_password) = base64::decode(p.hash.clone(), base64::Variant::Original)
                {
                    if !hash_password.is_empty() {
                        *password = hash_password.clone();
                        lc.write().unwrap().password_source =
                            PasswordSource::PersonalAb(hash_password);
                    }
                }
            }
        }
    }
}

/// Send login message to peer.
///
/// # Arguments
///
/// * `lc` - Login config.
/// * `os_username` - OS username.
/// * `os_password` - OS password.
/// * `password` - Password.
/// * `peer` - [`Stream`] for communicating with peer.
async fn send_login(
    lc: Arc<RwLock<LoginConfigHandler>>,
    os_username: String,
    os_password: String,
    password: Vec<u8>,
    trust: &mut crate::trusted_devices::client::Session,
    peer: &mut Stream,
) -> ResultType<()> {
    let msg_out = lc
        .read()
        .unwrap()
        .create_login_msg(os_username, os_password, password);
    let msg_out = trust.login(msg_out).await?;
    if lc.read().unwrap().account_changed() {
        bail!(STALE_ACCOUNT);
    }
    peer.send(&msg_out).await
}

/// Handle login request made from ui.
///
/// # Arguments
///
/// * `lc` - Login config.
/// * `os_username` - OS username.
/// * `os_password` - OS password.
/// * `password` - Password.
/// * `remember` - Whether to remember password.
/// * `peer` - [`Stream`] for communicating with peer.
pub async fn handle_login_from_ui(
    lc: Arc<RwLock<LoginConfigHandler>>,
    os_username: String,
    os_password: String,
    password: String,
    remember: bool,
    trust: &mut crate::trusted_devices::client::Session,
    peer: &mut Stream,
) -> ResultType<()> {
    if lc.read().unwrap().account_changed() {
        bail!(STALE_ACCOUNT);
    }
    let mut hash_password = if password.is_empty() {
        let mut password2 = lc.read().unwrap().password.clone();
        if password2.is_empty() {
            password2 = lc.read().unwrap().config.password.clone();
            if !password2.is_empty() {
                lc.write().unwrap().password_source = Default::default();
            }
        }
        password2
    } else {
        lc.write().unwrap().password_source = Default::default();
        let mut hasher = Sha256::new();
        hasher.update(password);
        hasher.update(&lc.read().unwrap().hash.salt);
        let res = hasher.finalize();
        let mut login = lc.write().unwrap();
        login.remember = remember;
        login.remember_input = remember;
        res[..].into()
    };
    lc.write().unwrap().password = hash_password.clone();
    let mut hasher2 = Sha256::new();
    hasher2.update(&hash_password[..]);
    hasher2.update(&lc.read().unwrap().hash.challenge);
    hash_password = hasher2.finalize()[..].to_vec();

    send_login(
        lc.clone(),
        os_username,
        os_password,
        hash_password,
        trust,
        peer,
    )
    .await
}

async fn send_switch_login_request(
    lc: Arc<RwLock<LoginConfigHandler>>,
    peer: &mut Stream,
    uuid: Uuid,
) {
    let mut msg_out = Message::new();
    msg_out.set_switch_sides_response(SwitchSidesResponse {
        uuid: Bytes::from(uuid.as_bytes().to_vec()),
        lr: hbb_common::protobuf::MessageField::some(
            lc.read()
                .unwrap()
                .create_login_msg("".to_owned(), "".to_owned(), vec![])
                .login_request()
                .to_owned(),
        ),
        ..Default::default()
    });
    allow_err!(peer.send(&msg_out).await);
}

/// Interface for client to send data and commands.
#[async_trait]
pub trait Interface: Send + Clone + 'static + Sized {
    /// Send message data to remote peer.
    fn send(&self, data: Data);
    fn msgbox(&self, msgtype: &str, title: &str, text: &str, link: &str);
    fn handle_login_error(&self, err: &str) -> bool;
    fn handle_peer_info(&self, pi: PeerInfo);
    fn set_multiple_windows_session(&self, sessions: Vec<WindowsSession>);
    fn on_error(&self, err: &str) {
        self.msgbox("error", "Error", err, "");
    }
    async fn handle_hash(
        &self,
        pass: &str,
        hash: Hash,
        trust: &mut crate::trusted_devices::client::Session,
        peer: &mut Stream,
    ) -> bool;
    async fn handle_login_from_ui(
        &self,
        os_username: String,
        os_password: String,
        password: String,
        remember: bool,
        trust: &mut crate::trusted_devices::client::Session,
        peer: &mut Stream,
    );
    fn on_test_delay(&self, _t: &TestDelay) {}
    async fn handle_test_delay(&self, t: TestDelay, peer: &mut Stream);

    fn get_lch(&self) -> Arc<RwLock<LoginConfigHandler>>;

    fn get_id(&self) -> String {
        self.get_lch().read().unwrap().id.clone()
    }

    fn is_force_relay(&self) -> bool {
        // WebSocket carries signaling and relay traffic but still allows direct ICE.
        self.is_policy_relay() || use_ws()
    }

    fn is_policy_relay(&self) -> bool {
        Config::is_proxy() || self.get_lch().read().unwrap().peer_relay
    }

    fn get_switch_code(&self) -> String {
        match self.get_lch().read().unwrap().switch_uuid.clone() {
            Some(u) if !u.is_empty() => {
                use hbb_common::sodiumoxide::crypto::hash::sha256;
                crate::encode64(sha256::hash(u.as_bytes()).0)
            }
            _ => String::new(),
        }
    }

    fn swap_modifier_mouse(&self, _msg: &mut base::protos::message::MouseEvent) {}

    fn update_direct(&self, direct: Option<bool>) {
        self.get_lch().write().unwrap().direct = direct;
    }

    fn update_received(&self, received: bool) {
        self.get_lch().write().unwrap().received = received;
    }

    fn on_establish_connection_error(&self, err: String) {
        if crate::geodomdesk_auth::requires_login(&err) {
            self.msgbox("account-login-required", "Connection Error", &err, "");
            return;
        }
        let title = "Connection Error";
        let text = err.to_string();
        let lch = self.get_lch();
        let (is_restarting, direct, received) = {
            let lc = lch.read().unwrap();
            (lc.is_restarting_remote_device(), lc.direct, lc.received)
        };
        if is_restarting {
            log::info!("Restart remote device, suppress connection error: {err}");
            // Flutter treats this as a reconnect control event. The text is kept
            // for legacy UI and existing translation reuse.
            self.msgbox("restarting", "Restarting remote device", "Connection in progress. Please wait.", "");
            return;
        }

        let mut relay_hint = false;
        let mut relay_hint_type = "relay-hint";
        // force relay
        let errno = errno::errno().0;
        log::error!("Connection closed: {err}({errno})");
        if direct == Some(true)
            && ((cfg!(windows) && (errno == 10054 || err.contains("10054")))
                || (!cfg!(windows) && (errno == 104 || err.contains("104")))
                || (!err.contains("Failed") && err.contains("deadline")))
        // deadline: https://github.com/rustdesk/rustdesk-server-pro/discussions/325, most likely comes from secure tcp timeout
        {
            relay_hint = true;
            if !received {
                relay_hint_type = "relay-hint2"
            }
        }

        // relay-hint
        if cfg!(feature = "flutter") && relay_hint {
            self.msgbox(relay_hint_type, title, &text, "");
        } else {
            self.msgbox("error", title, &text, "");
        }
    }
}

/// Data used by the client interface.
#[derive(Clone)]
pub enum Data {
    Close,
    RejectInsecureConnection,
    Login((String, String, String, bool)),
    Message(Message),
    // Monotonic enqueue time for local diagnostics only. Never serialized.
    TimedInput(Message, std::time::Instant),
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    InitialClipboard(usize, Option<Message>),
    SendFiles((i32, JobType, String, String, i32, bool, bool)),
    RemoveDirAll((i32, String, bool, bool)),
    ConfirmDeleteFiles((i32, i32)),
    SetNoConfirm(i32),
    RemoveDir((i32, String, bool)),
    RemoveFile((i32, String, i32, bool)),
    CreateDir((i32, String, bool)),
    CancelJob(i32),
    RemovePortForward(i32),
    AddPortForward((i32, String, i32)),
    #[cfg(all(target_os = "windows", not(feature = "flutter")))]
    ToggleClipboardFile,
    NewRDP,
    SetConfirmOverrideFile((i32, i32, bool, bool, bool)),
    AddJob((i32, JobType, String, String, i32, bool, bool)),
    ResumeJob((i32, bool)),
    RecordScreen(bool),
    ElevateDirect,
    ElevateWithLogon(String, String),
    NewVoiceCall,
    CloseVoiceCall,
    ContinueInsecureConnection,
    ResetDecoder(Option<usize>),
    #[cfg(feature = "vram")]
    D3dRenderChanged,
    RecoverVideo(usize),
    RenameFile((i32, String, String, bool)),
    TakeScreenshot((i32, String)),
}

pub async fn confirm_insecure_connection(
    interface: &impl Interface,
    receiver: &mut UnboundedReceiver<Data>,
) -> bool {
    confirm_insecure_connection_with_events(interface, receiver, |_| {}).await
}

pub(crate) async fn confirm_insecure_connection_with_events(
    interface: &impl Interface,
    receiver: &mut UnboundedReceiver<Data>,
    mut on_other: impl FnMut(Data),
) -> bool {
    interface.msgbox(
        "insecure-connection-nocancel-hasclose",
        "Insecure Connection",
        "conn-e2ee-unavailable-tip",
        "",
    );
    while let Some(data) = receiver.recv().await {
        match data {
            Data::ContinueInsecureConnection => return true,
            Data::RejectInsecureConnection => return false,
            Data::Close => return false,
            other => on_other(other),
        }
    }
    false
}

/// Keycode for key events.
#[derive(Clone, Debug)]
pub enum Key {
    ControlKey(ControlKey),
    Chr(u32),
    _Raw(u32),
}

lazy_static::lazy_static! {
    pub static ref KEY_MAP: HashMap<&'static str, Key> =
    [
        ("VK_A", Key::Chr('a' as _)),
        ("VK_B", Key::Chr('b' as _)),
        ("VK_C", Key::Chr('c' as _)),
        ("VK_D", Key::Chr('d' as _)),
        ("VK_E", Key::Chr('e' as _)),
        ("VK_F", Key::Chr('f' as _)),
        ("VK_G", Key::Chr('g' as _)),
        ("VK_H", Key::Chr('h' as _)),
        ("VK_I", Key::Chr('i' as _)),
        ("VK_J", Key::Chr('j' as _)),
        ("VK_K", Key::Chr('k' as _)),
        ("VK_L", Key::Chr('l' as _)),
        ("VK_M", Key::Chr('m' as _)),
        ("VK_N", Key::Chr('n' as _)),
        ("VK_O", Key::Chr('o' as _)),
        ("VK_P", Key::Chr('p' as _)),
        ("VK_Q", Key::Chr('q' as _)),
        ("VK_R", Key::Chr('r' as _)),
        ("VK_S", Key::Chr('s' as _)),
        ("VK_T", Key::Chr('t' as _)),
        ("VK_U", Key::Chr('u' as _)),
        ("VK_V", Key::Chr('v' as _)),
        ("VK_W", Key::Chr('w' as _)),
        ("VK_X", Key::Chr('x' as _)),
        ("VK_Y", Key::Chr('y' as _)),
        ("VK_Z", Key::Chr('z' as _)),
        ("VK_0", Key::Chr('0' as _)),
        ("VK_1", Key::Chr('1' as _)),
        ("VK_2", Key::Chr('2' as _)),
        ("VK_3", Key::Chr('3' as _)),
        ("VK_4", Key::Chr('4' as _)),
        ("VK_5", Key::Chr('5' as _)),
        ("VK_6", Key::Chr('6' as _)),
        ("VK_7", Key::Chr('7' as _)),
        ("VK_8", Key::Chr('8' as _)),
        ("VK_9", Key::Chr('9' as _)),
        ("VK_COMMA", Key::Chr(',' as _)),
        ("VK_SLASH", Key::Chr('/' as _)),
        ("VK_SEMICOLON", Key::Chr(';' as _)),
        ("VK_QUOTE", Key::Chr('\'' as _)),
        ("VK_LBRACKET", Key::Chr('[' as _)),
        ("VK_RBRACKET", Key::Chr(']' as _)),
        ("VK_BACKSLASH", Key::Chr('\\' as _)),
        ("VK_MINUS", Key::Chr('-' as _)),
        ("VK_PLUS", Key::Chr('=' as _)), // it is =, but sciter return VK_PLUS
        ("VK_DIVIDE", Key::ControlKey(ControlKey::Divide)), // numpad
        ("VK_MULTIPLY", Key::ControlKey(ControlKey::Multiply)), // numpad
        ("VK_SUBTRACT", Key::ControlKey(ControlKey::Subtract)), // numpad
        ("VK_ADD", Key::ControlKey(ControlKey::Add)), // numpad
        ("VK_DECIMAL", Key::ControlKey(ControlKey::Decimal)), // numpad
        ("VK_F1", Key::ControlKey(ControlKey::F1)),
        ("VK_F2", Key::ControlKey(ControlKey::F2)),
        ("VK_F3", Key::ControlKey(ControlKey::F3)),
        ("VK_F4", Key::ControlKey(ControlKey::F4)),
        ("VK_F5", Key::ControlKey(ControlKey::F5)),
        ("VK_F6", Key::ControlKey(ControlKey::F6)),
        ("VK_F7", Key::ControlKey(ControlKey::F7)),
        ("VK_F8", Key::ControlKey(ControlKey::F8)),
        ("VK_F9", Key::ControlKey(ControlKey::F9)),
        ("VK_F10", Key::ControlKey(ControlKey::F10)),
        ("VK_F11", Key::ControlKey(ControlKey::F11)),
        ("VK_F12", Key::ControlKey(ControlKey::F12)),
        ("VK_ENTER", Key::ControlKey(ControlKey::Return)),
        ("VK_CANCEL", Key::ControlKey(ControlKey::Cancel)),
        ("VK_BACK", Key::ControlKey(ControlKey::Backspace)),
        ("VK_TAB", Key::ControlKey(ControlKey::Tab)),
        ("VK_CLEAR", Key::ControlKey(ControlKey::Clear)),
        ("VK_RETURN", Key::ControlKey(ControlKey::Return)),
        ("VK_SHIFT", Key::ControlKey(ControlKey::Shift)),
        ("VK_CONTROL", Key::ControlKey(ControlKey::Control)),
        ("VK_MENU", Key::ControlKey(ControlKey::Alt)),
        ("VK_PAUSE", Key::ControlKey(ControlKey::Pause)),
        ("VK_CAPITAL", Key::ControlKey(ControlKey::CapsLock)),
        ("VK_KANA", Key::ControlKey(ControlKey::Kana)),
        ("VK_HANGUL", Key::ControlKey(ControlKey::Hangul)),
        ("VK_JUNJA", Key::ControlKey(ControlKey::Junja)),
        ("VK_FINAL", Key::ControlKey(ControlKey::Final)),
        ("VK_HANJA", Key::ControlKey(ControlKey::Hanja)),
        ("VK_KANJI", Key::ControlKey(ControlKey::Kanji)),
        ("VK_ESCAPE", Key::ControlKey(ControlKey::Escape)),
        ("VK_CONVERT", Key::ControlKey(ControlKey::Convert)),
        ("VK_SPACE", Key::ControlKey(ControlKey::Space)),
        ("VK_PRIOR", Key::ControlKey(ControlKey::PageUp)),
        ("VK_NEXT", Key::ControlKey(ControlKey::PageDown)),
        ("VK_END", Key::ControlKey(ControlKey::End)),
        ("VK_HOME", Key::ControlKey(ControlKey::Home)),
        ("VK_LEFT", Key::ControlKey(ControlKey::LeftArrow)),
        ("VK_UP", Key::ControlKey(ControlKey::UpArrow)),
        ("VK_RIGHT", Key::ControlKey(ControlKey::RightArrow)),
        ("VK_DOWN", Key::ControlKey(ControlKey::DownArrow)),
        ("VK_SELECT", Key::ControlKey(ControlKey::Select)),
        ("VK_PRINT", Key::ControlKey(ControlKey::Print)),
        ("VK_EXECUTE", Key::ControlKey(ControlKey::Execute)),
        ("VK_SNAPSHOT", Key::ControlKey(ControlKey::Snapshot)),
        ("VK_SCROLL", Key::ControlKey(ControlKey::Scroll)),
        ("VK_INSERT", Key::ControlKey(ControlKey::Insert)),
        ("VK_DELETE", Key::ControlKey(ControlKey::Delete)),
        ("VK_HELP", Key::ControlKey(ControlKey::Help)),
        ("VK_SLEEP", Key::ControlKey(ControlKey::Sleep)),
        ("VK_SEPARATOR", Key::ControlKey(ControlKey::Separator)),
        ("VK_NUMPAD0", Key::ControlKey(ControlKey::Numpad0)),
        ("VK_NUMPAD1", Key::ControlKey(ControlKey::Numpad1)),
        ("VK_NUMPAD2", Key::ControlKey(ControlKey::Numpad2)),
        ("VK_NUMPAD3", Key::ControlKey(ControlKey::Numpad3)),
        ("VK_NUMPAD4", Key::ControlKey(ControlKey::Numpad4)),
        ("VK_NUMPAD5", Key::ControlKey(ControlKey::Numpad5)),
        ("VK_NUMPAD6", Key::ControlKey(ControlKey::Numpad6)),
        ("VK_NUMPAD7", Key::ControlKey(ControlKey::Numpad7)),
        ("VK_NUMPAD8", Key::ControlKey(ControlKey::Numpad8)),
        ("VK_NUMPAD9", Key::ControlKey(ControlKey::Numpad9)),
        ("Apps", Key::ControlKey(ControlKey::Apps)),
        ("Meta", Key::ControlKey(ControlKey::Meta)),
        ("RAlt", Key::ControlKey(ControlKey::RAlt)),
        ("RWin", Key::ControlKey(ControlKey::RWin)),
        ("RControl", Key::ControlKey(ControlKey::RControl)),
        ("RShift", Key::ControlKey(ControlKey::RShift)),
        ("CTRL_ALT_DEL", Key::ControlKey(ControlKey::CtrlAltDel)),
        ("LOCK_SCREEN", Key::ControlKey(ControlKey::LockScreen)),
    ].iter().cloned().collect();
}

// Keep a previous rejection as the cause if a slower route only failed to
// dial. The last error stays the display text for existing CLI callers.
fn record_route_error(previous: Option<Error>, err: Error) -> Error {
    match previous {
        Some(previous)
            if manual_retry_for_start_error(&err) && !manual_retry_for_start_error(&previous) =>
        {
            previous.context(err)
        }
        _ => err,
    }
}

// Only a local socket failure after the connection attempts have finished
// qualifies. A peer's error text alone must never offer another connection.
fn manual_retry_for_start_error(err: &Error) -> bool {
    #[cfg(unix)]
    use hbb_common::libc::{EHOSTUNREACH, ENETDOWN, ENETUNREACH};

    // Only the dial context's immediate cause belongs to this route. A
    // previous handshake failure can also contain a nested socket error.
    let Some(cause) = err
        .chain()
        .nth(1)
        .and_then(|source| source.downcast_ref::<std::io::Error>())
    else {
        return false;
    };
    if !err.to_string().starts_with("Failed to connect to ") {
        return false;
    }
    match cause.raw_os_error() {
        #[cfg(unix)]
        Some(ENETDOWN | ENETUNREACH | EHOSTUNREACH) => true,
        // Winsock network/host unreachable and name lookup failures.
        #[cfg(windows)]
        Some(10050 | 10051 | 10065 | 11001 | 11002 | 11004) => true,
        // lookup_host uses this fixed prefix followed by the OS resolver's text.
        None => {
            cause.kind() == std::io::ErrorKind::AddrNotAvailable
                || (cause.kind() != std::io::ErrorKind::PermissionDenied
                    && cause
                        .to_string()
                        .starts_with("failed to lookup address information: "))
        }
        _ => false,
    }
}

/// Check if the given message is an error and can be retried.
///
/// # Arguments
///
/// * `msgtype` - The message type.
/// * `title` - The title of the message.
/// * `text` - The text of the message.
#[inline]
pub fn check_if_retry(msgtype: &str, title: &str, text: &str, retry_for_relay: bool) -> bool {
    if msgtype != "error"
        || title != "Connection Error"
        || crate::geodomdesk_auth::requires_login(text)
    {
        return false;
    }
    if retry_for_relay && (text.contains("10054") || text.contains("104")) {
        return true;
    }
    let text = text.to_lowercase();
    !text.contains("offline")
        && !text.contains("not exist")
        && (!text.contains("handshake")
            // https://github.com/snapview/tungstenite-rs/blob/e7e060a89a72cb08e31c25a6c7284dc1bd982e23/src/error.rs#L248
            || text.contains("connection reset without closing handshake") && use_ws())
        && !text.contains("failed")
        && !text.contains("resolve")
        && !text.contains("mismatch")
        && !text.contains("manually")
        && !text.contains("restricted")
        && !text.contains("incoming only")
        && !text.contains("not allowed")
}

#[cfg(test)]
mod retry_tests {
    use super::{check_if_retry, manual_retry_for_start_error, record_route_error, Client, Error};
    use std::io;

    fn dial_error(cause: io::Error) -> Error {
        let message = format!("Failed to connect to example.invalid:21116: {cause}");
        Error::new(cause).context(message)
    }

    #[test]
    fn exhausted_dns_and_route_failures_offer_only_manual_retry() {
        for cause in [
            io::Error::other("failed to lookup address information: Name or service not known"),
            io::Error::other(
                "failed to lookup address information: Temporary failure in name resolution",
            ),
            io::ErrorKind::AddrNotAvailable.into(),
            #[cfg(unix)]
            io::Error::from_raw_os_error(hbb_common::libc::ENETUNREACH),
            #[cfg(windows)]
            io::Error::from_raw_os_error(10051),
            #[cfg(windows)]
            io::Error::from_raw_os_error(11001),
        ] {
            let err = dial_error(cause);
            let text = err.to_string();
            assert!(manual_retry_for_start_error(&err));
            assert!(!manual_retry_for_start_error(&Error::msg(text.clone())));
            let public = Client::start_error(err);
            assert_eq!(public.to_string(), format!("{text}: Please try later"));
            assert!(!public.is::<io::Error>());
            assert!(!check_if_retry(
                "error-manual-reconnect",
                "Connection Error",
                &text,
                true
            ));
        }
    }

    #[test]
    fn a_late_lookup_failure_does_not_make_a_refusal_retryable() {
        let dns = || dial_error(io::ErrorKind::AddrNotAvailable.into());
        let expected = Client::start_error(dns()).to_string();
        let mixed = record_route_error(Some(Error::msg("Key mismatch")), dns());
        assert_eq!(mixed.root_cause().to_string(), "Key mismatch");
        assert!(!manual_retry_for_start_error(&mixed));
        assert_eq!(Client::start_error(mixed).to_string(), expected);
        let denied = dial_error(io::ErrorKind::PermissionDenied.into());
        let mixed = record_route_error(Some(denied), dns());
        assert!(!manual_retry_for_start_error(&mixed));
        let secure = dns().context("Failed to secure tcp");
        let mixed = record_route_error(Some(secure), dns());
        assert!(!manual_retry_for_start_error(&mixed));
        assert_eq!(Client::start_error(mixed).to_string(), expected);
        let offline = record_route_error(Some(dns()), dns());
        assert!(manual_retry_for_start_error(&offline));
    }

    #[test]
    fn refusals_and_protocol_errors_do_not_offer_manual_retry() {
        for err in [
            dial_error(io::ErrorKind::PermissionDenied.into()),
            dial_error(io::ErrorKind::ConnectionRefused.into()),
            dial_error(io::ErrorKind::TimedOut.into()),
            dial_error(io::ErrorKind::AddrNotAvailable.into()).context("Failed to secure tcp"),
            Error::msg("Rejected manually by the peer"),
            Error::msg("Invalid account or password"),
            Error::msg("Please upgrade your client"),
        ] {
            assert!(!manual_retry_for_start_error(&err), "{err}");
        }
        let login = "Failed to connect via relay server: Invalid account or password";
        assert_eq!(Client::start_error(Error::msg(login)).to_string(), login);
    }

    #[test]
    fn incoming_only_error_is_not_retryable() {
        assert!(!check_if_retry(
            "error",
            "Connection Error",
            "Incoming only mode",
            false,
        ));
    }
}

pub async fn hc_connection(
    feedback: i32,
    rendezvous_server: String,
    token: &str,
) -> Option<tokio::sync::mpsc::UnboundedSender<()>> {
    if feedback == 0 || rendezvous_server.is_empty() || token.is_empty() {
        return None;
    }
    let (tx, rx) = unbounded_channel::<()>();
    let token = token.to_owned();
    tokio::spawn(async move {
        allow_err!(hc_connection_(rendezvous_server, rx, token).await);
    });
    Some(tx)
}

async fn hc_connection_(
    rendezvous_server: String,
    mut rx: UnboundedReceiver<()>,
    token: String,
) -> ResultType<()> {
    let mut timer = crate::rustdesk_interval(interval(crate::TIMER_OUT));
    let mut last_recv_msg = Instant::now();
    let mut keep_alive = crate::DEFAULT_KEEP_ALIVE;

    let host = check_port(&rendezvous_server, RENDEZVOUS_PORT);
    let mut conn = connect_tcp(host.clone(), CONNECT_TIMEOUT).await?;
    let key = crate::get_key(true).await;
    crate::secure_tcp_required(&mut conn, &key).await?;
    let mut msg_out = RendezvousMessage::new();
    msg_out.set_hc(HealthCheck {
        token,
        ..Default::default()
    });
    conn.send(&msg_out).await?;
    loop {
        tokio::select! {
            res = rx.recv() => {
                if res.is_none() {
                    log::debug!("HC connection is closed as controlling connection exits");
                    break;
                }
            }
            res = conn.next() => {
                last_recv_msg = Instant::now();
                let bytes = res.ok_or_else(|| anyhow!("Rendezvous connection is reset by the peer"))??;
                if bytes.is_empty() {
                    conn.send_bytes(bytes::Bytes::new()).await?;
                    continue; // heartbeat
                }
                let msg = RendezvousMessage::parse_from_bytes(&bytes)?;
                match msg.union {
                    Some(rendezvous_message::Union::RegisterPkResponse(rpr)) => {
                        if rpr.keep_alive > 0 {
                            keep_alive = rpr.keep_alive * 1000;
                            log::info!("keep_alive: {}ms", keep_alive);
                        }
                    }
                    _ => {}
                }
            }
            _  = timer.tick() => {
                // https://www.emqx.com/en/blog/mqtt-keep-alive
                if last_recv_msg.elapsed().as_millis() as u64 > keep_alive as u64 * 3 / 2 {
                    bail!("HC connection is timeout");
                }
            }
        }
    }
    Ok(())
}

pub mod peer_online {
    use hbb_common::{
        anyhow::bail,
        config::{Config, CONNECT_TIMEOUT, READ_TIMEOUT},
        log,
        rendezvous_proto::*,
        socket_client::{connect_tcp, split_host_port},
        ResultType, Stream,
    };

    pub(crate) const PRESENCE_BATCH: usize = 1_000;

    pub async fn query_online_states<F: Fn(Vec<String>, Vec<String>)>(mut ids: Vec<String>, f: F) {
        // Apply completed batches immediately. A failed lookup tells us
        // nothing about the peers in that batch or subsequent batches.
        while !ids.is_empty() {
            let tail = (ids.len() > PRESENCE_BATCH).then(|| ids.split_off(PRESENCE_BATCH));
            match lookup_online_states(ids).await {
                Ok((onlines, offlines)) => f(onlines, offlines),
                Err(e) => {
                    log::trace!("query onlines, {}", &e);
                    break;
                }
            }
            let Some(next) = tail else { break };
            ids = next;
        }
    }

    fn online_endpoint(server: &str) -> ResultType<String> {
        match split_host_port(server) {
            Some((host, port)) if !host.is_empty() && (2..=65535).contains(&port) => {
                Ok(format!("{}:{}", host, port - 1))
            }
            _ => bail!("Invalid server address: {}", server),
        }
    }

    async fn create_online_stream() -> ResultType<Stream> {
        let (server, _, _) = crate::get_rendezvous_server(READ_TIMEOUT).await;
        connect_tcp(online_endpoint(&server)?, CONNECT_TIMEOUT).await
    }

    pub(crate) async fn lookup_online_states(
        ids: Vec<String>,
    ) -> ResultType<(Vec<String>, Vec<String>)> {
        if ids.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut msg_out = RendezvousMessage::new();
        msg_out.set_online_request(OnlineRequest {
            id: Config::get_id(),
            peers: ids,
            ..Default::default()
        });

        let mut socket = create_online_stream().await?;
        socket.send(&msg_out).await?;
        // Retry for 2 times to get the online response
        for _ in 0..2 {
            if let Some(msg_in) = crate::get_next_nonkeyexchange_msg(&mut socket, Some(3_000)).await
            {
                match msg_in.union {
                    Some(rendezvous_message::Union::OnlineResponse(online_response)) => {
                        return split_states(
                            msg_out.take_online_request().peers,
                            &online_response.states,
                        );
                    }
                    _ => {
                        // ignore
                    }
                }
            } else {
                // TODO: Make sure socket closed?
                bail!("Online stream receives None");
            }
        }

        bail!("Failed to query online states, no online response");
    }

    fn split_states(ids: Vec<String>, states: &[u8]) -> ResultType<(Vec<String>, Vec<String>)> {
        let required_len = ids.len().div_ceil(u8::BITS as usize);
        if states.len() < required_len {
            bail!(
                "Invalid online response: expected at least {required_len} state bytes, got {}",
                states.len()
            );
        }
        let mut onlines = Vec::new();
        let mut offlines = Vec::new();
        for (i, id) in ids.into_iter().enumerate() {
            if states[i / 8] & (0x80 >> (i % 8)) != 0 {
                onlines.push(id);
            } else {
                offlines.push(id);
            }
        }
        Ok((onlines, offlines))
    }

    #[cfg(test)]
    mod tests {
        use crate::client::Client;
        use hbb_common::rendezvous_proto::IceCandidate;

        #[test]
        fn partial_presence_byte_preserves_order_and_rejects_missing_states() {
            let ids = || (0..10).map(|id| id.to_string()).collect();
            let (online, offline) = super::split_states(ids(), &[0x81, 0x7f]).unwrap();
            assert_eq!(online, ["0", "7", "9"]);
            assert_eq!(offline, ["1", "2", "3", "4", "5", "6", "8"]);
            assert!(super::split_states(ids(), &[0x81]).is_err());
        }

        #[test]
        fn online_endpoint_handles_dns_ipv4_and_bracketed_ipv6() {
            for host in ["example.org", "192.0.2.1", "[2001:db8::1]", "[::1]"] {
                assert_eq!(
                    super::online_endpoint(&format!("{host}:21116")).unwrap(),
                    format!("{host}:21115")
                );
            }
            for addr in ["example.org:1", "example.org:65536", "[::1]", ":21116"] {
                assert!(super::online_endpoint(addr).is_err());
            }
        }

        #[test]
        fn accepts_webrtc_ice_by_session_key_only() {
            let ice = IceCandidate {
                session_key: "session-a".to_owned(),
                candidate: "candidate-json".to_owned(),
                ..Default::default()
            };

            assert!(Client::is_expected_webrtc_ice_candidate(&ice, "session-a"));
            assert!(!Client::is_expected_webrtc_ice_candidate(&ice, "session-b"));
        }
    }
}

#[derive(Default)]
pub(crate) struct UdpMapping {
    pub(crate) port: u16,
    pub(crate) proof: bytes::Bytes,
}

pub(crate) fn native_udp_allowed() -> bool {
    !Config::is_proxy() && !use_ws() && !crate::is_udp_disabled()
}

async fn start_udp_probe(
    server: &str,
) -> (
    Option<Arc<UdpSocket>>,
    Option<oneshot::Receiver<UdpMapping>>,
    Option<tokio::time::Instant>,
) {
    if !native_udp_allowed() {
        return (None, None, None);
    }
    let Ok((socket, addr)) = new_direct_udp_for_unverified(server).await else {
        return (None, None, None);
    };
    let (port_tx, port_rx) = oneshot::channel();
    let sent_at = tokio::time::Instant::now();
    let probe_socket = socket.clone();
    tokio::spawn(async move {
        allow_err!(test_udp_uat(probe_socket, addr, port_tx, false).await);
    });
    (Some(socket), Some(port_rx), Some(sent_at))
}

async fn collect_udp_probe(
    probe: Option<oneshot::Receiver<UdpMapping>>,
    deadline: tokio::time::Instant,
) -> UdpMapping {
    let Some(mut probe) = probe else {
        return UdpMapping::default();
    };
    if let Ok(mapping) = probe.try_recv() {
        return mapping;
    }
    tokio::time::timeout_at(deadline, probe)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

#[cfg(test)]
mod native_udp_probe_tests {
    use super::*;

    #[tokio::test]
    async fn prefers_verified_mapping_when_legacy_reply_arrives_first() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let answer = async {
            let mut buf = [0; 256];
            let (_, address) = server.recv_from(&mut buf).await.unwrap();
            let mut message = RendezvousMessage::new();
            message.set_test_nat_response(hbb_common::rendezvous_proto::TestNatResponse {
                port: i32::from(address.port()),
                ..Default::default()
            });
            server.send_to(&message.write_to_bytes().unwrap(), address).await.unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;
            message.mut_test_nat_response().udp_mapping = bytes::Bytes::from_static(&[7; 20]);
            server.send_to(&message.write_to_bytes().unwrap(), address).await.unwrap();
        };
        let (mapping, ()) = tokio::join!(probe_punch_mapping(client, server_addr), answer);
        assert_eq!(mapping.proof.as_ref(), &[7; 20]);
    }

    #[tokio::test]
    async fn waits_for_the_native_udp_reply_from_the_selected_server_without_webrtc() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let (send, receive) = oneshot::channel();
        let responder = async {
            let mut bytes = [0; 256];
            let (size, addr) = server.recv_from(&mut bytes).await.unwrap();
            assert!(RendezvousMessage::parse_from_bytes(&bytes[..size]).unwrap().has_test_nat_request());
            let mut response = RendezvousMessage::new();
            response.set_test_nat_response(hbb_common::rendezvous_proto::TestNatResponse {
                port: if addr.port() == 1 { 2 } else { 1 },
                ..Default::default()
            });
            other.send_to(&response.write_to_bytes().unwrap(), addr).await.unwrap();
            tokio::time::sleep(Duration::from_millis(25)).await;
            response.mut_test_nat_response().port = i32::from(addr.port());
            server.send_to(&response.write_to_bytes().unwrap(), addr).await.unwrap();
        };
        let deadline = tokio::time::Instant::now() + Client::UDP_NAT_TEST_GRACE;
        let (result, _, port) = tokio::join!(
            test_udp_uat(client.clone(), server_addr, send, false),
            responder,
            collect_udp_probe(Some(receive), deadline),
        );
        result.unwrap();
        assert_eq!(port.port, client.local_addr().unwrap().port());
    }

    #[tokio::test]
    async fn udp_probe_reuses_its_socket_for_legacy_signaling() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let (send, receive) = oneshot::channel();
        let responder = async {
            let mut bytes = [0; 256];
            let (size, first) = server.recv_from(&mut bytes).await.unwrap();
            assert!(size > 16);
            let (size, fallback) = server.recv_from(&mut bytes).await.unwrap();
            assert!(size <= 16);
            assert_eq!(first, fallback);
            let mut response = RendezvousMessage::new();
            response.set_test_nat_response(TestNatResponse {
                port: i32::from(fallback.port()),
                ..Default::default()
            });
            server.send_to(&response.write_to_bytes().unwrap(), fallback).await.unwrap();
        };
        let deadline = tokio::time::Instant::now() + Client::UDP_NAT_TEST_GRACE;
        let (result, _, mapping) = tokio::join!(
            test_udp_uat(client.clone(), server_addr, send, false),
            responder,
            collect_udp_probe(Some(receive), deadline),
        );
        result.unwrap();
        assert_eq!(mapping.port, client.local_addr().unwrap().port());
        assert!(mapping.proof.is_empty());
    }

    #[tokio::test]
    async fn missing_udp_reply_expires_and_cancels_the_probe() {
        let (mut send, receive) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(10);
        assert_eq!(collect_udp_probe(Some(receive), deadline).await.port, 0);
        send.closed().await;
    }
}

pub(crate) async fn probe_punch_mapping(socket: Arc<UdpSocket>, server_addr: SocketAddr) -> UdpMapping {
    let (tx, rx) = oneshot::channel();
    if let Err(err) = test_udp_uat(socket, server_addr, tx, true).await {
        log::debug!("could not probe the punch socket: {err}");
    }
    rx.await.unwrap_or_default()
}

async fn test_udp_uat(
    udp_socket: Arc<UdpSocket>,
    server_addr: SocketAddr,
    mut result_tx: oneshot::Sender<UdpMapping>,
    require_proof: bool,
) -> ResultType<()> {
    if result_tx.is_closed() || !native_udp_allowed() {
        return Ok(());
    }
    // This exact socket advertises the mapping and later talks to the peer.
    const FIRST_RETRY: Duration = Duration::from_millis(20);
    const MAX_INTERVAL: Duration = Duration::from_millis(200);
    const PROOF_GRACE: Duration = Duration::from_millis(60);
    let started = tokio::time::Instant::now();
    let mut finish_at = started + Client::UDP_NAT_TEST_GRACE;
    let mut legacy_mapping = UdpMapping::default();
    let mut request = RendezvousMessage::new();
    request.set_test_nat_request(TestNatRequest::default());
    let legacy = request.write_to_bytes()?;
    // The extra request bytes budget the reply, including the observed IP and proof.
    request.mut_test_nat_request().udp_mapping_probe = bytes::Bytes::from_static(&[0; 48]);
    let extended = request.write_to_bytes()?;
    let mut packets_sent = usize::from(udp_socket.send_to(&extended, server_addr).await.is_ok());
    let mut interval = FIRST_RETRY;
    let mut next_send = started + interval;
    let mut legacy_retry = true;
    let mut buf = [0u8; 1500];

    let mapping = loop {
        tokio::select! {
            _ = result_tx.closed() => break UdpMapping::default(),
            _ = tokio::time::sleep_until(finish_at) => break legacy_mapping,
            _ = tokio::time::sleep_until(next_send) => {
                if !native_udp_allowed() {
                    break UdpMapping::default();
                }
                // Older servers accept only the short probe. A missed extended
                // probe is retried on the same socket and shares the deadline.
                let packet = if !require_proof && legacy_retry { &legacy } else { &extended };
                if let Err(err) = udp_socket.send_to(packet, server_addr).await {
                    log::trace!("UDP NAT probe send failed: {err}");
                } else {
                    packets_sent += 1;
                }
                legacy_retry = !legacy_retry;
                interval = (interval + interval / 2).min(MAX_INTERVAL);
                next_send = tokio::time::Instant::now() + interval;
            }
            received = udp_socket.recv_from(&mut buf) => {
                match received {
                    Ok((size, source)) if source == server_addr => {
                        if let Ok(message) = RendezvousMessage::parse_from_bytes(&buf[..size]) {
                            if let Some(rendezvous_message::Union::TestNatResponse(response)) = message.union {
                                if let Ok(port) = u16::try_from(response.port) {
                                    if port != 0 {
                                        let proof = match response.udp_mapping.len() {
                                            20 | 32 => response.udp_mapping,
                                            _ => bytes::Bytes::new(),
                                        };
                                        if !proof.is_empty() {
                                            break UdpMapping { port, proof };
                                        }
                                        if !require_proof && legacy_mapping.port == 0 {
                                            legacy_mapping.port = port;
                                            finish_at = finish_at.min(tokio::time::Instant::now() + PROOF_GRACE);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        if let Some(n) = UDP_UAT_ERR_LOG.due() {
                            log::warn!("UDP NAT test socket error x{n}, last: {err}");
                        }
                        hbb_common::sleep(0.01).await;
                    }
                }
            }
        }
    };
    log::debug!(
        "UDP NAT probe to {server_addr} in {:?}: port={}, mapping_proof={}, packets={packets_sent}",
        started.elapsed(),
        mapping.port,
        !mapping.proof.is_empty(),
    );
    let _ = result_tx.send(mapping);
    Ok(())
}

#[inline]
async fn udp_nat_connect(
    socket: Arc<UdpSocket>,
    typ: &'static str,
    ms_timeout: u64,
) -> ResultType<(Stream, Option<KcpStream>, &'static str)> {
    if !native_udp_allowed() {
        bail!("UDP disabled by network settings");
    }
    hbb_common::timeout(ms_timeout.max(1), crate::punch_udp(socket.clone(), false))
        .await
        .map_err(|_| anyhow!("UDP punch timed out after {}ms", ms_timeout))?
        .map_err(|err| {
            log::debug!("{err}");
            anyhow!(err)
        })?;
    let res = KcpStream::connect(socket, Duration::from_millis(ms_timeout))
        .await
        .map_err(|err| {
            log::debug!("Failed to connect KCP stream: {}", err);
            anyhow!(err)
        })?;
    Ok((res.1, Some(res.0), typ))
}

#[cfg(test)]
mod webrtc_race_tests {
    use super::race_transports_prefer_direct;
    use hbb_common::{
        anyhow::anyhow,
        futures::future::{BoxFuture, FutureExt},
        tokio,
        tokio::time::{sleep, Duration, Instant},
        ResultType,
    };

    fn ok_after(ms: u64, tag: &'static str) -> BoxFuture<'static, ResultType<&'static str>> {
        async move {
            sleep(Duration::from_millis(ms)).await;
            Ok(tag)
        }
        .boxed()
    }

    fn err_after(ms: u64, what: &'static str) -> BoxFuture<'static, ResultType<&'static str>> {
        async move {
            sleep(Duration::from_millis(ms)).await;
            Err(anyhow!(what))
        }
        .boxed()
    }

    const NOT_P2P: fn(&&'static str) -> bool = |_| false;

    // A direct result must win even when it lands first — the LAN ordering, where ICE beats the
    // relay's TCP connect. Parking it as if it were a relay commits the relay on arrival.
    #[tokio::test]
    async fn direct_result_wins_even_when_it_arrives_first() {
        let got = race_transports_prefer_direct(
            ok_after(10, "direct"),
            vec![ok_after(120, "relay")],
            60_000,
            |result| *result == "direct",
        )
        .await
        .unwrap();
        assert_eq!(got, "direct");
    }

    #[tokio::test]
    async fn webrtc_preferred_over_faster_relay_within_window() {
        let got = race_transports_prefer_direct(
            ok_after(120, "webrtc"),
            vec![ok_after(10, "relay")],
            60_000,
            NOT_P2P,
        )
        .await
        .unwrap();
        assert_eq!(got, "webrtc");
    }

    // The preferred branch runs a whole punch attempt, so it can itself end in a relay. That must
    // not preempt a direct punch still in flight on the fallback branch.
    #[tokio::test]
    async fn relay_from_preferred_branch_does_not_preempt_a_direct_fallback() {
        let got = race_transports_prefer_direct(
            ok_after(10, "preferred-relay"),
            vec![ok_after(120, "direct")],
            60_000,
            |tag| *tag == "direct",
        )
        .await
        .unwrap();
        assert_eq!(got, "direct");
    }

    // ...but it is still committed once nothing direct can arrive.
    #[tokio::test]
    async fn relay_from_preferred_branch_committed_when_fallback_fails() {
        let got = race_transports_prefer_direct(
            ok_after(10, "preferred-relay"),
            vec![err_after(50, "punch failed")],
            60_000,
            NOT_P2P,
        )
        .await
        .unwrap();
        assert_eq!(got, "preferred-relay");
    }

    #[tokio::test]
    async fn unfinished_ipv6_still_beats_held_relay() {
        let start = Instant::now();
        let got = race_transports_prefer_direct(
            ok_after(60_000, "webrtc"),
            vec![ok_after(10, "relay"), ok_after(100, "ipv6")],
            1_000,
            |t| *t == "ipv6",
        )
        .await
        .unwrap();
        assert_eq!(got, "ipv6");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    // WebRTC fails first (others still racing), then a relay arrives with a direct attempt still
    // unfinished behind it. The relay must not be committed while that direct attempt can win.
    #[tokio::test]
    async fn relay_does_not_preempt_unfinished_direct_after_webrtc_fails() {
        let got = race_transports_prefer_direct(
            err_after(5, "webrtc dead"),
            vec![ok_after(10, "relay"), ok_after(100, "ipv6")],
            60_000,
            |t| *t == "ipv6",
        )
        .await
        .unwrap();
        assert_eq!(got, "ipv6");
    }

    #[tokio::test]
    async fn held_relay_committed_when_window_expires() {
        let start = Instant::now();
        let got = race_transports_prefer_direct(
            ok_after(60_000, "webrtc"),
            vec![ok_after(10, "relay")],
            150,
            NOT_P2P,
        )
        .await
        .unwrap();
        assert_eq!(got, "relay");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn held_relay_committed_when_webrtc_fails() {
        let start = Instant::now();
        let got = race_transports_prefer_direct(
            err_after(50, "webrtc dead"),
            vec![ok_after(10, "relay")],
            60_000,
            NOT_P2P,
        )
        .await
        .unwrap();
        assert_eq!(got, "relay");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn relay_committed_directly_after_webrtc_failed() {
        let got = race_transports_prefer_direct(
            err_after(5, "webrtc dead"),
            vec![ok_after(100, "relay")],
            60_000,
            NOT_P2P,
        )
        .await
        .unwrap();
        assert_eq!(got, "relay");
    }

    #[tokio::test]
    async fn webrtc_still_wins_past_window_when_relay_dead() {
        let got = race_transports_prefer_direct(
            ok_after(300, "webrtc"),
            vec![err_after(10, "relay dead")],
            50,
            NOT_P2P,
        )
        .await
        .unwrap();
        assert_eq!(got, "webrtc");
    }

    #[tokio::test]
    async fn p2p_transport_committed_immediately() {
        let start = Instant::now();
        let got = race_transports_prefer_direct(
            ok_after(60_000, "webrtc"),
            vec![ok_after(10, "ipv6")],
            60_000,
            |t| *t == "ipv6",
        )
        .await
        .unwrap();
        assert_eq!(got, "ipv6");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    // Both legs get the same rendezvous refusal; the UI needs the text verbatim, e.g. the
    // offline auto-retry matches it whole. Either leg may fail last.
    #[tokio::test]
    async fn same_failure_on_both_legs_reported_once() {
        for (webrtc_ms, fallback_ms) in [(10, 20), (20, 10)] {
            let err = race_transports_prefer_direct(
                err_after(webrtc_ms, "Remote desktop is offline"),
                vec![err_after(fallback_ms, "Remote desktop is offline")],
                60_000,
                NOT_P2P,
            )
            .await
            .unwrap_err();
            assert_eq!(err.to_string(), "Remote desktop is offline");
        }
    }
}

#[cfg(test)]
#[path = "client/tests/trusted_devices_tests.rs"]
mod trusted_devices_tests;

#[cfg(test)]
mod auto_login_tests {
    use super::*;

    #[test]
    fn hidden_os_password_skips_auto_login_with_a_saved_password() {
        let mut login = LoginConfigHandler::default();
        login.config.lock_after_session_end.v = true;
        let options = &mut login.config.options;
        options.insert("auto-login".into(), "Y".into());
        options.insert("os-password".into(), "saved".into());

        let key = keys::OPTION_HIDE_TOOLBAR_OS_PASSWORD;
        let settings = &config::BUILTIN_SETTINGS;
        let previous = settings.write().unwrap().insert(key.into(), "Y".into());
        let hidden = login.should_auto_login();
        settings.write().unwrap().remove(key);
        let visible = login.should_auto_login();
        if let Some(value) = previous {
            settings.write().unwrap().insert(key.into(), value);
        }

        assert!(hidden.is_empty());
        assert_eq!(visible, "saved");
    }
}

#[cfg(test)]
mod kx_tests {
    use super::*;
    use hbb_common::{
        sodiumoxide::crypto::box_,
        tcp::{Encrypt, FramedStream, KxTranscript, KX_VERSION_LATEST},
    };

    const PEER_ID: &str = "123456789";

    /// What the stand-in controlled peer saw: the version the controller picked, and whether the
    /// controller's first application message decrypted.
    struct Seen {
        picked: u32,
        decrypted: bool,
    }

    fn test_delay(time: i64) -> Message {
        let mut msg = Message::new();
        msg.set_test_delay(TestDelay {
            time,
            ..Default::default()
        });
        msg
    }

    fn delay_in(bytes: &[u8]) -> Option<i64> {
        match Message::parse_from_bytes(bytes).ok()?.union? {
            message::Union::TestDelay(t) => Some(t.time),
            _ => None,
        }
    }

    /// A stand-in controlled peer on loopback. It advertises `advertised` in its signed identity
    /// and runs the key under `run`, or under the version the controller picked when `run` is
    /// `None`, then sends one message and reads one. Returns the host, its identity as the
    /// rendezvous server would sign it, and what it saw.
    async fn controlled_stub(
        advertised: u32,
        run: Option<u32>,
        rs_sk: sign::SecretKey,
    ) -> (String, Vec<u8>, oneshot::Receiver<Seen>) {
        let (sign_pk, sign_sk) = sign::gen_keypair();
        let id_pk = |pk: &[u8], kx_version| {
            IdPk {
                id: PEER_ID.to_owned(),
                pk: pk.to_vec().into(),
                kx_version,
                ..Default::default()
            }
            .write_to_bytes()
            .unwrap()
        };
        let signed_id_pk = sign::sign(&id_pk(&sign_pk.0, 0), &rs_sk);
        let listener = hbb_common::tcp::new_listener("127.0.0.1:0", false)
            .await
            .unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let (stream, addr) = listener.accept().await.unwrap();
            let mut s = FramedStream::from(stream, addr);
            let (our_pk_b, our_sk_b) = box_::gen_keypair();
            let mut msg = Message::new();
            msg.set_signed_id(SignedId {
                id: sign::sign(&id_pk(&our_pk_b.0, advertised), &sign_sk).into(),
                ..Default::default()
            });
            s.send(&msg).await.unwrap();
            let bytes = s.next().await.unwrap().unwrap();
            let Some(message::Union::PublicKey(pk)) =
                Message::parse_from_bytes(&bytes).unwrap().union
            else {
                panic!("expected the controller's public key");
            };
            let key =
                Encrypt::decode(&pk.symmetric_value, &pk.asymmetric_value, &our_sk_b).unwrap();
            let t = KxTranscript {
                initiator_pk: &pk.asymmetric_value,
                responder_pk: &our_pk_b.0,
                advertised,
                picked: run.unwrap_or(pk.kx_version),
            };
            if t.picked == 0 {
                s.set_key(key);
            } else {
                s.set_key_split(key, false, &t).unwrap();
            }
            s.send(&test_delay(2)).await.unwrap();
            let decrypted = matches!(s.next().await, Some(Ok(b)) if delay_in(&b) == Some(1));
            tx.send(Seen {
                picked: pk.kx_version,
                decrypted,
            })
            .ok();
        });
        (host, signed_id_pk, rx)
    }

    /// The controller's handshake against the stub, then one application message each way.
    /// Returns what the stub saw and whether the stub's message decrypted on this side.
    async fn handshake(advertised: u32, run: Option<u32>) -> (Seen, bool) {
        let (rs_pk, rs_sk) = sign::gen_keypair();
        let (host, signed_id_pk, seen) = controlled_stub(advertised, run, rs_sk).await;
        let mut conn = connect_tcp(host, 3000).await.unwrap();
        let pk =
            Client::secure_connection(PEER_ID, signed_id_pk, &crate::encode64(rs_pk.0), &mut conn)
                .await
                .unwrap();
        assert!(pk.is_some() && conn.is_secured());
        conn.send(&test_delay(1)).await.unwrap();
        let decrypted = matches!(conn.next().await, Some(Ok(b)) if delay_in(&b) == Some(2));
        (seen.await.unwrap(), decrypted)
    }

    #[tokio::test]
    async fn test_new_peers_pick_version_1_and_exchange_application_data() {
        let (seen, decrypted) = handshake(KX_VERSION_LATEST, None).await;
        assert_eq!(seen.picked, 1);
        assert!(seen.decrypted && decrypted);
    }

    #[tokio::test]
    async fn test_a_peer_without_versions_gets_version_0() {
        let (seen, decrypted) = handshake(0, Some(0)).await;
        assert_eq!(seen.picked, 0);
        assert!(seen.decrypted && decrypted);
    }

    #[tokio::test]
    async fn test_a_pick_lowered_in_transit_decrypts_nothing() {
        // The controlled side takes 0 from a controller without versions, so a lowered pick is
        // caught by the keys disagreeing on the first application message, not before.
        let (seen, decrypted) = handshake(KX_VERSION_LATEST, Some(0)).await;
        assert_eq!(seen.picked, 1);
        assert!(!seen.decrypted && !decrypted);
    }
}
