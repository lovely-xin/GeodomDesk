use hbb_common::config::{Config, Config2, APP_NAME};
use std::{fs, path::PathBuf};

#[test]
fn a_read_only_cli_snapshot_keeps_the_local_display_recovery_record_and_files() {
    // This integration binary owns its profile. The initial disk snapshot also
    // contains a change made after this process loaded the settings.
    let name = format!("GeodomDeskSnapshotTest-{}", uuid::Uuid::new_v4());
    *APP_NAME.write().unwrap() = name.clone();
    let paths = [Config::file(), Config2::file()];
    assert!(paths.iter().all(|p| !p.exists()));
    let _cleanup = TestProfile {
        name,
        paths: paths.clone(),
    };

    Config::set_id("123456789");
    Config::set_option("reg_recovery".into(), "local display state".into());
    let default_id = Config::get_default_id();
    let fixed_server = Config::get_option("custom-rendezvous-server");
    assert!(!fixed_server.is_empty());
    assert_ne!(fixed_server, "relay.example");
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(&paths[1])
        .unwrap()
        .write_all(b"\n# concurrent host update\n")
        .unwrap();
    let before = paths.each_ref().map(|p| fs::read(p).unwrap());

    let host: Config = toml::from_str("id = '987654321'\ndefault_id = 'other-host'").unwrap();
    let mut settings = Config2::default();
    settings
        .options
        .insert("custom-rendezvous-server".into(), "relay.example".into());
    settings
        .options
        .insert("allow-remote-config-modification".into(), "N".into());
    Config::use_cli_snapshot(host, settings, &["reg_recovery"]);

    // Connection setup can change both host profiles after IPC has returned.
    assert!(!Config::get_key_confirmed());
    assert_eq!(Config::get_nat_type(), 0);
    Config::set_key_confirmed(true);
    Config::set_nat_type(2);
    assert!(Config::get_key_confirmed());
    assert_eq!(Config::get_nat_type(), 2);
    assert_eq!(Config::get().id, "987654321");
    assert_eq!(Config::get_default_id(), default_id);
    // The service snapshot is visible, but product policy always wins over it.
    assert_eq!(
        Config2::get().options["custom-rendezvous-server"],
        "relay.example"
    );
    assert_eq!(Config::get_option("custom-rendezvous-server"), fixed_server);
    assert_eq!(Config::get_option("allow-remote-config-modification"), "N");
    assert_eq!(Config::get_option("reg_recovery"), "local display state");
    assert_eq!(paths.each_ref().map(|p| fs::read(p).unwrap()), before);
}

struct TestProfile {
    name: String,
    paths: [PathBuf; 2],
}

impl Drop for TestProfile {
    fn drop(&mut self) {
        for p in &self.paths {
            let _ = fs::remove_file(p);
        }
        for dir in self.paths[0].ancestors().skip(1) {
            if !dir.components().any(|c| {
                c.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&self.name)
            }) {
                break;
            }
            let _ = fs::remove_dir(dir);
        }
    }
}
