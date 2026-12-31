use hbb_common::{
    anyhow,
    bytes::{BufMut, Bytes, BytesMut},
    bytes_codec::BytesCodec,
    config, log,
    tcp::{DynTcpStream, FramedStream},
    tokio::{
        self,
        net::UdpSocket,
        sync::{mpsc, oneshot, watch},
    },
    tokio_util, ResultType, Stream,
};
use kcp_sys::{
    endpoint::{ConnId, KcpEndpoint},
    ffi_safe::KcpConfig,
    packet_def::{KcpPacket, KcpPacketHeader},
    stream,
};
use std::{net::SocketAddr, sync::Arc};

mod mtu;

pub struct KcpStream {
    endpoint: KcpEndpoint,
    conn_id: ConnId,
    stop_sender: Option<oneshot::Sender<()>>,
    refusal: Arc<UdpRefusal>,
    #[cfg(target_os = "linux")]
    pub(crate) peer_addr: Option<SocketAddr>,
}

// A connected UDP socket can report a closed port on either send or receive.
// This is a hint only. A subsequent valid packet invalidates the timestamp
// without adding a lock or an atomic operation on the packet path.
#[derive(Default)]
struct UdpRefusal(std::sync::Mutex<Option<tokio::time::Instant>>);

impl UdpRefusal {
    fn observe(&self, error: &std::io::Error) {
        use std::io::ErrorKind::{ConnectionRefused, ConnectionReset};
        if matches!(error.kind(), ConnectionRefused | ConnectionReset) {
            *self.0.lock().unwrap() = Some(tokio::time::Instant::now());
        }
    }

    fn since_last_packet(&self, silent: std::time::Duration) -> bool {
        self.0
            .lock()
            .unwrap()
            .is_some_and(|at| at.elapsed() < silent)
    }
}

fn datagram_too_large(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(winapi::um::winsock2::WSAEMSGSIZE)
    }
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(hbb_common::libc::EMSGSIZE)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

const KCP_IO_ERR_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
static KCP_SEND_ERR_LOG: hbb_common::log_throttle::LogThrottle =
    hbb_common::log_throttle::LogThrottle::new(KCP_IO_ERR_LOG_INTERVAL);
static KCP_RECV_ERR_LOG: hbb_common::log_throttle::LogThrottle =
    hbb_common::log_throttle::LogThrottle::new(KCP_IO_ERR_LOG_INTERVAL);

impl KcpStream {
    // Keep the UDP pump alive until KCP acknowledges the last frame. A lost
    // packet or a stalled send window must still fit in the login deadline.
    pub(crate) const CLOSE_BUDGET: std::time::Duration = std::time::Duration::from_millis(150);

    /// For framed sessions only. After a raw forward opens, bytes go to the target service.
    pub(crate) async fn send_close_reason(stream: &mut Stream) {
        use tokio::io::AsyncWriteExt;

        let close = async {
            let mut msg = base::message_proto::Message::new();
            msg.mut_misc().set_close_reason("kcp".to_owned());
            stream.send(&msg).await?;
            match stream {
                Stream::Tcp(framed) => framed.0.get_mut().shutdown().await?,
                // The mux owns its write half in a separate task.
                Stream::Detached(_, _) => {
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await
                }
                _ => {}
            }
            Ok::<_, anyhow::Error>(())
        };
        match tokio::time::timeout(Self::CLOSE_BUDGET, close).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => log::debug!("KCP close failed: {}", e),
            Err(_) => log::debug!("KCP close acknowledgement timed out"),
        }
    }

    // Check the connected route before KCP queues any segments.
    // Apply the smaller budget before the first write. It affects only this sender.
    fn apply_kcp_config(endpoint: &mut KcpEndpoint, socket: &UdpSocket) -> ResultType<()> {
        let default_mtu = KcpConfig::new_turbo(0).mtu;
        let mtu_limit = mtu::kcp_payload_limit(socket)?
            .filter(|limit| default_mtu.is_some_and(|default| *limit < default));
        let congestion_window = crate::get_kcp_cc_enabled();
        if mtu_limit.is_some() || congestion_window {
            endpoint.set_kcp_config_factory(Box::new(move |conv| {
                let mut config = KcpConfig::new_turbo(conv);
                if mtu_limit.is_some() {
                    config.mtu = mtu_limit;
                }
                if congestion_window {
                    config.nc = Some(0);
                }
                config
            }));
        }
        Ok(())
    }

    /// How long since a valid packet was last received from the peer, or `None` once the
    /// connection is gone. Answered by the KCP endpoint's own tasks, not by the session's read
    /// loop, so it stays meaningful while that loop is busy sending a large message; and the
    /// endpoint pings an idle peer often enough that silence here means the peer, not quiet.
    pub fn peer_silent_for(&self) -> Option<std::time::Duration> {
        self.endpoint.peer_silent_for(&self.conn_id)
    }

    pub(crate) fn port_refused_since_last_packet(&self, silent: std::time::Duration) -> bool {
        self.refusal.since_last_packet(silent)
    }

    pub(crate) fn video_sender(&self) -> kcp_sys::endpoint::VideoSender {
        self.endpoint.video_sender(&self.conn_id)
    }

    fn create_framed(stream: stream::KcpStream, local_addr: Option<SocketAddr>) -> Stream {
        Stream::Tcp(FramedStream(
            tokio_util::codec::Framed::new(DynTcpStream(Box::new(stream)), BytesCodec::new()),
            local_addr.unwrap_or(config::Config::get_any_listen_addr(true)),
            None,
            0,
        ))
    }

    pub async fn accept(
        udp_socket: Arc<UdpSocket>,
        timeout: std::time::Duration,
        init_packet: Option<BytesMut>,
    ) -> ResultType<(Self, Stream)> {
        hbb_common::tune_udp_socket_buffers(&udp_socket, 2 * 1024 * 1024);
        let mut endpoint = KcpEndpoint::new();
        Self::apply_kcp_config(&mut endpoint, &udp_socket)?;

        let (input, output) = (
            endpoint.input_sender(),
            endpoint
                .output_receiver()
                .ok_or_else(|| anyhow::anyhow!("Failed to get output receiver"))?,
        );
        let (stop_sender, stop_receiver) = oneshot::channel();
        if let Some(packet) = init_packet {
            if packet.len() >= std::mem::size_of::<KcpPacketHeader>() {
                input.send(packet.into()).await?;
            }
        }
        let (mut stopped, refusal) =
            Self::kcp_io(udp_socket.clone(), input, output, stop_receiver).await;
        endpoint
            .run_until(Self::wait_for_udp_stop(stopped.clone()))
            .await;

        let conn_id = tokio::select! {
            result = tokio::time::timeout(timeout, endpoint.accept()) => result??,
            _ = stopped.changed() => return Err(anyhow::anyhow!("KCP UDP socket stopped")),
        };
        if let Some(stream) = stream::KcpStream::new(&endpoint, conn_id) {
            Ok((
                Self {
                    endpoint,
                    conn_id,
                    stop_sender: Some(stop_sender),
                    refusal,
                    #[cfg(target_os = "linux")]
                    peer_addr: udp_socket.peer_addr().ok(),
                },
                Self::create_framed(stream, udp_socket.local_addr().ok()),
            ))
        } else {
            Err(anyhow::anyhow!("Failed to create KcpStream"))
        }
    }

    pub async fn connect(
        udp_socket: Arc<UdpSocket>,
        timeout: std::time::Duration,
    ) -> ResultType<(Self, Stream)> {
        hbb_common::tune_udp_socket_buffers(&udp_socket, 2 * 1024 * 1024);
        let mut endpoint = KcpEndpoint::new();
        Self::apply_kcp_config(&mut endpoint, &udp_socket)?;

        let (input, output) = (
            endpoint.input_sender(),
            endpoint
                .output_receiver()
                .ok_or_else(|| anyhow::anyhow!("Failed to get output receiver"))?,
        );
        let (stop_sender, stop_receiver) = oneshot::channel();
        let (mut stopped, refusal) =
            Self::kcp_io(udp_socket.clone(), input, output, stop_receiver).await;
        endpoint
            .run_until(Self::wait_for_udp_stop(stopped.clone()))
            .await;

        let conn_id = tokio::select! {
            result = endpoint.connect(timeout, 0, 0, Bytes::new()) => result?,
            _ = stopped.changed() => return Err(anyhow::anyhow!("KCP UDP socket stopped")),
        };
        if let Some(stream) = stream::KcpStream::new(&endpoint, conn_id) {
            Ok((
                Self {
                    endpoint,
                    conn_id,
                    stop_sender: Some(stop_sender),
                    refusal,
                    #[cfg(target_os = "linux")]
                    peer_addr: udp_socket.peer_addr().ok(),
                },
                Self::create_framed(stream, udp_socket.local_addr().ok()),
            ))
        } else {
            Err(anyhow::anyhow!("Failed to create KcpStream"))
        }
    }

    async fn wait_for_udp_stop(mut stopped: watch::Receiver<bool>) {
        let _ = stopped.wait_for(|stopped| *stopped).await;
    }

    async fn kcp_io(
        udp_socket: Arc<UdpSocket>,
        input: mpsc::Sender<KcpPacket>,
        mut output: mpsc::Receiver<KcpPacket>,
        stop_receiver: oneshot::Receiver<()>,
    ) -> (watch::Receiver<bool>, Arc<UdpRefusal>) {
        let refusal = Arc::new(UdpRefusal::default());
        let send_refusal = refusal.clone();
        let recv_refusal = refusal.clone();
        let (stop_tx, stop_rx) = watch::channel(false);
        let stop_tx = Arc::new(stop_tx);
        let stop_rx_tx = stop_tx.clone();
        tokio::spawn(async move {
            let _ = stop_receiver.await;
            let _ = stop_rx_tx.send(true);
        });
        let send_udp = udp_socket.clone();
        let mut send_stop = stop_rx.clone();
        let send_stop_tx = stop_tx.clone();
        tokio::spawn(async move {
            let mut retry_at = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    _ = send_stop.changed() => {
                        if *send_stop.borrow() {
                            break;
                        }
                    }
                    data = output.recv() => {
                        let Some(data) = data else {
                            let _ = send_stop_tx.send(true);
                            break;
                        };
                        if tokio::time::Instant::now() < retry_at {
                            continue;
                        }
                        let bytes = data.inner();
                        let sent = tokio::select! {
                            _ = send_stop.changed() => break,
                            sent = send_udp.send(&bytes) => sent,
                        };
                        if let Err(error) = sent {
                            send_refusal.observe(&error);
                            if datagram_too_large(&error) {
                                if let Some(n) = KCP_SEND_ERR_LOG.due() {
                                    log::debug!("KCP datagram exceeds path MTU x{n}: {error}");
                                }
                                let _ = send_stop_tx.send(true);
                                break;
                            }
                            if let Some(n) = KCP_SEND_ERR_LOG.due() {
                                log::debug!("KCP send error x{n} (treated as loss), last: {error}");
                            }
                            // Let KCP retransmit the affected window. Waiting on every
                            // queued packet stalls the next ACK and receive-window update.
                            retry_at = tokio::time::Instant::now() + std::time::Duration::from_millis(10);
                        }
                    }
                }
            }
        });
        let recv_udp = udp_socket;
        let mut recv_stop = stop_rx.clone();
        let recv_stop_tx = stop_tx;
        tokio::spawn(async move {
            // Split a receive slab into independent packets instead of allocating and
            // copying every datagram. A spare byte distinguishes oversized datagrams.
            const MAX_PACKET: usize = 1500;
            const SLAB: usize = 16 * 1024;
            let mut buf = BytesMut::with_capacity(SLAB);
            loop {
                if buf.capacity() <= MAX_PACKET {
                    buf = BytesMut::with_capacity(SLAB);
                }
                let mut datagram = (&mut buf).limit(MAX_PACKET + 1);
                tokio::select! {
                    _ = recv_stop.changed() => {
                        if *recv_stop.borrow() {
                            log::debug!("KCP io loop received stop signal");
                            break;
                        }
                    }
                    result = recv_udp.recv_buf(&mut datagram) => {
                        match result {
                            Ok(size) => {
                                if size < std::mem::size_of::<KcpPacketHeader>() || size > MAX_PACKET {
                                    buf.clear();
                                    continue;
                                }
                                let packet = buf.split().into();
                                let queued = tokio::select! {
                                    _ = recv_stop.changed() => break,
                                    queued = input.send(packet) => queued,
                                };
                                if queued.is_err() {
                                    let _ = recv_stop_tx.send(true);
                                    break;
                                }
                            }
                            Err(e) => {
                                recv_refusal.observe(&e);
                                if let Some(n) = KCP_RECV_ERR_LOG.due() {
                                    log::debug!("KCP recv error x{n} (treated as loss), last: {e}");
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                            }
                        }
                    }
                }
            }
        });
        (stop_rx, refusal)
    }
}

impl Drop for KcpStream {
    fn drop(&mut self) {
        if let Some(sender) = self.stop_sender.take() {
            let _ = sender.send(());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_a_port_refusal_newer_than_the_last_packet_counts() {
        use std::io::{Error, ErrorKind};
        let hint = UdpRefusal::default();
        let quiet = Duration::from_secs(8);
        for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock, ErrorKind::Other] {
            hint.observe(&Error::from(kind));
            assert!(!hint.since_last_packet(quiet));
        }
        for kind in [ErrorKind::ConnectionRefused, ErrorKind::ConnectionReset] {
            let hint = UdpRefusal::default();
            hint.observe(&Error::from(kind));
            assert!(hint.since_last_packet(quiet));
            // A later gap must not resurrect a refusal before the last good packet.
            *hint.0.lock().unwrap() = Some(tokio::time::Instant::now() - quiet);
            assert!(!hint.since_last_packet(Duration::from_secs(3)));
        }
    }

    async fn connected_pair() -> (Arc<UdpSocket>, Arc<UdpSocket>) {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        a.connect(b.local_addr().unwrap()).await.unwrap();
        b.connect(a.local_addr().unwrap()).await.unwrap();
        (Arc::new(a), Arc::new(b))
    }

    pub(crate) async fn establish() -> ((KcpStream, Stream), (KcpStream, Stream)) {
        let (a, b) = connected_pair().await;
        let (accept_res, connect_res) = tokio::join!(
            KcpStream::accept(b, Duration::from_secs(5), None),
            KcpStream::connect(a, Duration::from_secs(5))
        );
        (
            connect_res.expect("connect over loopback"),
            accept_res.expect("accept over loopback"),
        )
    }

    #[tokio::test]
    async fn receive_slab_preserves_datagram_boundaries_across_rollovers() {
        let (sender, receiver) = connected_pair().await;
        let (input, mut packets) = mpsc::channel(64);
        let (_output, output_rx) = mpsc::channel(1);
        let (stop, stopped) = oneshot::channel();
        let _io = KcpStream::kcp_io(receiver, input, output_rx, stopped).await;
        sender.send(b"short").await.unwrap();
        let mut held = Vec::new();
        for n in 1..=32u8 {
            let data = vec![n; 997 + n as usize];
            sender.send(&data).await.unwrap();
            let packet = tokio::time::timeout(Duration::from_secs(2), packets.recv())
                .await
                .unwrap()
                .unwrap();
            held.push((packet, data));
        }
        for (packet, data) in held {
            assert_eq!(&packet.inner()[..], &data[..]);
        }
        stop.send(()).unwrap();
    }

    #[tokio::test]
    async fn stopping_udp_io_wakes_the_established_stream() {
        let ((mut kcp, mut stream), _peer) = establish().await;
        kcp.stop_sender.take().unwrap().send(()).unwrap();

        let received = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("a stopped UDP path should wake the session reader");
        assert!(received.map_or(true, |result| result.is_err()));
    }

    // The full client path over real loopback sockets: handshake through the kcp_io
    // pumps, framed data both ways, then a graceful close. The endpoint guard stays
    // alive across the stream drop so the FIN can go out, and the peer's framed
    // stream must end (BrokenPipe from the kcp reader) instead of hanging.
    #[tokio::test]
    async fn test_kcp_stream_loopback_roundtrip_and_close() {
        let ((_guard_a, mut stream_a), (_guard_b, mut stream_b)) = establish().await;
        #[cfg(target_os = "linux")]
        assert_eq!(_guard_a.peer_addr, Some(stream_b.local_addr()));

        stream_a
            .send_bytes(Bytes::from_static(b"ping"))
            .await
            .unwrap();
        let got = stream_b.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&got[..], b"ping");

        stream_b
            .send_bytes(Bytes::from_static(b"pong"))
            .await
            .unwrap();
        let got = stream_a.next_timeout(5000).await.unwrap().unwrap();
        assert_eq!(&got[..], b"pong");

        drop(stream_a);
        expect_peer_closed(&mut stream_b).await;
    }

    async fn expect_peer_closed(peer: &mut Stream) {
        match tokio::time::timeout(Duration::from_secs(10), peer.next())
            .await
            .expect("the peer did not observe KCP close")
        {
            None => {}
            Some(Err(error)) => assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe),
            Some(Ok(data)) => panic!("unexpected {} bytes after close", data.len()),
        }
    }

    // A writer that queues many frames and closes immediately must not cost the
    // reader any of them: every frame arrives intact, in order, before end-of-stream.
    // This is the client-side pin for the kcp-sys close-tail-drain semantics, through
    // the real BytesCodec framing rustdesk sessions use.
    #[tokio::test]
    async fn test_kcp_stream_close_delivers_all_frames() {
        let ((_guard_a, mut tx), (_guard_b, mut rx)) = establish().await;

        const N: usize = 50;
        let mut payload = vec![7u8; 32 * 1024];
        for index in 0..N {
            payload[0] = index as u8;
            tx.send_bytes(Bytes::from(payload.clone())).await.unwrap();
        }
        drop(tx);

        tokio::time::timeout(Duration::from_secs(10), async {
            for index in 0..N {
                let data = rx.next().await.expect("lost tail frame").unwrap();
                assert_eq!(data.len(), payload.len(), "frame boundary broken");
                assert_eq!(data[0], index as u8, "frame reordered");
                assert!(data[1..].iter().all(|&b| b == 7), "frame content corrupted");
            }
        })
        .await
        .expect("the peer did not drain its KCP tail");
        expect_peer_closed(&mut rx).await;
    }
}
