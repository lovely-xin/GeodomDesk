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
use crate::common::SimpleCallOnReturn;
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
    collections::HashSet,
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
}

#[cfg(windows)]
impl DxgiRecoveryState {
    fn new() -> Self {
        Self {
            attempts: 0,
            window_started: None,
            restart_pending: false,
            fallback_pending: false,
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
    static ref SCREENSHOTS: Mutex<HashMap<(VideoSource, usize), Screenshot>> = Default::default();
}

struct Screenshot {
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

#[derive(Default)]
struct PendingFrame {
    generation: u64,
    remaining: HashSet<i32>,
    input: InputWake,
}

// Collapse a burst into one early capture. Keep the edge if dispatch races
// with entry into the pacing wait. Never use an input as a frame receipt.
#[derive(Default)]
struct InputWake {
    last: Option<Instant>,
    pending: Option<Instant>,
}

impl InputWake {
    fn signal(&mut self, now: Instant) -> bool {
        let previous = self.last.replace(now);
        if previous.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(120)) {
            return false;
        }
        self.pending = Some(now);
        true
    }

    fn take(&mut self, now: Instant, period: Duration) -> bool {
        self.pending
            .take()
            .is_some_and(|t| now.saturating_duration_since(t) < period)
    }
}

#[derive(Default)]
pub(super) struct VideoFrameController {
    pub(super) qos: Mutex<VideoQoS>,
    stream: std::sync::atomic::AtomicU32,
    pending: Mutex<PendingFrame>,
    ready: std::sync::Condvar,
}

// Local only. A failed send, closed channel or dropped connection releases its
// share of the frame without looking up the monitor in a global registry.
pub(crate) struct FrameReceipt {
    owner: Arc<VideoFrameController>,
    generation: u64,
    conn_id: i32,
    stream: u32,
    pub(super) enqueued: Instant,
}

impl Drop for FrameReceipt {
    fn drop(&mut self) {
        self.owner.acknowledge(self.conn_id, Some(self.generation));
    }
}

impl VideoFrameController {
    pub(super) fn begin(&self, subscribers: impl Iterator<Item = i32>) -> u64 {
        let mut pending = self.pending.lock().unwrap();
        pending.generation = pending.generation.wrapping_add(1);
        pending.remaining.clear();
        pending.remaining.extend(subscribers);
        pending.generation
    }

    pub(super) fn receipt(self: &Arc<Self>, generation: u64, conn_id: i32) -> FrameReceipt {
        FrameReceipt {
            owner: self.clone(),
            generation,
            conn_id,
            stream: self.stream.load(std::sync::atomic::Ordering::Relaxed),
            enqueued: Instant::now(),
        }
    }

    pub(super) fn acknowledge(&self, id: i32, generation: Option<u64>) {
        let mut pending = self.pending.lock().unwrap();
        if generation.is_some_and(|n| n != pending.generation) {
            return;
        }
        if pending.remaining.remove(&id) && pending.remaining.is_empty() {
            self.ready.notify_one();
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(super) fn signal_input(&self) {
        let mut pending = self.pending.lock().unwrap();
        if pending.remaining.is_empty() && pending.input.signal(Instant::now()) {
            self.ready.notify_one();
        }
    }

    fn wait_for_input(&self, timeout: Duration, period: Duration) -> bool {
        let mut pending = self.pending.lock().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            let wait = deadline.saturating_duration_since(now);
            if wait.is_zero() {
                return false;
            }
            if pending.input.take(now, period) && pending.remaining.is_empty() {
                return true;
            }
            pending = self.ready.wait_timeout(pending, wait).unwrap().0;
        }
    }

    fn wait(&self, timeout: Duration) -> bool {
        let (pending, _) = self
            .ready
            .wait_timeout_while(self.pending.lock().unwrap(), timeout, |p| {
                !p.remaining.is_empty()
            })
            .unwrap();
        pending.remaining.is_empty()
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
    let mut _raii = Raii::new(vs.sp.name(), vs.sp.frame_controller());
    let frame_controller = &_raii.source;
    // Wayland only support one video capturer for now. It is ok to call ensure_inited() here.
    //
    // ensure_inited() is needed because clear() may be called.
    // to-do: wayland ensure_inited should pass current display index.
    // But for now, we do not support multi-screen capture on wayland.
    #[cfg(target_os = "linux")]
    super::wayland::ensure_inited()?;
    #[cfg(target_os = "linux")]
    let _wayland_call_on_ret = {
        // Increment active display count when starting
        let _display_count = super::wayland::increment_active_display_count();

        SimpleCallOnReturn {
            b: true,
            f: Box::new(|| {
                // Decrement active display count and only clear if this was the last display
                let remaining_count = super::wayland::decrement_active_display_count();
                if remaining_count == 0 {
                    super::wayland::clear();
                }
            }),
        }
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
    let (mut encoder, encoder_cfg, codec_format, use_i444, recorder) = match setup_encoder(
        &c,
        sp.name(),
        quality,
        client_record,
        record_incoming,
        last_portable_service_running,
        vs.source,
        display_idx,
    ) {
        Ok(result) => result,
        Err(err) => {
            log::error!("Failed to create encoder: {err:?}, fallback to VP9");
            Encoder::set_fallback(&EncoderCfg::VPX(VpxEncoderConfig {
                width: c.width as _,
                height: c.height as _,
                quality,
                codec: VpxVideoCodecId::VP9,
                keyframe_interval: None,
            }));
            setup_encoder(
                &c,
                sp.name(),
                quality,
                client_record,
                record_incoming,
                last_portable_service_running,
                vs.source,
                display_idx,
            )?
        }
    };
    #[cfg(feature = "vram")]
    c.set_output_texture(encoder.input_texture());
    #[cfg(target_os = "android")]
    if vs.source.is_monitor() {
        if let Err(e) = check_change_scale(encoder.is_hardware()) {
            try_broadcast_display_changed(&sp, display_idx, &c, true).ok();
            bail!(e);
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
    let mut timing = trace_enabled().then(CaptureTiming::default);
    let mut last_report = Instant::now();

    // Joining is a normal stream boundary, not a capture failure. Finish
    // without error backoff and leave the existing connections subscribed.
    while sp.can_capture_video(first_frame) {
        let iteration = Instant::now();
        #[cfg(windows)]
        check_uac_switch(c.privacy_mode_id, c._capturer_privacy_mode_id)?;
        let previous_quality = quality;
        let (requested_period, allow_wake) = check_qos(
            &mut encoder,
            &mut quality,
            &mut quality_retry_at,
            client_record,
            &mut send_counter,
            &mut second_instant,
            frame_controller,
            &_raii.name,
        )?;
        let adaptive = allow_wake && vs.source.is_monitor() && !record_incoming;
        let spf = budget.period(requested_period, adaptive);
        let allow_detail = adaptive
            && spf == requested_period
            && spf <= Duration::from_millis(40)
            && quality >= scrap::codec::BR_BALANCED;
        if !allow_detail {
            static_refresh.cancel_motion();
        }
        if quality > previous_quality {
            static_refresh.on_quality_increase(quality);
        }
        // On macOS, a refresh here would destroy a hardware encoder that has been fed a frame but
        // not yet produced its first packet, restarting the warm-up forever. Defer until it has;
        // one that never does is still switched away from by max_fail_times in handle_one_frame.
        // The pending first keyframe also satisfies refresh. Do not let repeated
        // requests restart the same stalled helper and reset the deadline.
        #[cfg(windows)]
        if first_packet.pending() && sp.is_option_true(OPTION_REFRESH) {
            sp.set_option_bool(OPTION_REFRESH, false);
            try_broadcast_display_changed(&sp, display_idx, &c, true)?;
        }
        if sp.is_option_true(OPTION_REFRESH)
            && refresh_allowed(first_frame, encoder_warmed_up, encoder.latency_free())
        {
            if vs.source.is_monitor() {
                let _ = try_broadcast_display_changed(&sp, display_idx, &c, true);
            }
            log::info!("switch to refresh");
            bail!("SWITCH");
        }
        let (next_codec, next_i444) = Encoder::negotiated_encoding(&encoder_cfg);
        if codec_format != next_codec {
            log::info!("switch due to codec changed, {codec_format:?} -> {next_codec:?}");
            bail!("SWITCH");
        }
        #[cfg(windows)]
        if last_portable_service_running != crate::portable_service::client::running() {
            log::info!("switch due to portable service running changed");
            bail!("SWITCH");
        }
        if next_i444 != use_i444 {
            log::info!("switch due to i444 changed");
            bail!("SWITCH");
        }
        #[cfg(all(windows, feature = "vram"))]
        if c.is_gdi() && encoder.input_texture() {
            log::info!("changed to gdi when using vram");
            VRamEncoder::set_fallback_gdi(sp.name(), true);
            bail!("SWITCH");
        }
        if vs.source.is_monitor() {
            check_privacy_mode_changed(&sp, display_idx, &c)?;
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
            try_broadcast_display_changed(&sp, display_idx, &c, false)?;
        }

        let mut sent = false;
        let mut changed = false;

        let time = now - start;
        let ms = (time.as_secs() * 1000 + time.subsec_millis() as u64) as i64;
        let before_capture = timing.as_ref().map(|_| Instant::now());
        let res = match c.frame(spf) {
            Ok(frame) => {
                if let (Some(sample), Some(start)) = (timing.as_mut(), before_capture) {
                    sample.capture.push(start.elapsed());
                }
                repeat_encode_counter = 0;
                if frame.valid() {
                    changed = true;
                    let screenshot_key = (vs.source, display_idx);
                    let screenshot = SCREENSHOTS.lock().unwrap().remove(&screenshot_key);
                    if let Some(mut screenshot) = screenshot {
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
                            scrap::Frame::Texture(_) => {
                                if restore_vram {
                                    // Already set one time, just ignore to break infinite loop.
                                    // Though it's unreachable, this branch is kept to avoid infinite loop.
                                    (
                                        "Please change codec and try again.".to_owned(),
                                        0,
                                        0,
                                        vec![],
                                    )
                                } else {
                                    #[cfg(all(windows, feature = "vram"))]
                                    VRamEncoder::set_not_use(sp.name(), true);
                                    screenshot.restore_vram = true;
                                    SCREENSHOTS
                                        .lock()
                                        .unwrap()
                                        .insert(screenshot_key, screenshot);
                                    _raii.try_vram = false;
                                    bail!("SWITCH");
                                }
                            }
                        };
                        std::thread::spawn(move || {
                            handle_screenshot(screenshot, msg, w, h, data);
                        });
                        if restore_vram {
                            bail!("SWITCH");
                        }
                    }

                    let before_conversion = (adaptive || timing.is_some()).then(Instant::now);
                    let frame = frame.to(encoder.yuvfmt(), &mut yuv, &mut mid_data)?;
                    if let (Some(sample), Some(start)) = (timing.as_mut(), before_conversion) {
                        sample.conversion.push(start.elapsed());
                    }
                    static_refresh.on_frame(&frame);
                    let starting = first_frame;
                    let result = handle_one_frame(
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
                    )?;
                    let mut spare = false;
                    if adaptive && result.sent {
                        if let Some(started) = before_conversion {
                            let end = Instant::now();
                            let work = end.duration_since(started);
                            budget.observe(end, requested_period, work);
                            spare = allow_detail && work < spf * 4 / 5;
                        }
                    }
                    static_refresh.on_frame_encoded(&result, spare);
                    if starting {
                        static_refresh.on_stream_start(client_record || record_incoming);
                    }
                    sent = result.sent;
                    send_counter += 1;
                }
                #[cfg(windows)]
                {
                    #[cfg(feature = "vram")]
                    if try_gdi == 1 && !c.is_gdi() {
                        VRamEncoder::set_fallback_gdi(sp.name(), false);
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
                if !encoder.latency_free() && yuv.len() > 0 {
                    // yun.len() > 0 means the frame is not texture.
                    if repeat_encode_counter < repeat_encode_max {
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
                if !sent {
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
                if vs.source.is_monitor() {
                    try_broadcast_display_changed(&sp, display_idx, &c, true)?;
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
                    c.set_gdi();
                    log::info!("dxgi error, fall back to gdi: {:?}", err);
                    continue;
                }
                return Err(err.into());
            }
            Ok(()) => {}
        }

        #[cfg(windows)]
        if first_packet.timed_out(now, sent) && sp.can_capture_video(first_frame) {
            check_privacy_mode_changed(&sp, display_idx, &c)?;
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
            let wait_started = Instant::now();
            let deadline = wait_started + Duration::from_secs(3);
            loop {
                if vs.source.is_monitor() {
                    check_privacy_mode_changed(&sp, display_idx, &c)?;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero()
                    || frame_controller.wait(remaining.min(Duration::from_millis(300)))
                    || !sp.can_capture_video(false)
                {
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
        let wait = pacer.after_capture(iteration, spf, end, empty);
        #[cfg(all(target_os = "linux", feature = "x11-damage"))]
        let wait = changes.remaining(empty, end, wait);
        log::trace!("capture loop {:?}, wait {:?}", end - iteration, wait);
        if !wait.is_zero() {
            if can_advance {
                if frame_controller.wait_for_input(wait, spf) {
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
}

impl CaptureTiming {
    fn report(&mut self, display: usize, period: Duration) {
        let capture = self.capture.take_p95_us();
        let conversion = self.conversion.take_p95_us();
        let encode = self.encode.take_p95_us();
        let wait = self.receipt.take_p95_us();
        if capture.is_some() || encode.is_some() || wait.is_some() {
            let wakes = std::mem::take(&mut self.input_wakes);
            log::info!("video capture display={display} period_us={} p95_us capture={capture:?} conversion={conversion:?} encode={encode:?} wait={wait:?} input_wakes={wakes}", period.as_micros());
        }
    }
}

struct Raii {
    name: String,
    source: Arc<VideoFrameController>,
    try_vram: bool,
}

impl Raii {
    fn new(name: String, source: Arc<VideoFrameController>) -> Self {
        log::info!("new video service: {}", name);
        static NEXT_STREAM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let token = NEXT_STREAM.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        source
            .stream
            .store(token, std::sync::atomic::Ordering::Relaxed);
        source.qos.lock().unwrap().new_display(name.clone());
        Raii {
            name,
            source,
            try_vram: true,
        }
    }
}

impl Drop for Raii {
    fn drop(&mut self) {
        log::info!("stop video service: {}", self.name);
        #[cfg(feature = "vram")]
        if self.try_vram {
            VRamEncoder::set_not_use(self.name.clone(), false);
        }
        #[cfg(feature = "vram")]
        Encoder::update(scrap::codec::EncodingUpdate::Check);
        self.source.qos.lock().unwrap().remove_display(&self.name);
    }
}

fn setup_encoder(
    c: &CapturerInfo,
    name: String,
    quality: f32,
    client_record: bool,
    record_incoming: bool,
    last_portable_service_running: bool,
    source: VideoSource,
    display_idx: usize,
) -> ResultType<(
    Encoder,
    EncoderCfg,
    CodecFormat,
    bool,
    Arc<Mutex<Option<Recorder>>>,
)> {
    let encoder_cfg = get_encoder_config(
        &c,
        name.to_string(),
        quality,
        client_record || record_incoming,
        last_portable_service_running,
        source,
    );
    Encoder::set_fallback(&encoder_cfg);
    let (codec_format, use_i444) = Encoder::negotiated_encoding(&encoder_cfg);
    let recorder = get_recorder(record_incoming, display_idx, source == VideoSource::Camera);
    let mut encoder = Encoder::new(encoder_cfg.clone(), use_i444)?;
    if source.is_monitor() {
        if let Err(err) = encoder.tune_for_screen() {
            log::warn!("Screen tuning unavailable, continuing with current settings: {err}");
        }
    }
    Ok((encoder, encoder_cfg, codec_format, use_i444, recorder))
}

fn get_encoder_config(
    c: &CapturerInfo,
    _name: String,
    quality: f32,
    record: bool,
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
    // https://www.wowza.com/community/t/the-correct-keyframe-interval-in-obs-studio/95162
    let keyframe_interval = if record { Some(240) } else { None };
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
fn check_change_scale(hardware: bool) -> ResultType<()> {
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
        // switch is not a must, but it is better to do so.
        bail!("SWITCH");
    }
    Ok(())
}

fn check_privacy_mode_changed(
    sp: &GenericService,
    display_idx: usize,
    ci: &CapturerInfo,
) -> ResultType<()> {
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
        bail!("SWITCH");
    }
    Ok(())
}

#[inline]
fn refresh_allowed(unfed: bool, warmed_up: bool, latency_free: bool) -> bool {
    // Only VideoToolbox has been seen to need this; other platforms keep refreshing as before.
    !cfg!(target_os = "macos") || unfed || warmed_up || latency_free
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
            recorder
                .lock()
                .unwrap()
                .as_mut()
                .map(|r| r.write_message(&msg, width, height));
            sent = sp.send_video_frame(msg);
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
) -> ResultType<()> {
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
            sp.snapshot(move |sps| {
                sps.send_shared(msg_out.clone());
                Ok(())
            })?;
            bail!("SWITCH");
        }
    }
    Ok(())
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
) -> ResultType<(Duration, bool)> {
    // Release the source lock before calling the encoder driver.
    let (spf, target, allow_wake) = {
        let mut qos = frame_controller.qos.lock().unwrap();
        if client_record != qos.record() {
            log::info!("switch due to record changed");
            bail!("SWITCH");
        }
        if second_instant.elapsed() >= Duration::from_secs(1) {
            *second_instant = Instant::now();
            qos.update_display_data(name, std::mem::take(send_counter));
        }
        (qos.spf(), qos.ratio(), qos.allow_input_wake())
    };
    if *ratio != target && Instant::now() >= *retry_at {
        if !encoder.support_changing_quality() {
            // Fixed-rate encoders (VAAPI) need the new preset at creation, including custom.
            bail!("SWITCH");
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
    Ok((spf, allow_wake))
}

pub fn set_take_screenshot(source: VideoSource, display_idx: usize, sid: String, tx: Sender) {
    SCREENSHOTS.lock().unwrap().insert(
        (source, display_idx),
        Screenshot {
            sid,
            tx,
            restore_vram: false,
        },
    );
}

// We need to this function, because the `stride` may be larger than `width * 4`.
fn get_rgba_from_pixelbuf<'a>(pixbuf: &scrap::PixelBuffer<'a>) -> ResultType<Vec<u8>> {
    let w = pixbuf.width();
    let h = pixbuf.height();
    let stride = pixbuf.stride();
    let Some(s) = stride.get(0) else {
        bail!("Invalid pixel buf stride.")
    };

    if *s == w * 4 {
        let mut rgba = vec![];
        scrap::convert(pixbuf, scrap::Pixfmt::RGBA, &mut rgba)?;
        Ok(rgba)
    } else {
        let bgra = pixbuf.data();
        let mut bit_flipped = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let i = s * y + 4 * x;
                bit_flipped.extend_from_slice(&[bgra[i + 2], bgra[i + 1], bgra[i], bgra[i + 3]]);
            }
        }
        Ok(bit_flipped)
    }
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
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let controller = VideoFrameController::default();
            controller.begin([7].into_iter());
            controller.signal_input();
            assert!(!controller.wait(Duration::ZERO));
            controller.acknowledge(7, None);
            controller.signal_input();
            assert!(controller.wait_for_input(period, Duration::from_secs(1)));
            assert!(controller.pending.lock().unwrap().input.pending.is_none());
        }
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
