#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::{clipboard_listener, update_session_clipboard, ClipboardSide};
use super::voice_call::VoiceCall;
use crate::{
    client::{
        self,
        adaptive_video::{AdaptiveVideo, Observation, BASE as BASE_FPS},
        connection_diagnostics::{ConnectionDiagnostics, FirstFrameTimer},
        new_voice_call_request,
        video_queue::{QueueSample, VideoData, VideoQueue},
        Client, Data, Interface, MediaData, MediaSender, QualityStatus, MILLI1, SEC30,
    },
    ui_session_interface::{InvokeUiSession, Session},
};

// Empirical no-data window before exposing the restart reconnect state to the UI.
// Restart msgbox text is kept as a legacy UI fallback; Flutter handles the type as a control event.
const RESTART_REMOTE_DEVICE_NO_DATA_TIMEOUT: Duration = Duration::from_secs(5);
const KCP_CLOSE_REASON_FLUSH_DELAY: Duration = Duration::from_millis(30);
// Deadline for the parting close-reason send once the peer is presumed gone; KCP waits for send
// capacity with no deadline of its own.
const KCP_CLOSE_REASON_GONE_DEADLINE: Duration = Duration::from_millis(500);
// Grace after ICE reports Disconnected, which it does ~5s after it stops hearing from the peer,
// for ~8s in total. Disconnected is transient by design, so this waits out a Wi-Fi roam or a
// sleep/wake rather than acting on the first hint.
const WEBRTC_SUSPECT_GRACE: Duration = Duration::from_secs(3);
// KCP gets no such hint, only how long since a packet arrived; its endpoint pings an idle peer
// about every 2s, so this is several missed pings, and matches the 8s WebRTC arrives at.
const KCP_PEER_SILENCE_LIMIT: Duration = Duration::from_secs(8);
// Longer than an idle ping. Only used together with a closed UDP port.
const KCP_REFUSED_GRACE: Duration = Duration::from_secs(3);
#[path = "io_watchdog.rs"]
mod io_watchdog;
mod virtual_display;
#[cfg(feature = "unix-file-copy-paste")]
use crate::clipboard_file::unix_file_clip;
use base::{
    config::keys,
    fs::{
        self, can_enable_overwrite_detection, get_job, get_string, new_send_confirm,
        DigestCheckResult,
    },
    message_proto::{permission_info::Permission, *},
};
#[cfg(any(
    target_os = "windows",
    all(target_os = "macos", feature = "unix-file-copy-paste")
))]
use clipboard::ContextSend;
use hbb_common::{
    allow_err,
    config::{self, LocalConfig, TransferSerde},
    log,
    protobuf::Message as _,
    rendezvous_proto::ConnType,
    tokio::{
        self,
        sync::mpsc,
        time::{self, Duration, Instant},
    },
    tokio_util::sync::CancellationToken,
    Stream,
};
#[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
use hbb_common::tokio::sync::Mutex as TokioMutex;
#[cfg(any(target_os = "windows", all(target_os = "macos", feature = "unix-file-copy-paste")))]
use hbb_common::ResultType;
use scrap::CodecFormat;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, RwLock,
    },
};

pub struct Remote<T: InvokeUiSession> {
    handler: Session<T>,
    audio_sender: Option<MediaSender>,
    receiver: mpsc::UnboundedReceiver<Data>,
    sender: mpsc::UnboundedSender<Data>,
    voice_call: VoiceCall,
    // Each restored job makes an asynchronous round trip through the UI
    // before it has a live transfer ID. Keep its checkpoint until AddJob arrives.
    pending_restores: Vec<fs::TransferJobMeta>,
    // One entry per refused group, only for this connection. UI IDs may be reassigned.
    rejected_restores: Vec<fs::TransferJobMeta>,
    read_jobs: Vec<fs::TransferJob>,
    // Keep only resume metadata until the peer confirms that it published the file.
    unconfirmed_uploads: std::collections::BTreeMap<i32, fs::TransferJobMeta>,
    write_jobs: Vec<fs::TransferJob>,
    file_activity: fs::FileActivity,
    remove_jobs: HashMap<i32, RemoveJob>,
    last_update_jobs_status: (Instant, HashMap<i32, u64>),
    // Set after PeerInfo for this round, not when the transport connects.
    is_connected: bool,
    // Whether the scheduled initial snapshot may still be sent.
    // The connection loop clears this when handling its result or a live clipboard update.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    initial_clipboard_pending: bool,
    first_frame: bool,
    round: u32,
    first_frame_timer: Option<Arc<FirstFrameTimer>>,
    confirmed_video_privacy: Option<bool>,
    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    client_conn_id: i32, // used for file clipboard
    data_count: Arc<AtomicUsize>,
    video_format: CodecFormat,
    elevation_requested: bool,
    peer_info: ParsedPeerInfo,
    video_threads: HashMap<usize, VideoThread>,
    display_set: Option<DisplaySelection>,
    last_auto_fps: Option<usize>,
    adaptive: AdaptiveVideo,
    last_adaptive: bool,
    chroma: Arc<RwLock<Option<Chroma>>>,
    last_record_state: bool,
    sent_close_reason: bool,
    cursor_dedupe: CursorDedupe,
    trusted_device: crate::trusted_devices::client::Session,
}

#[derive(Default)]
struct ParsedPeerInfo {
    virtual_displays: Option<virtual_display::Displays>,
    support_view_camera: bool,
    support_terminal: bool,
    adaptive_video: bool,
    numbered_receipts: bool,
    av1_page_agreed: bool,
}

impl ParsedPeerInfo {
    // Topology changes can arrive after control returns. They may update the
    // display list, but must not confirm or advance the old request queue.
    fn cancel_virtual_display_adds(&mut self) {
        if let Some(displays) = &mut self.virtual_displays {
            displays.cancel();
        }
    }

    fn take_receipt(&self, frame: &mut VideoFrame) -> Option<VideoReceipt> {
        frame.receipt.take().filter(|ack| {
            self.numbered_receipts
                && ack.display == frame.display
                && ack.epoch != 0
                && ack.sequence != 0
        })
    }
}

fn file_confirmation(
    id: i32,
    file_num: i32,
    offset: Option<u32>,
) -> FileTransferSendConfirmRequest {
    use file_transfer_send_confirm_request::Union;
    FileTransferSendConfirmRequest {
        id,
        file_num,
        union: Some(offset.map_or(Union::Skip(true), Union::OffsetBlk)),
        ..Default::default()
    }
}

fn automatic_confirmation(
    job: &fs::TransferJob,
    digest: &FileTransferDigest,
) -> Option<FileTransferSendConfirmRequest> {
    let offset = if job.is_resume && digest.is_identical && digest.transferred_size > 0 {
        // A legacy wire offset is 32-bit. Never resume at a truncated offset.
        Some(u32::try_from(digest.transferred_size).ok()?)
    } else {
        job.default_overwrite_strategy()?.then_some(0)
    };
    Some(file_confirmation(digest.id, digest.file_num, offset))
}

// The UI may allocate new IDs and return identical jobs out of order.
fn restore_key(saved: &fs::TransferJobMeta) -> (bool, i32, bool, &str, &str) {
    (
        saved.is_remote,
        saved.file_num,
        saved.show_hidden,
        &saved.remote,
        &saved.to,
    )
}

fn ambiguous_restore(saved: &fs::TransferJobMeta, pending: &[fs::TransferJobMeta]) -> bool {
    pending.iter().any(|other| {
        other.entry_name != saved.entry_name && restore_key(other) == restore_key(saved)
    })
}

impl<T: InvokeUiSession> Remote<T> {
    pub fn new(
        handler: Session<T>,
        receiver: mpsc::UnboundedReceiver<Data>,
        sender: mpsc::UnboundedSender<Data>,
        round: u32,
    ) -> Self {
        Self {
            handler,
            round,
            audio_sender: None,
            receiver,
            sender,
            pending_restores: Vec::new(),
            rejected_restores: Vec::new(),
            read_jobs: Vec::new(),
            unconfirmed_uploads: Default::default(),
            write_jobs: Vec::new(),
            file_activity: Default::default(),
            remove_jobs: Default::default(),
            last_update_jobs_status: (Instant::now(), Default::default()),
            is_connected: false,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            initial_clipboard_pending: false,
            first_frame: false,
            first_frame_timer: None,
            confirmed_video_privacy: None,
            #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
            client_conn_id: 0,
            data_count: Arc::new(AtomicUsize::new(0)),
            video_format: CodecFormat::Unknown,
            voice_call: VoiceCall::default(),
            elevation_requested: false,
            peer_info: Default::default(),
            video_threads: Default::default(),
            display_set: None,
            last_auto_fps: None,
            adaptive: AdaptiveVideo::default(),
            last_adaptive: false,
            chroma: Default::default(),
            last_record_state: false,
            sent_close_reason: false,
            cursor_dedupe: Default::default(),
            trusted_device: Default::default(),
        }
    }

    pub async fn io_loop(
        &mut self,
        key: &str,
        token: &str,
        cancel: &CancellationToken,
    ) {
        let round = self.round;
        #[cfg(target_os = "windows")]
        let _file_clip_context_holder = {
            // `is_port_forward()` will not reach here, but we still check it for clarity.
            if self.handler.is_default() {
                // It is ok to call this function multiple times.
                ContextSend::enable(true);
                Some(crate::SimpleCallOnReturn {
                    b: true,
                    f: Box::new(|| {
                        // No need to call `enable(false)` for sciter version, because each client of sciter version is a new process.
                        // It's better to check if the peers are windows(support file copy&paste), but it's not necessary.
                        #[cfg(feature = "flutter")]
                        if !crate::flutter::sessions::has_sessions_running(ConnType::DEFAULT_CONN) {
                            ContextSend::enable(false);
                        };
                    }),
                })
            } else {
                None
            }
        };

        let mut received = false;
        let conn_type = if self.handler.is_file_transfer() {
            ConnType::FILE_TRANSFER
        } else if self.handler.is_view_camera() {
            ConnType::VIEW_CAMERA
        } else if self.handler.is_terminal() {
            ConnType::TERMINAL
        } else {
            ConnType::default()
        };

        if cancel.is_cancelled() {
            return;
        }
        self.handler.connection_diagnostics(round, None);
        self.first_frame_timer =
            matches!(conn_type, ConnType::DEFAULT_CONN | ConnType::VIEW_CAMERA)
                .then(|| Arc::new(FirstFrameTimer::new()));
        let Some(result) = cancel
            .run_until_cancelled(Client::start_with_diagnostics(
                &self.handler.get_id(),
                key,
                token,
                conn_type,
                self.handler.clone(),
            ))
            .await
        else {
            return;
        };
        let start_error = match result {
            Ok((
                (mut peer, direct, pk, kcp, stream_type),
                (feedback, rendezvous_server),
                relay_reason,
            )) => {
                if !self
                    .handler
                    .connection_round_state
                    .lock()
                    .unwrap()
                    .set_connected(round)
                {
                    return;
                }
                let is_secured = peer.is_secured();
                let trust = crate::trusted_devices::client::Session::new(
                    &self.handler.lc.read().unwrap(),
                    is_secured,
                    pk.as_deref(),
                );
                match trust {
                    Ok(trust) => {
                        self.trusted_device = trust;
                        self.handler.lc.write().unwrap().enable_trusted_devices = false;
                    }
                    Err(error) => {
                        self.handler.on_error(&error.to_string());
                        self.handle_disconnected(round);
                        return;
                    }
                }
                #[cfg(windows)]
                if self.first_frame_timer.is_some() && !cancel.is_cancelled() {
                    crate::client::prepare_video_info();
                }
                // Only WebRTC needs refining: its label names the transport that won the race,
                // not the family ICE ended up nominating, and it is the one path where the two
                // can disagree with the address the rendezvous observed.
                let Some(ipv6) = cancel.run_until_cancelled(peer.webrtc_remote_ipv6()).await else {
                    self.handle_disconnected(round);
                    return;
                };
                let stream_type = if ipv6.unwrap_or(false) {
                    "WebRTC/IPv6"
                } else {
                    stream_type
                };
                if cancel.is_cancelled() {
                    self.handle_disconnected(round);
                    return;
                }
                self.handler
                    .set_connection_type(is_secured, direct, stream_type); // flutter -> connection_ready
                if !is_secured
                    && !crate::common::is_direct_ip_access(&self.handler.get_id())
                    && !cancel
                        .run_until_cancelled(client::confirm_insecure_connection(
                            &self.handler,
                            &mut self.receiver,
                        ))
                        .await
                        .unwrap_or(false)
                {
                    self.send_close_reason(&mut peer, "").await;
                    if kcp.is_some() {
                        tokio::time::sleep(KCP_CLOSE_REASON_FLUSH_DELAY).await;
                    }
                    self.handle_disconnected(round);
                    return;
                }
                let Some(diagnostics) = cancel
                    .run_until_cancelled(ConnectionDiagnostics::from_stream(
                        &peer,
                        #[cfg(target_os = "linux")]
                        kcp.as_ref().and_then(|stream| stream.peer_addr),
                        stream_type,
                        direct,
                        relay_reason,
                    ))
                    .await
                    .filter(|_| !cancel.is_cancelled())
                else {
                    self.handle_disconnected(round);
                    return;
                };
                log::info!(
                    "Connection route: round={round}, transport={}, direct={direct}, egress={}, fallback={}",
                    diagnostics.transport,
                    diagnostics.egress_interface.as_deref().unwrap_or("unknown"),
                    diagnostics.relay_reason.unwrap_or("none"),
                );
                self.handler.connection_diagnostics(round, Some(&diagnostics));
                self.handler.update_direct(Some(direct));
                if conn_type == ConnType::DEFAULT_CONN || conn_type == ConnType::VIEW_CAMERA {
                    self.handler
                        .set_fingerprint(crate::common::pk_to_fingerprint(pk.unwrap_or_default()));
                }

                // just build for now
                #[cfg(not(any(target_os = "windows", feature = "unix-file-copy-paste")))]
                let (_tx_holder, mut rx_clip_client) = mpsc::unbounded_channel::<i32>();

                #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                let (_tx_holder, rx) = mpsc::unbounded_channel();
                #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                let mut rx_clip_client_holder = (Arc::new(TokioMutex::new(rx)), None);
                #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                {
                    if self.handler.is_default() {
                        let peer_id = self.handler.get_id();
                        // Launch and close use the same lock. A late worker must
                        // not replace the clipboard route installed by its retry.
                        let state = self.handler.connection_round_state.lock().unwrap();
                        if !state.is_current_connected(round) {
                            drop(state);
                            self.handle_disconnected(round);
                            return;
                        }
                        (self.client_conn_id, rx_clip_client_holder.0) =
                            clipboard::get_rx_cliprdr_client(&peer_id);
                        drop(state);
                        log::debug!("get cliprdr client for conn_id {}", self.client_conn_id);
                        let client_conn_id = self.client_conn_id;
                        rx_clip_client_holder.1 = Some(crate::SimpleCallOnReturn {
                            b: true,
                            f: Box::new(move || {
                                clipboard::remove_channel_by_conn_id(client_conn_id);
                            }),
                        });
                    };
                }
                #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                let Some(mut rx_clip_client) = cancel
                    .run_until_cancelled(rx_clip_client_holder.0.lock())
                    .await
                else {
                    self.handle_disconnected(round);
                    return;
                };

                let mut upload_timer = fs::read_interval(MILLI1);
                let mut status_timer =
                    crate::rustdesk_interval(time::interval(Duration::new(1, 0)));
                let mut fps_instant = Instant::now();

                let _keep_it = client::hc_connection(feedback, rendezvous_server, token).await;
                let mut last_recv_time = Instant::now();
                // Keep a health probe while a handler borrows the stream.
                // This handle never reads data from the channel.
                let rtc = match &peer {
                    Stream::WebRTC(rtc) => Some(rtc.clone()),
                    _ => None,
                };
                let mut rtc_health = io_watchdog::IceHealth::default();
                let mut peer_stopped = || {
                    kcp.as_ref()
                        .and_then(|k| k.peer_silent_for())
                        .is_some_and(|silent| silent >= KCP_PEER_SILENCE_LIMIT)
                        || rtc.as_ref().is_some_and(|rtc| {
                            rtc_health.stopped(rtc.is_disconnected(), rtc.rx_progress())
                        })
                };
                let mut peer_gone = false;
                let mut interrupted = false;
                let port_refused = || {
                    kcp.as_ref().is_some_and(|udp| {
                        udp.peer_silent_for().is_some_and(|quiet| {
                            quiet >= KCP_REFUSED_GRACE && udp.port_refused_since_last_packet(quiet)
                        })
                    })
                };
                let mut ui_input = super::ui_input::UiInput::default();

                'events: loop {
                    if cancel.is_cancelled() {
                        self.handle_msg_from_ui(Data::Close, &mut peer).await;
                        break;
                    }
                    // A suspended handler can be partway through an encrypted
                    // frame. Never send another frame on an interrupted stream.
                    macro_rules! dispatch {
                        ($event:expr) => {
                            match io_watchdog::drive($event, cancel, &mut peer_stopped).await {
                                Some(value) => value,
                                None => {
                                    interrupted = true;
                                    break 'events;
                                }
                            }
                        };
                    }
                    tokio::select! {
                        // A long upload flush may have delayed a reply already in
                        // the socket. Poll that read before treating it as a timeout.
                        res = time::timeout_at(
                            if conn_type == ConnType::FILE_TRANSFER {
                                self.file_activity.deadline(last_recv_time, SEC30)
                            } else {
                                last_recv_time + SEC30
                            },
                            peer.next(),
                        ) => {
                            let Ok(res) = res else {
                                self.handler.msgbox("error", "Connection Error", "Timeout", "");
                                break;
                            };
                            if let Some(res) = res {
                                match res {
                                    Err(err) => {
                                        if kcp.is_some() && err.kind() == std::io::ErrorKind::BrokenPipe
                                            && self.legacy_approval_session()
                                        {
                                            self.offer_manual_reconnect();
                                        } else {
                                            self.handler.on_establish_connection_error(err.to_string());
                                        }
                                        break;
                                    }
                                    Ok(ref bytes) => {
                                        last_recv_time = Instant::now();
                                        if !received {
                                            received = true;
                                            self.handler.update_received(true);
                                        }
                                        self.data_count.fetch_add(bytes.len(), Ordering::Relaxed);
                                        if !dispatch!(self.handle_msg_from_peer(bytes, &mut peer)) {
                                            break
                                        }
                                    }
                                }
                            } else {
                                if self.handler.is_restarting_remote_device() {
                                    log::info!("Restart remote device");
                                    self.handler.msgbox("restarting", "Restarting remote device", "Connection in progress. Please wait.", "");
                                } else if (kcp.is_some() || (peer.is_webrtc() && !peer.webrtc_disconnected()))
                                    && self.legacy_approval_session()
                                {
                                    self.offer_manual_reconnect();
                                } else {
                                    log::info!("Reset by the peer");
                                    self.handler.msgbox("error", "Connection Error", "Reset by the peer", "");
                                }
                                break;
                            }
                        }
                Some(message) = self.voice_call.next() => {
                    if let Err(err) = dispatch!(peer.send(message.as_ref())) {
                        self.sent_close_reason = true;
                        self.handler.on_establish_connection_error(err.to_string());
                        break;
                    }
                }
                d = ui_input.recv(&mut self.receiver, self.video_threads.len() == 1) => {
                    let Some(d) = d else { break };
                            if cancel.is_cancelled() || matches!(d, Data::Close) {
                                // The close path owns its own bounded flush and WebRTC drain.
                                self.handle_msg_from_ui(Data::Close, &mut peer).await;
                                break;
                            }
                            if !dispatch!(self.handle_msg_from_ui(d, &mut peer)) {
                                break;
                            }
                        }
                        // Replacing the route closes the retiring receiver.
                        // A closed receiver must not keep this select runnable.
                Some(_msg) = rx_clip_client.recv() => {
                    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                    dispatch!(self.handle_local_clipboard_msg(&mut peer, _msg));
                        }
                        _ = upload_timer.tick(), if fs::read_ready(&self.read_jobs) => {
                            if let Err(err) = dispatch!(self.send_next_upload(&mut peer)) {
                                self.sent_close_reason = true; // A failed block may be incomplete.
                                self.handler.msgbox("error", "Connection Error", &err.to_string(), "");
                                break;
                            }
                            self.update_jobs_status();
                        }
                        _ = status_timer.tick() => {
                            if self.handler.is_restarting_remote_device()
                                && last_recv_time.elapsed() >= RESTART_REMOTE_DEVICE_NO_DATA_TIMEOUT
                            {
                                self.handler.msgbox("restarting-show", "Restarting remote device", "Connection in progress. Please wait.", "");
                                break;
                            }
                            if port_refused() && self.legacy_approval_session() {
                                peer_gone = true;
                                self.offer_manual_reconnect();
                                break;
                            }
                            peer_gone = peer_stopped();
                            if peer_gone {
                                log::info!("Peer stopped answering, reconnecting");
                                #[cfg(feature = "flutter")]
                                self.handler.msgbox("restarting-show", "Connecting...", "Connection in progress. Please wait.", "");
                                // Sciter knows no `restarting-show` and would show a dialog that
                                // waits for a click, where the timeout this arrives ahead of is
                                // retryable and reconnects on its own. Keep that message for it.
                                #[cfg(not(feature = "flutter"))]
                                self.handler.msgbox("error", "Connection Error", "Timeout", "");
                                break;
                            }
                            let elapsed = fps_instant.elapsed().as_millis();
                            // The timer already throttles to one second. Ignore the immediate
                            // first tick, but don't lose a whole sample to 999 ms of jitter.
                            if elapsed < 500 {
                                continue;
                            }
                            fps_instant = Instant::now();
                            let mut speed = self.data_count.swap(0, Ordering::Relaxed);
                            speed = (speed as u128 * 1000 / elapsed) as usize;
                            let speed = format!("{:.2}kB/s", speed as f32 / 1024 as f32);

                            let mut fps = HashMap::with_capacity(self.video_threads.len());
                            let mut frame_sizes = HashMap::new();
                            let mut frame_times = HashMap::new();
                            for (&display, thread) in &self.video_threads {
                                let mut stats = thread.frame_stats.write().unwrap();
                                let count = std::mem::take(&mut stats.count) as u128;
                                fps.insert(display, ((count * 1000 + elapsed / 2) / elapsed) as i32);
                                // A new format can reach the network thread before its first decoded frame.
                                if let Some(sample) = stats.times.take().filter(|_| stats.codec == Some(self.video_format)) {
                                    frame_times.insert(display, sample);
                                }
                                let (width, height) = stats.size;
                                if width > 0 && height > 0 {
                                    frame_sizes.insert(display, (width, height));
                                }
                            }
                            dispatch!(self.fps_control(direct, &fps, &mut peer));
                            if !frame_times.is_empty() && crate::common::media_timing::trace_enabled() {
                                log::info!("video receive p95 round={} displays={frame_times:?} cap={:?} adaptive={} submitted_fps={fps:?} traffic={speed}",
                                    round,
                                    self.last_auto_fps, self.last_adaptive);
                            }
                            let chroma = self.chroma.read().unwrap().clone();
                            let chroma = match chroma {
                                Some(Chroma::I444) => "4:4:4",
                                Some(Chroma::I420) => "4:2:0",
                                None => "-",
                            };
                            let chroma = Some(chroma.to_string());
                            let codec_format = if self.video_format == CodecFormat::Unknown {
                                None
                            } else {
                                Some(self.video_format.clone())
                            };
                            self.handler.update_quality_status(QualityStatus {
                                speed: Some(speed),
                                fps,
                                frame_sizes: Some(frame_sizes),
                                frame_times: Some(frame_times),
                                auto_fps: self.last_auto_fps.filter(|_| self.last_adaptive),
                                auto_limit: if self.last_adaptive {
                                    self.adaptive.limit_reason(self.last_auto_fps)
                                } else {
                                    None
                                },
                                chroma,
                                codec_format,
                                ..Default::default()
                            });
                        }
                    }
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                self.revoke_clipboard_writes();
                log::debug!("Exit io_loop of id={}", self.handler.get_id());
                if self.voice_call.close()
                    && self
                        .handler
                        .connection_round_state
                        .lock()
                        .unwrap()
                        .is_current_connected(round)
                {
                    self.handler.on_voice_call_closed("");
                }
                if interrupted && !cancel.is_cancelled() {
                    if port_refused() && self.legacy_approval_session() {
                        self.offer_manual_reconnect();
                    } else {
                        self.handler
                            .msgbox("error", "Connection Error", "Timeout", "");
                    }
                }
                if kcp.is_some() && !interrupted {
                    // Attempted rather than skipped even here: if the loss was one-way the peer
                    // does get it, and drops its side instead of waiting out its own timeout.
                    if peer_gone {
                        peer.set_send_timeout(KCP_CLOSE_REASON_GONE_DEADLINE.as_millis() as u64);
                    }
                    // Send the close reason if it hasn't been sent yet, as KCP cannot detect the socket close event.
                    self.send_close_reason(&mut peer, "kcp").await;
                    // KCP does not send messages immediately, so wait to ensure the last message is sent.
                    // 1ms works in my test, but 30ms is more reliable.
                    tokio::time::sleep(KCP_CLOSE_REASON_FLUSH_DELAY).await;
                }
                None
            }
            Err(err) => Some(err),
        };
        // A click in the error dialog can start the next round immediately.
        self.handle_disconnected(round);
        if let Some(err) = start_error.filter(|_| !cancel.is_cancelled()) {
            let manual = client::manual_retry_for_start_error(&err)
                && !self.handler.is_restarting_remote_device();
            let text = Client::start_error(err).to_string();
            if manual {
                log::error!("Connection failed: {text}");
                self.handler
                    .msgbox("error-manual-reconnect", "Connection Error", &text, "");
            } else {
                self.handler.on_establish_connection_error(text);
            }
        }
        #[cfg(target_os = "android")]
        for job in &mut self.write_jobs {
            if let Err(error) = job.cancel_document().await {
                const CLEANUP_ERROR_LOG_INTERVAL: Duration = Duration::from_secs(60);
                hbb_common::throttled_log!(
                    CLEANUP_ERROR_LOG_INTERVAL,
                    warn,
                    "Failed to clean up document transfer {} on disconnect: {}",
                    job.id(),
                    error
                );
            }
        }
    }

    // Before 1.5.4 the peer could drop a queued CloseReason on WebRTC or
    // KCP. A reset alone cannot tell us who closed it. In an explicit
    // approval session, do not send a new prompt without another click.
    fn legacy_approval_session(&self) -> bool {
        let lc = self.handler.lc.read().unwrap();
        self.is_connected
            && lc.conn_type == ConnType::DEFAULT_CONN
            && lc.skips_saved_password()
            && !lc.is_restarting_remote_device()
            && (1..hbb_common::get_version_number("1.5.4")).contains(&lc.version)
    }

    fn offer_manual_reconnect(&self) {
        log::info!("Legacy approved session transport closed, waiting for manual reconnect");
        self.handler.msgbox(
            "error-manual-reconnect",
            "Connection Error",
            "Disconnected",
            "",
        );
    }

    fn handle_disconnected(&self, round: u32) {
        // set_disconnected_ok is used to check if new connection round is started.
        let _set_disconnected_ok = self
            .handler
            .connection_round_state
            .lock()
            .unwrap()
            .set_disconnected(round);

        #[cfg(not(target_os = "ios"))]
        if self.handler.is_default() && _set_disconnected_ok {
            // Other sessions may keep the listener running after this one disconnects.
            #[cfg(feature = "flutter")]
            crate::flutter::update_text_clipboard_required();
            #[cfg(all(feature = "flutter", feature = "unix-file-copy-paste"))]
            crate::flutter::update_file_clipboard_required();
            Client::try_stop_clipboard();
        }

        // Windows and Linux FUSE check the owning connection ID even when
        // the next round has already registered its clipboard.
        #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
        if cfg!(any(target_os = "windows", target_os = "linux")) || _set_disconnected_ok {
            self.clear_file_clipboard();
        }
    }

    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    fn clear_file_clipboard(&self) {
        if self.client_conn_id != 0 {
            crate::clipboard::try_empty_clipboard_files(ClipboardSide::Client, self.client_conn_id);
        }
    }

    fn can_exchange_text_clipboard(&self) -> bool {
        self.is_connected && self.handler.is_text_clipboard_required() && self.is_active_round()
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn revoke_clipboard_writes(&self) {
        let mut state = self.handler.connection_round_state.lock().unwrap();
        if state.is_current_connected(self.round) {
            state.clipboard_writes.revoke();
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn receive_clipboard(&mut self, items: Vec<Clipboard>) {
        let ticket = {
            let mut state = self.handler.connection_round_state.lock().unwrap();
            if !state.is_current_connected(self.round) {
                return;
            }
            state.clipboard_writes.ticket()
        };
        // A local toggle can race the original receive check. Read it after
        // taking the ticket, without holding the round lock.
        if self.handler.is_text_clipboard_required() {
            self.initial_clipboard_pending = false;
            update_session_clipboard(items, ClipboardSide::Client, ticket);
        }
    }

    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    fn can_exchange_clipboard_files(&self) -> bool {
        self.is_connected
            && self.is_active_round()
            && self.client_conn_id != 0
            && self.handler.is_default()
            && self.handler.is_file_clipboard_required()
    }

    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    async fn handle_local_clipboard_msg(
        &mut self,
        peer: &mut Stream,
        clip: clipboard::ClipboardFile,
    ) {
        if !self.can_exchange_clipboard_files() {
            return;
        }
        if let clipboard::ClipboardFile::NotifyCallback {
            r#type,
            title,
            text,
        } = clip
        {
            self.handler.msgbox(&r#type, &title, &text, "");
            return;
        }
        if matches!(&clip, clipboard::ClipboardFile::FormatList { .. }) {
            self.initial_clipboard_pending = false;
        }
        allow_err!(peer.send(&crate::clipboard_file::clip_2_msg(clip)).await);
    }

    async fn send_feedback(&mut self, peer: &mut Stream, message: Message) -> bool {
        if let Err(err) = peer.send(&message).await {
            self.sent_close_reason = true; // Never append to a partially written frame.
            self.handler.on_establish_connection_error(err.to_string());
            return false;
        }
        true
    }

    async fn send_file_action(
        &mut self,
        peer: &mut Stream,
        id: i32,
        file_num: i32,
        action: FileAction,
    ) -> bool {
        let mut message = Message::new();
        message.set_file_action(action);
        if let Err(err) = peer.send(&message).await {
            self.handle_job_status(id, file_num, Some(err.to_string()));
            return false;
        }
        true
    }

    #[cfg(windows)]
    async fn print_received_job(mut job: fs::TransferJob) {
        let id = job.id;
        let printer = job.printer_name.take();
        match job.get_buf_data().await {
            Ok(Some(data)) => {
                // The spooler can block while the printer is offline.
                std::thread::spawn(move || {
                    if let Err(err) = crate::platform::send_raw_data_to_printer(printer, data) {
                        log::error!("Print job {id} failed: {err}");
                    }
                });
            }
            Ok(None) => log::error!("Print job {id} has no data"),
            Err(err) => log::error!("Failed to read print job {id}: {err}"),
        }
    }

    fn handle_job_status(&mut self, id: i32, file_num: i32, err: Option<String>) {
        if let Some(err) = err {
            // A batch failure is final, even during progress throttling.
            self.remove_jobs.remove(&id);
            self.handler.job_error(id, err, file_num);
            return;
        }
        if let Some(job) = self.remove_jobs.get_mut(&id) {
            let next = file_num.saturating_add(1) as usize;
            if let Some(entry) = job.files.get(next) {
                if job.no_confirm {
                    let path = format!("{}{}{}", job.path, job.sep, entry.name);
                    let _ = self.sender.send(Data::RemoveFile((id, path, next as i32, job.is_remote)));
                    if job.last_update_job_status.elapsed() < Duration::from_secs(1) {
                        return;
                    }
                    job.last_update_job_status = Instant::now();
                }
            } else {
                self.remove_jobs.remove(&id);
            }
        }
        self.handler.job_done(id, file_num);
    }

    async fn send_close_reason(&mut self, peer: &mut Stream, reason: &str) {
        if self.sent_close_reason {
            return;
        }
        let mut misc = Misc::new();
        misc.set_close_reason(reason.to_owned());
        let mut msg = Message::new();
        msg.set_misc(misc);
        allow_err!(hbb_common::timeout(2000, peer.send(&msg)).await);
        self.sent_close_reason = true;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn start_initial_clipboard_sync(&mut self) {
        let peer_info = {
            let lc = self.handler.lc.read().unwrap();
            lc.peer_info
                .as_ref()
                .map(|pi| (pi.version.clone(), pi.platform.clone()))
        };
        let Some((peer_version, peer_platform)) = peer_info else {
            log::error!("Cannot start initial clipboard sync without peer information");
            return;
        };

        self.initial_clipboard_pending = true;
        let sender = self.sender.clone();
        let permission_config = self.handler.get_permission_config();
        // Clipboard access and encoding must not block the connection loop.
        let read_clipboard = move || {
            // Capture after readiness, before reading; later changes invalidate this snapshot.
            let generation = clipboard_listener::current_generation();
            let msg_out = if permission_config.is_text_clipboard_required() {
                crate::clipboard::get_current_clipboard_msg(
                    &peer_version,
                    &peer_platform,
                    crate::clipboard::ClipboardSide::Client,
                )
            } else {
                None
            };
            let msg_out = msg_out.filter(|_| permission_config.is_text_clipboard_required());
            // Empty or failed reads must also finish the pending initial-sync attempt.
            if let Err(err) = sender.send(Data::InitialClipboard(generation, msg_out)) {
                log::debug!("Failed to send initial clipboard result: {}", err);
            }
        };
        #[cfg(target_os = "linux")]
        self.spawn_initial_clipboard_read_after_ready(read_clipboard);
        #[cfg(not(target_os = "linux"))]
        tokio::task::spawn_blocking(read_clipboard);
    }

    // Linux listener creation returns before X11/Wayland has subscribed to changes.
    // Capture after readiness so changes during the read can invalidate the snapshot.
    // A separate task keeps a stalled backend from blocking the connection loop.
    #[cfg(target_os = "linux")]
    fn spawn_initial_clipboard_read_after_ready(&self, read_clipboard: impl FnOnce() + Send + 'static) {
        // Initial-sync wait budget, not a protocol-defined startup deadline.
        const CLIPBOARD_READY_TIMEOUT: Duration = Duration::from_secs(5);

        let sender = self.sender.clone();
        tokio::spawn(async move {
            let ready = tokio::select! {
                result = time::timeout(CLIPBOARD_READY_TIMEOUT, clipboard_listener::wait_for_ready()) => {
                    match result {
                        Ok(ready) => ready,
                        Err(err) => Err(err.into()),
                    }
                }
                _ = sender.closed() => return,
            };
            if let Err(err) = ready {
                log::error!(
                    "Failed to wait for clipboard listener readiness (limit {:?}): {}",
                    CLIPBOARD_READY_TIMEOUT,
                    err,
                );
                let generation = clipboard_listener::current_generation();
                if let Err(err) = sender.send(Data::InitialClipboard(generation, None)) {
                    log::debug!("Failed to send initial clipboard result: {}", err);
                }
                return;
            }
            tokio::task::spawn_blocking(read_clipboard);
        });
    }

    async fn handle_msg_from_ui(&mut self, data: Data, peer: &mut Stream) -> bool {
        let queued = match &data {
            Data::TimedInput(_, at) => Some(*at),
            _ => None,
        };
        match data {
            Data::Close => {
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                self.revoke_clipboard_writes();
                self.send_close_reason(peer, "").await;
                if peer.is_webrtc() {
                    // Stop accepting local clipboard events during the final drain.
                    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                    clipboard::remove_channel_by_conn_id(self.client_conn_id);
                    // The next round also loads the saved transfer jobs as soon as it logs in.
                    // The wait discards what arrives, so the jobs no longer change after this.
                    allow_err!(self.sync_jobs_status_to_local());
                    // Makes the save on exit a no-op, so it cannot write these jobs over what a
                    // newer round saved in the meantime.
                    self.is_connected = false;
                    // Dropping the stream can discard the queued reason, and then the controlled
                    // side keeps this session for a password-free reconnect. It closes once it
                    // has read the reason.
                    let _ = tokio::time::timeout(Duration::from_secs(1), async {
                        while let Some(Ok(_)) = peer.next().await {}
                    })
                    .await;
                }
                return false;
            }
            Data::Login((os_username, os_password, password, remember)) => {
                self.handler
                    .handle_login_from_ui(
                        os_username,
                        os_password,
                        password,
                        remember,
                        &mut self.trusted_device,
                        peer,
                    )
                    .await;
            }
            #[cfg(all(target_os = "windows", not(feature = "flutter")))]
            Data::ToggleClipboardFile => {
                self.check_clipboard_file_context();
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            Data::InitialClipboard(generation, msg) => {
                // A live update supersedes any initial snapshot still being prepared.
                if !self.initial_clipboard_pending {
                    return true;
                }
                self.initial_clipboard_pending = false;
                if !self.can_exchange_text_clipboard() {
                    return true;
                }
                if generation != clipboard_listener::current_generation() {
                    // A clipboard change or listener restart can invalidate the snapshot
                    // without sending a live update that supersedes it.
                    drop(msg);
                    self.start_initial_clipboard_sync();
                    return true;
                }
                if let Some(msg) = msg {
                    allow_err!(peer.send(&msg).await);
                }
            }
            Data::Message(msg) | Data::TimedInput(msg, _) => {
                let msg = self.trusted_device.outgoing(msg);
                match &msg.union {
                    // A pending update may have crossed a local or remote permission change.
                    Some(message::Union::Clipboard(_) | message::Union::MultiClipboards(_))
                        if !self.can_exchange_text_clipboard() =>
                    {
                        return true;
                    }
                    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                    Some(message::Union::Cliprdr(_)) if !self.can_exchange_clipboard_files() => {
                        return true;
                    }
                    #[cfg(not(any(target_os = "windows", feature = "unix-file-copy-paste")))]
                    Some(message::Union::Cliprdr(_)) => return true,
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    Some(message::Union::Clipboard(_)) | Some(message::Union::MultiClipboards(_)) => {
                        self.initial_clipboard_pending = false;
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    Some(message::Union::Cliprdr(clip))
                        if matches!(clip.union.as_ref(), Some(cliprdr::Union::FormatList(_))) =>
                    {
                        self.initial_clipboard_pending = false;
                    }
                    Some(message::Union::Misc(misc)) => match misc.union {
                        Some(misc::Union::Option(ref option)) => {
                            use option_message::BoolOption::Yes;
                            if option.disable_keyboard.enum_value() == Ok(Yes)
                                || option.privacy_mode.enum_value() == Ok(Yes)
                            {
                                self.peer_info.cancel_virtual_display_adds();
                            }
                            #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                            if option.enable_file_transfer.enum_value()
                                == Ok(option_message::BoolOption::No)
                            {
                                self.clear_file_clipboard();
                            }
                            if option.custom_fps > 0 {
                                self.last_auto_fps = None;
                                self.last_adaptive = false;
                                self.adaptive.reset();
                            }
                        }
                        Some(misc::Union::ToggleVirtualDisplay(ref toggle)) => {
                            let event = virtual_display::Event::Toggle(toggle.display, toggle.on);
                            if toggle.on {
                                return self.send_virtual_display_add(event, peer).await;
                            }
                            if !matches!(
                                self.virtual_display_event(event),
                                virtual_display::Action::Send(_)
                            ) {
                                return true;
                            }
                        }
                        Some(misc::Union::TogglePrivacyMode(ref toggle)) if toggle.on => {
                            self.peer_info.cancel_virtual_display_adds();
                        }
                        Some(misc::Union::RefreshVideo(_)) => {
                            for thread in self.video_threads.values_mut() {
                                thread.expect_key_frame();
                            }
                        }
                        Some(misc::Union::RefreshVideoDisplay(display)) => {
                            if let Some(v) = self.video_threads.get_mut(&(display as usize)) {
                                v.expect_key_frame();
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                let write_started = queued.map(|at| (at, std::time::Instant::now()));
                let sent = peer.send(&msg).await;
                if sent.is_ok()
                    && self.video_threads.len() == 1
                    && (queued.is_some() || is_video_input(&msg))
                {
                    if let Some(thread) = self.video_threads.values().next() {
                        let now = std::time::Instant::now();
                        let mut stats = thread.frame_stats.write().unwrap();
                        if let Some((queued, started)) = write_started {
                            stats.times.input_write(queued, started, now);
                        }
                        if is_video_input(&msg) {
                            stats.times.mark_input(now);
                        }
                    }
                }
                if sent.is_ok() {
                    if let Some(message::Union::Misc(misc)) = msg.union {
                        if let Some(misc::Union::CaptureDisplays(selection)) = misc.union {
                            // Only an explicit complete set identifies unused decoders.
                            // Additive requests can come from a second window.
                            self.display_set = if selection.add.is_empty()
                                && selection.sub.is_empty()
                                && !selection.set.is_empty()
                                && selection.set.iter().all(|d| *d >= 0)
                            {
                                Some(DisplaySelection {
                                    displays: selection.set,
                                    since: std::time::Instant::now(),
                                })
                            } else {
                                None
                            };
                        }
                    }
                }
                if let Err(error) = sent {
                    self.sent_close_reason = true; // A failed frame may be incomplete.
                    let reset = error.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                        )
                    });
                    if reset && !peer.webrtc_disconnected() && self.legacy_approval_session() {
                        self.offer_manual_reconnect();
                    } else {
                        self.handler
                            .on_establish_connection_error(error.to_string());
                    }
                    return false;
                }
            }
            Data::SendFiles((id, r#type, path, to, file_num, include_hidden, is_remote)) => {
                if self.unconfirmed_uploads.contains_key(&id) {
                    return true;
                }
                log::info!("send files, is remote {}", is_remote);
                let od = can_enable_overwrite_detection(self.handler.lc.read().unwrap().version);
                if is_remote {
                    log::debug!("New download job {id}");
                    let destination = match r#type {
                        fs::JobType::Generic => {
                            if let Err(err) = fs::download::validate_download_name(
                                &path,
                                self.handler.peer_platform() == "Windows",
                            ) {
                                self.handle_job_status(id, -1, Some(err.to_string()));
                                return true;
                            }
                            fs::DataSource::FilePath(PathBuf::from(&to))
                        }
                        fs::JobType::Printer => {
                            fs::DataSource::MemoryCursor(std::io::Cursor::new(Vec::new()))
                        }
                    };
                    let mut job = fs::TransferJob::new_write(
                        id,
                        r#type,
                        path.clone(),
                        destination,
                        file_num,
                        include_hidden,
                        is_remote,
                        od,
                    );
                    let request = fs::new_send(id, r#type, path, file_num, include_hidden);
                    if r#type == fs::JobType::Printer {
                        if let Err(err) = peer.send(&request).await {
                            log::error!("Failed to request print job {id}: {err}");
                            return true;
                        }
                        job.printer_name = Some(to);
                        self.write_jobs.push(job);
                    } else {
                        // The watchdog may interrupt the send. Keep the download resumable.
                        self.write_jobs.push(job);
                        allow_err!(peer.send(&request).await);
                    }
                } else {
                    #[cfg(target_os = "android")]
                    let result = {
                        let source = fs::DataSource::FilePath(PathBuf::from(&path));
                        let destination = to.clone();
                        let read = move || {
                            fs::TransferJob::new_read(
                                id,
                                r#type,
                                destination,
                                source,
                                file_num,
                                include_hidden,
                                is_remote,
                                od,
                            )
                        };
                        if fs::android::is_path(path.as_ref()) {
                            tokio::task::spawn_blocking(read)
                                .await
                                .map_err(hbb_common::anyhow::Error::from)
                                .and_then(|result| result)
                        } else {
                            read()
                        }
                    };
                    #[cfg(not(target_os = "android"))]
                    let result = fs::TransferJob::new_read(
                        id,
                        r#type,
                        to.clone(),
                        fs::DataSource::FilePath(PathBuf::from(&path)),
                        file_num,
                        include_hidden,
                        is_remote,
                        od,
                    );
                    match result {
                        Err(err) => {
                            self.handle_job_status(id, -1, Some(err.to_string()));
                        }
                        Ok(job) => {
                            log::debug!("New upload job {id}, {} files", job.files().len());
                            self.handler.update_folder_files(
                                job.id(),
                                job.files(),
                                path,
                                !is_remote,
                                true,
                            );
                            #[cfg(not(windows))]
                            let files = job.files().clone();
                            #[cfg(windows)]
                            let mut files = job.files().clone();
                            #[cfg(windows)]
                            if self.handler.peer_platform() != "Windows" {
                                // peer is not windows, need transform \ to /
                                fs::transform_windows_path(&mut files);
                            }
                            let total_size = job.total_size();
                            self.read_jobs.push(job);
                            allow_err!(
                                peer.send(&fs::new_receive(id, to, file_num, files, total_size))
                                    .await
                            );
                        }
                    }
                }
            }
            Data::AddJob((id, r#type, path, to, file_num, include_hidden, is_remote)) => {
                let mut expected_entry = None;
                if r#type == fs::JobType::Generic {
                    let (remote, local) = if is_remote { (&path, &to) } else { (&to, &path) };
                    let key = (
                        is_remote,
                        file_num,
                        include_hidden,
                        remote.as_str(),
                        local.as_str(),
                    );
                    let mut refused = self.rejected_restores.iter().any(|v| restore_key(v) == key);
                    let pending = &mut self.pending_restores;
                    if let Some(index) = pending.iter().position(|v| restore_key(v) == key) {
                        let saved = pending.remove(index);
                        if ambiguous_restore(&saved, pending) {
                            // Refuse all identical requests only after a callback can report the
                            // error. A disconnect before that must keep every checkpoint intact.
                            pending.retain(|v| restore_key(v) != key);
                            self.rejected_restores.push(saved);
                            refused = true;
                        } else {
                            expected_entry = saved.entry_name;
                        }
                    }
                    if refused {
                        self.handle_job_status(id, -1, Some(fs::TRANSFER_LIST_CHANGED.into()));
                        return true;
                    }
                }
                let od = can_enable_overwrite_detection(self.handler.lc.read().unwrap().version);
                if is_remote {
                    log::debug!("Pending download job {id}");
                    let mut job = fs::TransferJob::new_write(
                        id,
                        r#type,
                        path.clone(),
                        fs::DataSource::FilePath(PathBuf::from(&to)),
                        file_num,
                        include_hidden,
                        is_remote,
                        od,
                    );
                    if let Err(err) = job.restore_entry(expected_entry) {
                        self.handle_job_status(id, -1, Some(err.to_string()));
                        return true;
                    }
                    job.is_last_job = true;
                    self.write_jobs.push(job);
                } else {
                    #[cfg(target_os = "android")]
                    let result = {
                        let source = fs::DataSource::FilePath(PathBuf::from(&path));
                        let destination = to.clone();
                        let read = move || {
                            fs::TransferJob::new_read(
                                id,
                                r#type,
                                destination,
                                source,
                                file_num,
                                include_hidden,
                                is_remote,
                                od,
                            )
                        };
                        if fs::android::is_path(path.as_ref()) {
                            tokio::task::spawn_blocking(read)
                                .await
                                .map_err(hbb_common::anyhow::Error::from)
                                .and_then(|result| result)
                        } else {
                            read()
                        }
                    };
                    #[cfg(not(target_os = "android"))]
                    let result = fs::TransferJob::new_read(
                        id,
                        r#type,
                        to.clone(),
                        fs::DataSource::FilePath(PathBuf::from(&path)),
                        file_num,
                        include_hidden,
                        is_remote,
                        od,
                    );
                    match result {
                        Err(err) => {
                            self.handle_job_status(id, -1, Some(err.to_string()));
                        }
                        Ok(mut job) => {
                            if let Err(err) = job.restore_entry(expected_entry) {
                                self.handle_job_status(id, -1, Some(err.to_string()));
                                return true;
                            }
                            log::debug!("Pending upload job {id}, {} files", job.files().len());
                            self.handler.update_folder_files(
                                job.id(),
                                job.files(),
                                path,
                                !is_remote,
                                true,
                            );
                            job.is_last_job = true;
                            self.read_jobs.push(job);
                        }
                    }
                }
            }
            Data::ResumeJob((id, is_remote)) => {
                if is_remote {
                    if let Some(job) = get_job(id, &mut self.write_jobs) {
                        job.is_last_job = false;
                        job.is_resume = true;
                        allow_err!(
                            peer.send(&fs::new_send(
                                id,
                                fs::JobType::Generic,
                                job.remote.clone(),
                                job.file_num,
                                job.show_hidden
                            ))
                            .await
                        );
                    }
                } else {
                    if let Some(job) = get_job(id, &mut self.read_jobs) {
                        match &job.data_source {
                            fs::DataSource::FilePath(_p) => {
                                job.is_last_job = false;
                                job.is_resume = true;
                                job.set_finished_size_on_resume();
                                #[cfg(not(windows))]
                                let files = job.files().clone();
                                #[cfg(windows)]
                                let mut files = job.files().clone();
                                #[cfg(windows)]
                                if self.handler.peer_platform() != "Windows" {
                                    // peer is not windows, need transform \ to /
                                    fs::transform_windows_path(&mut files);
                                }
                                allow_err!(
                                    peer.send(&fs::new_receive(
                                        id,
                                        job.remote.clone(),
                                        job.file_num,
                                        files,
                                        job.total_size(),
                                    ))
                                    .await
                                );
                            }
                            fs::DataSource::MemoryCursor(_) => {
                                // unreachable!()
                                log::error!("Resume job with memory cursor");
                            }
                        }
                    }
                }
            }
            Data::SetNoConfirm(id) => {
                if let Some(job) = self.remove_jobs.get_mut(&id) {
                    job.no_confirm = true;
                }
            }
            Data::ConfirmDeleteFiles((id, file_num)) => {
                if let Some(job) = self.remove_jobs.get_mut(&id) {
                    let i = file_num as usize;
                    if i < job.files.len() {
                        self.handler.ui_handler.confirm_delete_files(
                            id,
                            file_num,
                            job.files[i].name.clone(),
                        );
                    }
                }
            }
            Data::SetConfirmOverrideFile((id, file_num, need_override, remember, is_upload)) => {
                let jobs = if is_upload {
                    &mut self.read_jobs
                } else {
                    &mut self.write_jobs
                };
                if let Some(job) = fs::get_job(id, jobs) {
                    let req = file_confirmation(id, file_num, need_override.then_some(0));
                    if is_upload {
                        if !job.confirm(&req).await {
                            return true;
                        }
                    } else {
                        job.confirm(&req).await;
                        allow_err!(peer.send(&new_send_confirm(req)).await);
                    }
                    if remember {
                        job.set_overwrite_strategy(Some(need_override));
                    }
                }
            }
            Data::RemoveDirAll((id, path, is_remote, include_hidden)) => {
                let sep = self.handler.get_path_sep(is_remote);
                if is_remote {
                    let mut file_action = FileAction::new();
                    file_action.set_all_files(ReadAllFiles {
                        id,
                        path: path.clone(),
                        include_hidden,
                        ..Default::default()
                    });
                    // Flutter handles the entire response and owns the confirmation loop.
                    if self.send_file_action(peer, id, -1, file_action).await
                        && !cfg!(feature = "flutter")
                    {
                        self.remove_jobs
                            .insert(id, RemoveJob::new(Vec::new(), path, sep, is_remote));
                    }
                } else {
                    let dir = path.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        fs::files_for_removal(&dir, include_hidden)
                    })
                    .await
                    .map_err(hbb_common::anyhow::Error::from)
                    .and_then(|result| result);
                    match result {
                        Ok(entries) => {
                            self.handler.update_folder_files(
                                id,
                                &entries,
                                path.clone(),
                                !is_remote,
                                false,
                            );
                        if !cfg!(feature = "flutter") && !entries.is_empty() {
                                self.remove_jobs
                                    .insert(id, RemoveJob::new(entries, path, sep, is_remote));
                            }
                        }
                        Err(err) => {
                            self.handle_job_status(id, -1, Some(err.to_string()));
                        }
                    }
                }
            }
            Data::CancelJob(id) => {
                self.cancel_transfer_job(id, peer).await;
            }
            Data::RemoveDir((id, path, is_remote)) => {
                self.remove_jobs.remove(&id);
                if !is_remote {
                    let result = tokio::task::spawn_blocking(move || {
                        fs::remove_all_empty_dir(std::path::Path::new(&path))
                    })
                    .await
                    .map_err(hbb_common::anyhow::Error::from)
                    .and_then(|result| result);
                    self.handle_job_status(id, 0, result.err().map(|err| err.to_string()));
                    return true;
                }
                let mut file_action = FileAction::new();
                file_action.set_remove_dir(FileRemoveDir {
                    id,
                    path,
                    recursive: true,
                    ..Default::default()
                });
                self.send_file_action(peer, id, 0, file_action).await;
            }
            Data::RemoveFile((id, path, file_num, is_remote)) => {
                if is_remote {
                    let mut file_action = FileAction::new();
                    file_action.set_remove_file(FileRemoveFile {
                        id,
                        path,
                        file_num,
                        ..Default::default()
                    });
                    self.send_file_action(peer, id, file_num, file_action).await;
                } else {
                    #[cfg(target_os = "android")]
                    let result = if fs::android::is_path(path.as_ref()) {
                        tokio::task::spawn_blocking(move || fs::remove_file(&path))
                            .await
                            .map_err(hbb_common::anyhow::Error::from)
                            .and_then(|result| result)
                    } else {
                        fs::remove_file(&path)
                    };
                    #[cfg(not(target_os = "android"))]
                    let result = fs::remove_file(&path);
                    match result {
                        Err(err) => {
                            self.handle_job_status(id, file_num, Some(err.to_string()));
                        }
                        Ok(()) => {
                            self.handle_job_status(id, file_num, None);
                        }
                    }
                }
            }
            Data::CreateDir((id, path, is_remote)) => {
                if is_remote {
                    let mut file_action = FileAction::new();
                    file_action.set_create(FileDirCreate {
                        id,
                        path,
                        ..Default::default()
                    });
                    self.send_file_action(peer, id, -1, file_action).await;
                } else {
                    #[cfg(target_os = "android")]
                    let result = if fs::android::is_path(path.as_ref()) {
                        tokio::task::spawn_blocking(move || fs::create_dir(&path))
                            .await
                            .map_err(hbb_common::anyhow::Error::from)
                            .and_then(|result| result)
                    } else {
                        fs::create_dir(&path)
                    };
                    #[cfg(not(target_os = "android"))]
                    let result = fs::create_dir(&path);
                    match result {
                        Err(err) => {
                            self.handle_job_status(id, -1, Some(err.to_string()));
                        }
                        Ok(()) => {
                            self.handle_job_status(id, -1, None);
                        }
                    }
                }
            }
            Data::RenameFile((id, path, new_name, is_remote)) => {
                if is_remote {
                    let mut file_action = FileAction::new();
                    file_action.set_rename(FileRename {
                        id,
                        path,
                        new_name,
                        ..Default::default()
                    });
                    self.send_file_action(peer, id, -1, file_action).await;
                } else {
                    #[cfg(target_os = "android")]
                    let err = if fs::android::is_path(path.as_ref()) {
                        tokio::task::spawn_blocking(move || fs::rename_file(&path, &new_name))
                            .await
                            .map_err(hbb_common::anyhow::Error::from)
                            .and_then(|result| result)
                    } else {
                        fs::rename_file(&path, &new_name)
                    }
                    .err()
                    .map(|e| e.to_string());
                    #[cfg(not(target_os = "android"))]
                    let err = fs::rename_file(&path, &new_name)
                        .err()
                        .map(|e| e.to_string());
                    self.handle_job_status(id, -1, err);
                }
            }
            Data::RecordScreen(start) => {
                self.update_record_state(|lc| lc.record_state = start);
            }
            Data::ElevateDirect => {
                let mut request = ElevationRequest::new();
                request.set_direct(true);
                let mut misc = Misc::new();
                misc.set_elevation_request(request);
                let mut msg = Message::new();
                msg.set_misc(misc);
                allow_err!(peer.send(&msg).await);
                self.elevation_requested = true;
            }
            Data::ElevateWithLogon(username, password) => {
                let mut request = ElevationRequest::new();
                request.set_logon(ElevationRequestWithLogon {
                    username,
                    password,
                    ..Default::default()
                });
                let mut misc = Misc::new();
                misc.set_elevation_request(request);
                let mut msg = Message::new();
                msg.set_misc(misc);
                allow_err!(peer.send(&msg).await);
                self.elevation_requested = true;
            }
            Data::NewVoiceCall => {
                let msg = new_voice_call_request(true);
                if self.handler.is_file_transfer()
                    || self.handler.is_port_forward()
                    || self.handler.is_terminal()
                    || self
                        .voice_call
                        .invite(msg.voice_call_request().req_timestamp)
                        .is_none()
                {
                    return true;
                }
                if !self.send_feedback(peer, msg).await {
                    return false;
                }
                self.handler.on_voice_call_waiting();
            }
            Data::CloseVoiceCall => {
                if self.voice_call.close() {
                    self.handler.on_voice_call_closed("");
                    allow_err!(peer.send(&new_voice_call_request(false)).await);
                }
            }
            Data::RecoverVideo(display) => {
                // A frame that arrived while this request was queued may have
                // already restored the picture or repaired the decoder.
                if let Some(thread) = self.video_threads.get_mut(&display) {
                    if thread.video_queue.take_refresh_request() {
                        thread.fps_control.reset_history();
                        thread.fps_control.last_refresh_instant = Some(Instant::now());
                        let msg = self.handler.refresh_video_message(display);
                        allow_err!(peer.send(&msg).await);
                    }
                }
            }
            #[cfg(feature = "vram")]
            Data::D3dRenderChanged => {
                if matches!(self.video_format, CodecFormat::H264 | CodecFormat::H265) {
                    self.handler.use_texture_render_changed();
                } else {
                    self.handler.update_supported_decodings();
                }
            }
            Data::ResetDecoder(display) => {
                for (&index, thread) in &self.video_threads {
                    if (display.is_none() || display == Some(index))
                        && thread.video_queue.reset_decoder_on_key()
                    {
                        self.handler.send(Data::RecoverVideo(index));
                    }
                }
            }
            Data::TakeScreenshot((display, sid)) => {
                let mut msg = Message::new();
                msg.set_screenshot_request(ScreenshotRequest {
                    display,
                    sid,
                    ..Default::default()
                });
                allow_err!(peer.send(&msg).await);
            }
            _ => {}
        }
        true
    }

    #[inline]
    async fn send_next_upload(&mut self, peer: &mut Stream) -> hbb_common::ResultType<()> {
        let Some(event) = fs::next_read_event(&mut self.read_jobs).await else {
            return Ok(());
        };
        let mut awaiting_confirmation = None;
        if let fs::ReadEvent::Finished {
            job,
            file_num,
            error,
        } = &event
        {
            self.last_update_jobs_status.1.remove(&job.id());
            if let Some(error) = error {
                self.handle_job_status(job.id(), *file_num, Some(error.clone()));
            } else if job.r#type == fs::JobType::Generic {
                let mut meta = job.gen_meta();
                meta.paused = true;
                self.unconfirmed_uploads.insert(job.id(), meta);
                awaiting_confirmation = Some((job.id(), *file_num, job.finished_size()));
            }
        }
        self.file_activity.send(peer, event).await?;
        if let Some((id, count, size)) = awaiting_confirmation {
            // The batch cursor is one past the last progress index. Only the
            // receiver's reply can complete the upload.
            self.handler.job_progress(id, count, 0., size as f64);
        }
        Ok(())
    }

    fn update_job_status(
        job: &fs::TransferJob,
        elapsed: i32,
        last_update_jobs_status: &mut (Instant, HashMap<i32, u64>),
        handler: &Session<T>,
    ) {
        if elapsed <= 0 {
            return;
        }
        let transferred = job.transferred();
        let previous = last_update_jobs_status
            .1
            .insert(job.id(), transferred)
            .unwrap_or(0);
        let speed = transferred.saturating_sub(previous) as f64 * 1000. / elapsed as f64;
        let file_num = job.file_num() - 1;
        handler.job_progress(job.id(), file_num, speed, job.finished_size() as f64);
    }

    fn update_jobs_status(&mut self) {
        let elapsed = self.last_update_jobs_status.0.elapsed().as_millis() as i32;
        if elapsed >= 1000 {
            for job in self.read_jobs.iter() {
                Self::update_job_status(
                    job,
                    elapsed,
                    &mut self.last_update_jobs_status,
                    &self.handler,
                );
            }
            for job in self.write_jobs.iter() {
                Self::update_job_status(
                    job,
                    elapsed,
                    &mut self.last_update_jobs_status,
                    &mut self.handler,
                );
            }
            self.last_update_jobs_status.0 = Instant::now();
        }
    }

    async fn cancel_transfer_job(&mut self, id: i32, peer: &mut Stream) {
        self.unconfirmed_uploads.remove(&id);
        self.last_update_jobs_status.1.remove(&id);
        // Drop local resume state even when the cancel message stalls on the wire.
        let _ = fs::remove_job(id, &mut self.read_jobs);
        self.remove_jobs.remove(&id);
        if let Some(job) = fs::remove_job(id, &mut self.write_jobs) {
            #[cfg(target_os = "android")]
            let mut job = job;
            #[cfg(target_os = "android")]
            if let Err(error) = job.cancel_document().await {
                self.handle_job_status(id, job.file_num(), Some(error.to_string()));
            }
            job.remove_download_file();
        }
        let mut msg_out = Message::new();
        let mut file_action = FileAction::new();
        file_action.set_cancel(FileTransferCancel {
            id,
            ..Default::default()
        });
        msg_out.set_file_action(file_action);
        allow_err!(peer.send(&msg_out).await);
    }

    // None leaves the resume queue intact. An empty snapshot clears completed jobs.
    fn transfer_snapshot(&self) -> hbb_common::ResultType<Option<TransferSerde>> {
        if !self.is_connected {
            return Ok(None);
        }
        {
            let login = self.handler.lc.read().unwrap();
            if login.conn_type != ConnType::FILE_TRANSFER || login.cli_identity.is_some() {
                return Ok(None);
            }
        }
        let mut jobs = TransferSerde::default();
        for saved in &self.pending_restores {
            let entries = if saved.is_remote { &mut jobs.write_jobs } else { &mut jobs.read_jobs };
            entries.push(serde_json::to_string(saved)?);
        }
        for meta in self.unconfirmed_uploads.values() {
            jobs.read_jobs.push(serde_json::to_string(meta)?);
        }
        for job in &self.read_jobs {
            if job.r#type == fs::JobType::Generic && job.job_error().is_none() {
                jobs.read_jobs.push(serde_json::to_string(&job.gen_meta())?);
            }
        }
        for job in &self.write_jobs {
            if job.r#type == fs::JobType::Generic {
                jobs.write_jobs
                    .push(serde_json::to_string(&job.gen_meta())?);
            }
        }
        Ok(Some(jobs))
    }

    pub fn sync_jobs_status_to_local(&self) -> hbb_common::ResultType<()> {
        if let Some(jobs) = self.transfer_snapshot()? {
            let login = self.handler.lc.read().unwrap();
            let state = self.handler.connection_round_state.lock().unwrap();
            if state.owns_transfers(self.round) {
                login.store_transfer_jobs(login.get_id(), jobs)?;
            }
        }
        Ok(())
    }

    fn virtual_display_event(&mut self, event: virtual_display::Event) -> virtual_display::Action {
        use virtual_display::{Action, Event};
        const KEY: &str = "virtual-display";
        let Some(displays) = &mut self.peer_info.virtual_displays else {
            return Action::None;
        };
        let can_control = *self.handler.server_keyboard_enabled.read().unwrap();
        let mut login = self.handler.lc.write().unwrap();
        let mut state = self.handler.connection_round_state.lock().unwrap();
        if !self.is_connected
            || !state.is_current_connected(self.round)
            || login.conn_type != ConnType::DEFAULT_CONN
            || !login.uses_current_profile()
        {
            return Action::None;
        }
        if std::mem::take(&mut state.cancel_virtual_display_adds) {
            displays.cancel();
        }
        // A privacy-mode monitor must never confirm a user's pending addition.
        if !can_control
            || login.privacy_mode.v
            || self.confirmed_video_privacy == Some(true)
            || login.view_only.v
        {
            displays.cancel();
            if !matches!(event, Event::Report(_)) {
                return Action::None;
            }
        }

        let previous = login.get_option(KEY);
        if matches!(event, Event::Restore) && previous.is_empty() {
            return Action::None;
        }
        if matches!(event, Event::Report(_)) && !displays.has_pending() {
            return displays.apply(event, &previous).0;
        }

        let mut config = login.load_config();
        let current = config
            .options
            .get(KEY)
            .map(String::as_str)
            .unwrap_or_default();
        if current != previous {
            // Preserve the latest topology even if another viewer superseded our request.
            displays.cancel();
            if !matches!(event, Event::Toggle(..) | Event::Report(_)) {
                return Action::None;
            }
            login
                .get_config()
                .options
                .insert(KEY.into(), current.into());
        }
        let (action, update) = displays.apply(event, current);
        if let Some(value) = update {
            config.options.insert(KEY.into(), value);
            login.save_config(config);
        }
        action
    }

    async fn send_virtual_display_add(
        &mut self,
        event: virtual_display::Event,
        peer: &mut Stream,
    ) -> bool {
        let virtual_display::Action::Send(index) = self.virtual_display_event(event) else {
            return true;
        };
        let mut misc = Misc::new();
        misc.set_toggle_virtual_display(ToggleVirtualDisplay {
            display: index,
            on: true,
            request_id: self
                .peer_info
                .virtual_displays
                .as_ref()
                .map_or(0, virtual_display::Displays::request_id),
            ..Default::default()
        });
        let mut msg = Message::new();
        msg.set_misc(misc);
        self.send_feedback(peer, msg).await
    }

    async fn send_toggle_privacy_mode_msg(&self, peer: &mut Stream) {
        if self.handler.is_view_camera() {
            return;
        }
        let impl_key = {
            let lc = self.handler.lc.read().unwrap();
            if lc.version < hbb_common::get_version_number("1.2.4")
                || !lc.get_toggle_option("privacy-mode")
            {
                return;
            }
            lc.get_option("privacy-mode-impl-key")
        };
        if impl_key == crate::privacy_mode::PRIVACY_MODE_IMPL_WIN_VIRTUAL_DISPLAY
            && self.peer_info.virtual_displays.is_none()
        {
            return;
        }
        let mut misc = Misc::new();
        misc.set_toggle_privacy_mode(TogglePrivacyMode {
            impl_key,
            on: true,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        allow_err!(peer.send(&msg_out).await);
    }

    // The sender also applies its own network and encoder limits.
    #[inline]
    async fn fps_control(
        &mut self,
        direct: bool,
        real_fps_map: &HashMap<usize, i32>,
        peer: &mut Stream,
    ) {
        let (manual, balanced) = {
            let lc = self.handler.lc.read().unwrap();
            let manual = (*lc.custom_fps.lock().unwrap()).filter(|n| (1..=120).contains(n));
            let balanced = !lc.record_state && matches!(lc.image_quality.as_str(), "" | "balanced");
            (manual, balanced)
        };
        let selected = self.display_set.as_ref().filter(|selection| {
            self.video_threads.len() > 1
                && !self.handler.is_recording()
                && selection.has_fresh_frame(&self.video_threads)
        });
        if let Some(selection) = selected {
            self.video_threads.retain(|&display, thread| {
                selection.contains(display)
                    || real_fps_map.get(&display) != Some(&0)
                    || !thread.video_queue.is_idle()
            });
        }
        let mode = client::adaptive_video::mode();
        let blocked = if !mode.enabled {
            Some("classic")
        } else if !direct {
            Some("relay")
        } else if manual.is_some() {
            Some("manual-fps")
        } else if !balanced {
            Some("quality-or-recording")
        } else if !self.peer_info.adaptive_video {
            Some("peer")
        } else if self.video_threads.len() != 1
            || self.display_set.as_ref().is_some_and(|selection| {
                // The decoder for a newly selected screen may not exist yet.
                // Only boost when the sole decoder covers the entire selection.
                selection
                    .displays
                    .iter()
                    .any(|&display| !self.video_threads.contains_key(&(display as usize)))
            })
        {
            Some("display-count")
        } else if self.handler.is_view_camera() {
            Some("camera")
        } else {
            None
        };
        // At 1-4 FPS a new decoder cannot collect its first 13 frames in
        // three ticks. Probe only a single confirmed screen on automatic FPS.
        let probe = self.display_set.as_ref().filter(|selection| {
            self.last_auto_fps.is_some_and(|fps| (1..=4).contains(&fps))
                && manual.is_none()
                && balanced
                && self.video_threads.len() == 1
                && selection.displays.len() == 1
        });
        // Sample live views only for automatic control, a low-FPS recovery
        // probe or an explicit diagnostic trace. No lock spans an await.
        let trace = crate::common::media_timing::trace_enabled() && !self.video_threads.is_empty();
        let hz = if blocked.is_none() || probe.is_some() || trace {
            self.handler.ui_handler.display_refresh_rate()
        } else {
            0
        };
        let probe = probe.filter(|_| hz > 0);
        let blocked = blocked.or_else(|| (hz == 0).then_some("no-active-view"));
        let adaptive = blocked.is_none();
        if trace {
            log::info!(
                "video policy hz={hz} displays={} adaptive={} manual={manual:?}",
                self.video_threads.len(),
                blocked.unwrap_or("eligible"),
            );
        }
        if !adaptive {
            self.adaptive.reset();
        }
        let mut feedback = DecodeFeedback::new(manual.unwrap_or(BASE_FPS));
        for (&display, thread) in &mut self.video_threads {
            let ctl = &mut thread.fps_control;
            let sample = thread.video_queue.sample();
            // A retired decoder may still be draining. Its backlog must not
            // throttle every remaining screen or trigger a refresh.
            if selected.is_some_and(|selection| !selection.contains(display)) {
                ctl.reset_history();
                continue;
            }
            let len = sample.depth;
            if sample.coalesced > 0 || sample.peak_wait >= Duration::from_millis(50) {
                log::trace!(
                    "Video queue display={display} depth={len} oldest_ms={} peak_ms={} combined={}",
                    sample.oldest.as_millis(),
                    sample.peak_wait.as_millis(),
                    sample.coalesced
                );
            }
            let rendered = real_fps_map.get(&display).copied().unwrap_or_default();
            let measured = *thread.decode_fps.read().unwrap();
            // A codec reset can clear the rate without a screen switch.
            // Do not carry clean intervals across decoders.
            if ctl.had_decode_rate && measured.is_none() {
                ctl.reset_history();
            }
            ctl.had_decode_rate = measured.is_some();
            let Some(decode_fps) = measured.or_else(|| {
                let selection = probe?;
                if !selection.contains(display) || len != 0 || sample.coalesced != 0 {
                    return None;
                }
                thread
                    .frame_stats
                    .read()
                    .unwrap()
                    .initial_rate(selection.since)
            }) else {
                ctl.reset_history();
                if adaptive {
                    self.adaptive.reset();
                }
                continue;
            };
            if adaptive {
                let request = self.adaptive.target(
                    Observation {
                        hz,
                        submitted: rendered,
                        throughput: decode_fps,
                        peak_wait: sample.peak_wait,
                        combined: sample.coalesced,
                    },
                    mode.high_refresh,
                );
                feedback = DecodeFeedback::new(request);
            }
            feedback.current_cap = self.last_auto_fps;
            feedback.observe(ctl, direct, rendered, &sample, decode_fps);
            if adaptive && (feedback.queued || feedback.overloaded) {
                self.adaptive.on_backlog();
            }
            // A paired single screen already needed two clean, active ticks to
            // lift the base cap. Don't wait a third tick after a reading pause.
            // Recovering a reduced decoder limit still needs all three.
            if adaptive
                && self.last_auto_fps == Some(BASE_FPS)
                && feedback.requested > BASE_FPS
                && feedback.limit == feedback.requested
                && ctl.idle_counter >= 2
            {
                feedback.ready = true;
            }
            let tolerable = decode_fps.min(client::VIDEO_QUEUE_SIZE / 2).max(1);
            if len > tolerable
                && ctl.refresh_times < 20
                && ctl
                    .last_refresh_instant
                    .map_or(true, |t| t.elapsed() >= Duration::from_secs(10))
            {
                ctl.refresh_times += 1;
                if thread.video_queue.expect_key() {
                    self.handler.send(Data::RecoverVideo(display));
                }
            }
        }
        // An explicit mode change also matters when the numeric cap did not change.
        let limit = feedback.target(self.last_auto_fps).or_else(|| {
            if adaptive != self.last_adaptive
                || self
                    .last_auto_fps
                    .is_some_and(|fps| fps > feedback.requested)
            {
                Some(
                    self.last_auto_fps
                        .unwrap_or(feedback.requested)
                        .min(feedback.requested),
                )
            } else {
                None
            }
        });
        let Some(target) = limit else {
            return;
        };
        let mut misc = Misc::new();
        misc.set_option(OptionMessage {
            custom_fps: target as _,
            adaptive_fps: adaptive,
            ..Default::default()
        });
        let mut msg = Message::new();
        msg.set_misc(misc);
        // Send inline so a queued manual FPS update is applied after this decision.
        match peer.send(&msg).await {
            Ok(_) => {
                self.last_auto_fps = Some(target);
                self.last_adaptive = adaptive;
            }
            Err(error) => log::trace!("Failed to send FPS limit: {error}"),
        }
    }

    fn check_view_camera_support(&self, peer_version: &str, peer_platform: &str) -> bool {
        if self.peer_info.support_view_camera {
            return true;
        }
        if hbb_common::get_version_number(&peer_version) < hbb_common::get_version_number("1.3.9")
            && (peer_platform == "Windows" || peer_platform == "Linux")
        {
            self.handler.msgbox(
                "error",
                "Download new version",
                "upgrade_remote_rustdesk_client_to_{1.3.9}_tip",
                "",
            );
        } else {
            self.handler.on_error("view_camera_unsupported_tip");
        }
        return false;
    }

    fn check_terminal_support(&self, peer_version: &str) -> bool {
        if self.peer_info.support_terminal {
            return true;
        }
        if hbb_common::get_version_number(&peer_version) < hbb_common::get_version_number("1.4.1") {
            self.handler.msgbox(
                "error",
                "Remote terminal not supported",
                "Remote terminal is not supported by the remote side. Please upgrade to version 1.4.1 or higher.",
                "",
            );
        } else {
            self.handler
                .on_error("Remote terminal is not supported by the remote side");
        }
        return false;
    }

    async fn handle_msg_from_peer(&mut self, data: &[u8], peer: &mut Stream) -> bool {
        if let Ok(msg_in) = Message::parse_from_bytes(&data) {
            match msg_in.union {
                Some(message::Union::VideoFrame(mut vf)) => {
                    let receipt = self.peer_info.take_receipt(&mut vf);
                    if vf.has_av1_page() {
                        let Ok(index) = usize::try_from(vf.display) else {
                            return true;
                        };
                        if !self.peer_info.av1_page_agreed
                            || !self.first_frame
                            || !self.video_threads.contains_key(&index)
                        {
                            // Do not accept deltas against a rejected reference.
                            if let Some(thread) = self.video_threads.get(&index) {
                                if thread.video_queue.expect_key() {
                                    self.handler.send(Data::RecoverVideo(index));
                                }
                            } else {
                                let msg = self.handler.refresh_video_message(index);
                                allow_err!(peer.send(&msg).await);
                            }
                            if let Some(mut ack) = receipt {
                                ack.slow = true;
                                let mut misc = Misc::new();
                                misc.set_video_receipt(ack);
                                let mut msg = Message::new();
                                msg.set_misc(misc);
                                return self.send_feedback(peer, msg).await;
                            }
                            return true;
                        }
                    }
                    if !self.first_frame {
                        self.first_frame = true;
                        log::info!("Received first video frame");
                        self.handler.close_success();
                        self.handler.adapt_size();
                        if !self
                            .send_virtual_display_add(virtual_display::Event::Restore, peer)
                            .await
                        {
                            return false;
                        }
                        self.send_toggle_privacy_mode_msg(peer).await;
                    }
                    self.video_format = CodecFormat::from(&vf);

                    let display = vf.display as usize;
                    if !self.video_threads.contains_key(&display) {
                        self.new_video_thread(display);
                    }
                    let slow = if let Some(thread) = self.video_threads.get(&display) {
                        let status = thread.video_queue.push_frame(vf);
                        if status.refresh {
                            self.handler.send(Data::RecoverVideo(display));
                        }
                        status.slow
                    } else {
                        true
                    };
                    if let Some(mut ack) = receipt {
                        ack.slow = slow;
                        let mut misc = Misc::new();
                        misc.set_video_receipt(ack);
                        let mut msg = Message::new();
                        msg.set_misc(misc);
                        return self.send_feedback(peer, msg).await;
                    }
                }
                Some(message::Union::Hash(hash)) => {
                    if !self
                        .handler
                        .handle_hash(
                            &self.handler.password.clone(),
                            hash,
                            &mut self.trusted_device,
                            peer,
                        )
                        .await
                    {
                        return false;
                    }
                }
                Some(message::Union::LoginResponse(lr)) => match self
                    .trusted_device
                    .respond(lr, &self.handler)
                    .await
                    .union
                {
                    Some(login_response::Union::Error(err)) => {
                        if !self.handler.handle_login_error(&err) {
                            return false;
                        }
                    }
                    Some(login_response::Union::PeerInfo(pi)) => {
                        if !self.is_active_round() {
                            return false;
                        }
                        if self.handler.is_file_transfer()
                            && pi.username.is_empty()
                            && pi.windows_sessions.sessions.is_empty()
                        {
                            // This peer cannot serve files. Leave the resume queue untouched.
                            self.handler.on_error(
                                "No active console user logged on, please connect and logon first.",
                            );
                            return false;
                        }
                        let peer_version = pi.version.clone();
                        let peer_platform = pi.platform.clone();
                        self.set_peer_info(&pi);
                        if self.handler.is_view_camera() {
                            if !self.check_view_camera_support(&peer_version, &peer_platform) {
                                self.handler.lc.write().unwrap().handle_peer_info(&pi);
                                return false;
                            }
                        }
                        if self.handler.is_terminal() {
                            if !self.check_terminal_support(&peer_version) {
                                self.handler.lc.write().unwrap().handle_peer_info(&pi);
                                return false;
                            }
                        }
                        self.handler.handle_peer_info(pi);
                        if !self.handler.connection_round_state.lock().unwrap().set_logged_in(self.round) {
                            return false;
                        }
                        #[cfg(all(target_os = "windows", not(feature = "flutter")))]
                        self.check_clipboard_file_context();
                        if self.handler.is_default() {
                            // Startup notifications must see the current sessions' clipboard requirements.
                            #[cfg(feature = "flutter")]
                            #[cfg(not(target_os = "ios"))]
                            crate::flutter::update_text_clipboard_required();

                            #[cfg(all(feature = "flutter", feature = "unix-file-copy-paste"))]
                            crate::flutter::update_file_clipboard_required();

                            #[cfg(feature = "flutter")]
                            #[cfg(not(target_os = "ios"))]
                            Client::try_start_clipboard(None);
                            #[cfg(not(feature = "flutter"))]
                            #[cfg(not(any(target_os = "android", target_os = "ios")))]
                            Client::try_start_clipboard(Some(
                                crate::client::ClientClipboardContext {
                                    cfg: self.handler.get_permission_config(),
                                    tx: self.sender.clone(),
                                    #[cfg(feature = "unix-file-copy-paste")]
                                    is_file_supported: crate::is_support_file_copy_paste(
                                        &peer_version,
                                    ),
                                },
                            ));


                            // `is_connected`` becomes true after the first PeerInfo.
                            // Reconnects create a new Remote. Refreshes after a generation change
                            // use a separate entry point and are not blocked by this guard.
                            #[cfg(not(any(target_os = "android", target_os = "ios")))]
                            if !self.is_connected
                                && self.handler.is_text_clipboard_required()
                                && self.handler.lc.read().unwrap().sync_init_clipboard.v
                            {
                                self.start_initial_clipboard_sync();
                            }
                            // to-do: Android, is `sync_init_clipboard` really needed?
                            // https://github.com/rustdesk/rustdesk/discussions/9010
                        }

                        if !self.is_connected && self.handler.is_file_transfer() {
                            self.rejected_restores.clear();
                            self.pending_restores = self.handler.load_last_jobs();
                        }

                        self.is_connected = true;
                    }
                    _ => {}
                },
                Some(message::Union::CursorData(cd)) if self.dedupes_cursors() => {
                    self.set_cursor_data_by_content(cd);
                }
                Some(message::Union::CursorId(id)) if self.dedupes_cursors() => {
                    self.handler
                        .set_cursor_id(self.cursor_dedupe.id(id).to_string());
                }
                Some(message::Union::CursorData(cd)) => {
                    let id = cd.id;
                    #[cfg(feature = "flutter")]
                    let compressed = cd.colors.clone();
                    match decode_cursor_data(cd) {
                        Ok(cd) => {
                            #[cfg(feature = "flutter")]
                            self.keep_cursor_shape(cursor_shape(id, &cd, &compressed));
                            self.handler.set_cursor_data(cd)
                        }
                        Err(err) => {
                            log::warn!("Rejected cursor {id}: {err}");
                            // The peer shows it now: selected, the UI treats it as a shape it
                            // lacks, as it will when the peer selects it again.
                            self.handler.set_cursor_id(id.to_string());
                        }
                    }
                }
                Some(message::Union::CursorId(id)) => {
                    self.handler.set_cursor_id(id.to_string());
                }
                Some(message::Union::CursorPosition(cp)) => {
                    self.handler.set_cursor_position(cp);
                }
                Some(message::Union::Clipboard(cb)) => {
                    if self.can_exchange_text_clipboard() {
                        #[cfg(all(
                            feature = "flutter",
                            not(any(target_os = "android", target_os = "ios"))
                        ))]
                        if crate::clipboard::is_sync_clipboard_between_sessions_enabled()
                        {
                            let mut msg = Message::new();
                            msg.set_clipboard(cb.clone());
                            let session_id = self.handler.lc.read().unwrap().session_id;
                            crate::flutter::send_clipboard_msg_to_other_sessions(msg, session_id);
                        }
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        self.receive_clipboard(vec![cb]);
                        #[cfg(target_os = "ios")]
                        {
                            let content = if cb.compress {
                                hbb_common::compress::decompress(&cb.content)
                            } else {
                                cb.content.into()
                            };
                            if let Ok(content) = String::from_utf8(content) {
                                self.handler.clipboard(content);
                            }
                        }
                        #[cfg(target_os = "android")]
                        crate::clipboard::handle_msg_clipboard(cb);
                    }
                }
                Some(message::Union::MultiClipboards(_mcb)) => {
                    if self.can_exchange_text_clipboard() {
                        #[cfg(all(
                            feature = "flutter",
                            not(any(target_os = "android", target_os = "ios"))
                        ))]
                        if crate::clipboard::is_sync_clipboard_between_sessions_enabled()
                        {
                            let mut msg = Message::new();
                            msg.set_multi_clipboards(_mcb.clone());
                            let session_id = self.handler.lc.read().unwrap().session_id;
                            crate::flutter::send_clipboard_msg_to_other_sessions(msg, session_id);
                        }
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        self.receive_clipboard(_mcb.clipboards);
                        #[cfg(target_os = "ios")]
                        {
                            if let Some(cb) = _mcb
                                .clipboards
                                .iter()
                                .find(|c| c.format.enum_value() == Ok(ClipboardFormat::Text))
                            {
                                let content = if cb.compress {
                                    hbb_common::compress::decompress(&cb.content)
                                } else {
                                    cb.content.to_vec()
                                };
                                if let Ok(content) = String::from_utf8(content) {
                                    self.handler.clipboard(content);
                                }
                            }
                        }
                        #[cfg(target_os = "android")]
                        crate::clipboard::handle_msg_multi_clipboards(_mcb);
                    }
                }
                #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
                Some(message::Union::Cliprdr(clip)) => {
                    self.handle_cliprdr_msg(clip, peer).await;
                }
                Some(message::Union::FileResponse(fr)) => {
                    match fr.union {
                        Some(file_response::Union::EmptyDirs(res)) => {
                            self.handler.update_empty_dirs(res);
                        }
                        Some(file_response::Union::Dir(fd)) => {
                            #[cfg(windows)]
                            let entries = fd.entries;
                            #[cfg(not(windows))]
                            let mut entries = fd.entries;
                            #[cfg(not(windows))]
                            {
                                if self.handler.peer_platform() == "Windows" {
                                    fs::transform_windows_path(&mut entries);
                                }
                            }
                            if fd.id <= 0 {
                                if let Err(err) = fs::download::validate_listing(
                                    &entries,
                                    self.handler.peer_platform() == "Windows",
                                ) {
                                    self.handle_job_status(fd.id, -1, Some(err.to_string()));
                                    return true;
                                }
                            }
                            // We cannot call cancel_transfer_job/handle_job_status while holding
                            // a mutable borrow from fs::get_job(&mut self.write_jobs), so defer
                            // the error handling until after the borrow scope ends.
                            let mut set_files_err = None;
                            if let Some(job) = fs::get_job(fd.id, &mut self.write_jobs) {
                                log::debug!("Download job {}, {} files", fd.id, entries.len());
                                if let Err(err) = job.set_files(entries) {
                                    set_files_err = Some(err.to_string());
                                } else {
                                    job.set_finished_size_on_resume();
                                    self.handler.update_folder_files(
                                        fd.id,
                                        job.files(),
                                        fd.path,
                                        false,
                                        false,
                                    );
                                }
                            } else if let Some(job) = self.remove_jobs.get_mut(&fd.id) {
                                job.files = entries;
                                self.handler
                                    .update_folder_files(fd.id, &job.files, fd.path, false, false);
                                if job.files.is_empty() {
                                    self.remove_jobs.remove(&fd.id);
                                }
                            } else {
                                self.handler
                                    .update_folder_files(fd.id, &entries, fd.path, false, false);
                            }
                            if let Some(err) = set_files_err {
                                log::warn!(
                                    "Rejected unsafe file list from remote peer for job {}: {}",
                                    fd.id,
                                    err
                                );
                                // The peer cancel can stall or be interrupted during reconnect.
                                self.handle_job_status(fd.id, -1, Some(err));
                                self.cancel_transfer_job(fd.id, peer).await;
                            }
                        }
                        Some(file_response::Union::Digest(digest)) => {
                            if digest.is_upload {
                                if let Some(job) = fs::get_job(digest.id, &mut self.read_jobs) {
                                    if let Some(file) = job.files().get(digest.file_num as usize) {
                                        if let fs::DataSource::FilePath(p) = &job.data_source {
                                            let read_path =
                                                get_string(&fs::TransferJob::join(p, &file.name));
                                            if let Some(req) = automatic_confirmation(job, &digest)
                                            {
                                                if job.confirm(&req).await {
                                                    allow_err!(
                                                        peer.send(&new_send_confirm(req)).await
                                                    );
                                                }
                                            } else {
                                                self.handler.override_file_confirm(
                                                    digest.id,
                                                    digest.file_num,
                                                    read_path,
                                                    true,
                                                    digest.is_identical,
                                                );
                                            }
                                        }
                                    }
                                }
                            } else {
                                if let Some(job) = fs::get_job(digest.id, &mut self.write_jobs) {
                                    if let Some(file) = job.files().get(digest.file_num as usize) {
                                        if let fs::DataSource::FilePath(p) = &job.data_source {
                                            let write_path =
                                                get_string(&fs::TransferJob::join(p, &file.name));
                                            if !job.set_digest(
                                                digest.file_num,
                                                digest.file_size,
                                                digest.last_modified,
                                            ) {
                                                return true;
                                            }
                                            let peer_ver = self.handler.lc.read().unwrap().version;
                                            let is_support_resume =
                                                crate::is_support_file_transfer_resume_num(
                                                    peer_ver,
                                                );
                                            let digest_result = job
                                                .download_digest(is_support_resume, &digest)
                                                .await;
                                            match digest_result {
                                                Ok(res) => match res {
                                                    DigestCheckResult::IsSame => {
                                                        let req = file_confirmation(
                                                            digest.id,
                                                            digest.file_num,
                                                            None,
                                                        );
                                                        job.confirm(&req).await;
                                                        let msg = new_send_confirm(req);
                                                        allow_err!(peer.send(&msg).await);
                                                    }
                                                    DigestCheckResult::NeedConfirm(digest) => {
                                                        if let Some(req) =
                                                            automatic_confirmation(job, &digest)
                                                        {
                                                            job.confirm(&req).await;
                                                            allow_err!(
                                                                peer.send(&new_send_confirm(req))
                                                                    .await
                                                            );
                                                        } else {
                                                            self.handler.override_file_confirm(
                                                                digest.id,
                                                                digest.file_num,
                                                                write_path,
                                                                false,
                                                                digest.is_identical,
                                                            );
                                                        }
                                                    }
                                                    DigestCheckResult::NoSuchFile => {
                                                        let req = file_confirmation(
                                                            digest.id,
                                                            digest.file_num,
                                                            Some(0),
                                                        );
                                                        // This did not approve replacing an existing local file.
                                                        let msg = new_send_confirm(req);
                                                        allow_err!(peer.send(&msg).await);
                                                    }
                                                },
                                                Err(err) => {
                                                    self.cancel_transfer_job(digest.id, peer).await;
                                                    self.handle_job_status(
                                                        digest.id,
                                                        -1,
                                                        Some(err.to_string()),
                                                    );
                                                    return true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Some(file_response::Union::Block(block)) => {
                            let id = block.id;
                            let mut write_error = None;
                            let mut job_type = fs::JobType::Generic;
                            if let Some(job) = fs::get_job(block.id, &mut self.write_jobs) {
                                job_type = job.r#type;
                                let has_data = !block.data.is_empty();
                                let result = job.write(block).await;
                                write_error = result.err().map(|err| err.to_string());
                                if job_type == fs::JobType::Generic {
                                    self.update_jobs_status();
                                    if has_data
                                        && write_error.is_none()
                                        && self.handler.is_file_transfer()
                                    {
                                        if let Some(msg) =
                                            self.file_activity.on_block(Instant::now())
                                        {
                                            return self.send_feedback(peer, msg).await;
                                        }
                                    }
                                }
                            }
                            if let Some(err) = write_error {
                                self.cancel_transfer_job(id, peer).await;
                                match job_type {
                                    fs::JobType::Generic => {
                                        self.handle_job_status(id, -1, Some(err));
                                    }
                                    fs::JobType::Printer => {
                                        log::error!("Receive print job write failed, error {err}");
                                    }
                                }
                            }
                        }
                        Some(file_response::Union::Done(d)) => {
                            self.unconfirmed_uploads.remove(&d.id);
                            self.last_update_jobs_status.1.remove(&d.id);
                            let mut error = None;
                            if let Some(mut job) = fs::remove_job(d.id, &mut self.write_jobs) {
                                error = job
                                    .finish_receive()
                                    .await
                                    .err()
                                    .map(|err| err.to_string())
                                    .or_else(|| job.job_error());
                                if job.r#type == fs::JobType::Printer {
                                    if let Some(err) = error {
                                        log::error!("Failed to receive print job {}: {err}", d.id);
                                    } else {
                                        #[cfg(windows)]
                                        Self::print_received_job(job).await;
                                    }
                                    return true;
                                }
                            }
                            self.handle_job_status(d.id, d.file_num, error);
                        }
                        Some(file_response::Union::Error(e)) => {
                            if matches!(e.id, 0 | -1) {
                                if let Some(path) = &e.directory_path {
                                    self.handler.directory_error(e.id, path, e.error);
                                    return true;
                                }
                            }
                            self.unconfirmed_uploads.remove(&e.id);
                            self.last_update_jobs_status.1.remove(&e.id);
                            #[cfg(target_os = "android")]
                            if let Some(job) = fs::get_job(e.id, &mut self.write_jobs) {
                                if let Err(error) = job.cancel_document().await {
                                    const CLEANUP_ERROR_LOG_INTERVAL: Duration =
                                        Duration::from_secs(60);
                                    hbb_common::throttled_log!(
                                        CLEANUP_ERROR_LOG_INTERVAL,
                                        warn,
                                        "Failed to clean up document transfer {}: {}",
                                        e.id,
                                        error
                                    );
                                }
                            }
                            let job_type = fs::remove_job(e.id, &mut self.write_jobs)
                                .or_else(|| fs::remove_job(e.id, &mut self.read_jobs))
                                .map(|j| j.r#type)
                                .unwrap_or(fs::JobType::Generic);
                            match job_type {
                                fs::JobType::Generic => {
                                    self.handle_job_status(e.id, e.file_num, Some(e.error));
                                }
                                fs::JobType::Printer => {
                                    if e.error == crate::common::PRINT_JOB_EXPIRED {
                                        self.handler.msgbox("custom-error", "Printer", &e.error, "");
                                    } else {
                                        log::error!("Printer job error: {}", e.error);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(message::Union::Misc(misc)) => match misc.union {
                    Some(misc::Union::VirtualDisplayResult(result)) => {
                        use virtual_display::{Action, Event};
                        if !self.is_active_round()
                            || !self
                                .peer_info
                                .virtual_displays
                                .as_ref()
                                .is_some_and(|d| d.expects(result.request_id, result.display))
                        {
                            return true;
                        }
                        if result.error.is_empty() {
                            return self.send_virtual_display_add(Event::Accepted, peer).await;
                        }
                        let kind = "nook-nocancel-hasclose";
                        let title = "Virtual display";
                        let failed = virtual_display::add_failure(kind, title, &result.error, "")
                            .unwrap_or(Event::AddFailed { temporary: true });
                        if self.virtual_display_event(failed) == Action::ShowAddError {
                            self.handler.msgbox(kind, title, &result.error, "");
                        }
                    }
                    Some(misc::Union::AudioFormat(f)) => {
                        self.audio_sender
                            .get_or_insert_with(crate::client::start_audio_thread)
                            .send(MediaData::AudioFormat(f));
                    }
                    Some(misc::Union::ChatMessage(c)) => {
                        self.handler.new_message(c.text);
                    }
                    Some(misc::Union::PermissionInfo(p)) => {
                        if !self.is_active_round() {
                            return false;
                        }
                        log::info!("Change permission {:?} -> {}", p.permission, p.enabled);
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        if !p.enabled && matches!(
                            p.permission.enum_value(),
                            Ok(Permission::Keyboard | Permission::Clipboard)
                        ) {
                            self.revoke_clipboard_writes();
                        }
                        // https://github.com/rustdesk/rustdesk/issues/3703#issuecomment-1474734754
                        match p.permission.enum_value() {
                            Ok(Permission::Keyboard) => {
                                if !self.set_permission_flag(
                                    &self.handler.server_keyboard_enabled,
                                    p.enabled,
                                ) {
                                    return false;
                                }
                                if !p.enabled {
                                    self.peer_info.cancel_virtual_display_adds();
                                    self.handler
                                        .connection_round_state
                                        .lock()
                                        .unwrap()
                                        .revoke_resolutions(self.round);
                                }
                                #[cfg(feature = "flutter")]
                                #[cfg(not(target_os = "ios"))]
                                crate::flutter::update_text_clipboard_required();
                                #[cfg(all(feature = "flutter", feature = "unix-file-copy-paste"))]
                                crate::flutter::update_file_clipboard_required();
                                #[cfg(any(
                                    target_os = "windows",
                                    feature = "unix-file-copy-paste"
                                ))]
                                if !p.enabled {
                                    self.clear_file_clipboard();
                                }
                                self.handler.set_permission("keyboard", p.enabled);
                            }
                            Ok(Permission::Clipboard) => {
                                if !self.set_permission_flag(
                                    &self.handler.server_clipboard_enabled,
                                    p.enabled,
                                ) {
                                    return false;
                                }
                                #[cfg(feature = "flutter")]
                                #[cfg(not(target_os = "ios"))]
                                crate::flutter::update_text_clipboard_required();
                                self.handler.set_permission("clipboard", p.enabled);
                            }
                            Ok(Permission::Audio) => {
                                if !p.enabled && self.voice_call.close() {
                                    self.handler.on_voice_call_closed("");
                                }
                                self.handler.set_permission("audio", p.enabled);
                            }
                            Ok(Permission::File) => {
                                if !self.set_permission_flag(
                                    &self.handler.server_file_transfer_enabled,
                                    p.enabled,
                                ) {
                                    return false;
                                }
                                if !p.enabled && self.handler.is_file_transfer() {
                                    return true;
                                }
                                #[cfg(all(feature = "flutter", feature = "unix-file-copy-paste"))]
                                crate::flutter::update_file_clipboard_required();
                                self.handler.set_permission("file", p.enabled);
                                #[cfg(any(
                                    target_os = "windows",
                                    feature = "unix-file-copy-paste"
                                ))]
                                if !p.enabled {
                                    self.clear_file_clipboard();
                                }
                            }
                            Ok(Permission::Restart) => {
                                self.handler.set_permission("restart", p.enabled);
                            }
                            Ok(Permission::Recording) => {
                                self.update_record_state(|lc| lc.record_permission = p.enabled);
                                self.handler.set_permission("recording", p.enabled);
                            }
                            Ok(Permission::BlockInput) => {
                                self.handler.set_permission("block_input", p.enabled);
                            }
                            Ok(Permission::PrivacyMode) => {
                                self.handler.set_permission("privacy_mode", p.enabled);
                            }
                            _ => {}
                        }
                    }
                    Some(misc::Union::SwitchDisplay(s)) => {
                        if !self.is_active_round() {
                            return false;
                        }
                        if let Some(thread) = self.video_threads.get_mut(&(s.display as usize)) {
                            thread
                                .video_queue
                                .switch_display(self.handler.is_recording());
                            thread.fps_control.reset_history();
                            *thread.frame_stats.write().unwrap() = VideoFrameStats::default();
                            self.adaptive.reset();
                        }
                        self.handler.handle_peer_switch_display(self.round, &s);

                        let mut scale = 1.0;
                        if let Some(pi) = &self.handler.lc.read().unwrap().peer_info {
                            if let Some(d) = pi.displays.get(s.display as usize) {
                                scale = d.scale;
                            }
                        }

                        if s.width > 0 && s.height > 0 {
                            self.handler.set_display(
                                s.x,
                                s.y,
                                s.width,
                                s.height,
                                s.cursor_embedded,
                                scale,
                            );
                        }
                    }
                    Some(misc::Union::CloseReason(c)) => {
                        log::info!("Received CloseReason from the controlled side: {c:?}");
                        self.sent_close_reason = true; // The controlled end will close, no need to send close reason
                        let kind = if self.handler.is_file_transfer()
                            && c == client::FILE_TRANSFER_SERVICE_FAILED
                        {
                            "error-manual-reconnect"
                        } else {
                            "error"
                        };
                        self.handler.msgbox(kind, "Connection Error", &c, "");
                        return false;
                    }
                    Some(misc::Union::BackNotification(notification)) => {
                        if !self.handle_back_notification(notification).await {
                            return false;
                        }
                    }
                    Some(misc::Union::Uac(uac)) => {
                        let keyboard = self.handler.server_keyboard_enabled.read().unwrap().clone();
                        #[cfg(feature = "flutter")]
                        {
                            if uac && keyboard {
                                self.handler.msgbox(
                                    "on-uac",
                                    "Prompt",
                                    "Please wait for confirmation of UAC...",
                                    "",
                                );
                            } else {
                                self.handler.cancel_msgbox("on-uac");
                                self.handler.cancel_msgbox("wait-uac");
                                self.handler.cancel_msgbox("elevation-error");
                            }
                        }
                        #[cfg(not(feature = "flutter"))]
                        {
                            let msgtype = "custom-uac-nocancel";
                            let title = "Prompt";
                            let text = "Please wait for confirmation of UAC...";
                            let link = "";
                            if uac && keyboard {
                                self.handler.msgbox(msgtype, title, text, link);
                            } else {
                                self.handler.cancel_msgbox(&format!(
                                    "{}-{}-{}-{}",
                                    msgtype, title, text, link,
                                ));
                            }
                        }
                    }
                    Some(misc::Union::ForegroundWindowElevated(elevated)) => {
                        let keyboard = self.handler.server_keyboard_enabled.read().unwrap().clone();
                        #[cfg(feature = "flutter")]
                        {
                            if elevated && keyboard {
                                self.handler.msgbox(
                                    "on-foreground-elevated",
                                    "Prompt",
                                    "elevated_foreground_window_tip",
                                    "",
                                );
                            } else {
                                self.handler.cancel_msgbox("on-foreground-elevated");
                                self.handler.cancel_msgbox("wait-uac");
                                self.handler.cancel_msgbox("elevation-error");
                            }
                        }
                        #[cfg(not(feature = "flutter"))]
                        {
                            let msgtype = "custom-elevated-foreground-nocancel";
                            let title = "Prompt";
                            let text = "elevated_foreground_window_tip";
                            let link = "";
                            if elevated && keyboard {
                                self.handler.msgbox(msgtype, title, text, link);
                            } else {
                                self.handler.cancel_msgbox(&format!(
                                    "{}-{}-{}-{}",
                                    msgtype, title, text, link,
                                ));
                            }
                        }
                    }
                    Some(misc::Union::ElevationResponse(err)) => {
                        if err.is_empty() {
                            self.handler.msgbox("wait-uac", "", "", "");
                        } else {
                            self.handler.cancel_msgbox("wait-uac");
                            self.handler
                                .msgbox("elevation-error", "Elevation Error", &err, "");
                        }
                    }
                    Some(misc::Union::PortableServiceRunning(b)) => {
                        self.handler.portable_service_running(b);
                        if self.elevation_requested && b {
                            self.handler.msgbox(
                                "custom-nocancel-success",
                                "Successful",
                                "Elevate successfully",
                                "",
                            );
                        }
                    }
                    #[cfg(feature = "flutter")]
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    Some(misc::Union::SwitchBack(_)) => {
                        let allow_switch_back = self
                            .handler
                            .lc
                            .write()
                            .unwrap()
                            .consume_switch_back_permission();
                        if allow_switch_back {
                            self.handler.switch_back(&self.handler.get_id());
                        } else {
                            log::warn!(
                                "Ignored unsolicited SwitchBack from {}",
                                self.handler.get_id()
                            );
                        }
                    }
                    Some(misc::Union::SupportedEncoding(e)) => {
                        log::info!("update supported encoding:{:?}", e);
                        self.handler.lc.write().unwrap().supported_encoding = e;
                    }
                    Some(misc::Union::FollowCurrentDisplay(d_idx)) => {
                        self.handler.set_current_display(d_idx);
                    }
                    _ => {}
                },
                Some(message::Union::TestDelay(t)) => {
                    if !t.from_client {
                        self.adaptive.probe(t.last_delay);
                    }
                    self.handler.handle_test_delay(t, peer).await;
                }
                Some(message::Union::AudioFrame(frame)) => {
                    if !self.handler.lc.read().unwrap().disable_audio.v {
                        if let Some(sender) = &self.audio_sender {
                            sender.send(MediaData::AudioFrame(frame));
                        }
                    }
                }
                Some(message::Union::FileAction(action)) => match action.union {
                    Some(file_action::Union::Send(_s)) => match _s.file_type.enum_value() {
                        #[cfg(target_os = "windows")]
                        Ok(file_transfer_send_request::FileType::Printer) => {
                            #[cfg(feature = "flutter")]
                            let action =
                                LocalConfig::get_option(keys::OPTION_PRINTER_INCOMING_JOB_ACTION);
                            #[cfg(not(feature = "flutter"))]
                            let action = "";
                            if action == "dismiss" {
                                // Just ignore the incoming print job.
                            } else {
                                let id = fs::get_next_job_id();
                                #[cfg(feature = "flutter")]
                                let allow_auto_print = LocalConfig::get_bool_option(
                                    keys::OPTION_PRINTER_ALLOW_AUTO_PRINT,
                                );
                                #[cfg(not(feature = "flutter"))]
                                let allow_auto_print = false;
                                if allow_auto_print {
                                    let printer_name = if action == "" {
                                        "".to_string()
                                    } else {
                                        LocalConfig::get_option(keys::OPTION_PRINTER_SELECTED_NAME)
                                    };
                                    self.handler.printer_response(id, _s.path, printer_name);
                                } else {
                                    self.handler.printer_request(id, _s.path);
                                }
                            }
                        }
                        _ => {}
                    },
                    Some(file_action::Union::SendConfirm(c)) => {
                        if let Some(job) = fs::get_job(c.id, &mut self.read_jobs) {
                            job.confirm(&c).await;
                        }
                    }
                    _ => {}
                },
                Some(message::Union::MessageBox(msgbox)) => {
                    if let Some(event) = virtual_display::add_failure(
                        &msgbox.msgtype,
                        &msgbox.title,
                        &msgbox.text,
                        &msgbox.link,
                    ) {
                        if !self.is_active_round()
                            || self
                                .peer_info
                                .virtual_displays
                                .as_ref()
                                .is_some_and(|d| d.request_id() != 0)
                            || self.virtual_display_event(event)
                                == virtual_display::Action::HideRestoreError
                        {
                            return true;
                        }
                    }
                    let mut link = msgbox.link;
                    if let Some(v) = config::HELPER_URL.get(&link as &str) {
                        link = v.to_string();
                    } else {
                        log::warn!("Message box ignore link {} for security", &link);
                        link = "".to_string();
                    }
                    self.handler
                        .msgbox(&msgbox.msgtype, &msgbox.title, &msgbox.text, &link);
                }
                Some(message::Union::VoiceCallRequest(request)) => {
                    if !request.is_connect && self.voice_call.close() {
                        self.handler.on_voice_call_closed("");
                    }
                }
                Some(message::Union::VoiceCallResponse(response)) => {
                    if self.voice_call.pending() == Some(response.req_timestamp) {
                        self.voice_call.answer(response.accepted);
                        if response.accepted {
                            self.handler.on_voice_call_started();
                        } else {
                            self.handler.on_voice_call_closed("");
                        }
                    }
                }
                Some(message::Union::PeerInfo(pi)) => {
                    if !self.is_active_round() {
                        return true;
                    }
                    self.handler.set_displays(&pi.displays);
                    self.handler.set_platform_additions(&pi.platform_additions);
                    if let Some(event) = self
                        .peer_info
                        .virtual_displays
                        .as_ref()
                        .and_then(|displays| displays.report(&pi.platform_additions))
                    {
                        if !self.send_virtual_display_add(event, peer).await {
                            return false;
                        }
                    }
                }
                Some(message::Union::ScreenshotResponse(response)) => {
                    self.handler.handle_screenshot_resp(response);
                }
                Some(message::Union::TerminalResponse(response)) => {
                    use base::message_proto::terminal_response::Union;
                    if let Some(Union::Opened(opened)) = &response.union {
                        if opened.success && !opened.service_id.is_empty() {
                            let mut lc = self.handler.lc.write().unwrap();
                            let key = lc.get_key_terminal_service_id().to_owned();
                            lc.set_option(key, opened.service_id.clone());
                        }
                    }
                    self.handler.handle_terminal_response(response);
                }
                _ => {}
            }
        }
        true
    }

    fn set_peer_info(&mut self, pi: &PeerInfo) {
        self.last_auto_fps = None;
        self.last_adaptive = false;
        self.adaptive = AdaptiveVideo::default();
        self.display_set = None;
        let offered = self.handler.lc.read().unwrap().video_receipt_window();
        let features = pi.features.as_ref();
        self.peer_info.adaptive_video = features.is_some_and(|f| f.adaptive_video);
        self.peer_info.numbered_receipts =
            features.is_some_and(|f| (1..=offered).contains(&f.video_receipt_window));
        self.peer_info.av1_page_agreed = self.peer_info.numbered_receipts
            && crate::av1_page::enabled()
            && features.is_some_and(|f| f.av1_page_agreed);
        self.peer_info.support_terminal = features.is_some_and(|f| f.terminal);
        self.peer_info.virtual_displays = None;

        if let Ok(platform_additions) =
            serde_json::from_str::<HashMap<String, serde_json::Value>>(&pi.platform_additions)
        {
            self.peer_info.virtual_displays =
                virtual_display::Displays::from_peer(&pi.platform, &platform_additions);
            self.peer_info.support_view_camera = platform_additions
                .get("support_view_camera")
                .map(|v| v.as_bool())
                .flatten()
                .unwrap_or(false);
        }
    }

    async fn handle_back_notification(&mut self, notification: BackNotification) -> bool {
        match notification.union {
            Some(back_notification::Union::BlockInputState(state)) => {
                self.handle_back_msg_block_input(
                    state.enum_value_or(back_notification::BlockInputState::BlkStateUnknown),
                    notification.details,
                )
                .await;
            }
            Some(back_notification::Union::PrivacyModeState(state)) => {
                if !self
                    .handle_back_msg_privacy_mode(
                        state.enum_value_or(back_notification::PrivacyModeState::PrvStateUnknown),
                        notification.details,
                        notification.impl_key,
                    )
                    .await
                {
                    return false;
                }
            }
            _ => {}
        }
        true
    }

    #[inline(always)]
    fn update_block_input_state(&mut self, on: bool) {
        self.handler.update_block_input_state(on);
    }

    async fn handle_back_msg_block_input(
        &mut self,
        state: back_notification::BlockInputState,
        details: String,
    ) {
        match state {
            back_notification::BlockInputState::BlkOnSucceeded => {
                self.update_block_input_state(true);
            }
            back_notification::BlockInputState::BlkOnFailed => {
                self.handler.msgbox(
                    "custom-error",
                    "Block user input",
                    if details.is_empty() {
                        "Failed"
                    } else {
                        &details
                    },
                    "",
                );
                self.update_block_input_state(false);
            }
            back_notification::BlockInputState::BlkOffSucceeded => {
                self.update_block_input_state(false);
            }
            back_notification::BlockInputState::BlkOffFailed => {
                self.handler.msgbox(
                    "custom-error",
                    "Unblock user input",
                    if details.is_empty() {
                        "Failed"
                    } else {
                        &details
                    },
                    "",
                );
            }
            _ => {}
        }
    }

    fn is_active_round(&self) -> bool {
        self.handler
            .connection_round_state
            .lock()
            .is_ok_and(|state| state.is_current_connected(self.round))
    }

    fn set_permission_flag(&self, flag: &RwLock<bool>, value: bool) -> bool {
        let mut flag = flag.write().unwrap();
        if !self.is_active_round() {
            return false;
        }
        *flag = value;
        true
    }

    fn update_privacy_mode(&mut self, impl_key: String, on: bool) {
        let mut config = self.handler.load_config();
        // The UI callback or config read may have overlapped a reconnect.
        if !self.is_active_round() {
            return;
        }
        config.privacy_mode.v = on;
        if on {
            // For compatibility, version < 1.2.4, the default value is 'privacy_mode_impl_mag'.
            let impl_key = if impl_key.is_empty() {
                "privacy_mode_impl_mag".to_string()
            } else {
                impl_key
            };
            config
                .options
                .insert("privacy-mode-impl-key".to_string(), impl_key);
        }
        self.handler.save_config(config);

        self.handler.update_privacy_mode();
    }

    async fn handle_back_msg_privacy_mode(
        &mut self,
        state: back_notification::PrivacyModeState,
        details: String,
        impl_key: String,
    ) -> bool {
        // The watchdog lets an in-progress handler finish during cancellation.
        // Leave the close handshake to the loop and ignore the old notification.
        if !self.is_active_round() {
            return true;
        }
        update_video_privacy(
            &mut self.video_threads,
            &mut self.confirmed_video_privacy,
            state,
        );
        match state {
            back_notification::PrivacyModeState::PrvOnByOther => {
                self.handler.msgbox(
                    "error",
                    "Connecting...",
                    "Someone turns on privacy mode, exit",
                    "",
                );
                return false;
            }
            back_notification::PrivacyModeState::PrvNotSupported => {
                self.handler
                    .msgbox("custom-error", "Privacy mode", "Unsupported", "");
                self.update_privacy_mode(impl_key, false);
            }
            back_notification::PrivacyModeState::PrvOnSucceeded => {
                self.peer_info.cancel_virtual_display_adds();
                self.handler
                    .msgbox("custom-nocancel", "Privacy mode", "Enter privacy mode", "");
                self.update_privacy_mode(impl_key, true);
            }
            back_notification::PrivacyModeState::PrvOnFailedDenied => {
                self.handler
                    .msgbox("custom-error", "Privacy mode", "Peer denied", "");
                self.update_privacy_mode(impl_key, false);
            }
            back_notification::PrivacyModeState::PrvOnFailedPlugin
            | back_notification::PrivacyModeState::PrvOnFailed => {
                self.handler.msgbox(
                    "custom-error",
                    "Privacy mode",
                    if details.is_empty() {
                        "Failed"
                    } else {
                        &details
                    },
                    "",
                );
                self.update_privacy_mode(impl_key, false);
            }
            back_notification::PrivacyModeState::PrvOffSucceeded => {
                self.handler
                    .msgbox("custom-nocancel", "Privacy mode", "Exit privacy mode", "");
                self.update_privacy_mode(impl_key, false);
            }
            back_notification::PrivacyModeState::PrvOffByPeer => {
                self.handler
                    .msgbox("custom-error", "Privacy mode", "Peer exit", "");
                self.update_privacy_mode(impl_key, false);
            }
            back_notification::PrivacyModeState::PrvOffFailed => {
                self.handler.msgbox(
                    "custom-error",
                    "Privacy mode",
                    if details.is_empty() {
                        "Failed to turn off"
                    } else {
                        &details
                    },
                    "",
                );
            }
            back_notification::PrivacyModeState::PrvOffUnknown => {
                self.handler
                    .msgbox("custom-error", "Privacy mode", "Turned off", "");
                // log::error!("Privacy mode is turned off with unknown reason");
                self.update_privacy_mode(impl_key, false);
            }
            _ => {}
        }
        true
    }

    #[cfg(all(target_os = "windows", not(feature = "flutter")))]
    fn check_clipboard_file_context(&self) {
        ContextSend::enable(self.handler.is_file_clipboard_required());
    }

    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    async fn handle_cliprdr_msg(&mut self, clip: base::message_proto::Cliprdr, _peer: &mut Stream) {
        if !self.can_exchange_clipboard_files() {
            return;
        }
        #[cfg(feature = "flutter")]
        if let Some(base::message_proto::cliprdr::Union::FormatList(_)) = &clip.union {
            if self.client_conn_id
                != clipboard::get_client_conn_id(&crate::flutter::get_cur_peer_id()).unwrap_or(0)
            {
                return;
            }
        }

        let Some(clip) = crate::clipboard_file::msg_2_clip(clip) else {
            log::warn!("failed to decode cliprdr msg from server peer");
            return;
        };

        #[cfg(any(
            target_os = "windows",
            all(target_os = "macos", feature = "unix-file-copy-paste")
        ))]
        if clip.is_beginning_message() {
            if let Err(e) = ContextSend::make_sure_enabled() {
                log::error!("Failed to start the file clipboard: {e}");
                return;
            }
        }
        if matches!(&clip, clipboard::ClipboardFile::FormatList { .. }) {
            self.initial_clipboard_pending = false;
        }
        #[cfg(target_os = "windows")]
        if let Err(e) = ContextSend::proc(|context| -> ResultType<()> {
            context
                .server_clip_file(self.client_conn_id, clip)
                .map_err(Into::into)
        }) {
            log::debug!("File clipboard request failed: {e}");
        }
        #[cfg(feature = "unix-file-copy-paste")]
        if crate::is_support_file_copy_paste_num(self.handler.lc.read().unwrap().version) {
            #[cfg(target_os = "macos")]
            if clipboard::platform::unix::macos::should_handle_msg(&clip) {
                if let Err(e) = ContextSend::proc(|context| -> ResultType<()> {
                    context
                        .server_clip_file(self.client_conn_id, clip)
                        .map_err(Into::into)
                }) {
                    log::error!("Failed to handle file clipboard message: {e}");
                }
                return;
            }
            for msg in unix_file_clip::serve_clip_messages(
                ClipboardSide::Client,
                clip,
                self.client_conn_id,
            ) {
                allow_err!(_peer.send(&msg).await);
            }
        }
    }

    fn new_video_thread(&mut self, display: usize) {
        let round = self.round;
        let Some(timer) = self.first_frame_timer.clone() else {
            return;
        };
        let video_queue = Arc::new(VideoQueue::default());
        let decode_fps = Arc::new(RwLock::new(None));
        let frame_stats = Arc::new(RwLock::new(VideoFrameStats::default()));
        let video_thread = VideoThread {
            video_queue: video_queue.clone(),
            decode_fps: decode_fps.clone(),
            frame_stats: frame_stats.clone(),
            fps_control: Default::default(),
        };
        let handler = self.handler.ui_handler.clone();
        let connection_round = self.handler.connection_round_state.clone();
        crate::client::start_video_thread(
            self.handler.clone(),
            round,
            display,
            video_queue,
            decode_fps,
            self.chroma.clone(),
            move |display: usize,
                  video: &mut client::VideoHandler,
                  pixelbuffer: bool,
                  arrived: std::time::Instant,
                  started: std::time::Instant| {
                let decoded = std::time::Instant::now();
                let rgb = video.decoder.last_rgb_time();
                let size = if pixelbuffer {
                    let size = (video.rgb.w, video.rgb.h);
                    handler.on_rgba(display, &mut video.rgb);
                    size
                } else {
                    #[cfg(all(feature = "vram", feature = "flutter"))]
                    handler.on_texture(display, &video.texture)?;
                    (video.texture.w, video.texture.h)
                };
                let submitted = std::time::Instant::now();
                {
                    let mut stats = frame_stats.write().unwrap();
                    stats.submitted(arrived, submitted);
                    stats.size = size;
                    let codec = video.decoder.format();
                    if stats.codec.is_some_and(|previous| previous != codec) {
                        stats.times = Default::default();
                    }
                    stats.codec = Some(codec);
                    stats.times.frame(
                        arrived,
                        started,
                        decoded,
                        submitted,
                        rgb,
                        video.decoder.output_path(),
                    );
                }
                if let Some(elapsed_ms) = timer.complete() {
                    if connection_round
                        .lock()
                        .is_ok_and(|state| state.is_current_connected(round))
                    {
                        log::info!("First decoded frame: round={round}, elapsed_ms={elapsed_ms}");
                        handler.first_frame_time(round, elapsed_ms);
                    }
                }
                Ok(())
            },
        );
        self.video_threads.insert(display, video_thread);
        if self.video_threads.len() == 1 {
            let auto_record = LocalConfig::get_bool_option(keys::OPTION_ALLOW_AUTO_RECORD_OUTGOING);
            self.update_record_state(|lc| lc.record_state = auto_record);
        }
    }

    fn update_record_state(&mut self, update: impl FnOnce(&mut client::LoginConfigHandler)) {
        let start = {
            let mut login = self.handler.lc.write().unwrap();
            if !self.is_active_round() {
                return;
            }
            update(&mut login);
            login.record_state = login.record_state && login.record_permission;
            login.record_state
        };
        if self.last_record_state == start {
            return;
        }
        self.last_record_state = start;
        log::info!("record screen start: {start}");
        // update local
        for (_, v) in self.video_threads.iter_mut() {
            v.video_queue.control(VideoData::RecordScreen(start));
        }
        self.handler.update_record_status(start);
        // update remote
        let mut misc = Misc::new();
        misc.set_client_record_status(start);
        let mut msg = Message::new();
        msg.set_misc(misc);
        self.sender.send(Data::Message(msg)).ok();
    }

    /// A shape that decoded, for the UI to ask for again; see `Session::cursor_shapes`.
    #[cfg(feature = "flutter")]
    fn keep_cursor_shape(&self, shape: CursorData) {
        self.handler
            .cursor_shapes
            .write()
            .unwrap()
            .insert(shape.id, shape);
    }

    fn dedupes_cursors(&self) -> bool {
        !crate::is_peer_naming_cursors_by_content(self.handler.lc.read().unwrap().version)
    }

    /// A shape the UI already has, under whatever handle, is only selected.
    fn set_cursor_data_by_content(&mut self, cd: CursorData) {
        let peer_id = cd.id;
        let id = CursorDedupe::name(&cd);
        if self.cursor_dedupe.has_decoded(id) {
            self.cursor_dedupe.record(peer_id, id);
            self.handler.set_cursor_id(id.to_string());
            return;
        }
        #[cfg(feature = "flutter")]
        let compressed = cd.colors.clone();
        match decode_cursor_data(cd) {
            Ok(mut cd) => {
                cd.id = id;
                self.cursor_dedupe.record(peer_id, id);
                #[cfg(feature = "flutter")]
                self.keep_cursor_shape(cursor_shape(id, &cd, &compressed));
                self.handler.set_cursor_data(cd);
            }
            Err(err) => {
                log::warn!("Rejected cursor {peer_id}: {err}");
                self.handler
                    .set_cursor_id(self.cursor_dedupe.rejected(peer_id, id).to_string());
            }
        }
    }
}

/// A shape that decoded, still compressed, under the id the UI knows it by. Copied once it
/// decoded: the message's colors may be a slice of a larger received buffer, which a clone
/// would keep alive.
#[cfg(feature = "flutter")]
fn cursor_shape(id: u64, cd: &CursorData, compressed: &[u8]) -> CursorData {
    CursorData {
        id,
        hotx: cd.hotx,
        hoty: cd.hoty,
        width: cd.width,
        height: cd.height,
        colors: compressed.to_vec().into(),
        ..Default::default()
    }
}

/// The RGBA of a shape kept by `Session::cursor_shapes`, for the UI to draw it again.
#[cfg(any(feature = "flutter", test))]
pub(crate) fn kept_cursor_rgba(shape: CursorData) -> hbb_common::ResultType<CursorData> {
    decode_cursor_data(shape)
}

// Both UI handlers receive validated, uncompressed RGBA from the receive loop.
fn decode_cursor_data(data: CursorData) -> hbb_common::ResultType<CursorData> {
    use hbb_common::{anyhow::anyhow, bail};

    // Limit decoded cursor data to 1 MiB before JSON serialization.
    const MAX_CURSOR_SIZE: i32 = 512;
    const RGBA_CHANNELS: usize = 4;

    let mut cd = data;
    if !(1..=MAX_CURSOR_SIZE).contains(&cd.width) || !(1..=MAX_CURSOR_SIZE).contains(&cd.height) {
        bail!("invalid source size {}x{}", cd.width, cd.height);
    }
    if !(0..cd.width).contains(&cd.hotx) || !(0..cd.height).contains(&cd.hoty) {
        bail!(
            "hotspot ({},{}) is outside the cursor image",
            cd.hotx,
            cd.hoty
        );
    }
    let expected = (cd.width as usize)
        .checked_mul(cd.height as usize)
        .and_then(|pixels| pixels.checked_mul(RGBA_CHANNELS))
        .ok_or_else(|| anyhow!("cursor RGBA size overflow"))?;
    let max_compressed_size = zstd::zstd_safe::compress_bound(expected);
    if cd.colors.len() > max_compressed_size {
        bail!(
            "compressed cursor data too large: {} bytes (limit {max_compressed_size})",
            cd.colors.len()
        );
    }
    let colors = zstd::bulk::decompress(&cd.colors, expected)?;
    if colors.len() != expected {
        bail!(
            "invalid RGBA length: expected {expected}, got {}",
            colors.len()
        );
    }
    cd.colors = colors.into();
    Ok(cd)
}

/// Gives the UI one id per shape for a peer that names shapes by handle, so the UI decodes and
/// keeps a shape once however many handles it arrives under. Nothing is dropped for the
/// connection: the peer sends a shape once and may select any handle it named again.
#[derive(Default)]
struct CursorDedupe {
    ids: HashMap<u64, u64>,
    // The shapes given to the UI, by content id: whether one that arrives needs decoding.
    decoded: HashSet<u64>,
}

impl CursorDedupe {
    /// Hashes the compressed colors: one peer compresses the same pixels to the same bytes, and
    /// a shape seen before is then never decompressed again.
    fn name(cd: &CursorData) -> u64 {
        crate::cursor_content_id(cd.width, cd.height, cd.hotx, cd.hoty, &cd.colors)
    }

    fn id(&self, peer_id: u64) -> u64 {
        self.ids.get(&peer_id).copied().unwrap_or(peer_id)
    }

    fn has_decoded(&self, id: u64) -> bool {
        self.decoded.contains(&id)
    }

    /// Names the handle once its shape decoded, now or before.
    fn record(&mut self, peer_id: u64, id: u64) {
        self.ids.insert(peer_id, id);
        self.decoded.insert(id);
    }

    /// Names a known handle by the content of a shape that did not decode, which is never
    /// marked decoded: the UI has no shape under it, now or when the handle is selected again,
    /// and the shape the handle named before is not shown in its place. A handle never seen is
    /// not filed, so what a peer sends that does not decode takes no room.
    fn rejected(&mut self, peer_id: u64, id: u64) -> u64 {
        if let Some(named) = self.ids.get_mut(&peer_id) {
            *named = id;
        }
        id
    }
}

struct RemoveJob {
    files: Vec<FileEntry>,
    path: String,
    sep: &'static str,
    is_remote: bool,
    no_confirm: bool,
    last_update_job_status: Instant,
}

impl RemoveJob {
    fn new(files: Vec<FileEntry>, path: String, sep: &'static str, is_remote: bool) -> Self {
        Self {
            files,
            path,
            sep,
            is_remote,
            no_confirm: false,
            last_update_job_status: Instant::now(),
        }
    }

}

#[derive(Debug, Default)]
struct FpsControl {
    refresh_times: usize,
    last_refresh_instant: Option<Instant>,
    idle_counter: usize,
    had_decode_rate: bool,
    late: Option<Duration>,
}

impl FpsControl {
    fn reset_history(&mut self) {
        self.idle_counter = 0;
        self.late = None;
    }

    // Only two growing, live samples call for slowing the encoder. A completed
    // catch-up, a lone last picture or a gap on a static display shouldn't.
    fn falling_behind(&mut self, sample: &QueueSample, fps: usize) -> bool {
        let threshold = Duration::from_secs(3) / fps.clamp(1, 120) as u32;
        let late = sample.depth > 1 && sample.oldest >= threshold;
        let growing = self.late.is_some_and(|previous| sample.oldest > previous);
        self.late = late.then_some(sample.oldest);
        late && growing
    }
}

// Feedback is aggregated once per status interval. Each display contributes
// only its current work, so an idle second monitor cannot throttle an active one.
struct DecodeFeedback {
    requested: usize,
    current_cap: Option<usize>,
    limit: usize,
    sampled: bool,
    ready: bool,
    queued: bool,
    overloaded: bool,
}

impl DecodeFeedback {
    fn new(requested: usize) -> Self {
        Self {
            requested,
            current_cap: None,
            limit: requested,
            sampled: false,
            ready: true,
            queued: false,
            overloaded: false,
        }
    }

    fn observe(
        &mut self,
        ctl: &mut FpsControl,
        direct: bool,
        rendered: i32,
        sample: &QueueSample,
        decode_fps: usize,
    ) {
        let queued = sample.depth;
        let pace = self
            .current_cap
            .unwrap_or(self.requested)
            .min(self.requested);
        let budget = decode_fps.saturating_mul(if direct { 9 } else { 8 }) / 10;
        // Idle intervals neither advance nor erase recovery. A cursor blink
        // must not impose an old throughput estimate on a busy display.
        let blink = rendered == 1 && pace > 1 && budget < self.requested;
        if queued <= 1 && (rendered == 0 || blink) {
            ctl.late = None;
            return;
        }
        self.sampled = true;
        let period = Duration::from_secs(1) / pace.clamp(1, 120) as u32;
        self.queued |= queued > 1 && sample.oldest >= period;
        let budget = if queued <= 1 && rendered >= pace as i32 {
            budget.max(pace)
        } else {
            budget.max(1)
        };
        self.limit = self.limit.min(budget);
        // Leave decoding headroom once a quarter second is waiting. A single
        // incoming frame (including low-FPS sessions) is not congestion.
        self.overloaded |= ctl.falling_behind(sample, pace) || queued > (decode_fps / 4).max(2);
        ctl.idle_counter = if queued <= 1 {
            ctl.idle_counter.saturating_add(1)
        } else {
            0
        };
        self.ready &= ctl.idle_counter >= 3;
    }

    fn target(&self, last: Option<usize>) -> Option<usize> {
        if !self.sampled {
            return None;
        }
        let previous = last.unwrap_or(self.requested);
        // Match the quarter-rate cut at low FPS. A fixed three-frame step
        // would keep a 1 FPS stream from recovering even to 2 FPS.
        let recovery_step = previous.div_ceil(4).min(3);
        let target = if self.overloaded {
            self.limit.min(previous.saturating_mul(3) / 4).max(1)
        } else if last.is_none()
            || previous > self.requested
            || (self.queued && self.limit < previous)
            || (self.ready
                && self.limit > previous
                && (self.limit == self.requested || self.limit - previous >= recovery_step))
        {
            self.limit
        } else {
            return None;
        };
        (last != Some(target)).then_some(target)
    }
}

fn is_video_input(msg: &Message) -> bool {
    use crate::common::input::{
        MOUSE_TYPE_DOWN, MOUSE_TYPE_MASK, MOUSE_TYPE_TRACKPAD, MOUSE_TYPE_UP, MOUSE_TYPE_WHEEL,
    };
    match &msg.union {
        Some(message::Union::KeyEvent(_) | message::Union::PointerDeviceEvent(_)) => true,
        Some(message::Union::MouseEvent(m)) => matches!(
            m.mask & MOUSE_TYPE_MASK,
            MOUSE_TYPE_DOWN | MOUSE_TYPE_UP | MOUSE_TYPE_WHEEL | MOUSE_TYPE_TRACKPAD
        ),
        _ => false,
    }
}

#[derive(Default)]
struct VideoFrameStats {
    count: usize,
    codec: Option<CodecFormat>,
    last_arrival: Option<std::time::Instant>,
    peak_latency: Duration,
    times: crate::common::media_timing::Receiver,
    size: (usize, usize),
}

impl VideoFrameStats {
    fn submitted(&mut self, arrived: std::time::Instant, submitted: std::time::Instant) {
        let latency = submitted.saturating_duration_since(arrived);
        self.peak_latency = if self.count == 0 {
            latency
        } else {
            self.peak_latency.max(latency)
        };
        self.count += 1;
        self.last_arrival = Some(arrived);
    }

    fn initial_rate(&self, since: std::time::Instant) -> Option<usize> {
        // Use a conservative floor including queueing and submission. A new
        // frame after the interval was sampled belongs to the next decision.
        // Normal headroom and the three clean intervals still apply.
        (self.count == 0
            && self.last_arrival? >= since
            && self.peak_latency <= Duration::from_millis(100))
        .then_some(10)
    }
}

struct DisplaySelection {
    displays: Vec<i32>,
    since: std::time::Instant,
}

impl DisplaySelection {
    fn contains(&self, display: usize) -> bool {
        self.displays.contains(&(display as i32))
    }

    fn has_fresh_frame(&self, threads: &HashMap<usize, VideoThread>) -> bool {
        // Both screens may finish in the same tick and then stay static. Require
        // a decoded frame that arrived after this complete selection was sent.
        self.displays.iter().any(|&display| {
            threads.get(&(display as usize)).is_some_and(|thread| {
                thread
                    .frame_stats
                    .read()
                    .unwrap()
                    .last_arrival
                    .is_some_and(|t| t >= self.since)
            })
        })
    }
}

struct VideoThread {
    video_queue: Arc<VideoQueue>,
    decode_fps: Arc<RwLock<Option<usize>>>,
    frame_stats: Arc<RwLock<VideoFrameStats>>,
    fps_control: FpsControl,
}

impl VideoThread {
    fn expect_key_frame(&mut self) {
        self.video_queue.expect_key();
        self.fps_control.reset_history();
        self.fps_control.last_refresh_instant = Some(Instant::now());
    }
}

impl Drop for VideoThread {
    fn drop(&mut self) {
        self.video_queue.close();
    }
}

// The saved option may already be on when the first frame triggers an
// automatic request. Track acknowledgements per connection, before UI callbacks.
fn update_video_privacy(
    threads: &mut HashMap<usize, VideoThread>,
    confirmed: &mut Option<bool>,
    state: back_notification::PrivacyModeState,
) {
    use back_notification::PrivacyModeState::*;
    let enabled = match state {
        PrvOnByOther => {
            // This session must exit. Close every decoder before the close drain.
            threads.clear();
            return;
        }
        PrvOnSucceeded => true,
        // A failed activation can have temporarily switched displays before rollback.
        PrvOffSucceeded | PrvOffByPeer | PrvOffUnknown | PrvOnFailed | PrvOnFailedPlugin => false,
        _ => return,
    };
    if confirmed.replace(enabled) != Some(enabled) {
        for thread in threads.values() {
            thread.video_queue.invalidate_output();
        }
    }
}

#[cfg(test)]
#[cfg(feature = "flutter")]
mod tests {
    use super::*;
    use crate::flutter::FlutterHandler;
    use hbb_common::timeout;

    /// A round's `Remote` over a loopback pair, before any login: what it sends to `peer`
    /// arrives at `far`.
    async fn remote_and_peer() -> (Remote<FlutterHandler>, Stream, Stream) {
        let listener = hbb_common::tcp::new_listener("127.0.0.1:0", false)
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let (peer, accepted) = tokio::join!(
            hbb_common::socket_client::connect_tcp(addr.to_string(), 3000),
            listener.accept()
        );
        let (accepted, far_addr) = accepted.unwrap();
        let far = Stream::Tcp(hbb_common::tcp::FramedStream::from(accepted, far_addr));
        let (sender, receiver) = mpsc::unbounded_channel::<Data>();
        let session = Session::<FlutterHandler>::default();
        let (round, _) = session.connection_round_state.lock().unwrap().begin(true).unwrap();
        assert!(session.connection_round_state.lock().unwrap().set_connected(round));
        let remote = Remote::new(session, receiver, sender, round);
        (remote, peer.unwrap(), far)
    }

    #[tokio::test]
    async fn print_destinations_follow_their_jobs_until_expiry_or_cancellation() {
        let (mut remote, mut peer, _far) = remote_and_peer().await;
        *remote.handler.sender.write().unwrap() = Some(remote.sender.clone());
        for id in [11, 12] {
            remote.handler.printer_response(
                id,
                format!("RustDesk://FsJob//Printer/{id}"),
                format!("fixture-{id}"),
            );
            let data = remote.receiver.try_recv().unwrap();
            assert!(remote.handle_msg_from_ui(data, &mut peer).await);
        }
        assert_eq!(remote.write_jobs.len(), 2);
        assert!(!serde_json::to_string(&remote.write_jobs).unwrap().contains("fixture-"));
        let expired = fs::new_error(11, crate::common::PRINT_JOB_EXPIRED, -1);
        let bytes = expired.write_to_bytes().unwrap();
        assert!(remote.handle_msg_from_peer(&bytes, &mut peer).await);
        assert_eq!(remote.write_jobs.len(), 1);
        assert_eq!(remote.write_jobs[0].id, 12);
        assert_eq!(remote.write_jobs[0].printer_name.as_deref(), Some("fixture-12"));

        remote.cancel_transfer_job(12, &mut peer).await;
        assert!(remote.write_jobs.is_empty());
    }

    #[tokio::test]
    async fn upload_keeps_a_paused_resume_point_until_the_receiver_replies() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        remote.is_connected = true;
        remote.handler.lc.write().unwrap().conn_type = ConnType::FILE_TRANSFER;
        let path = std::env::temp_dir().join(format!("receipt-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, []).unwrap();

        for id in 1..=3 {
            remote.read_jobs.push(
                fs::TransferJob::new_read(
                    id,
                    fs::JobType::Generic,
                    "target".into(),
                    fs::DataSource::FilePath(path.clone()),
                    0,
                    false,
                    false,
                    false,
                )
                .unwrap(),
            );
            for eof in [true, false] {
                remote.send_next_upload(&mut peer).await.unwrap();
                let bytes = timeout(2000, far.next()).await.unwrap().unwrap().unwrap();
                let msg = Message::parse_from_bytes(&bytes).unwrap();
                let response = msg.file_response();
                if eof {
                    assert_eq!(response.block().id, id);
                    assert!(response.block().data.is_empty());
                } else {
                    assert_eq!(response.done().id, id);
                    assert_eq!(response.done().file_num, 1);
                }
                let saved = remote.transfer_snapshot().unwrap().unwrap();
                assert_eq!(saved.read_jobs.len(), 1);
                let meta: fs::TransferJobMeta = serde_json::from_str(&saved.read_jobs[0]).unwrap();
                assert!(meta.paused);
                assert_eq!((meta.id, meta.file_num), (id, 0));
            }
            if id == 3 {
                remote.cancel_transfer_job(id, &mut peer).await;
            } else {
                let reply = if id == 1 {
                    fs::new_done(id, 1)
                } else {
                    fs::new_error(id, "failed", 0)
                };
                let bytes = reply.write_to_bytes().unwrap();
                assert!(remote.handle_msg_from_peer(&bytes, &mut peer).await);
            }
            assert!(remote
                .transfer_snapshot()
                .unwrap()
                .unwrap()
                .read_jobs
                .is_empty());
        }
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn empty_removal_preview_releases_the_job() {
        let (mut remote, mut peer, _far) = remote_and_peer().await;
        remote.remove_jobs.insert(
            7,
            RemoveJob::new(Vec::new(), "empty".into(), "/", true),
        );
        let listing = fs::new_dir(7, "empty".into(), vec![]);
        let bytes = listing.write_to_bytes().unwrap();
        assert!(remote.handle_msg_from_peer(&bytes, &mut peer).await);
        assert!(!remote.remove_jobs.contains_key(&7));
        assert!(remote.receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_failed_removal_stops_the_batch_before_scheduling_another_file() {
        let (mut remote, _peer, _far) = remote_and_peer().await;
        let files = vec![FileEntry::default(), FileEntry::default()];
        let mut job = RemoveJob::new(files, "test".into(), "/", true);
        job.no_confirm = true;
        remote.remove_jobs.insert(7, job);
        remote.handle_job_status(7, 0, Some("not removed".into()));
        assert!(!remote.remove_jobs.contains_key(&7));
        assert!(remote.receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn interrupted_sends_preserve_requested_downloads_but_not_cancelled_ones() {
        let (mut remote, ..) = remote_and_peer().await;
        remote.is_connected = true;
        remote.handler.lc.write().unwrap().conn_type = ConnType::FILE_TRANSFER;
        let (stream, _unread) = tokio::io::duplex(1);
        let mut peer = Stream::Tcp(hbb_common::tcp::FramedStream::from(
            stream,
            "127.0.0.1:0".parse().unwrap(),
        ));
        let request = Data::SendFiles((
            19,
            fs::JobType::Generic,
            "report.pdf".into(),
            "saved.pdf".into(),
            0,
            false,
            true,
        ));
        // Poll once and drop the pending send, as the connection watchdog does.
        tokio::select! {
            biased;
            _ = remote.handle_msg_from_ui(request, &mut peer) => panic!("request should block"),
            _ = std::future::ready(()) => {}
        }
        let saved = remote.transfer_snapshot().unwrap().unwrap();
        assert_eq!(saved.write_jobs.len(), 1);
        let job: fs::TransferJobMeta = serde_json::from_str(&saved.write_jobs[0]).unwrap();
        assert_eq!(job.id, 19);
        assert_eq!(job.remote, "report.pdf");
        assert_eq!(job.to, "saved.pdf");

        // A cancelled job must stay out of the snapshot even if the peer cannot be notified.
        let (stream, _unread_cancel) = tokio::io::duplex(1);
        let mut peer = Stream::Tcp(hbb_common::tcp::FramedStream::from(
            stream,
            "127.0.0.1:0".parse().unwrap(),
        ));
        tokio::select! {
            biased;
            _ = remote.handle_msg_from_ui(Data::CancelJob(job.id), &mut peer) => {
                panic!("cancellation should block")
            }
            _ = std::future::ready(()) => {}
        }
        assert!(remote.transfer_snapshot().unwrap().unwrap().write_jobs.is_empty());
    }

    #[tokio::test]
    async fn ambiguous_restore_rejects_late_callbacks_without_losing_other_checkpoints() {
        let (sender, receiver) = mpsc::unbounded_channel();
        let session = Session::<FlutterHandler>::default();
        session.lc.write().unwrap().conn_type = ConnType::FILE_TRANSFER;
        let mut remote = Remote::new(session, receiver, sender, 1);
        remote.is_connected = true;
        let (stream, _other) = tokio::io::duplex(64);
        let mut peer = Stream::Tcp(hbb_common::tcp::FramedStream::from(
            stream,
            "127.0.0.1:0".parse().unwrap(),
        ));
        let first = fs::TransferJobMeta {
            id: 1,
            remote: "remote".into(),
            to: "local".into(),
            file_num: 1,
            is_remote: true,
            entry_name: Some([1; 32]),
            ..Default::default()
        };
        for digest in [Some([2; 32]), None] {
            let mut other = first.clone();
            other.id = 2;
            other.entry_name = digest;
            let mut valid = first.clone();
            valid.id = 3;
            valid.show_hidden = true;
            remote.rejected_restores.clear();
            remote.pending_restores = vec![first.clone(), valid, other];
            let before = remote.transfer_snapshot().unwrap().unwrap();
            assert_eq!(before.write_jobs.len(), 3);
            for id in [2, 1, 4] {
                let add = Data::AddJob((
                    id,
                    fs::JobType::Generic,
                    "remote".into(),
                    "local".into(),
                    1,
                    false,
                    true,
                ));
                assert!(remote.handle_msg_from_ui(add, &mut peer).await);
                assert!(remote.write_jobs.is_empty());
                assert_eq!(remote.rejected_restores.len(), 1);
                let saved = remote.transfer_snapshot().unwrap().unwrap();
                assert_eq!(saved.write_jobs.len(), 1);
                let kept: fs::TransferJobMeta = serde_json::from_str(&saved.write_jobs[0]).unwrap();
                assert_eq!(kept.id, 3);
            }
        }
    }

    #[tokio::test]
    async fn interrupted_restore_keeps_only_unclaimed_and_unfinished_transfers() {
        let (mut remote, mut peer, _far) = remote_and_peer().await;
        remote.is_connected = true;
        remote.handler.lc.write().unwrap().conn_type = ConnType::FILE_TRANSFER;
        remote.pending_restores = vec![
            fs::TransferJobMeta {
                remote: "from-peer".into(),
                to: "to-local".into(),
                is_remote: true,
                file_num: 8,
                ..Default::default()
            },
            fs::TransferJobMeta {
                remote: "to-peer".into(),
                to: "from-local".into(),
                paused: true,
                ..Default::default()
            },
        ];
        let saved = remote.transfer_snapshot().unwrap().unwrap();
        assert_eq!((saved.write_jobs.len(), saved.read_jobs.len()), (1, 1));
        let add = Data::AddJob((
            9, fs::JobType::Generic, "from-peer".into(), "to-local".into(), 8, false, true,
        ));
        assert!(remote.handle_msg_from_ui(add, &mut peer).await);
        let saved = remote.transfer_snapshot().unwrap().unwrap();
        assert_eq!(saved.write_jobs.len(), 1);
        let active: fs::TransferJobMeta = serde_json::from_str(&saved.write_jobs[0]).unwrap();
        assert_eq!((active.id, active.file_num), (9, 8));
        assert!(remote.handle_msg_from_ui(Data::CancelJob(9), &mut peer).await);
        let saved = remote.transfer_snapshot().unwrap().unwrap();
        assert!(saved.write_jobs.is_empty());
        assert_eq!(saved.read_jobs.len(), 1);
        let remaining: fs::TransferJobMeta = serde_json::from_str(&saved.read_jobs[0]).unwrap();
        assert!(remaining.paused);
        assert_eq!(remaining.remote, "to-peer");
    }

    #[tokio::test]
    async fn only_a_connected_file_session_can_clear_transfer_jobs() {
        let (mut remote, mut peer, _far) = remote_and_peer().await;
        let lc = remote.handler.lc.clone();
        remote.is_connected = true;
        for kind in [
            ConnType::DEFAULT_CONN,
            ConnType::TERMINAL,
            ConnType::VIEW_CAMERA,
        ] {
            lc.write().unwrap().conn_type = kind;
            assert!(remote.transfer_snapshot().unwrap().is_none());
        }
        lc.write().unwrap().conn_type = ConnType::FILE_TRANSFER;
        remote.is_connected = false;
        let mut login = LoginResponse::new();
        login.set_peer_info(base::message_proto::PeerInfo::default());
        let mut message = Message::new();
        message.set_login_response(login);
        let bytes = message.write_to_bytes().unwrap();
        assert!(!remote.handle_msg_from_peer(&bytes, &mut peer).await);
        assert!(remote.transfer_snapshot().unwrap().is_none());
        remote.is_connected = true;
        assert_eq!(
            remote.transfer_snapshot().unwrap(),
            Some(TransferSerde::default())
        );
        lc.write().unwrap().cli_identity = Some("other-profile".into());
        assert!(remote.transfer_snapshot().unwrap().is_none());
    }

    #[tokio::test]
    async fn voice_call_cancel_retires_the_request_and_stale_replies_leave_the_next_one_alone() {
        let (mut remote, mut peer, _far) = remote_and_peer().await;
        for close_by_peer in [true, false] {
            assert!(
                remote
                    .handle_msg_from_ui(Data::NewVoiceCall, &mut peer)
                    .await
            );
            let pending = remote.voice_call.pending().unwrap();
            let stale = client::new_voice_call_response(pending - 1, false);
            let bytes = stale.write_to_bytes().unwrap();
            assert!(remote.handle_msg_from_peer(&bytes, &mut peer).await);
            assert_eq!(remote.voice_call.pending(), Some(pending));

            if close_by_peer {
                let bytes = new_voice_call_request(false).write_to_bytes().unwrap();
                assert!(remote.handle_msg_from_peer(&bytes, &mut peer).await);
            } else {
                assert!(
                    remote
                        .handle_msg_from_ui(Data::CloseVoiceCall, &mut peer)
                        .await
                );
            }
            assert!(remote.voice_call.pending().is_none());
            let late = client::new_voice_call_response(pending, true);
            let bytes = late.write_to_bytes().unwrap();
            assert!(remote.handle_msg_from_peer(&bytes, &mut peer).await);
            assert!(!remote.voice_call.active());
        }
    }

    #[tokio::test]
    async fn only_established_legacy_approval_desktops_need_a_new_click() {
        let (mut remote, _peer, _far) = remote_and_peer().await;
        let lc = remote.handler.lc.clone();
        lc.write().unwrap().version = hbb_common::get_version_number("1.5.1");
        remote.is_connected = true;
        assert!(!remote.legacy_approval_session()); // normal login
        assert!(lc.write().unwrap().set_login_method("request-approval"));
        remote.is_connected = false;
        assert!(!remote.legacy_approval_session()); // still negotiating
        remote.is_connected = true;
        for (version, manual) in [
            ("", false),
            ("1.5.1", true),
            ("1.5.3-r14101", true),
            ("1.5.4", false),
            ("1.5.5", false),
            ("2.0.0", false),
        ] {
            lc.write().unwrap().version = hbb_common::get_version_number(version);
            assert_eq!(remote.legacy_approval_session(), manual, "{version}");
        }
        lc.write().unwrap().version = hbb_common::get_version_number("1.5.3");
        for ty in [
            ConnType::TERMINAL,
            ConnType::FILE_TRANSFER,
            ConnType::PORT_FORWARD,
            ConnType::VIEW_CAMERA,
        ] {
            lc.write().unwrap().conn_type = ty;
            assert!(!remote.legacy_approval_session());
        }
        lc.write().unwrap().conn_type = ConnType::DEFAULT_CONN;
        lc.write().unwrap().mark_restarting_remote_device();
        assert!(!remote.legacy_approval_session());
        lc.write().unwrap().clear_restarting_remote_device();
        assert!(remote.legacy_approval_session());
        assert!(!client::check_if_retry(
            "error-manual-reconnect",
            "Connection Error",
            "Disconnected",
            false
        ));
        assert!(client::check_if_retry(
            "error",
            "Connection Error",
            "Reset by the peer",
            false
        ));
    }

    async fn arrives(far: &mut Stream) -> bool {
        matches!(hbb_common::timeout(300, far.next()).await, Ok(Some(Ok(_))))
    }

    fn clipboard() -> Data {
        let mut msg = Message::new();
        msg.set_clipboard(Clipboard {
            content: b"copied while this login was pending".to_vec().into(),
            ..Default::default()
        });
        Data::Message(msg)
    }

    fn auth_2fa() -> Data {
        let mut msg = Message::new();
        msg.set_auth_2fa(Auth2FA {
            code: "123456".to_owned(),
            ..Default::default()
        });
        Data::Message(msg)
    }

    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    #[tokio::test]
    async fn queued_clipboard_file_data_rechecks_the_session_permissions() {
        use clipboard::ClipboardFile;
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        let lc = remote.handler.lc.clone();
        lc.write().unwrap().conn_type = ConnType::DEFAULT_CONN;
        lc.write().unwrap().config.enable_file_copy_paste.v = true;
        *remote.handler.server_keyboard_enabled.write().unwrap() = true;
        *remote.handler.server_file_transfer_enabled.write().unwrap() = true;
        let response = ClipboardFile::FileContentsResponse {
            stream_id: 4,
            msg_flags: 1,
            requested_data: vec![7],
        };
        remote.client_conn_id = 1;
        assert!(!remote.can_exchange_clipboard_files());
        remote.is_connected = true;
        remote.client_conn_id = 0;
        assert!(!remote.can_exchange_clipboard_files());
        remote.client_conn_id = 1;
        assert!(remote.can_exchange_clipboard_files());
        *remote.handler.server_keyboard_enabled.write().unwrap() = false;
        assert!(!remote.can_exchange_clipboard_files());
        *remote.handler.server_keyboard_enabled.write().unwrap() = true;
        lc.write().unwrap().config.view_only.v = true;
        assert!(!remote.can_exchange_clipboard_files());
        lc.write().unwrap().config.view_only.v = false;
        lc.write().unwrap().config.enable_file_copy_paste.v = false;
        assert!(!remote.can_exchange_clipboard_files());
        lc.write().unwrap().config.enable_file_copy_paste.v = true;
        lc.write().unwrap().conn_type = ConnType::TERMINAL;
        assert!(!remote.can_exchange_clipboard_files());
        lc.write().unwrap().conn_type = ConnType::DEFAULT_CONN;
        *remote.handler.server_file_transfer_enabled.write().unwrap() = false;
        remote
            .handle_local_clipboard_msg(&mut peer, response.clone())
            .await;
        let payload = crate::clipboard_file::clip_2_msg(response.clone());
        assert!(
            remote
                .handle_msg_from_ui(Data::Message(payload), &mut peer)
                .await
        );
        assert!(!arrives(&mut far).await);
        *remote.handler.server_file_transfer_enabled.write().unwrap() = true;
        remote.handle_local_clipboard_msg(&mut peer, response).await;
        assert!(arrives(&mut far).await);
    }

    // A clipboard queued before this round's login stays here; what the login itself sends
    // through the same queue does not.
    #[tokio::test]
    async fn a_clipboard_queued_before_this_rounds_login_is_dropped() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        assert!(!remote.is_connected);
        *remote.handler.server_keyboard_enabled.write().unwrap() = true;
        *remote.handler.server_clipboard_enabled.write().unwrap() = true;
        assert!(remote.handle_msg_from_ui(clipboard(), &mut peer).await);
        assert!(
            !arrives(&mut far).await,
            "a clipboard went out before the login"
        );
        assert!(remote.handle_msg_from_ui(auth_2fa(), &mut peer).await);
        assert!(arrives(&mut far).await, "the 2FA code was held back");

        remote.is_connected = true;
        assert!(remote.handle_msg_from_ui(clipboard(), &mut peer).await);
        assert!(
            arrives(&mut far).await,
            "a clipboard after the login was held back"
        );
    }

    #[tokio::test]
    async fn clipboard_and_recording_do_not_outlive_their_permissions_or_round() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        let session = remote.handler.clone();
        let keyboard = &session.server_keyboard_enabled;
        let clipboard_permission = &session.server_clipboard_enabled;
        remote.is_connected = true;
        assert!(remote.set_permission_flag(keyboard, true));
        assert!(remote.set_permission_flag(clipboard_permission, true));
        assert!(remote.can_exchange_text_clipboard());
        let mut multi = Message::new();
        multi.set_multi_clipboards(MultiClipboards::default());
        let pending = Data::Message(multi);
        assert!(remote.set_permission_flag(clipboard_permission, false));
        assert!(remote.handle_msg_from_ui(pending, &mut peer).await);
        assert!(remote.set_permission_flag(clipboard_permission, true));
        assert!(remote.set_permission_flag(keyboard, false));
        assert!(remote.handle_msg_from_ui(clipboard(), &mut peer).await);
        assert!(remote.set_permission_flag(keyboard, true));
        let login = &session.lc;
        login.write().unwrap().config.view_only.v = true;
        assert!(remote.handle_msg_from_ui(clipboard(), &mut peer).await);
        login.write().unwrap().config.view_only.v = false;
        login.write().unwrap().config.disable_clipboard.v = true;
        assert!(remote.handle_msg_from_ui(clipboard(), &mut peer).await);
        login.write().unwrap().config.disable_clipboard.v = false;
        assert!(remote.can_exchange_text_clipboard());
        let mut state = session.connection_round_state.lock().unwrap();
        let (next, _) = state.begin(false).unwrap();
        assert!(state.set_connected(next));
        drop(state);
        assert!(!remote.set_permission_flag(keyboard, false));
        assert!(*keyboard.read().unwrap());
        login.write().unwrap().record_permission = true;
        remote.update_record_state(|lc| lc.record_permission = false);
        assert!(login.read().unwrap().record_permission);
        assert!(remote.handle_msg_from_ui(clipboard(), &mut peer).await);
        assert!(!arrives(&mut far).await);
    }

    #[tokio::test]
    async fn switch_stops_old_feedback_before_the_decoder_goes_idle() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        for display in [0, 1] {
            remote.video_threads.insert(
                display,
                VideoThread {
                    video_queue: Default::default(),
                    decode_fps: Arc::new(RwLock::new(Some(2))),
                    frame_stats: Default::default(),
                    fps_control: Default::default(),
                },
            );
        }
        let now = std::time::Instant::now();
        remote.display_set = Some(DisplaySelection {
            displays: vec![1],
            since: now,
        });
        let idle = HashMap::from([(0, 0), (1, 0)]);
        let stats = remote.video_threads[&1].frame_stats.clone();
        stats.write().unwrap().last_arrival = Some(now - Duration::from_millis(1));
        remote.fps_control(true, &idle, &mut peer).await;
        assert_eq!(remote.video_threads.len(), 2);

        stats.write().unwrap().last_arrival = Some(now);
        let old = remote.video_threads[&0].video_queue.clone();
        for _ in 0..3 {
            old.push_frame(VideoFrame::default());
        }
        remote.last_auto_fps = Some(30);
        remote.fps_control(true, &idle, &mut peer).await;
        assert_eq!(remote.last_auto_fps, Some(30));
        assert_eq!(old.frame_count(), 3);

        // The same backlog still limits the session if this display is selected.
        remote.display_set.as_mut().unwrap().displays.push(0);
        remote.fps_control(true, &idle, &mut peer).await;
        let bytes = timeout(1000, far.next()).await.unwrap().unwrap().unwrap();
        let msg = Message::parse_from_bytes(&bytes).unwrap();
        assert_eq!(msg.misc().option().custom_fps, 1);
        assert_eq!(old.frame_count(), 0);

        remote.display_set.as_mut().unwrap().displays.pop();
        let busy = HashMap::from([(0, 1), (1, 1)]);
        remote.fps_control(true, &busy, &mut peer).await;
        assert_eq!(remote.video_threads.len(), 2);
        remote.fps_control(true, &idle, &mut peer).await;
        assert_eq!(remote.video_threads.len(), 1);
        assert!(remote.video_threads.contains_key(&1));
    }

    #[tokio::test]
    async fn restoring_display_control_does_not_resume_old_additions() {
        use super::virtual_display::{Action, Event};
        use option_message::BoolOption::{No, Yes};
        let (mut remote, mut peer, _far) = remote_and_peer().await;
        remote.set_peer_info(&PeerInfo {
            platform: "Windows".into(),
            platform_additions: r#"{"is_installed":true,"idd_impl":"rustdesk_idd"}"#.into(),
            ..Default::default()
        });
        for local in [false, true] {
            let displays = remote.peer_info.virtual_displays.as_mut().unwrap();
            displays.apply(Event::Report(vec![]), "");
            assert_eq!(displays.apply(Event::Restore, "1,2").0, Action::Send(1));
            for enabled in [false, true] {
                let mut msg = Message::new();
                if local {
                    let option = msg.mut_misc().mut_option();
                    option.disable_keyboard = if enabled { No } else { Yes }.into();
                    let action = Data::Message(msg);
                    assert!(remote.handle_msg_from_ui(action, &mut peer).await);
                } else {
                    msg.mut_misc().set_permission_info(PermissionInfo {
                        permission: Permission::Keyboard.into(),
                        enabled,
                        ..Default::default()
                    });
                    let bytes = msg.write_to_bytes().unwrap();
                    assert!(remote.handle_msg_from_peer(&bytes, &mut peer).await);
                }
            }
            let displays = remote.peer_info.virtual_displays.as_mut().unwrap();
            let late = displays.apply(Event::Report(vec![1]), "1,2");
            assert_eq!(late, (Action::None, None));
            let manual = displays.apply(Event::Toggle(2, true), "1,2");
            assert_eq!(manual.0, Action::Send(2));
            displays.cancel();
        }
    }

    #[tokio::test]
    async fn video_receipts_require_both_endpoints_and_report_decoder_backlog() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        let offered = client::adaptive_video::RECEIPT_WINDOW;
        let info = |window| PeerInfo {
            features: Some(Features {
                video_receipt_window: window,
                adaptive_video: true,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        for kind in [
            ConnType::FILE_TRANSFER,
            ConnType::VIEW_CAMERA,
            ConnType::TERMINAL,
        ] {
            remote.handler.lc.write().unwrap().conn_type = kind;
            remote.set_peer_info(&info(offered));
            assert!(!remote.peer_info.numbered_receipts);
        }
        remote.handler.lc.write().unwrap().conn_type = ConnType::DEFAULT_CONN;
        remote.handler.lc.write().unwrap().cli_identity = Some("test".into());
        remote.set_peer_info(&info(offered));
        assert!(!remote.peer_info.numbered_receipts);
        remote.handler.lc.write().unwrap().cli_identity = None;
        remote.set_peer_info(&info(offered + 1));
        assert!(!remote.peer_info.numbered_receipts);
        remote.set_peer_info(&info(offered));
        assert_eq!(
            remote.peer_info.numbered_receipts,
            client::adaptive_video::mode().enabled
        );
        if !remote.peer_info.numbered_receipts {
            return;
        }

        remote.first_frame = true;
        remote.video_threads.insert(
            1,
            VideoThread {
                video_queue: Default::default(),
                decode_fps: Default::default(),
                frame_stats: Default::default(),
                fps_control: Default::default(),
            },
        );
        let frame = |display, sequence| {
            let mut msg = Message::new();
            msg.set_video_frame(VideoFrame {
                display: 1,
                receipt: Some(VideoReceipt {
                    display,
                    sequence,
                    epoch: 7,
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            });
            msg
        };
        for seq in 1..=2 {
            let data = frame(1, seq).write_to_bytes().unwrap();
            assert!(remote.handle_msg_from_peer(&data, &mut peer).await);
            let bytes = timeout(1000, far.next()).await.unwrap().unwrap().unwrap();
            let message = Message::parse_from_bytes(&bytes).unwrap();
            let ack = message.misc().video_receipt();
            assert_eq!((ack.display, ack.epoch, ack.sequence), (1, 7, seq));
            assert_eq!(ack.slow, seq == 2);
        }
        for bad in [frame(2, 3), frame(1, 0)] {
            assert!(remote
                .peer_info
                .take_receipt(&mut bad.video_frame().clone())
                .is_none());
        }
        remote.set_peer_info(&PeerInfo::default());
        assert!(!remote.peer_info.numbered_receipts);
        assert!(remote
            .peer_info
            .take_receipt(&mut frame(1, 3).video_frame().clone())
            .is_none());
    }

    #[tokio::test]
    async fn paired_auto_limit_travels_over_tcp_and_old_peers_stay_at_thirty() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        remote.handler.ui_handler.set_test_view_refresh_rate(60);
        for display in [0, 1] {
            remote.video_threads.insert(
                display,
                VideoThread {
                    video_queue: Default::default(),
                    decode_fps: Arc::new(RwLock::new(Some(150))),
                    frame_stats: Default::default(),
                    fps_control: Default::default(),
                },
            );
        }
        let frames = HashMap::from([(0, 0), (1, 30)]);
        let now = std::time::Instant::now();
        remote.display_set = Some(DisplaySelection {
            displays: vec![1],
            since: now,
        });
        remote.video_threads[&1]
            .frame_stats
            .write()
            .unwrap()
            .last_arrival = Some(now);
        remote.fps_control(true, &frames, &mut peer).await;
        assert_eq!(remote.video_threads.len(), 1);
        let read = |msg: Vec<u8>| {
            let m = Message::parse_from_bytes(&msg).unwrap();
            (m.misc().option().custom_fps, m.misc().option().adaptive_fps)
        };
        async fn packet(peer: &mut Stream) -> Vec<u8> {
            timeout(1000, peer.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .to_vec()
        }
        assert_eq!(read(packet(&mut far).await), (30, false));
        if !client::adaptive_video::mode().enabled {
            return;
        }
        remote.peer_info.adaptive_video = true;
        remote.adaptive.probe(5);
        remote.fps_control(true, &frames, &mut peer).await;
        assert_eq!(read(packet(&mut far).await), (30, true));
        remote.fps_control(true, &frames, &mut peer).await;
        assert_eq!(read(packet(&mut far).await), (60, true));

        let still = HashMap::from([(1, 0)]);
        for _ in 0..3 {
            remote.fps_control(true, &still, &mut peer).await;
        }
        assert_eq!(read(packet(&mut far).await), (30, true));
        remote.adaptive.probe(5);
        remote.fps_control(true, &frames, &mut peer).await;
        assert_eq!(remote.last_auto_fps, Some(30));
        remote.fps_control(true, &frames, &mut peer).await;
        assert_eq!(read(packet(&mut far).await), (60, true));

        // A full selection travels before a newly selected screen starts
        // decoding. Do not keep boosting the only (possibly old) stream.
        for displays in [vec![0, 1], vec![0], vec![1]] {
            let mut misc = Misc::new();
            misc.set_capture_displays(CaptureDisplays {
                set: displays.clone(),
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_misc(misc);
            assert!(
                remote
                    .handle_msg_from_ui(Data::Message(msg), &mut peer)
                    .await
            );
            let received = Message::parse_from_bytes(&packet(&mut far).await).unwrap();
            assert_eq!(received.misc().capture_displays().set, displays);

            remote.adaptive.probe(5);
            remote.fps_control(true, &frames, &mut peer).await;
            assert_eq!(remote.last_auto_fps, Some(30));
            if displays == [0, 1] {
                assert_eq!(read(packet(&mut far).await), (30, false));
            } else if displays == [1] {
                assert_eq!(read(packet(&mut far).await), (30, true));
            }
            remote.fps_control(true, &frames, &mut peer).await;
            if displays == [1] {
                assert_eq!(read(packet(&mut far).await), (60, true));
            } else {
                assert!(!remote.last_adaptive);
                assert_eq!(remote.last_auto_fps, Some(30));
            }
        }

        // Minimize cancels input wakes and the high ceiling. A visible view
        // with unknown timing can wake but must not probe above 30.
        remote.handler.ui_handler.set_test_view_refresh_rate(0);
        remote.fps_control(true, &frames, &mut peer).await;
        assert_eq!(read(packet(&mut far).await), (30, false));
        remote.handler.ui_handler.set_test_view_refresh_rate(30);
        remote.fps_control(true, &frames, &mut peer).await;
        assert_eq!(read(packet(&mut far).await), (30, true));
        for _ in 0..5 {
            remote.fps_control(true, &frames, &mut peer).await;
        }
        assert_eq!(remote.last_auto_fps, Some(30));
        remote.fps_control(false, &frames, &mut peer).await;
        assert_eq!(read(packet(&mut far).await), (30, false));
    }

    #[tokio::test]
    async fn fresh_screen_can_leave_one_fps_before_the_full_decode_sample() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        remote.handler.ui_handler.set_test_view_refresh_rate(60);
        remote.last_auto_fps = Some(1);
        let now = std::time::Instant::now();
        remote.display_set = Some(DisplaySelection {
            displays: vec![0],
            since: now,
        });
        let stats = Arc::new(RwLock::new(VideoFrameStats::default()));
        let rate = Arc::new(RwLock::new(Some(2)));
        remote.video_threads.insert(
            0,
            VideoThread {
                video_queue: Default::default(),
                decode_fps: rate.clone(),
                frame_stats: stats.clone(),
                fps_control: Default::default(),
            },
        );
        for _ in 0..3 {
            remote
                .fps_control(true, &HashMap::from([(0, 1)]), &mut peer)
                .await;
        }
        *rate.write().unwrap() = None;

        // Neither a slow submission followed by a fast one nor a static
        // interval counts towards the three clean active intervals.
        for (elapsed, expected) in [(8, 1), (200, 1), (8, 1), (0, 1), (8, 1), (8, 9)] {
            let count = {
                let mut sample = stats.write().unwrap();
                if elapsed > 0 {
                    sample.submitted(now, now + Duration::from_millis(elapsed));
                }
                if elapsed == 200 {
                    sample.submitted(now, now + Duration::from_millis(5));
                }
                std::mem::take(&mut sample.count)
            };
            remote
                .fps_control(true, &HashMap::from([(0, count as i32)]), &mut peer)
                .await;
            assert_eq!(remote.last_auto_fps, Some(expected));
        }
        let bytes = timeout(1000, far.next()).await.unwrap().unwrap().unwrap();
        let msg = Message::parse_from_bytes(&bytes).unwrap();
        assert_eq!(msg.misc().option().custom_fps, 9);
    }

    #[tokio::test]
    async fn manual_fps_update_allows_the_same_automatic_limit_again() {
        let (mut remote, mut peer, mut far) = remote_and_peer().await;
        for (display, measured) in [(0, Some(23)), (1, None)] {
            remote.video_threads.insert(
                display,
                VideoThread {
                    video_queue: Default::default(),
                    decode_fps: Arc::new(RwLock::new(measured)),
                    frame_stats: Default::default(),
                    fps_control: Default::default(),
                },
            );
        }

        for (manual_fps, expected) in [(None, 20), (Some(90), 90), (None, 20)] {
            if let Some(fps) = manual_fps {
                let lc = &remote.handler.lc;
                let msg = lc.write().unwrap().set_custom_fps(fps, false);
                remote
                    .handle_msg_from_ui(Data::Message(msg), &mut peer)
                    .await;
            } else {
                remote
                    .fps_control(true, &HashMap::from([(0, 20)]), &mut peer)
                    .await;
            }
            let bytes = timeout(1000, far.next())
                .await
                .expect("FPS update was not sent")
                .unwrap()
                .unwrap();
            let msg = Message::parse_from_bytes(&bytes).unwrap();
            assert_eq!(msg.misc().option().custom_fps, expected);
        }
    }
}

#[cfg(test)]
mod decode_feedback_tests {
    use super::*;

    #[test]
    fn privacy_notifications_retire_output_once_and_close_before_draining() {
        use back_notification::PrivacyModeState::*;
        let queue = Arc::new(VideoQueue::default());
        let mut threads = HashMap::from([(
            0,
            VideoThread {
                video_queue: queue.clone(),
                decode_fps: Default::default(),
                frame_stats: Default::default(),
                fps_control: Default::default(),
            },
        )]);
        let mut confirmed = None;
        for (event, keep) in [
            (PrvOnFailed, false),
            (PrvOnFailed, true),
            (PrvOnSucceeded, false),
            (PrvOnSucceeded, true),
            (PrvOffFailed, true),
            (PrvOffByPeer, false),
            (PrvOffSucceeded, true),
            (PrvOnSucceeded, false),
            (PrvOnByOther, false),
        ] {
            assert!(!queue.push_frame(VideoFrame::new()).refresh);
            let (VideoData::Frame(_, stamp), _) = queue.recv(None).unwrap() else {
                unreachable!()
            };
            update_video_privacy(&mut threads, &mut confirmed, event);
            assert_eq!(queue.is_current(&stamp), keep);
            assert_eq!(queue.can_record(&stamp), keep);
            if !keep {
                let active = !threads.is_empty();
                assert_eq!(queue.request_hidden_frame_replacement(), active);
                assert_eq!(queue.take_refresh_request(), active);
            }
            assert!(!queue.take_refresh_request());
        }
        assert!(threads.is_empty());
        queue.push_frame(VideoFrame::new());
        assert!(queue.is_idle());
    }

    fn queued(depth: usize, ms: u64) -> QueueSample {
        QueueSample {
            depth,
            oldest: Duration::from_millis(ms),
            ..Default::default()
        }
    }

    #[test]
    fn same_depth_different_wait_only_growing_backlog_reduces_fps() {
        let mut ctl = FpsControl::default();
        for (ms, expected) in [
            (2, None),
            (120, None),
            (140, Some(22)),
            (105, None),
            (0, None),
        ] {
            let mut f = DecodeFeedback::new(30);
            f.observe(&mut ctl, true, 27, &queued(2, ms), 120);
            assert_eq!(f.target(Some(30)), expected, "{ms}ms");
        }
        assert!(!ctl.falling_behind(&queued(2, 250), 2));
        assert!(!ctl.falling_behind(&queued(2, 350), 2));
        assert!(!ctl.falling_behind(&queued(1, 1800), 2));
        let mut f = DecodeFeedback::new(30);
        f.observe(&mut ctl, true, 30, &queued(0, 0), 120);
        assert_eq!(f.target(Some(60)), Some(30));
    }

    #[test]
    fn a_reduced_wire_cap_uses_its_actual_period_for_backlog() {
        let mut ctl = FpsControl::default();
        for ms in [90, 100] {
            let mut f = DecodeFeedback::new(60);
            f.current_cap = Some(15);
            f.observe(&mut ctl, true, 15, &queued(2, ms), 120);
            assert_eq!(f.target(Some(15)), None);
        }
    }

    #[test]
    fn static_display_does_not_pin_fps_and_a_small_manual_cap_can_recover() {
        let (mut active, mut still) = (FpsControl::default(), FpsControl::default());
        let mut feedback = DecodeFeedback::new(30);
        feedback.observe(&mut active, true, 30, &queued(0, 0), 80);
        feedback.observe(&mut still, true, 10, &queued(0, 0), 12);
        assert_eq!(feedback.target(None), Some(10));
        for _ in 0..3 {
            feedback = DecodeFeedback::new(30);
            feedback.observe(&mut active, true, 10, &queued(0, 0), 80);
            feedback.observe(&mut still, true, 0, &queued(0, 0), 12);
        }
        assert_eq!(feedback.target(Some(10)), Some(30));
        let mut low = DecodeFeedback::new(6);
        low.observe(&mut active, true, 4, &queued(0, 0), 80);
        assert_eq!(low.target(Some(4)), Some(6));
        assert_eq!(DecodeFeedback::new(30).target(Some(4)), None);
    }

    #[test]
    fn recovery_step_scales_with_a_low_cap() {
        for (cap, rate, next) in [(1, 3, Some(2)), (5, 8, Some(7)), (9, 13, None)] {
            let mut ctl = FpsControl::default();
            for expected in [None, None, next] {
                let mut f = DecodeFeedback::new(30);
                f.current_cap = Some(cap);
                f.observe(&mut ctl, true, cap as i32, &queued(0, 0), rate);
                assert_eq!(f.target(f.current_cap), expected, "cap={cap}");
            }
        }
    }

    #[test]
    fn clean_work_can_recover_across_idle_ticks_and_a_blinking_second_display() {
        let (mut active, mut still) = (FpsControl::default(), FpsControl::default());
        for (rendered, expected) in [(10, None), (0, None), (10, None), (0, None), (10, Some(30))] {
            let mut f = DecodeFeedback::new(30);
            f.current_cap = Some(10);
            f.observe(&mut active, true, rendered, &queued(0, 0), 150);
            f.observe(&mut still, true, 1, &queued(0, 0), 12);
            assert_eq!(f.target(Some(10)), expected);
        }
    }

    #[test]
    fn meeting_the_target_or_a_brief_burst_does_not_cut_the_rate() {
        let mut ctl = FpsControl::default();
        let mut f = DecodeFeedback::new(30);
        f.observe(&mut ctl, true, 30, &queued(0, 0), 30);
        assert_eq!(f.target(None), Some(30));
        for (ms, expected) in [(3, None), (60, Some(27))] {
            let mut f = DecodeFeedback::new(30);
            f.observe(&mut ctl, true, 28, &queued(2, ms), 30);
            assert_eq!(f.target(Some(30)), expected);
        }
    }

    #[test]
    fn a_real_backlog_reduces_fps_without_requesting_a_keyframe() {
        let mut ctl = FpsControl::default();
        for (pending, expected) in [(1, None), (2, None), (12, Some(22))] {
            let mut f = DecodeFeedback::new(30);
            f.observe(&mut ctl, true, 30, &queued(pending, 0), 40);
            assert_eq!(f.target(Some(30)), expected);
        }
        let mut f = DecodeFeedback::new(60);
        f.observe(&mut ctl, false, 0, &queued(8, 0), 20);
        assert_eq!(f.target(Some(30)), Some(16));
        let mut f = DecodeFeedback::new(30);
        f.observe(&mut ctl, true, 20, &queued(0, 0), 23);
        assert_eq!(f.target(None), Some(20));
    }
}

#[cfg(test)]
mod cursor_dedupe_tests {
    use super::*;

    fn shape(id: u64, hotx: i32, colors: &[u8]) -> CursorData {
        CursorData {
            id,
            hotx,
            width: 2,
            height: 2,
            colors: colors.to_vec().into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_shape_sent_under_a_new_handle_keeps_its_id() {
        let mut dedupe = CursorDedupe::default();
        let first = CursorDedupe::name(&shape(1, 0, b"arrow"));
        assert!(!dedupe.has_decoded(first));
        dedupe.record(1, first);

        let again = CursorDedupe::name(&shape(2, 0, b"arrow"));
        assert_eq!(again, first);
        assert!(dedupe.has_decoded(again));
        dedupe.record(2, again);
        assert_eq!(dedupe.id(2), first);
        assert_eq!(dedupe.id(1), first);
    }
}

#[cfg(test)]
mod kept_cursor_tests {
    use super::*;

    fn compressed(width: i32, height: i32) -> CursorData {
        let rgba = vec![7u8; (width * height * 4) as usize];
        CursorData {
            id: 1,
            width,
            height,
            colors: hbb_common::compress::compress(&rgba).into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_kept_shape_is_checked_again_when_it_is_read() {
        assert_eq!(kept_cursor_rgba(compressed(4, 4)).unwrap().colors.len(), 64);
        assert!(
            kept_cursor_rgba(compressed(513, 1)).is_err(),
            "over the size cap"
        );
        let mut bomb = compressed(4, 4);
        bomb.colors = hbb_common::compress::compress(&vec![0u8; 1 << 20]).into();
        assert!(kept_cursor_rgba(bomb).is_err(), "more pixels than its size");
    }
}
