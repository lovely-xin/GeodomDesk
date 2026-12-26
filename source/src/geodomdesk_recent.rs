//! Account-scoped recent device metadata and portable connection preferences.
use hbb_common::config::{Ab, AbPeer, LocalConfig, PeerConfig};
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
    hash_updated_at: Option<u64>,
    removed: bool,
    view_style: String,
    scroll_style: String,
    image_quality: String,
    keyboard_mode: String,
    force_relay: bool,
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

fn device_id(id: &str) -> bool {
    (6..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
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

pub(crate) fn record(id: &str, modified: SystemTime, peer: &PeerConfig) -> Option<String> {
    if !device_id(id) || peer.info.platform.is_empty() {
        return None;
    }
    let profile = Profile {
        timestamp: millis(modified),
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
    if LocalConfig::get_option("access_token").is_empty() {
        return None;
    }
    let user: serde_json::Value =
        serde_json::from_str(&LocalConfig::get_option("user_info")).ok()?;
    user.get("name")?.as_str().filter(|name| !name.is_empty()).map(str::to_owned)
}

pub(crate) fn mark_new_peer(peer: &mut PeerConfig) {
    if peer.info.platform.is_empty() && peer.password.is_empty() {
        if let Some(owner) = signed_in_account() {
            peer.options.insert(PEER_OWNER.to_owned(), owner);
        }
    }
}

fn owns_peer(peer: &PeerConfig, account: &str, legacy_owner: &str) -> bool {
    peer.options.get(PEER_OWNER).map_or(legacy_owner, String::as_str) == account
}

pub(crate) fn export_record(id: &str, modified: SystemTime, peer: &PeerConfig) -> Option<String> {
    let account = signed_in_account()?;
    let legacy_owner = LocalConfig::get_option(LOCAL_OWNER_OPTION);
    owns_peer(peer, &account, &legacy_owner)
        .then(|| record(id, modified, peer))
        .flatten()
}

#[derive(Debug, Default, Deserialize, Serialize, Clone)]
struct RecentCache {
    #[serde(default, skip_serializing)]
    access_token: String,
    #[serde(default)]
    token_digest: Option<[u8; 32]>,
    #[serde(default)]
    peers: Vec<AbPeer>,
}

struct CachedRecentPeers {
    token_digest: [u8; 32],
    owner: String,
    modified: Option<SystemTime>,
    len: u64,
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

pub(crate) fn account_peers() -> Vec<AbPeer> {
    // The list takes ownership of its rows. Single-device lookups below
    // share the immutable snapshot and clone only the selected record.
    cached_account_peers().as_ref().clone()
}

fn cached_account_peers() -> Arc<Vec<AbPeer>> {
    let token = LocalConfig::get_option("access_token");
    let owner = LocalConfig::get_option(ACCOUNT_OPTION);
    let disabled: Vec<String> =
        serde_json::from_str(&LocalConfig::get_option(DISABLED_OPTION)).unwrap_or_default();
    if token.is_empty()
        || owner.is_empty()
        || disabled.contains(&owner)
        || signed_in_account().as_deref() != Some(owner.as_str())
    {
        return Arc::default();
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
            return cached.peers.clone();
        }
    }
    let raw = Ab::load_recent();
    let cache: RecentCache = serde_json::from_str(&raw).unwrap_or_default();
    if !cache.token_digest.map_or_else(|| cache.access_token == token, |digest| digest == token_digest) {
        return Arc::default();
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
        peers: peers.clone(),
    });
    peers
}

pub(crate) fn pending_removals() -> HashMap<String, u64> {
    let raw = LocalConfig::get_option(REMOVALS_OPTION);
    if raw.is_empty() || raw == "{}" {
        return HashMap::new();
    }
    let owner = LocalConfig::get_option(ACCOUNT_OPTION);
    if owner.is_empty() || signed_in_account().as_deref() != Some(owner.as_str()) {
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

pub(crate) fn merge_recent(
    local: Vec<HashMap<&'static str, String>>,
    paths: &[(String, SystemTime, PathBuf)],
    cloud: Vec<AbPeer>,
    pending: &HashMap<String, u64>,
) -> Vec<HashMap<&'static str, String>> {
    if cloud.is_empty() && pending.is_empty() {
        return local;
    }
    let times: HashMap<_, _> = paths
        .iter()
        .map(|(id, time, _)| (id.as_str(), millis(*time)))
        .collect();
    let mut peers: HashMap<_, _> = local
        .into_iter()
        .filter_map(|peer| {
            if peer.get("platform").is_some_and(String::is_empty) {
                return None;
            }
            let id = peer.get("id")?.clone();
            let modified = times.get(id.as_str()).copied().unwrap_or_default();
            if pending.get(&id).is_some_and(|&deleted| deleted >= modified) {
                return None;
            }
            Some((id, (modified, peer)))
        })
        .collect();
    for peer in cloud {
        if !device_id(&peer.id) {
            continue;
        }
        let Some(profile) = parse(&peer.geodom_recent) else {
            continue;
        };
        // An unreadable or incomplete file has a modification time, not a visit.
        let local_timestamp = peers.get(&peer.id).map_or(0, |(modified, _)| *modified);
        let pending_removal = pending
            .get(&peer.id)
            .map_or(false, |&timestamp| timestamp >= profile.timestamp);
        if pending_removal {
            continue;
        }
        if profile.removed {
            // A new visit must be strictly newer than the deletion.
            if profile.timestamp >= local_timestamp {
                peers.remove(&peer.id);
            }
            continue;
        }
        if profile.timestamp <= local_timestamp {
            continue;
        }
        peers.insert(
            peer.id.clone(),
            (
                profile.timestamp,
                HashMap::from([
                    ("id", peer.id),
                    ("username", peer.username),
                    ("hostname", peer.hostname),
                    ("platform", peer.platform),
                    ("alias", peer.alias),
                ]),
            ),
        );
    }
    let mut peers: Vec<_> = peers.into_iter().collect();
    peers.sort_by(|(a, (at, _)), (b, (bt, _))| bt.cmp(at).then_with(|| a.cmp(b)));
    peers.into_iter().map(|(_, (_, peer))| peer).collect()
}

/// Cloud rows have already been scoped by the verified bearer token. Local
/// pending removals from a different desktop account must not affect this list.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn cli_cloud_peers(
    cloud: Vec<AbPeer>,
    token: &str,
) -> Vec<HashMap<&'static str, String>> {
    let pending = if !token.is_empty() && token == LocalConfig::get_option("access_token") {
        pending_removals()
    } else {
        HashMap::new()
    };
    merge_recent(Vec::new(), &[], cloud, &pending)
}

/// Discover only recent records owned by the account used for the CLI request.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn cli_peers(
    token: &str,
    verified_owner: Option<&str>,
) -> Option<Vec<HashMap<&'static str, String>>> {
    let owner = signed_in_account()?;
    if !cli_account_matches(
        token,
        &LocalConfig::get_option("access_token"),
        verified_owner,
        &owner,
    ) {
        return None;
    }
    let legacy_owner = LocalConfig::get_option(LOCAL_OWNER_OPTION);
    let removals = pending_removals();
    let mut recent = Vec::new();
    let mut owned_paths = Vec::new();
    for (id, modified, path) in PeerConfig::get_vec_id_modified_time_path(&None) {
        if !device_id(&id) {
            continue;
        }
        // PeerConfig::load may rewrite a credential record during migration.
        let Some(peer) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|value| hbb_common::toml::from_str::<PeerConfig>(&value).ok())
        else {
            continue;
        };
        if !owns_peer(&peer, &owner, &legacy_owner) {
            continue;
        }
        if removals.get(&id).is_some_and(|removed| *removed >= millis(modified)) {
            continue;
        }
        if !peer.info.platform.is_empty() {
            recent.push(HashMap::from([
                ("id", id.clone()),
                ("hostname", peer.info.hostname),
                ("platform", peer.info.platform),
                ("alias", peer.options.get("alias").cloned().unwrap_or_default()),
            ]));
        }
        owned_paths.push((id, modified, path));
    }
    Some(merge_recent(
        recent,
        &owned_paths,
        account_peers(),
        &removals,
    ))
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

fn cached_device(id: &str) -> Option<(AbPeer, u64)> {
    if !device_id(id) {
        return None;
    }
    let snapshot = cached_account_peers();
    let peer = snapshot.iter().find(|peer| peer.id == id)?;
    if let Some(&deleted) = pending_removals().get(id) {
        // Opening an ID directly while offline must not restore a deleted profile.
        if parse(&peer.geodom_recent)?.timestamp <= deleted {
            return None;
        }
    }
    let forgotten: HashMap<String, u64> =
        serde_json::from_str(&LocalConfig::get_option(FORGOTTEN_OPTION)).unwrap_or_default();
    Some((peer.clone(), forgotten.get(id).copied().unwrap_or(0)))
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
    if profile.timestamp <= local_timestamp && forgotten_at == 0 {
        return;
    }
    let hash_ts = profile.hash_updated_at.unwrap_or(profile.timestamp);
    if profile.removed {
        if peer.geodom_recent_hash_present && peer.hash.is_empty() && hash_ts > local_timestamp {
            local.password.clear();
        }
        return;
    }
    let allow_hash = forgotten_at == 0 || hash_ts > forgotten_at;
    if peer.geodom_recent_hash_present && peer.hash.is_empty() {
        if hash_ts > local_timestamp {
            local.password.clear();
        }
    } else if !allow_hash {
        if local_timestamp <= forgotten_at {
            local.password.clear();
        }
    } else if hash_ts > local_timestamp {
        if let Ok(password) = decode(&peer.hash, Variant::Original) {
            if password.len() == 32 {
                local.password = password;
            }
        }
    }
    if profile.timestamp <= local_timestamp {
        return;
    }
    for (setting, value) in [
        (&mut local.view_style, profile.view_style),
        (&mut local.scroll_style, profile.scroll_style),
        (&mut local.image_quality, profile.image_quality),
        (&mut local.keyboard_mode, profile.keyboard_mode),
    ] {
        let value = preference(&value);
        if !value.is_empty() {
            *setting = value.to_owned();
        }
    }
    local.options.insert("alias".to_owned(), peer.alias);
    local.options.insert(
        "force-always-relay".to_owned(),
        if profile.force_relay { "Y" } else { "N" }.to_owned(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
        assert_eq!(merge(40, 51, false, &pending)[0]["alias"], "Cloud");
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

        // A newer local credential saved at 200 (> forgotten_at=180) survives stale Ab cache hash.
        local.password = vec![5; 32];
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
