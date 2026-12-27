use hbb_common::{
    bytes::Bytes,
    log,
    tokio::{
        self,
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
        sync::{mpsc, oneshot, watch, Notify, OwnedSemaphorePermit, Semaphore},
    },
    tokio_util::task::AbortOnDropHandle,
    ResultType,
};
use base::message_proto::*;
use std::sync::{Arc, Mutex};

/// On the wire and fixed forever: what the controller may have in flight on a
/// channel before `opened` brings the peer's window.
pub const INITIAL_WINDOW: u32 = 64 * 1024;
/// Also on the wire and fixed forever: the window a `data` frame costs at
/// minimum, whatever its length. It bounds the per-frame bookkeeping a peer
/// can make us hold — 1-byte frames would otherwise cost it one byte and us
/// a queue entry.
pub const MIN_FRAME_CHARGE: u32 = 64;
pub const CHANNEL_WINDOW: u32 = 1024 * 1024;
pub const MAX_FRAME: usize = 56 * 1024;
/// Cap on one framed packet once the tunnel is up: a `MAX_FRAME` data frame,
/// its protobuf envelope and the 16-byte MAC fit with room to spare. The codec
/// otherwise takes a header declaring up to 1 GiB, and the channel window is
/// only checked once the whole packet has arrived.
pub const MAX_PACKET: usize = 128 * 1024;
/// Pin at 128 KiB (not CHANNEL_WINDOW / 2) so unmodified 1.5.1 peers with a
/// 256 KiB MAX_SEND_CREDIT cap receive timely window updates and never stall.
pub const UPDATE_THRESHOLD: u32 = 128 * 1024;
pub const MAX_CHANNELS: usize = 256;
pub const DATA_QUEUE_FRAMES: usize = 128;
/// Cap outstanding data even when a peer advertises a larger window.
pub const MAX_SEND_CREDIT: u32 = CHANNEL_WINDOW;

pub fn effective_window(advertised: u32) -> u32 {
    advertised.max(INITIAL_WINDOW)
}

/// For a tunnel's stream once multiplexing is agreed, on both sides. The
/// WebSocket and WebRTC codecs carry caps of their own.
pub fn cap_packet_size(stream: &mut hbb_common::Stream) {
    if let hbb_common::Stream::Tcp(s) = stream {
        s.0.codec_mut().set_max_packet_length(MAX_PACKET);
    }
}

/// Legacy peers use a raw byte stream after login. Keep the negotiated
/// transport and wire mode, but never block reads behind the opposite write.
/// On EOF finish the already accepted write before dropping either half.
pub(crate) async fn forward_raw(
    socket: impl AsyncRead + AsyncWrite + Unpin,
    stream: &mut hbb_common::Stream,
    prebuf: Vec<u8>,
    write_timeout_ms: u64,
    active: impl Fn() + Sync,
) -> ResultType<()> {
    use hbb_common::{
        anyhow::Context,
        futures::StreamExt,
        tokio_util::{
            codec::{BytesCodec, FramedRead},
            sync::CancellationToken,
        },
    };

    stream.set_raw();
    let (mut writer, _raw) = stream
        .detach_writer()
        .context("Port forward writer already detached")?;
    writer.set_send_timeout(write_timeout_ms);
    let (read, mut write) = tokio::io::split(socket);
    let mut read = FramedRead::with_capacity(
        std::io::Cursor::new(prebuf).chain(read),
        BytesCodec::new(),
        64 * 1024,
    );
    let stopped = CancellationToken::new();
    let upload = async {
        loop {
            let chunk = tokio::select! {
                biased;
                _ = stopped.cancelled() => break,
                result = read.next() => match result {
                    Some(data) => data?,
                    None => break,
                },
            };
            active();
            writer.send_bytes(chunk.freeze()).await?;
        }
        stopped.cancel();
        Ok::<_, hbb_common::anyhow::Error>(())
    };
    let download = async {
        loop {
            let chunk = tokio::select! {
                biased;
                _ = stopped.cancelled() => break,
                result = stream.next() => match result {
                    Some(data) => data?,
                    None => break,
                },
            };
            active();
            hbb_common::timeout(write_timeout_ms, write.write_all(&chunk))
                .await
                .context("Local TCP reader stalled")??;
        }
        stopped.cancel();
        Ok::<_, hbb_common::anyhow::Error>(())
    };
    tokio::try_join!(upload, download)?;
    Ok(())
}

pub(crate) type MuxWriter = AbortOnDropHandle<ResultType<()>>;

/// Detaches the write half of any transport (`Tcp`/Relay/KCP, `WebSocket`, `WebRTC`)
/// into a dedicated full-duplex writer task so outbound backpressure never stalls
/// inbound reads (`Data`, `WindowUpdate`, `TestDelay`, `Close`).
pub(crate) fn spawn_mux_writer(
    stream: &mut hbb_common::Stream,
    control: &mut Option<mpsc::UnboundedReceiver<Message>>,
    data: &mut Option<mpsc::Receiver<Message>>,
) -> Option<MuxWriter> {
    control.as_ref()?;
    data.as_ref()?;
    let (mut writer, mut raw_rx) = stream.detach_writer()?;
    let mut control = control.take()?;
    let mut data = data.take()?;
    // Bounds stalled writes across all transports; on WebRTC this uses WebRTCStream's
    // built-in timeout so timed-out writes pass send_permit to close_detached_with.
    writer.set_send_timeout(10_000);
    Some(AbortOnDropHandle::new(tokio::spawn(async move {
        let mut control_open = true;
        let mut data_open = true;
        let mut raw_open = true;
        while control_open || data_open {
            tokio::select! {
                maybe_raw = raw_rx.recv(), if raw_open => match maybe_raw {
                    Some(raw) => writer.send_raw(raw).await?,
                    None => raw_open = false,
                },
                maybe_ctrl = control.recv(), if control_open => match maybe_ctrl {
                    Some(frame) => writer.send(&frame).await?,
                    None => control_open = false,
                },
                maybe_data = data.recv(), if data_open => match maybe_data {
                    Some(frame) => {
                        for _ in 0..16 {
                            if let Ok(raw) = raw_rx.try_recv() {
                                writer.send_raw(raw).await?;
                            } else if let Ok(ctrl) = control.try_recv() {
                                writer.send(&ctrl).await?;
                            } else {
                                break;
                            }
                        }
                        writer.send(&frame).await?;
                    }
                    None => data_open = false,
                },
            }
        }
        while let Ok(raw) = raw_rx.try_recv() {
            writer.send_raw(raw).await?;
        }
        Ok(())
    })))
}

pub(crate) async fn poll_mux_writer(writer: &mut Option<MuxWriter>) -> ResultType<()> {
    match writer.as_mut() {
        Some(writer) => writer.await?,
        None => std::future::pending().await,
    }
}

/// Gives a detached mux writer a brief window to drain final queued frames
/// (such as `CloseReason`) after `control`/`data` senders are closed.
pub(crate) async fn flush_mux_writer(writer: &mut Option<MuxWriter>) {
    if let Some(handle) = writer.take() {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(200), handle).await;
    }
}

/// What a `data` frame of this length costs its channel's window.
pub fn charge(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX).max(MIN_FRAME_CHARGE)
}

/// Receiver-side accounting: the credit the peer still has, and what we have
/// drained to the local socket since the last `window_update`. Both are
/// bounded — a cumulative counter would wear out on a long transfer.
pub struct RecvWindow {
    remaining: u32,
    drained_since_update: u32,
}

impl RecvWindow {
    pub fn new(granted: u32) -> Self {
        Self {
            remaining: effective_window(granted),
            drained_since_update: 0,
        }
    }

    /// False means the peer overran the window: a protocol violation.
    pub fn accept(&mut self, len: usize) -> bool {
        match self.remaining.checked_sub(charge(len)) {
            Some(left) => {
                self.remaining = left;
                true
            }
            None => false,
        }
    }

    /// Widens the window without advertising: the grant travels in `opened`.
    pub fn grant(&mut self, n: u32) {
        self.remaining = self.remaining.saturating_add(n);
    }

    /// Returns the amount to advertise in a `window_update` once enough has
    /// been drained; the same amount is credited back.
    pub fn drained(&mut self, n: usize) -> Option<u32> {
        self.drained_since_update = self.drained_since_update.saturating_add(charge(n));
        if self.drained_since_update < UPDATE_THRESHOLD {
            return None;
        }
        let add = self.drained_since_update;
        self.drained_since_update = 0;
        self.remaining = self.remaining.saturating_add(add);
        Some(add)
    }
}

/// Sender-side credit. `take` parks until credit is available; the lock is
/// never held across an await.
pub struct SendCredit {
    credit: Mutex<u32>,
    notify: Notify,
}

impl SendCredit {
    pub fn new(initial: u32) -> Self {
        Self {
            credit: Mutex::new(initial.min(MAX_SEND_CREDIT)),
            notify: Notify::new(),
        }
    }

    /// `max` must be at least `MIN_FRAME_CHARGE` (`MAX_FRAME` is), and the
    /// caller pays `charge(bytes_read)` and refunds the rest — so this parks
    /// until a whole minimum charge is available rather than at zero.
    pub async fn take(&self, max: usize) -> usize {
        debug_assert!(max >= MIN_FRAME_CHARGE as usize);
        loop {
            {
                let mut credit = self.credit.lock().unwrap();
                if *credit >= MIN_FRAME_CHARGE {
                    let n = (*credit as usize).min(max);
                    *credit -= n as u32;
                    return n;
                }
            }
            self.notify.notified().await;
        }
    }

    pub fn add(&self, n: u32) {
        {
            let mut credit = self.credit.lock().unwrap();
            *credit = credit.saturating_add(n).min(MAX_SEND_CREDIT);
        }
        self.notify.notify_one();
    }

    /// The controller starts a channel with `INITIAL_WINDOW` of credit; when
    /// `opened` advertises the peer's real window this re-bases to it.
    pub fn raise_initial(&self, total: u32) {
        let extra = effective_window(total) - INITIAL_WINDOW;
        if extra > 0 {
            self.add(extra);
        }
    }
}

fn channel_msg(union: port_forward_channel::Union) -> Message {
    let mut ch = PortForwardChannel::new();
    ch.union = Some(union);
    let mut msg = Message::new();
    msg.set_port_forward_channel(ch);
    msg
}

pub fn open_msg(id: i32, host: &str, port: i32, window: u32) -> Message {
    channel_msg(port_forward_channel::Union::Open(PortForwardOpen {
        channel_id: id,
        host: host.to_owned(),
        port,
        window,
        ..Default::default()
    }))
}

pub fn opened_msg(id: i32, success: bool, message: &str, window: u32) -> Message {
    channel_msg(port_forward_channel::Union::Opened(PortForwardOpened {
        channel_id: id,
        success,
        message: message.to_owned(),
        window,
        ..Default::default()
    }))
}

pub fn data_msg(id: i32, data: Bytes) -> Message {
    channel_msg(port_forward_channel::Union::Data(PortForwardData {
        channel_id: id,
        data,
        ..Default::default()
    }))
}

pub fn close_msg(id: i32) -> Message {
    channel_msg(port_forward_channel::Union::Close(PortForwardClose {
        channel_id: id,
        ..Default::default()
    }))
}

pub fn window_update_msg(id: i32, add: u32) -> Message {
    channel_msg(port_forward_channel::Union::WindowUpdate(PortForwardWindowUpdate {
        channel_id: id,
        add,
        ..Default::default()
    }))
}

/// Queue open, data and close in order on both peers. Window updates use
/// a separate queue so a full data queue cannot block the opposite direction.
#[derive(Clone)]
pub struct FrameSink {
    data: mpsc::Sender<Message>,
    control: mpsc::UnboundedSender<Message>,
}

fn writer_gone() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "tunnel writer gone")
}

impl FrameSink {
    pub fn queues(capacity: usize) -> (Self, mpsc::Receiver<Message>, mpsc::UnboundedReceiver<Message>) {
        let (data, data_rx) = mpsc::channel(capacity);
        let (control, control_rx) = mpsc::unbounded_channel();
        (Self { data, control }, data_rx, control_rx)
    }

    pub async fn send_ordered(&self, msg: Message) -> ResultType<()> {
        self.data.send(msg).await.map_err(|_| writer_gone().into())
    }

    pub fn send_control(&self, msg: Message) -> ResultType<()> {
        self.control.send(msg).map_err(|_| writer_gone().into())
    }

    pub fn is_closed(&self) -> bool {
        self.data.is_closed()
    }
}

pub enum Inbound {
    Data(Bytes),
    Close,
    /// The demultiplexer found the peer over its window; the channel task
    /// closes and tells the peer, so the frame still leaves in order.
    Violation,
}

#[derive(Debug, PartialEq)]
enum RelayEnd {
    LocalEof,
    PeerClosed,
    Violation,
    TunnelGone,
}

/// Local socket -> tunnel, under the peer's credit. `prebuf` is simply the
/// head of the byte stream.
async fn relay_socket_to_tunnel<R: AsyncRead + Unpin>(
    id: i32,
    reader: R,
    prebuf: Vec<u8>,
    credit: Arc<SendCredit>,
    sink: &FrameSink,
) -> RelayEnd {
    let mut reader = std::io::Cursor::new(prebuf).chain(reader);
    // One scratch buffer per channel and an exact-size copy per frame: a frame
    // that owned its read allocation would pin up to MAX_FRAME until sent,
    // whatever its length, and interactive traffic is mostly tiny frames.
    let mut scratch = vec![0u8; MAX_FRAME];
    loop {
        let allow = credit.take(MAX_FRAME).await;
        let got = reader.read(&mut scratch[..allow]).await.unwrap_or(0);
        let spent = if got == 0 { 0 } else { charge(got) };
        if (spent as usize) < allow {
            credit.add(allow as u32 - spent);
        }
        if got == 0 {
            return RelayEnd::LocalEof;
        }
        let frame = data_msg(id, Bytes::copy_from_slice(&scratch[..got]));
        if sink.send_ordered(frame).await.is_err() {
            return RelayEnd::TunnelGone;
        }
    }
}

/// Tunnel -> local socket. `initial` is written before anything from the
/// queue (the controlled side's bytes buffered while connecting).
async fn relay_tunnel_to_socket<W: AsyncWrite + Unpin>(
    id: i32,
    mut writer: W,
    initial: Vec<Bytes>,
    mut inbound: mpsc::UnboundedReceiver<Inbound>,
    window: Arc<Mutex<RecvWindow>>,
    sink: &FrameSink,
) -> RelayEnd {
    let mut pending = initial.into_iter();
    loop {
        let chunk = match pending.next() {
            Some(c) => c,
            None => match inbound.recv().await {
                Some(Inbound::Data(c)) => c,
                Some(Inbound::Close) => return RelayEnd::PeerClosed,
                Some(Inbound::Violation) => return RelayEnd::Violation,
                None => return RelayEnd::TunnelGone,
            },
        };
        if writer.write_all(&chunk).await.is_err() {
            return RelayEnd::LocalEof;
        }
        let update = window.lock().unwrap().drained(chunk.len());
        if let Some(add) = update {
            if sink.send_control(window_update_msg(id, add)).is_err() {
                return RelayEnd::TunnelGone;
            }
        }
    }
}

/// A removed channel still owns its socket until the ordered tail is drained.
/// Count it against the tunnel limit until the worker actually exits.
pub(crate) struct ChannelLease {
    _slot: OwnedSemaphorePermit,
    removed: oneshot::Receiver<()>,
}

impl ChannelLease {
    pub(crate) fn reserve(slots: &Arc<Semaphore>) -> Option<(oneshot::Sender<()>, Self)> {
        let slot = slots.clone().try_acquire_owned().ok()?;
        let (keep, removed) = oneshot::channel();
        Some((
            keep,
            Self {
                _slot: slot,
                removed,
            },
        ))
    }
}

const CHANNEL_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// Cancellation covers connection setup, both socket halves and the ordered
/// close. A full data queue must not hold a closed tunnel or socket alive.
pub(crate) async fn while_tunnel_open(
    mut teardown: watch::Receiver<bool>,
    mut lease: ChannelLease,
    channel: impl std::future::Future<Output = ()>,
) {
    tokio::select! {
        biased;
        _ = async { teardown.wait_for(|down| *down).await.is_ok() } => {}
        _ = channel => {}
        _ = async {
            // Removal is independent of the ordered inbound queue. In
            // particular it reaches a worker parked on a local write.
            let _ = (&mut lease.removed).await;
            tokio::time::sleep(CHANNEL_DRAIN).await;
        } => {}
    }
}

/// Poll both directions independently in the owning channel task. Dropping
/// that task now also drops pending reads, writes and queue reservations.
pub(crate) async fn run_channel<R, W>(
    id: i32,
    reader: R,
    writer: W,
    prebuf: Vec<u8>,
    initial_out: Vec<Bytes>,
    credit: Arc<SendCredit>,
    window: Arc<Mutex<RecvWindow>>,
    inbound: mpsc::UnboundedReceiver<Inbound>,
    sink: FrameSink,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let reason = tokio::select! {
        r = relay_socket_to_tunnel(id, reader, prebuf, credit, &sink) => r,
        r = relay_tunnel_to_socket(id, writer, initial_out, inbound, window, &sink) => r,
    };
    if matches!(reason, RelayEnd::LocalEof | RelayEnd::Violation) {
        if let Err(e) = sink.send_ordered(close_msg(id)).await {
            log::trace!("port forward channel {} close not sent: {}", id, e);
        }
    }
    log::trace!("port forward channel {} ended: {:?}", id, reason);
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use tunnel::{Claim, Tunnel, TunnelHandle};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod tunnel {
    use super::*;
    use crate::client::Interface;
    use hbb_common::{
        config::READ_TIMEOUT,
        protobuf::Message as _,
        tokio::{net::TcpStream, time::Instant},
        Stream,
    };
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicI32, Ordering},
        time::Duration,
    };

    /// A refused reason is shown once, then not again until it has been quiet
    /// for this long: a page load's dozen refusals make one dialog, and a
    /// target that breaks again hours later is reported again.
    const REPORT_AGAIN_AFTER: Duration = Duration::from_secs(10);
    /// Distinct reasons remembered at once, so the dialog count stays bounded
    /// however the peer varies the text it sends.
    const MAX_REPORTED_OPEN_ERRORS: usize = 8;

    // Internal state only; `Claim` is the API listeners see.
    enum TunnelState {
        Unset,
        Muxed(Arc<TunnelHandle>),
        Legacy,
        Failed,
    }

    pub enum Claim {
        Claimed,
        Muxed(Arc<TunnelHandle>),
        Legacy,
    }

    /// One per listener. The accept loop owns it and reads it between
    /// accepts; the tunnel loop resets it when it ends, so the next accept
    /// establishes again.
    pub struct Tunnel {
        state: watch::Sender<TunnelState>,
        /// Receivers live until each loop and its local channels have exited.
        lifetime: watch::Sender<()>,
        peer_closed: watch::Sender<bool>,
    }

    impl Tunnel {
        pub fn new() -> Self {
            let (state, _) = watch::channel(TunnelState::Unset);
            let (lifetime, _) = watch::channel(());
            Self { state, lifetime, peer_closed: watch::channel(false).0 }
        }

        pub(crate) fn peer_closed(&self) -> watch::Receiver<bool> {
            self.peer_closed.subscribe()
        }

        /// Call after stopping the listener and all pending opens.
        pub(crate) async fn shutdown(&self) {
            self.lifetime.send_replace(());
            self.lifetime.closed().await;
        }

        pub fn claim(&self) -> Claim {
            match &*self.state.borrow() {
                TunnelState::Unset | TunnelState::Failed => Claim::Claimed,
                TunnelState::Muxed(h) => Claim::Muxed(h.clone()),
                TunnelState::Legacy => Claim::Legacy,
            }
        }

        #[cfg(test)]
        pub fn set_muxed(&self, stream: Stream, kcp: Option<crate::kcp_stream::KcpStream>, interface: impl Interface) -> Arc<TunnelHandle> {
            self.set_muxed_with_guard(stream, kcp, interface, ())
        }

        pub fn set_muxed_with_guard<G: Send + 'static>(
            &self,
            mut stream: Stream,
            kcp: Option<crate::kcp_stream::KcpStream>,
            interface: impl Interface,
            guard: G,
        ) -> Arc<TunnelHandle> {
            cap_packet_size(&mut stream);
            let (sink, data_rx, control_rx) = FrameSink::queues(DATA_QUEUE_FRAMES);
            let handle = Arc::new(TunnelHandle {
                sink,
                channels: Mutex::new(HashMap::new()),
                slots: Arc::new(Semaphore::new(MAX_CHANNELS)),
                next_id: AtomicI32::new(1),
                reported: Default::default(),
                teardown: watch::channel(false).0,
            });
            let state = self.state.clone();
            // Publish before spawning: if the loop exits first and resets the
            // state, a later publish here would pin it at Muxed with a dead
            // handle and the listener could never re-establish.
            self.state.send_replace(TunnelState::Muxed(handle.clone()));
            tokio::spawn(tunnel_loop(
                stream,
                kcp,
                handle.clone(),
                data_rx,
                control_rx,
                interface,
                state,
                self.lifetime.subscribe(),
                self.peer_closed.clone(),
                guard,
            ));
            handle
        }

        pub fn set_legacy(&self) {
            self.state.send_replace(TunnelState::Legacy);
        }

        pub fn set_failed(&self) {
            self.state.send_replace(TunnelState::Failed);
        }
    }

    impl TunnelHandle {
        pub fn is_closed(&self) -> bool {
            self.sink.is_closed() || *self.teardown.borrow()
        }
    }

    struct ChannelEntry {
        _keep: oneshot::Sender<()>,
        inbound: mpsc::UnboundedSender<Inbound>,
        credit: Arc<SendCredit>,
        window: Arc<Mutex<RecvWindow>>,
        opened: bool,
    }

    pub struct TunnelHandle {
        sink: FrameSink,
        channels: Mutex<HashMap<i32, ChannelEntry>>,
        slots: Arc<Semaphore>,
        next_id: AtomicI32,
        reported: Mutex<HashMap<String, Instant>>,
        /// Raised once, by `close_all`, for the channels its `clear` cannot
        /// reach: one parked on its local socket is not on the inbound queue.
        teardown: watch::Sender<bool>,
    }

    impl TunnelHandle {
        /// `open` leaves from inside the channel's own task, down the ordered
        /// data queue, ahead of the channel's first `data`. On the control
        /// queue it could be overtaken by that `data` whenever the tunnel loop
        /// resumes with both queues non-empty.
        pub fn open(
            self: &Arc<Self>,
            host: &str,
            port: i32,
            socket: TcpStream,
            prebuf: Vec<u8>,
        ) -> ResultType<()> {
            if self.is_closed() {
                hbb_common::bail!("port forward tunnel is gone");
            }
            let Some((keep, lease)) = ChannelLease::reserve(&self.slots) else {
                hbb_common::bail!("too many port forward channels");
            };
            let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
            let credit = Arc::new(SendCredit::new(INITIAL_WINDOW));
            let window = Arc::new(Mutex::new(RecvWindow::new(CHANNEL_WINDOW)));
            let id = {
                let mut channels = self.channels.lock().unwrap();
                if self.is_closed() {
                    hbb_common::bail!("port forward tunnel is gone");
                }
                // Once the counter has come all the way round it can land on
                // a channel still up; fewer than MAX_CHANNELS are, so a free
                // id is a few steps away.
                let mut id = self.next_id.fetch_add(1, Ordering::Relaxed);
                while channels.contains_key(&id) {
                    id = self.next_id.fetch_add(1, Ordering::Relaxed);
                }
                channels.insert(
                    id,
                    ChannelEntry {
                        _keep: keep,
                        inbound: inbound_tx,
                        credit: credit.clone(),
                        window: window.clone(),
                        opened: false,
                    },
                );
                id
            };
            let open = open_msg(id, host, port, CHANNEL_WINDOW);
            let (reader, writer) = socket.into_split();
            let sink = self.sink.clone();
            let teardown = self.teardown.subscribe();
            let handle = self.clone();
            tokio::spawn(async move {
                while_tunnel_open(teardown, lease, async move {
                    if sink.send_ordered(open).await.is_ok() {
                        run_channel(
                            id,
                            reader,
                            writer,
                            prebuf,
                            Vec::new(),
                            credit,
                            window,
                            inbound_rx,
                            sink,
                        )
                        .await;
                    }
                })
                .await;
                handle.channels.lock().unwrap().remove(&id);
            });
            Ok(())
        }

        pub(super) fn on_frame(&self, ch: PortForwardChannel) -> Option<String> {
            match ch.union {
                Some(port_forward_channel::Union::Opened(o)) => {
                    let refused = {
                        let mut channels = self.channels.lock().unwrap();
                        if o.success {
                            // A repeated `opened` must not raise the credit again.
                            if let Some(e) = channels.get_mut(&o.channel_id) {
                                if !e.opened {
                                    e.opened = true;
                                    e.credit.raise_initial(o.window);
                                }
                            }
                            None
                        } else if let Some(e) = channels.remove(&o.channel_id) {
                            log::debug!("port forward channel {} refused: {}", o.channel_id, o.message);
                            e.inbound.send(Inbound::Close).ok();
                            Some(o.message)
                        } else {
                            None
                        }
                    };
                    refused.and_then(|message| self.first_report(message))
                }
                Some(port_forward_channel::Union::Data(d)) => {
                    let mut channels = self.channels.lock().unwrap();
                    let Some(e) = channels.get(&d.channel_id) else {
                        log::debug!("port forward data for unknown channel {}", d.channel_id);
                        return None;
                    };
                    let accepted = e.window.lock().unwrap().accept(d.data.len());
                    let delivered = accepted && e.inbound.send(Inbound::Data(d.data)).is_ok();
                    if delivered {
                        return None;
                    }
                    // Dropped here and now, so the peer cannot queue anything more
                    // for this id while the task is still on its way out.
                    if let Some(e) = channels.remove(&d.channel_id) {
                        if !accepted {
                            log::warn!("port forward channel {} overran its window", d.channel_id);
                            e.inbound.send(Inbound::Violation).ok();
                        }
                    }
                    None
                }
                Some(port_forward_channel::Union::Close(c)) => {
                    if let Some(e) = self.channels.lock().unwrap().remove(&c.channel_id) {
                        e.inbound.send(Inbound::Close).ok();
                    }
                    None
                }
                Some(port_forward_channel::Union::WindowUpdate(u)) => {
                    if let Some(e) = self.channels.lock().unwrap().get(&u.channel_id) {
                        e.credit.add(u.add);
                    }
                    None
                }
                Some(port_forward_channel::Union::Open(o)) => {
                    log::debug!("ignoring open for channel {} on the controller", o.channel_id);
                    None
                }
                _ => None,
            }
        }

        /// The peer's reason for refusing a channel, unless it was reported
        /// within `REPORT_AGAIN_AFTER`. One page load can have a dozen
        /// connections refused for the same reason, and the user needs one
        /// dialog, not a dozen; a burst that keeps going keeps it quiet.
        fn first_report(&self, message: String) -> Option<String> {
            self.first_report_at(message, Instant::now())
        }

        fn first_report_at(&self, message: String, now: Instant) -> Option<String> {
            if message.is_empty() {
                return None;
            }
            let mut reported = self.reported.lock().unwrap();
            reported.retain(|_, last| now.duration_since(*last) < REPORT_AGAIN_AFTER);
            if let Some(last) = reported.get_mut(&message) {
                *last = now;
                return None;
            }
            if reported.len() >= MAX_REPORTED_OPEN_ERRORS {
                return None;
            }
            reported.insert(message.clone(), now);
            Some(message)
        }

        fn close_all(&self) {
            // Not `send`: with no channel live it stores nothing, and one
            // opened as the tunnel closes would never see it.
            self.teardown.send_replace(true);
            self.channels.lock().unwrap().clear();
        }

        pub fn live_channels(&self) -> usize {
            self.channels.lock().unwrap().len()
        }
    }

    /// The only task that touches the stream. The three arms keep tokio's
    /// default random fairness: a `biased` control -> read -> data order would
    /// starve outbound data whenever inbound is saturated (a LAN-speed
    /// download keeps the read arm ready on every poll), and the reverse would
    /// starve the reads that carry the peer's window updates and pings.
    /// Random order is safe only because nothing order-sensitive is split
    /// across the queues: `open`, `data` and `close` share the data queue and
    /// the control queue carries `window_update` alone.
    async fn tunnel_loop<G: Send + 'static>(
        mut stream: Stream,
        // Drives a KCP stream's UDP I/O; dropping it kills the stream.
        kcp: Option<crate::kcp_stream::KcpStream>,
        handle: Arc<TunnelHandle>,
        data_rx: mpsc::Receiver<Message>,
        control_rx: mpsc::UnboundedReceiver<Message>,
        interface: impl Interface,
        state: watch::Sender<TunnelState>,
        mut lifetime: watch::Receiver<()>,
        peer_closed: watch::Sender<bool>,
        guard: G,
    ) {
        let _guard = guard;
        let read_timeout = Duration::from_millis(READ_TIMEOUT);
        let mut last_recv = Instant::now();
        let mut webrtc_suspect: Option<Instant> = None;
        let mut watchdog = tokio::time::interval_at(
            Instant::now() + Duration::from_secs(1),
            Duration::from_secs(1),
        );
        watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut data_rx = Some(data_rx);
        let mut control_rx = Some(control_rx);
        let mut writer = super::spawn_mux_writer(&mut stream, &mut control_rx, &mut data_rx);
        let err = loop {
            tokio::select! {
                result = super::poll_mux_writer(&mut writer) => {
                    writer.take(); // Already joined. Do not poll this handle again.
                    break result.err().map_or_else(|| "tunnel writer stopped".to_owned(), |err| err.to_string());
                }
                Some(msg) = async {
                    match control_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match tokio::time::timeout(Duration::from_secs(10), stream.send(&msg)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => break format!("send failed: {}", e),
                        Err(_) => break "send timed out".to_owned(),
                    }
                }
                res = stream.next() => match res {
                    Some(Ok(bytes)) => {
                        last_recv = Instant::now();
                        webrtc_suspect = None;
                        let Ok(msg) = Message::parse_from_bytes(&bytes) else { continue };
                        match msg.union {
                            Some(message::Union::PortForwardChannel(ch)) => {
                                if let Some(err) = handle.on_frame(ch) {
                                    interface.on_error(&err);
                                }
                            }
                            Some(message::Union::TestDelay(t)) => {
                                if writer.is_some() {
                                    interface.on_test_delay(&t);
                                    if !t.from_client {
                                        let mut reply = Message::new();
                                        reply.set_test_delay(t);
                                        if let Err(error) = handle.sink.send_control(reply) {
                                            break error.to_string();
                                        }
                                    }
                                } else {
                                    interface.handle_test_delay(t, &mut stream).await;
                                }
                            }
                            Some(message::Union::Misc(misc)) => {
                                if let Some(misc::Union::CloseReason(r)) = misc.union {
                                    peer_closed.send_replace(true);
                                    break format!("closed by peer: {}", r);
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Err(e)) => break format!("read failed: {}", e),
                    None => break "reset by the peer".to_owned(),
                },
                _ = watchdog.tick() => {
                    if stream.webrtc_disconnected() {
                        let since = *webrtc_suspect.get_or_insert_with(Instant::now);
                        if since.elapsed() >= Duration::from_secs(3) {
                            break "webrtc disconnected".to_owned();
                        }
                    } else {
                        webrtc_suspect = None;
                    }
                    if kcp
                        .as_ref()
                        .and_then(|k| k.peer_silent_for())
                        .is_some_and(|silent| silent >= Duration::from_secs(8))
                    {
                        break "kcp peer silent".to_owned();
                    }
                    if last_recv.elapsed() >= read_timeout {
                        break "timeout or reset by the peer".to_owned();
                    }
                }
                Some(msg) = async {
                    match data_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let mut send_err: Option<String> = None;
                    for _ in 0..16 {
                        let Some(ctrl) = control_rx.as_mut().and_then(|rx| rx.try_recv().ok()) else {
                            break;
                        };
                        match tokio::time::timeout(Duration::from_secs(10), stream.send(&ctrl)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => {
                                send_err = Some(format!("send failed: {}", e));
                                break;
                            }
                            Err(_) => {
                                send_err = Some("send timed out".to_owned());
                                break;
                            }
                        }
                    }
                    if let Some(e) = send_err {
                        break e;
                    }
                    match tokio::time::timeout(Duration::from_secs(10), stream.send(&msg)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => break format!("send failed: {}", e),
                        Err(_) => break "send timed out".to_owned(),
                    }
                }
                _ = lifetime.changed() => {
                    if kcp.is_some() {
                        crate::kcp_stream::KcpStream::send_close_reason(&mut stream).await;
                    }
                    break "window closed".to_owned();
                }
            }
        };
        handle.close_all();
        if let Some(writer) = writer {
            writer.abort();
            let _ = writer.await;
        }
        stream.close_webrtc();
        drop(stream);
        drop(kcp);
        drop(_guard);
        log::info!("port forward tunnel ended: {}", err);
        state.send_if_modified(|active| {
            if matches!(active, TunnelState::Muxed(current) if Arc::ptr_eq(current, &handle)) {
                *active = TunnelState::Unset;
                true
            } else {
                false
            }
        });
        // A channel removed from the table can still be draining its socket.
        // Its lease returns only after that I/O future has been dropped.
        let _ = handle.slots.acquire_many(MAX_CHANNELS as u32).await;
        drop(lifetime);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn tcp_tunnel_writes_do_not_block_reads_in_either_direction() {
        use hbb_common::{
            protobuf::Message as _,
            sodiumoxide::crypto::secretbox::Key,
            tcp::{FramedStream, KxTranscript},
            Stream,
        };
        use std::time::Duration;

        async fn exchange(stream: &mut Stream, local: u8, remote: u8) -> ResultType<()> {
            const FRAMES: usize = 24;
            let (control_tx, control_rx) = mpsc::unbounded_channel();
            let (data_tx, data_rx) = mpsc::channel(4);
            let mut writer = spawn_mux_writer(stream, &mut Some(control_rx), &mut Some(data_rx));
            assert!(writer.is_some());
            let send = async move {
                for index in 0..FRAMES {
                    let bytes = Bytes::from(vec![local.wrapping_add(index as u8); MAX_FRAME]);
                    data_tx.send(data_msg(1, bytes)).await?;
                    if index == 4 {
                        let mut probe = Message::new();
                        probe.set_test_delay(TestDelay {
                            last_delay: u32::from(local),
                            ..Default::default()
                        });
                        control_tx.send(probe)?;
                    }
                }
                drop(control_tx);
                Ok::<_, hbb_common::anyhow::Error>(())
            };
            let receive = async {
                let mut index = 0;
                let mut saw_probe = false;
                while index < FRAMES || !saw_probe {
                    let raw = stream
                        .next()
                        .await
                        .ok_or_else(|| hbb_common::anyhow::anyhow!("unexpected eof"))??;
                    let msg = Message::parse_from_bytes(&raw)?;
                    match msg.union {
                        Some(message::Union::TestDelay(t)) => {
                            assert_eq!(t.last_delay, u32::from(remote));
                            saw_probe = true;
                        }
                        Some(message::Union::PortForwardChannel(ch)) => {
                            let Some(port_forward_channel::Union::Data(d)) = ch.union else {
                                panic!("unexpected channel frame");
                            };
                            assert_eq!(d.data.len(), MAX_FRAME);
                            assert_eq!(d.data[0], remote.wrapping_add(index as u8));
                            index += 1;
                        }
                        other => panic!("unexpected msg: {other:?}"),
                    }
                }
                Ok(())
            };
            tokio::try_join!(poll_mux_writer(&mut writer), send, receive)?;
            Ok(())
        }

        rt().block_on(async {
            // 16 KiB duplex buffer is far smaller than a single 56 KiB frame, so
            // simultaneous bidirectional sends would deadlock without split read/write.
            let (a, b) = tokio::io::duplex(16 * 1024);
            let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
            let mut left = Stream::Tcp(FramedStream::from(a, addr));
            let mut right = Stream::Tcp(FramedStream::from(b, addr));
            let key = Key([0x5au8; 32]);
            let t = KxTranscript {
                initiator_pk: &[3u8; 32],
                responder_pk: &[4u8; 32],
                advertised: 1,
                picked: 1,
            };
            left.set_negotiated_key(key.clone(), true, &t).unwrap();
            right.set_negotiated_key(key, false, &t).unwrap();
            tokio::time::timeout(
                Duration::from_secs(10),
                async { tokio::try_join!(exchange(&mut left, 1, 129), exchange(&mut right, 129, 1)) },
            )
            .await
            .expect("full-duplex TCP mux must not deadlock")
            .unwrap();
        });
    }

    #[test]
    fn webrtc_tunnel_writes_do_not_block_reads_in_either_direction() {
        use hbb_common::{anyhow::Context, env_logger, protobuf::Message as _, webrtc::WebRTCStream, Stream};
        use std::time::Duration;

        let _ = env_logger::Builder::from_default_env().is_test(true).try_init();

        async fn exchange(stream: &mut Stream, local: u8, remote: u8) -> ResultType<()> {
            const FRAMES: usize = 24;
            let (control_tx, control_rx) = mpsc::unbounded_channel();
            let (data_tx, data_rx) = mpsc::channel(4);
            let mut writer = spawn_mux_writer(stream, &mut Some(control_rx), &mut Some(data_rx));
            let send = async move {
                for index in 0..FRAMES {
                    let bytes = Bytes::from(vec![local.wrapping_add(index as u8); MAX_FRAME]);
                    data_tx.send(data_msg(1, bytes)).await?;
                    if index == 4 {
                        let mut probe = Message::new();
                        probe.set_test_delay(TestDelay {
                            last_delay: u32::from(local),
                            ..Default::default()
                        });
                        control_tx.send(probe)?;
                    }
                }
                drop(control_tx);
                Ok::<_, hbb_common::anyhow::Error>(())
            };
            let receive = async {
                let mut index = 0;
                let mut saw_probe = false;
                for _ in 0..=FRAMES {
                    let bytes = stream.next().await.with_context(|| {
                        format!("WebRTC ended before receiving frame {index} from {remote}")
                    })??;
                    let message = Message::parse_from_bytes(&bytes)?;
                    if message.has_test_delay() {
                        assert!(!saw_probe);
                        assert_eq!(message.test_delay().last_delay, u32::from(remote));
                        saw_probe = true;
                    } else {
                        let expected = Bytes::from(vec![remote.wrapping_add(index as u8); MAX_FRAME]);
                        assert_eq!(message, data_msg(1, expected));
                        index += 1;
                    }
                }
                assert!(saw_probe);
                assert_eq!(index, FRAMES);
                Ok(())
            };
            tokio::try_join!(poll_mux_writer(&mut writer), send, receive)?;
            Ok(())
        }

        async fn forward_candidates(
            mut candidates: mpsc::UnboundedReceiver<String>,
            peer: WebRTCStream,
        ) -> ResultType<()> {
            while let Some(candidate) = candidates.recv().await {
                peer.add_remote_ice_candidate(&candidate).await?;
            }
            Ok(())
        }

        rt().block_on(async {
            tokio::time::timeout(Duration::from_secs(20), async {
                let mut offerer = WebRTCStream::new("", false, 10_000).await?;
                let mut answerer = WebRTCStream::new(offerer.local_endpoint(), false, 10_000).await?;
                let mut left = Stream::WebRTC(offerer.clone());
                let mut right = Stream::WebRTC(answerer.clone());
                offerer.set_remote_endpoint(answerer.local_endpoint()).await?;
                let offer_candidates = offerer.take_local_ice_rx().context("Offer ICE channel missing")?;
                let answer_candidates = answerer.take_local_ice_rx().context("Answer ICE channel missing")?;

                // Exercise the normal trickle path so the local pair can connect with host candidates.
                let to_answerer = forward_candidates(offer_candidates, answerer.clone());
                let to_offerer = forward_candidates(answer_candidates, offerer.clone());
                let result = tokio::select! {
                    Err(error) = to_answerer => Err(error),
                    Err(error) = to_offerer => Err(error),
                    result = async {
                        tokio::try_join!(offerer.wait_connected(10_000), answerer.wait_connected(10_000))?;
                        tokio::try_join!(exchange(&mut left, 1, 129), exchange(&mut right, 129, 1))?;
                        Ok(())
                    } => result,
                };
                left.close_webrtc();
                right.close_webrtc();
                result
            }).await.expect("WebRTC tunnel did not drain both directions").unwrap();
        });
    }

    #[test]
    fn tiny_frames_are_charged_at_the_minimum() {
        let mut w = RecvWindow::new(INITIAL_WINDOW);
        for _ in 0..(INITIAL_WINDOW / MIN_FRAME_CHARGE) {
            assert!(w.accept(1));
        }
        // A 64 KiB window holds 1024 one-byte frames, not 65536 of them.
        assert!(!w.accept(1));
    }

    #[test]
    fn accounting_survives_a_transfer_far_larger_than_the_window() {
        // Cumulative counters used to overflow around 4 GiB on one channel and
        // read as a protocol violation mid-transfer.
        let mut w = RecvWindow::new(CHANNEL_WINDOW);
        let mut moved: u64 = 0;
        while moved < 8 * 1024 * 1024 * 1024 {
            assert!(w.accept(MAX_FRAME));
            w.drained(MAX_FRAME);
            moved += MAX_FRAME as u64;
        }
    }

    #[test]
    fn send_credit_blocks_at_zero_and_resumes_on_add() {
        rt().block_on(async {
            let credit = std::sync::Arc::new(SendCredit::new(MIN_FRAME_CHARGE + 4));
            assert_eq!(
                credit.take(MAX_FRAME).await,
                (MIN_FRAME_CHARGE + 4) as usize
            );
            let c = credit.clone();
            let waiter = tokio::spawn(async move { c.take(MAX_FRAME).await });
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert!(!waiter.is_finished());
            // Below one minimum charge the taker stays parked: whatever it
            // reads next has to be payable.
            credit.add(MIN_FRAME_CHARGE - 1);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert!(!waiter.is_finished());
            credit.add(1);
            assert_eq!(waiter.await.unwrap(), MIN_FRAME_CHARGE as usize);
        });
    }

    #[test]
    fn send_credit_is_capped_whatever_the_peer_advertises() {
        rt().block_on(async {
            let credit = SendCredit::new(u32::MAX);
            assert_eq!(credit.take(usize::MAX).await, MAX_SEND_CREDIT as usize);
            // A flood of window updates cannot lift it past the cap either.
            for _ in 0..10 {
                credit.add(u32::MAX);
            }
            assert_eq!(credit.take(usize::MAX).await, MAX_SEND_CREDIT as usize);
        });
    }

    #[test]
    fn recv_window_updates_within_legacy_256k_credit_cap() {
        let mut recv = RecvWindow::new(CHANNEL_WINDOW);
        let mut peer_credit: u32 = 256 * 1024;
        let mut total_sent = 0usize;
        let frame = MAX_FRAME;
        while total_sent < 1024 * 1024 {
            let cost = charge(frame);
            assert!(peer_credit >= cost, "stalled at {total_sent} bytes with {peer_credit} credit");
            peer_credit -= cost;
            assert!(recv.accept(frame));
            if let Some(add) = recv.drained(frame) {
                peer_credit = peer_credit.saturating_add(add).min(256 * 1024);
            }
            total_sent += frame;
        }
    }

    #[test]
    fn raise_initial_rebases_credit_from_initial_window() {
        rt().block_on(async {
            let credit = SendCredit::new(INITIAL_WINDOW);
            assert_eq!(credit.take(1000).await, 1000);
            credit.raise_initial(CHANNEL_WINDOW);
            // Credit is now CHANNEL_WINDOW - 1000, not CHANNEL_WINDOW - 1000 + INITIAL_WINDOW.
            assert_eq!(
                credit.take(usize::MAX).await,
                (CHANNEL_WINDOW - 1000) as usize
            );
            credit.raise_initial(0);
            // A zero or sub-INITIAL_WINDOW advertisement adds nothing.
            let c = std::sync::Arc::new(credit);
            let c2 = c.clone();
            let waiter = tokio::spawn(async move { c2.take(MAX_FRAME).await });
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert!(!waiter.is_finished());
            c.add(MIN_FRAME_CHARGE);
            assert_eq!(waiter.await.unwrap(), MIN_FRAME_CHARGE as usize);
        });
    }

    use base::message_proto::{message, port_forward_channel};
    use hbb_common::tokio::{self, io::AsyncReadExt, io::AsyncWriteExt, sync::mpsc};
    use std::sync::{Arc, Mutex};

    struct Harness {
        data_rx: mpsc::Receiver<Message>,
        _control_rx: mpsc::UnboundedReceiver<Message>,
        _inbound_tx: mpsc::UnboundedSender<Inbound>,
        keep: oneshot::Sender<()>,
        credit: Arc<SendCredit>,
        local: tokio::io::DuplexStream,
        _teardown: watch::Sender<bool>,
        task: tokio::task::JoinHandle<()>,
    }

    /// A channel whose "local socket" is one end of a duplex pipe and whose
    /// "tunnel" is a pair of queues the test reads directly.
    fn harness(id: i32, prebuf: Vec<u8>, initial_out: Vec<Bytes>) -> Harness {
        harness_on(
            id,
            prebuf,
            initial_out,
            watch::channel(false).0,
            DATA_QUEUE_FRAMES,
            1 << 20,
        )
    }

    fn harness_on(
        id: i32,
        prebuf: Vec<u8>,
        initial_out: Vec<Bytes>,
        teardown: watch::Sender<bool>,
        queue_size: usize,
        socket_capacity: usize,
    ) -> Harness {
        let (sink, data_rx, control_rx) = FrameSink::queues(queue_size);
        let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
        let (local, remote) = tokio::io::duplex(socket_capacity);
        let (r, w) = tokio::io::split(remote);
        let credit = Arc::new(SendCredit::new(INITIAL_WINDOW));
        let window = Arc::new(Mutex::new(RecvWindow::new(CHANNEL_WINDOW)));
        let teardown_rx = teardown.subscribe();
        let (keep, lease) = ChannelLease::reserve(&Arc::new(Semaphore::new(1))).unwrap();
        let task = tokio::spawn(while_tunnel_open(
            teardown_rx,
            lease,
            run_channel(
                id,
                r,
                w,
                prebuf,
                initial_out,
                credit.clone(),
                window,
                inbound_rx,
                sink,
            ),
        ));
        Harness {
            data_rx,
            _control_rx: control_rx,
            _inbound_tx: inbound_tx,
            keep,
            credit,
            local,
            _teardown: teardown,
            task,
        }
    }

    // `PortForwardData.data` is generated as `bytes::Bytes` (hbb_common builds
    // rust-protobuf with the bytes feature), so it converts with `to_vec()`, not
    // `clone()`, and needs no wrapping when it becomes an `Inbound::Data`.
    fn frame_kind(m: &Message) -> (&'static str, i32, Vec<u8>) {
        match &m.union {
            Some(message::Union::PortForwardChannel(ch)) => match &ch.union {
                Some(port_forward_channel::Union::Data(d)) => ("data", d.channel_id, d.data.to_vec()),
                Some(port_forward_channel::Union::Close(c)) => ("close", c.channel_id, vec![]),
                Some(port_forward_channel::Union::WindowUpdate(u)) => {
                    ("window_update", u.channel_id, u.add.to_le_bytes().to_vec())
                }
                Some(port_forward_channel::Union::Open(o)) => ("open", o.channel_id, vec![]),
                Some(port_forward_channel::Union::Opened(o)) => ("opened", o.channel_id, vec![]),
                None => ("none", 0, vec![]),
                // `port_forward_channel::Union` is `#[non_exhaustive]` in the
                // generated protobuf code, so it needs a catch-all here even
                // though every current variant is already matched above.
                _ => ("other", 0, vec![]),
            },
            _ => ("other", 0, vec![]),
        }
    }

    #[test]
    fn send_side_stops_at_credit_and_resumes_on_add() {
        rt().block_on(async {
            let mut h = harness(3, vec![], vec![]);
            let payload = vec![1u8; INITIAL_WINDOW as usize + 5];
            h.local.write_all(&payload).await.unwrap();
            let mut got = 0usize;
            while got < INITIAL_WINDOW as usize {
                got += frame_kind(&h.data_rx.recv().await.unwrap()).2.len();
            }
            assert_eq!(got, INITIAL_WINDOW as usize);
            assert!(tokio::time::timeout(
                std::time::Duration::from_millis(50),
                h.data_rx.recv()
            )
            .await
            .is_err());
            // One minimum charge is enough to send the 5-byte tail.
            h.credit.add(MIN_FRAME_CHARGE);
            assert_eq!(frame_kind(&h.data_rx.recv().await.unwrap()).2.len(), 5);
        });
    }

    #[test]
    fn teardown_releases_a_full_queue_during_data_and_close() {
        rt().block_on(async {
            for len in [1, MAX_FRAME + 1] {
                let h = harness_on(
                    9,
                    vec![1; len],
                    Vec::new(),
                    watch::channel(false).0,
                    1,
                    1 << 20,
                );
                drop(h.local);
                tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    while h.data_rx.is_empty() {
                        tokio::task::yield_now().await;
                    }
                    assert!(!h.task.is_finished());
                    h._teardown.send_replace(true);
                    h.task.await.unwrap();
                    assert!(h.data_rx.is_closed());
                })
                .await
                .expect("teardown must not depend on draining the writer");
            }
        });
    }

    #[test]
    fn channel_close_bounds_a_stalled_tail_and_preserves_other_channels() {
        rt().block_on(async {
            let teardown = watch::channel(false).0;
            let stalled = harness_on(7, vec![], vec![], teardown.clone(), 1, 32);
            let mut draining = harness_on(8, vec![], vec![], teardown.clone(), 1, 32);
            let mut other = harness_on(9, vec![], vec![], teardown, 1, 32);
            for h in [&stalled, &draining] {
                h._inbound_tx
                    .send(Inbound::Data(Bytes::from(vec![42; 128])))
                    .unwrap();
                h._inbound_tx.send(Inbound::Close).unwrap();
            }
            drop(stalled.keep);
            drop(draining.keep);
            tokio::time::timeout(CHANNEL_DRAIN * 2, async {
                let mut tail = Vec::new();
                draining.local.read_to_end(&mut tail).await.unwrap();
                assert_eq!(tail, vec![42; 128]);
                draining.task.await.unwrap();
                stalled.task.await.unwrap();
                assert!(stalled.data_rx.is_closed());
                other.local.write_all(b"live").await.unwrap();
                let msg = other.data_rx.recv().await.unwrap();
                assert_eq!(frame_kind(&msg), ("data", 9, b"live".to_vec()));
            })
            .await
            .expect("a closed channel retained its blocked socket");
        });
    }

    #[test]
    fn removed_channel_keeps_its_slot_until_its_worker_exits() {
        let slots = Arc::new(Semaphore::new(1));
        let (keep, lease) = ChannelLease::reserve(&slots).unwrap();
        drop(keep);
        assert!(ChannelLease::reserve(&slots).is_none());
        drop(lease);
        assert!(ChannelLease::reserve(&slots).is_some());
    }

    #[test]
    fn local_eof_sends_close_exactly_once_after_the_data() {
        rt().block_on(async {
            let mut h = harness(5, vec![], vec![]);
            h.local.write_all(b"bye").await.unwrap();
            drop(h.local);
            assert_eq!(frame_kind(&h.data_rx.recv().await.unwrap()).0, "data");
            assert_eq!(frame_kind(&h.data_rx.recv().await.unwrap()), ("close", 5, vec![]));
            h.task.await.unwrap();
            assert!(h.data_rx.try_recv().is_err());
        });
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    mod tunnel {
        use super::*;
        use crate::port_forward_mux::{tunnel::TunnelHandle, Claim, Tunnel};
        use hbb_common::{
            protobuf::Message as _,
            tcp::FramedStream,
            tokio::net::{TcpListener, TcpStream},
            Stream,
        };

        /// A loopback TCP pair wrapped as two `Stream`s: one for the tunnel,
        /// one for the fake peer.
        async fn stream_pair() -> (Stream, Stream) {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            let client = TcpStream::connect(addr).await.unwrap();
            let (server, _) = l.accept().await.unwrap();
            // Match the TCP settings on both ends of a live tunnel.
            client.set_nodelay(true).unwrap();
            server.set_nodelay(true).unwrap();
            (
                Stream::Tcp(FramedStream::from(client, addr)),
                Stream::Tcp(FramedStream::from(server, addr)),
            )
        }

        async fn recv_frame(s: &mut Stream) -> PortForwardChannel {
            let bytes = s.next().await.unwrap().unwrap();
            let m = Message::parse_from_bytes(&bytes).unwrap();
            match m.union {
                Some(message::Union::PortForwardChannel(ch)) => ch,
                other => panic!("unexpected {:?}", other),
            }
        }

        async fn local_pair() -> (TcpStream, TcpStream) {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            let a = TcpStream::connect(addr).await.unwrap();
            let (b, _) = l.accept().await.unwrap();
            b.set_nodelay(true).unwrap();
            (a, b)
        }

        #[test]
        fn a_packet_declared_over_the_cap_ends_the_tunnel_before_it_arrives() {
            rt().block_on(async {
                use std::time::{Duration, Instant};
                let (ours, mut theirs) = local_pair().await;
                let addr = ours.peer_addr().unwrap();
                let t = Tunnel::new();
                t.claim();
                let _h = t.set_muxed(Stream::Tcp(FramedStream::from(ours, addr)), None, NoUi::default());
                assert!(matches!(t.claim(), Claim::Muxed(_)));
                // The codec's three-byte header form, declaring one byte more
                // than the cap, and nothing behind it: an uncapped codec waits
                // for the whole packet and the tunnel stays up.
                let head = ((MAX_PACKET as u32 + 1) << 2) | 0x2;
                theirs.write_all(&head.to_le_bytes()[..3]).await.unwrap();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !matches!(t.claim(), Claim::Claimed) {
                    assert!(Instant::now() < deadline, "tunnel still up: the oversized header was accepted");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
        }

        #[test]
        fn open_sends_open_then_pipelined_data_and_relays_replies() {
            rt().block_on(async {
                let (ours, mut peer) = stream_pair().await;
                let t = Tunnel::new();
                assert!(matches!(t.claim(), Claim::Claimed));
                let h = t.set_muxed(ours, None, NoUi::default());
                let (mut app, sock) = local_pair().await;
                h.open("localhost", 80, sock, b"GET / HTTP/1.0\r\n\r\n".to_vec()).unwrap();
                let open = recv_frame(&mut peer).await;
                let id = match &open.union {
                    Some(port_forward_channel::Union::Open(o)) => {
                        assert_eq!((o.host.as_str(), o.port, o.window), ("localhost", 80, CHANNEL_WINDOW));
                        o.channel_id
                    }
                    other => panic!("expected open, got {:?}", other),
                };
                let d = recv_frame(&mut peer).await;
                match &d.union {
                    Some(port_forward_channel::Union::Data(d)) => assert_eq!(d.data, b"GET / HTTP/1.0\r\n\r\n".to_vec()),
                    other => panic!("expected data, got {:?}", other),
                }
                peer.send(&opened_msg(id, true, "", CHANNEL_WINDOW)).await.unwrap();
                peer.send(&data_msg(id, Bytes::from_static(b"HTTP/1.0 200 OK\r\n"))).await.unwrap();
                let mut buf = [0u8; 17];
                app.read_exact(&mut buf).await.unwrap();
                assert_eq!(&buf, b"HTTP/1.0 200 OK\r\n");
                peer.send(&close_msg(id)).await.unwrap();
                assert_eq!(app.read(&mut buf).await.unwrap(), 0);
            });
        }

        #[test]
        fn dropping_the_tunnel_ends_the_peer_connection() {
            rt().block_on(async {
                let (ours, mut peer) = stream_pair().await;
                let t = Tunnel::new();
                assert!(matches!(t.claim(), Claim::Claimed));
                let h = t.set_muxed(ours, None, NoUi::default());
                let (app, sock) = local_pair().await;
                h.open("localhost", 80, sock, Vec::new()).unwrap();
                let id = match recv_frame(&mut peer).await.union {
                    Some(port_forward_channel::Union::Open(o)) => o.channel_id,
                    other => panic!("expected open, got {:?}", other),
                };
                peer.send(&close_msg(id)).await.unwrap();
                drop(app);
                // The loop holds a handle of its own, so dropping ours proves
                // nothing; the listener's `Tunnel` is what must end the peer.
                drop(h);
                drop(t);
                let end = hbb_common::timeout(2000, peer.next()).await;
                assert!(
                    matches!(end, Ok(None) | Ok(Some(Err(_)))),
                    "peer still connected: {:?}",
                    end
                );
            });
        }

        #[test]
        fn a_refused_channel_is_reported_once_per_reason() {
            rt().block_on(async {
                let (ours, mut peer) = stream_pair().await;
                let t = Tunnel::new();
                assert!(matches!(t.claim(), Claim::Claimed));
                let ui = NoUi::default();
                let h = t.set_muxed(ours, None, ui.clone());
                for reason in ["unreachable", "unreachable", "no permission"] {
                    let (mut app, sock) = local_pair().await;
                    h.open("localhost", 1, sock, vec![]).unwrap();
                    let id = match recv_frame(&mut peer).await.union {
                        Some(port_forward_channel::Union::Open(o)) => o.channel_id,
                        other => panic!("expected open, got {:?}", other),
                    };
                    peer.send(&opened_msg(id, false, reason, 0)).await.unwrap();
                    let mut buf = [0u8; 1];
                    assert_eq!(app.read(&mut buf).await.unwrap(), 0);
                }
                // A page load can have a dozen connections refused for one
                // reason; the user gets one dialog per reason, not per socket.
                assert_eq!(
                    ui.messages(),
                    vec!["unreachable".to_owned(), "no permission".to_owned()]
                );
            });
        }

        #[test]
        fn an_over_window_frame_drops_the_channel_at_once() {
            rt().block_on(async {
                let (ours, mut peer) = stream_pair().await;
                let t = Tunnel::new();
                t.claim();
                let h = t.set_muxed(ours, None, NoUi::default());
                let (_app, sock) = local_pair().await;
                h.open("localhost", 1, sock, vec![]).unwrap();
                let id = match recv_frame(&mut peer).await.union {
                    Some(port_forward_channel::Union::Open(o)) => o.channel_id,
                    other => panic!("expected open, got {:?}", other),
                };
                let mut ch = PortForwardChannel::new();
                ch.set_data(PortForwardData {
                    channel_id: id,
                    data: Bytes::from(vec![0u8; CHANNEL_WINDOW as usize + 1]),
                    ..Default::default()
                });
                h.on_frame(ch.clone());
                // Gone on the spot: a peer that keeps sending past the window
                // can no longer queue anything for this channel.
                assert_eq!(h.live_channels(), 0);
                h.on_frame(ch);
                assert_eq!(h.live_channels(), 0);
            });
        }

        #[test]
        fn tunnel_death_closes_channels_and_resets_state() {
            rt().block_on(async {
                let (ours, peer) = stream_pair().await;
                let t = Tunnel::new();
                t.claim();
                let h = t.set_muxed(ours, None, NoUi::default());
                let (mut app_a, sock_a) = local_pair().await;
                let (mut app_b, sock_b) = local_pair().await;
                h.open("localhost", 1, sock_a, vec![]).unwrap();
                h.open("localhost", 1, sock_b, vec![]).unwrap();
                drop(peer);
                // One tunnel is one failure domain: every channel on it ends.
                let mut buf = [0u8; 1];
                assert_eq!(app_a.read(&mut buf).await.unwrap(), 0);
                assert_eq!(app_b.read(&mut buf).await.unwrap(), 0);
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                assert!(h.open("localhost", 1, local_pair().await.1, vec![]).is_err());
                // The next accept establishes again on the same `Tunnel`.
                assert!(matches!(t.claim(), Claim::Claimed));
                let (ours, mut peer) = stream_pair().await;
                let h = t.set_muxed(ours, None, NoUi::default());
                let (_app_c, sock_c) = local_pair().await;
                h.open("localhost", 1, sock_c, vec![]).unwrap();
                assert!(matches!(
                    recv_frame(&mut peer).await.union,
                    Some(port_forward_channel::Union::Open(_))
                ));
            });
        }

        // A KCP stream dies with the handle that drives its UDP I/O, which is
        // how a mapping over a UDP punch ended right after login. Closing the
        // mapping must then reach the peer as a close reason, since KCP gives
        // it no FIN once the handle is gone.
        #[test]
        fn a_tunnel_over_kcp_carries_frames_and_reports_its_close() {
            rt().block_on(async {
                use crate::kcp_stream::KcpStream;
                use hbb_common::tokio::net::UdpSocket;
                use std::time::Duration;
                let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                a.connect(b.local_addr().unwrap()).await.unwrap();
                b.connect(a.local_addr().unwrap()).await.unwrap();
                let (theirs, ours) = tokio::join!(
                    KcpStream::accept(Arc::new(b), Duration::from_secs(5), None),
                    KcpStream::connect(Arc::new(a), Duration::from_secs(5))
                );
                let (_their_kcp, mut peer) = theirs.unwrap();
                let (kcp, ours) = ours.unwrap();
                let t = Tunnel::new();
                t.claim();
                let h = t.set_muxed(ours, Some(kcp), NoUi::default());
                let (_app, sock) = local_pair().await;
                h.open("localhost", 22, sock, vec![]).unwrap();
                let frame = tokio::time::timeout(Duration::from_secs(5), recv_frame(&mut peer))
                    .await
                    .expect("the open never reached the peer");
                assert!(matches!(frame.union, Some(port_forward_channel::Union::Open(_))));
                drop(t);
                let bytes = tokio::time::timeout(Duration::from_secs(5), peer.next())
                    .await
                    .expect("the close reason never reached the peer")
                    .expect("the link ended without a close reason")
                    .unwrap();
                let msg = Message::parse_from_bytes(&bytes).unwrap();
                assert!(matches!(
                    msg.union,
                    Some(message::Union::Misc(m)) if matches!(m.union, Some(misc::Union::CloseReason(_)))
                ));
            });
        }

        /// An `Interface` that records the dialogs it was asked to show. The
        /// tunnel needs it for `handle_test_delay` and for refusal messages.
        #[derive(Clone, Default)]
        pub struct NoUi(Arc<Mutex<Vec<String>>>);

        impl NoUi {
            fn messages(&self) -> Vec<String> {
                self.0.lock().unwrap().clone()
            }
        }

        #[async_trait::async_trait]
        impl crate::client::Interface for NoUi {
            fn send(&self, _data: crate::client::Data) {}
            fn msgbox(&self, _msgtype: &str, _title: &str, text: &str, _link: &str) {
                self.0.lock().unwrap().push(text.to_owned());
            }
            fn handle_login_error(&self, _err: &str) -> bool {
                false
            }
            fn handle_peer_info(&self, _pi: PeerInfo) {}
            fn set_multiple_windows_session(&self, _sessions: Vec<WindowsSession>) {}
            async fn handle_hash(&self, _pass: &str, _hash: Hash, _trust: &mut crate::trusted_devices::client::Session, _peer: &mut Stream) -> bool {
                false
            }
            async fn handle_login_from_ui(
                &self,
                _os_username: String,
                _os_password: String,
                _password: String,
                _remember: bool,
                _trust: &mut crate::trusted_devices::client::Session,
                _peer: &mut Stream,
            ) {
            }
            async fn handle_test_delay(&self, t: TestDelay, peer: &mut Stream) {
                if !t.from_client {
                    crate::client::handle_test_delay(t, peer).await;
                }
            }
            fn get_lch(&self) -> Arc<std::sync::RwLock<crate::client::LoginConfigHandler>> {
                Arc::new(std::sync::RwLock::new(Default::default()))
            }
        }

        use crate::server::port_forward_mux::PortForwardMux;

        fn fake_controlled(mut stream: Stream, login_target: String) {
            tokio::spawn(async move {
                let (sink, data_rx, control_rx) = FrameSink::queues(DATA_QUEUE_FRAMES);
                let mut mux = PortForwardMux::new(sink, login_target);
                let mut writer = spawn_mux_writer(&mut stream, &mut Some(control_rx), &mut Some(data_rx))
                    .expect("test stream has a write half");
                loop {
                    tokio::select! {
                        _ = &mut writer => return,
                        res = stream.next() => match res {
                            Some(Ok(bytes)) => {
                                let Ok(m) = Message::parse_from_bytes(&bytes) else { continue };
                                if let Some(message::Union::PortForwardChannel(ch)) = m.union {
                                    mux.handle(ch, || true);
                                }
                            }
                            _ => return,
                        },
                    }
                }
            });
        }

        async fn echo_target() -> u16 {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = l.local_addr().unwrap().port();
            tokio::spawn(async move {
                loop {
                    let (mut s, _) = l.accept().await.unwrap();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 64 * 1024];
                        loop {
                            let n = s.read(&mut buf).await.unwrap_or(0);
                            if n == 0 || s.write_all(&buf[..n]).await.is_err() { return; }
                        }
                    });
                }
            });
            port
        }

        /// The `Tunnel` comes back too: dropping it is what ends the peer, so
        /// a test that wants a live tunnel has to keep holding it.
        async fn muxed_tunnel() -> (Tunnel, Arc<TunnelHandle>, u16) {
            let (ours, theirs) = stream_pair().await;
            let port = echo_target().await;
            fake_controlled(theirs, format!("127.0.0.1:{}", port));
            let t = Tunnel::new();
            t.claim();
            let h = t.set_muxed(ours, None, NoUi::default());
            (t, h, port)
        }

        #[test]
        fn many_channels_echo_concurrently() {
            rt().block_on(async {
                let (_t, h, port) = muxed_tunnel().await;
                let mut apps = Vec::new();
                for i in 0..20u8 {
                    let (app, sock) = local_pair().await;
                    h.open("127.0.0.1", port as i32, sock, vec![i]).unwrap();
                    apps.push(app);
                }
                // Twenty channels round-trip concurrently: channel 0 streams 4 MiB
                // while the other nineteen each exchange one byte.
                // Read and write the bulk socket from separate tasks: the echo can only
                // drain if this side keeps reading while it writes.
                let bulk = vec![0xAB; 4 << 20];
                let (mut bulk_rd, mut bulk_wr) = apps.remove(0).into_split();
                let bulk_reader = {
                    let bulk = bulk.clone();
                    tokio::spawn(async move {
                        let mut back = vec![0u8; bulk.len() + 1];
                        bulk_rd.read_exact(&mut back).await.unwrap();
                        assert_eq!(back[0], 0);
                        assert_eq!(&back[1..], &bulk[..]);
                    })
                };
                let bulk_writer = {
                    let bulk = bulk.clone();
                    tokio::spawn(async move {
                        bulk_wr.write_all(&bulk).await.unwrap();
                        // Hold the write half open: dropping it half-closes the
                        // socket, which ends the whole channel by design.
                        bulk_wr
                    })
                };
                for (i, app) in apps.iter_mut().enumerate() {
                    let mut b = [0u8; 1];
                    tokio::time::timeout(std::time::Duration::from_secs(2), app.read_exact(&mut b))
                        .await
                        .expect("small channel starved")
                        .unwrap();
                    assert_eq!(b[0], (i + 1) as u8);
                }
                bulk_reader.await.unwrap();
                let _bulk_wr = bulk_writer.await.unwrap();
            });
        }

        #[test]
        fn one_byte_frames_never_trip_the_window() {
            rt().block_on(async {
                let (_t, h, port) = muxed_tunnel().await;
                let (mut app, sock) = local_pair().await;
                h.open("127.0.0.1", port as i32, sock, vec![]).unwrap();
                for i in 0..5000u32 {
                    app.write_all(&[(i % 251) as u8]).await.unwrap();
                    app.flush().await.unwrap();
                }
                let mut back = vec![0u8; 5000];
                app.read_exact(&mut back).await.unwrap();
                for (i, b) in back.iter().enumerate() {
                    assert_eq!(*b, (i as u32 % 251) as u8);
                }
            });
        }

        #[test]
        fn sequential_connections_far_beyond_max_channels_all_succeed() {
            rt().block_on(async {
                let (_t, h, port) = muxed_tunnel().await;
                for i in 0..(MAX_CHANNELS * 3) {
                    let (mut app, sock) = local_pair().await;
                    h.open("127.0.0.1", port as i32, sock, vec![i as u8]).unwrap();
                    let mut b = [0u8; 1];
                    app.read_exact(&mut b).await.unwrap();
                    assert_eq!(b[0], i as u8);
                    drop(app);
                    // The controller's entry goes when its coordinator task exits,
                    // which takes a cancel and a join; wait for it rather than
                    // trusting a single yield, or the cap trips around round 256.
                    while h.live_channels() != 0 {
                        tokio::task::yield_now().await;
                    }
                }
            });
        }

        #[test]
        fn webrtc_tunnel_loop_routes_test_delay_via_on_test_delay_and_control_sink() {
            use hbb_common::{anyhow::Context, protobuf::Message as _, webrtc::WebRTCStream};
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::time::Duration;

            #[derive(Clone, Default)]
            struct DelaySpy {
                observed: Arc<Mutex<Vec<(bool, i64, u32, u32)>>>,
                direct_called: Arc<AtomicBool>,
            }

            #[async_trait::async_trait]
            impl crate::client::Interface for DelaySpy {
                fn send(&self, _data: crate::client::Data) {}
                fn msgbox(&self, _t: &str, _title: &str, _text: &str, _link: &str) {}
                fn handle_login_error(&self, _err: &str) -> bool {
                    false
                }
                fn handle_peer_info(&self, _pi: PeerInfo) {}
                fn set_multiple_windows_session(&self, _sessions: Vec<WindowsSession>) {}
                async fn handle_hash(
                    &self,
                    _pass: &str,
                    _hash: Hash,
                    _trust: &mut crate::trusted_devices::client::Session,
                    _peer: &mut Stream,
                ) -> bool {
                    false
                }
                async fn handle_login_from_ui(
                    &self,
                    _os_username: String,
                    _os_password: String,
                    _password: String,
                    _remember: bool,
                    _trust: &mut crate::trusted_devices::client::Session,
                    _peer: &mut Stream,
                ) {
                }
                fn on_test_delay(&self, t: &TestDelay) {
                    self.observed.lock().unwrap().push((
                        t.from_client,
                        t.time,
                        t.last_delay,
                        t.target_bitrate,
                    ));
                }
                async fn handle_test_delay(&self, _t: TestDelay, _peer: &mut Stream) {
                    self.direct_called.store(true, Ordering::SeqCst);
                }
                fn get_lch(&self) -> Arc<std::sync::RwLock<crate::client::LoginConfigHandler>> {
                    Arc::new(std::sync::RwLock::new(Default::default()))
                }
            }

            async fn forward_candidates(
                mut rx: mpsc::UnboundedReceiver<String>,
                peer: WebRTCStream,
            ) -> ResultType<()> {
                while let Some(candidate) = rx.recv().await {
                    peer.add_remote_ice_candidate(&candidate).await?;
                }
                Ok(())
            }

            rt().block_on(async {
                tokio::time::timeout(Duration::from_secs(20), async {
                    let mut offerer = WebRTCStream::new("", false, 10_000).await?;
                    let mut answerer =
                        WebRTCStream::new(offerer.local_endpoint(), false, 10_000).await?;
                    let client_stream = Stream::WebRTC(offerer.clone());
                    let mut peer_stream = Stream::WebRTC(answerer.clone());
                    offerer
                        .set_remote_endpoint(answerer.local_endpoint())
                        .await?;
                    let c1 = offerer
                        .take_local_ice_rx()
                        .context("offer ICE channel missing")?;
                    let c2 = answerer
                        .take_local_ice_rx()
                        .context("answer ICE channel missing")?;
                    let fwd1 = tokio::spawn(forward_candidates(c1, answerer.clone()));
                    let fwd2 = tokio::spawn(forward_candidates(c2, offerer.clone()));
                    tokio::try_join!(
                        offerer.wait_connected(10_000),
                        answerer.wait_connected(10_000)
                    )?;

                    let spy = DelaySpy::default();
                    let tunnel = Tunnel::new();
                    tunnel.claim();
                    let _handle = tunnel.set_muxed(client_stream, None, spy.clone());

                    let mut from_client = Message::new();
                    from_client.set_test_delay(TestDelay {
                        time: 12345,
                        from_client: true,
                        ..Default::default()
                    });
                    peer_stream.send(&from_client).await?;

                    let mut from_server = Message::new();
                    from_server.set_test_delay(TestDelay {
                        time: 67890,
                        from_client: false,
                        last_delay: 42,
                        target_bitrate: 2500,
                        ..Default::default()
                    });
                    peer_stream.send(&from_server).await?;

                    // Only the server-originated probe (from_client == false) is echoed back.
                    let raw = peer_stream
                        .next()
                        .await
                        .context("peer stream closed")??;
                    let echoed = Message::parse_from_bytes(&raw)?;
                    let td = echoed.test_delay();
                    assert!(!td.from_client);
                    assert_eq!(td.time, 67890);
                    assert_eq!(td.last_delay, 42);
                    assert_eq!(td.target_bitrate, 2500);

                    assert!(!spy.direct_called.load(Ordering::SeqCst));
                    assert_eq!(
                        *spy.observed.lock().unwrap(),
                        vec![(true, 12345, 0, 0), (false, 67890, 42, 2500)]
                    );

                    drop(tunnel);
                    peer_stream.close_webrtc();
                    fwd1.abort();
                    fwd2.abort();
                    Ok::<_, hbb_common::anyhow::Error>(())
                })
                .await
                .unwrap()
                .unwrap();
            });
        }
    }
}
