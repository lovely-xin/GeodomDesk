//! Only a paired import needs recovery. Publish the existing synced staging
//! directory before either replacement. The journal contains file stamps, never
//! a second serialization of credentials or paths supplied by the import.
use super::*;
use anyhow::ensure;
use sha2::{Digest, Sha256};
use std::io::ErrorKind;

type Stamp = (SystemTime, [u8; 32]);

fn stamp(path: &Path) -> Result<Option<Stamp>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(meta.is_file(), "Unexpected configuration file type");
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut hash)?;
    Ok(Some((meta.modified()?, hash.finalize().into())))
}

fn sync_dir(_dir: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(_dir)?.sync_all()?;
    Ok(())
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Plan {
    old_identity: Option<Stamp>,
    old_settings: Option<Stamp>,
    identity: Stamp,
    settings: Stamp,
}

const PLAN: &str = "pair.json";
// A second, independently synced stamp record can finish a half-installed
// pair if the journal is lost. It never authorizes an identity replacement.
const RECEIPT: &str = "pair.receipt";
const PREVIOUS: &str = "previous";

struct Pending<'a> {
    root: PathBuf,
    identity: &'a Path,
    settings: &'a Path,
    plan: Plan,
    guard: fs::File,
}

fn staged(root: &Path, path: &Path) -> Result<PathBuf> {
    Ok(root.join(
        path.file_name()
            .ok_or_else(|| anyhow!("Missing configuration filename"))?,
    ))
}

// Never move the live identity out of the way. Readers must still see it if
// the process exits before replacement, even if the journal is unreadable.
fn retain_identity(identity: &Path, previous: &Path, old: Stamp) -> Result<()> {
    #[cfg(test)]
    let force_copy = super::tests::BEFORE_IDENTITY_RENAME.get().is_some();
    #[cfg(not(test))]
    let force_copy = false;
    if force_copy || fs::hard_link(identity, previous).is_err() {
        // Some filesystems do not support hard links. Retain the exact stored
        // bytes in the private staging directory without decrypting them.
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut copy = options.open(previous)?;
        std::io::copy(&mut fs::File::open(identity)?, &mut copy)?;
        copy.set_modified(old.0)?;
        copy.sync_all()?;
    }
    ensure!(stamp(previous)? == Some(old), "Previous identity changed");
    Ok(())
}

pub(super) fn commit(
    identity: &Path,
    settings: &Path,
    observed: [SystemTime; 2],
    incoming: &Config,
    options: &Config2,
) -> Result<()> {
    // Selection is by modification time. Take both content stamps before
    // staging and compare them again immediately before installing either file.
    let old_identity = stamp(identity)?;
    let old_settings = stamp(settings)?;
    ensure!(
        [old_identity, old_settings].map(|s| s.map_or(SystemTime::UNIX_EPOCH, |x| x.0)) == observed,
        "Configuration changed since import selection"
    );
    let staging = Config::staging_dir(identity)?;
    Config::stage_file(&staging, identity, incoming)?;
    Config::stage_file(&staging, settings, options)?;
    let root = staging.path();
    let pending = identity.with_extension("toml.import-v1");
    ensure!(
        !pending.try_exists()?,
        "Unfinished configuration import. Inspect '{}' and move aside the remaining files before retrying",
        pending.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    if let Some(old) = old_identity {
        retain_identity(identity, &root.join(PREVIOUS), old)?;
    }
    let plan = Plan {
        old_identity,
        old_settings,
        identity: stamp(&staged(root, identity)?)?
            .ok_or_else(|| anyhow!("Missing staged identity"))?,
        settings: stamp(&staged(root, settings)?)?
            .ok_or_else(|| anyhow!("Missing staged settings"))?,
    };
    let stamps = serde_json::to_vec(&plan)?;
    for name in [PLAN, RECEIPT] {
        let mut file = fs::File::create_new(root.join(name))?;
        file.write_all(&stamps)?;
        file.sync_all()?;
    }
    sync_dir(root)?;
    fs::rename(root, &pending)?;
    sync_dir(
        identity
            .parent()
            .ok_or_else(|| anyhow!("Missing configuration directory"))?,
    )?;
    #[cfg(test)]
    if let Some(fault) = super::tests::AFTER_PUBLISH.take() {
        fault(identity, settings);
    }
    // A reader may have acquired the journal first and completed the pair.
    recover(identity, settings)?;
    ensure!(
        stamp(identity)? == Some(plan.identity) && stamp(settings)? == Some(plan.settings),
        "Configuration import did not install the selected files"
    );
    Ok(())
}

impl<'a> Pending<'a> {
    fn install_identity(identity: &'a Path, settings: &'a Path, root: PathBuf) -> Result<Self> {
        let mut journal = root.join(PLAN);
        let primary = journal.try_exists()?;
        if !primary {
            journal = root.join(RECEIPT);
        }
        ensure!(
            fs::symlink_metadata(&root)?.is_dir() && fs::symlink_metadata(&journal)?.is_file(),
            "Unexpected import journal type"
        );
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Exclusive writer. A reader can inspect the plan if the writer stalls.
            options.write(true).share_mode(1 | 4); // FILE_SHARE_READ | FILE_SHARE_DELETE
        }
        // Do not load the live files while another process owns the journal.
        // Reopen on contention so that a removed journal is never replayed.
        // Nothing under the lock calls configuration loading or decryption.
        let started = std::time::Instant::now();
        let guard = loop {
            if started.elapsed() >= Duration::from_secs(2) {
                return Err(std::io::Error::new(
                    ErrorKind::TimedOut,
                    "Configuration import is busy",
                )
                .into());
            }
            let file = match options.open(&journal) {
                #[cfg(windows)]
                Err(e) if e.raw_os_error() == Some(32) => {
                    // ERROR_SHARING_VIOLATION
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                result => result?,
            };
            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                // SAFETY: file owns this descriptor through the call and the lock's lifetime.
                if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != ErrorKind::WouldBlock {
                        return Err(error.into());
                    }
                    drop(file);
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            }
            break file;
        };
        let next = staged(&root, identity)?;
        let plan = match serde_json::from_reader::<_, Plan>((&guard).take(4096)) {
            Ok(plan) if primary => plan,
            saved => {
                let plan = if primary {
                    read_receipt(&root)?
                } else {
                    saved?
                };
                let installed = stamp(settings)?;
                let incoming = stamp(&staged(&root, settings)?)?;
                // A second interruption can leave both files installed before cleanup.
                let matches_settings = match incoming {
                    Some(value) => value == plan.settings && installed == plan.old_settings,
                    None => installed == Some(plan.settings),
                };
                ensure!(
                    stamp(&next)?.is_none()
                        && stamp(identity)? == Some(plan.identity)
                        && matches_settings,
                    "Cannot verify interrupted configuration import"
                );
                plan
            }
        };
        let tx = Self {
            root,
            identity,
            settings,
            plan,
            guard,
        };
        if let Some(incoming) = stamp(&next)? {
            ensure!(
                incoming == tx.plan.identity
                    && stamp(&staged(&tx.root, settings)?)? == Some(tx.plan.settings),
                "Staged configuration changed"
            );
            if stamp(identity)? != tx.plan.old_identity || stamp(settings)? != tx.plan.old_settings
            {
                tx.discard()?;
                return Err(anyhow!("Configuration changed during import"));
            }
            #[cfg(test)]
            if let Some(fault) = super::tests::BEFORE_IDENTITY_RENAME.take() {
                fault();
            }
            if let Err(error) = fs::rename(next, identity) {
                tx.discard()?;
                return Err(error.into());
            }
            tx.sync()?;
        }
        Ok(tx)
    }

    fn sync(&self) -> Result<()> {
        sync_dir(&self.root)?;
        sync_dir(
            self.root
                .parent()
                .ok_or_else(|| anyhow!("Missing configuration directory"))?,
        )
    }

    fn finish(self) -> Result<()> {
        let next = staged(&self.root, self.settings)?;
        if stamp(self.identity)? != Some(self.plan.identity) {
            self.discard()?;
            return Err(anyhow!("Identity changed since import"));
        }
        let apply = || -> Result<()> {
            // Failure even to inspect staged settings requires undoing the
            // first replacement. The cleanup below rejects unexpected files.
            let incoming = stamp(&next)?;
            let installed = stamp(self.settings)?;
            if incoming.is_none()
                && (installed == Some(self.plan.settings) || installed != self.plan.old_settings)
            {
                // Already installed, possibly followed by a later external edit.
                return Ok(());
            }
            ensure!(
                incoming == Some(self.plan.settings),
                "Missing or changed staged settings"
            );
            ensure!(
                installed == self.plan.old_settings,
                "Settings changed since import"
            );
            #[cfg(test)]
            if let Some(fault) = super::tests::BEFORE_SETTINGS_RENAME.take() {
                fault(self.settings);
            }
            fs::rename(&next, self.settings)?;
            Ok(())
        };
        if let Err(error) = apply() {
            // Never roll back over a newer host identity.
            ensure!(
                stamp(self.identity)? == Some(self.plan.identity),
                "Identity changed during import"
            );
            if self.plan.old_identity.is_some() {
                let previous = self.root.join(PREVIOUS);
                ensure!(
                    stamp(&previous)? == self.plan.old_identity,
                    "Previous identity changed"
                );
                fs::rename(previous, self.identity)?;
            } else {
                let original = staged(&self.root, self.identity)?;
                ensure!(stamp(&original)?.is_none(), "Unexpected staged identity");
                fs::rename(self.identity, original)?;
            }
            self.discard()?;
            return Err(error);
        }
        self.discard()
    }

    fn discard(self) -> Result<()> {
        self.sync()?;
        // Only remove our own unchanged files. No recursive deletion in a
        // recovery path, even if a different application left files here.
        for (path, expected) in [
            (staged(&self.root, self.identity)?, Some(self.plan.identity)),
            (staged(&self.root, self.settings)?, Some(self.plan.settings)),
            (self.root.join(PREVIOUS), self.plan.old_identity),
        ] {
            if let Some(actual) = stamp(&path)? {
                ensure!(Some(actual) == expected, "Unexpected staged file");
                fs::remove_file(path)?;
            }
        }
        let receipt = self.root.join(RECEIPT);
        if receipt.try_exists()? {
            ensure!(
                read_receipt(&self.root)? == self.plan,
                "Changed import receipt"
            );
            fs::remove_file(receipt)?;
        }
        let journal = self.root.join(PLAN);
        if journal.try_exists()? {
            ensure!(
                fs::symlink_metadata(&journal)?.is_file(),
                "Unexpected journal type"
            );
            fs::remove_file(journal)?;
        }
        drop(self.guard);
        fs::remove_dir(&self.root)?;
        sync_dir(
            self.root
                .parent()
                .ok_or_else(|| anyhow!("Missing configuration directory"))?,
        )
    }
}

fn read_receipt(root: &Path) -> Result<Plan> {
    let path = root.join(RECEIPT);
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "Unexpected import receipt type"
    );
    Ok(serde_json::from_reader(fs::File::open(path)?.take(4096))?)
}

// If a live writer stalls between renames, pair the installed identity only
// with its checked settings. No locks or writes are needed for this snapshot.
pub(super) fn pending_settings<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
    identity: &Path,
    settings: &Path,
) -> Result<T> {
    let root = identity.with_extension("toml.import-v1");
    let read_plan = || -> Result<Plan> {
        Ok(serde_json::from_reader(
            fs::File::open(root.join(PLAN))?.take(4096),
        )?)
    };
    let plan = read_plan().or_else(|_| read_receipt(&root))?;
    let next = staged(&root, settings)?;
    ensure!(
        stamp(identity)? == Some(plan.identity)
            && stamp(settings)? == plan.old_settings
            && stamp(&next)? == Some(plan.settings),
        "No pending settings for this identity"
    );
    let snapshot = try_load_path(&next)?;
    ensure!(
        stamp(&next)? == Some(plan.settings),
        "Settings moved during read"
    );
    Ok(snapshot)
}

pub(super) fn recover(identity: &Path, settings: &Path) -> Result<()> {
    let root = identity.with_extension("toml.import-v1");
    if !root.try_exists()? {
        return Ok(());
    }
    if fs::symlink_metadata(&root)?.is_dir()
        && !root.join(PLAN).try_exists()?
        && !root.join(RECEIPT).try_exists()?
    {
        // A crash after deleting the journal may leave just its empty directory.
        ensure!(
            fs::read_dir(&root)?.next().is_none(),
            "Unrecognized import directory"
        );
        fs::remove_dir(&root)?;
        return Ok(());
    }
    match Pending::install_identity(identity, settings, root.clone()) {
        Ok(tx) => tx.finish(),
        Err(_) if !root.try_exists()? => Ok(()), // a concurrent writer completed
        Err(error) => Err(error),
    }
}
