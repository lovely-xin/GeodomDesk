// 24FPS (actually 23.976FPS) is what video professionals ages ago determined to be the
// slowest playback rate that still looks smooth enough to feel real.
// Our eyes can see a slight difference and even though 30FPS actually shows
// more information and is more realistic.
// 60FPS is commonly used in game, teamviewer 12 support this for video editing user.

// how to capture with mouse cursor:
// https://docs.microsoft.com/zh-cn/windows/win32/direct3ddxgi/desktop-dup-api?redirectedfrom=MSDN

// RECORD: The following Project has implemented audio capture, hardware codec and mouse cursor drawn.
// https://github.com/PHZ76/DesktopSharing

// dxgi memory leak issue
// https://stackoverflow.com/questions/47801238/memory-leak-in-creating-direct2d-device
// but per my test, it is more related to AcquireNextFrame,
// https://forums.developer.nvidia.com/t/dxgi-outputduplication-memory-leak-when-using-nv-but-not-amd-drivers/108582

// to-do:
// https://slhck.info/video/2017/03/01/rate-control.html

use super::{display_service::check_display_changed, service::ServiceTmpl, video_qos::VideoQoS, *};
use crate::common::media_timing::{trace_enabled, Durations};
#[cfg(target_os = "linux")]
use crate::platform::linux::is_x11;
use crate::privacy_mode::{get_privacy_mode_conn_id, INVALID_PRIVACY_MODE_CONN_ID};
#[cfg(windows)]
use crate::{
    platform::windows::is_process_consent_running,
    privacy_mode::{is_current_privacy_mode_impl, PRIVACY_MODE_IMPL_WIN_MAG},
    ui_interface::is_installed,
};
use hbb_common::{anyhow::anyhow, config};
#[cfg(feature = "hwcodec")]
use scrap::hwcodec::{HwRamEncoder, HwRamEncoderConfig};
#[cfg(feature = "vram")]
use scrap::vram::{VRamEncoder, VRamEncoderConfig};
#[cfg(not(windows))]
use scrap::Capturer;
use scrap::{
    aom::AomEncoderConfig,
    codec::{Encoder, EncoderCfg},
    record::{Recorder, RecorderContext},
    vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
    CodecFormat, Display, EncodeInput, TraitCapturer, TraitPixelBuffer,
};
#[cfg(windows)]
use std::io::ErrorKind::ConnectionReset;
#[cfg(windows)]
use std::sync::Once;
use std::{
    io::ErrorKind::WouldBlock,
    ops::{Deref, DerefMut},
    time::{self, Duration, Instant},
};

pub const OPTION_REFRESH: &'static str = "refresh";

mod encode_budget;
#[cfg(any(windows, test))]
pub(super) mod first_frame;
mod receipts;
mod static_refresh;
#[cfg(all(target_os = "linux", feature = "x11-damage"))]
mod x11_wake;
pub(super) use receipts::VideoReceipts;

#[cfg(windows)]
const DXGI_RECOVERY_LIMIT: usize = 3;
#[cfg(windows)]
const DXGI_RECOVERY_WINDOW: Duration = Duration::from_secs(10);
#[cfg(windows)]
const DXGI_RECOVERY_FRAME_GRACE: Duration = Duration::from_secs(2);

#[cfg(windows)]
struct DxgiRecoveryState {
    attempts: usize,
    window_started: Option<Instant>,
    restart_pending: bool,
    fallback_pending: bool,
    #[cfg(feature = "vram")]
    readback_pending: bool,
}

#[cfg(windows)]
impl DxgiRecoveryState {
    fn new() -> Self {
        Self {
            attempts: 0,
            window_started: None,
            restart_pending: false,
            fallback_pending: false,
            #[cfg(feature = "vram")]
            readback_pending: false,
        }
    }

    fn next_attempt(&mut self) -> Option<usize> {
        if self
            .window_started
            .map(|started| started.elapsed() > DXGI_RECOVERY_WINDOW)
            .unwrap_or(true)
        {
            self.attempts = 0;
            self.window_started = Some(Instant::now());
        }
        if self.attempts >= DXGI_RECOVERY_LIMIT {
            self.fallback_pending = true;
            return None;
        }
        self.attempts += 1;
        self.restart_pending = true;
        Some(self.attempts)
    }

    fn take_restart_pending(&mut self) -> bool {
        std::mem::take(&mut self.restart_pending)
    }

    fn take_fallback_pending(&mut self) -> bool {
        std::mem::take(&mut self.fallback_pending)
    }
}

lazy_static::lazy_static! {
    pub(super) static ref VIDEO_QOS: Mutex<super::video_qos::Subscriptions> = Default::default();
    pub static ref IS_UAC_RUNNING: Arc<Mutex<bool>> = Default::default();
    pub static ref IS_FOREGROUND_WINDOW_ELEVATED: Arc<Mutex<bool>> = Default::default();
}

struct Screenshot {
    owner: i32,
    requested: Instant,
    sid: String,
    tx: Sender,
    restore_vram: bool,
}

// Compensate only for small timer overshoots. A blocked send, slow capture
// or rate change starts a fresh interval, with no catch-up burst.
#[derive(Default)]
struct CapturePacer {
    next: Option<(Instant, Duration)>,
    input_check: Option<Instant>,
}

impl CapturePacer {
    // An input can arrive before the compositor updates. A polling source can
    // check once more within one display interval, without moving the normal
    // capture grid. A blocking source normally gets new pixels on the first try.
    fn advance(&mut self, now: Instant) {
        if let Some((_, period)) = self.next {
            if (Duration::from_millis(16)..=Duration::from_millis(40)).contains(&period) {
                self.input_check = Some(now + (period * 3 / 4).min(Duration::from_millis(16)));
            }
        }
    }

    fn after_capture(
        &mut self,
        start: Instant,
        period: Duration,
        end: Instant,
        empty: bool,
    ) -> Duration {
        let check = self.input_check.take();
        if let Some((due, previous)) = self.next {
            let early = start < due || check.is_some();
            if early && empty && period == previous && end - start < period / 3 {
                let gap = Duration::from_millis(3);
                let tick = if due <= end { due + period } else { due };
                if let Some(at) = check.filter(|t| *t >= end + gap) {
                    if at > tick + gap && tick >= end + gap {
                        self.input_check = Some(at);
                    } else if at > tick || at + gap < tick {
                        // Merge close checks at the later time. Keep the original
                        // cadence if the application also misses that check.
                        let next = if at > tick { tick + period } else { tick };
                        self.next = Some((next, period));
                        return at - end;
                    }
                }
                self.next = Some((tick, period));
                return tick.saturating_duration_since(end);
            }
        }
        self.remaining(start, period, end)
    }

    fn remaining(&mut self, start: Instant, period: Duration, end: Instant) -> Duration {
        let tolerance = (period / 4).min(Duration::from_millis(4));
        let anchor = match self.next {
            Some((expected, previous))
                if previous == period && start.saturating_duration_since(expected) <= tolerance =>
            {
                expected.min(start)
            }
            _ => start,
        };
        let deadline = anchor + period;
        let wait = deadline.saturating_duration_since(end);
        self.next = (!wait.is_zero()).then_some((deadline, period));
        wait
    }
}

const FRAME_WAIT_LIMIT: Duration = Duration::from_secs(3);
const WRITE_CHECK_INTERVAL: Duration = Duration::from_millis(300);

struct PausedViewer {
    ticket: Option<u64>,
    retry_at: Instant,
    released: bool,
}

#[derive(PartialEq, Eq)]
enum Delivery {
    Waiting,
    PartialWrite,
}

#[derive(Clone, Copy)]
enum TailWindow {
    AwaitEarlier(Instant),
    SampleUntil(Instant),
    DrainUntil(Instant),
}

#[derive(Debug, PartialEq, Eq)]
enum CaptureWait {
    Pending,
    Delivered,
    SampleTail,
    Expired,
}

#[derive(Default)]
struct PendingFrame {
    generation: u64,
    // Only an actual partial native write permits early isolation. A pending
    // Web receipt or an unscheduled sender still gets the full ACK timeout.
    remaining: HashMap<i32, Delivery>,
    isolate_slow: bool,
    input: InputWake,
    last_write: Option<(usize, Duration)>,
    delivery: Option<Duration>,
    // A receipt window may admit the next frame before the current write
    // stalls. Track blocked transports across capture generations.
    blocked_writes: usize,
    tail_window: Option<TailWindow>,
    progressed: bool,
    paused: HashMap<i32, PausedViewer>,
    next_repair: Option<Instant>,
}

impl PendingFrame {
    fn drain_deadline(&self) -> Option<Instant> {
        match self.tail_window {
            Some(TailWindow::DrainUntil(until)) if !self.remaining.is_empty() => Some(until),
            _ => None,
        }
    }

    fn written_tail_deadline(&self) -> Option<Instant> {
        let TailWindow::SampleUntil(until) = self.tail_window? else {
            return None;
        };
        self.sole_write_complete().then_some(until)
    }

    fn sole_write_complete(&self) -> bool {
        self.remaining.len() == 1
            && self.last_write.is_some()
            && self.blocked_writes == 0
            && self.paused.is_empty()
    }
}

// Collapse a burst into one early capture. Keep the edge if dispatch races
// with entry into the pacing wait. Never use an input as a frame receipt.
#[derive(Default)]
struct InputWake {
    last_input: Option<Instant>,
    last_wake: Option<Instant>,
    pending: Option<Instant>,
}

impl InputWake {
    fn signal(&mut self, now: Instant) -> bool {
        self.last_input = Some(now);
        // Rate-limit actual wakes. Updating the cooldown on every keystroke
        // would suppress an entire burst of typing or scrolling.
        if self
            .last_wake
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(100))
        {
            return false;
        }
        self.pending.replace(now).is_none()
    }

    // A regular poll during a drag can fall just before the next paint.
    // Re-arm on the first empty tick after a sent frame, never on the early
    // input probe itself. Keep queued input and any edge received mid-capture.
    fn rearm_after_empty(&mut self, started: Instant, period: Duration) {
        if self
            .last_wake
            .is_some_and(|at| started.saturating_duration_since(at) >= period)
        {
            self.last_wake = None;
            self.pending = self.last_input.filter(|at| *at >= started).or(self.pending);
        }
    }

    fn take(&mut self, now: Instant, period: Duration) -> bool {
        let fresh = self
            .pending
            .take()
            .is_some_and(|t| now.saturating_duration_since(t) < period);
        if fresh {
            self.last_wake = Some(now);
        }
        fresh
    }
}

#[derive(Default)]
pub(super) struct VideoFrameController {
    pub(super) qos: Mutex<VideoQoS>,
    screenshot: Mutex<Option<Screenshot>>,
    stream: std::sync::atomic::AtomicU32,
    pending: Mutex<PendingFrame>,
    ready: std::sync::Condvar,
}

#[derive(Clone, Copy)]
pub(super) struct FrameBatch {
    generation: u64,
    shared: bool,
    tail: bool,
}

// Local only. A failed send, closed channel or dropped connection releases its
// share of the frame without looking up the monitor in a global registry.
pub(crate) struct FrameReceipt {
    owner: Arc<VideoFrameController>,
    batch: FrameBatch,
    conn_id: i32,
    stream: u32,
    pub(super) enqueued: Instant,
}

impl Drop for FrameReceipt {
    fn drop(&mut self) {
        self.owner
            .acknowledge(self.conn_id, Some(self.batch.generation));
    }
}

// Record the AV1 flush even when an ACK window owns the capture receipt.
pub(super) struct FrameWrite {
    blocked: bool,
    owner: Arc<VideoFrameController>,
    generation: u64,
    enqueued: Instant,
    bytes: usize,
}

impl FrameReceipt {
    fn retry_paused(&self, now: Instant) -> bool {
        let mut pending = self.owner.pending.lock().unwrap();
        if let Some(viewer) = pending.paused.get_mut(&self.conn_id) {
            if viewer.ticket == Some(self.batch.generation) {
                // The write drained, but this ACK window is about to go away.
                // Allow a rate-limited keyframe probe without faking a reply.
                viewer.ticket = None;
                viewer.retry_at = now;
                return true;
            }
        }
        false
    }

    pub(super) fn track_write(&self, bytes: usize) -> FrameWrite {
        FrameWrite {
            blocked: false,
            owner: self.owner.clone(),
            generation: self.batch.generation,
            enqueued: self.enqueued,
            bytes,
        }
    }
}

impl FrameWrite {
    pub(super) fn blocked(&mut self, local: Option<&FrameReceipt>) {
        if !self.blocked {
            let mut pending = self.owner.pending.lock().unwrap();
            pending.blocked_writes += 1;
            if let Some(ticket) =
                local.filter(|r| r.batch.shared && pending.generation == self.generation)
            {
                if let Some(state) = pending.remaining.get_mut(&ticket.conn_id) {
                    *state = Delivery::PartialWrite;
                }
            }
            self.blocked = true;
        }
    }

    pub(super) fn complete(mut self) {
        if self.bytes == 0 {
            return;
        }
        let mut pending = self.owner.pending.lock().unwrap();
        let blocked = self.blocked;
        if blocked {
            pending.blocked_writes -= 1;
            self.blocked = false;
        }
        if pending.generation == self.generation {
            let now = Instant::now();
            pending.last_write = Some((self.bytes, now.duration_since(self.enqueued)));
            if let Some(TailWindow::SampleUntil(end) | TailWindow::AwaitEarlier(end)) =
                pending.tail_window
            {
                // A large AV1 delta can spend the entire receipt window in write().
                // Give the sole viewer one ACK interval to drain the socket before
                // capturing another position that would already be stale on arrival.
                if blocked && now >= end && pending.sole_write_complete() {
                    pending.tail_window = Some(TailWindow::DrainUntil(now + receipts::ACK_TIMEOUT));
                }
                self.owner.ready.notify_one();
            }
        }
    }
}

impl Drop for FrameWrite {
    fn drop(&mut self) {
        if self.blocked {
            self.owner.pending.lock().unwrap().blocked_writes -= 1;
        }
    }
}

impl VideoFrameController {
    pub(super) fn request_screenshot(&self, owner: i32, sid: &str, tx: &Sender) -> bool {
        let mut slot = self.screenshot.lock().unwrap();
        if slot.as_ref().is_some_and(|pending| {
            !pending.tx.is_closed() && pending.requested.elapsed() < Duration::from_secs(30)
        }) {
            return false;
        }
        *slot = Some(Screenshot {
            owner,
            requested: Instant::now(),
            sid: sid.to_owned(),
            tx: tx.clone(),
            restore_vram: false,
        });
        true
    }

    pub(super) fn cancel_screenshot(&self, id: i32) {
        let request = self.screenshot.lock().unwrap().take_if(|r| r.owner == id);
        if let Some(request) = request {
            handle_screenshot(request, "Display no longer active.".into(), 0, 0, vec![]);
        }
    }

    #[cfg(test)]
    fn begin(&self, subscribers: impl Iterator<Item = i32>) -> FrameBatch {
        self.begin_frame(subscribers, &Message::new()).0
    }

    pub(super) fn begin_frame(
        &self,
        subscribers: impl Iterator<Item = i32>,
        msg: &Message,
    ) -> (FrameBatch, Vec<i32>) {
        let mut pending = self.pending.lock().unwrap();
        let tail = matches!(pending.tail_window.take(), Some(TailWindow::SampleUntil(until))
            if !pending.remaining.is_empty() && Instant::now() < until);
        pending.generation = pending.generation.wrapping_add(1);
        pending.last_write = None;
        pending.delivery = None;
        pending.progressed = false;
        pending.remaining.clear();
        pending
            .remaining
            .extend(subscribers.map(|id| (id, Delivery::Waiting)));
        let mut paused = Vec::new();
        if !pending.paused.is_empty() {
            use base::message_proto::video_frame::Union::*;
            let key = match &msg.video_frame().union {
                Some(Vp8s(v) | Vp9s(v) | Av1s(v)) => v.frames.first().is_some_and(|f| f.key),
                _ => false,
            };
            let now = Instant::now();
            let generation = pending.generation;
            let PendingFrame {
                paused: viewers,
                remaining,
                ..
            } = &mut *pending;
            viewers.retain(|id, viewer| {
                if key && viewer.released {
                    return false;
                }
                remaining.remove(id);
                if key && now >= viewer.retry_at {
                    // Probe an unresponsive viewer with this keyframe, but do
                    // not make the responsive viewers wait for it again.
                    viewer.ticket = Some(generation);
                    viewer.retry_at = now + Duration::from_millis(connection::SEND_TIMEOUT_VIDEO);
                } else {
                    paused.push(*id);
                }
                true
            });
        }
        let batch = FrameBatch {
            generation: pending.generation,
            shared: pending.isolate_slow && pending.remaining.len() > 1,
            tail,
        };
        (batch, paused)
    }

    // Never isolate the only viewer or a whole group with no progress.
    // If a viewer does not release its ticket at all, probe at the normal
    // socket timeout. Bound keyframe requests across the entire display.
    fn pause_late(&self, started: Instant, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(started);
        let mut pending = self.pending.lock().unwrap();
        if !pending.progressed || pending.remaining.is_empty() {
            return false;
        }
        if elapsed < receipts::ACK_TIMEOUT
            && (elapsed < WRITE_CHECK_INTERVAL
                || pending
                    .remaining
                    .values()
                    .any(|state| *state != Delivery::PartialWrite))
        {
            return false;
        }
        let generation = pending.generation;
        let retry_at = started + Duration::from_millis(connection::SEND_TIMEOUT_VIDEO);
        for id in std::mem::take(&mut pending.remaining).into_keys() {
            pending.paused.insert(
                id,
                PausedViewer {
                    ticket: Some(generation),
                    retry_at,
                    released: false,
                },
            );
        }
        true
    }

    fn reserve_repair(&self, now: Instant) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if pending.next_repair.is_some_and(|next| now < next)
            || !pending
                .paused
                .values()
                .any(|v| v.released || now >= v.retry_at)
        {
            return false;
        }
        pending.next_repair = Some(now + FRAME_WAIT_LIMIT);
        true
    }

    pub(super) fn receipt(self: &Arc<Self>, batch: FrameBatch, conn_id: i32) -> FrameReceipt {
        FrameReceipt {
            owner: self.clone(),
            batch,
            conn_id,
            stream: self.stream.load(std::sync::atomic::Ordering::Relaxed),
            enqueued: Instant::now(),
        }
    }

    pub(super) fn acknowledge(&self, id: i32, generation: Option<u64>) {
        let mut pending = self.pending.lock().unwrap();
        let current = pending.generation;
        if let Some(viewer) = pending.paused.get_mut(&id) {
            match generation {
                None => {
                    pending.paused.remove(&id);
                }
                Some(n) if Some(n) == viewer.ticket && n == current => {
                    // No intervening packet was withheld, so the reference
                    // chain is still intact.
                    pending.paused.remove(&id);
                }
                Some(n) if Some(n) == viewer.ticket => viewer.released = true,
                _ => {}
            }
            return;
        }
        if generation.is_some_and(|n| n != pending.generation) {
            return;
        }
        if pending.remaining.remove(&id).is_some() {
            pending.progressed |= generation.is_some();
            if pending.remaining.is_empty() {
                self.ready.notify_one();
            }
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(super) fn signal_input(&self) {
        let mut pending = self.pending.lock().unwrap();
        // Remember a recent input even if the previous frame still has a
        // receipt in flight. Only its receipt may release the capture wait.
        if pending.input.signal(Instant::now()) && pending.remaining.is_empty() {
            self.ready.notify_one();
        }
    }

    fn wait_for_input(
        &self,
        timeout: Duration,
        period: Duration,
        empty_after_frame: Option<Instant>,
    ) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if let Some(started) = empty_after_frame {
            pending.input.rearm_after_empty(started, period);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            let wait = deadline.saturating_duration_since(now);
            if wait.is_zero() {
                return false;
            }
            if pending.remaining.is_empty() && pending.input.take(now, period) {
                return true;
            }
            pending = self.ready.wait_timeout(pending, wait).unwrap().0;
        }
    }

    fn idle_for(&self, period: Duration, estimate: Option<usize>, budget: Duration) -> bool {
        let pending = self.pending.lock().unwrap();
        let Some((sent, elapsed)) = pending.last_write else {
            return false;
        };
        if !pending.remaining.is_empty()
            || pending.blocked_writes > 0
            || pending
                .input
                .last_input
                .is_some_and(|t| t.elapsed() < period)
            || sent == 0
            || elapsed > budget
            || match estimate {
                Some(bytes) => {
                    elapsed.as_nanos() * bytes as u128 > budget.as_nanos() * sent as u128
                }
                // A local flush can complete while the previous refinement is still in transit.
                None => !pending.delivery.is_some_and(|rtt| rtt <= budget),
            }
        {
            return false;
        }
        drop(pending);
        self.qos.lock().unwrap().allow_idle_quality()
    }

    pub(super) fn set_isolation(&self, enabled: bool) {
        let mut p = self.pending.lock().unwrap();
        p.isolate_slow = enabled;
        p.tail_window = None;
    }

    fn can_pace_shared(&self) -> bool {
        let p = self.pending.lock().unwrap();
        p.isolate_slow && p.progressed && p.remaining.is_empty() && p.blocked_writes == 0
    }

    pub(super) fn page_recording(&self) -> bool {
        self.qos.try_lock().map(|qos| qos.record()).unwrap_or(true)
    }

    pub(super) fn ready_for_refinement(&self) -> bool {
        let p = self.pending.lock().unwrap();
        p.remaining.is_empty() && p.blocked_writes == 0 && p.paused.is_empty()
    }

    #[cfg(test)]
    fn can_sample_tail(&self) -> bool {
        self.wait_for_delivery(Duration::ZERO, true) == CaptureWait::SampleTail
    }

    pub(super) fn wait_remaining(&self, elapsed: Duration) -> Duration {
        if elapsed < receipts::ACK_TIMEOUT {
            return FRAME_WAIT_LIMIT - elapsed;
        }
        let pending = self.pending.lock().unwrap();
        let remaining =
            Duration::from_millis(connection::SEND_TIMEOUT_VIDEO).saturating_sub(elapsed);
        if let Some(until) = pending.drain_deadline() {
            return remaining.min(until.saturating_duration_since(Instant::now()));
        }
        if pending.blocked_writes > 0 {
            remaining
        } else {
            FRAME_WAIT_LIMIT.saturating_sub(elapsed)
        }
    }

    pub(super) fn wait(&self, timeout: Duration) -> bool {
        self.wait_for_delivery(timeout, false) == CaptureWait::Delivered
    }

    // Only an ACK or cancellation releases the ticket. A written delta can
    // separately wake capture after the first check, without faking an ACK.
    fn wait_for_delivery(&self, timeout: Duration, wake_on_tail: bool) -> CaptureWait {
        let (pending, _) = self
            .ready
            .wait_timeout_while(self.pending.lock().unwrap(), timeout, |p| {
                !p.remaining.is_empty() && (!wake_on_tail || p.written_tail_deadline().is_none())
            })
            .unwrap();
        if pending.remaining.is_empty() {
            return CaptureWait::Delivered;
        }
        match pending.written_tail_deadline() {
            None => CaptureWait::Pending,
            Some(until) if Instant::now() < until => CaptureWait::SampleTail,
            Some(_) => CaptureWait::Expired,
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum VideoSource {
    Monitor,
    Camera,
}

impl VideoSource {
    pub fn service_name_prefix(&self) -> &'static str {
        match self {
            VideoSource::Monitor => "monitor",
            VideoSource::Camera => "camera",
        }
    }

    pub fn is_monitor(&self) -> bool {
        matches!(self, VideoSource::Monitor)
    }

    pub fn is_camera(&self) -> bool {
        matches!(self, VideoSource::Camera)
    }

    pub(super) fn can_capture_still(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.is_monitor() && is_x11()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
}

#[derive(Clone)]
pub struct VideoService {
    sp: GenericService,
    idx: usize,
    source: VideoSource,
    #[cfg(windows)]
    dxgi_recovery_state: Arc<Mutex<DxgiRecoveryState>>,
}

impl Deref for VideoService {
    type Target = ServiceTmpl<ConnInner>;

    fn deref(&self) -> &Self::Target {
        &self.sp
    }
}

impl DerefMut for VideoService {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sp
    }
}

pub fn get_service_name(source: VideoSource, idx: usize) -> String {
    format!("{}{}", source.service_name_prefix(), idx)
}

pub fn new(source: VideoSource, idx: usize) -> GenericService {
    let vs = VideoService {
        sp: GenericService::new(get_service_name(source, idx), true),
        idx,
        source,
        #[cfg(windows)]
        dxgi_recovery_state: Arc::new(Mutex::new(DxgiRecoveryState::new())),
    };
    // Install the source before its first subscription (before the first frame).
    vs.sp.frame_controller();
    GenericService::run(&vs, run);
    vs.sp
}

// Capturer object is expensive, avoiding to create it frequently.
fn create_capturer(
    _privacy_mode_id: i32,
    display: Display,
    _current: usize,
    _portable_service_running: bool,
) -> ResultType<Box<dyn TraitCapturer>> {
    #[cfg(windows)]
    {
        if _privacy_mode_id > 0 {
            // The magnifier backend can only capture one monitor.
            if let Some(capture) = crate::privacy_mode::win_mag::create_capturer(
                _privacy_mode_id,
                display.origin(),
                display.width(),
                display.height(),
            )? {
                return Ok(Box::new(capture));
            }
        }
        crate::portable_service::client::create_capturer(
            _current,
            display,
            _portable_service_running,
        )
    }
    #[cfg(not(windows))]
    {
        log::debug!("Create capturer from scrap");
        Ok(Box::new(
            Capturer::new(display).with_context(|| "Failed to create capturer")?,
        ))
    }
}

// This function works on privacy mode. Windows only for now.
pub fn test_create_capturer(
    privacy_mode_id: i32,
    display_idx: usize,
    timeout_millis: u64,
) -> String {
    let test_begin = Instant::now();
    loop {
        let err = match Display::all() {
            Ok(mut displays) => {
                if displays.len() <= display_idx {
                    anyhow!(
                        "Failed to get display {}, the displays' count is {}",
                        display_idx,
                        displays.len()
                    )
                } else {
                    let display = displays.remove(display_idx);
                    match create_capturer(privacy_mode_id, display, display_idx, false) {
                        Ok(_) => return "".to_owned(),
                        Err(e) => e,
                    }
                }
            }
            Err(e) => e.into(),
        };
        if test_begin.elapsed().as_millis() >= timeout_millis as _ {
            return err.to_string();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

// Note: This function is extremely expensive, do not call it frequently.
#[cfg(windows)]
fn check_uac_switch(privacy_mode_id: i32, capturer_privacy_mode_id: i32) -> ResultType<()> {
    if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
        && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
    {
        if !is_installed() {
            if privacy_mode_id != capturer_privacy_mode_id {
                if !is_process_consent_running()? {
                    bail!("consent.exe is not running");
                }
            }
            if is_process_consent_running()? {
                bail!("consent.exe is running");
            }
        }
    }
    Ok(())
}

pub(super) struct CapturerInfo {
    #[cfg(windows)]
    source_hz: Option<u32>,
    pub origin: (i32, i32),
    pub width: usize,
    pub height: usize,
    pub ndisplay: usize,
    pub current: usize,
    pub privacy_mode_id: i32,
    pub _capturer_privacy_mode_id: i32,
    pub capturer: Box<dyn TraitCapturer>,
}

impl Deref for CapturerInfo {
    type Target = Box<dyn TraitCapturer>;

    fn deref(&self) -> &Self::Target {
        &self.capturer
    }
}

impl DerefMut for CapturerInfo {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.capturer
    }
}

fn get_capturer_monitor(
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    #[cfg(target_os = "linux")]
    {
        if !is_x11() {
            return super::wayland::get_capturer_for_display(current);
        }
    }

    let mut displays = Display::all()?;
    let ndisplay = displays.len();
    if ndisplay <= current {
        bail!(
            "Failed to get display {}, displays len: {}",
            current,
            ndisplay
        );
    }

    let display = displays.remove(current);

    #[cfg(target_os = "linux")]
    if let Display::X11(inner) = &display {
        if let Err(err) = inner.get_shm_status() {
            log::warn!(
                "MIT-SHM extension not working properly on select X11 server: {:?}",
                err
            );
        }
    }

    let (origin, width, height) = (display.origin(), display.width(), display.height());
    let name = display.name();
    log::debug!(
        "#displays={}, current={}, origin: {:?}, width={}, height={}, cpus={}/{}, name:{}",
        ndisplay,
        current,
        &origin,
        width,
        height,
        num_cpus::get_physical(),
        num_cpus::get(),
        &name,
    );

    let privacy_mode_id = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    #[cfg(not(windows))]
    let capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    let mut capturer_privacy_mode_id = privacy_mode_id;
    #[cfg(windows)]
    {
        if capturer_privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID
            && is_current_privacy_mode_impl(PRIVACY_MODE_IMPL_WIN_MAG)
        {
            if !is_installed() {
                if is_process_consent_running()? {
                    capturer_privacy_mode_id = INVALID_PRIVACY_MODE_CONN_ID;
                }
            }
        }
    }
    log::debug!(
        "Try create capturer with capturer privacy mode id {}",
        capturer_privacy_mode_id,
    );

    if privacy_mode_id != INVALID_PRIVACY_MODE_CONN_ID {
        if privacy_mode_id != capturer_privacy_mode_id {
            log::info!("In privacy mode, but show UAC prompt window for now");
        } else {
            log::info!("In privacy mode, the peer side cannot watch the screen");
        }
    }
    #[cfg(windows)]
    let source_hz = display.refresh_rate();
    let capturer = create_capturer(
        capturer_privacy_mode_id,
        display,
        current,
        portable_service_running,
    )?;
    Ok(CapturerInfo {
        #[cfg(windows)]
        source_hz,
        origin,
        width,
        height,
        ndisplay,
        current,
        privacy_mode_id,
        _capturer_privacy_mode_id: capturer_privacy_mode_id,
        capturer,
    })
}

fn get_capturer_camera(current: usize) -> ResultType<CapturerInfo> {
    let cameras = camera::Cameras::get_sync_cameras();
    let ncamera = cameras.len();
    if ncamera <= current {
        bail!("Failed to get camera {}, cameras len: {}", current, ncamera,);
    }
    let Some(camera) = cameras.get(current) else {
        bail!(
            "Camera of index {} doesn't exist or platform not supported",
            current
        );
    };
    let capturer = camera::Cameras::get_capturer(current)?;
    let (width, height) = (camera.width as usize, camera.height as usize);
    let origin = (camera.x as i32, camera.y as i32);
    let name = &camera.name;
    let privacy_mode_id = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    let _capturer_privacy_mode_id = privacy_mode_id;
    log::debug!(
        "#cameras={}, current={}, origin: {:?}, width={}, height={}, cpus={}/{}, name:{}",
        ncamera,
        current,
        &origin,
        width,
        height,
        num_cpus::get_physical(),
        num_cpus::get(),
        name,
    );
    return Ok(CapturerInfo {
        #[cfg(windows)]
        source_hz: None,
        origin,
        width,
        height,
        ndisplay: ncamera,
        current,
        privacy_mode_id,
        _capturer_privacy_mode_id: privacy_mode_id,
        capturer,
    });
}
fn get_capturer(
    source: VideoSource,
    current: usize,
    portable_service_running: bool,
) -> ResultType<CapturerInfo> {
    match source {
        VideoSource::Monitor => get_capturer_monitor(current, portable_service_running),
        VideoSource::Camera => get_capturer_camera(current),
    }
}

fn run(vs: VideoService) -> ResultType<()> {
    let _raii = Raii::new(vs.sp.name(), vs.sp.frame_controller());
    let frame_controller = &_raii.source;
    #[cfg(target_os = "linux")]
    let _wayland = if vs.source.is_monitor() && !is_x11() {
        Some(super::wayland::start_capture()?)
    } else {
        None
    };

    #[cfg(windows)]
    let last_portable_service_running = crate::portable_service::client::running();
    #[cfg(not(windows))]
    let last_portable_service_running = false;

    let display_idx = vs.idx;
    #[cfg(windows)]
    let dxgi_recovery_state = vs.dxgi_recovery_state.clone();
    let sp = vs.sp;
    let mut c = get_capturer(vs.source, display_idx, last_portable_service_running)?;
    // Only the primary monitor uses the portable service's single frame slot.
    #[cfg(windows)]
    let portable_primary = last_portable_service_running
        && vs.source.is_monitor()
        && c.origin == (0, 0)
        && c.width > 0
        && c.height > 0;
    #[cfg(windows)]
    let watch_portable = portable_primary && c.privacy_mode_id == INVALID_PRIVACY_MODE_CONN_ID;
    #[cfg(windows)]
    // ACCESS_LOST marks the next successful capturer creation as a recovery. This timestamp is
    // consumed once and temporarily holds off the normal WouldBlock-to-GDI fallback, giving the
    // replacement DXGI capturer time to produce its first frame. Normal startup is unaffected.
    let dxgi_recovery_started = dxgi_recovery_state
        .lock()
        .unwrap()
        .take_restart_pending()
        .then(Instant::now);
    #[cfg(windows)]
    if dxgi_recovery_state.lock().unwrap().take_fallback_pending() && !portable_primary {
        c.set_gdi();
        log::info!("dxgi recovery exhausted, fall back to gdi");
    }
    #[cfg(windows)]
    if !portable_primary && !scrap::codec::enable_directx_capture() && !c.is_gdi() {
        log::info!("disable dxgi with option, fall back to gdi");
        c.set_gdi();
    }
    let (mut quality, client_record) = {
        let mut qos = frame_controller.qos.lock().unwrap();
        #[cfg(windows)]
        qos.set_source_hz(c.source_hz);
        (qos.ratio(), qos.record())
    };
    let record_incoming = config::option2bool(
        "allow-auto-record-incoming",
        &Config::get_option("allow-auto-record-incoming"),
    );
    #[cfg(all(windows, feature = "vram"))]
    let mut retry_readback = {
        // A failed texture path needs one CPU attempt on this source. Never
        // leave a process-wide veto behind when a monitor disappears.
        let retry = std::mem::take(&mut dxgi_recovery_state.lock().unwrap().readback_pending);
        let screenshot = frame_controller
            .screenshot
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|r| r.restore_vram);
        if retry || screenshot {
            VRamEncoder::set_not_use(sp.name(), true);
        }
        retry && !screenshot && !last_portable_service_running && vs.source.is_monitor()
    };
    let (mut encoder, encoder_cfg, codec_format, preference, use_i444) = setup_encoder(
        &c,
        sp.name(),
        quality,
        client_record || record_incoming,
        last_portable_service_running,
        vs.source,
    )?;
    let recorder = get_recorder(record_incoming, display_idx, vs.source.is_camera());
    #[cfg(feature = "vram")]
    c.set_output_texture(encoder.input_texture());
    #[cfg(target_os = "android")]
    if vs.source.is_monitor() {
        if check_change_scale(encoder.is_hardware()) {
            try_broadcast_display_changed(&sp, display_idx, &c, true).ok();
            return Ok(());
        }
    }
    {
        let bitrate = encoder.bitrate();
        let supports_quality = encoder.support_changing_quality();
        let mut qos = frame_controller.qos.lock().unwrap();
        qos.store_bitrate(&_raii.name, bitrate);
        qos.set_support_changing_quality(&_raii.name, supports_quality);
    }
    log::info!("initial quality: {quality:?}");

    if sp.is_option_true(OPTION_REFRESH) {
        sp.set_option_bool(OPTION_REFRESH, false);
    }

    let start = time::Instant::now();
    let mut last_check_displays = time::Instant::now();
    #[cfg(windows)]
    let mut try_gdi = if portable_primary { 0 } else { 1 };
    #[cfg(windows)]
    let mut first_packet = if watch_portable {
        first_frame::FirstFrame::start(start, first_frame::STREAM_GRACE)
    } else {
        first_frame::FirstFrame::default()
    };
    #[cfg(windows)]
    log::info!(
        "portable primary: {portable_primary}, local GDI: {}",
        c.is_gdi()
    );
    #[cfg(windows)]
    start_uac_elevation_check();

    let mut yuv = Vec::new();
    let mut mid_data = Vec::new();
    let mut repeat_encode_counter = 0;
    let repeat_encode_max = 10;
    let mut encode_fail_counter = 0;
    let mut first_frame = true;
    // Set once the encoder emits its first packet; until then it may legitimately return nothing.
    let mut encoder_warmed_up = false;
    let capture_width = c.width;
    let capture_height = c.height;
    let mut static_refresh = static_refresh::StaticRefresh::new(
        vs.source,
        codec_format,
        &encoder_cfg,
        &sp,
        &recorder,
        display_idx,
        capture_width,
        capture_height,
    );
    let (mut second_instant, mut send_counter) = (Instant::now(), 0);
    let mut quality_retry_at = Instant::now();
    let mut pacer = CapturePacer::default();
    #[cfg(all(target_os = "linux", feature = "x11-damage"))]
    let mut changes = x11_wake::Watch::default();
    let mut budget = encode_budget::EncodeBudget::default();
    let mut last_av1_work = Duration::MAX;
    let mut detail_deferred = false;
    let mut refresh_retry_at = Instant::now();
    let isolate_slow = vs.source.is_monitor()
        && !client_record
        && !record_incoming
        && matches!(
            codec_format,
            CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1
        );
    frame_controller.set_isolation(isolate_slow);
    let mut had_slow_viewer = false;
    let mut page_sender = crate::av1_page::PageSender::default();
    let allow_page = isolate_slow
        && !use_i444
        && codec_format == CodecFormat::AV1
        && (capture_width, capture_height) == (3840, 2160)
        && crate::av1_page::enabled();
    let mut sampling_tail = false;
    let mut previous_sent = false;
    let mut timing = trace_enabled().then(CaptureTiming::default);
    let mut last_report = Instant::now();

    // Joining is a normal stream boundary, not a capture failure. Finish
    // without error backoff and leave the existing connections subscribed.
    while sp.can_capture_video(first_frame) {
        let iteration = Instant::now();
        #[cfg(windows)]
        check_uac_switch(c.privacy_mode_id, c._capturer_privacy_mode_id)?;
        let previous_quality = quality;
        let Some((requested_period, allow_wake, defer_detail, choice)) = check_qos(
            &mut encoder,
            &mut quality,
            &mut quality_retry_at,
            client_record,
            &mut send_counter,
            &mut second_instant,
            frame_controller,
            &_raii.name,
        ) else {
            return Ok(());
        };
        if isolate_slow
            && codec_format == CodecFormat::AV1
            && detail_deferred != defer_detail
            && iteration >= refresh_retry_at
        {
            match encoder.set_cyclic_refresh(!defer_detail) {
                Ok(()) => detail_deferred = defer_detail,
                Err(err) => {
                    refresh_retry_at = iteration + Duration::from_secs(30);
                    log::warn!("Could not change AV1 cyclic refresh: {err}");
                }
            }
        }
        let adaptive = allow_wake && vs.source.is_monitor() && !record_incoming;
        let spf = budget.period(requested_period, adaptive);
        let allow_detail = adaptive
            && !detail_deferred
            && spf == requested_period
            && spf <= Duration::from_millis(40)
            && quality >= scrap::codec::BR_BALANCED;
        if !allow_detail {
            static_refresh.cancel_motion();
        }
        static_refresh.observe_quality(choice, previous_quality, quality, || {
            !record_incoming && frame_controller.ready_for_refinement()
        });
        // On macOS, a refresh here would destroy a hardware encoder that has been fed a frame but
        // not yet produced its first packet, restarting the warm-up forever. Defer until it has;
        // one that never does is still switched away from by max_fail_times in handle_one_frame.
        // The pending first keyframe also satisfies refresh. Do not let repeated
        // requests restart the same stalled helper and reset the deadline.
        #[cfg(windows)]
        if first_packet.pending() && sp.is_option_true(OPTION_REFRESH) {
            sp.set_option_bool(OPTION_REFRESH, false);
            if try_broadcast_display_changed(&sp, display_idx, &c, true)? {
                return Ok(());
            }
        }
        if sp.is_option_true(OPTION_REFRESH)
            && refresh_allowed(first_frame, encoder_warmed_up, encoder.latency_free())
        {
            if vs.source.is_monitor() {
                let _ = try_broadcast_display_changed(&sp, display_idx, &c, true);
            }
            log::info!("switch to refresh");
            return Ok(());
        }
        let (next_codec, next_i444) = Encoder::negotiated_encoding(&encoder_cfg);
        if preference != next_codec {
            log::info!("switch due to codec changed, {preference:?} -> {next_codec:?}");
            return Ok(());
        }
        #[cfg(windows)]
        if last_portable_service_running != crate::portable_service::client::running() {
            log::info!("switch due to portable service running changed");
            return Ok(());
        }
        if next_i444 != use_i444 {
            log::info!("switch due to i444 changed");
            return Ok(());
        }
        #[cfg(all(windows, feature = "vram"))]
        if c.is_gdi() && encoder.input_texture() {
            log::info!("changed to gdi when using vram");
            dxgi_recovery_state.lock().unwrap().readback_pending = true;
            bail!("SWITCH");
        }
        if vs.source.is_monitor() && check_privacy_mode_changed(&sp, display_idx, &c) {
            return Ok(());
        }
        #[cfg(windows)]
        {
            let local_fallback = watch_portable && c.is_gdi();
            if (crate::platform::windows::desktop_changed()
                && (local_fallback || !crate::portable_service::client::running()))
                || (local_fallback && *IS_UAC_RUNNING.lock().unwrap())
            {
                bail!("Desktop changed");
            }
        }
        let now = time::Instant::now();
        if vs.source.is_monitor() && last_check_displays.elapsed().as_millis() > 1000 {
            last_check_displays = now;
            // This check may be redundant, but it is better to be safe.
            // The previous check in `sp.is_option_true(OPTION_REFRESH)` block may be enough.
            if try_broadcast_display_changed(&sp, display_idx, &c, false)? {
                return Ok(());
            }
        }

        let mut sent = false;
        let mut changed = false;
        let repair = had_slow_viewer && frame_controller.reserve_repair(now);
        if repair {
            page_sender.retire();
            encoder.request_keyframe();
        }

        let time = now - start;
        let ms = (time.as_secs() * 1000 + time.subsec_millis() as u64) as i64;
        // Restarting the encoder for a screenshot resets PTS and splits active recordings.
        #[cfg(target_os = "linux")]
        if vs.source.can_capture_still() && frame_controller.screenshot.lock().unwrap().is_some() {
            c.reset_frame_comparison();
        }
        let before_capture = timing.as_ref().map(|_| Instant::now());
        let res = match c.frame(spf) {
            Ok(frame) => {
                if let (Some(sample), Some(start)) = (timing.as_mut(), before_capture) {
                    sample.capture.push(start.elapsed());
                }
                repeat_encode_counter = 0;
                if frame.valid() {
                    changed = true;
                    let screenshot = {
                        let mut slot = frame_controller.screenshot.lock().unwrap();
                        if let Some(request) = slot.as_mut() {
                            if matches!(&frame, scrap::Frame::Texture(_)) && !request.restore_vram {
                                // Keep ownership across the switch to CPU readback.
                                request.restore_vram = true;
                                return Ok(());
                            }
                        }
                        slot.take()
                    };
                    if let Some(screenshot) = screenshot {
                        let restore_vram = screenshot.restore_vram;
                        let (msg, w, h, data) = match &frame {
                            scrap::Frame::PixelBuffer(f) => match get_rgba_from_pixelbuf(f) {
                                Ok(rgba) => ("".to_owned(), f.width(), f.height(), rgba),
                                Err(e) => {
                                    let serr = e.to_string();
                                    log::error!(
                                        "Failed to convert the pix format into rgba, {}",
                                        &serr
                                    );
                                    (format!("Convert pixfmt: {}", serr), 0, 0, vec![])
                                }
                            },
                            scrap::Frame::Texture(_) => (
                                "Please change codec and try again.".to_owned(),
                                0,
                                0,
                                vec![],
                            ),
                        };
                        std::thread::spawn(move || {
                            handle_screenshot(screenshot, msg, w, h, data);
                        });
                        if restore_vram {
                            return Ok(());
                        }
                    }

                    let measure_recovery =
                        codec_format == CodecFormat::AV1 && quality < scrap::codec::BR_SPEED;
                    let before_conversion =
                        (adaptive || measure_recovery || timing.is_some()).then(Instant::now);
                    // Start an ordinary AV1 stream first. A joining viewer must
                    // always receive its regular snapshot and keyframe.
                    let page = if allow_page
                        && !first_frame
                        && encoder_warmed_up
                        && !repair
                        && frame_controller.ready_for_refinement()
                    {
                        match &frame {
                            scrap::Frame::PixelBuffer(pixels) => sp.page_viewer().and_then(|permit| {
                                page_sender.prepare(pixels).map(|data| (permit, data))
                            }),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let frame = frame.to(encoder.yuvfmt(), &mut yuv, &mut mid_data)?;
                    if let (Some(sample), Some(start)) = (timing.as_mut(), before_conversion) {
                        sample.conversion.push(start.elapsed());
                    }
                    static_refresh.on_frame(&frame);
                    let starting = first_frame;
                    let installed = if let Some((permit, data)) = page {
                        match crate::av1_page::package(data, display_idx, ms, &mut encoder, &frame) {
                            Ok(None) => false,
                            Ok(Some(vf)) => {
                                let mut msg = Message::new();
                                msg.set_video_frame(vf);
                                if !sp.send_checked(msg.into(), Some(permit.clone())) {
                                    // The encoder now references a page that was never delivered.
                                    // Restart even if a replacement keyframe would fail to encode.
                                    permit.retire();
                                    return Ok(());
                                }
                                true
                            }
                            Err(()) => {
                                permit.retire();
                                return Ok(());
                            }
                        }
                    } else {
                        false
                    };
                    let result = if installed {
                        encode_fail_counter = 0;
                        static_refresh::FrameEncodeResult {
                            sent: true,
                            vpx_no_output: false,
                        }
                    } else {
                        handle_one_frame(
                            display_idx,
                            &sp,
                            frame,
                            ms,
                            &mut encoder,
                            &recorder,
                            timing.as_mut(),
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            capture_width,
                            capture_height,
                        )?
                    };
                    let mut spare = false;
                    if (adaptive || measure_recovery) && result.sent {
                        if let Some(started) = before_conversion {
                            let end = Instant::now();
                            let work = end.duration_since(started);
                            if measure_recovery {
                                last_av1_work = work;
                            }
                            if adaptive {
                                budget.observe(end, requested_period, work);
                                spare = allow_detail && work < spf * 4 / 5;
                            }
                        }
                    }
                    static_refresh.on_frame_encoded(&result, spare, quality);
                    if starting {
                        static_refresh.on_stream_start(client_record || record_incoming);
                    }
                    sent = result.sent;
                    send_counter += 1;
                }
                #[cfg(windows)]
                {
                    #[cfg(feature = "vram")]
                    if retry_readback && changed && !c.is_gdi() {
                        VRamEncoder::set_not_use(sp.name(), false);
                        retry_readback = false;
                    }
                    try_gdi = 0;
                }
                Ok(())
            }
            Err(err) => Err(err),
        };

        // All users of the borrowed pixels are done. Do not hold the portable
        // service's single frame slot through network waits or frame pacing.
        #[cfg(windows)]
        if portable_primary {
            c.release_frame();
        }

        match res {
            Err(ref e) if e.kind() == WouldBlock => {
                #[cfg(windows)]
                if dxgi_recovery_started
                    .map(|started| started.elapsed() >= DXGI_RECOVERY_FRAME_GRACE)
                    .unwrap_or(true)
                {
                    if try_gdi > 0 && !c.is_gdi() {
                        if try_gdi > 3 {
                            c.set_gdi();
                            try_gdi = 0;
                            log::info!("No image, fall back to gdi");
                        }
                        try_gdi += 1;
                    }
                }
                if (repair || !encoder.latency_free()) && !yuv.is_empty() {
                    // The desktop can remain static after the last withheld delta.
                    if repair || repeat_encode_counter < repeat_encode_max {
                        repeat_encode_counter += 1;
                        sent = handle_one_frame(
                            display_idx,
                            &sp,
                            EncodeInput::YUV(&yuv),
                            ms,
                            &mut encoder,
                            &recorder,
                            timing.as_mut(),
                            &mut encode_fail_counter,
                            &mut first_frame,
                            &mut encoder_warmed_up,
                            capture_width,
                            capture_height,
                        )?
                        .sent;
                        static_refresh.on_encoded(sent);
                        send_counter += 1;
                    }
                }
                // A large delta still in flight may be followed by one real
                // change. Do not spend that opportunity on static refinements.
                if !sent && (!sampling_tail || frame_controller.wait(Duration::ZERO)) {
                    sampling_tail = false;
                    if allow_detail {
                        let spare = last_av1_work < (spf * 2).min(Duration::from_millis(50));
                        static_refresh.recover_idle_quality(
                            quality,
                            spare,
                            |quiet, bytes, interval| {
                                frame_controller.idle_for(quiet, bytes, interval)
                            },
                        );
                    }
                    sent = static_refresh.try_encode(&yuv, spf, quality, now, ms, &mut encoder);
                }
            }
            Err(err) => {
                #[cfg(windows)]
                // The display-change check can restart capture before error handling below.
                let recovery_attempt =
                    if !portable_primary && !c.is_gdi() && err.kind() == ConnectionReset {
                        dxgi_recovery_state.lock().unwrap().next_attempt()
                    } else {
                        None
                    };
                // A display change can require a different capture device.
                if vs.source.is_monitor()
                    && try_broadcast_display_changed(&sp, display_idx, &c, true)?
                {
                    return Ok(());
                }

                #[cfg(windows)]
                if !portable_primary && !c.is_gdi() {
                    if err.kind() == ConnectionReset {
                        if let Some(attempt) = recovery_attempt {
                            log::debug!(
                                "dxgi access lost, restart capture: attempt {attempt}, error: {err:?}"
                            );
                            bail!("SWITCH");
                        }
                        log::warn!(
                            "dxgi access lost after {DXGI_RECOVERY_LIMIT} restarts in {} seconds, fall back to gdi: {err:?}",
                            DXGI_RECOVERY_WINDOW.as_secs()
                        );
                        dxgi_recovery_state.lock().unwrap().take_fallback_pending();
                    }
                    if !c.set_gdi() {
                        return Err(err.into());
                    }
                    log::info!("dxgi error, fall back to gdi: {:?}", err);
                    continue;
                }
                return Err(err.into());
            }
            Ok(()) => {}
        }

        #[cfg(windows)]
        if first_packet.timed_out(now, sent) && sp.can_capture_video(first_frame) {
            if check_privacy_mode_changed(&sp, display_idx, &c) {
                return Ok(());
            }
            if c.is_gdi() {
                // Restart just this display's encoder and capture if even the local
                // source produced no packet. Subscribers and the helper stay alive.
                hbb_common::throttled_log!(
                    Duration::from_secs(30),
                    warn,
                    "No first packet on display {display_idx} after local GDI, restarting video"
                );
                bail!("SWITCH");
            }
            if !crate::platform::windows::desktop_changed() && !*IS_UAC_RUNNING.lock().unwrap() {
                let switched = c.set_gdi();
                hbb_common::throttled_log!(
                    Duration::from_secs(30), warn,
                    "Portable first packet timeout on display {display_idx}, received pixels={}, local GDI={switched}",
                    !first_frame
                );
                if !switched {
                    // Re-enumerate instead of substituting an unrelated display.
                    bail!("SWITCH");
                }
            }
            first_packet =
                first_frame::FirstFrame::start(Instant::now(), first_frame::STREAM_GRACE);
        }

        if sent {
            sampling_tail = false;
            let wait_started = Instant::now();
            loop {
                if vs.source.is_monitor() && check_privacy_mode_changed(&sp, display_idx, &c) {
                    return Ok(());
                }
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(wait_started);
                let remaining = frame_controller.wait_remaining(elapsed);
                let mut interval = remaining.min(WRITE_CHECK_INTERVAL);
                if isolate_slow {
                    let grace =
                        (wait_started + receipts::ACK_TIMEOUT).saturating_duration_since(now);
                    if !grace.is_zero() {
                        interval = interval.min(grace);
                    }
                }
                if remaining.is_zero() {
                    break;
                }
                match frame_controller
                    .wait_for_delivery(interval, isolate_slow && elapsed >= WRITE_CHECK_INTERVAL)
                {
                    // Resume capture once the viewer is ready or its permit expires.
                    CaptureWait::Delivered | CaptureWait::Expired => break,
                    _ if !sp.can_capture_video(false) => break,
                    CaptureWait::SampleTail => {
                        sampling_tail = true;
                        if let Some(sample) = timing.as_mut() {
                            sample.tail_probes += 1;
                        }
                        break;
                    }
                    CaptureWait::Pending => {}
                }
                if isolate_slow && frame_controller.pause_late(wait_started, Instant::now()) {
                    had_slow_viewer = true;
                    break;
                }
            }
            if let Some(sample) = timing.as_mut() {
                sample.receipt.push(wait_started.elapsed());
            }
        }

        let end = Instant::now();
        if let Some(sample) = timing.as_mut() {
            if end.duration_since(last_report) >= Duration::from_secs(1) {
                sample.report(display_idx, spf);
                last_report = end;
            }
        }
        let can_advance = adaptive && spf == requested_period && encoder_warmed_up;
        let empty = can_advance && !changed && !sent;
        let empty_after_frame = (empty && previous_sent).then_some(iteration);
        previous_sent = sent;
        let wait = pacer.after_capture(iteration, spf, end, empty);
        #[cfg(all(target_os = "linux", feature = "x11-damage"))]
        let wait = changes.remaining(empty, end, wait);
        log::trace!("capture loop {:?}, wait {:?}", end - iteration, wait);
        if !wait.is_zero() {
            if can_advance {
                if frame_controller.wait_for_input(wait, spf, empty_after_frame) {
                    if let Some(sample) = timing.as_mut() {
                        sample.input_wakes += 1;
                    }
                    let now = Instant::now();
                    pacer.advance(now);
                    #[cfg(all(target_os = "linux", feature = "x11-damage"))]
                    if pacer.input_check.is_some() {
                        changes.arm(now);
                    }
                }
            } else {
                std::thread::sleep(wait);
            }
        }
    }

    Ok(())
}

#[derive(Default)]
struct CaptureTiming {
    capture: Durations,
    conversion: Durations,
    encode: Durations,
    receipt: Durations,
    input_wakes: u32,
    tail_probes: u32,
}

impl CaptureTiming {
    fn report(&mut self, display: usize, period: Duration) {
        let capture = self.capture.take_p95_us();
        let conversion = self.conversion.take_p95_us();
        let encode = self.encode.take_p95_us();
        let wait = self.receipt.take_p95_us();
        if capture.is_some() || encode.is_some() || wait.is_some() {
            let wakes = std::mem::take(&mut self.input_wakes);
            let tails = std::mem::take(&mut self.tail_probes);
            log::info!("video capture display={display} period_us={} p95_us capture={capture:?} conversion={conversion:?} encode={encode:?} wait={wait:?} input_wakes={wakes} tail_probes={tails}", period.as_micros());
        }
    }
}

struct Raii {
    name: String,
    source: Arc<VideoFrameController>,
}

impl Raii {
    fn new(name: String, source: Arc<VideoFrameController>) -> Self {
        log::info!("new video service: {}", name);
        static NEXT_STREAM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let token = NEXT_STREAM.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        source
            .stream
            .store(token, std::sync::atomic::Ordering::Relaxed);
        source.pending.lock().unwrap().paused.clear();
        source.qos.lock().unwrap().new_display(name.clone());
        Raii { name, source }
    }
}

impl Drop for Raii {
    fn drop(&mut self) {
        log::info!("stop video service: {}", self.name);
        #[cfg(feature = "vram")]
        VRamEncoder::set_not_use(self.name.clone(), false);
        #[cfg(feature = "vram")]
        Encoder::update(scrap::codec::EncodingUpdate::Check);
        self.source.qos.lock().unwrap().remove_display(&self.name);
    }
}

fn setup_encoder(
    c: &CapturerInfo,
    name: String,
    quality: f32,
    record: bool,
    last_portable_service_running: bool,
    source: VideoSource,
) -> ResultType<(Encoder, EncoderCfg, CodecFormat, CodecFormat, bool)> {
    let keyframe_interval = record.then_some(240);
    let mut encoder_cfg = get_encoder_config(
        c,
        name,
        quality,
        keyframe_interval,
        last_portable_service_running,
        source,
    );
    Encoder::set_fallback(&encoder_cfg);
    let (mut preference, mut use_i444) = Encoder::negotiated_encoding(&encoder_cfg);
    let mut codec_format = preference;
    let mut encoder = match Encoder::new(encoder_cfg.clone(), use_i444) {
        Ok(encoder) => encoder,
        Err(err) if codec_format != CodecFormat::VP9 => {
            log::warn!("Failed to create {codec_format:?} encoder: {err:?}, fallback to VP9");
            // Keep a software fallback local to this source. Re-running the
            // election here could immediately select the failed encoder again.
            encoder_cfg = EncoderCfg::VPX(VpxEncoderConfig {
                width: c.width as _,
                height: c.height as _,
                quality,
                codec: VpxVideoCodecId::VP9,
                keyframe_interval,
            });
            codec_format = CodecFormat::VP9;
            // Hardware failure may also have reset the global choice to VP9.
            (preference, use_i444) = Encoder::negotiated_encoding(&encoder_cfg);
            Encoder::new(encoder_cfg.clone(), use_i444)?
        }
        Err(err) => return Err(err),
    };
    if source.is_monitor() {
        if let Err(err) = encoder.tune_for_screen() {
            log::warn!("Screen tuning unavailable, continuing with current settings: {err}");
        }
    }
    Ok((encoder, encoder_cfg, codec_format, preference, use_i444))
}

fn get_encoder_config(
    c: &CapturerInfo,
    _name: String,
    quality: f32,
    keyframe_interval: Option<usize>,
    _portable_service: bool,
    _source: VideoSource,
) -> EncoderCfg {
    #[cfg(all(windows, feature = "vram"))]
    if _portable_service || c.is_gdi() || _source == VideoSource::Camera {
        log::info!("gdi:{}, portable:{}", c.is_gdi(), _portable_service);
        VRamEncoder::set_not_use(_name, true);
    }
    #[cfg(feature = "vram")]
    Encoder::update(scrap::codec::EncodingUpdate::Check);
    let negotiated_codec = Encoder::negotiated_codec();
    match negotiated_codec {
        CodecFormat::H264 | CodecFormat::H265 => {
            #[cfg(feature = "vram")]
            if let Some(feature) = VRamEncoder::try_get(&c.device(), negotiated_codec) {
                return EncoderCfg::VRAM(VRamEncoderConfig {
                    device: c.device(),
                    width: c.width,
                    height: c.height,
                    quality,
                    feature,
                    keyframe_interval,
                });
            }
            #[cfg(feature = "hwcodec")]
            if let Some(hw) = HwRamEncoder::try_get(negotiated_codec) {
                return EncoderCfg::HWRAM(HwRamEncoderConfig {
                    name: hw.name,
                    mc_name: hw.mc_name,
                    width: c.width,
                    height: c.height,
                    quality,
                    keyframe_interval,
                });
            }
            EncoderCfg::VPX(VpxEncoderConfig {
                width: c.width as _,
                height: c.height as _,
                quality,
                codec: VpxVideoCodecId::VP9,
                keyframe_interval,
            })
        }
        format @ (CodecFormat::VP8 | CodecFormat::VP9) => EncoderCfg::VPX(VpxEncoderConfig {
            width: c.width as _,
            height: c.height as _,
            quality,
            codec: if format == CodecFormat::VP8 {
                VpxVideoCodecId::VP8
            } else {
                VpxVideoCodecId::VP9
            },
            keyframe_interval,
        }),
        CodecFormat::AV1 => EncoderCfg::AOM(AomEncoderConfig {
            width: c.width as _,
            height: c.height as _,
            quality,
            keyframe_interval,
        }),
        _ => EncoderCfg::VPX(VpxEncoderConfig {
            width: c.width as _,
            height: c.height as _,
            quality,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval,
        }),
    }
}

fn get_recorder(
    record_incoming: bool,
    display_idx: usize,
    camera: bool,
) -> Arc<Mutex<Option<Recorder>>> {
    #[cfg(windows)]
    let root = crate::platform::is_root();
    #[cfg(not(windows))]
    let root = false;
    let recorder = if record_incoming {
        use crate::hbbs_http::record_upload;

        let tx = if record_upload::is_enable() {
            let (tx, rx) = std::sync::mpsc::channel();
            record_upload::run(rx);
            Some(tx)
        } else {
            None
        };
        Recorder::new(RecorderContext {
            server: true,
            id: Config::get_id(),
            dir: crate::ui_interface::video_save_directory(root),
            display_idx,
            camera,
            tx,
        })
        .map_or(Default::default(), |r| Arc::new(Mutex::new(Some(r))))
    } else {
        Default::default()
    };

    recorder
}

#[cfg(target_os = "android")]
fn check_change_scale(hardware: bool) -> bool {
    use base::config::keys::OPTION_ENABLE_ANDROID_SOFTWARE_ENCODING_HALF_SCALE as SCALE_SOFT;

    // isStart flag is set at the end of startCapture() in Android, wait it to be set.
    let n = 60; // 3s
    for i in 0..n {
        if scrap::is_start() == Some(true) {
            log::info!("start flag is set");
            break;
        }
        log::info!("wait for start, {i}");
        std::thread::sleep(Duration::from_millis(50));
        if i == n - 1 {
            log::error!("wait for start timeout");
        }
    }
    let screen_size = scrap::screen_size();
    let scale_soft = hbb_common::config::option2bool(SCALE_SOFT, &Config::get_option(SCALE_SOFT));
    let half_scale = !hardware && scale_soft;
    log::info!("hardware: {hardware}, scale_soft: {scale_soft}, screen_size: {screen_size:?}",);
    scrap::android::call_main_service_set_by_name(
        "half_scale",
        Some(half_scale.to_string().as_str()),
        None,
    )
    .ok();
    let old_scale = screen_size.2;
    let new_scale = scrap::screen_size().2;
    log::info!("old_scale: {old_scale}, new_scale: {new_scale}");
    if old_scale != new_scale {
        log::info!("switch due to scale changed, {old_scale} -> {new_scale}");
    }
    old_scale != new_scale
}

fn check_privacy_mode_changed(sp: &GenericService, display_idx: usize, ci: &CapturerInfo) -> bool {
    let privacy_mode_id_2 = get_privacy_mode_conn_id().unwrap_or(INVALID_PRIVACY_MODE_CONN_ID);
    if ci.privacy_mode_id != privacy_mode_id_2 {
        if privacy_mode_id_2 != INVALID_PRIVACY_MODE_CONN_ID {
            let msg_out = crate::common::make_privacy_mode_msg(
                back_notification::PrivacyModeState::PrvOnByOther,
                "".to_owned(),
            );
            sp.send_to_others(msg_out, privacy_mode_id_2);
        }
        log::info!("switch due to privacy mode changed");
        try_broadcast_display_changed(&sp, display_idx, ci, true).ok();
        return true;
    }
    false
}

#[inline]
fn refresh_allowed(unfed: bool, warmed_up: bool, latency_free: bool) -> bool {
    // Only VideoToolbox has been seen to need this; other platforms keep refreshing as before.
    !cfg!(target_os = "macos") || unfed || warmed_up || latency_free
}

#[inline]
fn send_and_record(
    sp: &GenericService,
    msg: Message,
    recorder: &Mutex<Option<Recorder>>,
    width: usize,
    height: usize,
) -> bool {
    let active = recorder.lock().unwrap().take();
    let Some(mut active) = active else {
        return sp.send_video_frame(msg);
    };
    // Both normal and static frames are serialized on this capture thread.
    // Allow the socket to drain while recording without copying the payload.
    let msg = Arc::new(msg);
    let sent = sp.send_video_frame(msg.clone());
    match active.write_message(&msg, width, height) {
        Ok(()) => *recorder.lock().unwrap() = Some(active),
        Err(error) => log::error!("Incoming recording stopped: {error}"),
    }
    sent
}

#[inline]
fn handle_one_frame(
    display: usize,
    sp: &GenericService,
    frame: EncodeInput,
    ms: i64,
    encoder: &mut Encoder,
    recorder: &Mutex<Option<Recorder>>,
    timing: Option<&mut CaptureTiming>,
    encode_fail_counter: &mut usize,
    first_frame: &mut bool,
    encoder_warmed_up: &mut bool,
    width: usize,
    height: usize,
) -> ResultType<static_refresh::FrameEncodeResult> {
    let mut sent = false;
    let mut vpx_no_output = false;
    let first = std::mem::take(first_frame);
    if first {
        sp.begin_video_stream();
    }
    let before_encode = timing.as_ref().map(|_| Instant::now());
    let encoded = encoder.encode_to_message(frame, ms);
    if let (Some(sample), Some(start)) = (timing, before_encode) {
        sample.encode.push(start.elapsed());
    }
    match encoded {
        Ok(mut vf) => {
            *encode_fail_counter = 0;
            *encoder_warmed_up = true;
            vf.display = display as _;
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            sent = send_and_record(sp, msg, recorder, width, height);
        }
        // CBR can skip a frame when its buffer is low. Keep the latest
        // desktop eligible for a bounded refresh without logging a codec failure.
        Err(e) if e.is::<scrap::VpxNoOutput>() => vpx_no_output = true,
        Err(e) => {
            *encode_fail_counter += 1;
            // Encoding errors are not frequent except on Android
            if !cfg!(target_os = "android") {
                log::error!("encode fail: {e:?}, times: {}", *encode_fail_counter,);
            }
            let max_fail_times = if cfg!(target_os = "android") && encoder.is_hardware() {
                9
            } else {
                3
            };
            let repeat = !encoder.latency_free();
            // repeat encoders can reach max_fail_times on the first frame
            if (first && !repeat) || *encode_fail_counter >= max_fail_times {
                *encode_fail_counter = 0;
                if encoder.is_hardware() {
                    encoder.disable();
                    log::error!("switch due to encoding fails, first frame: {first}, error: {e:?}");
                    bail!("SWITCH");
                }
            }
            match e.to_string().as_str() {
                scrap::codec::ENCODE_NEED_SWITCH => {
                    encoder.disable();
                    log::error!("switch due to encoder need switch");
                    bail!("SWITCH");
                }
                _ => {}
            }
        }
    }
    Ok(static_refresh::FrameEncodeResult {
        sent,
        vpx_no_output,
    })
}

#[inline]
pub fn refresh() {
    #[cfg(target_os = "android")]
    Display::refresh_size();
}

#[cfg(windows)]
fn start_uac_elevation_check() {
    static START: Once = Once::new();
    START.call_once(|| {
        if !crate::platform::is_installed() && !crate::platform::is_root() {
            std::thread::spawn(|| loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Ok(uac) = is_process_consent_running() {
                    *IS_UAC_RUNNING.lock().unwrap() = uac;
                }
                if !crate::platform::is_elevated(None).unwrap_or(false) {
                    if let Ok(elevated) = crate::platform::is_foreground_window_elevated() {
                        *IS_FOREGROUND_WINDOW_ELEVATED.lock().unwrap() = elevated;
                    }
                }
            });
        }
    });
}

#[inline]
fn try_broadcast_display_changed(
    sp: &GenericService,
    display_idx: usize,
    cap: &CapturerInfo,
    refresh: bool,
) -> ResultType<bool> {
    if refresh {
        // Get display information immediately.
        crate::display_service::check_displays_changed().ok();
    }
    if let Some(display) = check_display_changed(
        cap.ndisplay,
        cap.current,
        (cap.origin.0, cap.origin.1, cap.width, cap.height),
    ) {
        log::info!("Display {} changed", display);
        if let Some(msg_out) =
            make_display_changed_msg(display_idx, Some(display), VideoSource::Monitor)
        {
            let msg_out = Arc::new(msg_out);
            sp.send_shared(msg_out.clone());
            // switch display may occur before the first video frame, add snapshot to send to new subscribers
            sp.send_snapshot(|| msg_out);
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn make_display_changed_msg(
    display_idx: usize,
    opt_display: Option<DisplayInfo>,
    source: VideoSource,
) -> Option<Message> {
    let display = match opt_display {
        Some(d) => d,
        None => match source {
            VideoSource::Monitor => display_service::get_display_info(display_idx)?,
            VideoSource::Camera => camera::Cameras::get_sync_cameras()
                .get(display_idx)?
                .clone(),
        },
    };
    let mut misc = Misc::new();
    misc.set_switch_display(SwitchDisplay {
        display: display_idx as _,
        x: display.x,
        y: display.y,
        width: display.width,
        height: display.height,
        cursor_embedded: match source {
            VideoSource::Monitor => display_service::capture_cursor_embedded(),
            VideoSource::Camera => false,
        },
        #[cfg(not(target_os = "android"))]
        resolutions: Some(SupportedResolutions {
            resolutions: match source {
                VideoSource::Monitor => {
                    if display.name.is_empty() {
                        vec![]
                    } else {
                        crate::platform::resolutions(&display.name)
                    }
                }
                VideoSource::Camera => camera::Cameras::get_camera_resolution(display_idx)
                    .ok()
                    .into_iter()
                    .collect(),
            },
            ..SupportedResolutions::default()
        })
        .into(),
        original_resolution: display.original_resolution,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_misc(misc);
    Some(msg_out)
}

fn check_qos(
    encoder: &mut Encoder,
    ratio: &mut f32,
    retry_at: &mut Instant,
    client_record: bool,
    send_counter: &mut usize,
    second_instant: &mut Instant,
    frame_controller: &VideoFrameController,
    name: &str,
) -> Option<(Duration, bool, bool, Option<(i32, f32)>)> {
    // Release the source lock before calling the encoder driver.
    let (spf, shared, target, allow_wake, defer_detail, choice) = {
        let mut qos = frame_controller.qos.lock().unwrap();
        if client_record != qos.record() {
            log::info!("switch due to record changed");
            return None;
        }
        if second_instant.elapsed() >= Duration::from_secs(1) {
            *second_instant = Instant::now();
            qos.update_display_data(name, std::mem::take(send_counter));
        }
        (
            qos.spf(),
            qos.shared_capture_period(),
            qos.ratio(),
            qos.allow_input_wake(),
            qos.defer_detail(),
            qos.single_viewer_quality(),
        )
    };
    if *ratio != target && Instant::now() >= *retry_at {
        if !encoder.support_changing_quality() {
            // Fixed-rate encoders (VAAPI) need the new preset at creation, including custom.
            return None;
        }
        match encoder.set_quality(target) {
            Ok(()) => {
                *ratio = target;
                let bitrate = encoder.bitrate();
                frame_controller
                    .qos
                    .lock()
                    .unwrap()
                    .store_bitrate(name, bitrate);
            }
            Err(error) => {
                *retry_at = Instant::now() + Duration::from_secs(1);
                hbb_common::throttled_log!(
                    Duration::from_secs(30),
                    warn,
                    "Cannot apply quality to {name}: {error:?}"
                );
            }
        }
    }
    let period = shared
        .filter(|_| frame_controller.can_pace_shared())
        .unwrap_or(spf);
    Some((period, allow_wake, defer_detail, choice))
}

fn get_rgba_from_pixelbuf(pixbuf: &impl TraitPixelBuffer) -> ResultType<Vec<u8>> {
    let mut rgba = vec![];
    scrap::convert(pixbuf, scrap::Pixfmt::RGBA, &mut rgba)?;
    Ok(rgba)
}

fn handle_screenshot(screenshot: Screenshot, msg: String, w: usize, h: usize, data: Vec<u8>) {
    let mut response = ScreenshotResponse::new();
    response.sid = screenshot.sid;
    if msg.is_empty() {
        if data.is_empty() {
            response.msg = "Failed to take screenshot, please try again later.".to_owned();
        } else {
            fn encode_png(width: usize, height: usize, rgba: Vec<u8>) -> ResultType<Vec<u8>> {
                let mut png = Vec::new();
                let mut encoder =
                    repng::Options::smallest(width as _, height as _).build(&mut png)?;
                encoder.write(&rgba)?;
                encoder.finish()?;
                Ok(png)
            }
            match encode_png(w as _, h as _, data) {
                Ok(png) => {
                    response.data = png.into();
                }
                Err(e) => {
                    response.msg = format!("Error encoding png: {}", e);
                }
            }
        }
    } else {
        response.msg = msg;
    }
    let mut msg_out = Message::new();
    msg_out.set_screenshot_response(response);
    if let Err(e) = screenshot
        .tx
        .send((hbb_common::tokio::time::Instant::now(), Arc::new(msg_out)))
    {
        log::error!("Failed to send screenshot, {}", e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_uses_packed_rgba_rows_even_for_padded_rgb565() {
        use scrap::Pixfmt::{self, BGRA, RGB565LE, RGBA};
        struct Rows(Pixfmt, usize, usize, Vec<u8>);
        impl TraitPixelBuffer for Rows {
            fn data(&self) -> &[u8] {
                &self.3
            }
            fn width(&self) -> usize {
                self.1
            }
            fn height(&self) -> usize {
                2
            }
            fn stride(&self) -> Vec<usize> {
                vec![self.2]
            }
            fn pixfmt(&self) -> Pixfmt {
                self.0
            }
        }
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        let pad = [1, 2, 3, 4];
        for (fmt, first, last) in [(BGRA, blue, red), (RGBA, red, blue)] {
            let frame = Rows(fmt, 1, 8, [first, pad, last, pad].concat());
            assert_eq!(
                get_rgba_from_pixelbuf(&frame).unwrap(),
                [red, blue].concat()
            );
        }
        for w in [1, 2, 3, 640, 641] {
            let stride = (w * 2 + 3) & !3;
            let mut frame = Rows(RGB565LE, w, stride, vec![0; 2 * stride]);
            frame.3[1] = 0xf8;
            frame.3[stride + (w - 1) * 2] = 0x1f;
            let out = get_rgba_from_pixelbuf(&frame).unwrap();
            assert_eq!(out.len(), 8 * w);
            assert_eq!(&out[..4], &red);
            assert_eq!(&out[out.len() - 4..], &blue);
            frame.3.pop();
            assert!(get_rgba_from_pixelbuf(&frame).is_err());
        }
        assert!(get_rgba_from_pixelbuf(&Rows(RGBA, 2, 0, vec![])).is_err());
        assert!(get_rgba_from_pixelbuf(&Rows(Pixfmt::NV12, 1, 4, vec![0; 8])).is_err());
    }

    #[test]
    fn screenshot_reservation_tracks_the_subscribed_connection() {
        use crate::server::service::Service;
        let service = GenericService::new("capture".to_owned(), true);
        let source = service.frame_controller();
        let (a, mut rx) = hbb_common::tokio::sync::mpsc::unbounded_channel();
        let (b, _other) = hbb_common::tokio::sync::mpsc::unbounded_channel();
        assert!(!service.request_screenshot(5, "a", &a));
        service.on_subscribe(ConnInner::new(5, Some(a.clone()), None));
        service.on_subscribe(ConnInner::new(6, Some(b.clone()), None));
        assert!(service.request_screenshot(5, "a", &a));
        source
            .screenshot
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .restore_vram = true;
        assert!(!service.request_screenshot(6, "b", &b));
        service.on_unsubscribe(5);
        let (_, reply) = rx.try_recv().unwrap();
        assert_eq!(reply.screenshot_response().sid, "a");
        assert!(!reply.screenshot_response().msg.is_empty());
        assert!(service.request_screenshot(6, "b", &b));
        service.on_unsubscribe(6);
        assert!(source.screenshot.lock().unwrap().is_none());
    }

    #[test]
    fn polling_capture_preserves_the_regular_tick_on_an_early_empty_grab() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        for (input, earlier, later) in [(3, 19, 32), (25, 32, 41)] {
            let mut p = CapturePacer::default();
            p.remaining(t, ms(32), t + ms(1));
            p.advance(t + ms(input));
            let end = t + ms(input + 1);
            assert_eq!(
                end + p.after_capture(t + ms(input), ms(32), end, true),
                t + ms(earlier)
            );
            let start = t + ms(earlier);
            let end = start + ms(1);
            assert_eq!(
                end + p.after_capture(start, ms(32), end, true),
                t + ms(later)
            );
            assert!(p.input_check.is_none());
            let start = t + ms(later);
            assert_eq!(
                start + p.after_capture(start, ms(32), start, true),
                t + ms(64)
            );
        }
    }

    #[test]
    fn input_probe_stops_on_delivery_rate_change_or_slow_capture() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        for (empty, period, work, expected) in [
            (false, 32, 1, 31),
            (true, 20, 2, 18),
            (true, 32, 15, 17),
            (true, 32, 41, 0),
        ] {
            let mut p = CapturePacer::default();
            p.remaining(t, ms(32), t);
            let start = t + ms(4);
            p.advance(start);
            assert_eq!(
                p.after_capture(start, ms(period), start + ms(work), empty),
                ms(expected)
            );
            assert!(p.input_check.is_none());
        }
        // A tick just before a compositor update is merged into the later check.
        let mut p = CapturePacer::default();
        p.remaining(t, ms(16), t);
        p.advance(t + ms(6));
        let start = t + ms(6);
        assert_eq!(p.after_capture(start, ms(16), start, true), ms(12));
        let start = t + ms(18);
        assert_eq!(
            start + p.after_capture(start, ms(16), start, true),
            t + ms(32)
        );

        // Do not add a closely spaced second probe or overdrive a high-refresh source.
        for (period, input) in [(32, 15), (8, 1), (66, 1)] {
            let mut p = CapturePacer::default();
            p.remaining(t, ms(period), t);
            let start = t + ms(input);
            p.advance(start);
            assert_eq!(
                p.after_capture(start, ms(period), start, true),
                ms(period - input)
            );
            assert!(p.input_check.is_none());
        }
    }

    #[test]
    fn capture_pacing_absorbs_wake_jitter_without_costing_a_frame_each_second() {
        let t = Instant::now();
        let period = Duration::from_secs_f32(1.0 / 60.0);
        let wake = Duration::from_micros(650);
        let work = Duration::from_millis(7);
        let mut pacer = CapturePacer::default();
        let mut start = t;
        for _ in 0..600 {
            let end = start + work;
            start = end + pacer.remaining(start, period, end) + wake;
        }
        assert_eq!(start, t + period * 600 + wake);
    }

    #[test]
    fn capture_pacing_resets_on_pause_slow_frame_and_rate_change() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut p = CapturePacer::default();
        assert_eq!(p.remaining(t, ms(20), t + ms(6)), ms(14));
        assert_eq!(p.remaining(t + ms(21), ms(20), t + ms(25)), ms(15));
        assert_eq!(p.remaining(t + ms(42), ms(40), t + ms(45)), ms(37));
        assert_eq!(p.remaining(t + ms(220), ms(40), t + ms(226)), ms(34));
        assert_eq!(
            p.remaining(t + ms(260), ms(40), t + ms(350)),
            Duration::ZERO
        );
        assert_eq!(p.remaining(t + ms(351), ms(40), t + ms(355)), ms(36));
        assert_eq!(p.remaining(t + ms(400), ms(40), t + ms(406)), ms(34));
    }

    #[test]
    fn vpx_screen_tuning_preserves_the_first_keyframe_and_rate_control() {
        use base::message_proto::video_frame::Union;
        use scrap::codec::{BR_BALANCED, BR_BEST};

        for (codec, i444) in [
            (VpxVideoCodecId::VP8, false),
            (VpxVideoCodecId::VP9, false),
            (VpxVideoCodecId::VP9, true),
        ] {
            let cfg = EncoderCfg::VPX(VpxEncoderConfig {
                width: 320,
                height: 192,
                quality: BR_BALANCED,
                codec,
                keyframe_interval: None,
            });
            let mut enc = Encoder::new(cfg, i444).unwrap();
            let initial = enc.bitrate();
            enc.tune_for_screen().unwrap();
            assert_eq!(enc.bitrate(), initial);
            let fmt = enc.yuvfmt();
            let mut yuv = vec![128; fmt.v + fmt.stride[2] * 192];
            for pts in [0, 33, 66, 166, 1200] {
                if pts == 66 {
                    enc.set_quality(BR_BEST).unwrap();
                }
                yuv[64..192].fill(if pts % 2 == 0 { 32 } else { 228 });
                let frame = enc.encode_to_message(EncodeInput::YUV(&yuv), pts).unwrap();
                let packets = match (codec, frame.union) {
                    (VpxVideoCodecId::VP8, Some(Union::Vp8s(data)))
                    | (VpxVideoCodecId::VP9, Some(Union::Vp9s(data))) => data.frames,
                    _ => panic!("unexpected screen codec"),
                };
                assert_eq!(packets.len(), 1);
                assert_eq!(packets[0].pts, pts);
                assert!(!packets[0].data.is_empty());
                if pts == 0 {
                    assert!(packets[0].key);
                }
            }
            assert!(enc.bitrate() >= initial);
        }
    }

    #[test]
    fn sustained_input_can_still_advance_capture_without_renewing_the_cooldown() {
        let mut wake = InputWake::default();
        let start = Instant::now();
        for offset in (0..=500).step_by(10) {
            let now = start + Duration::from_millis(offset);
            assert_eq!(wake.signal(now), offset % 100 == 0);
            assert_eq!(wake.take(now, Duration::from_millis(16)), offset % 100 == 0);
        }
        assert_eq!(wake.last_input, Some(start + Duration::from_millis(500)));
    }

    #[test]
    fn an_empty_tick_between_drag_frames_can_use_the_next_input() {
        let start = Instant::now();
        let period = Duration::from_millis(33);
        let mut wake = InputWake::default();
        assert!(wake.signal(start));
        assert!(wake.take(start, period));
        wake.rearm_after_empty(start + period / 2, period);
        assert!(!wake.signal(start + period / 2));
        wake.rearm_after_empty(start + period, period);
        assert!(!wake.take(start + period, period));
        let drag = start + period + Duration::from_millis(3);
        assert!(wake.signal(drag));
        assert!(wake.take(drag, period));
        let during_capture = drag + period + Duration::from_millis(1);
        assert!(!wake.signal(during_capture));
        wake.rearm_after_empty(drag + period, period);
        assert!(wake.take(during_capture, period));
        assert!(!wake.take(during_capture, period));
    }

    #[test]
    fn empty_capture_preserves_an_input_queued_while_waiting_for_a_frame_receipt() {
        let start = Instant::now();
        let period = Duration::from_millis(33);
        let mut wake = InputWake::default();
        assert!(wake.signal(start));
        assert!(wake.take(start, period));

        let release = start + Duration::from_millis(125);
        let capture = release + Duration::from_millis(5);
        assert!(wake.signal(release));
        wake.rearm_after_empty(capture, period);
        assert!(wake.take(capture, period));
        assert!(!wake.take(capture, period));
    }

    #[test]
    fn input_advances_one_capture_and_never_acknowledges_a_frame() {
        let now = Instant::now();
        let mut wake = InputWake::default();
        let period = Duration::from_millis(33);
        assert!(wake.signal(now));
        for i in 1..16 {
            assert!(!wake.signal(now + Duration::from_millis(i)));
        }
        assert!(wake.take(now + Duration::from_millis(16), period));
        assert!(!wake.take(now + Duration::from_millis(16), period));
        assert!(wake.signal(now + Duration::from_millis(150)));
        assert!(!wake.take(now + Duration::from_millis(200), period));
        // An expired hint did not wake capture. Coalesce newer input while
        // waiting for a receipt and use the newest timestamp on release.
        assert!(wake.signal(now + Duration::from_millis(201)));
        assert!(!wake.signal(now + Duration::from_millis(240)));
        assert!(wake.take(now + Duration::from_millis(245), period));
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let controller = VideoFrameController::default();
            controller.begin([7].into_iter());
            controller.signal_input();
            assert!(!controller.wait(Duration::ZERO));
            controller.acknowledge(7, None);
            assert!(controller.wait_for_input(period, Duration::from_secs(1), None));
            assert!(controller.pending.lock().unwrap().input.pending.is_none());
        }
    }

    #[test]
    fn paused_viewers_rejoin_only_on_an_actual_keyframe() {
        use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
        let source = Arc::new(VideoFrameController::default());
        let frame = |key| {
            let mut vf = VideoFrame::new();
            vf.set_vp9s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame {
                    key,
                    ..Default::default()
                }]
                .into(),
                ..Default::default()
            });
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            msg
        };
        let now = Instant::now();
        let late = now + receipts::ACK_TIMEOUT;
        for lost in [false, true] {
            let start = source.begin([1, 2].into_iter());
            let mut receipt = Some(source.receipt(start, 2));
            assert!(!source.pause_late(now, late));
            drop(source.receipt(start, 1));
            assert!(!source.pause_late(now, late - Duration::from_millis(1)));
            assert!(source.pause_late(now, late));
            let (next, paused) = source.begin_frame([1, 2].into_iter(), &frame(false));
            assert_eq!(paused, [2]);
            drop(source.receipt(next, 1));
            assert!(source.wait(Duration::ZERO));
            if !lost {
                drop(receipt.take());
            }
            let retry = if lost {
                assert!(!source.reserve_repair(late));
                source
                    .pending
                    .lock()
                    .unwrap()
                    .paused
                    .get_mut(&2)
                    .unwrap()
                    .retry_at = now;
                now + Duration::from_millis(connection::SEND_TIMEOUT_VIDEO)
            } else {
                late
            };
            assert!(source.reserve_repair(retry));
            assert!(!source.reserve_repair(retry + Duration::from_millis(100)));
            let (_, paused) = source.begin_frame([1, 2].into_iter(), &frame(false));
            assert_eq!(paused, [2]);
            let (key, paused) = source.begin_frame([1, 2].into_iter(), &frame(true));
            assert!(paused.is_empty());
            drop(receipt);
            drop(source.receipt(key, 1));
            assert_eq!(source.wait(Duration::ZERO), lost);
            drop(source.receipt(key, 2));
            assert!(source.wait(Duration::ZERO));
            assert!(source.pending.lock().unwrap().paused.is_empty());
        }
    }

    #[test]
    fn only_a_confirmed_partial_write_can_pause_early() {
        let c = Arc::new(VideoFrameController::default());
        let start = Instant::now();
        let check = start + WRITE_CHECK_INTERVAL;
        for (interactive, local) in [(false, true), (true, false), (true, true)] {
            c.set_isolation(interactive);
            let batch = c.begin([1, 2].into_iter());
            let slow = c.receipt(batch, 2);
            let mut write = slow.track_write(1024);
            write.blocked(local.then_some(&slow));
            assert!(!c.pause_late(start, check));
            drop(c.receipt(batch, 1));
            assert!(!c.pause_late(start, check - Duration::from_millis(1)));
            assert_eq!(c.pause_late(start, check), interactive && local);
            write.complete();
            drop(slow);
            assert!(c.wait(Duration::ZERO));
            assert!(!c.reserve_repair(check));
        }
    }

    #[test]
    fn shared_pacing_requires_completed_writes() {
        let source = Arc::new(VideoFrameController::default());
        source.set_isolation(true);
        let now = Instant::now();
        let batch = source.begin([1, 2].into_iter());
        drop(source.receipt(batch, 1));
        assert!(!source.can_pace_shared());
        let slow = source.receipt(batch, 2);
        let mut write = slow.track_write(1024);
        write.blocked(Some(&slow));
        assert!(source.pause_late(now, now + WRITE_CHECK_INTERVAL));
        assert!(!source.can_pace_shared());
        write.complete();
        drop(slow);
        assert!(source.can_pace_shared());
        source.set_isolation(false);
        assert!(!source.can_pace_shared());
    }

    #[test]
    fn late_receipt_without_a_skipped_delta_needs_no_repair() {
        let source = Arc::new(VideoFrameController::default());
        let now = Instant::now();
        for cancelled in [true, false] {
            let n = source.begin([1, 2].into_iter());
            drop(source.receipt(n, 1));
            assert!(source.pause_late(now, now + receipts::ACK_TIMEOUT));
            source.acknowledge(2, (!cancelled).then_some(n.generation));
            assert!(!source.reserve_repair(now + Duration::from_secs(30)));
            assert!(source.pending.lock().unwrap().paused.is_empty());
        }
        source.begin([1].into_iter());
        assert!(!source.pause_late(now, now + FRAME_WAIT_LIMIT));
    }

    #[test]
    fn late_receipts_cannot_release_the_next_frame_or_a_different_source() {
        let monitor = Arc::new(VideoFrameController::default());
        let camera = Arc::new(VideoFrameController::default());
        let old = monitor.receipt(monitor.begin([11].into_iter()), 11);
        let generation = monitor.begin([11, 12].into_iter());
        let other = camera.receipt(camera.begin([11].into_iter()), 11);
        drop(old);
        drop(other);
        drop(monitor.receipt(generation, 12));
        monitor.acknowledge(12, None);
        assert!(camera.wait(Duration::ZERO));
        assert!(!monitor.wait(Duration::ZERO));
        drop(monitor.receipt(generation, 11));
        assert!(monitor.wait(Duration::ZERO));
    }

    #[test]
    fn idle_join_needs_no_damage_or_receipt_from_the_first_viewer() {
        use crate::server::service::Service;
        use hbb_common::tokio::sync::mpsc;

        let service = GenericService::new("idle-join".to_owned(), true);
        let controller = service.frame_controller();
        let (first, mut rx) = mpsc::unbounded_channel();
        let (later, mut pending) = mpsc::unbounded_channel();
        assert!(!service.can_capture_video(true));
        service.on_subscribe(ConnInner::new(701, None, Some(first)));
        assert!(service.can_capture_video(true));
        service.begin_video_stream();
        assert!(service.can_capture_video(false));
        assert!(service.send_video_frame(Message::new()));
        let old_receipt = rx.try_recv().unwrap();
        service.on_subscribe(ConnInner::new(702, None, Some(later)));
        assert!(!controller.wait(Duration::ZERO));
        assert!(!service.can_capture_video(false));
        assert!(service.can_capture_video(true));
        service.begin_video_stream();
        assert!(service.can_capture_video(false));
        assert!(service.send_video_frame(Message::new()));
        drop(old_receipt);
        drop(pending.try_recv().unwrap());
        assert!(!controller.wait(Duration::ZERO));
        drop(rx.try_recv().unwrap());
        assert!(controller.wait(Duration::ZERO));
        service.on_unsubscribe(701);
        service.on_unsubscribe(702);
        assert!(!service.can_capture_video(true));
    }

    #[test]
    fn cancelled_join_and_replacement_do_not_inherit_delta_frames() {
        use crate::server::service::Service;
        use hbb_common::tokio::sync::mpsc;

        let service = GenericService::new("join-race".to_owned(), true);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (a, mut first) = mpsc::unbounded_channel();
        let (b, mut second) = mpsc::unbounded_channel();
        service.on_subscribe(ConnInner::new(703, None, Some(tx)));
        service.begin_video_stream();
        service.on_subscribe(ConnInner::new(704, None, Some(a.clone())));
        service.on_unsubscribe(704);
        assert!(service.can_capture_video(false));
        service.on_subscribe(ConnInner::new(704, None, Some(a)));
        // A frame already being encoded can finish for the original viewer.
        assert!(service.send_video_frame(Message::new()));
        drop(rx.try_recv().unwrap());
        service.on_unsubscribe(703);
        assert!(!service.can_capture_video(false));
        assert!(!service.send_video_frame(Message::new()));
        service.on_subscribe(ConnInner::new(705, None, Some(b)));
        assert!(first.is_empty() && second.is_empty());
        service.begin_video_stream();
        assert!(service.send_video_frame(Message::new()));
        drop(first.try_recv().unwrap());
        drop(second.try_recv().unwrap());
        service.on_unsubscribe(704);
        service.on_unsubscribe(705);
        assert!(!service.can_capture_video(false));
    }

    #[test]
    fn failed_delivery_and_unsubscribe_release_frame_waiters() {
        use crate::server::service::Service;
        use hbb_common::tokio::sync::mpsc;

        let service = GenericService::new("monitor0".to_owned(), false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        service.on_subscribe(ConnInner::new(1, None, Some(tx)));
        let controller = service.frame_controller();
        assert!(service.send_video_frame(Message::new()));
        let held = rx.try_recv().unwrap();
        assert!(!controller.wait(Duration::ZERO));
        service.on_unsubscribe(1);
        assert!(controller.wait(Duration::ZERO));
        drop(held);
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        service.on_subscribe(ConnInner::new(2, None, Some(tx)));
        service.send_video_frame(Message::new());
        assert!(controller.wait(Duration::ZERO));
    }

    #[test]
    fn refresh_waits_for_hw_encoder_warmup() {
        // Deferred on macOS only; everywhere else a refresh is always allowed.
        assert_eq!(
            refresh_allowed(false, false, false),
            !cfg!(target_os = "macos")
        );
        assert!(refresh_allowed(false, true, false));
        assert!(refresh_allowed(false, false, true));
        // Nothing fed yet: no warm-up to lose, and a refresh can restart a stalled capturer.
        assert!(refresh_allowed(true, false, false));
    }
}
