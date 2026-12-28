use std::sync::{Arc, RwLock};

use crate::client::*;
use crate::port_forward_mux::{Claim, Tunnel, CHANNEL_WINDOW};
use hbb_common::{
    allow_err, bail,
    config::READ_TIMEOUT,
    futures::StreamExt,
    log,
    protobuf::Message as _,
    rendezvous_proto::ConnType,
    tcp, timeout,
    tokio::{self, net::TcpStream, sync::mpsc, task::JoinSet},
    tokio_util::codec::{BytesCodec, Framed},
    ResultType, Stream,
};
use base::message_proto::*;

fn rdp_command(port: u16) -> std::process::Command {
    // All forwarded peers share the same Windows credential target. Leave
    // existing entries alone and let Windows prompt for each connection.
    let mut command = std::process::Command::new("mstsc");
    command.arg(format!("/v:localhost:{port}")).arg("/prompt");
    command
}

#[test]
fn rdp_launch_prompts_for_each_window_without_changing_saved_settings() {
    for port in [31001, 31002, 31001] {
        let launch = rdp_command(port);
        assert_eq!(launch.get_program(), "mstsc");
        let target = format!("/v:localhost:{port}");
        assert_eq!(
            launch.get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new(&target), std::ffi::OsStr::new("/prompt")]
        );
        assert_eq!(launch.get_envs().count(), 0);
    }
}

fn run_rdp(port: u16, lc: &RwLock<LoginConfigHandler>, id: &str, interface: &impl Interface) {
    let name = {
        let login = lc.read().unwrap();
        if login.conn_type != ConnType::RDP || !login.uses_current_profile() {
            drop(login);
            interface.on_error("Account changed. Close this tab and reconnect.");
            return;
        }
        rdp_display_name(&login, id)
    };
    let child = match rdp_command(port).spawn() {
        Ok(child) => child,
        Err(error) => {
            // A failed system launch can be retried from the same tab.
            interface.on_error(&error.to_string());
            return;
        }
    };
    #[cfg(windows)]
    crate::platform::set_rdp_window_title(child, name);
    #[cfg(not(windows))]
    let _ = (child, name);
}

// Show the peer identity with its hostname, using the ID when no alias exists.
fn rdp_display_name(lc: &LoginConfigHandler, id: &str) -> String {
    let alias = lc
        .options
        .get("alias")
        .map(|s| s.trim())
        .unwrap_or_default();
    let hostname = lc.info.hostname.trim();
    let identity = if !alias.is_empty() { alias } else { id };
    if hostname.is_empty() || hostname == identity {
        identity.to_owned()
    } else {
        format!("{} ({})", identity, hostname)
    }
}

// Login temporarily owns the listener's UI receiver. Keep at most one
// additional window request for this login, including its confirmation dialog.
#[derive(Default)]
struct LoginEvents {
    close: bool,
    new_rdp: bool,
}

impl LoginEvents {
    fn observe(&mut self, event: Data) {
        match event {
            Data::NewRDP => self.new_rdp = true,
            Data::Close | Data::RejectInsecureConnection => self.close = true,
            _ => {}
        }
    }

    fn finish_rdp(&mut self, receiver: &mut mpsc::UnboundedReceiver<Data>, authorized: bool) -> bool {
        // PeerInfo can win select! with a click or Close already queued.
        // Limit the drain to the events waiting at the end of this login.
        for _ in 0..receiver.len() {
            let Ok(event) = receiver.try_recv() else { break };
            self.observe(event);
        }
        self.close |= receiver.is_closed();
        std::mem::take(&mut self.new_rdp) && authorized && !self.close
    }
}

pub async fn listen(
    id: String,
    password: String,
    port: i32,
    interface: impl Interface,
    ui_receiver: mpsc::UnboundedReceiver<Data>,
    key: &str,
    lc: Arc<RwLock<LoginConfigHandler>>,
    remote_host: String,
    remote_port: i32,
) -> ResultType<()> {
    let listener = tcp::new_listener(format!("127.0.0.1:{}", port), true).await?;
    let addr = listener.local_addr()?;
    log::info!("listening on port {:?}", addr);
    let is_rdp = port == 0;
    let listen_port = addr.port();
    if is_rdp {
        run_rdp(listen_port, &lc, &id, &interface);
    }
    let mut ui_receiver = ui_receiver;
    // Removing a mapping drops both its tunnel and any non-multiplexed sessions.
    let tunnel = Tunnel::new();
    let mut raw = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (forward, addr) = match accepted {
                    Ok(pair) => pair,
                    Err(error) => {
                        log::warn!("Port forwarding accept failed: {error}");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        continue;
                    }
                };
                forward.set_nodelay(true).ok();
                // Keep established streams alive across a profile change, but
                // don't open a channel or dial with another account's settings.
                let token = hbb_common::config::LocalConfig::get_option("access_token");
                let mux = {
                    let login = lc.read().unwrap();
                    if !login.uses_current_profile() {
                        continue;
                    }
                    login.port_forward_mux
                };
                let claim = if mux {
                    tunnel.claim()
                } else {
                    Claim::Legacy
                };
                let probe = match claim {
                    Claim::Muxed(handle) => {
                        if let Err(e) = handle.open(&remote_host, remote_port, forward, Vec::new()) {
                            log::debug!("cannot open channel for {:?}: {}", addr, e);
                        }
                        continue;
                    }
                    Claim::Claimed => true,
                    Claim::Legacy => false,
                };
                let mut forward = Framed::new(forward, BytesCodec::new());
                let mut events = LoginEvents::default();
                let result = connect_and_login(
                    &id, &password, &mut ui_receiver, interface.clone(), &mut forward,
                    key, &token, is_rdp, &mut events, &remote_host, remote_port, probe,
                ).await;
                let new_rdp = is_rdp
                    && events.finish_rdp(&mut ui_receiver, matches!(&result, Ok(Some(_))));
                if events.close {
                    break;
                }
                match result {
                    Ok(Some(outcome)) if outcome.mux => {
                        let handle = tunnel.set_muxed_with_guard(
                            outcome.stream, outcome.kcp, interface.clone(), outcome.keep_alive,
                        );
                        if !outcome.local_eof {
                            let (socket, prebuf) = take_socket(forward, outcome.prebuf);
                            if let Err(e) = handle.open(&remote_host, remote_port, socket, prebuf) {
                                log::debug!("cannot open channel for {:?}: {}", addr, e);
                            }
                        }
                    }
                    Ok(Some(outcome)) => {
                        if probe {
                            tunnel.set_legacy();
                        }
                        if !outcome.local_eof {
                            run_legacy(&mut raw, outcome, forward, addr, interface.clone());
                        }
                    }
                    other => {
                        if probe {
                            tunnel.set_failed();
                        }
                        if let Err(error) = other {
                            interface.on_establish_connection_error(error.to_string());
                        }
                    }
                }
                if new_rdp {
                    run_rdp(listen_port, &lc, &id, &interface);
                }
            }
            d = ui_receiver.recv() => match d {
                Some(Data::Close) | None => break,
                Some(Data::RejectInsecureConnection) if is_rdp => break,
                Some(Data::NewRDP) if is_rdp => run_rdp(listen_port, &lc, &id, &interface),
                _ => {}
            },
            result = raw.join_next(), if !raw.is_empty() => {
                if let Some(Err(error)) = result {
                    log::warn!("Port forward task ended: {error}");
                }
            }
        }
    }
    Ok(())
}

// One window shares a login handler. Hold its turn until this mapping's
// destination and challenge have been consumed by the login request.
async fn login_with_hash(
    interface: &impl Interface,
    password: &str,
    hash: Hash,
    remote_host: &str,
    remote_port: i32,
    mux: bool,
    trust: &mut crate::trusted_devices::client::Session,
    stream: &mut Stream,
) -> bool {
    let lc = interface.get_lch();
    let turn = lc.read().unwrap().port_forward_login_turn.clone();
    let _turn = turn.lock().await;
    {
        let mut lc = lc.write().unwrap();
        lc.port_forward = (remote_host.to_owned(), remote_port);
        lc.port_forward_multiplex = mux;
    }
    interface.handle_hash(password, hash, trust, stream).await
}

type UiLogin = (String, String, String, bool);

/// This connection's `Hash`. The window's password prompt is broadcast to
/// every mapping and can reach this one first, so a password typed while
/// the `Hash` was on its way is kept and answers it now, rather than being
/// dropped in the hope that the mapping which prompted has already stored
/// it in the shared handler.
async fn hash_arrived(
    interface: &impl Interface,
    password: &str,
    hash: Hash,
    pending_login: Option<UiLogin>,
    remote_host: &str,
    remote_port: i32,
    mux: bool,
    trust: &mut crate::trusted_devices::client::Session,
    stream: &mut Stream,
) -> bool {
    match pending_login {
        Some(login) => {
            login_from_ui(interface, &hash, login, remote_host, remote_port, mux, trust, stream).await;
            true
        }
        None => login_with_hash(interface, password, hash, remote_host, remote_port, mux, trust, stream).await,
    }
}

/// The window's password prompt is broadcast to every mapping; this one
/// answers it with its own challenge.
async fn login_from_ui(
    interface: &impl Interface,
    hash: &Hash,
    login: UiLogin,
    remote_host: &str,
    remote_port: i32,
    mux: bool,
    trust: &mut crate::trusted_devices::client::Session,
    stream: &mut Stream,
) {
    let lc = interface.get_lch();
    let turn = lc.read().unwrap().port_forward_login_turn.clone();
    let _turn = turn.lock().await;
    {
        let mut lc = lc.write().unwrap();
        lc.port_forward = (remote_host.to_owned(), remote_port);
        lc.port_forward_multiplex = mux;
        lc.set_hash(hash.clone());
    }
    let (os_username, os_password, password, remember) = login;
    interface
        .handle_login_from_ui(os_username, os_password, password, remember, trust, stream)
        .await;
}

// Only the first connection may negotiate multiplexing. If its local socket
// closes during negotiation, a shared tunnel can still serve later accepts.
async fn connect_and_login(
    id: &str,
    password: &str,
    ui_receiver: &mut mpsc::UnboundedReceiver<Data>,
    interface: impl Interface,
    forward: &mut Framed<TcpStream, BytesCodec>,
    key: &str,
    token: &str,
    is_rdp: bool,
    events: &mut LoginEvents,
    remote_host: &str,
    remote_port: i32,
    probe: bool,
) -> ResultType<Option<LoginOutcome>> {
    let conn_type = if is_rdp {
        ConnType::RDP
    } else {
        ConnType::PORT_FORWARD
    };
    let ((mut stream, direct, pk, kcp, _stream_type), (feedback, rendezvous_server)) =
        Client::start(id, key, token, conn_type, interface.clone()).await?;
    let mut trust = crate::trusted_devices::client::Session::new(
        &interface.get_lch().read().unwrap(), stream.is_secured(), pk.as_deref())?;
    interface.update_direct(Some(direct));
    if !stream.is_secured() && !crate::common::is_direct_ip_access(id) {
        if !confirm_insecure_connection_with_events(&interface, ui_receiver, |d| events.observe(d))
            .await
        {
            events.close = true;
            return Ok(None);
        }
    }
    let mut buffer = Vec::new();
    let mut local_eof = false;
    let mux;
    let mut received = false;
    let mut challenge = None;
    let mut pending_login = None;

    let keep_alive = hc_connection(feedback, rendezvous_server, token).await;

    loop {
        tokio::select! {
            res = timeout(READ_TIMEOUT, stream.next()) => match res {
                Err(_) => {
                    bail!("Timeout");
                }
                Ok(Some(Ok(bytes))) => {
                    if !received {
                        received = true;
                        interface.update_received(true);
                    }
                    let msg_in = Message::parse_from_bytes(&bytes)?;
                    match msg_in.union {
                        Some(message::Union::Hash(hash)) => {
                            challenge = Some(hash.clone());
                            if !hash_arrived(&interface, password, hash, pending_login.take(), remote_host, remote_port, probe, &mut trust, &mut stream).await {
                                return Ok(None);
                            }
                        }
                        Some(message::Union::LoginResponse(lr)) => match trust.respond(lr, &interface).await.union {
                            Some(login_response::Union::Error(err)) => {
                                if !interface.handle_login_error(&err) {
                                    return Ok(None);
                                }
                            }
                            Some(login_response::Union::PeerInfo(pi)) => {
                                mux = probe && peer_supports_mux(&pi);
                                interface.handle_peer_info(pi);
                                break;
                            }
                            _ => {}
                        }
                        Some(message::Union::TestDelay(t)) => {
                            interface.handle_test_delay(t, &mut stream).await;
                        }
                        _ => {}
                    }
                }
                Ok(Some(Err(err))) => {
                    bail!("Connection closed: {}", err);
                }
                _ => {
                    bail!("Reset by the peer");
                }
            },
            d = ui_receiver.recv() => {
                match d {
                    Some(Data::Login(login)) => match &challenge {
                        Some(hash) => login_from_ui(&interface, hash, login, remote_host, remote_port, probe, &mut trust, &mut stream).await,
                        None => pending_login = Some(login),
                    },
                    Some(Data::Message(msg)) => {
                        let msg = trust.outgoing(msg);
                        allow_err!(stream.send(&msg).await);
                    }
                    Some(Data::Close) | None => {
                        events.close = true;
                        return Ok(None);
                    }
                    Some(event) if is_rdp => {
                        events.observe(event);
                        if events.close {
                            return Ok(None);
                        }
                    }
                    _ => {}
                }
            },
            // Stop pulling once the pre-read buffer is a window deep; the
            // rest waits in the kernel until the channel opens. A local EOF
            // no longer aborts the login: the tunnel may still be wanted.
            res = forward.next(), if !local_eof && buffer.len() < CHANNEL_WINDOW as usize => {
                if let Some(Ok(bytes)) = res {
                    buffer.extend(bytes);
                } else {
                    if !probe {
                        return Ok(None);
                    }
                    local_eof = true;
                }
            },
        }
    }
    Ok(Some(LoginOutcome {
        stream,
        keep_alive,
        kcp,
        mux,
        prebuf: buffer,
        local_eof,
    }))
}

fn run_legacy(
    tasks: &mut JoinSet<()>,
    outcome: LoginOutcome,
    forward: Framed<TcpStream, BytesCodec>,
    addr: std::net::SocketAddr,
    interface: impl Interface,
) {
    let stream = outcome.stream;
    let prebuf = outcome.prebuf;
    let retainer = (outcome.keep_alive, outcome.kcp);
    tasks.spawn(async move {
        let _retainer = retainer;

        if let Err(err) = run_forward(forward, stream, prebuf).await {
            interface.msgbox("error", "Error", &err.to_string(), "");
        }
        log::info!("connection from {:?} closed", addr);
    });
}

struct LoginOutcome {
    stream: Stream,
    keep_alive: Option<mpsc::UnboundedSender<()>>,
    // Drives a KCP stream's UDP I/O; dropping it kills the stream.
    kcp: Option<crate::kcp_stream::KcpStream>,
    mux: bool,
    prebuf: Vec<u8>,
    local_eof: bool,
}

fn peer_supports_mux(pi: &PeerInfo) -> bool {
    pi.features.as_ref().map(|f| f.port_forward_mux).unwrap_or(false)
}

/// `into_inner()` would drop bytes the codec pulled but never yielded.
fn take_socket(forward: Framed<TcpStream, BytesCodec>, mut prebuf: Vec<u8>) -> (TcpStream, Vec<u8>) {
    let parts = forward.into_parts();
    prebuf.extend_from_slice(&parts.read_buf);
    (parts.io, prebuf)
}

/// The controlling side's `enable-port-forward-mux`: on unless set to `N`.
pub fn mux_enabled() -> bool {
    use hbb_common::config::{option2bool, LocalConfig};
    use base::config::keys;
    option2bool(
        keys::OPTION_ENABLE_PORT_FORWARD_MUX,
        &LocalConfig::get_option(keys::OPTION_ENABLE_PORT_FORWARD_MUX),
    )
}

/// The port-forward window's last step, called right before its io_loop
/// returns (`ui_session_interface.rs`).
///
/// Why wait 100ms: that io_loop runs on a current_thread runtime that is
/// dropped the moment it returns, and every task still on it (the mappings,
/// their tunnels) is dropped with it, never polled again. A KCP tunnel tells
/// its peer it is closing from its own task,
/// `port_forward_mux::send_kcp_close_reason`: a send bounded by 30ms, then a
/// 30ms flush, because KCP only queues the message and its FIN dies with the
/// KCP handle. Without this wait that never runs, and the peer holds the
/// connection until its own timeout. 100ms is those 60ms plus room for the
/// listeners to act on the Close; it is a bound, not a measurement, and
/// missing it is no worse than not waiting. Which mappings ran over KCP is
/// not known there, so every port-forward window waits; waiting on the tasks
/// themselves instead would mean keeping all their handles.
pub async fn wait_for_tunnel_close_reasons() {
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
}

async fn run_forward(
    forward: Framed<TcpStream, BytesCodec>,
    mut stream: Stream,
    prebuf: Vec<u8>,
) -> ResultType<()> {
    log::info!("new port forwarding connection started");
    let (socket, prebuf) = take_socket(forward, prebuf);
    crate::port_forward_mux::forward_raw(socket, &mut stream, prebuf, 30_000, || {}).await
}

#[cfg(test)]
mod login_tests {
    use super::*;
    use async_trait::async_trait;
    use hbb_common::{
        tcp::FramedStream,
        tokio::time::{sleep, Duration},
    };
    use sha2::{Digest, Sha256};

    /// A window's interface over its shared handler. `handle_hash` can pause
    /// before building the login, where the real one looks passwords up.
    #[derive(Clone)]
    struct Ui {
        lc: Arc<RwLock<LoginConfigHandler>>,
        pause: Duration,
    }

    #[async_trait]
    impl Interface for Ui {
        fn send(&self, _data: Data) {}
        fn msgbox(&self, _msgtype: &str, _title: &str, _text: &str, _link: &str) {}
        fn handle_login_error(&self, _err: &str) -> bool {
            false
        }
        fn handle_peer_info(&self, _pi: PeerInfo) {}
        fn set_multiple_windows_session(&self, _sessions: Vec<WindowsSession>) {}
        async fn handle_hash(&self, pass: &str, hash: Hash, trust: &mut crate::trusted_devices::client::Session, peer: &mut Stream) -> bool {
            sleep(self.pause).await;
            crate::client::handle_hash(self.lc.clone(), pass, hash, self, trust, peer).await
        }
        async fn handle_login_from_ui(
            &self,
            os_username: String,
            os_password: String,
            password: String,
            remember: bool,
            trust: &mut crate::trusted_devices::client::Session,
            peer: &mut Stream,
        ) {
            crate::client::handle_login_from_ui(
                self.lc.clone(),
                os_username,
                os_password,
                password,
                remember,
                trust,
                peer,
            )
            .await.unwrap();
        }
        async fn handle_test_delay(&self, _t: TestDelay, _peer: &mut Stream) {}
        fn get_lch(&self) -> Arc<RwLock<LoginConfigHandler>> {
            self.lc.clone()
        }
    }

    fn window() -> Ui {
        let mut lc = LoginConfigHandler::default();
        lc.conn_type = ConnType::PORT_FORWARD;
        Ui {
            lc: Arc::new(RwLock::new(lc)),
            pause: Duration::ZERO,
        }
    }

    #[tokio::test]
    async fn rdp_clicks_during_confirmation_and_login_resume_once_after_success() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut events = LoginEvents::default();
        assert!(tx.send(Data::NewRDP).is_ok());
        assert!(tx.send(Data::ContinueInsecureConnection).is_ok());
        assert!(confirm_insecure_connection_with_events(&window(), &mut rx, |d| events.observe(d)).await);
        assert!(events.new_rdp);
        events.observe(Data::NewRDP);
        assert!(tx.send(Data::NewRDP).is_ok());
        assert!(events.finish_rdp(&mut rx, true));
        assert!(!events.finish_rdp(&mut rx, true));
    }

    #[test]
    fn rdp_clicks_do_not_survive_failed_login_close_or_rejection() {
        for stop in [Data::Close, Data::RejectInsecureConnection] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut events = LoginEvents::default();
            events.observe(Data::NewRDP);
            assert!(tx.send(stop).is_ok());
            assert!(!events.finish_rdp(&mut rx, true));
            assert!(events.close);
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut events = LoginEvents::default();
        assert!(tx.send(Data::NewRDP).is_ok());
        assert!(!events.finish_rdp(&mut rx, false));
        assert!(!events.finish_rdp(&mut rx, true));
        events.observe(Data::NewRDP);
        drop(tx);
        assert!(!events.finish_rdp(&mut rx, true));
        assert!(events.close);
    }

    /// (our end, the peer's end) of one connection.
    async fn loopback() -> (Stream, Stream) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, _) = l.accept().await.unwrap();
        (
            Stream::Tcp(FramedStream::from(client, addr)),
            Stream::Tcp(FramedStream::from(server, addr)),
        )
    }

    #[tokio::test]
    async fn removing_a_legacy_mapping_releases_its_idle_sockets() {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut local = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (forward, addr) = listener.accept().await.unwrap();
        let (stream, mut peer) = loopback().await;
        peer.set_raw();
        let mut tasks = JoinSet::new();
        run_legacy(
            &mut tasks,
            LoginOutcome {
                stream,
                keep_alive: None,
                kcp: None,
                prebuf: b"start".to_vec(),
                local_eof: false,
                mux: false,
            },
            Framed::new(forward, BytesCodec::new()),
            addr,
            window(),
        );
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut start = Vec::new();
            while start.len() < 5 {
                start.extend_from_slice(&peer.next().await.unwrap().unwrap());
            }
            assert_eq!(start.as_slice(), b"start");
            drop(tasks);
            assert_eq!(local.read(&mut [0]).await.unwrap(), 0);
            assert!(peer.next().await.is_none());
        })
        .await
        .expect("removed mapping left a socket open");
    }

    #[tokio::test]
    async fn raw_pipe_keeps_upload_live_during_a_blocked_download_and_drains_the_tail() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        tokio::time::timeout(Duration::from_secs(5), async {
            let (mut stream, mut peer) = loopback().await;
            peer.set_raw();
            let (mut local, forward) = tokio::io::duplex(32);
            let relay = tokio::spawn(async move {
                crate::port_forward_mux::forward_raw(
                    forward,
                    &mut stream,
                    b"pre".to_vec(),
                    3_000,
                    || {},
                )
                .await
            });

            let payload = vec![0x5a; 64 * 1024 + 7];
            peer.send_bytes(payload.clone().into()).await.unwrap();
            let mut first = [0; 1];
            local.read_exact(&mut first).await.unwrap();
            // The 32-byte local pipe cannot drain until the upload completes.
            local.write_all(b"live").await.unwrap();
            let mut uploaded = Vec::new();
            while uploaded.len() < 7 {
                uploaded.extend_from_slice(&peer.next().await.unwrap().unwrap());
            }
            assert_eq!(uploaded.as_slice(), b"prelive");
            drop(peer);
            let mut received = first.to_vec();
            local.read_to_end(&mut received).await.unwrap();
            relay.await.unwrap().unwrap();
            assert_eq!(received, payload);
        })
        .await
        .expect("raw transfer stalled");
    }

    async fn login_at(peer: &mut Stream) -> LoginRequest {
        let bytes = peer.next().await.unwrap().unwrap();
        Message::parse_from_bytes(&bytes)
            .unwrap()
            .login_request()
            .clone()
    }

    fn target(lr: &LoginRequest) -> (String, i32) {
        (lr.port_forward().host.clone(), lr.port_forward().port)
    }

    fn hash(challenge: &str) -> Hash {
        Hash {
            salt: "salt".to_owned(),
            challenge: challenge.to_owned(),
            ..Default::default()
        }
    }

    /// What the peer expects for password `pw` under `hash(challenge)`.
    fn digest(challenge: &str) -> Vec<u8> {
        let mut h = Sha256::new();
        h.update("pw");
        h.update("salt");
        let salted = h.finalize();
        let mut h2 = Sha256::new();
        h2.update(&salted[..]);
        h2.update(challenge);
        h2.finalize()[..].to_vec()
    }

    #[test]
    fn mappings_logging_in_at_once_each_carry_their_own_target() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut ui = window();
            ui.pause = Duration::from_millis(50);
            let (mut a, mut a_peer) = loopback().await;
            let (mut b, mut b_peer) = loopback().await;
            let (mut a_trust, mut b_trust) = Default::default();
            tokio::join!(
                login_with_hash(&ui, "pw", hash("a"), "a", 1, false, &mut a_trust, &mut a),
                login_with_hash(&ui, "pw", hash("b"), "b", 2, false, &mut b_trust, &mut b),
            );
            assert_eq!(target(&login_at(&mut a_peer).await), ("a".to_owned(), 1));
            assert_eq!(target(&login_at(&mut b_peer).await), ("b".to_owned(), 2));
        });
    }

    #[test]
    fn a_mapping_answers_the_prompt_with_its_own_challenge() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let ui = window();
            let (mut a, mut a_peer) = loopback().await;
            let (mut b, mut b_peer) = loopback().await;
            // A's hash arrived last, so it is the one the handler holds.
            assert!(login_with_hash(&ui, "pw", hash("a"), "a", 1, false, &mut Default::default(), &mut a).await);
            login_at(&mut a_peer).await;
            let typed = (String::new(), String::new(), "pw".to_owned(), false);
            login_from_ui(&ui, &hash("b"), typed, "b", 2, false, &mut Default::default(), &mut b).await;
            let lr = login_at(&mut b_peer).await;
            assert_eq!(lr.password, digest("b"));
            assert_eq!(target(&lr), ("b".to_owned(), 2));
        });
    }

    #[test]
    fn a_probing_login_asks_for_the_tunnel() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let ui = window();
            let (mut a, mut a_peer) = loopback().await;
            assert!(login_with_hash(&ui, "pw", hash("a"), "a", 1, true, &mut Default::default(), &mut a).await);
            assert!(login_at(&mut a_peer).await.port_forward().multiplex);
        });
    }
}
