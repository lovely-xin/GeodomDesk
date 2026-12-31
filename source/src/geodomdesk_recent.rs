//! Account-scoped recent device metadata and portable connection preferences.
use hbb_common::config::{Ab, AbPeer, LocalConfig, PeerConfig, RECENT_CREDENTIAL_AT};
use hbb_common::sodiumoxide::base64::{decode, Variant};
use serde_derive::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const FIELD: &str = "geodom_recent";
const ACCOUNT_OPTION: &str = "geodom-recent-sync-account";
const LOCAL_OWNER_OPTION: &str = "geodom-recent-sync-local-owner";
const DISABLED_OPTION: &str = "geodom-recent-sync-disabled";
const PEER_OWNER: &str = "geodom-recent-owner";
const REMOVALS_OPTION: &str = "geodom-recent-sync-removals";
const FORGOTTEN_OPTION: &str = "geodom-recent-sync-forgotten";
const MAX_PROFILE_BYTES: usize = 2048;

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Profile {
    timestamp: u64,
    #[serde(skip_serializing)]
    visit: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    hash_updated_at: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    edited_fields: Vec<String>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    edit_versions: HashMap<String, u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edit_versions_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset_at: Option<u64>,
    removed: bool,
    view_style: String,
    scroll_style: String,
    image_quality: String,
    keyboard_mode: String,
    force_relay: bool,
}

impl Profile {
    // Older writers may advance the row and leave an earlier visit marker in it.
    fn display_time(&self) -> u64 {
        if self.visit.get("revision").and_then(|v| v.as_u64()) == Some(self.timestamp) {
            if let Some(at) = self.visit.get("at").and_then(|v| v.as_u64()) {
                if at > self.reset_at.unwrap_or_default() && at < self.timestamp {
                    return at;
                }
            }
        }
        self.timestamp
    }

    // Older writers can advance the row without updating its field map.
    fn edited_at(&self, key: &str) -> Option<u64> {
        if !self.edited_fields.iter().any(|field| field == key) {
            return None;
        }
        let version = self.edit_versions.get(key).copied().filter(|&v| {
            v > 0 && v <= self.timestamp
                && self.edit_versions_at.unwrap_or(self.timestamp) == self.timestamp
        });
        Some(version.unwrap_or(self.timestamp))
    }

    // As in RecentPeerSnapshot, an alias or settings edit does not prove
    // the peer was visited again. A local visit is merged independently.
    fn follows_removal(&self, deleted: u64) -> bool {
        self.timestamp > deleted
            && (self.removed
                || self.reset_at.is_some_and(|at| at >= deleted && at < self.timestamp))
    }

    fn credential_time(&self) -> u64 {
        self.hash_updated_at.unwrap_or(self.timestamp).min(self.timestamp)
    }
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

fn device_id(id: &str) -> bool {
    PeerConfig::is_recent_id(id)
}

// A settings edit is not proof of a visit. Do not replace a known device
// or resurrect a removed ID after the deletion history was compacted.
#[cfg(feature = "flutter")]
pub(crate) fn can_add_device_id(id: &str) -> bool {
    cached_account_peers().map_or(true, |(_, peers, floor)| {
        floor == 0 && !peers.iter().any(|peer| peer.id == id)
    })
}

fn preference(value: &str) -> &str {
    if value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        value
    } else {
        ""
    }
}

fn parse(value: &str) -> Option<Profile> {
    if value.len() > MAX_PROFILE_BYTES {
        return None;
    }
    let profile: Profile = serde_json::from_str(value).ok()?;
    (profile.timestamp > 0
        && profile.timestamp <= millis(SystemTime::now()).saturating_add(300_000))
    .then_some(profile)
}

const EDIT_PREFIX: &str = "geodom-recent-edit-";

pub(crate) fn mark_preference(peer: &mut PeerConfig, field: &str) {
    let key = match field {
        "force-always-relay" => "force_relay",
        "alias" | "scroll_style" | "image_quality" => field,
        _ => return,
    };
    peer.options.insert(format!("{EDIT_PREFIX}{key}"), millis(SystemTime::now()).to_string());
}

fn set_credential_revision(peer: &mut PeerConfig, revision: u64, authored: bool) {
    peer.options.insert(RECENT_CREDENTIAL_AT.into(), revision.to_string());
    let key = format!("{EDIT_PREFIX}hash");
    if authored {
        peer.options.insert(key, revision.to_string());
    } else {
        peer.options.remove(&key);
    }
}

pub(crate) fn mark_imported_credential(peer: &mut PeerConfig, modified: Option<SystemTime>) {
    // Importing a pre-existing file is not a fresh user confirmation.
    set_credential_revision(peer, modified.map(millis).unwrap_or_default(), false);
}

pub(crate) fn mark_saved_credential(peer: &mut PeerConfig) {
    let now = millis(SystemTime::now());
    let last = peer.credential_revision().unwrap_or_default();
    set_credential_revision(peer, now.max(last.saturating_add(1)), !peer.password.is_empty());
}

pub(crate) fn discard_credential_edit(peer: &mut PeerConfig) {
    // A fallback from the personal book or a preset is not a new selection.
    peer.options.remove(&format!("{EDIT_PREFIX}hash"));
}

// Only explicit selections carry an edit time. A compatibility fallback
// that changes the selected value must not inherit that revision.
fn edit_time(peer: &PeerConfig, field: &str) -> Option<u64> {
    let key = format!("{EDIT_PREFIX}{field}");
    if matches!(field, "keyboard_mode" | "view_style") {
        let (time, selected) = peer.ui_flutter.get(&key)?.split_once(' ')?;
        let current = if field == "keyboard_mode" {
            &peer.keyboard_mode
        } else {
            &peer.view_style
        };
        return (selected == current).then_some(time)?.parse().ok();
    }
    peer.options.get(&key)?.parse().ok()
}

#[cfg(any(feature = "flutter", test))]
fn edit_times(peer: &PeerConfig, timestamp: u64) -> HashMap<&'static str, u64> {
    ["alias", "view_style", "keyboard_mode", "image_quality", "scroll_style", "force_relay", "hash"]
        .into_iter()
        .filter_map(|field| Some((field, edit_time(peer, field)?.min(timestamp))))
        .collect()
}

// A new save can follow a clear issued by a slightly faster clock. Preserve
// that ordering even when the file system timestamp has not caught up yet.
fn record_time(modified: SystemTime, peer: &PeerConfig) -> u64 {
    let time = millis(modified);
    edit_time(peer, "hash")
        .filter(|&at| at > time && at <= time.saturating_add(300_000))
        .unwrap_or(time)
}

pub(crate) fn record(id: &str, modified: SystemTime, peer: &PeerConfig) -> Option<String> {
    if !device_id(id) || peer.info.platform.is_empty() {
        return None;
    }
    let profile = Profile {
        timestamp: record_time(modified, peer),
        view_style: preference(&peer.view_style).to_owned(),
        scroll_style: preference(&peer.scroll_style).to_owned(),
        image_quality: preference(&peer.image_quality).to_owned(),
        keyboard_mode: preference(&peer.keyboard_mode).to_owned(),
        force_relay: peer
            .options
            .get("force-always-relay")
            .is_some_and(|value| value == "Y"),
        ..Profile::default()
    };
    let encoded = serde_json::to_string(&profile).ok()?;
    parse(&encoded).map(|_| encoded)
}

pub(crate) fn signed_in_account() -> Option<String> {
    recent_session().1
}

fn account_name(info: &str) -> Option<String> {
    LocalConfig::account_key(info)
}

pub(crate) fn recent_session() -> (String, Option<String>) {
    let [token, info] = LocalConfig::option_snapshot(["access_token", "user_info"]);
    let name = if token.is_empty() { None } else { account_name(&info) };
    (token, name)
}

pub(crate) fn mark_new_peer(peer: &mut PeerConfig) {
    if peer.info.platform.is_empty()
        && peer.password.is_empty()
        && !peer.options.contains_key(PEER_OWNER)
    {
        if let Some(owner) = signed_in_account() {
            peer.options.insert(PEER_OWNER.to_owned(), owner);
        }
    }
}

pub(crate) fn mark_visited(peer: &mut PeerConfig) {
    peer.options.insert(
        hbb_common::config::RECENT_VISITED_AT.into(),
        millis(SystemTime::now()).to_string(),
    );
}

// A profile created before per-file ownership was introduced may still be
// untagged. Only the original shared directory needs its recorded legacy owner.
fn untagged_owner(account: &str) -> String {
    if PeerConfig::scope().is_some() {
        account.to_owned()
    } else {
        LocalConfig::get_option(LOCAL_OWNER_OPTION)
    }
}

fn owns_peer(peer: &PeerConfig, account: &str, legacy_owner: &str) -> bool {
    let owner = peer.options.get(PEER_OWNER).map_or(legacy_owner, String::as_str);
    owner == account || LocalConfig::legacy_peer_owner(account).as_deref() == Some(owner)
}

pub(crate) fn export_record(id: &str, modified: SystemTime, peer: &PeerConfig) -> Option<String> {
    let account = signed_in_account()?;
    if !peer.is_current_scope() {
        return None;
    }
    let legacy_owner = untagged_owner(&account);
    owns_peer(peer, &account, &legacy_owner)
        .then(|| record(id, modified, peer))
        .flatten()
}

#[cfg(any(feature = "flutter", test))]
#[derive(Deserialize)]
struct ExportQuery {
    token: String,
    account: String,
    floor: u64,
    known: HashMap<String, u64>,
    urgent: HashMap<String, u64>,
    #[serde(default)]
    removed: HashMap<String, u64>,
    // The controller records which file versions it compared with the
    // individual cloud fields this session. Only file times cross this bridge.
    #[serde(default)]
    reviewed: Option<HashMap<String, u64>>,
    // Passive writes can be newer than the cloud revision. Only that exact
    // file can be skipped if a clock correction moves the next visit back.
    #[serde(default)]
    unchanged: HashMap<String, u64>,
}

#[cfg(any(feature = "flutter", test))]
impl ExportQuery {
    fn needs(&self, id: &str, time: SystemTime) -> bool {
        let revision = millis(time);
        let urgent = self.urgent.get(id);
        if urgent.is_none() && self.unchanged.get(id) == Some(&revision) {
            return false;
        }
        let known = self.known.get(id);
        device_id(id)
            && (revision > known.copied().unwrap_or(self.floor)
                || urgent.is_some_and(|&action| revision > action)
                || (known.is_some() && !self.removed.contains_key(id)
                    && self.reviewed.as_ref().is_some_and(|reviewed| {
                        revision > reviewed.get(id).copied().unwrap_or_default()
                    })))
    }

    // Filter before counting the batch. Otherwise 33 later settings writes on
    // deleted devices could permanently displace a legitimate new visit.
    fn permits(&self, id: &str, peer: &PeerConfig) -> bool {
        let removed = self.removed.get(id).copied().unwrap_or_else(|| {
            if self.known.contains_key(id) { 0 } else { self.floor }
        });
        removed == 0 || peer.recent_visit() > removed
    }
}

// Leave the legacy address-book filter and the independently consumed
// NEW_STORED_PEER_CONFIG list alone. A quiet poll reads directory metadata
// only. Decrypt a bounded batch of changed profiles plus pending actions.
#[cfg(feature = "flutter")]
pub(crate) fn sync_records(raw: &str) -> Option<String> {
    const LIMIT: usize = 32;
    let query: ExportQuery = serde_json::from_str(raw).ok()?;
    let current = || {
        let (token, account) = recent_session();
        token == query.token && account.as_ref() == Some(&query.account)
    };
    if !current() {
        return None;
    }
    let mut paths = PeerConfig::get_vec_id_modified_time_path(&None);
    paths.retain(|(id, time, _)| query.needs(id, *time));
    if !query.urgent.is_empty() || query.reviewed.is_some() {
        // Active local changes go before checking older files for offline edits.
        paths.sort_by_key(|(id, time, _)| {
            (!query.urgent.contains_key(id), millis(*time) <= query.known.get(id).copied().unwrap_or_default())
        });
    }
    let legacy_owner = untagged_owner(&query.account);
    let alias = LocalConfig::legacy_peer_owner(&query.account);
    let mut rows = Vec::new();
    let mut start = 0;
    let limit = LIMIT + query.urgent.len();
    while start < paths.len() && rows.len() <= limit {
        if !current() {
            return None;
        }
        let end = (start + limit + 1 - rows.len()).min(paths.len());
        let (batch, next) = PeerConfig::batch_peers(&paths, start, Some(end));
        start = next;
        for (id, modified, peer) in batch {
            let owner = peer.options.get(PEER_OWNER).unwrap_or(&legacy_owner);
            if (owner != &query.account && alias.as_ref() != Some(owner))
                || !query.permits(&id, &peer)
            {
                continue;
            }
            let Some(profile) = record(&id, modified, &peer) else { continue; };
            let times = edit_times(&peer, record_time(modified, &peer));
            let visited = peer.recent_visit();
            let legacy_order = peer.legacy_order();
            let mut row = crate::ui_interface::peer_to_map(id, peer);
            row.insert(FIELD, profile);
            if visited > 0 {
                row.insert("geodom_visited_at", visited.to_string());
            } else if let Some(at) = legacy_order {
                row.insert("geodom_legacy_order", at.to_string());
            }
            if !times.is_empty() {
                row.insert("geodom_edit_times", serde_json::to_string(&times).ok()?);
            }
            rows.push(row);
        }
    }
    if !current() {
        return None;
    }
    serde_json::to_string(&rows).ok()
}

#[derive(Debug, Default, Deserialize, Serialize, Clone)]
struct RecentCache {
    #[serde(default, skip_serializing)]
    access_token: String,
    #[serde(default)]
    token_digest: Option<[u8; 32]>,
    #[serde(default)]
    history_floor: u64,
    #[serde(default)]
    peers: Vec<AbPeer>,
}

struct CachedRecentPeers {
    token_digest: [u8; 32],
    owner: String,
    modified: Option<SystemTime>,
    len: u64,
    history_floor: u64,
    peers: Arc<Vec<AbPeer>>,
}

static RECENT_CACHE: std::sync::Mutex<Option<CachedRecentPeers>> = std::sync::Mutex::new(None);

pub(crate) fn save_cache(raw: &str) -> hbb_common::ResultType<()> {
    let trimmed = raw.trim();
    let encoded = if trimmed.is_empty() {
        String::new()
    } else {
        let mut cache: RecentCache = serde_json::from_str(trimmed)?;
        let token = std::mem::take(&mut cache.access_token);
        if token.is_empty() || token != LocalConfig::get_option("access_token") {
            hbb_common::bail!("Recent session changed before committing the snapshot");
        }
        cache.token_digest =
            Some(hbb_common::sodiumoxide::crypto::hash::sha256::hash(token.as_bytes()).0);
        serde_json::to_string(&cache)?
    };
    Ab::store_recent(encoded)?;
    *RECENT_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = None;
    Ok(())
}

pub(crate) fn account_peers() -> (Vec<AbPeer>, u64) {
    // The list takes ownership of its rows. Single-device lookups below
    // share the immutable snapshot and clone only the selected record.
    cached_account_peers()
        .map(|(_, peers, floor)| (peers.as_ref().clone(), floor))
        .unwrap_or_default()
}

fn cached_account_peers() -> Option<(String, Arc<Vec<AbPeer>>, u64)> {
    let [token, info, owner, disabled] = LocalConfig::option_snapshot([
        "access_token", "user_info", ACCOUNT_OPTION, DISABLED_OPTION,
    ]);
    let disabled: Vec<String> = serde_json::from_str(&disabled).unwrap_or_default();
    if token.is_empty()
        || owner.is_empty()
        || disabled.contains(&owner)
        || account_name(&info).as_deref() != Some(owner.as_str())
    {
        return None;
    }
    let token_digest = hbb_common::sodiumoxide::crypto::hash::sha256::hash(token.as_bytes()).0;
    let recent_path = Ab::recent_path();
    let (modified, len) = match std::fs::metadata(&recent_path) {
        Ok(meta) => (meta.modified().ok(), meta.len()),
        Err(_) => (None, 0),
    };
    if let Some(cached) = RECENT_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()
    {
        if cached.token_digest == token_digest
            && cached.owner == owner
            && cached.modified == modified
            && cached.len == len
        {
            return Some((token, cached.peers.clone(), cached.history_floor));
        }
    }
    let raw = Ab::load_recent();
    let cache: RecentCache = serde_json::from_str(&raw).unwrap_or_default();
    if !cache.token_digest.map_or_else(|| cache.access_token == token, |digest| digest == token_digest) {
        return None;
    }
    let peers: Vec<AbPeer> = cache
        .peers
        .into_iter()
        .filter(|peer| device_id(&peer.id) && !peer.geodom_recent.is_empty())
        .collect();
    let peers = Arc::new(peers);
    *RECENT_CACHE
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = Some(CachedRecentPeers {
        token_digest,
        owner,
        modified,
        len,
        history_floor: cache.history_floor,
        peers: peers.clone(),
    });
    Some((token, peers, cache.history_floor))
}

pub(crate) fn pending_removals() -> HashMap<String, u64> {
    removals_for(None)
}

fn removals_for(expected_token: Option<&str>) -> HashMap<String, u64> {
    let [raw, owner, token, info] = LocalConfig::option_snapshot([
        REMOVALS_OPTION, ACCOUNT_OPTION, "access_token", "user_info",
    ]);
    if raw.is_empty() || raw == "{}" || token.is_empty()
        || expected_token.is_some_and(|expected| expected != token)
        || account_name(&info).as_deref() != Some(owner.as_str())
    {
        return HashMap::new();
    }
    serde_json::from_str(&raw).unwrap_or_default()
}

// A recent device belongs to the account. Hide it only on the matching host,
// before Windows sends either the first batch or the remaining IDs to Flutter.
pub(crate) fn filter_visible(
    local_id: &str,
    paths: &mut Vec<(String, SystemTime, PathBuf)>,
    cloud: &mut Vec<AbPeer>,
    pending: &HashMap<String, u64>,
) {
    paths.retain(|(id, modified, _)| {
        id != local_id
            && !pending
                .get(id)
                .is_some_and(|&deleted| deleted >= millis(*modified))
    });
    cloud.retain(|peer| peer.id != local_id);
}

type RecentRow = HashMap<&'static str, String>;
#[cfg(any(feature = "flutter", test))]
type RecentPath = (String, SystemTime, PathBuf);

struct LocalActivity {
    modified: u64,
    visited: u64,
    legacy_order: Option<u64>,
    alias_at: u64,
}

impl LocalActivity {
    fn read(modified: u64, peer: &PeerConfig) -> Self {
        Self {
            modified,
            visited: peer.recent_visit(),
            legacy_order: peer.legacy_order(),
            alias_at: edit_time(peer, "alias").unwrap_or_default().min(modified),
        }
    }
}

// Keep deletion times until all local pages have been considered. A device
// can be visited again, but an old file must never undo a newer deletion.
// Revisions arbitrate edits and deletions. Only the display order uses visits.
#[derive(Default)]
struct RecentEntry {
    revision: u64,
    visited: u64,
    row: Option<RecentRow>,
    alias_at: u64,
}

struct RecentIndex {
    entries: HashMap<String, RecentEntry>,
    floor: u64,
}

impl RecentIndex {
    fn new(cloud: Vec<AbPeer>, pending: &HashMap<String, u64>, floor: u64) -> Self {
        let mut entries = HashMap::<_, RecentEntry>::with_capacity(cloud.len());
        for peer in cloud {
            if !device_id(&peer.id) {
                continue;
            }
            let Some(profile) = parse(&peer.geodom_recent) else {
                continue;
            };
            let ts = profile.timestamp;
            if pending.get(&peer.id).is_some_and(|&at| !profile.follows_removal(at)) {
                continue;
            }
            let slot = entries.entry(peer.id.clone()).or_default();
            if ts > slot.revision || (ts == slot.revision && profile.removed) {
                let row = (!profile.removed).then(|| {
                    HashMap::from([
                        ("id", peer.id),
                        ("username", peer.username),
                        ("hostname", peer.hostname),
                        ("platform", peer.platform),
                        ("alias", peer.alias),
                    ])
                });
                let alias_at = profile.edited_at("alias").unwrap_or_default()
                    .max(profile.reset_at.unwrap_or_default());
                *slot = RecentEntry {
                    revision: ts,
                    visited: profile.display_time(),
                    row,
                    alias_at,
                };
            }
        }
        for (id, &removed) in pending {
            entries.entry(id.clone()).or_insert_with(|| RecentEntry {
                revision: removed,
                ..Default::default()
            });
        }
        Self { entries, floor }
    }

    // Compacted cloud deletions cannot refer to a local-only address.
    fn history_floor(&self, id: &str) -> u64 {
        if self.floor > 0 && device_id(id) {
            self.floor
        } else {
            0
        }
    }

    fn needs_local(&self, id: &str, ts: u64) -> bool {
        match self.entries.get(id) {
            Some(entry) => {
                ts > entry.revision
                    || (entry.row.is_some() && (ts == entry.revision || ts > entry.visited))
            }
            None => {
                let floor = self.history_floor(id);
                floor == 0 || ts > floor
            }
        }
    }

    fn add_local(&mut self, id: String, local: LocalActivity, mut row: RecentRow) {
        if row.get("platform").is_some_and(String::is_empty) || !self.needs_local(&id, local.modified) {
            return;
        }
        let floor = self.history_floor(&id);
        match self.entries.get_mut(&id) {
            Some(entry) if local.visited <= entry.revision || local.modified < entry.revision => {
                // An offline visit can follow the cloud visit but precede a
                // rename. Keep the newer details and advance only its position.
                entry.visited = entry.visited.max(local.visited.min(local.modified));
                if local.modified < entry.revision || entry.row.is_none() {
                    return;
                }
                let same_visit = local.visited == entry.revision && local.modified == entry.revision;
                if local.alias_at > entry.alias_at || (same_visit && entry.alias_at == 0) {
                    if let (Some(remote), Some(alias)) = (&mut entry.row, row.remove("alias")) {
                        remote.insert("alias", alias);
                    }
                }
                return;
            }
            None if floor > 0 && local.visited <= floor => return,
            _ => {}
        }
        // Files are scanned newest mtime first. A later page must not outrank
        // a published preview, even if a clock correction predates the visit.
        let order = if local.visited == 0 {
            local.legacy_order.unwrap_or(local.modified)
        } else {
            local.visited
        };
        let visited = order.min(local.modified);
        self.entries.insert(id, RecentEntry {
            revision: local.modified,
            visited,
            row: Some(row),
            alias_at: local.alias_at,
        });
    }

    #[cfg(any(feature = "flutter", test))]
    fn prefix(&self, next: SystemTime, limit: usize) -> Vec<RecentRow> {
        // Local mtimes have finer precision than the wire timestamp. Do not
        // split a millisecond tie across the first and the remaining pages.
        let boundary = millis(next);
        let mut stable: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.visited > boundary)
            .filter_map(|(id, entry)| Some((std::cmp::Reverse(entry.visited), id, entry.row.as_ref()?)))
            .collect();
        type Ranked<'a> = (std::cmp::Reverse<u64>, &'a String, &'a RecentRow);
        let order = |a: &Ranked, b: &Ranked| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1));
        if stable.len() > limit {
            stable.select_nth_unstable_by(limit, order);
            stable.truncate(limit);
        }
        stable.sort_unstable_by(order);
        stable.into_iter().map(|(_, _, row)| row.clone()).collect()
    }

    fn finish(self) -> Vec<RecentRow> {
        let mut peers: Vec<_> = self
            .entries
            .into_iter()
            .filter_map(|(id, entry)| Some((std::cmp::Reverse(entry.visited), id, entry.row?)))
            .collect();
        peers.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        peers.into_iter().map(|(_, _, row)| row).collect()
    }
}

// A cloud-only favorite need not have a local configuration file. Never
// materialize a file (or a saved credential) just to display its metadata.
#[cfg(any(feature = "flutter", test))]
fn favorite_rows(
    favorites: &[String],
    local_id: &str,
    local: Vec<(String, LocalActivity, RecentRow)>,
    lan: impl Iterator<Item = RecentRow>,
    cloud: &[AbPeer],
    pending: &HashMap<String, u64>,
    floor: u64,
) -> Vec<RecentRow> {
    let wanted: std::collections::HashSet<_> = favorites.iter()
        .map(String::as_str).filter(|&id| id != local_id).collect();
    let selected = cloud.iter().filter(|peer| wanted.contains(peer.id.as_str())).cloned().collect();
    let mut rows = RecentIndex::new(selected, pending, floor);
    for (id, activity, row) in local {
        if wanted.contains(id.as_str()) {
            rows.add_local(id, activity, row);
        }
    }
    for row in lan {
        let Some(id) = row.get("id") else { continue; };
        if wanted.contains(id.as_str()) && !rows.entries.contains_key(id)
            && !row.get("platform").is_some_and(String::is_empty)
        {
            // A LAN-only favorite is independent of compacted recent history.
            rows.entries.insert(id.clone(), RecentEntry {
                row: Some(row),
                ..Default::default()
            });
        }
    }
    rows.finish()
}

// List subscribers need metadata only. Password presence is queried on
// demand, and only the separate sync path exports an actual credential.
#[cfg(feature = "flutter")]
fn display_row(id: String, mut peer: PeerConfig) -> RecentRow {
    HashMap::from([
        ("id", id),
        ("username", peer.info.username),
        ("hostname", peer.info.hostname),
        ("platform", peer.info.platform),
        ("alias", peer.options.remove("alias").unwrap_or_default()),
    ])
}

#[cfg(feature = "flutter")]
pub(crate) fn favorite_peers(favorites: &[String], local_id: &str) -> Vec<RecentRow> {
    use crate::ui_interface::get_lan_peers;
    if favorites.is_empty() {
        return Vec::new();
    }
    let cloud = cached_account_peers();
    let local = PeerConfig::peers(Some(favorites.to_vec())).into_iter()
        .map(|(id, time, peer)| {
            (id.clone(), LocalActivity::read(millis(time), &peer), display_row(id, peer))
        }).collect();
    favorite_rows(
        favorites, local_id, local, get_lan_peers().into_iter(),
        cloud.as_ref().map(|(_, peers, _)| peers.as_slice()).unwrap_or_default(),
        &pending_removals(),
        cloud.as_ref().map_or(0, |(_, _, floor)| *floor),
    )
}

// Read expensive local profiles in bounded pages. The first event is only
// a stable prefix, never an unfinished snapshot for sync or the address book.
#[cfg(feature = "flutter")]
pub(crate) fn read_pages(
    mut paths: Vec<RecentPath>,
    cloud: Vec<AbPeer>,
    floor: u64,
    pending: &HashMap<String, u64>,
    current: impl Fn() -> bool,
    mut send: impl FnMut(&[RecentRow], Option<String>),
) {
    const PAGE: usize = PeerConfig::BATCH_LOADING_COUNT;
    if !current() {
        return;
    }
    let local_only = cloud.is_empty() && pending.is_empty() && floor == 0;
    let mut index = RecentIndex::new(cloud, pending, floor);
    if !local_only {
        // A newer cloud visit or a deletion already decides these rows.
        paths.retain(|(id, time, _)| index.needs_local(id, millis(*time)));
    }
    let mut from = 0;
    while from < paths.len() {
        if !current() {
            return;
        }
        let (batch, next) = PeerConfig::batch_peers(&paths, from, None);
        for (id, time, peer) in batch {
            let activity = LocalActivity::read(millis(time), &peer);
            index.add_local(id.clone(), activity, display_row(id, peer));
        }
        if from == 0 && next < paths.len() && current() {
            let first = index.prefix(paths[next].1, PAGE);
            if !first.is_empty() {
                let ids = if local_only {
                    // A recently edited file can belong below the first page.
                    // Keep its ID searchable until the complete event arrives.
                    let boundary = millis(paths[next].1);
                    paths[..next].iter()
                        .filter(|(id, _, _)| index.entries.get(id).is_some_and(|e| e.visited <= boundary))
                        .chain(&paths[next..])
                        .map(|p| p.0.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                } else {
                    String::new()
                };
                send(&first, Some(ids));
            }
        }
        from = next;
    }
    if current() {
        send(&index.finish(), None);
    }
}

/// Cloud rows have already been scoped by the verified bearer token. Local
/// pending removals from a different desktop account must not affect this list.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn cli_cloud_peers(
    cloud: Vec<AbPeer>,
    token: &str,
) -> Vec<HashMap<&'static str, String>> {
    let pending = removals_for(Some(token));
    RecentIndex::new(cloud, &pending, 0).finish()
}

/// Discover only recent records owned by the account used for the CLI request.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn cli_peers(
    token: &str,
    verified_owner: Option<&str>,
) -> Option<Vec<HashMap<&'static str, String>>> {
    let session = recent_session();
    let owner = session.1.as_deref()?;
    if !cli_account_matches(token, &session.0, verified_owner, owner) {
        return None;
    }
    let legacy_owner = untagged_owner(owner);
    let removals = pending_removals();
    let (cloud, floor) = account_peers();
    let mut index = RecentIndex::new(cloud, &removals, floor);
    for (id, modified, path) in PeerConfig::get_vec_id_modified_time_path(&None) {
        let ts = millis(modified);
        if !device_id(&id)
            || removals.get(&id).is_some_and(|&removed| removed >= ts)
            || !index.needs_local(&id, ts)
        {
            continue;
        }
        // PeerConfig::load may rewrite a credential record during migration.
        let Some(peer) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|value| hbb_common::toml::from_str::<PeerConfig>(&value).ok())
        else {
            continue;
        };
        if !owns_peer(&peer, owner, &legacy_owner) || peer.info.platform.is_empty() {
            continue;
        }
        let activity = LocalActivity::read(ts, &peer);
        let row = HashMap::from([
            ("id", id.clone()),
            ("hostname", peer.info.hostname),
            ("platform", peer.info.platform),
            (
                "alias",
                peer.options.get("alias").cloned().unwrap_or_default(),
            ),
        ]);
        index.add_local(id, activity, row);
    }
    (recent_session() == session).then(|| index.finish())
}

#[cfg(any(windows, target_os = "linux"))]
fn cli_account_matches(token: &str, desktop_token: &str, verified_owner: Option<&str>, owner: &str) -> bool {
    !token.is_empty() && (token == desktop_token || verified_owner == Some(owner))
}

#[cfg(all(test, any(windows, target_os = "linux")))]
#[test]
fn cli_recent_history_requires_matching_account() {
    assert!(cli_account_matches("desktop", "desktop", None, "owner"));
    assert!(cli_account_matches("cli", "desktop", Some("owner"), "owner"));
    assert!(!cli_account_matches("cli", "desktop", None, "owner"));
    assert!(!cli_account_matches("cli", "desktop", Some("someone-else"), "owner"));
    assert!(!cli_account_matches("", "", Some("owner"), "owner"));
}

#[cfg(any(feature = "flutter", test))]
pub(crate) fn cached_credential_revision(token: &str, id: &str) -> u64 {
    let Some((current, peers, _)) = cached_account_peers() else { return 0 };
    if current != token {
        return 0;
    }
    peers.iter().filter(|peer| peer.id == id)
        .filter_map(|peer| parse(&peer.geodom_recent))
        .map(|profile| profile.credential_time())
        .max().unwrap_or_default()
}

fn cached_device(id: &str) -> Option<(AbPeer, u64)> {
    if !device_id(id) {
        return None;
    }
    let (token, snapshot, _) = cached_account_peers()?;
    let peer = snapshot.iter().find(|peer| peer.id == id)?;
    let [current, removed, forgotten] =
        LocalConfig::option_snapshot(["access_token", REMOVALS_OPTION, FORGOTTEN_OPTION]);
    if current != token {
        return None;
    }
    let removals: HashMap<String, u64> = serde_json::from_str(&removed).unwrap_or_default();
    if let Some(&deleted) = removals.get(id) {
        // Opening an ID directly while offline must not restore a deleted profile.
        if !parse(&peer.geodom_recent)?.follows_removal(deleted) {
            return None;
        }
    }
    let forgotten: HashMap<String, u64> =
        serde_json::from_str(&forgotten).unwrap_or_default();
    Some((peer.clone(), forgotten.get(id).copied().unwrap_or(0)))
}

// Only seed an unknown device. A known empty alias may be an intentional
// deletion, including one entered on another device while this one was offline.
pub(crate) fn can_seed_alias(id: &str, local: &PeerConfig) -> bool {
    !local.options.get("alias").is_some_and(|s| !s.is_empty())
        && edit_time(local, "alias").is_none()
        && cached_device(id).is_none()
}

pub(crate) fn apply_settings(id: &str, local: &mut PeerConfig) {
    if let Some((peer, forgotten_at)) = cached_device(id) {
        apply_peer(
            peer,
            millis(PeerConfig::last_modified(id)),
            forgotten_at,
            local,
        );
    }
}

pub(crate) fn hydrate_for_edit(id: &str, local: &mut PeerConfig) {
    let Some((peer, forgotten_at)) = cached_device(id) else {
        return;
    };
    let owner = signed_in_account();
    hydrate_peer(
        peer,
        millis(PeerConfig::last_modified(id)),
        forgotten_at,
        owner.as_deref(),
        local,
    );
}

fn hydrate_peer(
    peer: AbPeer,
    local_timestamp: u64,
    forgotten_at: u64,
    owner: Option<&str>,
    local: &mut PeerConfig,
) {
    let Some(profile) = parse(&peer.geodom_recent) else {
        return;
    };
    if local.info.platform.is_empty() && !profile.removed && !peer.platform.is_empty() {
        if local.password.is_empty() {
            if let Some(account) = owner {
                local.options.insert(PEER_OWNER.to_owned(), account.to_owned());
            }
        }
        if local.info.username.is_empty() {
            local.info.username = peer.username.clone();
        }
        if local.info.hostname.is_empty() {
            local.info.hostname = peer.hostname.clone();
        }
        local.info.platform = peer.platform.clone();
    }
    apply_peer(peer, local_timestamp, forgotten_at, local);
}

fn apply_peer(peer: AbPeer, local_timestamp: u64, forgotten_at: u64, local: &mut PeerConfig) {
    let Some(profile) = parse(&peer.geodom_recent) else {
        return;
    };
    let hash_ts = profile.credential_time();
    let saved_at = local.credential_revision().unwrap_or(local_timestamp);
    let clear = (profile.removed || peer.geodom_recent_hash_present) && peer.hash.is_empty();
    if forgotten_at > 0 && hash_ts <= forgotten_at {
        if saved_at <= forgotten_at {
            local.password.clear();
            set_credential_revision(local, forgotten_at, false);
        }
    } else if clear && hash_ts >= saved_at {
        local.password.clear();
        set_credential_revision(local, hash_ts, false);
    } else if !profile.removed && hash_ts > saved_at {
        if let Ok(password) = decode(&peer.hash, Variant::Original) {
            if password.len() == 32 {
                local.password = password;
                set_credential_revision(local, hash_ts, false);
            }
        }
    }
    if profile.removed {
        return;
    }
    let apply = |key: &str| {
        let edited = edit_time(local, key).unwrap_or_default();
        if let Some(version) = profile.edited_at(key) {
            return edited <= version;
        }
        // A later passive visit cannot discard an unsent explicit preference.
        profile.timestamp > local_timestamp && edited <= profile.reset_at.unwrap_or_default()
    };
    let alias = apply("alias");
    let relay = apply("force_relay");
    let view = apply("view_style");
    let scroll = apply("scroll_style");
    let quality = apply("image_quality");
    let keyboard = apply("keyboard_mode");
    for (selected, setting, value) in [
        (view, &mut local.view_style, profile.view_style),
        (scroll, &mut local.scroll_style, profile.scroll_style),
        (quality, &mut local.image_quality, profile.image_quality),
        (keyboard, &mut local.keyboard_mode, profile.keyboard_mode),
    ] {
        let value = preference(&value);
        if selected && !value.is_empty() {
            *setting = value.to_owned();
        }
    }
    if alias {
        local.options.insert("alias".to_owned(), peer.alias);
    }
    if relay {
        local.options.insert(
            "force-always-relay".to_owned(),
            if profile.force_relay { "Y" } else { "N" }.to_owned(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn activity(modified: u64, visited: u64) -> LocalActivity {
        LocalActivity { modified, visited, legacy_order: None, alias_at: 0 }
    }

    fn merge_recent(
        local: Vec<RecentRow>,
        paths: &[RecentPath],
        cloud: Vec<AbPeer>,
        pending: &HashMap<String, u64>,
    ) -> Vec<RecentRow> {
        let times: HashMap<_, _> = paths
            .iter()
            .map(|(id, time, _)| (id.as_str(), millis(*time)))
            .collect();
        let mut index = RecentIndex::new(cloud, pending, 0);
        for peer in local {
            let Some(id) = peer.get("id") else { continue };
            let ts = times.get(id.as_str()).copied().unwrap_or_default();
            if !pending.get(id).is_some_and(|&deleted| deleted >= ts) {
                index.add_local(id.clone(), activity(ts, ts), peer);
            }
        }
        index.finish()
    }

    fn remote(id: &str, timestamp: u64, removed: bool) -> AbPeer {
        AbPeer {
            id: id.to_owned(),
            alias: "Cloud".to_owned(),
            geodom_recent: serde_json::json!({"timestamp":timestamp,"removed":removed}).to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn preview_is_a_prefix_of_the_final_list_even_at_a_millisecond_tie() {
        let mut entries = RecentIndex::new(
            vec![
                remote("123456784", 40, false),
                remote("123456783", 40, false),
                remote("123456782", 31, false),
                remote("123456781", 28, false),
                remote("123456780", 52, true),
            ],
            &HashMap::new(),
            0,
        );
        assert!(!entries.needs_local("123456784", 39));
        assert!(!entries.needs_local("123456780", 52));
        assert!(entries.needs_local("123456781", 28));
        let boundary = UNIX_EPOCH + Duration::from_micros(28_999);
        let first = entries.prefix(boundary, 2);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0]["id"], "123456783");
        let preview = entries.prefix(boundary, 100);
        assert_eq!(preview.len(), 3);
        for id in ["123456781", "123456777"] {
            entries.add_local(
                id.into(),
                activity(28, 28),
                HashMap::from([("id", id.into()), ("alias", "Local".into())]),
            );
        }
        let final_rows = entries.finish();
        assert_eq!(&final_rows[..first.len()], first);
        assert_eq!(&final_rows[..preview.len()], preview);
        assert_eq!(final_rows[3]["id"], "123456777");
        assert_eq!(final_rows[4]["alias"], "Local");
    }

    #[test]
    fn a_settings_write_cannot_promote_an_old_visit_or_roll_back_device_details() {
        let id = "123456780";
        let mut remote_peer = remote(id, 200, false);
        remote_peer.hostname = "Current".into();
        remote_peer.platform = "Linux".into();
        remote_peer.username = "User".into();
        for visited in [0, 100, 200] {
            let mut index = RecentIndex::new(
                vec![remote_peer.clone(), remote("123456781", 250, false)],
                &HashMap::new(),
                0,
            );
            let old = HashMap::from([
                ("id", id.to_string()),
                ("hostname", "Old".into()),
                ("username", "Other".into()),
                ("platform", "Windows".into()),
                ("alias", "Old name".into()),
            ]);
            index.add_local(id.into(), activity(300, visited), old);
            let rows = index.finish();
            assert_eq!(rows[0]["id"], "123456781");
            assert_eq!(rows[1]["hostname"], "Current");
            assert_eq!(rows[1]["platform"], "Linux");
            assert_eq!(rows[1]["username"], "User");
            assert_eq!(rows[1]["alias"], "Cloud");
        }
    }

    #[test]
    fn editing_an_old_local_device_keeps_its_visit_below_the_preview() {
        let mut entries = RecentIndex::new(Vec::new(), &HashMap::new(), 0);
        let row = |id: &str| HashMap::from([("id", id.to_owned())]);
        entries.add_local("edited".into(), activity(300, 100), row("edited"));
        let imported = LocalActivity { legacy_order: Some(120), ..activity(310, 0) };
        entries.add_local("imported".into(), imported, row("imported"));
        entries.add_local("legacy".into(), activity(250, 0), row("legacy"));
        let first = entries.prefix(UNIX_EPOCH + Duration::from_millis(200), 100);
        assert_eq!(first, [row("legacy")]);
        assert_eq!(entries.entries["edited"].revision, 300);
        assert!(!entries.needs_local("edited", 100));
        assert!(entries.needs_local("edited", 250));
        entries.add_local("other".into(), activity(200, 200), row("other"));
        entries.add_local("skew".into(), activity(150, 400), row("skew"));
        assert_eq!(entries.finish(), [
            row("legacy"), row("other"), row("skew"), row("imported"), row("edited")
        ]);
    }

    #[test]
    fn cloud_visit_orders_the_list_but_never_replaces_the_row_revision() {
        let id = "device-a";
        let cloud = |revision: u64, reset: u64| {
            let mut peer = remote(id, revision, false);
            peer.geodom_recent = serde_json::json!({
                "timestamp": revision, "reset_at": reset,
                "visit": {"at": 100, "revision": 300}
            }).to_string();
            RecentIndex::new(
                vec![peer, remote("device-b", 200, false)],
                &HashMap::new(),
                0,
            )
        };
        let mut entries = cloud(300, 0);
        assert!(entries.needs_local(id, 250));
        entries.add_local(id.into(), activity(320, 100), HashMap::new());
        let rows = entries.finish();
        assert_eq!(rows[0]["id"], "device-b");
        assert_eq!(rows[1]["alias"], "Cloud");
        let mut offline = cloud(300, 0);
        offline.add_local(id.into(), activity(250, 220), HashMap::new());
        let rows = offline.finish();
        assert_eq!(rows[0]["id"], id);
        assert_eq!(rows[0]["alias"], "Cloud");
        // A legacy write advances the revision, a deletion invalidates older visits.
        assert_eq!(cloud(400, 0).finish()[0]["id"], id);
        assert_eq!(cloud(300, 100).finish()[0]["id"], id);
    }

    #[test]
    fn pending_rename_uses_the_alias_revision_without_copying_an_old_profile() {
        let id = "123456780";
        let mut cloud = remote(id, 200, false);
        cloud.geodom_recent = r#"{"timestamp":200,"edited_fields":["alias"],"edit_versions":{"alias":140},"edit_versions_at":200}"#.into();
        cloud.hostname = "Current".into();
        for (at, alias, expected) in [(140, "", "Cloud"), (150, "Pending", "Pending"), (150, "", "")] {
            let mut peer = PeerConfig::default();
            peer.options.insert(format!("{EDIT_PREFIX}alias"), at.to_string());
            let row = HashMap::from([("hostname", "Old".into()), ("alias", alias.into())]);
            let mut index = RecentIndex::new(vec![cloud.clone()], &HashMap::new(), 0);
            index.add_local(id.into(), LocalActivity::read(300, &peer), row);
            let rows = index.finish();
            assert_eq!(rows[0]["hostname"], "Current");
            assert_eq!(rows[0]["alias"], expected);
        }
        // A legacy writer advanced the row without refreshing its field versions.
        let mut parsed = parse(&cloud.geodom_recent).unwrap();
        parsed.edit_versions_at = Some(150);
        assert_eq!(parsed.edited_at("alias"), Some(200));
    }

    #[test]
    fn server_protected_alias_survives_a_confirmed_passive_visit() {
        let id = "123456780";
        let mut cloud = remote(id, 52, false);
        cloud.geodom_recent = r#"{"timestamp":52,"edited_fields":["alias"]}"#.into();
        for (time, expected) in [(52, "Cloud"), (53, "Local")] {
            let mut index = RecentIndex::new(vec![cloud.clone()], &HashMap::new(), 0);
            index.add_local(id.into(), activity(time, time), HashMap::from([("alias", "Local".into())]));
            assert_eq!(index.finish()[0]["alias"], expected);
        }
    }

    #[test]
    fn duplicate_rows_cannot_revive_a_deletion_regardless_of_arrival_order() {
        let id = "123456780";
        for reverse in [true, false] {
            let mut cloud = vec![
                remote(id, 52, true),
                remote(id, 52, false),
                remote(id, 49, false),
            ];
            if reverse {
                cloud.reverse();
            }
            let entries = RecentIndex::new(cloud, &HashMap::new(), 0);
            assert!(!entries.needs_local(id, 52));
            assert!(entries.needs_local(id, 53));
            assert!(entries.finish().is_empty());
        }
    }

    #[cfg(feature = "flutter")]
    #[test]
    fn cancelled_snapshot_cannot_emit_even_the_cloud_only_result() {
        let mut sent = false;
        read_pages(
            Vec::new(),
            vec![remote("123456780", 52, false)],
            0,
            &HashMap::new(),
            || false,
            |_, _| sent = true,
        );
        assert!(!sent);
    }

    #[test]
    fn recents_hide_only_this_host_before_paging_and_keep_other_hosts_intact() {
        let ids = ["123456781", "123456782"];
        let paths = ids
            .map(|id| (id.to_owned(), UNIX_EPOCH, PathBuf::new()))
            .to_vec();
        let cloud = ids
            .map(|id| AbPeer {
                id: id.to_owned(),
                hostname: "same-name".to_owned(),
                geodom_recent: r#"{"timestamp":60}"#.to_owned(),
                ..AbPeer::default()
            })
            .to_vec();
        for (local_id, other) in [(ids[0], ids[1]), (ids[1], ids[0])] {
            let (mut files, mut rows) = (paths.clone(), cloud.clone());
            filter_visible(local_id, &mut files, &mut rows, &HashMap::new());
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].0, other);
            let visible = merge_recent(vec![], &files, rows, &HashMap::new());
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0]["id"], other);
        }
        let mut files = paths;
        let removed = HashMap::from([(ids[1].to_owned(), 60)]);
        filter_visible("", &mut files, &mut vec![], &removed);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, ids[0]);
    }

    #[test]
    fn compacted_cloud_history_does_not_hide_local_only_addresses() {
        let host = "123456781";
        let other_server = "123456781@other.example";
        let ip = "192.0.2.1";
        let deleted = "192.0.2.2";
        let stale = "123456782";
        let ids = [host, other_server, ip, deleted, stale].map(str::to_owned);
        let at = |ms| UNIX_EPOCH + Duration::from_millis(ms);
        let mut paths = ids.clone().map(|id| (id, at(10), PathBuf::new())).to_vec();
        let pending = HashMap::from([(deleted.to_owned(), 20)]);
        let mut cloud = vec![remote(host, 40, false)];
        filter_visible(host, &mut paths, &mut cloud, &pending);
        let mut index = RecentIndex::new(cloud, &pending, 30);
        paths.retain(|(id, time, _)| index.needs_local(id, millis(*time)));
        let visible = paths.iter().map(|p| p.0.as_str()).collect::<Vec<_>>();
        assert_eq!(visible, [other_server, ip]);

        let row = |id: &str| HashMap::from([("id", id.to_owned())]);
        for (id, time, _) in paths {
            index.add_local(id.clone(), activity(millis(time), 0), row(&id));
        }
        let expected = vec![row(other_server), row(ip)];
        assert_eq!(index.finish(), expected);
        let local = ids
            .iter()
            .map(|id| (id.clone(), activity(50, 0), row(id)))
            .collect();
        let favorites = favorite_rows(&ids, host, local, std::iter::empty(), &[], &pending, 30);
        assert_eq!(favorites, expected);
    }

    #[test]
    fn unreadable_files_cannot_hide_or_promote_a_cloud_visit() {
        // Only the first file produced a usable local row during batch loading.
        let local = HashMap::from([
            ("id", "123456781".to_owned()),
            ("platform", "Windows".to_owned()),
        ]);
        let paths = [("123456781", 200), ("123456782", 300), ("123456783", 400)]
            .map(|(id, time)| {
                (id.to_owned(), UNIX_EPOCH + Duration::from_millis(time), PathBuf::new())
            });
        let remote = |id: &str| AbPeer {
            id: id.into(),
            platform: "Linux".into(),
            geodom_recent: r#"{"timestamp":100}"#.into(),
            ..Default::default()
        };
        let rows = vec![remote("123456781"), remote("123456782"), remote("123456783")];
        let pending = HashMap::from([("123456783".to_owned(), 100)]);
        let merged = merge_recent(vec![local], &paths, rows, &pending);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["id"], "123456781");
        assert_eq!(merged[0]["platform"], "Windows");
        assert_eq!(merged[1]["id"], "123456782");
        assert_eq!(merged[1]["platform"], "Linux");
    }

    #[test]
    fn cloud_records_fill_missing_devices_and_newer_removals_win() {
        let local = HashMap::from([
            ("id", "834502176".to_owned()),
            ("alias", "Local".to_owned()),
        ]);
        let paths = vec![(
            "834502176".to_owned(),
            UNIX_EPOCH + Duration::from_millis(50),
            PathBuf::new(),
        )];
        let remote = AbPeer {
            id: "834502177".to_owned(),
            alias: "Remote".to_owned(),
            geodom_recent: r#"{"timestamp":60}"#.to_owned(),
            ..AbPeer::default()
        };
        let removal = AbPeer {
            id: "834502176".to_owned(),
            geodom_recent: r#"{"timestamp":70,"removed":true}"#.to_owned(),
            ..AbPeer::default()
        };
        let merged = merge_recent(vec![local], &paths, vec![remote, removal], &HashMap::new());
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0]["alias"], "Remote");
        assert!(!merged[0].contains_key("hash"));
    }

    #[test]
    fn local_and_cloud_deletions_win_ties_but_never_hide_a_later_visit() {
        let id = "123456782".to_owned();
        let pending = HashMap::from([(id.clone(), 50)]);
        let merge = |local_ms: u64, remote: u64, removed: bool, pending: &HashMap<String, u64>| {
            let local = HashMap::from([("id", id.clone()), ("alias", "Local".to_owned())]);
            let paths = [(
                id.clone(),
                UNIX_EPOCH + Duration::from_millis(local_ms),
                PathBuf::new(),
            )];
            let cloud = AbPeer {
                id: id.clone(),
                alias: "Cloud".into(),
                geodom_recent: serde_json::json!({"timestamp":remote,"removed":removed})
                    .to_string(),
                ..Default::default()
            };
            merge_recent(vec![local], &paths, vec![cloud], pending)
        };
        assert!(merge(50, 50, true, &HashMap::new()).is_empty());
        assert!(merge(50, 30, false, &pending).is_empty());
        assert!(merge(40, 50, false, &pending).is_empty());
        assert_eq!(merge(51, 50, true, &pending)[0]["alias"], "Local");
        assert_eq!(merge(51, 30, false, &pending)[0]["alias"], "Local");
        // A newer row may just be a rename on another device. Only a
        // post-deletion visit can restore a pending removal.
        assert!(merge(40, 51, false, &pending).is_empty());
        assert_eq!(merge(51, 80, false, &pending)[0]["alias"], "Local");
        let mut peer = remote(&id, 80, false);
        for (reset, visible) in [(49, false), (50, true), (65, true), (80, false)] {
            peer.geodom_recent = serde_json::json!({"timestamp":80,"reset_at":reset}).to_string();
            let rows = RecentIndex::new(vec![peer.clone()], &pending, 0).finish();
            assert_eq!(!rows.is_empty(), visible, "reset {reset}");
        }
    }

    #[test]
    fn exported_preferences_are_scoped_to_valid_device_ids() {
        let mut peer = PeerConfig::default();
        peer.info.platform = "Windows".to_owned();
        peer.options
            .insert("force-always-relay".to_owned(), "Y".to_owned());
        let time = UNIX_EPOCH + Duration::from_millis(123);
        let profile = record("834502176", time, &peer)
            .and_then(|value| parse(&value))
            .unwrap();
        assert!(profile.force_relay);
        assert_eq!(profile.timestamp, 123);
        assert!(record("834502176@another.example", time, &peer).is_none());
    }

    #[test]
    fn a_second_account_cannot_export_the_first_accounts_local_history() {
        let mut peer = PeerConfig::default();
        assert!(owns_peer(&peer, "alice", "alice"));
        assert!(!owns_peer(&peer, "bob", "alice"));
        peer.options.insert(PEER_OWNER.to_owned(), "bob".to_owned());
        assert!(owns_peer(&peer, "bob", "alice"));
        assert!(!owns_peer(&peer, "alice", "alice"));
    }

    #[test]
    fn newer_account_profile_replaces_or_clears_an_older_local_credential() {
        let mut local = PeerConfig {
            password: vec![1; 32],
            ..PeerConfig::default()
        };
        let peer = AbPeer {
            geodom_recent: r#"{"timestamp":200}"#.to_owned(),
            hash: hbb_common::sodiumoxide::base64::encode([2; 32], Variant::Original),
            ..AbPeer::default()
        };
        apply_peer(peer.clone(), 200, 0, &mut local);
        assert_eq!(local.password, vec![1; 32]);
        apply_peer(peer.clone(), 199, 0, &mut local);
        assert_eq!(local.password, vec![2; 32]);
        let cleared = AbPeer {
            hash: String::new(),
            ..peer.clone()
        };
        apply_peer(cleared.clone(), 199, 0, &mut local);
        assert_eq!(local.password, vec![2; 32]);
        apply_peer(
            AbPeer {
                geodom_recent_hash_present: true,
                ..cleared
            },
            199,
            0,
            &mut local,
        );
        assert!(local.password.is_empty());
        local.password = vec![1; 32];
        apply_peer(
            AbPeer {
                geodom_recent: r#"{"timestamp":201,"removed":true}"#.to_owned(),
                geodom_recent_hash_present: true,
                hash: String::new(),
                ..peer
            },
            199,
            0,
            &mut local,
        );
        assert!(local.password.is_empty());
    }

    #[test]
    fn forget_beats_the_observed_credential_but_not_a_subsequent_save() {
        let now = SystemTime::now();
        let seen = millis(now) + 30_000;
        let mut peer = remote("123456789", seen + 500, false);
        peer.geodom_recent = serde_json::json!({
            "timestamp": seen + 500, "hash_updated_at": seen,
        }).to_string();
        peer.hash = hbb_common::sodiumoxide::base64::encode([7; 32], Variant::Original);
        let mut local = PeerConfig::default();
        apply_peer(peer.clone(), 0, seen, &mut local);
        assert!(local.password.is_empty());
        assert_eq!(local.credential_revision(), Some(seen));
        local.password = vec![3; 32];
        mark_saved_credential(&mut local);
        let edited = edit_times(&local, record_time(now, &local))["hash"];
        assert!(edited > seen);
        apply_peer(peer.clone(), millis(now), seen, &mut local);
        assert_eq!(local.password, vec![3; 32]);
        peer.geodom_recent = serde_json::json!({
            "timestamp": edited + 500, "hash_updated_at": edited + 1,
        }).to_string();
        apply_peer(peer, millis(now), seen, &mut local);
        assert_eq!(local.password, vec![7; 32]);
    }

    #[test]
    fn hash_updated_at_and_forgotten_protect_credentials_and_blank_placeholders_retain_cloud_fields() {
        // Stale empty hash from hash_updated_at=100 must not wipe a local credential saved at 150
        // even when a subsequent alias edit bumps timestamp to 250.
        let mut local = PeerConfig {
            password: vec![9; 32],
            ..PeerConfig::default()
        };
        let alias_edit = AbPeer {
            alias: "UpdatedAlias".to_owned(),
            geodom_recent: r#"{"timestamp":250,"hash_updated_at":100}"#.to_owned(),
            geodom_recent_hash_present: true,
            hash: String::new(),
            ..AbPeer::default()
        };
        apply_peer(alias_edit, 150, 0, &mut local);
        assert_eq!(local.password, vec![9; 32]);
        assert_eq!(local.options.get("alias").map(String::as_str), Some("UpdatedAlias"));

        // Pending forgotten_at=180 blocks stale Ab cache hash with hash_updated_at=150 even on newer alias edit.
        let stale_cached = AbPeer {
            geodom_recent: r#"{"timestamp":260,"hash_updated_at":150}"#.to_owned(),
            hash: hbb_common::sodiumoxide::base64::encode([7; 32], Variant::Original),
            ..AbPeer::default()
        };
        apply_peer(stale_cached.clone(), 100, 180, &mut local);
        assert!(local.password.is_empty());

        // A pre-upgrade file has no explicit credential clock. Its own mtime
        // still distinguishes a newer save from the pending clear.
        let mut local = PeerConfig {
            password: vec![5; 32],
            ..PeerConfig::default()
        };
        apply_peer(stale_cached, 200, 180, &mut local);
        assert_eq!(local.password, vec![5; 32]);

        // Blank local placeholder (empty platform) touched at 300 still displays cloud metadata from 200.
        let local_blank = HashMap::from([
            ("id", "834502176".to_owned()),
            ("platform", String::new()),
            ("username", String::new()),
            ("hostname", String::new()),
            ("alias", String::new()),
        ]);
        let paths = vec![(
            "834502176".to_owned(),
            UNIX_EPOCH + Duration::from_millis(300),
            PathBuf::new(),
        )];
        let remote = AbPeer {
            id: "834502176".to_owned(),
            platform: "Linux".to_owned(),
            username: "ops".to_owned(),
            hostname: "prod-1".to_owned(),
            alias: "Prod".to_owned(),
            geodom_recent: r#"{"timestamp":200}"#.to_owned(),
            ..AbPeer::default()
        };
        let merged = merge_recent(vec![local_blank], &paths, vec![remote], &HashMap::new());
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0]["platform"], "Linux");
        assert_eq!(merged[0]["alias"], "Prod");
        assert_eq!(merged[0]["hostname"], "prod-1");
    }

    #[test]
    fn favorites_merge_cloud_metadata_without_credentials_local_host_or_removed_rows() {
        let ids = ["123456780", "123456781", "123456782", "123456783", "123456784", "123456785"];
        let row = |id: &str| HashMap::from([("id", id.to_owned()), ("platform", "Linux".into())]);
        let selected = ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let mut cloud_only = remote(ids[1], 50, false);
        cloud_only.hash = "not-for-the-event".into();
        let cloud = [
            remote(ids[0], 35, false),
            cloud_only,
            remote(ids[2], 40, true),
            remote(ids[4], 70, false),
            remote("999999999", 100, false),
        ];
        let local = vec![
            (ids[2].into(), activity(45, 39), row(ids[2])),
            (ids[5].into(), activity(60, 60), row(ids[5])),
        ];
        let pending = HashMap::from([(ids[4].to_owned(), 70)]);
        let actual = favorite_rows(
            &selected, ids[0], local, ids.iter().map(|id| row(id)), &cloud, &pending, 0,
        );
        let names = actual.iter().map(|row| row["id"].as_str()).collect::<Vec<_>>();
        assert_eq!(names, [ids[5], ids[1], ids[3]]);
        assert_eq!(actual[1]["alias"], "Cloud");
        assert!(actual.iter().all(|row| !row.contains_key("hash")));
    }

    #[test]
    fn a_later_visit_cannot_replace_a_newer_local_edit_to_another_field() {
        let mut local = PeerConfig::default();
        local.options.insert("alias".into(), "Offline".into());
        local.options.insert(format!("{EDIT_PREFIX}alias"), "200".into());
        local.options.insert(format!("{EDIT_PREFIX}image_quality"), "180".into());
        let mut remote = AbPeer::default();
        remote.alias = "Cloud".into();
        remote.geodom_recent = r#"{"timestamp":400,"edited_fields":["alias","image_quality"],"edit_versions":{"alias":100,"image_quality":300},"image_quality":"best"}"#.into();
        apply_peer(remote.clone(), 200, 0, &mut local);
        assert_eq!(local.options["alias"], "Offline");
        assert_eq!(local.image_quality, "best");
        remote.geodom_recent = r#"{"timestamp":400}"#.into();
        apply_peer(remote.clone(), 200, 0, &mut local);
        assert_eq!(local.options["alias"], "Offline");
        remote.geodom_recent = r#"{"timestamp":400,"reset_at":250}"#.into();
        apply_peer(remote, 200, 0, &mut local);
        assert_eq!(local.options["alias"], "Cloud");
    }

    #[test]
    fn only_changed_files_and_later_visits_need_profile_reads() {
        let mut query = ExportQuery {
            token: "test".into(),
            account: "owner".into(),
            floor: 25,
            known: (0..10_000).map(|i| (format!("{:09}", i), 30)).collect(),
            urgent: HashMap::new(),
            removed: HashMap::new(),
            reviewed: None,
            unchanged: HashMap::new(),
        };
        let at = |ts| UNIX_EPOCH + Duration::from_millis(ts);
        assert!(query.known.keys().all(|id| !query.needs(id, at(30))));
        assert!(!query.needs("999999999", at(25)));
        assert!(query.needs("999999999", at(26)));
        assert!(query.needs("000000000", at(31)));
        assert!(!query.needs("lab:21116", at(31)));
        query.unchanged.insert("000000000".into(), 40);
        assert!(!query.needs("000000000", at(40)));
        assert!(query.needs("000000000", at(35)));
        assert!(query.needs("000000000", at(41)));
        query.urgent.insert("000000000".into(), 20);
        assert!(query.needs("000000000", at(40)));
        assert!(query.needs("000000000", at(21)));
        assert!(!query.needs("000000000", at(20)));
        query.urgent.clear();
        query.reviewed = Some(HashMap::from([("000000000".into(), 21)]));
        assert!(!query.needs("000000000", at(21)));
        assert!(query.needs("000000000", at(22)));
        query.reviewed = Some(HashMap::from([("000000000".into(), 40)]));
        assert!(query.needs("000000000", at(35)));
        assert!(!query.needs("000000000", at(40)));
        query.reviewed = Some(HashMap::from([("000000000".into(), 21)]));
        query.removed.insert("000000000".into(), 30);
        assert!(!query.needs("000000000", at(22)));
    }

    #[test]
    fn settings_cannot_restore_deleted_or_compacted_rows_but_a_connection_can() {
        let id = "123456789";
        let mut peer = PeerConfig::default();
        let mut query = ExportQuery {
            token: "fixture".into(),
            account: "account".into(),
            floor: 0,
            known: HashMap::new(),
            urgent: HashMap::new(),
            removed: HashMap::new(),
            reviewed: None,
            unchanged: HashMap::new(),
        };
        // Old files carry no visit marker. Preserve their normal first sync.
        assert!(query.permits(id, &peer));
        query.floor = 50;
        assert!(!query.permits(id, &peer));
        query.known.insert(id.into(), 60);
        assert!(query.permits(id, &peer));
        query.removed.insert(id.into(), 60);
        mark_preference(&mut peer, "alias");
        assert!(!query.permits(id, &peer));
        let row = || HashMap::from([("id", id.to_owned())]);
        for (cloud, pending) in [
            (vec![remote(id, 60, true)], HashMap::new()),
            (vec![], HashMap::from([(id.to_owned(), 60)])),
            (vec![], HashMap::new()),
        ] {
            let mut index = RecentIndex::new(cloud, &pending, 60);
            let imported = LocalActivity { legacy_order: Some(90), ..activity(100, 0) };
            index.add_local(id.into(), imported, row());
            assert!(index.entries.get(id).is_none_or(|entry| entry.row.is_none()));
            index.add_local(id.into(), activity(100, 60), row());
            assert!(index.entries.get(id).is_none_or(|entry| entry.row.is_none()));
            index.add_local(id.into(), activity(101, 61), row());
            assert_eq!(index.finish(), vec![row()]);
        }
        mark_visited(&mut peer);
        assert!(query.permits(id, &peer));
    }

    #[test]
    fn alias_only_edit_and_passive_visit_cannot_undo_a_newer_remote_forget() {
        let mut local = PeerConfig {
            password: vec![1; 32],
            keyboard_mode: "map".into(),
            ..Default::default()
        };
        set_credential_revision(&mut local, 100, true);
        mark_preference(&mut local, "alias");
        local.options.insert("alias".into(), "Offline edit".into());
        local.ui_flutter.insert("geodom-recent-edit-keyboard_mode".into(), "410 translate".into());
        let remote = AbPeer {
            geodom_recent: r#"{"timestamp":300,"hash_updated_at":200,"edited_fields":["alias","keyboard_mode"],"keyboard_mode":"legacy"}"#.into(),
            geodom_recent_hash_present: true,
            alias: "Old".into(),
            ..Default::default()
        };
        assert_eq!(edit_times(&local, 500)["hash"], 100);
        assert!(!edit_times(&local, 500).contains_key("keyboard_mode"));
        apply_peer(remote.clone(), 500, 0, &mut local);
        assert!(local.password.is_empty());
        assert_eq!(local.options["alias"], "Offline edit");
        assert_eq!(local.keyboard_mode, "legacy");
        assert!(!edit_times(&local, 500).contains_key("hash"));
        local.password = vec![1; 32];
        set_credential_revision(&mut local, 550, true);
        apply_peer(remote, 600, 0, &mut local);
        assert_eq!(local.password, vec![1; 32]);
        assert_eq!(edit_times(&local, 600)["hash"], 550);
        local.ui_flutter.insert("geodom-recent-edit-keyboard_mode".into(), "551 legacy".into());
        assert_eq!(edit_times(&local, 600)["keyboard_mode"], 551);
    }

    #[test]
    fn hydrates_cloud_only_peer_before_local_edit() {
        let mut local = PeerConfig::default();
        let remote = AbPeer {
            id: "834502176".to_owned(),
            platform: "Linux".to_owned(),
            username: "ops".to_owned(),
            hostname: "prod-1".to_owned(),
            alias: "Prod".to_owned(),
            hash: hbb_common::sodiumoxide::base64::encode([4; 32], Variant::Original),
            geodom_recent: r#"{"timestamp":200,"force_relay":true,"view_style":"shrink"}"#.to_owned(),
            ..AbPeer::default()
        };
        hydrate_peer(remote, 0, 0, Some("alice"), &mut local);
        assert_eq!(local.info.platform, "Linux");
        assert_eq!(local.info.username, "ops");
        assert_eq!(local.info.hostname, "prod-1");
        assert_eq!(local.password, vec![4; 32]);
        assert_eq!(local.view_style, "shrink");
        assert_eq!(local.options.get("alias").map(String::as_str), Some("Prod"));
        assert_eq!(local.options.get("force-always-relay").map(String::as_str), Some("Y"));
        assert_eq!(local.options.get(PEER_OWNER).map(String::as_str), Some("alice"));
    }
}
