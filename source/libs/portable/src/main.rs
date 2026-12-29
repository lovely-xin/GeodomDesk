#![windows_subsystem = "windows"]

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use bin_reader::{normalize_path, BinaryReader};

pub mod bin_reader;
#[cfg(windows)]
mod ui;

#[cfg(all(windows, not(test)))]
const APP_METADATA: &[u8] = include_bytes!("../app_metadata.toml");
#[cfg(any(not(windows), test))]
const APP_METADATA: &[u8] = &[];
const APP_METADATA_CONFIG: &str = "meta.toml";
const META_LINE_PREFIX_TIMESTAMP: &str = "timestamp = ";
const META_LINE_PREFIX_FILE: &str = "file = ";
const APP_PREFIX: &str = "geodomdesk";
#[cfg(windows)]
const VERIFIED_UPDATE_FILE_PREFIX: &str = "geodomdesk-verified-";
const APPNAME_RUNTIME_ENV_KEY: &str = "RUSTDESK_APPNAME";
#[cfg(windows)]
const SET_FOREGROUND_WINDOW_ENV_KEY: &str = "SET_FOREGROUND_WINDOW";

fn is_timestamp_matches(dir: &Path, ts: &mut u64) -> bool {
    let Ok(app_metadata) = std::str::from_utf8(APP_METADATA) else {
        return true;
    };
    for line in app_metadata.lines() {
        if line.starts_with(META_LINE_PREFIX_TIMESTAMP) {
            if let Ok(stored_ts) = line.replace(META_LINE_PREFIX_TIMESTAMP, "").parse::<u64>() {
                *ts = stored_ts;
                break;
            }
        }
    }
    if *ts == 0 {
        return true;
    }

    if let Ok(content) = std::fs::read_to_string(dir.join(APP_METADATA_CONFIG)) {
        for line in content.lines() {
            if line.starts_with(META_LINE_PREFIX_TIMESTAMP) {
                if let Ok(stored_ts) = line.replace(META_LINE_PREFIX_TIMESTAMP, "").parse::<u64>() {
                    return *ts == stored_ts;
                }
            }
        }
    }
    false
}

fn write_meta(dir: &Path, ts: u64, package_paths: &[String]) -> io::Result<()> {
    let meta_file = dir.join(APP_METADATA_CONFIG);
    let mut content = format!("{}{}\n", META_LINE_PREFIX_TIMESTAMP, ts);
    for path in package_paths {
        content.push_str(&format!("{}{}\n", META_LINE_PREFIX_FILE, path));
    }
    use io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(meta_file)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()
}

fn previous_package_files(dir: &Path) -> Vec<String> {
    let Ok(content) = std::fs::read_to_string(dir.join(APP_METADATA_CONFIG)) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|line| line.strip_prefix(META_LINE_PREFIX_FILE))
        .map(|path| path.trim().to_owned())
        .collect()
}

// Use the same relative paths when checking and extracting the package.
fn resolve_within(dir: &Path, relative: &str) -> Option<PathBuf> {
    use std::path::Component;
    let mut path = dir.to_path_buf();
    let mut any = false;
    for component in Path::new(&relative.replace('\\', "/")).components() {
        match component {
            Component::Normal(part) => {
                // A drive-relative name like "C:x" parses as Normal, and only a
                // Windows host would classify "C:/..." as a Prefix, so the colon is
                // rejected outright rather than relying on the host's parser.
                if part.to_string_lossy().contains(':') {
                    return None;
                }
                path.push(part);
                any = true;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    if any {
        Some(path)
    } else {
        None
    }
}

fn install_package(reader: &BinaryReader, dir: &Path, ts: u64) -> io::Result<()> {
    let parent = dir
        .parent()
        .ok_or_else(|| io::Error::other("Missing package directory"))?;
    fs::create_dir_all(parent)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let work = parent.join(format!("{APP_PREFIX}-{}-{nonce}", std::process::id()));
    fs::create_dir(&work)?;
    let staging = work.join("install");
    let previous = work.join("previous");
    let install = || -> io::Result<()> {
        fs::create_dir(&staging)?;
        for file in &reader.files {
            file.write_to_file(&staging)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", file.path)))?;
        }
        let exe = resolve_within(&staging, &reader.exe)
            .filter(|path| path.is_file())
            .ok_or_else(|| io::Error::other("Missing executable in package"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(not(unix))]
        let _ = exe;
        write_meta(&staging, ts, &reader.package_paths)?;

        // Keep the installed copy intact until the new payload is complete.
        // A locked target or failed swap must never launch a mixture of builds.
        if dir.try_exists()? {
            if !dir.is_dir() || dir.is_symlink() {
                return Err(io::Error::other("Invalid existing package directory"));
            }
            fs::rename(dir, &previous)?;
        }
        if let Err(error) = fs::rename(&staging, dir) {
            if previous.try_exists()? {
                fs::rename(&previous, dir).map_err(|restore| {
                    io::Error::other(format!(
                        "Cannot publish package ({error}) or restore {} ({restore})",
                        previous.display()
                    ))
                })?;
            }
            return Err(error);
        }
        Ok(())
    };
    let result = install();
    // Retain a failed rollback and any unrecognised pre-existing directory.
    if !previous.try_exists()? || (result.is_ok() && previous.join(APP_METADATA_CONFIG).is_file()) {
        if let Err(error) = fs::remove_dir_all(&work) {
            eprintln!("Failed to remove temporary package directory: {error}");
        }
    }
    result
}

fn setup(
    reader: BinaryReader,
    dir: PathBuf,
    clear: bool,
    args: &[String],
    ui: &mut bool,
) -> io::Result<PathBuf> {
    let exe = resolve_within(&dir, &reader.exe)
        .ok_or_else(|| io::Error::other("Invalid package executable"))?;
    if !reader
        .files
        .iter()
        .any(|f| normalize_path(&f.path) == normalize_path(&reader.exe))
    {
        return Err(io::Error::other("Missing executable in package"));
    }
    let mut ts = 0;
    let current = is_timestamp_matches(&dir, &mut ts);
    if clear
        || !current
        || dir.is_symlink()
        || !exe.is_file()
        || previous_package_files(&dir) != reader.package_paths
        || !reader.files.iter().all(|f| f.installed(&dir))
    {
        #[cfg(windows)]
        if args.is_empty() {
            *ui = true;
            ui::setup();
        }
        #[cfg(not(windows))]
        let _ = (args, ui);
        install_package(&reader, &dir, ts)?;
    }
    #[cfg(windows)]
    if !clear
        && !matches!(
            args.first().map(String::as_str),
            Some("--update" | "--install")
        )
    {
        win::copy_runtime_broker(&dir);
    }
    Ok(exe)
}

fn use_null_stdio() -> bool {
    #[cfg(windows)]
    {
        // When running in CMD on Windows 7, using Stdio::inherit() with spawn returns an "invalid handle" error.
        // Since using Stdio::null() didn’t cause any issues, and determining whether the program is launched from CMD or by double-clicking would require calling more APIs during startup, we also use Stdio::null() when launched by double-clicking on Windows 7.
        let is_windows_7 = is_windows_7();
        println!("is windows7: {}", is_windows_7);
        return is_windows_7;
    }
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
fn is_windows_7() -> bool {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    unsafe {
        let mut version_info = OSVERSIONINFOW::default();
        version_info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;

        if RtlGetVersion(&mut version_info).is_ok() {
            // Windows 7 is version 6.1
            println!(
                "Windows version: {}.{}",
                version_info.dwMajorVersion, version_info.dwMinorVersion
            );
            return version_info.dwMajorVersion == 6 && version_info.dwMinorVersion == 1;
        }
    }
    false
}

fn execute(path: PathBuf, args: Vec<String>, _ui: bool) -> io::Result<()> {
    println!("executing {}", path.display());
    // setup env
    let exe = std::env::current_exe().unwrap_or_default();
    let exe_name = exe.file_name().unwrap_or_default();
    // run executable
    let wait_for_install = matches!(
        args.first().map(String::as_str),
        Some("--silent-install" | "--update")
    );
    let mut cmd = Command::new(path);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
        if _ui {
            cmd.env(SET_FOREGROUND_WINDOW_ENV_KEY, "1");
        }
    }

    cmd.env(APPNAME_RUNTIME_ENV_KEY, exe_name);
    if use_null_stdio() {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    } else {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
    }
    if wait_for_install {
        let status = cmd.status()?;
        if !status.success() {
            return Err(io::Error::other(format!("Installation failed ({status})")));
        }
        return Ok(());
    }
    let _child = cmd.spawn()?;

    #[cfg(windows)]
    if _ui {
        unsafe {
            winapi::um::winuser::AllowSetForegroundWindow(_child.id());
        }
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let result = launch();
    #[cfg(windows)]
    if let Err(message) = &result {
        if std::env::args_os().len() == 1 {
            use winapi::um::winuser::{MessageBoxW, MB_ICONERROR, MB_OK};
            let text: Vec<_> = message.encode_utf16().chain(Some(0)).collect();
            let title: Vec<_> = "GeodomDesk".encode_utf16().chain(Some(0)).collect();
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    text.as_ptr(),
                    title.as_ptr(),
                    MB_ICONERROR | MB_OK,
                )
            };
        }
    }
    result
}

fn launch() -> Result<(), String> {
    let mut args = Vec::new();
    let mut arg_exe = Default::default();
    let mut i = 0;
    for arg in std::env::args() {
        if i == 0 {
            arg_exe = arg.clone();
        } else {
            args.push(arg);
        }
        i += 1;
    }
    let click_setup = args.is_empty() && arg_exe.to_lowercase().ends_with("install.exe");
    #[cfg(windows)]
    let quick_support = args.is_empty() && win::is_quick_support_exe(&arg_exe);
    #[cfg(not(windows))]
    let quick_support = false;

    #[cfg(windows)]
    if args.first().is_some_and(|arg| arg == "--update") {
        if let Err(err) = win::schedule_verified_update_cleanup() {
            eprintln!("Failed to schedule verified update file cleanup: {}", err);
        }
    }

    let mut ui = false;
    let reader = BinaryReader::new()?;
    let root = dirs::data_local_dir().ok_or("Cannot locate local application data")?;
    // A second launcher must not replace the selected executable between
    // validation and spawn. The OS releases this handle even on a crash.
    #[cfg(windows)]
    let _package_lock = win::lock_package(&root, std::time::Duration::from_secs(10))
        .map_err(|error| format!("Cannot prepare GeodomDesk: {error}"))?;
    let exe = setup(
        reader,
        root.join(APP_PREFIX),
        click_setup || args.contains(&"--silent-install".to_owned()),
        &args,
        &mut ui,
    )
    .map_err(|error| format!("Cannot unpack GeodomDesk: {error}"))?;
    if click_setup {
        args = vec!["--install".to_owned()];
    } else if quick_support {
        args = vec!["--quick_support".to_owned()];
    }
    execute(exe, args, ui).map_err(|error| format!("Cannot start GeodomDesk: {error}"))
}

#[cfg(windows)]
mod win {
    use std::{fs, path::Path};

    pub(super) fn lock_package(
        root: &Path,
        timeout: std::time::Duration,
    ) -> std::io::Result<fs::File> {
        use std::{io, os::windows::fs::OpenOptionsExt, time::Instant};

        const ERROR_SHARING_VIOLATION: i32 = 32;
        fs::create_dir_all(root)?;
        let path = root.join(format!("{}.launch.lock", super::APP_PREFIX));
        let started = Instant::now();
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
            {
                Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {
                    if started.elapsed() >= timeout {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "Another GeodomDesk launch is still in progress. Please try again.",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
                result => return result,
            }
        }
    }

    // Used for privacy mode(magnifier impl).
    pub const RUNTIME_BROKER_EXE: &'static str = "C:\\Windows\\System32\\RuntimeBroker.exe";
    pub const WIN_TOPMOST_INJECTED_PROCESS_EXE: &'static str = "RuntimeBroker_geodomdesk.exe";

    pub(super) fn schedule_verified_update_cleanup() -> std::io::Result<()> {
        use windows::{
            core::{HSTRING, PCWSTR},
            Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT},
        };

        let current_exe = std::env::current_exe()?;
        let is_verified_update = current_exe
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.starts_with(super::VERIFIED_UPDATE_FILE_PREFIX) && name.ends_with(".exe")
            });
        if !is_verified_update {
            return Ok(());
        }

        unsafe {
            MoveFileExW(
                &HSTRING::from(current_exe.as_path()),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            )
        }
        .map_err(std::io::Error::other)
    }

    pub(super) fn copy_runtime_broker(dir: &Path) {
        let src = RUNTIME_BROKER_EXE;
        let tgt = WIN_TOPMOST_INJECTED_PROCESS_EXE;
        let target_file = dir.join(tgt);
        if target_file.exists() {
            if let (Ok(src_file), Ok(tgt_file)) = (fs::read(src), fs::read(&target_file)) {
                let src_md5 = format!("{:x}", md5::compute(&src_file));
                let tgt_md5 = format!("{:x}", md5::compute(&tgt_file));
                if src_md5 == tgt_md5 {
                    return;
                }
            }
        }
        // A running privacy window may still be using its broker. Leave it
        // alone and let the next portable launch refresh the copy.
        if let Err(err) = fs::copy(src, &target_file) {
            if err.kind() != std::io::ErrorKind::NotFound {
                eprintln!("Cannot refresh the privacy helper: {err}");
            }
        }
    }

    /// Check if the executable is a Quick Support version.
    /// Note: This function must be kept in sync with `src/core_main.rs`.
    #[inline]
    pub(super) fn is_quick_support_exe(exe: &str) -> bool {
        let exe = exe.to_lowercase();
        exe.contains("-qs-") || exe.contains("-qs.exe") || exe.contains("_qs.exe")
    }
}

#[cfg(test)]
mod meta_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn package_lock_is_exclusive_bounded_and_reusable() {
        use std::time::Duration;
        let root = std::env::temp_dir().join(format!(
            "geodomdesk-lock-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let lock = win::lock_package(&root, Duration::ZERO).unwrap();
        assert_eq!(
            win::lock_package(&root, Duration::ZERO).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        drop(lock);
        drop(win::lock_package(&root, Duration::ZERO).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unpack_errors_leave_the_installed_build_intact() {
        use bin_reader::BinaryData;
        use std::io::Write;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "geodomdesk-package-test-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let dir = root.join(APP_PREFIX);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("app.exe"), b"installed").unwrap();
        write_meta(&dir, 1, &[]).unwrap();
        let mut payload = Vec::new();
        brotli::CompressorWriter::new(&mut payload, 4096, 1, 22)
            .write_all(b"replacement")
            .unwrap();
        let valid = BinaryData {
            path: "app.exe".into(),
            raw: Box::leak(payload.into_boxed_slice()),
            md5_code: Box::leak(
                format!("{:x}", md5::compute(b"replacement"))
                    .into_bytes()
                    .into_boxed_slice(),
            ),
        };
        let invalid = BinaryData {
            path: "assets/file".into(),
            raw: b"broken",
            md5_code: valid.md5_code,
        };
        let mut reader = BinaryReader {
            files: vec![valid, invalid],
            exe: "app.exe".into(),
            package_paths: vec![],
        };
        assert!(install_package(&reader, &dir, 2).is_err());
        assert_eq!(fs::read(dir.join("app.exe")).unwrap(), b"installed");
        assert_eq!(
            fs::read_to_string(dir.join(APP_METADATA_CONFIG)).unwrap(),
            "timestamp = 1\n"
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        reader.files.pop();
        install_package(&reader, &dir, 2).unwrap();
        assert_eq!(fs::read(dir.join("app.exe")).unwrap(), b"replacement");
        assert!(reader.files[0].installed(&dir));
        fs::write(dir.join("app.exe"), b"changed").unwrap();
        assert!(!reader.files[0].installed(&dir));
        assert_eq!(
            fs::read_to_string(dir.join(APP_METADATA_CONFIG)).unwrap(),
            "timestamp = 2\n"
        );
        assert!(execute(root.join("absent.exe"), Vec::new(), false).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolve_within_rejects_paths_that_escape() {
        let base = Path::new("/base");
        assert_eq!(
            resolve_within(base, "./data/logo.png"),
            Some(base.join("data").join("logo.png"))
        );
        assert_eq!(
            resolve_within(base, ".\\data\\logo.png"),
            Some(base.join("data").join("logo.png"))
        );
        // meta.toml is user-writable, so these must not reach remove_file.
        assert_eq!(resolve_within(base, "../../etc/passwd"), None);
        assert_eq!(resolve_within(base, "/etc/passwd"), None);
        assert_eq!(resolve_within(base, "C:\\Windows\\System32\\x.dll"), None);
        assert_eq!(resolve_within(base, "."), None);
        assert_eq!(resolve_within(base, ""), None);
    }
}
