use crate::{bail, tcp, websocket, ResultType};
#[cfg(feature = "webrtc")]
use crate::webrtc;
use sodiumoxide::crypto::secretbox::Key;
use std::mem::ManuallyDrop;
use std::net::SocketAddr;
use tokio::net::TcpStream;
use tokio::sync::mpsc;

pub enum StreamReader {
    #[cfg(feature = "webrtc")]
    WebRTC(webrtc::WebRTCStream),
    WebSocket(websocket::WsFramedReader),
    Tcp(tcp::FramedStreamReader),
}

pub enum StreamWriter {
    #[cfg(feature = "webrtc")]
    WebRTC(webrtc::WebRTCStream),
    WebSocket(websocket::WsFramedWriter),
    Tcp(tcp::FramedStreamWriter),
}

impl StreamReader {
    #[inline]
    pub fn rx_progress(&self) -> Option<u64> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => Some(s.rx_progress()),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[inline]
    pub fn webrtc_disconnected(&self) -> bool {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.is_disconnected(),
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    #[inline]
    pub fn is_secured(&self) -> bool {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.is_secured(),
            Self::WebSocket(s) => s.is_secured(),
            Self::Tcp(s) => s.is_secured(),
        }
    }

    #[inline]
    pub fn is_webrtc(&self) -> bool {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(_) => true,
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    #[inline]
    pub fn close_webrtc(&self) {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.close_detached(),
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }

    #[inline]
    pub async fn webrtc_relayed(&self) -> Option<bool> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.is_relayed().await,
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[inline]
    pub async fn webrtc_remote_ipv6(&self) -> Option<bool> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.is_remote_ipv6().await,
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[inline]
    #[cfg_attr(not(feature = "webrtc"), allow(unused_variables))]
    pub async fn dtls_fingerprint(&self, local: bool) -> Option<String> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => {
                if local {
                    s.local_dtls_fingerprint().await.ok()
                } else {
                    s.remote_dtls_fingerprint().await.ok()
                }
            }
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[inline]
    pub fn set_max_packet_length(&mut self, n: usize) {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.set_max_packet_length(n),
            Self::WebSocket(_) => {}
            Self::Tcp(s) => s.set_max_packet_length(n),
        }
    }

    #[inline]
    pub fn local_addr(&self) -> SocketAddr {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.local_addr(),
            Self::WebSocket(s) => s.local_addr(),
            Self::Tcp(s) => s.local_addr(),
        }
    }

    #[inline]
    pub async fn next(&mut self) -> Option<Result<bytes::BytesMut, std::io::Error>> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.next().await,
            Self::WebSocket(s) => s.next().await,
            Self::Tcp(s) => s.next().await,
        }
    }

    #[inline]
    pub async fn next_timeout(
        &mut self,
        timeout: u64,
    ) -> Option<Result<bytes::BytesMut, std::io::Error>> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.next_timeout(timeout).await,
            Self::WebSocket(s) => s.next_timeout(timeout).await,
            Self::Tcp(s) => s.next_timeout(timeout).await,
        }
    }
}

impl Drop for StreamReader {
    fn drop(&mut self) {
        self.close_webrtc();
    }
}

impl StreamWriter {
    #[inline]
    pub fn set_send_timeout(&mut self, ms: u64) {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.set_send_timeout(ms),
            Self::WebSocket(s) => s.set_send_timeout(ms),
            Self::Tcp(s) => s.set_send_timeout(ms),
        }
    }

    #[inline]
    pub async fn send(&mut self, msg: &impl protobuf::Message) -> ResultType<()> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.send(msg).await,
            Self::WebSocket(s) => s.send(msg).await,
            Self::Tcp(s) => s.send(msg).await,
        }
    }

    #[inline]
    pub async fn send_bytes(&mut self, bytes: bytes::Bytes) -> ResultType<()> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.send_bytes(bytes).await,
            Self::WebSocket(s) => s.send_bytes(bytes).await,
            Self::Tcp(s) => s.send_bytes(bytes).await,
        }
    }

    #[inline]
    pub async fn send_raw(&mut self, bytes: Vec<u8>) -> ResultType<()> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.send_raw(bytes).await,
            Self::WebSocket(s) => s.send_raw(bytes).await,
            Self::Tcp(s) => s.send_raw(bytes).await,
        }
    }
}

// support Websocket and tcp.
pub enum Stream {
    #[cfg(feature = "webrtc")]
    WebRTC(webrtc::WebRTCStream),
    WebSocket(websocket::WsFramedStream),
    Tcp(tcp::FramedStream),
    /// Read half after `detach_writer` moves the write half into a dedicated task.
    /// Any incidental `send*` calls route through the unbounded sender in strict
    /// encryption-nonce order.
    #[doc(hidden)]
    Detached(StreamReader, mpsc::UnboundedSender<Vec<u8>>),
}

impl Stream {
    #[inline]
    pub fn set_send_timeout(&mut self, ms: u64) {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.set_send_timeout(ms),
            Stream::WebSocket(s) => s.set_send_timeout(ms),
            Stream::Tcp(s) => s.set_send_timeout(ms),
            Stream::Detached(_, _) => {}
        }
    }

    #[inline]
    pub fn set_raw(&mut self) {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.set_raw(),
            Stream::WebSocket(s) => s.set_raw(),
            Stream::Tcp(s) => s.set_raw(),
            Stream::Detached(_, _) => {}
        }
    }

    /// The largest message the peer may send. Lowered before authorization, where nothing a peer
    /// legitimately sends is large, so an unauthenticated connection cannot make us hold more than
    /// that. Each transport clamps `n` to its own ceiling, so `usize::MAX` restores the default.
    ///
    /// Set it before the first read of untrusted data. Lowering it later is not a way to constrain
    /// a message already in progress: what that does to one is up to the transport.
    #[inline]
    pub fn set_max_packet_length(&mut self, n: usize) {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.set_max_packet_length(n),
            Stream::WebSocket(s) => s.set_max_packet_length(n),
            Stream::Tcp(s) => s.codec_mut().set_max_packet_length(n),
            Stream::Detached(r, _) => r.set_max_packet_length(n),
        }
    }

    #[inline]
    pub async fn send_bytes(&mut self, bytes: bytes::Bytes) -> ResultType<()> {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.send_bytes(bytes).await,
            Stream::WebSocket(s) => s.send_bytes(bytes).await,
            Stream::Tcp(s) => s.send_bytes(bytes).await,
            Stream::Detached(_, _) => {
                bail!("cannot call unencrypted send_bytes on a detached stream")
            }
        }
    }

    #[inline]
    pub async fn send_raw(&mut self, bytes: Vec<u8>) -> ResultType<()> {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.send_raw(bytes).await,
            Stream::WebSocket(s) => s.send_raw(bytes).await,
            Stream::Tcp(s) => s.send_raw(bytes).await,
            Stream::Detached(_, tx) => tx
                .send(bytes)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stream writer gone").into()),
        }
    }

    #[inline]
    pub fn set_key(&mut self, key: Key) {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.set_key(key),
            Stream::WebSocket(s) => s.set_key(key),
            Stream::Tcp(s) => s.set_key(key),
            Stream::Detached(_, _) => {}
        }
    }

    /// The stream key for the key exchange version in `t.picked`: version 0 is `set_key`, and
    /// version 1 derives one key per direction from the transcript. Any other version is refused
    /// rather than run as one of these. `is_initiator` is the side that sent the sealed key.
    #[inline]
    pub fn set_negotiated_key(
        &mut self,
        key: Key,
        is_initiator: bool,
        t: &tcp::KxTranscript,
    ) -> ResultType<()> {
        match t.picked {
            0 => {
                if matches!(self, Stream::Detached(_, _)) {
                    bail!("cannot change key on a split stream");
                }
                self.set_key(key);
                Ok(())
            }
            1 => match self {
                #[cfg(feature = "webrtc")]
                Stream::WebRTC(_) => bail!("key exchange version 1 does not apply to WebRTC"),
                Stream::WebSocket(s) => s.set_key_split(key, is_initiator, t),
                Stream::Tcp(s) => s.set_key_split(key, is_initiator, t),
                Stream::Detached(_, _) => bail!("cannot change key on a split stream"),
            },
            v => bail!("unsupported key exchange version {}", v),
        }
    }

    /// An opaque token that changes whenever bytes have arrived from the peer, a fragment of a
    /// message that is still incomplete included. Compare successive samples; the value itself
    /// means nothing. `None` where the transport reports no such thing.
    ///
    /// A message reaches the caller only once it is whole, so `next()` alone cannot distinguish a
    /// peer sending a large one — a clipboard image is the case that occurs — from one that died
    /// mid-message. Sampling this alongside the last received message tells them apart.
    ///
    /// TCP and WebSocket answer `None` on purpose: this change leaves their existing close, error
    /// and 30s-timeout behaviour exactly as it was, and giving them a value would alter it.
    #[inline]
    pub fn rx_progress(&self) -> Option<u64> {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => Some(s.rx_progress()),
            Stream::Detached(r, _) => r.rx_progress(),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Whether ICE has stopped hearing from the peer on a WebRTC transport. Transient and
    /// recoverable — it says the peer is worth suspecting, never that the session is over — and
    /// always false for transports this change leaves alone.
    ///
    /// Maintained by ICE's own task, so unlike anything derived from the session's read loop it
    /// stays accurate while that loop is busy sending.
    #[inline]
    pub fn webrtc_disconnected(&self) -> bool {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.is_disconnected(),
            Stream::Detached(r, _) => r.webrtc_disconnected(),
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    #[inline]
    pub fn is_secured(&self) -> bool {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.is_secured(),
            Stream::WebSocket(s) => s.is_secured(),
            Stream::Tcp(s) => s.is_secured(),
            Stream::Detached(r, _) => r.is_secured(),
        }
    }

    /// Whether this is a WebRTC transport. Used to enforce the WebRTC-only DTLS fingerprint
    /// binding (fail closed) in the secure handshake.
    #[inline]
    pub fn is_webrtc(&self) -> bool {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(_) => true,
            Stream::Detached(r, _) => r.is_webrtc(),
            #[allow(unreachable_patterns)]
            _ => false,
        }
    }

    /// Close the underlying WebRTC peer connection if this is a WebRTC stream; no-op otherwise.
    /// A WebRTC pc is kept alive by the global session cache and its cleanup handler only fires on
    /// a terminal ICE state, so it must be closed explicitly at session end. TCP/WebSocket streams
    /// release their resources on drop and need nothing here.
    ///
    /// Deliberately not `async`: most callers sit in a `select!` arm or a future the UI can
    /// abandon, and an awaited close that loses that race is unretryable — `close()` latches
    /// `is_closed` before its first await, so every later attempt early-returns while the state
    /// handler that would evict the session never runs. With no await point here there is
    /// nothing to cancel; the teardown runs to completion on the WebRTC I/O runtime
    /// (see `webrtc::WEBRTC_RT`) that owns the pc's sockets and pump tasks, so it reaches the
    /// wire even after a caller's own runtime dies on return.
    #[inline]
    pub fn close_webrtc(&self) {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.close_detached(),
            Stream::Detached(r, _) => r.close_webrtc(),
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }

    /// Whether an established WebRTC transport runs through a TURN relay (used for the UI's
    /// direct/relayed flag). `None` for non-WebRTC transports, and for a non-relay-policy pc
    /// before ICE selects a pair; a Relay-policy pc answers `Some(true)` straight away — see
    /// `WebRTCStream::is_relayed`.
    #[inline]
    pub async fn webrtc_relayed(&self) -> Option<bool> {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.is_relayed().await,
            Stream::Detached(r, _) => r.webrtc_relayed().await,
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// Whether an established WebRTC transport reaches the peer over IPv6 (used to name the
    /// transport in the UI). `None` for non-WebRTC transports and before ICE selects a pair —
    /// every other transport already carries the family in the label it was raced under.
    #[inline]
    pub async fn webrtc_remote_ipv6(&self) -> Option<bool> {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.is_remote_ipv6().await,
            Stream::Detached(r, _) => r.webrtc_remote_ipv6().await,
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// DTLS certificate fingerprint for a WebRTC stream (`local`=true for this endpoint's own
    /// cert, false for the peer's), used to bind the channel to the signed peer identity.
    /// Returns None for non-WebRTC transports, which authenticate via the secretbox key exchange.
    #[inline]
    #[cfg_attr(not(feature = "webrtc"), allow(unused_variables))]
    pub async fn dtls_fingerprint(&self, local: bool) -> Option<String> {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => {
                if local {
                    s.local_dtls_fingerprint().await.ok()
                } else {
                    s.remote_dtls_fingerprint().await.ok()
                }
            }
            Stream::Detached(r, _) => r.dtls_fingerprint(local).await,
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[inline]
    pub async fn next_timeout(
        &mut self,
        timeout: u64,
    ) -> Option<Result<bytes::BytesMut, std::io::Error>> {
        match self {
            #[cfg(feature = "webrtc")]
            Stream::WebRTC(s) => s.next_timeout(timeout).await,
            Stream::WebSocket(s) => s.next_timeout(timeout).await,
            Stream::Tcp(s) => s.next_timeout(timeout).await,
            Stream::Detached(r, _) => r.next_timeout(timeout).await,
        }
    }

    /// send message
    #[inline]
    pub async fn send(&mut self, msg: &impl protobuf::Message) -> ResultType<()> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.send(msg).await,
            Self::WebSocket(ws) => ws.send(msg).await,
            Self::Tcp(tcp) => tcp.send(msg).await,
            Self::Detached(_, tx) => tx
                .send(msg.write_to_bytes()?)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stream writer gone").into()),
        }
    }

    /// receive message
    #[inline]
    pub async fn next(&mut self) -> Option<Result<bytes::BytesMut, std::io::Error>> {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.next().await,
            Self::WebSocket(ws) => ws.next().await,
            Self::Tcp(tcp) => tcp.next().await,
            Self::Detached(r, _) => r.next().await,
        }
    }

    #[inline]
    pub fn local_addr(&self) -> SocketAddr {
        match self {
            #[cfg(feature = "webrtc")]
            Self::WebRTC(s) => s.local_addr(),
            Self::WebSocket(ws) => ws.local_addr(),
            Self::Tcp(tcp) => tcp.local_addr(),
            Self::Detached(r, _) => r.local_addr(),
        }
    }

    /// Split into independent reader and writer halves for full-duplex concurrent I/O.
    /// `StreamReader` inherits sole ownership of WebRTC teardown on drop.
    pub fn into_split(self) -> ResultType<(StreamReader, StreamWriter)> {
        if matches!(self, Self::Detached(_, _)) {
            bail!("stream writer is already detached");
        }
        // Suppress `Drop for Stream` while moving out of the variant; ownership of any
        // WebRTC transport transfers intact to `StreamReader`.
        let me = ManuallyDrop::new(self);
        let parts = unsafe {
            match &*me {
                #[cfg(feature = "webrtc")]
                Self::WebRTC(s) => {
                    let reader = std::ptr::read(s);
                    let writer = reader.clone();
                    (StreamReader::WebRTC(reader), StreamWriter::WebRTC(writer))
                }
                Self::WebSocket(ws) => {
                    let (r, w) = std::ptr::read(ws).into_split();
                    (StreamReader::WebSocket(r), StreamWriter::WebSocket(w))
                }
                Self::Tcp(tcp) => {
                    let (r, w) = std::ptr::read(tcp).into_split();
                    (StreamReader::Tcp(r), StreamWriter::Tcp(w))
                }
                Self::Detached(_, _) => unreachable!(),
            }
        };
        Ok(parts)
    }

    /// Split `*self` in place, keeping the reader half behind `Stream` while returning
    /// the write half and a high-priority raw outbound queue for any residual `Stream::send*`
    /// calls so all outbound encryption stays strictly ordered in a single writer task.
    pub fn detach_writer(&mut self) -> Option<(StreamWriter, mpsc::UnboundedReceiver<Vec<u8>>)> {
        if matches!(self, Self::Detached(_, _)) {
            return None;
        }
        struct AbortOnPanic;
        impl Drop for AbortOnPanic {
            fn drop(&mut self) {
                std::process::abort();
            }
        }
        let (raw_tx, raw_rx) = mpsc::unbounded_channel();
        // SAFETY: we immediately write a valid `Stream::Detached` back before returning;
        // `AbortOnPanic` guarantees an unexpected unwind can never double-drop `*self`.
        unsafe {
            let guard = AbortOnPanic;
            let owned = std::ptr::read(self);
            let (reader, writer) = owned.into_split().expect("non-detached stream split");
            std::ptr::write(self, Self::Detached(reader, raw_tx));
            std::mem::forget(guard);
            Some((writer, raw_rx))
        }
    }

    #[inline]
    pub fn from(stream: TcpStream, stream_addr: SocketAddr) -> Self {
        Self::Tcp(tcp::FramedStream::from(stream, stream_addr))
    }
}

/// Owning the stream owns the transport, WebRTC included.
///
/// A peer connection outlives its handle — the session cache holds a clone, and the handler that
/// evicts it only fires on a terminal ICE state — so it has to be closed explicitly. Doing that
/// at each exit path made it an obligation every `return`, `break` and `?` had to remember, and
/// the long-lived side never did: `server::connection` ends its ~15 exits by dropping the stream.
/// Nothing warned, because a missed close leaks silently and only under WebRTC.
///
/// `Stream` is not `Clone`, so dropping it really is the end of the transport and there is no
/// second owner to surprise. Explicit `close_webrtc()` calls remain valid — they close sooner
/// than scope end — but they are now an optimization rather than the thing correctness rests on.
impl Drop for Stream {
    fn drop(&mut self) {
        // `StreamReader::drop` owns WebRTC teardown once detached.
        if !matches!(self, Self::Detached(_, _)) {
            self.close_webrtc();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_set_negotiated_key_refuses_unknown_versions() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut stream = Stream::from(TcpStream::connect(addr).await.unwrap(), addr);
        let t = |picked| tcp::KxTranscript {
            initiator_pk: &[1u8; 32],
            responder_pk: &[2u8; 32],
            advertised: 1,
            picked,
        };
        let mut set = |picked| stream.set_negotiated_key(Key([0u8; 32]), true, &t(picked));
        assert!(set(2).is_err());
        assert!(set(1).is_ok());
    }

    #[tokio::test]
    async fn test_detach_writer_preserves_split_key_bidirectional_order() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (c_sock, s_pair) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (s_sock, s_addr) = s_pair.unwrap();
        let mut client = Stream::from(c_sock.unwrap(), addr);
        let mut server = Stream::from(s_sock, s_addr);
        let key = Key([0x42; 32]);
        let t = tcp::KxTranscript {
            initiator_pk: &[1u8; 32],
            responder_pk: &[2u8; 32],
            advertised: 1,
            picked: 1,
        };
        client.set_negotiated_key(key.clone(), true, &t).unwrap();
        server.set_negotiated_key(key, false, &t).unwrap();

        // Advance sequence counters before detaching to ensure non-zero counter handoff.
        client.send_raw(b"pre-c2s".to_vec()).await.unwrap();
        assert_eq!(&server.next().await.unwrap().unwrap()[..], b"pre-c2s");
        server.send_raw(b"pre-s2c".to_vec()).await.unwrap();
        assert_eq!(&client.next().await.unwrap().unwrap()[..], b"pre-s2c");

        let (mut c_writer, mut c_raw) = client.detach_writer().unwrap();
        let (mut s_writer, _s_raw) = server.detach_writer().unwrap();
        assert!(client.detach_writer().is_none());

        client.send_raw(b"via-detached-tx".to_vec()).await.unwrap();
        let queued = c_raw.recv().await.unwrap();
        let (r1, r2, r3, r4) = tokio::join!(
            async {
                c_writer.send_raw(queued).await.unwrap();
                c_writer.send_raw(b"direct-c2s".to_vec()).await.unwrap();
            },
            async {
                s_writer.send_raw(b"direct-s2c".to_vec()).await.unwrap();
            },
            async {
                let a = server.next().await.unwrap().unwrap();
                let b = server.next().await.unwrap().unwrap();
                (a, b)
            },
            async { client.next().await.unwrap().unwrap() },
        );
        let _ = (r1, r2);
        assert_eq!(&r3.0[..], b"via-detached-tx");
        assert_eq!(&r3.1[..], b"direct-c2s");
        assert_eq!(&r4[..], b"direct-s2c");
    }

    #[tokio::test]
    async fn test_detach_writer_drains_prebuffered_pipelined_frames() {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let mut client = Stream::Tcp(tcp::FramedStream::from(a, addr));
        let mut server = Stream::Tcp(tcp::FramedStream::from(b, addr));
        let key = Key([0x33; 32]);
        let t = tcp::KxTranscript {
            initiator_pk: &[5u8; 32],
            responder_pk: &[6u8; 32],
            advertised: 1,
            picked: 1,
        };
        client.set_negotiated_key(key.clone(), true, &t).unwrap();
        server.set_negotiated_key(key, false, &t).unwrap();

        // Pipeline two encrypted frames together so the first `server.next()` pulls
        // both frames into `Framed`'s read buffer before `detach_writer()` runs.
        client.send_raw(b"frame-1".to_vec()).await.unwrap();
        client.send_raw(b"frame-2".to_vec()).await.unwrap();
        assert_eq!(&server.next().await.unwrap().unwrap()[..], b"frame-1");

        let (_writer, _raw) = server.detach_writer().unwrap();
        let second = crate::timeout(500, server.next())
            .await
            .expect("pre-buffered second frame must not stall after detach")
            .unwrap()
            .unwrap();
        assert_eq!(&second[..], b"frame-2");
        assert!(server.send_bytes(bytes::Bytes::from_static(b"raw")).await.is_err());
    }
}
