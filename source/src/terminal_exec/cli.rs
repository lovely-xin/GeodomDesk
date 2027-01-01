use super::{auth, input, output, session, validate, MAX_OUTPUT, MAX_SCRIPT};
use crate::{
    client::{self, Client, Data, Interface, LoginConfigHandler},
    kcp_stream::KcpStream,
    trusted_devices::client::Session,
};
use base::message_proto::{
    login_response, message, misc, terminal_response, Auth2FA, ExecShell, Hash, Message, PeerInfo,
    TerminalAction, TerminalExecRequest, TerminalExecResult, TerminalResponse, TestDelay,
    WindowsSession,
};
use hbb_common::{
    anyhow::{anyhow, Context},
    bail,
    protobuf::Message as _,
    rendezvous_proto::ConnType,
    tokio, ResultType, Stream,
};
use std::{
    io::{IsTerminal, Write},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

pub(super) const USAGE: &str =
    "Usage: geodomdesk-cli exec --id ID --shell bash|powershell|pwsh --script PATH|-
       geodomdesk-cli exec --id ID --shell bash|powershell|pwsh --command TEXT
       geodomdesk-cli session --id ID [--shell SHELL] [authentication options]
       geodomdesk-cli probe --id ID [authentication options]
  device list --recent [--online] [--query TEXT] [--limit N] [--json] [--pretty]
                          List recent devices for a saved sign-in. --online checks presence
                          Use --query=TEXT for IDs beginning with --. Also accepts --limit=N.
  doctor --id ID [--remote-host HOST --remote-port PORT] [--json] [--pretty]
                          Check terminal or TCP forwarding without sending a user command
  session                 Read JSON Lines from stdin and reuse one authenticated connection
                          {\"shell\":\"bash\",\"script\":\"pwd\",\"timeout\":120}
                          Use a unique id per request. Match each result by id.
                          Results: JSON Lines; stdout/stderr are Base64 encoded
  tunnel open --id ID --remote-port PORT [--remote-host HOST] [--local-port PORT]
                          Own a loopback TCP mapping (default: free local port; use --relay to force relay)
                          Keep stdin open; JSON controls status/close; EOF closes the mapping
                          Verify application TLS/SSH separately, especially on raw forwarding
  tunnel run --id ID --remote-port PORT [--remote-host HOST] -- PROGRAM [ARG ...]
                          Run a local program with a managed TCP mapping; use {port} or {address}
  tunnel list [--id ID]    List only live CLI-owned tunnels; includes owner and real status
  tunnel close --tunnel-id UUID [--id ID]
                          Close that CLI-owned mapping and all of its connections
  --transport MODE        auto (default): Bash uses SSH over managed TCP
                          PowerShell without SSH settings and sessions without a
                          default shell use the GeodomDesk terminal
                          ssh: require SSH; terminal: require the authorized terminal
                          No automatic switch on failure. Diagnose with doctor first.
  --ssh-user USER         Target SSH login (default: authenticated peer username)
  --ssh-host HOST         Target SSH host inside peer relay (default 127.0.0.1)
  --ssh-port PORT         Target SSH service port (default 22)
  --ssh-identity PATH     Use a private key for SSH authentication
  --ask-ssh-password      Prompt without echo; automation: GEODOMDESK_SSH_PASSWORD
  --ssh-known-hosts PATH  Dedicated host-key file (default: client configuration)
  --ssh-strict-host-key   Require a previously trusted host key; otherwise trust first key
                          A failed host-key check ends the connection
  --timeout SECONDS       Command timeout (1-300, default 15)
  --connect-timeout SEC    Connection and device authentication timeout (1-300, default 60)
  --json                  Machine-readable exec results, including failures
                          Use --option=VALUE for names or paths starting with -- or equal to -h
                          Example: --script=--check.ps1
  --pretty                Pretty-print JSON output for probe, tunnel list, or exec --json
  --expect-platform NAME  Refuse to execute if the authenticated target platform differs
  --expect-hostname NAME  Refuse to execute if the authenticated target hostname differs
  --continue-on-error     Session only: keep queued commands after a completed command fails
                          Default: cancel unsent queued commands on failure; never replay
  --command TEXT          Execute an inline script instead of --script
  session controls        {\"op\":\"status|reconnect|cancel|close|exit\",\"id\":\"request-id\"}
                          Commands may set \"connection\":\"fresh\" to replace the transport
                          exec processes always create independent fresh connections
  probe                   Authenticate and report capabilities; no user script is run
  --id ID                 Use --id=VALUE if the ID starts with --. Omit --id to list all tunnels.
  --relay                 Use a relay instead of trying a direct connection
  --account-user USER     Connection commands only. Request sign-out on exit
  --admin-user USER       Windows administrator terminal (also before console sign-in)
                          Requires device and Windows credentials. Defaults exec to powershell.
  --prelogin-user USER    PowerShell exec: use this admin only if Windows has no console user
                          Local name or DOMAIN\\user. Without this option, interactive exec
                          asks for consent and credentials before changing privileges.
  --ask-device-password   Prompt for a device access password if absent from the environment
  --non-interactive       Read credentials from the environment or saved session, never prompt

Environment: GEODOMDESK_ACCOUNT_PASSWORD, GEODOMDESK_DEVICE_PASSWORD,
             GEODOMDESK_ADMIN_PASSWORD, GEODOMDESK_DEVICE_CODE, GEODOMDESK_SSH_PASSWORD

Examples:
  geodomdesk-cli doctor --id DEVICE_ID --remote-port 22 --expect-hostname HOST
  geodomdesk-cli exec --id DEVICE_ID --transport ssh --shell bash --command 'uname -a'
  geodomdesk-cli tunnel open --id DEVICE_ID --remote-port 22 --local-port 0";

pub(super) enum Backend {
    Terminal(Stream),
    Ssh(super::ssh::Session),
    Detached,
}
pub(super) struct Connection {
    pub(super) id: String,
    pub(super) backend: Backend,
    pub(super) peer: PeerInfo,
    direct: bool,
    transport: &'static str,
    _keep_alive: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    // The framed stream alone does not retain KCP's UDP pump.
    _kcp: Option<crate::kcp_stream::KcpStream>,
    pub(super) setup_errors: Vec<super::stage::SetupError>,
    pub(super) required_approval: bool,
    pub(super) connect_elapsed: Duration,
}
impl Drop for Connection {
    fn drop(&mut self) {
        if let Backend::Terminal(stream) = &self.backend {
            stream.close_webrtc();
        }
    }
}

impl Connection {
    #[cfg(test)]
    pub(super) fn test_kcp(pump: KcpStream, stream: Stream) -> Self {
        Connection {
            id: "test".into(),
            backend: Backend::Terminal(stream),
            peer: PeerInfo::default(),
            direct: true,
            transport: "UDP",
            _keep_alive: None,
            _kcp: Some(pump),
            setup_errors: Vec::new(),
            required_approval: false,
            connect_elapsed: Duration::ZERO,
        }
    }

    pub(super) fn from_ssh(session:super::ssh::Session,elapsed:Duration)->Self {
        let direct = session.tunnel.direct();
        let transport = session.tunnel.transport();
        Self{id:uuid::Uuid::new_v4().to_string(),peer:session.tunnel.peer.clone(),
            setup_errors:session.tunnel.setup_errors.clone(), required_approval:false,
            backend:Backend::Ssh(session),direct,transport,_keep_alive:None,_kcp:None,
            connect_elapsed:elapsed}
    }
    pub(super) fn direct(&self) -> bool {
        self.direct
    }
    pub(super) fn transport(&self) -> &'static str {
        self.transport
    }
    pub(super) fn into_forward_parts(
        mut self,
    ) -> ResultType<(
        Stream,
        Option<tokio::sync::mpsc::UnboundedSender<()>>,
        Option<crate::kcp_stream::KcpStream>,
        PeerInfo,
        bool,
        &'static str,
    )> {
        let stream = match std::mem::replace(&mut self.backend, Backend::Detached) {
            Backend::Terminal(stream) => stream,
            _ => bail!("Port forwarding requires a raw or multiplexed terminal stream"),
        };
        Ok((
            stream,
            self._keep_alive.take(),
            self._kcp.take(),
            std::mem::take(&mut self.peer),
            self.direct,
            self.transport,
        ))
    }
    pub(super) fn encrypted(&self)->bool {match &self.backend {Backend::Terminal(stream)=>stream.is_secured(),Backend::Ssh(_)=>true,Backend::Detached=>false}}
    pub(super) fn terminal_stream(&mut self)->ResultType<&mut Stream> {
        match &mut self.backend {Backend::Terminal(stream)=>Ok(stream),_=>bail!("This connection has no terminal stream")}
    }
    // Terminal messages are framed. Never send a close frame into a raw TCP forward.
    pub(super) async fn finish_terminal(&mut self) {
        match &mut self.backend {
            Backend::Terminal(stream) if self._kcp.is_some() => {
                KcpStream::send_close_reason(stream).await;
            }
            Backend::Ssh(session) => {
                if let Err(error) = session.tunnel.shutdown().await {
                    super::output::notice(format_args!("SSH tunnel shutdown unconfirmed: {error:#}"));
                }
            }
            _ => {}
        }
    }
    pub(super) async fn receive_idle(&mut self)->ResultType<Message> {
        match &mut self.backend {
            Backend::Terminal(stream)=>receive(stream).await,
            Backend::Ssh(session)=>{session.idle().await?;bail!("SSH channel closed")},
            Backend::Detached => bail!("Connection detached"),
        }
    }
    pub(super) fn command_error(
        &self,
        mut error: hbb_common::anyhow::Error,
    ) -> hbb_common::anyhow::Error {
        if error.downcast_ref::<super::stage::SetupHistory>().is_none()
            && !self.setup_errors.is_empty()
        {
            error = error.context(super::stage::SetupHistory(self.setup_errors.clone()));
        }
        if super::stage::describe(&error).1 != "connect"
            && error.downcast_ref::<super::stage::ConnectionId>().is_none()
        {
            error = error.context(super::stage::ConnectionId(self.id.clone()));
        }
        error
    }
}

pub(super) fn parse_device_id(raw: &str) -> ResultType<(String, String, bool)> {
    fn strip_relay(value: &str) -> (&str, bool) {
        let value = value.trim();
        match value.strip_suffix("/r").or_else(|| value.strip_suffix(r"\r")) {
            Some(prefix) => (prefix.trim_end(), true),
            None => (value, false),
        }
    }

    let (target, server) = match raw.split_once('@') {
        Some((id, server)) => (id, Some(server)),
        None => (raw, None),
    };
    let (peer, relay) = strip_relay(target);
    if peer.is_empty() || matches!(peer, "/r" | r"\r") {
        bail!("Missing --id");
    }
    let peer = if peer.chars().all(|c| c.is_ascii_digit() || c.is_whitespace()) {
        peer.chars().filter(|c| !c.is_whitespace()).collect::<String>()
    } else {
        peer.to_owned()
    };

    let Some(server) = server else {
        return Ok((peer.clone(), peer, relay));
    };
    // A query belongs to the connection address, never the local device key.
    let (server, server_relay) = if server.contains('?') {
        (server.trim(), false)
    } else {
        strip_relay(server)
    };
    let host = server.split('?').next().unwrap_or_default();
    if host.trim().is_empty() {
        bail!("Missing server in --id");
    }
    Ok((
        format!("{peer}@{server}"),
        format!("{peer}@{host}"),
        relay || server_relay,
    ))
}

#[derive(Clone)]
pub(super) struct WindowsAdmin {
    credentials: auth::Credentials,
    prelogin: Option<PreloginRequired>,
}

// Only a terminal login response on the original encrypted connection can
// authorize offering the user a second, explicit Windows authentication.
#[derive(Clone, Debug)]
struct PreloginRequired {
    peer_key: Vec<u8>,
    account: [u8; 32],
    needs_device_password: bool,
}

impl std::fmt::Display for PreloginRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("No active Windows console user")
    }
}

impl PreloginRequired {
    fn authorize(
        &self,
        options: &mut ConnectOptions,
        username: Option<String>,
        interactive: bool,
    ) -> ResultType<Option<WindowsAdmin>> {
        let credentials = match username {
            Some(name) => auth::admin_credentials(name, !interactive)?,
            None if interactive => match auth::prompt_prelogin_admin(&options.id)? {
                Some(credentials) => credentials,
                None => return Ok(None),
            },
            None => return Ok(None),
        };
        if self.needs_device_password {
            options.device_password = auth::device_password(true, !interactive)?;
            if options.device_password.is_empty() {
                bail!("Windows administrator terminal requires a device access password");
            }
        }
        Ok(Some(WindowsAdmin { credentials, prelogin: Some(self.clone()) }))
    }

    fn verify(&self, token: &str, peer_key: Option<&[u8]>) -> ResultType<()> {
        if auth::account_digest(token) != self.account
            || peer_key != Some(self.peer_key.as_slice())
        {
            return Err(super::stage::wrap(
                anyhow!("Account or device identity changed before Windows sign-in"),
                "security",
                "not_started",
            ));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct ConnectOptions {
    pub(super) connect_id: String,
    pub(super) id: String,
    pub(super) relay: bool,
    pub(super) token_override: Option<String>,
    pub(super) device_password: String,
    pub(super) admin: Option<WindowsAdmin>,
    pub(super) timeout: u32,
    pub(super) expected_platform: Option<String>,
    pub(super) expected_hostname: Option<String>,
    pub(super) ssh: Option<super::ssh::Options>,
}
impl ConnectOptions {
    pub(super) fn current_token(&self) -> ResultType<String> {
        if let Some(token) = &self.token_override {
            return Ok(token.clone());
        }
        auth::active_account().map(|(_, token)| token)
    }
    pub(super) fn credential_bound(&self) -> bool {
        self.admin.is_some() || !self.device_password.is_empty() || std::env::var_os("GEODOMDESK_DEVICE_CODE").is_some()
    }
    async fn dial_token(&self) -> ResultType<(String, Duration)> {
        let started = Instant::now();
        let token = self.current_token().map_err(auth::account_error)?;
        let budget = Duration::from_secs(self.timeout.into());
        #[cfg(feature = "embedded-ssh")]
        tokio::time::timeout(budget, auth::verify_ssh_account(&token))
            .await
            .map_err(|error| auth::account_error(error.into()))??;
        Ok((token, budget.saturating_sub(started.elapsed())))
    }
    fn verify_target(&self, connection: &Connection) -> ResultType<()> {
        for (expected, actual, label) in [
            (
                &self.expected_platform,
                &connection.peer.platform,
                "platform",
            ),
            (
                &self.expected_hostname,
                &connection.peer.hostname,
                "hostname",
            ),
        ] {
            if let Some(expected) = expected {
                if !expected.eq_ignore_ascii_case(actual) {
                    return Err(connection.command_error(super::stage::wrap(
                        anyhow!("Target {label} mismatch: expected {expected}, received {actual}"),
                        "target",
                        "not_started",
                    )));
                }
            }
        }
        Ok(())
    }
    pub(super) async fn open_forward(&self, host: &str, port: u16, allow_mux: bool) -> ResultType<Connection> {
        let started = Instant::now();
        let (token, budget) = self.dial_token().await?;
        let (mut connection, history) = super::stage::connect_with_recovery(
            budget,
            self.credential_bound(),
            |progress| {
                connect_for(
                    progress,
                    self.connect_id.clone(),
                    self.relay,
                    token.clone(),
                    self.device_password.clone(),
                    None,
                    Some((host, port, allow_mux)),
                    true,
                )
            },
        )
        .await?;
        connection.connect_elapsed = started.elapsed();
        connection.setup_errors = history;
        self.verify_target(&connection)?;
        Ok(connection)
    }
    pub(super) async fn open(&self) -> ResultType<Connection> {
        self.open_with_keep_alive(true).await
    }
    pub(super) async fn open_with_keep_alive(&self, keep_alive: bool) -> ResultType<Connection> {
        let budget = Duration::from_secs(self.timeout.into());
        if let Some(ssh) = &self.ssh {
            return tokio::time::timeout(budget, super::ssh::open(self, ssh))
                .await
                .context("SSH setup timed out before script dispatch")
                .and_then(|v| v)
                .map_err(|error| {
                    if error.is::<super::stage::Stage>() {
                        error
                    } else {
                        super::stage::wrap(error, "ssh", "not_started")
                    }
                });
        }
        let started = Instant::now();
        let (token, budget) = self.dial_token().await?;
        let (mut connection, history) = super::stage::connect_with_recovery(
            budget,
            self.credential_bound(),
            |progress| {
                connect_for(
                    progress,
                    self.connect_id.clone(),
                    self.relay,
                    token.clone(),
                    self.device_password.clone(),
                    self.admin.clone(),
                    None,
                    keep_alive,
                )
            },
        )
        .await?;
        connection.connect_elapsed = started.elapsed();
        connection.setup_errors = history;
        self.verify_target(&connection)?;
        Ok(connection)
    }
}

pub(super) fn connection_info(
    connection: &Connection,
    timeout: u32,
    connecting: Duration,
    setup: Duration,
) -> serde_json::Value {
    let mut info = serde_json::json!({
        "event":"ready","connection_id":connection.id,"session_protocol":2,
        "cli_version":crate::VERSION,"cli_build":crate::geodomdesk_update::BUILD_NUMBER,
        "platform":connection.peer.platform,"hostname":connection.peer.hostname,"version":connection.peer.version,
        "direct":connection.direct,"transport":connection.transport,"encrypted":connection.encrypted(),
        "connect_ms":connecting.as_millis(),"setup_ms":setup.as_millis(),
        "terminal":connection.peer.features.terminal,"terminal_exec":connection.peer.features.terminal_exec,
        "protocol":if connection.peer.features.terminal_exec {"exec"} else if connection.peer.features.terminal {"legacy"} else {"none"},
        "max_script_bytes":MAX_SCRIPT,"max_output_bytes":MAX_OUTPUT,"default_timeout":timeout,
        "session_controls":["status","reconnect","cancel","close","exit"],"connection_policy":["reuse","fresh"]
    });
    if let Backend::Ssh(session)=&connection.backend {
        info["protocol"]=serde_json::json!("ssh");
        info["command_transport"]=serde_json::json!("ssh-relay");
        info["ssh_route"] = serde_json::json!(if connection.direct { "direct" } else { "relay" });
        #[cfg(not(feature = "embedded-ssh"))]
        { info["ssh_destination"] = serde_json::json!(session.destination); }
        #[cfg(feature = "embedded-ssh")]
        { info["ssh_destination"] = session.destination(); }
        info["tunnel"]=session.tunnel.snapshot();
    } else {info["command_transport"]=serde_json::json!("terminal");}
    if !connection.setup_errors.is_empty() {
        info["setup_errors"] = serde_json::json!(connection.setup_errors);
    }
    info
}

#[derive(Clone)]
struct TerminalClient {
    lch: Arc<RwLock<LoginConfigHandler>>,
    progress: Arc<super::stage::LoginProgress>,
}

impl TerminalClient {
    fn new(login: LoginConfigHandler, progress: Arc<super::stage::LoginProgress>) -> Self {
        Self {
            lch: Arc::new(RwLock::new(login)),
            progress,
        }
    }
}

#[async_trait::async_trait]
impl Interface for TerminalClient {
    fn send(&self, _: Data) {}
    fn msgbox(&self, kind: &str, title: &str, text: &str, _: &str) {
        if kind == "input-password" {
            self.progress.request_approval();
        } else if kind == "error" {
            super::output::notice(format_args!("{title}: {text}"));
        }
    }
    fn handle_login_error(&self, _: &str) -> bool {
        false
    }
    fn handle_peer_info(&self, _: PeerInfo) {}
    fn set_multiple_windows_session(&self, _: Vec<WindowsSession>) {}
    fn get_lch(&self) -> Arc<RwLock<LoginConfigHandler>> {
        self.lch.clone()
    }
    async fn handle_hash(
        &self,
        password: &str,
        hash: Hash,
        trust: &mut Session,
        stream: &mut Stream,
    ) -> bool {
        client::handle_hash(self.get_lch(), password, hash, self, trust, stream).await
    }
    async fn handle_login_from_ui(
        &self,
        _: String,
        _: String,
        _: String,
        _: bool,
        _: &mut Session,
        _: &mut Stream,
    ) {
    }
    async fn handle_test_delay(&self, delay: TestDelay, stream: &mut Stream) {
        client::handle_test_delay(delay, stream).await;
    }
}

pub(super) async fn receive(stream: &mut Stream) -> ResultType<Message> {
    loop {
        let frame = stream
            .next()
            .await
            .context(super::stage::PeerDisconnected)??;
        if frame.is_empty() {
            continue;
        }
        let message = Message::parse_from_bytes(&frame)?;
        if let Some(message::Union::Misc(misc)) = &message.union {
            if let Some(misc::Union::CloseReason(reason)) = &misc.union {
                return Err(super::stage::PeerClosed(reason.clone()).into());
            }
        }
        return Ok(message);
    }
}

#[derive(Debug)]
pub(super) struct ForwardUnavailable(String);

impl std::fmt::Display for ForwardUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}
impl std::error::Error for ForwardUnavailable {}

fn forward_unavailable(error: &str, host: &str, port: u16) -> bool {
    let address = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    error == format!("Failed to access remote {address}, please make sure if it is open")
        || error == format!("Failed to access remote {address}. Please make sure it is reachable/open.")
}

fn connection_error(error: hbb_common::anyhow::Error) -> hbb_common::anyhow::Error {
    if crate::geodomdesk_auth::requires_login(&error.to_string()) {
        auth::account_error(error)
    } else {
        super::stage::wrap(error, "connect", "not_started")
    }
}

async fn connect_for(
    progress: Arc<super::stage::LoginProgress>,
    id: String,
    relay: bool,
    token: String,
    device_password: String,
    admin: Option<WindowsAdmin>,
    forward: Option<(&str, u16, bool)>,
    keep_alive: bool,
) -> ResultType<Connection> {
    let conn_type = if forward.is_some() {
        ConnType::PORT_FORWARD
    } else {
        ConnType::TERMINAL
    };
    let mut login = LoginConfigHandler::default();
    login.cli_identity = auth::separate_identity(&token).await;
    login.initialize(id, conn_type, None, relay, None, None, None, "");
    if let Some((host, port, allow_mux)) = forward {
        login.port_forward = (host.to_owned(), i32::from(port));
        login.port_forward_multiplex = allow_mux;
    }
    login.terminal_one_shot = true;
    login.is_terminal_admin = admin.is_some();
    let interface = TerminalClient::new(login, progress.clone());
    let id = interface.get_id();
    let key = crate::get_key(true).await;
    let ((stream, direct, pk, kcp, transport), (feedback, rendezvous)) =
        Client::start(&id, &key, &token, conn_type, interface.clone())
            .await
            .map_err(connection_error)?;
    if !stream.is_secured() {
        return Err(super::stage::wrap(anyhow!("Remote command execution requires an encrypted peer connection"), "security", "not_started"));
    }
    interface.update_direct(Some(direct));
    let keep_alive = if keep_alive {
        client::hc_connection(feedback, rendezvous, &token).await
    } else {
        None
    };
    let (mut stream, peer) = authenticate_stream(
        interface, stream, pk, &token, &device_password, admin, forward, kcp.is_some(),
    ).await?;
    stream.set_max_packet_length(1024 * 1024);
    Ok(Connection {
        id: uuid::Uuid::new_v4().to_string(),
        backend: Backend::Terminal(stream),
        peer,
        direct,
        transport,
        _keep_alive: keep_alive,
        _kcp: kcp,
        setup_errors: Vec::new(),
        required_approval: progress.awaiting_approval(),
        connect_elapsed: Duration::ZERO,
    })
}

async fn authenticate_stream(
    interface: TerminalClient,
    mut stream: Stream,
    pk: Option<Vec<u8>>,
    token: &str,
    device_password: &str,
    mut admin: Option<WindowsAdmin>,
    forward: Option<(&str, u16, bool)>,
    kcp: bool,
) -> ResultType<(Stream, PeerInfo)> {
    let is_admin = admin.is_some();
    if let Some(binding) = admin.as_ref().and_then(|a| a.prelogin.as_ref()) {
        binding.verify(token, pk.as_deref())?;
    }
    let mut trust = {
        let login = interface
            .lch
            .read()
            .map_err(|_| anyhow!("Login state unavailable"))?;
        Session::new(&login, true, pk.as_deref())?
    };
    let mut sent_device_code = false;
    loop {
        // Reserve only the final KCP flush window, within the original login budget.
        // A port forward can already be in raw mode when its approval crosses our timeout.
        let msg = if kcp && forward.is_none() && interface.progress.awaiting_approval() {
            let until = interface.progress.deadline - KcpStream::CLOSE_BUDGET;
            let next = tokio::time::timeout_at(until, receive(&mut stream)).await;
            if next.is_err() {
                KcpStream::send_close_reason(&mut stream).await;
            }
            next.context(interface.progress.timeout_message())?
        } else {
            receive(&mut stream).await
        };
        let msg = msg.map_err(|err| {
            let phase = if interface.progress.started() { "authentication" } else { "connect" };
            super::stage::wrap(err, phase, "not_started")
        })?;
        match msg.union {
            Some(message::Union::Hash(hash)) => {
                interface.progress.begin();
                if !interface
                    .handle_hash(device_password, hash, &mut trust, &mut stream)
                    .await
                {
                    return Err(super::stage::wrap(anyhow!("Device authentication could not be started"), "authentication", "not_started"));
                }
                if is_admin {
                    let login = admin.take().context("Administrator login was rejected")?;
                    auth::send_admin_login(&interface, login.credentials, &mut trust, &mut stream)
                        .await
                        .map_err(|err| super::stage::wrap(err, "authentication", "not_started"))?;
                }
            }
            Some(message::Union::LoginResponse(response)) => {
                match trust.respond(response, &interface).await.union {
                    Some(login_response::Union::PeerInfo(info)) => {
                        if is_admin && (admin.is_some() || info.platform != "Windows") {
                            return Err(super::stage::wrap(
                                anyhow!("Administrator terminal login requires a Windows target"),
                                "capability",
                                "not_started",
                            ));
                        }
                        return Ok((stream, info));
                    }
                    Some(login_response::Union::Error(error)) => match error.as_str() {
                        _ if forward.is_none() && is_missing_windows_session(&error) => {
                            let challenged = interface.progress.started();
                            let error = if is_admin {
                                anyhow!("The peer did not accept pre-login terminal access. Sign in on the Windows console first.")
                            } else if let Some(peer_key) = pk.filter(|key| {
                                !key.is_empty() && challenged && !sent_device_code
                            }) {
                                let needs_device_password = !interface.lch.read()
                                    .map_err(|_| anyhow!("Login state unavailable"))?
                                    .has_terminal_device_password();
                                anyhow!("Sign in on the Windows console or use --admin-user USER with a device password.")
                                    .context(PreloginRequired {
                                        peer_key,
                                        account: auth::account_digest(token),
                                        needs_device_password,
                                    })
                            } else {
                                anyhow!("No active Windows console user. Use --admin-user USER with a device password.")
                            };
                            return Err(super::stage::wrap(error, "windows_session", "not_started"));
                        }
                        client::LOGIN_MSG_NO_PASSWORD_ACCESS if !is_admin && interface.progress.started() => {
                            // Click-only peers send this while waiting for the local operator.
                            interface.progress.request_approval();
                        }
                        client::REQUIRE_2FA if !sent_device_code => {
                            interface.progress.begin();
                            let mut message = Message::new();
                            message.set_auth_2fa(Auth2FA {
                                code: auth::device_code().map_err(|error| super::stage::wrap(error,"authentication","not_started"))?,
                                ..Default::default()
                            });
                            stream.send(&message).await?;
                            sent_device_code = true;
                        }
                        client::LOGIN_MSG_PASSWORD_EMPTY | client::LOGIN_MSG_PASSWORD_WRONG => {
                            return Err(super::stage::wrap(anyhow!("{error}. Use --ask-device-password or set GEODOMDESK_DEVICE_PASSWORD"),"authentication","not_started"));
                        }
                        _ if forward.is_some_and(|(host, port, _)| forward_unavailable(&error, host, port)) => {
                            return Err(super::stage::wrap(ForwardUnavailable(error).into(), "forward_target", "not_started"));
                        }
                        _ if error.starts_with("Failed to access remote ") => {
                            return Err(super::stage::wrap(anyhow!("{error}"), "connect", "not_started"));
                        }
                        _ if error.contains("not allowed")
                            || error.contains("disabled")
                            || error.contains("permission")
                            || error.contains("Unsupported") =>
                        {
                            return Err(super::stage::wrap(anyhow!("{error}"), "capability", "not_started"));
                        }
                        _ => return Err(super::stage::wrap(anyhow!("{error}"),"authentication","not_started")),
                    },
                    _ => {}
                }
            }
            Some(message::Union::TestDelay(delay)) => {
                interface.handle_test_delay(delay, &mut stream).await
            }
            _ => {}
        }
    }
}

pub(super) async fn exchange(
    stream: &mut Stream,
    request: TerminalExecRequest,
) -> ResultType<TerminalExecResult> {
    let mut action = TerminalAction::new();
    action.set_exec(request);
    send_terminal_action(stream, action).await?;
    loop {
        match receive_terminal_response(stream).await?.union {
            Some(terminal_response::Union::ExecResult(result)) => return Ok(result),
            Some(terminal_response::Union::Error(error)) => bail!("{}", error.message),
            _ => {}
        }
    }
}

pub(super) async fn send_terminal_action(
    stream: &mut Stream,
    action: TerminalAction,
) -> ResultType<()> {
    let mut message = Message::new();
    message.set_terminal_action(action);
    stream.send(&message).await
}

pub(super) async fn receive_terminal_response(stream: &mut Stream) -> ResultType<TerminalResponse> {
    loop {
        match receive(stream).await?.union {
            Some(message::Union::TerminalResponse(response)) => return Ok(response),
            Some(message::Union::TestDelay(delay)) => {
                client::handle_test_delay(delay, stream).await
            }
            _ => {}
        }
    }
}

pub(super) fn print_usage() -> ResultType<()> {
    #[cfg(not(feature = "embedded-ssh"))]
    let details = "\nBundled CLI:\n  Use the desktop sign-in or --account-user for one invocation.\n  Bash SSH uses local OpenSSH through a loopback listener.\n  For Windows SSH or WinRM, use tunnel run/open with an authorized local tool.";
    #[cfg(feature = "embedded-ssh")]
    let details = "\nStandalone CLI:\n  account login [--user USER] [--non-interactive]\n  account status [--json] [--pretty]\n  account logout\n  --ssh-host-fingerprint SHA256:HASH  Pin the destination host key for this invocation\n  --ssh-host requires --ssh-user, --shell and a trusted host key\n  PowerShell uses embedded SSH over TCP with explicit SSH settings\n  GEODOMDESK_SSH_KEY_PASSPHRASE unlocks an encrypted SSH identity.";
    output::line(format_args!("{USAGE}\n{details}"))
}

pub(super) async fn run_cli(args: impl Iterator<Item = String>) -> ResultType<i32> {
    let args: Vec<_> = args.collect();
    let tunnel_run = args.first().is_some_and(|value| value == "tunnel")
        && args.get(1).is_some_and(|value| value == "run");
    let json = !tunnel_run && (input::wants_json(&args)
        || matches!(args.first().map(String::as_str), Some("session" | "probe" | "tunnel" | "doctor" | "device")));
    let doctor = args.first().is_some_and(|value| value == "doctor");
    let started = Instant::now();
    let result = run(args.into_iter(), started).await;
    if json {
        if let Err(error) = &result {
            // A partial line may already be visible. Do not append another receipt.
            if super::stage::describe(error).1 == "output" {
                return result;
            }
            let mut failure = output::failure(None, error, true, started.elapsed());
            if doctor {
                add_diagnostic(&mut failure, false);
            }
            output::write(failure)?;
        }
    }
    result
}

// Decide the transport once, before authentication. A rejected SSH login or
// unavailable service must never turn into a terminal login.
fn select_ssh(mode: &str, shell: Option<ExecShell>, ssh_options: bool, admin: bool) -> bool {
    mode == "ssh" || (mode == "auto" && !admin
        && (shell == Some(ExecShell::BASH)
            || (cfg!(feature = "embedded-ssh") && shell.is_some() && ssh_options)))
}

async fn run(args: impl Iterator<Item = String>, started: Instant) -> ResultType<i32> {
    let mut temporary = None;
    let result = run_invocation(args, started, &mut temporary).await;
    if let Some(token) = temporary {
        auth::release_temporary(&token).await;
    }
    result
}

async fn run_invocation(
    mut args: impl Iterator<Item = String>,
    started: Instant,
    temporary: &mut Option<String>,
) -> ResultType<i32> {
    let first = args.next();
    if matches!(first.as_deref(), Some("--help" | "-h")) {
        print_usage()?;
        return Ok(0);
    }
    if matches!(first.as_deref(), Some("--version" | "-V")) {
        output::line(format_args!(
            "GeodomDesk {}-r{}",
            crate::VERSION,
            crate::geodomdesk_update::BUILD_NUMBER
        ))?;
        return Ok(0);
    }
    if first.as_deref() == Some("device") {
        return Box::pin(super::devices::run(args)).await;
    }
    if first.as_deref() == Some("account") {
        #[cfg(feature = "embedded-ssh")]
        return auth::manage_account(args).await;
        #[cfg(not(feature = "embedded-ssh"))]
        bail!("account requires the standalone CLI. Use desktop sign-in or --account-user with the bundled CLI.");
    }
    let doctor = first.as_deref() == Some("doctor");
    let tunnel=first.as_deref()==Some("tunnel");
    let mut tunnel_run = false;
    if tunnel {
        let op = args.next().context("Use tunnel open, run, list or close")?;
        if matches!(op.as_str(), "--help" | "-h") {
            print_usage()?;
            return Ok(0);
        }
        tunnel_run = op == "run";
        if op != "open" && !tunnel_run {
            return super::tunnel::manage(&op, args).await;
        }
    }
    let mut local_command = None;
    let session = first.as_deref() == Some("session");
    let probe = doctor || first.as_deref() == Some("probe");
    if !session && !probe && !tunnel && first.as_deref() != Some("exec") {
        bail!("{USAGE}");
    }
    let (mut id, mut shell, mut script) = (None, None, None);
    let mut command = None;
    let mut ssh_user = None;
    let mut ssh_host = None;
    #[cfg(feature = "embedded-ssh")]
    let mut ssh_fingerprint = None;
    let mut ssh_port = None;
    let mut ssh_identity = None;
    let mut ssh_known_hosts = None;
    let mut ssh_strict=false;
    let mut ask_ssh_password=false;
    let mut json = false;
    let mut pretty = false;
    let mut connect_timeout = None;
    let mut expected_platform = None;
    let mut expected_hostname = None;
    let mut continue_on_error = false;
    let (mut account_user, mut admin_user) = (None, None);
    let mut prelogin_user = None;
    let mut timeout = None;
    let mut local_port = None;
    let mut remote_port = None;
    let mut remote_host = None;
    let mut command_transport = None;
    let mut relay = false;
    let mut ask_device_password = false;
    let mut non_interactive = false;
    while let Some(arg) = args.next() {
        if tunnel_run && arg == "--" {
            local_command = Some(read_local_command(args.by_ref())?);
            break;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((name, val)) => (name, Some(val.to_owned())),
            None => (arg.as_str(), None),
        };
        let reject_inline = || -> ResultType<()> {
            if inline.is_some() {
                bail!("Option {flag} does not take a value");
            }
            Ok(())
        };
        match flag {
            "--help" | "-h" => {
                print_usage()?;
                return Ok(0);
            }
            "--relay" => {
                reject_inline()?;
                relay = true;
            }
            "--ssh-strict-host-key" => {
                reject_inline()?;
                ssh_strict = true;
            }
            "--ask-ssh-password" => {
                reject_inline()?;
                ask_ssh_password = true;
            }
            "--json" => {
                reject_inline()?;
                json = true;
            }
            "--pretty" => {
                reject_inline()?;
                pretty = true;
            }
            "--continue-on-error" => {
                reject_inline()?;
                continue_on_error = true;
            }
            "--ask-device-password" => {
                reject_inline()?;
                ask_device_password = true;
            }
            "--non-interactive" => {
                reject_inline()?;
                non_interactive = true;
            }
            _ => {
                if !input::takes_value(flag) {
                    bail!("Unknown option: {flag}");
                }
                let value = input::take_value(flag, inline, &mut args)?;
                match flag {
                    "--id" => {
                        if id.is_some() {
                            bail!("Specify --id exactly once; the target must not be silently replaced");
                        }
                        id = Some(value);
                    }
                    "--expect-platform" => {
                        if expected_platform.is_some() {
                            bail!("Specify --expect-platform only once");
                        }
                        expected_platform = Some(value);
                    }
                    "--expect-hostname" => {
                        if expected_hostname.is_some() {
                            bail!("Specify --expect-hostname only once");
                        }
                        expected_hostname = Some(value);
                    }
                    "--shell" => {
                        if shell.is_some() {
                            bail!("Specify --shell only once");
                        }
                        shell = Some(match value.as_str() {
                            "bash" => ExecShell::BASH,
                            "powershell" => ExecShell::WINDOWS_POWERSHELL,
                            "pwsh" => ExecShell::POWERSHELL_CORE,
                            _ => bail!("Unknown shell: {value}"),
                        })
                    }
                    "--script" => {
                        if script.is_some() {
                            bail!("Specify --script only once");
                        }
                        script = Some(value);
                    }
                    "--command" => {
                        if command.is_some() {
                            bail!("Specify --command only once");
                        }
                        command = Some(value);
                    }
                    "--transport" => {
                        if command_transport.is_some() {
                            bail!("Specify --transport only once");
                        }
                        if !matches!(value.as_str(), "auto" | "terminal" | "ssh") {
                            bail!("transport must be auto, terminal or ssh");
                        }
                        command_transport = Some(value);
                    }
                    "--ssh-user" => {
                        if ssh_user.is_some() {
                            bail!("Specify --ssh-user only once");
                        }
                        ssh_user = Some(value);
                    }
                    "--ssh-host" => {
                        if ssh_host.is_some() {
                            bail!("Specify --ssh-host only once");
                        }
                        ssh_host = Some(value);
                    }
                    #[cfg(feature = "embedded-ssh")]
                    "--ssh-host-fingerprint" => {
                        if ssh_fingerprint.is_some() { bail!("Specify --ssh-host-fingerprint only once"); }
                        let hash = value.strip_prefix("SHA256:").context("Expected an SSH SHA256 fingerprint")?;
                        if hash.len() != 43 || !hash.bytes().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'+' | b'/')) {
                            bail!("Expected an SSH SHA256 fingerprint");
                        }
                        ssh_fingerprint = Some(value);
                    }
                    "--ssh-port" => {
                        if ssh_port.is_some() {
                            bail!("Specify --ssh-port only once");
                        }
                        ssh_port = Some(value.parse().context("Invalid SSH port")?);
                    }
                    "--ssh-identity" => {
                        if ssh_identity.is_some() {
                            bail!("Specify --ssh-identity only once");
                        }
                        ssh_identity = Some(std::path::PathBuf::from(value));
                    }
                    "--ssh-known-hosts" => {
                        if ssh_known_hosts.is_some() {
                            bail!("Specify --ssh-known-hosts only once");
                        }
                        ssh_known_hosts = Some(std::path::PathBuf::from(value));
                    }
                    "--local-port" if tunnel => {
                        if local_port.is_some() {
                            bail!("Specify --local-port only once");
                        }
                        local_port = Some(value.parse().context("Invalid local port")?);
                    }
                    "--remote-port" if tunnel || doctor => {
                        if remote_port.is_some() {
                            bail!("Specify --remote-port only once");
                        }
                        remote_port = Some(value.parse::<u16>().context("Invalid remote port")?);
                    }
                    "--remote-host" if tunnel || doctor => {
                        if remote_host.is_some() {
                            bail!("Specify --remote-host only once");
                        }
                        remote_host = Some(value);
                    }
                    "--connect-timeout" => {
                        if connect_timeout.is_some() {
                            bail!("Specify --connect-timeout only once");
                        }
                        connect_timeout = Some(value.parse().context("Invalid connection timeout")?);
                    }
                    "--timeout" => {
                        if timeout.is_some() {
                            bail!("Specify --timeout only once");
                        }
                        timeout = Some(value.parse().context("Invalid timeout")?);
                    }
                    "--account-user" => {
                        if account_user.is_some() {
                            bail!("Specify --account-user only once");
                        }
                        account_user = Some(value);
                    }
                    "--admin-user" => {
                        if admin_user.is_some() {
                            bail!("Specify --admin-user only once");
                        }
                        admin_user = Some(auth::windows_admin_name(&value)?);
                    }
                    "--prelogin-user" => {
                        if prelogin_user.is_some() {
                            bail!("Specify --prelogin-user only once");
                        }
                        prelogin_user = Some(auth::windows_admin_name(&value)?);
                    }
                    _ => bail!("Unknown option: {flag}"),
                }
            }
        }
    }
    if tunnel_run && local_command.is_none() {
        bail!("Use tunnel run [OPTIONS] -- PROGRAM [ARG ...]");
    }
    if tunnel_run && json {
        bail!("tunnel run passes through the local program's output; --json is not supported");
    }
    if tunnel && timeout.is_some() {
        bail!("TCP mappings use --connect-timeout, not --timeout");
    }
    let timeout = timeout.unwrap_or(15u32);
    let connect_timeout = connect_timeout.unwrap_or(60u32);
    let local_port = local_port.unwrap_or(0u16);
    let tcp_diagnostic = doctor && remote_port.is_some();
    if doctor && !tcp_diagnostic && remote_host.is_some() {
        bail!("--remote-host requires --remote-port");
    }
    let remote_host = remote_host
        .map(|h| h.trim().to_owned())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let command_transport = command_transport.unwrap_or_else(|| "auto".to_owned());
    let ssh_host_set = ssh_host.is_some();
    let ssh_host = ssh_host
        .map(|h| h.trim().to_owned())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let ssh_port_set = ssh_port.is_some();
    let ssh_port = ssh_port.unwrap_or(22u16);
    let (connect_id, id, relay_suffix) = parse_device_id(&id.context("Missing --id")?)?;
    relay |= relay_suffix;
    if !(1..=super::MAX_TIMEOUT).contains(&timeout) {
        bail!(
            "Timeout must be between 1 and {} seconds",
            super::MAX_TIMEOUT
        );
    }
    if !(1..=300).contains(&connect_timeout) {
        bail!("Connection timeout must be between 1 and 300 seconds");
    }
    if (tunnel || tcp_diagnostic) && (remote_port.unwrap_or(0)==0 || remote_host.trim().is_empty() || remote_host.len()>253 || remote_host.chars().any(char::is_control)) {bail!("Specify a valid --remote-host and --remote-port (1-65535)");}
    if tcp_diagnostic && command_transport != "auto" {bail!("TCP diagnostics do not use --transport");}
    if tcp_diagnostic && admin_user.is_some() {bail!("TCP diagnostics do not use --admin-user");}
    if tunnel && command_transport!="auto" {bail!("tunnel open maps TCP ports; select SSH with exec or session --transport ssh");}
    if tunnel && (shell.is_some() || admin_user.is_some() || continue_on_error) {bail!("tunnel open accepts port mappings, not shell options");}
    if (session || probe || tunnel) && (script.is_some() || command.is_some()) {
        bail!("Only exec accepts --script or --command");
    }
    if pretty && session {
        bail!("--pretty is not supported for session");
    }
    if pretty && tunnel {
        bail!("--pretty applies to tunnel list, not tunnel open");
    }
    if pretty && !probe && !json {
        bail!("--pretty requires probe, tunnel, or --json");
    }
    if probe && shell.is_some() && (!cfg!(feature = "embedded-ssh") || command_transport != "ssh") {
        bail!("Select --transport ssh with the standalone CLI to probe a specific SSH shell");
    }
    if script.is_some() && command.is_some() {
        bail!("Use either --script or --command");
    }
    if continue_on_error && !session {
        bail!("--continue-on-error applies only to session");
    }
    for expected in [&expected_platform, &expected_hostname]
        .into_iter()
        .flatten()
    {
        if expected.trim().is_empty() {
            bail!("Expected target properties must not be empty");
        }
    }
    let windows_exec = !session && !probe && !tunnel && admin_user.is_none()
        && shell != Some(ExecShell::BASH)
        && expected_platform.as_deref().is_none_or(|p| p.eq_ignore_ascii_case("Windows"));
    if prelogin_user.is_some() {
        if !windows_exec || command_transport == "ssh" {
            bail!("--prelogin-user requires Windows terminal exec without --admin-user");
        }
        shell.get_or_insert(ExecShell::WINDOWS_POWERSHELL);
        expected_platform.get_or_insert_with(|| "Windows".to_owned());
    }
    #[cfg(not(feature = "embedded-ssh"))]
    let use_ssh = {
        let use_ssh = !tunnel && select_ssh(&command_transport, shell, false, admin_user.is_some());
        if use_ssh && (ssh_port==0 || admin_user.is_some() || shell.is_some_and(|shell|shell!=ExecShell::BASH) || ssh_host.trim().is_empty() || ssh_host.len()>253 || ssh_host.chars().any(char::is_control)) {bail!("SSH transport requires Bash, a valid SSH host/port and a Linux login");}
        if !use_ssh && (ssh_user.is_some() || ssh_host_set || ssh_identity.is_some() || ssh_known_hosts.is_some() || ssh_strict || ask_ssh_password || ssh_port_set) {bail!("SSH options require --shell bash or --transport ssh");}
        if use_ssh && shell.is_none(){shell=Some(ExecShell::BASH);}
        use_ssh
    };
    #[cfg(feature = "embedded-ssh")]
    let use_ssh = {
        if ssh_host_set && (shell.is_none() || ssh_user.is_none()) {
            bail!("--ssh-host requires an explicit --ssh-user and --shell");
        }
        let has_ssh_opts = ssh_user.is_some() || ssh_host_set || ssh_identity.is_some()
            || ssh_known_hosts.is_some() || ssh_fingerprint.is_some() || ssh_strict
            || ask_ssh_password || ssh_port_set;
        let use_ssh = !tunnel && select_ssh(&command_transport, shell, has_ssh_opts, admin_user.is_some());
        if use_ssh && (ssh_port == 0 || admin_user.is_some()
            || (ssh_host_set && (ssh_host.trim().is_empty() || ssh_host.len() > 253 || ssh_host.chars().any(char::is_control))))
        {
            bail!("SSH requires a valid port and host, and uses --ssh-user for operating system authentication");
        }
        if !use_ssh && has_ssh_opts {
            bail!("SSH options require a shell and SSH transport");
        }
        if use_ssh && shell.is_none() {
            shell = Some(ExecShell::BASH);
        }
        use_ssh
    };
    if use_ssh && prelogin_user.is_some() {
        bail!("--prelogin-user cannot be combined with SSH options");
    }
    let interactive = !non_interactive
        && !json
        && script.as_deref() != Some("-")
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal();
    let offer_prelogin = windows_exec && !use_ssh && (interactive || prelogin_user.is_some());
    let is_admin = admin_user.is_some();
    if is_admin && !probe && !session && shell.is_none() {
        shell = Some(ExecShell::WINDOWS_POWERSHELL);
    }
    if is_admin && shell == Some(ExecShell::BASH) {
        bail!("--admin-user requires powershell or pwsh");
    }
    let request = if session || probe || tunnel {
        None
    } else {
        let shell = shell.context("Missing --shell")?;
        let script = match (script, command) {
            (Some(path), None) => input::read_script(&path, true)?,
            (None, Some(command)) => command.into_bytes(),
            _ => bail!("Missing --script or --command"),
        };
        let request = TerminalExecRequest {
            shell: shell.into(),
            script: script.into(),
            timeout_seconds: timeout,
            ..Default::default()
        };
        validate(&request)?;
        Some(request)
    };
    sync_local_service_config().await;
    if hbb_common::config::is_incoming_only() {
        bail!("Incoming-only mode");
    }
    let explicit_account = account_user.is_some();
    let account_token = auth::account_token(account_user, non_interactive)
        .await
        .map_err(auth::account_error)?;
    if explicit_account {
        *temporary = Some(account_token.clone());
    }
    let account = auth::account_digest(&account_token);
    let token_override = explicit_account.then_some(account_token);
    let device_password = auth::device_password(ask_device_password, non_interactive)
        .map_err(|error| super::stage::wrap(error, "authentication", "not_started"))?;
    let admin = admin_user
        .map(|name| auth::admin_credentials(name, non_interactive))
        .transpose()
        .map_err(|error| super::stage::wrap(error, "authentication", "not_started"))?
        .map(|credentials| WindowsAdmin { credentials, prelogin: None });
    #[cfg(not(feature = "embedded-ssh"))]
    let ssh=if use_ssh {
        let password=match std::env::var("GEODOMDESK_SSH_PASSWORD") {
            Ok(value)=>Some(value),Err(std::env::VarError::NotPresent) if ask_ssh_password=>{
                if non_interactive {bail!("Set GEODOMDESK_SSH_PASSWORD for non-interactive use");}
                Some(rpassword::prompt_password("Target SSH password: ")?)
            },Err(std::env::VarError::NotPresent)=>None,Err(std::env::VarError::NotUnicode(_))=>bail!("GEODOMDESK_SSH_PASSWORD must be valid Unicode"),
        };
        let mut askpass=std::env::current_exe()?;askpass.set_file_name(if cfg!(windows){"geodomdesk-cli.exe"}else{"geodomdesk-cli"});
        Some(super::ssh::Options{host:ssh_host,username:ssh_user,port:ssh_port,identity:ssh_identity,
            known_hosts:ssh_known_hosts.unwrap_or_else(||hbb_common::config::Config::path("cli-ssh-known_hosts")),strict_host_key:ssh_strict,password,askpass})
    } else {None};
    #[cfg(feature = "embedded-ssh")]
    let ssh = if use_ssh {
        if !non_interactive && (ask_ssh_password || ssh_identity.is_some()) {
            let token = match &token_override {
                Some(token) => token.clone(),
                None => auth::active_account().map_err(auth::account_error)?.1,
            };
            wait_or_interrupt(Box::pin(async {
                tokio::time::timeout(Duration::from_secs(connect_timeout.into()), auth::verify_ssh_account(&token))
                    .await
                    .map_err(|error| auth::account_error(error.into()))?
            })).await?;
        }
        let authentication = super::ssh::Authentication::prepare(
            ssh_identity.as_deref(), ask_ssh_password, non_interactive,
        ).map_err(|error| super::stage::wrap(error, "ssh", "not_started"))?;
        Some(super::ssh::Options {
            username: ssh_user,
            host: ssh_host_set.then_some(ssh_host),
            port: ssh_port,
            authentication,
            known_hosts: ssh_known_hosts
                .unwrap_or_else(|| hbb_common::config::Config::path("cli-ssh-known_hosts")),
            strict_host_key: ssh_strict || ssh_host_set,
            fingerprint: ssh_fingerprint,
            shell: shell.context("Select an SSH shell")?,
        })
    } else {
        None
    };
    let connecting = Instant::now();
    let mut options = ConnectOptions {
        connect_id,
        id,
        relay,
        token_override,
        device_password,
        admin,
        timeout: connect_timeout,
        expected_platform,
        expected_hostname,
        ssh,
    };
    let token = auth::session_account(options.current_token(), account)?;
    if tunnel {
        let port = remote_port.context("Missing --remote-port")?;
        let purpose = if tunnel_run { "tunnel run" } else { "port proxy" };
        let mapping = wait_or_interrupt(Box::pin(super::tunnel::Managed::start(
            &options, local_port, remote_host, port, purpose,
        ))).await?;
        return if let Some((program, arguments)) = local_command {
            Box::pin(mapping.run_program(&program, &arguments)).await
        } else {
            Box::pin(mapping.serve()).await
        };
    }
    if tcp_diagnostic {
        let port = remote_port.context("Missing --remote-port")?;
        let connection =
            wait_or_interrupt(Box::pin(options.open_forward(&remote_host, port, false))).await?;
        let mut info = connection_info(&connection, timeout, connecting.elapsed(), started.elapsed());
        info["command_transport"] = serde_json::json!("tcp");
        info["remote_host"] = serde_json::json!(remote_host);
        info["remote_port"] = serde_json::json!(port);
        info["application_verified"] = serde_json::json!(false);
        info["authentication_encrypted"] = info["encrypted"].clone();
        info["payload_encryption"] = serde_json::json!(super::tunnel::RAW_PAYLOAD);
        drop(connection);
        add_diagnostic(&mut info, true);
        return write_diagnostic(info, pretty);
    }
    let initial = ConnectOptions { token_override: Some(token), ..options.clone() };
    let keep_alive = session || options.ssh.is_some();
    let opened = wait_or_interrupt(Box::pin(initial.open_with_keep_alive(keep_alive))).await;
    let mut connection = match opened {
        Err(error) if offer_prelogin => {
            let Some(binding) = error.downcast_ref::<PreloginRequired>() else {
                return Err(error);
            };
            let remaining = Duration::from_secs(connect_timeout.into())
                .checked_sub(connecting.elapsed())
                .context("Connection budget exhausted before Windows sign-in")?;
            let Some(admin) = binding
                .authorize(&mut options, prelogin_user, interactive)
                .map_err(|err| super::stage::wrap(err, "authentication", "not_started"))?
            else {
                return Err(error);
            };
            auth::session_account(options.current_token(), binding.account)?;
            options.admin = Some(admin);
            // Retry login only, before any command is sent. Never retry a rejected admin login.
            let mut connected = wait_or_interrupt(Box::pin(async {
                tokio::time::timeout(remaining, options.open_with_keep_alive(false))
                    .await
                    .map_err(|err| super::stage::wrap(err.into(), "authentication", "not_started"))?
            })).await?;
            connected.connect_elapsed = connecting.elapsed();
            connected
        }
        result => result?,
    };
    let setup_elapsed = started.elapsed();
    if doctor {
        let available = matches!(connection.backend, Backend::Ssh(_))
            || connection.peer.features.terminal
            || connection.peer.features.terminal_exec;
        let mut info = connection_info(&connection, timeout, connecting.elapsed(), setup_elapsed);
        if !available {
            info["phase"] = serde_json::json!("capability");
            info["code"] = serde_json::json!("terminal_unavailable");
        }
        connection.finish_terminal().await;
        add_diagnostic(&mut info, available);
        return write_diagnostic(info, pretty);
    }
    if probe {
        let info = connection_info(&connection, timeout, connecting.elapsed(), setup_elapsed);
        connection.finish_terminal().await;
        if pretty {
            output::write_pretty(info)?;
        } else {
            output::write(info)?;
        }
        return Ok(0);
    }
    if session {
        let info = connection_info(&connection, timeout, connecting.elapsed(), setup_elapsed);
        connection.setup_errors.clear();
        return Box::pin(session::run(
            connection,
            options,
            account,
            is_admin,
            timeout,
            shell,
            info,
            continue_on_error,
        ))
        .await;
    }
    let execution = Instant::now();
    let request = request.context("Missing command")?;
    let result = match wait_or_interrupt(Box::pin(async {
        let token = auth::session_account(options.current_token(), account)?;
        let pinned = ConnectOptions { token_override: Some(token), ..options.clone() };
        session::execute_with_setup_recovery(&mut connection, &pinned, request, 1).await
    }))
    .await
    {
        Ok(res) => res,
        Err(error) => {
            connection.finish_terminal().await;
            return Err(connection.command_error(super::stage::during_execution(error)));
        }
    };
    let execution_elapsed = execution.elapsed();
    connection.finish_terminal().await;
    if json {
        let mut value = output::result(None, &result, execution_elapsed);
        value["connection"] = connection_info(
            &connection,
            timeout,
            connection.connect_elapsed,
            setup_elapsed,
        );
        if options.admin.as_ref().is_some_and(|a| a.prelogin.is_some()) {
            value["connection"]["windows_prelogin"] = serde_json::json!(true);
        }
        if pretty {
            output::write_pretty(value)
        } else {
            output::write(value)
        }
        .map_err(|error| connection.command_error(error))?;
        return Ok(if result.error.is_empty() {
            process_exit_code(result.exit_code)
        } else {
            1
        });
    }
    if !result.error.is_empty() {
        bail!("{}", result.error);
    }
    std::io::stdout().write_all(&result.stdout)?;
    std::io::stderr().write_all(&result.stderr)?;
    std::io::stdout().flush()?;
    std::io::stderr().flush()?;
    Ok(process_exit_code(result.exit_code))
}

fn read_local_command(mut args: impl Iterator<Item = String>) -> ResultType<(String, Vec<String>)> {
    let program = args.next().filter(|value| !value.trim().is_empty())
        .context("Expected a local program after --")?;
    Ok((program, args.collect()))
}

fn is_missing_windows_session(message: &str) -> bool {
    let message = message.trim();
    message.strip_suffix('.').unwrap_or(message)
        == "No active console user logged on, please connect and logon first"
}

fn add_diagnostic(info: &mut serde_json::Value, ok: bool) {
    info["event"] = serde_json::json!("diagnostic");
    info["ok"] = serde_json::json!(ok);
    info["next_step"] = serde_json::json!(if ok {
        if info["command_transport"] == "tcp" {
            "verify_application_protocol"
        } else {
            "connection_ready"
        }
    } else {
        match info["phase"].as_str() {
            Some("account_auth") => "check_geodomdesk_login",
            Some("windows_session") => "sign_in_to_windows_or_use_authorized_admin_terminal",
            Some("authentication") => "check_device_approval_or_credentials",
            Some("target" | "security") => "verify_target_identity",
            Some("capability") => "verify_terminal_or_forwarding_permission",
            Some("forward_target") => "verify_service_address_listener_and_firewall_from_peer",
            Some("ssh") => "verify_ssh_handshake_host_key_and_os_login",
            Some("connect") => "check_device_online_and_compare_direct_with_relay",
            Some("presence" | "recent") => "refresh_recent_devices",
            Some("execution" | "worker" | "output") => "verify_remote_state_before_retry",
            _ => "check_arguments",
        }
    });
}

fn write_diagnostic(info: serde_json::Value, pretty: bool) -> ResultType<i32> {
    let ok = info["ok"] == true;
    if pretty {
        output::write_pretty(info)?;
    } else {
        output::write(info)?;
    }
    Ok(if ok { 0 } else { 1 })
}

pub(super) async fn wait_or_interrupt<T>(
    fut: std::pin::Pin<Box<dyn std::future::Future<Output = ResultType<T>> + Send + '_>>,
) -> ResultType<T> {
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        res = fut => res,
        sig = tokio::signal::ctrl_c() => {
            sig?;
            bail!("Interrupted");
        }
        _ = async {
            #[cfg(unix)]
            { sigterm.recv().await; }
            #[cfg(not(unix))]
            { std::future::pending::<()>().await; }
        } => {
            bail!("Terminated");
        }
    }
}

pub(super) fn process_exit_code(code: i32) -> i32 {
    #[cfg(unix)]
    if code != 0 && (code & 0xff) == 0 {
        return 1;
    }
    code
}

pub(super) async fn sync_local_service_config() {
    if let Ok(mut conn) = crate::ipc::connect(150, "").await {
        if conn.send(&crate::ipc::Data::SyncConfig(None)).await.is_ok() {
            if let Ok(Some(crate::ipc::Data::SyncConfig(Some(configs)))) =
                conn.next_timeout(150).await
            {
                let (host, options) = *configs;
                hbb_common::config::Config::use_cli_snapshot(
                    host,
                    options,
                    base::config::keys::IPC_PRESERVED_KEYS,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{
        sodiumoxide::crypto::secretbox,
        tcp::FramedStream,
        tokio::net::{TcpListener, TcpStream},
    };
    use sha2::{Digest, Sha256};

    #[test]
    fn transport_selection_is_explicit_for_windows_and_shell_less_sessions() {
        assert!(select_ssh("auto", Some(ExecShell::BASH), false, false));
        assert!(select_ssh("ssh", None, false, false));
        assert!(!select_ssh("auto", None, false, false));
        assert!(!select_ssh("terminal", Some(ExecShell::BASH), false, false));
        for shell in [ExecShell::WINDOWS_POWERSHELL, ExecShell::POWERSHELL_CORE] {
            assert!(!select_ssh("auto", Some(shell), false, false));
            assert_eq!(select_ssh("auto", Some(shell), true, false), cfg!(feature = "embedded-ssh"));
        }
    }

    #[test]
    fn forwarding_failure_matches_ipv6_with_or_without_input_brackets() {
        for host in ["::1", "[::1]"] {
            assert!(forward_unavailable(
                "Failed to access remote [::1]:443, please make sure if it is open", host, 443,
            ));
        }
        assert!(!forward_unavailable(
            "Failed to access remote [::1]:443, please make sure if it is open", "::1", 22,
        ));
    }

    #[test]
    fn doctor_distinguishes_account_rejection_from_a_transport_failure() {
        for message in [
            "Please log in before starting a remote connection",
            "Failed to connect via relay server: Invalid account or password",
        ] {
            let error = connection_error(anyhow!("{message}"));
            let mut info = output::failure(None, &error, true, Duration::ZERO);
            add_diagnostic(&mut info, false);
            assert_eq!(info["phase"], "account_auth");
            assert_eq!(info["execution_state"], "not_started");
            assert_eq!(info["next_step"], "check_geodomdesk_login");
            assert!(!super::super::stage::transient_setup_error(&error));
        }
        let reset =
            connection_error(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into());
        assert_eq!(super::super::stage::describe(&reset).1, "connect");
        assert!(super::super::stage::transient_setup_error(&reset));
    }

    #[test]
    fn windows_console_error_is_distinct_from_bad_credentials() {
        let legacy = "No active console user logged on, please connect and logon first";
        assert!(is_missing_windows_session(legacy));
        assert!(is_missing_windows_session(&format!("{legacy}.")));
        assert!(!is_missing_windows_session(client::LOGIN_MSG_PASSWORD_WRONG));
        let mut item = serde_json::json!({"phase":"windows_session"});
        add_diagnostic(&mut item, false);
        assert_eq!(item["next_step"], "sign_in_to_windows_or_use_authorized_admin_terminal");
        item["phase"] = serde_json::json!("authentication");
        add_diagnostic(&mut item, false);
        assert_eq!(item["next_step"], "check_device_approval_or_credentials");
    }

    #[test]
    fn tunnel_program_arguments_are_kept_verbatim() {
        let args = ["ssh", "--", "user@127.0.0.1", "command with spaces"]
            .map(str::to_owned);
        let (program, arguments) = read_local_command(args.into_iter()).unwrap();
        assert_eq!(program, "ssh");
        assert_eq!(arguments, ["--", "user@127.0.0.1", "command with spaces"]);
        assert!(read_local_command(std::iter::empty()).is_err());
    }

    #[test]
    fn device_addresses_keep_their_route_and_match_the_same_local_key() {
        for (raw, address, key, relay) in [
            (" 123 456/r@host?key=x ", "123456@host?key=x", "123456@host", true),
            (r"desk-1@host\r", "desk-1@host", "desk-1@host", true),
            ("--desk01", "--desk01", "--desk01", false),
            ("[::1]:21118", "[::1]:21118", "[::1]:21118", false),
            ("abc@host?k=/r", "abc@host?k=/r", "abc@host", false),
        ] {
            let (actual, canonical, forced) = parse_device_id(raw).unwrap();
            assert_eq!((actual.as_str(), canonical.as_str(), forced), (address, key, relay));
        }
    }

    #[tokio::test]
    async fn diagnostic_and_tunnel_argument_errors_precede_authentication() {
        for (args, reason) in [
            (vec!["exec", "--id", "1", "--admin-user", "a", "--prelogin-user", "a"], "--prelogin-user requires"),
            (vec!["exec", "--id", "1", "--prelogin-user", "a", "--transport", "ssh"], "--prelogin-user requires"),
            (vec!["exec", "--id", "1", "--prelogin-user", "a", "--shell", "bash"], "--prelogin-user requires"),
            (vec!["exec", "--id", "1", "--prelogin-user", "a", "--expect-platform", "Linux"], "--prelogin-user requires"),
            (vec!["session", "--id", "1", "--prelogin-user", "a"], "--prelogin-user requires"),
            (vec!["exec", "--id", "1", "--admin-user", r"DOMAIN\user\extra"], "Use a local Windows"),
            (vec!["exec", "--id", "--json"], "Missing value for --id"),
            (vec!["exec", "--shell", "--json"], "Missing value for --shell"),
            (vec!["exec", "--timeout", "--json"], "Missing value for --timeout"),
            (vec!["exec", "--script", "--non-interactive"], "Missing value for --script"),
            (vec!["exec", "--expect-hostname", "--json"], "Missing value for --expect-hostname"),
            (vec!["exec", "--expect-platform", "--non-interactive"], "Missing value for --expect-platform"),
            (vec!["exec", "--account-user", "--json"], "Missing value for --account-user"),
            (vec!["exec", "--ssh-user", "--non-interactive"], "Missing value for --ssh-user"),
            #[cfg(feature = "embedded-ssh")]
            (vec!["account", "login", "--user", "--non-interactive", "--invalid"], "Missing value for --user"),
            (vec!["tunnel", "list", "--id="], "Missing --id"),
            (vec!["tunnel", "list", "--id", "--json"], "Missing value for --id"),
            (vec!["tunnel", "list", "--id", "/r@host"], "Missing --id"),
            (vec!["tunnel", "list", "--id=", "--id=X"], "duplicate"),
            (vec!["tunnel", "list", "--id", "desk@/r"], "Missing server"),
            (vec!["tunnel", "close", "--tunnel-id", "invalid", "--id", " "], "Missing --id"),
            (vec!["doctor", "--id", "1", "--remote-host", "localhost"], "--remote-host requires --remote-port"),
            (vec!["doctor", "--id", "1", "--remote-port", "0"], "Specify a valid --remote-host"),
            (vec!["doctor", "--id", "1", "--remote-port", "22", "--transport", "ssh"], "TCP diagnostics do not use --transport"),
            (vec!["tunnel", "run", "--id", "1", "--remote-port", "22"], "-- PROGRAM"),
            (vec!["tunnel", "run", "--id", "1", "--remote-port", "22", "--"], "Expected a local program"),
        ] {
            let error = Box::pin(run(args.into_iter().map(str::to_owned), Instant::now()))
                .await.unwrap_err();
            assert!(error.to_string().contains(reason), "{error:#}");
        }
    }

    #[tokio::test]
    async fn ambiguous_targets_and_payloads_are_rejected_before_authentication() {
        for (args, reason) in [
            (
                vec!["exec", "--id", "1", "--id", "2"],
                "Specify --id exactly once",
            ),
            (
                vec!["exec", "--id", "1", "--command", "a", "--command", "b"],
                "Specify --command only once",
            ),
            (
                vec!["exec", "--id", "1", "--script", "a", "--script", "b"],
                "Specify --script only once",
            ),
            (
                vec![
                    "probe",
                    "--id",
                    "1",
                    "--expect-platform",
                    "Linux",
                    "--expect-platform",
                    "Windows",
                ],
                "Specify --expect-platform only once",
            ),
            (
                vec![
                    "probe",
                    "--id",
                    "1",
                    "--expect-hostname",
                    "host",
                    "--expect-hostname",
                    "other",
                ],
                "Specify --expect-hostname only once",
            ),
            (
                vec!["probe", "--id", "1", "--expect-hostname", " "],
                "Expected target properties must not be empty",
            ),
            (vec!["exec","--id","1","--transport","invalid"],"transport must be auto, terminal or ssh"),
            #[cfg(not(feature = "embedded-ssh"))]
            (vec!["exec","--id","1","--transport","ssh","--shell","powershell"],"SSH transport requires Bash"),
            #[cfg(feature = "embedded-ssh")]
            (vec!["exec","--id","1","--transport","ssh","--ssh-host","10.0.0.2","--shell","powershell"],"--ssh-host requires an explicit --ssh-user and --shell"),
            #[cfg(feature = "embedded-ssh")]
            (vec!["exec","--id","1","--transport","ssh","--ssh-host-fingerprint","bad"],"Expected an SSH SHA256 fingerprint"),
            (vec!["tunnel","open","--id","1","--remote-port","0"],"Specify a valid --remote-host and --remote-port"),
            (
                vec!["exec", "--id", "1", "--continue-on-error"],
                "--continue-on-error applies only to session",
            ),
        ] {
            let error = run(args.into_iter().map(str::to_owned), Instant::now())
                .await
                .unwrap_err();
            assert!(
                format!("{error:#}").contains(reason),
                "Expected {reason}, received {error:#}"
            );
        }
    }

    #[tokio::test]
    async fn remote_close_reason_reaches_the_caller() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client, accepted) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (server, client_addr) = accepted.unwrap();
        let mut client = Stream::Tcp(FramedStream::from(client.unwrap(), addr));
        let mut server = Stream::Tcp(FramedStream::from(server, client_addr));
        let mut message = Message::new();
        message
            .mut_misc()
            .set_close_reason("Terminal permission denied".into());
        server.send(&message).await.unwrap();
        let error = receive(&mut client).await.unwrap_err();
        assert!(error.to_string().contains("Terminal permission denied"));
        assert!(error.is::<super::super::stage::PeerClosed>());
        assert!(!super::super::stage::transient_setup_error(&error));
    }

    async fn terminal_login(
        admin: Option<WindowsAdmin>,
        response: login_response::Union,
    ) -> (base::message_proto::LoginRequest, ResultType<(Stream, PeerInfo)>) {
        terminal_login_sequence(admin, vec![response]).await
    }

    async fn terminal_login_sequence(
        admin: Option<WindowsAdmin>,
        responses: Vec<login_response::Union>,
    ) -> (base::message_proto::LoginRequest, ResultType<(Stream, PeerInfo)>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).await.unwrap();
        let (server, client_addr) = listener.accept().await.unwrap();
        let mut client = Stream::Tcp(FramedStream::from(client, addr));
        let mut server = Stream::Tcp(FramedStream::from(server, client_addr));
        let key = secretbox::gen_key();
        client.set_key(key.clone());
        server.set_key(key);

        let mut login = LoginConfigHandler::default();
        login.initialize(
            "987654321".into(),
            ConnType::TERMINAL,
            None,
            false,
            None,
            None,
            None,
            "",
        );
        login.is_terminal_admin = admin.is_some();
        login.terminal_one_shot = true;
        let progress = super::super::stage::LoginProgress::new(Duration::from_secs(5));
        let interface = TerminalClient::new(login, Arc::new(progress));
        let hash = Hash {
            salt: "salt".into(),
            challenge: "challenge".into(),
            ..Default::default()
        };
        let mut challenge = Message::new();
        challenge.set_hash(hash);
        server.send(&challenge).await.unwrap();
        let remote = async {
            let Some(message::Union::LoginRequest(request)) = receive(&mut server).await.unwrap().union else {
                panic!("Expected a terminal login before any command");
            };
            for response in responses {
                let mut reply = Message::new();
                reply.set_login_response(base::message_proto::LoginResponse {
                    union: Some(response),
                    ..Default::default()
                });
                server.send(&reply).await.unwrap();
            }
            request
        };
        let login = Box::pin(authenticate_stream(
            interface, client, Some(vec![7; 32]), "account", "device-secret", admin, None, false,
        ));
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(remote, login) })
            .await
            .unwrap()
    }

    async fn expect_terminal_close(peer: &mut Stream) {
        let bytes = tokio::time::timeout(Duration::from_secs(5), peer.next())
            .await
            .expect("peer is still waiting")
            .expect("missing close reason")
            .unwrap();
        let msg = Message::parse_from_bytes(&bytes).unwrap();
        assert!(matches!(
            msg.union,
            Some(message::Union::Misc(m)) if matches!(m.union, Some(misc::Union::CloseReason(_)))
        ));
    }

    #[tokio::test]
    async fn ending_a_kcp_terminal_notifies_the_peer_before_the_cli_exits() {
        let ((pump, stream), (_remote, mut peer)) = crate::kcp_stream::tests::establish().await;
        let mut connection = Connection::test_kcp(pump, stream);
        connection.finish_terminal().await;
        drop(connection);
        expect_terminal_close(&mut peer).await;
    }

    #[tokio::test]
    async fn kcp_approval_timeout_closes_the_pending_request_without_redial() {
        use super::super::stage;
        let ((pump, mut client), (_remote, mut peer)) = crate::kcp_stream::tests::establish().await;
        let key = secretbox::gen_key();
        client.set_key(key.clone());
        peer.set_key(key);
        let mut pair = Some((pump, client));
        let setup = stage::connect_with_recovery(Duration::from_secs(2), false, |progress| {
            let (pump, stream) = pair.take().expect("approval must not redial");
            async move {
                let _pump = pump;
                let mut login = LoginConfigHandler::default();
                login.initialize(
                    "987654321".into(), ConnType::TERMINAL, None, false, None, None, None, "",
                );
                login.terminal_one_shot = true;
                let interface = TerminalClient::new(login, progress);
                Box::pin(authenticate_stream(
                    interface, stream, Some(vec![7; 32]), "account", "device-secret", None, None, true,
                )).await
            }
        });
        let remote = async {
            let mut challenge = Message::new();
            challenge.set_hash(Hash {
                salt: "salt".into(),
                challenge: "challenge".into(),
                ..Default::default()
            });
            peer.send(&challenge).await.unwrap();
            assert!(matches!(
                receive(&mut peer).await.unwrap().union,
                Some(message::Union::LoginRequest(_))
            ));
            let mut response = Message::new();
            response.set_login_response(base::message_proto::LoginResponse {
                union: Some(login_response::Union::Error(client::LOGIN_MSG_NO_PASSWORD_ACCESS.into())),
                ..Default::default()
            });
            peer.send(&response).await.unwrap();
            expect_terminal_close(&mut peer).await;
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(setup, remote)
        }).await.expect("peer is still waiting for approval");
        let error = result.err().expect("approval must time out");
        assert_eq!(
            stage::describe(&error),
            ("authentication_timeout".into(), "authentication", "not_started")
        );
        assert_eq!(error.downcast_ref::<stage::SetupHistory>().unwrap().0.len(), 1);
    }

    #[tokio::test]
    async fn click_only_terminals_require_a_final_approval_on_the_same_stream() {
        let pending = || login_response::Union::Error(client::LOGIN_MSG_NO_PASSWORD_ACCESS.into());
        let peer = PeerInfo { platform: "Windows".into(), ..Default::default() };
        let (_, accepted) = terminal_login_sequence(
            None, vec![pending(), login_response::Union::PeerInfo(peer)],
        ).await;
        assert_eq!(accepted.unwrap().1.platform, "Windows");
        let (_, refused) = terminal_login_sequence(
            None, vec![pending(), login_response::Union::Error("Request denied".into())],
        ).await;
        let err = refused.err().unwrap();
        assert!(format!("{err:#}").contains("Request denied"));
        assert!(!super::super::stage::transient_setup_error(&err));
    }

    #[tokio::test]
    async fn admin_challenge_sends_windows_login_and_device_hash() {
        let missing = || login_response::Union::Error(
            "No active console user logged on, please connect and logon first.".into(),
        );
        let (plain, result) = terminal_login(None, missing()).await;
        assert!(plain.os_login.username.is_empty());
        assert!(plain.os_login.password.is_empty());
        let error = result.err().unwrap().context(super::super::stage::SetupHistory(vec![]));
        assert_eq!(super::super::stage::describe(&error).1, "windows_session");
        assert!(!super::super::stage::transient_setup_error(&error));
        let binding = error.downcast_ref::<PreloginRequired>().unwrap();
        assert!(!binding.needs_device_password);
        assert!(binding.verify("account", None).is_err());
        assert!(binding.verify("account", Some(&[8; 32])).is_err());
        assert!(binding.verify("different-account", Some(&[7; 32])).is_err());

        let admin = WindowsAdmin {
            credentials: auth::Credentials {
                username: auth::windows_admin_name("Administrator").unwrap(),
                password: "windows-secret".into(),
            },
            prelogin: Some(binding.clone()),
        };
        let peer = PeerInfo { platform: "Windows".into(), ..Default::default() };
        let (request, result) = terminal_login(
            Some(admin.clone()), login_response::Union::PeerInfo(peer),
        ).await;
        assert!(result.is_ok());
        let mut challenge = Sha256::new();
        challenge.update(Sha256::digest(b"device-secretsalt"));
        challenge.update(b"challenge");
        assert_eq!(&request.password[..], &challenge.finalize()[..]);
        assert_eq!(request.os_login.username, r".\Administrator");
        assert_eq!(request.os_login.password, "windows-secret");
        assert!(request.has_terminal());
        assert!(request.terminal().service_id.is_empty());

        let (_, rejected) = terminal_login(Some(admin), missing()).await;
        assert!(!rejected.err().unwrap().is::<PreloginRequired>());
        let wrong = login_response::Union::Error(client::LOGIN_MSG_PASSWORD_WRONG.into());
        let (_, rejected) = terminal_login(None, wrong).await;
        assert!(!rejected.err().unwrap().is::<PreloginRequired>());
        assert_eq!(auth::windows_admin_name(r"DOMAIN\Admin").unwrap(), r"DOMAIN\Admin");
        assert_eq!(auth::windows_admin_name(r".\Admin").unwrap(), r".\Admin");
    }
}
