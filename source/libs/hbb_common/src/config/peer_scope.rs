//! Local device profiles use the server's canonical login name. The original
//! XPKJ owner keeps the existing peers directory, without copying any secrets.
use super::{store_path, try_load_path, PeerConfig, PeerInfoSerde, PEER_CONFIG_WRITE_LOCK};
use std::collections::HashMap;

const OWNER: &str = "geodom-recent-sync-local-owner";
pub(super) const PREVIOUS: &str = "geodom-recent-sync-account";
const SECONDARY: &str = "极点科技：";

fn name(options: &HashMap<String, String>) -> Option<String> {
    #[derive(serde_derive::Deserialize)]
    struct Profile {
        name: String,
    }
    let user: Profile = serde_json::from_str(options.get("user_info")?).ok()?;
    (!user.name.trim().is_empty()).then_some(user.name)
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
        .filter(|v| !v.is_empty() && !v.starts_with(SECONDARY));
    if let Some(owner) = previous
        .cloned()
        .or_else(|| name(options).filter(|v| !v.starts_with(SECONDARY)))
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
    for key in ["geodom-recent-sync-removals", "geodom-recent-sync-forgotten"] {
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
        config.trusted_device_v2 = value;
        config.info = info;
        store_path(path, config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
