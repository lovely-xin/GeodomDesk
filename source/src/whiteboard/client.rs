use super::{server::FRAME_INTERVAL, CustomEvent};
use crate::ipc::{self, Data};
use crate::server::track_child;
use hbb_common::{
    allow_err,
    anyhow::anyhow,
    bail, log, sleep,
    tokio::{
        self,
        sync::{mpsc, oneshot, Notify},
        time::{timeout, Instant},
    },
    ResultType,
};
use lazy_static::lazy_static;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

const EXIT_TIMEOUT: Duration = Duration::from_millis(300);
const IPC_SEND_TIMEOUT: Duration = Duration::from_secs(1);

lazy_static! {
    static ref WHITEBOARD: Mutex<Whiteboard> = Default::default();
}

type Event = (String, CustomEvent);

struct WhiteboardSender {
    events: mpsc::UnboundedSender<Event>,
    moved: Arc<Notify>,
    // Dropping the last view must also interrupt an outstanding IPC write.
    _stop: oneshot::Sender<()>,
}

#[derive(Default)]
struct Whiteboard {
    conns: HashMap<String, Conn>,
    tx: Option<WhiteboardSender>,
    // One worker owns startup, IPC and shutdown, even while there is no sender.
    worker_active: bool,
    retry_if_failed: bool,
    can_reconnect: bool,
}

#[derive(Default)]
struct Conn {
    last_cursor_pos: (f32, f32),
    pending: Option<CustomEvent>,
}

// Windows and X11 draw all monitors in one physical window. Keep desktop
// coordinates through IPC, then translate once for both the arrow and ripple.
#[cfg(any(target_os = "windows", target_os = "linux", test))]
impl super::Cursor {
    #[inline]
    pub(super) fn into_overlay(mut self, origin: (f32, f32)) -> Self {
        self.x -= origin.0;
        self.y -= origin.1;
        self
    }
}

impl Conn {
    fn flush(&mut self, key: &str, tx: &WhiteboardSender) {
        if let Some(event) = self.pending.take() {
            allow_err!(tx.events.send((key.to_owned(), event)));
        }
    }
}

impl Whiteboard {
    fn register(&mut self, key: String) -> bool {
        if !self.worker_active || self.conns.is_empty() {
            self.can_reconnect = true;
        }
        self.conns.entry(key).or_default();
        if self.worker_active {
            // Do not lose a new registration if startup is about to fail.
            self.retry_if_failed = self.tx.is_none();
            return false;
        }
        self.worker_active = true;
        true
    }

    fn unregister(&mut self, key: String) {
        if self.conns.remove(&key).is_none() {
            return;
        }
        if self.conns.is_empty() {
            self.tx.take();
        } else if let Some(tx) = &self.tx {
            allow_err!(tx.events.send((key, CustomEvent::Clear)));
        }
    }

    fn attach(
        &mut self,
    ) -> Option<(
        mpsc::UnboundedReceiver<Event>,
        oneshot::Receiver<()>,
        Arc<Notify>,
    )> {
        if self.conns.is_empty() {
            return None;
        }
        let (events, rx) = mpsc::unbounded_channel();
        let (stop, closed) = oneshot::channel();
        let moved = Arc::new(Notify::new());
        if self.conns.values().any(|conn| conn.pending.is_some()) {
            moved.notify_one();
        }
        self.tx = Some(WhiteboardSender {
            events,
            moved: moved.clone(),
            _stop: stop,
        });
        self.retry_if_failed = false;
        Some((rx, closed, moved))
    }

    fn detach_failed_stream(&mut self) {
        // Stop enqueueing before dropping the receiver. A replacement that also
        // fails must wait for a new registration instead of respawning forever.
        if self.tx.take().is_some() && std::mem::take(&mut self.can_reconnect) {
            self.retry_if_failed = true;
        }
    }

    fn finish(&mut self, failed: bool) -> bool {
        self.tx.take();
        // A new view registered while the previous process was exiting.
        // Hand it to this same worker before another worker can be started.
        let retry = std::mem::take(&mut self.retry_if_failed);
        self.worker_active = !self.conns.is_empty() && (!failed || retry);
        self.worker_active
    }

    fn update(&mut self, key: String, mut event: CustomEvent) {
        let Some(conn) = self.conns.get_mut(&key) else {
            return;
        };
        if let CustomEvent::Cursor(cursor) = &mut event {
            if cursor.btns == 0 {
                conn.last_cursor_pos = (cursor.x, cursor.y);
                // Keep only the newest position until the next paint. Unlike
                // polling, one slow or final move wakes an idle sender too.
                if conn.pending.replace(event).is_none() {
                    if let Some(tx) = &self.tx {
                        tx.moved.notify_one();
                    }
                }
                return;
            } else if let Some(tx) = &self.tx {
                conn.flush(&key, tx);
                (cursor.x, cursor.y) = conn.last_cursor_pos;
            }
        }
        if let Some(tx) = &self.tx {
            allow_err!(tx.events.send((key, event)));
        }
    }

    fn flush_moves(&mut self) {
        let Some(tx) = &self.tx else { return };
        for (key, conn) in &mut self.conns {
            conn.flush(key, tx);
        }
    }
}

#[inline]
pub fn get_key_cursor(conn_id: i32) -> String {
    format!("{}-cursor", conn_id)
}

pub fn register_whiteboard(k: String) {
    if WHITEBOARD.lock().unwrap().register(k) {
        std::thread::spawn(run_whiteboard);
    }
}

pub fn unregister_whiteboard(k: String) {
    WHITEBOARD.lock().unwrap().unregister(k);
}

pub fn update_whiteboard(k: String, e: CustomEvent) {
    WHITEBOARD.lock().unwrap().update(k, e);
}

#[tokio::main(flavor = "current_thread")]
async fn run_whiteboard() {
    loop {
        let result = start_whiteboard_().await;
        let again = WHITEBOARD.lock().unwrap().finish(result.is_err());
        allow_err!(result);
        if !again {
            return;
        }
    }
}

async fn start_whiteboard_() -> ResultType<()> {
    // The input and connection loops must never wait on login, spawn or IPC.
    loop {
        if WHITEBOARD.lock().unwrap().conns.is_empty() {
            return Ok(());
        }
        if !crate::platform::is_prelogin() {
            break;
        }
        sleep(1.).await;
    }
    let mut stream = None;
    if let Ok(s) = ipc::connect(1000, "_whiteboard").await {
        stream = Some(s);
    } else {
        if WHITEBOARD.lock().unwrap().conns.is_empty() {
            return Ok(());
        }
        #[allow(unused_mut)]
        #[allow(unused_assignments)]
        let mut args = vec!["--whiteboard"];
        #[allow(unused_mut)]
        #[cfg(target_os = "linux")]
        let mut user = None;

        let run_done;
        if crate::platform::is_root() {
            let mut res = Ok(None);
            for _ in 0..10 {
                if WHITEBOARD.lock().unwrap().conns.is_empty() {
                    return Ok(());
                }
                #[cfg(not(any(target_os = "linux")))]
                {
                    log::debug!("Start whiteboard");
                    res = crate::platform::run_as_user(args.clone());
                }
                #[cfg(target_os = "linux")]
                {
                    log::debug!("Start whiteboard");
                    res = crate::platform::run_as_user(
                        args.clone(),
                        user.clone(),
                        None::<(&str, &str)>,
                    );
                }
                if res.is_ok() {
                    break;
                }
                log::error!("Failed to run whiteboard: {res:?}");
                sleep(1.).await;
            }
            if let Some(task) = res? {
                track_child(task);
            }
            run_done = true;
        } else {
            run_done = false;
        }
        if !run_done {
            log::debug!("Start whiteboard");
            track_child(crate::run_me(args)?);
        }
        for _ in 0..20 {
            sleep(0.3).await;
            if let Ok(s) = ipc::connect(1000, "_whiteboard").await {
                stream = Some(s);
                break;
            }
        }
        if stream.is_none() {
            bail!("Failed to connect to whiteboard");
        }
    }

    let mut stream = stream.ok_or(anyhow!("none stream"))?;
    let channel = WHITEBOARD.lock().unwrap().attach();
    let result = if let Some((mut rx, closed, moved)) = channel {
        let result = forward_events(&mut stream, &mut rx, closed, moved).await;
        if result.is_err() {
            WHITEBOARD.lock().unwrap().detach_failed_stream();
        }
        result
    } else {
        Ok(())
    };
    // The renderer treats EOF as Exit. Never reuse a failed or timed-out frame.
    if result.is_ok() {
        let exit = Data::Whiteboard((String::new(), CustomEvent::Exit));
        if let Ok(sent) = timeout(EXIT_TIMEOUT, stream.send(&exit)).await {
            allow_err!(sent);
        }
    }
    drop(stream);
    // Closing a connection also exits the whiteboard process. Give it the
    // existing grace period before opening a replacement, off the input path.
    sleep(0.3).await;
    result
}

async fn forward_events<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut ipc::ConnectionTmpl<T>,
    rx: &mut mpsc::UnboundedReceiver<Event>,
    closed: oneshot::Receiver<()>,
    moved: Arc<Notify>,
) -> ResultType<()> {
    let forward = async {
        let mut next_frame = Instant::now();
        loop {
            tokio::select! {
                biased;
                data = rx.recv() => {
                    let Some(data) = data else { return Ok(()) };
                    timeout(IPC_SEND_TIMEOUT, stream.send(&Data::Whiteboard(data))).await??;
                }
                _ = moved.notified() => {
                    if Instant::now() < next_frame {
                        tokio::time::sleep_until(next_frame).await;
                    }
                    // Queue alongside clicks without holding the lock over IPC.
                    WHITEBOARD.lock().unwrap().flush_moves();
                    next_frame = Instant::now() + FRAME_INTERVAL;
                }
            }
        }
    };
    tokio::select! {
        biased;
        _ = closed => Ok(()),
        result = forward => result,
    }
}

#[cfg(test)]
mod whiteboard_lifecycle_tests {
    use super::*;
    use crate::whiteboard::Cursor;

    fn cursor(x: f32, y: f32, btns: i32) -> CustomEvent {
        CustomEvent::Cursor(Cursor {
            x,
            y,
            btns,
            argb: 0,
            text: String::new(),
        })
    }

    #[test]
    fn cancel_before_login_does_not_publish_a_sender() {
        let mut board = Whiteboard::default();
        assert!(board.register("a".into()));
        for i in 0..600 {
            board.update("a".into(), cursor(i as f32, 2., 0));
        }
        board.unregister("a".into());
        assert!(board.attach().is_none());
        assert!(!board.finish(false));
        assert!(board.register("b".into()));
    }

    #[test]
    fn late_registration_gets_one_retry_without_a_failure_loop() {
        let mut board = Whiteboard::default();
        assert!(board.register("a".into()));
        assert!(!board.register("b".into()));
        assert!(board.finish(true));
        assert!(!board.finish(true));
        assert!(board.register("b".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn broken_pipe_abandons_queued_events_and_reconnects_once() {
        let mut board = Whiteboard::default();
        assert!(board.register("a".into()));
        for again in [true, false] {
            let (mut rx, closed, moved) = board.attach().unwrap();
            board.update("a".into(), cursor(2., 3., 1));
            board.update("a".into(), cursor(4., 5., 1));
            let (pipe, peer) = tokio::io::duplex(1);
            drop(peer);
            let mut stream = ipc::ConnectionTmpl::new(pipe);
            let error = timeout(
                IPC_SEND_TIMEOUT,
                forward_events(&mut stream, &mut rx, closed, moved),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(error.is::<std::io::Error>());
            assert!(rx.try_recv().is_ok());
            board.detach_failed_stream();
            assert!(board.tx.is_none());
            assert_eq!(board.finish(true), again);
        }
        assert!(board.register("a".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_write_times_out_or_stops_immediately_on_last_unregister() {
        for cancel in [false, true] {
            let mut board = Whiteboard::default();
            board.register("a".into());
            let (mut rx, closed, moved) = board.attach().unwrap();
            board.update("a".into(), cursor(2., 3., 1));
            let (pipe, _peer) = tokio::io::duplex(1);
            let mut stream = ipc::ConnectionTmpl::new(pipe);
            let forward = forward_events(&mut stream, &mut rx, closed, moved);
            tokio::pin!(forward);
            assert!(hbb_common::futures::poll!(forward.as_mut()).is_pending());
            if cancel {
                board.unregister("a".into());
                assert!(matches!(
                    hbb_common::futures::poll!(forward),
                    std::task::Poll::Ready(Ok(()))
                ));
            } else {
                let error = timeout(IPC_SEND_TIMEOUT * 2, forward)
                    .await
                    .unwrap()
                    .unwrap_err();
                assert!(error.is::<tokio::time::error::Elapsed>());
            }
        }
    }

    #[test]
    fn reopening_during_exit_hands_off_to_a_single_worker() {
        let mut board = Whiteboard::default();
        assert!(board.register("a".into()));
        let (_, mut closed, _) = board.attach().unwrap();
        board.unregister("a".into());
        assert!(matches!(
            closed.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(!board.register("b".into()));
        board.update("b".into(), cursor(-12., 4., 0));
        assert!(board.finish(false));
        let (mut rx, _closed, _moved) = board.attach().unwrap();
        board.flush_moves();
        assert_eq!(rx.try_recv().unwrap().0, "b");
    }

    #[test]
    fn clear_precedes_a_reused_key_and_cancels_the_previous_pending_move() {
        let mut board = Whiteboard::default();
        board.register("a".into());
        board.register("b".into());
        let (mut rx, _closed, _moved) = board.attach().unwrap();
        board.update("a".into(), cursor(1., 2., 0));
        board.unregister("a".into());
        assert!(!board.register("a".into()));
        board.update("a".into(), cursor(3., 4., 0));
        board.flush_moves();
        let (key, event) = rx.try_recv().unwrap();
        assert_eq!(key, "a");
        assert!(matches!(event, CustomEvent::Clear));
        let (key, CustomEvent::Cursor(next)) = rx.try_recv().unwrap() else {
            panic!("expected the replacement cursor");
        };
        assert_eq!(key, "a");
        assert_eq!((next.x, next.y), (3., 4.));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn overlay_uses_the_desktop_minimum_even_on_the_primary_or_right_screen() {
        for (origin, desktop, local) in [
            ((0., 0.), (20., 30.), (20., 30.)),
            ((0., 0.), (1920., 80.), (1920., 80.)),
            ((-1280., 0.), (-414., 222.), (866., 222.)),
            ((-1280., 0.), (0., 0.), (1280., 0.)),
            ((-1280., 0.), (1920., 32.), (3200., 32.)),
            ((-1600., -1080.), (20., -1080.), (1620., 0.)),
            ((90., 120.), (130., 142.), (40., 22.)),
        ] {
            let CustomEvent::Cursor(point) = cursor(desktop.0, desktop.1, 1) else {
                unreachable!();
            };
            let mapped = point.into_overlay(origin);
            assert_eq!((mapped.x, mapped.y), local);
            assert_eq!(mapped.btns, 1);
        }
    }

    #[test]
    fn crossing_a_monitor_edge_moves_the_next_click_to_the_same_pixel() {
        let mut board = Whiteboard::default();
        board.register("a".into());
        let (mut rx, _closed, _moved) = board.attach().unwrap();
        for (x, local_x) in [(-1., 1279.), (0., 1280.), (1920., 3200.)] {
            board.update("a".into(), cursor(x, 25., 0));
            board.update("a".into(), cursor(0., 0., 1));
            for buttons in [0, 1] {
                let (_, CustomEvent::Cursor(point)) = rx.try_recv().unwrap() else {
                    panic!("expected cursor");
                };
                let point = point.into_overlay((-1280., 0.));
                assert_eq!((point.x, point.y, point.btns), (local_x, 25., buttons));
            }
        }
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn pointer_burst_schedules_one_paint_at_the_last_position() {
        let mut board = Whiteboard::default();
        board.register("a".into());
        board.update("a".into(), cursor(1., 2., 0));
        let (mut rx, _closed, moved) = board.attach().unwrap();
        for x in 2..=1000 {
            board.update("a".into(), cursor(x as f32, 3., 0));
        }
        assert!(rx.try_recv().is_err());
        timeout(FRAME_INTERVAL, moved.notified()).await.unwrap();
        board.flush_moves();
        let (_, CustomEvent::Cursor(last)) = rx.try_recv().unwrap() else {
            panic!("missing cursor");
        };
        assert_eq!((last.x, last.y), (1000., 3.));
        assert!(rx.try_recv().is_err());
        assert!(timeout(FRAME_INTERVAL, moved.notified()).await.is_err());
        board.update("a".into(), cursor(1001., 3., 0));
        timeout(FRAME_INTERVAL, moved.notified()).await.unwrap();
    }

    #[test]
    fn idle_move_then_click_keeps_the_display_coordinates() {
        let mut board = Whiteboard::default();
        board.register("a".into());
        let (mut rx, _closed, _moved) = board.attach().unwrap();
        board.update("a".into(), cursor(-414., 222., 0));
        board.flush_moves();
        board.update("a".into(), cursor(0., 0., 1));
        for btns in [0, 1] {
            let (_, CustomEvent::Cursor(cursor)) = rx.try_recv().unwrap() else {
                panic!("expected cursor");
            };
            assert_eq!((cursor.x, cursor.y, cursor.btns), (-414., 222., btns));
        }
        assert!(rx.try_recv().is_err());
    }
}
