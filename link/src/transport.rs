//! Typed, direct device sessions. Invitations introduce a public certificate over a
//! pinned TLS channel. A new mutual-TLS handshake proves possession before any
//! approval is presented. Only the fixed collaboration messages below are accepted.
use crate::{
    agent::problem,
    identity::{self, check_name, decode_cert, fingerprint, token, Invite, Peer, DOMAIN},
    listener::ListenerTask,
    state::{Host, Link, Node, Phase, Signal, State},
};
use anyhow::{bail, ensure, Context, Result};
use rustls::{
    pki_types::{CertificateDer, ServerName},
    server::WebPkiClientVerifier,
    ClientConfig, RootCertStore, ServerConfig,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    net::SocketAddrV4,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_rustls::{client::TlsStream, TlsAcceptor, TlsConnector};

const FRAME: usize = 4096;
const STEP: Duration = Duration::from_secs(4);
const BEAT: Duration = Duration::from_millis(1200);
// Only peers that explicitly negotiated this extension may send an early
// change hint. Without ALPN older peers use the original request/reply loop.
const NOTIFY_PROTOCOL: &[u8] = b"geodomlink-status/1";
const IDLE_BEAT: Duration = Duration::from_millis(1800);
type ClientStream = BufReader<TlsStream<TcpStream>>;
const TLS13: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13];

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Enroll {
        ticket: String,
        cert: String,
    },
    Known,
    Begin {
        session: String,
        name: String,
        os: String,
        remember: bool,
        resume: bool,
        with_invite: bool,
    },
    Update {
        signal: Signal,
    },
    Leave {
        forget: bool,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Response {
    Changed,
    Registered,
    Online,
    Draining,
    End {
        reason: Phase,
    },
    Status {
        phase: Phase,
        remember: bool,
        name: String,
        os: String,
        signal: Signal,
    },
}
pub(crate) async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
    limit: usize,
) -> Result<T> {
    let n = r.read_u32().await? as usize;
    ensure!((2..=limit).contains(&n), "消息长度不正确");
    let mut data = vec![0; n];
    r.read_exact(&mut data).await?;
    Ok(serde_json::from_slice(&data)?)
}
pub(crate) async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    value: &T,
    limit: usize,
) -> Result<()> {
    // Preserve the length-prefixed protocol, but submit one contiguous buffer
    // so rustls does not emit a separate TLS record for every four-byte header.
    let mut data = Vec::with_capacity(256);
    data.extend_from_slice(&[0; 4]);
    serde_json::to_writer(&mut data, value)?;
    let size = data.len() - 4;
    ensure!(size <= limit, "消息超出长度限制");
    data[..4].copy_from_slice(&(size as u32).to_be_bytes());
    w.write_all(&data).await?;
    w.flush().await?;
    Ok(())
}
fn host_tls(s: &mut State) -> Result<Arc<ServerConfig>> {
    let host = s.host.as_ref().context("本机已暂停接入")?;
    // Reuse validation material only while the exact persistent directory is
    // unchanged. Candidate enrollments and one-time grants remain per handshake.
    let cacheable = s.pending_revocations.is_empty()
        && host.offer.as_ref().is_none_or(|o| o.candidate.is_none())
        && !s
            .links
            .values()
            .any(|l| !l.outbound && l.phase.active() && !l.permanent);
    if cacheable {
        if let Some((revision, config)) = &host.trusted_tls {
            if *revision == s.me.directory_revision {
                return Ok(config.clone());
            }
        }
    }
    let mut roots = RootCertStore::empty();
    let mut add = |c: &str| -> Result<()> {
        roots.add(decode_cert(c)?)?;
        Ok(())
    };
    for (id, p) in s.me.peers() {
        if !s.pending_revocations.contains(id) {
            add(&p.cert)?;
        }
    }
    for l in s
        .links
        .values()
        .filter(|l| !l.outbound && l.phase.active() && !l.permanent)
    {
        add(&l.node.cert)?
    }
    if let Some(c) = s
        .host
        .as_ref()
        .and_then(|h| h.offer.as_ref())
        .and_then(|o| o.candidate.as_ref())
    {
        add(c)?;
    }
    let builder =
        ServerConfig::builder_with_provider(identity::provider()).with_protocol_versions(TLS13)?;
    let cfg = if roots.is_empty() {
        builder.with_no_client_auth()
    } else {
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), identity::provider())
                .allow_unauthenticated()
                .build()?;
        builder.with_client_cert_verifier(verifier)
    };
    let mut cfg = cfg.with_single_cert(vec![s.me.cert.clone()], s.me.key.clone_key())?;
    cfg.send_tls13_tickets = 0;
    cfg.alpn_protocols = vec![NOTIFY_PROTOCOL.to_vec()];
    let config = Arc::new(cfg);
    if cacheable {
        if let Some(host) = s.host.as_mut() {
            host.trusted_tls = Some((s.me.directory_revision, config.clone()));
        }
    }
    Ok(config)
}

fn against(state: &State, cert: &str, authenticated: bool) -> Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.add(decode_cert(cert)?)?;
    let cfg = ClientConfig::builder_with_provider(identity::provider())
        .with_protocol_versions(TLS13)?
        .with_root_certificates(roots);
    let mut cfg = if authenticated {
        cfg.with_client_auth_cert(vec![state.me.cert.clone()], state.me.key.clone_key())?
    } else {
        cfg.with_no_client_auth()
    };
    cfg.resumption = rustls::client::Resumption::disabled();
    cfg.alpn_protocols = vec![NOTIFY_PROTOCOL.to_vec()];
    Ok(Arc::new(cfg))
}
async fn connect(addr: SocketAddrV4, cfg: Arc<ClientConfig>, pin: &str) -> Result<ClientStream> {
    let socket = timeout(STEP, TcpStream::connect(addr)).await??;
    socket.set_nodelay(true)?;
    let io = timeout(
        STEP,
        TlsConnector::from(cfg).connect(ServerName::try_from(DOMAIN)?, socket),
    )
    .await??;
    ensure!(
        tls_id(io.get_ref().1.peer_certificates()).as_deref() == Some(pin),
        "身份不匹配"
    );
    Ok(BufReader::with_capacity(1024, io))
}
fn tls_id(chain: Option<&[CertificateDer<'_>]>) -> Option<String> {
    match chain? {
        [cert] => Some(fingerprint(cert)),
        _ => None,
    }
}
async fn roundtrip(stream: &mut ClientStream, req: Request) -> Result<Response> {
    timeout(STEP, async {
        let may_wake = matches!(req, Request::Update { .. } | Request::Leave { .. })
            && stream.get_ref().get_ref().1.alpn_protocol() == Some(NOTIFY_PROTOCOL);
        write_frame(stream, &req, FRAME).await?;
        let reply: Response = read_frame(stream, FRAME).await?;
        if may_wake && matches!(reply, Response::Changed) {
            // At most one hint can precede this reply, even if a user sent
            // a new signal while the caller was sending its own update.
            return read_frame(stream, FRAME).await;
        }
        Ok(reply)
    })
    .await?
}

// A stale socket may be dropped after its replacement has already attached.
// Only the socket which still owns this exact session and epoch can mark it down.
struct Attachment<'a> {
    owner: &'a Node,
    member: Option<(String, String, u64)>,
}
impl Drop for Attachment<'_> {
    fn drop(&mut self) {
        let Some((id, session, epoch)) = self.member.as_ref() else {
            return;
        };
        let mut s = self.owner.state();
        if let Ok(l) = s.session_mut(id, session) {
            if l.epoch == *epoch && !l.outbound {
                l.attached = false;
                if l.phase == Phase::Ready {
                    l.transition(Phase::Recovering);
                }
            }
        }
    }
}

pub(crate) struct Joined {
    pub id: String,
    pub session: String,
    pub reused: bool,
}

impl Node {
    pub async fn listen(&self, wanted: SocketAddrV4) -> Result<()> {
        self.bind_interface(wanted).await?;
        self.refresh_offer()
    }

    /// Called only when the local user explicitly opens the desktop or console.
    /// It never creates a new invitation, starts at boot, or selects a different NIC.
    pub async fn restore_interface(&self) {
        let addr = {
            let s = self.state();
            if s.me.peers().len() == s.pending_revocations.len() {
                return;
            }
            s.me.reopen()
        };
        if let Some(addr) = addr {
            if self.bind_interface(addr).await.is_err() {
                self.state().status =
                    format!("原接入地址 {addr} 不可用。请检查网卡和端口，或创建新邀请。");
            }
        }
    }

    pub(crate) async fn bind_interface(&self, wanted: SocketAddrV4) -> Result<()> {
        ensure!(
            identity::nics().contains(wanted.ip()),
            "请选择本机的一张内网网卡"
        );
        ensure!(
            wanted.port() == 0 || wanted.port() >= 1024,
            "请选择 1024 至 65535 之间的端口，0 为自动"
        );
        let generation = {
            let s = self.state();
            ensure!(!s.closing, "程序正在退出");
            ensure!(s.host.is_none(), "本机已允许接入");
            s.generation
        };
        let listener = TcpListener::bind(wanted)
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::AddrNotAvailable => problem(
                    "interface_unavailable",
                    "choose_interface",
                    "网卡地址已变化，请返回后重新选择",
                ),
                _ => problem(
                    "port_unavailable",
                    "choose_port",
                    "接入端口已占用或不可用，请换一个端口",
                ),
            })?;
        let std::net::SocketAddr::V4(addr) = listener.local_addr()? else {
            bail!("需要 IPv4 网卡")
        };
        {
            let mut s = self.state();
            ensure!(
                !s.closing && s.generation == generation,
                "本机接入设置已变更，请重新选择"
            );
            ensure!(s.host.is_none(), "本机已允许接入");
            s.generation = s.generation.wrapping_add(1);
            let gen = s.generation;
            let service = self.clone();
            let job = ListenerTask::start(listener, |incoming| async move {
                loop {
                    let Ok(stream) = incoming.accept().await else {
                        sleep(Duration::from_millis(250)).await;
                        continue;
                    };
                    let Ok(permit) = service.incoming.clone().try_acquire_owned() else {
                        continue;
                    };
                    let handler = service.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = handler.receive(stream, gen).await;
                    });
                }
            });
            s.host = Some(Host {
                addr,
                _listener: job,
                offer: None,
                trusted_tls: None,
            });
        }
        Ok(())
    }

    async fn receive(&self, socket: TcpStream, generation: u64) -> Result<()> {
        let config = {
            let mut s = self.state();
            s.tick();
            ensure!(s.generation == generation, "接入已切换");
            host_tls(&mut s)?
        };
        socket.set_nodelay(true)?;
        let stream = timeout(STEP, TlsAcceptor::from(config).accept(socket)).await??;
        let id = tls_id(stream.get_ref().1.peer_certificates());
        let notify = stream.get_ref().1.alpn_protocol() == Some(NOTIFY_PROTOCOL);
        let mut stream = BufReader::with_capacity(1024, stream);
        let mut wake: Option<Arc<tokio::sync::Notify>> = None;
        let mut active = None;
        let mut attachment = Attachment {
            owner: self,
            member: None,
        };
        loop {
            let req: Request = timeout(
                if attachment.member.is_none() {
                    STEP
                } else {
                    STEP * 2
                },
                async {
                    // Race only a cancel-safe peek, never a partial frame read.
                    // The hint contains no status and never replaces an approval.
                    if let Some(changed) = wake.take() {
                        tokio::select! {
                            biased;
                            ready=stream.fill_buf()=>{ ready?; }
                            _=changed.notified()=> {
                                write_frame(&mut stream,&Response::Changed,FRAME).await?;
                            }
                        }
                    }
                    read_frame(&mut stream, FRAME).await
                },
            )
            .await??;
            let reply = {
                let mut s = self.state();
                if attachment.member.is_none() {
                    s.tick();
                }
                if s.generation != generation || s.host.is_none() {
                    // Preserve a just-issued denial or revocation when a user
                    // closes the window before the peer's next heartbeat.
                    let reason = attachment
                        .member
                        .as_ref()
                        .and_then(|(peer, nonce, epoch)| {
                            s.links
                                .get(peer)
                                .filter(|l| {
                                    l.session == *nonce && l.epoch == *epoch && !l.phase.active()
                                })
                                .map(|l| l.phase)
                        })
                        .unwrap_or(Phase::Closed);
                    Response::End { reason }
                } else {
                    let result = s.accept_frame(id.as_deref(), req, &mut attachment.member)?;
                    if matches!(result, Response::Status { .. }) {
                        if active.is_none() {
                            active = Some(self.transports.subscribe());
                        }
                        if notify {
                            wake = attachment
                                .member
                                .as_ref()
                                .and_then(|(id, _, _)| s.links.get(id))
                                .map(|l| l.changed.clone());
                        }
                    }
                    result
                }
            };
            timeout(STEP, write_frame(&mut stream, &reply, FRAME)).await??;
            #[cfg(test)]
            if matches!(reply, Response::Status { .. })
                && self
                    .drop_next
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(());
            }
            if !matches!(reply, Response::Status { .. }) {
                let _ = timeout(Duration::from_millis(300), stream.shutdown()).await;
                return Ok(());
            }
        }
    }

    pub fn start_link(
        &self,
        invite: Option<Invite>,
        known_id: Option<&str>,
        keep: bool,
    ) -> Result<Joined> {
        let (who, addr, ticket, cert, session, changed, active) = {
            let mut s = self.state();
            s.tick();
            let (who, addr, ticket, cert) = if let Some(i) = invite {
                let cert = decode_cert(&i.cert)?;
                (fingerprint(&cert), Some(i.addr), Some(i.ticket), i.cert)
            } else {
                let who = known_id.context("请选择已互信的设备")?;
                let p = s.me.peers().get(who).ok_or_else(|| {
                    problem(
                        "not_trusted",
                        "check_target",
                        "没有这台设备的互信记录，请核对完整设备标识",
                    )
                })?;
                (who.to_owned(), p.addr, None, p.cert.clone())
            };
            ensure!(who != s.me.id, "无法连接此设备自身");
            if s.pending_revocations.contains(&who) {
                return Err(problem(
                    "revocation_pending",
                    "retry_revocation",
                    "这台设备已被阻止，请在互信设备中重试撤销",
                ));
            }
            if let Some(l) = s.links.get(&who).filter(|l| l.phase.active()) {
                return Ok(Joined {
                    id: who,
                    session: l.session.clone(),
                    reused: true,
                });
            }
            // Check revocation and existing sessions before dial-back details.
            // An incoming peer can be blocked or reusable without an address.
            let addr = addr.ok_or_else(|| {
                problem(
                    "no_address",
                    "ask_peer",
                    "对方没有登记接入地址，请由对方发起",
                )
            })?;
            s.check_limit(&who)?;
            let nonce = token();
            let peer = Peer {
                name: s
                    .me
                    .peers()
                    .get(&who)
                    .map(|v| v.name.clone())
                    .unwrap_or_else(|| "等待对方响应".into()),
                os: String::new(),
                cert: cert.clone(),
                addr: Some(addr),
            };
            let link = Link::new(peer, true, nonce.clone(), keep, addr);
            let changed = link.changed.clone();
            s.presence.remove(&who);
            s.links.insert(who.clone(), link);
            (
                who,
                addr,
                ticket,
                cert,
                nonce,
                changed,
                self.transports.subscribe(),
            )
        };
        let handle = self.clone();
        let result = Joined {
            id: who.clone(),
            session: session.clone(),
            reused: false,
        };
        tokio::spawn(async move {
            let info = Destination {
                who,
                addr,
                session,
                cert,
                changed,
                remember: keep,
                invited: ticket.is_some(),
            };
            handle.maintain(&info, ticket).await;
            drop(active);
        });
        Ok(result)
    }

    pub async fn refresh_presence(&self) {
        // Even a full directory of unreachable peers takes at most 11 timeout
        // intervals on the wire, below the desktop refresh interval.
        const IN_FLIGHT: usize = 12;
        let targets = {
            let mut s = self.state();
            s.tick();
            s.me.peers()
                .iter()
                .filter_map(|(id, peer)| {
                    let addr = peer.addr?;
                    s.presence_target(id, addr)?;
                    Some((id.clone(), addr))
                })
                .collect::<Vec<_>>()
        };
        let mut jobs = tokio::task::JoinSet::new();
        for (id, addr) in targets {
            // Do not create a blocked task and a certificate copy for every row.
            if jobs.len() == IN_FLIGHT {
                jobs.join_next().await;
            }
            if self.state().closing {
                return;
            }
            let node = self.clone();
            jobs.spawn(async move { node.check_presence(id, addr).await });
        }
        while jobs.join_next().await.is_some() {}
    }

    async fn check_presence(&self, id: String, addr: SocketAddrV4) {
        let (cfg, before) = {
            let s = self.state();
            let Some(p) = s.presence_target(&id, addr) else {
                return;
            };
            let Ok(cfg) = against(&s, &p.cert, true) else {
                return;
            };
            (cfg, s.links.get(&id).map(|l| l.session.clone()))
        };
        let online = matches!(
            timeout(STEP, async {
                let mut io = connect(addr, cfg, &id).await?;
                roundtrip(&mut io, Request::Known).await
            })
            .await,
            Ok(Ok(Response::Online))
        );
        let mut s = self.state();
        // A click may have started and already ended a different connection
        // while this probe was in flight. Its old result no longer applies.
        if s.presence_target(&id, addr).is_some()
            && s.links.get(&id).map(|l| &l.session) == before.as_ref()
        {
            s.presence.insert(id, (online, Instant::now()));
        }
    }
}

impl State {
    fn presence_target(&self, id: &str, addr: SocketAddrV4) -> Option<&Peer> {
        if self.closing
            || self.pending_revocations.contains(id)
            || self.links.get(id).is_some_and(|l| l.phase.active())
        {
            return None;
        }
        self.me.peers().get(id).filter(|p| p.addr == Some(addr))
    }
}
struct Destination {
    changed: Arc<tokio::sync::Notify>,
    who: String,
    addr: SocketAddrV4,
    session: String,
    cert: String,
    remember: bool,
    invited: bool,
}

impl Node {
    async fn maintain(&self, d: &Destination, mut invite: Option<String>) {
        let mut resume = false;
        let mut delay = Duration::from_millis(250);
        loop {
            let outcome = self.run_client(d, &mut invite, &mut resume).await;
            let Err(e) = outcome else { return };
            {
                let mut s = self.state();
                let Ok(l) = s.session_mut(&d.who, &d.session) else {
                    return;
                };
                l.expire();
                if !l.phase.active() {
                    return;
                }
                let retry = e.downcast_ref::<std::io::Error>().is_some_and(|err| {
                    use std::io::ErrorKind::*;
                    matches!(
                        err.kind(),
                        ConnectionReset
                            | ConnectionRefused
                            | ConnectionAborted
                            | BrokenPipe
                            | TimedOut
                            | UnexpectedEof
                            | NotConnected
                            | HostUnreachable
                            | NetworkUnreachable
                            | WouldBlock
                    )
                }) || e.downcast_ref::<tokio::time::error::Elapsed>().is_some();
                if !retry {
                    l.end(Phase::Failed, "身份或协议校验失败，请核对设备并重新邀请");
                    return;
                }
                if l.phase == Phase::Ready {
                    delay = Duration::from_millis(250);
                    l.transition(Phase::Recovering);
                }
                if !resume && l.created.elapsed() > Duration::from_secs(10) {
                    l.end(
                        Phase::Failed,
                        "无法连接，请确认对方已开放接入、地址正确且网络可达",
                    );
                    return;
                }
                l.message = if resume {
                    "网络中断，正在恢复"
                } else {
                    "尚未连接，正在重试"
                }
                .into();
            }
            tokio::select! {
                _ = sleep(delay) => (),
                _ = d.changed.notified() => (),
            }
            delay = (delay * 2).min(Duration::from_secs(3));
        }
    }

    fn close_remote(&self, d: &Destination, reason: Phase) {
        let mut s = self.state();
        if s.links
            .get(&d.who)
            .is_none_or(|l| l.session != d.session || !l.phase.active())
        {
            return;
        }
        let text = match reason {
            Phase::Rejected => "对方拒绝了申请",
            Phase::Expired => "邀请已使用或过期，请获取新邀请",
            Phase::Revoked => {
                let _ = s.remove_trust(&d.who);
                "互信已失效，请重新配对"
            }
            _ => "对方已结束会话",
        };
        if let Ok(l) = s.session_mut(&d.who, &d.session) {
            l.end(
                if reason.active() {
                    Phase::Failed
                } else {
                    reason
                },
                text,
            );
        }
    }
    async fn open_session(
        &self,
        d: &Destination,
        invite: &mut Option<String>,
    ) -> Result<Option<ClientStream>> {
        let active = || {
            self.state()
                .session_mut(&d.who, &d.session)
                .is_ok_and(Link::active_now)
        };
        if !active() {
            return Ok(None);
        }
        if let Some(ticket) = invite.as_ref() {
            let (guest, cert) = {
                let s = self.state();
                (against(&s, &d.cert, false)?, s.me.certificate().to_owned())
            };
            let mut io = connect(d.addr, guest, &d.who).await?;
            match roundtrip(
                &mut io,
                Request::Enroll {
                    ticket: ticket.clone(),
                    cert,
                },
            )
            .await?
            {
                Response::Registered => {
                    *invite = None;
                }
                Response::End { reason } => {
                    self.close_remote(d, reason);
                    return Ok(None);
                }
                _ => bail!("邀请响应不正确"),
            }
            if !active() {
                return Ok(None);
            }
        }
        let cfg = against(&self.state(), &d.cert, true)?;
        Ok(Some(connect(d.addr, cfg, &d.who).await?))
    }

    async fn run_client(
        &self,
        d: &Destination,
        invite: &mut Option<String>,
        resume: &mut bool,
    ) -> Result<()> {
        // Enrollment and authenticated connect use separate sockets. Cancel
        // either handshake immediately when this exact session is closed.
        let opening = self.open_session(d, invite);
        tokio::pin!(opening);
        let mut io = loop {
            tokio::select! {
                result = &mut opening => match result? {
                    Some(io) => break io,
                    None => return Ok(()),
                },
                _ = d.changed.notified() => {
                    if !self.state().session_mut(&d.who, &d.session)?.active_now() {
                        return Ok(());
                    }
                }
            }
        };
        let notify = io.get_ref().get_ref().1.alpn_protocol() == Some(NOTIFY_PROTOCOL);
        let local_name = {
            let mut s = self.state();
            if !s.session_mut(&d.who, &d.session)?.active_now() {
                return Ok(());
            }
            s.me.name().to_owned()
        };
        let mut req = Request::Begin {
            session: d.session.clone(),
            name: local_name,
            os: std::env::consts::OS.into(),
            remember: d.remember,
            resume: *resume,
            with_invite: d.invited,
        };
        loop {
            let sent = Instant::now();
            let reply = roundtrip(&mut io, req).await?;
            let (phase, permanent, name, os, signal) = match reply {
                Response::Status {
                    phase,
                    remember,
                    name,
                    os,
                    signal,
                } if matches!(phase, Phase::Ready | Phase::Pending) => {
                    (phase, remember, name, os, signal)
                }
                Response::Draining if !*resume => {
                    return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock).into());
                }
                Response::End { reason } => {
                    self.close_remote(d, reason);
                    return Ok(());
                }
                _ => bail!("未知会话状态"),
            };
            check_name(&name)?;
            ensure!(
                matches!(os.as_str(), "windows" | "linux") && (!permanent || d.remember),
                "协作范围不符"
            );
            *resume = true;
            let mut undo_grant = false;
            let current = {
                let mut s = self.state();
                if let Ok(l) = s.session_mut(&d.who, &d.session) {
                    if l.active_now() {
                        // Update only authenticated labels. The certificate and address
                        // still come from the original invitation or trusted directory.
                        let changed = l.node.name != name || l.node.os != os;
                        if changed {
                            l.node.name = name;
                            l.node.os = os;
                        }
                        if phase == Phase::Ready && permanent && (!l.permanent || changed) {
                            let peer = l.node.clone();
                            let known = s.me.peers().contains_key(&d.who);
                            if s.me.trust(&d.who, peer).is_err() {
                                if known {
                                    s.status = "设备信息未保存，请检查本机数据目录".into();
                                } else {
                                    // The host already saved this first approval. Use the
                                    // existing session-bound revocation, never a plain close.
                                    undo_grant = true;
                                    s.session_mut(&d.who, &d.session)?
                                        .end(Phase::Failed, "未能保存互信，请检查设备数量和数据目录，并请对方核对互信记录");
                                }
                            }
                        }
                        let link = s.session_mut(&d.who, &d.session)?;
                        if link.phase.active() {
                            link.transition(phase);
                            link.latency = Some(sent.elapsed().as_millis() as u64);
                            link.permanent = permanent;
                            link.receive_signal(signal);
                            link.seen = Instant::now();
                            link.message.clear();
                        }
                    }
                    true
                } else {
                    false
                }
            };
            let delay = match (notify, phase) {
                (true, Phase::Pending) => Duration::from_secs(1),
                (true, _) => IDLE_BEAT,
                (false, Phase::Pending) => Duration::from_millis(300),
                (false, _) => BEAT,
            };
            if current && !undo_grant {
                tokio::select! {
                    _ = sleep(delay) => (),
                    _ = d.changed.notified() => (),
                    // Leave the hint in the buffer. roundtrip consumes it before
                    // reading the authoritative reply to Update or Leave.
                    ready=io.fill_buf(), if notify=> {
                        if ready?.is_empty(){return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());}
                    }
                }
            }
            let (status, signal) = {
                let mut s = self.state();
                match s.session_mut(&d.who, &d.session) {
                    Ok(l) => {
                        l.expire();
                        (l.phase, l.sent)
                    }
                    Err(_) => (Phase::Closed, Signal::None),
                }
            };
            if !status.active() {
                let _ = roundtrip(
                    &mut io,
                    Request::Leave {
                        forget: undo_grant || status == Phase::Revoked,
                    },
                )
                .await;
                return Ok(());
            }
            req = Request::Update { signal };
        }
    }
}

impl State {
    fn accept_frame(
        &mut self,
        id: Option<&str>,
        req: Request,
        member: &mut Option<(String, String, u64)>,
    ) -> Result<Response> {
        if member.is_none() {
            if let Request::Enroll { ticket, cert } = req {
                let id = fingerprint(&decode_cert(&cert)?);
                let Some(offer) = self.host.as_mut().and_then(|h| h.offer.as_mut()) else {
                    return Ok(Response::End {
                        reason: Phase::Expired,
                    });
                };
                if id == self.me.id
                    || self.pending_revocations.contains(&id)
                    || ticket != offer.ticket
                    || offer.candidate.as_ref().is_some_and(|c| c != &cert)
                {
                    return Ok(Response::End {
                        reason: Phase::Expired,
                    });
                }
                offer.candidate = Some(cert);
                return Ok(Response::Registered);
            }
            let Some(id) = id else {
                return Ok(Response::End {
                    reason: Phase::Revoked,
                });
            };
            if self.pending_revocations.contains(id) {
                return Ok(Response::End {
                    reason: Phase::Revoked,
                });
            }
            if matches!(req, Request::Known) {
                return Ok(if self.me.peers().contains_key(id) {
                    Response::Online
                } else {
                    Response::End {
                        reason: Phase::Revoked,
                    }
                });
            }
            let Request::Begin {
                session,
                name,
                os,
                remember,
                resume,
                with_invite,
            } = req
            else {
                bail!("不支持的请求")
            };
            check_name(&name)?;
            ensure!(
                session.len() == 32 && matches!(os.as_str(), "linux" | "windows"),
                "无效会话"
            );
            if let Some(l) = self
                .links
                .get_mut(id)
                .filter(|l| l.session == session && !l.outbound)
            {
                if !l.phase.active() {
                    return Ok(Response::End { reason: l.phase });
                }
                if l.phase == Phase::Recovering {
                    l.transition(Phase::Ready)
                }
                l.epoch = l.epoch.wrapping_add(1);
                l.attached = true;
                l.seen = Instant::now();
                *member = Some((id.into(), session, l.epoch));
            } else {
                if resume {
                    return Ok(Response::End {
                        reason: Phase::Closed,
                    });
                }
                if let Some(old) = self.links.get(id).filter(|l| l.phase.active()) {
                    let known = self.me.peers().contains_key(id);
                    let interrupted =
                        !old.outbound && !old.attached && old.phase == Phase::Recovering;
                    let simultaneous =
                        old.outbound && old.phase == Phase::Connecting && id < self.me.id.as_str();
                    if !(known && (interrupted || simultaneous)) {
                        return Ok(Response::Draining);
                    }
                }
                self.check_limit(id)?;
                let known = self.me.peers().get(id);
                let host = self.host.as_mut().context("本机未开放接入")?;
                let cert = if with_invite {
                    let Some(cert) = host.offer.as_ref().and_then(|o| o.candidate.clone()) else {
                        return Ok(Response::End {
                            reason: Phase::Expired,
                        });
                    };
                    if fingerprint(&decode_cert(&cert)?) != id {
                        return Ok(Response::End {
                            reason: Phase::Rejected,
                        });
                    }
                    host.offer = None;
                    cert
                } else if let Some(saved) = known {
                    saved.cert.clone()
                } else {
                    return Ok(Response::End {
                        reason: Phase::Revoked,
                    });
                };
                let peer = Peer {
                    name,
                    os,
                    cert,
                    addr: None,
                };
                let mut l = Link::new(peer, false, session.clone(), remember, host.addr);
                l.attached = true;
                let admitted = known.is_some();
                if admitted {
                    // Update only a previously trusted peer, preserving its dial-back
                    // address. A changed display name is never an identity.
                    if self.me.trust(id, l.node.clone()).is_err() {
                        self.status = "无法保存设备的新名称，请检查本机目录".into();
                    }
                }
                self.presence.remove(id);
                l.transition(if admitted {
                    Phase::Ready
                } else {
                    Phase::Pending
                });
                l.permanent = admitted && remember;
                *member = Some((id.into(), session, 0));
                self.links.insert(id.into(), l);
            }
        } else {
            let (peer, session, epoch) = member.as_ref().context("会话不可用")?;
            let Some(l) = self
                .links
                .get_mut(peer)
                .filter(|l| l.session == *session && l.epoch == *epoch)
            else {
                return Ok(Response::End {
                    reason: Phase::Closed,
                });
            };
            if !l.active_now() {
                return Ok(Response::End { reason: l.phase });
            }
            match req {
                Request::Leave { forget } => {
                    let reason = if forget {
                        Phase::Revoked
                    } else {
                        Phase::Closed
                    };
                    l.end(reason, "");
                    if forget {
                        let _ = self.remove_trust(peer);
                    }
                    return Ok(Response::End { reason });
                }
                Request::Update { signal } => {
                    l.seen = Instant::now();
                    if l.phase == Phase::Recovering {
                        l.transition(Phase::Ready)
                    }
                    if l.phase == Phase::Ready {
                        l.receive_signal(signal);
                    }
                }
                _ => bail!("会话中不支持此请求"),
            }
        }
        let (peer, session, _) = member.as_ref().context("会话不可用")?;
        let l = self
            .links
            .get(peer)
            .filter(|l| l.session == *session)
            .context("会话已关闭")?;
        Ok(Response::Status {
            phase: l.phase,
            remember: l.permanent,
            name: self.me.name().into(),
            os: std::env::consts::OS.into(),
            signal: l.sent,
        })
    }
}
