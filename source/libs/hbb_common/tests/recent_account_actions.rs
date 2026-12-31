use hbb_common::config::{Ab, Config, Group, LocalConfig, PeerConfig, APP_NAME};
use std::fs;

const OWNER: &str = "geodom-recent-sync-account";
const DELETE: &str = "geodom-recent-sync-removals";
const FORGET: &str = "geodom-recent-sync-forgotten";
const A: &str = "同名";
const B: &str = "极点科技：同名";
const FIRST: &str = r#"{"123456789":100}"#;
const SECOND: &str = r#"{"123456789":200}"#;

fn set(key: &str, value: &str) {
    LocalConfig::set_option(key.into(), value.into());
}

fn check(owner: &str, deletes: &str, forgotten: &str) {
    for (key, value) in [(OWNER, owner), (DELETE, deletes), (FORGET, forgotten)] {
        assert_eq!(LocalConfig::get_option(key), value);
        assert_eq!(LocalConfig::get_option_from_file(key), value);
    }
}

// Separate binary: LocalConfig is process-global. Never edit a real profile.
#[test]
fn offline_actions_survive_company_switches_and_disk_round_trips_without_replay() {
    let name = format!("GeodomDeskRecentTest-{}", uuid::Uuid::new_v4());
    *APP_NAME.write().unwrap() = name.clone();
    let file = Config::path(format!("{name}_local.toml"));
    assert!(file.is_absolute() && !file.exists());

    // An unowned legacy queue must never be inherited by a new user.
    set(DELETE, SECOND);
    set(OWNER, A);
    check(A, "", "");
    set(DELETE, FIRST);
    set(FORGET, SECOND);
    set(OWNER, A);
    check(A, FIRST, SECOND);
    set(OWNER, B);
    check(B, "", "");
    set(DELETE, SECOND);
    set(FORGET, FIRST);
    // A concurrent native list read must see both queues for the same owner.
    let reader = std::thread::spawn(|| {
        for _ in 0..1024 {
            let [owner, deletes, forgotten] = LocalConfig::option_snapshot([OWNER, DELETE, FORGET]);
            match owner.as_str() {
                A => assert_eq!((deletes.as_str(), forgotten.as_str()), (FIRST, SECOND)),
                B => assert_eq!((deletes.as_str(), forgotten.as_str()), (SECOND, FIRST)),
                _ => panic!("unexpected owner"),
            }
            std::thread::yield_now();
        }
    });
    for _ in 0..8 {
        set(OWNER, A);
        set(OWNER, B);
    }
    reader.join().unwrap();
    set(OWNER, "第三人");
    check("第三人", "", "");
    set(OWNER, "");
    check("", "", "");
    set(OWNER, A);
    check(A, FIRST, SECOND);
    // Acknowledging one queue for A must leave B and the other queue alone.
    set(DELETE, "{}");
    set(OWNER, B);
    check(B, SECOND, FIRST);
    set(DELETE, "");
    set(FORGET, "{}");
    set(OWNER, A);
    check(A, "", SECOND);
    set(FORGET, "");
    set(OWNER, B);
    check(B, "", "");
    set(OWNER, A);
    check(A, "", "");

    let group = serde_json::json!({
        "id": "123456789", "login_name": "同名", "device_group_name": "研发"
    });
    let group_file = Config::path(format!("{name}_group"));
    assert!(group_file.is_absolute() && !group_file.exists());
    Group::store(serde_json::json!({"access_token":"test-group", "peers":[group]}).to_string());
    let restored = Group::load().peers.pop().unwrap();
    fs::write(&group_file, b"incomplete").unwrap();
    assert!(Group::load().peers.is_empty());
    assert_eq!(fs::read(&group_file).unwrap(), b"incomplete");
    Group::remove();
    assert_eq!(restored.login_name, "同名");
    assert_eq!(restored.device_group_name, "研发");

    let persisted = fs::read_to_string(&file).unwrap();
    assert!(!persisted.contains("123456789"));
    assert!(!persisted.contains("极点科技"));
    check_account_migration(&file);
    fs::remove_file(&file).unwrap();
    if let Some(dir) = file.parent().filter(|p| {
        p.components()
            .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(&name))
    }) {
        let _ = fs::remove_dir(dir);
    }
}

fn check_account_migration(file: &std::path::Path) {
    const ID: &str = "12345678-1234-1234-1234-123456789abc";
    const OTHER: &str = "12345678-1234-1234-1234-123456789def";
    let subject = format!("\taccount-id:{ID}");
    let profile = |name: &str, id: &str| {
        serde_json::json!({"name": name, "account_id": id}).to_string()
    };
    let a = profile(A, ID);
    let other = profile(A, OTHER);
    assert_eq!(LocalConfig::account_key(&a).unwrap(), subject);
    assert_eq!(
        LocalConfig::account_key(&profile(A, &ID.replace('-', "").to_uppercase())).unwrap(),
        subject,
    );
    assert!(LocalConfig::account_key(&profile(A, "invalid")).is_none());
    assert!(LocalConfig::account_key(&profile(A, "00000000000000000000000000000000")).is_none());
    assert_ne!(
        LocalConfig::account_key(&format!(r#"{{"name":"account-id:{ID}"}}"#)).unwrap(),
        subject,
    );

    let id = "123456789";
    set("user_info", r#"{"name":"同名"}"#);
    set("access_token", "original");
    set(OWNER, A);
    set(DELETE, FIRST);
    set(FORGET, SECOND);
    set("geodom-recent-sync-disabled", r#"["同名"]"#);
    LocalConfig::set_fav(vec![id.into()]);
    LocalConfig::set_remote_id(id);
    let directory = PeerConfig::path(id);
    assert!(LocalConfig::set_account_session("other", "original", &a, true).is_err());
    assert!(LocalConfig::set_account_session("original", "new", &a, true).is_err());
    assert!(LocalConfig::set_account_session("original", "original", &profile(B, ID), true).is_err());
    LocalConfig::set_account_session("original", "original", &a, true).unwrap();
    check(&subject, FIRST, SECOND);
    assert_eq!(PeerConfig::path(id), directory);
    assert_eq!(LocalConfig::legacy_peer_owner(&subject).as_deref(), Some(A));
    assert_eq!(LocalConfig::get_fav(), [id]);
    assert_eq!(LocalConfig::get_remote_id(), id);
    assert_eq!(
        LocalConfig::get_option("geodom-recent-sync-disabled"),
        serde_json::json!([subject]).to_string(),
    );
    assert!(LocalConfig::set_account_session("original", "original", &other, true).is_err());
    LocalConfig::set_account_session("original", "", "", false).unwrap();
    assert_ne!(PeerConfig::path(id), directory);
    assert!(LocalConfig::get_fav().is_empty());

    // Same name and company, new person. The new person's cache on their
    // next login must not allow them to take the previous directory.
    LocalConfig::set_account_session("", "new", &other, false).unwrap();
    let other_subject = LocalConfig::account_key(&other).unwrap();
    let new_directory = PeerConfig::path(id);
    assert_ne!(new_directory, directory);
    assert!(LocalConfig::get_fav().is_empty());
    assert!(LocalConfig::get_remote_id().is_empty());
    check(&other_subject, "", "");
    assert!(LocalConfig::set_recent_option("original", &subject, DELETE, FIRST).is_err());
    assert!(LocalConfig::set_recent_option("new", &subject, DELETE, FIRST).is_err());
    LocalConfig::set_recent_option("new", &other_subject, DELETE, SECOND).unwrap();
    LocalConfig::set_account_session("new", "again", &profile("改名", OTHER), false).unwrap();
    assert_eq!(PeerConfig::path(id), new_directory);
    check(&other_subject, SECOND, "");
    LocalConfig::set_account_session("again", "first", &profile("老员工", ID), false).unwrap();
    assert_eq!(PeerConfig::path(id), directory);
    check(&subject, FIRST, SECOND);

    // No UUID proof for a first password login with the same name as an
    // *unclaimed* legacy secondary account. Preserve the old path offline.
    let legacy = r#"{"name":"极点科技：同名"}"#;
    LocalConfig::set_account_session("first", "legacy", legacy, false).unwrap();
    let secondary_directory = PeerConfig::path(id);
    LocalConfig::set_fav(vec![id.into()]);
    let second = profile(B, "22345678-1234-1234-1234-123456789def");
    LocalConfig::set_account_session("legacy", "fresh", &second, false).unwrap();
    let fresh_directory = PeerConfig::path(id);
    assert_ne!(fresh_directory, secondary_directory);
    assert!(LocalConfig::get_fav().is_empty());

    // This user's own freshly created cache can never prove that they
    // previously owned the legacy directory.
    assert!(!Ab::path().exists());
    Ab::store(serde_json::json!({"access_token":"fresh", "ab_entries":[{
        "guid":"22345678-1234-1234-1234-123456789def", "name":"My address book"
    }]}).to_string());
    LocalConfig::set_account_session("fresh", "fresh", &second, true).unwrap();
    LocalConfig::set_account_session("fresh", "renewed", &second, false).unwrap();
    assert_eq!(PeerConfig::path(id), fresh_directory);
    assert!(LocalConfig::get_fav().is_empty());
    Ab::remove();

    // A UUID matching the personal book, never the shared one, is valid proof.
    let cached_id = "32345678-1234-1234-1234-123456789def";
    let shared_id = "42345678-1234-1234-1234-123456789def";
    let cache = serde_json::json!({"access_token":"expired","ab_entries":[
        {"guid": cached_id, "name":"My address book"},
        {"guid": shared_id, "name":"Shared"}
    ]});
    assert!(!Ab::path().exists());
    Ab::store(cache.to_string());
    assert_eq!(Ab::load().ab_entries.len(), 2);
    LocalConfig::set_account_session("renewed", "shared", &profile(B, shared_id), false).unwrap();
    assert_ne!(PeerConfig::path(id), secondary_directory);
    LocalConfig::set_account_session("shared", "cached", &profile(B, cached_id), false).unwrap();
    assert_eq!(PeerConfig::path(id), secondary_directory);
    assert_eq!(LocalConfig::get_fav(), [id]);
    let marker = LocalConfig::INITIAL_IMPORT;
    let saved = fs::read(file).unwrap();
    fs::write(file, b"[options").unwrap();
    assert!(LocalConfig::begin_initial_import().is_err());
    assert!(LocalConfig::get_option(marker).is_empty());
    assert_eq!(fs::read(file).unwrap(), b"[options");
    fs::write(file, saved).unwrap();
    let backup = file.with_extension("original");
    fs::rename(file, &backup).unwrap();
    fs::create_dir(file).unwrap();
    assert!(LocalConfig::begin_initial_import().is_err());
    assert!(LocalConfig::get_option(marker).is_empty());
    fs::remove_dir(file).unwrap();
    fs::rename(backup, file).unwrap();
    let owner = LocalConfig::begin_initial_import().unwrap();
    assert_eq!(owner, PeerConfig::scope());
    LocalConfig::set_account_session("cached", "legacy", legacy, false).unwrap();
    assert!(LocalConfig::begin_initial_import().is_err());
    LocalConfig::set_account_session("legacy", "cached", &profile(B, cached_id), false).unwrap();
    assert_eq!(LocalConfig::begin_initial_import().unwrap(), owner);
    let pending = fs::read(file).unwrap();
    fs::write(file, b"fav = ['changed-by-another-writer']").unwrap();
    assert!(LocalConfig::import_favorites(&PeerConfig::scope(), vec!["999999999".into()]).is_err());
    assert_eq!(LocalConfig::get_option(marker), "pending");
    assert_eq!(LocalConfig::get_fav(), [id]);
    assert_eq!(fs::read(file).unwrap(), b"fav = ['changed-by-another-writer']");
    fs::write(file, pending).unwrap();
    assert!(LocalConfig::import_favorites(&None, vec!["999999999".into()]).is_err());
    assert_eq!(LocalConfig::get_option_from_file(marker), "pending");
    assert_eq!(LocalConfig::get_fav(), [id]);
    assert_eq!(
        LocalConfig::import_favorites(&PeerConfig::scope(), vec![id.into(), "999999999".into()])
            .unwrap(),
        1
    );
    assert_eq!(LocalConfig::get_fav(), [id, "999999999"]);
    assert_eq!(LocalConfig::get_option_from_file(marker), "Y");
    LocalConfig::set_account_session("cached", "legacy", legacy, false).unwrap();
    assert_ne!(PeerConfig::path(id), secondary_directory);
    assert!(LocalConfig::get_fav().is_empty());
    LocalConfig::set_account_session("legacy", "cached", &profile(B, cached_id), false).unwrap();
    assert_eq!(PeerConfig::path(id), secondary_directory);
    assert_eq!(LocalConfig::get_fav(), [id, "999999999"]);
    Ab::remove();

    // Force a replacement failure against an isolated test path. Neither
    // pending edits nor logout may appear committed to readers.
    let peer = PeerConfig::path(id);
    fs::create_dir_all(peer.parent().unwrap()).unwrap();
    for damaged in [
        &b"[options]\nalias = 'retained'\ninvalid = ["[..],
        b"password = 'invalid type'",
        b"password = []\n[options]\nalias = 7",
        b"\xff\xfe",
    ] {
        fs::write(&peer, damaged).unwrap();
        assert!(PeerConfig::load_for_import(id).unwrap().is_none());
        assert_eq!(fs::read(&peer).unwrap(), damaged);
    }
    fs::remove_file(&peer).unwrap();
    fs::create_dir(&peer).unwrap();
    assert!(PeerConfig::load_for_import(id).is_err());
    fs::remove_dir(&peer).unwrap();
    let mut original = PeerConfig::default();
    original.password = vec![2; 32];
    original.trusted_device_v2 = "fixture".to_owned();
    hbb_common::config::store_path(peer.clone(), &original).unwrap();
    let bytes = fs::read(&peer).unwrap();
    let backup = file.with_extension("bak");
    fs::rename(file, &backup).unwrap();
    fs::create_dir(file).unwrap();
    let current = LocalConfig::account_key(&profile(B, cached_id)).unwrap();
    assert!(LocalConfig::set_recent_option("cached", &current, DELETE, FIRST).is_err());
    for action in ["remove", "forget"] {
        assert!(LocalConfig::edit_devices("cached", &current, action, vec![id.into()], true, 0).is_err());
        assert_eq!(fs::read(&peer).unwrap(), bytes);
        assert_eq!(LocalConfig::get_option(FORGET), "");
    }
    assert_eq!(LocalConfig::get_option(DELETE), "");
    assert!(LocalConfig::set_account_session("cached", "", "", false).is_err());
    assert_eq!(LocalConfig::get_option("access_token"), "cached");
    fs::remove_dir(file).unwrap();
    fs::rename(&backup, file).unwrap();
    assert_eq!(LocalConfig::get_option_from_file("access_token"), "cached");
    check_batch_and_late_ack(&current, id);
    check_edit_connection_id(&current, file);
}

fn check_batch_and_late_ack(account: &str, id: &str) {
    use std::collections::HashMap;
    let edit = |action, ids| LocalConfig::edit_devices("cached", account, action, ids, true, 0);
    let queue = |key| {
        let raw = LocalConfig::get_option(key);
        assert_eq!(raw, LocalConfig::get_option_from_file(key));
        serde_json::from_str::<HashMap<String, u64>>(&raw).unwrap()
    };
    let peer = PeerConfig::path(id);
    let ahead = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap().as_millis() as u64 + 30_000;
    let mut prior: PeerConfig = hbb_common::config::load_path(peer.clone());
    prior.options.insert(hbb_common::config::RECENT_CREDENTIAL_AT.into(), ahead.to_string());
    hbb_common::config::store_path(peer.clone(), prior).unwrap();
    edit("forget", vec![id.to_owned()]).unwrap();
    let saved: PeerConfig = hbb_common::config::load_path(peer.clone());
    assert!(saved.password.is_empty());
    assert_eq!(saved.trusted_device_v2, "fixture");
    let clear = queue(FORGET);
    assert_eq!(clear.len(), 1);
    assert_eq!(clear[id], ahead);
    assert_eq!(saved.credential_revision(), Some(ahead));
    let observed = ahead + 1;
    LocalConfig::edit_devices(
        "cached", account, "forget", vec!["cloud-only".into()], true, observed,
    ).unwrap();
    assert_eq!(queue(FORGET)["cloud-only"], observed);
    LocalConfig::confirm_recent(
        "cached", account, HashMap::new(), HashMap::from([("cloud-only".into(), observed)]),
    ).unwrap();

    let blocked = PeerConfig::path("locked");
    fs::create_dir(&blocked).unwrap();
    assert!(edit("remove", vec![id.into(), "locked".into(), "cloud-only".into()]).is_err());
    assert!(!peer.exists());
    assert!(blocked.is_dir());
    fs::remove_dir(blocked).unwrap();
    let first = queue(DELETE);
    assert_eq!(first.len(), 2);
    assert!(first.contains_key("cloud-only"));
    edit("remove", vec![id.into()]).unwrap();
    let second = queue(DELETE);
    assert!(second[id] > first[id]);
    assert!(LocalConfig::confirm_recent("old", account, first.clone(), clear.clone()).is_err());
    assert_eq!(queue(DELETE), second);
    LocalConfig::confirm_recent("cached", account, first, clear).unwrap();
    assert!(queue(FORGET).is_empty());
    assert_eq!(queue(DELETE), HashMap::from([(id.to_owned(), second[id])]));
    LocalConfig::confirm_recent("cached", account, second, HashMap::new()).unwrap();
    assert!(queue(DELETE).is_empty());
    let root = peer.parent().unwrap();
    assert!(fs::read_dir(root).unwrap().all(|p| !p.unwrap().path()
        .extension().is_some_and(|e| e.to_string_lossy().starts_with("pending-"))));
    let _ = fs::remove_dir(root);
}

// Exercise the same account and directory as the bridge. Read the saved
// profiles and the favorites from disk, not a UI-side copy.
fn check_edit_connection_id(account: &str, file: &std::path::Path) {
    use hbb_common::config::{load_path, store_path, RECENT_CREDENTIAL_AT, RECENT_VISITED_AT};

    let (old, new, third, other) = ("555000111", "Office_2", "555000222", "555000333");
    let edit = |token, action, from: &str, to: &str| {
        LocalConfig::edit_devices(token, account, action, vec![from.into(), to.into()], true, 0)
    };
    let source = PeerConfig::path(old);
    let target = PeerConfig::path(new);
    let untouched = PeerConfig::path(other);
    let mut p = PeerConfig::default();
    p.info.platform = "Windows".into();
    p.info.hostname = "office-host".into();
    p.view_style = "adaptive".into();
    p.image_quality = "best".into();
    p.keyboard_mode = "map".into();
    p.options.insert("alias".into(), "Office".into());
    p.options.insert("force-always-relay".into(), "Y".into());
    p.options.insert(RECENT_VISITED_AT.into(), "111".into());
    p.ui_flutter.insert("wm_remote".into(), "position".into());
    p.ui_flutter.insert("unknown-field".into(), "fixture".into());
    p.password = vec![42; 32];
    p.trusted_device_v2 = "fixture".into();
    let private = ["rdp_password", "os-username", "os-password", RECENT_CREDENTIAL_AT, "geodom-recent-edit-hash"];
    for key in private {
        p.options.insert(key.into(), "112".into());
    }
    p.port_forwards.push((1, "localhost".into(), 2));
    store_path(source.clone(), &p).unwrap();
    store_path(untouched.clone(), &p).unwrap();
    let before = fs::read(&source).unwrap();
    let unaffected = fs::read(&untouched).unwrap();
    let queued = LocalConfig::get_option(DELETE);
    LocalConfig::set_fav(vec![other.into()]);
    assert!(edit("cached", "replace-favorite", old, new).is_err());
    LocalConfig::set_fav(vec![old.into(), other.into()]);
    for invalid in ["", old, "bad!", "../bad", "12345", other] {
        assert!(edit("cached", "replace-recent", old, invalid).is_err());
    }
    assert!(edit("stale", "replace-recent", old, new).is_err());
    fs::write(&target, b"occupied").unwrap();
    assert!(edit("cached", "replace-favorite", old, new).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"occupied");
    fs::remove_file(&target).unwrap();

    let backup = file.with_extension("id-test");
    fs::rename(file, &backup).unwrap();
    fs::create_dir(file).unwrap();
    assert!(edit("cached", "replace-recent", old, new).is_err());
    fs::remove_dir(file).unwrap();
    fs::rename(backup, file).unwrap();
    assert_eq!(LocalConfig::get_fav(), [old, other]);
    assert_eq!(fs::read(&source).unwrap(), before);
    assert!(!target.exists());

    edit("cached", "check-favorite", old, new).unwrap();
    assert_eq!(LocalConfig::get_fav(), [old, other]);
    assert_eq!(fs::read(&source).unwrap(), before);
    assert!(!target.exists());
    assert!(LocalConfig::edit_devices("cached", account, "follow-recent",
        vec![old.into(), new.into()], true, 101).is_err());

    for (action, from, to) in [("replace-favorite", old, new), ("replace-recent", new, third)] {
        edit("cached", action, from, to).unwrap();
        assert_eq!(LocalConfig::get_fav(), [to, other]);
        assert!(fs::read_to_string(file).unwrap().contains(to));
        assert_eq!(LocalConfig::get_option(DELETE), queued);
        assert_eq!(LocalConfig::get_option_from_file(DELETE), queued);
        assert!(!PeerConfig::path(from).exists());
        assert_eq!(fs::read(&untouched).unwrap(), unaffected);
        // Normal peer reads strip trust fields, so check the on-disk profile first.
        let saved: PeerConfig = load_path(PeerConfig::path(to));
        assert_eq!(saved.info.hostname, p.info.hostname);
        assert_eq!(saved.info.platform, p.info.platform);
        assert_eq!(saved.view_style, p.view_style);
        assert_eq!(saved.image_quality, p.image_quality);
        assert_eq!(saved.keyboard_mode, p.keyboard_mode);
        assert_eq!(saved.options["alias"], "Office");
        assert_eq!(saved.options["force-always-relay"], "Y");
        assert_eq!(saved.ui_flutter["wm_remote"], "position");
        assert!(!saved.ui_flutter.contains_key("unknown-field"));
        assert_eq!(saved.legacy_order(), Some(111));
        assert_eq!(saved.recent_visit(), 0);
        assert!(saved.password.is_empty() && saved.trusted_device_v2.is_empty());
        assert!(saved.port_forwards.is_empty());
        assert!(private.iter().all(|key| !saved.options.contains_key(*key)));
        let rows = PeerConfig::peers(Some(vec![old.into(), new.into(), third.into()]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, to);
        assert!(edit("cached", "replace-recent", old, third).is_err());
    }
    let cloud = vec!["Cloud_1".into(), "Cloud_2".into()];
    LocalConfig::set_fav(vec![third.into(), "Cloud_1".into(), other.into()]);
    LocalConfig::edit_devices("cached", account, "check-favorite-cloud", cloud.clone(), true, 0).unwrap();
    assert_eq!(LocalConfig::get_fav(), [third, "Cloud_1", other]);
    LocalConfig::edit_devices("cached", account, "follow-recent-cloud", cloud, true, 115).unwrap();
    assert_eq!(LocalConfig::get_fav(), [third, "Cloud_2", other]);
    assert!(!PeerConfig::path("Cloud_2").exists());
    assert_eq!(LocalConfig::get_option_from_file(DELETE), queued);
    LocalConfig::edit_devices("cached", account, "follow-recent",
        vec![third.into(), old.into()], true, 120).unwrap();
    assert_eq!(LocalConfig::get_fav(), [old, "Cloud_2", other]);
    assert_eq!(load_path::<PeerConfig>(PeerConfig::path(old)).info.hostname, p.info.hostname);
    fs::remove_file(PeerConfig::path(old)).unwrap();
    fs::remove_file(untouched).unwrap();
}
