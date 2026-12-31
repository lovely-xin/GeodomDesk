use crate::{
    common::{get_supported_keyboard_modes, is_keyboard_mode_supported},
    input::{
        MOUSE_BUTTON_LEFT, MOUSE_BUTTON_RIGHT, MOUSE_TYPE_DOWN, MOUSE_TYPE_MASK,
        MOUSE_TYPE_TRACKPAD, MOUSE_TYPE_UP, MOUSE_TYPE_WHEEL,
    },
    ui_interface::use_texture_render,
};
use async_trait::async_trait;
#[cfg(all(target_os = "windows", not(feature = "flutter")))]
use base::config::keys;
#[cfg(not(feature = "flutter"))]
use base::fs;
use base::message_proto::*;
#[cfg(feature = "flutter")]
use bytes::Bytes;
use hbb_common::{
    allow_err,
    config::{Config, LocalConfig, PeerConfig},
    get_version_number, log,
    rendezvous_proto::ConnType,
    tokio::{self, sync::mpsc, time::Instant},
    tokio_util::sync::CancellationToken,
    whoami, SessionID, Stream,
};
use rdev::{Event, EventType::*, KeyCode};
use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    str::FromStr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, RwLock,
    },
    time::SystemTime,
};
use uuid::Uuid;

use crate::client::io_loop::Remote;
use crate::client::{
    check_if_retry, handle_hash, handle_login_error, handle_login_from_ui, handle_test_delay,
    input_os_password, send_mouse, send_pointer_device_event, FileManager, Key, LoginConfigHandler,
    QualityStatus, KEY_MAP,
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::common::GrabState;
use crate::keyboard;
use crate::{client::Data, client::Interface};

#[cfg(any(target_os = "android", target_os = "ios", test))]
#[path = "platform/mobile_wheel.rs"]
mod mobile_wheel;

const CHANGE_RESOLUTION_VALID_TIMEOUT_SECS: u64 = 15;

#[derive(Clone, Default)]
pub struct Session<T: InvokeUiSession> {
    pub password: String,
    pub args: Vec<String>,
    pub lc: Arc<RwLock<LoginConfigHandler>>,
    pub sender: Arc<RwLock<Option<mpsc::UnboundedSender<Data>>>>,
    pub ui_handler: T,
    pub server_keyboard_enabled: Arc<RwLock<bool>>,
    pub server_file_transfer_enabled: Arc<RwLock<bool>>,
    pub server_clipboard_enabled: Arc<RwLock<bool>>,
    pub connection_round_state: Arc<Mutex<ConnectionRoundState>>,
    // Indicate whether the session is reconnected.
    // Used to auto start file transfer after reconnection.
    pub reconnect_count: Arc<AtomicUsize>,
    pub last_audit_note: Arc<Mutex<String>>,
    pub audit_guid: Arc<Mutex<String>>,
    // Every cursor shape as the peer sent it, compressed, by the id the UI knows it by. The
    // peer sends a shape once, and a window asks for it whenever it has to draw it again.
    #[cfg(feature = "flutter")]
    pub cursor_shapes: Arc<RwLock<HashMap<u64, CursorData>>>,
}

#[derive(Clone)]
pub struct SessionPermissionConfig {
    pub lc: Arc<RwLock<LoginConfigHandler>>,
    pub server_keyboard_enabled: Arc<RwLock<bool>>,
    pub server_file_transfer_enabled: Arc<RwLock<bool>>,
    pub server_clipboard_enabled: Arc<RwLock<bool>>,
}

struct ChangeDisplayRecord {
    time: Instant,
    display: i32,
    width: i32,
    height: i32,
}

enum ConnectionState {
    Idle,
    Connecting,
    Connected,
    Disconnected,
}

/// ConnectionRoundState is used to control the reconnecting logic.
pub struct ConnectionRoundState {
    round: u32,
    last_login: Option<u32>,
    pending_resolutions: Vec<ChangeDisplayRecord>,
    // A complete view-only cycle can precede the IO loop's next display report.
    pub(crate) cancel_virtual_display_adds: bool,
    state: ConnectionState,
    cancel: CancellationToken,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(crate) clipboard_writes: crate::clipboard::ClipboardWrites,
}

impl ConnectionRoundState {
    pub(crate) fn begin(&mut self, initial: bool) -> Option<(u32, CancellationToken)> {
        // A closed view cannot launch a delayed worker. Reattaching a view
        // must also leave the existing peer's connection alone.
        if self.cancel.is_cancelled()
            || matches!(self.state, ConnectionState::Connecting)
            || (initial && !matches!(self.state, ConnectionState::Idle))
        {
            return None;
        }
        self.cancel_round();
        self.cancel_virtual_display_adds = false;
        self.cancel = CancellationToken::new();
        self.round = self.round.wrapping_add(1);
        self.state = ConnectionState::Connecting;
        Some((self.round, self.cancel.clone()))
    }

    fn cancel_round(&mut self) {
        self.pending_resolutions.clear();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        self.clipboard_writes.revoke();
        self.cancel.cancel();
    }

    pub(crate) fn set_connected(&mut self, round: u32) -> bool {
        if self.round != round
            || self.cancel.is_cancelled()
            || !matches!(self.state, ConnectionState::Connecting)
        {
            return false;
        }
        self.state = ConnectionState::Connected;
        true
    }

    pub fn set_disconnected(&mut self, round: u32) -> bool {
        if self.round != round {
            false
        } else {
            self.pending_resolutions.clear();
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            self.clipboard_writes.revoke();
            self.state = ConnectionState::Disconnected;
            true
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.state, ConnectionState::Connected) && !self.cancel.is_cancelled()
    }

    pub(crate) fn set_logged_in(&mut self, round: u32) -> bool {
        if !self.is_current_connected(round) {
            return false;
        }
        self.last_login = Some(round);
        true
    }

    pub(crate) fn is_logged_in(&self) -> bool {
        self.last_login == Some(self.round) && self.is_connected()
    }

    // A transfer may finish draining while the replacement is still dialing.
    // Once the replacement logs in it owns the resume queue, including on exit.
    pub(crate) fn owns_transfers(&self, round: u32) -> bool {
        self.last_login == Some(round)
    }

    pub(crate) fn is_current_connected(&self, round: u32) -> bool {
        self.round == round && self.is_connected()
    }

    pub(crate) fn revoke_resolutions(&mut self, round: u32) {
        if self.round == round {
            self.pending_resolutions.clear();
        }
    }

    fn confirm_resolution(&mut self, round: u32, reply: &SwitchDisplay) -> bool {
        if !self.is_current_connected(round) {
            return false;
        }
        let Some(i) = self
            .pending_resolutions
            .iter()
            .position(|r| r.matches(reply))
        else {
            return false;
        };
        self.pending_resolutions.swap_remove(i);
        true
    }
}

impl Default for ConnectionRoundState {
    fn default() -> Self {
        Self {
            round: 0,
            last_login: None,
            pending_resolutions: Vec::new(),
            cancel_virtual_display_adds: false,
            state: ConnectionState::Idle,
            cancel: CancellationToken::new(),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            clipboard_writes: Default::default(),
        }
    }
}

#[cfg(test)]
mod round_tests {
    use super::*;

    #[cfg(feature = "flutter")]
    #[test]
    fn read_only_switches_do_not_apply_saved_modes_or_forget_them() {
        let session = Session::<crate::flutter::FlutterHandler>::default();
        let state = &session.connection_round_state;
        let (round, _) = state.lock().unwrap().begin(true).unwrap();
        assert!(state.lock().unwrap().set_connected(round));
        assert!(state.lock().unwrap().set_logged_in(round));
        session
            .lc
            .write()
            .unwrap()
            .get_config()
            .custom_resolutions
            .insert(
                "0".into(),
                hbb_common::config::Resolution { w: 1600, h: 900 },
            );
        let (tx, mut rx) = mpsc::unbounded_channel();
        session.sender.write().unwrap().replace(tx);
        for (keyboard, read_only) in [(false, false), (true, true)] {
            *session.server_keyboard_enabled.write().unwrap() = keyboard;
            session.lc.write().unwrap().get_config().view_only.v = read_only;
            session.try_change_init_resolution(0);
            session.change_resolution(0, 1280, 720);
            assert!(rx.try_recv().is_err());
            session.switch_display(0);
            let Ok(Data::Message(msg)) = rx.try_recv() else {
                panic!("expected a display switch");
            };
            assert!(msg.misc().has_switch_display());
            let switch = msg.misc().switch_display();
            assert_eq!((switch.width, switch.height), (0, 0));
            if !use_texture_render() {
                let Ok(Data::Message(capture)) = rx.try_recv() else {
                    panic!("expected a capture selection");
                };
                assert_eq!(capture.misc().capture_displays().set, [0]);
            }
            assert!(rx.try_recv().is_err());
        }
        session.lc.write().unwrap().get_config().view_only.v = false;
        let saved = || session.lc.read().unwrap().get_custom_resolution(0);
        assert_eq!(saved(), Some((1600, 900)));
        session.try_change_init_resolution(0);
        let Ok(Data::Message(initial)) = rx.try_recv() else {
            panic!("expected the saved mode");
        };
        assert_eq!(initial.misc().change_resolution().width, 1600);
        assert!(state.lock().unwrap().pending_resolutions.is_empty());
        session.change_resolution(0, 1280, 720);
        let Ok(Data::Message(change)) = rx.try_recv() else {
            panic!("expected a mode request");
        };
        assert!(change.misc().has_change_resolution());
        session.switch_display(0);
        let Ok(Data::Message(msg)) = rx.try_recv() else {
            panic!("expected a display switch");
        };
        assert!(msg.misc().has_switch_display());
        let switch = msg.misc().switch_display();
        assert_eq!((switch.display, switch.width, switch.height), (0, 0, 0));

        let mut reply = SwitchDisplay {
            display: 1,
            width: 1280,
            height: 720,
            ..Default::default()
        };
        session.set_custom_resolution(round, &reply);
        reply.display = 0;
        reply.width = 1920;
        session.set_custom_resolution(round, &reply);
        assert_eq!(saved(), Some((1600, 900)));
        reply.width = 1280;
        assert!(state.lock().unwrap().pending_resolutions[0].matches(&reply));
        state.lock().unwrap().revoke_resolutions(round);
        session.set_custom_resolution(round, &reply);
        assert_eq!(saved(), Some((1600, 900)));
    }

    #[cfg(feature = "flutter")]
    #[test]
    fn resolution_replies_belong_to_the_display_and_connection_that_requested_them() {
        let session = Session::<crate::flutter::FlutterHandler>::default();
        *session.server_keyboard_enabled.write().unwrap() = true;
        let (tx, mut rx) = mpsc::unbounded_channel();
        session.sender.write().unwrap().replace(tx);
        let state = &session.connection_round_state;
        let (first, _) = state.lock().unwrap().begin(true).unwrap();
        assert!(state.lock().unwrap().set_connected(first));
        assert!(state.lock().unwrap().set_logged_in(first));
        session.lc.write().unwrap().version = get_version_number("1.5.5");
        let reply = |display| SwitchDisplay {
            display,
            width: 1280,
            height: 720,
            ..Default::default()
        };
        for display in [0, 1] {
            session.change_resolution(display, 1280, 720);
            let Ok(Data::Message(msg)) = rx.try_recv() else {
                panic!("expected a display-specific request");
            };
            assert_eq!(msg.misc().change_display_resolution().display, display);
        }
        let mut current = state.lock().unwrap();
        assert!(current.confirm_resolution(first, &reply(1)));
        assert!(!current.confirm_resolution(first, &reply(1)));
        assert!(current.confirm_resolution(first, &reply(0)));
        let (next, _) = current.begin(false).unwrap();
        assert!(current.set_connected(next) && current.set_logged_in(next));
        drop(current);

        session.change_resolution(0, 1600, 900);
        session.change_resolution(0, 1280, 720);
        let mut current = state.lock().unwrap();
        assert!(!current.confirm_resolution(first, &reply(0)));
        current.revoke_resolutions(first);
        assert!(current.confirm_resolution(next, &reply(0)));
        assert!(current.pending_resolutions.is_empty());
    }

    #[cfg(feature = "flutter")]
    #[test]
    fn only_running_transfers_resume_automatically_on_reconnect() {
        type TestSession = Session<crate::flutter::FlutterHandler>;
        let old = r#"{"remote":"dest","to":"source","file_num":2}"#;
        assert!(TestSession::restore_transfer(old, true).unwrap().1);
        assert!(!TestSession::restore_transfer(old, false).unwrap().1);
        let paused = r#"{"remote":"dest","to":"source","paused":true,"auto_start":true}"#;
        let (state, auto, pending) = TestSession::restore_transfer(paused, true).unwrap();
        assert!(pending.paused);
        assert!(!auto);
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        assert_eq!(state["auto_start"], false);
        assert!(TestSession::restore_transfer("invalid", true).is_none());
    }

    #[cfg(feature = "flutter")]
    #[test]
    fn switching_profiles_blocks_new_rules_but_keeps_stop_available() {
        let session = Session::<crate::flutter::FlutterHandler>::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        session.sender.write().unwrap().replace(tx);
        {
            let mut login = session.lc.write().unwrap();
            login.conn_type = ConnType::PORT_FORWARD;
            let config = login.get_config();
            config.loaded_scope = Some("inactive-test-profile".into());
            config
                .port_forwards
                .push((31001, "example.invalid".into(), 80));
        }
        assert!(session
            .update_port_forward(31002, Some(("example.invalid".into(), 80)))
            .is_err());
        assert!(rx.try_recv().is_err());
        assert_eq!(session.lc.read().unwrap().port_forwards.len(), 1);
        assert!(session.update_port_forward(31001, None).is_err());
        assert!(matches!(rx.try_recv(), Ok(Data::RemovePortForward(31001))));
        assert!(session.lc.read().unwrap().port_forwards.is_empty());
        session.close();
        assert!(matches!(rx.try_recv(), Ok(Data::Close)));
    }

    #[cfg(feature = "flutter")]
    #[test]
    fn delayed_input_stays_with_the_original_connection() {
        let session = Session::<crate::flutter::FlutterHandler>::default();
        let (first, mut old) = mpsc::unbounded_channel();
        session.sender.write().unwrap().replace(first.clone());
        let input = session.for_sender(first);
        let (next, mut current) = mpsc::unbounded_channel();
        session.sender.write().unwrap().replace(next);

        input.send(Data::Message(Message::new()));
        assert!(matches!(old.try_recv(), Ok(Data::Message(_))));
        drop(old);
        input.send(Data::Message(Message::new()));
        assert!(matches!(current.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    }

    #[cfg(all(feature = "flutter", not(target_os = "ios")))]
    #[test]
    fn clipboard_uses_only_the_logged_in_round_and_local_preferences_survive_retry() {
        let session = Session::<crate::flutter::FlutterHandler>::default();
        let (sender, mut old) = mpsc::unbounded_channel();
        session.sender.write().unwrap().replace(sender);
        let state = &session.connection_round_state;
        let (first, _) = state.lock().unwrap().begin(true).unwrap();
        assert!(state.lock().unwrap().set_connected(first));
        assert!(session.clipboard_sender().is_none());
        assert!(state.lock().unwrap().set_logged_in(first));
        let pending = session.clipboard_sender().unwrap();

        session.lc.write().unwrap().get_config().view_only.v = true;
        session.lc.write().unwrap().record_state = true;
        let (second, _) = state.lock().unwrap().begin(false).unwrap();
        let (sender, mut new) = mpsc::unbounded_channel();
        session.sender.write().unwrap().replace(sender);
        session.reset_peer_permissions(false);
        assert!(state.lock().unwrap().set_connected(second));
        assert!(!state.lock().unwrap().set_logged_in(first));
        assert!(session.clipboard_sender().is_none());
        assert!(state.lock().unwrap().set_logged_in(second));
        pending.send(Data::Close).unwrap();
        assert!(old.try_recv().is_ok());
        assert!(new.try_recv().is_err());
        assert!(!session.is_text_clipboard_required());
        assert!(*session.server_file_transfer_enabled.read().unwrap());
        assert!(session.lc.read().unwrap().record_permission);
        assert!(!session.lc.read().unwrap().record_state);
        session.lc.write().unwrap().get_config().view_only.v = false;
        assert!(session.is_text_clipboard_required());
        session.close();
        assert!(session.clipboard_sender().is_none());
    }

    #[test]
    fn close_precedes_launch_or_prevents_late_success() {
        let mut state = ConnectionRoundState::default();
        state.cancel.cancel();
        assert!(state.begin(true).is_none());

        let mut state = ConnectionRoundState::default();
        let (first, cancel) = state.begin(true).unwrap();
        state.cancel.cancel();
        assert!(cancel.is_cancelled());
        assert!(!state.set_connected(first));
        assert!(state.begin(false).is_none());
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn clipboard_tickets_follow_reconnect_disconnect_and_close() {
        let mut state = ConnectionRoundState::default();
        let (first, _) = state.begin(true).unwrap();
        assert!(state.set_connected(first));
        let stale = state.clipboard_writes.ticket();
        let (second, _) = state.begin(false).unwrap();
        assert_eq!(stale.strong_count(), 0);
        assert!(state.set_connected(second));
        let current = state.clipboard_writes.ticket();
        assert!(!state.set_disconnected(first));
        assert_eq!(current.strong_count(), 1);
        assert!(state.set_disconnected(second));
        assert_eq!(current.strong_count(), 0);
        let (third, _) = state.begin(false).unwrap();
        assert!(state.set_connected(third));
        let closing = state.clipboard_writes.ticket();
        state.cancel_round();
        assert_eq!(closing.strong_count(), 0);
    }

    #[test]
    fn reconnect_supersedes_only_an_established_or_finished_round() {
        let mut state = ConnectionRoundState::default();
        let (first, cancel) = state.begin(true).unwrap();
        assert!(state.begin(false).is_none());
        assert!(state.set_connected(first));
        assert!(state.set_logged_in(first));
        assert!(state.begin(true).is_none());
        let (second, current) = state.begin(false).unwrap();
        assert!(cancel.is_cancelled());
        assert!(!current.is_cancelled());
        assert!(!state.set_connected(first));
        assert!(state.set_connected(second));
        assert!(state.owns_transfers(first));
        assert!(!state.is_logged_in());
        assert!(state.set_logged_in(second));
        assert!(!state.owns_transfers(first));
        assert!(state.owns_transfers(second));
        assert!(!state.set_disconnected(first));
        assert!(state.is_current_connected(second));
        assert!(state.set_disconnected(second));
        assert!(state.begin(false).is_some());
    }
}

impl ChangeDisplayRecord {
    fn new(display: i32, width: i32, height: i32) -> Self {
        Self {
            time: Instant::now(),
            display,
            width,
            height,
        }
    }

    fn valid(&self) -> bool {
        self.time.elapsed().as_secs() < CHANGE_RESOLUTION_VALID_TIMEOUT_SECS
    }

    fn matches(&self, reply: &SwitchDisplay) -> bool {
        self.valid()
            && self.display == reply.display
            && self.width == reply.width
            && self.height == reply.height
    }
}

fn text_clipboard_required(
    login: &RwLock<LoginConfigHandler>,
    keyboard: &RwLock<bool>,
    clipboard: &RwLock<bool>,
) -> bool {
    if !*clipboard.read().unwrap() || !*keyboard.read().unwrap() {
        return false;
    }
    let lc = login.read().unwrap();
    lc.conn_type == ConnType::DEFAULT_CONN && !lc.disable_clipboard.v && !lc.view_only.v
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl SessionPermissionConfig {
    pub fn is_text_clipboard_required(&self) -> bool {
        text_clipboard_required(&self.lc, &self.server_keyboard_enabled, &self.server_clipboard_enabled)
    }

    #[cfg(feature = "unix-file-copy-paste")]
    pub fn is_file_clipboard_required(&self) -> bool {
        let lc = self.lc.read().unwrap();
        *self.server_keyboard_enabled.read().unwrap()
            && *self.server_file_transfer_enabled.read().unwrap()
            && lc.enable_file_copy_paste.v
            && !lc.view_only.v
    }
}

impl<T: InvokeUiSession> Session<T> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn get_permission_config(&self) -> SessionPermissionConfig {
        SessionPermissionConfig {
            lc: self.lc.clone(),
            server_keyboard_enabled: self.server_keyboard_enabled.clone(),
            server_file_transfer_enabled: self.server_file_transfer_enabled.clone(),
            server_clipboard_enabled: self.server_clipboard_enabled.clone(),
        }
    }

    pub fn is_file_transfer(&self) -> bool {
        self.lc
            .read()
            .unwrap()
            .conn_type
            .eq(&ConnType::FILE_TRANSFER)
    }

    pub fn is_default(&self) -> bool {
        self.lc
            .read()
            .unwrap()
            .conn_type
            .eq(&ConnType::DEFAULT_CONN)
    }

    pub fn is_view_camera(&self) -> bool {
        self.lc.read().unwrap().conn_type.eq(&ConnType::VIEW_CAMERA)
    }

    pub fn is_terminal(&self) -> bool {
        self.lc.read().unwrap().conn_type.eq(&ConnType::TERMINAL)
    }

    pub fn is_port_forward(&self) -> bool {
        let conn_type = self.lc.read().unwrap().conn_type;
        conn_type == ConnType::PORT_FORWARD || conn_type == ConnType::RDP
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn is_rdp(&self) -> bool {
        self.lc.read().unwrap().conn_type.eq(&ConnType::RDP)
    }

    #[cfg(feature = "flutter")]
    pub fn is_multi_ui_session(&self) -> bool {
        self.ui_handler.is_multi_ui_session()
    }

    pub fn get_view_style(&self) -> String {
        self.lc.read().unwrap().view_style.clone()
    }

    pub fn get_scroll_style(&self) -> String {
        self.lc.read().unwrap().scroll_style.clone()
    }

    pub fn get_edge_scroll_edge_thickness(&self) -> i32 {
        self.lc.read().unwrap().edge_scroll_edge_thickness
    }

    pub fn get_image_quality(&self) -> String {
        self.lc.read().unwrap().image_quality.clone()
    }

    pub fn get_custom_image_quality(&self) -> Vec<i32> {
        self.lc.read().unwrap().custom_image_quality.clone()
    }

    pub fn get_peer_version(&self) -> i64 {
        self.lc.read().unwrap().version.clone()
    }

    pub fn get_trackpad_speed(&self) -> i32 {
        self.lc.read().unwrap().trackpad_speed
    }

    pub fn fallback_keyboard_mode(&self) -> String {
        let peer_version = self.get_peer_version();
        let platform = self.peer_platform();

        let supported_modes = get_supported_keyboard_modes(peer_version, &platform);
        if let Some(mode) = supported_modes.first() {
            return mode.to_string();
        } else {
            if self.get_peer_version() >= get_version_number("1.2.0") {
                return KeyboardMode::Map.to_string();
            } else {
                return KeyboardMode::Legacy.to_string();
            }
        }
    }

    // Caution: This function must be called after peer info is received.
    pub fn get_keyboard_mode(&self) -> String {
        let mode = self.lc.read().unwrap().keyboard_mode.clone();
        let keyboard_mode = KeyboardMode::from_str(&mode);

        // Note: peer_version is 0 before peer info is received.
        let peer_version = self.get_peer_version();
        let platform = self.peer_platform();

        // Saved keyboard mode still exists in this version.
        if let Ok(mode) = keyboard_mode {
            if is_keyboard_mode_supported(&mode, peer_version, &platform) {
                return mode.to_string();
            }
        }
        self.fallback_keyboard_mode()
    }

    pub fn is_keyboard_mode_supported(&self, mode: String) -> bool {
        if let Ok(mode) = KeyboardMode::from_str(&mode[..]) {
            crate::common::is_keyboard_mode_supported(
                &mode,
                self.get_peer_version(),
                &self.peer_platform(),
            )
        } else {
            false
        }
    }

    pub fn save_keyboard_mode(&self, value: String) {
        self.lc.write().unwrap().save_keyboard_mode(value);
    }

    pub fn get_reverse_mouse_wheel(&self) -> String {
        self.lc.read().unwrap().reverse_mouse_wheel.clone()
    }

    pub fn get_displays_as_individual_windows(&self) -> String {
        self.lc
            .read()
            .unwrap()
            .displays_as_individual_windows
            .clone()
    }

    pub fn get_use_all_my_displays_for_the_remote_session(&self) -> String {
        self.lc
            .read()
            .unwrap()
            .use_all_my_displays_for_the_remote_session
            .clone()
    }

    pub fn save_reverse_mouse_wheel(&self, value: String) {
        self.lc.write().unwrap().save_reverse_mouse_wheel(value);
    }

    pub fn save_displays_as_individual_windows(&self, value: String) {
        self.lc
            .write()
            .unwrap()
            .save_displays_as_individual_windows(value);
    }

    pub fn save_use_all_my_displays_for_the_remote_session(&self, value: String) {
        self.lc
            .write()
            .unwrap()
            .save_use_all_my_displays_for_the_remote_session(value);
    }

    pub fn save_view_style(&self, value: String) {
        self.lc.write().unwrap().save_view_style(value);
    }

    pub fn save_scroll_style(&self, value: String) {
        self.lc.write().unwrap().save_scroll_style(value);
    }

    pub fn save_edge_scroll_edge_thickness(&self, value: i32) {
        self.lc
            .write()
            .unwrap()
            .save_edge_scroll_edge_thickness(value);
    }

    pub fn save_flutter_option(&self, k: String, v: String) {
        self.lc.write().unwrap().save_ui_flutter(k, v);
    }

    pub fn get_flutter_option(&self, k: String) -> String {
        self.lc.read().unwrap().get_ui_flutter(&k)
    }

    pub fn toggle_option(&self, name: String) {
        let msg = {
            let mut login = self.lc.write().unwrap();
            let msg = login.toggle_option(name.clone());
            if name == "view-only" {
                let mut state = self.connection_round_state.lock().unwrap();
                state.pending_resolutions.clear();
                state.cancel_virtual_display_adds = true;
            }
            msg
        };
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if matches!(name.as_str(), "disable-clipboard" | "view-only") {
            self.connection_round_state.lock().unwrap().clipboard_writes.revoke();
        }
        #[cfg(all(target_os = "windows", not(feature = "flutter")))]
        if name == keys::OPTION_ENABLE_FILE_COPY_PASTE {
            self.send(Data::ToggleClipboardFile);
        }
        if let Some(msg) = msg {
            self.send(Data::Message(msg));
        }
    }

    pub fn toggle_privacy_mode(&self, impl_key: String, on: bool) {
        let mut misc = Misc::new();
        misc.set_toggle_privacy_mode(TogglePrivacyMode {
            impl_key,
            on,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        self.send(Data::Message(msg_out));
    }

    pub fn get_toggle_option(&self, name: String) -> bool {
        self.lc.read().unwrap().get_toggle_option(&name)
    }

    #[cfg(not(feature = "flutter"))]
    pub fn is_privacy_mode_supported(&self) -> bool {
        self.lc.read().unwrap().is_privacy_mode_supported()
    }

    pub fn is_text_clipboard_required(&self) -> bool {
        text_clipboard_required(&self.lc, &self.server_keyboard_enabled, &self.server_clipboard_enabled)
    }

    #[cfg(any(target_os = "windows", feature = "unix-file-copy-paste"))]
    pub fn is_file_clipboard_required(&self) -> bool {
        let lc = self.lc.read().unwrap();
        *self.server_keyboard_enabled.read().unwrap()
            && *self.server_file_transfer_enabled.read().unwrap()
            && lc.enable_file_copy_paste.v
            && !lc.view_only.v
    }

    pub fn refresh_video(&self, display: i32) {
        self.send(Data::Message(self.refresh_video_message(display as _)));
    }

    pub(crate) fn refresh_video_message(&self, display: usize) -> Message {
        if cfg!(feature = "flutter")
            && crate::common::is_support_multi_ui_session_num(self.lc.read().unwrap().version)
        {
            LoginConfigHandler::refresh_display(display)
        } else {
            LoginConfigHandler::refresh()
        }
    }

    pub fn toggle_virtual_display(&self, index: i32, on: bool) {
        let mut misc = Misc::new();
        misc.set_toggle_virtual_display(ToggleVirtualDisplay {
            display: index,
            on,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        self.send(Data::Message(msg_out));
    }

    pub fn record_screen(&self, start: bool) {
        self.send(Data::RecordScreen(start));
    }

    pub fn is_screenshot_supported(&self) -> bool {
        crate::common::is_support_screenshot_num(self.lc.read().unwrap().version)
    }

    pub fn take_screenshot(&self, display: i32, sid: String) {
        self.send(Data::TakeScreenshot((display, sid)));
    }

    pub fn is_recording(&self) -> bool {
        self.lc.read().unwrap().record_state
    }

    pub fn save_custom_image_quality(&self, custom_image_quality: i32) {
        let msg = self
            .lc
            .write()
            .unwrap()
            .save_custom_image_quality(custom_image_quality);
        self.send(Data::Message(msg));
    }

    pub fn save_image_quality(&self, value: String) {
        let msg = self.lc.write().unwrap().save_image_quality(value);
        if let Some(msg) = msg {
            self.send(Data::Message(msg));
        }
    }

    pub fn save_trackpad_speed(&self, trackpad_speed: i32) {
        self.lc.write().unwrap().save_trackpad_speed(trackpad_speed);
    }

    pub fn set_custom_fps(&self, custom_fps: i32) {
        let msg = self.lc.write().unwrap().set_custom_fps(custom_fps, true);
        self.send(Data::Message(msg));
    }

    pub fn get_remember(&self) -> bool {
        self.lc.read().unwrap().remember
    }

    #[cfg(not(feature = "flutter"))]
    pub fn set_write_override(
        &mut self,
        job_id: i32,
        file_num: i32,
        is_override: bool,
        remember: bool,
        is_upload: bool,
    ) -> bool {
        self.send(Data::SetConfirmOverrideFile((
            job_id,
            file_num,
            is_override,
            remember,
            is_upload,
        )));
        true
    }

    pub fn alternative_codecs(&self) -> (bool, bool, bool, bool) {
        let luid = self.lc.read().unwrap().adapter_luid;
        let mark_unsupported = self.lc.read().unwrap().mark_unsupported.clone();
        let decoder = scrap::codec::Decoder::supported_decodings(
            None,
            use_texture_render(),
            luid,
            &mark_unsupported,
        );
        let mut vp8 = decoder.ability_vp8 > 0;
        let mut av1 = decoder.ability_av1 > 0;
        let mut h264 = decoder.ability_h264 > 0;
        let mut h265 = decoder.ability_h265 > 0;
        let enc = &self.lc.read().unwrap().supported_encoding;
        vp8 = vp8 && enc.vp8;
        av1 = av1 && enc.av1;
        h264 = h264 && enc.h264;
        h265 = h265 && enc.h265;
        (vp8, av1, h264, h265)
    }

    pub fn update_supported_decodings(&self) {
        let msg = self.lc.write().unwrap().update_supported_decodings();
        self.send(Data::Message(msg));
    }

    pub fn use_texture_render_changed(&self) {
        #[cfg(all(feature = "vram", feature = "flutter"))]
        {
            let adapter = crate::flutter::get_adapter_luid();
            self.lc.write().unwrap().adapter_luid = adapter;
        }
        self.send(Data::ResetDecoder(None));
        self.update_supported_decodings();
    }

    pub fn restart_remote_device(&self) {
        let mut lc = self.lc.write().unwrap();
        lc.mark_restarting_remote_device();
        let msg = lc.restart_remote_device();
        self.send(Data::Message(msg));
    }

    pub fn get_audit_server(&self, typ: String) -> String {
        if LocalConfig::get_option("access_token").is_empty() {
            return "".to_owned();
        }
        crate::get_audit_server(
            Config::get_option("api-server"),
            Config::get_option("custom-rendezvous-server"),
            typ,
        )
    }

    pub fn send_note(&self, note: String) {
        let url = self.get_audit_server("conn".to_string());
        let id = self.get_id();
        let session_id = self.lc.read().unwrap().session_id;
        *self.last_audit_note.lock().unwrap() = note.clone();
        std::thread::spawn(move || {
            send_note(url, id, session_id, note);
        });
    }

    #[cfg(not(feature = "flutter"))]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn is_xfce(&self) -> bool {
        crate::platform::is_xfce()
    }

    #[cfg(not(feature = "flutter"))]
    pub fn remove_port_forward(&self, port: i32) {
        if let Err(error) = self.update_port_forward(port, None) {
            self.on_error(&error.to_string());
        }
    }

    #[cfg(not(feature = "flutter"))]
    pub fn add_port_forward(&self, port: i32, remote_host: String, remote_port: i32) {
        if let Err(error) = self.update_port_forward(port, Some((remote_host, remote_port))) {
            self.on_error(&error.to_string());
        }
    }

    pub(crate) fn update_port_forward(
        &self,
        port: i32,
        target: Option<(String, i32)>,
    ) -> hbb_common::ResultType<()> {
        use hbb_common::anyhow::{anyhow, ensure};

        // Serialize edits with the initial list and with other edits to this tab.
        let mut login = self.lc.write().unwrap();
        ensure!(login.conn_type == ConnType::PORT_FORWARD, "Not a TCP tunnel");
        if target.is_none() {
            // Always retire this tab's mapping, even after logout or a disk error.
            self.send(Data::RemovePortForward(port));
            login.get_config().port_forwards.retain(|rule| rule.0 != port);
        }
        ensure!(
            login.uses_current_profile(),
            "Account changed. Close this tab and reconnect."
        );
        let mut config = login.load_config();
        let add = if let Some((host, remote)) = target {
            ensure!(
                (1..=65535).contains(&port) && (1..=65535).contains(&remote),
                "Invalid port"
            );
            ensure!(
                !config.port_forwards.iter().any(|rule| rule.0 == port),
                "Already exists"
            );
            let sender = self
                .sender
                .read()
                .unwrap()
                .clone()
                .filter(|sender| !sender.is_closed())
                .ok_or_else(|| anyhow!("Disconnected"))?;
            let rule = (port, host, remote);
            config.port_forwards.push(rule.clone());
            Some((sender, rule))
        } else {
            config.port_forwards.retain(|rule| rule.0 != port);
            None
        };
        // PeerConfig::store can skip a write. Never start an unlisted mapping
        // or use the in-memory fallback as confirmation of a successful save.
        let id = login.get_id();
        config.store(id);
        let saved = PeerConfig::load(id);
        ensure!(
            login.uses_current_profile()
                && saved.loaded_scope == login.loaded_scope
                && saved.port_forwards == config.port_forwards
                && config.loaded_path(id).is_file(),
            "Failed to save tunnel settings"
        );
        if let Some((sender, rule)) = add {
            sender
                .send(Data::AddPortForward(rule.clone()))
                .map_err(|_| anyhow!("Disconnected"))?;
            login.get_config().port_forwards.push(rule);
        }
        Ok(())
    }

    pub fn get_option(&self, k: String) -> String {
        if k.eq("remote_dir") {
            return self.lc.read().unwrap().get_remote_dir();
        }
        self.lc.read().unwrap().get_option(&k)
    }

    pub fn set_option(&self, k: String, mut v: String) {
        let mut lc = self.lc.write().unwrap();
        if k.eq("remote_dir") {
            v = lc.get_all_remote_dir(v);
        }
        lc.set_option(k, v);
    }

    #[inline]
    pub fn load_config(&self) -> PeerConfig {
        self.lc.read().unwrap().load_config()
    }

    #[inline]
    pub(super) fn save_config(&self, config: PeerConfig) {
        self.lc.write().unwrap().save_config(config);
    }

    pub fn is_restarting_remote_device(&self) -> bool {
        self.lc.read().unwrap().is_restarting_remote_device()
    }

    #[inline]
    pub fn peer_platform(&self) -> String {
        self.lc.read().unwrap().info.platform.clone()
    }

    pub fn get_platform(&self, is_remote: bool) -> String {
        if is_remote {
            self.peer_platform()
        } else {
            whoami::platform().to_string()
        }
    }

    pub fn get_path_sep(&self, is_remote: bool) -> &'static str {
        let p = self.get_platform(is_remote);
        if &p == crate::PLATFORM_WINDOWS {
            return "\\";
        } else {
            return "/";
        }
    }

    // Delayed work belongs to the connection that scheduled it, even after a reconnect.
    fn for_sender(&self, sender: mpsc::UnboundedSender<Data>) -> Self {
        Self {
            sender: Arc::new(RwLock::new(Some(sender))),
            ..self.clone()
        }
    }

    pub fn input_os_password(&self, pass: String, activate: bool) {
        let Some(sender) = self.sender.read().unwrap().clone() else {
            return;
        };
        input_os_password(pass, activate, self.for_sender(sender));
    }

    #[cfg(not(feature = "flutter"))]
    pub fn get_chatbox(&self) -> String {
        #[cfg(feature = "inline")]
        return crate::ui::inline::get_chatbox();
        #[cfg(not(feature = "inline"))]
        return "".to_owned();
    }

    pub fn swap_modifier_key(&self, msg: &mut KeyEvent) {
        let allow_swap_key = self.get_toggle_option("allow_swap_key".to_string());
        if allow_swap_key {
            if let Some(key_event::Union::ControlKey(ck)) = msg.union {
                let ck = ck.enum_value_or_default();
                let ck = match ck {
                    ControlKey::Control => ControlKey::Meta,
                    ControlKey::Meta => ControlKey::Control,
                    ControlKey::RControl => ControlKey::Meta,
                    ControlKey::RWin => ControlKey::Control,
                    _ => ck,
                };
                msg.set_control_key(ck);
            }
            msg.modifiers = msg
                .modifiers
                .iter()
                .map(|ck| {
                    let ck = ck.enum_value_or_default();
                    let ck = match ck {
                        ControlKey::Control => ControlKey::Meta,
                        ControlKey::Meta => ControlKey::Control,
                        ControlKey::RControl => ControlKey::Meta,
                        ControlKey::RWin => ControlKey::Control,
                        _ => ck,
                    };
                    hbb_common::protobuf::EnumOrUnknown::new(ck)
                })
                .collect();

            let code = msg.chr();
            if code != 0 {
                let mut peer = self.peer_platform().to_lowercase();
                peer.retain(|c| !c.is_whitespace());

                let key = match peer.as_str() {
                    "windows" => {
                        let key = rdev::win_key_from_scancode(code);
                        let key = match key {
                            rdev::Key::ControlLeft => rdev::Key::MetaLeft,
                            rdev::Key::MetaLeft => rdev::Key::ControlLeft,
                            rdev::Key::ControlRight => rdev::Key::MetaLeft,
                            rdev::Key::MetaRight => rdev::Key::ControlLeft,
                            _ => key,
                        };
                        rdev::win_scancode_from_key(key).unwrap_or_default()
                    }
                    "macos" => {
                        let key = rdev::macos_key_from_code(code as _);
                        let key = match key {
                            rdev::Key::ControlLeft => rdev::Key::MetaLeft,
                            rdev::Key::MetaLeft => rdev::Key::ControlLeft,
                            rdev::Key::ControlRight => rdev::Key::MetaLeft,
                            rdev::Key::MetaRight => rdev::Key::ControlLeft,
                            _ => key,
                        };
                        rdev::macos_keycode_from_key(key).unwrap_or_default() as _
                    }
                    _ => {
                        let key = rdev::linux_key_from_code(code);
                        let key = match key {
                            rdev::Key::ControlLeft => rdev::Key::MetaLeft,
                            rdev::Key::MetaLeft => rdev::Key::ControlLeft,
                            rdev::Key::ControlRight => rdev::Key::MetaLeft,
                            rdev::Key::MetaRight => rdev::Key::ControlLeft,
                            _ => key,
                        };
                        rdev::linux_keycode_from_key(key).unwrap_or_default()
                    }
                };
                msg.set_chr(key);
            }
        }
    }

    pub fn send_key_event(&self, evt: &KeyEvent) {
        // mode: legacy(0), map(1), translate(2), auto(3)

        let mut msg = evt.clone();
        self.swap_modifier_key(&mut msg);
        let mut msg_out = Message::new();
        msg_out.set_key_event(msg);
        self.send(Data::Message(msg_out));
    }

    pub fn send_chat(&self, text: String) {
        let mut misc = Misc::new();
        misc.set_chat_message(ChatMessage {
            text,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        self.send(Data::Message(msg_out));
    }

    // Terminal methods
    pub fn open_terminal(&self, terminal_id: i32, rows: u32, cols: u32) {
        let mut action = TerminalAction::new();
        action.set_open(OpenTerminal {
            terminal_id,
            rows,
            cols,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_terminal_action(action);
        self.send(Data::Message(msg_out));
    }

    pub fn send_terminal_input(&self, terminal_id: i32, data: String) {
        let mut action = TerminalAction::new();
        action.set_data(TerminalData {
            terminal_id,
            data: bytes::Bytes::from(data.into_bytes()),
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_terminal_action(action);
        self.send(Data::Message(msg_out));
    }

    pub fn resize_terminal(&self, terminal_id: i32, rows: u32, cols: u32) {
        let mut action = TerminalAction::new();
        action.set_resize(ResizeTerminal {
            terminal_id,
            rows,
            cols,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_terminal_action(action);
        self.send(Data::Message(msg_out));
    }

    pub fn close_terminal(&self, terminal_id: i32) {
        let mut action = TerminalAction::new();
        action.set_close(CloseTerminal {
            terminal_id,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_terminal_action(action);
        self.send(Data::Message(msg_out));
    }

    pub fn capture_displays(&self, add: Vec<i32>, sub: Vec<i32>, set: Vec<i32>) {
        let mut misc = Misc::new();
        misc.set_capture_displays(CaptureDisplays {
            add,
            sub,
            set,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        self.send(Data::Message(msg_out));
    }

    pub fn switch_display(&self, display: i32) {
        let keyboard = *self.server_keyboard_enabled.read().unwrap();
        let login = self.lc.read().unwrap();
        let state = self.connection_round_state.lock().unwrap();
        // Until the peer confirms a new mode, a switch must not reapply the old one.
        let pending = state
            .pending_resolutions
            .iter()
            .any(|r| r.display == display && r.valid());
        let (width, height) = if keyboard && !login.view_only.v && !pending {
            Self::saved_resolution(&login, display).unwrap_or_default()
        } else {
            (0, 0)
        };
        let mut misc = Misc::new();
        misc.set_switch_display(SwitchDisplay {
            display,
            width,
            height,
            ..Default::default()
        });
        let mut msg_out = Message::new();
        msg_out.set_misc(misc);
        self.send(Data::Message(msg_out));
        drop(state);
        drop(login);

        if !use_texture_render() {
            self.capture_displays(vec![], vec![], vec![display]);
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn enter(&self, keyboard_mode: String) {
        let session_id = self.lc.read().unwrap().session_id as u128;
        keyboard::client::change_grab_status(GrabState::Run, &keyboard_mode, session_id);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn leave(&self, keyboard_mode: String) {
        let session_id = self.lc.read().unwrap().session_id as u128;
        keyboard::client::change_grab_status(GrabState::Wait, &keyboard_mode, session_id);
    }

    // flutter only TODO new input
    pub fn input_key(
        &self,
        name: &str,
        down: bool,
        press: bool,
        alt: bool,
        ctrl: bool,
        shift: bool,
        command: bool,
    ) {
        let chars: Vec<char> = name.chars().collect();
        if chars.len() == 1 {
            let key = Key::_Raw(chars[0] as _);
            self._input_key(key, down, press, alt, ctrl, shift, command);
        } else {
            if let Some(key) = KEY_MAP.get(name) {
                self._input_key(key.clone(), down, press, alt, ctrl, shift, command);
            }
        }
    }

    pub fn input_string(&self, value: &str) {
        let mut key_event = KeyEvent::new();
        key_event.set_seq(value.to_owned());
        let mut msg_out = Message::new();
        msg_out.set_key_event(key_event);
        self.send(Data::Message(msg_out));
    }

    #[cfg(any(target_os = "ios"))]
    pub fn handle_flutter_raw_key_event(
        &self,
        _session_id: SessionID,
        _keyboard_mode: &str,
        _name: &str,
        _platform_code: i32,
        _position_code: i32,
        _lock_modes: i32,
        _down_or_up: bool,
    ) {
    }

    #[cfg(not(any(target_os = "ios")))]
    pub fn handle_flutter_raw_key_event(
        &self,
        session_id: SessionID,
        keyboard_mode: &str,
        name: &str,
        platform_code: i32,
        position_code: i32,
        lock_modes: i32,
        down_or_up: bool,
    ) {
        if name == "flutter_key" {
            self._handle_key_flutter_simulation(keyboard_mode, platform_code, down_or_up);
        } else {
            self._handle_raw_key_non_flutter_simulation(
                session_id,
                keyboard_mode,
                platform_code,
                position_code,
                lock_modes,
                down_or_up,
            );
        }
    }

    #[cfg(not(any(target_os = "ios")))]
    fn _handle_raw_key_non_flutter_simulation(
        &self,
        session_id: SessionID,
        keyboard_mode: &str,
        platform_code: i32,
        position_code: i32,
        lock_modes: i32,
        down_or_up: bool,
    ) {
        if position_code < 0 || platform_code < 0 {
            return;
        }
        let platform_code: u32 = platform_code as _;
        let position_code: KeyCode = position_code as _;

        #[cfg(not(target_os = "windows"))]
        let key = rdev::key_from_code(position_code) as rdev::Key;
        // Windows requires special handling
        #[cfg(target_os = "windows")]
        let key = rdev::get_win_key(platform_code, position_code);

        let event_type = if down_or_up {
            KeyPress(key)
        } else {
            KeyRelease(key)
        };
        let event = Event {
            time: SystemTime::now(),
            unicode: None,
            platform_code,
            position_code: position_code as _,
            event_type,
            usb_hid: 0,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            extra_data: 0,
        };
        keyboard::client::process_event_with_session(
            keyboard_mode,
            &event,
            Some(lock_modes),
            self,
            session_id,
        );
    }

    pub fn handle_flutter_key_event(
        &self,
        session_id: SessionID,
        keyboard_mode: &str,
        character: &str,
        usb_hid: i32,
        lock_modes: i32,
        down_or_up: bool,
    ) {
        if character == "flutter_key" {
            self._handle_key_flutter_simulation(keyboard_mode, usb_hid, down_or_up);
        } else {
            self._handle_key_non_flutter_simulation(
                session_id,
                keyboard_mode,
                character,
                usb_hid,
                lock_modes,
                down_or_up,
            );
        }
    }

    fn _handle_key_flutter_simulation(
        &self,
        _keyboard_mode: &str,
        platform_code: i32,
        down_or_up: bool,
    ) {
        // https://github.com/flutter/flutter/blob/master/packages/flutter/lib/src/services/keyboard_key.g.dart#L4356
        let ctrl_key = match platform_code {
            0x007f => Some(ControlKey::VolumeMute),
            0x0080 => Some(ControlKey::VolumeUp),
            0x0081 => Some(ControlKey::VolumeDown),
            0x0066 => Some(ControlKey::Power),
            _ => None,
        };
        let Some(ctrl_key) = ctrl_key else { return };
        let mut key_event = KeyEvent {
            mode: KeyboardMode::Translate.into(),
            down: down_or_up,
            ..Default::default()
        };
        key_event.set_control_key(ctrl_key);
        self.send_key_event(&key_event);
    }

    fn _handle_key_non_flutter_simulation(
        &self,
        session_id: SessionID,
        keyboard_mode: &str,
        character: &str,
        usb_hid: i32,
        lock_modes: i32,
        down_or_up: bool,
    ) {
        let key = rdev::usb_hid_key_from_code(usb_hid as _);

        #[cfg(any(target_os = "android", target_os = "ios"))]
        let position_code: KeyCode = 0;
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let platform_code: KeyCode = 0;

        #[cfg(target_os = "windows")]
        let platform_code: u32 = rdev::win_code_from_key(key).unwrap_or(0);
        #[cfg(target_os = "windows")]
        let position_code: KeyCode = rdev::win_scancode_from_key(key).unwrap_or(0) as _;

        #[cfg(not(any(target_os = "windows", target_os = "android", target_os = "ios")))]
        let position_code: KeyCode = rdev::code_from_key(key).unwrap_or(0) as _;
        #[cfg(not(any(
            target_os = "windows",
            target_os = "android",
            target_os = "ios",
            target_os = "linux"
        )))]
        let platform_code: u32 = position_code as _;
        // For translate mode.
        // We need to set the platform code (keysym) if is AltGr.
        // https://github.com/rustdesk/rustdesk/blob/07cf1b4db5ef2f925efd3b16b87c33ce03c94809/src/keyboard.rs#L1029
        // https://github.com/flutter/flutter/issues/153811
        #[cfg(target_os = "linux")]
        let platform_code: u32 = position_code as _;

        let event_type = if down_or_up {
            KeyPress(key)
        } else {
            KeyRelease(key)
        };
        let event = Event {
            time: SystemTime::now(),
            unicode: if character.is_empty() {
                None
            } else {
                Some(rdev::UnicodeInfo {
                    name: Some(character.to_string()),
                    unicode: character.encode_utf16().collect(),
                    // is_dead: is not correct here, because flutter cannot detect deadcode for now.
                    is_dead: false,
                })
            },
            platform_code,
            position_code: position_code as _,
            event_type,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            usb_hid: usb_hid as _,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            usb_hid: 0,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            extra_data: 0,
        };
        keyboard::client::process_event_with_session(
            keyboard_mode,
            &event,
            Some(lock_modes),
            self,
            session_id,
        );
    }

    // flutter only TODO new input
    fn _input_key(
        &self,
        key: Key,
        down: bool,
        press: bool,
        alt: bool,
        ctrl: bool,
        shift: bool,
        command: bool,
    ) {
        let v = if press {
            3
        } else if down {
            1
        } else {
            0
        };
        let mut key_event = KeyEvent::new();
        match key {
            Key::Chr(chr) => {
                key_event.set_chr(chr);
            }
            Key::ControlKey(key) => {
                key_event.set_control_key(key.clone());
            }
            Key::_Raw(raw) => {
                key_event.set_chr(raw);
            }
        }

        if v == 1 {
            key_event.down = true;
        } else if v == 3 {
            key_event.press = true;
        }
        keyboard::client::legacy_modifiers(&mut key_event, alt, ctrl, shift, command);
        key_event.mode = KeyboardMode::Legacy.into();

        self.send_key_event(&key_event);
    }

    pub fn send_touch_scale(&self, scale: i32, alt: bool, ctrl: bool, shift: bool, command: bool) {
        let scale_evt = TouchScaleUpdate {
            scale,
            ..Default::default()
        };
        let mut touch_evt = TouchEvent::new();
        touch_evt.set_scale_update(scale_evt);
        let mut evt = PointerDeviceEvent::new();
        evt.set_touch_event(touch_evt);
        send_pointer_device_event(evt, alt, ctrl, shift, command, self);
    }

    pub fn send_touch_pan_event(
        &self,
        event: &str,
        x: i32,
        y: i32,
        alt: bool,
        ctrl: bool,
        shift: bool,
        command: bool,
    ) {
        let mut touch_evt = TouchEvent::new();
        match event {
            "pan_start" => {
                touch_evt.set_pan_start(TouchPanStart {
                    x,
                    y,
                    ..Default::default()
                });
            }
            "pan_update" => {
                let (x, y) = self.get_scroll_xy((x, y));
                touch_evt.set_pan_update(TouchPanUpdate {
                    x,
                    y,
                    ..Default::default()
                });
            }
            "pan_end" => {
                touch_evt.set_pan_end(TouchPanEnd {
                    x,
                    y,
                    ..Default::default()
                });
            }
            _ => {
                log::warn!("unknown touch pan event: {}", event);
                return;
            }
        };
        let mut evt = PointerDeviceEvent::new();
        evt.set_touch_event(touch_evt);
        send_pointer_device_event(evt, alt, ctrl, shift, command, self);
    }

    #[inline]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn is_scroll_reverse_mode(&self) -> bool {
        self.lc.read().unwrap().reverse_mouse_wheel.eq("Y")
    }

    #[inline]
    fn get_scroll_xy(&self, xy: (i32, i32)) -> (i32, i32) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if self.is_scroll_reverse_mode() {
            return (-xy.0, -xy.1);
        }
        xy
    }

    pub fn send_mouse(
        &self,
        mut mask: i32,
        x: i32,
        y: i32,
        alt: bool,
        ctrl: bool,
        shift: bool,
        command: bool,
    ) {
        #[allow(unused_mut)]
        let mut command = command;
        #[cfg(windows)]
        {
            if !command && crate::platform::windows::get_win_key_state() {
                command = true;
            }
        }

        // Compute event type once using MOUSE_TYPE_MASK for reuse
        let event_type = mask & MOUSE_TYPE_MASK;
        let (x, y) = if event_type == MOUSE_TYPE_WHEEL || event_type == MOUSE_TYPE_TRACKPAD {
            self.get_scroll_xy((x, y))
        } else {
            (x, y)
        };
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let (x, y) = if event_type == MOUSE_TYPE_WHEEL || event_type == MOUSE_TYPE_TRACKPAD {
            mobile_wheel::mobile_wheel_delta((x, y), &self.lc.read().unwrap().reverse_mouse_wheel)
        } else {
            (x, y)
        };

        // #[cfg(not(any(target_os = "android", target_os = "ios")))]
        let (alt, ctrl, shift, command) =
            keyboard::client::get_modifiers_state(alt, ctrl, shift, command);
        let is_left = (mask & (MOUSE_BUTTON_LEFT << 3)) > 0;
        let is_right = (mask & (MOUSE_BUTTON_RIGHT << 3)) > 0;
        if is_left ^ is_right {
            let swap_lr = self.get_toggle_option("swap-left-right-mouse".to_string());
            if swap_lr {
                if is_left {
                    mask = (mask & (!(MOUSE_BUTTON_LEFT << 3))) | (MOUSE_BUTTON_RIGHT << 3);
                } else {
                    mask = (mask & (!(MOUSE_BUTTON_RIGHT << 3))) | (MOUSE_BUTTON_LEFT << 3);
                }
            }
        }

        send_mouse(mask, x, y, alt, ctrl, shift, command, self);
        // on macos, ctrl + left button down = right button down, up won't emit, so we need to
        // emit up myself if peer is not macos
        // to-do: how about ctrl + left from win to macos
        if cfg!(target_os = "macos") {
            let buttons = mask >> 3;
            if buttons == MOUSE_BUTTON_LEFT
                && event_type == MOUSE_TYPE_DOWN
                && ctrl
                && self.peer_platform() != "Mac OS"
            {
                self.send_mouse(
                    (MOUSE_BUTTON_LEFT << 3 | MOUSE_TYPE_UP) as _,
                    x,
                    y,
                    alt,
                    ctrl,
                    shift,
                    command,
                );
            }
        }
    }

    #[cfg(feature = "flutter")]
    pub(crate) fn start(&self) {
        self.launch(true, false);
    }

    pub fn reconnect(&self, force_relay: bool) {
        self.launch(false, force_relay);
    }

    #[cfg(all(feature = "flutter", not(target_os = "ios")))]
    pub(crate) fn clipboard_sender(&self) -> Option<mpsc::UnboundedSender<Data>> {
        // A process-wide notification must never follow the view across
        // retries, even if preparing its payload outlives the old connection.
        let state = self.connection_round_state.lock().unwrap();
        if !state.is_logged_in() {
            return None;
        }
        self.sender.read().unwrap().clone()
    }

    fn reset_peer_permissions(&self, force_relay: bool) {
        // Older peers only send the permissions that differ from these defaults.
        *self.server_keyboard_enabled.write().unwrap() = true;
        *self.server_file_transfer_enabled.write().unwrap() = true;
        *self.server_clipboard_enabled.write().unwrap() = true;
        let mut lc = self.lc.write().unwrap();
        lc.peer_relay |= force_relay;
        lc.peer_info = None;
        lc.record_permission = true;
        lc.record_state = false;
    }

    fn launch(&self, initial: bool, force_relay: bool) {
        let mut state = self.connection_round_state.lock().unwrap();
        let Some((round, cancel)) = state.begin(initial) else {
            return;
        };
        let (sender, receiver) = mpsc::unbounded_channel();
        if let Some(previous) = self.sender.write().unwrap().replace(sender.clone()) {
            previous.send(Data::Close).ok();
        }
        drop(state);

        let handler = self.for_sender(sender.clone());
        if !initial {
            self.reset_peer_permissions(force_relay);
            self.reconnect_count.fetch_add(1, Ordering::SeqCst);
        }
        std::thread::spawn(move || {
            let state = handler.connection_round_state.clone();
            io_loop(handler, round, cancel, sender, receiver);
            state.lock().unwrap().set_disconnected(round);
        });
    }

    #[cfg(not(feature = "flutter"))]
    pub fn get_icon_path(&self, file_type: i32, ext: String) -> String {
        let mut path = Config::icon_path();
        if file_type == FileType::DirLink as i32 {
            let new_path = path.join("dir_link");
            if !std::fs::metadata(&new_path).is_ok() {
                #[cfg(windows)]
                allow_err!(std::os::windows::fs::symlink_file(&path, &new_path));
                #[cfg(not(windows))]
                allow_err!(std::os::unix::fs::symlink(&path, &new_path));
            }
            path = new_path;
        } else if file_type == FileType::File as i32 {
            if !ext.is_empty() {
                path = path.join(format!("file.{}", ext));
            } else {
                path = path.join("file");
            }
            if !std::fs::metadata(&path).is_ok() {
                allow_err!(std::fs::File::create(&path));
            }
        } else if file_type == FileType::FileLink as i32 {
            let new_path = path.join("file_link");
            if !std::fs::metadata(&new_path).is_ok() {
                path = path.join("file");
                if !std::fs::metadata(&path).is_ok() {
                    allow_err!(std::fs::File::create(&path));
                }
                #[cfg(windows)]
                allow_err!(std::os::windows::fs::symlink_file(&path, &new_path));
                #[cfg(not(windows))]
                allow_err!(std::os::unix::fs::symlink(&path, &new_path));
            }
            path = new_path;
        } else if file_type == FileType::DirDrive as i32 {
            if cfg!(windows) {
                path = fs::get_path("C:");
            } else if cfg!(target_os = "macos") {
                if let Ok(entries) = fs::get_path("/Volumes/").read_dir() {
                    for entry in entries {
                        if let Ok(entry) = entry {
                            path = entry.path();
                            break;
                        }
                    }
                }
            }
        }
        fs::get_string(&path)
    }

    pub fn login(
        &self,
        os_username: String,
        os_password: String,
        password: String,
        remember: bool,
    ) {
        self.send(Data::Login((os_username, os_password, password, remember)));
    }

    pub fn send2fa(&self, code: String, trust_this_device: bool) {
        let mut msg_out = Message::new();
        msg_out.set_auth_2fa(Auth2FA {
            code,
            trust_this_device,
            ..Default::default()
        });
        self.send(Data::Message(msg_out));
    }

    pub fn get_enable_trusted_devices(&self) -> bool {
        self.lc.read().unwrap().enable_trusted_devices
    }

    pub fn new_rdp(&self) {
        self.send(Data::NewRDP);
    }

    pub fn close(&self) {
        let mut state = self.connection_round_state.lock().unwrap();
        state.cancel_round();
        if let Some(sender) = self.sender.write().unwrap().take() {
            sender.send(Data::Close).ok();
        }
    }

    pub fn continue_insecure_connection(&self, continue_insecure: bool) {
        let data = if continue_insecure {
            Data::ContinueInsecureConnection
        } else {
            Data::RejectInsecureConnection
        };
        self.send(data);
    }

    fn restore_transfer(
        job: &str,
        reconnected: bool,
    ) -> Option<(String, bool, base::fs::TransferJobMeta)> {
        let saved: base::fs::TransferJobMeta = serde_json::from_str(job).ok()?;
        if saved.remote.is_empty() || saved.to.is_empty() || saved.file_num < 0 {
            return None;
        }
        let start = reconnected && !saved.paused;
        let mut value = serde_json::to_value(&saved).ok()?;
        if reconnected {
            value["auto_start"] = start.into();
        }
        Some((value.to_string(), start, saved))
    }

    pub(crate) fn load_last_jobs(&self) -> Vec<base::fs::TransferJobMeta> {
        let pc = {
            let login = self.lc.read().unwrap();
            if login.conn_type != ConnType::FILE_TRANSFER || !login.uses_current_profile() {
                return Vec::new();
            }
            login.load_config()
        };
        self.clear_all_jobs();
        if pc.transfer.write_jobs.is_empty() && pc.transfer.read_jobs.is_empty() {
            // no last jobs
            return Vec::new();
        }
        let reconnect_count_thr = if cfg!(feature = "flutter") { 0 } else { 1 };
        let is_reconnected = self.reconnect_count.load(Ordering::SeqCst) > reconnect_count_thr;
        let mut pending = Vec::new();
        let jobs = pc.transfer.read_jobs.iter().chain(&pc.transfer.write_jobs);
        for (index, job) in jobs.filter(|job| !job.is_empty()).enumerate() {
            if let Some((value, start, saved)) = Self::restore_transfer(job, is_reconnected) {
                pending.push(saved);
                self.load_last_job(index as i32 + 1, &value, start);
            } else {
                log::warn!("Invalid saved transfer job at index {index}");
            }
        }
        self.update_transfer_list();
        pending
    }

    pub fn elevate_direct(&self) {
        self.send(Data::ElevateDirect);
    }

    pub fn elevate_with_logon(&self, username: String, password: String) {
        self.send(Data::ElevateWithLogon(username, password));
    }

    #[cfg(any(target_os = "android", target_os = "ios", not(feature = "flutter")))]
    pub fn switch_sides(&self) {}

    #[cfg(feature = "flutter")]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::main(flavor = "current_thread")]
    pub async fn switch_sides(&self) {
        match crate::ipc::connect(1000, "").await {
            Ok(mut conn) => {
                if conn
                    .send(&crate::ipc::Data::SwitchSidesRequest(self.get_id()))
                    .await
                    .is_ok()
                {
                    if let Ok(Some(data)) = conn.next_timeout(1000).await {
                        match data {
                            crate::ipc::Data::SwitchSidesRequest(str_uuid) => {
                                if let Ok(uuid) = Uuid::from_str(&str_uuid) {
                                    let mut misc = Misc::new();
                                    misc.set_switch_sides_request(SwitchSidesRequest {
                                        uuid: Bytes::from(uuid.as_bytes().to_vec()),
                                        ..Default::default()
                                    });
                                    let mut msg_out = Message::new();
                                    msg_out.set_misc(misc);
                                    self.send(Data::Message(msg_out));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Err(err) => {
                log::info!("server not started (will try to start): {}", err);
            }
        }
    }

    fn saved_resolution(login: &LoginConfigHandler, display: i32) -> Option<(i32, i32)> {
        login
            .get_custom_resolution(display)
            .filter(|&(w, h)| w > 0 && h > 0)
    }

    fn set_custom_resolution(&self, round: u32, display: &SwitchDisplay) {
        // Hotplug, reconnect and other viewers can all send display updates.
        // Only a reply to our explicit request may change the saved preference.
        let keyboard = *self.server_keyboard_enabled.read().unwrap();
        let mut login = self.lc.write().unwrap();
        let mut state = self.connection_round_state.lock().unwrap();
        if !state.confirm_resolution(round, display) || !keyboard || login.view_only.v {
            return;
        }
        drop(state);
        let mode = (display.width, display.height);
        let original = &display.original_resolution;
        let saved = (mode != (original.width, original.height)).then_some(mode);
        if login.uses_current_profile() {
            login.set_custom_resolution(display.display, saved);
        }
    }

    #[inline]
    pub fn handle_peer_switch_display(&self, round: u32, display: &SwitchDisplay) {
        self.ui_handler.switch_display(display);
        self.set_custom_resolution(round, display);
    }

    #[inline]
    pub fn change_resolution(&self, display: i32, width: i32, height: i32) {
        if display < 0 || width <= 0 || height <= 0 {
            return;
        }
        self.do_change_resolution(display, width, height, true);
    }

    #[inline]
    fn try_change_init_resolution(&self, display: i32) {
        let saved = Self::saved_resolution(&self.lc.read().unwrap(), display);
        if let Some((w, h)) = saved {
            self.do_change_resolution(display, w, h, false);
        }
    }

    fn do_change_resolution(&self, display: i32, width: i32, height: i32, remember: bool) {
        let keyboard = *self.server_keyboard_enabled.read().unwrap();
        let login = self.lc.read().unwrap();
        if !keyboard || login.view_only.v {
            return;
        }
        let multi = crate::common::is_support_multi_ui_session_num(login.version);
        let mut misc = Misc::new();
        let resolution = Resolution {
            width,
            height,
            ..Default::default()
        };
        if multi {
            misc.set_change_display_resolution(DisplayResolution {
                display,
                resolution: Some(resolution).into(),
                ..Default::default()
            });
        } else {
            misc.set_change_resolution(resolution);
        }
        let mut msg = Message::new();
        msg.set_misc(misc);
        if !remember {
            return self.send(Data::Message(msg));
        }
        // Multiple windows share one connection. Only older peers omit the
        // display index and therefore have just one outstanding choice.
        let mut state = self.connection_round_state.lock().unwrap();
        if !state.is_logged_in() {
            return;
        }
        let sender = self.sender.read().unwrap();
        if sender
            .as_ref()
            .is_some_and(|s| s.send(Data::Message(msg)).is_ok())
        {
            state
                .pending_resolutions
                .retain(|r| multi && r.display != display && r.valid());
            state
                .pending_resolutions
                .push(ChangeDisplayRecord::new(display, width, height));
        }
    }

    #[inline]
    pub fn request_voice_call(&self) {
        self.send(Data::NewVoiceCall);
    }

    #[inline]
    pub fn close_voice_call(&self) {
        self.send(Data::CloseVoiceCall);
    }

    pub fn send_selected_session_id(&self, sid: String) {
        if let Ok(sid) = sid.parse::<u32>() {
            self.lc.write().unwrap().selected_windows_session_id = Some(sid);
            let mut misc = Misc::new();
            misc.set_selected_sid(sid);
            let mut msg = Message::new();
            msg.set_misc(misc);
            self.send(Data::Message(msg));
            let pi = self.lc.read().unwrap().peer_info.clone();
            if let Some(pi) = pi {
                if pi.windows_sessions.current_sid == sid {
                    if self.is_file_transfer() {
                        if pi.username.is_empty() {
                            self.on_error(
                                "No active console user logged on, please connect and logon first.",
                            );
                        } else {
                            #[cfg(not(feature = "flutter"))]
                            {
                                let remote_dir = self.get_option("remote_dir".to_string());
                                let show_hidden =
                                    !self.get_option("remote_show_hidden".to_string()).is_empty();
                                self.read_remote_dir(remote_dir, show_hidden);
                            }
                        }
                    } else if !self.is_terminal() {
                        self.msgbox(
                            "success",
                            "Successful",
                            "Connected, waiting for image...",
                            "",
                        );
                    }
                }
            }
        } else {
            log::error!("selected invalid sid: {}", sid);
        }
    }

    #[inline]
    pub fn request_init_msgs(&self, display: usize) {
        self.send_message_query(display);
    }

    fn send_message_query(&self, display: usize) {
        let mut misc = Misc::new();
        misc.set_message_query(MessageQuery {
            switch_display: display as _,
            ..Default::default()
        });
        let mut msg = Message::new();
        msg.set_misc(misc);
        self.send(Data::Message(msg));
    }

    pub fn get_conn_token(&self) -> Option<String> {
        self.lc.read().unwrap().get_conn_token()
    }

    pub fn printer_response(&self, id: i32, path: String, printer_name: String) {
        self.send(Data::SendFiles((
            id,
            base::fs::JobType::Printer,
            path,
            printer_name,
            0,
            false,
            true,
        )));
    }
}

pub trait InvokeUiSession: Send + Sync + Clone + 'static + Sized + Default {
    fn set_cursor_data(&self, cd: CursorData);
    fn set_cursor_id(&self, id: String);
    fn set_cursor_position(&self, cp: CursorPosition);
    fn set_display(&self, x: i32, y: i32, w: i32, h: i32, cursor_embedded: bool, scale: f64);
    fn switch_display(&self, display: &SwitchDisplay);
    fn set_peer_info(&self, peer_info: &PeerInfo); // flutter
    fn set_displays(&self, displays: &Vec<DisplayInfo>);
    fn set_platform_additions(&self, data: &str);
    fn on_connected(&self, conn_type: ConnType);
    fn update_privacy_mode(&self);
    fn set_permission(&self, name: &str, value: bool);
    fn close_success(&self);
    fn update_quality_status(&self, qs: QualityStatus);
    fn set_connection_type(&self, is_secured: bool, direct: bool, stream_type: &str);
    fn connection_diagnostics(
        &self,
        _round: u32,
        _route: Option<&crate::client::connection_diagnostics::ConnectionDiagnostics>,
    ) {
    }
    fn first_frame_time(&self, _round: u32, _elapsed_ms: u128) {}
    fn set_fingerprint(&self, fingerprint: String);
    fn job_error(&self, id: i32, err: String, file_num: i32);
    fn directory_error(&self, id: i32, _path: &str, err: String) {
        self.job_error(id, err, -1);
    }
    fn job_done(&self, id: i32, file_num: i32);
    fn clear_all_jobs(&self);
    fn new_message(&self, msg: String);
    fn update_transfer_list(&self);
    fn load_last_job(&self, cnt: i32, job_json: &str, auto_start: bool);
    fn update_folder_files(
        &self,
        id: i32,
        entries: &Vec<FileEntry>,
        path: String,
        is_local: bool,
        only_count: bool,
    );
    fn confirm_delete_files(&self, id: i32, i: i32, name: String);
    fn override_file_confirm(
        &self,
        id: i32,
        file_num: i32,
        to: String,
        is_upload: bool,
        is_identical: bool,
    );
    fn update_block_input_state(&self, on: bool);
    fn job_progress(&self, id: i32, file_num: i32, speed: f64, finished_size: f64);
    fn adapt_size(&self);
    fn on_rgba(&self, display: usize, rgba: &mut scrap::ImageRgb);
    fn msgbox(&self, msgtype: &str, title: &str, text: &str, link: &str, retry: bool);
    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn clipboard(&self, content: String);
    fn cancel_msgbox(&self, tag: &str);
    fn switch_back(&self, id: &str);
    fn portable_service_running(&self, running: bool);
    fn on_voice_call_started(&self);
    fn on_voice_call_closed(&self, reason: &str);
    fn on_voice_call_waiting(&self);
    fn on_voice_call_incoming(&self);
    fn get_rgba(&self, display: usize) -> *const u8;
    fn next_rgba(&self, display: usize);
    #[cfg(all(feature = "vram", feature = "flutter"))]
    fn on_texture(&self, display: usize, frame: &scrap::ImageTexture) -> Result<(), &'static str>;
    fn set_multiple_windows_session(&self, sessions: Vec<WindowsSession>);
    fn set_current_display(&self, disp_idx: i32);
    #[cfg(feature = "flutter")]
    fn is_multi_ui_session(&self) -> bool;
    fn display_refresh_rate(&self) -> usize {
        0
    }
    fn update_record_status(&self, start: bool);
    fn update_empty_dirs(&self, _res: ReadEmptyDirsResponse) {}
    fn printer_request(&self, id: i32, path: String);
    fn handle_screenshot_resp(&self, response: ScreenshotResponse);
    fn handle_terminal_response(&self, response: TerminalResponse);
}

impl<T: InvokeUiSession> Deref for Session<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.ui_handler
    }
}

impl<T: InvokeUiSession> DerefMut for Session<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ui_handler
    }
}

impl<T: InvokeUiSession> FileManager for Session<T> {}

#[async_trait]
impl<T: InvokeUiSession> Interface for Session<T> {
    fn get_lch(&self) -> Arc<RwLock<LoginConfigHandler>> {
        return self.lc.clone();
    }

    fn send(&self, data: Data) {
        let data = match data {
            Data::Message(msg)
                if crate::common::media_timing::trace_enabled()
                    && matches!(
                        msg.union,
                        Some(
                            message::Union::KeyEvent(_)
                                | message::Union::PointerDeviceEvent(_)
                                | message::Union::MouseEvent(_)
                        )
                    ) =>
            {
                Data::TimedInput(msg, std::time::Instant::now())
            }
            data => data,
        };
        if let Some(sender) = self.sender.read().unwrap().as_ref() {
            sender.send(data).ok();
        }
    }

    fn msgbox(&self, msgtype: &str, title: &str, text: &str, link: &str) {
        let direct = self.lc.read().unwrap().direct;
        let received = self.lc.read().unwrap().received;
        let retry_for_relay = direct == Some(true) && !received;
        let retry = check_if_retry(msgtype, title, text, retry_for_relay);
        self.ui_handler.msgbox(msgtype, title, text, link, retry);
    }

    fn handle_login_error(&self, err: &str) -> bool {
        handle_login_error(self.lc.clone(), err, self)
    }

    fn set_multiple_windows_session(&self, sessions: Vec<WindowsSession>) {
        self.ui_handler.set_multiple_windows_session(sessions);
    }

    fn handle_peer_info(&self, mut pi: PeerInfo) {
        self.lc.write().unwrap().peer_info = Some(pi.clone());
        if pi.current_display as usize >= pi.displays.len() {
            pi.current_display = 0;
        }
        if get_version_number(&pi.version) < get_version_number("1.1.10") {
            self.set_permission("restart", false);
        }
        if !self.is_file_transfer() && !self.is_port_forward() && !self.is_terminal() {
            if pi.displays.is_empty() {
                self.lc.write().unwrap().handle_peer_info(&pi);
                self.update_privacy_mode();
                let msg = if self.is_view_camera() {
                    "No cameras"
                } else {
                    "No displays"
                };
                self.msgbox("error", "Error", msg, "");
                return;
            }
            if !self.is_view_camera() {
                self.try_change_init_resolution(pi.current_display);
                let p = self.lc.read().unwrap().should_auto_login();
                if !p.is_empty() {
                    crate::client::auto_login(p, &pi, self.clone());
                }
            }
            let current = &pi.displays[pi.current_display as usize];
            self.set_display(
                current.x,
                current.y,
                current.width,
                current.height,
                current.cursor_embedded,
                current.scale,
            );
        }
        self.update_privacy_mode();
        // Clear audit_guid when connection is established successfully
        *self.audit_guid.lock().unwrap() = String::new();
        *self.last_audit_note.lock().unwrap() = String::new();
        // Save recent peers, then push event to flutter. So flutter can refresh peer page.
        self.lc.write().unwrap().handle_peer_info(&pi);
        self.set_peer_info(&pi);
        if self.is_file_transfer() {
            self.close_success();
        } else if !self.is_port_forward() && !self.is_terminal() {
            self.msgbox(
                "success",
                "Successful",
                "Connected, waiting for image...",
                "",
            );
        }
        self.on_connected(self.lc.read().unwrap().conn_type);
        #[cfg(windows)]
        {
            let mut path = std::env::temp_dir();
            path.push(self.get_id());
            let path = path.with_extension(crate::get_app_name().to_lowercase());
            std::fs::File::create(&path).ok();
            if let Some(path) = path.to_str() {
                crate::platform::windows::add_recent_document(&path);
            }
        }
        if !pi.windows_sessions.sessions.is_empty() {
            let selected = self
                .lc
                .read()
                .unwrap()
                .selected_windows_session_id
                .to_owned();
            if selected == Some(pi.windows_sessions.current_sid) {
                self.send_selected_session_id(pi.windows_sessions.current_sid.to_string());
            } else {
                self.set_multiple_windows_session(pi.windows_sessions.sessions.clone());
            }
        }
    }

    async fn handle_hash(&self, pass: &str, hash: Hash, trust: &mut crate::trusted_devices::client::Session, peer: &mut Stream) -> bool {
        handle_hash(self.lc.clone(), pass, hash, self, trust, peer).await
    }

    async fn handle_login_from_ui(
        &self,
        os_username: String,
        os_password: String,
        password: String,
        remember: bool,
        trust: &mut crate::trusted_devices::client::Session,
        peer: &mut Stream,
    ) {
        if let Err(error) = handle_login_from_ui(
            self.lc.clone(),
            os_username,
            os_password,
            password,
            remember,
            trust,
            peer,
        )
        .await {
            self.on_error(&error.to_string());
        }
    }

    fn on_test_delay(&self, t: &TestDelay) {
        if !t.from_client {
            self.update_quality_status(QualityStatus {
                delay: Some(t.last_delay as _),
                target_bitrate: Some(t.target_bitrate as _),
                ..Default::default()
            });
        }
    }

    async fn handle_test_delay(&self, t: TestDelay, peer: &mut Stream) {
        self.on_test_delay(&t);
        handle_test_delay(t, peer).await;
    }

    fn swap_modifier_mouse(&self, msg: &mut base::protos::message::MouseEvent) {
        let allow_swap_key = self.get_toggle_option("allow_swap_key".to_string());
        if allow_swap_key {
            msg.modifiers = msg
                .modifiers
                .iter()
                .map(|ck| {
                    let ck = ck.enum_value_or_default();
                    let ck = match ck {
                        ControlKey::Control => ControlKey::Meta,
                        ControlKey::Meta => ControlKey::Control,
                        ControlKey::RControl => ControlKey::Meta,
                        ControlKey::RWin => ControlKey::Control,
                        _ => ck,
                    };
                    hbb_common::protobuf::EnumOrUnknown::new(ck)
                })
                .collect();
        };
    }
}

impl<T: InvokeUiSession> Session<T> {
    pub fn lock_screen(&self) {
        self.send_key_event(&crate::keyboard::client::event_lock_screen());
    }
    pub fn ctrl_alt_del(&self) {
        self.send_key_event(&crate::keyboard::client::event_ctrl_alt_del(
            &self.peer_platform(),
        ));
    }
}

#[tokio::main(flavor = "current_thread")]
async fn io_loop<T: InvokeUiSession>(
    handler: Session<T>,
    round: u32,
    cancel: CancellationToken,
    sender: mpsc::UnboundedSender<Data>,
    receiver: mpsc::UnboundedReceiver<Data>,
) {
    let Some(key) = cancel.run_until_cancelled(crate::get_key(false)).await else {
        return;
    };
    let token = LocalConfig::get_option("access_token");
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if handler.is_port_forward() {
        let mut receiver = receiver;
        handler.lc.write().unwrap().port_forward_mux = crate::port_forward::mux_enabled();
        if handler.is_rdp() {
            let port = handler
                .get_option("rdp_port".to_owned())
                .parse::<std::num::NonZeroU16>()
                .map(|port| i32::from(port.get()))
                .unwrap_or(3389);
            log::info!("Remote rdp port: {}", port);
            cancel
                .run_until_cancelled(start_one_port_forward(
                    handler,
                    0,
                    "".to_owned(),
                    port,
                    receiver,
                    &key,
                ))
                .await;
        } else if handler.args.is_empty() {
            let mut queues = HashMap::new();
            {
                let login = handler.lc.read().unwrap();
                for rule in &login.port_forwards {
                    sender.send(Data::AddPortForward(rule.clone())).ok();
                }
            }
            loop {
                match receiver.recv().await {
                    Some(Data::AddPortForward((port, remote_host, remote_port))) => {
                        // A fast edit may already be queued when the initial list is read.
                        if port <= 0 || remote_port <= 0 || queues.contains_key(&port)
                            || !handler.lc.read().unwrap().uses_current_profile()
                        {
                            continue;
                        }
                        let (sender, receiver) = mpsc::unbounded_channel::<Data>();
                        let mapping = cancel.child_token();
                        // Removing or replacing one mapping also interrupts its pending dial.
                        queues.insert(port, (sender, mapping.clone().drop_guard()));
                        let handler = handler.clone();
                        let key = key.clone();
                        tokio::spawn(async move {
                            mapping
                                .run_until_cancelled(start_one_port_forward(
                                    handler,
                                    port,
                                    remote_host,
                                    remote_port,
                                    receiver,
                                    &key,
                                ))
                                .await;
                        });
                    }
                    Some(Data::RemovePortForward(port)) => {
                        if let Some((s, _)) = queues.remove(&port) {
                            s.send(Data::Close).ok();
                        }
                    }
                    Some(Data::Close) => {
                        // Pass the close on before leaving: breaking alone drops the mappings
                        // with this runtime before they ever see it, so no KCP tunnel could
                        // tell its peer it is closing (see the wait below).
                        for (s, _) in queues.values() {
                            s.send(Data::Close).ok();
                        }
                        break;
                    }
                    Some(d) => {
                        for (s, _) in queues.values() {
                            s.send(d.clone()).ok();
                        }
                    }
                    None => break,
                }
            }
        } else {
            let Some((port, remote_host, remote_port)) = parse_port_forward_args(&handler.args)
            else {
                handler.on_error(
                    "Invalid port forwarding arguments. Expected a listen port, remote host and remote port.",
                );
                return;
            };
            cancel
                .run_until_cancelled(start_one_port_forward(
                    handler,
                    port,
                    remote_host,
                    remote_port,
                    receiver,
                    &key,
                ))
                .await;
        }
        // Lets KCP tunnels tell their peers they are closing before this runtime is dropped.
        crate::port_forward::wait_for_tunnel_close_reasons().await;
        return;
    }
    let mut remote = Remote::new(handler, receiver, sender, round);
    remote.io_loop(&key, &token, &cancel).await;
    allow_err!(remote.sync_jobs_status_to_local());
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn parse_port_forward_args(args: &[String]) -> Option<(i32, String, i32)> {
    let [listen, host, remote] = args else {
        return None;
    };
    let listen = listen.parse::<std::num::NonZeroU16>().ok()?;
    let remote = remote.parse::<std::num::NonZeroU16>().ok()?;
    Some((listen.get().into(), host.clone(), remote.get().into()))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[test]
fn port_forward_args_require_two_valid_ports_before_listening() {
    let parse = |args: &[&str]| {
        let args = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        parse_port_forward_args(&args)
    };
    assert!(parse(&["1234"]).is_none());
    assert!(parse(&["1234", "host"]).is_none());
    for invalid in ["0", "-1", "65536", "bad"] {
        assert!(parse(&[invalid, "host", "80"]).is_none());
        assert!(parse(&["1234", "host", invalid]).is_none());
    }
    assert_eq!(
        parse(&["1", "::1", "65535"]),
        Some((1, "::1".into(), 65535))
    );
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn start_one_port_forward<T: InvokeUiSession>(
    handler: Session<T>,
    port: i32,
    remote_host: String,
    remote_port: i32,
    receiver: mpsc::UnboundedReceiver<Data>,
    key: &str,
) {
    if let Err(err) = crate::port_forward::listen(
        handler.get_id(),
        handler.password.clone(),
        port,
        handler.clone(),
        receiver,
        key,
        handler.lc.clone(),
        remote_host,
        remote_port,
    )
    .await
    {
        handler.on_error(&format!("Failed to listen on {}: {}", port, err));
    }
    log::info!("port forward (:{}) exit", port);
}

#[tokio::main(flavor = "current_thread")]
async fn send_note(url: String, id: String, sid: u64, note: String) {
    let body = serde_json::json!({ "id": id, "session_id": sid, "note": note });
    allow_err!(crate::post_request(url, body.to_string(), "").await);
}
