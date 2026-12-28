#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::ipc::Connection;
#[cfg(not(any(target_os = "ios")))]
use crate::ipc::{self, Data};
#[cfg(target_os = "windows")]
use crate::{clipboard::ClipboardSide, ipc::ClipboardNonFile};
#[cfg(target_os = "windows")]
use base::config::keys::*;
#[cfg(not(any(target_os = "ios")))]
use base::fs::serialize_transfer_job;
use base::{
    config::keys::{OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW, OPTION_FILE_TRANSFER_MAX_FILES},
    fs::{self, get_string, is_write_need_confirmation, new_send_confirm, DigestCheckResult},
    message_proto::*,
};
#[cfg(target_os = "windows")]
use clipboard::ContextSend;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use hbb_common::tokio::sync::mpsc::unbounded_channel;
#[cfg(target_os = "windows")]
use hbb_common::tokio::sync::Mutex as TokioMutex;
use hbb_common::{
    allow_err,
    config::{option2bool, Config},
    log,
    protobuf::Message as _,
    tokio::{
        self,
        sync::mpsc::{self, UnboundedSender},
        task::spawn_blocking,
    },
    ResultType,
};
use serde_derive::Serialize;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
use std::iter::FromIterator;
#[cfg(not(any(target_os = "ios")))]
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::sync::Arc;
use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicI64, Ordering},
        RwLock,
    },
};

/// Default maximum number of files allowed per transfer request.
/// Unit: number of files (not bytes).
#[cfg(not(any(target_os = "ios")))]
const DEFAULT_MAX_VALIDATED_FILES: usize = 10_000;

/// Maximum number of files allowed in a single file transfer request.
///
/// This limit prevents excessive I/O and memory usage when dealing with
/// large directories. It applies to:
/// - CM-side read jobs (server to client file transfers on Windows)
/// - `AllFiles` recursive directory listing operations
/// - Connection-side read jobs (non-Windows platforms)
///
/// Unit: number of files (not bytes).
/// Default: 10,000 files.
/// Configured via: `OPTION_FILE_TRANSFER_MAX_FILES` ("file-transfer-max-files")
#[cfg(not(any(target_os = "ios")))]
static MAX_VALIDATED_FILES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Get the maximum number of files allowed per transfer request.
///
/// Initializes the value from configuration (`OPTION_FILE_TRANSFER_MAX_FILES`)
/// on first call. Semantics:
/// - If the option is set to `0`, `DEFAULT_MAX_VALIDATED_FILES` (10,000) is used as a safe upper bound.
/// - If the option is unset, negative, or non-integer,
///   `usize::MAX` is used to represent "no limit" for backward compatibility with older versions
///   that did not enforce any file‑count restriction.
///   (Note: negative values are not valid for `usize` and will cause parsing to fail.)
///
/// Unit: number of files.
#[cfg(not(any(target_os = "ios")))]
#[inline]
pub fn get_max_validated_files() -> usize {
    // If `OPTION_FILE_TRANSFER_MAX_FILES` unset, negative, or non-integer, use
    // `usize::MAX` to represent "no limit", maintaining backward compatibility
    // with versions that had no file transfer restrictions.
    const NO_LIMIT_FILE_COUNT: usize = usize::MAX;
    *MAX_VALIDATED_FILES.get_or_init(|| {
        let c = crate::get_builtin_option(OPTION_FILE_TRANSFER_MAX_FILES)
            .trim()
            .parse::<usize>()
            .unwrap_or(NO_LIMIT_FILE_COUNT);
        if c == 0 {
            DEFAULT_MAX_VALIDATED_FILES
        } else {
            c
        }
    })
}

/// Check if file count exceeds the maximum allowed limit.
///
/// This check is enforced in:
/// - `start_read_job()` for CM-side read jobs
/// - `read_all_files()` for recursive directory listings
/// - `Connection::on_message()` for connection-side read jobs
///
/// # Arguments
/// * `file_count` - Number of files in the transfer request
///
/// # Returns
/// * `Ok(())` if within limit
/// * `Err(String)` with error message if limit exceeded
#[cfg(not(any(target_os = "ios")))]
pub fn check_file_count_limit(file_count: usize) -> Result<(), String> {
    let max_files = get_max_validated_files();
    if file_count > max_files {
        let msg = format!(
            "file transfer rejected: too many files ({} files exceeds limit of {}). \
             Adjust '{}' option to increase limit.",
            file_count, max_files, OPTION_FILE_TRANSFER_MAX_FILES
        );
        log::warn!("{}", msg);
        Err(msg)
    } else {
        Ok(())
    }
}

#[derive(Serialize, Clone)]
pub struct Client {
    pub id: i32,
    pub authorized: bool,
    pub disconnected: bool,
    pub is_file_transfer: bool,
    pub is_view_camera: bool,
    pub is_terminal: bool,
    pub port_forward: String,
    pub name: String,
    pub avatar: String,
    pub peer_id: String,
    pub keyboard: bool,
    pub clipboard: bool,
    pub audio: bool,
    pub file: bool,
    pub restart: bool,
    pub recording: bool,
    pub block_input: bool,
    pub privacy_mode: bool,
    pub from_switch: bool,
    pub in_voice_call: bool,
    pub incoming_voice_call: bool,
    pub voice_request_id: Option<String>,
    #[serde(skip)]
    #[cfg(not(any(target_os = "ios")))]
    tx: UnboundedSender<Data>,
}

#[cfg(not(target_os = "ios"))]
impl Client {
    fn is_desktop(&self) -> bool {
        !self.is_file_transfer
            && !self.is_terminal
            && !self.is_view_camera
            && self.port_forward.is_empty()
    }

    fn switch_permission(&mut self, name: String, enabled: bool) {
        if self.disconnected
            || (matches!(name.as_str(), "keyboard" | "clipboard") && !self.is_desktop())
        {
            return;
        }
        let setting = match name.as_str() {
            "keyboard" => &mut self.keyboard,
            "clipboard" => &mut self.clipboard,
            "audio" => &mut self.audio,
            "file" => &mut self.file,
            "restart" => &mut self.restart,
            "recording" => &mut self.recording,
            "block_input" => &mut self.block_input,
            "privacy_mode" => &mut self.privacy_mode,
            _ => return,
        };
        // Reopening the manager rebuilds the controls from this snapshot.
        if self
            .tx
            .send(Data::SwitchPermission { name, enabled })
            .is_ok()
        {
            *setting = enabled;
        }
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Default)]
struct FileClipboardPermissions {
    keyboard: bool,
    file: bool,
    requested: bool,
}

#[cfg(any(target_os = "windows", test))]
impl FileClipboardPermissions {
    fn enabled(&self, authorized_desktop: bool) -> bool {
        authorized_desktop && self.keyboard && self.file && self.requested
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct IpcTaskRunner<T: InvokeUiCM> {
    stream: Connection,
    cm: ConnectionManager<T>,
    tx: mpsc::UnboundedSender<Data>,
    rx: mpsc::UnboundedReceiver<Data>,
    close: bool,
    running: bool,
    conn_id: i32,
    #[cfg(target_os = "windows")]
    file_clipboard: FileClipboardPermissions,
    /// Read jobs for CM-side file reading (server to client transfers)
    read_jobs: Vec<fs::TransferJob>,
}

lazy_static::lazy_static! {
    static ref CLIENTS: RwLock<HashMap<i32, Client>> = Default::default();
}

static CLICK_TIME: AtomicI64 = AtomicI64::new(0);

#[derive(Clone)]
pub struct ConnectionManager<T: InvokeUiCM> {
    pub ui_handler: T,
}

pub trait InvokeUiCM: Send + Clone + 'static + Sized {
    fn add_connection(&self, client: &Client);

    fn remove_connection(&self, id: i32, close: bool);

    fn new_message(&self, id: i32, text: String);

    fn change_theme(&self, dark: String);

    fn change_language(&self);

    fn show_elevation(&self, show: bool);

    fn update_voice_call_state(&self, client: &Client);

    fn file_transfer_log(&self, action: &str, log: &str);

    fn show_window(&self) -> bool {
        false
    }
}

#[cfg(all(
    feature = "flutter",
    not(any(target_os = "android", target_os = "ios"))
))]
pub(crate) async fn show_connection_manager() -> bool {
    let Ok(mut stream) = ipc::connect(1_000, "_cm").await else {
        return false;
    };
    if stream.send(&Data::ShowCmWindow(None)).await.is_err() {
        return false;
    }
    hbb_common::timeout(1_000, async {
        // The Windows CM can announce clipboard readiness before the response.
        while let Ok(Some(data)) = stream.next().await {
            if let Data::ShowCmWindow(Some(shown)) = data {
                return shown;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

impl<T: InvokeUiCM> Deref for ConnectionManager<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.ui_handler
    }
}

impl<T: InvokeUiCM> DerefMut for ConnectionManager<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ui_handler
    }
}

impl<T: InvokeUiCM> ConnectionManager<T> {
    fn add_connection(
        &self,
        id: i32,
        is_file_transfer: bool,
        is_view_camera: bool,
        is_terminal: bool,
        port_forward: String,
        peer_id: String,
        name: String,
        avatar: String,
        authorized: bool,
        keyboard: bool,
        clipboard: bool,
        audio: bool,
        file: bool,
        restart: bool,
        recording: bool,
        block_input: bool,
        privacy_mode: bool,
        from_switch: bool,
        #[cfg(not(any(target_os = "ios")))] tx: mpsc::UnboundedSender<Data>,
    ) {
        let client = Client {
            id,
            authorized,
            disconnected: false,
            is_file_transfer,
            is_view_camera,
            is_terminal,
            port_forward,
            name: name.clone(),
            avatar,
            peer_id: peer_id.clone(),
            keyboard,
            clipboard,
            audio,
            file,
            restart,
            recording,
            block_input,
            privacy_mode,
            from_switch,
            #[cfg(not(any(target_os = "ios")))]
            tx,
            in_voice_call: false,
            incoming_voice_call: false,
            voice_request_id: None,
        };
        {
            let mut clients = CLIENTS.write().unwrap();
            clients.retain(|_, c| !(c.disconnected && c.peer_id == client.peer_id));
            clients.insert(id, client.clone());
        }
        self.ui_handler.add_connection(&client);
    }

    #[inline]
    #[cfg(target_os = "windows")]
    fn is_authorized_desktop(&self, id: i32) -> bool {
        CLIENTS
            .read()
            .unwrap()
            .get(&id)
            .is_some_and(|c| c.authorized && !c.disconnected && c.is_desktop())
    }

    fn remove_connection(&self, id: i32, close: bool) {
        if close {
            CLIENTS.write().unwrap().remove(&id);
        } else if let Some(client) = CLIENTS.write().unwrap().get_mut(&id) {
            client.disconnected = true;
        }

        #[cfg(target_os = "windows")]
        {
            crate::clipboard::try_empty_clipboard_files(ClipboardSide::Host, id);
        }

        #[cfg(target_os = "android")]
        if !CLIENTS.read().unwrap().values().any(|c| {
            c.authorized
                && !c.disconnected
                && !c.is_file_transfer
                && !c.is_terminal
                && c.port_forward.is_empty()
        }) {
            if let Err(e) =
                scrap::android::call_main_service_set_by_name("stop_capture", None, None)
            {
                log::debug!("stop_capture err:{}", e);
            }
        }

        self.ui_handler.remove_connection(id, close);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn show_elevation(&self, show: bool) {
        self.ui_handler.show_elevation(show);
    }

    #[cfg(not(target_os = "ios"))]
    fn set_voice_call(&self, id: i32, request_id: Option<String>, active: bool) {
        let snapshot = {
            let mut clients = CLIENTS.write().unwrap();
            let Some(client) = clients.get_mut(&id) else {
                return;
            };
            client.incoming_voice_call = request_id.is_some();
            client.voice_request_id = request_id;
            client.in_voice_call = active;
            client.clone()
        };
        self.ui_handler.update_voice_call_state(&snapshot);
    }

    #[cfg(not(target_os = "ios"))]
    fn voice_call_started(&self, id: i32) {
        self.set_voice_call(id, None, true);
    }

    #[cfg(not(target_os = "ios"))]
    fn voice_call_incoming(&self, id: i32, request_id: String) {
        self.set_voice_call(id, Some(request_id), false);
    }

    #[cfg(not(target_os = "ios"))]
    fn voice_call_closed(&self, id: i32) {
        self.set_voice_call(id, None, false);
    }
}

#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn check_click_time(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::ClickTime(0)));
    };
}

#[inline]
pub fn get_click_time() -> i64 {
    CLICK_TIME.load(Ordering::SeqCst)
}

#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn authorize(id: i32) {
    if let Some(client) = CLIENTS.write().unwrap().get_mut(&id) {
        if !client.disconnected && client.tx.send(Data::Authorize).is_ok() {
            client.authorized = true;
        }
    };
}

#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn close(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::Close));
    };
}

/// Like `close`, but says the CM's WINDOW closed rather than a person disconnecting this peer.
/// See `ipc::Data::CmWindowClosed`.
#[cfg(target_os = "linux")]
pub fn close_window(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::CmWindowClosed));
    };
}

#[inline]
pub fn remove(id: i32) {
    CLIENTS.write().unwrap().remove(&id);
}

// server mode send chat to peer
#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn send_chat(id: i32, text: String) {
    let clients = CLIENTS.read().unwrap();
    if let Some(client) = clients.get(&id) {
        allow_err!(client.tx.send(Data::ChatMessage { text }));
    }
}

#[cfg(not(target_os = "ios"))]
fn permission_changes_allowed() -> bool {
    option2bool(
        OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW,
        &crate::get_builtin_option(OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW),
    )
}

#[cfg(target_os = "android")]
pub(crate) fn locked_permission_options() -> &'static [&'static str] {
    use base::config::keys;
    if permission_changes_allowed() || !has_active_clients() {
        return &[];
    }
    &[
        keys::OPTION_ENABLE_CLIPBOARD,
        keys::OPTION_ENABLE_FILE_TRANSFER,
        keys::OPTION_ENABLE_AUDIO,
    ]
}

#[cfg(not(target_os = "ios"))]
pub fn switch_permission(id: i32, name: String, enabled: bool) {
    let keyboard = cfg!(target_os = "android") && name == "keyboard";
    if !keyboard && !permission_changes_allowed() {
        log::info!(
            "blocked cm switch_permission by policy, conn_id={}, permission={}, enabled={}",
            id,
            name,
            enabled
        );
        return;
    }
    if let Some(client) = CLIENTS.write().unwrap().get_mut(&id) {
        client.switch_permission(name, enabled);
    }
}

#[inline]
#[cfg(target_os = "android")]
pub fn switch_permission_all(name: String, enabled: bool) {
    if name != "keyboard" && !permission_changes_allowed() {
        log::info!(
            "blocked cm switch_permission_all by policy, permission={}, enabled={}",
            name,
            enabled
        );
        return;
    }
    for client in CLIENTS.write().unwrap().values_mut() {
        client.switch_permission(name.clone(), enabled);
    }
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn get_clients_state() -> String {
    let clients = CLIENTS.read().unwrap();
    let res = Vec::from_iter(clients.values().cloned());
    serde_json::to_string(&res).unwrap_or("".into())
}

#[inline]
pub fn get_clients_length() -> usize {
    let clients = CLIENTS.read().unwrap();
    clients.len()
}

#[inline]
#[cfg(not(target_os = "ios"))]
pub fn has_active_clients() -> bool {
    let clients = CLIENTS.read().unwrap();
    clients.values().any(|c| !c.disconnected)
}

#[inline]
#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn switch_back(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::SwitchSidesBack));
    };
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl<T: InvokeUiCM> IpcTaskRunner<T> {
    async fn run(&mut self) {
        use hbb_common::config::LocalConfig;
        let mut write_jobs = Vec::new();
        let mut file_timer = fs::read_interval(std::time::Duration::from_millis(5));
        let mut uploads = fs::TransferProgress::default();
        let mut downloads = fs::TransferProgress::default();

        #[cfg(target_os = "windows")]
        let is_authorized = self.cm.is_authorized_desktop(self.conn_id);

        #[cfg(target_os = "windows")]
        let rx_clip_holder;
        let mut rx_clip;
        let _tx_clip;
        #[cfg(target_os = "windows")]
        if self.conn_id > 0 && is_authorized {
            let conn_id = self.conn_id;
            rx_clip_holder = (
                clipboard::get_rx_cliprdr_server(conn_id),
                Some(crate::SimpleCallOnReturn {
                    b: true,
                    f: Box::new(move || {
                        clipboard::remove_channel_by_conn_id(conn_id);
                    }),
                }),
            );
            rx_clip = rx_clip_holder.0.lock().await;
        } else {
            let rx_clip2;
            (_tx_clip, rx_clip2) = unbounded_channel::<clipboard::ClipboardFile>();
            rx_clip_holder = (Arc::new(TokioMutex::new(rx_clip2)), None);
            rx_clip = rx_clip_holder.0.lock().await;
        }
        #[cfg(not(target_os = "windows"))]
        {
            (_tx_clip, rx_clip) = unbounded_channel::<i32>();
        }

        #[cfg(target_os = "windows")]
        if self.file_clipboard.enabled(is_authorized) && ContextSend::is_enabled() {
            allow_err!(
                self.stream
                    .send(&Data::ClipboardFile(clipboard::ClipboardFile::MonitorReady))
                    .await
            );
        }

        self.running = false;
        loop {
            tokio::select! {
                res = self.stream.next() => {
                    match res {
                        Err(err) => {
                            log::info!("cm ipc connection closed: {}", err);
                            break;
                        }
                        Ok(Some(data)) => {
                            match data {
                                Data::Login{id, is_file_transfer, is_view_camera, is_terminal, port_forward, peer_id, name, avatar, authorized, keyboard, clipboard, audio, file, file_transfer_enabled: _file_transfer_enabled, restart, recording, block_input, privacy_mode, from_switch} => {
                                    log::debug!("conn_id: {}", id);
                                    self.cm.add_connection(id, is_file_transfer, is_view_camera, is_terminal, port_forward, peer_id, name, avatar, authorized, keyboard, clipboard, audio, file, restart, recording, block_input, privacy_mode, from_switch, self.tx.clone());
                                    self.conn_id = id;
                                    #[cfg(target_os = "windows")]
                                    {
                                        // The peer's opt-in can arrive before the login message.
                                        self.file_clipboard.keyboard = keyboard;
                                        self.file_clipboard.file = _file_transfer_enabled;
                                    }
                                    self.running = true;
                                    break;
                                }
                                Data::Close => {
                                    log::info!("cm ipc connection closed from connection request");
                                    break;
                                }
                                Data::Disconnected => {
                                    self.close = false;
                                    log::info!("cm ipc connection disconnect");
                                    break;
                                }
                                Data::PrivacyModeState((_id, _, _)) => {
                                    #[cfg(windows)]
                                    cm_inner_send(_id, data);
                                }
                                Data::ShowCmWindow(None) if self.conn_id == 0 => {
                                    let queued = has_active_clients()
                                        && self.cm.ui_handler.show_window();
                                    allow_err!(self.stream.send(&Data::ShowCmWindow(Some(queued))).await);
                                    break;
                                }
                                Data::ClickTime(ms) => {
                                    CLICK_TIME.store(ms, Ordering::SeqCst);
                                }
                                Data::ChatMessage { text } => {
                                    self.cm.new_message(self.conn_id, text);
                                }
                                Data::SwitchPermission { name, enabled } => {
                                    // Restore both the snapshot and the visible row on privacy mode failure.
                                    if name == "privacy_mode" {
                                        let client = {
                                            let mut clients = CLIENTS.write().unwrap();
                                            clients.get_mut(&self.conn_id).map(|c| {
                                                c.privacy_mode = enabled;
                                                c.clone()
                                            })
                                        };
                                        if let Some(client) = client {
                                            // This reuses add_connection(), and cm.tis only selectively updates
                                            // existing rows (authorized/privacy_mode) for this fallback path.
                                            self.cm.ui_handler.add_connection(&client);
                                        }
                                    }
                                }
                                Data::FS(mut fs) => {
                                    if let ipc::FS::WriteBlock { id, file_num, compressed, .. } = fs {
                                        fs = match self.stream.next_raw().await {
                                            Ok(bytes) => ipc::FS::WriteBlock { id, file_num, data: bytes.into(), compressed },
                                            Err(error) => ipc::FS::WriteError { id, file_num, err: error.to_string() },
                                        };
                                    }
                                    if let Some((action, log)) = handle_fs(
                                        fs, &mut write_jobs, &mut self.read_jobs, &self.tx, self.conn_id,
                                    ).await {
                                        self.cm.ui_handler.file_transfer_log(action, &log);
                                    }
                                    if let Some(log) = uploads.snapshot(&write_jobs) {
                                        self.cm.ui_handler.file_transfer_log("transfer", &log);
                                    }
                                }
                                // Older services also log file actions on submission.
                                // Mutations are reported here after the filesystem returns.
                                Data::FileTransferLog((action, log)) if action == "transfer" => {
                                    self.cm.ui_handler.file_transfer_log(&action, &log);
                                }
                                #[cfg(target_os = "windows")]
                                Data::ClipboardFile(clip) => {
                                    if self.file_clipboard.enabled(is_authorized) {
                                        let conn_id = self.conn_id;
                                        if let Err(e) = ContextSend::proc(|context| -> ResultType<()> {
                                            context.server_clip_file(conn_id, clip).map_err(Into::into)
                                        }) {
                                            log::debug!("File clipboard request failed: {e}");
                                        }
                                    }
                                }
                                Data::ClipboardFileEnabled(_enabled) => {
                                    #[cfg(target_os = "windows")]
                                    {
                                        if self.file_clipboard.enabled(is_authorized) && !_enabled {
                                            crate::clipboard::try_empty_clipboard_files(ClipboardSide::Host, self.conn_id);
                                        }
                                        self.file_clipboard.requested = _enabled;
                                    }
                                }
                                Data::Theme(dark) => {
                                    self.cm.change_theme(dark);
                                }
                                Data::Language(lang) => {
                                    LocalConfig::set_option("lang".to_owned(), lang);
                                    self.cm.change_language();
                                }
                                Data::DataPortableService(ipc::DataPortableService::CmShowElevation(show)) => {
                                    self.cm.show_elevation(show);
                                }
                                Data::StartVoiceCall => {
                                    self.cm.voice_call_started(self.conn_id);
                                }
                                Data::VoiceCallIncoming(request_id) => {
                                    self.cm.voice_call_incoming(self.conn_id, request_id);
                                }
                                Data::CloseVoiceCall(_) => {
                                    self.cm.voice_call_closed(self.conn_id);
                                }
                                #[cfg(target_os = "windows")]
                                Data::ClipboardNonFile(_) => {
                                    match crate::clipboard::check_clipboard_cm() {
                                        Ok(multi_clipoards) => {
                                            let mut raw_contents = bytes::BytesMut::new();
                                            let mut main_data = vec![];
                                            for c in multi_clipoards.clipboards.into_iter() {
                                                let content_len = c.content.len();
                                                let (content, next_raw) = {
                                                    // TODO: find out a better threshold
                                                    if content_len > 1024 * 3 {
                                                        raw_contents.extend(c.content);
                                                        (bytes::Bytes::new(), true)
                                                    } else {
                                                        (c.content, false)
                                                    }
                                                };
                                                main_data.push(ClipboardNonFile {
                                                    compress: c.compress,
                                                    content,
                                                    content_len,
                                                    next_raw,
                                                    width: c.width,
                                                    height: c.height,
                                                    format: c.format.value(),
                                                    special_name: c.special_name,
                                                });
                                            }
                                            allow_err!(self.stream.send(&Data::ClipboardNonFile(Some(("".to_owned(), main_data)))).await);
                                            if !raw_contents.is_empty() {
                                                allow_err!(self.stream.send_raw(raw_contents.into()).await);
                                            }
                                        }
                                        Err(e) => {
                                            log::debug!("Failed to get clipboard content. {}", e);
                                            allow_err!(self.stream.send(&Data::ClipboardNonFile(Some((format!("{}", e), vec![])))).await);
                                        }
                                    }
                                }
                                _ => {

                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(data) = self.rx.recv() => {
                    if let Err(e) = self.stream.send(&data).await {
                        log::error!("error encountered in IPC task, quitting: {}", e);
                        break;
                    }
                    match &data {
                        // The JSON header omits the payload. Empty files still need a frame.
                        Data::FileBlockFromCM { data, .. } => {
                            if let Err(e) = self.stream.send_raw(data.clone()).await {
                                log::error!("File block IPC failed: {e}");
                                break;
                            }
                        }
                        Data::SwitchPermission{name: _name, enabled: _enabled} => {
                            #[cfg(target_os = "windows")]
                            {
                                let was_enabled = self.file_clipboard.enabled(is_authorized);
                                match _name.as_str() {
                                    "keyboard" => self.file_clipboard.keyboard = *_enabled,
                                    "file" => self.file_clipboard.file = *_enabled,
                                    _ => {}
                                }
                                if was_enabled && !self.file_clipboard.enabled(is_authorized) {
                                    crate::clipboard::try_empty_clipboard_files(ClipboardSide::Host, self.conn_id);
                                }
                            }
                        }
                        Data::Authorize => {
                            self.running = true;
                            break;
                        }
                        _ => {
                        }
                    }
                },
                Some(_clip) = rx_clip.recv() => {
                    #[cfg(target_os = "windows")]
                    if self.file_clipboard.enabled(is_authorized) && ContextSend::is_enabled()
                        && crate::clipboard_file::can_send_from_host(
                            &_clip, crate::get_builtin_option(OPTION_ONE_WAY_FILE_TRANSFER) == "Y",
                        )
                    {
                        if let Err(e) = self.stream.send(&Data::ClipboardFile(_clip)).await {
                            log::debug!("File clipboard IPC closed: {e}");
                            break;
                        }
                    }
                },
                _ = file_timer.tick(), if self.rx.is_empty() && fs::read_ready(&self.read_jobs) => {
                    if let Some(log) = downloads.snapshot(&self.read_jobs) {
                        self.cm.ui_handler.file_transfer_log("transfer", &log);
                    }
                    match handle_read_jobs_tick(&mut self.read_jobs, &self.tx, self.conn_id).await {
                        Ok(Some(log)) => self.cm.ui_handler.file_transfer_log("transfer", &log),
                        Ok(None) => {}
                        Err(e) => {
                            log::error!("Error processing read jobs: {e}");
                            break;
                        }
                    }
                }
            }
        }
    }

    async fn ipc_task(stream: Connection, cm: ConnectionManager<T>) {
        log::debug!("ipc task begin");
        let (tx, rx) = mpsc::unbounded_channel::<Data>();
        let mut task_runner = Self {
            stream,
            cm,
            tx,
            rx,
            close: true,
            running: true,
            conn_id: 0,
            #[cfg(target_os = "windows")]
            file_clipboard: FileClipboardPermissions::default(),
            read_jobs: Vec::new(),
        };

        while task_runner.running {
            task_runner.run().await;
        }
        if task_runner.conn_id > 0 {
            task_runner
                .cm
                .remove_connection(task_runner.conn_id, task_runner.close);
        }
        log::debug!("ipc task end");
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
pub async fn start_ipc<T: InvokeUiCM>(cm: ConnectionManager<T>) {
    #[cfg(target_os = "windows")]
    {
        let enabled = crate::Connection::is_permission_enabled_locally(OPTION_ENABLE_FILE_TRANSFER);
        let mut lock = crate::ui_interface::IS_FILE_TRANSFER_ENABLED
            .lock()
            .unwrap();
        ContextSend::enable(enabled);
        *lock = Some(enabled);
    }
    match ipc::new_listener("_cm").await {
        Ok(mut incoming) => {
            while let Some(result) = incoming.next().await {
                match result {
                    Ok(stream) => {
                        log::debug!("Got new connection");
                        tokio::spawn(IpcTaskRunner::<T>::ipc_task(
                            Connection::new(stream),
                            cm.clone(),
                        ));
                    }
                    Err(err) => {
                        log::error!("Couldn't get cm client: {:?}", err);
                    }
                }
            }
        }
        Err(err) => {
            log::error!("Failed to start cm ipc server: {}", err);
        }
    }
    quit_cm();
}

#[cfg(target_os = "android")]
#[tokio::main(flavor = "current_thread")]
pub async fn start_listen<T: InvokeUiCM>(
    cm: ConnectionManager<T>,
    mut rx: mpsc::UnboundedReceiver<Data>,
    tx: mpsc::UnboundedSender<Data>,
) {
    let mut current_id = 0;
    let mut write_jobs: Vec<fs::TransferJob> = Vec::new();
    loop {
        match rx.recv().await {
            Some(Data::Login {
                id,
                is_file_transfer,
                is_view_camera,
                is_terminal,
                port_forward,
                peer_id,
                name,
                avatar,
                authorized,
                keyboard,
                clipboard,
                audio,
                file,
                restart,
                recording,
                block_input,
                privacy_mode,
                from_switch,
                ..
            }) => {
                current_id = id;
                cm.add_connection(
                    id,
                    is_file_transfer,
                    is_view_camera,
                    is_terminal,
                    port_forward,
                    peer_id,
                    name,
                    avatar,
                    authorized,
                    keyboard,
                    clipboard,
                    audio,
                    file,
                    restart,
                    recording,
                    block_input,
                    privacy_mode,
                    from_switch,
                    tx.clone(),
                );
            }
            Some(Data::ChatMessage { text }) => {
                cm.new_message(current_id, text);
            }
            Some(Data::FS(fs)) => {
                // Android doesn't need CM-side file reading (no need_validate_file_read_access)
                let mut read_jobs_placeholder: Vec<fs::TransferJob> = Vec::new();
                let _ = handle_fs(
                    fs,
                    &mut write_jobs,
                    &mut read_jobs_placeholder,
                    &tx,
                    current_id,
                )
                .await;
            }
            Some(Data::Close) => {
                break;
            }
            Some(Data::StartVoiceCall) => {
                cm.voice_call_started(current_id);
            }
            Some(Data::VoiceCallIncoming(request_id)) => {
                cm.voice_call_incoming(current_id, request_id);
            }
            Some(Data::CloseVoiceCall(_)) => {
                cm.voice_call_closed(current_id);
            }
            None => {
                break;
            }
            _ => {}
        }
    }
    cm.remove_connection(current_id, true);
    for job in &mut write_jobs {
        if let Err(error) = job.cancel_document().await {
            const CLEANUP_ERROR_LOG_INTERVAL: std::time::Duration =
                std::time::Duration::from_secs(60);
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

#[cfg(not(target_os = "ios"))]
type FileLog = (&'static str, String);

#[cfg(not(target_os = "ios"))]
async fn finish_write(
    jobs: &mut Vec<fs::TransferJob>,
    id: i32,
    file_num: i32,
    error: Option<String>,
    tx: &UnboundedSender<Data>,
) -> Option<FileLog> {
    // Take the job before reporting an error. A queued Done or a second bad
    // block must not commit the partial file or report a second result.
    let mut job = fs::remove_job(id, jobs)?;
    let error = match error {
        Some(error) => {
            #[cfg(target_os = "android")]
            if let Err(cleanup) = job.cancel_document().await {
                const CLEANUP_ERROR_LOG_INTERVAL: std::time::Duration =
                    std::time::Duration::from_secs(60);
                hbb_common::throttled_log!(
                    CLEANUP_ERROR_LOG_INTERVAL,
                    warn,
                    "Failed to clean up document transfer {}: {}",
                    id,
                    cleanup
                );
            }
            Some(error)
        }
        None => job.finish_receive().await.err().map(|e| e.to_string()),
    };
    match &error {
        Some(err) => send_raw(fs::new_error(id, err, file_num), tx),
        None => send_raw(fs::new_done(id, file_num), tx),
    }
    Some((
        "transfer",
        serialize_transfer_job(
            &job,
            error.is_none(),
            false,
            error.as_deref().unwrap_or_default(),
        ),
    ))
}

#[cfg(not(any(target_os = "ios")))]
async fn handle_fs(
    fs: ipc::FS,
    write_jobs: &mut Vec<fs::TransferJob>,
    read_jobs: &mut Vec<fs::TransferJob>,
    tx: &UnboundedSender<Data>,
    conn_id: i32,
) -> Option<FileLog> {
    // Android is scoped-storage only, so every peer supplied path has to stay inside the
    // app workspace. This is the filesystem boundary, keep it enforced here even though
    // `Connection` rejects out-of-workspace requests earlier as well.
    #[cfg(target_os = "android")]
    {
        // (path, job id, file num, allow empty) of the peer supplied path this message
        // acts on.
        let checked: Option<(&str, i32, i32, bool)> = match &fs {
            ipc::FS::ReadEmptyDirs { dir, .. } => Some((dir.as_str(), -1, -1, false)),
            ipc::FS::ReadDir { dir, .. } => Some((dir.as_str(), -1, -1, true)),
            ipc::FS::RemoveDir { path, id, .. } | ipc::FS::CreateDir { path, id } => {
                Some((path.as_str(), *id, 0, false))
            }
            ipc::FS::Rename { path, id, .. } => Some((path.as_str(), *id, 0, false)),
            ipc::FS::RemoveFile { path, id, file_num } => {
                Some((path.as_str(), *id, *file_num, false))
            }
            ipc::FS::ReadAllFiles { path, id, .. } => Some((path.as_str(), *id, -1, false)),
            ipc::FS::NewWrite {
                path, id, file_num, ..
            }
            | ipc::FS::ReadFile {
                path, id, file_num, ..
            } => Some((path.as_str(), *id, *file_num, false)),
            _ => None,
        };
        if let Some((path, id, file_num, allow_empty)) = checked {
            if !crate::common::is_peer_path_allowed_async(path, allow_empty).await {
                log::warn!("Reject file operation outside the app workspace");
                let msg = match &fs {
                    ipc::FS::ReadDir { .. } => {
                        fs::new_directory_error(path, false, "Permission denied")
                    }
                    ipc::FS::ReadEmptyDirs { .. } => {
                        fs::new_directory_error(path, true, "Permission denied")
                    }
                    _ => fs::new_error(id, "Permission denied", file_num),
                };
                send_raw(msg, tx);
                return None;
            }
        }
        if let ipc::FS::Rename { path, new_name, id } = &fs {
            let destination = std::path::Path::new(path)
                .parent()
                .map(|parent| parent.join(new_name));
            let allowed = match destination.as_deref().and_then(std::path::Path::to_str) {
                Some(path) => crate::common::is_peer_path_allowed_async(path, false).await,
                None => false,
            };
            if !allowed {
                log::warn!(
                    "Reject rename destination outside the app workspace: {:?}",
                    destination
                );
                send_raw(fs::new_error(*id, "Permission denied", 0), tx);
                return None;
            }
        }
    }
    match fs {
        ipc::FS::ReadEmptyDirs {
            dir,
            include_hidden,
        } => {
            read_empty_dirs(&dir, include_hidden, tx).await;
        }
        ipc::FS::ReadDir {
            dir,
            include_hidden,
        } => {
            read_dir(&dir, include_hidden, tx).await;
        }
        ipc::FS::RemoveDir {
            path,
            id,
            recursive,
        } => {
            let target = fs::get_path(&path);
            return Some(
                file_action(
                    id,
                    0,
                    tx,
                    "remove",
                    serde_json::json!({ "connId": conn_id, "path": path, "dir": true }),
                    move || remove_dir(target, recursive),
                )
                .await,
            );
        }
        ipc::FS::RemoveFile { path, id, file_num } => {
            return Some(
                file_action(
                    id,
                    file_num,
                    tx,
                    "remove",
                    serde_json::json!({ "connId": conn_id, "path": path, "dir": false }),
                    move || fs::remove_file(&path),
                )
                .await,
            );
        }
        ipc::FS::CreateDir { path, id } => {
            return Some(
                file_action(
                    id,
                    0,
                    tx,
                    "create_dir",
                    serde_json::json!({ "connId": conn_id, "path": path, "dir": true }),
                    move || fs::create_dir(&path),
                )
                .await,
            );
        }
        ipc::FS::NewWrite {
            path,
            id,
            file_num,
            mut files,
            overwrite_detection,
            total_size,
            conn_id,
        } => {
            // Convert files to FileEntry
            let file_entries: Vec<FileEntry> = files
                .drain(..)
                .map(|f| FileEntry {
                    name: f.0,
                    modified_time: f.1,
                    ..Default::default()
                })
                .collect();

            // cm has no show_hidden context
            // dummy remote, show_hidden, is_remote
            let mut job = fs::TransferJob::new_write(
                id,
                fs::JobType::Generic,
                "".to_string(),
                fs::DataSource::FilePath(PathBuf::from(&path)),
                file_num,
                false,
                false,
                overwrite_detection,
            );
            if let Err(e) = job.set_files(file_entries) {
                log::warn!("Reject unsafe transfer file list for {}: {}", path, e);
                send_raw(fs::new_error(id, e, file_num), tx);
                return None;
            }
            job.total_size = total_size;
            job.conn_id = conn_id;
            write_jobs.push(job);
        }
        ipc::FS::CancelWrite { id } => {
            if let Some(job) = fs::remove_job(id, write_jobs) {
                #[cfg(target_os = "android")]
                let mut job = job;
                #[cfg(target_os = "android")]
                if let Err(error) = job.cancel_document().await {
                    send_raw(fs::new_error(id, error, job.file_num()), tx);
                }
                job.remove_download_file();
                return Some(("transfer", serialize_transfer_job(&job, false, true, "")));
            }
        }
        ipc::FS::WriteDone { id, file_num } => {
            return finish_write(write_jobs, id, file_num, None, tx).await;
        }
        ipc::FS::WriteError { id, file_num, err } => {
            return finish_write(write_jobs, id, file_num, Some(err), tx).await;
        }
        ipc::FS::WriteBlock {
            id,
            file_num,
            data,
            compressed,
        } => {
            if let Some(job) = fs::get_job(id, write_jobs) {
                if let Err(err) = job
                    .write(FileTransferBlock {
                        id,
                        file_num,
                        data,
                        compressed,
                        ..Default::default()
                    })
                    .await
                {
                    return finish_write(write_jobs, id, file_num, Some(err.to_string()), tx).await;
                }
            }
        }
        ipc::FS::CheckDigest {
            id,
            file_num,
            file_size,
            last_modified,
            is_upload,
            is_resume,
        } => {
            if let Some(job) = fs::get_job(id, write_jobs) {
                let mut req = FileTransferSendConfirmRequest {
                    id,
                    file_num,
                    union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(0)),
                    ..Default::default()
                };
                let digest = FileTransferDigest {
                    id,
                    file_num,
                    last_modified,
                    file_size,
                    ..Default::default()
                };
                if let Some(file) = job.files().get(file_num as usize) {
                    if let fs::DataSource::FilePath(p) = &job.data_source {
                        let path = get_string(&fs::TransferJob::join(p, &file.name));
                        if !job.set_digest(file_num, file_size, last_modified) {
                            return None;
                        }
                        #[cfg(target_os = "android")]
                        let digest_result = if fs::android::is_path(path.as_ref()) {
                            spawn_blocking(move || {
                                is_write_need_confirmation(is_resume, &path, &digest)
                            })
                            .await
                            .map_err(hbb_common::anyhow::Error::from)
                            .and_then(|result| result)
                        } else {
                            is_write_need_confirmation(is_resume, &path, &digest)
                        };
                        #[cfg(not(target_os = "android"))]
                        let digest_result = is_write_need_confirmation(is_resume, &path, &digest);
                        match digest_result {
                            Ok(digest_result) => {
                                match digest_result {
                                    DigestCheckResult::IsSame => {
                                        req.set_skip(true);
                                        let msg_out = new_send_confirm(req);
                                        send_raw(msg_out, &tx);
                                    }
                                    DigestCheckResult::NeedConfirm(mut digest) => {
                                        // upload to server, but server has the same file, request
                                        digest.is_upload = is_upload;
                                        let mut msg_out = Message::new();
                                        let mut fr = FileResponse::new();
                                        fr.set_digest(digest);
                                        msg_out.set_file_response(fr);
                                        send_raw(msg_out, &tx);
                                    }
                                    DigestCheckResult::NoSuchFile => {
                                        job.expect_new_upload(file_num);
                                        let msg_out = new_send_confirm(req);
                                        send_raw(msg_out, &tx);
                                    }
                                }
                            }
                            Err(err) => {
                                return finish_write(
                                    write_jobs,
                                    id,
                                    file_num,
                                    Some(err.to_string()),
                                    tx,
                                )
                                .await;
                            }
                        }
                    }
                }
            }
        }
        ipc::FS::SendConfirm(bytes) => {
            if let Ok(r) = FileTransferSendConfirmRequest::parse_from_bytes(&bytes) {
                if let Some(job) = fs::get_job(r.id, write_jobs) {
                    if let Err(error) = job.resume_upload(r.file_num, r.offset_blk()).await {
                        return finish_write(
                            write_jobs,
                            r.id,
                            r.file_num,
                            Some(error.to_string()),
                            tx,
                        )
                        .await;
                    }
                }
            }
        }
        ipc::FS::Rename { id, path, new_name } => {
            return Some(
                file_action(
                    id,
                    0,
                    tx,
                    "rename",
                    serde_json::json!({ "connId": conn_id, "path": path, "newName": new_name }),
                    move || fs::rename_file(&path, &new_name),
                )
                .await,
            );
        }
        ipc::FS::ReadFile {
            path,
            id,
            file_num,
            include_hidden,
            conn_id,
            overwrite_detection,
        } => {
            start_read_job(
                path,
                file_num,
                include_hidden,
                id,
                conn_id,
                overwrite_detection,
                read_jobs,
                tx,
            )
            .await;
        }
        // Cancel an ongoing read job (file transfer from server to client).
        // Note: This only cancels jobs in `read_jobs`. It does NOT cancel `ReadAllFiles`
        // operations, which are one-shot directory scans that complete quickly and don't
        // have persistent job tracking.
        ipc::FS::CancelRead { id, conn_id: _ } => {
            if let Some(job) = fs::remove_job(id, read_jobs) {
                return Some(("transfer", serialize_transfer_job(&job, false, true, "")));
            }
        }
        ipc::FS::SendConfirmForRead {
            id,
            file_num,
            skip,
            offset_blk,
            conn_id: _,
        } => {
            if let Some(job) = fs::get_job(id, read_jobs) {
                let req = FileTransferSendConfirmRequest {
                    id,
                    file_num,
                    union: if skip {
                        Some(file_transfer_send_confirm_request::Union::Skip(true))
                    } else {
                        Some(file_transfer_send_confirm_request::Union::OffsetBlk(
                            offset_blk,
                        ))
                    },
                    ..Default::default()
                };
                job.confirm(&req).await;
            }
        }
        // Recursively list all files in a directory.
        // This is a one-shot operation that cannot be cancelled via CancelRead.
        // The operation typically completes quickly as it only reads directory metadata,
        // not file contents. File count is limited by `check_file_count_limit()`.
        ipc::FS::ReadAllFiles {
            path,
            id,
            include_hidden,
            conn_id,
        } => {
            read_all_files(path, include_hidden, id, conn_id, tx).await;
        }
        _ => {}
    }
    None
}

/// Start a read job in CM for file transfer from server to client (Windows only).
///
/// This creates a `TransferJob` using `new_read()`, validates it, and sends the
/// initial file list back to Connection via IPC.
///
/// NOTE: This is the CM-side equivalent of `create_and_start_read_job()` in
/// `src/server/connection.rs`. On non-Windows platforms, Connection handles
/// read jobs directly. Both use `TransferJob::new_read()` with similar logic.
/// When modifying job creation or validation, ensure both paths stay in sync.
#[cfg(not(any(target_os = "ios")))]
async fn start_read_job(
    path: String,
    file_num: i32,
    include_hidden: bool,
    id: i32,
    conn_id: i32,
    overwrite_detection: bool,
    read_jobs: &mut Vec<fs::TransferJob>,
    tx: &UnboundedSender<Data>,
) {
    let path_clone = path.clone();
    let result = spawn_blocking(move || -> ResultType<fs::TransferJob> {
        let data_source = fs::DataSource::FilePath(PathBuf::from(&path));
        fs::TransferJob::new_read(
            id,
            fs::JobType::Generic,
            "".to_string(),
            data_source,
            file_num,
            include_hidden,
            true,
            overwrite_detection,
        )
    })
    .await;

    match result {
        Ok(Ok(mut job)) => {
            // Optional: enforce file count limit for CM-side jobs to avoid
            // excessive I/O. This is applied on the job's file list produced
            // by `new_read`, similar to how AllFiles uses the same helper.
            if let Err(msg) = check_file_count_limit(job.files().len()) {
                if let Err(e) = tx.send(Data::ReadJobInitResult {
                    id,
                    file_num,
                    include_hidden,
                    conn_id,
                    result: Err(msg),
                }) {
                    log::error!("error sending ReadJobInitResult via IPC: {}", e);
                }
                return;
            }

            // Build FileDirectory from the job's file list and serialize
            let files = job.files().to_owned();
            let mut dir = FileDirectory::new();
            dir.id = id;
            dir.path = path_clone.clone();
            dir.entries = files.clone().into();

            let dir_bytes = match dir.write_to_bytes() {
                Ok(bytes) => bytes,
                Err(e) => {
                    if let Err(e) = tx.send(Data::ReadJobInitResult {
                        id,
                        file_num,
                        include_hidden,
                        conn_id,
                        result: Err(format!("serialize failed: {}", e)),
                    }) {
                        log::error!("error sending ReadJobInitResult via IPC: {}", e);
                    }
                    return;
                }
            };

            if let Err(e) = tx.send(Data::ReadJobInitResult {
                id,
                file_num,
                include_hidden,
                conn_id,
                result: Ok(dir_bytes),
            }) {
                log::error!("error sending ReadJobInitResult via IPC: {}", e);
            }

            // Attach connection id so CM can route read blocks back correctly
            job.conn_id = conn_id;
            read_jobs.push(job);
        }
        Ok(Err(e)) => {
            if let Err(e) = tx.send(Data::ReadJobInitResult {
                id,
                file_num,
                include_hidden,
                conn_id,
                result: Err(format!("validation failed: {}", e)),
            }) {
                log::error!("error sending ReadJobInitResult via IPC: {}", e);
            }
        }
        Err(e) => {
            if let Err(e) = tx.send(Data::ReadJobInitResult {
                id,
                file_num,
                include_hidden,
                conn_id,
                result: Err(format!("validation task failed: {}", e)),
            }) {
                log::error!("error sending ReadJobInitResult via IPC: {}", e);
            }
        }
    }
}

#[cfg(not(target_os = "ios"))]
async fn handle_read_jobs_tick(
    jobs: &mut Vec<fs::TransferJob>,
    tx: &UnboundedSender<Data>,
    conn_id: i32,
) -> ResultType<Option<String>> {
    let mut log = None;
    let message = match fs::next_read_event(jobs).await {
        None => return Ok(None),
        Some(fs::ReadEvent::Digest(digest)) => Data::FileDigestFromCM {
            id: digest.id,
            file_num: digest.file_num,
            last_modified: digest.last_modified,
            file_size: digest.file_size,
            is_resume: digest.is_resume,
            conn_id,
        },
        Some(fs::ReadEvent::Block(block)) => Data::FileBlockFromCM {
            id: block.id,
            file_num: block.file_num,
            data: block.data,
            compressed: block.compressed,
            conn_id,
        },
        Some(fs::ReadEvent::Finished {
            job,
            file_num,
            error,
        }) => {
            log = Some(serialize_transfer_job(
                &job,
                error.is_none(),
                false,
                error.as_deref().unwrap_or_default(),
            ));
            match error {
                Some(err) => Data::FileReadError {
                    id: job.id,
                    file_num,
                    err,
                    conn_id,
                },
                None => Data::FileReadDone {
                    id: job.id,
                    file_num,
                    conn_id,
                },
            }
        }
    };
    tx.send(message)
        .map_err(|_| hbb_common::anyhow::anyhow!("File transfer connection closed"))?;
    Ok(log)
}

#[cfg(not(any(target_os = "ios")))]
async fn read_all_files(
    path: String,
    include_hidden: bool,
    id: i32,
    conn_id: i32,
    tx: &UnboundedSender<Data>,
) {
    let path_clone = path.clone();
    let result = spawn_blocking(move || fs::files_for_removal(&path, include_hidden)).await;

    let result = match result {
        Ok(Ok(files)) => {
            // Check file count limit to prevent excessive I/O and resource usage
            if let Err(msg) = check_file_count_limit(files.len()) {
                Err(msg)
            } else {
                // Serialize FileDirectory to protobuf bytes
                let mut fd = FileDirectory::new();
                fd.id = id;
                fd.path = path_clone.clone();
                fd.entries = files.into();
                match fd.write_to_bytes() {
                    Ok(bytes) => Ok(bytes),
                    Err(e) => Err(format!("serialize failed: {}", e)),
                }
            }
        }
        Ok(Err(e)) => Err(format!("{}", e)),
        Err(e) => Err(format!("task failed: {}", e)),
    };

    if let Err(e) = tx.send(Data::AllFilesResult {
        id,
        conn_id,
        path: path_clone,
        result,
    }) {
        log::error!("error sending AllFilesResult via IPC: {}", e);
    }
}

#[cfg(not(target_os = "ios"))]
async fn read_empty_dirs(dir: &str, include_hidden: bool, tx: &UnboundedSender<Data>) {
    let path = dir.to_owned();
    let result = spawn_blocking(move || fs::get_empty_dirs_recursive(&path, include_hidden)).await;
    let msg = match result {
        Ok(Ok(empty_dirs)) => {
            let mut msg = Message::new();
            msg.mut_file_response()
                .set_empty_dirs(ReadEmptyDirsResponse {
                    path: dir.to_owned(),
                    empty_dirs,
                    ..Default::default()
                });
            msg
        }
        Ok(Err(err)) => fs::new_directory_error(dir, true, err),
        Err(err) => fs::new_directory_error(dir, true, err),
    };
    send_raw(msg, tx);
}

#[cfg(not(target_os = "ios"))]
async fn read_dir(dir: &str, include_hidden: bool, tx: &UnboundedSender<Data>) {
    let path = {
        if dir.is_empty() {
            #[cfg(target_os = "android")]
            let home = fs::get_path(&fs::get_home_as_string());
            #[cfg(not(target_os = "android"))]
            let home = Config::get_home();
            home
        } else {
            fs::get_path(dir)
        }
    };
    let result = spawn_blocking(move || fs::read_dir(&path, include_hidden)).await;
    let msg_out = match result {
        Ok(Ok(fd)) => {
            let mut msg = Message::new();
            msg.mut_file_response().set_dir(fd);
            msg
        }
        Ok(Err(err)) => fs::new_directory_error(dir, false, err),
        Err(err) => fs::new_directory_error(dir, false, err),
    };
    send_raw(msg_out, tx);
}

#[cfg(not(target_os = "ios"))]
async fn file_action(
    id: i32,
    file_num: i32,
    tx: &UnboundedSender<Data>,
    action: &'static str,
    mut entry: serde_json::Value,
    run: impl FnOnce() -> ResultType<()> + Send + 'static,
) -> FileLog {
    let result = spawn_blocking(run)
        .await
        .map_err(hbb_common::anyhow::Error::from)
        .and_then(|result| result);
    entry["id"] = id.into();
    match result {
        Ok(()) => send_raw(fs::new_done(id, file_num), tx),
        Err(err) => {
            entry["error"] = err.to_string().into();
            send_raw(fs::new_error(id, err, file_num), tx);
        }
    }
    (action, entry.to_string())
}

#[cfg(not(target_os = "ios"))]
fn remove_dir(path: PathBuf, recursive: bool) -> ResultType<()> {
    #[cfg(target_os = "android")]
    if fs::android::is_path(&path) {
        return if recursive {
            fs::android::remove_empty_tree(&fs::get_string(&path))
        } else {
            fs::android::remove_empty_dir(&fs::get_string(&path))
        };
    }
    if recursive {
        fs::remove_all_empty_dir(&path)
    } else {
        std::fs::remove_dir(&path).map_err(Into::into)
    }
}

#[cfg(not(any(target_os = "ios")))]
fn send_raw(msg: Message, tx: &UnboundedSender<Data>) {
    match msg.write_to_bytes() {
        Ok(bytes) => {
            allow_err!(tx.send(Data::RawMessage(bytes)));
        }
        err => allow_err!(err),
    }
}

#[cfg(windows)]
fn cm_inner_send(id: i32, data: Data) {
    let lock = CLIENTS.read().unwrap();
    if id != 0 {
        if let Some(s) = lock.get(&id) {
            allow_err!(s.tx.send(data));
        }
    } else {
        for s in lock.values() {
            allow_err!(s.tx.send(data.clone()));
        }
    }
}

pub fn can_elevate() -> bool {
    #[cfg(windows)]
    return !crate::platform::is_installed();
    #[cfg(not(windows))]
    return false;
}

pub fn elevate_portable(_id: i32) {
    #[cfg(windows)]
    {
        let lock = CLIENTS.read().unwrap();
        if let Some(s) = lock.get(&_id) {
            allow_err!(s.tx.send(ipc::Data::DataPortableService(
                ipc::DataPortableService::RequestStart
            )));
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn handle_incoming_voice_call(id: i32, request_id: String, accept: bool) {
    #[cfg(not(target_os = "ios"))]
    if let Some(client) = CLIENTS.read().unwrap().get(&id).filter(|c| {
        c.authorized && !c.disconnected && c.voice_request_id.as_ref() == Some(&request_id)
    }) {
        allow_err!(client.tx.send(Data::VoiceCallResponse {
            request_id,
            accepted: accept
        }));
    }
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn close_voice_call(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        // Not handled in iOS yet.
        #[cfg(not(any(target_os = "ios")))]
        allow_err!(client.tx.send(Data::CloseVoiceCall("".to_owned())));
    };
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn quit_cm() {
    // in case of std::process::exit not work
    log::info!("quit cm");
    CLIENTS.write().unwrap().clear();
    // `quit_gui()` ends the process on Windows and macOS, but on Linux it calls
    // `gtk_main_quit()`, which has no effect in the Flutter connection manager:
    // `flutter/linux/main.cc` runs `g_application_run()` (GtkApplication), so
    // `gtk_main()` is never called. Exit directly instead, otherwise this
    // process keeps running while no longer serving the `_cm` ipc endpoint, so
    // the server can't reuse it and spawns one more connection manager.
    //
    // NOTE: a client merely disconnecting does not come here, the Flutter side
    // closes the window then, so this is a fallback rather than an explanation
    // for the stale processes of #15698.
    #[cfg(all(target_os = "linux", feature = "flutter"))]
    std::process::exit(0);
    #[cfg(not(all(target_os = "linux", feature = "flutter")))]
    crate::platform::quit_gui();
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::ipc::Data;
    use base::message_proto::{FileDirectory, Message};
    use hbb_common::tokio::{runtime::Runtime, sync::mpsc::unbounded_channel};
    use std::fs;

    #[test]
    fn reopened_controls_reflect_only_queued_session_changes() {
        let (tx, mut rx) = unbounded_channel();
        let mut client = Client {
            id: 1,
            authorized: true,
            disconnected: false,
            is_file_transfer: false,
            is_view_camera: false,
            is_terminal: false,
            port_forward: String::new(),
            name: String::new(),
            avatar: String::new(),
            peer_id: String::new(),
            keyboard: true,
            clipboard: true,
            audio: true,
            file: true,
            restart: true,
            recording: true,
            block_input: true,
            privacy_mode: true,
            from_switch: false,
            in_voice_call: false,
            incoming_voice_call: false,
            voice_request_id: None,
            tx,
        };
        let mut terminal = Client {
            id: 2,
            is_terminal: true,
            ..client.clone()
        };
        terminal.switch_permission("keyboard".into(), false);
        assert!(terminal.keyboard && rx.try_recv().is_err());
        for name in [
            "keyboard",
            "clipboard",
            "file",
            "restart",
            "audio",
            "recording",
            "block_input",
            "privacy_mode",
        ] {
            client.switch_permission(name.into(), false);
            assert!(
                matches!(rx.try_recv(), Ok(Data::SwitchPermission { name: key, enabled: false }) if key == name)
            );
            assert_eq!(serde_json::to_value(&client).unwrap()[name], false);
            assert_eq!(serde_json::to_value(&terminal).unwrap()[name], true);
        }
        client.disconnected = true;
        client.switch_permission("audio".into(), true);
        assert!(!client.audio && rx.try_recv().is_err());
        drop(rx);
        client.disconnected = false;
        client.switch_permission("audio".into(), true);
        assert!(!client.audio);
    }

    #[test]
    fn file_clipboard_opt_in_survives_approval_and_respects_revocation() {
        let mut grants = FileClipboardPermissions::default();
        grants.requested = true;
        grants.keyboard = true;
        assert!(!grants.enabled(true));
        grants.file = true;
        assert!(!grants.enabled(false));
        assert!(grants.enabled(true));
        grants.keyboard = false;
        assert!(!grants.enabled(true));
        grants.keyboard = true;
        grants.file = false;
        assert!(!grants.enabled(true));
        grants.file = true;
        assert!(grants.enabled(true));
        grants.requested = false;
        assert!(!grants.enabled(true));
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[tokio::test]
    async fn mutation_log_matches_disk_result_and_peer_reply() {
        let folder = std::env::temp_dir().join(format!("action-{}", uuid::Uuid::new_v4()));
        let path = folder.to_string_lossy().into_owned();
        let (tx, mut replies) = unbounded_channel();
        for (name, success) in [("remove", false), ("create_dir", true), ("remove", true)] {
            let action = if name == "create_dir" {
                ipc::FS::CreateDir {
                    id: 1,
                    path: path.clone(),
                }
            } else {
                ipc::FS::RemoveDir {
                    id: 1,
                    path: path.clone(),
                    recursive: false,
                }
            };
            let (event, json) = handle_fs(action, &mut Vec::new(), &mut Vec::new(), &tx, 5)
                .await
                .unwrap();
            assert_eq!(event, name);
            assert_eq!(folder.is_dir(), name == "create_dir");
            let entry: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(entry["connId"], 5);
            assert_eq!(entry["path"], path);
            assert_eq!(entry["dir"], true);
            let Data::RawMessage(bytes) = replies.try_recv().unwrap() else {
                panic!("expected file reply")
            };
            let msg = Message::parse_from_bytes(&bytes).unwrap();
            if success {
                assert_eq!(msg.file_response().done().id, 1);
                assert!(entry.get("error").is_none());
            } else {
                assert_eq!(msg.file_response().error().id, 1);
                assert_eq!(entry["error"], msg.file_response().error().error);
            }
        }
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[tokio::test]
    async fn upload_error_wins_over_queued_done() {
        let dir = std::env::temp_dir().join(format!("upload-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let target = dir.join("existing");
        fs::write(&target, b"original").unwrap();
        let (tx, mut replies) = unbounded_channel();
        let mut logs = Vec::new();
        let mut jobs = Vec::new();
        for message in [
            ipc::FS::NewWrite {
                path: target.to_string_lossy().into_owned(),
                id: 1,
                file_num: 0,
                files: vec![(String::new(), 0)],
                overwrite_detection: false,
                total_size: 4,
                conn_id: 1,
            },
            ipc::FS::WriteBlock {
                id: 1,
                file_num: 0,
                data: b"ok".to_vec().into(),
                compressed: false,
            },
            ipc::FS::WriteBlock {
                id: 1,
                file_num: 0,
                data: b"bad".to_vec().into(),
                compressed: true,
            },
            ipc::FS::WriteDone { id: 1, file_num: 1 },
        ] {
            logs.extend(handle_fs(message, &mut jobs, &mut Vec::new(), &tx, 1).await);
        }
        assert!(jobs.is_empty());
        let Data::RawMessage(bytes) = replies.try_recv().unwrap() else {
            panic!("missing error")
        };
        assert_eq!(
            Message::parse_from_bytes(&bytes)
                .unwrap()
                .file_response()
                .error()
                .id,
            1
        );
        assert!(replies.try_recv().is_err());
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].0, "transfer");
        let entry: serde_json::Value = serde_json::from_str(&logs[0].1).unwrap();
        assert_eq!(entry["done"], false);
        assert!(!entry["error"].as_str().unwrap().is_empty());
        assert_eq!(fs::read(target).unwrap(), b"original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[tokio::test]
    async fn delayed_confirmation_cannot_skip_the_next_file() {
        use base::fs::{DataSource, JobType, TransferJob};

        let dir = std::env::temp_dir().join(format!("confirmation-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        for name in ["a.txt", "b.txt"] {
            fs::write(dir.join(name), b"abc").unwrap();
        }
        let mut jobs = vec![TransferJob::new_read(
            5,
            JobType::Generic,
            String::new(),
            DataSource::FilePath(dir.clone()),
            0,
            false,
            false,
            true,
        )
        .unwrap()];
        let (tx, mut replies) = unbounded_channel();
        for file_num in [0, 1] {
            assert!(base::fs::read_ready(&jobs));
            assert!(handle_read_jobs_tick(&mut jobs, &tx, 1)
                .await
                .unwrap()
                .is_none());
            assert!(!base::fs::read_ready(&jobs));
            let Data::FileDigestFromCM {
                file_num: index, ..
            } = replies.try_recv().unwrap()
            else {
                panic!("missing file digest");
            };
            assert_eq!(index, file_num);
            // The second reply is a duplicate of the first file's skip.
            let reply = ipc::FS::SendConfirmForRead {
                id: 5,
                file_num: 0,
                skip: true,
                offset_blk: 0,
                conn_id: 1,
            };
            assert!(handle_fs(reply, &mut Vec::new(), &mut jobs, &tx, 1)
                .await
                .is_none());
        }
        assert_eq!(jobs[0].file_num(), 1);
        assert!(jobs[0].file_is_waiting());
        drop(jobs);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(not(any(target_os = "ios")))]
    fn read_all_files_success() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let (tx, mut rx) = unbounded_channel();
            let dir = std::env::temp_dir().join(format!("read-all-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("test.txt"), b"hello").unwrap();

            let path_str = dir.to_string_lossy().to_string();
            super::read_all_files(path_str.clone(), false, 1, 2, &tx).await;

            match rx.recv().await.unwrap() {
                Data::AllFilesResult { result, .. } => {
                    let bytes = result.unwrap();
                    let fd = FileDirectory::parse_from_bytes(&bytes).unwrap();
                    assert!(!fd.entries.is_empty());
                }
                _ => panic!("unexpected data"),
            }
            fs::remove_dir_all(&dir).unwrap();
        });
    }

    #[tokio::test]
    #[cfg(not(target_os = "ios"))]
    async fn directory_replies_identify_the_request_after_a_folder_disappears() {
        let (tx, mut rx) = unbounded_channel();
        let dir = std::env::temp_dir().join(format!("read-dir-{}", uuid::Uuid::new_v4()));
        let path = dir.to_str().unwrap();
        fs::create_dir(&dir).unwrap();
        let mut response = || match rx.try_recv().unwrap() {
            Data::RawMessage(bytes) => Message::parse_from_bytes(&bytes)
                .unwrap()
                .take_file_response(),
            _ => panic!("unexpected response"),
        };
        super::read_dir(path, false, &tx).await;
        assert_eq!(response().dir().path, path);
        super::read_empty_dirs(path, false, &tx).await;
        assert_eq!(response().empty_dirs().empty_dirs[0].path, path);
        fs::remove_dir(&dir).unwrap();

        super::read_dir(path, false, &tx).await;
        super::read_empty_dirs(path, false, &tx).await;
        for id in [0, -1] {
            let err = response().take_error();
            assert_eq!(err.id, id);
            assert_eq!(err.directory_path.as_deref(), Some(path));
            assert!(!err.error.is_empty());
        }
    }
}
