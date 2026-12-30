use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{Mutex, RwLock},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{anyhow, Result};
use rand::Rng;
use serde as de;
use serde_derive::{Deserialize, Serialize};
use serde_json;
use sodiumoxide::crypto::sign;

mod import;
pub mod peer_file;
mod peer_scope;
pub use peer_scope::PeerTrustStore;
mod permanent_password;

pub use permanent_password::{
    compute_permanent_password_h1, decode_permanent_password_h1_from_storage,
    local_permanent_password_storage_is_usable_for_auth, ENCRYPT_MAX_LEN,
};
use permanent_password::{
    decode_permanent_password_h1_from_hashed_storage, decrypt_permanent_password_str_or_original,
    encode_permanent_password_encrypted_storage_from_h1, password_is_empty_or_not_hashed,
    DEFAULT_SALT_LEN, PASSWORD_ENC_VERSION,
};

use crate::{
    compress::{compress, decompress},
    log,
    password_security::{
        decrypt_str_or_original, decrypt_vec_or_original, encrypt_str_or_original,
        encrypt_vec_or_original, symmetric_crypt,
    },
};

pub const RECENT_CREDENTIAL_AT: &str = "geodom-recent-credential-at";
pub const RECENT_VISITED_AT: &str = "geodom-recent-visited-at";
const RECENT_HASH_EDIT: &str = "geodom-recent-edit-hash";
const LEGACY_ORDER_AT: &str = "geodom-recent-legacy-order-at";
const RECENT_ALIAS_EDIT: &str = "geodom-recent-edit-alias";
pub const RENDEZVOUS_TIMEOUT: u64 = 12_000;
pub const CONNECT_TIMEOUT: u64 = 18_000;
pub const READ_TIMEOUT: u64 = 18_000;
// https://github.com/quic-go/quic-go/issues/525#issuecomment-294531351
// https://datatracker.ietf.org/doc/html/draft-hamilton-early-deployment-quic-00#section-6.10
// 15 seconds is recommended by quic, though oneSIP recommend 25 seconds,
// https://www.onsip.com/voip-resources/voip-fundamentals/what-is-nat-keepalive
pub const REG_INTERVAL: i64 = 15_000;
pub const COMPRESS_LEVEL: i32 = 3;
const SERIAL: i32 = 3;
const CONFIG_STORE_LOG_INTERVAL: Duration = Duration::from_secs(30);

#[cfg(target_os = "macos")]
lazy_static::lazy_static! {
    pub static ref ORG: RwLock<String> = RwLock::new("cn.geodom".to_owned());
}

type Size = (i32, i32, i32, i32);
type KeyPair = (Vec<u8>, Vec<u8>);

lazy_static::lazy_static! {
    static ref CONFIG: RwLock<Config> = RwLock::new(Config::load());
    static ref CONFIG2: RwLock<Config2> = RwLock::new(Config2::load());
    static ref LOCAL_CONFIG: RwLock<LocalConfig> = RwLock::new(LocalConfig::load());
    static ref STATUS: RwLock<Status> = RwLock::new(Status::load());
    static ref ONLINE: Mutex<HashMap<String, i64>> = Default::default();
    pub static ref PROD_RENDEZVOUS_SERVER: RwLock<String> = RwLock::new("".to_owned());
    pub static ref EXE_RENDEZVOUS_SERVER: RwLock<String> = Default::default();
    pub static ref APP_NAME: RwLock<String> = RwLock::new("GeodomDesk".to_owned());
    static ref KEY_PAIR: Mutex<Option<KeyPair>> = Default::default();
    static ref USER_DEFAULT_CONFIG: RwLock<(UserDefaultConfig, Instant)> = RwLock::new((UserDefaultConfig::load(), Instant::now()));
    pub static ref NEW_STORED_PEER_CONFIG: Mutex<HashSet<String>> = Default::default();
    pub static ref DEFAULT_SETTINGS: RwLock<HashMap<String, String>> = RwLock::new(HashMap::from([
        ("ice-servers".to_owned(), "stun:stun.chat.bilibili.com:3478,stun:stun.miwifi.com:3478,stun:stun.cloudflare.com:3478,stun:stun.nextcloud.com:443".to_owned()),
        ("allow-remote-config-modification".to_owned(), "Y".to_owned()),
        #[cfg(target_os = "windows")]
        ("allow-auto-update".to_owned(), "Y".to_owned())
    ]));
    pub static ref OVERWRITE_SETTINGS: RwLock<HashMap<String, String>> = RwLock::new(HashMap::from([
        ("custom-rendezvous-server".to_owned(), "www.qcjcpt.com".to_owned()),
        ("key".to_owned(), "AKJROlsG4WAI103ADqoVrBs4Nb7+6dpbHYVO+MVd81Y=".to_owned()),
        ("websocket-port".to_owned(), "native".to_owned()),
        ("api-server".to_owned(), "https://www.qcjcpt.com/rustdesk".to_owned()),
        ("relay-server".to_owned(), "".to_owned())
    ]));
    pub static ref DEFAULT_DISPLAY_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref OVERWRITE_DISPLAY_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref DEFAULT_LOCAL_SETTINGS: RwLock<HashMap<String, String>> = RwLock::new(HashMap::from([
        ("enable-tcp-punch".to_owned(), "N".to_owned()),
        ("enable-udp-punch".to_owned(), "Y".to_owned()),
        ("enable-ipv6-punch".to_owned(), "Y".to_owned()),
        ("enable-webrtc".to_owned(), "Y".to_owned()),
    ]));
    pub static ref OVERWRITE_LOCAL_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref HARD_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref BUILTIN_SETTINGS: RwLock<HashMap<String, String>> = RwLock::new(HashMap::from([
        ("hide-server-settings".to_owned(), "Y".to_owned()),
        ("hide-powered-by-me".to_owned(), "Y".to_owned()),
        ("allow-deep-link-server-settings".to_owned(), "N".to_owned())
    ]));
}

#[cfg(target_os = "android")]
lazy_static::lazy_static! {
    pub static ref ANDROID_RUSTLS_PLATFORM_VERIFIER_INITIALIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
}

lazy_static::lazy_static! {
    pub static ref APP_DIR: RwLock<String> = Default::default();
}

#[cfg(any(target_os = "android", target_os = "ios"))]
lazy_static::lazy_static! {
    pub static ref APP_HOME_DIR: RwLock<String> = Default::default();
}

pub const LINK_DOCS_HOME: &str = "https://github.com/lovely-xin/GeodomDesk/blob/main/USER_GUIDE.md";
pub const LINK_DOCS_X11_REQUIRED: &str = "https://github.com/lovely-xin/GeodomDesk/blob/main/USER_GUIDE.md#ubuntu";

lazy_static::lazy_static! {
    pub static ref HELPER_URL: HashMap<&'static str, &'static str> = HashMap::from([
        ("rustdesk docs home", LINK_DOCS_HOME),
        ("rustdesk docs x11-required", LINK_DOCS_X11_REQUIRED),
        ]);
}

const NUM_CHARS: &[char] = &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];

const CHARS: &[char] = &[
    '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k',
    'm', 'n', 'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z',
];

pub const RENDEZVOUS_SERVERS: &[&str] = &["rs-ny.rustdesk.com"];
pub const RS_PUB_KEY: &str = "OeVuKk5nlHiXp+APNn0Y3pC1Iwpwn44JGqrQCsWqmBw=";

pub const RENDEZVOUS_PORT: i32 = 21116;
pub const RELAY_PORT: i32 = 21117;
pub const DIRECT_ACCESS_PORT: i32 = 21128;
pub const WS_RENDEZVOUS_PORT: i32 = 21118;
pub const WS_RELAY_PORT: i32 = 21119;

#[inline]
pub fn is_service_ipc_postfix(postfix: &str) -> bool {
    // `_service` is a protected cross-user IPC channel used by the root service.
    //
    // On Linux Wayland, input injection is implemented via uinput in the root service process.
    // The user `--server` process must be able to connect to these uinput IPC channels, so they
    // must share the same IPC parent directory as `_service`.
    postfix == "_service" || postfix.starts_with("_uinput_")
}

// Keep Linux/macOS IPC parent directory rules in one place to avoid drift between
// `ipc_path()` and Unix `ipc_path_for_uid()`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[inline]
fn ipc_parent_dir_for_uid(uid: u32, postfix: &str) -> String {
    let app_name = APP_NAME.read().unwrap().clone();
    if is_service_ipc_postfix(postfix) {
        format!("/tmp/{app_name}-service")
    } else {
        format!("/tmp/{app_name}-{uid}")
    }
}

macro_rules! serde_field_string {
    ($default_func:ident, $de_func:ident, $default_expr:expr) => {
        fn $default_func() -> String {
            $default_expr
        }

        fn $de_func<'de, D>(deserializer: D) -> Result<String, D::Error>
        where
            D: de::Deserializer<'de>,
        {
            let s: String =
                de::Deserialize::deserialize(deserializer).unwrap_or(Self::$default_func());
            if s.is_empty() {
                return Ok(Self::$default_func());
            }
            Ok(s)
        }
    };
}

macro_rules! serde_field_bool {
    ($struct_name: ident, $field_name: literal, $func: ident, $default: literal) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct $struct_name {
            #[serde(default = $default, rename = $field_name, deserialize_with = "deserialize_bool")]
            pub v: bool,
        }
        impl Default for $struct_name {
            fn default() -> Self {
                Self { v: Self::$func() }
            }
        }
        impl $struct_name {
            pub fn $func() -> bool {
                UserDefaultConfig::read($field_name) == "Y"
            }
        }
        impl Deref for $struct_name {
            type Target = bool;

            fn deref(&self) -> &Self::Target {
                &self.v
            }
        }
        impl DerefMut for $struct_name {
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.v
            }
        }
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NetworkType {
    Direct,
    ProxySocks,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Config {
    #[serde(skip)]
    cli_snapshot: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_string"
    )]
    pub id: String, // use
    #[serde(default, skip_serializing_if = "String::is_empty", deserialize_with = "deserialize_string")]
    default_id: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    enc_id: String, // store
    #[serde(default, deserialize_with = "deserialize_string")]
    password: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    salt: String,
    #[serde(default, deserialize_with = "deserialize_keypair")]
    key_pair: KeyPair, // sk, pk
    #[cfg(target_os = "linux")]
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_vec_string")]
    device_binding: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_bool")]
    key_confirmed: bool,
    #[serde(default, deserialize_with = "deserialize_hashmap_string_bool")]
    keys_confirmed: HashMap<String, bool>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize, Clone)]
pub struct Socks5Server {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub proxy: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub username: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub password: String,
}

// more variable configs
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Config2 {
    #[serde(skip)]
    cli_snapshot: bool,
    #[serde(default, deserialize_with = "deserialize_string")]
    rendezvous_server: String,
    #[serde(default, deserialize_with = "deserialize_i32")]
    nat_type: i32,
    #[serde(default, deserialize_with = "deserialize_i32")]
    serial: i32,
    #[serde(default, deserialize_with = "deserialize_string")]
    unlock_pin: String,
    // Imported by clients that support legacy trusted-device compatibility.
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    trusted_devices: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trusted_devices_v2: Option<toml::Value>,

    #[serde(default)]
    socks: Option<Socks5Server>,

    // the other scalar value must before this
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    pub options: HashMap<String, String>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Resolution {
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct PeerConfig {
    // An old connection must never save into the next account's directory.
    #[serde(skip)]
    pub loaded_scope: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_u8")]
    pub password: Vec<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trusted_device_v2: String,
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size: Size,
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size_ft: Size,
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size_pf: Size,
    #[serde(
        default = "PeerConfig::default_view_style",
        deserialize_with = "PeerConfig::deserialize_view_style",
        skip_serializing_if = "String::is_empty"
    )]
    pub view_style: String,
    // Image scroll style, scrolledge, scrollbar or scroll auto
    #[serde(
        default = "PeerConfig::default_scroll_style",
        deserialize_with = "PeerConfig::deserialize_scroll_style",
        skip_serializing_if = "String::is_empty"
    )]
    pub scroll_style: String,
    #[serde(
        default = "PeerConfig::default_edge_scroll_edge_thickness",
        deserialize_with = "PeerConfig::deserialize_edge_scroll_edge_thickness"
    )]
    pub edge_scroll_edge_thickness: i32,
    #[serde(
        default = "PeerConfig::default_image_quality",
        deserialize_with = "PeerConfig::deserialize_image_quality",
        skip_serializing_if = "String::is_empty"
    )]
    pub image_quality: String,
    #[serde(
        default = "PeerConfig::default_custom_image_quality",
        deserialize_with = "PeerConfig::deserialize_custom_image_quality",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub custom_image_quality: Vec<i32>,
    #[serde(flatten)]
    pub show_remote_cursor: ShowRemoteCursor,
    #[serde(flatten)]
    pub lock_after_session_end: LockAfterSessionEnd,
    #[serde(flatten)]
    pub terminal_persistent: TerminalPersistent,
    #[serde(flatten)]
    pub privacy_mode: PrivacyMode,
    #[serde(flatten)]
    pub allow_swap_key: AllowSwapKey,
    #[serde(default, deserialize_with = "deserialize_vec_i32_string_i32")]
    pub port_forwards: Vec<(i32, String, i32)>,
    #[serde(default, deserialize_with = "deserialize_i32")]
    pub direct_failures: i32,
    #[serde(flatten)]
    pub disable_audio: DisableAudio,
    #[serde(flatten)]
    pub disable_clipboard: DisableClipboard,
    #[serde(flatten)]
    pub enable_file_copy_paste: EnableFileCopyPaste,
    #[serde(flatten)]
    pub show_quality_monitor: ShowQualityMonitor,
    #[serde(flatten)]
    pub follow_remote_cursor: FollowRemoteCursor,
    #[serde(flatten)]
    pub follow_remote_window: FollowRemoteWindow,
    #[serde(
        default = "PeerConfig::default_keyboard_mode",
        deserialize_with = "PeerConfig::deserialize_keyboard_mode",
        skip_serializing_if = "String::is_empty"
    )]
    pub keyboard_mode: String,
    #[serde(flatten)]
    pub view_only: ViewOnly,
    #[serde(flatten)]
    pub show_my_cursor: ShowMyCursor,
    #[serde(flatten)]
    pub sync_init_clipboard: SyncInitClipboard,
    // Mouse wheel or touchpad scroll mode
    #[serde(
        default = "PeerConfig::default_reverse_mouse_wheel",
        deserialize_with = "PeerConfig::deserialize_reverse_mouse_wheel",
        skip_serializing_if = "String::is_empty"
    )]
    pub reverse_mouse_wheel: String,
    #[serde(
        default = "PeerConfig::default_displays_as_individual_windows",
        deserialize_with = "PeerConfig::deserialize_displays_as_individual_windows",
        skip_serializing_if = "String::is_empty"
    )]
    pub displays_as_individual_windows: String,
    #[serde(
        default = "PeerConfig::default_use_all_my_displays_for_the_remote_session",
        deserialize_with = "PeerConfig::deserialize_use_all_my_displays_for_the_remote_session",
        skip_serializing_if = "String::is_empty"
    )]
    pub use_all_my_displays_for_the_remote_session: String,
    #[serde(
        rename = "trackpad-speed",
        default = "PeerConfig::default_trackpad_speed",
        deserialize_with = "PeerConfig::deserialize_trackpad_speed"
    )]
    pub trackpad_speed: i32,

    #[serde(
        default,
        deserialize_with = "deserialize_hashmap_resolutions",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub custom_resolutions: HashMap<String, Resolution>,

    // The other scalar value must before this
    #[serde(
        default,
        deserialize_with = "deserialize_hashmap_string_string",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub options: HashMap<String, String>, // not use delete to represent default values
    // Various data for flutter ui
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    pub ui_flutter: HashMap<String, String>,
    #[serde(default)]
    pub info: PeerInfoSerde,
    #[serde(default)]
    pub transfer: TransferSerde,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            loaded_scope: None,
            password: Default::default(),
            trusted_device_v2: Default::default(),
            size: Default::default(),
            size_ft: Default::default(),
            size_pf: Default::default(),
            view_style: Self::default_view_style(),
            scroll_style: Self::default_scroll_style(),
            edge_scroll_edge_thickness: Self::default_edge_scroll_edge_thickness(),
            image_quality: Self::default_image_quality(),
            custom_image_quality: Self::default_custom_image_quality(),
            show_remote_cursor: Default::default(),
            lock_after_session_end: Default::default(),
            terminal_persistent: Default::default(),
            privacy_mode: Default::default(),
            allow_swap_key: Default::default(),
            port_forwards: Default::default(),
            direct_failures: Default::default(),
            disable_audio: Default::default(),
            disable_clipboard: Default::default(),
            enable_file_copy_paste: Default::default(),
            show_quality_monitor: Default::default(),
            follow_remote_cursor: Default::default(),
            follow_remote_window: Default::default(),
            keyboard_mode: Self::default_keyboard_mode(),
            view_only: Default::default(),
            show_my_cursor: Default::default(),
            reverse_mouse_wheel: Self::default_reverse_mouse_wheel(),
            displays_as_individual_windows: Self::default_displays_as_individual_windows(),
            use_all_my_displays_for_the_remote_session:
                Self::default_use_all_my_displays_for_the_remote_session(),
            trackpad_speed: Self::default_trackpad_speed(),
            custom_resolutions: Default::default(),
            options: Self::default_options(),
            ui_flutter: Default::default(),
            info: Default::default(),
            transfer: Default::default(),
            sync_init_clipboard: Default::default(),
        }
    }
}

#[derive(Debug, PartialEq, Default, Serialize, Deserialize, Clone)]
pub struct PeerInfoSerde {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub username: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub hostname: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub platform: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct TransferSerde {
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub write_jobs: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub read_jobs: Vec<String>,
}

#[inline]
pub fn get_online_state() -> i64 {
    *ONLINE.lock().unwrap().values().max().unwrap_or(&0)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn patch(path: PathBuf) -> PathBuf {
    if let Some(_tmp) = path.to_str() {
        #[cfg(windows)]
        return _tmp
            .replace(
                "system32\\config\\systemprofile",
                "ServiceProfiles\\LocalService",
            )
            .into();
        #[cfg(target_os = "macos")]
        return _tmp.replace("Application Support", "Preferences").into();
        #[cfg(target_os = "linux")]
        {
            if _tmp == "/root" {
                if let Ok(user) = crate::sh::run_cmds_trim_newline("whoami") {
                    if user != "root" {
                        let cmd = format!("getent passwd '{}' | awk -F':' '{{print $6}}'", user);
                        if let Ok(output) = crate::sh::run_cmds_trim_newline(&cmd) {
                            return output.into();
                        }
                        return format!("/home/{user}").into();
                    }
                }
            }
        }
    }
    path
}

impl Config2 {
    fn load() -> Config2 {
        let (mut config, can_migrate) =
            Config::load_profile::<Self>(Config::file(), Self::file(), true);
        let mut store = false;
        if let Some(mut socks) = config.socks {
            let (password, _, store2) =
                decrypt_str_or_original(&socks.password, PASSWORD_ENC_VERSION);
            socks.password = password;
            config.socks = Some(socks);
            store |= store2;
        }
        let (unlock_pin, _, store2) =
            decrypt_str_or_original(&config.unlock_pin, PASSWORD_ENC_VERSION);
        config.unlock_pin = unlock_pin;
        store |= store2;
        if store && can_migrate {
            config.store();
        }
        config
    }

    pub fn file() -> PathBuf {
        Config::file_("2")
    }

    fn store(&self) {
        if self.cli_snapshot {
            return;
        }
        let mut config = self.clone();
        let stored = match try_load_path_for_store::<Self>(Self::file()) {
            Ok(mut stored) => {
                if stored.trusted_devices_v2().is_err() {
                    crate::throttled_log!(
                        CONFIG_STORE_LOG_INTERVAL,
                        warn,
                        "Invalid trusted-device grants field; saving settings without V2 trust credentials"
                    );
                    stored.trusted_devices_v2 = None;
                }
                stored
            }
            Err(err) => {
                crate::throttled_log!(
                    CONFIG_STORE_LOG_INTERVAL,
                    error,
                    "Failed to read config2; skipping save: {}",
                    err
                );
                return;
            }
        };
        // Ordinary settings must not restore grants from a stale snapshot.
        config.trusted_devices_v2 = stored.trusted_devices_v2;
        config.trusted_devices = stored.trusted_devices;
        if let Some(mut socks) = config.socks {
            let stored_password = stored
                .socks
                .as_ref()
                .map(|socks| socks.password.as_str())
                .unwrap_or_default();
            socks.password =
                keep_encrypted_storage_if_plaintext_unchanged(&socks.password, stored_password);
            config.socks = Some(socks);
        }
        config.unlock_pin =
            keep_encrypted_storage_if_plaintext_unchanged(&config.unlock_pin, &stored.unlock_pin);
        Config::store_(&config, "2");
    }

    pub fn get_trusted_devices_v2() -> crate::ResultType<String> {
        Self::get_trusted_device_stores().map(|(current, _)| current)
    }

    pub fn get_trusted_device_stores() -> crate::ResultType<(String, String)> {
        let _lock = CONFIG2.read().unwrap();
        let config: Self = try_load_path(Self::file())?;
        Ok((config.trusted_devices_v2()?.to_owned(), config.trusted_devices))
    }

    pub fn has_trusted_devices_v2() -> crate::ResultType<bool> {
        let _lock = CONFIG2.read().unwrap();
        let config: Self = try_load_path(Self::file())?;
        // Explicit revocation must also replace malformed grant fields.
        Ok(config
            .trusted_devices_v2
            .as_ref()
            .is_some_and(|value| value.as_str() != Some("")))
    }

    fn trusted_devices_v2(&self) -> crate::ResultType<&str> {
        match &self.trusted_devices_v2 {
            None => Ok(""),
            Some(toml::Value::String(value)) => Ok(value),
            Some(_) => Err(anyhow!("Invalid trusted-device grants field")),
        }
    }

    pub fn set_trusted_devices_v2(value: String) -> crate::ResultType<()> {
        Self {
            trusted_devices_v2: (!value.is_empty()).then(|| toml::Value::String(value)),
            ..Default::default()
        }
        .sync_trusted_devices()
    }

    pub fn sync_trusted_devices(&self) -> crate::ResultType<()> {
        self.trusted_devices_v2()?;
        let mut current = CONFIG2.write().unwrap();
        let mut stored: Self = try_load_path(Self::file())?;
        if stored.trusted_devices != self.trusted_devices
            || stored.trusted_devices_v2 != self.trusted_devices_v2
        {
            stored.trusted_devices.clone_from(&self.trusted_devices);
            stored
                .trusted_devices_v2
                .clone_from(&self.trusted_devices_v2);
            store_path(Self::file(), &stored)?;
        }
        current.trusted_devices = stored.trusted_devices;
        current.trusted_devices_v2 = stored.trusted_devices_v2;
        Ok(())
    }

    pub fn get_for_sync() -> crate::ResultType<Self> {
        let current = CONFIG2.read().unwrap();
        // The login-screen server can share this file with the system service.
        let stored: Self = try_load_path(Self::file())?;
        Ok(Self {
            trusted_devices: stored.trusted_devices,
            trusted_devices_v2: stored.trusted_devices_v2,
            ..current.clone()
        })
    }

    pub fn get() -> Config2 {
        return CONFIG2.read().unwrap().clone();
    }

    pub fn set(cfg: Config2) -> bool {
        let mut lock = CONFIG2.write().unwrap();
        if *lock == cfg {
            return false;
        }
        *lock = cfg;
        lock.store();
        true
    }

    /// Replaces the configuration while keeping each preserved key's stored value or absence.
    pub fn set_preserving_keys(mut incoming: Self, preserved_keys: &[&str]) -> bool {
        let mut current = CONFIG2.write().unwrap();
        current.preserve_keys(&mut incoming.options, preserved_keys);
        if *current == incoming {
            return false;
        }
        *current = incoming;
        current.store();
        true
    }

    fn preserve_keys(&self, options: &mut HashMap<String, String>, preserved_keys: &[&str]) {
        for &key in preserved_keys {
            if let Some(value) = self.options.get(key) {
                options.insert(key.to_owned(), value.clone());
            } else {
                options.remove(key);
            }
        }
    }
}

fn keep_encrypted_storage_if_plaintext_unchanged(plain: &str, stored: &str) -> String {
    let (stored_plain, encrypted, _) = decrypt_str_or_original(stored, PASSWORD_ENC_VERSION);
    if encrypted && stored_plain == plain {
        return stored.to_owned();
    }
    encrypt_str_or_original(plain, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN)
}

fn try_load_path<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
    path: impl AsRef<Path>,
) -> crate::ResultType<T> {
    match confy::load_path(path) {
        Ok(config) => Ok(config),
        Err(confy::ConfyError::GeneralLoadError(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(T::default())
        }
        Err(confy::ConfyError::BadTomlData(_)) => Err(anyhow!("Invalid configuration file")),
        Err(error) => Err(error.into()),
    }
}

// Startup tolerates fields written by older versions. Explicit imports must not
// turn type errors into defaults and overwrite an otherwise valid installation.
thread_local! {
    static STRICT_CONFIG_IMPORT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn load_import<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
    path: &Path,
) -> crate::ResultType<T> {
    strict_fields(|| try_load_path(path))
}

fn strict_fields<T>(read: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            STRICT_CONFIG_IMPORT.set(self.0);
        }
    }

    let _restore = Restore(STRICT_CONFIG_IMPORT.replace(true));
    read()
}

fn malformed_config(error: &confy::ConfyError) -> bool {
    matches!(error, confy::ConfyError::BadTomlData(_))
        || matches!(error, confy::ConfyError::ReadConfigurationFileError(e)
            if e.kind() == std::io::ErrorKind::InvalidData)
}

fn try_load_path_for_store<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
    path: PathBuf,
) -> crate::ResultType<T> {
    match confy::load_path(path) {
        Ok(config) => Ok(config),
        Err(error) if malformed_config(&error) => {
            crate::throttled_log!(
                CONFIG_STORE_LOG_INTERVAL,
                warn,
                "Invalid configuration file; saving settings without trust credentials"
            );
            Ok(T::default())
        }
        Err(confy::ConfyError::GeneralLoadError(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(T::default())
        }
        Err(error) => Err(error.into()),
    }
}

pub fn load_path<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
    file: PathBuf,
) -> T {
    try_load_path(&file).unwrap_or_else(|err| {
        log::error!("Failed to load config '{}': {err}", file.display());
        T::default()
    })
}

#[inline]
pub fn store_path<T: serde::Serialize>(path: PathBuf, cfg: T) -> crate::ResultType<()> {
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(confy::store_path_perms(
            path,
            cfg,
            fs::Permissions::from_mode(0o600),
        )?)
    }
    #[cfg(windows)]
    {
        Ok(confy::store_path(path, cfg)?)
    }
}

impl Config {
    fn load_<T: serde::Serialize + serde::de::DeserializeOwned + Default>(suffix: &str) -> T {
        if matches!(suffix, "" | "2") {
            Self::load_profile(Self::file(), Config2::file(), suffix == "2").0
        } else {
            load_path(Self::file_(suffix))
        }
    }

    // Called under KEY_PAIR too. Only read raw files here, never decrypt them.
    // A read during a stalled commit must not migrate data back over its writer.
    fn load_profile<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
        identity: PathBuf,
        settings: PathBuf,
        read_settings: bool,
    ) -> (T, bool) {
        let can_migrate = Self::recover_import(&identity, &settings).is_ok();
        if !can_migrate && read_settings {
            if let Ok(snapshot) = import::pending_settings(&identity, &settings) {
                return (snapshot, false);
            }
        }
        (
            load_path(if read_settings { settings } else { identity }),
            can_migrate,
        )
    }

    fn recover_import(identity: &Path, settings: &Path) -> Result<()> {
        if let Err(error) = import::recover(identity, settings) {
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
            {
                return Err(error);
            }
            crate::throttled_log!(
                CONFIG_STORE_LOG_INTERVAL,
                warn,
                "Could not resume configuration import, keeping existing files"
            );
        }
        Ok(())
    }

    pub fn import(source: &Path) -> crate::ResultType<()> {
        Self::import_files(source, Self::file(), Config2::file(), crate::get_exe_time())
    }

    fn import_files(
        source: &Path,
        target: PathBuf,
        settings: PathBuf,
        installed: std::time::SystemTime,
    ) -> crate::ResultType<()> {
        use crate::get_modified_time;

        Self::recover_import(&target, &settings)?;
        let identity: Self = load_import(source)?;
        if identity.is_empty() {
            return Ok(());
        }

        let observed = [get_modified_time(&target), get_modified_time(&settings)];
        // Validate both inputs before replacing the service's identity or settings.
        let mut updated_settings = None;
        if let (Some(stem), Some(ext)) = (source.file_stem(), source.extension()) {
            if ext.eq_ignore_ascii_case(std::ffi::OsStr::new("toml")) {
                let mut name = stem.to_os_string();
                name.push("2.");
                name.push(ext);
                let companion = source.with_file_name(name);
                if get_modified_time(&companion) > observed[1] {
                    let options: Config2 = load_import(&companion)?;
                    options.trusted_devices_v2()?;
                    if options != Config2::default() {
                        updated_settings = Some(options);
                    }
                }
            }
        }

        let modified = get_modified_time(source);
        let replace_identity = modified > observed[0] && modified < installed;
        match (replace_identity, updated_settings) {
            (true, Some(options)) => {
                import::commit(&target, &settings, observed, &identity, &options)?;
                log::info!("Imported device identity and settings");
            }
            (true, None) => {
                Self::store_atomic(target, &identity)?;
                log::info!("Imported device identity");
            }
            (false, Some(options)) => {
                Self::store_atomic(settings, &options)?;
                log::info!("Imported device settings");
            }
            (false, None) => {}
        }
        Ok(())
    }

    fn store_<T: serde::Serialize>(config: &T, suffix: &str) {
        let file = Self::file_(suffix);
        if let Err(err) = store_path(file, config) {
            log::error!("Failed to store {suffix} config: {err}");
        }
    }

    fn load() -> Config {
        let (mut config, can_migrate) =
            Self::load_profile::<Self>(Self::file(), Config2::file(), false);
        let mut store = false;
        if let Err(err) = Self::validate_or_decrypt_permanent_password_storage(&mut config) {
            log::error!("Failed to validate or decrypt permanent password storage: {err}");
        }
        let mut id_valid = false;
        let (id, encrypted, store2) = decrypt_str_or_original(&config.enc_id, PASSWORD_ENC_VERSION);
        if encrypted {
            config.id = id;
            id_valid = true;
            store |= store2;
        } else if !config.id.is_empty()
            && config.enc_id.is_empty()
            && !decrypt_str_or_original(&config.id, PASSWORD_ENC_VERSION).1
        {
            id_valid = true;
            store = true;
        }
        if !id_valid {
            log::warn!("ID is invalid, generating new one");
            for _ in 0..3 {
                if let Some(id) = Config::gen_id() {
                    config.id = id;
                    store = true;
                    break;
                } else {
                    log::error!("Failed to generate new id");
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            store |= config.refresh_device_binding(crate::geodomdesk_clone_guard::current_binding());
        }
        let default_id = crate::geodomdesk_id_policy::default_id(
            &config.id, &config.default_id, || {
                Self::gen_id().filter(|id| crate::geodomdesk_id_policy::is_numeric_id(id))
                    .or_else(|| Some(rand::thread_rng().gen_range(1_000_000_000..2_000_000_000).to_string()))
            },
        );
        if config.default_id != default_id {
            config.default_id = default_id;
            store = true;
        }
        if store && can_migrate {
            config.store();
        }
        config
    }

    #[cfg(target_os = "linux")]
    fn refresh_device_binding(&mut self, current: Vec<String>) -> bool {
        use crate::geodomdesk_clone_guard::{self, BindingUpdate};

        let update = geodomdesk_clone_guard::refresh(&mut self.id, &mut self.device_binding, current);
        if update == BindingUpdate::Cloned {
            self.key_pair = geodomdesk_clone_guard::replacement_key_pair();
            // Loading the original file may already have populated the process cache.
            *KEY_PAIR.lock().unwrap() = Some(self.key_pair.clone());
            self.key_confirmed = false;
            self.keys_confirmed.clear();
            self.default_id.clear();
            log::info!("Replaced a copied device identity");
        }
        update != BindingUpdate::Unchanged
    }

    fn validate_or_decrypt_permanent_password_storage(config: &mut Config) -> Result<()> {
        if config.password.is_empty() {
            return Ok(());
        }

        if config.password.starts_with(PASSWORD_ENC_VERSION) {
            let (plain, decrypted, should_store) =
                decrypt_str_or_original(&config.password, PASSWORD_ENC_VERSION);
            if decrypted {
                config.password = plain;
                return Ok(());
            }
            if !should_store {
                return Err(anyhow!("Invalid permanent password encrypted hash storage"));
            }
            return Ok(());
        }

        let (decrypted_storage, decrypted, _) =
            decrypt_permanent_password_str_or_original(&config.password);
        if decrypted {
            Self::ensure_permanent_password_hash_salt(config)?;
            if decode_permanent_password_h1_from_hashed_storage(&decrypted_storage).is_some() {
                return Ok(());
            }
            return Err(anyhow!("Invalid permanent password encrypted hash storage"));
        }

        Ok(())
    }

    fn ensure_permanent_password_hash_salt(config: &Config) -> Result<()> {
        if config.salt.is_empty() {
            return Err(anyhow!(
                "Permanent password hash storage requires a non-empty salt"
            ));
        }
        Ok(())
    }

    fn ensure_permanent_password_salt(config: &mut Config) {
        if config.salt.is_empty() {
            config.salt = Config::get_auto_password(DEFAULT_SALT_LEN);
        }
    }

    fn prepare_config_for_store(config: &mut Config) {
        match Self::validate_or_decrypt_permanent_password_storage(config) {
            Ok(_) => {}
            Err(err) => {
                // This path is for unrecoverable permanent-password storage, such as
                // hashed storage without its salt. Keep unrelated config writes working,
                // but handle future transient migration errors separately.
                log::error!(
                    "Clearing invalid permanent password storage before storing config: {err}"
                );
                config.password.clear();
                config.salt.clear();
            }
        }
    }

    fn staging_dir(target: &Path) -> Result<tempfile::TempDir> {
        let parent = target
            .parent()
            .ok_or_else(|| anyhow!("Missing configuration directory"))?;
        fs::create_dir_all(parent)?;
        Ok(tempfile::tempdir_in(parent)?)
    }

    fn stage_file(
        staging: &tempfile::TempDir,
        target: &Path,
        value: &impl serde::Serialize,
    ) -> Result<PathBuf> {
        match fs::metadata(target) {
            Ok(meta) if !meta.is_file() || (cfg!(windows) && meta.permissions().readonly()) => {
                return Err(anyhow!(
                    "Cannot replace configuration file '{}'",
                    target.display()
                ));
            }
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
        let name = target
            .file_name()
            .ok_or_else(|| anyhow!("Missing configuration filename"))?;
        // confy creates its own temporary file beside the output, including on write failure.
        let file = staging.path().join(name);
        store_path(file.clone(), value)?;
        fs::OpenOptions::new().write(true).open(&file)?.sync_all()?;
        Ok(file)
    }

    fn store_atomic(path: PathBuf, value: &impl serde::Serialize) -> Result<()> {
        let staging = Self::staging_dir(&path)?;
        fs::rename(Self::stage_file(&staging, &path, value)?, path)?;
        Ok(())
    }

    fn store(&self) {
        if let Err(err) = self.try_store() {
            log::error!("Failed to store device configuration: {err}");
        }
    }

    fn try_store(&self) -> Result<()> {
        if self.cli_snapshot {
            return Ok(());
        }
        let mut config = self.clone();
        Self::prepare_config_for_store(&mut config);
        if !config.password.is_empty()
            && decode_permanent_password_h1_from_storage(&config.password).is_none()
        {
            let stored = Config::load_::<Config>("");
            config.password =
                keep_encrypted_storage_if_plaintext_unchanged(&config.password, &stored.password);
        }
        let (stored_id, encrypted, _) =
            decrypt_str_or_original(&config.enc_id, PASSWORD_ENC_VERSION);
        if !encrypted || stored_id != config.id {
            config.enc_id =
                encrypt_str_or_original(&config.id, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        }
        config.id.clear();
        Self::store_atomic(Self::file(), &config)
    }

    pub fn file() -> PathBuf {
        Self::file_("")
    }

    fn file_(suffix: &str) -> PathBuf {
        let name = format!("{}{}", *APP_NAME.read().unwrap(), suffix);
        Config::with_extension(Self::path(name))
    }

    pub fn is_empty(&self) -> bool {
        (self.id.is_empty() && self.enc_id.is_empty()) || self.key_pair.0.is_empty()
    }

    /// Get the user's home directory for configuration purposes.
    ///
    /// # Security Note
    /// This function uses `dirs_next::home_dir()` which reads the `$HOME` environment
    /// variable on Unix systems. This is acceptable for user-space operations (config
    /// file storage, logging) where the user may intentionally redirect their home
    /// directory.
    ///
    /// **DO NOT use this function in privileged contexts** (e.g., code executed via
    /// `gtk_sudo` or system services running as root). For privileged operations on
    /// Linux, use `get_home_dir_trusted()` -- a `getpwuid`-based lookup that
    /// bypasses the `$HOME` environment variable and queries the system password
    /// database directly. It lives with the platform code in the client tree.
    ///
    /// Using `$HOME` in privileged contexts creates a confused-deputy vulnerability
    /// where an attacker can manipulate the environment variable to inject malicious
    /// paths into privileged operations.
    pub fn get_home() -> PathBuf {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        return PathBuf::from(APP_HOME_DIR.read().unwrap().as_str());
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            if let Some(path) = dirs_next::home_dir() {
                patch(path)
            } else if let Ok(path) = std::env::current_dir() {
                path
            } else {
                std::env::temp_dir()
            }
        }
    }

    pub fn path<P: AsRef<Path>>(p: P) -> PathBuf {
        // The desktop test runner provides an empty, disposable directory per
        // suite. Windows known folders ignore XDG_CONFIG_HOME and HOME.
        #[cfg(feature = "isolated-test-config")]
        if let Some(dir) = std::env::var_os("GEODOMDESK_TEST_CONFIG") {
            let root = PathBuf::from(dir);
            assert!(root.is_absolute(), "test config root must be absolute");
            return root.join(p);
        }
        #[cfg(test)]
        {
            // Plain cargo test has no suite directory. Keep parallel tests away
            // from the installed profile and clean up when each test thread ends.
            thread_local! {
                static ROOT: tempfile::TempDir = tempfile::tempdir().expect("test config directory");
            }
            ROOT.with(|dir| dir.path().join(p))
        }
        #[cfg(all(not(test), any(target_os = "android", target_os = "ios")))]
        {
            let mut path: PathBuf = APP_DIR.read().unwrap().clone().into();
            path.push(p);
            return path;
        }
        #[cfg(not(any(test, target_os = "android", target_os = "ios")))]
        {
            #[cfg(not(target_os = "macos"))]
            let org = "".to_owned();
            #[cfg(target_os = "macos")]
            let org = ORG.read().unwrap().clone();
            // /var/root for root
            if let Some(project) =
                directories_next::ProjectDirs::from("", &org, &APP_NAME.read().unwrap())
            {
                let mut path = patch(project.config_dir().to_path_buf());
                path.push(p);
                return path;
            }
            "".into()
        }
    }

    /// Get the log directory path.
    ///
    /// # Security Note
    /// On macOS, this function uses `dirs_next::home_dir()` which reads the `$HOME`
    /// environment variable. On Linux/Android, it uses `Self::get_home()`.
    /// See [`Self::get_home()`] for security considerations regarding `$HOME` usage.
    #[allow(unreachable_code)]
    pub fn log_path() -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            if let Some(path) = dirs_next::home_dir().as_mut() {
                path.push(format!("Library/Logs/{}", *APP_NAME.read().unwrap()));
                return path.clone();
            }
        }
        #[cfg(target_os = "linux")]
        {
            let mut path = Self::get_home();
            path.push(format!(".local/share/logs/{}", *APP_NAME.read().unwrap()));
            std::fs::create_dir_all(&path).ok();
            return path;
        }
        #[cfg(target_os = "android")]
        {
            let mut path = Self::get_home();
            path.push(format!("{}/Logs", *APP_NAME.read().unwrap()));
            std::fs::create_dir_all(&path).ok();
            return path;
        }
        if let Some(path) = Self::path("").parent() {
            let mut path: PathBuf = path.into();
            path.push("log");
            return path;
        }
        "".into()
    }

    pub fn ipc_path(postfix: &str) -> String {
        #[cfg(windows)]
        {
            // \\ServerName\pipe\PipeName
            // where ServerName is either the name of a remote computer or a period, to specify the local computer.
            // https://docs.microsoft.com/en-us/windows/win32/ipc/pipe-names
            format!(
                "\\\\.\\pipe\\{}\\query{}",
                *APP_NAME.read().unwrap(),
                postfix
            )
        }
        #[cfg(not(windows))]
        {
            #[cfg(target_os = "android")]
            use std::os::unix::fs::PermissionsExt;
            #[cfg(target_os = "android")]
            let mut path: PathBuf =
                format!("{}/{}", *APP_DIR.read().unwrap(), *APP_NAME.read().unwrap()).into();
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let mut path: PathBuf = {
                let uid = unsafe { libc::geteuid() as u32 };
                ipc_parent_dir_for_uid(uid, postfix).into()
            };
            #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
            let mut path: PathBuf = format!("/tmp/{}", *APP_NAME.read().unwrap()).into();
            // Android stores IPC sockets under app-controlled directories. Create the IPC parent
            // dir and enforce the expected mode here. On other Unix platforms, `ipc_path()` is
            // intentionally side-effect free (no mkdir/chmod); callers should enforce directory and
            // socket permissions at the IPC server boundary.
            #[cfg(target_os = "android")]
            {
                fs::create_dir_all(&path).ok();
                let path_mode = if is_service_ipc_postfix(postfix) {
                    0o0711
                } else {
                    0o0700
                };
                fs::set_permissions(&path, fs::Permissions::from_mode(path_mode)).ok();
            }
            path.push(format!("ipc{postfix}"));
            path.to_str().unwrap_or("").to_owned()
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn ipc_path_for_uid(uid: u32, postfix: &str) -> String {
        let parent = ipc_parent_dir_for_uid(uid, postfix);
        format!("{parent}/ipc{postfix}")
    }

    pub fn icon_path() -> PathBuf {
        let mut path = Self::path("icons");
        if fs::create_dir_all(&path).is_err() {
            path = std::env::temp_dir();
        }
        path
    }

    #[inline]
    pub fn get_any_listen_addr(is_ipv4: bool) -> SocketAddr {
        if is_ipv4 {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
        } else {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
        }
    }

    pub fn get_rendezvous_server() -> String {
        let mut rendezvous_server = EXE_RENDEZVOUS_SERVER.read().unwrap().clone();
        if rendezvous_server.is_empty() {
            rendezvous_server = Self::get_option("custom-rendezvous-server");
        }
        if rendezvous_server.is_empty() {
            rendezvous_server = PROD_RENDEZVOUS_SERVER.read().unwrap().clone();
        }
        if rendezvous_server.is_empty() {
            rendezvous_server = CONFIG2.read().unwrap().rendezvous_server.clone();
        }
        if rendezvous_server.is_empty() {
            rendezvous_server = Self::get_rendezvous_servers()
                .drain(..)
                .next()
                .unwrap_or_default();
        }
        if !rendezvous_server.contains(':') {
            rendezvous_server = format!("{rendezvous_server}:{RENDEZVOUS_PORT}");
        }
        rendezvous_server
    }

    pub fn get_rendezvous_servers() -> Vec<String> {
        let s = EXE_RENDEZVOUS_SERVER.read().unwrap().clone();
        if !s.is_empty() {
            return vec![s];
        }
        let s = Self::get_option("custom-rendezvous-server");
        if !s.is_empty() {
            return vec![s];
        }
        let s = PROD_RENDEZVOUS_SERVER.read().unwrap().clone();
        if !s.is_empty() {
            return vec![s];
        }
        let serial_obsolute = CONFIG2.read().unwrap().serial > SERIAL;
        if serial_obsolute {
            let ss: Vec<String> = Self::get_option("rendezvous-servers")
                .split(',')
                .filter(|x| x.contains('.'))
                .map(|x| x.to_owned())
                .collect();
            if !ss.is_empty() {
                return ss;
            }
        }
        return RENDEZVOUS_SERVERS.iter().map(|x| x.to_string()).collect();
    }

    pub fn reset_online() {
        *ONLINE.lock().unwrap() = Default::default();
    }

    pub fn update_latency(host: &str, latency: i64) {
        ONLINE.lock().unwrap().insert(host.to_owned(), latency);
        let mut host = "".to_owned();
        let mut delay = i64::MAX;
        for (tmp_host, tmp_delay) in ONLINE.lock().unwrap().iter() {
            if tmp_delay > &0 && tmp_delay < &delay {
                delay = *tmp_delay;
                host = tmp_host.to_string();
            }
        }
        if !host.is_empty() {
            let mut config = CONFIG2.write().unwrap();
            if host != config.rendezvous_server {
                log::debug!("Update rendezvous_server in config to {}", host);
                log::debug!("{:?}", *ONLINE.lock().unwrap());
                config.rendezvous_server = host;
                config.store();
            }
        }
    }

    pub fn get_default_id() -> String {
        CONFIG.read().unwrap().default_id.clone()
    }

    pub fn set_id(id: &str) {
        let mut config = CONFIG.write().unwrap();
        if id == config.id {
            return;
        }
        config.id = id.into();
        config.store();
    }

    pub fn set_nat_type(nat_type: i32) {
        let mut config = CONFIG2.write().unwrap();
        if nat_type == config.nat_type {
            return;
        }
        config.nat_type = nat_type;
        config.store();
    }

    pub fn get_nat_type() -> i32 {
        CONFIG2.read().unwrap().nat_type
    }

    pub fn set_serial(serial: i32) {
        let mut config = CONFIG2.write().unwrap();
        if serial == config.serial {
            return;
        }
        config.serial = serial;
        config.store();
    }

    pub fn get_serial() -> i32 {
        std::cmp::max(CONFIG2.read().unwrap().serial, SERIAL)
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn gen_id() -> Option<String> {
        Self::get_auto_id()
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn gen_id() -> Option<String> {
        let hostname_as_id = BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_ALLOW_HOSTNAME_AS_ID)
            .map(|v| option2bool(keys::OPTION_ALLOW_HOSTNAME_AS_ID, v))
            .unwrap_or(false);
        if hostname_as_id {
            match whoami::fallible::hostname() {
                Ok(h) => Some(h.replace(" ", "-")),
                Err(e) => {
                    log::warn!("Failed to get hostname, \"{}\", fallback to auto id", e);
                    Self::get_auto_id()
                }
            }
        } else {
            Self::get_auto_id()
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn desktop_id_from_mac([_, _, a, b, c, d]: [u8; 6]) -> String {
        const RANGE: u32 = 1 << 29;
        let mut id = u32::from_be_bytes([a, b, c, d]) & (RANGE - 1);
        // Preserve every valid legacy ID. Move only short IDs above the old range
        // so that they meet the six-digit minimum without colliding with it.
        if id < 100_000 {
            id += RANGE;
        }
        id.to_string()
    }

    fn get_auto_id() -> Option<String> {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            return Some(
                rand::thread_rng()
                    .gen_range(1_000_000_000..2_000_000_000)
                    .to_string(),
            );
        }

        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            if let Ok(Some(ma)) = mac_address::get_mac_address() {
                let id = Self::desktop_id_from_mac(ma.bytes());
                log::info!("Generated id {}", id);
                Some(id)
            } else {
                None
            }
        }
    }

    pub fn get_auto_password(length: usize) -> String {
        Self::get_auto_password_with_chars(length, CHARS)
    }

    pub fn get_auto_numeric_password(length: usize) -> String {
        Self::get_auto_password_with_chars(length, NUM_CHARS)
    }

    fn get_auto_password_with_chars(length: usize, chars: &[char]) -> String {
        let mut rng = rand::thread_rng();
        (0..length)
            .map(|_| chars[rng.gen::<usize>() % chars.len()])
            .collect()
    }

    pub fn get_key_confirmed() -> bool {
        CONFIG.read().unwrap().key_confirmed
    }

    pub fn set_key_confirmed(v: bool) {
        let mut config = CONFIG.write().unwrap();
        if config.key_confirmed == v {
            return;
        }
        config.key_confirmed = v;
        if !v {
            config.keys_confirmed = Default::default();
        }
        config.store();
    }

    pub fn get_host_key_confirmed(host: &str) -> bool {
        matches!(CONFIG.read().unwrap().keys_confirmed.get(host), Some(true))
    }

    pub fn set_host_key_confirmed(host: &str, v: bool) {
        if Self::get_host_key_confirmed(host) == v {
            return;
        }
        let mut config = CONFIG.write().unwrap();
        config.keys_confirmed.insert(host.to_owned(), v);
        config.store();
    }

    pub fn get_key_pair() -> KeyPair {
        // lock here to make sure no gen_keypair more than once
        // no use of CONFIG directly here to ensure no recursive calling in Config::load because of password dec which calling this function
        let mut lock = KEY_PAIR.lock().unwrap();
        if let Some(p) = lock.as_ref() {
            return p.clone();
        }
        let mut config = Config::load_::<Config>("");
        if config.key_pair.0.is_empty() {
            log::info!("Generated new keypair for id: {}", config.id);
            let (pk, sk) = sign::gen_keypair();
            let key_pair = (sk.0.to_vec(), pk.0.into());
            config.key_pair = key_pair.clone();
            std::thread::spawn(|| {
                let mut config = CONFIG.write().unwrap();
                // Configuration loading may have replaced a copied identity in the meantime.
                if config.key_pair.0.is_empty() {
                    config.key_pair = key_pair;
                    config.store();
                }
            });
        }
        *lock = Some(config.key_pair.clone());
        config.key_pair
    }

    pub fn get_cached_pk() -> Option<Vec<u8>> {
        KEY_PAIR.lock().unwrap().clone().map(|k| k.1)
    }

    /// Get existing key pair without generating a new one.
    /// Returns None if no key pair exists in cache or config file.
    pub fn get_existing_key_pair() -> Option<KeyPair> {
        let mut lock = KEY_PAIR.lock().unwrap();
        if let Some(p) = lock.as_ref() {
            return Some(p.clone());
        }

        // IMPORTANT: this path is called while holding KEY_PAIR lock.
        // Config::load_ must remain a raw conf load/deserialize path and must never
        // call decrypt_* / symmetric_crypt (directly or indirectly), otherwise this
        // can re-enter key loading and deadlock.
        let config = Config::load_::<Config>("");
        if !config.key_pair.0.is_empty() {
            *lock = Some(config.key_pair.clone());
            Some(config.key_pair)
        } else {
            None
        }
    }

    pub fn no_register_device() -> bool {
        BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_REGISTER_DEVICE)
            .map(|v| v == "N")
            .unwrap_or(false)
    }

    pub fn is_disable_change_permanent_password() -> bool {
        BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_DISABLE_CHANGE_PERMANENT_PASSWORD)
            .map(|v| v == "Y")
            .unwrap_or(false)
    }

    pub fn is_disable_change_id() -> bool {
        BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_DISABLE_CHANGE_ID)
            .map(|v| v == "Y")
            .unwrap_or(false)
    }

    pub fn is_disable_unlock_pin() -> bool {
        BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_DISABLE_UNLOCK_PIN)
            .map(|v| v == "Y")
            .unwrap_or(false)
    }

    pub fn get_id() -> String {
        let mut id = CONFIG.read().unwrap().id.clone();
        if id.is_empty() {
            if let Some(tmp) = Config::gen_id() {
                id = tmp;
                Config::set_id(&id);
            }
        }
        id
    }

    pub fn get_id_or(b: String) -> String {
        let a = CONFIG.read().unwrap().id.clone();
        if a.is_empty() {
            b
        } else {
            a
        }
    }

    pub fn get_options() -> HashMap<String, String> {
        let mut res = DEFAULT_SETTINGS.read().unwrap().clone();
        res.extend(CONFIG2.read().unwrap().options.clone());
        res.extend(OVERWRITE_SETTINGS.read().unwrap().clone());
        res
    }

    #[inline]
    fn purify_options(v: &mut HashMap<String, String>) {
        v.retain(|k, v| is_option_can_save(&OVERWRITE_SETTINGS, k, &DEFAULT_SETTINGS, v));
    }

    pub fn set_options(mut v: HashMap<String, String>) {
        Self::purify_options(&mut v);
        let mut config = CONFIG2.write().unwrap();
        if config.options == v {
            return;
        }
        config.options = v;
        config.store();
    }

    /// Replaces the options while keeping each preserved key's stored value or absence.
    pub fn set_options_preserving_keys(
        mut options: HashMap<String, String>,
        preserved_keys: &[&str],
    ) {
        Self::purify_options(&mut options);
        let mut current = CONFIG2.write().unwrap();
        current.preserve_keys(&mut options, preserved_keys);
        if current.options != options {
            current.options = options;
            current.store();
        }
    }

    /// Acknowledge an authentication change only after the host can reload it.
    pub fn try_set_auth_options(
        mut options: HashMap<String, String>,
        preserved_keys: &[&str],
    ) -> Result<()> {
        Self::purify_options(&mut options);
        let mut current = CONFIG2.write().unwrap();
        if current.cli_snapshot {
            return Err(anyhow!(
                "Cannot persist authentication settings from a CLI snapshot"
            ));
        }
        current.preserve_keys(&mut options, preserved_keys);
        // Keep the current on-disk grants, encrypted proxy and unlock settings.
        // A grant revocation may already have been committed by the caller.
        let path = Config2::file();
        let mut stored: Config2 = try_load_path(&path)?;
        stored.options = options;
        Self::store_atomic(path, &stored)?;
        current.options = stored.options;
        Ok(())
    }

    pub fn get_option(k: &str) -> String {
        get_or(
            &OVERWRITE_SETTINGS,
            &CONFIG2.read().unwrap().options,
            &DEFAULT_SETTINGS,
            k,
        )
        .unwrap_or_default()
    }

    pub fn get_bool_option(k: &str) -> bool {
        option2bool(k, &Self::get_option(k))
    }

    pub fn set_option(k: String, v: String) {
        if !is_option_can_save(&OVERWRITE_SETTINGS, &k, &DEFAULT_SETTINGS, &v) {
            let mut config = CONFIG2.write().unwrap();
            if config.options.remove(&k).is_some() {
                config.store();
            }
            return;
        }
        let mut config = CONFIG2.write().unwrap();
        let v2 = if v.is_empty() { None } else { Some(&v) };
        if v2 != config.options.get(&k) {
            if v2.is_none() {
                config.options.remove(&k);
            } else {
                config.options.insert(k, v);
            }
            config.store();
        }
    }

    pub fn update_id() {
        // to-do: how about if one ip register a lot of ids?
        let id = Self::get_id();
        let mut rng = rand::thread_rng();
        let new_id = rng.gen_range(1_000_000_000..2_000_000_000).to_string();
        let mut config = CONFIG.write().unwrap();
        if config.default_id == id {
            config.default_id = new_id.clone();
        }
        config.id = new_id.clone();
        config.store();
        log::info!("id updated from {} to {}", id, new_id);
    }

    /// Sets the local permanent password.
    ///
    /// Returns false if a policy or a storage error prevented the change.
    pub fn set_permanent_password(password: &str) -> bool {
        if Self::is_disable_change_permanent_password() {
            return false;
        }
        let mut current = CONFIG.write().unwrap();
        let mut config = current.clone();
        let stored = if password.is_empty() {
            Some(String::new())
        } else {
            Self::compute_permanent_password_storage_for_update(&mut config, password)
        };
        let Some(stored) = stored else {
            log::error!("Failed to compute permanent password storage; refusing update");
            return false;
        };
        if stored == config.password {
            return true;
        }
        config.password = stored;
        if let Err(err) = config.try_store() {
            log::error!("Failed to save the permanent password change: {err}");
            return false;
        }
        *current = config;
        true
    }

    fn compute_permanent_password_storage_for_update(
        config: &mut Config,
        password: &str,
    ) -> Option<String> {
        // Keep salt stable for user-initiated permanent password updates.
        // Salt should only change when service->user sync updates storage and salt as a pair.
        Self::ensure_permanent_password_salt(config);
        let h1 = compute_permanent_password_h1(password, &config.salt);
        encode_permanent_password_encrypted_storage_from_h1(&h1)
    }

    /// Returns the locally persisted permanent password storage and salt (NOT the hard/preset one).
    ///
    /// This function is side-effect free:
    /// - It does NOT call `get_salt()` (which may auto-generate salt).
    /// - It returns a consistent snapshot under a single lock.
    pub fn get_local_permanent_password_storage_and_salt() -> (String, String) {
        let config = CONFIG.read().unwrap();
        (config.password.clone(), config.salt.clone())
    }

    /// Persist permanent password storage and salt from service->user config sync.
    pub fn set_permanent_password_storage_for_sync(
        storage: &str,
        salt: &str,
    ) -> crate::ResultType<bool> {
        let mut current = CONFIG.write().unwrap();
        let mut next = current.clone();
        if !Self::apply_permanent_password_storage_for_sync(&mut next, storage, salt)? {
            return Ok(false);
        }
        next.try_store()?;
        *current = next;
        Ok(true)
    }

    fn apply_permanent_password_storage_for_sync(
        config: &mut Config,
        storage: &str,
        salt: &str,
    ) -> Result<bool> {
        if storage.is_empty() {
            if config.password.is_empty() && (salt.is_empty() || config.salt == salt) {
                return Ok(false);
            }
            config.password.clear();
            if !salt.is_empty() {
                config.salt = salt.to_owned();
            }
            return Ok(true);
        }
        if salt.is_empty() {
            return Err(anyhow!(
                "Refusing to persist permanent password storage without salt"
            ));
        }
        if decode_permanent_password_h1_from_storage(storage).is_none() {
            log::error!("Rejecting non-current permanent password storage sync payload");
            return Err(anyhow!("Invalid permanent password storage sync payload"));
        }
        if config.password == storage && config.salt == salt {
            return Ok(false);
        }

        config.password = storage.to_owned();
        config.salt = salt.to_owned();
        Ok(true)
    }

    pub fn has_permanent_password() -> bool {
        let (storage, salt) = Self::get_local_permanent_password_storage_and_salt();
        local_permanent_password_storage_is_usable_for_auth(&storage, &salt)
    }

    pub fn get_effective_permanent_password_salt() -> String {
        let (storage, salt) = Self::get_local_permanent_password_storage_and_salt();
        if !storage.is_empty() && !local_permanent_password_storage_is_usable_for_auth(&storage, &salt) {
            return String::new();
        }
        Self::get_salt()
    }

    // This shouldn't happen under normal circumstances because the salt
    // should be automatically generated when migrating to hash storage.
    // Actually, it is better to avoid calling set_salt at all.
    pub fn set_salt(salt: &str) {
        let mut config = CONFIG.write().unwrap();
        if salt == config.salt {
            return;
        }
        if !password_is_empty_or_not_hashed(&config.password) {
            if config.salt.is_empty() {
                log::warn!("Salt is empty but permanent password is hashed and salt is empty");
            } else {
                log::error!("Refusing to set salt because permanent password is hashed");
                return;
            }
        }
        config.salt = salt.into();
        config.store();
    }

    pub fn get_salt() -> String {
        let config = CONFIG.read().unwrap();
        let mut salt = config.salt.clone();
        if salt.is_empty() {
            drop(config);
            salt = Config::get_auto_password(DEFAULT_SALT_LEN);
            Config::set_salt(&salt);
        }
        salt
    }

    pub fn set_socks(socks: Option<Socks5Server>) {
        if OVERWRITE_SETTINGS
            .read()
            .unwrap()
            .contains_key(keys::OPTION_PROXY_URL)
        {
            return;
        }

        let mut config = CONFIG2.write().unwrap();
        if config.socks == socks {
            return;
        }
        if config.socks.is_none() {
            let equal_to_default = |key: &str, value: &str| {
                DEFAULT_SETTINGS
                    .read()
                    .unwrap()
                    .get(key)
                    .map_or(false, |x| *x == value)
            };
            let contains_url = DEFAULT_SETTINGS
                .read()
                .unwrap()
                .get(keys::OPTION_PROXY_URL)
                .is_some();
            let url = equal_to_default(
                keys::OPTION_PROXY_URL,
                &socks.clone().unwrap_or_default().proxy,
            );
            let username = equal_to_default(
                keys::OPTION_PROXY_USERNAME,
                &socks.clone().unwrap_or_default().username,
            );
            let password = equal_to_default(
                keys::OPTION_PROXY_PASSWORD,
                &socks.clone().unwrap_or_default().password,
            );
            if contains_url && url && username && password {
                return;
            }
        }
        config.socks = socks;
        config.store();
    }

    #[inline]
    fn get_socks_from_custom_client_advanced_settings(
        settings: &HashMap<String, String>,
    ) -> Option<Socks5Server> {
        let url = settings.get(keys::OPTION_PROXY_URL)?;
        Some(Socks5Server {
            proxy: url.to_owned(),
            username: settings
                .get(keys::OPTION_PROXY_USERNAME)
                .map(|x| x.to_string())
                .unwrap_or_default(),
            password: settings
                .get(keys::OPTION_PROXY_PASSWORD)
                .map(|x| x.to_string())
                .unwrap_or_default(),
        })
    }

    pub fn get_socks() -> Option<Socks5Server> {
        Self::get_socks_from_custom_client_advanced_settings(&OVERWRITE_SETTINGS.read().unwrap())
            .or(CONFIG2.read().unwrap().socks.clone())
            .or(Self::get_socks_from_custom_client_advanced_settings(
                &DEFAULT_SETTINGS.read().unwrap(),
            ))
    }

    #[inline]
    pub fn is_proxy() -> bool {
        Self::get_network_type() != NetworkType::Direct
    }

    pub fn get_network_type() -> NetworkType {
        if OVERWRITE_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_PROXY_URL)
            .is_some()
        {
            return NetworkType::ProxySocks;
        }
        if CONFIG2.read().unwrap().socks.is_some() {
            return NetworkType::ProxySocks;
        }
        if DEFAULT_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_PROXY_URL)
            .is_some()
        {
            return NetworkType::ProxySocks;
        }
        NetworkType::Direct
    }

    pub fn get_unlock_pin() -> String {
        if Self::is_disable_unlock_pin() {
            return String::new();
        }
        CONFIG2.read().unwrap().unlock_pin.clone()
    }

    pub fn set_unlock_pin(pin: &str) {
        if Self::is_disable_unlock_pin() {
            return;
        }
        let mut config = CONFIG2.write().unwrap();
        if pin == config.unlock_pin {
            return;
        }
        config.unlock_pin = pin.to_string();
        config.store();
    }

    pub fn get() -> Config {
        return CONFIG.read().unwrap().clone();
    }

    pub fn preserve_host_identity(cfg: &mut Config) {
        CONFIG.read().unwrap().copy_host_identity_to(cfg);
    }

    fn copy_host_identity_to(&self, snapshot: &mut Self) {
        snapshot.default_id.clone_from(&self.default_id);
        #[cfg(target_os = "linux")]
        snapshot.device_binding.clone_from(&self.device_binding);
    }

    /// Use the running client's settings for this CLI invocation. An IPC read
    /// must not write a filtered snapshot back to the host's configuration.
    pub fn use_cli_snapshot(mut host: Self, mut options: Config2, local_keys: &[&str]) {
        // Even later updates (e.g. NAT detection or key confirmation) must
        // stay in memory. Peer preferences and account storage are separate.
        host.cli_snapshot = true;
        options.cli_snapshot = true;
        {
            let mut current = CONFIG.write().unwrap();
            current.copy_host_identity_to(&mut host);
            *current = host;
        }
        let mut current = CONFIG2.write().unwrap();
        current.preserve_keys(&mut options.options, local_keys);
        *current = options;
    }

    pub fn set(mut cfg: Config) -> bool {
        let mut lock = CONFIG.write().unwrap();
        // Default identity belongs to the host service, not an empty/unprivileged snapshot.
        if cfg.default_id.is_empty() {
            cfg.default_id = lock.default_id.clone();
        }
        #[cfg(target_os = "linux")]
        if cfg.device_binding.is_empty() {
            cfg.device_binding = lock.device_binding.clone();
        }
        if *lock == cfg {
            return false;
        }
        *lock = cfg;
        lock.store();
        // Drop CONFIG lock before acquiring KEY_PAIR lock to avoid potential deadlock.
        #[cfg(target_os = "macos")]
        let new_key_pair = lock.key_pair.clone();
        drop(lock);
        #[cfg(target_os = "macos")]
        Self::invalidate_key_pair_cache_if_changed(&new_key_pair);
        true
    }

    /// Invalidate KEY_PAIR cache if it differs from the new key_pair.
    /// Use None to invalidate the cache instead of Some(key_pair).
    /// If we use Some with an empty key_pair, get_key_pair() would always return
    /// the empty key_pair from cache without regenerating.
    /// By clearing the cache, get_key_pair() will reload and regenerate if needed.
    #[cfg(target_os = "macos")]
    fn invalidate_key_pair_cache_if_changed(new_key_pair: &KeyPair) {
        let mut key_pair_cache = KEY_PAIR.lock().unwrap();
        if let Some(cached) = key_pair_cache.as_ref() {
            if cached != new_key_pair {
                *key_pair_cache = None;
                log::info!("key pair cache invalidated");
            }
        }
    }

    fn with_extension(path: PathBuf) -> PathBuf {
        let ext = path.extension();
        if let Some(ext) = ext {
            let ext = format!("{}.toml", ext.to_string_lossy());
            path.with_extension(ext)
        } else {
            path.with_extension("toml")
        }
    }
}

const PEERS: &str = "peers";
static PEER_CONFIG_WRITE_LOCK: Mutex<()> = Mutex::new(());

impl PeerConfig {
    /// A settings write also changes the file mtime. Only an authenticated
    /// connection can establish a new visit after a remote deletion.
    pub fn recent_visit(&self) -> u64 {
        self.options
            .get(RECENT_VISITED_AT)
            .and_then(|value| value.parse().ok())
            .unwrap_or_default()
    }

    // Preserve a legacy file's position before an edit changes its mtime.
    // This is never evidence of a connection or a reason to undo a deletion.
    pub fn legacy_order(&self) -> Option<u64> {
        self.options
            .get(LEGACY_ORDER_AT)?
            .parse()
            .ok()
            .filter(|&at| at > 0)
    }

    fn modified_ms(path: &Path) -> Option<u64> {
        let time = path.metadata().ok()?.modified().ok()?;
        Some(time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_millis() as u64)
    }

    fn pin_legacy_order(&mut self, source: &Path) {
        if self.info.platform.is_empty() || self.recent_visit() != 0 || self.legacy_order().is_some() {
            return;
        }
        if let Some(at) = Self::modified_ms(source) {
            self.options.insert(LEGACY_ORDER_AT.into(), at.to_string());
        }
    }

    // A missing key in a newer snapshot can be an explicit clear.
    fn take_options(&mut self, stored: &mut Self, keys: &[&str]) {
        for &key in keys {
            if let Some(value) = stored.options.remove(key) {
                self.options.insert(key.into(), value);
            } else {
                self.options.remove(key);
            }
        }
    }

    pub fn credential_revision(&self) -> Option<u64> {
        self.recent_revision(RECENT_CREDENTIAL_AT)
    }

    fn recent_revision(&self, key: &str) -> Option<u64> {
        let revision = self.options.get(key)?.parse().ok()?;
        // Corrupt metadata must not block subsequent edits with a revision
        // outside the server's five-minute clock-skew window.
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?;
        (revision <= now.as_millis() as u64 + 300_000).then_some(revision)
    }

    pub fn last_modified(id: &str) -> SystemTime {
        std::fs::metadata(Self::path(id))
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    }

    pub fn load(id: &str) -> PeerConfig {
        let scope = Self::scope();
        Self::load_scoped(id, scope)
    }

    fn load_scoped(id: &str, scope: Option<String>) -> PeerConfig {
        let path = Self::scoped_path(id, scope.as_deref());
        Self::load_file(id, scope, &path)
    }

    /// A damaged profile must never look like an empty password slot during migration.
    /// Skip malformed files, but propagate I/O errors so a later launch can retry.
    pub fn load_for_import(id: &str) -> Result<Option<Self>> {
        let scope = Self::scope();
        let path = Self::scoped_path(id, scope.as_deref());
        let _lock = CONFIG.read().unwrap();
        let mut config = match strict_fields(|| confy::load_path::<Self>(&path)) {
            Ok(peer) => peer,
            Err(error) if malformed_config(&error) => return Ok(None),
            Err(confy::ConfyError::GeneralLoadError(e))
                if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error.into()),
        };
        config.loaded_scope = scope;
        config.decode_fields();
        Ok(Some(config))
    }

    fn decode_fields(&mut self) -> bool {
        let (password, _, mut migrate) =
            decrypt_vec_or_original(&self.password, PASSWORD_ENC_VERSION);
        self.password = password;
        for opt in ["rdp_password", "os-username", "os-password"] {
            if let Some(value) = self.options.get_mut(opt) {
                let (plain, _, update) = decrypt_str_or_original(value, PASSWORD_ENC_VERSION);
                *value = plain;
                migrate |= update;
            }
        }
        // Trust credentials stay in their dedicated store.
        self.trusted_device_v2.clear();
        migrate
    }

    fn load_file(id: &str, scope: Option<String>, path: &Path) -> PeerConfig {
        let _lock = CONFIG.read().unwrap();
        match confy::load_path::<Self>(path) {
            Ok(mut config) => {
                config.loaded_scope = scope;
                if config.decode_fields() {
                    config.store_(id);
                }
                config
            }
            Err(err) => {
                if !matches!(&err, confy::ConfyError::GeneralLoadError(e)
                    if e.kind() == std::io::ErrorKind::NotFound)
                {
                    if matches!(err, confy::ConfyError::BadTomlData(_)) {
                        log::error!("Invalid peer configuration file for '{}'", id);
                    } else {
                        log::error!("Failed to load peer config '{}': {}", id, err);
                    }
                }
                PeerConfig { loaded_scope: scope, ..Default::default() }
            }
        }
    }

    pub fn store(&self, id: &str) {
        let _lock = CONFIG.read().unwrap();
        self.store_(id);
    }

    fn store_(&self, id: &str) {
        if !self.is_current_scope() {
            log::warn!("Skipping peer update after an account switch");
            return;
        }
        let _writer = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let path = Self::scoped_path(id, self.loaded_scope.as_deref());
        let mut config = self.clone();
        // A view setting, alias or ordinary visit updates the file timestamp.
        // Retain the pre-upgrade credential's age before the first such write.
        if !config.password.is_empty() && !config.options.contains_key(RECENT_CREDENTIAL_AT) {
            let previous = Self::modified_ms(&path).unwrap_or_default();
            config.options.insert(RECENT_CREDENTIAL_AT.into(), previous.to_string());
        }
        config.password =
            encrypt_vec_or_original(&config.password, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        for opt in ["rdp_password", "os-username", "os-password"] {
            if let Some(v) = config.options.get_mut(opt) {
                *v = encrypt_str_or_original(v, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN)
            }
        }
        // Ordinary settings snapshots can predate a transfer session or device enrollment.
        config.trusted_device_v2 = match try_load_path_for_store::<Self>(path.clone()) {
            Ok(mut stored) => {
                let visited = stored.recent_visit();
                if visited > config.recent_visit() {
                    config.options.insert(RECENT_VISITED_AT.into(), visited.to_string());
                }
                if config.recent_visit() == 0 {
                    stored.pin_legacy_order(&path);
                    config.take_options(&mut stored, &[LEGACY_ORDER_AT]);
                } else {
                    config.options.remove(LEGACY_ORDER_AT);
                }
                // A window can save its position from a snapshot taken before
                // a rename. Equal revisions still allow a cloud alias update.
                if stored.recent_revision(RECENT_ALIAS_EDIT).unwrap_or_default()
                    > config.recent_revision(RECENT_ALIAS_EDIT).unwrap_or_default()
                {
                    config.take_options(&mut stored, &["alias", RECENT_ALIAS_EDIT]);
                }
                // A delayed settings write must not restore a password that was
                // explicitly forgotten (or replace a newer remembered one).
                let disk = stored.credential_revision();
                let next = self.credential_revision();
                if disk.is_some() && (disk > next
                    || (disk == next && stored.password.is_empty() && !config.password.is_empty()))
                {
                    config.take_options(&mut stored, &[RECENT_CREDENTIAL_AT, RECENT_HASH_EDIT]);
                    config.password = stored.password;
                }
                config.transfer = stored.transfer;
                stored.trusted_device_v2
            },
            Err(err) => {
                crate::throttled_log!(
                    CONFIG_STORE_LOG_INTERVAL,
                    error,
                    "Failed to read peer config '{}'; skipping save: {}",
                    id,
                    err
                );
                return;
            }
        };
        if let Err(err) = store_path(path, config) {
            log::error!("Failed to store config: {}", err);
            return;
        }
        NEW_STORED_PEER_CONFIG.lock().unwrap().insert(id.to_owned());
    }

    /// Only the file-transfer session owns the resume queue. Keep the rest of
    /// the profile in its on-disk form, including encrypted device credentials.
    pub fn store_transfer_jobs(&self, id: &str, jobs: TransferSerde) -> Result<()> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        if !self.is_current_scope() {
            return Ok(());
        }
        let path = self.loaded_path(id);
        if !path.try_exists()? {
            return Ok(());
        }
        let mut stored: Self = try_load_path(&path)?;
        if stored.transfer != jobs {
            stored.pin_legacy_order(&path);
            stored.transfer = jobs;
            store_path(path, stored)?;
        }
        Ok(())
    }

    pub fn get_trusted_device_v2(id: &str) -> crate::ResultType<String> {
        PeerTrustStore::new(id).load()
    }

    pub fn set_trusted_device_v2(
        id: &str,
        value: String,
        info: PeerInfoSerde,
    ) -> crate::ResultType<()> {
        PeerTrustStore::new(id).save(value, info)
    }

    pub fn remove(id: &str) {
        if let Err(err) = Self::try_remove(id) {
            log::warn!("Failed to remove peer profile: {err}");
        }
    }

    pub fn try_remove(id: &str) -> std::io::Result<()> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        match fs::remove_file(Self::path(id)) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    pub fn is_current_scope(&self) -> bool {
        self.loaded_scope == Self::scope()
    }

    /// Pin a multi-file operation to its original device directory.
    pub fn scope() -> Option<String> {
        peer_scope::scope(&LOCAL_CONFIG.read().unwrap().options)
    }

    fn directory(scope: Option<&str>) -> PathBuf {
        let root = Config::path(PEERS);
        match scope {
            Some(key) => root.join(key),
            None => root,
        }
    }

    pub fn path(id: &str) -> PathBuf {
        Self::scoped_path(id, Self::scope().as_deref())
    }

    pub fn loaded_path(&self, id: &str) -> PathBuf {
        Self::scoped_path(id, self.loaded_scope.as_deref())
    }

    fn scoped_path(id: &str, scope: Option<&str>) -> PathBuf {
        peer_file::path(Self::directory(scope), id)
    }

    // Send the first page while the remaining profiles are loading.
    pub const BATCH_LOADING_COUNT: usize = 100;

    pub fn get_vec_id_modified_time_path(
        id_filters: &Option<Vec<String>>,
    ) -> Vec<(String, SystemTime, PathBuf)> {
        let Ok(entries) = Self::directory(Self::scope().as_deref()).read_dir() else {
            return Vec::new();
        };
        let filters = id_filters
            .as_ref()
            .map(|ids| ids.iter().map(String::as_str).collect::<HashSet<_>>());
        let mut paths = entries
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if path.extension()? != "toml" {
                    return None;
                }
                let stem = path.file_stem()?.to_str()?;
                let id = peer_file::id_from_file_stem(stem)?;
                if filters
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(id.as_str()))
                {
                    return None;
                }
                let meta = path.metadata().ok()?;
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                meta.is_file().then_some((id, modified, path))
            })
            .collect::<Vec<_>>();
        paths.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        paths
    }

    #[inline]
    async fn preload_file_async(path: PathBuf) {
        let _ = tokio::fs::File::open(path).await;
    }

    #[tokio::main(flavor = "current_thread")]
    async fn preload_peers_async() {
        let now = std::time::Instant::now();
        let vec_id_modified_time_path = Self::get_vec_id_modified_time_path(&None);
        let total_count = vec_id_modified_time_path.len();
        let mut futs = vec![];
        for (_, _, path) in vec_id_modified_time_path.into_iter() {
            futs.push(Self::preload_file_async(path));
            if futs.len() >= Self::BATCH_LOADING_COUNT {
                let first_load_start = std::time::Instant::now();
                futures::future::join_all(futs).await;
                if first_load_start.elapsed().as_millis() < 10 {
                    // No need to preload the rest if the first load is fast.
                    return;
                }
                futs = vec![];
            }
        }
        if !futs.is_empty() {
            futures::future::join_all(futs).await;
        }
        log::info!(
            "Preload peers done in {:?}, batch_count: {}, total: {}",
            now.elapsed(),
            Self::BATCH_LOADING_COUNT,
            total_count
        );
    }

    // We have to preload all peers in a background thread.
    // Because we find that opening files the first time after the system (Windows) booting will be very slow, up to 200~400ms.
    // The reason is that the Windows has "Microsoft Defender Antivirus Service" running in the background, which will scan the file when it's opened the first time.
    // So we have to preload all peers in a background thread to avoid the delay when opening the file the first time.
    // We can temporarily stop "Microsoft Defender Antivirus Service" or add the fold to the white list, to verify this. But don't do this in the release version.
    pub fn preload_peers() {
        std::thread::spawn(|| {
            Self::preload_peers_async();
        });
    }

    pub fn peers(id_filters: Option<Vec<String>>) -> Vec<(String, SystemTime, PeerConfig)> {
        let vec_id_modified_time_path = Self::get_vec_id_modified_time_path(&id_filters);
        Self::batch_peers(
            &vec_id_modified_time_path,
            0,
            Some(vec_id_modified_time_path.len()),
        )
        .0
    }

    pub fn batch_peers(
        all: &Vec<(String, SystemTime, PathBuf)>,
        from: usize,
        to: Option<usize>,
    ) -> (Vec<(String, SystemTime, PeerConfig)>, usize) {
        if from >= all.len() {
            return (vec![], 0);
        }

        let to = match to {
            Some(to) => to.min(all.len()),
            None => (from + Self::BATCH_LOADING_COUNT).min(all.len()),
        };

        // to <= from is unexpected, but we can just return an empty vec in this case.
        if to <= from {
            return (vec![], from);
        }

        let scope = Self::scope();
        let directory = Self::directory(scope.as_deref());
        let peers: Vec<_> = all[from..to]
            .iter()
            .filter(|(_, _, path)| path.parent() == Some(directory.as_path()))
            .filter_map(|(id, t, path)| {
                // Directory entries already have the precise spelling. Do not scan
                // the full directory again for every named device in a page.
                if path.extension()? != "toml"
                    || peer_file::id_from_file_stem(path.file_stem()?.to_str()?)? != *id
                {
                    return None;
                }
                let peer = Self::load_file(id, scope.clone(), path);
                // An incomplete profile or a temporary read error is not a deletion.
                (!peer.info.platform.is_empty()).then(|| (id.clone(), *t, peer))
            })
            .collect();
        (peers, to)
    }

    pub fn exists(id: &str) -> bool {
        Self::path(id).exists()
    }

    serde_field_string!(
        default_view_style,
        deserialize_view_style,
        UserDefaultConfig::read(keys::OPTION_VIEW_STYLE)
    );
    serde_field_string!(
        default_keyboard_mode,
        deserialize_keyboard_mode,
        if cfg!(any(target_os = "android", target_os = "ios")) {
            // Mobile clients cannot encode physical keyboard events in Legacy mode.
            // The `keyboard-mode` display setting is unsupported on mobile controllers.
            String::new()
        } else {
            UserDefaultConfig::read(keys::OPTION_KEYBOARD_MODE)
        }
    );
    serde_field_string!(
        default_scroll_style,
        deserialize_scroll_style,
        UserDefaultConfig::read(keys::OPTION_SCROLL_STYLE)
    );
    serde_field_string!(
        default_image_quality,
        deserialize_image_quality,
        UserDefaultConfig::read(keys::OPTION_IMAGE_QUALITY)
    );
    serde_field_string!(
        default_reverse_mouse_wheel,
        deserialize_reverse_mouse_wheel,
        UserDefaultConfig::read(keys::OPTION_REVERSE_MOUSE_WHEEL)
    );
    serde_field_string!(
        default_displays_as_individual_windows,
        deserialize_displays_as_individual_windows,
        UserDefaultConfig::read(keys::OPTION_DISPLAYS_AS_INDIVIDUAL_WINDOWS)
    );
    serde_field_string!(
        default_use_all_my_displays_for_the_remote_session,
        deserialize_use_all_my_displays_for_the_remote_session,
        UserDefaultConfig::read(keys::OPTION_USE_ALL_MY_DISPLAYS_FOR_THE_REMOTE_SESSION)
    );

    fn default_custom_image_quality() -> Vec<i32> {
        let f: f64 = UserDefaultConfig::read(keys::OPTION_CUSTOM_IMAGE_QUALITY)
            .parse()
            .unwrap_or(50.0);
        vec![f as _]
    }

    fn deserialize_custom_image_quality<'de, D>(deserializer: D) -> Result<Vec<i32>, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        let v: Vec<i32> = de::Deserialize::deserialize(deserializer)?;
        if v.len() == 1 && v[0] >= 10 && v[0] <= 0xFFF {
            Ok(v)
        } else {
            Ok(Self::default_custom_image_quality())
        }
    }

    fn default_options() -> HashMap<String, String> {
        let mut mp: HashMap<String, String> = Default::default();
        let _ = [
            keys::OPTION_CODEC_PREFERENCE,
            keys::OPTION_CUSTOM_FPS,
            keys::OPTION_ZOOM_CURSOR,
            keys::OPTION_I444,
            keys::OPTION_SWAP_LEFT_RIGHT_MOUSE,
            keys::OPTION_COLLAPSE_TOOLBAR,
        ]
        .map(|key| {
            mp.insert(key.to_owned(), UserDefaultConfig::read(key));
        });
        mp
    }

    fn default_trackpad_speed() -> i32 {
        UserDefaultConfig::read(keys::OPTION_TRACKPAD_SPEED)
            .parse()
            .unwrap_or(100)
    }

    fn deserialize_trackpad_speed<'de, D>(deserializer: D) -> Result<i32, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        let v: i32 = de::Deserialize::deserialize(deserializer)?;
        if v >= 10 && v <= 1000 {
            Ok(v)
        } else {
            Ok(Self::default_trackpad_speed())
        }
    }

    fn default_edge_scroll_edge_thickness() -> i32 {
        UserDefaultConfig::read(keys::OPTION_EDGE_SCROLL_EDGE_THICKNESS)
            .parse()
            .unwrap_or(100)
    }

    fn deserialize_edge_scroll_edge_thickness<'de, D>(deserializer: D) -> Result<i32, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        let v: i32 = de::Deserialize::deserialize(deserializer)?;
        if v >= 20 && v <= 150 {
            Ok(v)
        } else {
            Ok(Self::default_edge_scroll_edge_thickness())
        }
    }
}

serde_field_bool!(
    ShowRemoteCursor,
    "show_remote_cursor",
    default_show_remote_cursor,
    "ShowRemoteCursor::default_show_remote_cursor"
);
serde_field_bool!(
    FollowRemoteCursor,
    "follow_remote_cursor",
    default_follow_remote_cursor,
    "FollowRemoteCursor::default_follow_remote_cursor"
);

serde_field_bool!(
    FollowRemoteWindow,
    "follow_remote_window",
    default_follow_remote_window,
    "FollowRemoteWindow::default_follow_remote_window"
);
serde_field_bool!(
    ShowQualityMonitor,
    "show_quality_monitor",
    default_show_quality_monitor,
    "ShowQualityMonitor::default_show_quality_monitor"
);
serde_field_bool!(
    DisableAudio,
    "disable_audio",
    default_disable_audio,
    "DisableAudio::default_disable_audio"
);
serde_field_bool!(
    EnableFileCopyPaste,
    "enable-file-copy-paste",
    default_enable_file_copy_paste,
    "EnableFileCopyPaste::default_enable_file_copy_paste"
);
serde_field_bool!(
    DisableClipboard,
    "disable_clipboard",
    default_disable_clipboard,
    "DisableClipboard::default_disable_clipboard"
);
serde_field_bool!(
    LockAfterSessionEnd,
    "lock_after_session_end",
    default_lock_after_session_end,
    "LockAfterSessionEnd::default_lock_after_session_end"
);
serde_field_bool!(
    TerminalPersistent,
    "terminal-persistent",
    default_terminal_persistent,
    "TerminalPersistent::default_terminal_persistent"
);
serde_field_bool!(
    PrivacyMode,
    "privacy_mode",
    default_privacy_mode,
    "PrivacyMode::default_privacy_mode"
);

serde_field_bool!(
    AllowSwapKey,
    "allow_swap_key",
    default_allow_swap_key,
    "AllowSwapKey::default_allow_swap_key"
);

serde_field_bool!(
    ViewOnly,
    "view_only",
    default_view_only,
    "ViewOnly::default_view_only"
);

serde_field_bool!(
    ShowMyCursor,
    "show_my_cursor",
    default_show_my_cursor,
    "ShowMyCursor::default_show_my_cursor"
);

serde_field_bool!(
    SyncInitClipboard,
    "sync-init-clipboard",
    default_sync_init_clipboard,
    "SyncInitClipboard::default_sync_init_clipboard"
);

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct LocalConfig {
    #[serde(default, deserialize_with = "deserialize_string")]
    remote_id: String, // latest used one
    #[serde(default, deserialize_with = "deserialize_string")]
    kb_layout_type: String,
    #[serde(default, deserialize_with = "deserialize_size")]
    size: Size,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub fav: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    options: HashMap<String, String>,
    // Various data for flutter ui
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    ui_flutter: HashMap<String, String>,
}

impl LocalConfig {
    fn load() -> LocalConfig {
        Config::load_::<LocalConfig>("_local")
    }

    fn store(&self) {
        Config::store_(self, "_local");
    }

    pub fn get_kb_layout_type() -> String {
        LOCAL_CONFIG.read().unwrap().kb_layout_type.clone()
    }

    pub fn set_kb_layout_type(kb_layout_type: String) {
        let mut config = LOCAL_CONFIG.write().unwrap();
        config.kb_layout_type = kb_layout_type;
        config.store();
    }

    pub fn get_size() -> Size {
        LOCAL_CONFIG.read().unwrap().size
    }

    pub fn set_size(x: i32, y: i32, w: i32, h: i32) {
        let mut config = LOCAL_CONFIG.write().unwrap();
        let size = (x, y, w, h);
        if size == config.size || size.2 < 300 || size.3 < 300 {
            return;
        }
        config.size = size;
        config.store();
    }

    pub fn set_remote_id(remote_id: &str) {
        let mut config = LOCAL_CONFIG.write().unwrap();
        if let Some(scope) = peer_scope::scope(&config.options) {
            let key = format!("last-remote-{scope}");
            if config.options.get(&key).map(String::as_str) != Some(remote_id) {
                config.options.insert(key, remote_id.into());
                config.store();
            }
            return;
        }
        if remote_id == config.remote_id {
            return;
        }
        config.remote_id = remote_id.into();
        config.store();
    }

    pub fn get_remote_id() -> String {
        let config = LOCAL_CONFIG.read().unwrap();
        if let Some(scope) = peer_scope::scope(&config.options) {
            return config.options.get(&format!("last-remote-{scope}")).cloned().unwrap_or_default();
        }
        config.remote_id.clone()
    }

    pub fn set_fav(fav: Vec<String>) {
        let mut lock = LOCAL_CONFIG.write().unwrap();
        if let Some(scope) = peer_scope::scope(&lock.options) {
            let key = format!("favorites-{scope}");
            let value = serde_json::json!(fav).to_string();
            if lock.options.get(&key) != Some(&value) {
                lock.options.insert(key, value);
                lock.store();
            }
            return;
        }
        if lock.fav == fav {
            return;
        }
        lock.fav = fav;
        lock.store();
    }

    pub fn get_fav() -> Vec<String> {
        let config = LOCAL_CONFIG.read().unwrap();
        if let Some(scope) = peer_scope::scope(&config.options) {
            return config.options.get(&format!("favorites-{scope}"))
                .and_then(|value| serde_json::from_str(value).ok())
                .unwrap_or_default();
        }
        config.fav.clone()
    }

    pub fn get_option(k: &str) -> String {
        let [value] = Self::option_snapshot([k]);
        value
    }

    /// Read related local settings without observing half an account switch.
    pub fn option_snapshot<const N: usize>(keys: [&str; N]) -> [String; N] {
        let config = LOCAL_CONFIG.read().unwrap();
        keys.map(|key| {
            get_or(&OVERWRITE_LOCAL_SETTINGS, &config.options, &DEFAULT_LOCAL_SETTINGS, key)
                .unwrap_or_default()
        })
    }

    // Usually get_option should be used.
    pub fn get_option_from_file(k: &str) -> String {
        get_or(
            &OVERWRITE_LOCAL_SETTINGS,
            &Self::load().options,
            &DEFAULT_LOCAL_SETTINGS,
            k,
        )
        .unwrap_or_default()
    }

    pub fn get_bool_option(k: &str) -> bool {
        option2bool(k, &Self::get_option(k))
    }

    pub fn set_option(k: String, v: String) {
        let account_change = matches!(k.as_str(), "user_info" | "access_token");
        if !is_option_can_save(&OVERWRITE_LOCAL_SETTINGS, &k, &DEFAULT_LOCAL_SETTINGS, &v) {
            let mut config = LOCAL_CONFIG.write().unwrap();
            if account_change {
                peer_scope::bind_owner(&mut config.options);
            } else if k == peer_scope::PREVIOUS {
                peer_scope::switch_recent_owner(&mut config.options, "");
            }
            if config.options.remove(&k).is_some() {
                config.store();
            }
            return;
        }
        let mut config = LOCAL_CONFIG.write().unwrap();
        // The custom client will explictly set "default" as the default language.
        let is_custom_client_default_lang = k == keys::OPTION_LANGUAGE && v == "default";
        if is_custom_client_default_lang {
            config.options.insert(k, "".to_owned());
            config.store();
            return;
        }
        let v2 = if v.is_empty() { None } else { Some(&v) };
        if v2 != config.options.get(&k) {
            if account_change {
                peer_scope::bind_owner(&mut config.options);
            } else if k == peer_scope::PREVIOUS {
                peer_scope::switch_recent_owner(&mut config.options, &v);
            }
            if v2.is_none() {
                config.options.remove(&k);
            } else {
                config.options.insert(k, v);
                if account_change {
                    peer_scope::bind_owner(&mut config.options);
                }
            }
            config.store();
        }
    }

    pub fn get_flutter_option(k: &str) -> String {
        get_or(
            &OVERWRITE_LOCAL_SETTINGS,
            &LOCAL_CONFIG.read().unwrap().ui_flutter,
            &DEFAULT_LOCAL_SETTINGS,
            k,
        )
        .unwrap_or_default()
    }

    pub fn set_flutter_option(k: String, v: String) {
        let mut config = LOCAL_CONFIG.write().unwrap();
        let v2 = if v.is_empty() { None } else { Some(&v) };
        if v2 != config.ui_flutter.get(&k) {
            if v2.is_none() {
                config.ui_flutter.remove(&k);
            } else {
                config.ui_flutter.insert(k, v);
            }
            config.store();
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct DiscoveryPeer {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub username: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub hostname: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub platform: String,
    #[serde(default, deserialize_with = "deserialize_bool")]
    pub online: bool,
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    pub ip_mac: HashMap<String, String>,
}

impl DiscoveryPeer {
    pub fn is_same_peer(&self, other: &DiscoveryPeer) -> bool {
        self.id == other.id && self.username == other.username
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct LanPeers {
    #[serde(default, deserialize_with = "deserialize_vec_discoverypeer")]
    pub peers: Vec<DiscoveryPeer>,
}

impl LanPeers {
    pub fn load() -> LanPeers {
        let _lock = CONFIG.read().unwrap();
        match confy::load_path(Config::file_("_lan_peers")) {
            Ok(peers) => peers,
            Err(err) => {
                log::error!("Failed to load lan peers: {}", err);
                Default::default()
            }
        }
    }

    pub fn store(peers: &[DiscoveryPeer]) {
        let f = LanPeers {
            peers: peers.to_owned(),
        };
        if let Err(err) = store_path(Config::file_("_lan_peers"), f) {
            log::error!("Failed to store lan peers: {}", err);
        }
    }

    pub fn modify_time() -> crate::ResultType<u64> {
        let p = Config::file_("_lan_peers");
        Ok(fs::metadata(p)?
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_millis() as _)
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct UserDefaultConfig {
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    options: HashMap<String, String>,
}

impl UserDefaultConfig {
    fn read(key: &str) -> String {
        let mut cfg = USER_DEFAULT_CONFIG.write().unwrap();
        // we do so, because default config may changed in another process, but we don't sync it
        // but no need to read every time, give a small interval to avoid too many redundant read waste
        if cfg.1.elapsed() > Duration::from_secs(1) {
            *cfg = (Self::load(), Instant::now());
        }
        cfg.0.get(key)
    }

    pub fn load() -> UserDefaultConfig {
        Config::load_::<UserDefaultConfig>("_default")
    }

    #[inline]
    fn store(&self) {
        Config::store_(self, "_default");
    }

    pub fn get(&self, key: &str) -> String {
        match key {
            #[cfg(any(target_os = "android", target_os = "ios"))]
            keys::OPTION_VIEW_STYLE => self.get_string(key, "adaptive", vec!["original"]),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            keys::OPTION_VIEW_STYLE => self.get_string(key, "original", vec!["adaptive"]),
            keys::OPTION_KEYBOARD_MODE => {
                self.get_string(key, "map", vec!["legacy", "translate"])
            }
            keys::OPTION_SCROLL_STYLE => {
                self.get_string(key, "scrollauto", vec!["scrolledge", "scrollbar"])
            }
            keys::OPTION_IMAGE_QUALITY => {
                self.get_string(key, "balanced", vec!["best", "low", "custom"])
            }
            keys::OPTION_CODEC_PREFERENCE => {
                self.get_string(key, "auto", vec!["vp8", "vp9", "av1", "h264", "h265"])
            }
            keys::OPTION_CUSTOM_IMAGE_QUALITY => self.get_num_string(key, 50.0, 10.0, 0xFFF as f64),
            keys::OPTION_CUSTOM_FPS => self.get_num_string(key, 30.0, 5.0, 120.0),
            keys::OPTION_ENABLE_FILE_COPY_PASTE => self.get_string(key, "Y", vec!["", "N"]),
            keys::OPTION_EDGE_SCROLL_EDGE_THICKNESS => self.get_num_string(key, 100, 20, 150),
            keys::OPTION_TRACKPAD_SPEED => self.get_num_string(key, 100, 10, 1000),
            _ => self
                .get_after(key)
                .map(|v| v.to_string())
                .unwrap_or_default(),
        }
    }

    pub fn set(&mut self, key: String, value: String) {
        if !is_option_can_save(
            &OVERWRITE_DISPLAY_SETTINGS,
            &key,
            &DEFAULT_DISPLAY_SETTINGS,
            &value,
        ) {
            if self.options.remove(&key).is_some() {
                self.store();
            }
            return;
        }
        if value.is_empty() {
            self.options.remove(&key);
        } else {
            self.options.insert(key, value);
        }
        self.store();
    }

    #[inline]
    fn get_string(&self, key: &str, default: &str, others: Vec<&str>) -> String {
        match self.get_after(key) {
            Some(option) => {
                if others.contains(&option.as_str()) {
                    option.to_owned()
                } else {
                    default.to_owned()
                }
            }
            None => default.to_owned(),
        }
    }

    #[inline]
    fn get_num_string<T>(&self, key: &str, default: T, min: T, max: T) -> String
    where
        T: ToString + std::str::FromStr + std::cmp::PartialOrd + std::marker::Copy,
    {
        match self.get_after(key) {
            Some(option) => {
                let v: T = option.parse().unwrap_or(default);
                if v >= min && v <= max {
                    v.to_string()
                } else {
                    default.to_string()
                }
            }
            None => default.to_string(),
        }
    }

    fn get_after(&self, k: &str) -> Option<String> {
        get_or(
            &OVERWRITE_DISPLAY_SETTINGS,
            &self.options,
            &DEFAULT_DISPLAY_SETTINGS,
            k,
        )
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct AbPeer {
    #[serde(default, deserialize_with = "deserialize_string", skip_serializing_if = "String::is_empty")]
    pub geodom_recent: String,
    #[serde(default)]
    pub geodom_recent_hash_present: bool,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub hash: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub username: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub hostname: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub platform: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub alias: String,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub tags: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct AbEntry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub guid: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_vec_abpeer")]
    pub peers: Vec<AbPeer>,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub tags: Vec<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub tag_colors: String,
}

impl AbEntry {
    pub fn personal(&self) -> bool {
        self.name == "My address book" || self.name == "Legacy address book"
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Ab {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub access_token: String,
    #[serde(default, deserialize_with = "deserialize_vec_abentry")]
    pub ab_entries: Vec<AbEntry>,
}

impl Ab {
    pub fn path() -> PathBuf {
        let filename = format!("{}_ab", APP_NAME.read().unwrap().clone());
        Config::path(filename)
    }

    pub fn recent_path() -> PathBuf {
        let filename = format!("{}_recent", APP_NAME.read().unwrap().clone());
        Config::path(filename)
    }

    fn store_encrypted_atomic(path: PathBuf, json: &str, label: &str) -> Result<()> {
        // A highly compressible snapshot can fit on disk but exceed the reader's limit.
        if json.len() > crate::compress::MAX_DECOMPRESSED_SIZE {
            return Err(anyhow!("{label} cache exceeds decompression limit"));
        }
        let data = compress(json.as_bytes());
        let max_len = 64 * 1024 * 1024;
        if data.is_empty() || data.len() > max_len {
            return Err(anyhow!(
                "invalid compressed {label} cache size: {}",
                data.len()
            ));
        }
        let data =
            symmetric_crypt(&data, true).map_err(|_| anyhow!("failed to encrypt {label} cache"))?;
        let temporary = path.with_extension(format!(
            "tmp-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let result = (|| -> std::io::Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            let written = file.write_all(&data).and_then(|_| file.sync_all());
            drop(file);
            let committed = written.and_then(|_| {
                for attempt in 0..3 {
                    match fs::rename(&temporary, &path) {
                        Ok(()) => return Ok(()),
                        Err(error) => {
                            if !cfg!(windows) || attempt == 2 {
                                return Err(error);
                            }
                            std::thread::sleep(std::time::Duration::from_millis(25));
                        }
                    }
                }
                unreachable!()
            });
            if committed.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            committed
        })();
        result?;
        Ok(())
    }

    pub fn store_recent(json: String) -> Result<()> {
        let path = Self::recent_path();
        if json.is_empty() {
            return match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err.into()),
            };
        }
        Self::store_encrypted_atomic(path, &json, "recent")
    }

    pub fn load_recent() -> String {
        if let Ok(mut file) = std::fs::File::open(Self::recent_path()) {
            let mut data = vec![];
            if file.read_to_end(&mut data).is_ok() {
                if let Ok(data) = symmetric_crypt(&data, false) {
                    let data = decompress(&data);
                    return String::from_utf8_lossy(&data).into_owned();
                }
            }
        }
        String::new()
    }

    pub fn store(json: String) {
        if let Err(err) = Self::store_encrypted_atomic(Self::path(), &json, "address book") {
            log::error!("Failed to store address book cache: {err}");
        }
    }

    pub fn load() -> Ab {
        if let Ok(mut file) = std::fs::File::open(Self::path()) {
            let mut data = vec![];
            if file.read_to_end(&mut data).is_ok() {
                if let Ok(data) = symmetric_crypt(&data, false) {
                    let data = decompress(&data);
                    if let Ok(ab) = serde_json::from_str::<Ab>(&String::from_utf8_lossy(&data)) {
                        return ab;
                    }
                }
            }
        };
        Ab::default()
    }

    pub fn remove() {
        std::fs::remove_file(Self::path()).ok();
    }
}

// Tolerate a mismatched field type only when reading the installed profile.
macro_rules! deserialize_default {
    ($func_name:ident, $return_type:ty) => {
        fn $func_name<'de, D>(deserializer: D) -> Result<$return_type, D::Error>
        where
            D: de::Deserializer<'de>,
        {
            match de::Deserialize::deserialize(deserializer) {
                Err(_) if !STRICT_CONFIG_IMPORT.get() => Ok(Default::default()),
                result => result,
            }
        }
    };
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct GroupPeer {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub username: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub hostname: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub platform: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub login_name: String,
    #[serde(default, deserialize_with = "deserialize_string", skip_serializing_if = "String::is_empty")]
    pub device_group_name: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct GroupUser {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub name: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub display_name: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct DeviceGroup {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub name: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Group {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub access_token: String,
    #[serde(default, deserialize_with = "deserialize_vec_groupuser")]
    pub users: Vec<GroupUser>,
    #[serde(default, deserialize_with = "deserialize_vec_grouppeer")]
    pub peers: Vec<GroupPeer>,
    #[serde(default, deserialize_with = "deserialize_vec_devicegroup")]
    pub device_groups: Vec<DeviceGroup>,
}

impl Group {
    fn path() -> PathBuf {
        let filename = format!("{}_group", APP_NAME.read().unwrap().clone());
        Config::path(filename)
    }

    pub fn store(json: String) {
        if let Err(err) = Ab::store_encrypted_atomic(Self::path(), &json, "group") {
            log::error!("Failed to store group cache: {err}");
        }
    }

    pub fn load() -> Self {
        if let Ok(mut file) = std::fs::File::open(Self::path()) {
            let mut data = vec![];
            if file.read_to_end(&mut data).is_ok() {
                if let Ok(data) = symmetric_crypt(&data, false) {
                    let data = decompress(&data);
                    if let Ok(group) = serde_json::from_str::<Self>(&String::from_utf8_lossy(&data))
                    {
                        return group;
                    }
                }
            }
        };
        // A transient read/decryption failure must not erase a prior snapshot.
        Self::default()
    }

    pub fn remove() {
        std::fs::remove_file(Self::path()).ok();
    }
}

deserialize_default!(deserialize_string, String);
deserialize_default!(deserialize_bool, bool);
deserialize_default!(deserialize_i32, i32);
deserialize_default!(deserialize_vec_u8, Vec<u8>);
deserialize_default!(deserialize_vec_string, Vec<String>);
deserialize_default!(deserialize_vec_i32_string_i32, Vec<(i32, String, i32)>);
deserialize_default!(deserialize_vec_discoverypeer, Vec<DiscoveryPeer>);
deserialize_default!(deserialize_vec_abpeer, Vec<AbPeer>);
deserialize_default!(deserialize_vec_abentry, Vec<AbEntry>);
deserialize_default!(deserialize_vec_groupuser, Vec<GroupUser>);
deserialize_default!(deserialize_vec_grouppeer, Vec<GroupPeer>);
deserialize_default!(deserialize_vec_devicegroup, Vec<DeviceGroup>);
deserialize_default!(deserialize_keypair, KeyPair);
deserialize_default!(deserialize_size, Size);
deserialize_default!(deserialize_hashmap_string_string, HashMap<String, String>);
deserialize_default!(deserialize_hashmap_string_bool,  HashMap<String, bool>);
deserialize_default!(deserialize_hashmap_resolutions, HashMap<String, Resolution>);

#[inline]
fn get_or(
    a: &RwLock<HashMap<String, String>>,
    b: &HashMap<String, String>,
    c: &RwLock<HashMap<String, String>>,
    k: &str,
) -> Option<String> {
    a.read()
        .unwrap()
        .get(k)
        .or(b.get(k))
        .or(c.read().unwrap().get(k))
        .cloned()
}

#[inline]
fn is_option_can_save(
    overwrite: &RwLock<HashMap<String, String>>,
    k: &str,
    defaults: &RwLock<HashMap<String, String>>,
    v: &str,
) -> bool {
    if overwrite.read().unwrap().contains_key(k)
        || defaults.read().unwrap().get(k).map_or(false, |x| x == v)
    {
        return false;
    }
    true
}

#[inline]
pub fn is_incoming_only() -> bool {
    HARD_SETTINGS
        .read()
        .unwrap()
        .get("conn-type")
        .map_or(false, |x| x == ("incoming"))
}

#[inline]
pub fn is_outgoing_only() -> bool {
    HARD_SETTINGS
        .read()
        .unwrap()
        .get("conn-type")
        .map_or(false, |x| x == ("outgoing"))
}

#[inline]
fn is_some_hard_opton(name: &str) -> bool {
    HARD_SETTINGS
        .read()
        .unwrap()
        .get(name)
        .map_or(false, |x| x == ("Y"))
}

#[inline]
pub fn is_disable_tcp_listen() -> bool {
    is_some_hard_opton("disable-tcp-listen")
}

#[inline]
pub fn is_disable_settings() -> bool {
    is_some_hard_opton("disable-settings")
}

#[inline]
pub fn is_disable_ab() -> bool {
    is_some_hard_opton("disable-ab")
}

#[inline]
pub fn is_disable_account() -> bool {
    is_some_hard_opton("disable-account")
}

#[inline]
pub fn is_disable_installation() -> bool {
    is_some_hard_opton("disable-installation")
}

// This function must be kept the same as the one in flutter and sciter code.
// flutter: flutter/lib/common.dart -> option2bool()
// sciter: Does not have the function, but it should be kept the same.
pub fn option2bool(option: &str, value: &str) -> bool {
    if option.starts_with("enable-") {
        value != "N"
    } else if option.starts_with("allow-")
        || option == "stop-service"
        || option == keys::OPTION_DIRECT_SERVER
        || option == "force-always-relay"
    {
        value == "Y"
    } else {
        value != "N"
    }
}

pub fn use_ws() -> bool {
    let option = keys::OPTION_ALLOW_WEBSOCKET;
    option2bool(option, &Config::get_option(option))
}

pub fn allow_insecure_tls_fallback() -> bool {
    let option = keys::OPTION_ALLOW_INSECURE_TLS_FALLBACK;
    option2bool(option, &Config::get_option(option))
}

pub mod keys {
    // Only the keys hbb_common itself references.
    pub const OPTION_COLLAPSE_TOOLBAR: &str = "collapse_toolbar";
    pub const OPTION_ZOOM_CURSOR: &str = "zoom-cursor";
    pub const OPTION_ENABLE_FILE_COPY_PASTE: &str = "enable-file-copy-paste";
    pub const OPTION_I444: &str = "i444";
    pub const OPTION_REVERSE_MOUSE_WHEEL: &str = "reverse_mouse_wheel";
    pub const OPTION_SWAP_LEFT_RIGHT_MOUSE: &str = "swap-left-right-mouse";
    pub const OPTION_DISPLAYS_AS_INDIVIDUAL_WINDOWS: &str = "displays_as_individual_windows";
    pub const OPTION_USE_ALL_MY_DISPLAYS_FOR_THE_REMOTE_SESSION: &str =
        "use_all_my_displays_for_the_remote_session";
    pub const OPTION_VIEW_STYLE: &str = "view_style";
    pub const OPTION_KEYBOARD_MODE: &str = "keyboard_mode";
    pub const OPTION_SCROLL_STYLE: &str = "scroll_style";
    pub const OPTION_EDGE_SCROLL_EDGE_THICKNESS: &str = "edge-scroll-edge-thickness";
    pub const OPTION_IMAGE_QUALITY: &str = "image_quality";
    pub const OPTION_CUSTOM_IMAGE_QUALITY: &str = "custom_image_quality";
    pub const OPTION_CUSTOM_FPS: &str = "custom-fps";
    pub const OPTION_CODEC_PREFERENCE: &str = "codec-preference";
    pub const OPTION_LANGUAGE: &str = "lang";
    pub const OPTION_ALLOW_NUMERNIC_ONE_TIME_PASSWORD: &str = "allow-numeric-one-time-password";
    pub const OPTION_DIRECT_SERVER: &str = "direct-server";
    pub const OPTION_ALLOW_WEBSOCKET: &str = "allow-websocket";
    pub const OPTION_WEBSOCKET_PORT: &str = "websocket-port";
    pub const OPTION_TRACKPAD_SPEED: &str = "trackpad-speed";
    pub const OPTION_REGISTER_DEVICE: &str = "register-device";
    pub const OPTION_RELAY_SERVER: &str = "relay-server";
    pub const OPTION_ICE_SERVERS: &str = "ice-servers";
    pub const OPTION_ALLOW_INSECURE_TLS_FALLBACK: &str = "allow-insecure-tls-fallback";
    pub const OPTION_ALLOW_WEBRTC_CC: &str = "allow-webrtc-congestion-control";
    pub const OPTION_ALLOW_HOSTNAME_AS_ID: &str = "allow-hostname-as-id";
    pub const OPTION_DISABLE_CHANGE_PERMANENT_PASSWORD: &str = "disable-change-permanent-password";
    pub const OPTION_DISABLE_CHANGE_ID: &str = "disable-change-id";
    pub const OPTION_DISABLE_UNLOCK_PIN: &str = "disable-unlock-pin";

    // proxy settings
    // The following options are not real keys, they are just used for custom client advanced settings.
    // The real keys are in Config2::socks.
    pub const OPTION_PROXY_URL: &str = "proxy-url";
    pub const OPTION_PROXY_USERNAME: &str = "proxy-username";
    pub const OPTION_PROXY_PASSWORD: &str = "proxy-password";
}

pub fn common_load<
    T: serde::Serialize + serde::de::DeserializeOwned + Default + std::fmt::Debug,
>(
    suffix: &str,
) -> T {
    Config::load_::<T>(suffix)
}

pub fn common_store<T: serde::Serialize>(config: &T, suffix: &str) {
    Config::store_(config, suffix);
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Status {
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    values: HashMap<String, String>,
}

impl Status {
    fn load() -> Status {
        Config::load_::<Status>("_status")
    }

    fn store(&self) {
        Config::store_(self, "_status");
    }

    pub fn get(k: &str) -> String {
        STATUS
            .read()
            .unwrap()
            .values
            .get(k)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set(k: &str, v: String) {
        if Self::get(k) == v {
            return;
        }

        let mut st = STATUS.write().unwrap();
        st.values.insert(k.to_owned(), v);
        st.store();
    }
}

#[cfg(test)]
mod tests {
    use super::{permanent_password::PERMANENT_PASSWORD_ENC_VERSION, *};
    use sodiumoxide::base64;

    static CONFIG_STATE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn desktop_auto_ids_preserve_valid_numbers_and_avoid_short_ids() {
        use crate::geodomdesk_id_policy::{default_id, is_numeric_id};
        let generate = |suffix: u32| {
            let [a, b, c, d] = suffix.to_be_bytes();
            Config::desktop_id_from_mac([0x02, 0x01, a, b, c, d])
        };
        for value in [100_000, 123_456_789, 0x1fff_ffff] {
            assert_eq!(generate(value), value.to_string());
            assert_eq!(generate(value | 0xe000_0000), value.to_string());
        }
        for value in [0, 1, 99_999] {
            let id = generate(value);
            assert!(is_numeric_id(&id));
            assert_eq!(id, (value + (1 << 29)).to_string());
            assert_eq!(default_id(&id, "", || None), id);
            assert_eq!(default_id(&id, "7654321", || None), "7654321");
        }
    }

    #[test]
    fn unit_test_profiles_use_the_runner_or_disposable_storage() {
        #[cfg(feature = "isolated-test-config")]
        if let Some(root) = std::env::var_os("GEODOMDESK_TEST_CONFIG") {
            assert_eq!(Config::path("peers"), PathBuf::from(root).join("peers"));
            return;
        }

        let current = Config::file();
        let other = std::thread::spawn(move || {
            let file = Config::file();
            assert_ne!(current, file);
            assert!(PeerConfig::path("fixture").starts_with(file.parent().unwrap()));
            fs::write(&file, b"test").unwrap();
            assert_eq!(fs::read(&file).unwrap(), b"test");
            file
        })
        .join()
        .unwrap();
        assert!(!other.parent().unwrap().exists());
    }

    // Exercise the actual import path and stop at the selected rename boundary.
    thread_local! {
        pub(super) static AFTER_PUBLISH: std::cell::Cell<Option<fn(&Path, &Path)>> =
            const { std::cell::Cell::new(None) };
        pub(super) static BEFORE_IDENTITY_RENAME: std::cell::Cell<Option<fn()>> =
            const { std::cell::Cell::new(None) };
        pub(super) static BEFORE_SETTINGS_RENAME: std::cell::Cell<Option<Box<dyn FnOnce(&Path)>>> =
            const { std::cell::Cell::new(None) };
    }

    fn import_fixture(root: &Path, fault: impl FnOnce(&Path) + 'static) -> Result<()> {
        let source = root.join("backup").join("Desk.toml");
        let companion = source.with_file_name("Desk2.toml");
        fs::create_dir_all(source.parent().unwrap())?;
        fs::write(&source, "id = 'incoming'\nkey_pair = [[3], [4]]")?;
        fs::write(&companion, "[options]\nlanguage = 'en'")?;
        let newer = SystemTime::now() + Duration::from_secs(60);
        for file in [&source, &companion] {
            fs::OpenOptions::new()
                .write(true)
                .open(file)?
                .set_modified(newer)?;
        }
        BEFORE_SETTINGS_RENAME.set(Some(Box::new(fault)));
        let result = Config::import_files(
            &source,
            root.join("Desk.toml"),
            root.join("Desk2.toml"),
            newer + Duration::from_secs(60),
        );
        BEFORE_SETTINGS_RENAME.set(None);
        result
    }

    #[test]
    fn import_second_failure_restores_identity_and_allows_retry() {
        for (existing, copy_previous) in [(false, false), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("Desk.toml");
            let settings = dir.path().join("Desk2.toml");
            let old = b"id = 'original'\nkey_pair = [[1], [2]]";
            if existing {
                fs::write(&target, old).unwrap();
            }
            if copy_previous {
                BEFORE_IDENTITY_RENAME.set(Some(|| {}));
            }
            // An incompatible destination makes the real rename fail.
            let error =
                import_fixture(dir.path(), |path| fs::create_dir(path).unwrap()).unwrap_err();
            assert!(error.downcast_ref::<std::io::Error>().is_some());
            assert!(settings.is_dir());
            if existing {
                assert_eq!(fs::read(&target).unwrap(), old);
            } else {
                assert!(!target.exists());
            }
            fs::remove_dir(&settings).unwrap();
            import_fixture(dir.path(), |_| {}).unwrap();
            assert_eq!(try_load_path::<Config>(&target).unwrap().id, "incoming");
            assert_eq!(
                try_load_path::<Config2>(&settings).unwrap().options["language"],
                "en"
            );
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        }
    }

    const IMPORT_CHILD: &str = "GEODOMDESK_TEST_EXIT_AFTER_IDENTITY";

    fn interrupt_import(root: &Path, copy_previous: bool) {
        fs::write(root.join("Desk.toml"), "id = 'previous'").unwrap();
        fs::write(root.join("Desk2.toml"), "[options]\nlanguage = 'es'").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::tests::import_recovers_after_process_exit_without_source",
            ])
            .env(IMPORT_CHILD, root)
            .env(
                "GEODOMDESK_TEST_COPY_IDENTITY",
                if copy_previous { "1" } else { "0" },
            )
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(42));
        let backup = root.join("backup");
        for name in ["Desk.toml", "Desk2.toml"] {
            fs::remove_file(backup.join(name)).unwrap();
        }
        fs::remove_dir(backup).unwrap();
    }

    #[test]
    fn import_recovers_after_process_exit_without_source() {
        if let Some(path) = std::env::var_os(IMPORT_CHILD) {
            // Terminate at a real replacement boundary without running destructors.
            if std::env::var("GEODOMDESK_TEST_COPY_IDENTITY").as_deref() == Ok("1") {
                BEFORE_IDENTITY_RENAME.set(Some(|| std::process::exit(42)));
            }
            import_fixture(Path::new(&path), |_| std::process::exit(42)).unwrap();
            panic!("did not reach second replacement");
        }
        for (before_replace, completed) in [(false, false), (true, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            interrupt_import(dir.path(), before_replace);
            let target = dir.path().join("Desk.toml");
            let settings = dir.path().join("Desk2.toml");
            if before_replace {
                assert_eq!(try_load_path::<Config>(&target).unwrap().id, "previous");
            } else {
                assert_eq!(try_load_path::<Config>(&target).unwrap().id, "incoming");
            }
            assert_eq!(
                try_load_path::<Config2>(&settings).unwrap().options["language"],
                "es"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let staged = dir.path().join("Desk.toml.import-v1");
                assert_eq!(
                    fs::metadata(&staged).unwrap().permissions().mode() & 0o777,
                    0o700
                );
                assert_eq!(
                    fs::metadata(staged.join("Desk2.toml"))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o600
                );
            }
            if completed {
                // Both replacements succeeded, but the journal was not yet cleaned up.
                fs::rename(dir.path().join("Desk.toml.import-v1/Desk2.toml"), &settings).unwrap();
            }
            for _ in 0..2 {
                Config::recover_import(&target, &settings).unwrap();
                assert_eq!(try_load_path::<Config>(&target).unwrap().id, "incoming");
                assert_eq!(
                    try_load_path::<Config2>(&settings).unwrap().options["language"],
                    "en"
                );
                assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
            }
        }
    }

    #[test]
    fn import_recovery_respects_external_edits_and_unrelated_files() {
        for (edit_identity, before_replace) in [(true, false), (false, false), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            interrupt_import(dir.path(), before_replace);
            let target = dir.path().join("Desk.toml");
            let settings = dir.path().join("Desk2.toml");
            let changed = if edit_identity { &target } else { &settings };
            fs::write(changed, "# newer external file").unwrap();
            let neighbor = dir.path().join("Desk.toml.import-v1").join("other");
            fs::write(&neighbor, "unrelated").unwrap();
            Config::recover_import(&target, &settings).unwrap();
            assert_eq!(
                fs::read_to_string(changed).unwrap(),
                "# newer external file"
            );
            assert_eq!(fs::read_to_string(neighbor).unwrap(), "unrelated");
            if edit_identity {
                assert_eq!(
                    try_load_path::<Config2>(&settings).unwrap().options["language"],
                    "es"
                );
            } else {
                assert_eq!(try_load_path::<Config>(&target).unwrap().id, "previous");
            }
        }
    }

    #[test]
    fn missing_journal_never_leaves_a_gap_for_identity_regeneration() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        interrupt_import(root, true);
        fs::remove_file(root.join("Desk.toml.import-v1/pair.json")).unwrap();
        let target = root.join("Desk.toml");
        Config::recover_import(&target, &root.join("Desk2.toml")).unwrap();
        assert_eq!(try_load_path::<Config>(&target).unwrap().id, "previous");
    }

    #[test]
    fn lost_journal_after_identity_install_requires_matching_settings() {
        for (missing, modified, installed) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            interrupt_import(root, false);
            let pending = root.join("Desk.toml.import-v1");
            let journal = pending.join("pair.json");
            if missing {
                fs::remove_file(journal).unwrap();
            } else {
                fs::write(journal, "{").unwrap();
            }
            let target = root.join("Desk.toml");
            let settings = root.join("Desk2.toml");
            if modified {
                fs::write(&settings, "[options]\nlanguage = 'fr'").unwrap();
                assert!(import::recover(&target, &settings).is_err());
                assert_eq!(
                    try_load_path::<Config2>(&settings).unwrap().options["language"],
                    "fr"
                );
                assert!(pending.join("pair.receipt").exists());
            } else {
                if installed {
                    fs::rename(pending.join("Desk2.toml"), &settings).unwrap();
                }
                import::recover(&target, &settings).unwrap();
                assert_eq!(try_load_path::<Config>(&target).unwrap().id, "incoming");
                assert_eq!(
                    try_load_path::<Config2>(&settings).unwrap().options["language"],
                    "en"
                );
                assert!(!pending.exists());
            }
        }
    }

    #[test]
    fn import_lost_or_corrupted_staging_restores_the_original_pair() {
        for (before_replace, corrupt) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let dir = tempfile::tempdir().unwrap();
            interrupt_import(dir.path(), before_replace);
            let target = dir.path().join("Desk.toml");
            let settings = dir.path().join("Desk2.toml");
            let pending = dir.path().join("Desk.toml.import-v1");
            let next = pending.join(if before_replace {
                "Desk.toml"
            } else {
                "Desk2.toml"
            });
            if before_replace {
                assert_eq!(
                    fs::read(&target).unwrap(),
                    fs::read(pending.join("previous")).unwrap()
                );
            }
            if corrupt {
                fs::write(&next, "unrelated").unwrap();
            } else {
                fs::remove_file(&next).unwrap();
            }
            Config::recover_import(&target, &settings).unwrap();
            assert_eq!(try_load_path::<Config>(&target).unwrap().id, "previous");
            assert_eq!(
                try_load_path::<Config2>(&settings).unwrap().options["language"],
                "es"
            );
            if corrupt {
                assert_eq!(fs::read_to_string(next).unwrap(), "unrelated");
            }
        }
    }

    #[test]
    fn import_handles_a_reader_finishing_before_the_publisher() {
        let dir = tempfile::tempdir().unwrap();
        AFTER_PUBLISH.set(Some(|target, settings| {
            import::recover(target, settings).unwrap();
            assert!(!target.with_extension("toml.import-v1").exists());
        }));
        import_fixture(dir.path(), |_| {}).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn import_unreadable_staged_settings_roll_back_the_first_file() {
        let dir = tempfile::tempdir().unwrap();
        interrupt_import(dir.path(), false);
        let target = dir.path().join("Desk.toml");
        let settings = dir.path().join("Desk2.toml");
        let next = dir.path().join("Desk.toml.import-v1/Desk2.toml");
        fs::remove_file(&next).unwrap();
        fs::create_dir(&next).unwrap();
        Config::recover_import(&target, &settings).unwrap();
        assert!(next.is_dir());
        assert_eq!(try_load_path::<Config>(&target).unwrap().id, "previous");
        assert_eq!(
            try_load_path::<Config2>(&settings).unwrap().options["language"],
            "es"
        );
    }

    #[test]
    fn import_reader_waits_for_a_live_writer() {
        use std::sync::mpsc::{channel, sync_channel, RecvTimeoutError};
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Desk.toml");
        let settings = dir.path().join("Desk2.toml");
        fs::write(&target, "id = 'previous'").unwrap();
        fs::write(&settings, "[options]\nlanguage = 'es'").unwrap();
        let (start, wait) = sync_channel(0);
        let (done, completed) = channel();
        let reader = std::thread::spawn(move || {
            wait.recv().unwrap();
            Config::recover_import(&target, &settings).unwrap();
            let id = try_load_path::<Config>(&target).unwrap().id;
            let language = try_load_path::<Config2>(&settings).unwrap().options["language"].clone();
            let _ = done.send(());
            (id, language)
        });
        import_fixture(dir.path(), move |_| {
            start.send(()).unwrap();
            assert_eq!(
                completed.recv_timeout(Duration::from_millis(100)),
                Err(RecvTimeoutError::Timeout)
            );
        })
        .unwrap();
        assert_eq!(reader.join().unwrap(), ("incoming".into(), "en".into()));
    }

    #[test]
    fn stalled_import_exposes_only_the_settings_matching_the_installed_identity() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Desk.toml");
        fs::write(&target, "id = 'previous'").unwrap();
        fs::write(dir.path().join("Desk2.toml"), "[options]\nlanguage = 'es'").unwrap();
        import_fixture(dir.path(), move |settings| {
            let (snapshot, can_migrate) =
                Config::load_profile::<Config2>(target.clone(), settings.to_owned(), true);
            assert!(!can_migrate);
            assert_eq!(try_load_path::<Config>(&target).unwrap().id, "incoming");
            assert_eq!(snapshot.options["language"], "en");
            let (_, can_migrate) =
                Config::load_profile::<Config>(target.clone(), settings.to_owned(), false);
            assert!(!can_migrate);
            assert_eq!(
                try_load_path::<Config2>(settings).unwrap().options["language"],
                "es"
            );
        })
        .unwrap();
    }

    #[test]
    fn import_rechecks_both_files_selected_for_replacement() {
        for change_identity in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("Desk.toml");
            let settings = dir.path().join("Desk2.toml");
            fs::write(&target, "id = 'previous'").unwrap();
            fs::write(&settings, "[options]\nlanguage = 'es'").unwrap();
            let observed = [
                crate::get_modified_time(&target),
                crate::get_modified_time(&settings),
            ];
            let changed = if change_identity { &target } else { &settings };
            fs::write(changed, "# external edit").unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(changed)
                .unwrap()
                .set_modified(SystemTime::now() + Duration::from_secs(60))
                .unwrap();
            assert!(import::commit(
                &target,
                &settings,
                observed,
                &Config::default(),
                &Config2::default()
            )
            .is_err());
            assert_eq!(fs::read_to_string(changed).unwrap(), "# external edit");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn import_missing_journal_only_cleans_an_empty_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pending = root.join("Desk.toml.import-v1");
        fs::create_dir(&pending).unwrap();
        let other = pending.join("unrelated");
        fs::write(&other, "keep").unwrap();
        Config::recover_import(&root.join("Desk.toml"), &root.join("Desk2.toml")).unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "keep");
        fs::remove_file(other).unwrap();
        // Same disk state as an exit between removing pair.json and its directory.
        import_fixture(root, |_| {}).unwrap();
        assert!(!pending.exists());
        assert_eq!(
            try_load_path::<Config>(root.join("Desk.toml")).unwrap().id,
            "incoming"
        );
        assert_eq!(
            try_load_path::<Config2>(root.join("Desk2.toml"))
                .unwrap()
                .options["language"],
            "en"
        );
    }

    #[test]
    fn import_stale_journal_does_not_block_single_file_or_touch_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pending = root.join("Desk.toml.import-v1");
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join("pair.json"), "bad data").unwrap();
        let source = root.join("backup.toml");
        let target = root.join("Desk.toml");
        let settings = root.join("Desk2.toml");
        fs::write(&source, "id = 'incoming'\nkey_pair = [[3], [4]]").unwrap();
        fs::write(&settings, "[options]\nlanguage = 'fr'").unwrap();
        let installed = crate::get_modified_time(&source) + Duration::from_secs(60);
        Config::import_files(&source, target.clone(), settings.clone(), installed).unwrap();
        Config::recover_import(&target, &settings).unwrap();
        assert_eq!(try_load_path::<Config>(&target).unwrap().id, "incoming");
        assert_eq!(
            try_load_path::<Config2>(&settings).unwrap().options["language"],
            "fr"
        );
        assert_eq!(
            fs::read_to_string(pending.join("pair.json")).unwrap(),
            "bad data"
        );
    }

    #[test]
    fn import_validates_settings_before_replacing_identity() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("backup.toml").join("Desk.toml");
        fs::create_dir(source.parent().unwrap()).unwrap();
        let companion = source.with_file_name("Desk2.toml");
        let target = dir.path().join("installed.toml");
        let settings = dir.path().join("installed2.toml");
        let identity = Config {
            id: "test".into(),
            key_pair: (vec![1], vec![2]),
            ..Default::default()
        };
        store_path(source.clone(), &identity).unwrap();
        let installed = crate::get_modified_time(&source) + Duration::from_secs(1);
        let import = || Config::import_files(&source, target.clone(), settings.clone(), installed);

        fs::write(&companion, "secret_marker = [").unwrap();
        assert!(!import().unwrap_err().to_string().contains("secret_marker"));
        assert!(!target.exists() && !settings.exists());

        let mut options = Config2::default();
        options.options.insert("language".into(), "zh-cn".into());
        fs::create_dir(&settings).unwrap();
        store_path(companion.clone(), &options).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&companion)
            .unwrap()
            .set_modified(crate::get_modified_time(&settings) + Duration::from_secs(60))
            .unwrap();
        assert!(import().is_err());
        assert!(!target.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        fs::remove_dir(&settings).unwrap();

        fs::write(&companion, "").unwrap();
        import().unwrap();
        assert_eq!(try_load_path::<Config>(&target).unwrap(), identity);
        assert!(!settings.exists());

        store_path(companion, &options).unwrap();
        import().unwrap();
        assert_eq!(try_load_path::<Config2>(&settings).unwrap(), options);
    }

    #[test]
    fn importing_wrong_field_types_keeps_both_installed_files() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("Desk.toml");
        let companion = dir.path().join("Desk2.toml");
        let target = dir.path().join("installed.toml");
        let settings = dir.path().join("installed2.toml");
        let original = "id = 'previous'\nkey_pair = [[1], [2]]";
        let prefs = "[options]\nlanguage = 'es'";
        fs::write(&target, original).unwrap();
        fs::write(&settings, prefs).unwrap();
        let now = crate::get_modified_time(&target);
        let newer = now + Duration::from_secs(60);
        let write = |file: &Path, text: &str| {
            fs::write(file, text).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(newer)
                .unwrap();
        };
        let import = || {
            Config::import_files(
                &source,
                target.clone(),
                settings.clone(),
                newer + Duration::from_secs(60),
            )
        };
        let identity = "id = 'incoming'\nkey_pair = [[3], [4]]";
        write(&source, identity);
        for bad in [
            "serial = 1\noptions = false",
            "serial = 1\n[options]\nlanguage = 'en'\nsecret_marker = 7",
            "serial = 1\n[socks]\nproxy = 3",
            "serial = 1\ntrusted_devices_v2 = false",
        ] {
            write(&companion, bad);
            assert!(!import().unwrap_err().to_string().contains("secret_marker"));
            assert_eq!(fs::read_to_string(&target).unwrap(), original);
            assert_eq!(fs::read_to_string(&settings).unwrap(), prefs);
            // Ordinary startup on the same thread still accepts older profiles.
            assert_eq!(try_load_path::<Config2>(&companion).unwrap().serial, 1);
        }
        write(&companion, "future = 2\n[options]\nlanguage = 'en'");
        write(&source, &format!("{identity}\nsalt = 5"));
        assert!(import().is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), original);
        assert_eq!(fs::read_to_string(&settings).unwrap(), prefs);
        write(&source, identity);
        import().unwrap();
        assert_eq!(try_load_path::<Config>(&target).unwrap().id, "incoming");
        let saved: Config2 = try_load_path(&settings).unwrap();
        assert_eq!(saved.options["language"], "en");
    }

    #[test]
    fn recent_cache_commit_reports_replacement_failure_and_cleans_staging() {
        let dir = std::env::temp_dir().join(format!("recent-cache-{}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("recent");
        // A directory cannot be atomically replaced by the new file.
        fs::create_dir(&path).unwrap();
        assert!(Ab::store_encrypted_atomic(path.clone(), "{}", "recent").is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir(&path).unwrap();
        Ab::store_encrypted_atomic(path.clone(), "{}", "recent").unwrap();
        Ab::store_encrypted_atomic(path.clone(), "[]", "recent").unwrap();
        let stored = symmetric_crypt(&fs::read(&path).unwrap(), false).unwrap();
        assert_eq!(decompress(&stored), b"[]");
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    struct SavedState<'a, T>(&'a RwLock<T>, T);

    struct ConfigFileRestoreGuard {
        path: PathBuf,
        original_content: Option<Vec<u8>>,
    }

    fn save_state<T: Clone>(state: &RwLock<T>) -> SavedState<'_, T> {
        SavedState(state, state.read().unwrap().clone())
    }

    impl<T> Drop for SavedState<'_, T> {
        fn drop(&mut self) {
            std::mem::swap(&mut *self.0.write().unwrap(), &mut self.1);
        }
    }

    impl ConfigFileRestoreGuard {
        fn new(path: PathBuf) -> Self {
            let original_content = fs::read(&path).ok();
            Self {
                path,
                original_content,
            }
        }
    }

    impl Drop for ConfigFileRestoreGuard {
        fn drop(&mut self) {
            if let Some(content) = &self.original_content {
                if let Some(parent) = self.path.parent() {
                    fs::create_dir_all(parent).ok();
                }
                fs::write(&self.path, content).ok();
            } else {
                fs::remove_file(&self.path).ok();
            }
        }
    }

    fn with_config_and_hard_settings<R>(
        config: Config,
        hard_settings: HashMap<String, String>,
        test: impl FnOnce() -> R,
    ) -> R {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let _file = ConfigFileRestoreGuard::new(Config::file());
        let _saved = (save_state(&CONFIG), save_state(&HARD_SETTINGS));
        *CONFIG.write().unwrap() = config;
        *HARD_SETTINGS.write().unwrap() = hard_settings;
        test()
    }

    #[test]
    fn test_serialize() {
        let cfg: Config = Default::default();
        let res = toml::to_string_pretty(&cfg);
        assert!(res.is_ok());
        let cfg: PeerConfig = Default::default();
        let res = toml::to_string_pretty(&cfg);
        assert!(res.is_ok());
    }

    #[test]
    fn release_ignores_old_embedded_credentials_and_keeps_device_passwords() {
        let config = Config {
            salt: "device-salt".to_owned(),
            ..Default::default()
        };
        let old_defaults = HashMap::from([
            ("password".to_owned(), "fixture-shared-password".to_owned()),
            ("salt".to_owned(), "fixture-shared-salt".to_owned()),
        ]);
        with_config_and_hard_settings(config, old_defaults, || {
            assert!(!Config::has_permanent_password());
            assert_eq!(Config::get_effective_permanent_password_salt(), "device-salt");

            assert!(Config::set_permanent_password("fixture-device-password"));
            assert!(Config::has_permanent_password());
            let saved = Config::load();
            assert_eq!(
                decode_permanent_password_h1_from_storage(&saved.password),
                Some(compute_permanent_password_h1("fixture-device-password", &saved.salt))
            );

            assert!(Config::set_permanent_password(""));
            assert!(!Config::has_permanent_password());
            assert!(Config::load().password.is_empty());
        });
    }

    #[test]
    fn test_local_hashed_permanent_password_without_salt_is_not_reported_as_set() {
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        let mut config = Config::default();
        config.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();

        with_config_and_hard_settings(config, HashMap::new(), || {
            assert!(!Config::has_permanent_password());
        });
    }

    #[test]
    fn test_invalid_local_hashed_password_does_not_generate_effective_salt() {
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        let mut config = Config::default();
        config.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();

        with_config_and_hard_settings(config, HashMap::new(), || {
            assert_eq!(Config::get_effective_permanent_password_salt(), "");
            assert_eq!(
                Config::get_local_permanent_password_storage_and_salt().1,
                ""
            );
        });
    }

    #[test]
    fn test_validate_or_decrypt_keeps_plaintext_permanent_password_unchanged() {
        let mut cfg = Config::default();
        cfg.password = "p@ssw0rd".to_owned();
        cfg.salt = "".to_owned();
        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();
        assert_eq!(cfg.password, "p@ssw0rd");
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_validate_or_decrypt_decrypts_00_permanent_password_without_forcing_store() {
        let mut cfg = Config::default();
        let legacy_storage =
            encrypt_str_or_original("legacy-secret", PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        cfg.password = legacy_storage;
        cfg.salt = "".to_owned();
        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();
        assert_eq!(cfg.password, "legacy-secret");
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_validate_or_decrypt_rejects_corrupted_00_permanent_password_storage() {
        let legacy_storage =
            encrypt_str_or_original("legacy-secret", PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        let mut invalid_payload = base64::decode(
            &legacy_storage.as_bytes()[PASSWORD_ENC_VERSION.len()..],
            base64::Variant::Original,
        )
        .unwrap();
        *invalid_payload.last_mut().unwrap() ^= 1;

        let mut cfg = Config::default();
        cfg.password = PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(invalid_payload, base64::Variant::Original);
        cfg.salt = "salt123".to_owned();

        assert!(Config::validate_or_decrypt_permanent_password_storage(&mut cfg).is_err());
    }

    #[test]
    fn test_validate_or_decrypt_rejects_encrypted_hashed_permanent_password_without_salt() {
        let mut cfg = Config::default();
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        cfg.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        let original_password = cfg.password.clone();

        assert!(Config::validate_or_decrypt_permanent_password_storage(&mut cfg).is_err());
        assert_eq!(cfg.password, original_password);
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_set_does_not_validate_or_decrypt_permanent_password_storage_in_memory() {
        let mut cfg = Config::default();
        let invalid_payload =
            crate::password_security::symmetric_crypt(b"not-a-hash", true).unwrap();
        let invalid_storage = PERMANENT_PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(invalid_payload, base64::Variant::Original);
        cfg.password = invalid_storage.clone();
        cfg.id = "123456789".to_owned();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let updated = Config::get();
            assert_eq!(updated.password, invalid_storage);
            assert!(updated.salt.is_empty());
            assert_eq!(updated.id, "123456789");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn copied_identity_uses_the_same_registration_key_before_and_after_reload() {
        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            let mut identity = Config {
                id: "123456789".into(),
                device_binding: vec!["original".into()],
                key_pair: crate::geodomdesk_clone_guard::replacement_key_pair(),
                key_confirmed: true,
                ..Default::default()
            };
            let before = KEY_PAIR.lock().unwrap().replace(identity.key_pair.clone());
            let original = identity.key_pair.1.clone();
            let changed = identity.refresh_device_binding(vec!["replacement".into()]);
            let first = Config::get_key_pair().1;
            identity.try_store().unwrap();
            let mut saved = try_load_path::<Config>(Config::file()).unwrap();
            *KEY_PAIR.lock().unwrap() = before;
            assert!(changed && !identity.key_confirmed);
            assert!(original != first && first == saved.key_pair.1);
            assert!(!saved.refresh_device_binding(vec!["replacement".into()]));
        });
    }

    #[test]
    fn rejected_password_replacement_keeps_the_previous_state_and_allows_retry() {
        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set_permanent_password("fixture"));
            let current = Config::get_local_permanent_password_storage_and_salt();
            let path = Config::file();
            let original = path.with_extension("saved");
            fs::rename(&path, &original).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(!Config::set_permanent_password(""));
            assert!(Config::set_permanent_password_storage_for_sync("", "").is_err());
            assert_eq!(Config::get_local_permanent_password_storage_and_salt(), current);
            fs::remove_dir(&path).unwrap();
            fs::rename(&original, &path).unwrap();
            assert_eq!(try_load_path::<Config>(&path).unwrap().password, current.0);
            assert!(Config::set_permanent_password(""));
            assert!(try_load_path::<Config>(&path).unwrap().password.is_empty());
            assert!(!Config::has_permanent_password());
        });
    }

    #[test]
    fn test_store_keeps_existing_enc_id_when_id_is_unchanged() {
        let mut cfg = Config::default();
        cfg.id = "123456789".to_owned();
        cfg.enc_id = encrypt_str_or_original(&cfg.id, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        let original_enc_id = cfg.enc_id.clone();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            assert_eq!(Config::load().enc_id, original_enc_id);
            assert_eq!(Config::get().id, "123456789");
        });
    }

    #[test]
    fn test_store_rewrites_enc_id_when_id_changes() {
        let original_id = "123456789";
        let updated_id = "987654321";
        let mut cfg = Config::default();
        cfg.id = updated_id.to_owned();
        let original_enc_id =
            encrypt_str_or_original(original_id, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        cfg.enc_id = original_enc_id.clone();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let stored = Config::load().enc_id;
            let (stored_id, encrypted, _) = decrypt_str_or_original(&stored, PASSWORD_ENC_VERSION);
            assert_ne!(stored, original_enc_id);
            assert!(encrypted);
            assert_eq!(stored_id, updated_id);
            assert_eq!(Config::get().id, updated_id);
        });
    }

    #[test]
    fn auth_options_commit_only_after_persistence_and_preserve_host_fields() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let path = Config2::file();
        let _file = ConfigFileRestoreGuard::new(path.clone());
        let _saved = save_state(&CONFIG2);
        let mut host = Config2::default();
        host.options.insert("local-only".into(), "keep".into());
        *CONFIG2.write().unwrap() = host.clone();
        let update = || {
            Config::try_set_auth_options(
                HashMap::from([("2fa".into(), "fixture".into())]),
                &["local-only"],
            )
        };

        fs::write(&path, b"[options").unwrap();
        assert!(update().is_err());
        assert!(Config2::get() == host);
        assert_eq!(fs::read(&path).unwrap(), b"[options");

        host.trusted_devices = "legacy".into();
        host.trusted_devices_v2 = Some(toml::Value::String("existing".into()));
        host.serial = 42;
        Config::store_atomic(path.clone(), &host).unwrap();
        update().unwrap();
        host.options.insert("2fa".into(), "fixture".into());
        assert!(try_load_path::<Config2>(&path).unwrap() == host);
        assert!(Config2::get().options == host.options);
    }

    #[test]
    fn test_config2_store_keeps_existing_unlock_pin_when_pin_is_unchanged() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let _file_guard = ConfigFileRestoreGuard::new(Config::file_("2"));
        let pin = "123456";
        let original_unlock_pin =
            encrypt_str_or_original(pin, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        let mut cfg = Config2 {
            unlock_pin: original_unlock_pin.clone(),
            ..Default::default()
        };
        Config::store_(&cfg, "2");
        let (unlock_pin, decrypted, _) =
            decrypt_str_or_original(&cfg.unlock_pin, PASSWORD_ENC_VERSION);
        assert!(decrypted);
        cfg.unlock_pin = unlock_pin;
        cfg.nat_type = 1;

        cfg.store();

        let stored = Config::load_::<Config2>("2");
        assert_eq!(stored.unlock_pin, original_unlock_pin);
    }

    #[test]
    fn test_set_does_not_convert_plaintext_permanent_password_to_storage_format_in_memory() {
        let mut cfg = Config::default();
        cfg.password = "legacy-secret".to_owned();
        cfg.salt = "".to_owned();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let updated = Config::get();
            assert!(!updated.password.starts_with(PASSWORD_ENC_VERSION));
            assert_eq!(updated.password, "legacy-secret");
            assert!(updated.salt.is_empty());
        });
    }

    #[test]
    fn test_set_keeps_plaintext_permanent_password_with_current_prefix_in_memory() {
        let mut cfg = Config::default();
        cfg.password = "01legacy-secret".to_owned();
        cfg.salt = "".to_owned();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let updated = Config::get();
            assert_eq!(updated.password, "01legacy-secret");
            assert!(updated.salt.is_empty());
        });
    }

    #[test]
    fn test_validate_or_decrypt_keeps_plaintext_permanent_password_with_current_prefix_and_long_base64(
    ) {
        let mut cfg = Config::default();
        let plain = "01".to_owned() + &base64::encode([42u8; 24], base64::Variant::Original);
        cfg.password = plain.clone();
        cfg.salt = "".to_owned();

        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();
        assert_eq!(cfg.password, plain);
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_permanent_password_sync_treats_same_encrypted_hash_as_unchanged() {
        let mut cfg = Config::default();
        cfg.salt = "salt123".to_owned();
        let h1 = compute_permanent_password_h1("p@ssw0rd", &cfg.salt);
        let encrypted_hash_storage =
            encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        cfg.password = encrypted_hash_storage.clone();
        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();

        assert!(!Config::apply_permanent_password_storage_for_sync(
            &mut cfg,
            &encrypted_hash_storage,
            "salt123"
        )
        .unwrap());
    }

    #[test]
    fn test_permanent_password_sync_stores_incoming_encrypted_hash_when_local_empty() {
        let salt = "salt123";
        let h1 = compute_permanent_password_h1("p@ssw0rd", salt);
        let incoming = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        let mut cfg = Config::default();

        assert!(
            Config::apply_permanent_password_storage_for_sync(&mut cfg, &incoming, salt).unwrap()
        );
        assert_eq!(cfg.password, incoming);
        assert_eq!(cfg.salt, salt);
    }

    #[test]
    fn test_permanent_password_sync_rejects_non_current_storage_payloads() {
        let invalid_payload = vec![42u8; sodiumoxide::crypto::secretbox::MACBYTES + 1];
        let invalid_storage = PERMANENT_PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(invalid_payload, base64::Variant::Original);
        let encrypted_legacy_plaintext =
            encrypt_str_or_original("legacy-secret", PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);

        let encrypted = crate::password_security::symmetric_crypt(b"not-a-hash", true).unwrap();
        let encrypted_non_hash = PERMANENT_PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(encrypted, base64::Variant::Original);
        for storage in [
            "00secret",
            &encrypted_legacy_plaintext,
            &invalid_storage,
            "01invalid",
            &encrypted_non_hash,
        ] {
            let mut cfg = Config::default();
            assert!(Config::apply_permanent_password_storage_for_sync(
                &mut cfg, storage, "salt123"
            )
            .is_err());
            assert!(cfg.password.is_empty());
            assert!(cfg.salt.is_empty());
        }

        let mut cfg = Config::default();
        cfg.password = invalid_storage.clone();
        cfg.salt = "salt123".to_owned();
        assert!(Config::apply_permanent_password_storage_for_sync(
            &mut cfg,
            &invalid_storage,
            "salt123"
        )
        .is_err());
        assert_eq!(cfg.password, invalid_storage);
        assert_eq!(cfg.salt, "salt123");
    }

    #[test]
    fn test_permanent_password_sync_rejects_non_empty_storage_without_salt() {
        let mut cfg = Config::default();
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        let incoming = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();

        assert!(
            Config::apply_permanent_password_storage_for_sync(&mut cfg, &incoming, "").is_err()
        );
        assert!(cfg.password.is_empty());
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_permanent_password_sync_empty_storage_clears_existing_password() {
        let salt = "salt123";
        let h1 = compute_permanent_password_h1("p@ssw0rd", salt);
        let mut cfg = Config::default();
        cfg.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        cfg.salt = salt.to_owned();

        assert!(Config::apply_permanent_password_storage_for_sync(&mut cfg, "", "").unwrap());
        assert!(cfg.password.is_empty());
        assert_eq!(cfg.salt, salt);
    }

    #[test]
    fn test_permanent_password_sync_empty_storage_uses_incoming_salt() {
        let old_salt = "old-salt";
        let h1 = compute_permanent_password_h1("p@ssw0rd", old_salt);
        let mut cfg = Config::default();
        cfg.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        cfg.salt = old_salt.to_owned();

        assert!(
            Config::apply_permanent_password_storage_for_sync(&mut cfg, "", "new-salt").unwrap()
        );
        assert!(cfg.password.is_empty());
        assert_eq!(cfg.salt, "new-salt");
    }

    #[test]
    fn preserves_multiple_option_keys() {
        let mut stored = Config2::default();
        stored.options.insert("present".into(), "local".into());
        let mut incoming = HashMap::from([
            ("present".into(), "replacement".into()),
            ("absent".into(), "new".into()),
            ("editable".into(), "changed".into()),
        ]);
        stored.preserve_keys(&mut incoming, &["present", "absent"]);
        assert_eq!(incoming["present"], "local");
        assert!(!incoming.contains_key("absent"));
        assert_eq!(incoming["editable"], "changed");
    }

    #[test]
    fn test_overwrite_settings() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        // These maps also contain product defaults used by other unit tests.
        let _saved = (
            save_state(&DEFAULT_SETTINGS),
            save_state(&OVERWRITE_SETTINGS),
            save_state(&CONFIG2),
            save_state(&DEFAULT_LOCAL_SETTINGS),
            save_state(&OVERWRITE_LOCAL_SETTINGS),
            save_state(&LOCAL_CONFIG),
            save_state(&DEFAULT_DISPLAY_SETTINGS),
            save_state(&OVERWRITE_DISPLAY_SETTINGS),
            save_state(&USER_DEFAULT_CONFIG),
        );

        fn options(entries: &[(&str, &str)]) -> HashMap<String, String> {
            entries
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        }

        for defaults in [
            &*DEFAULT_SETTINGS,
            &*DEFAULT_LOCAL_SETTINGS,
            &*DEFAULT_DISPLAY_SETTINGS,
        ] {
            defaults
                .write()
                .unwrap()
                .extend(options(&[("b", "a"), ("c", "a")]));
        }
        for overrides in [
            &*OVERWRITE_SETTINGS,
            &*OVERWRITE_LOCAL_SETTINGS,
            &*OVERWRITE_DISPLAY_SETTINGS,
        ] {
            overrides
                .write()
                .unwrap()
                .extend(options(&[("b", "c"), ("d", "c")]));
        }
        OVERWRITE_SETTINGS
            .write()
            .unwrap()
            .insert("c".into(), "f".into());
        let stored = options(&[("a", "b"), ("b", "b")]);
        CONFIG2.write().unwrap().options.extend(stored.clone());
        LOCAL_CONFIG.write().unwrap().options.extend(stored.clone());
        *USER_DEFAULT_CONFIG.write().unwrap() =
            (UserDefaultConfig { options: stored }, Instant::now());

        let mut values = options(&[("b", "c"), ("d", "c"), ("c", "a")]);
        Config::purify_options(&mut values);
        assert!(values.is_empty());
        values.extend(options(&[("f", "a"), ("d", "cc")]));
        Config::purify_options(&mut values);
        assert_eq!(values, options(&[("f", "a")]));
        values.extend(options(&[("e", "d"), ("c", "d")]));
        DEFAULT_SETTINGS
            .write()
            .unwrap()
            .insert("f".into(), "c".into());
        Config::purify_options(&mut values);
        assert_eq!(values, options(&[("e", "d"), ("f", "a")]));
        DEFAULT_SETTINGS
            .write()
            .unwrap()
            .insert("f".into(), "a".into());
        Config::purify_options(&mut values);
        assert_eq!(values, options(&[("e", "d")]));

        let all = Config::get_options();
        for (key, expected) in [("a", "b"), ("b", "c"), ("c", "f"), ("d", "c")] {
            assert_eq!(all[key], expected);
            assert_eq!(Config::get_option(key), expected);
        }
        for (key, expected) in [("a", "b"), ("b", "c"), ("c", "a"), ("d", "c")] {
            assert_eq!(LocalConfig::get_option(key), expected);
            assert_eq!(UserDefaultConfig::read(key), expected);
        }
    }

    #[test]
    fn test_config_deserialize() {
        let wrong_type_str = r#"
        id = true
        enc_id = []
        password = 1
        salt = "123456"
        key_pair = {}
        key_confirmed = "1"
        keys_confirmed = 1
        "#;
        let cfg = toml::from_str::<Config>(wrong_type_str);
        assert_eq!(
            cfg,
            Ok(Config {
                salt: "123456".to_string(),
                ..Default::default()
            })
        );

        let wrong_field_str = r#"
        hello = "world"
        key_confirmed = true
        "#;
        let cfg = toml::from_str::<Config>(wrong_field_str);
        assert_eq!(
            cfg,
            Ok(Config {
                key_confirmed: true,
                ..Default::default()
            })
        );
    }

    #[test]
    fn test_peer_config_deserialize() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let default_peer_config = toml::from_str::<PeerConfig>("").unwrap();
        // test custom_resolution
        {
            let wrong_type_str = r#"
            view_style = "adaptive"
            scroll_style = "scrollbar"
            custom_resolutions = true
            "#;
            let mut cfg_to_compare = default_peer_config.clone();
            cfg_to_compare.view_style = "adaptive".to_string();
            cfg_to_compare.scroll_style = "scrollbar".to_string();
            let cfg = toml::from_str::<PeerConfig>(wrong_type_str);
            assert_eq!(cfg, Ok(cfg_to_compare), "Failed to test wrong_type_str");

            let wrong_type_str = r#"
            view_style = "adaptive"
            scroll_style = "scrollbar"
            [custom_resolutions.0]
            w = "1920"
            h = 1080
            "#;
            let mut cfg_to_compare = default_peer_config.clone();
            cfg_to_compare.view_style = "adaptive".to_string();
            cfg_to_compare.scroll_style = "scrollbar".to_string();
            let cfg = toml::from_str::<PeerConfig>(wrong_type_str);
            assert_eq!(cfg, Ok(cfg_to_compare), "Failed to test wrong_type_str");

            let wrong_field_str = r#"
            [custom_resolutions.0]
            w = 1920
            h = 1080
            hello = "world"
            [ui_flutter]
            "#;
            let mut cfg_to_compare = default_peer_config.clone();
            cfg_to_compare.custom_resolutions =
                HashMap::from([("0".to_string(), Resolution { w: 1920, h: 1080 })]);
            let cfg = toml::from_str::<PeerConfig>(wrong_field_str);
            assert_eq!(cfg, Ok(cfg_to_compare), "Failed to test wrong_field_str");
        }
    }

    #[test]
    fn window_saves_keep_a_later_rename_or_removal_but_allow_cloud_updates() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = "alias-window-fixture";
        let _file = ConfigFileRestoreGuard::new(PeerConfig::path(id));
        let mut window = PeerConfig::load(id);
        let mut profile = window.clone();
        for (at, alias) in [("100", Some("Office")), ("200", None), ("300", Some(""))] {
            match alias {
                Some(name) => {
                    profile.options.insert("alias".into(), name.into());
                }
                None => {
                    profile.options.remove("alias");
                }
            }
            profile.options.insert(RECENT_ALIAS_EDIT.into(), at.into());
            profile.store(id);

            window.ui_flutter.insert("position".into(), at.into());
            window.store(id);
            window = PeerConfig::load(id);
            assert_eq!(window.options.get("alias").map(String::as_str), alias);
            assert_eq!(window.options[RECENT_ALIAS_EDIT], at);
            assert_eq!(window.ui_flutter["position"], at);
        }
        window.options.insert("alias".into(), "From cloud".into());
        window.store(id);
        assert_eq!(PeerConfig::load(id).options["alias"], "From cloud");
    }

    #[test]
    fn legacy_position_survives_stale_edits_until_a_real_visit() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = "legacy-order-fixture";
        let path = PeerConfig::path(id);
        let _file = ConfigFileRestoreGuard::new(path.clone());
        let mut peer = PeerConfig::load(id);
        peer.info.platform = "Linux".into();
        peer.store(id);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        let original = 1_701_000_000_000;
        file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(original))
            .unwrap();
        drop(file);

        let stale = peer.clone();
        peer.options.insert("alias".into(), "new name".into());
        peer.store(id);
        stale.store(id);
        let saved = PeerConfig::load(id);
        assert_eq!(saved.legacy_order(), Some(original));
        assert_eq!(saved.recent_visit(), 0);
        assert!(PeerConfig::modified_ms(&path).unwrap() > original);

        peer.options.insert(RECENT_VISITED_AT.into(), (original + 2000).to_string());
        peer.store(id);
        saved.store(id);
        let connected = PeerConfig::load(id);
        assert_eq!(connected.recent_visit(), original + 2000);
        assert_eq!(connected.legacy_order(), None);
    }

    #[test]
    fn transfer_jobs_survive_stale_settings_but_not_a_completed_transfer() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = "transfer-jobs-fixture";
        let _file = ConfigFileRestoreGuard::new(PeerConfig::path(id));
        let mut settings = PeerConfig::load(id);
        settings.store(id);
        let transfer = settings.clone();
        let jobs = TransferSerde {
            read_jobs: vec!["upload".into()],
            write_jobs: vec!["download".into()],
        };
        transfer.store_transfer_jobs(id, jobs.clone()).unwrap();
        settings
            .options
            .insert("alias".into(), "workstation".into());
        settings.store(id);
        let pending = PeerConfig::load(id);
        assert_eq!(pending.transfer, jobs);

        let mut previous = transfer.clone();
        previous.loaded_scope = Some("previous-account".into());
        previous
            .store_transfer_jobs(id, Default::default())
            .unwrap();
        assert_eq!(PeerConfig::load(id).transfer, jobs);

        transfer
            .store_transfer_jobs(id, Default::default())
            .unwrap();
        let done = PeerConfig::load(id);
        assert_eq!(done.options["alias"], "workstation");
        pending.store(id);
        assert_eq!(PeerConfig::load(id).transfer, TransferSerde::default());

        PeerConfig::try_remove(id).unwrap();
        transfer.store_transfer_jobs(id, jobs).unwrap();
        assert!(!PeerConfig::path(id).exists());
    }

    #[test]
    fn test_store_load() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let peerconfig_id = "123456789";
        let _file = ConfigFileRestoreGuard::new(PeerConfig::path(peerconfig_id));
        let cfg: PeerConfig = Default::default();
        cfg.store(&peerconfig_id);
        assert_eq!(PeerConfig::load(&peerconfig_id), cfg);

        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                // ignore file type information by masking with 0o777 (see https://stackoverflow.com/a/50045872)
                fs::metadata(PeerConfig::path(&peerconfig_id))
                    .expect("reading metadata failed")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn test_uinput_ipc_path_is_shared_across_uids() {
        const ROOT_UID: u32 = 0;
        const USER_UID: u32 = 1000;

        let path_root = Config::ipc_path_for_uid(ROOT_UID, "_uinput_keyboard");
        let path_user = Config::ipc_path_for_uid(USER_UID, "_uinput_keyboard");
        assert_eq!(path_root, path_user);

        let app_name = APP_NAME.read().unwrap().clone();
        assert!(
            path_root.starts_with(&format!("/tmp/{app_name}-service/")),
            "unexpected uinput ipc path: {}",
            path_root
        );

        let non_service_root = Config::ipc_path_for_uid(ROOT_UID, "");
        let non_service_user = Config::ipc_path_for_uid(USER_UID, "");
        assert_ne!(non_service_root, non_service_user);
    }

    #[test]
    fn peer_keyboard_mode_with_display_override() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let key = keys::OPTION_KEYBOARD_MODE;
        OVERWRITE_DISPLAY_SETTINGS
            .write()
            .unwrap()
            .insert(key.into(), "legacy".into());
        let expected_default = if cfg!(any(target_os = "android", target_os = "ios")) {
            ""
        } else {
            "legacy"
        };
        assert_eq!(PeerConfig::default().keyboard_mode, expected_default);
        for (toml, expected) in [
            ("", expected_default),
            (r#"keyboard_mode = """#, expected_default),
            (r#"keyboard_mode = "map""#, "map"),
        ] {
            assert_eq!(
                toml::from_str::<PeerConfig>(toml).unwrap().keyboard_mode,
                expected
            );
        }
        OVERWRITE_DISPLAY_SETTINGS.write().unwrap().remove(key);
    }

    #[test]
    fn keyboard_mode_defaults_to_map() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        assert_eq!(
            UserDefaultConfig::default().get(keys::OPTION_KEYBOARD_MODE),
            "map"
        );
    }
}
