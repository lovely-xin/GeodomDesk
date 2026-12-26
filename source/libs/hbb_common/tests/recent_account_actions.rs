use hbb_common::config::{Config, LocalConfig, APP_NAME};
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

    let persisted = fs::read_to_string(&file).unwrap();
    assert!(!persisted.contains("123456789"));
    assert!(!persisted.contains("极点科技"));
    fs::remove_file(&file).unwrap();
    if let Some(dir) = file.parent().filter(|p| {
        p.components()
            .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(&name))
    }) {
        let _ = fs::remove_dir(dir);
    }
}
