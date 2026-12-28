use super::CustomEvent;
use crate::ipc::{new_listener, Connection, Data};
use hbb_common::{
    allow_err, log,
    tokio::{self, sync::oneshot, task::JoinSet},
    ResultType,
};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

#[cfg(any(target_os = "windows", target_os = "macos"))]
use tao::event_loop::EventLoopProxy;
#[cfg(target_os = "linux")]
use winit::event_loop::EventLoopProxy;

type Proxy = EventLoopProxy<(String, CustomEvent)>;

// Pace short click animations and coalesce pointer bursts at the same cadence.
pub(super) const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const RIPPLE_DURATION: Duration = Duration::from_millis(500);
#[cfg(target_os = "macos")]
type RippleFloat = f64;
#[cfg(any(target_os = "windows", target_os = "linux"))]
type RippleFloat = f32;

#[cfg(target_os = "linux")]
pub use super::linux::run;

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn run() {
    if let Err(e) = super::create_event_loop() {
        log::error!("Failed to create event loop: {}", e);
    }
}

// Start accepting clients only after their events, including an early Exit,
// have somewhere to go. Dropping the sender closes IPC with the window.
pub(super) fn serve(proxy: Proxy) -> oneshot::Sender<()> {
    let (stop, closed) = oneshot::channel();
    std::thread::spawn(move || start_ipc(proxy, closed));
    stop
}

#[tokio::main(flavor = "current_thread")]
async fn start_ipc(proxy: Proxy, closed: oneshot::Receiver<()>) {
    tokio::select! {
        _ = closed => return,
        result = accept_clients(&proxy) => allow_err!(result),
    }
    let _ = proxy.send_event((String::new(), CustomEvent::Exit));
}

async fn accept_clients(proxy: &Proxy) -> ResultType<()> {
    let mut incoming = new_listener("_whiteboard").await?;
    let mut clients = JoinSet::new();
    let mut next_id = 0u64;
    loop {
        tokio::select! {
            // Accept a queued replacement before retiring the last viewer.
            biased;
            next = incoming.next() => {
                match next {
                    Some(Ok(stream)) => {
                        next_id += 1;
                        clients.spawn(handle_new_stream(Connection::new(stream), proxy.clone(), next_id));
                    }
                    Some(Err(err)) => {
                        log::warn!("Whiteboard accept failed: {err}");
                        while clients.try_join_next().is_some() {}
                        if clients.is_empty() {
                            break;
                        }
                        // Existing streams keep running while the listener recovers.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    None => break,
                }
            }
            _ = clients.join_next(), if !clients.is_empty() => {
                if clients.is_empty() {
                    break;
                }
            }
            // The controller can quit after spawning us but before connecting.
            _ = tokio::time::sleep(Duration::from_secs(30)), if clients.is_empty() => break,
        }
    }
    // A closed listener must not abort already connected viewers.
    while clients.join_next().await.is_some() {}
    Ok(())
}

async fn handle_new_stream(mut conn: Connection, proxy: Proxy, id: u64) {
    // Cursor IDs are local to a controller. Its late EOF must not clear
    // the same ID on another stream, including a replacement connection.
    let mut visible = HashSet::new();
    loop {
        match conn.next().await {
            Ok(Some(Data::Whiteboard((_, CustomEvent::Exit)))) | Ok(None) => break,
            Ok(Some(Data::Whiteboard((key, event)))) => {
                let key = format!("{id}:{key}");
                if matches!(event, CustomEvent::Clear) {
                    visible.remove(&key);
                } else if !visible.contains(&key) {
                    visible.insert(key.clone());
                }
                if proxy.send_event((key, event)).is_err() {
                    return;
                }
            }
            Ok(Some(_)) => {}
            Err(err) => {
                log::info!("Whiteboard IPC connection closed: {err}");
                break;
            }
        }
    }
    for key in visible {
        let _ = proxy.send_event((key, CustomEvent::Clear));
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
pub(super) fn get_displays_rect() -> ResultType<(i32, i32, u32, u32)> {
    let displays = crate::server::display_service::try_get_displays()?;
    if displays.is_empty() {
        hbb_common::bail!("No display for whiteboard");
    }
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for display in displays {
        let (x, y) = (display.origin().0 as i32, display.origin().1 as i32);
        let (w, h) = (display.width() as i32, display.height() as i32);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + w);
        max_y = max_y.max(y + h);
    }
    let (x, y) = (min_x, min_y);
    let (w, h) = ((max_x - min_x) as u32, (max_y - min_y) as u32);
    Ok((x, y, w, h))
}

#[inline]
pub(super) fn argb_to_rgba(argb: u32) -> (u8, u8, u8, u8) {
    (
        (argb >> 16 & 0xFF) as u8,
        (argb >> 8 & 0xFF) as u8,
        (argb & 0xFF) as u8,
        (argb >> 24 & 0xFF) as u8,
    )
}

pub(super) struct Ripple {
    pub x: RippleFloat,
    pub y: RippleFloat,
    pub start_time: Instant,
}

impl Ripple {
    #[inline]
    pub fn retain_active(ripples: &mut Vec<Ripple>) {
        ripples.retain(|r| r.start_time.elapsed() < RIPPLE_DURATION);
    }

    pub fn get_radius_alpha(&self) -> (RippleFloat, RippleFloat) {
        let elapsed = self.start_time.elapsed();
        #[cfg(target_os = "macos")]
        let progress = (elapsed.as_secs_f64() / RIPPLE_DURATION.as_secs_f64()).min(1.0);
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let progress = (elapsed.as_secs_f32() / RIPPLE_DURATION.as_secs_f32()).min(1.0);
        #[cfg(target_os = "macos")]
        let radius = 25.0 * progress;
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        let radius = 45.0 * progress;
        let alpha = 1.0 - progress;
        (radius, alpha)
    }
}
