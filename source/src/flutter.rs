use crate::{
    client::*,
    flutter_ffi::{EventToUI, SessionID},
    ui_session_interface::{InvokeUiSession, Session},
};
use flutter_rust_bridge::StreamSink;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use hbb_common::dlopen::{
    symbor::{Library, Symbol},
    Error as LibError,
};
use hbb_common::{
    anyhow::anyhow, bail, config::LocalConfig, get_version_number, log,
    rendezvous_proto::ConnType, ResultType,
};
use base::{config::keys, message_proto::*};
use serde::Serialize;
use serde_json::json;
#[cfg(target_os = "windows")]
use std::io::{Error as IoError, ErrorKind as IoErrorKind};
use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    os::raw::{c_char, c_int, c_void},
    str::FromStr,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, RwLock,
    },
};

/// tag "main" for [Desktop Main Page] and [Mobile (Client and Server)] (the mobile don't need multiple windows, only one global event stream is needed)
/// tag "cm" only for [Desktop CM Page]
pub(crate) const APP_TYPE_MAIN: &str = "main";
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) const APP_TYPE_CM: &str = "cm";
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) const APP_TYPE_CM: &str = "main";

#[cfg(target_os = "macos")]
const CORE_MAIN_EXIT_SUCCESS: i32 = 0;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn exit_failed_command(err: hbb_common::anyhow::Error) -> ! {
    // Both native runners interpret a missing UI request as a successful command.
    eprintln!("Command failed: {err}");
    log::error!("Command failed: {err}");
    crate::common::global_clean();
    std::process::exit(1);
}

// Do not remove the following constants.
// Uncomment them when they are used.
// pub(crate) const APP_TYPE_DESKTOP_REMOTE: &str = "remote";
// pub(crate) const APP_TYPE_DESKTOP_FILE_TRANSFER: &str = "file transfer";
// pub(crate) const APP_TYPE_DESKTOP_PORT_FORWARD: &str = "port forward";

pub type FlutterSession = Arc<Session<FlutterHandler>>;

// Peer decoders can feed several windows. Once one compositor cannot import
// textures, send frames usable by all views for the rest of this process.
// The preference in LocalConfig is never changed by a graphics failure.
#[cfg(windows)]
static SOFTWARE_FRAMES: AtomicBool = AtomicBool::new(false);

pub(crate) fn supports_external_textures() -> bool {
    #[cfg(windows)]
    return !SOFTWARE_FRAMES.load(Ordering::Acquire);
    #[cfg(not(windows))]
    true
}

#[cfg(windows)]
#[no_mangle]
pub extern "C" fn geodomdesk_use_software_frames() -> c_int {
    if !SOFTWARE_FRAMES.swap(true, Ordering::AcqRel) {
        refresh_texture_render();
    }
    (!crate::ui_interface::use_texture_render()) as c_int
}

pub(crate) fn refresh_texture_render() {
    let enabled = crate::ui_interface::use_texture_render();
    let value = if enabled { "Y" } else { "N" };
    for session in sessions::get_sessions() {
        if session.is_default() || session.is_view_camera() {
            session
                .ui_handler
                .use_texture_render
                .store(enabled, Ordering::Release);
            session.push_event("use_texture_render", &[("v", value)], &[]);
            session.use_texture_render_changed();
        }
    }
}

lazy_static::lazy_static! {
    pub(crate) static ref CUR_SESSION_ID: RwLock<SessionID> = Default::default(); // For desktop only
    static ref GLOBAL_EVENT_STREAM: RwLock<HashMap<String, StreamSink<String>>> = Default::default(); // rust to dart event channel
}

#[cfg(target_os = "windows")]
lazy_static::lazy_static! {
    pub static ref TEXTURE_RGBA_RENDERER_PLUGIN: Result<Library, LibError> = load_plugin_in_app_path("texture_rgba_renderer_plugin.dll");
}

#[cfg(target_os = "linux")]
lazy_static::lazy_static! {
    pub static ref TEXTURE_RGBA_RENDERER_PLUGIN: Result<Library, LibError> = Library::open("libtexture_rgba_renderer_plugin.so");
}

#[cfg(target_os = "macos")]
lazy_static::lazy_static! {
    pub static ref TEXTURE_RGBA_RENDERER_PLUGIN: Result<Library, LibError> = Library::open_self();
}

#[cfg(target_os = "windows")]
lazy_static::lazy_static! {
    pub static ref TEXTURE_GPU_RENDERER_PLUGIN: Result<Library, LibError> = load_plugin_in_app_path("flutter_gpu_texture_renderer_plugin.dll");
}

// Move this function into `src/platform/windows.rs` if there're more calls to load plugins.
// Load dll with full path.
#[cfg(target_os = "windows")]
fn load_plugin_in_app_path(dll_name: &str) -> Result<Library, LibError> {
    match std::env::current_exe() {
        Ok(exe_file) => {
            if let Some(cur_dir) = exe_file.parent() {
                let full_path = cur_dir.join(dll_name);
                if !full_path.exists() {
                    Err(LibError::OpeningLibraryError(IoError::new(
                        IoErrorKind::NotFound,
                        format!("{} not found", dll_name),
                    )))
                } else {
                    Library::open(full_path)
                }
            } else {
                Err(LibError::OpeningLibraryError(IoError::new(
                    IoErrorKind::Other,
                    format!(
                        "Invalid exe parent for {}",
                        exe_file.to_string_lossy().as_ref()
                    ),
                )))
            }
        }
        Err(e) => Err(LibError::OpeningLibraryError(e)),
    }
}

/// FFI for rustdesk core's main entry.
/// Return true if the app should continue running with UI(possibly Flutter), false if the app should exit.
/// On macOS, command-only paths exit here because the Swift caller ignores
/// the return value; update failures must therefore use a non-zero exit status.
#[cfg(not(windows))]
#[no_mangle]
pub extern "C" fn rustdesk_core_main() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use hbb_common::libc;

        // Native runners bypass Rust's startup, which normally ignores SIGPIPE.
        if unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) } == libc::SIG_ERR {
            eprintln!("Failed to ignore SIGPIPE: {}", std::io::Error::last_os_error());
            std::process::exit(1);
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    match crate::core_main::core_main() {
        Some(crate::core_main::CoreMainAction::StartUi(_)) => return true,
        Some(crate::core_main::CoreMainAction::ExitFailure(err)) => exit_failed_command(err),
        None => {
            #[cfg(target_os = "macos")]
            std::process::exit(CORE_MAIN_EXIT_SUCCESS);
        }
    }
    #[cfg(not(target_os = "macos"))]
    false
}

#[cfg(target_os = "macos")]
#[no_mangle]
pub extern "C" fn handle_applicationShouldOpenUntitledFile() {
    crate::platform::macos::handle_application_should_open_untitled_file();
}

#[cfg(windows)]
#[no_mangle]
pub extern "C" fn rustdesk_core_main_args(args_len: *mut c_int) -> *mut *mut c_char {
    unsafe { std::ptr::write(args_len, 0) };
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        match crate::core_main::core_main() {
            Some(crate::core_main::CoreMainAction::StartUi(args)) => {
                return rust_args_to_c_args(args, args_len);
            }
            Some(crate::core_main::CoreMainAction::ExitFailure(err)) => exit_failed_command(err),
            None => {}
        }
        return std::ptr::null_mut() as _;
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return std::ptr::null_mut() as _;
}

#[cfg(windows)]
#[no_mangle]
pub extern "C" fn rustdesk_is_disable_installation() -> c_int {
    hbb_common::config::is_disable_installation() as c_int
}

// https://gist.github.com/iskakaushik/1c5b8aa75c77479c33c4320913eebef6
#[cfg(windows)]
fn rust_args_to_c_args(args: Vec<String>, outlen: *mut c_int) -> *mut *mut c_char {
    let mut v = vec![];

    // Let's fill a vector with null-terminated strings
    for s in args {
        match CString::new(s) {
            Ok(s) => v.push(s),
            Err(_) => return std::ptr::null_mut() as _,
        }
    }

    // Turning each null-terminated string into a pointer.
    // `into_raw` takes ownershop, gives us the pointer and does NOT drop the data.
    let mut out = v.into_iter().map(|s| s.into_raw()).collect::<Vec<_>>();

    // Make sure we're not wasting space.
    out.shrink_to_fit();
    debug_assert!(out.len() == out.capacity());

    // Get the pointer to our vector.
    let len = out.len();
    let ptr = out.as_mut_ptr();
    std::mem::forget(out);

    // Let's write back the length the caller can expect
    unsafe { std::ptr::write(outlen, len as c_int) };

    // Finally return the data
    ptr
}

#[no_mangle]
pub unsafe extern "C" fn free_c_args(ptr: *mut *mut c_char, len: c_int) {
    let len = len as usize;

    // Get back our vector.
    // Previously we shrank to fit, so capacity == length.
    let v = Vec::from_raw_parts(ptr, len, len);

    // Now drop one string at a time.
    for elem in v {
        let s = CString::from_raw(elem);
        std::mem::drop(s);
    }

    // Afterwards the vector will be dropped and thus freed.
}

#[cfg(windows)]
#[no_mangle]
pub unsafe extern "C" fn get_rustdesk_app_name(buffer: *mut u16, length: i32) -> i32 {
    let name = crate::platform::wide_string(&crate::get_app_name());
    if length > name.len() as i32 {
        std::ptr::copy_nonoverlapping(name.as_ptr(), buffer, name.len());
        return 0;
    }
    -1
}

#[derive(Default)]
struct SessionHandler {
    event_stream: Option<StreamSink<EventToUI>>,
    screenshot: Arc<std::sync::Mutex<screenshot::Screenshot>>,
    screenshot_pending: bool,
    // None until the view reports. Zero means minimized; visible views with
    // unknown timing already send the 30 Hz fallback from Flutter.
    display_hz: Option<usize>,
    // Views of the same peer can lock their pointers independently.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    relative_mouse_mode: bool,
    // displays of current session.
    // We need this variable to check if the display is in use before pushing rgba to flutter.
    displays: Vec<usize>,
    renderer: VideoRenderer,
    #[cfg(windows)]
    software: SoftwareFrames,
}

// Each view can hold one frame in Dart and one replacement per display.
// A slow monitor cannot block a second window or queue stale video.
#[cfg(windows)]
#[derive(Default)]
struct SoftwareFrames(std::sync::Mutex<HashMap<usize, Option<EventToUI>>>);

#[cfg(windows)]
impl SoftwareFrames {
    fn submit(
        &self,
        display: usize,
        frame: EventToUI,
        post: impl FnOnce(EventToUI) -> bool,
    ) -> Option<Vec<u8>> {
        let mut pending = self.0.lock().unwrap();
        if let Some(latest) = pending.get_mut(&display) {
            // Only a superseded frame still owned by Rust can be reused.
            // An in-flight frame belongs to Dart until the view acknowledges it.
            if let Some(EventToUI::SoftwareFrame { pixels, .. }) = latest.replace(frame) {
                return Some(pixels);
            }
        } else if post(frame) {
            pending.insert(display, None);
        }
        None
    }

    fn consumed(&self, display: usize, post: impl FnOnce(EventToUI) -> bool) {
        let mut pending = self.0.lock().unwrap();
        if let Some(Some(latest)) = pending.remove(&display) {
            if post(latest) {
                pending.insert(display, None);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum RenderType {
    PixelBuffer,
    #[cfg(feature = "vram")]
    Texture,
}

#[derive(Clone)]
pub struct FlutterHandler {
    // ui session id -> display handler data
    session_handlers: Arc<RwLock<HashMap<SessionID, SessionHandler>>>,
    display_rgbas: Arc<RwLock<HashMap<usize, RgbaData>>>,
    peer_info: Arc<RwLock<PeerInfo>>,
    use_texture_render: Arc<AtomicBool>,
}

impl Default for FlutterHandler {
    fn default() -> Self {
        Self {
            session_handlers: Default::default(),
            display_rgbas: Default::default(),
            peer_info: Default::default(),
            use_texture_render: Arc::new(
                AtomicBool::new(crate::ui_interface::use_texture_render()),
            ),
        }
    }
}

mod rgba_slot;
use rgba_slot::RgbaData;

pub type FlutterRgbaRendererPluginOnRgba = unsafe extern "C" fn(
    texture_rgba: *mut c_void,
    buffer: *const u8,
    len: c_int,
    width: c_int,
    height: c_int,
    dst_rgba_stride: c_int,
);

#[cfg(feature = "vram")]
type SubmitGpuTexture = unsafe extern "C" fn(output: *mut c_void, texture: *mut c_void) -> c_int;

#[cfg(feature = "vram")]
pub type FlutterGpuTextureRendererPluginCApiGetAdapterLuid = unsafe extern "C" fn() -> i64;

pub(super) type TextureRgbaPtr = usize;

#[derive(Default)]
struct DisplaySessionInfo {
    // TextureRgba pointer in flutter native.
    texture_rgba_ptr: TextureRgbaPtr,
    size: (usize, usize),
    #[cfg(feature = "vram")]
    gpu_output_ptr: usize,
    // A RAM picture may fill the view while the plugin registers the GPU target.
    #[cfg(feature = "vram")]
    waiting_for_gpu: bool,
    notify_render_type: Option<RenderType>,
    // A static desktop may send just one frame while Flutter creates the
    // texture. Remember the missing output, never a decoder buffer or GPU ptr.
    missed: Option<(RenderType, (usize, usize))>,
}

impl DisplaySessionInfo {
    fn attached(&self) -> bool {
        #[cfg(feature = "vram")]
        if self.gpu_output_ptr != 0 {
            return true;
        }
        self.texture_rgba_ptr != 0
    }

    fn ready(&self, kind: RenderType, size: (usize, usize)) -> bool {
        // Layout can arrive after the first frame. Once known, it must
        // match either output path for pointer coordinates to be correct.
        if self.size != (0, 0) && self.size != size {
            return false;
        }
        match kind {
            RenderType::PixelBuffer => self.texture_rgba_ptr != 0,
            #[cfg(feature = "vram")]
            RenderType::Texture => self.gpu_output_ptr != 0,
        }
    }

    fn accept(&mut self, kind: RenderType, size: (usize, usize)) -> bool {
        let ready = self.ready(kind, size);
        self.missed = (!ready).then_some((kind, size));
        ready
    }

    fn take_refresh(&mut self) -> bool {
        if self
            .missed
            .is_some_and(|(kind, size)| self.ready(kind, size))
        {
            self.missed = None;
            true
        } else {
            false
        }
    }
}

// Video Texture Renderer in Flutter
#[derive(Clone)]
struct VideoRenderer {
    is_support_multi_ui_session: bool,
    map_display_sessions: Arc<RwLock<HashMap<usize, DisplaySessionInfo>>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    on_rgba_func: Option<Symbol<'static, FlutterRgbaRendererPluginOnRgba>>,
    #[cfg(feature = "vram")]
    on_texture_func: Option<Symbol<'static, SubmitGpuTexture>>,
}

impl Default for VideoRenderer {
    fn default() -> Self {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let on_rgba_func = match &*TEXTURE_RGBA_RENDERER_PLUGIN {
            Ok(lib) => {
                let find_sym_res = unsafe {
                    lib.symbol::<FlutterRgbaRendererPluginOnRgba>("FlutterRgbaRendererPluginOnRgba")
                };
                match find_sym_res {
                    Ok(sym) => Some(sym),
                    Err(e) => {
                        log::error!("Failed to find symbol FlutterRgbaRendererPluginOnRgba, {e}");
                        None
                    }
                }
            }
            Err(e) => {
                log::error!("Failed to load texture rgba renderer plugin, {e}");
                None
            }
        };
        #[cfg(feature = "vram")]
        let on_texture_func = match &*TEXTURE_GPU_RENDERER_PLUGIN {
            Ok(lib) => {
                let find_sym_res =
                    unsafe { lib.symbol::<SubmitGpuTexture>("GeodomDeskSetGpuTexture") };
                match find_sym_res {
                    Ok(sym) => Some(sym),
                    Err(e) => {
                        log::warn!("Checked GPU submission unavailable: {e}");
                        None
                    }
                }
            }
            Err(e) => {
                log::error!("Failed to load texture gpu renderer plugin, {e}");
                None
            }
        };

        Self {
            map_display_sessions: Default::default(),
            is_support_multi_ui_session: false,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            on_rgba_func,
            #[cfg(feature = "vram")]
            on_texture_func,
        }
    }
}

impl VideoRenderer {
    // A tab keeps its display selection and dimensions across Flutter engines,
    // but every output belongs to exactly one engine.
    fn detach_outputs(&self) {
        for info in self.map_display_sessions.write().unwrap().values_mut() {
            *info = DisplaySessionInfo {
                size: info.size,
                missed: info.missed,
                #[cfg(feature = "vram")]
                waiting_for_gpu: info.waiting_for_gpu,
                ..Default::default()
            };
        }
    }

    // Legacy peers share a decoder, but Flutter owns one texture per display.
    fn decoder_id(&self, display: usize) -> usize {
        if self.is_support_multi_ui_session {
            display
        } else {
            0
        }
    }

    // Reserve the slot before asking the peer to switch. An immediate
    // keyframe can precede both the size notification and texture registration.
    fn select_displays(&self, selected: &[usize]) {
        let mut slots = self.map_display_sessions.write().unwrap();
        slots.retain(|display, info| {
            if selected.contains(display) {
                // A reconnect can reuse a live texture before Dart resets the
                // waiting dialog. Its first frame must still notify the view.
                info.notify_render_type = None;
                return true;
            }
            info.missed = None;
            info.attached()
        });
        for &display in selected {
            slots.entry(display).or_default();
        }
    }

    fn set_size(&self, display: usize, width: usize, height: usize) -> bool {
        let mut slots = self.map_display_sessions.write().unwrap();
        let info = slots.entry(display).or_default();
        info.size = (width, height);
        info.notify_render_type = None;
        info.take_refresh()
    }

    fn register_output(&self, display: usize, kind: RenderType, ptr: usize) -> bool {
        let mut slots = self.map_display_sessions.write().unwrap();
        if ptr == 0 && !slots.contains_key(&display) {
            return false;
        }
        let info = slots.entry(display).or_default();
        let output = match kind {
            RenderType::PixelBuffer => &mut info.texture_rgba_ptr,
            #[cfg(feature = "vram")]
            RenderType::Texture => &mut info.gpu_output_ptr,
        };
        // The source window confirms detachment after the native stream swap.
        // Keep a reserved slot and any frame missed by the destination.
        if ptr == 0 && *output == 0 {
            return false;
        }
        if *output != 0 && ptr != 0 && *output != ptr {
            log::warn!("Replacing {kind:?} output for display {display}");
        }
        *output = ptr;
        if ptr == 0 {
            if !info.attached() {
                slots.remove(&display);
            }
            return false;
        }
        info.notify_render_type = None;
        let refresh = info.take_refresh();
        #[cfg(feature = "vram")]
        if kind == RenderType::Texture && std::mem::take(&mut info.waiting_for_gpu) {
            return true;
        }
        refresh
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn on_rgba(&self, display: usize, rgba: &scrap::ImageRgb) -> bool {
        let mut write_lock = self.map_display_sessions.write().unwrap();
        let Some(info) = write_lock.get_mut(&display) else {
            return false;
        };
        if !info.accept(RenderType::PixelBuffer, (rgba.w, rgba.h)) {
            return false;
        }
        let Some(func) = &self.on_rgba_func else {
            return false;
        };
        unsafe {
            func(
                info.texture_rgba_ptr as _,
                rgba.raw.as_ptr() as _,
                rgba.raw.len() as _,
                rgba.w as _,
                rgba.h as _,
                rgba.align() as _,
            )
        };
        if info.notify_render_type != Some(RenderType::PixelBuffer) {
            info.notify_render_type = Some(RenderType::PixelBuffer);
            true
        } else {
            false
        }
    }

    #[cfg(feature = "vram")]
    fn on_texture(
        &self,
        display: usize,
        frame: &scrap::ImageTexture,
    ) -> Result<bool, &'static str> {
        let mut slots = self.map_display_sessions.write().unwrap();
        let Some(info) = slots.get_mut(&display) else {
            return Ok(false);
        };
        if !info.accept(RenderType::Texture, (frame.w, frame.h)) {
            // A resize in flight needs a refresh on layout, not a RAM fallback.
            if info.gpu_output_ptr != 0 {
                return Ok(false);
            }
            info.waiting_for_gpu = true;
            return Err("GPU texture not attached");
        }
        let submit = self
            .on_texture_func
            .as_ref()
            .ok_or("GPU plugin unavailable")?;
        // The slot cannot be detached until the lock is released. The decode
        // thread owns the input texture through this call.
        if unsafe { submit(info.gpu_output_ptr as _, frame.texture) } == 0 {
            return Err("D3D shared texture submission failed");
        }
        Ok(info.notify_render_type.replace(RenderType::Texture) != Some(RenderType::Texture))
    }

    pub fn reset_all_display_render_type(&self) {
        let mut write_lock = self.map_display_sessions.write().unwrap();
        write_lock
            .values_mut()
            .map(|v| v.notify_render_type = None)
            .count();
    }
}

#[cfg(test)]
mod display_target_tests {
    use super::*;

    fn test_renderer() -> VideoRenderer {
        VideoRenderer {
            map_display_sessions: Default::default(),
            is_support_multi_ui_session: true,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            on_rgba_func: None,
            #[cfg(feature = "vram")]
            on_texture_func: None,
        }
    }

    #[test]
    fn initial_target_retains_one_miss_for_legacy_and_multi_display_peers() {
        for multi in [false, true] {
            let mut r = test_renderer();
            r.is_support_multi_ui_session = multi;
            r.select_displays(&[2]);
            let display = 2;
            assert_eq!(r.decoder_id(display), if multi { 2 } else { 0 });
            let mut slots = r.map_display_sessions.write().unwrap();
            let info = slots.get_mut(&display).unwrap();
            assert!(!info.accept(RenderType::PixelBuffer, (1280, 720)));
            drop(slots);
            assert!(r.register_output(2, RenderType::PixelBuffer, 19));
            assert!(!r.set_size(2, 1280, 720));
            {
                let mut slots = r.map_display_sessions.write().unwrap();
                slots.get_mut(&display).unwrap().notify_render_type = Some(RenderType::PixelBuffer);
            }
            r.select_displays(&[2]);
            let slots = r.map_display_sessions.read().unwrap();
            assert_eq!(slots.len(), 1);
            assert_eq!(slots[&display].texture_rgba_ptr, 19);
            assert!(slots[&display].notify_render_type.is_none());
        }
    }

    #[test]
    fn moving_a_tab_retires_only_its_outputs_and_recovers_a_static_frame() {
        let moving = test_renderer();
        let sibling = test_renderer();
        let rgba = RenderType::PixelBuffer;
        for r in [&moving, &sibling] {
            r.select_displays(&[1]);
            r.set_size(1, 3840, 2160);
            r.register_output(1, rgba, 19);
            #[cfg(feature = "vram")]
            r.register_output(1, RenderType::Texture, 20);
        }
        moving.detach_outputs();
        {
            let mut slots = moving.map_display_sessions.write().unwrap();
            let info = slots.get_mut(&1).unwrap();
            assert!(!info.attached());
            assert_eq!(info.size, (3840, 2160));
            assert!(!info.accept(rgba, (3840, 2160)));
        }
        assert!(!moving.register_output(1, rgba, 0));
        assert!(!moving.register_output(2, rgba, 0));
        assert_eq!(moving.map_display_sessions.read().unwrap().len(), 1);
        #[cfg(feature = "vram")]
        assert!(!moving.register_output(1, RenderType::Texture, 0));
        assert!(moving.register_output(1, rgba, 21));
        assert!(!moving.register_output(1, rgba, 21));
        assert!(sibling.map_display_sessions.read().unwrap()[&1].ready(rgba, (3840, 2160)));
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn legacy_switch_keeps_a_static_frame_when_the_old_texture_detaches() {
        let ui = FlutterHandler::default();
        let id = SessionID::new_v4();
        let mut r = test_renderer();
        r.is_support_multi_ui_session = false;
        ui.session_handlers.write().unwrap().insert(
            id,
            SessionHandler {
                renderer: r.clone(),
                ..Default::default()
            },
        );
        ui.set_peer_info(&PeerInfo {
            version: "1.0.0".into(),
            displays: vec![DisplayInfo::default(); 2],
            ..Default::default()
        });
        let rgba = RenderType::PixelBuffer;
        r.register_output(0, rgba, 19);
        ui.switch_display(&SwitchDisplay {
            display: 1,
            ..Default::default()
        });
        let mut frame = scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1);
        (frame.w, frame.h) = (1920, 1080);
        ui.on_rgba_flutter_texture_render(true, 0, &mut frame);
        assert!(!r.register_output(0, rgba, 0));
        assert!(r.register_output(1, rgba, 21));
        assert!(!r.register_output(1, rgba, 21));
    }

    #[cfg(feature = "vram")]
    #[test]
    fn legacy_switch_retries_gpu_on_the_new_monitor_only() {
        let ui = FlutterHandler::default();
        ui.use_texture_render.store(true, Ordering::Release);
        let mut r = test_renderer();
        r.is_support_multi_ui_session = false;
        r.select_displays(&[1]);
        ui.session_handlers.write().unwrap().insert(
            SessionID::new_v4(),
            SessionHandler {
                renderer: r.clone(),
                displays: vec![1],
                ..Default::default()
            },
        );
        assert_eq!(
            ui.on_texture(0, &Default::default()),
            Err("GPU texture not attached")
        );
        assert!(!r.register_output(0, RenderType::Texture, 19));
        assert!(r.register_output(1, RenderType::Texture, 21));
        assert!(!r.register_output(1, RenderType::Texture, 21));
    }

    #[test]
    fn a_static_frame_before_texture_creation_requests_one_refresh() {
        let r = test_renderer();
        r.select_displays(&[1]);
        let rgba = RenderType::PixelBuffer;
        for _ in 0..3 {
            assert!(!r
                .map_display_sessions
                .write()
                .unwrap()
                .get_mut(&1)
                .unwrap()
                .accept(rgba, (1920, 1080)));
        }
        assert!(!r.set_size(1, 1920, 1080));
        assert!(!r.register_output(0, rgba, 19));
        assert!(r.register_output(1, rgba, 20));
        assert!(!r.register_output(1, rgba, 20));
        assert!(!r.set_size(1, 1920, 1080));
        assert!(!r.register_output(1, rgba, 0));
        assert!(!r.register_output(1, rgba, 21));
        assert!(r
            .map_display_sessions
            .write()
            .unwrap()
            .get_mut(&1)
            .unwrap()
            .accept(rgba, (1920, 1080)));
    }

    #[test]
    fn late_layout_only_recovers_the_latest_missed_frame() {
        let r = test_renderer();
        let rgba = RenderType::PixelBuffer;
        assert!(!r.register_output(0, rgba, 19));
        assert!(!r.set_size(0, 800, 600));
        {
            let mut slots = r.map_display_sessions.write().unwrap();
            let info = slots.get_mut(&0).unwrap();
            assert!(!info.accept(rgba, (1920, 1080)));
            assert!(info.accept(rgba, (800, 600)));
        }
        assert!(!r.set_size(0, 1920, 1080));
        assert!(!r
            .map_display_sessions
            .write()
            .unwrap()
            .get_mut(&0)
            .unwrap()
            .accept(rgba, (1280, 720)));
        assert!(!r.set_size(0, 1024, 768));
        assert!(r.set_size(0, 1280, 720));
        assert!(!r.set_size(0, 1280, 720));
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn late_rgba_skips_the_view_that_already_left_the_display() {
        let ui = FlutterHandler::default();
        let switched = test_renderer();
        switched.register_output(0, RenderType::PixelBuffer, 19);
        switched.set_size(0, 1920, 1080);
        switched.select_displays(&[1]);
        let watching = test_renderer();
        watching.select_displays(&[0]);
        for (renderer, display) in [(switched.clone(), 1), (watching.clone(), 0)] {
            ui.session_handlers.write().unwrap().insert(
                SessionID::new_v4(),
                SessionHandler {
                    renderer,
                    displays: vec![display],
                    ..Default::default()
                },
            );
        }

        let mut frame = scrap::ImageRgb::new(scrap::ImageFormat::ABGR, 1);
        (frame.w, frame.h) = (1280, 720);
        ui.on_rgba_flutter_texture_render(true, 0, &mut frame);
        // Only the view still waiting for display 0 may need a refresh.
        assert!(watching.register_output(0, RenderType::PixelBuffer, 20));
        assert!(!switched.set_size(0, 1280, 720));
    }

    #[test]
    fn rapid_switch_discards_unbound_outputs_and_keeps_other_views() {
        let r = test_renderer();
        let other = test_renderer();
        let rgba = RenderType::PixelBuffer;
        r.select_displays(&[0, 1]);
        other.select_displays(&[0]);
        for view in [&r, &other] {
            assert!(!view
                .map_display_sessions
                .write()
                .unwrap()
                .get_mut(&0)
                .unwrap()
                .accept(rgba, (1920, 1080)));
        }
        assert!(!r.register_output(1, rgba, 19));
        r.select_displays(&[1]);
        assert!(!r.map_display_sessions.read().unwrap().contains_key(&0));
        r.select_displays(&[0]);
        assert!(!r.register_output(0, rgba, 23));
        assert!(other.register_output(0, rgba, 23));
        assert!(!r.register_output(1, rgba, 0));
        assert_eq!(r.map_display_sessions.read().unwrap().len(), 1);
    }

    #[cfg(feature = "vram")]
    #[test]
    fn each_view_can_retry_after_a_shared_gpu_fallback() {
        let ui = FlutterHandler::default();
        ui.use_texture_render.store(true, Ordering::Release);
        for _ in 0..2 {
            let renderer = test_renderer();
            renderer.select_displays(&[0]);
            ui.session_handlers.write().unwrap().insert(
                SessionID::new_v4(),
                SessionHandler {
                    renderer,
                    displays: vec![0],
                    ..Default::default()
                },
            );
        }
        assert_eq!(
            ui.on_texture(0, &Default::default()),
            Err("GPU texture not attached")
        );
        // Either window can close before the other finishes attaching.
        for view in ui.session_handlers.read().unwrap().values() {
            assert!(view.renderer.register_output(0, RenderType::Texture, 43));
        }
    }

    #[cfg(feature = "vram")]
    #[test]
    fn late_gpu_registration_retries_once_after_a_ram_picture() {
        let r = test_renderer();
        r.select_displays(&[0]);
        assert!(r.on_texture(0, &Default::default()).is_err());
        let mut slots = r.map_display_sessions.write().unwrap();
        let info = slots.get_mut(&0).unwrap();
        info.texture_rgba_ptr = 42;
        assert!(info.accept(RenderType::PixelBuffer, (1024, 768)));
        info.notify_render_type = Some(RenderType::PixelBuffer);
        drop(slots);
        r.detach_outputs();
        assert!(!r.register_output(0, RenderType::PixelBuffer, 44));
        assert!(r.register_output(0, RenderType::Texture, 43));
        assert!(!r.register_output(0, RenderType::Texture, 43));
        assert_eq!(
            r.on_texture(0, &Default::default()),
            Err("GPU plugin unavailable")
        );
        assert_ne!(
            r.map_display_sessions.read().unwrap()[&0].notify_render_type,
            Some(RenderType::Texture)
        );
    }

    #[cfg(feature = "vram")]
    #[test]
    fn gpu_resize_waits_for_matching_layout_without_resetting_the_decoder() {
        let r = test_renderer();
        r.select_displays(&[0]);
        r.register_output(0, RenderType::Texture, 43);
        r.set_size(0, 1920, 1080);
        let frame = scrap::ImageTexture {
            w: 1600,
            h: 900,
            ..Default::default()
        };
        // The first frame at the new size beats the layout notification.
        assert_eq!(r.on_texture(0, &frame), Ok(false));
        assert!(!r.register_output(0, RenderType::Texture, 43));
        assert!(r.set_size(0, 1600, 900));
        assert!(!r.set_size(0, 1600, 900));
        // Matching frames still reach the plugin, which is absent in this test.
        assert_eq!(r.on_texture(0, &frame), Err("GPU plugin unavailable"));

        r.set_size(0, 1920, 1080);
        assert_eq!(r.on_texture(0, &frame), Ok(false));
        assert!(!r.set_size(0, 1920, 1080));
    }

    #[cfg(feature = "vram")]
    #[test]
    fn gpu_frame_waits_for_gpu_target_not_pixelbuffer() {
        let r = test_renderer();
        r.select_displays(&[0]);
        assert!(!r
            .map_display_sessions
            .write()
            .unwrap()
            .get_mut(&0)
            .unwrap()
            .accept(RenderType::Texture, (0, 0)));
        assert!(!r.register_output(0, RenderType::PixelBuffer, 42));
        assert!(r.register_output(0, RenderType::Texture, 43));
        assert!(!r.register_output(0, RenderType::Texture, 0));
        assert!(r.map_display_sessions.read().unwrap().contains_key(&0));
    }
}

impl SessionHandler {
    // A texture can outlive the selection until Flutter detaches it. Legacy
    // peers share output 0, and the initial view may not have a layout yet.
    fn selected_displays(&self) -> Option<&[usize]> {
        (self.renderer.is_support_multi_ui_session && !self.displays.is_empty())
            .then_some(self.displays.as_slice())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn accepts_display(&self, display: usize) -> bool {
        self.selected_displays()
            .map_or(true, |displays| displays.contains(&display))
    }

    // Older peers label frames as display 0 even after switching monitors.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn texture_display(&self, stream: usize) -> usize {
        match self.displays.as_slice() {
            [display] if !self.renderer.is_support_multi_ui_session => *display,
            _ => stream,
        }
    }

    fn set_display_size(&mut self, display: usize, width: usize, height: usize) -> bool {
        // A size callback can arrive on either side of a switch. Keep the
        // layout for the next frame without selecting a second monitor.
        // All-monitor views still learn newly attached displays from layout.
        if self.displays.len() != 1 && !self.displays.contains(&display) {
            self.displays.push(display);
        }
        self.renderer.set_size(display, width, height)
    }

    pub fn on_waiting_for_image_dialog_show(&self) {
        self.renderer.reset_all_display_render_type();
        // rgba array render will notify every frame
    }
}

impl FlutterHandler {
    pub(crate) fn set_view_refresh_rate(&self, id: &SessionID, hz: i32) {
        if let Some(view) = self.session_handlers.write().unwrap().get_mut(id) {
            view.display_hz = Some(match hz {
                10..=1000 => hz as usize,
                _ => 0,
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_view_refresh_rate(&self, hz: i32) {
        let id = SessionID::default();
        self.session_handlers.write().unwrap().entry(id).or_default();
        self.set_view_refresh_rate(&id, hz);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(crate) fn set_relative_mouse_mode(&self, id: &SessionID, active: bool) {
        if let Some(view) = self.session_handlers.write().unwrap().get_mut(id) {
            view.relative_mouse_mode = active;
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(crate) fn relative_mouse_mode(&self, id: &SessionID) -> bool {
        self.session_handlers
            .read()
            .unwrap()
            .get(id)
            .is_some_and(|view| view.relative_mouse_mode)
    }

    pub(crate) fn begin_screenshot(&self, id: SessionID) -> bool {
        let mut handlers = self.session_handlers.write().unwrap();
        let Some(view) = handlers.get_mut(&id) else {
            return false;
        };
        view.screenshot_pending = true;
        true
    }

    pub(crate) fn handle_screenshot(&self, id: SessionID, action: String) -> String {
        let cache = self
            .session_handlers
            .read()
            .unwrap()
            .get(&id)
            .map(|view| view.screenshot.clone());
        // File and clipboard operations must not hold the renderer lock.
        match cache {
            Some(cache) => cache.lock().unwrap().handle_screenshot(action),
            None => "No cached screenshot".to_owned(),
        }
    }

    /// Push an event to all the event queues.
    /// An event is stored as json in the event queues.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the event.
    /// * `event` - Fields of the event content.
    pub fn push_event<V>(&self, name: &str, event: &[(&str, V)], excludes: &[&SessionID])
    where
        V: Sized + Serialize + Clone,
    {
        self.push_event_(name, event, &[], excludes);
    }

    pub fn push_event_to<V>(&self, name: &str, event: &[(&str, V)], include: &[&SessionID])
    where
        V: Sized + Serialize + Clone,
    {
        self.push_event_(name, event, include, &[]);
    }

    pub fn push_event_<V>(
        &self,
        name: &str,
        event: &[(&str, V)],
        includes: &[&SessionID],
        excludes: &[&SessionID],
    ) where
        V: Sized + Serialize + Clone,
    {
        let mut h: HashMap<&str, serde_json::Value> =
            event.iter().map(|(k, v)| (*k, json!(*v))).collect();
        debug_assert!(h.get("name").is_none());
        h.insert("name", json!(name));
        let out = serde_json::ser::to_string(&h).unwrap_or("".to_owned());
        for (sid, session) in self.session_handlers.read().unwrap().iter() {
            let mut push = false;
            if includes.is_empty() {
                if !excludes.contains(&sid) {
                    push = true;
                }
            } else {
                if includes.contains(&sid) {
                    push = true;
                }
            }
            if push {
                if let Some(stream) = &session.event_stream {
                    stream.add(EventToUI::Event(out.clone()));
                }
            }
        }
    }

    fn make_displays_msg(displays: &Vec<DisplayInfo>) -> String {
        let mut msg_vec = Vec::new();
        for ref d in displays.iter() {
            let mut h: HashMap<&str, i32> = Default::default();
            h.insert("x", d.x);
            h.insert("y", d.y);
            h.insert("width", d.width);
            h.insert("height", d.height);
            h.insert("cursor_embedded", if d.cursor_embedded { 1 } else { 0 });
            if let Some(original_resolution) = d.original_resolution.as_ref() {
                h.insert("original_width", original_resolution.width);
                h.insert("original_height", original_resolution.height);
            }
            // Don't convert scale (x 100) to i32 directly.
            // (d.scale * 100.0f64) as i32 may produces inaccuracies.
            //
            // Example: GNOME Wayland with Fractional Scaling enabled:
            // - Physical resolution: 2560x1600
            // - Logical resolution: 1074x1065
            // - Scale factor: 150%
            // Passing physical dimensions and scale factor prevents accurate logical resolution calculation
            // since 2560/1.5 = 1706.666... (rounded to 1706.67) and 1600/1.5 = 1066.666... (rounded to 1066.67)
            // h.insert("scale", (d.scale * 100.0f64) as i32);

            // Send scaled_width for accurate logical scale calculation.
            if d.scale > 0.0 {
                let scaled_width = (d.width as f64 / d.scale).round() as i32;
                h.insert("scaled_width", scaled_width);
            }
            msg_vec.push(h);
        }
        serde_json::ser::to_string(&msg_vec).unwrap_or("".to_owned())
    }
}

impl InvokeUiSession for FlutterHandler {
    // On the event stream, so that it keeps its order with the cursor_id events around it.
    fn set_cursor_data(&self, cd: CursorData) {
        let colors = cd.colors.to_vec();
        for session in self.session_handlers.read().unwrap().values() {
            if let Some(stream) = &session.event_stream {
                stream.add(EventToUI::Cursor {
                    id: cd.id.to_string(),
                    hotx: cd.hotx,
                    hoty: cd.hoty,
                    width: cd.width,
                    height: cd.height,
                    colors: colors.clone(),
                });
            }
        }
    }

    fn set_cursor_id(&self, id: String) {
        self.push_event("cursor_id", &[("id", &id.to_string())], &[]);
    }

    fn set_cursor_position(&self, cp: CursorPosition) {
        self.push_event(
            "cursor_position",
            &[("x", &cp.x.to_string()), ("y", &cp.y.to_string())],
            &[],
        );
    }

    /// unused in flutter, use switch_display or set_peer_info
    fn set_display(&self, _x: i32, _y: i32, _w: i32, _h: i32, _cursor_embedded: bool, _scale: f64) {}

    fn update_privacy_mode(&self) {
        self.cancel_pending_frames(None);
        self.push_event::<&str>("update_privacy_mode", &[], &[]);
    }

    fn set_permission(&self, name: &str, value: bool) {
        self.push_event("permission", &[(name, &value.to_string())], &[]);
    }

    // unused in flutter
    fn close_success(&self) {}

    fn update_quality_status(&self, status: QualityStatus) {
        const NULL: String = String::new();
        self.push_event::<&str>(
            "update_quality_status",
            &[
                ("speed", &status.speed.map_or(NULL, |it| it)),
                (
                    "fps",
                    &if status.fps.is_empty() && status.frame_sizes.is_none() {
                        NULL
                    } else {
                        serde_json::to_string(&status.fps).unwrap_or_default()
                    },
                ),
                (
                    "frame_sizes",
                    &status
                        .frame_sizes
                        .as_ref()
                        .and_then(|sizes| serde_json::to_string(sizes).ok())
                        .unwrap_or_default(),
                ),
                (
                    "frame_times",
                    &status
                        .frame_times
                        .as_ref()
                        .and_then(|times| serde_json::to_string(times).ok())
                        .unwrap_or_default(),
                ),
                (
                    "auto_fps",
                    &status.auto_fps.map_or(NULL, |it| it.to_string()),
                ),
                ("auto_limit", status.auto_limit.unwrap_or("")),
                ("delay", &status.delay.map_or(NULL, |it| it.to_string())),
                (
                    "target_bitrate",
                    &status.target_bitrate.map_or(NULL, |it| it.to_string()),
                ),
                (
                    "codec_format",
                    &status.codec_format.map_or(NULL, |it| it.to_string()),
                ),
                ("chroma", &status.chroma.map_or(NULL, |it| it.to_string())),
            ],
            &[],
        );
    }

    fn set_connection_type(&self, is_secured: bool, direct: bool, stream_type: &str) {
        self.cancel_pending_frames(None);
        self.push_event(
            "connection_ready",
            &[
                ("secure", &is_secured.to_string()),
                ("direct", &direct.to_string()),
                ("stream_type", &stream_type.to_string()),
            ],
            &[],
        );
    }

    fn connection_diagnostics(
        &self,
        round: u32,
        route: Option<&crate::client::connection_diagnostics::ConnectionDiagnostics>,
    ) {
        self.push_event(
            "connection_diagnostics",
            &[
                ("round", round.to_string()),
                (
                    "transport",
                    route.map_or("", |route| route.transport).to_owned(),
                ),
                ("direct", route.is_some_and(|route| route.direct).to_string()),
                (
                    "egress",
                    route
                        .and_then(|route| route.egress_interface.as_deref())
                        .unwrap_or_default()
                        .to_owned(),
                ),
                (
                    "fallback",
                    route.and_then(|route| route.relay_reason).unwrap_or_default().to_owned(),
                ),
            ],
            &[],
        );
    }

    fn first_frame_time(&self, round: u32, elapsed_ms: u128) {
        self.push_event(
            "connection_first_frame",
            &[
                ("round", round.to_string()),
                ("elapsed_ms", elapsed_ms.to_string()),
            ],
            &[],
        );
    }

    fn set_fingerprint(&self, fingerprint: String) {
        self.push_event("fingerprint", &[("fingerprint", &fingerprint)], &[]);
    }

    fn job_error(&self, id: i32, err: String, file_num: i32) {
        self.push_event(
            "job_error",
            &[
                ("id", &id.to_string()),
                ("err", &err),
                ("file_num", &file_num.to_string()),
            ],
            &[],
        );
    }

    fn directory_error(&self, id: i32, path: &str, err: String) {
        let value = json!({"path": path, "error": err}).to_string();
        self.push_event(
            if id == 0 { "file_dir" } else { "empty_dirs" },
            &[("is_local", "false"), ("value", &value)],
            &[],
        );
    }

    fn job_done(&self, id: i32, file_num: i32) {
        self.push_event(
            "job_done",
            &[("id", &id.to_string()), ("file_num", &file_num.to_string())],
            &[],
        );
    }

    // unused in flutter
    fn clear_all_jobs(&self) {}

    fn load_last_job(&self, _cnt: i32, job_json: &str, _auto_start: bool) {
        self.push_event("load_last_job", &[("value", job_json)], &[]);
    }

    fn update_folder_files(
        &self,
        id: i32,
        entries: &Vec<FileEntry>,
        path: String,
        #[allow(unused_variables)] is_local: bool,
        only_count: bool,
    ) {
        // TODO opt
        if only_count {
            self.push_event(
                "update_folder_files",
                &[("info", &make_fd_flutter(id, entries, only_count))],
                &[],
            );
        } else {
            self.push_event(
                "file_dir",
                &[
                    ("is_local", "false"),
                    ("value", &crate::common::make_fd_to_json(id, path, entries)),
                ],
                &[],
            );
        }
    }

    fn update_empty_dirs(&self, res: ReadEmptyDirsResponse) {
        self.push_event(
            "empty_dirs",
            &[
                ("is_local", "false"),
                (
                    "value",
                    &crate::common::make_empty_dirs_response_to_json(&res),
                ),
            ],
            &[],
        );
    }

    // unused in flutter
    fn update_transfer_list(&self) {}

    // unused in flutter // TEST flutter
    fn confirm_delete_files(&self, _id: i32, _i: i32, _name: String) {}

    fn override_file_confirm(
        &self,
        id: i32,
        file_num: i32,
        to: String,
        is_upload: bool,
        is_identical: bool,
    ) {
        self.push_event(
            "override_file_confirm",
            &[
                ("id", &id.to_string()),
                ("file_num", &file_num.to_string()),
                ("read_path", &to),
                ("is_upload", &is_upload.to_string()),
                ("is_identical", &is_identical.to_string()),
            ],
            &[],
        );
    }

    fn job_progress(&self, id: i32, file_num: i32, speed: f64, finished_size: f64) {
        self.push_event(
            "job_progress",
            &[
                ("id", &id.to_string()),
                ("file_num", &file_num.to_string()),
                ("speed", &speed.to_string()),
                ("finished_size", &finished_size.to_string()),
            ],
            &[],
        );
    }

    // unused in flutter
    fn adapt_size(&self) {}

    #[inline]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn on_rgba(&self, display: usize, rgba: &mut scrap::ImageRgb) {
        #[cfg(windows)]
        if !supports_external_textures() {
            self.send_software_frames(display, rgba);
            return;
        }
        let use_texture_render = self.use_texture_render.load(Ordering::Acquire);
        self.on_rgba_flutter_texture_render(use_texture_render, display, rgba);
        if !use_texture_render {
            self.on_rgba_soft_render(display, rgba);
        }
    }

    #[inline]
    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn on_rgba(&self, display: usize, rgba: &mut scrap::ImageRgb) {
        self.on_rgba_soft_render(display, rgba);
    }

    #[inline]
    #[cfg(feature = "vram")]
    fn on_texture(&self, display: usize, frame: &scrap::ImageTexture) -> Result<(), &'static str> {
        if !self.use_texture_render.load(Ordering::Acquire) || !supports_external_textures() {
            return Err("GPU rendering disabled");
        }
        // A decoder is shared by all views of this display. Let every view
        // submit or remember its missed frame before requesting RAM fallback.
        let mut failure = None;
        for session in self.session_handlers.read().unwrap().values() {
            if !session.accepts_display(display) {
                continue;
            }
            match session
                .renderer
                .on_texture(session.texture_display(display), frame)
            {
                Ok(true) => {
                    if let Some(stream) = &session.event_stream {
                        stream.add(EventToUI::Texture(display, true));
                    }
                }
                Ok(false) => {}
                Err(reason) => {
                    failure.get_or_insert(reason);
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    fn set_peer_info(&self, pi: &PeerInfo) {
        let displays = Self::make_displays_msg(&pi.displays);
        let mut features: HashMap<&str, bool> = Default::default();
        for ref f in pi.features.iter() {
            features.insert("privacy_mode", f.privacy_mode);
        }
        // compatible with 1.1.9
        if get_version_number(&pi.version) < get_version_number("1.2.0") {
            features.insert("privacy_mode", false);
        }
        let features = serde_json::ser::to_string(&features).unwrap_or("".to_owned());
        let resolutions = serialize_resolutions(&pi.resolutions.resolutions);
        *self.peer_info.write().unwrap() = pi.clone();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let is_support_multi_ui_session = crate::common::is_support_multi_ui_session(&pi.version);
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let is_support_multi_ui_session = false;
        {
            let mut handlers = self.session_handlers.write().unwrap();
            let current = pi.current_display as usize;
            let single = handlers.len() == 1;
            for h in handlers.values_mut() {
                h.renderer.is_support_multi_ui_session = is_support_multi_ui_session;
                // On reconnect a single view starts on the peer's screen.
                // Dart restores the user's previous selection after the first image.
                if single && current < pi.displays.len() {
                    h.displays = vec![current];
                }
                if !h.displays.is_empty() {
                    h.renderer.select_displays(&h.displays);
                } else if current < pi.displays.len() {
                    h.renderer.select_displays(&[current]);
                }
            }
        }
        self.push_event(
            "peer_info",
            &[
                ("username", &pi.username),
                ("hostname", &pi.hostname),
                ("platform", &pi.platform),
                ("sas_enabled", &pi.sas_enabled.to_string()),
                ("displays", &displays),
                ("version", &pi.version),
                ("features", &features),
                ("current_display", &pi.current_display.to_string()),
                ("resolutions", &resolutions),
                ("platform_additions", &pi.platform_additions),
            ],
            &[],
        );
    }

    fn set_displays(&self, displays: &Vec<DisplayInfo>) {
        self.peer_info.write().unwrap().displays = displays.clone();
        self.push_event(
            "sync_peer_info",
            &[("displays", &Self::make_displays_msg(displays))],
            &[],
        );
    }

    fn set_platform_additions(&self, data: &str) {
        self.push_event(
            "sync_platform_additions",
            &[("platform_additions", &data)],
            &[],
        )
    }

    fn set_multiple_windows_session(&self, sessions: Vec<WindowsSession>) {
        let mut msg_vec = Vec::new();
        let mut sessions = sessions;
        for d in sessions.drain(..) {
            let mut h: HashMap<&str, String> = Default::default();
            h.insert("sid", d.sid.to_string());
            h.insert("name", d.name);
            msg_vec.push(h);
        }
        self.push_event(
            "set_multiple_windows_session",
            &[(
                "windows_sessions",
                &serde_json::ser::to_string(&msg_vec).unwrap_or("".to_owned()),
            )],
            &[],
        );
    }

    fn display_refresh_rate(&self) -> usize {
        // The decoder is shared. Closing or minimizing one window must not
        // suspend another, and moving a tab retains its existing handler.
        self.session_handlers
            .read()
            .unwrap()
            .values()
            .filter_map(|view| view.display_hz)
            .max()
            .unwrap_or(0)
    }

    fn is_multi_ui_session(&self) -> bool {
        self.session_handlers.read().unwrap().len() > 1
    }

    fn set_current_display(&self, disp_idx: i32) {
        if self.is_multi_ui_session() {
            return;
        }
        self.push_event(
            "follow_current_display",
            &[("display_idx", &disp_idx.to_string())],
            &[],
        );
    }

    fn on_connected(&self, _conn_type: ConnType) {}

    fn msgbox(&self, msgtype: &str, title: &str, text: &str, link: &str, retry: bool) {
        if msgtype == "custom-error-trusted-device" {
            const ERROR_DURATION_MS: u32 = 10_000;
            self.push_event(
                "toast",
                &[
                    ("type", json!("error")),
                    ("text", json!(text)),
                    ("dur_msec", json!(ERROR_DURATION_MS)),
                ],
                &[],
            );
            return;
        }
        let has_retry = if retry { "true" } else { "" };
        self.push_event(
            "msgbox",
            &[
                ("type", msgtype),
                ("title", title),
                ("text", text),
                ("link", link),
                ("hasRetry", has_retry),
            ],
            &[],
        );
    }

    fn cancel_msgbox(&self, tag: &str) {
        self.push_event("cancel_msgbox", &[("tag", tag)], &[]);
    }

    fn new_message(&self, msg: String) {
        self.push_event("chat_client_mode", &[("text", &msg)], &[]);
    }

    fn switch_display(&self, display: &SwitchDisplay) {
        let index = display.display as usize;
        self.cancel_pending_frames(Some(index));
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        self.follow_legacy_display(index);
        let resolutions = serialize_resolutions(&display.resolutions.resolutions);
        self.push_event(
            "switch_display",
            &[
                ("display", &display.display.to_string()),
                ("x", &display.x.to_string()),
                ("y", &display.y.to_string()),
                ("width", &display.width.to_string()),
                ("height", &display.height.to_string()),
                (
                    "cursor_embedded",
                    &{
                        if display.cursor_embedded {
                            1
                        } else {
                            0
                        }
                    }
                    .to_string(),
                ),
                ("resolutions", &resolutions),
                (
                    "original_width",
                    &display.original_resolution.width.to_string(),
                ),
                (
                    "original_height",
                    &display.original_resolution.height.to_string(),
                ),
            ],
            &[],
        );
    }

    fn update_block_input_state(&self, on: bool) {
        self.push_event(
            "update_block_input_state",
            &[("input_state", if on { "on" } else { "off" })],
            &[],
        );
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn clipboard(&self, content: String) {
        self.push_event("clipboard", &[("content", &content)], &[]);
    }

    fn switch_back(&self, peer_id: &str) {
        self.push_event("switch_back", &[("peer_id", peer_id)], &[]);
    }

    fn portable_service_running(&self, running: bool) {
        self.push_event(
            "portable_service_running",
            &[("running", running.to_string().as_str())],
            &[],
        );
    }

    fn on_voice_call_started(&self) {
        self.push_event::<&str>("on_voice_call_started", &[], &[]);
    }

    fn on_voice_call_closed(&self, reason: &str) {
        let _res = self.push_event("on_voice_call_closed", &[("reason", reason)], &[]);
    }

    fn on_voice_call_waiting(&self) {
        self.push_event::<&str>("on_voice_call_waiting", &[], &[]);
    }

    fn on_voice_call_incoming(&self) {
        self.push_event::<&str>("on_voice_call_incoming", &[], &[]);
    }

    #[inline]
    fn get_rgba(&self, _display: usize) -> *const u8 {
        self.display_rgbas
            .read()
            .unwrap()
            .get(&_display)
            .map_or(std::ptr::null(), RgbaData::pixels)
    }

    #[inline]
    fn next_rgba(&self, display: usize) {
        let pending = self
            .display_rgbas
            .write()
            .unwrap()
            .get_mut(&display)
            .is_some_and(RgbaData::consumed);
        if pending {
            self.notify_rgba(display);
        }
    }

    fn update_record_status(&self, start: bool) {
        self.push_event("record_status", &[("start", &start.to_string())], &[]);
    }

    fn printer_request(&self, id: i32, path: String) {
        self.push_event(
            "printer_request",
            &[("id", json!(id)), ("path", json!(path))],
            &[],
        );
    }

    fn handle_screenshot_resp(&self, response: ScreenshotResponse) {
        let Ok(sid) = SessionID::from_str(&response.sid) else {
            return;
        };
        let mut msg = response.msg;
        {
            let mut handlers = self.session_handlers.write().unwrap();
            let Some(view) = handlers.get_mut(&sid) else {
                return;
            };
            if !std::mem::take(&mut view.screenshot_pending) {
                return;
            }
            if msg.is_empty() {
                if response.data.is_empty() {
                    msg = "Failed to take screenshot, please try again later.".to_owned();
                } else {
                    let mut cache = screenshot::Screenshot::default();
                    cache.set_screenshot(response.data);
                    view.screenshot = Arc::new(std::sync::Mutex::new(cache));
                }
            }
        }
        self.push_event_to("screenshot", &[("msg", json!(msg))], &[&sid]);
    }

    fn handle_terminal_response(&self, response: TerminalResponse) {
        use base::message_proto::terminal_response::Union;

        match response.union {
            Some(Union::Opened(opened)) => {
                let mut event_data: Vec<(&str, serde_json::Value)> = vec![
                    ("type", json!("opened")),
                    ("terminal_id", json!(opened.terminal_id)),
                    ("success", json!(opened.success)),
                    ("message", json!(&opened.message)),
                    ("pid", json!(opened.pid)),
                    ("service_id", json!(&opened.service_id)),
                    (
                        "replay_terminal_output",
                        json!(opened.replay_terminal_output),
                    ),
                ];
                if !opened.persistent_sessions.is_empty() {
                    event_data.push(("persistent_sessions", json!(opened.persistent_sessions)));
                }
                self.push_event_("terminal_response", &event_data, &[], &[]);
            }
            Some(Union::Data(data)) => {
                // Decompress data if needed
                let output_data = if data.compressed {
                    hbb_common::compress::decompress(&data.data)
                } else {
                    data.data.to_vec()
                };

                let encoded = crate::encode64(&output_data);
                let event_data: Vec<(&str, serde_json::Value)> = vec![
                    ("type", json!("data")),
                    ("terminal_id", json!(data.terminal_id)),
                    ("data", json!(&encoded)),
                ];
                self.push_event_("terminal_response", &event_data, &[], &[]);
            }
            Some(Union::Closed(closed)) => {
                let event_data: Vec<(&str, serde_json::Value)> = vec![
                    ("type", json!("closed")),
                    ("terminal_id", json!(closed.terminal_id)),
                    ("exit_code", json!(closed.exit_code)),
                ];
                self.push_event_("terminal_response", &event_data, &[], &[]);
            }
            Some(Union::Error(error)) => {
                let event_data: Vec<(&str, serde_json::Value)> = vec![
                    ("type", json!("error")),
                    ("terminal_id", json!(error.terminal_id)),
                    ("message", json!(&error.message)),
                ];
                self.push_event_("terminal_response", &event_data, &[], &[]);
            }
            None => {}
            Some(_) => {
                log::warn!("Unhandled terminal response type");
            }
        }
    }
}

impl FlutterHandler {
    // Send owned bytes, so detaching or switching views cannot free an
    // outstanding frame. Only overlapping views of the same display copy it.
    #[cfg(windows)]
    fn send_software_frames(&self, display: usize, rgba: &mut scrap::ImageRgb) {
        let views = self.session_handlers.read().unwrap();
        let mut recipients = views
            .values()
            .filter(|h| views.len() == 1 || h.displays.contains(&display))
            .filter_map(|h| h.event_stream.as_ref().map(|stream| (&h.software, stream)))
            .peekable();
        let frame_bytes = rgba.raw.len();
        while let Some((frames, stream)) = recipients.next() {
            let frame = EventToUI::SoftwareFrame {
                display,
                width: rgba.w,
                height: rgba.h,
                pixels: if recipients.peek().is_some() {
                    rgba.raw.clone()
                } else {
                    std::mem::take(&mut rgba.raw)
                },
            };
            if let Some(spare) = frames.submit(display, frame, |frame| stream.add(frame)) {
                if rgba.raw.is_empty() && spare.len() == frame_bytes {
                    rgba.raw = spare;
                }
            }
        }
    }

    #[inline]
    fn on_rgba_soft_render(&self, display: usize, rgba: &mut scrap::ImageRgb) {
        let post = self
            .display_rgbas
            .write()
            .unwrap()
            .entry(display)
            .or_default()
            .submit(&mut rgba.raw);
        if post {
            self.notify_rgba(display);
        }
    }

    fn invalidate_rgba(&self, display: usize) {
        if let Some(slot) = self.display_rgbas.write().unwrap().get_mut(&display) {
            slot.invalidate();
        }
    }

    fn cancel_pending_frames(&self, display: Option<usize>) {
        for (&index, slot) in self.display_rgbas.write().unwrap().iter_mut() {
            if display.is_none() || display == Some(index) {
                slot.invalidate();
            }
        }
        #[cfg(windows)]
        for handler in self.session_handlers.read().unwrap().values() {
            // Preserve in-flight tokens until their view acknowledges them.
            for (&index, frame) in handler.software.0.lock().unwrap().iter_mut() {
                if display.is_none() || display == Some(index) {
                    *frame = None;
                }
            }
        }
    }

    fn notify_rgba(&self, display: usize) {
        let mut is_sent = false;
        let is_multi_sessions = self.is_multi_ui_session();
        for h in self.session_handlers.read().unwrap().values() {
            // The soft renderer does not support multi-displays session for now.
            if h.displays.len() > 1 {
                continue;
            }
            // If there're multiple ui sessions, we only notify the ui session that has the display.
            if is_multi_sessions {
                if !h.displays.contains(&display) {
                    continue;
                }
            }
            if let Some(stream) = &h.event_stream {
                is_sent |= stream.add(EventToUI::Rgba(display));
            }
        }
        // We need `is_sent` here. Because we use texture render for multi-displays session.
        //
        // Eg. We have two windows, one is display 1, the other is displays 0&1.
        // When image of display 0 is received, we will not send the event.
        //
        // 1. "display 1" will not send the event.
        // 2. "displays 0&1" will not send the event. Because it uses texutre render for now.
        if !is_sent {
            self.invalidate_rgba(display);
        }
    }

    #[inline]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn follow_legacy_display(&self, display: usize) {
        // Legacy peers can initiate the switch. Reserve the new screen before
        // the following frame, even if Dart has not detached the old one.
        let peer = self.peer_info.read().unwrap();
        if display >= peer.displays.len()
            || crate::common::is_support_multi_ui_session(&peer.version)
        {
            return;
        }
        drop(peer);
        let mut views = self.session_handlers.write().unwrap();
        if views.len() != 1 {
            return;
        }
        if let Some(view) = views.values_mut().next() {
            if view.displays != [display] {
                view.displays = vec![display];
                view.renderer.select_displays(&view.displays);
            }
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn on_rgba_flutter_texture_render(
        &self,
        use_texture_render: bool,
        display: usize,
        rgba: &mut scrap::ImageRgb,
    ) {
        for session in self.session_handlers.read().unwrap().values() {
            if (use_texture_render || session.displays.len() > 1)
                && session.accepts_display(display)
                && session
                    .renderer
                    .on_rgba(session.texture_display(display), rgba)
            {
                if let Some(stream) = &session.event_stream {
                    stream.add(EventToUI::Texture(display, false));
                }
            }
        }
    }
}

// This function is only used for the default connection session.
pub fn session_add_existed(
    peer_id: String,
    session_id: SessionID,
    displays: Vec<i32>,
    is_view_camera: bool,
) -> ResultType<()> {
    let conn_type = if is_view_camera {
        ConnType::VIEW_CAMERA
    } else {
        ConnType::DEFAULT_CONN
    };
    if !sessions::insert_peer_session_id(peer_id, conn_type, session_id, displays) {
        bail!("Cannot attach this view to an existing session");
    }
    Ok(())
}

/// Create a new remote session with the given id.
///
/// # Arguments
///
/// * `id` - The identifier of the remote session with prefix. Regex: [\w]*[\_]*[\d]+
/// * `is_file_transfer` - If the session is used for file transfer.
/// * `is_view_camera` - If the session is used for view camera.
/// * `is_port_forward` - If the session is used for port forward.
pub fn session_add(
    session_id: &SessionID,
    id: &str,
    is_file_transfer: bool,
    is_view_camera: bool,
    is_port_forward: bool,
    is_rdp: bool,
    is_terminal: bool,
    switch_uuid: &str,
    force_relay: bool,
    password: String,
    is_shared_password: bool,
    conn_token: Option<String>,
    login_method: &str,
) -> ResultType<FlutterSession> {
    let conn_type = if is_file_transfer {
        ConnType::FILE_TRANSFER
    } else if is_view_camera {
        ConnType::VIEW_CAMERA
    } else if is_terminal {
        ConnType::TERMINAL
    } else if is_port_forward {
        if is_rdp {
            ConnType::RDP
        } else {
            ConnType::PORT_FORWARD
        }
    } else {
        ConnType::DEFAULT_CONN
    };

    if sessions::get_session_by_session_id(session_id).is_some() {
        bail!("Session ID is already registered");
    }

    LocalConfig::set_remote_id(&id);

    let mut preset_password = password.clone();
    let shared_password = if is_shared_password {
        // To achieve a flexible password application order, we don't treat shared password as a preset password.
        preset_password = Default::default();
        Some(password)
    } else {
        None
    };

    let session: Session<FlutterHandler> = Session {
        password: preset_password,
        server_keyboard_enabled: Arc::new(RwLock::new(true)),
        server_file_transfer_enabled: Arc::new(RwLock::new(true)),
        server_clipboard_enabled: Arc::new(RwLock::new(true)),
        reconnect_count: Arc::new(AtomicUsize::new(0)),
        ..Default::default()
    };

    let switch_uuid = if switch_uuid.is_empty() {
        None
    } else {
        Some(switch_uuid.to_string())
    };

    session.lc.write().unwrap().initialize(
        id.to_owned(),
        conn_type,
        switch_uuid,
        force_relay,
        get_adapter_luid(),
        shared_password,
        conn_token,
        login_method,
    );

    sessions::insert_session(*session_id, conn_type, Arc::new(session))
}

/// start a session with the given id.
///
/// # Arguments
///
/// * `id` - The identifier of the remote session with prefix. Regex: [\w]*[\_]*[\d]+
/// * `events2ui` - The events channel to ui.
pub fn session_start_(
    session_id: &SessionID,
    id: &str,
    event_stream: StreamSink<EventToUI>,
) -> ResultType<FlutterSession> {
    let session = sessions::session_for_start(session_id, id)?;
    let previous = {
        let mut views = session.session_handlers.write().unwrap();
        let Some(handler) = views.get_mut(session_id) else {
            bail!("The session view was closed");
        };
        #[cfg(windows)]
        handler.software.0.get_mut().unwrap().clear();
        let previous = handler.event_stream.replace(event_stream);
        if previous.is_some() {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                handler.relative_mouse_mode = false;
            }
            handler.renderer.detach_outputs();
        }
        previous
    };
    // A tab moved to another window keeps its peer and swaps only its stream.
    try_send_close_event(&previous);
    if previous.is_some() {
        // A static peer may send nothing until the destination restores its
        // cached state and asks for a refresh. Wake just the replaced view.
        session
            .ui_handler
            .push_event_to::<&str>("window_ready", &[], &[session_id]);
    } else {
        // Several views can register before any stream attaches. The connection
        // round starts exactly once from Idle, regardless of registration order.
        session.start();
    }
    Ok(session)
}

#[inline]
fn try_send_close_event(event_stream: &Option<StreamSink<EventToUI>>) {
    if let Some(stream) = &event_stream {
        stream.add(EventToUI::Event("close".to_owned()));
    }
}

#[cfg(not(target_os = "ios"))]
pub fn update_text_clipboard_required() {
    let is_required = sessions::get_sessions()
        .iter()
        .filter(|s| s.connection_round_state.lock().unwrap().is_logged_in())
        .any(|s| s.is_default() && s.is_text_clipboard_required());
    #[cfg(target_os = "android")]
    let _ = scrap::android::ffi::call_clipboard_manager_enable_client_clipboard(is_required);
    Client::set_is_text_clipboard_required(is_required);
}

#[cfg(feature = "unix-file-copy-paste")]
pub fn update_file_clipboard_required() {
    let is_required = sessions::get_sessions()
        .iter()
        .filter(|s| s.connection_round_state.lock().unwrap().is_logged_in())
        .any(|s| s.is_default() && s.is_file_clipboard_required());
    Client::set_is_file_clipboard_required(is_required);
}

#[cfg(not(target_os = "ios"))]
pub fn send_clipboard_msg(msg: Message, _is_file: bool) {
    send_clipboard_msg_impl(msg, _is_file, None);
}

// `except_session_id` is the session the content came from, to avoid sending it back.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn send_clipboard_msg_to_other_sessions(msg: Message, except_session_id: u64) {
    send_clipboard_msg_impl(msg, false, Some(except_session_id));
}

#[cfg(not(target_os = "ios"))]
fn send_clipboard_msg_impl(msg: Message, _is_file: bool, except_session_id: Option<u64>) {
    for s in sessions::get_sessions() {
        let Some(sender) = s.clipboard_sender() else { continue };
        if !s.is_default() {
            continue;
        }
        if let Some(except_session_id) = except_session_id {
            if s.lc.read().unwrap().session_id == except_session_id {
                continue;
            }
        }
        #[cfg(feature = "unix-file-copy-paste")]
        if _is_file {
            if crate::is_support_file_copy_paste_num(s.lc.read().unwrap().version)
                && s.is_file_clipboard_required()
            {
                let _ = sender.send(Data::Message(msg.clone()));
            }
            continue;
        }
        if s.is_text_clipboard_required() {
            // Check if the client supports multi clipboards
            if let Some(message::Union::MultiClipboards(multi_clipboards)) = &msg.union {
                let info = s.ui_handler.peer_info.read().unwrap();
                use crate::clipboard::{clipboard_delivery, ClipboardDelivery};
                if let ClipboardDelivery::Legacy(text) = clipboard_delivery(
                    &info.version,
                    &info.platform,
                    multi_clipboards,
                ) {
                    if let Some(msg_out) = text {
                        let _ = sender.send(Data::Message(msg_out));
                    }
                    continue;
                }
            }
            let _ = sender.send(Data::Message(msg.clone()));
        }
    }
}

// Server Side
#[cfg(not(any(target_os = "ios")))]
pub mod connection_manager {
    use std::collections::HashMap;

    #[cfg(any(target_os = "android"))]
    use hbb_common::log;
    #[cfg(any(target_os = "android"))]
    use scrap::android::call_main_service_set_by_name;
    use serde_json::json;

    use crate::ui_cm_interface::InvokeUiCM;

    use super::GLOBAL_EVENT_STREAM;

    #[derive(Clone)]
    struct FlutterHandler {}

    impl InvokeUiCM for FlutterHandler {
        fn add_connection(&self, client: &crate::ui_cm_interface::Client) {
            let Ok(client_json) = serde_json::to_string(client) else {
                hbb_common::log::error!("Cannot serialize connection for the connection manager");
                return;
            };
            // Android still handles requests when the Flutter activity is closed.
            #[cfg(target_os = "android")]
            if let Err(e) =
                call_main_service_set_by_name("add_connection", Some(&client_json), None)
            {
                log::debug!("call_main_service_set_by_name fail,{}", e);
            }
            // send to UI, refresh widget
            self.push_event("add_connection", &[("client", &client_json)]);
        }

        fn remove_connection(&self, id: i32, close: bool) {
            let id = id.to_string();
            #[cfg(target_os = "android")]
            if let Err(error) = call_main_service_set_by_name("remove_connection", Some(&id), None) {
                log::debug!("Could not clear connection notifications: {error}");
            }
            self.push_event(
                "on_client_remove",
                &[("id", &id), ("close", &close.to_string())],
            );
        }

        fn new_message(&self, id: i32, text: String) {
            self.push_event(
                "chat_server_mode",
                &[("id", &id.to_string()), ("text", &text)],
            );
        }

        fn change_theme(&self, dark: String) {
            self.push_event("theme", &[("dark", &dark)]);
        }

        fn change_language(&self) {
            self.push_event::<&str>("language", &[]);
        }

        fn show_elevation(&self, show: bool) {
            self.push_event("show_elevation", &[("show", &show.to_string())]);
        }

        fn update_voice_call_state(&self, client: &crate::ui_cm_interface::Client) {
            let Ok(client_json) = serde_json::to_string(client) else {
                hbb_common::log::error!("Cannot serialize voice call state");
                return;
            };
            #[cfg(target_os = "android")]
            if let Err(e) =
                call_main_service_set_by_name("update_voice_call_state", Some(&client_json), None)
            {
                log::debug!("call_main_service_set_by_name fail,{}", e);
            }
            self.push_event("update_voice_call_state", &[("client", &client_json)]);
        }

        fn file_transfer_log(&self, action: &str, log: &str) {
            self.push_event("cm_file_transfer_log", &[(action, log)]);
        }

        fn show_window(&self) -> bool {
            self.push_event::<&str>("show_cm_window", &[])
        }
    }

    impl FlutterHandler {
        fn push_event<V>(&self, name: &str, event: &[(&str, V)]) -> bool
        where
            V: Sized + serde::Serialize + Clone,
        {
            let mut h: HashMap<&str, serde_json::Value> =
                event.iter().map(|(k, v)| (*k, json!(*v))).collect();
            debug_assert!(h.get("name").is_none());
            h.insert("name", json!(name));

            if let Some(s) = GLOBAL_EVENT_STREAM.read().unwrap().get(super::APP_TYPE_CM) {
                s.add(serde_json::ser::to_string(&h).unwrap_or_default())
            } else {
                println!(
                    "Push event {} failed. No {} event stream found.",
                    name,
                    super::APP_TYPE_CM
                );
                false
            }
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn start_listen_ipc() {
        use crate::ui_cm_interface::{start_ipc, ConnectionManager};

        #[cfg(target_os = "linux")]
        std::thread::spawn(crate::ipc::start_pa);

        let cm = ConnectionManager {
            ui_handler: FlutterHandler {},
        };
        std::thread::spawn(move || start_ipc(cm));
    }

    #[inline]
    pub fn cm_init() {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        start_listen_ipc();
    }

    #[cfg(target_os = "android")]
    use hbb_common::tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

    #[cfg(target_os = "android")]
    pub fn start_channel(
        rx: UnboundedReceiver<crate::ipc::Data>,
        tx: UnboundedSender<crate::ipc::Data>,
    ) {
        use crate::ui_cm_interface::start_listen;
        let cm = crate::ui_cm_interface::ConnectionManager {
            ui_handler: FlutterHandler {},
        };
        std::thread::spawn(move || start_listen(cm, rx, tx));
    }
}

pub fn make_fd_flutter(id: i32, entries: &Vec<FileEntry>, only_count: bool) -> String {
    let mut m = serde_json::Map::new();
    m.insert("id".into(), json!(id));
    let mut a = vec![];
    let mut n: u64 = 0;
    for entry in entries {
        n += entry.size;
        if only_count {
            continue;
        }
        let mut e = serde_json::Map::new();
        e.insert("name".into(), json!(entry.name.to_owned()));
        let tmp = entry.entry_type.value();
        e.insert("type".into(), json!(if tmp == 0 { 1 } else { tmp }));
        e.insert("time".into(), json!(entry.modified_time as f64));
        e.insert("size".into(), json!(entry.size as f64));
        a.push(e);
    }
    if only_count {
        m.insert("num_entries".into(), json!(entries.len() as i32));
    } else {
        m.insert("entries".into(), json!(a));
    }
    m.insert("total_size".into(), json!(n as f64));
    serde_json::to_string(&m).unwrap_or("".into())
}

pub fn get_cur_session_id() -> SessionID {
    CUR_SESSION_ID.read().unwrap().clone()
}

pub fn get_cur_peer_id() -> String {
    sessions::get_peer_id_by_session_id(&get_cur_session_id(), ConnType::DEFAULT_CONN)
        .unwrap_or("".to_string())
}

pub fn set_cur_session_id(session_id: SessionID) {
    let mut current = CUR_SESSION_ID.write().unwrap();
    if *current != session_id {
        crate::keyboard::shortcuts::transfer_released_modifiers(&current, &session_id);
        *current = session_id;
    }
}

#[inline]
fn serialize_resolutions(resolutions: &Vec<Resolution>) -> String {
    #[derive(Debug, serde::Serialize)]
    struct ResolutionSerde {
        width: i32,
        height: i32,
    }

    let mut v = vec![];
    resolutions
        .iter()
        .map(|r| {
            v.push(ResolutionSerde {
                width: r.width,
                height: r.height,
            })
        })
        .count();
    serde_json::ser::to_string(&v).unwrap_or("".to_string())
}

fn char_to_session_id(c: *const char) -> ResultType<SessionID> {
    if c.is_null() {
        bail!("Session id ptr is null");
    }
    let cstr = unsafe { std::ffi::CStr::from_ptr(c as _) };
    let str = cstr.to_str()?;
    SessionID::from_str(str).map_err(|e| anyhow!("{:?}", e))
}

pub fn session_get_rgba_size(session_id: SessionID, display: usize) -> usize {
    if let Some(session) = sessions::get_session_by_session_id(&session_id) {
        return session
            .display_rgbas
            .write()
            .unwrap()
            .get_mut(&display)
            .map_or(0, RgbaData::begin_read);
    }
    0
}

#[no_mangle]
pub extern "C" fn session_get_rgba(session_uuid_str: *const char, display: usize) -> *const u8 {
    if let Ok(session_id) = char_to_session_id(session_uuid_str) {
        if let Some(s) = sessions::get_session_by_session_id(&session_id) {
            return s.ui_handler.get_rgba(display);
        }
    }

    std::ptr::null()
}

pub fn session_next_rgba(session_id: SessionID, display: usize) {
    if let Some(s) = sessions::get_session_by_session_id(&session_id) {
        #[cfg(windows)]
        if !supports_external_textures() {
            if let Some(h) = s.ui_handler.session_handlers.read().unwrap().get(&session_id) {
                h.software.consumed(display, |frame| {
                    h.event_stream.as_ref().is_some_and(|stream| stream.add(frame))
                });
            }
            return;
        }
        s.ui_handler.next_rgba(display);
    }
}

fn update_display_target(
    session_id: SessionID,
    display: usize,
    reset_decoder: bool,
    update: impl FnOnce(&mut SessionHandler) -> bool,
) {
    for s in sessions::get_sessions() {
        let (refresh, decoder) = {
            let mut handlers = s.ui_handler.session_handlers.write().unwrap();
            let Some(h) = handlers.get_mut(&session_id) else {
                continue;
            };
            let refresh = update(h) && (h.displays.is_empty() || h.displays.contains(&display));
            (refresh, h.renderer.decoder_id(display))
        };
        // Never call the session while either render/handler lock is held.
        if refresh && supports_external_textures() {
            log::debug!("Display {display} ready after missed frame, requesting refresh");
            if reset_decoder {
                s.send(Data::ResetDecoder(Some(decoder)));
            } else {
                s.refresh_video(display as i32);
            }
        }
        break;
    }
}

#[inline]
pub fn session_set_size(session_id: SessionID, display: usize, width: usize, height: usize) {
    update_display_target(session_id, display, false, |h| {
        h.set_display_size(display, width, height)
    });
}

#[inline]
pub fn session_register_pixelbuffer_texture(session_id: SessionID, display: usize, ptr: usize) {
    update_display_target(session_id, display, false, |h| {
        h.renderer
            .register_output(display, RenderType::PixelBuffer, ptr)
    });
}

#[inline]
pub fn session_register_gpu_texture(_session_id: SessionID, _display: usize, _output_ptr: usize) {
    #[cfg(feature = "vram")]
    update_display_target(_session_id, _display, true, |h| {
        h.renderer
            .register_output(_display, RenderType::Texture, _output_ptr)
    });
}

#[inline]
#[cfg(not(feature = "vram"))]
pub fn get_adapter_luid() -> Option<i64> {
    None
}

#[cfg(feature = "vram")]
pub fn get_adapter_luid() -> Option<i64> {
    if !crate::ui_interface::use_texture_render() {
        return None;
    }
    let get_adapter_luid_func = match &*TEXTURE_GPU_RENDERER_PLUGIN {
        Ok(lib) => {
            let find_sym_res = unsafe {
                lib.symbol::<FlutterGpuTextureRendererPluginCApiGetAdapterLuid>(
                    "FlutterGpuTextureRendererPluginCApiGetAdapterLuid",
                )
            };
            match find_sym_res {
                Ok(sym) => Some(sym),
                Err(e) => {
                    log::error!("Failed to find symbol FlutterGpuTextureRendererPluginCApiGetAdapterLuid, {e}");
                    None
                }
            }
        }
        Err(e) => {
            log::error!("Failed to load texture gpu renderer plugin, {e}");
            None
        }
    };
    let adapter_luid = match get_adapter_luid_func {
        Some(get_adapter_luid_func) => unsafe { Some(get_adapter_luid_func()) },
        None => Default::default(),
    };
    return adapter_luid;
}

#[inline]
pub fn push_session_event(session_id: &SessionID, name: &str, event: Vec<(&str, &str)>) {
    if let Some(s) = sessions::get_session_by_session_id(session_id) {
        s.push_event(name, &event, &[]);
    }
}

#[inline]
pub fn push_global_event(channel: &str, event: String) -> Option<bool> {
    if channel.starts_with("window,") {
        // A native window can disappear while its asynchronous registration
        // is still queued. Prune a dead port on the next broadcast, atomically
        // with respect to replacement of the same channel.
        let mut streams = GLOBAL_EVENT_STREAM.write().unwrap();
        let sent = streams.get(channel)?.add(event);
        if !sent {
            streams.remove(channel);
        }
        return Some(sent);
    }
    Some(GLOBAL_EVENT_STREAM.read().unwrap().get(channel)?.add(event))
}

#[inline]
pub fn get_global_event_channels() -> Vec<String> {
    GLOBAL_EVENT_STREAM
        .read()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

pub fn start_global_event_stream(s: StreamSink<String>, app_type: String) -> ResultType<()> {
    // Register and retire by the exact same key, including the window ID.
    let old = GLOBAL_EVENT_STREAM.write().unwrap().insert(app_type, s);
    if let Some(old) = old {
        old.close();
    }
    Ok(())
}

pub fn stop_global_event_stream(app_type: String) {
    let removed = GLOBAL_EVENT_STREAM.write().unwrap().remove(&app_type);
    if let Some(stream) = removed {
        stream.close();
    }
}

#[inline]
fn session_send_touch_scale(
    session_id: SessionID,
    v: &serde_json::Value,
    alt: bool,
    ctrl: bool,
    shift: bool,
    command: bool,
) {
    match v.get("v").and_then(|s| s.as_i64()) {
        Some(scale) => {
            if let Some(session) = sessions::get_session_by_session_id(&session_id) {
                session.send_touch_scale(scale as _, alt, ctrl, shift, command);
            }
        }
        None => {}
    }
}

#[inline]
fn session_send_touch_pan(
    session_id: SessionID,
    v: &serde_json::Value,
    pan_event: &str,
    alt: bool,
    ctrl: bool,
    shift: bool,
    command: bool,
) {
    match v.get("v") {
        Some(v) => match (
            v.get("x").and_then(|x| x.as_i64()),
            v.get("y").and_then(|y| y.as_i64()),
        ) {
            (Some(x), Some(y)) => {
                if let Some(session) = sessions::get_session_by_session_id(&session_id) {
                    session
                        .send_touch_pan_event(pan_event, x as _, y as _, alt, ctrl, shift, command);
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn session_send_touch_event(
    session_id: SessionID,
    v: &serde_json::Value,
    alt: bool,
    ctrl: bool,
    shift: bool,
    command: bool,
) {
    match v.get("t").and_then(|t| t.as_str()) {
        Some("scale") => session_send_touch_scale(session_id, v, alt, ctrl, shift, command),
        Some(pan_event) => {
            session_send_touch_pan(session_id, v, pan_event, alt, ctrl, shift, command)
        }
        _ => {}
    }
}

pub fn session_send_pointer(session_id: SessionID, msg: String) {
    if let Ok(m) = serde_json::from_str::<HashMap<String, serde_json::Value>>(&msg) {
        let alt = m.get("alt").is_some();
        let ctrl = m.get("ctrl").is_some();
        let shift = m.get("shift").is_some();
        let command = m.get("command").is_some();
        match (m.get("k"), m.get("v")) {
            (Some(k), Some(v)) => match k.as_str() {
                Some("touch") => session_send_touch_event(session_id, v, alt, ctrl, shift, command),
                _ => {}
            },
            _ => {}
        }
    }
}

#[inline]
pub fn session_on_waiting_for_image_dialog_show(session_id: SessionID) {
    for s in sessions::get_sessions() {
        if let Some(h) = s.session_handlers.write().unwrap().get_mut(&session_id) {
            h.on_waiting_for_image_dialog_show();
        }
    }
}

#[inline]
pub fn get_cur_session() -> Option<FlutterSession> {
    sessions::get_session_by_session_id(&*CUR_SESSION_ID.read().unwrap())
}

#[inline]
pub fn try_sync_peer_option(
    session: &FlutterSession,
    cur_id: &SessionID,
    key: &str,
    _value: Option<serde_json::Value>,
) {
    let mut event = Vec::new();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if key == "view-only" {
        event = vec![
            ("k", json!(key.to_string())),
            ("v", json!(session.lc.read().unwrap().view_only.v)),
        ];
    }
    if ["keyboard_mode", "input_source"].contains(&key) {
        event = vec![("k", json!(key.to_string())), ("v", json!(""))];
    }
    if !event.is_empty() {
        session.push_event("sync_peer_option", &event, &[cur_id]);
    }
}

// sessions mod is used to avoid the big lock of sessions' map.
pub mod sessions {

    use super::*;

    lazy_static::lazy_static! {
        // peer -> peer session, peer session -> ui sessions
        static ref SESSIONS: RwLock<HashMap<(String, ConnType), FlutterSession>> = Default::default();
    }

    #[inline]
    pub fn get_session_count(peer_id: String, conn_type: ConnType) -> usize {
        SESSIONS
            .read()
            .unwrap()
            .get(&(peer_id, conn_type))
            .map(|s| s.ui_handler.session_handlers.read().unwrap().len())
            .unwrap_or(0)
    }

    #[inline]
    pub fn get_peer_id_by_session_id(id: &SessionID, conn_type: ConnType) -> Option<String> {
        SESSIONS
            .read()
            .unwrap()
            .iter()
            .find_map(|((peer_id, t), s)| {
                if *t == conn_type
                    && s.ui_handler
                        .session_handlers
                        .read()
                        .unwrap()
                        .contains_key(id)
                {
                    Some(peer_id.clone())
                } else {
                    None
                }
            })
    }

    #[inline]
    pub fn get_session_by_session_id(id: &SessionID) -> Option<FlutterSession> {
        SESSIONS
            .read()
            .unwrap()
            .values()
            .find(|s| {
                s.ui_handler
                    .session_handlers
                    .read()
                    .unwrap()
                    .contains_key(id)
            })
            .cloned()
    }

    #[inline]
    pub fn get_session_by_peer_id(peer_id: String, conn_type: ConnType) -> Option<FlutterSession> {
        SESSIONS.read().unwrap().get(&(peer_id, conn_type)).cloned()
    }

    // LoginConfigHandler::initialize strips the relay suffix and keeps the
    // server name, excluding its optional connection arguments.
    fn peer_key(id: &str) -> String {
        let mut parts = id.split('@');
        let peer = crate::ui_interface::handle_relay_id(parts.next().unwrap_or_default());
        match parts.next() {
            Some(server) => format!("{peer}@{}", server.split('?').next().unwrap_or_default()),
            None => peer.to_owned(),
        }
    }

    pub(super) fn session_for_start(id: &SessionID, peer: &str) -> ResultType<FlutterSession> {
        let expected = peer_key(peer);
        SESSIONS
            .read()
            .unwrap()
            .iter()
            .find(|((key, _), session)| {
                *key == expected && session.session_handlers.read().unwrap().contains_key(id)
            })
            .map(|(_, session)| session.clone())
            .ok_or_else(|| anyhow!("Session view is not registered for this peer"))
    }

    fn close_view(id: &SessionID, handler: SessionHandler) {
        crate::keyboard::shortcuts::clear_session_state(id);
        try_send_close_event(&handler.event_stream);
    }

    pub fn remove_session_by_session_id(id: &SessionID) -> Option<FlutterSession> {
        let close_related = LocalConfig::get_bool_option(
            keys::OPTION_ALLOW_CLOSE_OTHER_CONNECTIONS_ON_REMOTE_DESKTOP_WINDOW_CLOSE,
        );
        // Detaching the last view and taking the peer out of the map must be
        // atomic with respect to attaching a replacement view on reconnect.
        let mut sessions = SESSIONS.write().unwrap();
        let (key, handler) = sessions.iter().find_map(|(key, session)| {
            let mut handlers = session.ui_handler.session_handlers.write().unwrap();
            let handler = handlers.remove(id)?;
            if !handlers.is_empty() {
                check_remove_unused_displays(None, id, session, &handlers);
            }
            Some((handlers.is_empty().then(|| key.clone()), handler))
        })?;
        let Some(key) = key else {
            drop(sessions);
            close_view(id, handler);
            return None;
        };
        let removed = sessions.remove(&key)?;
        let related: Vec<_> = if close_related && key.1 == ConnType::DEFAULT_CONN {
            sessions
                .iter()
                .filter(|((peer, kind), _)| peer == &key.0 && *kind != ConnType::DEFAULT_CONN)
                .map(|(_, session)| session.clone())
                .collect()
        } else {
            Vec::new()
        };
        // Never call IPC or notify Flutter while holding the global map lock.
        drop(sessions);
        close_view(id, handler);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        update_session_count_to_server();
        for session in related {
            session.close();
            session
                .ui_handler
                .push_event::<&str>("close_connection", &[], &[]);
        }
        Some(removed)
    }

    /// Close every client session, returning how many peer sessions were closed.
    ///
    /// Used when the UI is gone but the process keeps running, e.g. the Android
    /// task is swiped away from recents while a foreground service keeps the
    /// process alive. The orphaned `io_loop` would otherwise keep answering
    /// `TestDelay`, so the peer never hits its inactivity timeout and the
    /// session stays established with no way to close it.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub fn close_all_sessions() -> usize {
        // Release held keys before draining: the release path sends through
        // `get_cur_session()`, which resolves against SESSIONS, so draining
        // first would take TO_RELEASE and then silently drop every key-up,
        // leaving the key stuck on the controlled side. A no-op when nothing
        // is held.
        crate::keyboard::release_remote_keys("map");
        // Drain so the map lock is released before closing each session.
        let sessions: Vec<FlutterSession> = SESSIONS
            .write()
            .unwrap()
            .drain()
            .map(|(_, session)| session)
            .collect();
        for session in sessions.iter() {
            let handlers =
                std::mem::take(&mut *session.ui_handler.session_handlers.write().unwrap());
            for (id, handler) in handlers {
                close_view(&id, handler);
            }
            session.close();
        }
        sessions.len()
    }

    /// Check if removing a session by session_id would result in removing the entire peer.
    ///
    /// Returns:
    /// - `true`: The session exists and removing it would leave the peer with no other sessions,
    ///           so the entire peer would be removed (equivalent to `remove_session_by_session_id` returning `Some`)
    /// - `false`: The session doesn't exist, or it exists but the peer has other sessions,
    ///            so the peer would not be removed (equivalent to `remove_session_by_session_id` returning `None`)
    #[inline]
    pub fn would_remove_peer_by_session_id(id: &SessionID) -> bool {
        for (_peer_key, s) in SESSIONS.read().unwrap().iter() {
            let read_lock = s.ui_handler.session_handlers.read().unwrap();
            if read_lock.contains_key(id) {
                // Found the session, check if it's the only one for this peer
                return read_lock.len() == 1;
            }
        }
        // Session not found
        false
    }

    fn check_remove_unused_displays(
        current: Option<usize>,
        session_id: &SessionID,
        session: &FlutterSession,
        handlers: &HashMap<SessionID, SessionHandler>,
    ) {
        // Set capture displays if some are not used any more.
        let mut remains_displays = HashSet::new();
        if let Some(current) = current {
            remains_displays.insert(current);
        }
        for (k, h) in handlers.iter() {
            if k == session_id {
                continue;
            }
            #[cfg(windows)]
            if !supports_external_textures() {
                remains_displays.extend(h.displays.iter().copied());
                continue;
            }
            if let Some(selected) = h.selected_displays() {
                remains_displays.extend(selected.iter().copied());
                continue;
            }
            remains_displays.extend(
                h.renderer
                    .map_display_sessions
                    .read()
                    .unwrap()
                    .keys()
                    .cloned(),
            );
        }
        if !remains_displays.is_empty() {
            session.capture_displays(
                vec![],
                vec![],
                remains_displays.iter().map(|d| *d as i32).collect(),
            );
        }
    }

    pub fn session_switch_display(is_desktop: bool, session_id: SessionID, value: Vec<i32>) {
        for s in SESSIONS.read().unwrap().values() {
            let mut write_lock = s.ui_handler.session_handlers.write().unwrap();
            if let Some(h) = write_lock.get_mut(&session_id) {
                h.displays = value.iter().map(|x| *x as usize).collect::<_>();
                if is_desktop && supports_external_textures() {
                    h.renderer.select_displays(&h.displays);
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                let displays_refresh = value.clone();
                if value.len() == 1 {
                    // Switch display.
                    // This operation will also cause the peer to send a switch display message.
                    // The switch display message will contain `SupportedResolutions`, which is useful when changing resolutions.
                    s.switch_display(value[0]);
                    // No stream notification while session_handlers is write-locked.
                    s.ui_handler.invalidate_rgba(value[0] as usize);

                    if !is_desktop {
                        s.capture_displays(vec![], vec![], value);
                    } else {
                        // Check if other displays are needed.
                        if value.len() == 1 {
                            check_remove_unused_displays(
                                Some(value[0] as _),
                                &session_id,
                                &s,
                                &write_lock,
                            );
                        }
                    }
                } else {
                    // Try capture all displays.
                    s.capture_displays(vec![], vec![], value);
                }
                // When switching display, we also need to send "Refresh display" message.
                // On the controlled side:
                // 1. If this display is not currently captured -> Refresh -> Message "Refresh display" is not required.
                // One more key frame (first frame) will be sent because the refresh message.
                // 2. If this display is currently captured -> Not refresh -> Message "Refresh display" is required.
                // Without the message, the control side cannot see the latest display image.
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                {
                    let is_support_multi_ui_session = crate::common::is_support_multi_ui_session(
                        &s.ui_handler.peer_info.read().unwrap().version,
                    );
                    if is_support_multi_ui_session {
                        for display in displays_refresh.iter() {
                            s.refresh_video(*display);
                        }
                    }
                }
                break;
            }
        }
    }

    fn registered(sessions: &HashMap<(String, ConnType), FlutterSession>, id: &SessionID) -> bool {
        sessions
            .values()
            .any(|s| s.session_handlers.read().unwrap().contains_key(id))
    }

    pub(super) fn insert_session(
        session_id: SessionID,
        conn_type: ConnType,
        session: FlutterSession,
    ) -> ResultType<FlutterSession> {
        let key = (session.get_id(), conn_type);
        let mut sessions = SESSIONS.write().unwrap();
        // Check and attach under the same lock, including cross-peer races.
        if registered(&sessions, &session_id) {
            bail!("Session ID is already registered");
        }
        if !session.lc.read().unwrap().uses_current_profile() {
            bail!("Account changed. Please reconnect.");
        }
        // An open view stays usable after an account switch, but new views
        // must not inherit its connection or remembered credentials.
        let session = if let Some(existing) = sessions.get(&key) {
            if !existing.lc.read().unwrap().uses_current_profile() {
                bail!("Close the previous account's session for this device and reconnect.");
            }
            existing.clone()
        } else {
            sessions.insert(key, session.clone());
            session
        };
        session
            .ui_handler
            .session_handlers
            .write()
            .unwrap()
            .insert(session_id, Default::default());
        drop(sessions);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        update_session_count_to_server();
        Ok(session)
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn update_session_count_to_server() {
        use hbb_common::tokio::sync::watch;
        // Unit tests exercise the worker with an in-memory publisher.
        if cfg!(test) {
            return;
        }
        static UPDATES: std::sync::OnceLock<Option<watch::Sender<()>>> = std::sync::OnceLock::new();
        let updates = UPDATES.get_or_init(|| {
            let runtime = match crate::flutter_ffi::desktop_ipc_runtime() {
                Ok(runtime) => runtime,
                Err(error) => {
                    log::warn!("Cannot start session count publisher: {error}");
                    return None;
                }
            };
            let (tx, rx) = watch::channel(());
            runtime.spawn(publish_session_counts(
                rx,
                || SESSIONS.read().unwrap().len(),
                crate::ipc::update_controlling_session_count,
            ));
            Some(tx)
        });
        if let Some(tx) = updates {
            tx.send_replace(());
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn publish_session_counts<F: std::future::Future<Output = ResultType<()>>>(
        mut updates: hbb_common::tokio::sync::watch::Receiver<()>,
        snapshot: impl Fn() -> usize,
        mut publish: impl FnMut(usize) -> F,
    ) {
        // Queue only a wakeup. Concurrent add/remove calls can arrive out of
        // order, so each write reads the latest count after the previous send.
        while updates.changed().await.is_ok() {
            let count = snapshot();
            let timeout = std::time::Duration::from_secs(2);
            match hbb_common::tokio::time::timeout(timeout, publish(count)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => log::debug!("Session count IPC failed: {error}"),
                Err(_) => log::debug!("Session count IPC timed out"),
            }
        }
    }

    #[inline]
    pub fn insert_peer_session_id(
        peer_id: String,
        conn_type: ConnType,
        session_id: SessionID,
        displays: Vec<i32>,
    ) -> bool {
        let sessions = SESSIONS.write().unwrap();
        if registered(&sessions, &session_id) {
            return false;
        }
        if let Some(s) = sessions.get(&(peer_key(&peer_id), conn_type)) {
            if !s.lc.read().unwrap().uses_current_profile() {
                return false;
            }
            let mut h = SessionHandler::default();
            h.displays = displays.iter().map(|x| *x as usize).collect::<_>();
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let is_support_multi_ui_session = crate::common::is_support_multi_ui_session(
                &s.ui_handler.peer_info.read().unwrap().version,
            );
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let is_support_multi_ui_session = false;
            h.renderer.is_support_multi_ui_session = is_support_multi_ui_session;
            h.renderer.select_displays(&h.displays);
            let _ = s
                .ui_handler
                .session_handlers
                .write()
                .unwrap()
                .insert(session_id, h);
            // If the session is a single display session, it may be a software rgba rendered display.
            // If this is the second time the display is opened, the old valid flag may be true.
            if displays.len() == 1 {
                s.ui_handler.invalidate_rgba(displays[0] as usize);
            }
            true
        } else {
            false
        }
    }

    #[inline]
    pub fn get_sessions() -> Vec<FlutterSession> {
        SESSIONS.read().unwrap().values().cloned().collect()
    }

    #[inline]
    #[cfg(not(target_os = "ios"))]
    pub fn has_sessions_running(conn_type: ConnType) -> bool {
        SESSIONS.read().unwrap().iter().any(|((_, r#type), s)| {
            *r#type == conn_type && s.session_handlers.read().unwrap().len() != 0
        })
    }

    #[inline]
    #[cfg(not(target_os = "ios"))]
    pub fn has_connected_sessions_running(conn_type: ConnType) -> bool {
        SESSIONS.read().unwrap().iter().any(|((_, r#type), s)| {
            *r#type == conn_type
                && s.session_handlers.read().unwrap().len() != 0
                && s.connection_round_state.lock().unwrap().is_connected()
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use hbb_common::{config::OVERWRITE_LOCAL_SETTINGS, tokio::sync::mpsc};

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        #[hbb_common::tokio::test(start_paused = true)]
        async fn slow_or_failed_session_count_ipc_coalesces_to_latest_count() {
            use hbb_common::tokio::{self, sync::watch};
            let count = RwLock::new(1usize);
            let (tx, rx) = watch::channel(());
            let (sent, mut received) = mpsc::unbounded_channel();
            let worker = publish_session_counts(
                rx,
                || *count.read().unwrap(),
                |n| {
                    sent.send(n).unwrap();
                    async move {
                        match n {
                            1 => std::future::pending().await,
                            2 => Err(anyhow!("offline")),
                            _ => Ok(()),
                        }
                    }
                },
            );
            let count = &count;
            let changes = async move {
                tx.send_replace(());
                assert_eq!(received.recv().await, Some(1));
                for n in [4, 3, 2] {
                    *count.try_write().expect("no lock during IPC") = n;
                    tx.send_replace(());
                }
                assert_eq!(received.recv().await, Some(2));
                *count.write().unwrap() = 0;
                tx.send_replace(());
                assert_eq!(received.recv().await, Some(0));
            };
            tokio::join!(worker, changes);
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        #[test]
        fn a_reconnected_view_starts_on_the_peers_display_until_restored() {
            let ui = FlutterHandler::default();
            let id = SessionID::new_v4();
            let view = SessionHandler {
                displays: vec![1],
                ..Default::default()
            };
            ui.session_handlers.write().unwrap().insert(id, view);
            ui.set_peer_info(&PeerInfo {
                version: "1.5.5".into(),
                current_display: 0,
                displays: vec![DisplayInfo::default(); 2],
                ..Default::default()
            });
            let mut views = ui.session_handlers.write().unwrap();
            let view = views.get_mut(&id).unwrap();
            view.set_display_size(1, 1920, 1080);
            assert_eq!(view.displays, [0]);
            // The next switch can reuse a layout that already arrived.
            let slots = view.renderer.map_display_sessions.read().unwrap();
            assert_eq!(slots[&1].size, (1920, 1080));
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        #[test]
        fn remaining_capture_follows_the_selection_while_textures_detach() {
            let session = FlutterSession::default();
            let (tx, mut rx) = mpsc::unbounded_channel();
            *session.sender.write().unwrap() = Some(tx);
            let mut view = SessionHandler {
                displays: vec![1],
                ..Default::default()
            };
            view.renderer.is_support_multi_ui_session = true;
            view.renderer
                .register_output(0, RenderType::PixelBuffer, 19);
            view.renderer.select_displays(&view.displays);
            view.set_display_size(0, 1920, 1080);
            let handlers = HashMap::from([(SessionID::new_v4(), view)]);
            check_remove_unused_displays(None, &SessionID::new_v4(), &session, &handlers);
            let Data::Message(msg) = rx.try_recv().unwrap() else {
                panic!("expected a capture request")
            };
            assert_eq!(msg.misc().capture_displays().set, [1]);
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        #[test]
        fn relative_mouse_exit_belongs_to_each_live_view() {
            let session = FlutterSession::default();
            let (first, second) = (SessionID::new_v4(), SessionID::new_v4());
            {
                let mut views = session.session_handlers.write().unwrap();
                views.insert(first, Default::default());
                views.insert(second, Default::default());
            }
            session.set_relative_mouse_mode(&first, true);
            assert!(!session.relative_mouse_mode(&second));
            session.set_relative_mouse_mode(&second, true);
            session.set_relative_mouse_mode(&second, false);
            assert!(session.relative_mouse_mode(&first));
            session.session_handlers.write().unwrap().remove(&first);
            session.set_relative_mouse_mode(&first, true);
            assert!(!session.relative_mouse_mode(&first));
        }

        #[cfg(windows)]
        fn test_frame(color: u8) -> EventToUI {
            EventToUI::SoftwareFrame {
                display: 0,
                width: 1,
                height: 1,
                pixels: vec![color, 0, 0, 255],
            }
        }

        #[cfg(windows)]
        #[test]
        fn software_frames_keep_only_latest_per_view_and_display() {
            let first = SoftwareFrames::default();
            let other = SoftwareFrames::default();
            let mut received = Vec::new();
            let mut send = |frame| {
                let EventToUI::SoftwareFrame { pixels, .. } = frame else {
                    panic!("expected software pixels");
                };
                received.push(pixels[0]);
                true
            };
            assert!(first.submit(0, test_frame(1), &mut send).is_none());
            let waiting = test_frame(2);
            let EventToUI::SoftwareFrame { ref pixels, .. } = waiting else {
                panic!("expected software pixels");
            };
            let allocation = pixels.as_ptr();
            assert!(first.submit(0, waiting, &mut send).is_none());
            let recycled = first.submit(0, test_frame(3), &mut send).unwrap();
            assert_eq!(recycled.as_ptr(), allocation);
            assert_eq!(recycled[0], 2);
            assert!(first.submit(1, test_frame(4), &mut send).is_none());
            assert!(other.submit(0, test_frame(5), &mut send).is_none());
            first.consumed(0, &mut send);
            first.consumed(0, &mut send);
            assert!(first.submit(0, test_frame(6), &mut send).is_none());
            assert_eq!(received, [1, 4, 5, 3, 6]);
        }

        #[cfg(windows)]
        #[test]
        fn failed_software_frame_delivery_does_not_stall_a_new_stream() {
            let frames = SoftwareFrames::default();
            assert!(frames.submit(0, test_frame(1), |_| false).is_none());
            assert!(frames.submit(0, test_frame(2), |_| true).is_none());
            assert!(frames.submit(0, test_frame(3), |_| true).is_none());
            frames.consumed(0, |_| false);
            assert!(frames.0.lock().unwrap().is_empty());
        }

        #[test]
        fn screenshot_data_stays_with_its_requesting_window() -> std::io::Result<()> {
            let ui = FlutterHandler::default();
            let (a, b) = (SessionID::new_v4(), SessionID::new_v4());
            for (id, color) in [(a, 1u8), (b, 2u8)] {
                ui.session_handlers
                    .write()
                    .unwrap()
                    .insert(id, Default::default());
                assert!(ui.begin_screenshot(id));
                ui.handle_screenshot_resp(ScreenshotResponse {
                    sid: id.to_string(),
                    data: vec![color].into(),
                    ..Default::default()
                });
            }
            // A duplicate or a failed attempt cannot overwrite a pending save.
            for msg in ["", "Failed"] {
                if !msg.is_empty() {
                    assert!(ui.begin_screenshot(a));
                }
                ui.handle_screenshot_resp(ScreenshotResponse {
                    sid: a.to_string(),
                    data: vec![3].into(),
                    msg: msg.to_owned(),
                    ..Default::default()
                });
            }
            assert_eq!(ui.handle_screenshot(b, "2".to_owned()), "");
            let path = std::env::temp_dir().join(format!("screenshot-{a}.png"));
            assert_eq!(ui.handle_screenshot(a, format!("0:{}", path.display())), "");
            assert_eq!(std::fs::read(&path)?, [1]);
            std::fs::remove_file(path)?;
            ui.session_handlers.write().unwrap().remove(&a);
            assert!(!ui.begin_screenshot(a));
            assert!(!ui.handle_screenshot(a, "2".to_owned()).is_empty());
            Ok(())
        }

        #[test]
        fn pointer_events_enter_the_session_in_call_order_before_returning() {
            use crate::input::{
                MOUSE_BUTTON_LEFT, MOUSE_TYPE_DOWN, MOUSE_TYPE_MOVE, MOUSE_TYPE_UP,
            };
            use flutter_rust_bridge::SyncReturn;

            let id = SessionID::new_v4();
            let key = ("ordered-pointer".to_owned(), ConnType::DEFAULT_CONN);
            let session = FlutterSession::default();
            let (tx, mut rx) = mpsc::unbounded_channel();
            *session.sender.write().unwrap() = Some(tx);
            session
                .session_handlers
                .write()
                .unwrap()
                .insert(id, Default::default());
            SESSIONS.write().unwrap().insert(key.clone(), session);
            let left = MOUSE_BUTTON_LEFT << 3;
            // First click after a resize, then a drag across the origin.
            for (msg, expected) in [
                (r#"{"x":"620","y":"372"}"#, (MOUSE_TYPE_MOVE, 620, 372)),
                (
                    r#"{"type":"down","buttons":"left"}"#,
                    (MOUSE_TYPE_DOWN | left, 0, 0),
                ),
                (
                    r#"{"type":"up","buttons":"left"}"#,
                    (MOUSE_TYPE_UP | left, 0, 0),
                ),
                (r#"{"x":"0","y":"0"}"#, (MOUSE_TYPE_MOVE, 0, 0)),
                (
                    r#"{"type":"down","buttons":"left"}"#,
                    (MOUSE_TYPE_DOWN | left, 0, 0),
                ),
                (
                    r#"{"x":"-3","y":"5","buttons":"left"}"#,
                    (MOUSE_TYPE_MOVE | left, -3, 5),
                ),
                (
                    r#"{"type":"up","buttons":"left"}"#,
                    (MOUSE_TYPE_UP | left, 0, 0),
                ),
            ] {
                let SyncReturn(()) = crate::flutter_ffi::session_enqueue_mouse(id, msg.into());
                let Data::Message(m) = rx.try_recv().unwrap() else {
                    panic!("expected mouse message")
                };
                let Some(message::Union::MouseEvent(mouse)) = m.union else {
                    panic!("expected mouse event")
                };
                assert_eq!((mouse.mask, mouse.x, mouse.y), expected);
            }
            assert!(rx.try_recv().is_err());
            SESSIONS.write().unwrap().remove(&key);
        }

        #[test]
        fn refresh_rate_follows_the_remaining_view_after_minimize_and_close() {
            use crate::flutter_ffi::session_set_display_refresh_rate as report;
            let peer = "refresh-remaining-view";
            let kind = ConnType::DEFAULT_CONN;
            let session = FlutterSession::default();
            session.lc.write().unwrap().initialize(
                peer.into(), kind, None, false, None, None, None, "",
            );
            let first = SessionID::new_v4();
            let second = SessionID::new_v4();
            insert_session(first, kind, session.clone()).unwrap();
            let rate = || session.ui_handler.display_refresh_rate();
            report(first, 60);
            session_add_existed(peer.into(), second, vec![1], false).unwrap();
            assert_eq!(rate(), 60);
            report(second, 144);
            assert_eq!(rate(), 144);
            report(second, 0);
            // The first window still has 60 cached and will not report it again.
            assert!(remove_session_by_session_id(&second).is_none());
            assert_eq!(rate(), 60);
            report(second, 120);
            assert_eq!(rate(), 60);
            assert!(remove_session_by_session_id(&first).is_some());
            assert_eq!(rate(), 0);
        }

        #[test]
        fn refresh_rate_distinguishes_unreported_minimized_and_visible_views() {
            use crate::flutter_ffi::session_set_display_refresh_rate as report;
            let peer = "refresh-independent-views";
            let kind = ConnType::DEFAULT_CONN;
            let session = FlutterSession::default();
            session.lc.write().unwrap().initialize(
                peer.into(), kind, None, false, None, None, None, "",
            );
            let a = SessionID::new_v4();
            let b = SessionID::new_v4();
            insert_session(a, kind, session.clone()).unwrap();
            let rate = || session.ui_handler.display_refresh_rate();
            assert_eq!(rate(), 0);
            report(a, 0);
            session_add_existed(peer.into(), b, vec![1], false).unwrap();
            assert_eq!(rate(), 0);
            report(b, 30); // Visible window without monitor timing.
            report(a, 60);
            report(b, 30);
            assert_eq!(rate(), 60);
            report(a, 0);
            assert_eq!(rate(), 30);
            report(b, 0);
            assert_eq!(rate(), 0);
            report(b, 120);
            assert_eq!(rate(), 120);
            assert!(remove_session_by_session_id(&b).is_none());
            assert_eq!(rate(), 0);
            assert!(remove_session_by_session_id(&a).is_some());
        }

        #[test]
        fn session_stream_requires_its_registered_peer_and_live_view() {
            let view = SessionID::new_v4();
            let session = FlutterSession::default();
            let peer = "view-test-a/r@example.invalid?mode=1";
            let kind = ConnType::DEFAULT_CONN;
            session.lc.write().unwrap().initialize(
                peer.into(),
                kind,
                None,
                false,
                None,
                None,
                None,
                "",
            );
            insert_session(view, kind, session.clone()).unwrap();
            assert!(Arc::ptr_eq(
                &session_for_start(&view, peer).unwrap(),
                &session
            ));
            assert!(Arc::ptr_eq(
                &session_for_start(&view, "view-test-a@example.invalid").unwrap(),
                &session,
            ));
            assert!(session_for_start(&view, "view-test-b@example.invalid").is_err());
            assert!(session_for_start(&view, "view-test-a@other.invalid").is_err());
            assert!(
                insert_session(view, ConnType::VIEW_CAMERA, FlutterSession::default()).is_err()
            );
            assert!(session_add_existed(peer.into(), view, vec![0], false).is_err());
            let second = SessionID::new_v4();
            session_add_existed(peer.into(), second, vec![1], false).unwrap();
            let released =
                Arc::downgrade(&session.session_handlers.read().unwrap()[&second].screenshot);
            assert!(remove_session_by_session_id(&second).is_none());
            assert!(released.upgrade().is_none());
            assert!(session_for_start(&second, peer).is_err());
            assert!(session_for_start(&view, peer).is_ok());
            assert!(remove_session_by_session_id(&view).is_some());
            assert!(session_for_start(&view, peer).is_err());
            assert!(session_add_existed(peer.into(), second, vec![1], false).is_err());
        }

        #[test]
        fn account_switch_prevents_session_reuse_without_closing_the_original_view() {
            let peer = "account-switch-test";
            let kind = ConnType::DEFAULT_CONN;
            let create = || {
                let session = FlutterSession::default();
                session.lc.write().unwrap().initialize(
                    peer.into(),
                    kind,
                    None,
                    false,
                    None,
                    None,
                    None,
                    "",
                );
                session
            };
            let original = create();
            let (first, second) = (SessionID::new_v4(), SessionID::new_v4());
            insert_session(first, kind, original.clone()).unwrap();
            assert!(Arc::ptr_eq(
                &insert_session(second, kind, create()).unwrap(),
                &original,
            ));
            assert!(remove_session_by_session_id(&second).is_none());
            {
                let mut login = original.lc.write().unwrap();
                let mut previous = login.load_config();
                previous.loaded_scope = Some("previous-account".into());
                login.save_config(previous);
            }
            assert!(insert_session(second, kind, create()).is_err());
            assert!(session_add_existed(peer.into(), second, vec![1], false).is_err());
            assert!(get_session_by_session_id(&second).is_none());
            assert!(Arc::ptr_eq(
                &session_for_start(&first, peer).unwrap(),
                &original
            ));
            assert!(remove_session_by_session_id(&first).is_some());
            assert!(insert_session(second, kind, original).is_err());
            insert_session(second, kind, create()).unwrap();
            assert!(remove_session_by_session_id(&second).is_some());
        }

        #[test]
        fn closing_last_desktop_window_stops_same_peer_connections_before_ui_cleanup() {
            let mut receivers = Vec::new();
            let (desktop_id, display_id) = (SessionID::new_v4(), SessionID::new_v4());
            for (id, kind) in [
                ("close-test-a", ConnType::DEFAULT_CONN),
                ("close-test-a", ConnType::FILE_TRANSFER),
                ("close-test-a", ConnType::PORT_FORWARD),
                ("close-test-a", ConnType::RDP),
                ("close-test-a", ConnType::VIEW_CAMERA),
                ("close-test-a", ConnType::TERMINAL),
                ("close-test-b", ConnType::FILE_TRANSFER),
            ] {
                let session = FlutterSession::default();
                let mut lc = session.lc.write().unwrap();
                lc.initialize(id.into(), kind, None, false, None, None, None, "");
                drop(lc);
                let (tx, rx) = mpsc::unbounded_channel();
                *session.sender.write().unwrap() = Some(tx);
                if kind == ConnType::DEFAULT_CONN {
                    let mut handlers = session.session_handlers.write().unwrap();
                    handlers.insert(desktop_id, Default::default());
                }
                SESSIONS.write().unwrap().insert((id.into(), kind), session);
                receivers.push((id, kind, rx));
            }
            let option = keys::OPTION_ALLOW_CLOSE_OTHER_CONNECTIONS_ON_REMOTE_DESKTOP_WINDOW_CLOSE;
            let previous = OVERWRITE_LOCAL_SETTINGS
                .read()
                .unwrap()
                .get(option)
                .cloned();
            let desktop = get_session_by_session_id(&desktop_id).unwrap();
            for value in ["", "N"] {
                OVERWRITE_LOCAL_SETTINGS
                    .write()
                    .unwrap()
                    .insert(option.into(), value.into());
                let detached = remove_session_by_session_id(&desktop_id).unwrap();
                assert!(get_session_by_session_id(&desktop_id).is_none());
                insert_session(desktop_id, ConnType::DEFAULT_CONN, detached).unwrap();
                assert!(receivers
                    .iter_mut()
                    .all(|(_, _, rx)| rx.try_recv().is_err()));
            }
            OVERWRITE_LOCAL_SETTINGS
                .write()
                .unwrap()
                .insert(option.into(), "Y".into());
            desktop
                .session_handlers
                .write()
                .unwrap()
                .insert(display_id, Default::default());
            crate::flutter_ffi::session_close(display_id);
            // A delayed second close from the previous window is harmless.
            crate::flutter_ffi::session_close(display_id);
            assert!(get_session_by_session_id(&desktop_id).is_some());
            for (_, kind, rx) in &mut receivers {
                assert!(*kind == ConnType::DEFAULT_CONN || rx.try_recv().is_err());
            }
            crate::flutter_ffi::session_close(desktop_id);
            for (id, kind, mut rx) in receivers {
                let closed = matches!(rx.try_recv(), Ok(Data::Close));
                assert_eq!(closed, id == "close-test-a", "{id} {kind:?}");
                SESSIONS.write().unwrap().remove(&(id.into(), kind));
            }
            let mut options = OVERWRITE_LOCAL_SETTINGS.write().unwrap();
            if let Some(previous) = previous {
                options.insert(option.into(), previous);
            } else {
                options.remove(option);
            }
        }
    }
}

pub(super) mod async_tasks {
    use hbb_common::{
        bail,
        tokio::{self, sync::mpsc},
        ResultType,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    type TxQueryOnlines = mpsc::Sender<Vec<String>>;
    lazy_static::lazy_static! {
        static ref TX_QUERY_ONLINES: Arc<Mutex<Option<TxQueryOnlines>>> = Default::default();
    }

    #[inline]
    pub fn start_flutter_async_runner() {
        std::thread::spawn(start_flutter_async_runner_);
    }

    #[allow(dead_code)]
    pub fn stop_flutter_async_runner() {
        let _ = TX_QUERY_ONLINES.lock().unwrap().take();
    }

    #[tokio::main(flavor = "current_thread")]
    async fn start_flutter_async_runner_() {
        // Keep a single lookup in flight. Search suggestions and the visible
        // cards can refresh together, especially after restoring the window.
        const PENDING: usize = 4;
        let (tx_onlines, mut rx_onlines) = mpsc::channel::<Vec<String>>(PENDING);
        TX_QUERY_ONLINES.lock().unwrap().replace(tx_onlines);
        let mut requests = Vec::with_capacity(PENDING);
        while rx_onlines.recv_many(&mut requests, PENDING).await != 0 {
            let ids = merge_online_queries(&mut requests);
            crate::client::peer_online::query_online_states(ids, handle_query_onlines).await;
        }
    }

    fn merge_online_queries(requests: &mut Vec<Vec<String>>) -> Vec<String> {
        let mut ids = requests.pop().unwrap_or_default();
        if !requests.is_empty() {
            ids.extend(requests.drain(..).flatten());
            ids.sort_unstable();
            ids.dedup();
        }
        ids
    }

    #[cfg(test)]
    mod tests {
        use super::merge_online_queries;

        #[test]
        fn online_queries_coalesce_pending_views_without_reordering_single_requests() {
            let mut requests = vec![vec!["b".into(), "a".into()]];
            assert_eq!(merge_online_queries(&mut requests), ["b", "a"]);
            assert!(requests.is_empty());
            requests.extend([vec!["c".into(), "b".into()], vec!["a".into(), "b".into()]]);
            assert_eq!(merge_online_queries(&mut requests), ["a", "b", "c"]);
            assert!(requests.is_empty());
        }
    }

    pub fn query_onlines(ids: Vec<String>) -> ResultType<()> {
        if let Some(tx) = TX_QUERY_ONLINES.lock().unwrap().as_ref() {
            // Ignore if the channel is full.
            tx.try_send(ids)?;
        } else {
            bail!("No tx_query_onlines");
        }
        Ok(())
    }

    fn handle_query_onlines(onlines: Vec<String>, offlines: Vec<String>) {
        let data = HashMap::from([
            ("name", "callback_query_onlines".to_owned()),
            ("onlines", onlines.join(",")),
            ("offlines", offlines.join(",")),
        ]);
        let _res = super::push_global_event(
            super::APP_TYPE_MAIN,
            serde_json::ser::to_string(&data).unwrap_or("".to_owned()),
        );
    }
}
