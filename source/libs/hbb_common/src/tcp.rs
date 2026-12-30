use crate::{bail, bytes_codec::BytesCodec, ResultType, config::Socks5Server, proxy::Proxy};
use anyhow::Context as AnyhowCtx;
use bytes::{Buf, Bytes, BytesMut};
use futures::{FutureExt, Sink, SinkExt, StreamExt};
use protobuf::Message;
use sodiumoxide::crypto::{
    box_, generichash,
    secretbox::{self, Key, Nonce},
};
use std::{
    collections::VecDeque,
    io::{self, Error, ErrorKind},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ops::{Deref, DerefMut},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{lookup_host, TcpListener, TcpSocket, ToSocketAddrs},
};
use tokio_socks::IntoTargetAddr;
use tokio_util::codec::{Decoder, Framed, FramedRead, FramedWrite};

pub trait TcpStreamTrait: AsyncRead + AsyncWrite + Unpin {
    #[cfg(target_os = "linux")]
    fn native_tcp_endpoints(&self) -> Option<(SocketAddr, SocketAddr)>
    where
        Self: 'static;
}
pub struct DynTcpStream(pub Box<dyn TcpStreamTrait + Send + Sync>);

/// The newest key exchange version this build speaks. Version 0 is the original scheme, and
/// what an absent field means: one key for both directions. Version 1 splits the exchanged key
/// into one per direction, the way Noise splits its cipher states after the handshake, binds
/// the handshake transcript into both, and keeps the nonce layout.
pub const KX_VERSION_LATEST: u32 = 1;

/// Prefix of what the server signs as `KxParams`. The same key signs other messages, and a
/// protobuf carries no type of its own, so the prefix is what keeps them apart.
pub const KX_PARAMS_DOMAIN: &[u8] = b"rdkx-params";

/// The version to run against a peer that advertised `advertised`: the highest both sides
/// support.
#[inline]
pub fn kx_version_for(advertised: u32) -> u32 {
    advertised.min(KX_VERSION_LATEST)
}

const KX_SPLIT_CONTEXT: &[u8] = b"rdkx-spl";
const KX_SPLIT_INITIATOR: u8 = 1;
const KX_SPLIT_RESPONDER: u8 = 2;

/// What both sides saw during the key exchange, each from its own side of the wire, mixed
/// into the split keys.
pub struct KxTranscript<'a> {
    /// The ephemeral public key of the side that sent the sealed key.
    pub initiator_pk: &'a [u8],
    /// The ephemeral public key the sealed key was sealed to.
    pub responder_pk: &'a [u8],
    /// The version the responder advertised: what it sent, what the initiator received.
    pub advertised: u32,
    /// The version the initiator picked.
    pub picked: u32,
}

/// The sending key, the send and receive counters, and the receiving key where it differs.
#[derive(Clone)]
pub struct Encrypt(pub Key, pub u64, pub u64, Option<Key>);

pub struct FramedStream(
    pub Framed<DynTcpStream, BytesCodec>,
    pub SocketAddr,
    pub Option<Encrypt>,
    pub u64,
);

pub struct FramedStreamReader {
    reader: FramedRead<tokio::io::ReadHalf<DynTcpStream>, BytesCodec>,
    prefetched: VecDeque<Result<BytesMut, Error>>,
    addr: SocketAddr,
    encrypt: Option<Encrypt>,
}

pub struct FramedStreamWriter {
    writer: FramedWrite<tokio::io::WriteHalf<DynTcpStream>, BytesCodec>,
    encrypt: Option<Encrypt>,
    send_timeout: u64,
}

impl FramedStream {
    pub fn into_split(self) -> (FramedStreamReader, FramedStreamWriter) {
        let mut parts = self.0.into_parts();
        let mut read_codec = parts.codec;
        let write_codec = parts.codec;
        // `FramedRead::new` starts with `is_readable = false`, so assigning to
        // `read_buffer_mut()` leaves already-complete pipelined frames stuck until
        // another network read arrives. Drain all complete frames eagerly first.
        let mut prefetched = VecDeque::new();
        while !parts.read_buf.is_empty() {
            match read_codec.decode(&mut parts.read_buf) {
                Ok(Some(frame)) => prefetched.push_back(Ok(frame)),
                Ok(None) => break,
                Err(err) => {
                    prefetched.push_back(Err(err));
                    break;
                }
            }
        }
        let (read_half, write_half) = tokio::io::split(parts.io);
        let mut reader = FramedRead::new(read_half, read_codec);
        *reader.read_buffer_mut() = parts.read_buf;
        let mut writer = FramedWrite::new(write_half, write_codec);
        *writer.write_buffer_mut() = parts.write_buf;
        let (tx_enc, rx_enc) = match self.2 {
            Some(enc) => {
                let (tx, rx) = enc.split();
                (Some(tx), Some(rx))
            }
            None => (None, None),
        };
        (
            FramedStreamReader {
                reader,
                prefetched,
                addr: self.1,
                encrypt: rx_enc,
            },
            FramedStreamWriter {
                writer,
                encrypt: tx_enc,
                send_timeout: self.3,
            },
        )
    }
}

impl FramedStreamReader {
    #[inline]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    #[inline]
    pub fn is_secured(&self) -> bool {
        self.encrypt.is_some()
    }

    #[inline]
    pub fn set_max_packet_length(&mut self, n: usize) {
        self.reader.decoder_mut().set_max_packet_length(n);
    }

    #[inline]
    pub async fn next(&mut self) -> Option<Result<BytesMut, Error>> {
        let mut res = match self.prefetched.pop_front() {
            Some(item) => Some(item),
            None => self.reader.next().await,
        };
        if let Some(key) = self.encrypt.as_mut() {
            if let Some(Ok(bytes)) = res.as_mut() {
                if let Err(err) = key.dec(bytes) {
                    return Some(Err(err));
                }
            }
        }
        res
    }

    #[inline]
    pub async fn next_timeout(&mut self, ms: u64) -> Option<Result<BytesMut, Error>> {
        super::timeout(ms, self.next()).await.ok().flatten()
    }
}

impl FramedStreamWriter {
    #[inline]
    pub fn set_send_timeout(&mut self, ms: u64) {
        self.send_timeout = ms;
    }

    #[inline]
    pub async fn send(&mut self, msg: &impl Message) -> ResultType<()> {
        self.send_raw(msg.write_to_bytes()?).await
    }

    #[inline]
    pub async fn send_raw(&mut self, mut msg: Vec<u8>) -> ResultType<()> {
        if let Some(key) = self.encrypt.as_mut() {
            msg = key.enc_in_place(msg);
        }
        self.send_bytes(Bytes::from(msg)).await
    }

    #[inline]
    pub async fn send_bytes(&mut self, bytes: Bytes) -> ResultType<()> {
        if self.send_timeout > 0 {
            super::timeout(self.send_timeout, self.writer.send(bytes)).await??;
        } else {
            self.writer.send(bytes).await?;
        }
        Ok(())
    }
}

impl Deref for FramedStream {
    type Target = Framed<DynTcpStream, BytesCodec>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for FramedStream {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Deref for DynTcpStream {
    type Target = Box<dyn TcpStreamTrait + Send + Sync>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for DynTcpStream {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

fn order_happy_eyeballs(mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    if addrs.len() <= 2 {
        addrs.dedup();
        return addrs;
    }
    // Preserve resolver priority. Repeating a candidate consumes a dial slot and
    // can otherwise delay the only reachable address until the deadline.
    let mut seen = std::collections::HashSet::with_capacity(addrs.len());
    addrs.retain(|addr| seen.insert(*addr));
    let first_is_v4 = addrs[0].is_ipv4();
    let (mut primary, mut secondary): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.into_iter().partition(|a| a.is_ipv4() == first_is_v4);
    let mut out = Vec::with_capacity(primary.len() + secondary.len());
    let mut p = primary.drain(..);
    let mut s = secondary.drain(..);
    loop {
        match (p.next(), s.next()) {
            (Some(a), Some(b)) => {
                out.push(a);
                out.push(b);
            }
            (Some(a), None) => {
                out.push(a);
                out.extend(p);
                break;
            }
            (None, Some(b)) => {
                out.push(b);
                out.extend(s);
                break;
            }
            (None, None) => break,
        }
    }
    out
}

async fn dial_tcp_candidate(
    remote_addr: SocketAddr,
    local_addr: Option<SocketAddr>,
) -> io::Result<(tokio::net::TcpStream, SocketAddr)> {
    let local = local_addr
        .unwrap_or_else(|| crate::config::Config::get_any_listen_addr(remote_addr.is_ipv4()));
    let socket = new_socket(local, true)?;
    let stream = socket.connect(remote_addr).await?;
    let addr = stream.local_addr()?;
    Ok((stream, addr))
}

pub fn configure_tcp_keepalive(stream: &tokio::net::TcpStream) {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stream.as_raw_fd();
        unsafe {
            let yes: libc::c_int = 1;
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                (&yes as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            #[cfg(any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "ios"
            ))]
            let idle: libc::c_int = 30;
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPIDLE,
                    (&idle as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                let user_timeout_ms: libc::c_uint = 45_000;
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_USER_TIMEOUT,
                    (&user_timeout_ms as *const libc::c_uint).cast(),
                    std::mem::size_of::<libc::c_uint>() as libc::socklen_t,
                );
            }
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            let _ = libc::setsockopt(
                fd,
                libc::IPPROTO_TCP,
                libc::TCP_KEEPALIVE,
                (&idle as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            #[cfg(any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "ios"
            ))]
            {
                let intvl: libc::c_int = 10;
                let cnt: libc::c_int = 3;
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPINTVL,
                    (&intvl as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPCNT,
                    (&cnt as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
    }
    #[cfg(not(unix))]
    let _ = stream;
}

pub(crate) fn new_socket(addr: std::net::SocketAddr, reuse: bool) -> Result<TcpSocket, std::io::Error> {
    let socket = match addr {
        std::net::SocketAddr::V4(..) => TcpSocket::new_v4()?,
        std::net::SocketAddr::V6(..) => TcpSocket::new_v6()?,
    };
    if reuse {
        // windows has no reuse_port, but its reuse_address
        // almost equals to unix's reuse_port + reuse_address,
        // though may introduce nondeterministic behavior
        // illumos has no support for SO_REUSEPORT
        #[cfg(all(unix, not(target_os = "illumos")))]
        socket.set_reuseport(true).ok();
        socket.set_reuseaddr(true).ok();
    }
    socket.bind(addr)?;
    Ok(socket)
}

impl FramedStream {
    pub async fn new<T: ToSocketAddrs + std::fmt::Display>(
        remote_addr: T,
        local_addr: Option<SocketAddr>,
        ms_timeout: u64,
    ) -> ResultType<Self> {
        let (stream, addr) = Self::dial_socket(remote_addr, local_addr, ms_timeout).await?;
        configure_tcp_keepalive(&stream);
        Ok(Self(
            Framed::new(DynTcpStream(Box::new(stream)), BytesCodec::new()),
            addr,
            None,
            0,
        ))
    }

    // The same address selection and local binding apply to a proxy endpoint.
    // In that case only the proxy authority is resolved here.
    pub(crate) async fn dial_socket<T: ToSocketAddrs + std::fmt::Display>(
        remote_addr: T,
        local_addr: Option<SocketAddr>,
        ms_timeout: u64,
    ) -> ResultType<(tokio::net::TcpStream, SocketAddr)> {
        let started = tokio::time::Instant::now();
        let total_budget = std::time::Duration::from_millis(ms_timeout.max(1));
        let deadline = started + total_budget;
        let with_destination = |error: io::Error| {
            let context = format!("Failed to connect to {remote_addr}: {error}");
            anyhow::Error::new(error).context(context)
        };
        let resolved: Vec<SocketAddr> = tokio::time::timeout_at(deadline, lookup_host(&remote_addr))
            .await
            .map_err(|_| with_destination(ErrorKind::TimedOut.into()))?
            .map_err(&with_destination)?
            .collect();
        let (stream, addr) = Self::dial_resolved(resolved, local_addr, deadline)
            .await
            .map_err(with_destination)?;
        stream.set_nodelay(true).ok();
        Ok((stream, addr))
    }

    async fn dial_resolved(
        mut resolved: Vec<SocketAddr>,
        local_addr: Option<SocketAddr>,
        deadline: tokio::time::Instant,
    ) -> io::Result<(tokio::net::TcpStream, SocketAddr)> {
        if let Some(local) = local_addr {
            resolved.retain(|addr| addr.is_ipv4() == local.is_ipv4());
        }
        if resolved.is_empty() {
            return Err(ErrorKind::AddrNotAvailable.into());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        let ordered = order_happy_eyeballs(resolved);
        if ordered.len() == 1 {
            return tokio::time::timeout_at(deadline, dial_tcp_candidate(ordered[0], local_addr))
                .await
                .map_err(|_| Error::from(ErrorKind::TimedOut))?;
        }
        // DNS uses the same deadline. Leave time for the other address family
        // even when resolution consumed most of a short connection budget.
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let stagger = std::time::Duration::from_millis(250).min(remaining / 2);
        let mut iter = ordered.into_iter();
        let mut inflight = futures::stream::FuturesUnordered::new();
        let mut next_dial_at = None;
        if let Some(first) = iter.next() {
            inflight.push(dial_tcp_candidate(first, local_addr));
            if iter.len() > 0 {
                next_dial_at = Some(tokio::time::Instant::now() + stagger);
            }
        }
        loop {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let sleep_deadline = next_dial_at.map_or(deadline, |t| t.min(deadline));
            let timer = tokio::time::sleep_until(sleep_deadline);
            tokio::select! {
                _ = timer => {
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    if let Some(next_addr) = iter.next() {
                        inflight.push(dial_tcp_candidate(next_addr, local_addr));
                        next_dial_at = (iter.len() > 0).then(|| tokio::time::Instant::now() + stagger);
                    } else {
                        next_dial_at = None;
                    }
                }
                res = inflight.next(), if !inflight.is_empty() => {
                    match res {
                        Some(Ok(pair)) => return Ok(pair),
                        Some(Err(error)) => {
                            if let Some(next_addr) = iter.next() {
                                inflight.push(dial_tcp_candidate(next_addr, local_addr));
                                next_dial_at = (iter.len() > 0).then(|| tokio::time::Instant::now() + stagger);
                            } else if inflight.is_empty() {
                                return Err(error);
                            }
                        }
                        None => {
                            if iter.len() == 0 {
                                break;
                            }
                        }
                    }
                }
            }
        }
        Err(ErrorKind::TimedOut.into())
    }

    pub async fn connect<'t, T>(
        target: T,
        local_addr: Option<SocketAddr>,
        proxy_conf: &Socks5Server,
        ms_timeout: u64,
    ) -> ResultType<Self>
    where
        T: IntoTargetAddr<'t>,
    {
        let proxy = Proxy::from_conf(proxy_conf, Some(ms_timeout))?;
        proxy.connect::<T>(target, local_addr).await
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.1
    }

    #[cfg(target_os = "linux")]
    pub fn tcp_endpoints(&self) -> Option<(SocketAddr, SocketAddr)> {
        self.0.get_ref().0.as_ref().native_tcp_endpoints()
    }

    pub fn set_send_timeout(&mut self, ms: u64) {
        self.3 = ms;
    }

    pub fn from(stream: impl TcpStreamTrait + Send + Sync + 'static, addr: SocketAddr) -> Self {
        Self(
            Framed::new(DynTcpStream(Box::new(stream)), BytesCodec::new()),
            addr,
            None,
            0,
        )
    }

    pub fn set_raw(&mut self) {
        self.0.codec_mut().set_raw();
        self.2 = None;
    }

    pub fn is_secured(&self) -> bool {
        self.2.is_some()
    }

    #[inline]
    pub async fn send(&mut self, msg: &impl Message) -> ResultType<()> {
        self.send_raw(msg.write_to_bytes()?).await
    }

    #[inline]
    pub async fn send_raw(&mut self, msg: Vec<u8>) -> ResultType<()> {
        let frame = self.seal_frame(msg);
        self.send_bytes(frame).await
    }

    fn seal_frame(&mut self, mut msg: Vec<u8>) -> Bytes {
        if let Some(key) = self.2.as_mut() {
            msg = key.enc_in_place(msg);
        }
        Bytes::from(msg)
    }

    /// Submit exactly one complete frame. A false result means that its remaining
    /// bytes belong to Framed and the caller must drive next_during_flush under
    /// the original write deadline before starting the next frame.
    pub async fn start_frame(&mut self, msg: &impl Message) -> ResultType<bool> {
        if !self.0.write_buffer().is_empty() {
            // A previous non-video write may have timed out: never append an
            // indefinite backlog or encode a second time on a partial flush.
            self.send(msg).await?;
            return Ok(true);
        }
        let frame = self.seal_frame(msg.write_to_bytes()?);
        self.0.feed(frame).await?;
        Ok(self.0.flush().now_or_never().transpose()?.is_some())
    }

    /// None = drained. Only the flush is resumed after an input or a timer;
    /// Framed retains all partially read and written bytes across cancellation.
    pub async fn next_during_flush(
        &mut self,
        read_permit: impl std::future::Future<Output = ()>,
    ) -> io::Result<Option<BytesMut>> {
        let mut permit = std::pin::pin!(read_permit);
        let mut can_read = false;
        std::future::poll_fn(|cx| {
            if let Poll::Ready(done) = Pin::new(&mut self.0).poll_flush(cx) {
                return Poll::Ready(done.map(|()| None));
            }
            // Receiving backpressure must not prevent a partial write from draining.
            if !can_read {
                std::task::ready!(permit.as_mut().poll(cx));
                can_read = true;
            }
            match self.0.poll_next_unpin(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(Some(bytes)) => {
                    Poll::Ready(bytes.and_then(|v| self.open_frame(v)).map(Some))
                }
                Poll::Ready(None) => Poll::Ready(Err(ErrorKind::ConnectionReset.into())),
            }
        })
        .await
    }

    #[inline]
    pub async fn send_bytes(&mut self, bytes: Bytes) -> ResultType<()> {
        if self.3 > 0 {
            super::timeout(self.3, self.0.send(bytes)).await??;
        } else {
            self.0.send(bytes).await?;
        }
        Ok(())
    }

    #[inline]
    pub async fn next(&mut self) -> Option<Result<BytesMut, Error>> {
        self.0
            .next()
            .await
            .map(|r| r.and_then(|bytes| self.open_frame(bytes)))
    }

    fn open_frame(&mut self, mut bytes: BytesMut) -> io::Result<BytesMut> {
        if let Some(key) = self.2.as_mut() {
            key.dec(&mut bytes)?;
        }
        Ok(bytes)
    }

    #[inline]
    pub async fn next_timeout(&mut self, ms: u64) -> Option<Result<BytesMut, Error>> {
        if let Ok(res) = super::timeout(ms, self.next()).await {
            res
        } else {
            None
        }
    }

    pub fn set_key(&mut self, key: Key) {
        self.2 = Some(Encrypt::new(key));
    }

    pub fn set_key_split(
        &mut self,
        key: Key,
        is_initiator: bool,
        t: &KxTranscript,
    ) -> ResultType<()> {
        self.2 = Some(Encrypt::new_split(key, is_initiator, t)?);
        Ok(())
    }

    fn get_nonce(seqnum: u64) -> Nonce {
        let mut nonce = Nonce([0u8; secretbox::NONCEBYTES]);
        nonce.0[..std::mem::size_of_val(&seqnum)].copy_from_slice(&seqnum.to_le_bytes());
        nonce
    }
}

const DEFAULT_BACKLOG: u32 = 128;

pub async fn new_listener<T: ToSocketAddrs>(addr: T, reuse: bool) -> ResultType<TcpListener> {
    if !reuse {
        Ok(TcpListener::bind(addr).await?)
    } else {
        let addr = lookup_host(&addr)
            .await?
            .next()
            .context("could not resolve to any address")?;
        new_socket(addr, true)?
            .listen(DEFAULT_BACKLOG)
            .map_err(anyhow::Error::msg)
    }
}

pub async fn listen_any(port: u16) -> ResultType<TcpListener> {
    if let Ok(mut socket) = TcpSocket::new_v6() {
        #[cfg(unix)]
        {
            // illumos has no support for SO_REUSEPORT
            #[cfg(not(target_os = "illumos"))]
            socket.set_reuseport(true).ok();
            socket.set_reuseaddr(true).ok();
            use std::os::unix::io::{FromRawFd, IntoRawFd};
            let raw_fd = socket.into_raw_fd();
            let sock2 = unsafe { socket2::Socket::from_raw_fd(raw_fd) };
            sock2.set_only_v6(false).ok();
            socket = unsafe { TcpSocket::from_raw_fd(sock2.into_raw_fd()) };
        }
        #[cfg(windows)]
        {
            use std::os::windows::prelude::{FromRawSocket, IntoRawSocket};
            let raw_socket = socket.into_raw_socket();
            let sock2 = unsafe { socket2::Socket::from_raw_socket(raw_socket) };
            sock2.set_only_v6(false).ok();
            socket = unsafe { TcpSocket::from_raw_socket(sock2.into_raw_socket()) };
        }
        if socket
            .bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port))
            .is_ok()
        {
            if let Ok(l) = socket.listen(DEFAULT_BACKLOG) {
                return Ok(l);
            }
        }
    }
    Ok(new_socket(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port),
        true,
    )?
    .listen(DEFAULT_BACKLOG)?)
}

impl Unpin for DynTcpStream {}

impl AsyncRead for DynTcpStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.0), cx, buf)
    }
}

impl AsyncWrite for DynTcpStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        AsyncWrite::poll_write(Pin::new(&mut self.0), cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_flush(Pin::new(&mut self.0), cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        AsyncWrite::poll_shutdown(Pin::new(&mut self.0), cx)
    }
}

impl<R: AsyncRead + AsyncWrite + Unpin> TcpStreamTrait for R {
    #[cfg(target_os = "linux")]
    fn native_tcp_endpoints(&self) -> Option<(SocketAddr, SocketAddr)>
    where
        Self: 'static,
    {
        // Proxy wrappers and KCP share this framing but have different routes.
        let tcp = (self as &dyn std::any::Any).downcast_ref::<tokio::net::TcpStream>()?;
        Some((tcp.local_addr().ok()?, tcp.peer_addr().ok()?))
    }
}

impl Encrypt {
    pub fn new(key: Key) -> Self {
        Self(key, 0, 0, None)
    }

    /// Version 1: the initiator, the side that sent the sealed key, sends under one subkey and
    /// receives under the other; the responder the reverse.
    pub fn new_split(key: Key, is_initiator: bool, t: &KxTranscript) -> ResultType<Self> {
        let initiator = Self::derive_subkey(&key, KX_SPLIT_INITIATOR, t)?;
        let responder = Self::derive_subkey(&key, KX_SPLIT_RESPONDER, t)?;
        Ok(if is_initiator {
            Self(initiator, 0, 0, Some(responder))
        } else {
            Self(responder, 0, 0, Some(initiator))
        })
    }

    fn derive_subkey(key: &Key, direction: u8, t: &KxTranscript) -> ResultType<Key> {
        if t.initiator_pk.len() != box_::PUBLICKEYBYTES
            || t.responder_pk.len() != box_::PUBLICKEYBYTES
        {
            bail!("key exchange transcript has a public key of the wrong length");
        }
        let failed = |_| anyhow::anyhow!("key derivation failed");
        let mut h =
            generichash::State::new(Some(secretbox::KEYBYTES), Some(&key.0)).map_err(failed)?;
        for part in [
            KX_SPLIT_CONTEXT,
            &[direction],
            &t.advertised.to_le_bytes(),
            &t.picked.to_le_bytes(),
            t.initiator_pk,
            t.responder_pk,
        ] {
            h.update(part).map_err(failed)?;
        }
        let mut subkey = [0u8; secretbox::KEYBYTES];
        subkey.copy_from_slice(h.finalize().map_err(failed)?.as_ref());
        Ok(Key(subkey))
    }

    #[inline]
    pub fn split(self) -> (Self, Self) {
        let Self(send_key, send_seq, recv_seq, recv_key) = self;
        let rx_key = recv_key.unwrap_or_else(|| send_key.clone());
        let tx = Self(send_key, send_seq, 0, None);
        let rx = Self(rx_key, 0, recv_seq, None);
        (tx, rx)
    }

    pub fn dec(&mut self, bytes: &mut BytesMut) -> Result<(), Error> {
        if bytes.len() <= 1 {
            return Ok(());
        }
        if bytes.len() < secretbox::MACBYTES {
            return Err(Error::new(ErrorKind::Other, "decryption error"));
        }
        self.2 += 1;
        let nonce = FramedStream::get_nonce(self.2);
        let tag = secretbox::Tag::from_slice(&bytes[..secretbox::MACBYTES])
            .ok_or_else(|| Error::new(ErrorKind::Other, "decryption error"))?;
        bytes.advance(secretbox::MACBYTES);
        match secretbox::open_detached(
            bytes.as_mut(),
            &tag,
            &nonce,
            self.3.as_ref().unwrap_or(&self.0),
        ) {
            Ok(()) => Ok(()),
            Err(()) => Err(Error::new(ErrorKind::Other, "decryption error")),
        }
    }

    pub fn enc(&mut self, data: &[u8]) -> Vec<u8> {
        self.1 += 1;
        let nonce = FramedStream::get_nonce(self.1);
        secretbox::seal(&data, &nonce, &self.0)
    }

    pub fn enc_in_place(&mut self, mut data: Vec<u8>) -> Vec<u8> {
        self.1 += 1;
        let nonce = FramedStream::get_nonce(self.1);
        let len = data.len();
        data.resize(len + secretbox::MACBYTES, 0);
        data.copy_within(..len, secretbox::MACBYTES);
        let tag = secretbox::seal_detached(&mut data[secretbox::MACBYTES..], &nonce, &self.0);
        data[..secretbox::MACBYTES].copy_from_slice(tag.as_ref());
        data
    }

    pub fn decode(
        symmetric_data: &[u8],
        their_pk_b: &[u8],
        our_sk_b: &box_::SecretKey,
    ) -> ResultType<Key> {
        if their_pk_b.len() != box_::PUBLICKEYBYTES {
            anyhow::bail!("Handshake failed: pk length {}", their_pk_b.len());
        }
        let nonce = box_::Nonce([0u8; box_::NONCEBYTES]);
        let mut pk_ = [0u8; box_::PUBLICKEYBYTES];
        pk_[..].copy_from_slice(their_pk_b);
        let their_pk_b = box_::PublicKey(pk_);
        let symmetric_key = box_::open(symmetric_data, &nonce, &their_pk_b, &our_sk_b)
            .map_err(|_| anyhow::anyhow!("Handshake failed: box decryption failure"))?;
        if symmetric_key.len() != secretbox::KEYBYTES {
            anyhow::bail!("Handshake failed: invalid secret key length from peer");
        }
        let mut key = [0u8; secretbox::KEYBYTES];
        key[..].copy_from_slice(&symmetric_key);
        Ok(Key(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn endpoint_dial_skips_refused_address_and_preserves_local_binding() {
        let refused = TcpSocket::new_v4().unwrap();
        refused.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let ready = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addresses = vec![refused.local_addr().unwrap(), ready.local_addr().unwrap()];
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        let (stream, addr) = FramedStream::dial_resolved(
            addresses.clone(),
            Some("127.0.0.1:0".parse().unwrap()),
            deadline,
        )
        .await
        .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), ready.local_addr().unwrap());
        assert_eq!(addr, stream.local_addr().unwrap());
        #[cfg(target_os = "linux")]
        {
            let tcp = FramedStream::from(stream, addr);
            assert_eq!(
                tcp.tcp_endpoints(),
                Some((addr, ready.local_addr().unwrap()))
            );
            let (other, _) = tokio::io::duplex(8);
            assert_eq!(FramedStream::from(other, addr).tcp_endpoints(), None);
        }
        let error =
            FramedStream::dial_resolved(addresses, Some("[::1]:0".parse().unwrap()), deadline)
                .await
                .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AddrNotAvailable);
    }

    #[test]
    fn dial_candidates_interleave_families_without_repeating_records() {
        let a: SocketAddr = "[::1]:8080".parse().unwrap();
        let b = "127.0.0.1:8080".parse().unwrap();
        let c = "[::1]:8081".parse().unwrap();
        assert_eq!(order_happy_eyeballs(vec![a, a]), vec![a]);
        assert_eq!(order_happy_eyeballs(vec![a, a, c, b, a, b]), vec![a, b, c]);
    }

    #[tokio::test]
    async fn refused_connection_preserves_the_os_error_and_destination() {
        // Keep the port bound without listening so another test cannot claim it.
        let guard = TcpSocket::new_v4().unwrap();
        guard.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = guard.local_addr().unwrap();
        let err = FramedStream::new(addr, None, 5_000).await.err().unwrap();
        assert_eq!(
            err.downcast_ref::<io::Error>().unwrap().kind(),
            ErrorKind::ConnectionRefused,
        );
        assert!(err.to_string().contains(&addr.to_string()));
    }

    const INITIATOR_PK: [u8; 32] = [1u8; 32];
    const RESPONDER_PK: [u8; 32] = [2u8; 32];

    fn transcript(advertised: u32) -> KxTranscript<'static> {
        KxTranscript {
            initiator_pk: &INITIATOR_PK,
            responder_pk: &RESPONDER_PK,
            advertised,
            picked: KX_VERSION_LATEST,
        }
    }

    fn seal_and_open(a: &mut Encrypt, b: &mut Encrypt, msg: &[u8]) -> Vec<u8> {
        let sealed = a.enc(msg);
        let mut buf = BytesMut::from(&sealed[..]);
        b.dec(&mut buf).unwrap();
        assert_eq!(&buf[..], msg);
        sealed
    }

    #[test]
    fn test_v0_shares_one_key_across_directions() {
        let key = secretbox::gen_key();
        let (mut initiator, mut responder) = (Encrypt::new(key.clone()), Encrypt::new(key));
        let sent = seal_and_open(&mut initiator, &mut responder, b"hello");
        let back = seal_and_open(&mut responder, &mut initiator, b"hello");
        assert_eq!(sent, back);
    }

    // Fixed bytes: the version 0 frame is what released peers send, and the subkeys are the ones
    // hbbs's own copy of this code pins, so a change here breaks the wire, not just this test.
    #[test]
    fn test_wire_vectors() {
        let hex = |b: &[u8]| b.iter().map(|b| format!("{:02x}", b)).collect::<String>();
        let key = Key([0x11u8; 32]);
        assert_eq!(
            hex(&Encrypt::new(key.clone()).enc(b"hello")),
            "3b768f827fdcc4af555b9e42533be6611e2c333481"
        );
        let mut t = KxTranscript {
            initiator_pk: &[0x22u8; 32],
            responder_pk: &[0x33u8; 32],
            advertised: 1,
            picked: 1,
        };
        let Encrypt(send, _, _, recv) = Encrypt::new_split(key.clone(), true, &t).unwrap();
        assert_eq!(
            hex(&send.0),
            "c189ec6e1935c0751cfc85a0f075405cae507d7925bb19687caf56cbb54e0ecf"
        );
        assert_eq!(
            hex(&recv.unwrap().0),
            "8a62648e9195cb10ea900c0a24d2a166c1e982347a2dc6833c3e756bf5715d36"
        );
        // With the two versions equal, swapping their order in the derivation would go unseen.
        t.advertised = 3;
        let Encrypt(send, _, _, recv) = Encrypt::new_split(key, true, &t).unwrap();
        assert_eq!(
            hex(&send.0),
            "25b0778ae600f9731c7fa457d1cc5d40071b0aa3d34c90b53e1d5344b0e7123a"
        );
        assert_eq!(
            hex(&recv.unwrap().0),
            "5bbde0ac6a708d4cd1ff807125d79cb6030bde62f7a66b6cc1a79e31bd657756"
        );
    }

    #[test]
    fn test_split_directions_use_different_keys() {
        let key = secretbox::gen_key();
        let t = transcript(KX_VERSION_LATEST);
        let mut initiator = Encrypt::new_split(key.clone(), true, &t).unwrap();
        let mut responder = Encrypt::new_split(key.clone(), false, &t).unwrap();
        let sent = seal_and_open(&mut initiator, &mut responder, b"hello");
        let back = seal_and_open(&mut responder, &mut initiator, b"hello");
        assert_ne!(sent, back);
        // Neither direction's key is the exchanged key itself, so a version 0 peer cannot be
        // paired with a split one by accident.
        let mut v0 = Encrypt::new(key);
        let mut buf = BytesMut::from(&sent[..]);
        assert!(v0.dec(&mut buf).is_err());
    }

    #[test]
    fn test_split_roles_must_differ() {
        let key = secretbox::gen_key();
        let t = transcript(KX_VERSION_LATEST);
        let mut a = Encrypt::new_split(key.clone(), true, &t).unwrap();
        let mut b = Encrypt::new_split(key, true, &t).unwrap();
        let sealed = a.enc(b"hello");
        let mut buf = BytesMut::from(&sealed[..]);
        assert!(b.dec(&mut buf).is_err());
    }

    #[test]
    fn test_kx_version_for_picks_the_highest_shared() {
        assert_eq!(kx_version_for(0), 0);
        assert_eq!(kx_version_for(1), 1);
        assert_eq!(kx_version_for(KX_VERSION_LATEST), KX_VERSION_LATEST);
        assert_eq!(kx_version_for(KX_VERSION_LATEST + 7), KX_VERSION_LATEST);
    }

    #[test]
    fn test_split_binds_the_transcript() {
        let key = secretbox::gen_key();
        // The two sides put different advertisements into the transcript.
        let mut initiator =
            Encrypt::new_split(key.clone(), true, &transcript(KX_VERSION_LATEST + 1)).unwrap();
        let mut responder = Encrypt::new_split(key, false, &transcript(KX_VERSION_LATEST)).unwrap();
        let sealed = initiator.enc(b"hello");
        let mut buf = BytesMut::from(&sealed[..]);
        assert!(responder.dec(&mut buf).is_err());
    }

    #[test]
    fn test_split_rejects_a_short_public_key() {
        let t = KxTranscript {
            initiator_pk: &[1u8; 31],
            responder_pk: &RESPONDER_PK,
            advertised: KX_VERSION_LATEST,
            picked: KX_VERSION_LATEST,
        };
        assert!(Encrypt::new_split(secretbox::gen_key(), true, &t).is_err());
    }
}
