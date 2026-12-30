use crate::{
    config::{
        keys::{OPTION_RELAY_SERVER, OPTION_WEBSOCKET_PORT},
        use_ws, Config, Socks5Server, EXE_RENDEZVOUS_SERVER, PROD_RENDEZVOUS_SERVER,
        RENDEZVOUS_PORT,
    },
    protobuf::Message,
    socket_client::split_host_port,
    sodiumoxide::crypto::secretbox::Key,
    tcp::{DynTcpStream, Encrypt, KxTranscript},
    tls::{get_cached_tls_type, upsert_tls_cache, TlsType},
    ResultType,
};
use async_recursion::async_recursion;
use bytes::{Bytes, BytesMut};
use futures::{future::Either, SinkExt, StreamExt};
use std::{
    convert::TryFrom,
    io::{self, Error, ErrorKind},
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::timeout,
};
use tokio_native_tls::native_tls::TlsConnector;
use tokio_tungstenite::{
    client_async_tls_with_config, connect_async_tls_with_config,
    tungstenite::protocol::Message as WsMessage, Connector, MaybeTlsStream, WebSocketStream,
};
use tungstenite::client::IntoClientRequest;

/// tungstenite's own defaults. `set_max_packet_length` clamps to these, so `usize::MAX` puts the
/// transport back exactly where it started rather than above it.
fn is_tls_handshake_or_cert_error(err: &tungstenite::Error) -> bool {
    match err {
        tungstenite::Error::Tls(_) => true,
        tungstenite::Error::Io(io_err) => {
            !matches!(
                io_err.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::TimedOut
                    | ErrorKind::NotFound
                    | ErrorKind::AddrNotAvailable
            ) && !matches!(io_err.raw_os_error(), Some(101 | 113 | 10051 | 10065))
        }
        _ => false,
    }
}

const DEFAULT_MAX_MESSAGE_SIZE: usize = 64 << 20;
const DEFAULT_MAX_FRAME_SIZE: usize = 16 << 20;

// macOS/iOS Native TLS may wait for a response without flushing the proxy tunnel's write buffer.
struct FlushBeforeRead(DynTcpStream);

impl AsyncRead for FlushBeforeRead {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // A blocked writer must not prevent reading data that lets the peer make progress.
        if let Poll::Ready(Err(err)) = Pin::new(&mut self.0).poll_flush(cx) {
            return Poll::Ready(Err(err));
        }
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for FlushBeforeRead {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

// Keep the original non-proxy connection path while supporting proxy streams.
type WsStream = Either<
    WebSocketStream<MaybeTlsStream<TcpStream>>,
    WebSocketStream<MaybeTlsStream<DynTcpStream>>,
>;

pub struct WsFramedReader {
    stream: futures::stream::SplitStream<WsStream>,
    addr: SocketAddr,
    encrypt: Option<Encrypt>,
}

pub struct WsFramedWriter {
    stream: futures::stream::SplitSink<WsStream, WsMessage>,
    encrypt: Option<Encrypt>,
    send_timeout: u64,
}

impl WsFramedStream {
    pub fn into_split(self) -> (WsFramedReader, WsFramedWriter) {
        let (sink, stream) = self.stream.split();
        let (tx_enc, rx_enc) = match self.encrypt {
            Some(enc) => {
                let (tx, rx) = enc.split();
                (Some(tx), Some(rx))
            }
            None => (None, None),
        };
        (
            WsFramedReader {
                stream,
                addr: self.addr,
                encrypt: rx_enc,
            },
            WsFramedWriter {
                stream: sink,
                encrypt: tx_enc,
                send_timeout: self.send_timeout,
            },
        )
    }
}

impl WsFramedReader {
    #[inline]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    #[inline]
    pub fn is_secured(&self) -> bool {
        self.encrypt.is_some()
    }

    pub async fn next(&mut self) -> Option<Result<BytesMut, Error>> {
        while let Some(msg) = self.stream.next().await {
            let msg = match msg {
                Ok(msg) => msg,
                Err(e) => {
                    log::error!("{}", e);
                    return Some(Err(match e {
                        tungstenite::Error::Io(error) => error,
                        error => Error::new(ErrorKind::Other, error),
                    }));
                }
            };
            match msg {
                WsMessage::Binary(data) => {
                    let mut bytes = data
                        .try_into_mut()
                        .unwrap_or_else(|data| BytesMut::from(&data[..]));
                    if let Some(key) = self.encrypt.as_mut() {
                        if let Err(err) = key.dec(&mut bytes) {
                            return Some(Err(err));
                        }
                    }
                    return Some(Ok(bytes));
                }
                WsMessage::Text(text) => {
                    if self.is_secured() {
                        return Some(Err(Error::new(
                            ErrorKind::InvalidData,
                            "WebSocket text frame received after encryption was enabled",
                        )));
                    }
                    return Some(Ok(BytesMut::from(text.as_bytes())));
                }
                WsMessage::Close(_) => return None,
                _ => continue,
            }
        }
        None
    }

    #[inline]
    pub async fn next_timeout(&mut self, ms: u64) -> Option<Result<BytesMut, Error>> {
        timeout(Duration::from_millis(ms), self.next())
            .await
            .ok()
            .flatten()
    }
}

impl WsFramedWriter {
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

    pub async fn send_bytes(&mut self, bytes: Bytes) -> ResultType<()> {
        let msg = WsMessage::Binary(bytes);
        if self.send_timeout > 0 {
            timeout(
                Duration::from_millis(self.send_timeout),
                self.stream.send(msg),
            )
            .await??;
        } else {
            self.stream.send(msg).await?;
        }
        Ok(())
    }
}

pub struct WsFramedStream {
    stream: WsStream,
    addr: SocketAddr,
    encrypt: Option<Encrypt>,
    send_timeout: u64,
}

impl WsFramedStream {
    #[inline]
    fn get_connector(
        tls_type: &TlsType,
        danger_accept_invalid_certs: bool,
    ) -> ResultType<Option<Connector>> {
        match tls_type {
            TlsType::Plain => Ok(Some(Connector::Plain)),
            TlsType::NativeTls => {
                let connector = TlsConnector::builder()
                    .danger_accept_invalid_certs(danger_accept_invalid_certs)
                    .build()?;
                Ok(Some(Connector::NativeTls(connector)))
            }
            TlsType::Rustls => {
                let connector = match crate::verifier::client_config(danger_accept_invalid_certs) {
                    Ok(client_config) => Some(Connector::Rustls(Arc::new(client_config))),
                    Err(e) => {
                        log::warn!(
                            "Failed to get client config: {:?}, fallback to default connector",
                            e
                        );
                        None
                    }
                };
                Ok(connector)
            }
        }
    }

    async fn connect(
        url: &str,
        local_addr: Option<SocketAddr>,
        proxy_conf: Option<&Socks5Server>,
        ms_timeout: u64,
    ) -> ResultType<(WsStream, SocketAddr)> {
        let tls_type = get_cached_tls_type(url)
            .filter(|kind| !url.starts_with("wss://") || !matches!(kind, TlsType::Plain))
            .unwrap_or(TlsType::Rustls);
        // One budget covers proxy negotiation, TLS and the optional backend retry.
        timeout(
            Duration::from_millis(ms_timeout),
            Self::try_connect(url, local_addr, proxy_conf, ms_timeout, tls_type, true),
        )
        .await?
    }

    #[async_recursion]
    async fn try_connect(
        url: &str,
        local_addr: Option<SocketAddr>,
        proxy_conf: Option<&Socks5Server>,
        ms_timeout: u64,
        tls_type: TlsType,
        try_other_tls_backend: bool,
    ) -> ResultType<(WsStream, SocketAddr)> {
        let ws_config = None;
        let request = url
            .into_client_request()
            .map_err(|e| Error::new(ErrorKind::Other, e))?;
        let connector = Self::get_connector(&tls_type, false)?;
        let result = if let Some(proxy_conf) = proxy_conf {
            let host = request.uri().host().ok_or_else(|| {
                Error::new(ErrorKind::InvalidInput, "Invalid WebSocket URL: no host")
            })?;
            let port = request
                .uri()
                .port_u16()
                .or_else(|| match request.uri().scheme_str() {
                    Some("wss") => Some(443),
                    Some("ws") => Some(80),
                    _ => None,
                })
                .ok_or_else(|| {
                    Error::new(ErrorKind::InvalidInput, "Invalid WebSocket URL scheme")
                })?;
            let target = format!("{host}:{port}");
            let stream = crate::tcp::FramedStream::connect(
                target.as_str(),
                local_addr,
                proxy_conf,
                ms_timeout,
            )
            .await?;
            let addr = stream.1;
            let mut stream = stream.0.into_inner();
            if cfg!(any(target_os = "macos", target_os = "ios"))
                && url.starts_with("wss://")
                && matches!(tls_type, TlsType::NativeTls)
                && url::Url::parse(&proxy_conf.proxy)
                    .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
            {
                stream = DynTcpStream(Box::new(FlushBeforeRead(stream)));
            }
            client_async_tls_with_config(request, stream, ws_config, connector)
                .await
                .map(|(stream, _)| Either::Right((stream, addr)))
        } else {
            let disable_nagle = true;
            connect_async_tls_with_config(request, ws_config, disable_nagle, connector)
                .await
                .map(|(stream, _)| Either::Left(stream))
        };
        match result {
            Ok(stream) => {
                upsert_tls_cache(url, tls_type, false);
                match stream {
                    Either::Left(stream) => {
                        // MaybeTlsStream::get_ref() handles Plain, NativeTls and Rustls,
                        // returning the underlying TcpStream for local_addr().
                        let addr = stream.get_ref().get_ref().local_addr()?;
                        Ok((Either::Left(stream), addr))
                    }
                    Either::Right((stream, addr)) => Ok((Either::Right(stream), addr)),
                }
            }
            Err(error) if try_other_tls_backend && url.starts_with("wss://")
                && is_tls_handshake_or_cert_error(&error) =>
            {
                let alternate = if matches!(tls_type, TlsType::NativeTls) {
                    TlsType::Rustls
                } else {
                    TlsType::NativeTls
                };
                Self::try_connect(url, local_addr, proxy_conf, ms_timeout, alternate, false).await
            }
            Err(mut e) => {
                // The URL can carry a token. Keep the status, but discard cookies,
                // redirects and response data before the error reaches diagnostics.
                if let tungstenite::Error::Http(response) = &mut e {
                    response.headers_mut().clear();
                    *response.body_mut() = None;
                }
                log::debug!("WebSocket connection failed with {tls_type:?}: {e}");
                let message = match &e {
                    tungstenite::Error::Http(response) if response.status().is_redirection() => {
                        format!("WebSocket connection failed ({e}). The server may not support WebSocket.")
                    }
                    _ => format!("WebSocket error: {e}"),
                };
                Err(anyhow::Error::new(e).context(message))
            }
        }
    }

    pub fn has_verified_tls(&self) -> bool {
        match &self.stream {
            Either::Left(stream) => !matches!(stream.get_ref(), MaybeTlsStream::Plain(_)),
            Either::Right(stream) => !matches!(stream.get_ref(), MaybeTlsStream::Plain(_)),
        }
    }

    pub async fn new<T: AsRef<str>>(
        url: T,
        local_addr: Option<SocketAddr>,
        ms_timeout: u64,
    ) -> ResultType<Self> {
        let proxy_conf = Config::get_socks();
        let (stream, addr) =
            Self::connect(url.as_ref(), local_addr, proxy_conf.as_ref(), ms_timeout).await?;

        let ws = Self {
            stream,
            addr,
            encrypt: None,
            send_timeout: ms_timeout,
        };

        Ok(ws)
    }

    #[inline]
    pub fn set_raw(&mut self) {
        self.encrypt = None;
    }

    /// Both bounds, not just the message one: `max_frame_size` refuses an oversized frame on its
    /// header, before any of it is buffered, while `max_message_size` bounds reassembly across a
    /// fragmented one. What a header on its own can allocate is `read_buffer_size`, the patched
    /// fork growing the read buffer a chunk at a time rather than to the length a frame declares.
    #[inline]
    pub fn set_max_packet_length(&mut self, n: usize) {
        let set_config = |c: &mut tungstenite::protocol::WebSocketConfig| {
            c.max_message_size = Some(n.min(DEFAULT_MAX_MESSAGE_SIZE));
            c.max_frame_size = Some(n.min(DEFAULT_MAX_FRAME_SIZE));
        };
        match &mut self.stream {
            Either::Left(stream) => stream.set_config(set_config),
            Either::Right(stream) => stream.set_config(set_config),
        }
    }

    #[inline]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    #[cfg(target_os = "linux")]
    pub fn tcp_endpoints(&self) -> Option<(SocketAddr, SocketAddr)> {
        let Either::Left(stream) = &self.stream else {
            return None;
        };
        let tcp = stream.get_ref().get_ref();
        Some((tcp.local_addr().ok()?, tcp.peer_addr().ok()?))
    }

    #[inline]
    pub fn set_send_timeout(&mut self, ms: u64) {
        self.send_timeout = ms;
    }

    #[inline]
    pub fn set_key(&mut self, key: Key) {
        self.encrypt = Some(Encrypt::new(key));
    }

    #[inline]
    pub fn set_key_split(
        &mut self,
        key: Key,
        is_initiator: bool,
        t: &KxTranscript,
    ) -> ResultType<()> {
        self.encrypt = Some(Encrypt::new_split(key, is_initiator, t)?);
        Ok(())
    }

    #[inline]
    pub fn is_secured(&self) -> bool {
        self.encrypt.is_some()
    }

    #[inline]
    pub async fn send(&mut self, msg: &impl Message) -> ResultType<()> {
        self.send_raw(msg.write_to_bytes()?).await
    }

    #[inline]
    pub async fn send_raw(&mut self, msg: Vec<u8>) -> ResultType<()> {
        let mut msg = msg;
        if let Some(key) = self.encrypt.as_mut() {
            msg = key.enc_in_place(msg);
        }
        self.send_bytes(Bytes::from(msg)).await
    }

    pub async fn send_bytes(&mut self, bytes: Bytes) -> ResultType<()> {
        let msg = WsMessage::Binary(bytes);
        if self.send_timeout > 0 {
            timeout(
                Duration::from_millis(self.send_timeout),
                self.stream.send(msg),
            )
            .await??
        } else {
            self.stream.send(msg).await?
        };
        Ok(())
    }

    #[inline]
    pub async fn next(&mut self) -> Option<Result<BytesMut, Error>> {
        while let Some(msg) = self.stream.next().await {
            let msg = match msg {
                Ok(msg) => msg,
                Err(e) => {
                    log::error!("{}", e);
                    return Some(Err(match e {
                        tungstenite::Error::Io(error) => error,
                        error => Error::new(ErrorKind::Other, error),
                    }));
                }
            };

            match msg {
                WsMessage::Binary(data) => {
                    let mut bytes = data
                        .try_into_mut()
                        .unwrap_or_else(|data| BytesMut::from(&data[..]));
                    if let Some(key) = self.encrypt.as_mut() {
                        if let Err(err) = key.dec(&mut bytes) {
                            return Some(Err(err));
                        }
                    }
                    return Some(Ok(bytes));
                }
                WsMessage::Text(text) => {
                    if self.is_secured() {
                        return Some(Err(Error::new(
                            ErrorKind::InvalidData,
                            "WebSocket text frame received after encryption was enabled",
                        )));
                    }
                    let bytes = BytesMut::from(text.as_bytes());
                    return Some(Ok(bytes));
                }
                WsMessage::Close(_) => {
                    return None;
                }
                _ => {
                    continue;
                }
            }
        }

        None
    }

    #[inline]
    pub async fn next_timeout(&mut self, ms: u64) -> Option<Result<BytesMut, Error>> {
        match timeout(Duration::from_millis(ms), self.next()).await {
            Ok(res) => res,
            Err(_) => None,
        }
    }
}

pub fn is_ws_endpoint(endpoint: &str) -> bool {
    endpoint.starts_with("ws://") || endpoint.starts_with("wss://")
}

/**
 * Core function to convert an endpoint to WebSocket format
 *
 * Converts between different address formats:
 * 1. IPv4 address with/without port -> ws://ipv4:port
 * 2. IPv6 address with/without port -> ws://[ipv6]:port
 * 3. Domain with/without port -> ws(s)://domain/ws/path
 *
 * @param endpoint The endpoint to convert
 * @return The converted WebSocket endpoint
 */
pub fn check_ws(endpoint: &str) -> String {
    if !use_ws() || endpoint.is_empty() || is_ws_endpoint(endpoint) {
        return endpoint.to_owned();
    }
    resolve_ws(endpoint, &Config::get_rendezvous_server(), || {
        let port = Config::get_option(OPTION_WEBSOCKET_PORT);
        let servers = if port.is_empty() {
            Default::default()
        } else {
            [
                EXE_RENDEZVOUS_SERVER.read().unwrap().clone(),
                Config::get_option("custom-rendezvous-server"),
                PROD_RENDEZVOUS_SERVER.read().unwrap().clone(),
                Config::get_option(OPTION_RELAY_SERVER),
            ]
        };
        DomainRoute {
            api: Config::get_option("api-server"),
            port,
            servers,
        }
    })
}

/// Resolve native ports using the effective ID server, including a cached one.
/// A domain's reverse proxy settings apply only to explicitly configured servers.
fn resolve_ws(endpoint: &str, rendezvous: &str, domain: impl FnOnce() -> DomainRoute) -> String {
    let Some((host, port)) = split_host_port(endpoint) else {
        debug_assert!(false, "endpoint doesn't have port");
        return endpoint.to_owned();
    };
    let id_port = split_host_port(rendezvous)
        .map(|(_, p)| p)
        .unwrap_or(RENDEZVOUS_PORT);
    let online = port == id_port - 1;
    let dst = if online { port + 3 } else { port + 2 };
    if crate::is_ip_str(endpoint) {
        return format!("ws://{host}:{dst}");
    }

    let route = domain();
    let scheme = if route.api.starts_with("https") {
        "wss"
    } else {
        "ws"
    };
    let path = if online || port == id_port {
        "id"
    } else {
        "relay"
    };
    let proxy = websocket_port(&host, &route, dst)
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    format!("{scheme}://{host}{proxy}/ws/{path}")
}

#[derive(Default)]
struct DomainRoute {
    api: String,
    port: String,
    servers: [String; 4],
}

fn websocket_port(host: &str, route: &DomainRoute, native_port: i32) -> Option<u16> {
    let port = &route.port;
    if port.is_empty() {
        return None;
    }
    let is_own = route.servers.iter().any(|server| {
        split_host_port(server)
            .map(|(h, _)| h.eq_ignore_ascii_case(host))
            .unwrap_or_else(|| server.eq_ignore_ascii_case(host))
    });
    if !is_own {
        return None;
    }
    if port == "native" {
        return u16::try_from(native_port).ok().filter(|port| *port != 0);
    }
    match port.parse::<u16>() {
        Ok(port) if port > 0 => Some(port),
        _ => {
            crate::throttled_log!(
                Duration::from_secs(60),
                warn,
                "Ignoring invalid {}: {}",
                OPTION_WEBSOCKET_PORT,
                port
            );
            None
        }
    }
}

#[cfg(test)]
mod proxy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use tungstenite::protocol::Role;

    async fn stall_retry(listener: &TcpListener, first_delay: Duration) -> TcpStream {
        let (mut first, _) = listener.accept().await.unwrap();
        first.read_u8().await.unwrap();
        tokio::time::sleep(first_delay).await;
        drop(first);
        let (mut second, _) = listener.accept().await.unwrap();
        second.read_u8().await.unwrap();
        second
    }

    async fn wait_for_client_drop(mut stream: TcpStream) {
        let mut buf = [0; 2048];
        while let Ok(n) = stream.read(&mut buf).await {
            if n == 0 {
                break;
            }
        }
    }

    #[tokio::test]
    async fn rejected_handshake_keeps_status_without_cookies_or_response_data() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "ws://{}/ws/id?token=private-url",
            listener.local_addr().unwrap()
        );
        let reject = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream
                .write_all(
                    b"HTTP/1.1 302 Found\r\n\
                      Location: /private-redirect\r\n\
                      Set-Cookie: session=private-cookie\r\n\
                      Content-Length: 12\r\n\r\nprivate-body",
                )
                .await
                .unwrap();
        };
        let connect = WsFramedStream::connect(&url, None, None, 3_000);
        let (_, result) = timeout(Duration::from_secs(5), async {
            tokio::join!(reject, connect)
        })
        .await
        .unwrap();
        let error = result.err().unwrap();
        let Some(tungstenite::Error::Http(response)) = error.downcast_ref() else {
            panic!("expected a refused HTTP upgrade");
        };
        assert_eq!(response.status(), 302);
        assert!(response.headers().is_empty());
        assert!(response.body().is_none());
        assert!(error.to_string().contains("302"));
        assert!(!format!("{error:#?}").contains("private-"));
    }

    #[tokio::test]
    async fn cancelling_wss_during_backend_retry_releases_the_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("wss://{}/ws/id", listener.local_addr().unwrap());
        let mut client = Box::pin(WsFramedStream::connect(&url, None, None, 10_000));
        timeout(Duration::from_secs(3), async {
            let socket = tokio::select! {
                _ = &mut client => panic!("a stalled retry finished prematurely"),
                socket = stall_retry(&listener, Duration::ZERO) => socket,
            };
            drop(client);
            wait_for_client_drop(socket).await;
        })
        .await
        .expect("cancelled dial held the retry socket");
    }

    #[tokio::test]
    async fn wss_backend_retry_shares_the_first_handshake_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("wss://{}/ws/id", listener.local_addr().unwrap());
        let server = async {
            let socket = stall_retry(&listener, Duration::from_millis(1300)).await;
            wait_for_client_drop(socket).await;
        };
        let client = WsFramedStream::connect(&url, None, None, 2000);
        let (_, result) = timeout(Duration::from_millis(2700), async {
            tokio::join!(server, client)
        })
        .await
        .expect("the retry restarted the full connection timeout");
        assert!(result.err().unwrap().is::<tokio::time::error::Elapsed>());
    }

    #[test]
    fn native_websocket_port_only_applies_to_the_configured_relay() {
        let mut route = DomainRoute::default();
        route.servers[3] = "Relay.configured.example:21117".into();
        route.port = "native".into();
        let name = "relay.configured.example";
        assert_eq!(websocket_port(name, &route, 21119), Some(21119));
        assert_eq!(websocket_port("peer.other.example", &route, 21119), None);
        assert_eq!(websocket_port(name, &route, 65536), None);
        route.port = "8443".into();
        assert_eq!(websocket_port(name, &route, 21119), Some(8443));
        for invalid in ["", "0", "65536", "invalid"] {
            route.port = invalid.to_owned();
            assert_eq!(websocket_port(name, &route, 21119), None);
        }
    }

    async fn ws_from_tcp(stream: TcpStream, addr: SocketAddr) -> WsFramedStream {
        let ws_stream =
            WebSocketStream::from_raw_socket(MaybeTlsStream::Plain(stream), Role::Client, None)
                .await;

        WsFramedStream {
            stream: Either::Left(ws_stream),
            addr,
            encrypt: None,
            send_timeout: 0,
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn test_secured_stream_rejects_plaintext_text() {
        sodiumoxide::init().expect("failed to initialize sodiumoxide");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = WebSocketStream::from_raw_socket(tcp, Role::Server, None).await;
            stream
                .send(WsMessage::Text("plaintext".into()))
                .await
                .unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut client = ws_from_tcp(tcp, addr).await;
        client.set_key(Key([0x42; sodiumoxide::crypto::secretbox::KEYBYTES]));

        let result = client.next().await;
        assert!(
            matches!(result, Some(Err(ref err)) if err.kind() == ErrorKind::InvalidData),
            "secured stream accepted plaintext Text frame: {:?}",
            result
        );
        server.await.unwrap();
    }

    #[test]
    fn test_check_ws() {
        // A test must never read the last server from disk or write global options.
        for (id, default_port) in [
            ("id.example", 21116),
            ("127.0.0.1", 21116),
            ("127.0.0.1:21116", 21116),
            ("127.0.0.1:23456", 23456),
            ("127.0.0.1:44079", 44079),
        ] {
            for host in ["127.0.0.1", "[0:0:0:0:0:0:0:1]"] {
                for (source, target) in [
                    (default_port - 1, default_port + 2),
                    (default_port, default_port + 2),
                    (default_port + 1, default_port + 3),
                    (34567, 34569),
                ] {
                    let endpoint = format!("{host}:{source}");
                    assert_eq!(
                        resolve_ws(&endpoint, id, || panic!("IP used proxy settings")),
                        format!("ws://{host}:{target}")
                    );
                }
            }
            for (api, scheme) in [("http://api.example", "ws"), ("https://api.example", "wss")] {
                for relay in [
                    "",
                    "relay.example",
                    "relay.example:21117",
                    "relay.example:34567",
                ] {
                    for (source, path) in [
                        (default_port - 1, "id"),
                        (default_port, "id"),
                        (default_port + 1, "relay"),
                        (34567, "relay"),
                    ] {
                        let endpoint = format!("peer.example:{source}");
                        let url = resolve_ws(&endpoint, id, || {
                            let mut route = DomainRoute::default();
                            route.api = api.into();
                            route.servers[3] = relay.into();
                            route
                        });
                        assert_eq!(url, format!("{scheme}://peer.example/ws/{path}"));
                    }
                }
            }
        }
    }

    #[test]
    fn cached_rendezvous_does_not_inherit_the_managed_proxy_port() {
        let route = || DomainRoute {
            api: "https://id.example:8443".into(),
            port: "8443".into(),
            servers: [
                "app.example".into(),
                "id.example".into(),
                "custom.example".into(),
                "relay.example".into(),
            ],
        };
        let check = |endpoint: &str| resolve_ws(endpoint, "cached.example:21116", route);
        for host in [
            "app.example",
            "id.example",
            "custom.example",
            "relay.example",
        ] {
            assert_eq!(
                check(&format!("{host}:21116")),
                format!("wss://{host}:8443/ws/id")
            );
            assert_eq!(
                check(&format!("{host}:21117")),
                format!("wss://{host}:8443/ws/relay")
            );
        }
        assert_eq!(check("cached.example:21116"), "wss://cached.example/ws/id");
        assert_eq!(check("other.example:21117"), "wss://other.example/ws/relay");
        assert_eq!(check("127.0.0.1:21116"), "ws://127.0.0.1:21118");
    }
    // A server-to-client frame is unmasked, so it can be put on the wire by hand: the header alone,
    // which is all it takes to ask tungstenite for the allocation, or with its payload. `head` is
    // the first byte, FIN and opcode.
    fn ws_frame(head: u8, len: usize, with_payload: bool) -> Vec<u8> {
        let mut f = vec![head];
        if len < 126 {
            f.push(len as u8);
        } else if len <= u16::MAX as usize {
            f.push(0x7E);
            f.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            f.push(0x7F);
            f.extend_from_slice(&(len as u64).to_be_bytes());
        }
        if with_payload {
            f.resize(f.len() + len, 0xCD);
        }
        f
    }

    fn ws_binary_frame(len: usize, with_payload: bool) -> Vec<u8> {
        ws_frame(0x82, len, with_payload)
    }

    async fn ws_loopback() -> (WsFramedStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        #[cfg(target_os = "linux")]
        let local = client.local_addr().unwrap();
        let ws = ws_from_tcp(client, addr).await;
        #[cfg(target_os = "linux")]
        assert_eq!(ws.tcp_endpoints(), Some((local, addr)));
        (ws, server)
    }

    #[tokio::test]
    async fn max_packet_length_refuses_a_frame_on_its_header() {
        const CAP: usize = 16 * 1024;
        let (mut ws, mut server) = ws_loopback().await;
        ws.set_max_packet_length(CAP);

        // One byte over, header only: refused before there is any payload to buffer.
        server
            .write_all(&ws_binary_frame(CAP + 1, false))
            .await
            .unwrap();
        match timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Err(e))) => assert!(e.to_string().contains("Message too long"), "{}", e),
            Ok(other) => panic!(
                "expected a refusal, got {:?}",
                other.map(|r| r.map(|b| b.len()))
            ),
            Err(_) => panic!("next() waited for a payload the header should have refused"),
        }
    }

    #[tokio::test]
    async fn max_packet_length_lowered_then_restored() {
        const CAP: usize = 16 * 1024;
        let (mut ws, mut server) = ws_loopback().await;

        ws.set_max_packet_length(CAP);
        server
            .write_all(&ws_binary_frame(8 * 1024, true))
            .await
            .unwrap();
        let got = ws.next().await.unwrap().unwrap();
        assert_eq!(got.len(), 8 * 1024, "a message under the cap still arrives");

        ws.set_max_packet_length(usize::MAX);
        server
            .write_all(&ws_binary_frame(200_000, true))
            .await
            .unwrap();
        let got = timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("next() hung after the cap was lifted")
            .unwrap()
            .unwrap();
        assert_eq!(
            got.len(),
            200_000,
            "lifting the cap lets a large message through again"
        );
    }

    // Two frames each under the cap that reassemble to a message over it: the frame bound lets
    // both through, so this is what the message bound alone refuses.
    #[tokio::test]
    async fn max_packet_length_bounds_fragmented_message() {
        const CAP: usize = 16 * 1024;
        let (mut ws, mut server) = ws_loopback().await;
        ws.set_max_packet_length(CAP);

        // Binary with FIN clear, then a continuation with FIN set: 12 KiB each, 24 KiB together.
        server
            .write_all(&ws_frame(0x02, 12 * 1024, true))
            .await
            .unwrap();
        server
            .write_all(&ws_frame(0x80, 12 * 1024, true))
            .await
            .unwrap();
        match timeout(Duration::from_secs(5), ws.next()).await {
            Ok(Some(Err(e))) => assert!(e.to_string().contains("Message too long"), "{}", e),
            Ok(other) => panic!(
                "expected a refusal, got {:?}",
                other.map(|r| r.map(|b| b.len()))
            ),
            Err(_) => panic!("next() hung on a fragmented message over the cap"),
        }
    }
}
