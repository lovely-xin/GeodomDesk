use hbb_common::config::{PeerConfig, APP_NAME};
use std::fs;

// One binary, one isolated profile. Don't change the user's device list.
#[test]
fn enumerating_profiles_never_removes_an_unreadable_or_incomplete_file() {
    let name = format!("GeodomDeskRecentTest-{}", uuid::Uuid::new_v4());
    *APP_NAME.write().unwrap() = name.clone();
    let id = "123456789";
    let valid = PeerConfig::path(id);
    let dir = valid.parent().unwrap();
    assert!(dir
        .components()
        .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(&name)));
    assert!(!dir.exists());
    fs::create_dir_all(dir).unwrap();
    let encoded = PeerConfig::path("lab:21116");
    let broken = PeerConfig::path("123456790");
    let pending = PeerConfig::path("123456791");
    let pending_bytes = b"[options]\nalias='pending'\n";
    assert_eq!(encoded.file_name().unwrap(), "base64_bGFiOjIxMTE2.toml");
    for p in [&valid, &encoded] {
        fs::write(p, b"[info]\nplatform='Linux'\n").unwrap();
    }
    fs::write(&broken, b"broken = [").unwrap();
    fs::write(&pending, pending_bytes).unwrap();
    let peers = PeerConfig::peers(None);
    assert_eq!(peers.len(), 2);
    let selected = PeerConfig::peers(Some(vec!["lab:21116".to_owned()]));
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].0, "lab:21116");
    assert!(PeerConfig::peers(Some(Vec::new())).is_empty());
    assert_eq!(fs::read(&broken).unwrap(), b"broken = [");
    assert_eq!(fs::read(&pending).unwrap(), pending_bytes);
    PeerConfig::try_remove(id).unwrap();
    assert!(!valid.exists());
    PeerConfig::try_remove(id).unwrap();
    fs::create_dir(&valid).unwrap();
    assert!(PeerConfig::try_remove(id).is_err());
    fs::remove_dir(&valid).unwrap();
    for p in [&broken, &pending, &encoded] {
        fs::remove_file(p).unwrap();
    }
    let ids = ["Office01", "office01", "base64_lab", "base64_bGFiOjIxMTE2", "lab:21116"];
    let legacy = dir.join("Office01.toml");
    fs::write(&legacy, b"[info]\nplatform='Linux'\n").unwrap();
    assert_eq!(PeerConfig::path(ids[0]), legacy);
    for id in ids {
        let mut row = PeerConfig::load(id);
        row.info.platform = "Linux".into();
        row.options.insert("alias".into(), id.into());
        row.store(id);
    }
    let stored = PeerConfig::peers(None);
    assert_eq!(stored.len(), ids.len());
    for id in ids {
        assert_eq!(PeerConfig::load(id).options["alias"], id);
        assert!(stored.iter().any(|(key, _, peer)| key == id && peer.options["alias"] == id));
        PeerConfig::try_remove(id).unwrap();
        assert!(!PeerConfig::exists(id));
    }
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    for path in dir.ancestors() {
        if !path
            .components()
            .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(&name))
        {
            break;
        }
        let _ = fs::remove_dir(path);
    }
}
