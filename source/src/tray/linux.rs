//! Only the optional tray process loads GTK's indicator backend.
use hbb_common::{libc, libloading::Library, log, ResultType};
use std::{
    fs::{File, OpenOptions},
    hash::{Hash, Hasher},
    io,
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::Path,
};

fn lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // The descriptor stays open until the tray exits, including abnormal exits.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

fn session_lock() -> io::Result<File> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(|| hbb_common::directories_next::BaseDirs::new().map(|d| d.cache_dir().to_owned()))
        .ok_or(io::ErrorKind::NotFound)?;
    let mut name = std::collections::hash_map::DefaultHasher::new();
    crate::get_app_name().hash(&mut name);
    // Login services and autostart can have different session variables but
    // share a display. Prefer its name to the optional login session id.
    for key in ["WAYLAND_DISPLAY", "DISPLAY", "XDG_SESSION_ID"] {
        if let Some(value) = std::env::var_os(key).filter(|s| !s.is_empty()) {
            key.hash(&mut name);
            match key {
                "WAYLAND_DISPLAY" => dir.join(value).hash(&mut name),
                // Xorg accepts both :N and :N.0 for its default screen.
                "DISPLAY" => {
                    let display = value.to_string_lossy();
                    display
                        .strip_suffix(".0")
                        .unwrap_or(&display)
                        .hash(&mut name);
                }
                _ => value.hash(&mut name),
            }
            break;
        }
    }
    lock(&dir.join(format!("tray-{:016x}.lock", name.finish())))
}

struct Session {
    _lock: Option<File>,
}

fn claim() -> Option<Session> {
    match session_lock() {
        Ok(file) => Some(Session { _lock: Some(file) }),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
        Err(e) => {
            // Last resort for read-only desktops with no usable runtime or cache directory.
            log::debug!("Tray lock unavailable: {e}");
            (!crate::check_process("--tray", true)).then_some(Session { _lock: None })
        }
    }
}

pub(crate) fn ensure_running() {
    // Probe in the parent to avoid spawning processes on every launch. The
    // child acquires the lock for its lifetime, including concurrent starts.
    if claim().is_none() {
        return;
    }
    hbb_common::allow_err!(crate::platform::check_autostart_config());
    if let Ok(child) = crate::run_me(vec!["--tray"]) {
        crate::server::track_child(child);
    }
}

pub(super) fn run() -> ResultType<()> {
    let Some(_session) = claim() else {
        return Ok(());
    };
    let _indicator = indicator()?;
    gtk::init()?;
    super::make_tray()
}

fn indicator() -> ResultType<Library> {
    // libappindicator-sys 0.9 panics inside the event loop if both optional
    // backends are absent. Use its SONAMEs in the same order and retain the
    // handle so GTK doesn't register the same types twice.
    for name in ["libayatana-appindicator3.so.1", "libappindicator3.so.1"] {
        if let Ok(lib) = unsafe { Library::new(name) } {
            return Ok(lib);
        }
    }
    hbb_common::bail!(
        "No system tray backend. Install libayatana-appindicator3-1 or libappindicator3-1."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_tray_per_session_and_reclaim_on_exit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one");
        let first = lock(&path).unwrap();
        assert_eq!(lock(&path).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        let _other = lock(&dir.path().join("two")).unwrap();
        drop(first);
        assert!(lock(&path).is_ok());
    }

    #[test]
    fn never_follow_or_truncate_an_existing_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("real");
        let alias = dir.path().join("alias");
        std::fs::write(&path, "held").unwrap();
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert!(lock(&alias).is_err());
        assert!(lock(&path).is_ok());
        assert_eq!(std::fs::read(path).unwrap(), b"held");
    }
}
