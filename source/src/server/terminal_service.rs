use super::*;
use hbb_common::{
    anyhow::{anyhow, Context, Result},
    compress,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
mod pty_io;

#[cfg(target_os = "windows")]
use super::terminal_helper::{
    configure_utf8_shell_command, create_named_pipe_server, encode_helper_message,
    encode_resize_message, is_helper_process_running, launch_terminal_helper_with_token,
    wait_for_pipe_connection, HelperProcessGuard, OwnedHandle, SendableHandle, WinCloseHandle,
    WinTerminateProcess, WinWaitForSingleObject, MSG_TYPE_DATA, PIPE_CONNECTION_TIMEOUT_MS,
    WIN_WAIT_OBJECT_0,
};

const MAX_OUTPUT_BUFFER_SIZE: usize = 1024 * 1024; // 1MB per terminal
const MAX_BUFFER_LINES: usize = 10000;
const MAX_SERVICES: usize = 100; // Maximum number of persistent terminal services
const SERVICE_IDLE_TIMEOUT: Duration = Duration::from_secs(3600); // 1 hour idle timeout
const SERVICE_CLEANUP_INTERVAL: Duration = Duration::from_secs(300);
// Bound the final drain if a descendant keeps the PTY open after shell exit.
const PTY_DRAIN_TIMEOUT: Duration = Duration::from_millis(150);
const CHANNEL_BUFFER_SIZE: usize = 500; // Channel buffer size. Max per-message size ~4KB (reader buffer), so worst case ~500*4KB ≈ 2MB/terminal. Increased from 100 to reduce data loss during disconnects.
const COMPRESS_THRESHOLD: usize = 512; // Compress terminal data larger than this
                                       // Default max bytes for reconnection buffer replay.
const DEFAULT_RECONNECT_BUFFER_BYTES: usize = 8 * 1024;
const MAX_SIGWINCH_PHASE_ATTEMPTS: u8 = 3; // Max attempts per SIGWINCH phase before giving up

/// Two-phase SIGWINCH trigger for TUI app redraw on reconnection.
///
/// Why two phases? A single resize-then-restore done back-to-back is too fast:
/// by the time the TUI app handles the asynchronous SIGWINCH signal and calls
/// `ioctl(TIOCGWINSZ)`, the PTY size has already been restored to the original.
/// ncurses sees no size change and skips the full redraw.
///
/// Splitting across two `read_outputs()` calls (~30ms apart) ensures the app
/// sees a real size change on each SIGWINCH, forcing a complete redraw.
#[derive(Debug, Clone)]
enum SigwinchPhase {
    /// No SIGWINCH needed.
    Idle,
    /// Phase 1: Resize PTY to temp dimensions (rows±1). The app handles SIGWINCH
    /// and redraws at the temporary size.
    TempResize { retries: u8 },
    /// Phase 2: Restore PTY to correct dimensions. The app handles SIGWINCH,
    /// detects the size change, and performs a full redraw at the correct size.
    Restore { retries: u8 },
}

/// Which resize to perform in the two-phase SIGWINCH sequence.
enum SigwinchAction {
    /// Phase 1: resize to temp dimensions (rows±1) to trigger SIGWINCH with a visible size change.
    TempResize,
    /// Phase 2: restore to correct dimensions to trigger SIGWINCH and force full redraw.
    Restore,
}

/// Session state machine for terminal streaming.
#[derive(Debug)]
enum SessionState {
    /// Session is closed, not streaming data to client.
    Closed,
    /// Session is active, streaming data to client.
    /// pending_buffer: historical buffer to send before real-time data (set on reconnection).
    /// sigwinch: two-phase SIGWINCH trigger state for TUI app redraw.
    Active {
        pending_buffer: Option<Vec<u8>>,
        sigwinch: SigwinchPhase,
    },
}

lazy_static::lazy_static! {
    static ref TERMINAL_SERVICES: Mutex<HashMap<String, Arc<Mutex<PersistentTerminalService>>>> =
        Mutex::new(HashMap::new());
    static ref TERMINAL_TASKS: Mutex<Vec<Box<dyn Child + Send + Sync>>> = Mutex::new(Vec::new());
}

/// Service metadata that is sent to clients
#[derive(Clone, Debug)]
pub struct ServiceMetadata {
    pub service_id: String,
    pub created_at: Instant,
    pub terminal_count: usize,
    pub is_persistent: bool,
}

/// Generate a new persistent service ID
pub fn generate_service_id() -> String {
    format!("ts_{}", uuid::Uuid::new_v4())
}

fn get_default_shell() -> String {
    #[cfg(target_os = "windows")]
    {
        // Use shared implementation from terminal_helper
        super::terminal_helper::get_default_shell()
    }
    #[cfg(not(target_os = "windows"))]
    {
        // First try the SHELL environment variable
        if let Ok(shell) = std::env::var("SHELL") {
            if !shell.is_empty() {
                return shell;
            }
        }

        // Check for common shells in order of preference
        let shells = ["/bin/bash", "/bin/zsh", "/bin/sh"];
        for shell in &shells {
            if std::path::Path::new(shell).exists() {
                return shell.to_string();
            }
        }

        // Final fallback to /bin/sh which should exist on all POSIX systems
        "/bin/sh".to_string()
    }
}

#[cfg(target_os = "macos")]
fn locale_value_is_utf8(value: &str) -> bool {
    let value = value.to_ascii_uppercase();
    value.contains("UTF-8") || value.contains("UTF8")
}

#[cfg(target_os = "macos")]
fn should_force_process_utf8_ctype() -> bool {
    if let Ok(value) = std::env::var("LC_ALL") {
        return !locale_value_is_utf8(&value);
    }
    if let Ok(value) = std::env::var("LC_CTYPE") {
        return !locale_value_is_utf8(&value);
    }
    if let Ok(value) = std::env::var("LANG") {
        return !locale_value_is_utf8(&value);
    }
    true
}

pub fn is_service_specified_user(service_id: &str) -> Option<bool> {
    get_service(service_id).map(|s| s.lock().unwrap().is_specified_user)
}

// The worker owns the registration even when a short connection ends
// before GenericService first calls its subscriber callback.
struct Subscription {
    id: String,
    service: Arc<Mutex<PersistentTerminalService>>,
    current: Arc<AtomicBool>,
}

impl Subscription {
    fn read_outputs(&self) -> Vec<TerminalResponse> {
        if !self.current.load(Ordering::Acquire) {
            return Vec::new();
        }
        TerminalServiceProxy::collect_outputs(&self.service, Some(&self.current))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut services = TERMINAL_SERVICES.lock().unwrap();
        let mut service = self.service.lock().unwrap();
        service
            .subscriptions
            .retain(|s| !Arc::ptr_eq(s, &self.current));
        if let Some(previous) = service.subscriptions.last() {
            previous.store(true, Ordering::Release);
        } else if !service.is_persistent {
            // self.service keeps the sessions alive until both locks are released.
            services.remove(&self.id);
        }
    }
}

fn subscribe(
    service_id: String,
    is_persistent: bool,
    is_specified_user: bool,
) -> Result<Subscription> {
    let mut services = TERMINAL_SERVICES.lock().unwrap();

    // Check service limit
    if !services.contains_key(&service_id) && services.len() >= MAX_SERVICES {
        return Err(anyhow!(
            "Maximum number of terminal services ({}) reached",
            MAX_SERVICES
        ));
    }

    let service = services
        .entry(service_id.clone())
        .or_insert_with(|| {
            log::info!(
                "Creating new terminal service: {} (persistent: {})",
                service_id,
                is_persistent
            );
            Arc::new(Mutex::new(PersistentTerminalService::new(
                service_id.clone(),
                is_persistent,
                is_specified_user,
            )))
        })
        .clone();

    let mut state = service.lock().unwrap();
    // A reconnect can overlap the previous connection's timeout. Only
    // the newest subscriber may take replay data and drain the shared PTY.
    if let Some(previous) = state.subscriptions.last() {
        previous.store(false, Ordering::Release);
    }
    let current = Arc::new(AtomicBool::new(true));
    state.subscriptions.push(current.clone());
    state.reset_status(is_persistent);
    drop(state);
    drop(services);
    ensure_cleanup_task();
    Ok(Subscription {
        id: service_id,
        service,
        current,
    })
}

/// An open PTY may still be running after its last viewer disconnects.
/// Treat a busy registry as active instead of blocking the maintenance IPC.
pub(crate) fn has_terminal_work() -> bool {
    let Ok(services) = TERMINAL_SERVICES.try_lock() else {
        return true;
    };
    services.values().any(|service| {
        service.try_lock().map_or(true, |state| {
            !state.sessions.is_empty() || !state.subscriptions.is_empty()
        })
    }) || TERMINAL_TASKS.try_lock().map_or(true, |tasks| !tasks.is_empty())
}

/// List all active terminal services
pub fn list_services() -> Vec<ServiceMetadata> {
    let services = TERMINAL_SERVICES.lock().unwrap().clone();
    services
        .iter()
        .filter_map(|(id, service)| {
            service.lock().ok().map(|svc| ServiceMetadata {
                service_id: id.clone(),
                created_at: svc.created_at,
                terminal_count: svc.sessions.len(),
                is_persistent: svc.is_persistent,
            })
        })
        .collect()
}

/// Get service by ID
pub fn get_service(service_id: &str) -> Option<Arc<Mutex<PersistentTerminalService>>> {
    let services = TERMINAL_SERVICES.lock().unwrap();
    services.get(service_id).cloned()
}

/// An attached terminal can legitimately have no keyboard input for hours.
pub fn cleanup_inactive_services() {
    // A detached persistent shell may exit while no worker polls it.
    // Hold retired sessions until both registry and service locks are released.
    let mut retired = Vec::new();
    TERMINAL_SERVICES.lock().unwrap().retain(|_, service| {
        let Ok(mut state) = service.try_lock() else {
            return true;
        };
        if !state.subscriptions.is_empty() {
            return true;
        }
        if state.sessions.is_empty() {
            return state.last_activity.elapsed() <= SERVICE_IDLE_TIMEOUT * 2;
        }
        state.sessions.retain(|_, session| {
            let Ok(mut terminal) = session.try_lock() else {
                return true;
            };
            if terminal.detached_exit_ready() {
                retired.push(session.clone());
                return false;
            }
            true
        });
        !state.sessions.is_empty()
    });
    drop(retired);
}

/// Add a child process to the zombie reaper
fn add_to_reaper(child: Box<dyn Child + Send + Sync>) {
    if let Ok(mut tasks) = TERMINAL_TASKS.lock() {
        tasks.push(child);
    }
}

/// Check and reap zombie terminal processes
fn check_zombie_terminals() {
    let mut tasks = match TERMINAL_TASKS.lock() {
        Ok(t) => t,
        Err(_) => return,
    };

    let mut i = 0;
    while i < tasks.len() {
        match tasks[i].try_wait() {
            Ok(Some(_)) => {
                // Process has exited, remove it
                log::info!("Process exited: {:?}", tasks[i].process_id());
                tasks.remove(i);
            }
            Ok(None) => {
                // Still running
                i += 1;
            }
            Err(err) => {
                // Error checking status, remove it
                log::info!(
                    "Process exited with error: {:?}, err: {err}",
                    tasks[i].process_id()
                );
                tasks.remove(i);
            }
        }
    }
}

/// Ensure the cleanup task is running
fn ensure_cleanup_task() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        std::thread::spawn(|| {
            let mut last_service_cleanup = Instant::now();
            loop {
                check_zombie_terminals();
                if last_service_cleanup.elapsed() > SERVICE_CLEANUP_INTERVAL {
                    cleanup_inactive_services();
                    last_service_cleanup = Instant::now();
                }

                std::thread::sleep(Duration::from_millis(100));
            }
        });
    });
}

#[cfg(target_os = "linux")]
pub fn get_terminal_session_count(include_zombie_tasks: bool) -> usize {
    let mut c = TERMINAL_SERVICES.lock().unwrap().len();
    if include_zombie_tasks {
        c += TERMINAL_TASKS.lock().unwrap().len();
    }
    c
}

/// User token wrapper for cross-module use.
///
/// # Design Note
/// On Windows, this type is defined in terminal_helper.rs and re-exported here.
/// On non-Windows platforms, it's defined here directly.
/// This design avoids circular dependencies while keeping the API consistent.
/// Both definitions MUST have identical public API (new, as_raw methods).
#[cfg(not(target_os = "windows"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserToken(pub usize);

#[cfg(not(target_os = "windows"))]
impl UserToken {
    pub fn new(handle: usize) -> Self {
        Self(handle)
    }

    pub fn as_raw(&self) -> usize {
        self.0
    }
}

#[cfg(target_os = "windows")]
pub use super::terminal_helper::UserToken;

pub type TerminalService = EmptyExtraFieldService;

pub fn get_service_name(source: VideoSource, idx: usize) -> String {
    format!("{}{}", source.service_name_prefix(), idx)
}

pub fn new(
    service_id: String,
    is_persistent: bool,
    user_token: Option<UserToken>,
) -> Result<GenericService> {
    let subscription = subscribe(service_id.clone(), is_persistent, user_token.is_some())?;
    let svc = TerminalService::new(service_id, false);
    GenericService::run(&svc, move |sp| run(sp, &subscription));
    Ok(svc.sp)
}

fn run(sp: TerminalService, subscription: &Subscription) -> ResultType<()> {
    while sp.ok() {
        let responses = subscription.read_outputs();
        for response in responses {
            let mut msg_out = Message::new();
            msg_out.set_terminal_response(response);
            sp.send(msg_out);
        }

        thread::sleep(Duration::from_millis(30)); // Read at ~33fps for responsive terminal
    }

    Ok(())
}

/// Output buffer for terminal session
struct OutputBuffer {
    lines: VecDeque<Vec<u8>>,
    total_size: usize,
    last_line_incomplete: bool,
}

impl OutputBuffer {
    fn new() -> Self {
        Self {
            lines: VecDeque::new(),
            total_size: 0,
            last_line_incomplete: false,
        }
    }

    fn append(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }

        // Handle incomplete lines
        let mut start = 0;
        if self.last_line_incomplete {
            if let Some(last_line) = self.lines.back_mut() {
                // Find first newline in new data
                if let Some(newline_pos) = data.iter().position(|&b| b == b'\n') {
                    last_line.extend_from_slice(&data[..=newline_pos]);
                    self.total_size += newline_pos + 1;
                    start = newline_pos + 1;
                    self.last_line_incomplete = false;
                } else {
                    // Still no newline, append all
                    last_line.extend_from_slice(data);
                    self.total_size += data.len();
                    start = data.len();
                }
            }
        }

        // Process remaining data
        let remaining = &data[start..];
        let ends_with_newline = remaining.last() == Some(&b'\n');

        // Split by lines
        let lines: Vec<&[u8]> = remaining.split(|&b| b == b'\n').collect();

        for (i, line) in lines.iter().enumerate() {
            if i == lines.len() - 1 && !ends_with_newline && !line.is_empty() {
                // Last line without newline
                self.last_line_incomplete = true;
            }

            if !line.is_empty() || i < lines.len() - 1 {
                let mut line_data = line.to_vec();
                if i < lines.len() - 1 || ends_with_newline {
                    line_data.push(b'\n');
                }

                self.total_size += line_data.len();
                self.lines.push_back(line_data);
            }
        }

        // Trim old data if buffer is too large
        while self.total_size > MAX_OUTPUT_BUFFER_SIZE || self.lines.len() > MAX_BUFFER_LINES {
            if self.lines.len() == 1 && self.last_line_incomplete {
                // Only an oversized line without newline is left: keep its newest half
                // instead of dropping it, so the copy happens once per half buffer.
                let line = &mut self.lines[0];
                line.drain(..line.len().saturating_sub(MAX_OUTPUT_BUFFER_SIZE / 2));
                self.total_size = line.len();
                break;
            }
            if let Some(removed) = self.lines.pop_front() {
                if removed.len() > self.total_size {
                    log::error!(
                        "OutputBuffer total_size underflow avoided: total_size={}, removed_len={}, lines_len={}",
                        self.total_size,
                        removed.len(),
                        self.lines.len()
                    );
                    self.total_size = self.lines.iter().map(|line| line.len()).sum();
                } else {
                    self.total_size -= removed.len();
                }
                if self.lines.is_empty() {
                    self.last_line_incomplete = false;
                }
            } else {
                log::error!(
                    "OutputBuffer trim invariant broken: total_size={}, lines_len=0",
                    self.total_size
                );
                self.total_size = 0;
                self.last_line_incomplete = false;
                break;
            }
        }
    }

    fn get_recent(&self, max_bytes: usize) -> Vec<u8> {
        if max_bytes == 0 {
            return Vec::new();
        }
        let mut chunks: Vec<&[u8]> = Vec::new();
        let mut size = 0;

        // Collect whole chunks from newest to oldest, preserving chronological continuity.
        // If the newest chunk alone exceeds max_bytes, take its tail (truncation may split
        // an ANSI escape, but the terminal will self-correct on subsequent output).
        for line in self.lines.iter().rev() {
            if size + line.len() > max_bytes {
                if size == 0 && line.len() > max_bytes {
                    // Single oversized chunk: take the tail to preserve the most recent content.
                    // Align offset forward to a UTF-8 char boundary so that downstream
                    // clients (e.g. Dart) that decode the payload as UTF-8 text don't
                    // encounter split code points. The protobuf bytes field itself allows
                    // arbitrary bytes; this is a best-effort mitigation for client-side decoding.
                    let mut offset = line.len() - max_bytes;
                    // Skip at most 3 continuation bytes (UTF-8 max 4-byte sequence).
                    // Prevents runaway skipping on non-UTF-8 binary data.
                    let mut skipped = 0u8;
                    while skipped < 3
                        && offset < line.len()
                        && (line[offset] & 0b1100_0000) == 0b1000_0000
                    {
                        offset += 1;
                        skipped += 1;
                    }
                    // If we skipped past all remaining bytes (degenerate data), drop the
                    // chunk entirely rather than emitting a slice that decodes poorly on the client.
                    if offset < line.len() {
                        chunks.push(&line[offset..]);
                        size = line.len() - offset;
                    }
                }
                break;
            }
            size += line.len();
            chunks.push(line);
        }

        // Reverse to restore chronological order and concatenate
        chunks.reverse();
        let mut result = Vec::with_capacity(size);
        for chunk in chunks {
            result.extend_from_slice(chunk);
        }

        result
    }
}

/// Find the largest prefix of `buf` that does not end in the middle of a UTF-8
/// code point. Invalid bytes are treated as complete so they can continue
/// downstream and be rendered with replacement characters if needed.
fn find_utf8_split_point(buf: &[u8]) -> usize {
    if buf.is_empty() {
        return 0;
    }

    let start = buf.len().saturating_sub(3);
    for i in (start..buf.len()).rev() {
        let b = buf[i];
        if b & 0x80 == 0 {
            return buf.len();
        }
        if b & 0xC0 == 0x80 {
            continue;
        }

        let seq_len = if b & 0xE0 == 0xC0 {
            2
        } else if b & 0xF0 == 0xE0 {
            3
        } else if b & 0xF8 == 0xF0 {
            4
        } else {
            return buf.len();
        };

        return if buf.len() - i >= seq_len {
            buf.len()
        } else {
            i
        };
    }

    buf.len()
}

// Terminal output currently follows a UTF-8 text model end to end: the service
// keeps replay buffers on UTF-8 boundaries, and Flutter decodes payload bytes as
// UTF-8 before writing to xterm. This accumulator only prevents splitting a
// trailing UTF-8 code point across PTY reads. Supporting non-UTF-8 terminals
// would need a separate design covering remote encoding detection, Flutter
// decoding, replay truncation, and input transcoding.
#[derive(Default)]
struct Utf8ChunkAccumulator {
    remainder: Vec<u8>,
}

impl Utf8ChunkAccumulator {
    fn push_chunk(&mut self, mut data: Vec<u8>) -> Option<Vec<u8>> {
        if data.is_empty() {
            return None;
        }

        let had_remainder = !self.remainder.is_empty();
        if had_remainder {
            let mut combined = std::mem::take(&mut self.remainder);
            combined.extend_from_slice(&data);
            data = combined;
        }

        let split = find_utf8_split_point(&data);
        if split == data.len() {
            return Some(data);
        }

        // Only hold back a candidate incomplete suffix when we have evidence that
        // the bytes before it are already UTF-8 text. If split is 0, the whole
        // read may be the start of a UTF-8 character, so keep it for the next read.
        if !had_remainder && split > 0 && std::str::from_utf8(&data[..split]).is_err() {
            return Some(data);
        }

        self.remainder = data.split_off(split);
        if data.is_empty() {
            None
        } else {
            Some(data)
        }
    }

    fn finish(&mut self) -> Option<Vec<u8>> {
        if self.remainder.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.remainder))
        }
    }
}

/// Try to send data through the output channel with rate-limited drop logging.
/// Returns `true` if the caller should break out of the read loop (channel disconnected).
fn try_send_output(
    output_tx: &mpsc::SyncSender<Vec<u8>>,
    data: Vec<u8>,
    terminal_id: i32,
    label: &str,
    drop_count: &mut u64,
    last_drop_warn: &mut Instant,
) -> bool {
    match output_tx.try_send(data) {
        Ok(_) => {
            if *drop_count > 0 {
                log::trace!(
                    "Terminal {}{} output channel recovered, dropped {} chunks since last report",
                    terminal_id,
                    label,
                    *drop_count
                );
                *drop_count = 0;
            }
            false
        }
        Err(mpsc::TrySendError::Full(_)) => {
            *drop_count += 1;
            if last_drop_warn.elapsed() >= Duration::from_secs(5) {
                log::trace!(
                    "Terminal {}{} output channel full, dropped {} chunks in last {:?}",
                    terminal_id,
                    label,
                    *drop_count,
                    last_drop_warn.elapsed()
                );
                *drop_count = 0;
                *last_drop_warn = Instant::now();
            }
            false
        }
        Err(mpsc::TrySendError::Disconnected(_)) => {
            log::debug!(
                "Terminal {}{} output channel disconnected",
                terminal_id,
                label
            );
            true
        }
    }
}

pub struct TerminalSession {
    pub created_at: Instant,
    last_activity: Instant,
    pty_master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + std::marker::Send + Sync>>,
    // A reaped shell can still have output in the PTY or the reader thread.
    child_exit: Option<(i32, Instant)>,
    #[cfg(unix)]
    stop_io: Option<std::os::unix::net::UnixStream>,
    input_tx: Option<SyncSender<Vec<u8>>>,
    // Channel for receiving output from the reader thread
    output_rx: Option<Receiver<Vec<u8>>>,
    exiting: Arc<AtomicBool>,
    // Thread handles
    reader_thread: Option<thread::JoinHandle<()>>,
    writer_thread: Option<thread::JoinHandle<()>>,
    output_buffer: OutputBuffer,
    title: String,
    pid: u32,
    rows: u16,
    cols: u16,
    // Session state machine for reconnection handling
    state: SessionState,
    // Helper mode: PTY is managed by helper process, communication via message protocol
    #[cfg(target_os = "windows")]
    is_helper_mode: bool,
    // Handle to helper process for termination when session closes
    #[cfg(target_os = "windows")]
    helper_process_handle: Option<SendableHandle>,
    #[cfg(any(target_os = "windows", test))]
    helper_exit_seen: Option<Instant>,
}

impl TerminalSession {
    fn new(terminal_id: i32, rows: u16, cols: u16) -> Self {
        Self {
            created_at: Instant::now(),
            last_activity: Instant::now(),
            pty_master: None,
            child: None,
            child_exit: None,
            #[cfg(unix)]
            stop_io: None,
            input_tx: None,
            output_rx: None,
            exiting: Arc::new(AtomicBool::new(false)),
            reader_thread: None,
            writer_thread: None,
            output_buffer: OutputBuffer::new(),
            title: format!("Terminal {}", terminal_id),
            pid: 0,
            rows,
            cols,
            state: SessionState::Closed,
            #[cfg(target_os = "windows")]
            is_helper_mode: false,
            #[cfg(target_os = "windows")]
            helper_process_handle: None,
            #[cfg(any(target_os = "windows", test))]
            helper_exit_seen: None,
        }
    }

    fn update_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    fn poll_child_exit(&mut self) -> Option<(i32, Instant)> {
        if let Some(child) = &mut self.child {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.child_exit = Some((status.exit_code() as i32, Instant::now()));
                    self.child = None;
                    // Stop the writer immediately. The direct reader drains until
                    // EOF or until stop() cancels its I/O and drops output_rx.
                    self.exiting.store(true, Ordering::Release);
                    self.input_tx = None;
                }
                Ok(None) => {}
                Err(e) => log::warn!("Terminal child {} wait error: {}", self.pid, e),
            }
        }
        self.child_exit
    }

    fn detached_exit_ready(&mut self) -> bool {
        #[cfg(target_os = "windows")]
        if self.is_helper_mode {
            // Only a signalled process handle proves exit. A quiet terminal
            // or a broken pipe alone says nothing about the shell's lifetime.
            let exited = self
                .helper_process_handle
                .as_ref()
                .is_some_and(|h| !is_helper_process_running(h.as_raw()));
            return self.helper_exit_ready(exited, Instant::now());
        }
        self.poll_child_exit().is_some()
    }

    #[cfg(any(target_os = "windows", test))]
    fn helper_exit_ready(&mut self, exited: bool, now: Instant) -> bool {
        if !exited || !self.reader_thread.as_ref().is_some_and(|r| r.is_finished()) {
            return false;
        }
        // Wake the writer, but leave the final output available for a reconnect
        // for one cleanup interval measured from observed exit, not last input.
        self.input_tx = None;
        let seen = self.helper_exit_seen.get_or_insert(now);
        now.saturating_duration_since(*seen) >= SERVICE_CLEANUP_INTERVAL
    }

    fn stop(&mut self) {
        self.state = SessionState::Closed;
        self.exiting.store(true, Ordering::Release);
        // Wake blocked reads and writes without injecting input, even when the
        // input queue is full or a foreground process has disabled echo.
        #[cfg(unix)]
        self.stop_io.take();
        self.input_tx = None;
        self.output_rx = None;

        #[cfg(target_os = "windows")]
        if let Some(helper) = self.helper_process_handle.take() {
            let handle = helper.as_raw();
            // SAFETY: the session took ownership of the helper handle at launch.
            unsafe {
                if WinWaitForSingleObject(handle, 100) != WIN_WAIT_OBJECT_0 {
                    let _ = WinTerminateProcess(handle, 0);
                }
                let _ = WinCloseHandle(handle);
            }
        }
        if let Some(mut child) = self.child.take() {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                if let Err(err) = child.kill() {
                    log::warn!("Terminal child termination failed: {err}");
                }
                add_to_reaper(child);
            }
        }
        // On Windows closing the pseudoconsole breaks its pipe reads.
        self.pty_master = None;
        for thread in [self.reader_thread.take(), self.writer_thread.take()]
            .into_iter()
            .flatten()
        {
            if thread.join().is_err() {
                log::warn!("Terminal I/O worker failed during shutdown");
            }
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // Ensure child process is properly handled when session is dropped
        self.stop();
    }
}

/// Persistent terminal service that can survive connection drops
pub struct PersistentTerminalService {
    service_id: String,
    subscriptions: Vec<Arc<AtomicBool>>,
    sessions: HashMap<i32, Arc<Mutex<TerminalSession>>>,
    pub created_at: Instant,
    last_activity: Instant,
    pub is_persistent: bool,
    needs_session_sync: bool,
    is_specified_user: bool,
}

impl PersistentTerminalService {
    pub fn new(service_id: String, is_persistent: bool, is_specified_user: bool) -> Self {
        Self {
            service_id,
            subscriptions: Vec::new(),
            sessions: HashMap::new(),
            created_at: Instant::now(),
            last_activity: Instant::now(),
            is_persistent,
            needs_session_sync: false,
            is_specified_user,
        }
    }

    fn update_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    /// Get list of terminal metadata
    pub fn list_terminals(&self) -> Vec<(i32, String, u32, Instant)> {
        self.sessions
            .iter()
            .map(|(id, session)| {
                let s = session.lock().unwrap();
                (*id, s.title.clone(), s.pid, s.created_at)
            })
            .collect()
    }

    /// Get buffered output for a terminal
    pub fn get_terminal_buffer(&self, terminal_id: i32, max_bytes: usize) -> Option<Vec<u8>> {
        self.sessions.get(&terminal_id).map(|session| {
            let session = session.lock().unwrap();
            session.output_buffer.get_recent(max_bytes)
        })
    }

    /// Get terminal info for recovery
    pub fn get_terminal_info(&self, terminal_id: i32) -> Option<(u16, u16, Vec<u8>)> {
        self.sessions.get(&terminal_id).map(|session| {
            let session = session.lock().unwrap();
            (
                session.rows,
                session.cols,
                session
                    .output_buffer
                    .get_recent(DEFAULT_RECONNECT_BUFFER_BYTES),
            )
        })
    }

    /// Check if service has active terminals
    pub fn has_active_terminals(&self) -> bool {
        !self.sessions.is_empty()
    }

    fn reset_status(&mut self, is_persistent: bool) {
        self.is_persistent = is_persistent;
        self.needs_session_sync = true;
        for session in self.sessions.values() {
            let mut session = session.lock().unwrap();
            session.state = SessionState::Closed;
        }
    }
}

pub struct TerminalServiceProxy {
    service_id: String,
    is_persistent: bool,
    #[cfg(target_os = "windows")]
    user_token: Option<UserToken>,
}

pub fn set_persistent(service_id: &str, is_persistent: bool) -> Result<()> {
    if let Some(service) = get_service(service_id) {
        service.lock().unwrap().is_persistent = is_persistent;
        Ok(())
    } else {
        Err(anyhow!("Service {} not found", service_id))
    }
}

impl TerminalServiceProxy {
    pub fn new(
        service_id: String,
        is_persistent: Option<bool>,
        _user_token: Option<UserToken>,
    ) -> Self {
        // Get persistence from the service if it exists
        let is_persistent = is_persistent.unwrap_or_else(|| {
            get_service(&service_id).is_some_and(|s| s.lock().unwrap().is_persistent)
        });
        TerminalServiceProxy {
            service_id,
            is_persistent,
            #[cfg(target_os = "windows")]
            user_token: _user_token,
        }
    }

    pub fn get_service_id(&self) -> &str {
        &self.service_id
    }

    pub fn handle_action(&mut self, action: &TerminalAction) -> Result<Option<TerminalResponse>> {
        let service = match get_service(&self.service_id) {
            Some(s) => s,
            // A tab can resize or close before its saved service has been reopened.
            None if action.has_resize() || action.has_close() => return Ok(None),
            None => {
                let mut response = TerminalResponse::new();
                let mut error = TerminalError::new();
                error.message = format!("Terminal service {} not found", self.service_id);
                response.set_error(error);
                return Ok(Some(response));
            }
        };
        service.lock().unwrap().update_activity();
        match &action.union {
            Some(terminal_action::Union::Open(open)) => {
                self.handle_open(&mut service.lock().unwrap(), open)
            }
            Some(terminal_action::Union::Resize(resize)) => {
                let session = service
                    .lock()
                    .unwrap()
                    .sessions
                    .get(&resize.terminal_id)
                    .cloned();
                self.handle_resize(session, resize)
            }
            Some(terminal_action::Union::Data(data)) => {
                let session = service
                    .lock()
                    .unwrap()
                    .sessions
                    .get(&data.terminal_id)
                    .cloned();
                self.handle_data(session, data)
            }
            Some(terminal_action::Union::Close(close)) => {
                self.handle_close(&mut service.lock().unwrap(), close)
            }
            _ => Ok(None),
        }
    }

    fn handle_open(
        &self,
        service: &mut PersistentTerminalService,
        open: &OpenTerminal,
    ) -> Result<Option<TerminalResponse>> {
        let mut response = TerminalResponse::new();

        // When the client requests a terminal_id that doesn't exist but there are
        // surviving persistent sessions, remap the lowest-ID session to the requested
        // terminal_id. This handles the case where _nextTerminalId resets to 1 on
        // reconnect but the server-side sessions have non-contiguous IDs (e.g. {2: htop}).
        //
        // The client's requested terminal_id may not match any surviving session ID
        // (e.g. _nextTerminalId incremented beyond the surviving IDs). This remap is a
        // one-time handle reassignment — only the first reconnect triggers it because
        // needs_session_sync is cleared afterward. Remaining sessions are communicated
        // back via `persistent_sessions` with their original server-side IDs.
        if !service.sessions.contains_key(&open.terminal_id)
            && service.needs_session_sync
            && !service.sessions.is_empty()
        {
            if let Some(&lowest_id) = service.sessions.keys().min() {
                log::info!(
                    "Remapping persistent session {} -> {} for reconnection",
                    lowest_id,
                    open.terminal_id
                );
                if let Some(session_arc) = service.sessions.remove(&lowest_id) {
                    service.sessions.insert(open.terminal_id, session_arc);
                }
            }
        }

        // Check if terminal already exists
        if let Some(session_arc) = service.sessions.get(&open.terminal_id) {
            // Reconnect to existing terminal
            let mut session = session_arc.lock().unwrap();
            // Directly enter Active state with pending replay for immediate streaming.
            // The replay combines output_buffer history and the channel backlog that was
            // already pending at reconnect time so the client can suppress stale xterm
            // query answers without requiring a protobuf schema change.
            // During disconnect, read_outputs() is not called; channel data can still be lost
            // if output_rx fills before reconnect drains it.
            let mut buffer = session
                .output_buffer
                .get_recent(DEFAULT_RECONNECT_BUFFER_BYTES);
            let mut reconnect_backlog = Vec::new();
            if let Some(output_rx) = &session.output_rx {
                // Cap reconnect-time drain so a chatty PTY cannot keep OpenTerminal
                // inside this loop indefinitely. Remaining output is drained by read_outputs().
                for _ in 0..CHANNEL_BUFFER_SIZE {
                    let Ok(data) = output_rx.try_recv() else {
                        break;
                    };
                    reconnect_backlog.push(data);
                }
            }
            let has_reconnect_backlog = !reconnect_backlog.is_empty();
            for data in reconnect_backlog {
                session.output_buffer.append(&data);
            }
            if has_reconnect_backlog {
                buffer = session
                    .output_buffer
                    .get_recent(DEFAULT_RECONNECT_BUFFER_BYTES);
            }
            let has_pending = !buffer.is_empty();
            session.state = SessionState::Active {
                pending_buffer: if has_pending { Some(buffer) } else { None },
                // Always trigger two-phase SIGWINCH on reconnect to force TUI app redraw,
                // regardless of whether there's pending buffer data. This avoids edge cases
                // where buffer is empty but a TUI app (top/htop) still needs a full redraw.
                sigwinch: SigwinchPhase::TempResize {
                    retries: MAX_SIGWINCH_PHASE_ATTEMPTS,
                },
            };
            let mut opened = TerminalOpened::new();
            opened.terminal_id = open.terminal_id;
            opened.success = true;
            opened.message = if has_pending {
                "Reconnected to existing terminal with pending output".to_string()
            } else {
                "Reconnected to existing terminal".to_string()
            };
            opened.pid = session.pid;
            opened.service_id = self.service_id.clone();
            opened.replay_terminal_output = has_pending;
            if service.needs_session_sync {
                if service.sessions.len() > 1 {
                    // No need to include the current terminal in the list.
                    // Because the `persistent_sessions` is used to restore the other sessions.
                    opened.persistent_sessions = service
                        .sessions
                        .keys()
                        .filter(|&id| *id != open.terminal_id)
                        .cloned()
                        .collect();
                }
                service.needs_session_sync = false;
            }
            response.set_opened(opened);

            return Ok(Some(response));
        }

        // Windows with user_token: use helper process to run shell as the logged-in user
        // This solves the ConPTY + CreateProcessAsUserW incompatibility issue where
        // vim, Claude Code, and other TUI applications hang when ConPTY is created
        // by SYSTEM service but shell runs as user via CreateProcessAsUserW.
        #[cfg(target_os = "windows")]
        if self.user_token.is_some() {
            return self.handle_open_with_helper(service, open);
        }

        // Create new terminal session
        log::info!(
            "Creating new terminal {} for service {}",
            open.terminal_id,
            service.service_id
        );
        let mut session =
            TerminalSession::new(open.terminal_id, open.rows as u16, open.cols as u16);

        let pty_size = PtySize {
            rows: open.rows as u16,
            cols: open.cols as u16,
            pixel_width: 0,
            pixel_height: 0,
        };

        log::debug!("Opening PTY with size: {}x{}", open.rows, open.cols);
        let pty_system = portable_pty::native_pty_system();
        let pty_pair = pty_system.openpty(pty_size).context("Failed to open PTY")?;

        // Use default shell for the platform
        let shell = get_default_shell();
        log::debug!("Using shell: {}", shell);

        #[allow(unused_mut)]
        let mut cmd = CommandBuilder::new(&shell);

        #[cfg(target_os = "windows")]
        configure_utf8_shell_command(&shell, &mut cmd);

        // macOS-specific terminal configuration
        // 1. Use login shell (-l) to load user's shell profile (~/.zprofile, ~/.bash_profile)
        //    This ensures PATH includes Homebrew paths (/opt/homebrew/bin, /usr/local/bin)
        // 2. Set TERM environment variable for proper terminal behavior
        //    This fixes issues with control sequences (e.g., Delete/Backspace keys)
        //    macOS terminfo uses hex naming: '78' = 'x' for xterm entries
        // Note: For Linux, `TERM` is set in src/platform/linux.rs try_start_server_()
        #[cfg(target_os = "macos")]
        {
            // Start as login shell to load user environment (PATH, etc.)
            cmd.arg("-l");
            log::debug!("Added -l flag for macOS login shell");

            let term = if std::path::Path::new("/usr/share/terminfo/78/xterm-256color").exists() {
                "xterm-256color"
            } else {
                "xterm"
            };
            cmd.env("TERM", term);
            log::debug!("Set TERM={} for macOS PTY", term);

            if should_force_process_utf8_ctype() {
                cmd.env_remove("LC_ALL");
                cmd.env("LC_CTYPE", "en_US.UTF-8");
                log::debug!("Set LC_CTYPE=en_US.UTF-8 for macOS PTY");
            }
        }

        // Note: On Windows with user_token, we use helper mode (handle_open_with_helper)
        // which is dispatched earlier in this function. This code path is only reached
        // when user_token is None (e.g., running directly as user, not as SYSTEM service).

        #[cfg(unix)]
        let (reader, writer) = {
            let fd = pty_pair
                .master
                .as_raw_fd()
                .context("PTY master has no descriptor")?;
            // SAFETY: pty_pair owns the master and PtyIo duplicates it before returning.
            let master = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
            let (stream, signal) = pty_io::PtyIo::new(master).context("Failed to open PTY I/O")?;
            session.stop_io = Some(signal);
            (stream.clone(), stream)
        };
        #[cfg(not(unix))]
        let (reader, writer) = (
            pty_pair
                .master
                .try_clone_reader()
                .context("Failed to get reader")?,
            pty_pair
                .master
                .take_writer()
                .context("Failed to get writer")?,
        );
        let child = pty_pair
            .slave
            .spawn_command(cmd)
            .context("Failed to spawn command")?;
        session.pid = child.process_id().unwrap_or_default();
        session.child = Some(child);
        // Keeping our own slave open prevents Unix readers from seeing EOF.
        drop(pty_pair.slave);
        session.pty_master = Some(pty_pair.master);

        // Create channels for input/output
        let (input_tx, input_rx) = mpsc::sync_channel::<Vec<u8>>(CHANNEL_BUFFER_SIZE);
        let (output_tx, output_rx) = mpsc::sync_channel::<Vec<u8>>(CHANNEL_BUFFER_SIZE);

        // Spawn writer thread
        let terminal_id = open.terminal_id;
        let stopping = session.exiting.clone();
        let writer_thread = thread::spawn(move || {
            let mut writer = writer;
            while let Ok(data) = input_rx.recv() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                if let Err(e) = writer.write_all(&data) {
                    if !stopping.load(Ordering::Acquire) {
                        log::error!("Terminal {} write error: {}", terminal_id, e);
                    }
                    break;
                }
                if let Err(e) = writer.flush() {
                    log::error!("Terminal {} flush error: {}", terminal_id, e);
                }
            }
            log::debug!("Terminal {} writer thread exiting", terminal_id);
        });

        // Spawn reader thread
        let terminal_id = open.terminal_id;
        let stopping = session.exiting.clone();
        let reader_thread = thread::spawn(move || {
            let mut reader = reader;
            let mut buf = vec![0u8; 4096];
            let mut utf8_chunks = Utf8ChunkAccumulator::default();
            let mut drop_count: u64 = 0;
            // Initialize to > 5s ago so the first drop triggers a warning immediately.
            let mut last_drop_warn = Instant::now() - Duration::from_secs(6);
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let Some(data) = utf8_chunks.push_chunk(buf[..n].to_vec()) else {
                            continue;
                        };
                        // Use try_send to avoid blocking the reader thread when channel is full.
                        // During disconnect, the run loop (sp.ok()) stops and read_outputs() is
                        // no longer called, so the channel won't be drained. Blocking send would
                        // deadlock the reader thread in that case.
                        // Note: data produced during disconnect may be lost if channel fills up,
                        // since output_buffer is only updated in read_outputs(). The buffer will
                        // contain history from before the disconnect, not data produced after it.
                        if try_send_output(
                            &output_tx,
                            data,
                            terminal_id,
                            "",
                            &mut drop_count,
                            &mut last_drop_warn,
                        ) {
                            break;
                        }
                    }

                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        stopping.store(true, Ordering::Release);
                        if e.kind() != std::io::ErrorKind::BrokenPipe {
                            log::error!("Terminal {} read error: {}", terminal_id, e);
                        }
                        break;
                    }
                }
            }
            // A closed ConPTY pipe can report BrokenPipe instead of Ok(0).
            if let Some(data) = utf8_chunks.finish() {
                let _ = try_send_output(
                    &output_tx,
                    data,
                    terminal_id,
                    "",
                    &mut drop_count,
                    &mut last_drop_warn,
                );
            }
            log::debug!("Terminal {} reader thread exiting", terminal_id);
        });

        session.input_tx = Some(input_tx);
        session.output_rx = Some(output_rx);
        session.reader_thread = Some(reader_thread);
        session.writer_thread = Some(writer_thread);
        session.state = SessionState::Active {
            pending_buffer: None,
            sigwinch: SigwinchPhase::Idle,
        };

        let mut opened = TerminalOpened::new();
        opened.terminal_id = open.terminal_id;
        opened.success = true;
        opened.message = "Terminal opened".to_string();
        opened.pid = session.pid;
        opened.service_id = service.service_id.clone();
        if service.needs_session_sync {
            if !service.sessions.is_empty() {
                opened.persistent_sessions = service.sessions.keys().cloned().collect();
            }
            service.needs_session_sync = false;
        }
        response.set_opened(opened);

        log::info!(
            "Terminal {} opened successfully with PID {}",
            open.terminal_id,
            session.pid
        );

        // Store the session
        service
            .sessions
            .insert(open.terminal_id, Arc::new(Mutex::new(session)));

        Ok(Some(response))
    }

    /// Windows-only: Open terminal using helper process pattern
    /// This solves the ConPTY + CreateProcessAsUserW incompatibility issue.
    /// The helper process runs as the logged-in user and creates ConPTY + shell,
    /// communicating with this service via named pipes.
    #[cfg(target_os = "windows")]
    fn handle_open_with_helper(
        &self,
        service: &mut PersistentTerminalService,
        open: &OpenTerminal,
    ) -> Result<Option<TerminalResponse>> {
        let mut response = TerminalResponse::new();

        log::info!(
            "Creating new terminal {} using helper process for service: {}",
            open.terminal_id,
            service.service_id
        );

        let mut session =
            TerminalSession::new(open.terminal_id, open.rows as u16, open.cols as u16);

        // Generate unique pipe names for this terminal
        let pipe_id = uuid::Uuid::new_v4();
        let input_pipe_name = format!(r"\\.\pipe\geodomdesk_term_in_{}", pipe_id);
        let output_pipe_name = format!(r"\\.\pipe\geodomdesk_term_out_{}", pipe_id);

        log::debug!(
            "Creating pipes: input={}, output={}",
            input_pipe_name,
            output_pipe_name
        );

        // Get user_token early - needed for both DACL creation and helper launch
        let user_token = self
            .user_token
            .ok_or_else(|| anyhow!("user_token is required for helper mode"))?;

        // Create pipes (server side, don't wait for connection yet)
        // input_pipe: service WRITES to this, helper READS from this
        // output_pipe: service READS from this, helper WRITES to this
        // Using OwnedHandle for RAII - handles are automatically closed on error
        // Pass user_token to create restricted DACL (only SYSTEM + user can access)
        let input_pipe_handle = OwnedHandle::new(create_named_pipe_server(
            &input_pipe_name,
            false,
            user_token,
        )?);
        let output_pipe_handle = OwnedHandle::new(create_named_pipe_server(
            &output_pipe_name,
            true,
            user_token,
        )?);

        let helper_process_info = launch_terminal_helper_with_token(
            user_token,
            &input_pipe_name,
            &output_pipe_name,
            open.terminal_id,
            open.rows as u16,
            open.cols as u16,
        )?;

        // Use HelperProcessGuard for RAII cleanup - terminates process on error
        // Unlike OwnedHandle which only closes the handle, this guard ensures
        // the helper process is terminated if pipe connection fails or other errors occur.
        let helper_process_guard =
            HelperProcessGuard::new(helper_process_info.handle, helper_process_info.pid);
        let helper_pid = helper_process_guard.pid();

        // Wait for helper to connect to pipes
        // If this fails, HelperProcessGuard will terminate the helper process
        let mut input_pipe = wait_for_pipe_connection(
            input_pipe_handle,
            &input_pipe_name,
            PIPE_CONNECTION_TIMEOUT_MS,
        )?;
        let mut output_pipe = wait_for_pipe_connection(
            output_pipe_handle,
            &output_pipe_name,
            PIPE_CONNECTION_TIMEOUT_MS,
        )?;

        // Check if helper process is still running after pipe connection
        // This provides early detection if helper crashed during startup
        if !is_helper_process_running(helper_process_guard.as_raw()) {
            return Err(anyhow!(
                "Helper process (PID {}) exited unexpectedly after pipe connection",
                helper_pid
            ));
        }

        // Disarm the guard and transfer ownership to session
        // From this point, the session is responsible for terminating the helper
        let helper_raw_handle = helper_process_guard.disarm();

        // Use helper process PID for session tracking
        // Note: This is the helper process PID, not the actual shell PID.
        // The real shell runs inside the helper process but its PID is not exposed here.
        // For process management (termination, status), the helper PID is what we need.
        session.pid = helper_pid;

        // Create channels for input/output (same as direct PTY mode)
        let (input_tx, input_rx) = mpsc::sync_channel::<Vec<u8>>(CHANNEL_BUFFER_SIZE);
        let (output_tx, output_rx) = mpsc::sync_channel::<Vec<u8>>(CHANNEL_BUFFER_SIZE);

        // Spawn writer thread: reads from channel, writes to input pipe
        let terminal_id = open.terminal_id;
        let stopping = session.exiting.clone();
        let writer_thread = thread::spawn(move || {
            while let Ok(data) = input_rx.recv() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                if let Err(e) = input_pipe.write_all(&data) {
                    log::error!("Terminal {} pipe write error: {}", terminal_id, e);
                    break;
                }
                if let Err(e) = input_pipe.flush() {
                    log::error!("Terminal {} pipe flush error: {}", terminal_id, e);
                }
            }
            log::debug!(
                "Terminal {} writer thread (helper mode) exiting",
                terminal_id
            );
        });

        // Spawn reader thread: reads from output pipe, sends to channel
        // Note: The output pipe was created with FILE_FLAG_OVERLAPPED for timeout support
        // during ConnectNamedPipe. However, once converted to a File handle, reads are
        // performed synchronously. The WouldBlock handling below is defensive but may
        // not be triggered in practice since File::read() blocks until data is available.
        let exiting = session.exiting.clone();
        let terminal_id = open.terminal_id;
        let reader_thread = thread::spawn(move || {
            let mut buf = vec![0u8; 4096];
            let mut utf8_chunks = Utf8ChunkAccumulator::default();
            let mut drop_count: u64 = 0;
            // Initialize to > 5s ago so the first drop triggers a warning immediately.
            let mut last_drop_warn = Instant::now() - Duration::from_secs(6);
            loop {
                match output_pipe.read(&mut buf) {
                    Ok(0) => {
                        if let Some(data) = utf8_chunks.finish() {
                            let _ = try_send_output(
                                &output_tx,
                                data,
                                terminal_id,
                                " (helper)",
                                &mut drop_count,
                                &mut last_drop_warn,
                            );
                        }
                        // EOF - helper process exited
                        log::debug!("Terminal {} helper output EOF", terminal_id);
                        break;
                    }
                    Ok(n) => {
                        if exiting.load(Ordering::SeqCst) {
                            break;
                        }
                        let Some(data) = utf8_chunks.push_chunk(buf[..n].to_vec()) else {
                            continue;
                        };
                        // Use try_send to avoid blocking the reader thread (same as direct PTY mode)
                        if try_send_output(
                            &output_tx,
                            data,
                            terminal_id,
                            " (helper)",
                            &mut drop_count,
                            &mut last_drop_warn,
                        ) {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        // Defensive: WouldBlock is unlikely with synchronous File::read(),
                        // but handle it gracefully just in case.
                        if exiting.load(Ordering::SeqCst) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => {
                        log::error!("Terminal {} pipe read error: {}", terminal_id, e);
                        break;
                    }
                }
            }
            log::debug!(
                "Terminal {} reader thread (helper mode) exiting",
                terminal_id
            );
        });

        // In helper mode, we don't have pty_pair or child - helper manages those
        session.pty_master = None;
        session.child = None;
        session.input_tx = Some(input_tx);
        session.output_rx = Some(output_rx);
        session.reader_thread = Some(reader_thread);
        session.writer_thread = Some(writer_thread);
        session.state = SessionState::Active {
            pending_buffer: None,
            sigwinch: SigwinchPhase::Idle,
        };
        session.is_helper_mode = true;
        session.helper_process_handle = Some(SendableHandle::new(helper_raw_handle));

        let mut opened = TerminalOpened::new();
        opened.terminal_id = open.terminal_id;
        opened.success = true;
        opened.message = "Terminal opened (helper mode)".to_string();
        opened.pid = session.pid;
        opened.service_id = service.service_id.clone();
        if service.needs_session_sync {
            if !service.sessions.is_empty() {
                opened.persistent_sessions = service.sessions.keys().cloned().collect();
            }
            service.needs_session_sync = false;
        }
        response.set_opened(opened);

        log::info!(
            "Terminal {} opened successfully using helper process (PID {})",
            open.terminal_id,
            session.pid
        );

        service
            .sessions
            .insert(open.terminal_id, Arc::new(Mutex::new(session)));

        Ok(Some(response))
    }

    fn handle_resize(
        &self,
        session: Option<Arc<Mutex<TerminalSession>>>,
        resize: &ResizeTerminal,
    ) -> Result<Option<TerminalResponse>> {
        if let Some(session_arc) = session {
            let mut session = session_arc.lock().unwrap();
            session.update_activity();
            session.rows = resize.rows as u16;
            session.cols = resize.cols as u16;

            // Note: we do NOT clear the sigwinch phase here. The server-side two-phase
            // SIGWINCH mechanism in read_outputs() is self-contained (temp resize → restore
            // across two polling cycles), so client resize is purely a dimension sync and
            // doesn't affect it.

            // Windows: handle helper mode vs direct PTY mode
            #[cfg(target_os = "windows")]
            {
                if session.is_helper_mode {
                    // Helper mode: send resize command via message protocol
                    if let Some(input_tx) = &session.input_tx {
                        let msg = encode_resize_message(resize.rows as u16, resize.cols as u16);
                        Self::queue_input(input_tx, msg)?;
                    } else {
                        log::warn!(
                            "Terminal {} is in helper mode but input_tx is None, cannot send resize",
                            resize.terminal_id
                        );
                    }
                } else {
                    // Direct PTY mode
                    Self::resize_pty(&session, resize)?;
                }
            }

            // Non-Windows: always direct PTY mode
            #[cfg(not(target_os = "windows"))]
            {
                Self::resize_pty(&session, resize)?;
            }
        }
        Ok(None)
    }

    /// Resize PTY directly (used for non-helper mode)
    fn resize_pty(session: &TerminalSession, resize: &ResizeTerminal) -> Result<()> {
        if let Some(master) = &session.pty_master {
            master.resize(PtySize {
                rows: resize.rows as u16,
                cols: resize.cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            })?;
        }
        Ok(())
    }

    fn queue_input(tx: &SyncSender<Vec<u8>>, data: Vec<u8>) -> Result<()> {
        // Never block the connection's event loop, which also handles disconnect.
        tx.try_send(data).map_err(|err| match err {
            mpsc::TrySendError::Full(_) => anyhow!("Terminal input queue is full"),
            mpsc::TrySendError::Disconnected(_) => anyhow!("Terminal input is closed"),
        })
    }

    fn handle_data(
        &self,
        session: Option<Arc<Mutex<TerminalSession>>>,
        data: &TerminalData,
    ) -> Result<Option<TerminalResponse>> {
        if let Some(session_arc) = session {
            let mut session = session_arc.lock().unwrap();
            session.update_activity();
            let input_tx = session
                .input_tx
                .as_ref()
                .context("Terminal input is closed")?;
            #[cfg(target_os = "windows")]
            let msg = if session.is_helper_mode {
                encode_helper_message(MSG_TYPE_DATA, &data.data)
            } else {
                data.data.to_vec()
            };
            #[cfg(not(target_os = "windows"))]
            let msg = data.data.to_vec();
            if let Err(err) = Self::queue_input(input_tx, msg) {
                // A later Enter must not submit an input line with missing bytes.
                session.input_tx = None;
                return Err(err);
            }
        }

        Ok(None)
    }

    fn handle_close(
        &self,
        service: &mut PersistentTerminalService,
        close: &CloseTerminal,
    ) -> Result<Option<TerminalResponse>> {
        let mut response = TerminalResponse::new();

        // Always close and remove the terminal
        if let Some(session_arc) = service.sessions.remove(&close.terminal_id) {
            let mut session = session_arc.lock().unwrap();
            let exit_code = if let Some((code, _)) = session.poll_child_exit() {
                code
            } else if let Some(mut child) = session.child.take() {
                child.kill()?;
                add_to_reaper(child);
                -1 // -1 indicates forced termination
            } else {
                0
            };

            let mut closed = TerminalClosed::new();
            closed.terminal_id = close.terminal_id;
            closed.exit_code = exit_code;
            response.set_closed(closed);
            Ok(Some(response))
        } else {
            Ok(None)
        }
    }

    /// Perform a single PTY resize as part of the two-phase SIGWINCH sequence.
    /// Returns true if the resize succeeded.
    ///
    /// Takes individual field references to avoid borrowing the entire TerminalSession,
    /// which would conflict with the mutable borrow of session.state in read_outputs().
    fn do_sigwinch_resize(
        terminal_id: i32,
        rows: u16,
        cols: u16,
        pty_master: &Option<Box<dyn MasterPty + Send>>,
        input_tx: &Option<SyncSender<Vec<u8>>>,
        _is_helper_mode: bool,
        action: &SigwinchAction,
    ) -> bool {
        // Skip if dimensions are not initialized (shouldn't happen on reconnect,
        // but guard against it to avoid resizing to nonsensical values).
        if rows == 0 || cols == 0 {
            return false;
        }

        let target_rows = match action {
            SigwinchAction::TempResize => {
                // For very small terminals (≤2 rows), subtracting 1 would result in an unusable
                // size (0 or 1 row), so we add 1 instead. Either direction triggers SIGWINCH.
                if rows > 2 {
                    rows.saturating_sub(1)
                } else {
                    rows.saturating_add(1)
                }
            }
            SigwinchAction::Restore => rows,
        };

        let phase_name = match action {
            SigwinchAction::TempResize => "temp resize",
            SigwinchAction::Restore => "restore",
        };

        #[cfg(target_os = "windows")]
        let use_helper = _is_helper_mode;
        #[cfg(not(target_os = "windows"))]
        let use_helper = false;

        if use_helper {
            #[cfg(target_os = "windows")]
            {
                let input_tx = match input_tx {
                    Some(tx) => tx,
                    None => return false,
                };
                let msg = encode_resize_message(target_rows, cols);
                if let Err(e) = input_tx.try_send(msg) {
                    log::warn!(
                        "Terminal {} SIGWINCH {} via helper failed: {}",
                        terminal_id,
                        phase_name,
                        e
                    );
                    return false;
                }
                true
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (input_tx, phase_name);
                false
            }
        } else if let Some(master) = pty_master {
            if let Err(e) = master.resize(PtySize {
                rows: target_rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            }) {
                log::warn!(
                    "Terminal {} SIGWINCH {} failed: {}",
                    terminal_id,
                    phase_name,
                    e
                );
                return false;
            }
            true
        } else {
            false
        }
    }

    /// Helper to create a TerminalResponse with optional compression.
    fn create_terminal_data_response(terminal_id: i32, data: Vec<u8>) -> TerminalResponse {
        let mut response = TerminalResponse::new();
        let mut terminal_data = TerminalData::new();
        terminal_data.terminal_id = terminal_id;

        if data.len() > COMPRESS_THRESHOLD {
            let compressed = compress::compress(&data);
            if compressed.len() < data.len() {
                terminal_data.data = bytes::Bytes::from(compressed);
                terminal_data.compressed = true;
            } else {
                terminal_data.data = bytes::Bytes::from(data);
            }
        } else {
            terminal_data.data = bytes::Bytes::from(data);
        }

        response.set_data(terminal_data);
        response
    }

    pub fn read_outputs(&self) -> Vec<TerminalResponse> {
        get_service(&self.service_id)
            .map(|service| Self::collect_outputs(&service, None))
            .unwrap_or_default()
    }

    fn collect_outputs(
        service: &Mutex<PersistentTerminalService>,
        current: Option<&AtomicBool>,
    ) -> Vec<TerminalResponse> {
        // Get session references with minimal service lock time
        let sessions: Vec<(i32, Arc<Mutex<TerminalSession>>)> = {
            let service = service.lock().unwrap();
            service
                .sessions
                .iter()
                .map(|(id, session)| (*id, session.clone()))
                .collect()
        };

        let mut responses = Vec::new();
        let mut closed_terminals = Vec::new();

        // Process each session with its own lock
        for (terminal_id, session_arc) in &sessions {
            let terminal_id = *terminal_id;
            // ConPTY releases its output pipe when the master is dropped.
            // Do that outside the session lock while the reader can still drain.
            let _closing_master;
            if let Ok(mut session) = session_arc.try_lock() {
                // A newer subscription may have reset this session since the snapshot.
                if current.is_some_and(|active| !active.load(Ordering::Acquire)) {
                    return Vec::new();
                }
                // A reconnect subscribes before OpenTerminal. Buffer the tail
                // until that request can replay it, then send the close last.
                if matches!(session.state, SessionState::Active { .. }) {
                    let reader_done = session
                        .reader_thread
                        .as_ref()
                        .is_some_and(|r| r.is_finished());
                    let close = if let Some((_, seen)) = session.poll_child_exit() {
                        // Do not cancel a read between the final PTY write and
                        // its delivery to output_rx. Never wait in the poller.
                        _closing_master = session.pty_master.take();
                        reader_done
                            || session.reader_thread.is_none()
                            || seen.elapsed() >= PTY_DRAIN_TIMEOUT
                    } else {
                        // A live Unix child may redirect all its descriptors.
                        // Only helper EOF or a failed reader can close on its own.
                        reader_done
                            && (session.child.is_none() || session.exiting.load(Ordering::Acquire))
                    };
                    if close {
                        closed_terminals.push((terminal_id, session_arc));
                    }
                }

                // Always drain the output channel regardless of session state.
                // When Active: data is sent to client. When Closed (within the same
                // connection): data is buffered in output_buffer for reconnection replay.
                // Note: during actual disconnect, the run loop exits and read_outputs()
                // is not called, so channel data produced after disconnect may be lost.
                let mut has_activity = false;
                let mut received_data = Vec::new();
                if let Some(output_rx) = &session.output_rx {
                    // A descendant can keep writing after shell exit. Drain at
                    // most a full queue per poll so other sessions still run.
                    for data in output_rx.try_iter().take(CHANNEL_BUFFER_SIZE) {
                        has_activity = true;
                        received_data.push(data);
                    }
                }

                // Update buffer (always buffer for reconnection support)
                for data in &received_data {
                    session.output_buffer.append(data);
                }

                // Skip sending responses if session is not Active.
                // Data is already buffered above and will be sent on next reconnection.
                // Use a scoped block to limit the mutable borrow of session.state,
                // so we can immutably borrow other session fields afterwards.
                let (replay_buffer, sigwinch_action) = {
                    let (pending_buffer, sigwinch) = match &mut session.state {
                        SessionState::Active {
                            pending_buffer,
                            sigwinch,
                        } => (pending_buffer, sigwinch),
                        _ => continue,
                    };

                    let replay_buffer = pending_buffer.take();

                    // Two-phase SIGWINCH: see SigwinchPhase doc comments for rationale.
                    // Each phase is a single PTY resize, spaced ~30ms apart by the polling
                    // interval, ensuring the TUI app sees a real size change on each signal.
                    let sigwinch_action = match sigwinch {
                        SigwinchPhase::TempResize { retries } => {
                            if *retries == 0 {
                                log::warn!(
                                    "Terminal {} SIGWINCH phase 1 (temp resize) failed after {} attempts, giving up",
                                    terminal_id, MAX_SIGWINCH_PHASE_ATTEMPTS
                                );
                                *sigwinch = SigwinchPhase::Idle;
                                None
                            } else {
                                *retries -= 1;
                                Some(SigwinchAction::TempResize)
                            }
                        }
                        SigwinchPhase::Restore { retries } => {
                            if *retries == 0 {
                                log::warn!(
                                    "Terminal {} SIGWINCH phase 2 (restore) failed after {} attempts, giving up",
                                    terminal_id, MAX_SIGWINCH_PHASE_ATTEMPTS
                                );
                                *sigwinch = SigwinchPhase::Idle;
                                None
                            } else {
                                *retries -= 1;
                                Some(SigwinchAction::Restore)
                            }
                        }
                        SigwinchPhase::Idle => None,
                    };
                    (replay_buffer, sigwinch_action)
                };

                if let Some(buffer) = replay_buffer {
                    if !buffer.is_empty() {
                        responses.push(Self::create_terminal_data_response(terminal_id, buffer));
                    }
                }

                if has_activity {
                    session.update_activity();
                }

                // Execute SIGWINCH resize outside the mutable borrow scope of session.state.
                if let Some(action) = sigwinch_action {
                    #[cfg(target_os = "windows")]
                    let is_helper = session.is_helper_mode;
                    #[cfg(not(target_os = "windows"))]
                    let is_helper = false;
                    let resize_ok = Self::do_sigwinch_resize(
                        terminal_id,
                        session.rows,
                        session.cols,
                        &session.pty_master,
                        &session.input_tx,
                        is_helper,
                        &action,
                    );
                    if let SessionState::Active { sigwinch, .. } = &mut session.state {
                        match action {
                            SigwinchAction::TempResize => {
                                if resize_ok {
                                    // Phase 1 succeeded — advance to phase 2 (restore).
                                    *sigwinch = SigwinchPhase::Restore {
                                        retries: MAX_SIGWINCH_PHASE_ATTEMPTS,
                                    };
                                }
                                // If failed, retries already decremented; will retry phase 1.
                            }
                            SigwinchAction::Restore => {
                                if resize_ok {
                                    // Phase 2 succeeded — SIGWINCH sequence complete.
                                    *sigwinch = SigwinchPhase::Idle;
                                }
                                // If failed, retries already decremented; will retry phase 2.
                            }
                        }
                    }
                }

                // Send real-time data after historical buffer
                for data in received_data {
                    responses.push(Self::create_terminal_data_response(terminal_id, data));
                }
            }
        }

        if !Self::retire_exited(service, current, &mut closed_terminals) {
            return Vec::new();
        }
        for (terminal_id, closed_session) in closed_terminals {
            let exit_code = closed_session
                .lock()
                .unwrap()
                .child_exit
                .map_or(0, |(code, _)| code);
            let mut response = TerminalResponse::new();
            let mut closed = TerminalClosed::new();
            closed.terminal_id = terminal_id;
            closed.exit_code = exit_code;
            response.set_closed(closed);
            responses.push(response);
        }

        responses
    }

    fn retire_exited(
        service: &Mutex<PersistentTerminalService>,
        current: Option<&AtomicBool>,
        exited: &mut Vec<(i32, &Arc<Mutex<TerminalSession>>)>,
    ) -> bool {
        let is_current = || current.map_or(true, |active| active.load(Ordering::Acquire));
        if exited.is_empty() {
            return is_current();
        }
        // A reconnect reuses the Arc. Check ownership under the same lock
        // as subscribe before committing any exits from this polling cycle.
        let mut owner = service.lock().unwrap();
        if !is_current() {
            return false;
        }
        // Removal commits the close exactly once. The snapshot keeps each
        // terminal alive until the service lock is released, even on ID reuse.
        exited.retain(|(id, session)| {
            if owner
                .sessions
                .get(id)
                .is_some_and(|s| Arc::ptr_eq(s, session))
            {
                owner.sessions.remove(id);
                true
            } else {
                false
            }
        });
        true
    }

    /// Forget a detached, non-persistent service. The worker unregisters
    /// its own subscription even if no proxy is constructed.
    pub fn on_disconnect(&self) {
        if self.is_persistent {
            return;
        }
        let mut services = TERMINAL_SERVICES.lock().unwrap();
        if services.get(&self.service_id).is_some_and(|svc| {
            let s = svc.lock().unwrap();
            s.subscriptions.is_empty() && !s.is_persistent
        }) {
            let retired = services.remove(&self.service_id);
            drop(services);
            drop(retired);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::service::Service;
    use super::{OutputBuffer, Utf8ChunkAccumulator, MAX_BUFFER_LINES};

    #[test]
    fn short_connection_and_overlapping_reconnect_release_exactly_one_subscription() {
        let id = super::generate_service_id();
        let first = super::new(id.clone(), false, None).unwrap();
        let second = super::new(id.clone(), false, None).unwrap();
        first.join();
        assert!(super::get_service(&id).is_some());
        second.join();
        assert!(super::get_service(&id).is_none());
    }

    #[test]
    fn detached_persistent_service_survives_until_last_nonpersistent_disconnect() {
        let id = super::generate_service_id();
        let first = super::new(id.clone(), true, None).unwrap();
        first.join();
        let existing = super::get_service(&id).unwrap();
        let second = super::new(id.clone(), false, None).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &existing,
            &super::get_service(&id).unwrap()
        ));
        second.join();
        assert!(super::get_service(&id).is_none());
    }

    fn add_session(owner: &super::Subscription, session: super::TerminalSession) {
        use std::sync::{Arc, Mutex};
        let mut service = owner.service.lock().unwrap();
        service.sessions.insert(1, Arc::new(Mutex::new(session)));
    }

    // Hold the final read back until the test has polled the exited process.
    fn delayed_reader() -> (super::TerminalSession, std::sync::mpsc::Sender<Vec<u8>>) {
        use std::{sync::mpsc, thread, time::Duration};

        let mut session = super::TerminalSession::new(1, 24, 80);
        session.state = super::SessionState::Active {
            pending_buffer: None,
            sigwinch: super::SigwinchPhase::Idle,
        };
        let (release, wait) = mpsc::channel();
        let (tx, rx) = mpsc::sync_channel(1);
        session.output_rx = Some(rx);
        session.reader_thread = Some(thread::spawn(move || {
            if let Ok(tail) = wait.recv_timeout(Duration::from_secs(3)) {
                let _ = tx.try_send(tail);
            }
        }));
        (session, release)
    }

    fn wait_for_reader(session: &super::TerminalSession) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let reader = session.reader_thread.as_ref().unwrap();
        while !reader.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn direct_child_exit_waits_for_reader_tail_and_keeps_status() {
        use std::{
            process::Command,
            sync::mpsc,
            thread,
            time::{Duration, Instant},
        };

        let owner = super::subscribe(super::generate_service_id(), false, false).unwrap();
        let mut child = Command::new("/bin/false").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        let (mut session, release) = delayed_reader();
        let (input, rx) = mpsc::sync_channel(1);
        session.child = Some(Box::new(child));
        session.input_tx = Some(input);
        add_session(&owner, session);
        let snapshot = owner.service.lock().unwrap().sessions[&1].clone();
        assert!(owner.read_outputs().is_empty());
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        release.send(b"tail".to_vec()).unwrap();
        wait_for_reader(&snapshot.lock().unwrap());
        let output = owner.read_outputs();
        assert_eq!(output.len(), 2);
        assert_eq!(&output[0].data().data[..], b"tail");
        assert_eq!(output[1].closed().terminal_id, 1);
        assert_eq!(output[1].closed().exit_code, 1);
        assert!(owner.read_outputs().is_empty());
    }

    #[test]
    fn inherited_pty_does_not_hold_exited_session_forever() {
        let owner = super::subscribe(super::generate_service_id(), false, false).unwrap();
        let (mut session, release) = delayed_reader();
        session.child_exit = Some((7, std::time::Instant::now() - super::PTY_DRAIN_TIMEOUT));
        add_session(&owner, session);
        let snapshot = owner.service.lock().unwrap().sessions[&1].clone();
        let output = owner.read_outputs();
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].closed().exit_code, 7);
        assert!(owner.service.lock().unwrap().sessions.is_empty());
        drop(release);
        drop(snapshot);
    }

    #[test]
    fn explicit_close_during_drain_preserves_status_and_closes_once() {
        let id = super::generate_service_id();
        let owner = super::subscribe(id.clone(), false, false).unwrap();
        let (mut session, release) = delayed_reader();
        session.child_exit = Some((9, std::time::Instant::now()));
        add_session(&owner, session);
        let snapshot = owner.service.lock().unwrap().sessions[&1].clone();
        let proxy = super::TerminalServiceProxy::new(id, Some(false), None);
        let mut close = super::CloseTerminal::new();
        close.terminal_id = 1;
        let response = proxy
            .handle_close(&mut owner.service.lock().unwrap(), &close)
            .unwrap()
            .unwrap();
        assert_eq!(response.closed().exit_code, 9);
        drop(release);
        drop(snapshot);
        assert!(owner.read_outputs().is_empty());
    }

    #[test]
    fn a_detached_shell_prevents_an_idle_update() {
        let id = super::generate_service_id();
        let owner = super::subscribe(id.clone(), true, false).unwrap();
        add_session(&owner, super::TerminalSession::new(1, 24, 80));
        drop(owner);
        let idle = crate::updater::has_no_active_conns();
        drop(super::subscribe(id, false, false).unwrap());
        assert!(!idle);
    }

    #[test]
    fn detached_helper_requires_exit_and_reader_completion_before_replay_grace() {
        use std::{sync::mpsc, thread, time::Instant};

        let now = Instant::now();
        let (input, _rx) = mpsc::sync_channel(1);
        let mut session = super::TerminalSession::new(1, 24, 80);
        session.input_tx = Some(input);
        let (done, wait) = mpsc::channel();
        session.reader_thread = Some(thread::spawn(move || {
            let _ = wait.recv();
        }));
        assert!(!session.helper_exit_ready(true, now));
        assert!(session.input_tx.is_some());
        done.send(()).unwrap();
        wait_for_reader(&session);
        let later = now + super::SERVICE_IDLE_TIMEOUT * 2;
        assert!(!session.helper_exit_ready(false, later));
        assert!(session.input_tx.is_some());
        assert!(!session.helper_exit_ready(true, later));
        assert!(session.input_tx.is_none());
        assert!(session.helper_exit_ready(true, later + super::SERVICE_CLEANUP_INTERVAL));
    }

    #[test]
    fn reconnect_replays_exited_terminal_tail_before_closed() {
        use std::{sync::mpsc, thread};

        let id = super::generate_service_id();
        let owner = super::subscribe(id.clone(), false, false).unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut session = super::TerminalSession::new(1, 24, 80);
        session.output_rx = Some(rx);
        session.reader_thread = Some(thread::spawn(move || {
            tx.send(b"tail".to_vec()).unwrap();
        }));
        wait_for_reader(&session);
        add_session(&owner, session);
        assert!(owner.read_outputs().is_empty());
        let proxy = super::TerminalServiceProxy::new(id, Some(false), None);
        let mut open = super::OpenTerminal::new();
        open.terminal_id = 1;
        let mut service = owner.service.lock().unwrap();
        assert!(service.sessions.contains_key(&1));
        proxy.handle_open(&mut service, &open).unwrap();
        drop(service);
        let output = owner.read_outputs();
        assert_eq!(output.len(), 2);
        assert_eq!(&output[0].data().data[..], b"tail");
        assert_eq!(output[1].closed().terminal_id, 1);
        assert!(owner.read_outputs().is_empty());
    }

    #[test]
    fn reconnect_between_exit_detection_and_removal_keeps_the_tail() {
        let id = super::generate_service_id();
        let old = super::subscribe(id.clone(), false, false).unwrap();
        let mut session = super::TerminalSession::new(1, 24, 80);
        session.state = super::SessionState::Active {
            pending_buffer: None,
            sigwinch: super::SigwinchPhase::Idle,
        };
        session.output_buffer.append(b"last line");
        session.reader_thread = Some(std::thread::spawn(|| {}));
        wait_for_reader(&session);
        add_session(&old, session);

        // Pause the old poll after it observed EOF and buffered the last bytes.
        let snapshot = old.service.lock().unwrap().sessions[&1].clone();
        let mut exits = vec![(1, &snapshot)];
        let new = super::subscribe(id.clone(), false, false).unwrap();
        assert!(!super::TerminalServiceProxy::retire_exited(
            &old.service,
            Some(&old.current),
            &mut exits,
        ));
        let proxy = super::TerminalServiceProxy::new(id, Some(false), None);
        let mut open = super::OpenTerminal::new();
        open.terminal_id = 1;
        let mut service = new.service.lock().unwrap();
        assert!(std::sync::Arc::ptr_eq(&service.sessions[&1], &snapshot));
        proxy.handle_open(&mut service, &open).unwrap();
        drop(service);

        assert!(old.read_outputs().is_empty());
        let output = new.read_outputs();
        assert_eq!(output.len(), 2);
        assert_eq!(&output[0].data().data[..], b"last line");
        assert_eq!(output[1].closed().terminal_id, 1);
        assert!(new.read_outputs().is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cleanup_reaps_a_detached_shell_only_after_exit() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };

        let id = super::generate_service_id();
        let owner = super::subscribe(id.clone(), true, false).unwrap();
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut session = super::TerminalSession::new(1, 24, 80);
        session.child = Some(Box::new(child));
        // The reader may see EOF before a redirected process actually exits.
        session.state = super::SessionState::Active {
            pending_buffer: None,
            sigwinch: super::SigwinchPhase::Idle,
        };
        session.reader_thread = Some(std::thread::spawn(|| {}));
        wait_for_reader(&session);
        add_session(&owner, session);
        assert!(owner.read_outputs().is_empty());
        drop(owner);
        super::cleanup_inactive_services();
        assert!(super::get_service(&id).is_some());

        drop(input);
        let deadline = Instant::now() + Duration::from_secs(3);
        while super::get_service(&id).is_some() {
            super::cleanup_inactive_services();
            assert!(Instant::now() < deadline, "exited shell retained");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn reconnect_resize_before_open_leaves_the_current_terminal_running() {
        let id = super::generate_service_id();
        let mut proxy = super::TerminalServiceProxy::new(id.clone(), Some(false), None);
        let mut action = super::TerminalAction::new();
        action.set_resize(super::ResizeTerminal {
            terminal_id: 1,
            rows: 30,
            cols: 90,
            ..Default::default()
        });
        assert!(proxy.handle_action(&action).unwrap().is_none());
        assert!(super::get_service(&id).is_none());

        let owner = super::subscribe(id, false, false).unwrap();
        let mut session = super::TerminalSession::new(1, 24, 80);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        session.output_rx = Some(rx);
        session.state = super::SessionState::Active {
            pending_buffer: None,
            sigwinch: super::SigwinchPhase::Idle,
        };
        add_session(&owner, session);
        assert!(proxy.handle_action(&action).unwrap().is_none());
        drop(proxy);
        tx.send(b"active".to_vec()).unwrap();
        assert_eq!(&owner.read_outputs()[0].data().data[..], b"active");
    }

    #[test]
    fn reconnect_owns_replay_and_live_output_until_it_disconnects() {
        use std::sync::mpsc;

        let id = super::generate_service_id();
        let old = super::subscribe(id.clone(), false, false).unwrap();
        let new = super::subscribe(id, false, false).unwrap();
        let (tx, rx) = mpsc::sync_channel(2);
        let mut session = super::TerminalSession::new(1, 24, 80);
        session.output_rx = Some(rx);
        session.state = super::SessionState::Active {
            pending_buffer: Some(b"replay".to_vec()),
            sigwinch: super::SigwinchPhase::Idle,
        };
        add_session(&new, session);
        tx.send(b"live".to_vec()).unwrap();
        assert!(old.read_outputs().is_empty());
        let output = new.read_outputs();
        assert_eq!(output.len(), 2);
        assert_eq!(&output[0].data().data[..], b"replay");
        assert_eq!(&output[1].data().data[..], b"live");
        drop(new);
        tx.send(b"next".to_vec()).unwrap();
        assert_eq!(&old.read_outputs()[0].data().data[..], b"next");
    }

    #[test]
    fn full_input_queue_reports_failure_without_appending_a_partial_line() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.send(b"pending".to_vec()).unwrap();
        let mut session = super::TerminalSession::new(1, 24, 80);
        assert!(super::TerminalServiceProxy::queue_input(&tx, vec![1]).is_err());
        session.input_tx = Some(tx);
        session.stop();
        assert_eq!(rx.recv().unwrap(), b"pending");
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn utf8_chunk_accumulator_buffers_leading_split_multibyte_output() {
        let mut chunker = Utf8ChunkAccumulator::default();

        assert!(chunker.push_chunk(vec![0xE4]).is_none());
        assert!(chunker.push_chunk(vec![0xB8]).is_none());
        assert_eq!(
            chunker.push_chunk(vec![0xAD]),
            Some("中".as_bytes().to_vec())
        );
        assert!(chunker.finish().is_none());
    }

    #[test]
    fn utf8_chunk_accumulator_flushes_incomplete_tail_on_finish() {
        let mut chunker = Utf8ChunkAccumulator::default();
        assert_eq!(chunker.push_chunk(vec![b'a', 0xE4]), Some(vec![b'a']));
        assert_eq!(chunker.finish(), Some(vec![0xE4]));
        assert!(chunker.finish().is_none());
    }

    #[test]
    fn output_buffer_trim_after_incomplete_merge_does_not_underflow() {
        let mut buffer = OutputBuffer::new();

        // Create an incomplete line first.
        buffer.append(b"hello");

        // Merge a large chunk that contains the first newline at the tail.
        // This exercises the "append to last incomplete line" branch.
        let mut large = vec![b'a'; 30_000];
        large.push(b'\n');
        buffer.append(&large);

        // Exceed MAX_BUFFER_LINES so trim pops the first large merged line.
        for _ in 0..=MAX_BUFFER_LINES {
            buffer.append(b"x\n");
        }

        let actual_size: usize = buffer.lines.iter().map(|line| line.len()).sum();
        assert_eq!(buffer.total_size, actual_size);
    }

    #[test]
    fn output_buffer_trims_output_without_newlines() {
        let mut buffer = OutputBuffer::new();

        let chunk = vec![b'a'; 4096];
        for _ in 0..(super::MAX_OUTPUT_BUFFER_SIZE / chunk.len()) {
            buffer.append(&chunk);
        }
        buffer.append(b"TAIL");

        assert!(buffer.get_recent(usize::MAX).len() <= super::MAX_OUTPUT_BUFFER_SIZE);
        assert_eq!(buffer.get_recent(4), b"TAIL");
    }
}
