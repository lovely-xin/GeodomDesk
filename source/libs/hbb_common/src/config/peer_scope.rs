//! Keep an authenticated account's device profiles together across renames.
//! An upgraded client may adopt an old directory only once, with proof.
use super::{
    store_path, try_load_path, Ab, Config, LocalConfig, PeerConfig, PeerInfoSerde, LOCAL_CONFIG,
    OVERWRITE_LOCAL_SETTINGS, PEER_CONFIG_WRITE_LOCK,
};
use anyhow::{anyhow, ensure, Result};
use std::collections::HashMap;

const OWNER: &str = "geodom-recent-sync-local-owner";
pub(super) const PREVIOUS: &str = "geodom-recent-sync-account";
const SECONDARY: &str = "极点科技：";
const DISABLED: &str = "geodom-recent-sync-disabled";
const QUEUES: [&str; 2] = ["geodom-recent-sync-removals", "geodom-recent-sync-forgotten"];
// A canonical login has no leading whitespace. Keep stable subjects out of
// that namespace, including a possible user literally named "account-id:…".
const SUBJECT: &str = "\taccount-id:";

#[derive(serde_derive::Deserialize)]
struct Profile {
    name: String,
    account_id: Option<String>,
}

impl Profile {
    fn parse(raw: &str) -> Option<Self> {
        let profile: Self = serde_json::from_str(raw).ok()?;
        (!profile.name.trim().is_empty() && !profile.name.starts_with(SUBJECT)).then_some(profile)
    }

    fn key(&self) -> Option<String> {
        match self.account_id.as_deref() {
            None => Some(self.name.clone()),
            Some(raw) if matches!(raw.len(), 32 | 36) => {
                let uuid = uuid::Uuid::parse_str(raw).ok()?;
                (!uuid.is_nil()).then(|| format!("{SUBJECT}{uuid}"))
            }
            _ => None,
        }
    }
}

fn name(options: &HashMap<String, String>) -> Option<String> {
    LocalConfig::account_key(options.get("user_info")?)
}

fn binding(account: &str) -> String {
    format!("geodom-peer-binding-{}", account_key(account))
}

// Preserve the active or archived offline actions when upgrading the *same*
// account. Never merge an unknown previous queue into the new session.
fn upgrade_owner(options: &mut HashMap<String, String>, old: &str, next: &str) {
    if options.get(PREVIOUS).is_some_and(|v| v == old) {
        options.insert(PREVIOUS.to_owned(), next.to_owned());
    } else {
        for key in QUEUES {
            if let Some(value) = options.remove(&format!("{key}-{}", account_key(old))) {
                options.entry(format!("{key}-{}", account_key(next))).or_insert(value);
            }
        }
    }
    if let Some(raw) = options.get_mut(DISABLED) {
        if let Ok(mut disabled) = serde_json::from_str::<Vec<String>>(raw) {
            for account in &mut disabled {
                if account == old {
                    *account = next.to_owned();
                }
            }
            *raw = serde_json::json!(disabled).to_string();
        }
    }
}

fn cached_personal_id(account: &str) -> bool {
    let cache = Ab::load();
    // Legacy shared books could have a reserved display name. The personal
    // book is serialized first and only its exact UUID is proof.
    cache.ab_entries.first().is_some_and(|entry| {
        entry.name == "My address book"
            && uuid::Uuid::parse_str(&entry.guid)
                .is_ok_and(|id| format!("{SUBJECT}{id}") == account)
    })
}

impl PeerConfig {
    // Keep the connection list and the recent-device sync protocol in agreement.
    pub fn is_recent_id(id: &str) -> bool {
        (6..=64).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }
}

impl PeerConfig {
    // Preserve the record, including its position in Recent. Copy only
    // user-facing settings. Login material, forwarded ports, pending jobs
    // and session permissions belong to the old connection.
    fn copy_device_preferences(&mut self, old: Self, account: &str) {
        let visited = old.recent_visit();
        let order = if visited > 0 { Some(visited) } else { old.legacy_order() };
        if let Some(at) = order {
            self.options.insert(super::LEGACY_ORDER_AT.into(), at.to_string());
        }
        if !account.is_empty() {
            self.options.insert("geodom-recent-owner".into(), account.into());
        }
        self.options.extend(old.options.into_iter().filter(|(key, _)| {
            matches!(key.as_str(), "alias" | "force-always-relay" | "codec-preference"
                | "zoom-cursor" | "custom-fps" | "i444" | "swap-left-right-mouse"
                | "collapse_toolbar" | "geodom-recent-edit-alias" | "geodom-recent-edit-force_relay"
                | "geodom-recent-edit-scroll_style" | "geodom-recent-edit-image_quality")
        }));
        self.ui_flutter.extend(old.ui_flutter.into_iter().filter(|(key, _)| {
            key.starts_with("wm_") || matches!(key.as_str(),
                "geodom-recent-edit-view_style" | "geodom-recent-edit-keyboard_mode")
        }));
        self.info = old.info;
        self.size = old.size;
        self.size_ft = old.size_ft;
        self.size_pf = old.size_pf;
        self.view_style = old.view_style;
        self.scroll_style = old.scroll_style;
        self.edge_scroll_edge_thickness = old.edge_scroll_edge_thickness;
        self.image_quality = old.image_quality;
        self.custom_image_quality = old.custom_image_quality;
        self.show_remote_cursor = old.show_remote_cursor;
        self.show_my_cursor = old.show_my_cursor;
        self.show_quality_monitor = old.show_quality_monitor;
        self.custom_resolutions = old.custom_resolutions;
        self.keyboard_mode = old.keyboard_mode;
        self.trackpad_speed = old.trackpad_speed;
        self.displays_as_individual_windows = old.displays_as_individual_windows;
        self.use_all_my_displays_for_the_remote_session = old.use_all_my_displays_for_the_remote_session;
        self.follow_remote_cursor = old.follow_remote_cursor;
        self.follow_remote_window = old.follow_remote_window;
        self.reverse_mouse_wheel = old.reverse_mouse_wheel;
        self.disable_audio = old.disable_audio;
        self.disable_clipboard = old.disable_clipboard;
        self.view_only = old.view_only;
        self.allow_swap_key = old.allow_swap_key;
    }
}

impl LocalConfig {
    pub fn is_device_id_edit(action: &str) -> bool {
        matches!(action, "replace-recent" | "replace-favorite" | "check-recent" | "check-favorite"
            | "check-recent-cloud" | "check-favorite-cloud" | "follow-recent" | "follow-recent-cloud")
    }

    /// Stable recent-list and CLI identity. Servers predating account_id
    /// continue using the canonical company-qualified login.
    pub fn account_key(user_info: &str) -> Option<String> {
        Profile::parse(user_info)?.key()
    }

    pub fn legacy_peer_owner(account: &str) -> Option<String> {
        if !account.starts_with(SUBJECT) {
            return None;
        }
        LOCAL_CONFIG.read().unwrap().options.get(&binding(account))
            .filter(|owner| owner.as_str() != account).cloned()
    }

    // Use the same serializer as other local settings. Keep the old file and
    // in-memory queues intact if writing, flushing or replacing the file fails.
    fn commit_account_change(
        expected: &str,
        update: impl FnOnce(&mut HashMap<String, String>) -> Result<()>,
    ) -> Result<()> {
        Self::commit_local_update(|config| {
            let token = config.options.get("access_token").map(String::as_str).unwrap_or_default();
            ensure!(token == expected, "Account changed during update");
            update(&mut config.options)
        })
    }

    pub const INITIAL_IMPORT: &str = "geodomdesk-initial-import";
    const IMPORT_SCOPE: &str = "geodomdesk-initial-import-scope";

    fn commit_import<T>(update: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        Self::commit_local_update(|config| {
            // Startup can fall back to defaults. Never save them over an unreadable
            // profile or another process's more recent account and favorites.
            let stored: Self = super::load_import(&Config::file_("_local"))?;
            ensure!(
                stored.options == config.options && stored.fav == config.fav,
                "Local settings changed during device import"
            );
            update(config)
        })
    }

    pub fn skip_initial_import() -> Result<()> {
        Self::commit_import(|config| {
            config.options.entry(Self::INITIAL_IMPORT.into()).or_insert_with(|| "Y".into());
            Ok(())
        })
    }

    pub fn begin_initial_import() -> Result<Option<String>> {
        Self::commit_import(|config| {
            let owner = scope(&config.options);
            ensure!(
                !matches!(owner.as_deref(), Some("pending" | "signed-out")),
                "Device account unavailable during import"
            );
            if config.options.get(Self::INITIAL_IMPORT).is_some_and(|s| s == "pending") {
                // Old pending records without an owner belong to the unscoped directory.
                ensure!(
                    config.options.get(Self::IMPORT_SCOPE) == owner.as_ref(),
                    "Device import pending for a different account"
                );
            } else {
                ensure!(!config.options.contains_key(Self::INITIAL_IMPORT), "Import already handled");
                config.options.insert(Self::INITIAL_IMPORT.into(), "pending".into());
                if let Some(key) = &owner {
                    config.options.insert(Self::IMPORT_SCOPE.into(), key.clone());
                }
            }
            Ok(owner)
        })
    }

    pub fn import_favorites(expected: &Option<String>, ids: Vec<String>) -> Result<usize> {
        Self::commit_import(|config| {
            ensure!(&scope(&config.options) == expected, "Account changed during import");
            let added = config.edit_favorites(ids, true)?;
            // Completion and favorites must survive a restart together.
            let state = config.options.get(Self::INITIAL_IMPORT).map(String::as_str);
            if state == Some("failed")
                || (state == Some("pending") && config.options.get(Self::IMPORT_SCOPE) == expected.as_ref())
            {
                config.options.insert(Self::INITIAL_IMPORT.into(), "Y".into());
                config.options.remove(Self::IMPORT_SCOPE);
            }
            Ok(added)
        })
    }

    fn scoped_favorites(&self) -> Result<(Option<String>, Vec<String>)> {
        let key = scope(&self.options).map(|name| format!("favorites-{name}"));
        let favorites = match &key {
            Some(k) => self.options.get(k).map(|value| serde_json::from_str(value))
                .transpose()?.unwrap_or_default(),
            None => self.fav.clone(),
        };
        Ok((key, favorites))
    }

    fn save_favorites(&mut self, key: Option<String>, favorites: Vec<String>) -> Result<()> {
        if let Some(k) = key {
            self.options.insert(k, serde_json::to_string(&favorites)?);
        } else {
            self.fav = favorites;
        }
        Ok(())
    }

    fn edit_favorites(&mut self, ids: Vec<String>, add: bool) -> Result<usize> {
        let (key, mut favorites) = self.scoped_favorites()?;
        let before = favorites.len();
        if add {
            let mut known: std::collections::HashSet<_> = favorites.iter().cloned().collect();
            favorites.extend(ids.into_iter().filter(|id| known.insert(id.clone())));
        } else {
            let removed: std::collections::HashSet<_> = ids.into_iter().collect();
            favorites.retain(|id| !removed.contains(id));
        }
        let changed = favorites.len().abs_diff(before);
        if changed > 0 {
            self.save_favorites(key, favorites)?;
        }
        Ok(changed)
    }

    fn check_session(&self, expected: &str, account: &str) -> Result<()> {
        let token = self.options.get("access_token").map(String::as_str).unwrap_or_default();
        ensure!(expected == token && if token.is_empty() {
            account.is_empty()
        } else {
            name(&self.options).as_deref() == Some(account)
        }, "Device account changed");
        Ok(())
    }

    // The account service commits the move atomically. A check must not
    // mutate favorites, files or the queue while that decision is pending.
    fn replace_device_id(
        expected: &str,
        account: &str,
        action: &str,
        ids: &[String],
        sync: bool,
        moved_at: u64,
    ) -> Result<()> {
        use std::fs;
        let [old, new] = ids else { return Err(anyhow!("Invalid ID")); };
        let local = Config::get_id_or(String::new());
        ensure!(PeerConfig::is_recent_id(old) && PeerConfig::is_recent_id(new)
            && old != new && *old != local && *new != local, "Invalid ID");
        let check = action.starts_with("check-");
        let cloud_only = action.ends_with("-cloud");
        let following = action.starts_with("follow-");
        ensure!(sync || !(check || cloud_only || following), "Account sync unavailable");
        ensure!(!following || moved_at > 0, "Missing move revision");
        let mut clean = PeerConfig::default();
        let _writer = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let mut staged = None;
        let result = Self::commit_local_update(|config| {
            config.check_session(expected, account)?;
            if sync || (!account.is_empty()
                && config.options.get(PREVIOUS).is_some_and(|v| v == account)) {
                for key in QUEUES {
                    let pending = config.recent_queue(account, key)?;
                    ensure!(!pending.contains_key(old) && !pending.contains_key(new), "Pending device action");
                }
            }
            if sync {
                if let Some(raw) = config.options.get(DISABLED).filter(|s| !s.is_empty()) {
                    let disabled: Vec<String> = serde_json::from_str(raw)?;
                    ensure!(!disabled.iter().any(|id| id == account), "Account sync disabled");
                }
            }
            let owner = scope(&config.options);
            let source = PeerConfig::scoped_path(old, owner.as_deref());
            let target = PeerConfig::scoped_path(new, owner.as_deref());
            ensure!(!target.try_exists()?, "Already exists");
            let (key, mut favorites) = config.scoped_favorites()?;
            ensure!(!favorites.contains(new), "Already exists");
            let favorite = favorites.iter().position(|id| id == old);
            ensure!(!action.contains("-favorite") || favorite.is_some(), "Favorite changed");
            if cloud_only {
                // No local profile is needed to edit a row in the personal
                // history. Never create one by copying cloud access data.
                ensure!(!source.try_exists()?, "Device changed");
            } else {
                let meta = fs::symlink_metadata(&source)?;
                ensure!(meta.is_file() && !meta.permissions().readonly(), "Read-only");
                let mut previous: PeerConfig = super::load_import(&source)?;
                ensure!(!previous.info.platform.is_empty() && previous.transfer.read_jobs.is_empty()
                    && previous.transfer.write_jobs.is_empty(), "Device is not editable");
                if let Some(owner) = previous.options.get("geodom-recent-owner") {
                    ensure!(owner == account || (account.starts_with(SUBJECT)
                        && config.options.get(&binding(account)) == Some(owner)), "Device account changed");
                }
                // A later connection to the old ID is a separate device.
                ensure!(!following || previous.recent_visit() <= moved_at, "Device revisited");
                previous.pin_legacy_order(&source);
                clean.copy_device_preferences(previous, account);
            }
            if check {
                return Ok(());
            }
            if let Some(slot) = favorite {
                favorites[slot] = new.clone();
                config.save_favorites(key, favorites)?;
            }
            if cloud_only {
                return Ok(());
            }
            let temp = Config::staging_dir(&target)?;
            let file = Config::stage_file(&temp, &target, &clean)?;
            // Publishing with a hard link fails if another writer won the race.
            fs::hard_link(file, &target)?;
            let backup = source.with_extension(format!("pending-{}", uuid::Uuid::new_v4()));
            if let Err(error) = fs::rename(&source, &backup) {
                fs::remove_file(target)?;
                return Err(error.into());
            }
            staged = Some((source, backup, target));
            Ok(())
        });
        if let Some((source, backup, target)) = staged {
            if result.is_err() {
                fs::rename(backup, source)?;
                fs::remove_file(target)?;
            } else if fs::remove_file(backup).is_err() {
                log::warn!("Could not clean up the previous device profile");
            }
        }
        result
    }

    /// Pin asynchronous bridge actions to the account that originated them.
    /// In particular, do not apply an old full favorites list to a new owner.
    pub fn edit_devices(
        expected: &str,
        account: &str,
        action: &str,
        ids: Vec<String>,
        sync: bool,
        seen_revision: u64,
    ) -> Result<()> {
        if Self::is_device_id_edit(action) {
            return Self::replace_device_id(expected, account, action, &ids, sync, seen_revision);
        }
        if matches!(action, "favorite" | "unfavorite") {
            return Self::commit_local_update(|config| {
                config.check_session(expected, account)?;
                config.edit_favorites(ids, action == "favorite")?;
                Ok(())
            });
        }
        let key = match action {
            "remove" => QUEUES[0],
            "forget" if ids.len() == 1 => QUEUES[1],
            _ => return Err(anyhow!("Unknown device action")),
        };
        ensure!(ids.iter().all(|id| !id.is_empty()), "Missing device ID");
        if sync {
            ensure!(!OVERWRITE_LOCAL_SETTINGS.read().unwrap().contains_key(key), "Managed setting");
        }
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let forgotten = (action == "forget").then(|| ids[0].clone());
        let mut backups = Vec::new();
        let mut failed = false;
        let result = Self::commit_local_update(|config| {
            config.check_session(expected, account)?;
            let mut pending = if sync {
                config.recent_queue(account, key)?
            } else {
                HashMap::new()
            };
            let owner = scope(&config.options);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
            for id in ids {
                let path = PeerConfig::scoped_path(&id, owner.as_deref());
                let forget = action == "forget";
                // Clearing a credential wins a tie with the revision the user saw.
                let mut revision = pending.get(&id).map_or(now, |v| now.max(v.saturating_add(1)));
                if forget {
                    revision = revision.max(seen_revision);
                }
                // Keep the original ciphertext until the whole batch is durable.
                // Locked profiles stay local and must not enter the cloud queue.
                if sync {
                    let backup = path.with_extension(format!("pending-{}", uuid::Uuid::new_v4()));
                    match std::fs::symlink_metadata(&path) {
                        Ok(meta) if meta.is_file() && std::fs::rename(&path, &backup).is_ok() => {
                            backups.push((path.clone(), backup.clone()));
                            if forget {
                                revision = Self::forget_password(&backup, &path, revision)?;
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                        _ => {
                            failed = true;
                            continue;
                        }
                    }
                    pending.insert(id, revision);
                } else if forget {
                    Self::forget_password(&path, &path, revision)?;
                } else if let Err(err) = std::fs::remove_file(path) {
                    failed |= err.kind() != std::io::ErrorKind::NotFound;
                }
            }
            if sync && !pending.is_empty() {
                config.options.insert(key.into(), serde_json::to_string(&pending)?);
            }
            Ok(())
        });
        for (path, backup) in backups {
            let finish = if result.is_ok() {
                std::fs::remove_file(backup)
            } else {
                std::fs::rename(backup, path)
            };
            if let Err(err) = finish {
                log::error!("Failed to finish a recent device change: {err}");
                failed = true;
            }
        }
        result?;
        ensure!(!failed, "Some local device records could not be updated");
        if let Some(id) = forgotten {
            super::NEW_STORED_PEER_CONFIG.lock().unwrap().insert(id);
        }
        Ok(())
    }

    fn forget_password(
        source: &std::path::Path,
        path: &std::path::Path,
        revision: u64,
    ) -> Result<u64> {
        // This file is still encrypted. Do not alter trust or OS credentials.
        let mut peer: PeerConfig = try_load_path(source)?;
        peer.pin_legacy_order(source);
        let revision = revision.max(peer.credential_revision().unwrap_or_default());
        peer.password.clear();
        peer.options.remove(super::RECENT_HASH_EDIT);
        peer.options.insert(super::RECENT_CREDENTIAL_AT.into(), revision.to_string());
        Config::store_atomic(path.to_owned(), &peer)?;
        Ok(revision)
    }

    fn recent_queue(&self, account: &str, key: &str) -> Result<HashMap<String, u64>> {
        ensure!(!account.is_empty() && self.options.get(PREVIOUS).is_some_and(|owner| owner == account),
            "Recent queue owner changed");
        match self.options.get(key).filter(|v| !v.is_empty()) {
            Some(value) => Ok(serde_json::from_str(value)?),
            None => Ok(HashMap::new()),
        }
    }

    pub fn confirm_recent(
        expected: &str,
        account: &str,
        removed: HashMap<String, u64>,
        forgotten: HashMap<String, u64>,
    ) -> Result<()> {
        // Other windows can enqueue an edit after a server reply, even if
        // Dart serializes callbacks in this isolate. Compare under the writer lock.
        Self::commit_local_update(|config| {
            config.check_session(expected, account)?;
            for (key, confirmed) in [(QUEUES[0], removed), (QUEUES[1], forgotten)] {
                if confirmed.is_empty() {
                    continue;
                }
                let mut pending = config.recent_queue(account, key)?;
                let count = pending.len();
                pending.retain(|id, revision| confirmed.get(id) != Some(revision));
                if pending.len() != count {
                    config.options.insert(key.into(), serde_json::to_string(&pending)?);
                }
            }
            Ok(())
        })
    }

    fn commit_local_update<T>(update: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let mut config = LOCAL_CONFIG.write().unwrap();
        let mut next = config.clone();
        let result = update(&mut next)?;
        if next.options == config.options && next.fav == config.fav {
            return Ok(result);
        }
        Config::store_atomic(Config::file_("_local"), &next)?;
        *config = next;
        Ok(result)
    }

    /// Commit token, profile, directory binding and both queues in one write.
    /// Only /currentUser for an already stored token may certify an old login.
    pub fn set_account_session(
        expected: &str,
        token: &str,
        user_info: &str,
        refresh: bool,
    ) -> Result<()> {
        let locked = OVERWRITE_LOCAL_SETTINGS.read().unwrap();
        ensure!(!locked.contains_key("access_token") && !locked.contains_key("user_info"),
            "Account settings are managed");
        drop(locked);
        if token.is_empty() {
            return Self::commit_account_change(expected, |options| {
                bind_owner(options);
                options.remove("access_token");
                options.remove("user_info");
                Ok(())
            });
        }
        let profile = Profile::parse(user_info).ok_or_else(|| anyhow!("Invalid account profile"))?;
        let account = profile.key().ok_or_else(|| anyhow!("Invalid account identifier"))?;
        let stable = account.starts_with(SUBJECT);
        let marker = binding(&account);
        // Do not decrypt the address book on normal refreshes or while
        // holding the settings lock.
        let cached = stable && Self::get_option(&marker).is_empty() && cached_personal_id(&account);
        Self::commit_account_change(expected, |options| {
            bind_owner(options);
            let old = name(options);
            if refresh {
                ensure!(expected == token, "Unexpected refresh token");
                if let Some(previous) = old.as_deref() {
                    ensure!(previous == account || (!previous.starts_with(SUBJECT)
                        && previous == profile.name), "Account changed during refresh");
                }
            }
            if stable && !options.contains_key(&marker) {
                let claimed = binding(&profile.name);
                let verified = refresh && old.as_deref() == Some(profile.name.as_str());
                if (verified || cached) && !options.contains_key(&claimed) {
                    if !profile.name.starts_with(SECONDARY) && !options.contains_key(OWNER) {
                        let owner = options.get(PREVIOUS)
                            .filter(|v| !v.starts_with(SECONDARY) && !v.starts_with(SUBJECT))
                            .cloned().unwrap_or_else(|| profile.name.clone());
                        options.insert(OWNER.to_owned(), owner);
                    }
                    upgrade_owner(options, &profile.name, &account);
                    options.insert(claimed, account.clone());
                    options.insert(marker, profile.name.clone());
                } else {
                    // A later cache created by this fresh login is not proof
                    // of ownership of a pre-upgrade directory.
                    options.insert(marker, account.clone());
                }
            }
            options.insert("user_info".into(), user_info.to_owned());
            options.insert("access_token".into(), token.to_owned());
            bind_owner(options);
            switch_recent_owner(options, &account);
            options.insert(PREVIOUS.to_owned(), account);
            Ok(())
        })
    }

    pub fn set_recent_option(expected: &str, account: &str, key: &str, value: &str) -> Result<()> {
        ensure!(!expected.is_empty() && (key == PREVIOUS || key == DISABLED || QUEUES.contains(&key)),
            "Invalid recent setting");
        ensure!(!OVERWRITE_LOCAL_SETTINGS.read().unwrap().contains_key(key), "Managed setting");
        Self::commit_account_change(expected, |options| {
            ensure!(name(options).as_deref() == Some(account), "Recent account changed");
            if key == PREVIOUS {
                ensure!(value == account, "Wrong recent owner");
                switch_recent_owner(options, account);
            } else if key != DISABLED {
                ensure!(options.get(PREVIOUS).is_some_and(|owner| owner == account),
                    "Recent queue owner changed");
            }
            options.insert(key.to_owned(), value.to_owned());
            Ok(())
        })
    }
}

// Record the original owner before any account switch, even when recent sync
// is unavailable. Never give a secondary account the unscoped peer directory.
pub(super) fn bind_owner(options: &mut HashMap<String, String>) {
    if options.get(OWNER).is_some_and(|v| !v.is_empty())
        || !options.get("access_token").is_some_and(|v| !v.is_empty())
    {
        return;
    }
    let previous = options
        .get(PREVIOUS)
        .filter(|v| !v.is_empty() && !v.starts_with(SECONDARY) && !v.starts_with(SUBJECT));
    if let Some(owner) = previous
        .cloned()
        .or_else(|| name(options).filter(|v| !v.starts_with(SECONDARY) && !v.starts_with(SUBJECT)))
    {
        options.insert(OWNER.to_owned(), owner);
    }
}

pub(super) fn scope(options: &HashMap<String, String>) -> Option<String> {
    let get = |key: &str| options.get(key).map(String::as_str).unwrap_or_default();
    let legacy = get(OWNER);
    let last = get(PREVIOUS);
    if get("access_token").is_empty() {
        return (!legacy.is_empty() || !last.is_empty()).then(|| "signed-out".to_owned());
    }
    let Some(name) = name(options) else {
        return Some("pending".to_owned());
    };
    let stable = name.starts_with(SUBJECT);
    let name = if stable {
        match options.get(&binding(&name)) {
            Some(alias) if alias != &name => alias.clone(),
            _ => return Some(format!("account-{}", account_key(&name))),
        }
    } else {
        // A server downgrade cannot re-open a directory claimed by a UUID.
        if options.contains_key(&binding(&name)) {
            return Some(format!("legacy-{}", account_key(&name)));
        }
        name
    };
    let owner = if legacy.is_empty() { last } else { legacy };
    if !name.starts_with(SECONDARY)
        && (owner.is_empty() || owner.starts_with(SECONDARY) || name == owner)
    {
        return None;
    }
    Some(account_key(&name))
}

fn account_key(name: &str) -> String {
    // Opaque, case-stable path components also work on Windows volumes.
    let digest = sodiumoxide::crypto::hash::sha256::hash(name.as_bytes());
    sodiumoxide::hex::encode(digest.0)
}

// Keep the legacy active keys for existing readers. Archive only outstanding
// operations, in the same config write as the owner change. The login token
// and profile may already be for the *next* account when this runs.
pub(super) fn switch_recent_owner(options: &mut HashMap<String, String>, next: &str) {
    let previous = options.get(PREVIOUS).map(String::as_str).unwrap_or_default();
    if previous == next {
        return;
    }
    let previous = (!previous.is_empty()).then(|| account_key(previous));
    let next = (!next.is_empty()).then(|| account_key(next));
    for key in QUEUES {
        let active = options.remove(key);
        if let Some(owner) = &previous {
            let archive = format!("{key}-{owner}");
            if let Some(value) = active.filter(|s| !s.is_empty() && s != "{}") {
                options.insert(archive, value);
            } else {
                options.remove(&archive);
            }
        }
        if let Some(owner) = &next {
            if let Some(value) = options.remove(&format!("{key}-{owner}")) {
                options.insert(key.to_owned(), value);
            }
        }
    }
}

/// Pin a trust exchange to the account that initiated it, including late replies.
#[derive(Clone)]
pub struct PeerTrustStore {
    id: String,
    scope: Option<String>,
}

impl PeerTrustStore {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            scope: PeerConfig::scope(),
        }
    }

    pub fn load(&self) -> crate::ResultType<String> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        if self.scope != PeerConfig::scope() {
            return Ok(String::new());
        }
        let path = PeerConfig::scoped_path(&self.id, self.scope.as_deref());
        let config: PeerConfig = try_load_path(path)?;
        Ok(config.trusted_device_v2)
    }

    pub fn save(&self, value: String, info: PeerInfoSerde) -> crate::ResultType<()> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        if self.scope != PeerConfig::scope() {
            return Err(anyhow::anyhow!("Account changed during device enrollment"));
        }
        let path = PeerConfig::scoped_path(&self.id, self.scope.as_deref());
        let mut config: PeerConfig = try_load_path(path.clone())?;
        config.pin_legacy_order(&path);
        config.trusted_device_v2 = value;
        config.info = info;
        store_path(path, config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgetting_from_a_staged_legacy_profile_keeps_its_order() {
        let root = tempfile::tempdir().unwrap();
        let staged = root.path().join("saved.toml");
        let dest = root.path().join("peer.toml");
        let mut old = PeerConfig::default();
        old.info.platform = "Linux".into();
        old.password = vec![1; 32];
        store_path(staged.clone(), old).unwrap();
        let order = PeerConfig::modified_ms(&staged).unwrap();

        LocalConfig::forget_password(&staged, &dest, order + 10).unwrap();
        let saved: PeerConfig = try_load_path(&dest).unwrap();
        assert_eq!(saved.legacy_order(), Some(order));
        assert_eq!(saved.recent_visit(), 0);
        assert_eq!(saved.credential_revision(), Some(order + 10));
        assert!(saved.password.is_empty());
    }

    #[test]
    fn original_profile_is_bound_even_before_recent_sync_runs() {
        let mut settings = HashMap::new();
        settings.insert("user_info".into(), r#"{"name":"极点科技：同名"}"#.into());
        settings.insert("access_token".into(), "session".into());
        bind_owner(&mut settings);
        assert!(!settings.contains_key(OWNER));
        settings.insert("user_info".into(), r#"{"name":"同名"}"#.into());
        bind_owner(&mut settings);
        assert_eq!(settings[OWNER], "同名");
        settings.insert("user_info".into(), r#"{"name":"另一人"}"#.into());
        bind_owner(&mut settings);
        assert_eq!(settings[OWNER], "同名");
        assert!(scope(&settings).is_some());
        settings.remove(OWNER);
        settings.insert(PREVIOUS.into(), "老账号".into());
        bind_owner(&mut settings);
        assert_eq!(settings[OWNER], "老账号");
    }

    #[test]
    fn only_the_legacy_owner_reuses_the_unqualified_directory() {
        let mut settings = HashMap::new();
        assert_eq!(scope(&settings), None);
        settings.insert("access_token".into(), "session".into());
        assert_eq!(scope(&settings).as_deref(), Some("pending"));
        settings.insert("user_info".into(), r#"{"name":"极点科技：同名"}"#.into());
        let jdkj = scope(&settings).unwrap();
        assert_eq!(jdkj.len(), 64);
        assert!(jdkj.bytes().all(|c| c.is_ascii_hexdigit()));
        settings.insert("geodom-recent-sync-account".into(), "极点科技：同名".into());
        settings.insert("user_info".into(), r#"{"name":"同名"}"#.into());
        assert_eq!(scope(&settings), None);
        settings.insert("geodom-recent-sync-local-owner".into(), "同名".into());
        settings.insert("user_info".into(), r#"{"name":"另一人"}"#.into());
        let alternate = scope(&settings).unwrap();
        assert_ne!(alternate, jdkj);
        settings.insert("access_token".into(), "another session".into());
        settings.insert("user_info".into(), r#"{"name":"极点科技：同名"}"#.into());
        assert_eq!(scope(&settings).unwrap(), jdkj);
        settings.remove("access_token");
        assert_eq!(scope(&settings).as_deref(), Some("signed-out"));
    }
}
