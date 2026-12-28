//! Stage the entire package before interrupting any running sessions.
//! Only the paths supplied by this package belong to the transaction.
use super::{check_root, is_link};
use hbb_common::{
    anyhow::{anyhow, Context},
    bail, log, ResultType,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;

struct Change {
    target: PathBuf,
    staged: Option<NamedTempFile>,
    digest: Option<[u8; 32]>,
    previous: Option<PathBuf>,
}

// Compute the rollback identity during the copy. Recovery should not depend
// on the package still being present (or unchanged) after a failed start.
fn copy_payload(mut input: fs::File, mut output: impl Write) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut buf = [0; 32768];
    loop {
        let count = input.read(&mut buf)?;
        if count == 0 {
            return Ok(hash.finalize().into());
        }
        output.write_all(&buf[..count])?;
        hash.update(&buf[..count]);
    }
}

impl Change {
    fn restore(&self) -> io::Result<()> {
        let present = match fs::symlink_metadata(&self.target) {
            Ok(info)
                if info.is_file()
                    && !is_link(&info)
                    && self.digest.is_some()
                    && Some(copy_payload(fs::File::open(&self.target)?, io::sink())?)
                        == self.digest =>
            {
                true
            }
            Ok(_) => return Err(io::Error::other("Target changed during the update")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        match &self.previous {
            Some(file) => fs::rename(file, &self.target),
            None if present => fs::remove_file(&self.target),
            None => Ok(()),
        }
    }
}

pub(super) struct Payload {
    root: PathBuf,
    backup: PathBuf,
    files: Vec<Change>,
    directories: Vec<PathBuf>,
    changed: usize,
}

impl Payload {
    pub(super) fn stage(
        source_exe: &Path,
        installed_exe: &Path,
        broker: Option<(&Path, &str)>,
        remove_meta: bool,
        create_backup: impl FnOnce(&Path) -> ResultType<()>,
    ) -> ResultType<Self> {
        let source = source_exe
            .parent()
            .ok_or_else(|| anyhow!("Missing package path"))?;
        let root = installed_exe
            .parent()
            .ok_or_else(|| anyhow!("Missing install path"))?;
        check_root(source)?;
        check_root(root)?;
        let src = fs::canonicalize(source)?;
        let dst = fs::canonicalize(root)?;
        if src.starts_with(&dst) || dst.starts_with(&src) {
            bail!("The update package and installation must be separate");
        }
        let backup = root.join(".geodomdesk-update");
        // Creating the protected directory exclusively also serializes updaters.
        create_backup(&backup).with_context(|| {
            format!("Cannot start update in {}. Check for another update or an incomplete rollback before retrying", backup.display())
        })?;
        let mut package = Self {
            root: root.to_owned(),
            backup,
            files: Vec::new(),
            directories: Vec::new(),
            changed: 0,
        };

        let mut targets = HashSet::new();
        let mut pending = vec![source.to_owned()];
        let mut main = false;
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let path = entry?.path();
                let metadata = fs::symlink_metadata(&path)?;
                if is_link(&metadata) {
                    bail!("Unexpected link in package: {}", path.display());
                }
                let relative = path.strip_prefix(source)?;
                if relative.components().next().is_some_and(|part| {
                    part.as_os_str()
                        .eq_ignore_ascii_case(std::ffi::OsStr::new(".geodomdesk-update"))
                }) {
                    bail!("Reserved update path");
                }
                if metadata.is_dir() {
                    package.ensure_directory(&root.join(relative))?;
                    pending.push(path);
                    continue;
                }
                if !metadata.is_file() {
                    bail!("Invalid update file: {}", path.display());
                }
                let target = if path
                    .as_os_str()
                    .eq_ignore_ascii_case(source_exe.as_os_str())
                {
                    main = true;
                    installed_exe.to_owned()
                } else {
                    root.join(relative)
                };
                // The portable launcher can leave a cached broker in its own
                // directory. Install only the current machine's copy.
                if broker.is_some_and(|(_, name)| {
                    relative
                        .as_os_str()
                        .eq_ignore_ascii_case(std::ffi::OsStr::new(name))
                }) {
                    continue;
                }
                let key = target.to_string_lossy().to_lowercase();
                if !targets.insert(key) {
                    bail!("Duplicate install path: {}", target.display());
                }
                if remove_meta
                    && relative
                        .as_os_str()
                        .eq_ignore_ascii_case(std::ffi::OsStr::new("meta.toml"))
                {
                    continue;
                }
                package.prepare(&target, Some(&path))?;
            }
        }
        if !main {
            bail!("Package executable missing");
        }
        if remove_meta {
            package.prepare(&root.join("meta.toml"), None)?;
        }
        if let Some((source, name)) = broker {
            let target = root.join(name);
            if source.try_exists()? {
                package.prepare(&target, Some(source))?;
            }
        }
        Ok(package)
    }

    fn ensure_directory(&mut self, path: &Path) -> ResultType<()> {
        match fs::symlink_metadata(path) {
            Ok(info) if info.is_dir() && !is_link(&info) => {}
            Ok(_) => bail!("Invalid install directory: {}", path.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(path)?;
                self.directories.push(path.to_owned());
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    fn prepare(&mut self, target: &Path, input: Option<&Path>) -> ResultType<()> {
        let previous = match fs::symlink_metadata(target) {
            Ok(info) if info.is_file() && !is_link(&info) => {
                let backup = self.backup.join(target.strip_prefix(&self.root)?);
                fs::create_dir_all(backup.parent().unwrap())?;
                Some(backup)
            }
            Ok(_) => bail!("Invalid install target: {}", target.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if input.is_none() && previous.is_none() {
            return Ok(());
        }
        let (staged, digest) = if let Some(source) = input {
            // Staging beside the target keeps the same volume and directory ACL.
            let mut temp = NamedTempFile::new_in(target.parent().unwrap())?;
            let input = fs::File::open(source)?;
            let timestamp = input.metadata()?.modified()?;
            let digest = copy_payload(input, temp.as_file_mut())
                .with_context(|| format!("Cannot stage {}", target.display()))?;
            // The broker refresh check compares last-write timestamps.
            temp.as_file().set_modified(timestamp)?;
            (Some(temp), Some(digest))
        } else {
            (None, None)
        };
        self.files.push(Change {
            target: target.to_owned(),
            staged,
            digest,
            previous,
        });
        Ok(())
    }

    fn replace(&mut self) -> ResultType<()> {
        for change in &mut self.files {
            if let Some(previous) = &change.previous {
                fs::rename(&change.target, previous)
                    .with_context(|| format!("Cannot back up {}", change.target.display()))?;
            }
            if let Some(new) = change.staged.take() {
                if let Err(e) = new.persist_noclobber(&change.target) {
                    change.digest = None;
                    if change.previous.is_some() {
                        self.changed += 1;
                    }
                    return Err(e.error)
                        .with_context(|| format!("Cannot replace {}", change.target.display()));
                }
            }
            self.changed += 1;
        }
        Ok(())
    }

    fn restore(&mut self) -> ResultType<()> {
        // Restore every recoverable file even if another one is in use.
        let mut failure = None;
        // The SCM reports STOPPED before Windows unmaps the service image.
        // Share a single deadline across all locked files.
        let deadline = Instant::now() + Duration::from_secs(5);
        for change in self.files[..self.changed].iter().rev() {
            let mut result = change.restore();
            while cfg!(windows)
                && result
                    .as_ref()
                    .is_err_and(|e| matches!(e.raw_os_error(), Some(5 | 32 | 33)))
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(50));
                result = change.restore();
            }
            if let Err(error) = result {
                failure.get_or_insert_with(|| {
                    anyhow!("Cannot restore {}: {error}", change.target.display())
                });
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        self.changed = 0;
        Ok(())
    }

    /// The service must be stopped before the first rename. Only mark the
    /// payload committed after the new service has reported RUNNING.
    pub(super) fn apply(
        &mut self,
        mut start: impl FnMut() -> ResultType<()>,
        stop_failed_start: impl FnOnce() -> ResultType<()>,
    ) -> ResultType<()> {
        let failure = match self.replace() {
            Err(e) => e,
            Ok(()) => match start() {
                Ok(()) => {
                    self.changed = 0;
                    self.directories.clear();
                    return Ok(());
                }
                Err(e) => {
                    stop_failed_start()
                        .with_context(|| format!("Cannot stop failed update: {e:#}"))?;
                    e
                }
            },
        };
        self.restore()
            .with_context(|| format!("Update failed: {failure:#}"))?;
        start().with_context(|| {
            format!("Previous files restored, restart failed after: {failure:#}")
        })?;
        Err(failure)
    }

    pub(super) fn can_launch(&self) -> bool {
        self.changed == 0
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        if !self.can_launch() {
            log::error!(
                "Incomplete update. Previous files retained in {}",
                self.backup.display()
            );
            return;
        }
        self.files.clear();
        for dir in self.directories.iter().rev() {
            // Only empty directories created by this update may be removed.
            let _ = fs::remove_dir(dir);
        }
        if let Err(e) = fs::remove_dir_all(&self.backup) {
            log::warn!(
                "Cannot remove update directory {}: {e}",
                self.backup.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tempfile::{tempdir, TempDir};

    struct Install {
        _tmp: TempDir,
        source: PathBuf,
        target: PathBuf,
    }

    impl Install {
        fn new() -> Self {
            let tmp = tempdir().unwrap();
            let source = tmp.path().join("payload");
            let target = tmp.path().join("installed !& 中文");
            for dir in [&source, &target] {
                fs::create_dir_all(dir.join("data")).unwrap();
            }
            for (file, bytes) in [
                (source.join("fixture.exe"), "new"),
                (source.join("data/plugin.dll"), "new dll"),
                (source.join("meta.toml"), "new meta"),
                (source.join("data/added"), "package"),
                (target.join("client.exe"), "old"),
                (target.join("data/plugin.dll"), "old dll"),
                (target.join("meta.toml"), "old meta"),
                (target.join("unrelated"), "user"),
            ] {
                fs::write(file, bytes).unwrap();
            }
            Self {
                _tmp: tmp,
                source,
                target,
            }
        }

        fn stage(&self, msi: bool) -> ResultType<Payload> {
            Payload::stage(
                &self.source.join("fixture.exe"),
                &self.target.join("client.exe"),
                Some((&self._tmp.path().join("broker.exe"), "broker-copy.exe")),
                msi,
                |dir| Ok(fs::create_dir(dir)?),
            )
        }

        fn previous(&self) {
            assert_eq!(fs::read(self.target.join("client.exe")).unwrap(), b"old");
            assert_eq!(
                fs::read(self.target.join("data/plugin.dll")).unwrap(),
                b"old dll"
            );
            assert_eq!(fs::read(self.target.join("unrelated")).unwrap(), b"user");
            assert_eq!(
                fs::read(self.target.join("meta.toml")).unwrap(),
                b"old meta"
            );
            assert!(!self.target.join("data/added").exists());
            assert!(!self.target.join(".geodomdesk-update").exists());
            assert_eq!(fs::read_dir(&self.target).unwrap().count(), 4);
            assert_eq!(fs::read_dir(self.target.join("data")).unwrap().count(), 1);
        }
    }

    #[test]
    fn failed_preparation_leaves_installed_files_untouched() {
        let f = Install::new();
        fs::remove_file(f.source.join("fixture.exe")).unwrap();
        assert!(f.stage(false).is_err());
        f.previous();
    }

    #[test]
    fn installation_uses_staged_bytes_and_keeps_unrelated_files() {
        for msi in [false, true] {
            let f = Install::new();
            let system_broker = f._tmp.path().join("broker.exe");
            fs::write(f.source.join("broker-copy.exe"), b"obsolete").unwrap();
            if msi {
                fs::write(&system_broker, b"broker").unwrap();
                fs::File::options()
                    .write(true)
                    .open(&system_broker)
                    .unwrap()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(946684800))
                    .unwrap();
            }
            let mut payload = f.stage(msi).unwrap();
            assert!(f.stage(msi).is_err(), "another update was allowed");
            fs::write(f.source.join("fixture.exe"), b"replaced later").unwrap();
            payload
                .apply(|| Ok(()), || panic!("unexpected stop"))
                .unwrap();
            drop(payload);
            assert_eq!(fs::read(f.target.join("client.exe")).unwrap(), b"new");
            assert!(!f.target.join("fixture.exe").exists());
            assert_eq!(
                fs::read(f.target.join("data/plugin.dll")).unwrap(),
                b"new dll"
            );
            assert_eq!(fs::read(f.target.join("data/added")).unwrap(), b"package");
            assert_eq!(fs::read(f.target.join("unrelated")).unwrap(), b"user");
            assert_eq!(f.target.join("meta.toml").exists(), !msi);
            let installed_broker = f.target.join("broker-copy.exe");
            assert_eq!(installed_broker.exists(), msi);
            if msi {
                assert_eq!(fs::read(&installed_broker).unwrap(), b"broker");
                assert_eq!(
                    fs::metadata(&installed_broker).unwrap().modified().unwrap(),
                    fs::metadata(&system_broker).unwrap().modified().unwrap()
                );
            }
            assert!(!f.target.join(".geodomdesk-update").exists());
        }
    }

    #[test]
    fn failed_start_restores_files_before_restarting_the_previous_version() {
        let f = Install::new();
        let mut payload = f.stage(true).unwrap();
        let stopped = Cell::new(false);
        let mut starts = Vec::new();
        let result = payload.apply(
            || {
                starts.push(fs::read_to_string(f.target.join("client.exe"))?);
                if !stopped.get() {
                    bail!("start failed")
                }
                Ok(())
            },
            || {
                stopped.set(true);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(starts, ["new", "old"]);
        assert!(payload.can_launch());
        drop(payload);
        f.previous();
    }

    #[test]
    fn partial_install_never_removes_a_file_created_by_someone_else() {
        let f = Install::new();
        let mut payload = f.stage(false).unwrap();
        // A conflicting file appears between preflight and commit.
        payload.files.sort_by_key(|file| file.previous.is_none());
        let conflict = f.target.join("data/added");
        fs::write(&conflict, b"external").unwrap();
        let mut restarts = 0;
        assert!(payload
            .apply(
                || {
                    restarts += 1;
                    Ok(())
                },
                || panic!("unexpected stop")
            )
            .is_err());
        assert_eq!(restarts, 1);
        assert_eq!(fs::read(&conflict).unwrap(), b"external");
        fs::remove_file(&conflict).unwrap();
        drop(payload);
        f.previous();
    }

    #[test]
    fn rollback_accepts_an_already_removed_addition() {
        let f = Install::new();
        let mut payload = f.stage(false).unwrap();
        let mut starts = 0;
        let result = payload.apply(
            || {
                starts += 1;
                if starts == 1 {
                    fs::remove_file(f.target.join("data/added"))?;
                    bail!("service failed")
                }
                Ok(())
            },
            || Ok(()),
        );
        assert!(result.is_err());
        assert_eq!(starts, 2);
        drop(payload);
        f.previous();
    }

    #[test]
    fn rollback_never_overwrites_an_external_edit() {
        for (relative, replacement) in [("data/added", "changed"), ("data/plugin.dll", "changed")] {
            let f = Install::new();
            let mut payload = f.stage(false).unwrap();
            let path = f.target.join(relative);
            let result = payload.apply(
                || bail!("service failed"),
                || {
                    fs::write(&path, replacement)?;
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert_eq!(fs::read(&path).unwrap(), replacement.as_bytes());
            assert_eq!(fs::read(f.target.join("client.exe")).unwrap(), b"old");
            assert!(!payload.can_launch());
        }
    }

    #[cfg(windows)]
    #[test]
    fn locked_plugin_restores_preceding_changes() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = Install::new();
        let plugin = f.target.join("data/plugin.dll");
        let mut payload = f.stage(true).unwrap();
        payload.files.sort_by_key(|change| change.target == plugin);
        let lock = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(plugin)
            .unwrap();
        assert!(payload
            .apply(|| Ok(()), || panic!("unexpected start"))
            .is_err());
        assert!(payload.can_launch());
        drop(lock);
        drop(payload);
        f.previous();
    }

    #[test]
    fn incomplete_rollback_retains_previous_files_and_blocks_launch() {
        let f = Install::new();
        let mut payload = f.stage(false).unwrap();
        let exe = f.target.join("client.exe");
        let result = payload.apply(
            || bail!("failed"),
            || {
                fs::remove_file(&exe)?;
                fs::create_dir(&exe)?;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!payload.can_launch());
        drop(payload);
        assert_eq!(
            fs::read(f.target.join(".geodomdesk-update/client.exe")).unwrap(),
            b"old"
        );
        assert_eq!(
            fs::read(f.target.join("data/plugin.dll")).unwrap(),
            b"old dll"
        );
        assert!(!f.target.join("data/added").exists());
    }
}
