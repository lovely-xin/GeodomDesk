use std::{
    collections::{hash_map::RandomState, HashMap, VecDeque},
    hash::BuildHasher,
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};

use uuid::Uuid;

use hbb_common::{
    allow_err,
    anyhow::{self, bail},
    config::{self, option2bool, use_ws, Config, CONNECT_TIMEOUT, REG_INTERVAL, RENDEZVOUS_PORT},
    direct_reply,
    futures::future::join_all,
    log,
    protobuf::Message as _,
    rendezvous_proto::*,
    sleep,
    sodiumoxide::crypto::sign,
    socket_client::{self, connect_tcp, is_ipv4, new_direct_udp_for, new_udp_for},
    tokio::{
        self, select,
        sync::{mpsc, watch, Mutex, Notify},
        time::interval,
    },
    udp::FramedSocket,
    webrtc::WebRTCStream,
    AddrMangle, IntoTargetAddr, ResultType, Stream, TargetAddr,
};
use base::config::keys::*;

use crate::{
    check_port,
    client::native_udp_allowed,
    common::{secure_tcp_with_exchange_timeout, with_native_udp, RENDEZVOUS_KEY_EXCHANGE_TIMEOUT_MS},
    server::{new as new_server, ConnectionMeta, ServerPtr},
};

type Message = RendezvousMessage;

const FAST_RETRY_TIMEOUT: u64 = 3_000;

fn sign_reply(message: &mut Message, challenge: &[u8]) -> ResultType<()> {
    if challenge.is_empty() {
        return Ok(());
    }
    if challenge.len() != direct_reply::CHALLENGE_LEN {
        bail!("Invalid rendezvous reply challenge");
    }
    let key = sign::SecretKey::from_slice(&Config::get_key_pair().0)
        .ok_or_else(|| anyhow::anyhow!("The device signing key is unavailable"))?;
    let payload = message.write_to_bytes()?;
    let signature = sign::sign_detached(&direct_reply::signing_bytes(&payload, challenge), &key);
    message.set_device_reply(DeviceReply {
        payload: payload.into(),
        signature: signature.to_bytes().to_vec().into(),
        ..Default::default()
    });
    Ok(())
}

fn connection_meta(
    control_permissions: Option<ControlPermissions>,
    controlled_context: Option<ControlledContext>,
) -> ConnectionMeta {
    ConnectionMeta {
        control_permissions,
        controlled_context,
        ..Default::default()
    }
}

// Relays this peer put in its punch replies, from its `relay-server` option or a rendezvous
// server. A genuine RequestRelay echoes one back; this bounds where a request can send this peer,
// it does not authenticate the request.
static REPORTED_RELAYS: std::sync::Mutex<VecDeque<(String, Instant)>> =
    std::sync::Mutex::new(VecDeque::new());
const MAX_REPORTED_RELAYS: usize = 32;
// Far longer than a controller's direct attempts before it asks for the relay, yet a relay
// dropped from the configuration stops being accepted.
const REPORTED_RELAY_TTL: Duration = Duration::from_secs(600);

fn remember_reported_relay(relay_server: &str, now: Instant) {
    let relay_server = check_port(relay_server, config::RELAY_PORT);
    let mut relays = REPORTED_RELAYS.lock().unwrap();
    relays.retain(|(r, at)| {
        *r != relay_server && now.saturating_duration_since(*at) < REPORTED_RELAY_TTL
    });
    if relays.len() >= MAX_REPORTED_RELAYS {
        relays.pop_front();
    }
    relays.push_back((relay_server, now));
}

fn is_reported_relay(relay_server: &str, now: Instant) -> bool {
    let relay_server = check_port(relay_server, config::RELAY_PORT);
    REPORTED_RELAYS.lock().unwrap().iter().any(|(r, at)| {
        *r == relay_server && now.saturating_duration_since(*at) < REPORTED_RELAY_TTL
    })
}

#[derive(Default)]
struct RecentRequests {
    digest: RandomState,
    entries: std::sync::Mutex<VecDeque<(u64, Instant)>>,
}

impl RecentRequests {
    fn is_duplicate(&self, key: impl std::hash::Hash) -> bool {
        const WINDOW: Duration = Duration::from_millis(100);
        const LIMIT: usize = 64;
        // Keep only a fixed-size fingerprint. Retransmits must not extend the window.
        let digest = self.digest.hash_one(key);
        let mut entries = self.entries.lock().unwrap();
        let now = Instant::now();
        while entries
            .front()
            .is_some_and(|(_, at)| now.duration_since(*at) >= WINDOW)
        {
            entries.pop_front();
        }
        if entries.iter().any(|(seen, _)| *seen == digest) {
            return true;
        }
        if entries.len() >= LIMIT {
            entries.pop_front();
        }
        entries.push_back((digest, now));
        false
    }
}

lazy_static::lazy_static! {
    static ref SOLVING_PK_MISMATCH: Mutex<String> = Default::default();
    static ref RECENT_PUNCHES: RecentRequests = Default::default();
    static ref RECENT_RELAYS: RecentRequests = Default::default();
    static ref WEBRTC_ICE_TXS: Mutex<HashMap<String, IceRoute>> = Default::default();
    static ref EARLY_WEBRTC_ICE: Mutex<HashMap<String, (Instant, VecDeque<String>)>> = Default::default();
    static ref ICE_DIGEST_STATE: RandomState = Default::default();
}
const MAX_EARLY_ICE_SESSIONS: usize = 32;
const MAX_EARLY_ICE_PER_SESSION: usize = 32;
const EARLY_ICE_TTL: Duration = Duration::from_secs(5);
/// Remote ICE candidates buffered per session while the answerer applies them. Same depth as the
/// controller's own buffer (`Client::MAX_PENDING_WEBRTC_ICE`), though that one evicts its oldest
/// where a full channel here refuses the newest.
const MAX_PENDING_REMOTE_ICE: usize = 64;
/// Queued candidates remembered so the controller's re-send is skipped instead of taking a slot
/// of its own. Far more than an honest peer gathers, at eight bytes each.
const ICE_DEDUP_WINDOW: usize = 256;
/// Answerers between an offer and an open data channel. An offer arrives before any password or
/// accept prompt, and each one builds a peer connection that binds a socket per interface and
/// runs ICE for up to `CONNECT_TIMEOUT`, where a forged TCP punch costs one connect. Past this
/// many the offer is declined, and the controller carries on over punch and relay as it does
/// for a peer without WebRTC. A guard against pathological setup concurrency, above what
/// legitimate controllers reach at once in the seconds ICE takes; once the channel is open the
/// connection is one like any other, and the connection layer bounds unauthenticated
/// connections in number and in time for every transport alike.
const MAX_WEBRTC_ANSWERERS: usize = 16;
static WEBRTC_ANSWERERS: AtomicUsize = AtomicUsize::new(0);

/// One of the `MAX_WEBRTC_ANSWERERS` slots, given back on drop.
struct AnswererSlot;

impl AnswererSlot {
    fn take() -> Option<Self> {
        WEBRTC_ANSWERERS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_WEBRTC_ANSWERERS).then(|| n + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for AnswererSlot {
    fn drop(&mut self) {
        WEBRTC_ANSWERERS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Punches in flight: each holds a socket of its own and waits up to `CONNECT_TIMEOUT` for the
/// peer, and neither request behind them needs authentication, anyone who knows this id can ask
/// hbbs to have us open one. A place is given up the moment the peer's session is up, so it
/// stands for that wait and nothing past it: the places turn over on their own, within
/// `CONNECT_TIMEOUT` and the few seconds a punch's phases add to it, and at the limit an arrival
/// is declined rather than an older punch cut short. Declined is the listen alone, never the
/// reply: that carries the WebRTC answer and the v6 address as well, and those go on without a
/// v4 punch.
///
/// Two pools, so that neither transport pays for the other's crowd: a connection costs a place in
/// each, the controller's preferred request punching UDP and its TCP fallback request punching
/// TCP, and the transports that lose the race hold theirs for the whole wait.
struct PunchPool {
    places: AtomicUsize,
    max: usize,
}

/// UDP over v4 and v6. A request that carries a v6 address costs two, until the one the peer
/// does not use times out.
static UDP_PUNCHES: PunchPool = PunchPool::new(32);
/// The TCP punch's listener, and the LAN listen a FetchLocalAddr opens, which is that listener
/// again.
static TCP_PUNCHES: PunchPool = PunchPool::new(32);

impl PunchPool {
    const fn new(max: usize) -> Self {
        Self {
            places: AtomicUsize::new(0),
            max,
        }
    }

    fn take(&'static self) -> Option<PunchSlot> {
        self.places
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max).then(|| n + 1)
            })
            .ok()
            .map(|_| PunchSlot(self))
    }

    /// For a request that punches over both, v4 first: at the last place it is then the v6
    /// punch that goes without, whatever order the two listens start in - v4 is the one the
    /// peer can count on, v6 the one it may have no route for.
    fn take_pair(&'static self, v4: bool, v6: bool) -> (Option<PunchSlot>, Option<PunchSlot>) {
        let v4 = v4.then(|| self.take()).flatten();
        let v6 = v6.then(|| self.take()).flatten();
        (v4, v6)
    }
}

/// One of a pool's places, given back on drop.
pub(crate) struct PunchSlot(&'static PunchPool);

impl PunchSlot {
    // A live session owns the accepted stream, never the one-shot listener or its slot.
    pub(crate) async fn accept_once(
        self,
        listener: tokio::net::TcpListener,
    ) -> ResultType<(tokio::net::TcpStream, SocketAddr)> {
        Ok(hbb_common::timeout(CONNECT_TIMEOUT, listener.accept()).await??)
    }
}

impl Drop for PunchSlot {
    fn drop(&mut self) {
        self.0.places.fetch_sub(1, Ordering::AcqRel);
    }
}
// The rendezvous ICE route is reachable without a prior punch and the peer decides how many
// candidates it sends, so these sites would let someone else set how much this machine writes to
// its log file. One line a minute each, carrying the suppressed count.
const ICE_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
/// A declined punch is one line a minute, carrying the number it stands for, for the same
/// reason: the peer decides how often it asks.
const PUNCH_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
static UNKNOWN_ICE_SESSION_LOG: hbb_common::log_throttle::LogThrottle =
    hbb_common::log_throttle::LogThrottle::new(ICE_LOG_INTERVAL);
static REJECTED_REMOTE_ICE_LOG: hbb_common::log_throttle::LogThrottle =
    hbb_common::log_throttle::LogThrottle::new(ICE_LOG_INTERVAL);
static FULL_ICE_QUEUE_LOG: hbb_common::log_throttle::LogThrottle =
    hbb_common::log_throttle::LogThrottle::new(ICE_LOG_INTERVAL);

struct IceRoute {
    tx: mpsc::Sender<String>,
    recent: VecDeque<u64>,
}

impl IceRoute {
    fn new(tx: mpsc::Sender<String>) -> Self {
        Self {
            tx,
            recent: VecDeque::new(),
        }
    }

    /// Keeps `queue` the only way onto the channel, so nothing reaches it unrecorded.
    fn is_same_channel(&self, other: &mpsc::Sender<String>) -> bool {
        self.tx.same_channel(other)
    }

    /// Skip the controller's re-send of a candidate already queued: the ICE agent that dedups
    /// repeats is downstream of this queue, so the copy would spend a slot of its own.
    /// False means the candidate was dropped.
    fn queue(&mut self, candidate: String) -> bool {
        let digest = ICE_DIGEST_STATE.hash_one(candidate.as_str());
        if self.recent.contains(&digest) {
            // Only honest about the drop if the route is still alive to have taken it.
            return !self.tx.is_closed();
        }
        // Recorded once queued, never before: a refused candidate stays repairable by the re-send.
        if self.tx.try_send(candidate).is_err() {
            return false;
        }
        if self.recent.len() >= ICE_DEDUP_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(digest);
        true
    }
}

async fn end_ice_attempt(
    session_key: &str,
    owner: &mpsc::Sender<String>,
    mut tasks: tokio::task::JoinSet<()>,
) {
    {
        // A retry with the same fingerprint may already own a replacement route.
        let mut routes = WEBRTC_ICE_TXS.lock().await;
        if routes
            .get(session_key)
            .is_some_and(|route| route.is_same_channel(owner))
        {
            routes.remove(session_key);
        }
    }
    // Never hold the route lock while retiring a stalled dial or candidate write.
    tasks.shutdown().await;
}

static SHOULD_EXIT: AtomicBool = AtomicBool::new(false);
static MANUAL_RESTARTED: AtomicBool = AtomicBool::new(false);
static MANUAL_RESTART_NOTIFY: Notify = Notify::const_new();
static SENT_REGISTER_PK: AtomicBool = AtomicBool::new(false);
pub(crate) static NEEDS_DEPLOY: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "android")]
static NOTIFIED_NEEDS_DEPLOY: AtomicBool = AtomicBool::new(false);
// register_pk retry interval (ms) when device is awaiting deployment
const DEPLOY_RETRY_INTERVAL: i64 = 30_000;
lazy_static::lazy_static! {
    static ref LAST_NOT_DEPLOYED_REGISTER: Mutex<Option<Instant>> = Mutex::new(None);
    static ref ACTIVE_SERVER: RwLock<crate::server::ServerPtrWeak> = RwLock::new(Default::default());
}

// Single source of truth for the "awaiting deployment" backoff. The server has
// already told us this device is not in its db; until the operator runs
// `rustdesk --deploy --token <api_token>` there is no point re-running the
// register path more often than DEPLOY_RETRY_INTERVAL. Gating in the timer
// loops (rather than only inside register_pk) also avoids the
// last_register_sent / fails / latency / UDP-rebind churn the loop would
// otherwise spin on while no response ever comes back.
async fn deploy_register_throttled() -> bool {
    if !NEEDS_DEPLOY.load(Ordering::SeqCst) {
        return false;
    }
    LAST_NOT_DEPLOYED_REGISTER
        .lock()
        .await
        .map(|t| (t.elapsed().as_millis() as i64) < DEPLOY_RETRY_INTERVAL)
        .unwrap_or(false)
}

#[cfg(target_os = "android")]
fn notify_android_needs_deploy() {
    if NOTIFIED_NEEDS_DEPLOY.load(Ordering::SeqCst) {
        return;
    }
    let event = serde_json::json!({ "name": "android_needs_deploy" }).to_string();
    if matches!(
        crate::flutter::push_global_event(crate::flutter::APP_TYPE_MAIN, event),
        Some(true)
    ) {
        NOTIFIED_NEEDS_DEPLOY.store(true, Ordering::SeqCst);
    }
}

#[cfg(target_os = "android")]
pub(crate) fn reset_needs_deploy_notification() {
    NEEDS_DEPLOY.store(false, Ordering::SeqCst);
    NOTIFIED_NEEDS_DEPLOY.store(false, Ordering::SeqCst);
}

// Subscribe before reading the flag. Restart can arrive while a broker is still
// dialing, before the registration timer or the retry delay exists.
async fn until_restart<T>(work: impl std::future::Future<Output = T>) -> Option<T> {
    let restarted = MANUAL_RESTART_NOTIFY.notified();
    if MANUAL_RESTARTED.load(Ordering::SeqCst) {
        return None;
    }
    select! {
        biased;
        _ = restarted => None,
        result = work => Some(result),
    }
}

#[derive(Clone)]
pub struct RendezvousMediator {
    addr: TargetAddr<'static>,
    udp_server_addr: Option<SocketAddr>,
    host: String,
    host_prefix: String,
    keep_alive: i32,
}

impl RendezvousMediator {
    fn restart_registration(stop_service: bool) {
        if stop_service {
            let active = ACTIVE_SERVER.read().unwrap().upgrade();
            if let Some(server) = active {
                server.write().unwrap().close_connections();
            }
        }
        SHOULD_EXIT.store(true, Ordering::SeqCst);
        MANUAL_RESTARTED.store(true, Ordering::SeqCst);
        MANUAL_RESTART_NOTIFY.notify_waiters();
    }

    pub fn restart() {
        Self::restart_registration(Config::get_bool_option("stop-service"));
        crate::common::nat::refresh_nat_type();
        #[cfg(not(target_os = "ios"))]
        crate::geodomdesk_relay_probe::notify_network_change();
        log::info!("server restart");
    }

    pub async fn start_all() {
        crate::test_nat_type();
        #[cfg(not(target_os = "ios"))]
        crate::geodomdesk_relay_probe::start();
        if config::is_outgoing_only() {
            loop {
                sleep(1.).await;
            }
        }
        crate::hbbs_http::sync::start();
        #[cfg(target_os = "windows")]
        if crate::platform::is_installed() && crate::is_server() {
            crate::updater::start_auto_update();
        }
        let server = new_server();
        *ACTIVE_SERVER.write().unwrap() = Arc::downgrade(&server);
        if Config::get_bool_option("stop-service") {
            crate::test_rendezvous_server();
        }
        let server_cloned = server.clone();
        tokio::spawn(async move {
            direct_server(server_cloned).await;
        });
        #[cfg(target_os = "android")]
        let start_lan_listening = true;
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let start_lan_listening = crate::platform::is_installed();
        if start_lan_listening {
            std::thread::spawn(move || {
                allow_err!(super::lan::start_listening());
            });
        }
        scrap::codec::test_av1();
        *LAST_NOT_DEPLOYED_REGISTER.lock().await = None;
        loop {
            let timeout = Arc::new(RwLock::new(CONNECT_TIMEOUT));
            let conn_start_time = Instant::now();
            *SOLVING_PK_MISMATCH.lock().await = "".to_owned();
            MANUAL_RESTARTED.store(false, Ordering::SeqCst);
            SHOULD_EXIT.store(false, Ordering::SeqCst);
            if !Config::get_bool_option("stop-service") && !crate::platform::installing_service() {
                let mut futs = Vec::new();
                let servers = Config::get_rendezvous_servers();
                for host in servers {
                    let server = server.clone();
                    let timeout = timeout.clone();
                    futs.push(tokio::spawn(async move {
                        if let Some(Err(err)) = until_restart(Self::start(server, host)).await {
                            #[cfg(target_os = "macos")]
                            if crate::platform::is_host_unreachable_error(&err) {
                                // An app update can briefly invalidate its Local Network policy.
                                *timeout.write().unwrap() = FAST_RETRY_TIMEOUT;
                            }
                            let err = format!("rendezvous mediator error: {err}");
                            // Retry Windows connection resets and DNS failures promptly after resume.
                            if err.contains("10054") || err.contains("11001") {
                                *timeout.write().unwrap() = FAST_RETRY_TIMEOUT;
                            }
                            if err.contains("11001") || err.contains("failed to lookup address") {
                                hbb_common::throttled_log!(
                                    Duration::from_secs(120),
                                    error,
                                    "{err}"
                                );
                            } else {
                                log::error!("{err}");
                            }
                        }
                        // SHOULD_EXIT here is to ensure once one exits, the others also exit.
                        SHOULD_EXIT.store(true, Ordering::SeqCst);
                    }));
                }
                join_all(futs).await;
            } else {
                server.write().unwrap().close_connections();
            }
            Config::reset_online();
            let timeout = *timeout.read().unwrap();
            let remaining = Duration::from_millis(timeout).saturating_sub(conn_start_time.elapsed());
            if until_restart(tokio::time::sleep(remaining)).await.is_none() {
                // https://github.com/rustdesk/rustdesk/issues/12233
                sleep(0.033).await;
            }
        }
    }

    fn get_host_prefix(host: &str) -> String {
        host.split(".")
            .next()
            .map(|x| {
                if x.parse::<i32>().is_ok() {
                    host.to_owned()
                } else {
                    x.to_owned()
                }
            })
            .unwrap_or(host.to_owned())
    }

    async fn start_udp(
        server: ServerPtr,
        host: String,
        mut recovered: Option<&watch::Sender<bool>>,
    ) -> ResultType<()> {
        let host = check_port(&host, RENDEZVOUS_PORT);
        log::info!("start udp: {host}");
        let (mut socket, mut addr) = new_udp_for(&host, CONNECT_TIMEOUT).await?;
        let udp_server_addr = match &addr {
            hbb_common::TargetAddr::Ip(ip) => Some(*ip),
            _ => None,
        };
        let mut rz = Self {
            addr: addr.clone(),
            udp_server_addr,
            host: host.clone(),
            host_prefix: Self::get_host_prefix(&host),
            keep_alive: crate::DEFAULT_KEEP_ALIVE,
        };

        let mut timer = crate::rustdesk_interval(interval(crate::TIMER_OUT));
        const MIN_REG_TIMEOUT: i64 = 3_000;
        const MAX_REG_TIMEOUT: i64 = 30_000;
        let mut reg_timeout = MIN_REG_TIMEOUT;
        const MAX_MISSED_REGISTRATIONS: u8 = 2;
        let mut fails = 0;
        let mut last_register_resp: Option<Instant> = None;
        let mut last_register_sent: Option<Instant> = None;
        let mut old_latency = 0;
        let mut ema_latency = 0;
        loop {
            let mut update_latency = || {
                if last_register_resp.is_none() || fails > 0 {
                    crate::common::nat::registration_restored();
                }
                last_register_resp = Some(Instant::now());
                fails = 0;
                reg_timeout = MIN_REG_TIMEOUT;
                let mut latency = last_register_sent
                    .map(|x| x.elapsed().as_micros() as i64)
                    .unwrap_or(0);
                last_register_sent = None;
                if latency < 0 || latency > 1_000_000 {
                    return;
                }
                if ema_latency == 0 {
                    ema_latency = latency;
                } else {
                    ema_latency = latency / 30 + (ema_latency * 29 / 30);
                    latency = ema_latency;
                }
                let mut n = latency / 5;
                if n < 3000 {
                    n = 3000;
                }
                if (latency - old_latency).abs() > n || old_latency <= 0 {
                    Config::update_latency(&host, latency);
                    log::debug!("Latency of {}: {}ms", host, latency as f64 / 1000.);
                    old_latency = latency;
                }
            };
            select! {
                n = socket.next() => {
                    match n {
                        Some(Ok((bytes, source))) => {
                            if let (FramedSocket::Direct(_), TargetAddr::Ip(expected), TargetAddr::Ip(source)) =
                                (&socket, &addr, source)
                            {
                                if hbb_common::try_into_v4(*expected) != hbb_common::try_into_v4(source) {
                                    continue;
                                }
                            }
                            if let Ok(msg) = Message::parse_from_bytes(&bytes) {
                                let registered = match &msg.union {
                                    Some(rendezvous_message::Union::RegisterPeerResponse(reply)) =>
                                        !reply.request_pk,
                                    Some(rendezvous_message::Union::RegisterPkResponse(reply)) =>
                                        reply.result.enum_value() == Ok(register_pk_response::Result::OK),
                                    _ => false,
                                };
                                rz.handle_resp(msg.union, Sink::Framed(&mut socket, &addr), &server, &mut update_latency).await?;
                                if registered {
                                    if let Some(recovered) = recovered.take() {
                                        recovered.send_replace(true);
                                    }
                                }
                            } else {
                                log::trace!("Non-protobuf message on the rendezvous UDP socket");
                            }
                        },
                        Some(Err(e)) => bail!("Failed to receive next: {}", e),  // maybe socks5 tcp disconnected
                        None => {
                            bail!("Socket receive none. Maybe socks5 server is down.");
                        },
                    }
                },
                _ = timer.tick() => {
                    if SHOULD_EXIT.load(Ordering::SeqCst) {
                        break;
                    }
                    // The server already told us this device is not deployed. Skip
                    // the whole register / fails / latency / UDP-rebind path until
                    // DEPLOY_RETRY_INTERVAL elapses, otherwise the loop spins every
                    // few seconds (log spam + misapplied network-recovery rebind)
                    // until the operator runs `rustdesk --deploy`.
                    if deploy_register_throttled().await {
                        continue;
                    }
                    let now = Some(Instant::now());
                    let expired = last_register_resp.map(|x| x.elapsed().as_millis() as i64 >= REG_INTERVAL).unwrap_or(true);
                    let timeout = last_register_sent.map(|x| x.elapsed().as_millis() as i64 >= reg_timeout).unwrap_or(false);
                    // temporarily disable exponential backoff for android before we add wakeup trigger to force connect in android
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    if crate::using_public_server() { // only turn on this for public server, may help DDNS self-hosting user.
                        if timeout && reg_timeout < MAX_REG_TIMEOUT {
                            reg_timeout += MIN_REG_TIMEOUT;
                        }
                    }
                    if timeout || (last_register_sent.is_none() && expired) {
                        if timeout {
                            fails += 1;
                            if fails >= MAX_MISSED_REGISTRATIONS {
                                bail!("UDP registration timed out");
                            }
                            if let Some(previous) = rz.udp_server_addr {
                                if let Ok(Ok(addresses)) =
                                    hbb_common::timeout(400, tokio::net::lookup_host(&host)).await
                                {
                                    let candidates = addresses
                                        .filter(|next| next != &previous)
                                        .collect::<Vec<_>>();
                                    if let Some(alternate) = candidates.iter().copied()
                                        .find(|next| next.is_ipv4() != previous.is_ipv4())
                                        .or_else(|| candidates.first().copied())
                                    {
                                        let local = Config::get_any_listen_addr(alternate.is_ipv4());
                                        if let Ok(rebound) = FramedSocket::new(local).await {
                                            socket = rebound;
                                            addr = alternate.into_target_addr()?;
                                            rz.addr = addr.clone();
                                            rz.udp_server_addr = Some(alternate);
                                        }
                                    }
                                }
                            }
                        }
                        rz.register_peer(Sink::Framed(&mut socket, &addr)).await?;
                        last_register_sent = now;
                    }
                }
            }
        }
        Ok(())
    }

    #[inline]
    async fn handle_resp(
        &mut self,
        msg: Option<rendezvous_message::Union>,
        sink: Sink<'_>,
        server: &ServerPtr,
        update_latency: &mut impl FnMut(),
    ) -> ResultType<()> {
        match msg {
            Some(rendezvous_message::Union::RegisterPeerResponse(rpr)) => {
                update_latency();
                if rpr.request_pk {
                    log::info!("request_pk received from {}", self.host);
                    self.register_pk(sink).await?;
                }
            }
            Some(rendezvous_message::Union::RegisterPkResponse(rpr)) => {
                update_latency();
                match rpr.result.enum_value() {
                    Ok(register_pk_response::Result::OK) => {
                        Config::set_key_confirmed(true);
                        #[cfg(not(target_os = "ios"))]
                        crate::geodomdesk_relay_probe::notify_network_change();
                        Config::set_host_key_confirmed(&self.host_prefix, true);
                        *SOLVING_PK_MISMATCH.lock().await = "".to_owned();
                        NEEDS_DEPLOY.store(false, Ordering::SeqCst);
                        #[cfg(target_os = "android")]
                        reset_needs_deploy_notification();
                    }
                    Ok(register_pk_response::Result::UUID_MISMATCH) => {
                        self.handle_uuid_mismatch(sink).await?;
                    }
                    Ok(register_pk_response::Result::NOT_DEPLOYED) => {
                        if !NEEDS_DEPLOY.load(Ordering::SeqCst) {
                            log::warn!("Server requires deployment. Run `rustdesk --deploy --token <api_token>` on this device.");
                        }
                        NEEDS_DEPLOY.store(true, Ordering::SeqCst);
                        // Clear key_confirmed so the UI reflects the truth: this device is
                        // not currently registered. Covers the case where an online device
                        // was deleted by an admin while running.
                        Config::set_key_confirmed(false);
                        Config::set_host_key_confirmed(&self.host_prefix, false);
                        #[cfg(target_os = "android")]
                        notify_android_needs_deploy();
                    }
                    _ => {
                        log::error!("unknown RegisterPkResponse");
                    }
                }
                if rpr.keep_alive > 0 {
                    self.keep_alive = rpr.keep_alive * 1000;
                    log::info!("keep_alive: {}ms", self.keep_alive);
                }
            }
            Some(rendezvous_message::Union::PunchHole(ph)) => {
                let rz = self.clone();
                let server = server.clone();
                tokio::spawn(async move {
                    allow_err!(rz.handle_punch_hole(ph, server).await);
                });
            }
            Some(rendezvous_message::Union::RequestRelay(rr)) => {
                let rz = self.clone();
                let server = server.clone();
                tokio::spawn(async move {
                    allow_err!(rz.handle_request_relay(rr, server).await);
                });
            }
            Some(rendezvous_message::Union::FetchLocalAddr(fla)) => {
                let rz = self.clone();
                let server = server.clone();
                tokio::spawn(async move {
                    allow_err!(rz.handle_intranet(fla, server).await);
                });
            }
            Some(rendezvous_message::Union::IceCandidate(ice)) => {
                // Consistent lock order (WEBRTC_ICE_TXS -> EARLY_WEBRTC_ICE) prevents both
                // deadlocks and losing a candidate racing against answerer registration.
                let mut txs = WEBRTC_ICE_TXS.lock().await;
                let queued = txs
                    .get_mut(&ice.session_key)
                    .map(|route| route.queue(ice.candidate.clone()));
                let early_buffered = if queued.is_none()
                    && !ice.session_key.is_empty()
                    && ice.session_key.len() <= 160
                    && ice.candidate.len() <= 4096
                {
                    let now = Instant::now();
                    let mut early = EARLY_WEBRTC_ICE.lock().await;
                    early.retain(|_, (at, _)| now.saturating_duration_since(*at) < EARLY_ICE_TTL);
                    if let Some((at, queue)) = early.get_mut(&ice.session_key) {
                        if queue.contains(&ice.candidate) {
                            true
                        } else if queue.len() < MAX_EARLY_ICE_PER_SESSION {
                            *at = now;
                            queue.push_back(ice.candidate);
                            true
                        } else {
                            false
                        }
                    } else if early.len() < MAX_EARLY_ICE_SESSIONS {
                        let mut queue = VecDeque::with_capacity(4);
                        queue.push_back(ice.candidate);
                        early.insert(ice.session_key.clone(), (now, queue));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                drop(txs);
                match queued {
                    Some(false) => {
                        if let Some(n) = FULL_ICE_QUEUE_LOG.due() {
                            log::debug!("dropped {} ICE candidate(s): queue full or closed", n);
                        }
                    }
                    None if !early_buffered => {
                        if let Some(n) = UNKNOWN_ICE_SESSION_LOG.due() {
                            log::debug!(
                                "dropped {} ICE candidate(s) for unknown WebRTC session key, last: {}",
                                n,
                                ice.session_key
                            );
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn start_tcp(
        server: ServerPtr,
        host: String,
        key: &str,
        expects_authenticated_broker: bool,
    ) -> ResultType<()> {
        let host = check_port(&host, RENDEZVOUS_PORT);
        log::info!("start tcp: {}", hbb_common::websocket::check_ws(&host));
        let mut conn = connect_tcp(host.clone(), CONNECT_TIMEOUT).await?;
        if expects_authenticated_broker {
            crate::secure_tcp_required(&mut conn, key).await?;
        } else if !matches!(conn, Stream::WebSocket(_)) && crate::get_rs_pk(key).is_some() {
            // A custom server without a configured public key may be a legacy broker.
            match hbb_common::timeout(
                RENDEZVOUS_KEY_EXCHANGE_TIMEOUT_MS, crate::secure_tcp(&mut conn, key),
            ).await {
                Ok(result) => result?,
                Err(_) => {
                    drop(conn);
                    conn = connect_tcp(host.clone(), CONNECT_TIMEOUT).await?;
                }
            }
        }
        let mut rz = Self {
            addr: conn.local_addr().into_target_addr()?,
            udp_server_addr: None,
            host: host.clone(),
            host_prefix: Self::get_host_prefix(&host),
            keep_alive: crate::DEFAULT_KEEP_ALIVE,
        };
        let mut timer = crate::rustdesk_interval(interval(crate::TIMER_OUT));
        let mut last_register_sent: Option<Instant> = None;
        let mut last_recv_msg = Instant::now();
        let mut awaiting_registration = true;
        Config::set_host_key_confirmed(&rz.host_prefix, false);
        loop {
            let mut update_latency = || {
                if awaiting_registration {
                    awaiting_registration = false;
                    crate::common::nat::registration_restored();
                }
                let latency = last_register_sent
                    .map(|x| x.elapsed().as_micros() as i64)
                    .unwrap_or(0);
                Config::update_latency(&host, latency);
                log::debug!("Latency of {}: {}ms", host, latency as f64 / 1000.);
            };
            select! {
                res = conn.next() => {
                    last_recv_msg = Instant::now();
                    let bytes = res.ok_or_else(|| anyhow::anyhow!("Rendezvous connection is reset by the peer"))??;
                    if bytes.is_empty() {
                        // After fixing frequent register_pk, for websocket, nginx need to set proxy_read_timeout to more than 60 seconds, eg: 120s
                        // https://serverfault.com/questions/1060525/why-is-my-websocket-connection-gets-closed-in-60-seconds
                        conn.send_bytes(bytes::Bytes::new()).await?;
                        continue; // heartbeat
                    }
                    let msg = Message::parse_from_bytes(&bytes)?;
                    rz.handle_resp(msg.union, Sink::Stream(&mut conn), &server, &mut update_latency).await?
                }
                _ = timer.tick() => {
                    if SHOULD_EXIT.load(Ordering::SeqCst) {
                        break;
                    }
                    // https://www.emqx.com/en/blog/mqtt-keep-alive
                    if last_recv_msg.elapsed().as_millis() as u64 > rz.keep_alive as u64 * 3 / 2 {
                        bail!("Rendezvous connection is timeout");
                    }
                    if (!Config::get_key_confirmed() ||
                        !Config::get_host_key_confirmed(&rz.host_prefix)) &&
                        last_register_sent.map(|x| x.elapsed().as_millis() as i64).unwrap_or(REG_INTERVAL) >= REG_INTERVAL {
                        rz.register_pk(Sink::Stream(&mut conn)).await?;
                        last_register_sent = Some(Instant::now());
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn start(server: ServerPtr, host: String) -> ResultType<()> {
        log::info!("start rendezvous mediator of {}", host);
        let key = crate::get_key(true).await;
        let expects_authenticated_broker = !Config::get_option("key").is_empty()
            || key != config::RS_PUB_KEY || crate::using_public_server();
        if (cfg!(debug_assertions) && option_env!("TEST_TCP").is_some())
            || Config::is_proxy()
            || use_ws()
            || crate::is_udp_disabled()
        {
            return Self::start_tcp(server, host, &key, expects_authenticated_broker).await;
        }
        let tcp = Self::start_tcp(server.clone(), host.clone(), &key, expects_authenticated_broker);
        Self::start_udp_then_tcp(server, host, tcp).await
    }

    async fn start_udp_then_tcp(
        server: ServerPtr,
        host: String,
        tcp: impl std::future::Future<Output = ResultType<()>>,
    ) -> ResultType<()> {
        match Self::start_udp(server.clone(), host.clone(), None).await {
            Err(err) if !SHOULD_EXIT.load(Ordering::SeqCst) => {
                log::info!("connection event=register_fallback transport=tcp host={host} reason={err}");
                Config::update_latency(&check_port(&host, RENDEZVOUS_PORT), -1);
                let (recovered, mut udp_active) = watch::channel(false);
                let udp_backup = async {
                    loop {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        match Self::start_udp(server.clone(), host.clone(), Some(&recovered)).await {
                            Ok(()) => return Ok(()),
                            Err(err) if *recovered.borrow() => return Err(err),
                            Err(err) => log::trace!("UDP registration retry: {err}"),
                        }
                    }
                };
                tokio::pin!(udp_backup);
                tokio::select! {
                    biased;
                    _ = udp_active.wait_for(|ready| *ready) => {}
                    result = tcp => return result,
                    result = &mut udp_backup => return result,
                }
                log::info!("connection event=registration_recovered transport=udp host={host}");
                udp_backup.await
            }
            result => result,
        }
    }

    async fn handle_request_relay(&self, rr: RequestRelay, server: ServerPtr) -> ResultType<()> {
        if let Err(err) = self.check_relay_request(&rr, Instant::now()) {
            hbb_common::throttled_log!(PUNCH_LOG_INTERVAL, warn, "Ignored relay request: {}", err);
            return Ok(());
        }
        let addr = AddrMangle::decode(&rr.socket_addr);
        if RECENT_RELAYS.is_duplicate((addr, &rr.reply_challenge, &rr.uuid)) {
            return Ok(());
        }
        let meta = connection_meta(
            rr.control_permissions.into_option(),
            rr.controlled_context.into_option(),
        );

        self.create_relay(
            rr.socket_addr.into(),
            rr.relay_server,
            rr.uuid,
            server,
            rr.secure,
            false,
            Default::default(),
            String::new(),
            rr.reply_challenge,
            meta,
            None,
        )
        .await
    }

    async fn reply_signaling_socket(&self, encrypted: bool) -> ResultType<(Stream, bool)> {
        let mut socket = connect_tcp(&*self.host, CONNECT_TIMEOUT).await?;
        if !encrypted {
            return Ok((socket, false));
        }
        let key = crate::get_key(true).await;
        if !use_ws() && crate::get_rs_pk(&key).is_none() {
            // Legacy shared tokens have no signature key. The caller omits protected fields.
            return Ok((socket, false));
        }
        match hbb_common::timeout(
            RENDEZVOUS_KEY_EXCHANGE_TIMEOUT_MS,
            crate::common::try_secure_tcp_reply(&mut socket, &key),
        ).await {
            Ok(Ok(true)) => return Ok((socket, true)),
            Ok(Err(err)) => return Err(err),
            Ok(Ok(false)) | Err(_) => {}
        }
        log::debug!("Reply key exchange unavailable, using legacy signaling");
        drop(socket);
        Ok((connect_tcp(&*self.host, CONNECT_TIMEOUT).await?, false))
    }

    async fn create_relay(
        &self,
        socket_addr: Vec<u8>,
        relay_server: String,
        uuid: String,
        server: ServerPtr,
        secure: bool,
        initiate: bool,
        socket_addr_v6: bytes::Bytes,
        webrtc_sdp_answer: String,
        mut reply_challenge: hbb_common::bytes::Bytes,
        meta: ConnectionMeta,
        prepared: Option<Stream>,
    ) -> ResultType<()> {
        let peer_addr = AddrMangle::decode(&socket_addr);
        log::trace!(
            "create_relay requested from {peer_addr:?}, relay_server: {relay_server}, secure: {secure}"
        );

        let relay_ipv4 = is_ipv4(&self.addr);
        // Dial the relay in the background so RelayResponse is sent immediately once
        // broker signaling is ready, without blocking on a slow relay connect.
        let preconnect_task = (!relay_server.trim().is_empty()).then(|| {
            let relay_target = check_port(relay_server.clone(), config::RELAY_PORT);
            hbb_common::tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
                socket_client::connect_tcp_with_nat64(relay_target, relay_ipv4, CONNECT_TIMEOUT)
                    .await
            }))
        });
        let (mut socket, protected) = match prepared {
            Some(socket) => (socket, true),
            None => {
                self.reply_signaling_socket(
                    !webrtc_sdp_answer.is_empty() || !reply_challenge.is_empty(),
                )
                .await?
            }
        };
        let mut webrtc_sdp_answer = webrtc_sdp_answer;
        if !protected {
            webrtc_sdp_answer.clear();
            reply_challenge.clear();
        }
        let mut msg_out = Message::new();
        let mut rr = RelayResponse {
            socket_addr: socket_addr.into(),
            version: crate::VERSION.to_owned(),
            socket_addr_v6,
            webrtc_sdp_answer,
            ..Default::default()
        };
        Self::retain_udp_candidates(&mut rr.socket_addr_v6, &mut rr.webrtc_sdp_answer);
        if initiate {
            rr.uuid = uuid.clone();
            rr.relay_server = relay_server.clone();
            rr.set_id(Config::get_id());
        }
        msg_out.set_relay_response(rr);
        sign_reply(&mut msg_out, &reply_challenge)?;
        socket.send(&msg_out).await?;
        // The session uses its own relay stream, not this one-shot reply socket.
        drop(socket);
        drop(msg_out);

        let preconnected_relay = match preconnect_task {
            Some(task) => task.await.ok(),
            None => None,
        };
        crate::server::create_relay_connection_with_stream(
            server,
            relay_server,
            uuid,
            peer_addr,
            secure,
            relay_ipv4,
            meta,
            preconnected_relay,
        )
        .await;
        Ok(())
    }

    async fn handle_intranet(&self, fla: FetchLocalAddr, server: ServerPtr) -> ResultType<()> {
        let addr = AddrMangle::decode(&fla.socket_addr);
        if RECENT_PUNCHES.is_duplicate((addr, &fla.reply_challenge)) {
            return Ok(());
        }
        let peer_addr_v6 = hbb_common::AddrMangle::decode(&fla.socket_addr_v6);
        let relay_server = self.get_relay_server(fla.relay_server.clone());
        remember_reported_relay(&relay_server, Instant::now());
        let relay = use_ws() || Config::is_proxy();
        let mut socket_addr_v6 = Default::default();
        let meta = connection_meta(
            fla.control_permissions.clone().into_option(),
            fla.controlled_context.clone().into_option(),
        );
        if peer_addr_v6.port() > 0 && !relay && !crate::is_udp_disabled() {
            socket_addr_v6 = start_ipv6(
                peer_addr_v6,
                addr,
                server.clone(),
                meta.clone(),
                UDP_PUNCHES.take(),
            )
            .await;
        }
        if is_ipv4(&self.addr) && !relay && !config::is_disable_tcp_listen() {
            if let Err(err) = self
                .handle_intranet_(
                    fla.clone(),
                    server.clone(),
                    relay_server.clone(),
                    socket_addr_v6.clone(),
                    meta.clone(),
                )
                .await
            {
                log::debug!("Failed to handle intranet: {:?}, will try relay", err);
            } else {
                return Ok(());
            }
        }
        let uuid = Uuid::new_v4().to_string();
        self.create_relay(
            fla.socket_addr.into(),
            relay_server,
            uuid,
            server,
            true,
            true,
            socket_addr_v6,
            String::new(),
            fla.reply_challenge,
            meta,
            None,
        )
        .await
    }

    async fn handle_intranet_(
        &self,
        fla: FetchLocalAddr,
        server: ServerPtr,
        relay_server: String,
        socket_addr_v6: bytes::Bytes,
        meta: ConnectionMeta,
    ) -> ResultType<()> {
        let peer_addr = AddrMangle::decode(&fla.socket_addr);
        log::debug!("Handle intranet from {:?}", peer_addr);
        // The listen this opens waits for the peer like a TCP punch and is declined like one; the
        // caller then relays, as it does when the listen fails for any other reason.
        let Some(slot) = TCP_PUNCHES.take() else {
            hbb_common::throttled_log!(
                PUNCH_LOG_INTERVAL,
                warn,
                "declined a LAN listen: {} TCP punches already in flight",
                TCP_PUNCHES.max
            );
            bail!("no place among the punches in flight");
        };
        let (mut socket, protected) =
            self.reply_signaling_socket(!fla.reply_challenge.is_empty()).await?;
        let signaling_addr = socket.local_addr();
        #[cfg(target_os = "macos")]
        let listener = match crate::platform::lan_route_from_tunnel(signaling_addr.ip(), None) {
            Some(route) => Some(tokio::net::TcpListener::bind((route.address, 0)).await?),
            None => None,
        };
        #[cfg(not(target_os = "macos"))]
        let listener: Option<tokio::net::TcpListener> = None;
        let local_addr = match &listener {
            Some(listener) => listener.local_addr()?,
            None => signaling_addr,
        };
        if local_addr.ip().is_unspecified()
            || (local_addr.ip().is_loopback() && !peer_addr.ip().is_loopback())
        {
            bail!("The signaling socket has no reachable LAN address");
        }
        if Config::is_proxy() || use_ws() {
            bail!("LAN connection disabled by network settings");
        }
        let mut msg_out = Message::new();
        msg_out.set_local_addr(LocalAddr {
            id: Config::get_id(),
            socket_addr: AddrMangle::encode(peer_addr).into(),
            local_addr: AddrMangle::encode(local_addr).into(),
            relay_server,
            version: crate::VERSION.to_owned(),
            socket_addr_v6: if crate::is_udp_disabled() {
                Default::default()
            } else {
                socket_addr_v6
            },
            ..Default::default()
        });
        if protected {
            sign_reply(&mut msg_out, &fla.reply_challenge)?;
        }
        socket.send(&msg_out).await?;
        if let Some(listener) = listener {
            drop(socket);
            match slot.accept_once(listener).await {
                Ok((stream, addr)) => accept_punched_connection(server, stream, addr, meta).await,
                Err(err) => log::debug!("Scoped LAN accept failed: {err}"),
            }
        } else {
            crate::accept_connection(server.clone(), socket, peer_addr, true, meta, slot).await;
        }
        Ok(())
    }

    /// Build the WebRTC answerer for a punch-hole offer and return the SDP answer that rides in
    /// the punch reply (PunchHoleSent / RelayResponse).
    ///
    /// Awaited inline on the punch-reply path, which only holds because everything here is local
    /// (pc + keygen + SDP; trickle means the answer carries no candidates). Keep network I/O out
    /// — connection setup belongs in the detached task below.
    async fn spawn_webrtc_answerer(
        &self,
        ph: &PunchHole,
        relay_only_ice: bool,
        server: ServerPtr,
        peer_addr: SocketAddr,
        meta: ConnectionMeta,
    ) -> ResultType<String> {
        let Some(slot) = AnswererSlot::take() else {
            hbb_common::throttled_log!(
                ICE_LOG_INTERVAL,
                warn,
                "declined a WebRTC offer: {} answerers already in flight",
                MAX_WEBRTC_ANSWERERS
            );
            return Ok(String::new());
        };
        let mut stream =
            WebRTCStream::new(&ph.webrtc_sdp_offer, relay_only_ice, CONNECT_TIMEOUT).await?;
        let answer = stream.local_endpoint().to_owned();
        let session_key = stream.session_key().to_owned();
        let return_route = ph.socket_addr.clone();

        // A duplicate PunchHole (the offerer re-sends the same request across punch attempts)
        // resolves to the SESSIONS-cached stream. `take_local_ice_rx` yields the receiver
        // exactly once per stream instance, so `None` here means an answerer was already
        // spawned for this offer: return the (identical) cached answer without spawning a
        // second connect task. Otherwise two `create_tcp_connection` tasks would detach and
        // read the same data channel, interleaving the handshake and corrupting the session.
        let Some(mut local_ice_rx) = stream.take_local_ice_rx() else {
            return Ok(answer);
        };

        // Bounded: how many candidates arrive is the sender's choice, while draining one costs a
        // JSON parse and the ICE agent's lock, so an unbounded queue lets whoever can reach this
        // session's route grow it without limit inside a long-lived service process. A full queue
        // drops the newest candidate, and the controller re-sends it once — the digests beside the
        // sender are what keep that re-send from spending a slot of its own.
        let (remote_ice_tx, mut remote_ice_rx) = mpsc::channel::<String>(MAX_PENDING_REMOTE_ICE);
        let own_ice_tx = remote_ice_tx.clone();
        let mut route = IceRoute::new(remote_ice_tx);
        {
            // Consistent lock order (WEBRTC_ICE_TXS -> EARLY_WEBRTC_ICE).
            let mut txs = WEBRTC_ICE_TXS.lock().await;
            let now = Instant::now();
            let mut early = EARLY_WEBRTC_ICE.lock().await;
            early.retain(|_, (at, _)| now.saturating_duration_since(*at) < EARLY_ICE_TTL);
            if let Some((_, candidates)) = early.remove(&session_key) {
                for candidate in candidates {
                    let _ = route.queue(candidate);
                }
            }
            txs.insert(session_key.clone(), route);
        }

        let stream_for_remote_ice = stream.clone();
        // Both directions belong to this answer, including a local sender
        // blocked in a rendezvous dial. Do not detach it from the attempt.
        let mut ice_tasks = tokio::task::JoinSet::new();
        ice_tasks.spawn(async move {
            while let Some(candidate) = remote_ice_rx.recv().await {
                if let Err(err) = stream_for_remote_ice.add_remote_ice_candidate(&candidate).await
                {
                    if let Some(n) = REJECTED_REMOTE_ICE_LOG.due() {
                        log::warn!(
                            "failed to add {} remote WebRTC ICE candidate(s), last: {}",
                            n,
                            err
                        );
                    }
                }
            }
        });

        {
            let host = self.host.clone();
            let socket_addr = return_route.clone();
            let session_key_for_ice = session_key.clone();
            let reply_challenge = ph.reply_challenge.clone();
            ice_tasks.spawn(async move {
                // Candidates ride a dedicated TCP connection to the rendezvous server, like
                // the answer, NOT the mediator channel: that channel is UDP in the default
                // setup, and target deployments front hbbs with websocket/TCP only, where
                // its UDP port is unreachable. The server keeps candidate-carrying TCP
                // connections open, so one lazily-opened connection serves the whole
                // trickle, and TCP reliability replaces the old 400ms duplicate re-send
                // (the controller keeps its own re-send for the server->peer UDP downlink).
                let mut conn = None;
                let key = crate::get_key(true).await;
                while let Some(candidate) = local_ice_rx.recv().await {
                    let mut msg = Message::new();
                    msg.set_ice_candidate(IceCandidate {
                        socket_addr: socket_addr.clone(),
                        session_key: session_key_for_ice.clone(),
                        candidate,
                        ..Default::default()
                    });
                    if let Err(err) = sign_reply(&mut msg, &reply_challenge) {
                        log::debug!("Could not sign WebRTC ICE candidate: {err}");
                        break;
                    }
                    // One reconnect attempt per candidate: the first send after an hbbs
                    // restart or an idle-killed connection fails on the stale stream.
                    for _ in 0..2 {
                        if conn.is_none() {
                            match connect_tcp(&*host, CONNECT_TIMEOUT).await {
                                Ok(mut s) => {
                                    // Candidates are every interface address of this machine:
                                    // sent only on a channel that is actually encrypted, else
                                    // this WebRTC attempt goes without them.
                                    if let Err(err) = crate::secure_tcp_required(&mut s, &key).await
                                    {
                                        log::warn!(
                                            "failed to secure the WebRTC ICE candidate connection: {}",
                                            err
                                        );
                                        break;
                                    }
                                    conn = Some(s);
                                }
                                Err(err) => {
                                    log::warn!(
                                        "failed to connect for WebRTC ICE candidate: {}",
                                        err
                                    );
                                    break;
                                }
                            }
                        }
                        if let Some(s) = conn.as_mut() {
                            match s.send(&msg).await {
                                Ok(()) => break,
                                Err(err) => {
                                    log::debug!(
                                        "WebRTC ICE candidate send failed, reconnecting: {}",
                                        err
                                    );
                                    conn = None;
                                }
                            }
                        }
                    }
                }
            });
        }

        let session_key_for_cleanup = session_key.clone();
        tokio::spawn(async move {
            let result = stream.wait_connected(CONNECT_TIMEOUT).await;
            end_ice_attempt(&session_key_for_cleanup, &own_ice_tx, ice_tasks).await;
            if let Err(err) = result {
                log::warn!("webrtc wait_connected failed: {}", err);
                // Keep the admission slot until the ICE runtime finishes closing the peer,
                // even if the offer task is cancelled during teardown.
                stream.close_detached_with(slot);
                return;
            }
            // The open session now owns the transport and closes it on drop.
            drop(slot);
            if let Err(err) = crate::server::create_tcp_connection(
                server,
                Stream::WebRTC(stream),
                peer_addr,
                true,
                meta,
            )
            .await
            {
                log::warn!("failed to create WebRTC server connection: {}", err);
            }
        });

        Ok(answer)
    }

    fn should_relay_ipv4(
        forced: bool,
        udp_port: i32,
        tcp_symmetric: bool,
        tcp_disabled: bool,
    ) -> bool {
        // The rendezvous NAT test classifies TCP, not the independently observed UDP mapping.
        forced || (udp_port <= 0 && (tcp_symmetric || tcp_disabled))
    }

    fn direct_udp_target(
        udp_server_addr: Option<SocketAddr>,
        allowed: bool,
    ) -> ResultType<Option<SocketAddr>> {
        if !allowed {
            bail!("UDP disabled by network settings");
        }
        Ok(udp_server_addr)
    }

    // A signaling handshake can outlive the settings used to gather candidates.
    // WebSocket signaling alone still permits WebRTC ICE.
    fn retain_udp_candidates(v6: &mut bytes::Bytes, answer: &mut String) -> bool {
        if native_udp_allowed() {
            return true;
        }
        v6.clear();
        if Config::is_proxy() || crate::is_udp_disabled() {
            answer.clear();
        }
        false
    }

    async fn handle_punch_hole(&self, ph: PunchHole, server: ServerPtr) -> ResultType<()> {
        let peer_addr = AddrMangle::decode(&ph.socket_addr);
        if RECENT_PUNCHES.is_duplicate((peer_addr, &ph.reply_challenge)) {
            return Ok(());
        }
        let peer_addr_v6 = hbb_common::AddrMangle::decode(&ph.socket_addr_v6);
        let local_proxy = use_ws() || Config::is_proxy();
        let relay = local_proxy || ph.force_relay;
        let combined = ph.combined_candidates && !relay
            && ph.reply_challenge.len() == direct_reply::CHALLENGE_LEN;
        let udp_disabled = crate::is_udp_disabled();
        let udp_port = if udp_disabled { 0 } else { ph.udp_port };
        let relay_v4 = Self::should_relay_ipv4(
            relay,
            udp_port,
            ph.nat_type.enum_value() == Ok(NatType::SYMMETRIC)
                || Config::get_nat_type() == NatType::SYMMETRIC as i32,
            config::is_disable_tcp_listen(),
        ) || (udp_disabled && ph.udp_port > 0);
        let mut socket_addr_v6 = Default::default();
        let meta = connection_meta(
            ph.control_permissions.clone().into_option(),
            ph.controlled_context.clone().into_option(),
        );
        // The controller's force_relay alone does not say whether ICE must be Relay-only; its
        // offer envelope does. `ice_policy: "all"` means the relay was forced by the transport
        // (ws), so answer with full ICE and let a direct pair form.
        let webrtc_relay_only =
            ph.force_relay && !WebRTCStream::endpoint_declares_all_ice(&ph.webrtc_sdp_offer);
        // No enable-webrtc check here: it is LocalConfig, which the UI process writes and never
        // syncs over IPC, so this (server) process would read the private-server default of "N"
        // and refuse to answer in exactly the self-hosted deployments the transport is for.
        // A proxy still rules it out — ICE would bypass it and leak the real IP.
        let webrtc_viable = !udp_disabled
            && !ph.webrtc_sdp_offer.is_empty()
            // Legacy combined requests have only a UDP reply slot. Keep SDP on TCP.
            && (combined || udp_port == 0 || relay_v4)
            && !Config::is_proxy()
            && (!webrtc_relay_only || WebRTCStream::has_turn_server());
        let webrtc_sdp_answer = if webrtc_viable {
            self.spawn_webrtc_answerer(
                &ph,
                webrtc_relay_only,
                server.clone(),
                peer_addr,
                meta.clone(),
            )
            .await
            .unwrap_or_else(|err| {
                log::warn!("failed to create WebRTC answer: {}", err);
                String::new()
            })
        } else {
            String::new()
        };
        let punch_udp = (combined || !relay_v4) && udp_port > 0;
        let punch_tcp = !combined && !relay_v4 && udp_port <= 0 && ph.webrtc_sdp_offer.is_empty();
        let punch_v6 = peer_addr_v6.port() > 0 && !relay && !udp_disabled;
        let (slot_udp, slot_v6) = UDP_PUNCHES.take_pair(punch_udp, punch_v6);
        let slot_tcp = punch_tcp.then(|| TCP_PUNCHES.take()).flatten();
        if punch_v6 {
            socket_addr_v6 = start_ipv6(
                peer_addr_v6,
                peer_addr,
                server.clone(),
                meta.clone(),
                slot_v6,
            )
            .await;
        }
        let relay_server = self.get_relay_server(ph.relay_server);
        remember_reported_relay(&relay_server, Instant::now());
        // for ensure, websocket go relay directly
        // A symmetric TCP NAT relays the legacy TCP leg but deliberately not WebRTC: the answer
        // built above rides along on the relay request, and ICE probes the candidate pairs rather
        // than trusting this classification, so a direct WebRTC pair can still form on a
        // connection this branch has already called relay-only. Do not gate the answerer on
        // nat_type to make the two agree.
        if !combined && (relay_v4 || (udp_port > 0 && !native_udp_allowed())) {
            let uuid = Uuid::new_v4().to_string();
            return self
                .create_relay(
                    ph.socket_addr.into(),
                    relay_server,
                    uuid,
                    server,
                    true,
                    true,
                    socket_addr_v6.clone(),
                    webrtc_sdp_answer,
                    ph.reply_challenge,
                    meta,
                    None,
                )
                .await;
        }
        use hbb_common::protobuf::Enum;
        let nat_type = NatType::from_i32(Config::get_nat_type()).unwrap_or(NatType::UNKNOWN_NAT);
        let mut msg_punch = PunchHoleSent {
            socket_addr: ph.socket_addr,
            id: Config::get_id(),
            relay_server,
            nat_type: nat_type.into(),
            version: crate::VERSION.to_owned(),
            socket_addr_v6,
            webrtc_sdp_answer,
            ..Default::default()
        };
        let udp_peer = if udp_port > 0 {
            let udp_port = u16::try_from(udp_port)?;
            let observed = match ph.udp_ip.as_ref() {
                [a, b, c, d] => Some(IpAddr::from([*a, *b, *c, *d])),
                bytes => <[u8; 16]>::try_from(bytes).ok().map(IpAddr::from),
            };
            let udp_ip = observed
                .filter(|ip| !ip.is_unspecified() && !ip.is_multicast())
                .unwrap_or_else(|| peer_addr.ip());
            Some(SocketAddr::new(udp_ip, udp_port))
        } else {
            None
        };
        if combined {
            return self.reply_with_candidates(
                msg_punch,
                ph.reply_challenge,
                ph.request_lan && !config::is_disable_tcp_listen(),
                udp_peer.zip(slot_udp),
                server,
                meta,
            ).await;
        }
        if let Some(udp_peer) = udp_peer {
            return self.punch_udp_hole(udp_peer, server, msg_punch, meta, slot_udp).await;
        }
        if !ph.webrtc_sdp_offer.is_empty() {
            // Return the answer over its own short-lived TCP connection rather than the mediator
            // channel: that channel is UDP by default, and hbbs applies UDP-punch semantics
            // (source-address observation) to a PunchHoleSent that arrives on it. No TCP punch
            // is made — the controller keeps its request socket for trickled ICE.
            let mut socket = connect_tcp(&*self.host, CONNECT_TIMEOUT).await?;
            // The answer goes out only on a channel that is actually encrypted; otherwise this
            // WebRTC attempt is abandoned and the controller falls back to its other transports.
            crate::secure_tcp_required(&mut socket, &crate::get_key(true).await).await?;
            Self::retain_udp_candidates(
                &mut msg_punch.socket_addr_v6,
                &mut msg_punch.webrtc_sdp_answer,
            );
            let mut msg_out = Message::new();
            msg_out.set_punch_hole_sent(msg_punch);
            sign_reply(&mut msg_out, &ph.reply_challenge)?;
            socket.send(&msg_out).await?;
            return Ok(());
        }
        log::debug!("Punch tcp hole to {:?}", peer_addr);
        let (mut socket, protected) = {
            let (socket, protected) =
                self.reply_signaling_socket(!ph.reply_challenge.is_empty()).await?;
            let local_addr = socket.local_addr();
            // key important here for punch hole to tell my gateway incoming peer is safe.
            // Awaited rather than spawned so the mapping exists before `PunchHoleSent` goes out;
            // `local_addr` itself is shared, not exclusive - every socket here binds it with the
            // reuse flags `new_socket` sets.
            allow_err!(socket_client::connect_tcp_local(peer_addr, Some(local_addr), 30).await);
            (socket, protected)
        };
        Self::retain_udp_candidates(
            &mut msg_punch.socket_addr_v6,
            &mut msg_punch.webrtc_sdp_answer,
        );
        let mut msg_out = Message::new();
        msg_out.set_punch_hole_sent(msg_punch);
        if protected {
            sign_reply(&mut msg_out, &ph.reply_challenge)?;
        }
        socket.send(&msg_out).await?;
        let local_addr = socket.local_addr();
        // The listener inside takes this address over, so the mediator's socket goes first.
        drop(socket);
        // The reply went out above: declined is the listen alone, so the controller's TCP attempt
        // meets nothing and its v6 one goes on.
        let Some(slot) = slot_tcp else {
            hbb_common::throttled_log!(
                PUNCH_LOG_INTERVAL,
                warn,
                "declined a TCP punch: {} TCP punches already in flight",
                TCP_PUNCHES.max
            );
            return Ok(());
        };
        punch_tcp_until_connected(server, peer_addr, local_addr, meta, slot).await;
        Ok(())
    }

    async fn reply_with_candidates(
        &self,
        mut reply: PunchHoleSent,
        challenge: hbb_common::bytes::Bytes,
        request_lan: bool,
        udp: Option<(SocketAddr, PunchSlot)>,
        server: ServerPtr,
        meta: ConnectionMeta,
    ) -> ResultType<()> {
        let broker = async {
            let mut socket = connect_tcp(&*self.host, CONNECT_TIMEOUT).await?;
            let key = crate::get_key(true).await;
            secure_tcp_with_exchange_timeout(&mut socket, &key).await?;
            Ok::<_, anyhow::Error>(socket)
        };
        let udp_candidate = async {
            let (peer, slot) = udp?;
            let (socket, broker) = self.open_udp_punch_socket(peer).await.ok()?;
            if peer.is_ipv4() != broker.is_ipv4() {
                return None;
            }
            let mapping = with_native_udp(crate::client::probe_punch_mapping(socket.clone(), broker))
                .await
                .ok()?;
            (!mapping.proof.is_empty()).then_some((socket, broker, peer, slot, mapping, Instant::now()))
        };
        let (socket, mut udp) = tokio::join!(broker, udp_candidate);
        let mut socket = socket?;
        if let Some((udp_socket, broker, _, _, mapping, observed_at)) = &mut udp {
            if observed_at.elapsed() >= Duration::from_secs(8) {
                let refresh = crate::client::probe_punch_mapping(udp_socket.clone(), *broker);
                match with_native_udp(refresh).await {
                    Ok(refreshed) if !refreshed.proof.is_empty() => *mapping = refreshed,
                    Ok(_) => {}
                    Err(_) => udp = None,
                }
            }
        }

        let lan = if request_lan && !Config::is_proxy() && !use_ws() {
            Self::listen_for_lan_candidate(socket.local_addr())
                .await
                .filter(|_| !Config::is_proxy() && !use_ws())
        } else {
            None
        };
        if !Self::retain_udp_candidates(&mut reply.socket_addr_v6, &mut reply.webrtc_sdp_answer) {
            udp = None;
        }
        if let Some((_, _, _, _, mapping, _)) = &udp {
            reply.observed_udp_port = mapping.port.into();
            reply.observed_udp_mapping = mapping.proof.clone();
        }
        if let Some((listener, _)) = &lan {
            reply.lan_addr = AddrMangle::encode(listener.local_addr()?).into();
        }
        if udp.is_none() && lan.is_none()
            && reply.socket_addr_v6.is_empty() && reply.webrtc_sdp_answer.is_empty()
        {
            return self.create_relay(
                reply.socket_addr.into(),
                reply.relay_server,
                Uuid::new_v4().to_string(),
                server,
                true,
                true,
                Default::default(),
                String::new(),
                challenge,
                meta,
                Some(socket),
            ).await;
        }

        let mut message = Message::new();
        message.set_punch_hole_sent(reply);
        sign_reply(&mut message, &challenge)?;
        socket.send(&message).await?;
        drop(socket);
        log::debug!("connection event=combined_answer udp={} lan={}", udp.is_some(), lan.is_some());

        if let Some((listener, slot)) = lan {
            let server = server.clone();
            let meta = meta.clone();
            tokio::spawn(async move {
                if let Ok((stream, addr)) = slot.accept_once(listener).await {
                    accept_punched_connection(server, stream, addr, meta).await;
                }
            });
        }
        if let Some((socket, _, udp_peer, slot, _, _)) = udp {
            udp_nat_listen(socket, udp_peer, udp_peer, server, meta, slot).await?;
        }
        Ok(())
    }

    async fn listen_for_lan_candidate(
        signaling: SocketAddr,
    ) -> Option<(tokio::net::TcpListener, PunchSlot)> {
        #[cfg(target_os = "macos")]
        let signaling = crate::platform::lan_route_from_tunnel(signaling.ip(), None)
            .map(|route| SocketAddr::new(route.address.into(), signaling.port()))
            .unwrap_or(signaling);
        if !direct_reply::is_lan_endpoint(signaling) {
            return None;
        }
        let slot = TCP_PUNCHES.take()?;
        let listener = tokio::net::TcpListener::bind((signaling.ip(), 0)).await.ok()?;
        Some((listener, slot))
    }

    async fn open_udp_punch_socket(
        &self,
        peer_addr: SocketAddr,
    ) -> ResultType<(Arc<tokio::net::UdpSocket>, SocketAddr)> {
        let mut rendezvous_addr =
            Self::direct_udp_target(self.udp_server_addr, native_udp_allowed())?;
        if rendezvous_addr.map_or(true, |addr| addr.is_ipv4() != peer_addr.is_ipv4()) {
            // The peer's observed UDP address can differ in family from the signaling route.
            if let Ok(Ok(mut resolved)) =
                hbb_common::timeout(400, tokio::net::lookup_host(&*self.host)).await
            {
                if let Some(addr) = resolved.find(|addr| addr.is_ipv4() == peer_addr.is_ipv4()) {
                    rendezvous_addr = Some(addr);
                }
            }
        }
        match rendezvous_addr {
            Some(addr) => {
                let local_addr = Config::get_any_listen_addr(addr.is_ipv4());
                let socket = with_native_udp(tokio::net::UdpSocket::bind(local_addr)).await??;
                Ok((Arc::new(socket), addr))
            }
            None => with_native_udp(new_direct_udp_for(&self.host)).await?,
        }
    }

    async fn punch_udp_hole(
        &self,
        peer_addr: SocketAddr,
        server: ServerPtr,
        msg_punch: PunchHoleSent,
        meta: ConnectionMeta,
        slot: Option<PunchSlot>,
    ) -> ResultType<()> {
        let mut msg_out = Message::new();
        msg_out.set_punch_hole_sent(msg_punch);
        let (socket, addr) = self.open_udp_punch_socket(peer_addr).await?;
        let data = msg_out.write_to_bytes()?;
        with_native_udp(socket.send_to(&data, addr)).await??;
        // The reply is out, and with it the answer and the v6 address: declined is the listen
        // alone, and the socket goes at once - a declined request is not worth one kept for its
        // resends, and the controller re-asks on its own. Its v4 attempt at a mapping that no
        // longer answers fails on its own while its other transports go on.
        let Some(slot) = slot else {
            hbb_common::throttled_log!(
                PUNCH_LOG_INTERVAL,
                warn,
                "declined a UDP punch: {} UDP punches already in flight",
                UDP_PUNCHES.max
            );
            return Ok(());
        };
        // Send one quick retransmit before udp_nat_listen connects this socket to peer_addr
        // (once connected, send_to to the rendezvous server fails with EISCONN).
        hbb_common::sleep(0.01).await;
        if let Err(err) = with_native_udp(socket.send_to(&data, addr)).await? {
            log::trace!("UDP punch reply retry failed: {err}");
        }
        udp_nat_listen(
            socket,
            peer_addr,
            peer_addr,
            server,
            meta,
            slot,
        )
        .await?;
        Ok(())
    }

    async fn register_pk(&mut self, socket: Sink<'_>) -> ResultType<()> {
        // Throttle register_pk when the device is awaiting deployment: server
        // already told us we're not in its db; sending more often than every
        // DEPLOY_RETRY_INTERVAL ms is wasted traffic until the operator runs
        // `rustdesk --deploy --token <api_token>`.
        if NEEDS_DEPLOY.load(Ordering::SeqCst) {
            let mut last = LAST_NOT_DEPLOYED_REGISTER.lock().await;
            if let Some(t) = *last {
                if (t.elapsed().as_millis() as i64) < DEPLOY_RETRY_INTERVAL {
                    return Ok(());
                }
            }
            *last = Some(Instant::now());
        } else {
            *LAST_NOT_DEPLOYED_REGISTER.lock().await = None;
        }
        let mut msg_out = Message::new();
        let pk = Config::get_key_pair().1;
        let uuid = hbb_common::get_uuid();
        let id = Config::get_id();
        msg_out.set_register_pk(RegisterPk {
            id,
            uuid: uuid.into(),
            pk: pk.into(),
            no_register_device: Config::no_register_device(),
            ..Default::default()
        });
        socket.send(&msg_out).await?;
        SENT_REGISTER_PK.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn handle_uuid_mismatch(&mut self, socket: Sink<'_>) -> ResultType<()> {
        {
            let mut solving = SOLVING_PK_MISMATCH.lock().await;
            if solving.is_empty() || *solving == self.host {
                log::info!("UUID_MISMATCH received from {}", self.host);
                Config::set_key_confirmed(false);
                Config::update_id();
                *solving = self.host.clone();
            } else {
                return Ok(());
            }
        }
        self.register_pk(socket).await
    }

    async fn register_peer(&mut self, socket: Sink<'_>) -> ResultType<()> {
        let solving = SOLVING_PK_MISMATCH.lock().await;
        if !(solving.is_empty() || *solving == self.host) {
            return Ok(());
        }
        drop(solving);
        if !Config::get_key_confirmed() || !Config::get_host_key_confirmed(&self.host_prefix) {
            log::info!(
                "register_pk of {} due to key not confirmed",
                self.host_prefix
            );
            return self.register_pk(socket).await;
        }
        let id = Config::get_id();
        log::trace!(
            "Register my id {:?} to rendezvous server {:?}",
            id,
            self.addr,
        );
        let mut msg_out = Message::new();
        let serial = Config::get_serial();
        msg_out.set_register_peer(RegisterPeer {
            id,
            serial,
            ..Default::default()
        });
        socket.send(&msg_out).await?;
        Ok(())
    }

    fn get_relay_server(&self, provided_by_rendezvous_server: String) -> String {
        let mut relay_server = Config::get_option("relay-server");
        if relay_server.is_empty() {
            relay_server = provided_by_rendezvous_server;
        }
        if relay_server.is_empty() {
            relay_server = crate::increase_port(&self.host, 1);
        }
        relay_server
    }

    fn check_relay_request(&self, rr: &RequestRelay, now: Instant) -> ResultType<()> {
        crate::common::check_relay_uuid(&rr.uuid)?;
        if !is_reported_relay(&rr.relay_server, now)
            && check_port(&rr.relay_server, config::RELAY_PORT)
                != check_port(self.get_relay_server(String::new()), config::RELAY_PORT)
        {
            bail!(
                "relay server {:?} was not offered by this peer",
                rr.relay_server
            );
        }
        Ok(())
    }
}

fn direct_port(value: &str) -> Option<u16> {
    match value.trim() {
        "" | "0" => Some(config::DIRECT_ACCESS_PORT as u16),
        port => port.parse::<u16>().ok().filter(|&v| v != 0),
    }
}

fn configured_direct_port() -> Option<u16> {
    if !option2bool(OPTION_DIRECT_SERVER, &Config::get_option(OPTION_DIRECT_SERVER))
        || option2bool("stop-service", &Config::get_option("stop-service"))
    {
        return None;
    }
    direct_port(&Config::get_option("direct-access-port"))
}

async fn direct_server(server: ServerPtr) {
    let mut retry_secs = 1;
    'listen: loop {
        let Some(port) = configured_direct_port() else {
            retry_secs = 1;
            sleep(1.).await;
            continue;
        };
        let listener = match hbb_common::tcp::listen_any(port).await {
            Ok(listener) => listener,
            Err(error) => {
                if retry_secs == 1 {
                    log::warn!("Direct access port {port} is unavailable, retrying: {error}");
                }
                // Another process can release the same port without an options change.
                for _ in 0..retry_secs {
                    sleep(1.).await;
                    if configured_direct_port() != Some(port) {
                        retry_secs = 1;
                        continue 'listen;
                    }
                }
                retry_secs = (retry_secs * 2).min(8);
                continue;
            }
        };
        retry_secs = 1;
        log::info!("Direct server listening on port {port}");
        loop {
            let accepted = hbb_common::timeout(1000, listener.accept()).await;
            if configured_direct_port() != Some(port) {
                break;
            }
            let (stream, addr) = match accepted {
                Ok(Ok(pair)) => pair,
                Ok(Err(error)) => {
                    hbb_common::throttled_log!(
                        Duration::from_secs(60),
                        warn,
                        "Direct access accept failed: {error}"
                    );
                    sleep(0.1).await;
                    continue;
                }
                Err(_) => continue,
            };
            stream.set_nodelay(true).ok();
            let local_addr = stream
                .local_addr()
                .unwrap_or_else(|_| Config::get_any_listen_addr(true));
            let server = server.clone();
            tokio::spawn(async move {
                allow_err!(
                    crate::server::create_tcp_connection(
                        server,
                        hbb_common::Stream::from(stream, local_addr),
                        addr,
                        false,
                        ConnectionMeta::default(),
                    )
                    .await
                );
            });
        }
    }
}

#[test]
fn direct_access_never_wraps_an_invalid_port() {
    assert_eq!(direct_port(""), Some(config::DIRECT_ACCESS_PORT as u16));
    assert_eq!(direct_port("0"), direct_port(""));
    assert_eq!(direct_port(" 65535 "), Some(65535));
    for port in ["-1", "65536", "65537", "junk"] {
        assert_eq!(direct_port(port), None);
    }
}

enum Sink<'a> {
    Framed(&'a mut FramedSocket, &'a TargetAddr<'a>),
    Stream(&'a mut Stream),
}

impl Sink<'_> {
    async fn send(self, msg: &Message) -> ResultType<()> {
        match self {
            Sink::Framed(socket, addr) => socket.send(msg, addr.to_owned()).await,
            Sink::Stream(stream) => stream.send(msg).await,
        }
    }
}

async fn start_ipv6(
    peer_addr_v6: SocketAddr,
    peer_addr_v4: SocketAddr,
    server: ServerPtr,
    meta: ConnectionMeta,
    slot: Option<PunchSlot>,
) -> bytes::Bytes {
    // Declining leaves the v4 path to carry the connection, as it already does wherever this
    // machine has no public IPv6 address.
    let Some(slot) = slot else {
        hbb_common::throttled_log!(
            PUNCH_LOG_INTERVAL,
            warn,
            "declined an IPv6 punch: {} UDP punches already in flight",
            UDP_PUNCHES.max
        );
        return Default::default();
    };
    crate::test_ipv6().await;
    if let Some((socket, local_addr_v6)) = crate::get_ipv6_socket().await {
        let server = server.clone();
        tokio::spawn(async move {
            allow_err!(
                udp_nat_listen(
                    socket.clone(),
                    peer_addr_v6,
                    peer_addr_v4,
                    server,
                    meta,
                    slot
                )
                .await
            );
        });
        return local_addr_v6;
    }
    Default::default()
}

async fn udp_nat_listen(
    socket: Arc<tokio::net::UdpSocket>,
    peer_addr: SocketAddr,
    peer_addr_v4: SocketAddr,
    server: ServerPtr,
    mut meta: ConnectionMeta,
    slot: PunchSlot,
) -> ResultType<()> {
    let tm = Instant::now();
    let socket_cloned = socket.clone();
    let func = async {
        with_native_udp(socket.connect(peer_addr)).await??;
        let init_packet = crate::punch_udp(socket.clone(), true).await?;
        let stream = crate::kcp_stream::KcpStream::accept(
            socket,
            Duration::from_millis(CONNECT_TIMEOUT as _),
            init_packet,
        )
        .await?;
        // The KCP session is up: from here it is a connection like any other and the connection
        // layer's own limits apply to it, so the place goes back for the next punch.
        drop(slot);
        meta.kcp_sender = Some(stream.0.video_sender());
        crate::server::create_tcp_connection(server, stream.1, peer_addr_v4, true, meta).await?;
        Ok(())
    };
    func.await.map_err(|e: anyhow::Error| {
        anyhow::anyhow!(
            "Stop listening on {:?} for remote {peer_addr} with KCP, {:?} elapsed: {e}",
            socket_cloned.local_addr(),
            tm.elapsed()
        )
    })?;
    Ok(())
}

/// Where the repeats start, and the factor they slow by. The controller's SYN arrives once, at an
/// instant we are never told, inside a window we are not told either: `Client::connect` sizes its
/// dial only after our PunchHoleSent, from its own rendezvous time and the direct failures it has
/// recorded for us - `CONNECT_TIMEOUT` between two known-asymmetric NATs that never failed, as
/// little as a second once one has. So the repeats cover our own ceiling instead, `CONNECT_TIMEOUT`,
/// which is as long as the accept below has always been willing to take a connection, and back
/// off across it: dense at the start, where every window begins and the short ones end, sparse
/// afterwards, which is `punch_udp`'s shape for the same reason.
const PUNCH_INTERVAL: f32 = 0.15;
const PUNCH_BACKOFF: f32 = 1.5;
const PUNCH_MAX_INTERVAL: f32 = 2.0;
/// How long a punch in flight may run past the deadline, and the only timer it runs on. A punch
/// is cancel-safe while it is still in SYN_SENT and not once the controller's SYN has crossed it:
/// the socket is then half way through a handshake, and dropping it there cuts the connection the
/// controller is opening - which its `connect` has already returned, so that attempt fails
/// outright rather than falling back to relay. A timer cannot tell the two states apart, so no
/// punch is cut on a schedule of its own, and none needs to be. A gateway that answers with RST
/// fails the connect at once, and the loop punches again. One that drops the SYN in silence
/// leaves the socket in SYN_SENT, where it holds the mapping open and the kernel re-sends the
/// SYN, and any SYN of the controller's that arrives crosses it - a second punch has nothing to
/// add. That leaves the deadline, and this much past it lets a crossing begun just before it
/// complete; Windows gives a SYN up at about 21s anyway.
const PUNCH_GRACE: u64 = 3000;

/// The punch above leaves before hbbs has told the controller where to dial, so it is never in
/// flight at the same time as the controller's SYN: it opens our NAT, meets nothing, and a gateway
/// that answers it with RST takes the mapping down with it - leaving the listener below waiting on
/// a hole that no longer exists. Punching again across the window in which the controller dials
/// rebuilds it, and once the controller sits in SYN_SENT one of those punches meets its SYN and
/// completes as a simultaneous open: a second way in, which a single punch never had.
///
/// `slot` is this punch's place among `TCP_PUNCHES`, given back the moment a connection is in
/// hand and before the session runs on it: from there the connection layer's own limits apply.
async fn punch_tcp_until_connected(
    server: ServerPtr,
    peer_addr: SocketAddr,
    local_addr: SocketAddr,
    meta: ConnectionMeta,
    slot: PunchSlot,
) {
    use hbb_common::tcp::new_listener;
    // Shadows the module's `std::time::Instant`: the deadline is held against tokio's sleeps and
    // timeouts, so it runs on their clock.
    use hbb_common::tokio::time::Instant;

    // Not fatal on its own - the punch below can still meet the controller's SYN without it, and
    // that half is the one a listener the OS refused to bind could not have covered anyway.
    let listener = match new_listener(local_addr, true).await {
        Ok(listener) => {
            log::info!("Server listening on: {local_addr}");
            Some(listener)
        }
        Err(err) => {
            log::warn!("Failed to listen on {local_addr} after punching: {err}");
            None
        }
    };
    // Bounds both halves: the punch keeps the mapping open only while the accept is still
    // willing to take a connection through it.
    let until = Instant::now() + Duration::from_millis(CONNECT_TIMEOUT);
    let punch = punch_until(until, peer_addr, |ms| {
        socket_client::connect_tcp_local(peer_addr, Some(local_addr), ms)
    });
    let Some(listener) = listener else {
        if let Some(stream) = punch.await {
            drop(slot);
            serve_punched(server, stream, peer_addr, meta).await;
        }
        return;
    };
    // Accepting in a loop, not once: a transient `accept` error must not spend the whole window
    // the controller still has to arrive in.
    // Let the race own the listener so either outcome releases it before serving.
    let accept = async move {
        loop {
            let left = until.saturating_duration_since(Instant::now()).as_millis() as u64;
            if left == 0 {
                break;
            }
            match hbb_common::timeout(left, listener.accept()).await {
                // Not filtered by address, as `accept_connection` never did: hbbs saw the
                // controller through one mapping and a NAT that pools its external addresses may
                // dial us from another, and what keeps `meta`'s control permissions from a second
                // peer is the handshake, plus that exactly one connection is ever served.
                Ok(Ok(accepted)) => return Some(accepted),
                Ok(Err(err)) => {
                    log::warn!("Failed to accept from {peer_addr}: {err}");
                    // One that persists - EMFILE, say - would otherwise spin here for the window.
                    sleep(1.).await;
                }
                Err(_) => break,
            }
        }
        log::info!("Nothing connected to the hole punched to {peer_addr}");
        None
    };
    // Only the accept races the punch. Racing `accept_connection` instead would race the whole
    // session it goes on to run, so a punch landing mid-session would tear that session down.
    //
    // Whichever arrives first is the one connection this request produces. Serving the loser too
    // would give a second peer the control permissions hbbs granted for this one controller, and
    // no test on the connection itself can tell the two apart before `create_tcp_connection` has
    // spoken to it - so the invariant is kept here, by there being no second serve.
    let punched = select! {
        // Both ready at once is two connections, not one seen twice - a crossing carries the
        // punch's four-tuple, which the listener never matches - and the punch is the one kept:
        // it is known to have met something at the address hbbs gave, where the accept takes
        // any address, and dropping it would reset the connection the controller is opening.
        biased;
        Some(stream) = punch => stream,
        Some((stream, addr)) = accept => {
            drop(slot);
            return accept_punched_connection(server, stream, addr, meta).await;
        }
        else => return,
    };
    drop(slot);
    serve_punched(server, punched, peer_addr, meta).await;
}

/// The repeats of `punch_tcp_until_connected`, over any punch rather than `connect_tcp_local`
/// alone.
async fn punch_until<T, F, Fut>(
    until: tokio::time::Instant,
    peer_addr: SocketAddr,
    mut punch: F,
) -> Option<T>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = ResultType<T>>,
{
    use hbb_common::tokio::time::Instant;

    let mut interval = PUNCH_INTERVAL;
    let mut round = 0;
    loop {
        // The deadline decides whether another punch starts, never how long one already in
        // flight may take: that one runs to PUNCH_GRACE past it.
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            log::debug!("None of {round} punches to {peer_addr} was met");
            return None;
        }
        // Cut at the deadline rather than slept out past it, so the window ends on a punch and
        // not on a gap of up to PUNCH_MAX_INTERVAL: the controller's window opened after ours,
        // on the PunchHoleSent hbbs relayed, so one as long as ours is still open through our tail.
        tokio::time::sleep(Duration::from_secs_f32(interval).min(left)).await;
        interval = (interval * PUNCH_BACKOFF).min(PUNCH_MAX_INTERVAL);
        let ms = until.saturating_duration_since(Instant::now()).as_millis() as u64 + PUNCH_GRACE;
        match punch(ms).await {
            // The controller's SYN crossed this punch, so the stream is the connection it
            // dialed, not a spare one: dropping it would reset that connection.
            Ok(stream) => return Some(stream),
            // Not logged one by one, but the count says which gateway it was: RST fails a
            // punch at once and fits a dozen into the window, a silent drop holds the one
            // punch for the whole of it.
            Err(_) => round += 1,
        }
    }
}

async fn serve_punched(
    server: ServerPtr,
    stream: Stream,
    peer_addr: SocketAddr,
    meta: ConnectionMeta,
) {
    log::info!("Punched tcp hole to {peer_addr}, connected on the punch itself");
    if let Err(err) =
        crate::server::create_tcp_connection(server, stream, peer_addr, true, meta).await
    {
        log::warn!("Failed to serve the connection punched to {peer_addr}: {err}");
    }
}

/// The accept half of `accept_connection`, kept here because only the accept may race the punch.
async fn accept_punched_connection(
    server: ServerPtr,
    stream: tokio::net::TcpStream,
    addr: SocketAddr,
    meta: ConnectionMeta,
) {
    use crate::server::create_tcp_connection;

    stream.set_nodelay(true).ok();
    match stream.local_addr() {
        Ok(stream_addr) => {
            let stream = Stream::from(stream, stream_addr);
            if let Err(err) = create_tcp_connection(server, stream, addr, true, meta).await {
                log::warn!("Failed to serve the connection from {addr}: {err}");
            }
        }
        Err(err) => log::warn!("Failed to read the address accepted from {addr}: {err}"),
    }
}

// When config is not yet synced from root, register_pk may have already been sent with a new generated pk.
// After config sync completes, the pk may change. This struct detects pk changes and triggers
// a re-registration by setting key_confirmed to false.
// NOTE:
// This only corrects PK registration for the current ID. If root uses a non-default mac-generated ID,
// this does not resolve the multi-ID issue by itself.
pub struct CheckIfResendPk {
    pk: Option<Vec<u8>>,
}
impl CheckIfResendPk {
    pub fn new() -> Self {
        Self {
            pk: Config::get_cached_pk(),
        }
    }
}
impl Drop for CheckIfResendPk {
    fn drop(&mut self) {
        if SENT_REGISTER_PK.load(Ordering::SeqCst) && Config::get_cached_pk() != self.pk {
            Config::set_key_confirmed(false);
            log::info!("Set key_confirmed to false due to pk changed, will resend register_pk");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        connection_meta, mpsc, tokio, until_restart, AnswererSlot, Duration, IceRoute,
        Instant, IntoTargetAddr, Ordering, PunchHoleSent, RendezvousMediator, RendezvousMessage,
        CONNECT_TIMEOUT, MANUAL_RESTARTED, MAX_WEBRTC_ANSWERERS,
        SHOULD_EXIT, TCP_PUNCHES, UDP_PUNCHES,
    };
    use hbb_common::{protobuf::Message as _, tokio::net::{TcpListener, UdpSocket}};

    static REGISTRATION_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn bind_registration_broker() -> std::io::Result<(TcpListener, UdpSocket)> {
        // TCP's ephemeral port may be occupied or reserved separately for UDP.
        let mut retries = 15;
        loop {
            let tcp = TcpListener::bind("127.0.0.1:0").await?;
            match UdpSocket::bind(tcp.local_addr()?).await {
                Ok(udp) => return Ok((tcp, udp)),
                Err(e) => {
                    let unavailable = e.kind() == std::io::ErrorKind::AddrInUse
                        || (cfg!(windows) && e.raw_os_error() == Some(10013));
                    if !unavailable || retries == 0 {
                        return Err(e);
                    }
                    retries -= 1;
                }
            }
        }
    }

    #[tokio::test]
    async fn unanswered_udp_registration_uses_tcp() {
        let _guard = REGISTRATION_TEST_LOCK.lock().await;
        let (tcp, udp) = bind_registration_broker().await.unwrap();
        let addr = tcp.local_addr().unwrap();

        let broker = async {
            let mut buffer = [0; 2048];
            for _ in 0..2 {
                let (size, _) = tokio::select! {
                    _ = tcp.accept() => panic!("TCP connected before the UDP registrations"),
                    received = udp.recv_from(&mut buffer) => received.unwrap(),
                };
                let registration = RendezvousMessage::parse_from_bytes(&buffer[..size]).unwrap();
                assert!(registration.has_register_pk() || registration.has_register_peer());
            }
            let (stream, _) = tcp.accept().await.unwrap();
            let mut stream = hbb_common::Stream::Tcp(hbb_common::tcp::FramedStream::from(stream, addr));
            // The mock broker uses the legacy handshake accepted by TCP registration.
            let mut ready = RendezvousMessage::new();
            ready.set_register_peer_response(Default::default());
            stream.send(&ready).await.unwrap();
            let bytes = stream.next().await.unwrap().unwrap();
            assert!(RendezvousMessage::parse_from_bytes(&bytes).unwrap().has_register_pk());
        };

        let server = crate::server::new();
        let host = addr.to_string();
        let tcp = RendezvousMediator::start_tcp(server.clone(), host.clone(), "", false);
        let mediator = RendezvousMediator::start_udp_then_tcp(server, host, tcp);
        tokio::select! {
            result = mediator => panic!("registration stopped: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(12), broker) => {
                result.expect("TCP registration should follow unanswered UDP registrations");
            }
        }
    }

    #[test]
    fn interleaved_routes_keep_distinct_challenges_and_relay_attempts() {
        let requests = super::RecentRequests::default();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 21116));
        let first = (addr, [1u8; 32], "first");
        assert!(!requests.is_duplicate(first));
        assert!(!requests.is_duplicate((addr, [2u8; 32], "first")));
        assert!(!requests.is_duplicate((addr, [1u8; 32], "second")));
        assert!(requests.is_duplicate(first));
    }

    #[test]
    fn udp_mapping_is_not_disabled_by_tcp_nat_test() {
        assert!(!RendezvousMediator::should_relay_ipv4(false, 9080, true, false));
        assert!(!RendezvousMediator::should_relay_ipv4(false, 9080, true, true));
        assert!(RendezvousMediator::should_relay_ipv4(true, 9080, false, false));
        assert!(RendezvousMediator::should_relay_ipv4(false, 0, true, false));
        assert!(RendezvousMediator::should_relay_ipv4(false, 0, false, true));
        assert!(!RendezvousMediator::should_relay_ipv4(false, 0, false, false));
    }

    #[test]
    fn tcp_mediator_does_not_reuse_local_socket_addr_as_udp_server() {
        let addr: std::net::SocketAddr = "198.51.100.2:21128".parse().unwrap();
        assert_eq!(
            RendezvousMediator::direct_udp_target(Some(addr), true).unwrap(),
            Some(addr)
        );
        assert_eq!(
            RendezvousMediator::direct_udp_target(None, true).unwrap(),
            None
        );
        // Only an allowed cache miss may resolve the broker on this machine.
        assert!(RendezvousMediator::direct_udp_target(Some(addr), false).is_err());
        assert!(RendezvousMediator::direct_udp_target(None, false).is_err());
    }

    #[tokio::test]
    async fn manual_restart_interrupts_retry_wait() {
        let _guard = REGISTRATION_TEST_LOCK.lock().await;
        const WAKE_TIMEOUT: Duration = Duration::from_secs(1);
        let waiting = until_restart(tokio::time::sleep(Duration::from_millis(CONNECT_TIMEOUT)));
        tokio::pin!(waiting);
        assert!(hbb_common::futures::poll!(waiting.as_mut()).is_pending());

        RendezvousMediator::restart_registration(false);
        let result = tokio::time::timeout(WAKE_TIMEOUT, waiting).await;
        // A broker scheduled after the notification must not dial either.
        let late = until_restart(std::future::ready(())).await;
        MANUAL_RESTARTED.store(false, Ordering::SeqCst);
        SHOULD_EXIT.store(false, Ordering::SeqCst);
        assert!(result.unwrap().is_none());
        assert!(late.is_none());
        assert!(until_restart(std::future::ready(())).await.is_some());
    }

    #[tokio::test]
    async fn network_restart_preserves_sessions_but_service_stop_cancels_immediately() {
        let _guard = REGISTRATION_TEST_LOCK.lock().await;
        let server = crate::server::new_for_test();
        *super::ACTIVE_SERVER.write().unwrap() = std::sync::Arc::downgrade(&server);
        let active = server.read().unwrap().session_stop();
        RendezvousMediator::restart_registration(false);
        assert!(!active.is_cancelled());
        RendezvousMediator::restart_registration(true);
        assert!(active.is_cancelled());
        assert!(!server.read().unwrap().session_stop().is_cancelled());
        MANUAL_RESTARTED.store(false, Ordering::SeqCst);
        SHOULD_EXIT.store(false, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn accepted_session_outlives_both_listener_and_slot() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        static POOL: super::PunchPool = super::PunchPool::new(1);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let slot = POOL.take().unwrap();
        let mut client = TcpStream::connect(addr).await.unwrap();
        let (mut accepted, _) = slot.accept_once(listener).await.unwrap();

        assert!(POOL.take().is_some());
        assert!(TcpStream::connect(addr).await.is_err());
        client.write_all(b"x").await.unwrap();
        assert_eq!(accepted.read_u8().await.unwrap(), b'x');
    }

    // The places are the bound and they come back on drop: a punch past the limit is declined
    // while the ones in flight are left alone, and the next one in is admitted only once a
    // place has actually been given back.
    #[test]
    fn test_punch_slots_cap_and_release() {
        for pool in [&UDP_PUNCHES, &TCP_PUNCHES] {
            let held: Vec<_> = (0..pool.max)
                .map(|_| pool.take().expect("a place up to the limit"))
                .collect();
            assert!(pool.take().is_none(), "the limit is the limit");
            drop(held);
            assert!(pool.take().is_some(), "a place comes back on drop");
        }
    }

    // Declined is the listen, never the reply: with no place the PunchHoleSent still goes out,
    // carrying the answer and the v6 address the controller's other transports run on, and the
    // call returns at once - a listen would have waited for the peer's probe and failed without.
    #[tokio::test]
    async fn a_declined_udp_punch_still_replies() {
        let hbbs = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let host = hbbs.local_addr().unwrap();
        let mediator = RendezvousMediator {
            addr: host.into_target_addr().unwrap(),
            udp_server_addr: Some(host),
            host: host.to_string(),
            host_prefix: String::new(),
            keep_alive: 0,
        };
        let msg_punch = PunchHoleSent {
            webrtc_sdp_answer: "answer".to_owned(),
            socket_addr_v6: bytes::Bytes::from_static(b"v6"),
            ..Default::default()
        };
        mediator
            .punch_udp_hole(
                host,
                crate::server::new_for_test(),
                msg_punch,
                connection_meta(None, None),
                None,
            )
            .await
            .expect("declined is not an error, and not a listen");
        let mut buf = [0u8; 4096];
        let (n, _) = hbb_common::timeout(3000, hbbs.recv_from(&mut buf))
            .await
            .expect("the reply must reach hbbs")
            .unwrap();
        let sent = RendezvousMessage::parse_from_bytes(&buf[..n]).unwrap();
        let sent = sent.punch_hole_sent();
        assert_eq!(sent.webrtc_sdp_answer, "answer");
        assert_eq!(&sent.socket_addr_v6[..], b"v6");
    }

    fn queue(route: &mut IceRoute, candidate: &str) -> bool {
        route.queue(candidate.to_owned())
    }

    #[test]
    fn the_re_sent_copy_does_not_spend_a_queue_slot() {
        // Two slots, three sends: without the dedup the re-send takes the second and "relay",
        // the one that traverses NAT, is the one refused.
        let (tx, mut rx) = mpsc::channel::<String>(2);
        let mut route = IceRoute::new(tx);
        for _ in 0..2 {
            assert!(queue(&mut route, "host"));
        }
        assert!(queue(&mut route, "relay"));
        let mut queued = Vec::new();
        while let Ok(candidate) = rx.try_recv() {
            queued.push(candidate);
        }
        assert_eq!(queued, vec!["host".to_owned(), "relay".to_owned()]);
    }

    #[test]
    fn test_answerer_slots_cap_and_release() {
        let held: Vec<_> = (0..MAX_WEBRTC_ANSWERERS)
            .map(|_| AnswererSlot::take().unwrap())
            .collect();
        assert!(AnswererSlot::take().is_none());
        drop(held);
        assert!(AnswererSlot::take().is_some());
    }

    #[tokio::test]
    async fn retiring_ice_tasks_releases_both_workers_without_erasing_a_retry() {
        let key = "retiring-ice-test";
        let (old, _) = mpsc::channel(1);
        let (current, mut candidates) = mpsc::channel(1);
        super::WEBRTC_ICE_TXS
            .lock()
            .await
            .insert(key.into(), IceRoute::new(current.clone()));
        let mut tasks = tokio::task::JoinSet::new();
        let (held, released) = mpsc::channel::<()>(1);
        for _ in 0..2 {
            let held = held.clone();
            tasks.spawn(async move {
                let _held = held;
                std::future::pending::<()>().await;
            });
        }
        drop(held);
        tokio::task::yield_now().await;
        super::end_ice_attempt(key, &old, tasks).await;
        assert!(released.is_closed());
        assert!(queue(
            super::WEBRTC_ICE_TXS.lock().await.get_mut(key).unwrap(),
            "new"
        ));
        assert_eq!(candidates.try_recv().unwrap(), "new");
        super::end_ice_attempt(key, &current, tokio::task::JoinSet::new()).await;
        assert!(!super::WEBRTC_ICE_TXS.lock().await.contains_key(key));
    }

    #[test]
    fn relay_request_must_name_a_relay_this_peer_offered() {
        let host: std::net::SocketAddr = "127.0.0.1:21116".parse().unwrap();
        let mediator = RendezvousMediator {
            addr: host.into_target_addr().unwrap(),
            udp_server_addr: Some(host),
            host: host.to_string(),
            host_prefix: String::new(),
            keep_alive: 0,
        };
        let now = Instant::now();
        super::remember_reported_relay("reported-relay.example", now);
        let request = |relay_server: &str, uuid: &str| super::RequestRelay {
            relay_server: relay_server.to_owned(),
            uuid: uuid.to_owned(),
            ..Default::default()
        };
        let uuid = "e4c181d0-41c7-4ae6-8ef0-36581b6b2b12";
        let reported = request("reported-relay.example:21117", uuid);
        assert!(mediator.check_relay_request(&reported, now).is_ok());
        let unknown = request("other-host.example:21117", uuid);
        assert!(mediator.check_relay_request(&unknown, now).is_err());
        let bad_uuid = request("reported-relay.example", "a\r\nb");
        assert!(mediator.check_relay_request(&bad_uuid, now).is_err());
        let fallback = request(&mediator.get_relay_server(String::new()), uuid);
        assert!(mediator.check_relay_request(&fallback, now).is_ok());
        let expired = now + super::REPORTED_RELAY_TTL;
        assert!(mediator.check_relay_request(&reported, expired).is_err());
        // Not at `expired`: an insert that late would purge what parallel tests just reported.
        super::remember_reported_relay(
            "reported-relay.example",
            now + super::REPORTED_RELAY_TTL / 2,
        );
        assert!(mediator.check_relay_request(&reported, expired).is_ok());
    }

    #[test]
    fn reported_relay_is_refused_once_it_expires() {
        let reported_at = Instant::now();
        super::remember_reported_relay("expiring-relay.example", reported_at);
        let just_before = reported_at + super::REPORTED_RELAY_TTL - Duration::from_secs(1);
        assert!(super::is_reported_relay(
            "expiring-relay.example:21117",
            just_before
        ));
        let expired = reported_at + super::REPORTED_RELAY_TTL;
        assert!(!super::is_reported_relay(
            "expiring-relay.example:21117",
            expired
        ));
    }

    #[test]
    fn reporting_a_relay_again_restarts_its_expiry() {
        let first = Instant::now();
        let again = first + super::REPORTED_RELAY_TTL / 2;
        super::remember_reported_relay("refreshed-relay.example", first);
        super::remember_reported_relay("refreshed-relay.example", again);
        let past_first = first + super::REPORTED_RELAY_TTL;
        assert!(super::is_reported_relay(
            "refreshed-relay.example",
            past_first
        ));
        let past_again = again + super::REPORTED_RELAY_TTL;
        assert!(!super::is_reported_relay(
            "refreshed-relay.example",
            past_again
        ));
    }
}
