#[cfg(not(target_os = "android"))]
use arboard::{ClipboardData, ClipboardFormat};
#[cfg(target_os = "linux")]
use arboard::{LinuxClipboardKind, SetExtLinux};
use hbb_common::{bail, log, ResultType};
use base::message_proto::*;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

pub const CLIPBOARD_NAME: &'static str = "clipboard";
#[cfg(feature = "unix-file-copy-paste")]
pub const FILE_CLIPBOARD_NAME: &'static str = "file-clipboard";
pub const CLIPBOARD_INTERVAL: u64 = 333;

pub const OPTION_ALLOW_SYNC_CLIPBOARD_BETWEEN_SESSIONS: &str =
    "allow-sync-clipboard-between-sessions";

#[cfg(all(feature = "flutter", not(any(target_os = "android", target_os = "ios"))))]
pub fn is_sync_clipboard_between_sessions_enabled() -> bool {
    hbb_common::config::option2bool(
        OPTION_ALLOW_SYNC_CLIPBOARD_BETWEEN_SESSIONS,
        &hbb_common::config::LocalConfig::get_option(OPTION_ALLOW_SYNC_CLIPBOARD_BETWEEN_SESSIONS),
    )
}

// This format is used to store the flag in the clipboard.
const RUSTDESK_CLIPBOARD_OWNER_FORMAT: &'static str = "dyn.com.rustdesk.owner";

// Add special format for Excel XML Spreadsheet
const CLIPBOARD_FORMAT_EXCEL_XML_SPREADSHEET: &'static str = "XML Spreadsheet";

#[cfg(not(target_os = "android"))]
lazy_static::lazy_static! {
    static ref ARBOARD_MTX: Arc<Mutex<()>> = Arc::new(Mutex::new(()));
    // For updating in server and getting content in cm.
    // Clipboard on Linux is "server--clients" mode.
    // The clipboard content is owned by the server and passed to the clients when requested.
    // Plain text is the only exception, it does not require the server to be present.
    static ref CLIPBOARD_CTX: Arc<Mutex<Option<ClipboardContext>>> = Arc::new(Mutex::new(None));
}

#[cfg(not(target_os = "android"))]
const CLIPBOARD_GET_MAX_RETRY: usize = 3;
#[cfg(not(target_os = "android"))]
const CLIPBOARD_GET_RETRY_INTERVAL_DUR: Duration = Duration::from_millis(33);

#[cfg(not(target_os = "android"))]
mod writes {
    use super::ClipboardSide;
    use std::{
        collections::VecDeque,
        sync::{Arc, Condvar, Mutex, Weak},
        time::Duration,
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Slot {
        Content(ClipboardSide),
        #[cfg(feature = "unix-file-copy-paste")]
        Files(ClipboardSide),
        #[cfg(feature = "unix-file-copy-paste")]
        Clear(ClipboardSide),
    }

    // The connection owns the only strong reference. Revocation never waits
    // for a decode or OS call, and re-enabling cannot revive an old write.
    #[derive(Default)]
    pub(crate) struct ClipboardWrites(Option<Arc<()>>);

    impl ClipboardWrites {
        pub(crate) fn ticket(&mut self) -> Weak<()> {
            Arc::downgrade(self.0.get_or_insert_with(Default::default))
        }

        pub(crate) fn revoke(&mut self) {
            self.0 = None;
        }
    }

    #[derive(Default)]
    pub(super) struct Ticket(Option<Weak<()>>);

    impl Ticket {
        pub(super) fn remote(owner: Weak<()>) -> Self {
            Self(Some(owner))
        }

        fn valid(&self) -> bool {
            self.0.as_ref().map_or(true, |owner| owner.strong_count() != 0)
        }
    }

    type Job = Box<dyn FnOnce() + Send>;

    #[derive(Default)]
    struct State {
        running: bool,
        active: Option<(Slot, Ticket)>,
        pending: VecDeque<(Slot, Ticket, Job)>,
    }

    #[derive(Default)]
    pub(super) struct Writer {
        state: Mutex<State>,
        wake: Condvar,
    }

    impl Writer {
        // Keep the latest batch per slot, moving replacements behind older
        // operations from other slots. Never wait for decoding or OS writes.
        pub(super) fn submit(&'static self, slot: Slot, job: impl FnOnce() + Send + 'static) {
            self.submit_checked(slot, Ticket::default(), job);
        }

        pub(super) fn submit_checked(
            &'static self,
            slot: Slot,
            ticket: Ticket,
            job: impl FnOnce() + Send + 'static,
        ) {
            let mut state = self.state.lock().unwrap();
            if !ticket.valid() {
                return;
            }
            if !state.running {
                std::thread::spawn(move || self.run());
                state.running = true;
            }
            if state.active.as_ref().is_some_and(|(key, _)| *key == slot) {
                state.active = None;
            }
            let old = state
                .pending
                .iter()
                .position(|(key, ..)| *key == slot)
                .and_then(|i| state.pending.remove(i));
            state.pending.push_back((slot, ticket, Box::new(job)));
            self.wake.notify_one();
            drop(state);
            drop(old);
        }

        // Only the worker calls this, after taking the clipboard lock.
        pub(super) fn is_current(&self) -> bool {
            self.state
                .lock()
                .unwrap()
                .active
                .as_ref()
                .is_some_and(|(_, ticket)| ticket.valid())
        }

        #[cfg(target_os = "linux")]
        pub(super) fn cancel(&self, matches: impl Fn(Slot) -> bool) {
            let mut state = self.state.lock().unwrap();
            if state.active.as_ref().is_some_and(|(slot, _)| matches(*slot)) {
                state.active = None;
            }
            state.pending.retain(|(slot, ..)| !matches(*slot));
        }

        fn run(&self) {
            loop {
                let mut state = self.state.lock().unwrap();
                state.active = None;
                while state.pending.is_empty() {
                    let (guard, timeout) = self
                        .wake
                        .wait_timeout(state, Duration::from_secs(2))
                        .unwrap();
                    state = guard;
                    if timeout.timed_out() && state.pending.is_empty() {
                        // Retire under the same lock as submit so no job is stranded.
                        state.running = false;
                        #[cfg(test)]
                        self.wake.notify_all();
                        return;
                    }
                }
                let (slot, ticket, job) = state.pending.pop_front().unwrap();
                if !ticket.valid() {
                    drop(state);
                    continue;
                }
                state.active = Some((slot, ticket));
                drop(state);
                job();
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{ClipboardSide::*, Slot::*, *};
        use std::sync::{mpsc::channel, OnceLock};

        const LIMIT: Duration = Duration::from_secs(6);

        #[test]
        fn revocation_during_decode_is_scoped_to_the_session_and_round() {
            static QUEUE: OnceLock<Writer> = OnceLock::new();
            let writer = QUEUE.get_or_init(Writer::default);
            let mut client = ClipboardWrites::default();
            let mut host = ClipboardWrites::default();
            let (started, decoding) = channel();
            let (release, blocked) = channel();
            let (write, written) = channel();
            let first = write.clone();
            writer.submit_checked(Content(Client), Ticket::remote(client.ticket()), move || {
                started.send(()).unwrap();
                blocked.recv_timeout(LIMIT).unwrap();
                if writer.is_current() {
                    first.send(1).unwrap();
                }
            });
            decoding.recv_timeout(LIMIT).unwrap();
            let old = client.ticket();
            client.revoke();
            let current = client.ticket();
            let host_write = write.clone();
            writer.submit_checked(Content(Host), Ticket::remote(host.ticket()), move || {
                host_write.send(2).unwrap();
            });
            release.send(()).unwrap();
            assert_eq!(written.recv_timeout(LIMIT).unwrap(), 2);
            // A late callback from the previous round must not replace the
            // current client's work or a local screenshot in the same slot.
            let next = write.clone();
            writer.submit_checked(Content(Client), Ticket::remote(current), move || {
                next.send(3).unwrap();
            });
            assert_eq!(written.recv_timeout(LIMIT).unwrap(), 3);
            let local = write.clone();
            writer.submit(Content(Client), move || local.send(4).unwrap());
            client.revoke();
            writer.submit_checked(Content(Client), Ticket::remote(old), move || {
                write.send(5).unwrap();
            });
            assert_eq!(written.recv_timeout(LIMIT).unwrap(), 4);
            assert!(written.recv_timeout(LIMIT).is_err());
        }

        #[test]
        fn slow_decode_does_not_block_or_overwrite_a_later_batch() {
            static QUEUE: OnceLock<Writer> = OnceLock::new();
            let writer = QUEUE.get_or_init(Writer::default);
            let (started, decoding) = channel();
            let (release, blocked) = channel();
            let (write, written) = channel();
            let first = write.clone();
            writer.submit(Content(Client), move || {
                started.send(std::thread::current().id()).unwrap();
                blocked.recv_timeout(LIMIT).unwrap();
                if writer.is_current() {
                    first.send((0, std::thread::current().id())).unwrap();
                }
            });
            let worker = decoding.recv_timeout(LIMIT).unwrap();
            for n in 1..=100 {
                let write = write.clone();
                let side = if n % 2 == 0 { Client } else { Host };
                writer.submit(Content(side), move || {
                    write.send((n, std::thread::current().id())).unwrap();
                });
            }
            assert_eq!(writer.state.lock().unwrap().pending.len(), 2);
            release.send(()).unwrap();
            assert_eq!(written.recv_timeout(LIMIT).unwrap(), (99, worker));
            assert_eq!(written.recv_timeout(LIMIT).unwrap(), (100, worker));

            let (state, _) = writer.wake
                .wait_timeout_while(writer.state.lock().unwrap(), LIMIT, |s| s.running)
                .unwrap();
            assert!(!state.running);
            drop(state);
            writer.submit(Content(Client), move || {
                write.send((101, std::thread::current().id())).unwrap();
            });
            assert_eq!(written.recv_timeout(LIMIT).unwrap().0, 101);
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn synchronous_paste_retires_decoding_and_pending_content() {
            static QUEUE: OnceLock<Writer> = OnceLock::new();
            let writer = QUEUE.get_or_init(Writer::default);
            let (started, decoding) = channel();
            let (release, blocked) = channel();
            let (write, written) = channel();
            let first = write.clone();
            writer.submit(Content(Client), move || {
                started.send(()).unwrap();
                blocked.recv_timeout(LIMIT).unwrap();
                if writer.is_current() {
                    first.send(1).unwrap();
                }
            });
            decoding.recv_timeout(LIMIT).unwrap();
            let second = write.clone();
            writer.submit(Content(Host), move || second.send(2).unwrap());
            writer.cancel(|key| matches!(key, Content(_)));
            writer.submit(Content(Client), move || write.send(3).unwrap());
            release.send(()).unwrap();
            assert_eq!(written.recv_timeout(LIMIT).unwrap(), 3);
        }
    }
}

#[cfg(not(target_os = "android"))]
use writes::Slot;
#[cfg(not(target_os = "android"))]
pub(crate) use writes::ClipboardWrites;
#[cfg(not(target_os = "android"))]
lazy_static::lazy_static! {
    static ref WRITER: writes::Writer = Default::default();
}

#[cfg(not(target_os = "android"))]
fn valid_rgba_dimensions(width: i32, height: i32, data_len: usize) -> Option<(usize, usize)> {
    let width = usize::try_from(width).ok()?;
    let height = usize::try_from(height).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let expected_len = width.checked_mul(height)?.checked_mul(4)?;
    (data_len == expected_len).then_some((width, height))
}

#[cfg(not(target_os = "android"))]
const SUPPORTED_FORMATS: &[ClipboardFormat] = &[
    ClipboardFormat::Text,
    ClipboardFormat::Html,
    ClipboardFormat::Rtf,
    ClipboardFormat::ImageRgba,
    ClipboardFormat::ImagePng,
    ClipboardFormat::ImageSvg,
    #[cfg(feature = "unix-file-copy-paste")]
    ClipboardFormat::FileUrl,
    ClipboardFormat::Special(CLIPBOARD_FORMAT_EXCEL_XML_SPREADSHEET),
    ClipboardFormat::Special(RUSTDESK_CLIPBOARD_OWNER_FORMAT),
];

#[cfg(not(target_os = "android"))]
pub fn check_clipboard(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<Message> {
    let (msg, _) = read_clipboard_message(ctx, side, force)?;
    Some(msg)
}

#[cfg(target_os = "linux")]
pub fn peek_clipboard(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<Message> {
    let (msg, _) = read_clipboard_message(ctx, side, force)?;
    Some(msg)
}

#[cfg(not(target_os = "android"))]
fn read_clipboard_message(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<(Message, MultiClipboards)> {
    if ctx.is_none() {
        *ctx = ClipboardContext::new().ok();
    }
    let ctx2 = ctx.as_mut()?;
    match ctx2.get(side, force) {
        Ok(content) => {
            if !content.is_empty() {
                let mut msg = Message::new();
                let clipboards = proto::create_multi_clipboards(content);
                msg.set_multi_clipboards(clipboards.clone());
                return Some((msg, clipboards));
            }
        }
        Err(e) => {
            log::error!("Failed to get clipboard content. {}", e);
        }
    }
    None
}

#[cfg(all(feature = "unix-file-copy-paste", target_os = "macos"))]
pub fn is_file_url_set_by_rustdesk(url: &Vec<String>) -> bool {
    if url.len() != 1 {
        return false;
    }
    url.iter()
        .next()
        .map(|s| {
            for prefix in &["file:///tmp/.rustdesk_", "//tmp/.rustdesk_"] {
                if s.starts_with(prefix) {
                    return s[prefix.len()..].parse::<uuid::Uuid>().is_ok();
                }
            }
            false
        })
        .unwrap_or(false)
}

#[cfg(feature = "unix-file-copy-paste")]
pub fn check_clipboard_files(
    ctx: &mut Option<ClipboardContext>,
    side: ClipboardSide,
    force: bool,
) -> Option<Vec<String>> {
    if ctx.is_none() {
        *ctx = ClipboardContext::new().ok();
    }
    let ctx2 = ctx.as_mut()?;
    match ctx2.get_files(side, force) {
        Ok(Some(urls)) => {
            if !urls.is_empty() {
                return Some(urls);
            }
        }
        Err(e) => {
            log::error!("Failed to get clipboard file urls. {}", e);
        }
        _ => {}
    }
    None
}

#[cfg(all(target_os = "linux", feature = "unix-file-copy-paste"))]
static FILE_UPDATES: [Mutex<()>; 2] = [Mutex::new(()), Mutex::new(())];

#[cfg(all(target_os = "linux", feature = "unix-file-copy-paste"))]
pub fn update_clipboard_files(format_data: Vec<u8>, side: ClipboardSide, conn_id: i32) {
    use clipboard::platform::unix::fuse;
    // Serialize FUSE selection and queue changes per side, never OS calls.
    let _selection = FILE_UPDATES[side as usize].lock().unwrap();
    match fuse::format_data_response_to_urls(side == ClipboardSide::Client, format_data, conn_id) {
        Ok(files) => {
            WRITER.cancel(|key| key == Slot::Clear(side) || key == Slot::Files(side));
            if !files.is_empty() {
                WRITER.submit(Slot::Files(side), move || {
                    do_update_clipboard_(vec![ClipboardData::FileUrl(files)], side);
                });
            }
        }
        Err(e) => log::error!("failed to parse file descriptors: {:?}", e),
    }
}

#[cfg(feature = "unix-file-copy-paste")]
pub fn try_empty_clipboard_files(side: ClipboardSide, conn_id: i32) {
    #[cfg(target_os = "linux")]
    let _selection = FILE_UPDATES[side as usize].lock().unwrap();
    #[cfg(target_os = "linux")]
    {
        // FUSE checks the connection ID against its own file table. Clear
        // before unmounting, but leave OS reads and writes to the worker.
        let cleared = clipboard::platform::unix::fuse::empty_local_files(
            side == ClipboardSide::Client,
            conn_id,
        );
        if cleared || conn_id == 0 {
            WRITER.cancel(|key| key == Slot::Files(side));
        }
        if !cleared {
            return;
        }
    }
    WRITER.submit(Slot::Clear(side), move || {
        if let Err(e) = empty_clipboard_files(side, conn_id) {
            log::error!("Failed to empty clipboard files: {}", e);
        }
    });
}

#[cfg(feature = "unix-file-copy-paste")]
fn empty_clipboard_files(side: ClipboardSide, _conn_id: i32) -> ResultType<()> {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if !WRITER.is_current() {
        return Ok(());
    }
    if ctx.is_none() {
        match ClipboardContext::new() {
            Ok(x) => {
                *ctx = Some(x);
            }
            Err(e) => {
                log::error!("Failed to create clipboard context: {}", e);
                bail!("Failed to create clipboard context: {}", e);
            }
        }
    }
    if let Some(ctx) = ctx.as_mut() {
        ctx.try_empty_clipboard_files(side);
        #[cfg(target_os = "macos")]
        {
            // No need to make sure the context is enabled.
            clipboard::ContextSend::proc(|context| -> ResultType<()> {
                if !context.empty_clipboard(_conn_id)? {
                    bail!("Failed to empty clipboard files for conn_id {}", _conn_id);
                }
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn try_empty_clipboard_files(side: ClipboardSide, conn_id: i32) {
    log::debug!("try to empty {} cliprdr for conn_id {}", side, conn_id);
    let _ = clipboard::ContextSend::proc(|context| -> ResultType<()> {
        context.empty_clipboard(conn_id)?;
        Ok(())
    });
}

#[cfg(target_os = "windows")]
pub fn check_clipboard_cm() -> ResultType<MultiClipboards> {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if ctx.is_none() {
        match ClipboardContext::new() {
            Ok(x) => {
                *ctx = Some(x);
            }
            Err(e) => {
                hbb_common::bail!("Failed to create clipboard context: {}", e);
            }
        }
    }
    if let Some(ctx) = ctx.as_mut() {
        let content = ctx.get(ClipboardSide::Host, false)?;
        let clipboards = proto::create_multi_clipboards(content);
        Ok(clipboards)
    } else {
        hbb_common::bail!("Failed to create clipboard context");
    }
}

#[cfg(not(target_os = "android"))]
fn update_clipboard_(multi_clipboards: Vec<Clipboard>, side: ClipboardSide) {
    let to_update_data = proto::from_multi_clipboards(multi_clipboards);
    if to_update_data.is_empty() {
        return;
    }
    do_update_clipboard_(to_update_data, side);
}

#[cfg(not(target_os = "android"))]
fn do_update_clipboard_(mut to_update_data: Vec<ClipboardData>, side: ClipboardSide) {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if !WRITER.is_current() {
        return;
    }
    if ctx.is_none() {
        match ClipboardContext::new() {
            Ok(x) => {
                *ctx = Some(x);
            }
            Err(e) => {
                log::error!("Failed to create clipboard context: {}", e);
                return;
            }
        }
    }
    if let Some(ctx) = ctx.as_mut() {
        to_update_data = append_owner_marker(to_update_data, side);
        // Opening the clipboard and waiting for a local read can both take
        // time. Check the ticket again immediately before the OS write.
        let _lock = ARBOARD_MTX.lock().unwrap();
        if !WRITER.is_current() {
            return;
        }
        if let Err(e) = ctx.inner.set_formats(&to_update_data) {
            log::debug!("Failed to set clipboard: {}", e);
        } else {
            log::debug!("{} updated on {}", CLIPBOARD_NAME, side);
        }
    }
}

#[cfg(not(target_os = "android"))]
fn append_owner_marker(mut data: Vec<ClipboardData>, side: ClipboardSide) -> Vec<ClipboardData> {
    let marker = ClipboardData::Special((
        RUSTDESK_CLIPBOARD_OWNER_FORMAT.to_owned(),
        side.get_owner_data(),
    ));
    // The Windows setter stops at the first format it fails to write, so a marker placed
    // last can be skipped, leaving content RustDesk no longer recognizes as its own.
    #[cfg(target_os = "windows")]
    data.insert(0, marker);
    #[cfg(not(target_os = "windows"))]
    data.push(marker);
    data
}

#[cfg(target_os = "linux")]
pub fn set_text_clipboard_with_owner_sync(text: &str, side: ClipboardSide) -> ResultType<()> {
    let mut ctx = CLIPBOARD_CTX.lock().unwrap();
    if ctx.is_none() {
        *ctx = Some(ClipboardContext::new()?);
    }
    let clipboard_ctx = match ctx.as_mut() {
        Some(ctx) => ctx,
        None => bail!("Failed to create clipboard context"),
    };
    let data = append_owner_marker(vec![ClipboardData::Text(text.to_owned())], side);
    clipboard_ctx.set_with_owner_marker_for_linux(&data)?;
    // A paste bypasses the asynchronous queue. Retire earlier writes while
    // holding the clipboard lock, including a large batch still decoding.
    WRITER.cancel(|key| match key {
        Slot::Content(_) => true,
        #[cfg(feature = "unix-file-copy-paste")]
        Slot::Files(_) => true,
        #[cfg(feature = "unix-file-copy-paste")]
        Slot::Clear(_) => false,
    });
    Ok(())
}

#[cfg(not(target_os = "android"))]
pub fn update_clipboard(multi_clipboards: Vec<Clipboard>, side: ClipboardSide) {
    if multi_clipboards.is_empty() {
        return;
    }
    WRITER.submit(Slot::Content(side), move || {
        update_clipboard_(multi_clipboards, side);
    });
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn update_session_clipboard(
    multi_clipboards: Vec<Clipboard>,
    side: ClipboardSide,
    ticket: std::sync::Weak<()>,
) {
    if multi_clipboards.is_empty() {
        return;
    }
    WRITER.submit_checked(Slot::Content(side), writes::Ticket::remote(ticket), move || {
        update_clipboard_(multi_clipboards, side);
    });
}

#[cfg(not(target_os = "android"))]
pub struct ClipboardContext {
    inner: arboard::Clipboard,
}

#[cfg(not(target_os = "android"))]
#[allow(unreachable_code)]
impl ClipboardContext {
    pub fn new() -> ResultType<ClipboardContext> {
        let board;
        #[cfg(not(target_os = "linux"))]
        {
            board = arboard::Clipboard::new()?;
        }
        #[cfg(target_os = "linux")]
        {
            let mut i = 1;
            loop {
                // Try 5 times to create clipboard
                // Arboard::new() connect to X server or Wayland compositor, which should be OK most times
                // But sometimes, the connection may fail, so we retry here.
                match arboard::Clipboard::new() {
                    Ok(x) => {
                        board = x;
                        break;
                    }
                    Err(e) => {
                        if i == 5 {
                            return Err(e.into());
                        } else {
                            std::thread::sleep(std::time::Duration::from_millis(30 * i));
                        }
                    }
                }
                i += 1;
            }
        }

        Ok(ClipboardContext { inner: board })
    }

    fn get_formats(&mut self, formats: &[ClipboardFormat]) -> ResultType<Vec<ClipboardData>> {
        // If there're multiple threads or processes trying to access the clipboard at the same time,
        // the previous clipboard owner will fail to access the clipboard.
        // `GetLastError()` will return `ERROR_CLIPBOARD_NOT_OPEN` (OSError(1418): Thread does not have a clipboard open) at this time.
        // See https://github.com/rustdesk-org/arboard/blob/747ab2d9b40a5c9c5102051cf3b0bb38b4845e60/src/platform/windows.rs#L34
        //
        // This is a common case on Windows, so we retry here.
        // Related issues:
        // https://github.com/rustdesk/rustdesk/issues/9263
        // https://github.com/rustdesk/rustdesk/issues/9222#issuecomment-2329233175
        for i in 0..CLIPBOARD_GET_MAX_RETRY {
            match self.inner.get_formats(formats) {
                Ok(data) => {
                    return Ok(data
                        .into_iter()
                        .filter(|c| !matches!(c, arboard::ClipboardData::None))
                        .collect())
                }
                Err(e) => match e {
                    arboard::Error::ClipboardOccupied => {
                        log::debug!("Failed to get clipboard formats, clipboard is occupied, retrying... {}", i + 1);
                        std::thread::sleep(CLIPBOARD_GET_RETRY_INTERVAL_DUR);
                    }
                    _ => {
                        log::error!("Failed to get clipboard formats, {}", e);
                        return Err(e.into());
                    }
                },
            }
        }
        bail!("Failed to get clipboard formats, clipboard is occupied, {CLIPBOARD_GET_MAX_RETRY} retries failed");
    }

    pub fn get(&mut self, side: ClipboardSide, force: bool) -> ResultType<Vec<ClipboardData>> {
        let data = self.get_formats_filter(SUPPORTED_FORMATS, side, force)?;
        // We have a separate service named `file-clipboard` to handle file copy-paste.
        // We need to read the file urls because file copy may set the other clipboard formats such as text.
        #[cfg(feature = "unix-file-copy-paste")]
        {
            if data.iter().any(|c| matches!(c, ClipboardData::FileUrl(_))) {
                return Ok(vec![]);
            }
        }
        Ok(data)
    }

    fn get_formats_filter(
        &mut self,
        formats: &[ClipboardFormat],
        side: ClipboardSide,
        force: bool,
    ) -> ResultType<Vec<ClipboardData>> {
        let _lock = ARBOARD_MTX.lock().unwrap();
        let data = self.get_formats(formats)?;
        if data.is_empty() {
            return Ok(data);
        }
        if !force {
            for c in data.iter() {
                if let ClipboardData::Special((s, d)) = c {
                    if s == RUSTDESK_CLIPBOARD_OWNER_FORMAT && side.is_owner(d) {
                        return Ok(vec![]);
                    }
                }
            }
        }
        Ok(data
            .into_iter()
            .filter(|c| match c {
                ClipboardData::Special((s, _)) => s != RUSTDESK_CLIPBOARD_OWNER_FORMAT,
                // Skip synchronizing empty text to the remote clipboard
                ClipboardData::Text(text) => !text.is_empty(),
                _ => true,
            })
            .collect())
    }

    #[cfg(feature = "unix-file-copy-paste")]
    pub fn get_files(
        &mut self,
        side: ClipboardSide,
        force: bool,
    ) -> ResultType<Option<Vec<String>>> {
        let data = self.get_formats_filter(
            &[
                ClipboardFormat::FileUrl,
                ClipboardFormat::Special(RUSTDESK_CLIPBOARD_OWNER_FORMAT),
            ],
            side,
            force,
        )?;
        Ok(data.into_iter().find_map(|c| match c {
            ClipboardData::FileUrl(urls) => Some(urls),
            _ => None,
        }))
    }

    #[cfg(target_os = "linux")]
    fn set_with_owner_marker_for_linux(&mut self, data: &[ClipboardData]) -> ResultType<()> {
        let _lock = ARBOARD_MTX.lock().unwrap();
        self.inner
            .set()
            .clipboard(LinuxClipboardKind::Clipboard)
            .formats(data)?;
        if let Err(e) = self
            .inner
            .set()
            .clipboard(LinuxClipboardKind::Primary)
            .formats(data)
        {
            log::warn!("Failed to set PRIMARY clipboard with owner marker: {}", e);
        }
        Ok(())
    }

    #[cfg(all(feature = "unix-file-copy-paste", target_os = "macos"))]
    fn get_file_urls_set_by_rustdesk(
        data: Vec<ClipboardData>,
        _side: ClipboardSide,
    ) -> Vec<String> {
        for item in data.into_iter() {
            if let ClipboardData::FileUrl(urls) = item {
                if is_file_url_set_by_rustdesk(&urls) {
                    return urls;
                }
            }
        }
        vec![]
    }

    #[cfg(all(feature = "unix-file-copy-paste", target_os = "linux"))]
    fn get_file_urls_set_by_rustdesk(data: Vec<ClipboardData>, side: ClipboardSide) -> Vec<String> {
        let exclude_path =
            clipboard::platform::unix::fuse::get_exclude_paths(side == ClipboardSide::Client);
        data.into_iter()
            .filter_map(|c| match c {
                ClipboardData::FileUrl(urls) => Some(
                    urls.into_iter()
                        .filter(|s| s.starts_with(&*exclude_path))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>()
    }

    #[cfg(feature = "unix-file-copy-paste")]
    fn try_empty_clipboard_files(&mut self, side: ClipboardSide) {
        let _lock = ARBOARD_MTX.lock().unwrap();
        if let Ok(data) = self.get_formats(&[ClipboardFormat::FileUrl]) {
            let urls = Self::get_file_urls_set_by_rustdesk(data, side);
            if !urls.is_empty() && WRITER.is_current() {
                // FIXME:
                // The host-side clear file clipboard `let _ = self.inner.clear();`,
                // does not work on KDE Plasma for the installed version.

                // Don't use `base::platform::linux::is_kde()` here.
                // It's not correct in the server process.
                #[cfg(target_os = "linux")]
                let is_kde_x11 = base::platform::linux::is_kde_session()
                    && crate::platform::linux::is_x11();
                #[cfg(target_os = "macos")]
                let is_kde_x11 = false;
                let clear_holder_text = if is_kde_x11 {
                    "RustDesk placeholder to clear the file clipboard"
                } else {
                    ""
                }
                .to_string();
                self.inner
                    .set_formats(&[
                        ClipboardData::Text(clear_holder_text),
                        ClipboardData::Special((
                            RUSTDESK_CLIPBOARD_OWNER_FORMAT.to_owned(),
                            side.get_owner_data(),
                        )),
                    ])
                    .ok();
            }
        }
    }
}

pub fn is_support_multi_clipboard(peer_version: &str, peer_platform: &str) -> bool {
    use hbb_common::get_version_number;
    if get_version_number(peer_version) < get_version_number("1.3.0") {
        return false;
    }
    if ["", &hbb_common::whoami::Platform::Ios.to_string()].contains(&peer_platform) {
        return false;
    }
    if "Android" == peer_platform && get_version_number(peer_version) < get_version_number("1.3.3")
    {
        return false;
    }
    true
}

#[cfg(not(target_os = "android"))]
pub fn get_current_clipboard_msg(
    peer_version: &str,
    peer_platform: &str,
    side: ClipboardSide,
) -> Option<Message> {
    // Clipboard changes can be skipped while synchronization is disabled.
    #[cfg(target_os = "linux")]
    if !clipboard_listener::is_ready() {
        log::error!("Cannot read initial clipboard before the listener is ready");
        return None;
    }
    let ctx = match ClipboardContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            log::error!("Failed to create clipboard context for initial sync: {}", err);
            return None;
        }
    };
    let (msg, multi_clipboards) = read_clipboard_message(&mut Some(ctx), side, true)?;
    if multi_clipboards.clipboards.is_empty() {
        return None;
    }

    match clipboard_delivery(peer_version, peer_platform, &multi_clipboards) {
        ClipboardDelivery::Original => Some(msg),
        ClipboardDelivery::Legacy(text) => text,
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum ClipboardSide {
    Host,
    Client,
}

impl ClipboardSide {
    // 01: the clipboard is owned by the host
    // 10: the clipboard is owned by the client
    fn get_owner_data(&self) -> Vec<u8> {
        match self {
            ClipboardSide::Host => vec![0b01],
            ClipboardSide::Client => vec![0b10],
        }
    }

    fn is_owner(&self, data: &[u8]) -> bool {
        if data.len() == 0 {
            return false;
        }
        data[0] & 0b11 != 0
    }
}

impl std::fmt::Display for ClipboardSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipboardSide::Host => write!(f, "host"),
            ClipboardSide::Client => write!(f, "client"),
        }
    }
}

pub(crate) use proto::{clipboard_delivery, ClipboardDelivery};
mod proto {
    #[cfg(not(target_os = "android"))]
    use arboard::ClipboardData;
    use hbb_common::{
        compress::{compress as compress_func, decompress},
    };
    use base::message_proto::{Clipboard, ClipboardFormat, Message, MultiClipboards};

    fn plain_to_proto(s: String, format: ClipboardFormat) -> Clipboard {
        let compressed = compress_func(s.as_bytes());
        let compress = compressed.len() < s.as_bytes().len();
        let content = if compress {
            compressed
        } else {
            s.bytes().collect::<Vec<u8>>()
        };
        Clipboard {
            compress,
            content: content.into(),
            format: format.into(),
            ..Default::default()
        }
    }

    #[cfg(not(target_os = "android"))]
    fn image_to_proto(a: arboard::ImageData) -> Clipboard {
        match &a {
            arboard::ImageData::Rgba(rgba) => {
                let compressed = compress_func(&a.bytes());
                let compress = compressed.len() < a.bytes().len();
                let content = if compress {
                    compressed
                } else {
                    a.bytes().to_vec()
                };
                Clipboard {
                    compress,
                    content: content.into(),
                    width: rgba.width as _,
                    height: rgba.height as _,
                    format: ClipboardFormat::ImageRgba.into(),
                    ..Default::default()
                }
            }
            arboard::ImageData::Png(png) => Clipboard {
                compress: false,
                content: png.to_owned().to_vec().into(),
                format: ClipboardFormat::ImagePng.into(),
                ..Default::default()
            },
            arboard::ImageData::Svg(_) => {
                let compressed = compress_func(&a.bytes());
                let compress = compressed.len() < a.bytes().len();
                let content = if compress {
                    compressed
                } else {
                    a.bytes().to_vec()
                };
                Clipboard {
                    compress,
                    content: content.into(),
                    format: ClipboardFormat::ImageSvg.into(),
                    ..Default::default()
                }
            }
        }
    }

    fn special_to_proto(d: Vec<u8>, s: String) -> Clipboard {
        let compressed = compress_func(&d);
        let compress = compressed.len() < d.len();
        let content = if compress {
            compressed
        } else {
            d
        };
        Clipboard {
            compress,
            content: content.into(),
            format: ClipboardFormat::Special.into(),
            special_name: s,
            ..Default::default()
        }
    }

    #[cfg(not(target_os = "android"))]
    fn clipboard_data_to_proto(data: ClipboardData) -> Option<Clipboard> {
        let d = match data {
            ClipboardData::Text(s) => plain_to_proto(s, ClipboardFormat::Text),
            ClipboardData::Rtf(s) => plain_to_proto(s, ClipboardFormat::Rtf),
            ClipboardData::Html(s) => plain_to_proto(s, ClipboardFormat::Html),
            ClipboardData::Image(a) => image_to_proto(a),
            ClipboardData::Special((s, d)) => special_to_proto(d, s),
            _ => return None,
        };
        Some(d)
    }

    #[cfg(not(target_os = "android"))]
    pub fn create_multi_clipboards(vec_data: Vec<ClipboardData>) -> MultiClipboards {
        MultiClipboards {
            clipboards: vec_data
                .into_iter()
                .filter_map(clipboard_data_to_proto)
                .collect(),
            ..Default::default()
        }
    }

    #[cfg(not(target_os = "android"))]
    fn from_clipboard(clipboard: Clipboard) -> Option<ClipboardData> {
        let data = if clipboard.compress {
            decompress(&clipboard.content)
        } else {
            clipboard.content.into()
        };
        match clipboard.format.enum_value() {
            Ok(ClipboardFormat::Text) => String::from_utf8(data).ok().map(ClipboardData::Text),
            Ok(ClipboardFormat::Rtf) => String::from_utf8(data).ok().map(ClipboardData::Rtf),
            Ok(ClipboardFormat::Html) => String::from_utf8(data).ok().map(ClipboardData::Html),
            Ok(ClipboardFormat::ImageRgba) => {
                let (width, height) =
                    super::valid_rgba_dimensions(clipboard.width, clipboard.height, data.len())?;
                Some(ClipboardData::Image(arboard::ImageData::rgba(
                    width,
                    height,
                    data.into(),
                )))
            }
            Ok(ClipboardFormat::ImagePng) => {
                Some(ClipboardData::Image(arboard::ImageData::png(data.into())))
            }
            Ok(ClipboardFormat::ImageSvg) => Some(ClipboardData::Image(arboard::ImageData::svg(
                std::str::from_utf8(&data).unwrap_or_default(),
            ))),
            Ok(ClipboardFormat::Special) => {
                Some(ClipboardData::Special((clipboard.special_name, data)))
            }
            _ => None,
        }
    }

    #[cfg(not(target_os = "android"))]
    pub fn from_multi_clipboards(multi_clipboards: Vec<Clipboard>) -> Vec<ClipboardData> {
        multi_clipboards
            .into_iter()
            .filter_map(from_clipboard)
            .collect()
    }

    // An older peer without a text representation must receive nothing.
    // Never fall back to the original image batch in that case.
    pub(crate) enum ClipboardDelivery {
        Original,
        Legacy(Option<Message>),
    }

    pub(crate) fn clipboard_delivery(
        version: &str,
        platform: &str,
        multi_clipboards: &MultiClipboards,
    ) -> ClipboardDelivery {
        if crate::clipboard::is_support_multi_clipboard(version, platform) {
            return ClipboardDelivery::Original;
        }

        let text = multi_clipboards
            .clipboards
            .iter()
            .find(|c| c.format.enum_value() == Ok(ClipboardFormat::Text))
            .map(|c| {
                let mut msg = Message::new();
                msg.set_clipboard(c.clone());
                msg
            });
        ClipboardDelivery::Legacy(text)
    }

    #[test]
    fn legacy_clipboard_delivery_never_sends_an_image_only_batch() {
        use base::message_proto::message;
        use ClipboardDelivery::*;
        let mut batch = MultiClipboards::new();
        batch.clipboards.push(Clipboard {
            format: ClipboardFormat::ImagePng.into(),
            ..Default::default()
        });
        assert!(matches!(clipboard_delivery("1.2.9", "Windows", &batch), Legacy(None)));
        assert!(matches!(clipboard_delivery("1.3.0", "Windows", &batch), Original));
        assert!(matches!(clipboard_delivery("1.3.2", "Android", &batch), Legacy(None)));
        assert!(matches!(clipboard_delivery("1.3.3", "Android", &batch), Original));
        let text = plain_to_proto("first".to_owned(), ClipboardFormat::Text);
        batch.clipboards.push(text.clone());
        batch.clipboards.push(plain_to_proto("last".to_owned(), ClipboardFormat::Text));
        let Legacy(Some(msg)) = clipboard_delivery("1.2.9", "Linux", &batch) else {
            panic!("expected a legacy text clipboard");
        };
        assert!(matches!(msg.union, Some(message::Union::Clipboard(c)) if c == text));
    }

    #[cfg(all(test, not(target_os = "android")))]
    mod tests {
        use super::{from_clipboard, special_to_proto};
        use arboard::ClipboardData;

        #[test]
        fn preserves_uncompressed_special_clipboard_data() {
            let data = vec![0x01, 0x02, 0x03];
            let name = "custom-format".to_owned();

            let clipboard = special_to_proto(data.clone(), name.clone());

            assert!(!clipboard.compress);
            assert_eq!(clipboard.content.as_ref(), data.as_slice());
            assert_eq!(clipboard.special_name, name);
            assert!(matches!(
                from_clipboard(clipboard),
                Some(ClipboardData::Special((restored_name, restored_data)))
                    if restored_name == name && restored_data == data
            ));
        }
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod rgba_tests {
    use super::valid_rgba_dimensions;

    #[test]
    fn validates_dimensions_against_content_length() {
        assert_eq!(valid_rgba_dimensions(1, 1, 4), Some((1, 1)));
        assert_eq!(valid_rgba_dimensions(1, 1, 3), None);
        assert_eq!(valid_rgba_dimensions(-1, 1, 4), None);
        assert_eq!(valid_rgba_dimensions(0, 1, 0), None);
        assert_eq!(valid_rgba_dimensions(i32::MAX, i32::MAX, 4), None);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(valid_rgba_dimensions(i32::MAX, 2, 0), None);
    }
}

#[cfg(target_os = "android")]
pub fn handle_msg_clipboard(mut cb: Clipboard) {
    use hbb_common::protobuf::Message;

    if cb.compress {
        cb.content = bytes::Bytes::from(hbb_common::compress::decompress(&cb.content));
    }
    let multi_clips = MultiClipboards {
        clipboards: vec![cb],
        ..Default::default()
    };
    if let Ok(bytes) = multi_clips.write_to_bytes() {
        let _ = scrap::android::ffi::call_clipboard_manager_update_clipboard(&bytes);
    }
}

#[cfg(target_os = "android")]
pub fn handle_msg_multi_clipboards(mut mcb: MultiClipboards) {
    use hbb_common::protobuf::Message;

    for cb in mcb.clipboards.iter_mut() {
        if cb.compress {
            cb.content = bytes::Bytes::from(hbb_common::compress::decompress(&cb.content));
        }
    }
    if let Ok(bytes) = mcb.write_to_bytes() {
        let _ = scrap::android::ffi::call_clipboard_manager_update_clipboard(&bytes);
    }
}

#[cfg(target_os = "android")]
pub fn get_clipboards_msg(client: bool) -> Option<Message> {
    let mut clipboards = scrap::android::ffi::get_clipboards(client)?;
    let mut msg = Message::new();
    for c in &mut clipboards.clipboards {
        let compressed = hbb_common::compress::compress(&c.content);
        let compress = compressed.len() < c.content.len();
        if compress {
            c.content = compressed.into();
        }
        c.compress = compress;
    }
    msg.set_multi_clipboards(clipboards);
    Some(msg)
}

// We need this mod to notify multiple subscribers when the clipboard changes.
// Because only one clipboard master(listener) can trigger the clipboard change event multiple listeners are created on Linux(x11).
// https://github.com/rustdesk-org/clipboard-master/blob/4fb62e5b62fb6350d82b571ec7ba94b3cd466695/src/master/x11.rs#L226
#[cfg(not(target_os = "android"))]
pub mod clipboard_listener {
    use clipboard_master::{CallbackResult, ClipboardHandler, Master, Shutdown};
    #[cfg(target_os = "linux")]
    use hbb_common::tokio::sync::watch;
    use hbb_common::{bail, log, ResultType};
    use std::{
        collections::HashMap,
        io,
        sync::atomic::{AtomicUsize, Ordering},
        sync::mpsc::{channel, Sender},
        sync::{Arc, Mutex},
        thread::JoinHandle,
    };

    lazy_static::lazy_static! {
        pub static ref CLIPBOARD_LISTENER: Arc<Mutex<ClipboardListener>> = Default::default();
    }

    static CLIPBOARD_GENERATION: AtomicUsize = AtomicUsize::new(0);

    pub enum ClipboardEvent {
        Changed,
        #[cfg(all(target_os = "linux", feature = "unix-file-copy-paste"))]
        InitialSelection,
        Stop,
        StopWithError(io::Error),
    }

    pub fn current_generation() -> usize {
        CLIPBOARD_GENERATION.load(Ordering::SeqCst)
    }

    #[cfg(target_os = "linux")]
    pub fn is_ready() -> bool {
        let listener = CLIPBOARD_LISTENER.lock().unwrap();
        let ready = listener
            .ready
            .as_ref()
            .map(|ready| *ready.borrow())
            .unwrap_or(false);
        ready
            && listener
                .handle
                .as_ref()
                .map(|(_, h)| !h.is_finished())
                .unwrap_or(false)
    }

    #[cfg(target_os = "linux")]
    pub async fn wait_for_ready() -> ResultType<()> {
        let Some(mut ready) = CLIPBOARD_LISTENER.lock().unwrap().ready.clone() else {
            bail!("Clipboard listener has not started");
        };
        let is_ready = *ready.borrow_and_update();
        if !is_ready {
            ready.changed().await?;
        }
        Ok(())
    }

    struct Handler {
        subscribers: Arc<Mutex<HashMap<String, Sender<ClipboardEvent>>>>,
        #[cfg(target_os = "linux")]
        ready: Option<watch::Sender<bool>>,
    }

    impl ClipboardHandler for Handler {
        #[cfg(target_os = "linux")]
        fn on_clipboard_ready(&mut self) {
            // A restart must invalidate older snapshots, including on X11 or an empty selection.
            CLIPBOARD_GENERATION.fetch_add(1, Ordering::SeqCst);
            if let Some(tx) = self.ready.take() {
                if let Err(err) = tx.send(true) {
                    log::debug!("Failed to report clipboard listener readiness: {}", err);
                }
            }
        }

        fn on_clipboard_change(&mut self) -> CallbackResult {
            // Empty or unsupported contents still invalidate an initial snapshot.
            CLIPBOARD_GENERATION.fetch_add(1, Ordering::SeqCst);
            let sub_lock = self.subscribers.lock().unwrap();
            for tx in sub_lock.values() {
                tx.send(ClipboardEvent::Changed).ok();
            }
            CallbackResult::Next
        }

        fn on_clipboard_initial_selection(&mut self) -> CallbackResult {
            // Only client file sync consumes this event; text initial sync is per session.
            #[cfg(all(target_os = "linux", feature = "unix-file-copy-paste"))]
            for tx in self.subscribers.lock().unwrap().values() {
                if let Err(err) = tx.send(ClipboardEvent::InitialSelection) {
                    log::debug!("Failed to notify initial clipboard selection: {}", err);
                }
            }
            CallbackResult::Next
        }

        fn on_clipboard_error(&mut self, error: io::Error) -> CallbackResult {
            #[cfg(target_os = "linux")]
            if self.ready.is_some() {
                return CallbackResult::StopWithError(error);
            }
            // The backend keeps listening after a transient read error.
            log::warn!("Clipboard event failed: {error}");
            CallbackResult::Next
        }
    }

    #[derive(Default)]
    pub struct ClipboardListener {
        subscribers: Arc<Mutex<HashMap<String, Sender<ClipboardEvent>>>>,
        handle: Option<(Shutdown, JoinHandle<()>)>,
        #[cfg(target_os = "linux")]
        ready: Option<watch::Receiver<bool>>,
    }

    pub fn subscribe(name: String, tx: Sender<ClipboardEvent>) -> ResultType<()> {
        log::info!("Subscribe clipboard listener: {}", &name);
        let mut listener_lock = CLIPBOARD_LISTENER.lock().unwrap();
        cleanup_stale_listener(&mut listener_lock);
        listener_lock
            .subscribers
            .lock()
            .unwrap()
            .insert(name.clone(), tx);
        if listener_lock.handle.is_none() {
            log::info!("Start clipboard listener thread");
            #[cfg(target_os = "linux")]
            let (tx_ready, rx_ready) = watch::channel(false);
            let handler = Handler {
                subscribers: listener_lock.subscribers.clone(),
                #[cfg(target_os = "linux")]
                ready: Some(tx_ready),
            };
            let (tx, rx) = channel();
            let h = start_clipboard_master_thread(handler, tx);
            let shutdown = match rx.recv().unwrap_or_else(|e| Err(e.to_string())) {
                Ok(shutdown) => shutdown,
                Err(error) => {
                    listener_lock.subscribers.lock().unwrap().remove(&name);
                    bail!("Failed to create clipboard listener: {}", error);
                }
            };
            listener_lock.handle = Some((shutdown, h));
            #[cfg(target_os = "linux")]
            {
                // Initial-sync tasks await backend readiness without blocking the connection loop.
                listener_lock.ready = Some(rx_ready);
            }
            log::info!("Clipboard listener thread started");
        }

        log::info!("Clipboard listener subscribed: {}", name);
        Ok(())
    }

    fn cleanup_stale_listener(listener: &mut ClipboardListener) {
        if !listener
            .handle
            .as_ref()
            .map(|(_, h)| h.is_finished())
            .unwrap_or(false)
        {
            return;
        }
        if let Some((shutdown, h)) = listener.handle.take() {
            log::warn!("Cleaning up stale clipboard listener handle");
            if let Err(e) = h.join() {
                log::error!("Clipboard listener thread panicked during stale cleanup: {:?}", e);
            }
            drop(shutdown);
        }
    }

    pub fn unsubscribe(name: &str) {
        log::info!("Unsubscribe clipboard listener: {}", name);
        let mut listener_lock = CLIPBOARD_LISTENER.lock().unwrap();
        let is_empty = {
            let mut sub_lock = listener_lock.subscribers.lock().unwrap();
            if let Some(tx) = sub_lock.remove(name) {
                tx.send(ClipboardEvent::Stop).ok();
            }
            sub_lock.is_empty()
        };
        if is_empty {
            if let Some((shutdown, h)) = listener_lock.handle.take() {
                log::info!("Stop clipboard listener thread");
                shutdown.signal();
                h.join().ok();
                log::info!("Clipboard listener thread stopped");
            }
        }
        log::info!("Clipboard listener unsubscribed: {}", name);
    }

    fn start_clipboard_master_thread(
        handler: Handler,
        started: Sender<Result<Shutdown, String>>,
    ) -> JoinHandle<()> {
        // Windows requires the message loop on the thread that created its window.
        let subscribers = handler.subscribers.clone();
        std::thread::spawn(move || {
            let mut master = match Master::new(handler) {
                Ok(master) => master,
                Err(error) => {
                    let _ = started.send(Err(error.to_string()));
                    return;
                }
            };
            if started.send(Ok(master.shutdown_channel())).is_err() {
                return;
            }
            let result = master.run();
            for (_, tx) in subscribers.lock().unwrap().drain() {
                let event = match &result {
                    Ok(_) => ClipboardEvent::Stop,
                    Err(error) => ClipboardEvent::StopWithError(io::Error::new(
                        io::ErrorKind::Other,
                        error.to_string(),
                    )),
                };
                let _ = tx.send(event);
            }
        })
    }

    #[test]
    fn recoverable_read_error_keeps_the_change_subscription() {
        let (tx, rx) = channel();
        let mut handler = Handler {
            subscribers: Arc::new(Mutex::new(HashMap::from([("view".into(), tx)]))),
            #[cfg(target_os = "linux")]
            ready: None,
        };
        assert!(matches!(
            handler.on_clipboard_error(io::ErrorKind::Interrupted.into()),
            CallbackResult::Next
        ));
        handler.on_clipboard_change();
        assert!(matches!(rx.try_recv(), Ok(ClipboardEvent::Changed)));
    }
}
