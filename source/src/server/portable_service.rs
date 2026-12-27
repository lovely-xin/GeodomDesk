use crate::{
    ipc::{self, new_listener, Connection, Data, DataPortableService, IPC_TOKEN_LEN},
    platform::{
        set_path_permission, set_path_permission_for_portable_service_shmem_dir,
        set_path_permission_for_portable_service_shmem_file,
        validate_path_for_portable_service_shmem_dir,
    },
};
use base::message_proto::{KeyEvent, MouseEvent};
use core::slice;
use hbb_common::{
    allow_err,
    anyhow::anyhow,
    bail, libc, log,
    protobuf::Message,
    tokio::{self, sync::mpsc},
    ResultType,
};
#[cfg(feature = "vram")]
use scrap::AdapterDevice;
use scrap::{Capturer, Frame, TraitCapturer, TraitPixelBuffer};
use shared_memory::*;
use std::{
    mem::size_of,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use winapi::{
    shared::minwindef::{FALSE, TRUE},
    um::winuser::{self, CURSORINFO},
};
use windows::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};

use super::video_qos;

const SIZE_COUNTER: usize = size_of::<i32>() * 2;
const FRAME_ALIGN: usize = 64;

const ADDR_IPC_TOKEN: usize = 0;
const ADDR_CURSOR_PARA: usize = ADDR_IPC_TOKEN + IPC_TOKEN_LEN;
const ADDR_CURSOR_COUNTER: usize = ADDR_CURSOR_PARA + size_of::<CURSORINFO>();

const ADDR_CAPTURER_PARA: usize = ADDR_CURSOR_COUNTER + SIZE_COUNTER;
const ADDR_CAPTURE_FRAME_INFO: usize = ADDR_CAPTURER_PARA + size_of::<CapturerPara>();
const ADDR_CAPTURE_WOULDBLOCK: usize = ADDR_CAPTURE_FRAME_INFO + size_of::<FrameInfo>();
const ADDR_CAPTURE_FRAME_COUNTER: usize = ADDR_CAPTURE_WOULDBLOCK + size_of::<i32>();

const ADDR_CAPTURE_FRAME: usize =
    (ADDR_CAPTURE_FRAME_COUNTER + SIZE_COUNTER + FRAME_ALIGN - 1) / FRAME_ALIGN * FRAME_ALIGN;
const MIN_RUNTIME_SHMEM_LEN: usize = ADDR_CAPTURE_FRAME + FRAME_ALIGN;

const IPC_SUFFIX: &str = "_portable_service";
pub const SHMEM_NAME: &str = "_portable_service";
pub const SHMEM_ARG_PREFIX: &str = "--portable-service-shmem-name=";
const SHMEM_PARENT_DIR: &str = "portable_service_shmem";
const SHMEM_NAME_MAX_LEN: usize = 64;
const MAX_NACK: usize = 3;
pub(crate) const PORTABLE_SERVICE_STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_DXGI_FAIL_TIME: usize = 5;

#[inline]
fn is_valid_portable_service_shmem_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= SHMEM_NAME_MAX_LEN
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[inline]
pub fn portable_service_shmem_arg(name: &str) -> String {
    format!("{SHMEM_ARG_PREFIX}{name}")
}

#[inline]
fn is_valid_portable_service_ipc_token(token: &str) -> bool {
    token.len() == IPC_TOKEN_LEN
        && token
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[inline]
fn read_ipc_token_from_shmem(shmem: &SharedMemory) -> Option<String> {
    if shmem.len() < ADDR_IPC_TOKEN + IPC_TOKEN_LEN {
        log::error!(
            "Portable service shared memory too small: len={}, need>={}",
            shmem.len(),
            ADDR_IPC_TOKEN + IPC_TOKEN_LEN
        );
        return None;
    }
    unsafe {
        let ptr = shmem.as_ptr().add(ADDR_IPC_TOKEN);
        let bytes = slice::from_raw_parts(ptr, IPC_TOKEN_LEN);
        let token = std::str::from_utf8(bytes).ok()?;
        is_valid_portable_service_ipc_token(token).then(|| token.to_owned())
    }
}

#[inline]
fn validate_runtime_shmem_layout(shmem: &SharedMemory) -> ResultType<()> {
    if shmem.len() < MIN_RUNTIME_SHMEM_LEN {
        bail!(
            "Portable service shared memory too small for runtime layout: len={}, need>={}",
            shmem.len(),
            MIN_RUNTIME_SHMEM_LEN
        );
    }
    Ok(())
}

#[inline]
fn is_valid_capture_frame_length(shmem_len: usize, frame_len: usize) -> bool {
    let frame_capacity = shmem_len.saturating_sub(ADDR_CAPTURE_FRAME);
    frame_len > 0 && frame_len <= frame_capacity
}

#[inline]
fn shared_memory_flink_path_by_name(name: &str) -> ResultType<PathBuf> {
    Ok(crate::platform::user_accessible_folder()?
        .join(&*hbb_common::config::APP_NAME.read().unwrap())
        .join(SHMEM_PARENT_DIR)
        .join(format!("shared_memory{name}")))
}

#[inline]
fn remove_shared_memory_flink_once(name: &str, log_on_error: bool, log_context: &str) -> bool {
    let flink = match shared_memory_flink_path_by_name(name) {
        Ok(path) => path,
        Err(err) => {
            if log_on_error {
                log::warn!(
                    "{} failed to resolve portable service shared-memory flink path for '{}': {}",
                    log_context,
                    name,
                    err
                );
            }
            return false;
        }
    };
    match std::fs::remove_file(&flink) {
        Ok(()) => {
            log::info!(
                "{} removed portable service shared-memory flink artifact: {:?}",
                log_context,
                flink
            );
            true
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => {
            if log_on_error {
                log::warn!(
                    "{} failed to remove portable service shared-memory flink artifact {:?}: {}",
                    log_context,
                    flink,
                    err
                );
            }
            false
        }
    }
}

#[inline]
fn write_ipc_token_to_shmem(shmem: &SharedMemory, token: &str) -> ResultType<()> {
    if !is_valid_portable_service_ipc_token(token) {
        bail!("Invalid portable service ipc token");
    }
    shmem.write(ADDR_IPC_TOKEN, token.as_bytes());
    Ok(())
}

#[inline]
fn clear_ipc_token_in_shmem(shmem: &SharedMemory) {
    shmem.write(ADDR_IPC_TOKEN, &[0u8; IPC_TOKEN_LEN]);
}

#[inline]
fn portable_service_arg_value_candidate_from_arg<'a>(
    arg: &'a str,
    prefix: &str,
) -> Option<&'a str> {
    let mut value = arg.strip_prefix(prefix)?;
    value = value.trim_start();
    value = value
        .strip_prefix('"')
        .or_else(|| value.strip_prefix('\''))
        .unwrap_or(value);
    value = value.split_whitespace().next().unwrap_or_default();
    value = value.trim_matches(|c| c == '"' || c == '\'');
    Some(value)
}

#[inline]
pub fn portable_service_shmem_name_from_args() -> Option<String> {
    for arg in std::env::args() {
        if let Some(value) = portable_service_arg_value_candidate_from_arg(&arg, SHMEM_ARG_PREFIX) {
            if is_valid_portable_service_shmem_name(value) {
                return Some(value.to_owned());
            }
            log::error!(
                "Invalid portable service shared memory name argument: '{}'",
                value
            );
            return None;
        }
    }
    None
}

#[inline]
pub fn has_portable_service_shmem_arg() -> bool {
    std::env::args().any(|arg| arg.starts_with(SHMEM_ARG_PREFIX))
}

// A single producer publishes each cursor or video update after writing its data.
fn publish_sequence(counter: &AtomicI32) {
    let n = counter.load(Ordering::Relaxed);
    counter.store(if n == i32::MAX { 0 } else { n + 1 }, Ordering::Release);
}

fn system_cursor_info() -> std::io::Result<CURSORINFO> {
    let mut info: CURSORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<CURSORINFO>() as _;
    if unsafe { winuser::GetCursorInfo(&mut info) } == FALSE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info)
}

// Keep the existing shared layout. The helper can replace a stale sample, but
// must not write into a CURSORINFO while the other process is copying it.
#[repr(C)]
struct CursorSlot {
    info: std::cell::UnsafeCell<CURSORINFO>,
    published: AtomicI32,
    consumed: AtomicI32,
}

impl CursorSlot {
    // Both sides only hold the slot for a struct copy. Never wait for the other process.
    const BUSY: i32 = -1;

    fn publish(&self, info: CURSORINFO) {
        let last = self.consumed.swap(Self::BUSY, Ordering::Acquire);
        if last == Self::BUSY {
            return;
        }
        unsafe { self.info.get().write(info) };
        publish_sequence(&self.published);
        self.consumed.store(last, Ordering::Release);
    }

    fn take(&self) -> Option<CURSORINFO> {
        let last = self.consumed.swap(Self::BUSY, Ordering::Acquire);
        if last == Self::BUSY {
            return None;
        }
        let seq = self.published.load(Ordering::Relaxed);
        let info = (seq != last).then(|| unsafe { self.info.get().read() });
        self.consumed.store(seq, Ordering::Release);
        info
    }
}

// Existing shared layout: status followed by the published and consumed counters.
// The producer can reuse a frame only after the reader has finished with its pixels.
#[repr(C)]
struct FrameSlot {
    would_block: AtomicI32,
    published: AtomicI32,
    consumed: AtomicI32,
}

impl FrameSlot {
    // Published sequence numbers are always nonnegative.
    const READING: i32 = -1;

    fn writable(&self) -> bool {
        self.consumed.load(Ordering::Acquire) == self.published.load(Ordering::Relaxed)
    }

    // On restart drop stale, unread frames, but never reclaim an active reader's data.
    fn discard_unread(&self) -> bool {
        let seq = self.published.load(Ordering::Relaxed);
        self.consumed
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |last| {
                (last != Self::READING).then_some(seq)
            })
            .is_ok()
    }

    fn publish(&self) {
        self.would_block.store(TRUE, Ordering::Relaxed);
        publish_sequence(&self.published);
    }

    fn claim(&self) -> std::io::Result<i32> {
        use std::io::ErrorKind;
        let last = self.consumed.load(Ordering::Acquire);
        let seq = self.published.load(Ordering::Acquire);
        if seq == last && self.would_block.load(Ordering::Acquire) != TRUE {
            return Err(ErrorKind::Other.into());
        }
        if seq == last || last == Self::READING {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.consumed
            .compare_exchange(last, Self::READING, Ordering::AcqRel, Ordering::Relaxed)
            .map_err(|_| ErrorKind::WouldBlock)?;
        Ok(seq)
    }
}

pub struct SharedMemory {
    inner: Shmem,
}

unsafe impl Send for SharedMemory {}
unsafe impl Sync for SharedMemory {}

impl Deref for SharedMemory {
    type Target = Shmem;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl SharedMemory {
    pub fn create(name: &str, size: usize) -> ResultType<Self> {
        let flink = Self::flink(name)?;
        let shmem = match ShmemConf::new()
            .size(size)
            .flink(&flink)
            .force_create_flink()
            .create()
        {
            Ok(m) => m,
            Err(ShmemError::LinkExists) => {
                bail!(
                    "Unable to force create shmem flink {}, which should not happen.",
                    flink
                )
            }
            Err(e) => {
                bail!("Unable to create shmem flink {} : {}", flink, e);
            }
        };
        log::info!("Create shared memory, size: {}, flink: {}", size, flink);
        if let Err(err) = set_path_permission_for_portable_service_shmem_file(Path::new(&flink)) {
            // Release shmem handle first so best-effort flink cleanup has a chance to succeed.
            drop(shmem);
            match std::fs::remove_file(&flink) {
                Ok(()) => {
                    log::info!(
                        "Create cleanup removed portable service shared-memory flink artifact: {}",
                        flink
                    );
                }
                Err(remove_err) if remove_err.kind() == std::io::ErrorKind::NotFound => {}
                Err(remove_err) => {
                    log::warn!(
                        "Create cleanup failed to remove portable service shared-memory flink artifact {}: {}",
                        flink,
                        remove_err
                    );
                }
            }
            return Err(err);
        }
        Ok(SharedMemory { inner: shmem })
    }

    pub fn open_existing(name: &str) -> ResultType<Self> {
        let flink = Self::flink(name)?;
        let shmem = match ShmemConf::new().flink(&flink).allow_raw(true).open() {
            Ok(m) => m,
            Err(e) => {
                bail!("Unable to open existing shmem flink {} : {}", flink, e);
            }
        };
        log::info!("open existing shared memory, flink: {:?}", flink);
        Ok(SharedMemory { inner: shmem })
    }

    fn cursor_slot(&self) -> &CursorSlot {
        const _: () = assert!(ADDR_CURSOR_PARA % std::mem::align_of::<CursorSlot>() == 0);
        const _: () = assert!(ADDR_CURSOR_COUNTER % std::mem::align_of::<AtomicI32>() == 0);
        const _: () = assert!(size_of::<CursorSlot>() == size_of::<CURSORINFO>() + SIZE_COUNTER);
        assert!(self.len() >= MIN_RUNTIME_SHMEM_LEN);
        unsafe { &*self.as_ptr().add(ADDR_CURSOR_PARA).cast::<CursorSlot>() }
    }

    fn frame_slot(&self) -> &FrameSlot {
        const _: () = assert!(ADDR_CAPTURE_WOULDBLOCK % std::mem::align_of::<FrameSlot>() == 0);
        const _: () = assert!(size_of::<FrameSlot>() == size_of::<i32>() + SIZE_COUNTER);
        assert!(self.len() >= MIN_RUNTIME_SHMEM_LEN);
        unsafe {
            &*self
                .as_ptr()
                .add(ADDR_CAPTURE_WOULDBLOCK)
                .cast::<FrameSlot>()
        }
    }

    fn capture_parameters(&self) -> &CapturerPara {
        // Both processes validate this mapping before the capture thread starts.
        const _: () = assert!(ADDR_CAPTURER_PARA % std::mem::align_of::<CapturerPara>() == 0);
        assert!(self.len() >= MIN_RUNTIME_SHMEM_LEN);
        unsafe { &*self.as_ptr().add(ADDR_CAPTURER_PARA).cast::<CapturerPara>() }
    }

    pub fn write(&self, addr: usize, data: &[u8]) {
        unsafe {
            debug_assert!(addr + data.len() <= self.inner.len());
            let ptr = self.inner.as_ptr().add(addr);
            let shared_mem_slice = slice::from_raw_parts_mut(ptr, data.len());
            shared_mem_slice.copy_from_slice(data);
        }
    }

    fn flink(name: &str) -> ResultType<String> {
        let path = shared_memory_flink_path_by_name(name)?;
        let dir = path
            .parent()
            .ok_or_else(|| anyhow!("Missing shared memory directory"))?;
        let parent_created = !dir.exists();
        if parent_created {
            std::fs::create_dir_all(dir)?;
        }
        if parent_created || crate::platform::is_root() {
            // Harden parent ACL on first provisioning and periodically on SYSTEM path.
            set_path_permission_for_portable_service_shmem_dir(dir)?;
        } else {
            // Existing parents still need type/reparse validation. Non-SYSTEM callers may lack
            // WRITE_DAC on a valid parent, so avoid rebuilding the ACL here.
            validate_path_for_portable_service_shmem_dir(dir)?;
        }
        Ok(path.to_string_lossy().into_owned())
    }
}

mod utils {
    use core::slice;
    use std::mem::size_of;

    use super::{FrameInfo, SharedMemory, ADDR_CAPTURE_FRAME_INFO};

    #[inline]
    pub fn align(v: usize, align: usize) -> usize {
        (v + align - 1) / align * align
    }

    #[inline]
    pub fn set_frame_info(shmem: &SharedMemory, info: FrameInfo) {
        let ptr = &info as *const FrameInfo as *const u8;
        let data;
        unsafe {
            data = slice::from_raw_parts(ptr, size_of::<FrameInfo>());
        }
        shmem.write(ADDR_CAPTURE_FRAME_INFO, data);
    }
}

// functions called in separate SYSTEM user process.
pub mod server {
    use base::message_proto::PointerDeviceEvent;

    use crate::{
        display_service,
        server::video_service::first_frame::{FirstFrame, GdiFailures, HELPER_GRACE},
    };
    use parity_tokio_ipc::ConnectionClient;

    use super::*;

    static EXIT: AtomicBool = AtomicBool::new(false);
    static FORCE_EXIT_ARMED: AtomicBool = AtomicBool::new(false);

    pub(super) async fn connect_to_main(
        path: &str,
        shmem_name: &str,
    ) -> ResultType<(ipc::ConnectionTmpl<ConnectionClient>, SharedMemory)> {
        const CONNECT_TIMEOUT_MS: u64 = 1_000;
        let mut stream = ipc::portable::connect(CONNECT_TIMEOUT_MS, path, shmem_name).await?;
        let shmem = SharedMemory::open_existing(shmem_name)?;
        let shmem = authenticate_shmem(&mut stream, shmem).await?;
        Ok((stream, shmem))
    }

    pub(super) async fn authenticate_shmem(
        stream: &mut ipc::ConnectionTmpl<ConnectionClient>,
        shmem: SharedMemory,
    ) -> ResultType<SharedMemory> {
        validate_runtime_shmem_layout(&shmem)?;
        let token = read_ipc_token_from_shmem(&shmem)
            .ok_or_else(|| anyhow!("Missing portable service IPC token in shared memory"))?;
        ipc::portable_service_ipc_handshake_as_client(stream, &token).await?;
        Ok(shmem)
    }

    pub fn run_portable_service() {
        let shmem_name = match portable_service_shmem_name_from_args() {
            Some(name) => name,
            None => {
                if has_portable_service_shmem_arg() {
                    log::error!(
                        "Invalid portable service shared memory argument, aborting startup"
                    );
                } else {
                    log::error!(
                        "Missing portable service shared memory argument, aborting startup"
                    );
                }
                return;
            }
        };
        let (authenticated, ready) = std::sync::mpsc::channel();
        let name = shmem_name.clone();
        let ipc_thread =
            match std::thread::Builder::new().spawn(move || run_ipc_client(&name, authenticated)) {
                Ok(thread) => thread,
                Err(err) => {
                    log::error!("Failed to start portable service IPC: {err}");
                    return;
                }
            };
        let Ok(shmem) = ready.recv() else {
            if ipc_thread.join().is_err() {
                log::error!("Portable service IPC thread panicked during startup");
            }
            return;
        };
        let shmem = Arc::new(shmem);
        let cursor_mapping = Arc::clone(&shmem);
        let capture_mapping = Arc::clone(&shmem);
        let threads = [
            std::thread::spawn(move || run_get_cursor_info(cursor_mapping)),
            std::thread::spawn(move || run_capture(capture_mapping)),
            ipc_thread,
        ];
        std::thread::spawn(run_exit_check);
        let record_pos_handle = crate::input_service::try_start_record_cursor_pos();
        // Arm forced-exit watchdog only for worker join phase.
        // Once join phase completes, cleanup should not be interrupted by forced exit.
        FORCE_EXIT_ARMED.store(true, Ordering::SeqCst);
        for th in threads {
            if th.join().is_err() {
                log::error!("Portable service worker panicked on shutdown");
            }
        }
        FORCE_EXIT_ARMED.store(false, Ordering::SeqCst);

        crate::input_service::try_stop_record_cursor_pos();
        if let Some(handle) = record_pos_handle {
            match handle.join() {
                Ok(_) => log::info!("record_pos_handle joined"),
                Err(e) => log::error!("record_pos_handle join error {:?}", &e),
            }
        }
        drop(shmem);
        remove_shared_memory_flink_with_retry(&shmem_name);
    }

    fn run_exit_check() {
        const FORCED_EXIT_DELAY: Duration = Duration::from_secs(3);
        while !EXIT.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(50));
        }
        // Fallback only: normal shutdown path should complete and process should exit naturally.
        // This forced exit is a last resort when worker threads are stuck and graceful teardown
        // does not finish in time.
        std::thread::sleep(FORCED_EXIT_DELAY);
        if FORCE_EXIT_ARMED.load(Ordering::SeqCst) {
            log::warn!(
                "Portable service shutdown watchdog fallback triggered: forcing process exit after {:?}",
                FORCED_EXIT_DELAY
            );
            std::process::exit(0);
        }
    }

    fn remove_shared_memory_flink_with_retry(name: &str) {
        const MAX_RETRY: usize = 20;
        const RETRY_INTERVAL: Duration = Duration::from_millis(200);
        for attempt in 0..MAX_RETRY {
            let is_last_attempt = attempt + 1 == MAX_RETRY;
            if remove_shared_memory_flink_once(name, is_last_attempt, "SYSTEM cleanup") {
                return;
            }
            if !is_last_attempt {
                std::thread::sleep(RETRY_INTERVAL);
            }
        }
        log::warn!(
            "SYSTEM cleanup failed to remove portable service shared-memory flink artifact '{}' after retry",
            name
        );
    }

    fn run_get_cursor_info(shmem: Arc<SharedMemory>) {
        let slot = shmem.cursor_slot();
        while !EXIT.load(Ordering::Acquire) {
            if let Ok(info) = system_cursor_info() {
                slot.publish(info);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn run_capture(shmem: Arc<SharedMemory>) {
        let mut c: Option<Capturer> = None;
        let mut last_current_display = usize::MAX;
        let mut last_timeout_ms: i32 = 33;
        let mut spf = Duration::from_millis(last_timeout_ms as _);
        let slot = shmem.frame_slot();
        let mut first_frame = FirstFrame::default();
        let mut gdi_failures = GdiFailures::default();
        let mut awaiting_recreate = false;
        let mut dxgi_failed_times = 0;
        let mut display_width = 0;
        let mut display_height = 0;
        let para = shmem.capture_parameters();
        let frame_capacity = shmem.len().saturating_sub(ADDR_CAPTURE_FRAME);
        while !EXIT.load(Ordering::Acquire) {
            let recreate = para.recreate.load(Ordering::Acquire);
            // Keep the failure visible even if the client is waiting on the
            // network. Only a new capture request clears it.
            if awaiting_recreate && !recreate {
                std::thread::sleep(Duration::from_millis(15));
                continue;
            }
            if recreate && !slot.discard_unread() {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let current_display = para.current_display.load(Ordering::Relaxed);
            let capture = if let Some(capture) = &mut c {
                if recreate || current_display != last_current_display {
                    log::info!(
                        "create capturer, display: {} -> {}",
                        last_current_display,
                        current_display,
                    );
                    c = None;
                    continue;
                }
                let timeout_ms = para.timeout_ms.load(Ordering::Relaxed);
                if timeout_ms != last_timeout_ms
                    && timeout_ms >= 1000 / video_qos::MAX_FPS as i32
                    && timeout_ms <= 1000 / video_qos::MIN_FPS as i32
                {
                    last_timeout_ms = timeout_ms;
                    spf = Duration::from_millis(timeout_ms as _);
                }
                capture
            } else {
                let Ok(mut displays) = display_service::try_get_displays() else {
                    log::error!("Failed to get displays");
                    EXIT.store(true, Ordering::Release);
                    return;
                };
                if displays.len() <= current_display {
                    log::error!("Invalid display index:{}", current_display);
                    EXIT.store(true, Ordering::Release);
                    return;
                }
                let display = displays.remove(current_display);
                let requested_primary = recreate && display.is_primary();
                display_width = display.width();
                display_height = display.height();
                let mut capture = match Capturer::new(display) {
                    Ok(capture) => capture,
                    Err(err) => {
                        hbb_common::throttled_log!(
                            Duration::from_secs(30),
                            error,
                            "Failed to create portable capturer: {err}"
                        );
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                };
                last_current_display = current_display;
                gdi_failures = GdiFailures::default();
                if dxgi_failed_times > MAX_DXGI_FAIL_TIME {
                    dxgi_failed_times = 0;
                    capture.set_gdi();
                }
                first_frame = if requested_primary {
                    FirstFrame::start(Instant::now(), HELPER_GRACE)
                } else {
                    FirstFrame::default()
                };
                if recreate {
                    // Only acknowledge the display we actually opened.
                    if current_display != para.current_display.load(Ordering::Acquire) {
                        continue;
                    }
                    slot.would_block.store(TRUE, Ordering::Release);
                    para.recreate.store(false, Ordering::Release);
                    awaiting_recreate = false;
                }
                c.insert(capture)
            };
            if !slot.writable() {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let capture_started = Instant::now();
            match capture.frame(spf) {
                Ok(Frame::PixelBuffer(f)) => {
                    let data = f.data();
                    if data.len() > frame_capacity {
                        log::error!(
                            "Portable service capture frame exceeds shared memory capacity: frame_len={}, capacity={}, shmem_len={}",
                            data.len(),
                            frame_capacity,
                            shmem.len()
                        );
                        EXIT.store(true, Ordering::Release);
                        return;
                    }
                    utils::set_frame_info(
                        &shmem,
                        FrameInfo {
                            length: data.len(),
                            width: display_width,
                            height: display_height,
                        },
                    );
                    shmem.write(ADDR_CAPTURE_FRAME, data);
                    slot.publish();
                    first_frame = FirstFrame::default();
                    dxgi_failed_times = 0;
                    gdi_failures = GdiFailures::default();
                }
                Ok(Frame::Texture(_)) => {}
                Err(e) => {
                    if crate::platform::windows::desktop_changed() {
                        crate::platform::try_change_desktop();
                        c = None;
                        std::thread::sleep(spf);
                        continue;
                    }
                    if e.kind() == std::io::ErrorKind::WouldBlock {
                        gdi_failures = GdiFailures::default();
                        slot.would_block.store(TRUE, Ordering::Release);
                        if first_frame.pending()
                            && first_frame.timed_out(Instant::now(), false)
                            && !capture.is_gdi()
                        {
                            let switched = capture.set_gdi();
                            hbb_common::throttled_log!(
                                Duration::from_secs(30), warn,
                                "Portable first frame timeout on display {current_display}, helper GDI={switched}"
                            );
                        }
                    } else if !capture.is_gdi() {
                        dxgi_failed_times += 1;
                        if dxgi_failed_times > MAX_DXGI_FAIL_TIME {
                            c = None;
                            slot.would_block.store(FALSE, Ordering::Release);
                            std::thread::sleep(spf);
                            continue;
                        }
                    } else if gdi_failures.failed(Instant::now()) {
                        hbb_common::throttled_log!(
                            Duration::from_secs(30),
                            warn,
                            "Portable GDI capture failed on display {current_display}: {e}"
                        );
                        c = None;
                        awaiting_recreate = true;
                        slot.would_block.store(FALSE, Ordering::Release);
                        continue;
                    }
                    // GDI may return immediately on a still or inaccessible desktop.
                    if capture.is_gdi() {
                        std::thread::sleep(spf.saturating_sub(capture_started.elapsed()));
                    }
                }
            }
        }
    }

    #[tokio::main(flavor = "current_thread")]
    async fn run_ipc_client(
        shmem_name: &str,
        authenticated: std::sync::mpsc::Sender<SharedMemory>,
    ) {
        use DataPortableService::*;

        let postfix = IPC_SUFFIX;

        match connect_to_main(&hbb_common::config::Config::ipc_path(postfix), shmem_name).await {
            Ok((mut stream, shmem)) => {
                if authenticated.send(shmem).is_err() {
                    log::error!("Portable service stopped during IPC startup");
                    return;
                }
                let mut timer =
                    crate::rustdesk_interval(tokio::time::interval(Duration::from_secs(1)));
                let mut nack = 0;
                loop {
                    if EXIT.load(Ordering::Acquire) {
                        log::info!("Portable service EXIT signaled, closing ipc client loop");
                        stream
                            .send(&Data::DataPortableService(WillClose))
                            .await
                            .ok();
                        break;
                    }

                    tokio::select! {
                        res = stream.next() => {
                            match res {
                                Err(err) => {
                                    log::error!(
                                        "ipc{} connection closed: {}",
                                        postfix,
                                        err
                                    );
                                    break;
                                }
                                Ok(Some(Data::DataPortableService(data))) => match data {
                                    Ping => {
                                        allow_err!(
                                            stream
                                                .send(&Data::DataPortableService(Pong))
                                                .await
                                        );
                                    }
                                    Pong => {
                                        nack = 0;
                                    }
                                    ConnCount(Some(n)) => {
                                        if n == 0 {
                                            log::info!("Connection count equals 0, exit");
                                            stream.send(&Data::DataPortableService(WillClose)).await.ok();
                                            break;
                                        }
                                    }
                                    Mouse((v, conn, username, argb, simulate, show_cursor)) => {
                                        if let Ok(evt) = MouseEvent::parse_from_bytes(&v) {
                                            crate::input_service::handle_mouse_(&evt, conn, username, argb, simulate, show_cursor);
                                        }
                                    }
                                    Pointer((v, conn)) => {
                                        if let Ok(evt) = PointerDeviceEvent::parse_from_bytes(&v) {
                                            crate::input_service::handle_pointer_(&evt, conn);
                                        }
                                    }
                                    Key(v) => {
                                        if let Ok(evt) = KeyEvent::parse_from_bytes(&v) {
                                            crate::input_service::handle_key_(&evt);
                                        }
                                    }
                                    _ => {}
                                },
                                _ => {}
                            }
                        }
                        _ = timer.tick() => {
                            nack+=1;
                            if nack > MAX_NACK {
                                log::info!("max ping nack, exit");
                                break;
                            }
                            stream.send(&Data::DataPortableService(Ping)).await.ok();
                            stream.send(&Data::DataPortableService(ConnCount(None))).await.ok();
                        }
                    }
                }
            }
            Err(e) => {
                log::error!("Failed to start portable service IPC: {e:#}");
            }
        }

        EXIT.store(true, Ordering::Release);
    }
}

// functions called in main process.
pub mod client {
    use super::*;
    use base::message_proto::PointerDeviceEvent;
    use hbb_common::anyhow::Context;
    use scrap::PixelBuffer;

    struct Service {
        generation: u64,
        starting: bool,
        input: Option<mpsc::UnboundedSender<Data>>,
    }

    impl Service {
        const fn new() -> Self {
            Self {
                generation: 0,
                starting: false,
                input: None,
            }
        }

        fn begin(&mut self) -> Option<u64> {
            // There is no process to enumerate while the mapping is being prepared.
            if self.starting || self.sender().is_some() {
                return None;
            }
            self.generation = self.generation.wrapping_add(1);
            self.starting = true;
            self.input = None;
            Some(self.generation)
        }

        fn pending(&self, generation: u64) -> bool {
            self.starting && self.generation == generation
        }

        fn ready(&mut self, generation: u64, tx: &mpsc::UnboundedSender<Data>) -> bool {
            if self.pending(generation) {
                self.starting = false;
                self.input = Some(tx.clone());
            }
            self.generation == generation
                && self
                    .input
                    .as_ref()
                    .is_some_and(|sender| sender.same_channel(tx))
        }

        fn sender(&self) -> Option<mpsc::UnboundedSender<Data>> {
            self.input.as_ref().filter(|tx| !tx.is_closed()).cloned()
        }

        fn stop(&mut self, generation: u64) {
            if self.generation == generation {
                self.starting = false;
                self.input = None;
            }
        }
    }

    #[cfg(test)]
    mod lifecycle_tests {
        use super::*;

        #[test]
        fn only_the_current_launch_can_publish_or_clear_its_pipe() {
            let mut service = Service::new();
            let first = service.begin().unwrap();
            assert!(service.begin().is_none(), "still preparing the mapping");
            service.stop(first);
            let second = service.begin().unwrap();
            let (old, _rx) = mpsc::unbounded_channel();
            let (current, _rx) = mpsc::unbounded_channel();
            assert!(!service.ready(first, &old));
            assert!(service.sender().is_none());
            assert!(service.ready(second, &current));
            assert!(!service.ready(second, &old));
            service.stop(first);
            assert!(service.sender().unwrap().same_channel(&current));
            assert!(service.begin().is_none());
        }

        #[test]
        fn queued_and_late_input_cannot_reach_a_replacement_pipe() {
            let mut service = Service::new();
            let first = service.begin().unwrap();
            let (old, rx) = mpsc::unbounded_channel();
            assert!(service.ready(first, &old));
            let late = service.sender().unwrap();
            late.send(Data::DataPortableService(DataPortableService::Key(vec![1])))
                .unwrap();
            drop(rx);
            let second = service.begin().unwrap();
            let (new, mut rx) = mpsc::unbounded_channel();
            assert!(service.sender().is_none());
            assert!(service.ready(second, &new));
            service.stop(first);
            assert!(late
                .send(Data::DataPortableService(DataPortableService::Key(vec![2])))
                .is_err());
            assert!(matches!(
                rx.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
            service
                .sender()
                .unwrap()
                .send(Data::DataPortableService(DataPortableService::Key(vec![3])))
                .unwrap();
            assert!(
                matches!(rx.try_recv(), Ok(Data::DataPortableService(DataPortableService::Key(v))) if v == [3])
            );
        }
    }

    static SERVICE: Mutex<Service> = Mutex::new(Service::new());
    static LISTENER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
    static SHMEM: Mutex<Option<Arc<SharedMemory>>> = Mutex::new(None);
    static SHMEM_RUNTIME_NAME: Mutex<Option<String>> = Mutex::new(None);
    static IPC_RUNTIME_TOKEN: Mutex<Option<String>> = Mutex::new(None);
    static QUICK_SUPPORT: Mutex<bool> = Mutex::new(false);

    pub enum StartPara {
        Direct,
        Logon(String, String),
    }

    #[inline]
    fn schedule_remove_runtime_shmem_flink_retry(name: String) {
        std::thread::spawn(move || {
            const MAX_RETRY: usize = 20;
            const RETRY_INTERVAL: Duration = Duration::from_millis(200);
            for _ in 0..MAX_RETRY {
                std::thread::sleep(RETRY_INTERVAL);
                if remove_shared_memory_flink_once(&name, false, "Client cleanup") {
                    return;
                }
            }
            log::warn!(
                "Failed to remove portable service shared-memory flink artifact '{}' after retry",
                name
            );
        });
    }

    #[inline]
    fn clear_runtime_shmem_state() {
        let mut runtime_token = IPC_RUNTIME_TOKEN.lock().unwrap();
        let mut shmem_lock = SHMEM.lock().unwrap();
        if let Some(shmem) = shmem_lock.as_ref() {
            clear_ipc_token_in_shmem(shmem);
        }
        *shmem_lock = None;
        let runtime_name = SHMEM_RUNTIME_NAME.lock().unwrap().take();
        *runtime_token = None;
        drop(runtime_token);
        drop(shmem_lock);
        if let Some(name) = runtime_name {
            if !remove_shared_memory_flink_once(&name, true, "Client cleanup") {
                schedule_remove_runtime_shmem_flink_retry(name);
            }
        }
    }

    #[inline]
    fn consume_runtime_ipc_token_if_match(candidate: &str) -> (bool, Option<String>) {
        let mut token = IPC_RUNTIME_TOKEN.lock().unwrap();
        if !token
            .as_deref()
            .is_some_and(|expected| ipc::constant_time_ipc_token_eq(expected, candidate))
        {
            return (false, None);
        }
        let shmem_lock = SHMEM.lock().unwrap();
        let matched_shmem_name = SHMEM_RUNTIME_NAME.lock().unwrap().clone();
        *token = None;
        if let Some(shmem) = shmem_lock.as_ref() {
            clear_ipc_token_in_shmem(shmem);
        }
        (true, matched_shmem_name)
    }

    #[inline]
    fn restore_runtime_ipc_token_after_failed_handshake(
        token: &str,
        expected_shmem_name: Option<&str>,
    ) {
        let mut runtime_token = IPC_RUNTIME_TOKEN.lock().unwrap();
        if let Some(current) = runtime_token.as_deref() {
            if current != token {
                log::debug!(
                    "Skip restoring portable service ipc token after handshake failure: runtime token has changed to a newer value"
                );
                return;
            }
        }
        let shmem_lock = SHMEM.lock().unwrap();
        if SHMEM_RUNTIME_NAME.lock().unwrap().as_deref() != expected_shmem_name {
            if runtime_token.as_deref() == Some(token) {
                *runtime_token = None;
            }
            log::debug!(
                "Skip restoring portable service ipc token after handshake failure: shared-memory instance has changed"
            );
            return;
        }
        let shmem_write_error = if let Some(shmem) = shmem_lock.as_ref() {
            write_ipc_token_to_shmem(shmem, token)
                .err()
                .map(|err| err.to_string())
        } else {
            Some("shared memory unavailable".to_owned())
        };
        if let Some(err) = shmem_write_error {
            if runtime_token.as_deref() == Some(token) {
                *runtime_token = None;
            }
            log::warn!(
                "Failed to restore portable service ipc token after handshake failure: {}",
                err
            );
            return;
        }
        *runtime_token = Some(token.to_owned());
    }

    #[inline]
    fn schedule_starting_timeout_reset(launch_token: u64) {
        std::thread::spawn(move || {
            std::thread::sleep(PORTABLE_SERVICE_STARTUP_TIMEOUT);
            let mut service = SERVICE.lock().unwrap();
            if service.pending(launch_token) {
                log::warn!("Portable service startup timeout before IPC ready");
                clear_runtime_shmem_state();
                service.stop(launch_token);
            }
        });
    }

    // Launch flow summary:
    // 1) Prepare/reset runtime shared memory + IPC token.
    // 2) Start helper process (direct or logon) with shmem argument.
    // 3) Only the matching IPC pong can make this launch available to input.
    pub(crate) fn start_portable_service(para: StartPara) -> ResultType<()> {
        log::info!("start portable service");
        let launch_token = {
            let mut service = SERVICE.lock().unwrap();
            let generation = service.begin().context("already running")?;
            *IPC_RUNTIME_TOKEN.lock().unwrap() = None;
            generation
        };
        let start_result = (|| -> ResultType<()> {
            clear_runtime_shmem_state();
            let mut shmem_lock = SHMEM.lock().unwrap();
            let displays = scrap::Display::all()?;
            if displays.is_empty() {
                bail!("no display available!");
            }
            let mut max_pixel = 0;
            let align = FRAME_ALIGN;
            for d in displays {
                let resolutions = crate::platform::resolutions(&d.name());
                for r in resolutions {
                    let pixel =
                        utils::align(r.width as _, align) * utils::align(r.height as _, align);
                    max_pixel = max_pixel.max(pixel);
                }
            }
            let shmem_size =
                utils::align(ADDR_CAPTURE_FRAME + max_pixel * 4, align).max(MIN_RUNTIME_SHMEM_LEN);
            let shmem_name = ipc::portable::new_shmem_name()?;
            if !is_valid_portable_service_shmem_name(&shmem_name) {
                bail!("Generated invalid portable service shared memory name");
            }
            let ipc_token = ipc::generate_one_time_ipc_token()?;
            let portable_service_arg = format!(
                "--portable-service {}",
                portable_service_shmem_arg(&shmem_name)
            );
            let shmem = shmem_lock.insert(Arc::new(SharedMemory::create(&shmem_name, shmem_size)?));
            *SHMEM_RUNTIME_NAME.lock().unwrap() = Some(shmem_name);
            shutdown_hooks::add_shutdown_hook(drop_portable_service_shared_memory);
            unsafe {
                libc::memset(shmem.as_ptr() as _, 0, shmem.len() as _);
            }
            write_ipc_token_to_shmem(shmem, &ipc_token)
                .context("Failed to initialize portable service ipc token in shared memory")?;
            drop(shmem_lock);
            ensure_ipc_server()?;
            *IPC_RUNTIME_TOKEN.lock().unwrap() = Some(ipc_token);
            let exe = std::env::current_exe()?;
            let exe = exe.to_string_lossy();
            match para {
                StartPara::Direct => {
                    if !crate::platform::run_background(&exe, &portable_service_arg)
                        .context("Failed to run portable service process")?
                    {
                        bail!("Failed to run portable service process");
                    }
                }
                StartPara::Logon(username, password) => {
                    if let Some(dir) = Path::new(exe.as_ref()).parent() {
                        set_path_permission(dir, FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0)
                            .with_context(|| format!("Failed to set permission of {dir:?}"))?;
                    }
                    crate::platform::windows::create_process_with_logon(
                        &username,
                        &password,
                        &exe,
                        &portable_service_arg,
                    )
                    .context("Failed to run portable service process")?;
                }
            }
            schedule_starting_timeout_reset(launch_token);
            Ok(())
        })();
        if start_result.is_err() {
            let mut service = SERVICE.lock().unwrap();
            if service.pending(launch_token) {
                clear_runtime_shmem_state();
                service.stop(launch_token);
            }
        }
        start_result
    }

    pub extern "C" fn drop_portable_service_shared_memory() {
        // https://stackoverflow.com/questions/35980148/why-does-an-atexit-handler-panic-when-it-accesses-stdout
        // Please make sure there is no print in the call stack
        clear_runtime_shmem_state();
    }

    pub fn set_quick_support(v: bool) {
        *QUICK_SUPPORT.lock().unwrap() = v;
    }

    // A borrowed pixel buffer must outlive neither its frame nor the mapping.
    // Keep the mapping pinned across helper exit, without holding the IPC mutex
    // or copying a full desktop on every frame.
    struct FrameLease {
        mapping: Arc<SharedMemory>,
        sequence: i32,
    }

    impl FrameLease {
        fn acquire(mapping: &Arc<SharedMemory>, timeout: Duration) -> std::io::Result<Self> {
            let para = mapping.capture_parameters();
            if para.recreate.load(Ordering::Acquire) {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            let timeout_ms = timeout.as_millis() as i32;
            if timeout_ms != para.timeout_ms.load(Ordering::Relaxed) {
                para.timeout_ms.store(timeout_ms, Ordering::Relaxed);
            }
            let sequence = mapping.frame_slot().claim()?;
            Ok(Self {
                mapping: Arc::clone(mapping),
                sequence,
            })
        }

        fn pixels(&self, width: usize, height: usize) -> std::io::Result<Frame<'_>> {
            let base = self.mapping.as_ptr();
            // The producer publishes after writing both the header and the payload.
            let info = unsafe { &*base.add(ADDR_CAPTURE_FRAME_INFO).cast::<FrameInfo>() };
            if info.width != width || info.height != height {
                log::trace!(
                    "Skipping shared frame {}x{}, expected {width}x{height}",
                    info.width,
                    info.height
                );
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            let len = info.length;
            if !is_valid_capture_frame_length(self.mapping.len(), len)
                || width == 0
                || height == 0
                || len % height != 0
                || len / height / 4 < width
            {
                hbb_common::throttled_log!(
                    Duration::from_secs(30),
                    error,
                    "Invalid shared BGRA frame: {width}x{height}, {len} bytes"
                );
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let data = unsafe { slice::from_raw_parts(base.add(ADDR_CAPTURE_FRAME), len) };
            Ok(Frame::PixelBuffer(PixelBuffer::with_BGRA(
                data, width, height,
            )))
        }
    }

    impl Drop for FrameLease {
        fn drop(&mut self) {
            self.mapping
                .frame_slot()
                .consumed
                .store(self.sequence, Ordering::Release);
        }
    }

    pub struct CapturerPortable {
        in_use: Option<FrameLease>,
        name: String,
        width: usize,
        height: usize,
        local: Option<Box<scrap::dxgi::Capturer>>,
    }

    impl CapturerPortable {
        fn new(current_display: usize, display: &scrap::Display) -> Self {
            let option = SHMEM.lock().unwrap();
            if let Some(shmem) = option.as_ref() {
                let para = shmem.capture_parameters();
                para.current_display
                    .store(current_display, Ordering::Relaxed);
                para.timeout_ms.store(33, Ordering::Relaxed);
                para.recreate.store(true, Ordering::Release);
            }
            Self {
                in_use: None,
                name: display.name(),
                width: display.width(),
                height: display.height(),
                local: None,
            }
        }

        fn open_local_gdi(&self) -> std::io::Result<scrap::dxgi::Capturer> {
            // Do not call DuplicateOutput again if the helper is stuck inside DXGI.
            // Never take another display when the monitor order changes.
            let display = scrap::dxgi::Displays::get_from_gdi()
                .into_iter()
                .find(|d| {
                    d.origin() == (0, 0)
                        && d.width() as usize == self.width
                        && d.height() as usize == self.height
                        && d.name().iter().copied().eq(self.name.encode_utf16())
                })
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
            scrap::dxgi::Capturer::new(display)
        }
    }

    impl TraitCapturer for CapturerPortable {
        fn frame<'a>(&'a mut self, timeout: Duration) -> std::io::Result<Frame<'a>> {
            self.release_frame();
            if let Some(capture) = &mut self.local {
                return capture.frame(timeout.as_millis() as _);
            }
            let lock = SHMEM.lock().unwrap();
            let mapping = lock.as_ref().ok_or(std::io::ErrorKind::NotConnected)?;
            let frame = self.in_use.insert(FrameLease::acquire(mapping, timeout)?);
            drop(lock);
            frame.pixels(self.width, self.height)
        }

        fn release_frame(&mut self) {
            self.in_use = None;
        }

        fn is_gdi(&self) -> bool {
            self.local.as_ref().is_some_and(|c| c.is_gdi())
        }

        fn set_gdi(&mut self) -> bool {
            if self.local.is_none() {
                match self.open_local_gdi() {
                    Ok(capture) => self.local = Some(Box::new(capture)),
                    Err(err) => {
                        hbb_common::throttled_log!(
                            Duration::from_secs(30),
                            warn,
                            "Cannot open local GDI for portable capture: {err}"
                        );
                    }
                }
            }
            self.is_gdi()
        }

        #[cfg(feature = "vram")]
        fn device(&self) -> AdapterDevice {
            AdapterDevice::default()
        }

        #[cfg(feature = "vram")]
        fn set_output_texture(&mut self, _texture: bool) {}
    }

    #[cfg(test)]
    fn sample_mapping() -> Arc<SharedMemory> {
        Arc::new(SharedMemory {
            inner: ShmemConf::new()
                .size(MIN_RUNTIME_SHMEM_LEN)
                .create()
                .unwrap(),
        })
    }

    #[cfg(test)]
    #[test]
    fn portable_cursor_delivers_each_update_once_across_wrap() {
        let mapping = sample_mapping();
        let slot = mapping.cursor_slot();
        slot.published.store(i32::MAX, Ordering::Relaxed);
        slot.consumed.store(i32::MAX, Ordering::Relaxed);
        assert!(slot.take().is_none());
        for x in [17, 93] {
            let mut info: CURSORINFO = unsafe { std::mem::zeroed() };
            info.ptScreenPos.x = x;
            slot.publish(info);
            assert_eq!(slot.take().unwrap().ptScreenPos.x, x);
            assert!(slot.take().is_none());
        }
        assert!(mapping.frame_slot().writable());
    }

    #[cfg(test)]
    #[test]
    fn portable_cursor_keeps_latest_sample_and_skips_busy_slot() {
        let mapping = sample_mapping();
        let slot = mapping.cursor_slot();
        for x in [12, 31] {
            let mut info: CURSORINFO = unsafe { std::mem::zeroed() };
            info.ptScreenPos.x = x;
            slot.publish(info);
        }
        let last = slot.consumed.swap(CursorSlot::BUSY, Ordering::Acquire);
        assert!(slot.take().is_none());
        slot.publish(unsafe { std::mem::zeroed() });
        assert_eq!(slot.consumed.load(Ordering::Relaxed), CursorSlot::BUSY);
        slot.consumed.store(last, Ordering::Release);
        assert_eq!(slot.take().unwrap().ptScreenPos.x, 31);
        assert!(slot.take().is_none());
    }

    #[cfg(test)]
    #[test]
    fn portable_frame_survives_helper_exit_and_blocks_early_overwrite() {
        let mapping = sample_mapping();
        let lifetime = Arc::downgrade(&mapping);
        utils::set_frame_info(
            &mapping,
            FrameInfo {
                length: 16,
                width: 2,
                height: 2,
            },
        );
        mapping.write(ADDR_CAPTURE_FRAME, &[42; 16]);
        mapping.frame_slot().publish();
        let frame = FrameLease::acquire(&mapping, Duration::from_millis(33)).unwrap();
        let Frame::PixelBuffer(pixels) = frame.pixels(2, 2).unwrap() else {
            panic!("Expected a shared BGRA frame");
        };
        // The worker must not overwrite a frame in use, even on recreation.
        std::thread::spawn(move || {
            let slot = mapping.frame_slot();
            assert!(!slot.writable());
            assert!(!slot.discard_unread());
            assert!(matches!(slot.claim(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
        })
        .join()
        .unwrap();
        // The only remaining owner is the active frame.
        assert_eq!(pixels.data(), &[42; 16]);
        drop(frame);
        assert!(lifetime.upgrade().is_none());
    }

    #[cfg(test)]
    #[test]
    fn portable_frame_release_allows_next_frame_after_invalid_pixels_and_wrap() {
        use std::io::ErrorKind;
        let mapping = sample_mapping();
        let slot = mapping.frame_slot();
        slot.published.store(i32::MAX, Ordering::Relaxed);
        assert!(slot.discard_unread());
        assert!(slot.writable());
        for len in [4, 16, 16] {
            utils::set_frame_info(
                &mapping,
                FrameInfo {
                    length: len,
                    width: 2,
                    height: 2,
                },
            );
            mapping.write(ADDR_CAPTURE_FRAME, &[75; 16]);
            slot.publish();
            let frame = FrameLease::acquire(&mapping, Duration::from_millis(33)).unwrap();
            if len == 4 {
                assert_eq!(frame.sequence, 0);
                assert!(matches!(frame.pixels(2, 2), Err(e) if e.kind() == ErrorKind::InvalidData));
            } else {
                assert!(frame.pixels(2, 2).unwrap().valid());
            }
            drop(frame);
            assert!(slot.writable());
            assert!(matches!(slot.claim(), Err(e) if e.kind() == ErrorKind::WouldBlock));
        }
    }

    #[cfg(test)]
    #[test]
    fn stalled_portable_capture_recovers_real_pixels_on_the_same_primary() {
        use crate::server::video_service::first_frame::{FirstFrame, STREAM_GRACE};
        use scrap::{
            codec::{Encoder, EncoderCfg, BR_BALANCED},
            vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
        };
        use std::io::ErrorKind;

        let (index, display) = scrap::Display::all()
            .unwrap()
            .into_iter()
            .enumerate()
            .find(|(_, display)| display.is_primary())
            .expect("Windows display required for GDI capture");
        let mapping = sample_mapping();
        mapping.write(ADDR_CURSOR_COUNTER, &[7; SIZE_COUNTER]);
        // An outstanding frame from the previous capture must never cancel recovery.
        mapping.frame_slot().publish();
        assert!(SHMEM.lock().unwrap().replace(mapping).is_none());
        let mut capture = CapturerPortable::new(index, &display);
        let start = Instant::now();
        let mut first = FirstFrame::start(start, STREAM_GRACE);
        assert!(!capture.is_gdi());
        for i in 0..=4 {
            let result = capture.frame(Duration::from_millis(33));
            assert!(matches!(result, Err(ref e) if e.kind() == ErrorKind::WouldBlock));
            if first.timed_out(start + Duration::from_secs(i), false) {
                assert!(capture.set_gdi());
            }
        }
        let mapping = SHMEM.lock().unwrap().take().unwrap();
        assert_eq!(unsafe { *mapping.as_ptr().add(ADDR_CURSOR_COUNTER) }, 7);
        assert!(capture.is_gdi());
        let frame = capture.frame(Duration::from_millis(33)).unwrap();
        let Frame::PixelBuffer(pixels) = &frame else {
            panic!("Expected BGRA pixels from the original monitor");
        };
        assert_eq!(pixels.width(), display.width());
        assert_eq!(pixels.height(), display.height());
        assert_eq!(pixels.data().len(), display.width() * display.height() * 4);
        let config = EncoderCfg::VPX(VpxEncoderConfig {
            width: pixels.width() as _,
            height: pixels.height() as _,
            quality: BR_BALANCED,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        });
        let mut encoder = Encoder::new(config, false).unwrap();
        let mut yuv = Vec::new();
        let input = frame
            .to(encoder.yuvfmt(), &mut yuv, &mut Vec::new())
            .unwrap();
        let packet = encoder.encode_to_message(input, 0).unwrap();
        let Some(base::message_proto::video_frame::Union::Vp9s(vp9)) = packet.union else {
            panic!("Expected a VP9 frame");
        };
        assert!(vp9.frames.iter().any(|f| f.key && !f.data.is_empty()));
        capture.name.clear();
        capture.local = None;
        assert!(!capture.set_gdi(), "never substitute another screen");
        assert!(!capture.is_gdi());
    }

    fn ensure_ipc_server() -> ResultType<()> {
        let mut listener = LISTENER.lock().unwrap();
        if listener.as_ref().is_some_and(|task| !task.is_finished()) {
            return Ok(());
        }
        *listener = Some(start_ipc_server(IPC_SUFFIX)?);
        Ok(())
    }

    pub(super) fn start_ipc_server(postfix: &str) -> ResultType<std::thread::JoinHandle<()>> {
        let (ready, result) = std::sync::mpsc::channel();
        let postfix = postfix.to_owned();
        let listener = std::thread::Builder::new().spawn(move || {
            if let Err(err) = start_ipc_server_async(&postfix, ready) {
                log::error!("Portable service IPC listener stopped: {err}");
            }
        })?;
        result
            .recv()
            .context("Portable service IPC listener stopped during startup")??;
        Ok(listener)
    }

    #[tokio::main(flavor = "current_thread")]
    async fn start_ipc_server_async(
        postfix: &str,
        ready: std::sync::mpsc::Sender<ResultType<()>>,
    ) -> ResultType<()> {
        use DataPortableService::*;
        let quick_support = *QUICK_SUPPORT.lock().unwrap();

        match new_listener(postfix).await {
            Ok(mut incoming) => {
                ready.send(Ok(()))?;
                loop {
                    tokio::select! {
                        Some(result) = incoming.next() => {
                            match result {
                                Ok(stream) => {
                                    let mut stream = Connection::new(stream);
                                    if !ipc::authorize_windows_portable_service_ipc_connection(
                                        &stream, postfix,
                                    ) {
                                        continue;
                                    }
                                    let mut consumed_token: Option<String> = None;
                                    let mut consumed_token_shmem_name: Option<String> = None;
                                    let generation = SERVICE.lock().unwrap().generation;
                                    let pending_launch = IPC_RUNTIME_TOKEN.lock().unwrap().is_some();
                                    let handshake_result =
                                        ipc::portable_service_ipc_handshake_as_server(
                                            &mut stream,
                                            pending_launch,
                                            |token| {
                                                let service = SERVICE.lock().unwrap();
                                                if !service.pending(generation) {
                                                    return false;
                                                }
                                                let (matched, matched_shmem_name) =
                                                    consume_runtime_ipc_token_if_match(token);
                                                if matched {
                                                    consumed_token = Some(token.to_owned());
                                                    consumed_token_shmem_name = matched_shmem_name;
                                                    true
                                                } else {
                                                    false
                                                }
                                            },
                                        )
                                        .await;
                                    if let Err(err) = handshake_result {
                                        let service = SERVICE.lock().unwrap();
                                        if let Some(token) = consumed_token.as_deref().filter(|_| service.pending(generation)) {
                                            restore_runtime_ipc_token_after_failed_handshake(
                                                token,
                                                consumed_token_shmem_name.as_deref(),
                                            );
                                        }
                                        log::warn!(
                                            "Rejected portable service ipc connection due to token handshake failure: postfix={}, err={}",
                                            postfix,
                                            err
                                        );
                                        continue;
                                    }
                                    log::info!("Got portable service ipc connection");
                                    // A queued event, including a late send from an input
                                    // thread, belongs to this authenticated pipe alone.
                                    let (tx, mut rx) = mpsc::unbounded_channel::<Data>();
                                    let postfix = postfix.to_owned();
                                    tokio::spawn(async move {
                                        let mut stream = stream;
                                        let mut timer = crate::rustdesk_interval(tokio::time::interval(Duration::from_secs(1)));
                                        let mut nack = 0;
                                        loop {
                                            tokio::select! {
                                                res = stream.next() => {
                                                    match res {
                                                        Err(err) => {
                                                            log::info!(
                                                                "ipc{} connection closed: {}",
                                                                postfix,
                                                                err
                                                            );
                                                            break;
                                                        }
                                                        Ok(Some(Data::DataPortableService(data))) => match data {
                                                            Ping => {
                                                                if stream.send(&Data::DataPortableService(Pong)).await.is_err() {
                                                                    break;
                                                                }
                                                            }
                                                            Pong => {
                                                                nack = 0;
                                                                if !SERVICE.lock().unwrap().ready(generation, &tx) {
                                                                    break;
                                                                }
                                                            },
                                                            ConnCount(None) => {
                                                                if !quick_support {
                                                                    let remote_count = crate::server::AUTHED_CONNS
                                                                        .lock()
                                                                        .unwrap()
                                                                        .iter()
                                                                        .filter(|c| c.conn_type == crate::server::AuthConnType::Remote)
                                                                        .count();
                                                                    if stream.send(&Data::DataPortableService(ConnCount(Some(remote_count)))).await.is_err() {
                                                                        break;
                                                                    }
                                                                }
                                                            },
                                                            WillClose => {
                                                                log::info!("portable service will close");
                                                                break;
                                                            }
                                                            _ => {}
                                                        }
                                                        Ok(None) => break,
                                                        _ => {}
                                                    }
                                                }
                                                _ = timer.tick() => {
                                                    nack+=1;
                                                    if nack > MAX_NACK {
                                                        // In fact, this will not happen, ipc will be closed before max nack.
                                                        log::error!("max ipc nack");
                                                        break;
                                                    }
                                                    if stream.send(&Data::DataPortableService(Ping)).await.is_err() {
                                                        break;
                                                    }
                                                }
                                                Some(data) = rx.recv() => {
                                                    if stream.send(&data).await.is_err() {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                        SERVICE.lock().unwrap().stop(generation);
                                    });
                                }
                                Err(err) => {
                                    log::error!("Couldn't get portable client: {:?}", err);
                                }
                            }
                        }
                    }
                }
            }
            Err(err) => {
                ready.send(Err(err))?;
                Ok(())
            }
        }
    }

    fn input_sender() -> Option<mpsc::UnboundedSender<Data>> {
        SERVICE.lock().unwrap().sender()
    }

    fn send_input(
        sender: mpsc::UnboundedSender<Data>,
        event: &impl Message,
        wrap: impl FnOnce(Vec<u8>) -> DataPortableService,
    ) {
        if let Ok(bytes) = event.write_to_bytes() {
            // If this pipe just closed, discard the event. Never retry it on a
            // replacement pipe or inject it locally after a failed send.
            let _ = sender.send(Data::DataPortableService(wrap(bytes)));
        }
    }

    pub fn create_capturer(
        current_display: usize,
        display: scrap::Display,
        portable_service_running: bool,
    ) -> ResultType<Box<dyn TraitCapturer>> {
        if portable_service_running != running() {
            log::info!("portable service status mismatch");
        }
        if portable_service_running && display.is_primary() {
            log::info!("Create shared memory capturer");
            Ok(Box::new(CapturerPortable::new(current_display, &display)))
        } else {
            Ok(Box::new(
                Capturer::new(display).context("Failed to create capturer")?,
            ))
        }
    }

    pub fn get_cursor_info() -> std::io::Result<Option<CURSORINFO>> {
        if !running() {
            return system_cursor_info().map(Some);
        }
        // No fresh sample is normal. Only a real OS error should trigger the
        // cursor service's error backoff and desktop switch.
        let mapping = SHMEM.lock().unwrap();
        Ok(mapping.as_ref().and_then(|m| m.cursor_slot().take()))
    }

    pub fn handle_mouse(
        evt: &MouseEvent,
        conn: i32,
        username: String,
        argb: u32,
        simulate: bool,
        show_cursor: bool,
    ) {
        if let Some(sender) = input_sender() {
            crate::input_service::update_latest_input_cursor_time(conn);
            send_input(sender, evt, |v| {
                DataPortableService::Mouse((v, conn, username, argb, simulate, show_cursor))
            });
        } else {
            crate::input_service::handle_mouse_(evt, conn, username, argb, simulate, show_cursor);
        }
    }

    pub fn handle_pointer(evt: &PointerDeviceEvent, conn: i32) {
        if let Some(sender) = input_sender() {
            crate::input_service::update_latest_input_cursor_time(conn);
            send_input(sender, evt, |v| DataPortableService::Pointer((v, conn)));
        } else {
            crate::input_service::handle_pointer_(evt, conn);
        }
    }

    pub fn handle_key(evt: &KeyEvent) {
        if let Some(sender) = input_sender() {
            send_input(sender, evt, DataPortableService::Key);
        } else {
            crate::input_service::handle_key_(evt);
        }
    }

    pub fn running() -> bool {
        input_sender().is_some()
    }
}

#[repr(C)]
pub struct CapturerPara {
    recreate: AtomicBool,
    current_display: AtomicUsize,
    timeout_ms: AtomicI32,
}

#[repr(C)]
pub struct FrameInfo {
    length: usize,
    width: usize,
    height: usize,
}

#[cfg(test)]
mod tests {
    use super::{is_valid_capture_frame_length, ADDR_CAPTURE_FRAME};

    #[hbb_common::tokio::test(start_paused = true)]
    async fn portable_token_wait_allows_mapping_setup_only_for_a_pending_launch() {
        use super::{ipc, Duration};
        use hbb_common::tokio;

        const MAPPING_OPEN_DELAY: Duration = Duration::from_secs(4);
        let token = ipc::generate_one_time_ipc_token().unwrap();
        for pending_launch in [false, true] {
            let (main, helper) = tokio::io::duplex(1024);
            let mut main = ipc::ConnectionTmpl::new(main);
            let mut helper = ipc::ConnectionTmpl::new(helper);
            let delayed_helper = async {
                tokio::time::sleep(MAPPING_OPEN_DELAY).await;
                ipc::portable_service_ipc_handshake_as_client(&mut helper, &token).await
            };
            let (main, helper) = tokio::join!(
                ipc::portable_service_ipc_handshake_as_server(
                    &mut main,
                    pending_launch,
                    |candidate| { ipc::constant_time_ipc_token_eq(&token, candidate) }
                ),
                delayed_helper,
            );
            assert_eq!(main.is_ok(), pending_launch, "{main:?}");
            assert_eq!(helper.is_ok(), pending_launch, "{helper:?}");
        }
    }

    #[hbb_common::tokio::test]
    async fn portable_helper_rejects_a_stale_launch_before_opening_shared_memory() {
        let name = format!(
            "{}_{}_0000000000000000_00000000",
            super::SHMEM_NAME,
            std::process::id()
        );
        let path = parity_tokio_ipc::dummy_endpoint();
        let error = super::server::connect_to_main(&path, &name)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("creation time"), "{error:#}");
    }

    #[hbb_common::tokio::test]
    async fn portable_helper_releases_shared_memory_to_workers_only_after_token_acceptance() {
        use super::{ipc, server::authenticate_shmem, Connection, SharedMemory};
        use hbb_common::tokio;
        let name = ipc::portable::new_shmem_name().unwrap();
        let token = ipc::generate_one_time_ipc_token().unwrap();
        let path = parity_tokio_ipc::dummy_endpoint();
        let mut incoming = parity_tokio_ipc::Endpoint::new(path.clone())
            .incoming()
            .unwrap();
        for accept in [false, true] {
            let mapping = SharedMemory {
                inner: shared_memory::ShmemConf::new()
                    .size(super::MIN_RUNTIME_SHMEM_LEN)
                    .create()
                    .unwrap(),
            };
            super::write_ipc_token_to_shmem(&mapping, &token).unwrap();
            let mut helper = ipc::portable::connect(1_000, &path, &name).await.unwrap();
            let main = async {
                let mut stream = Connection::new(incoming.next().await.unwrap().unwrap());
                ipc::portable_service_ipc_handshake_as_server(&mut stream, true, |candidate| {
                    accept && ipc::constant_time_ipc_token_eq(&token, candidate)
                })
                .await
            };
            let (helper, main) =
                tokio::time::timeout(super::PORTABLE_SERVICE_STARTUP_TIMEOUT, async {
                    tokio::join!(authenticate_shmem(&mut helper, mapping), main)
                })
                .await
                .expect("portable helper handshake timed out");
            assert_eq!(main.is_ok(), accept, "{main:?}");
            assert_eq!(helper.is_ok(), accept, "{:?}", helper.err());
        }
    }

    #[hbb_common::tokio::test]
    async fn portable_ipc_listener_reports_bind_failure() {
        let postfix = format!("_test_portable_ready_{}", uuid::Uuid::new_v4());
        let _listener = super::new_listener(&postfix).await.unwrap();
        let err = super::client::start_ipc_server(&postfix).unwrap_err();
        assert_eq!(
            err.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn test_is_valid_capture_frame_length_rejects_out_of_bounds_length() {
        assert!(!is_valid_capture_frame_length(ADDR_CAPTURE_FRAME + 16, 17));
    }

    #[test]
    fn test_is_valid_capture_frame_length_accepts_in_bounds_length() {
        assert!(is_valid_capture_frame_length(ADDR_CAPTURE_FRAME + 16, 16));
    }
}
