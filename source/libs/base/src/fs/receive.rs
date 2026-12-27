use super::{
    join_validated_path, validate_no_symlink_components, DataSource, DataStream, FileDigest,
    TransferJob,
};
use hbb_common::{anyhow::anyhow, bail, ResultType};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

// Older clients also read the two numeric fields. Only replace a pair we
// created. In particular, "report.download" may be a completed user file.
#[derive(serde_derive::Deserialize)]
struct Metadata {
    #[serde(default)]
    geodomdesk: bool,
    size: u64,
    modified: u64,
}

#[derive(Debug)]
struct Parts {
    data: PathBuf,
    digest: PathBuf,
}

impl Parts {
    fn candidates(path: &Path) -> [Self; 2] {
        let append = |suffix: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            PathBuf::from(name)
        };
        [
            Self {
                data: append(".download"),
                digest: append(".digest"),
            },
            Self {
                data: append(".geodomdesk-part"),
                digest: append(".geodomdesk-meta"),
            },
        ]
    }

    fn inspect(&self) -> ResultType<(Metadata, u64)> {
        let regular = |path: &Path| -> ResultType<u64> {
            let meta = fs::symlink_metadata(path)?;
            if !meta.is_file() {
                bail!("Transfer staging path is not a regular file");
            }
            #[cfg(windows)]
            if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
                bail!("Transfer staging path is a reparse point");
            }
            Ok(meta.len())
        };
        let len = regular(&self.data)?;
        const LIMIT: u64 = 4096;
        if regular(&self.digest)? > LIMIT {
            bail!("Invalid transfer metadata");
        }
        let mut bytes = Vec::new();
        File::open(&self.digest)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            bail!("Invalid transfer metadata");
        }
        Ok((serde_json::from_slice(&bytes)?, len))
    }

    fn matches(&self, size: u64, modified: u64) -> Option<u64> {
        let (saved, len) = self.inspect().ok()?;
        (saved.size == size
            && saved.modified == modified
            && len > 0
            && len <= size
            && len <= u64::from(u32::MAX))
        .then_some(len)
    }

    fn select(path: &Path, digest: &FileDigest, offset: u64) -> ResultType<(Self, bool)> {
        for parts in Self::candidates(path) {
            if offset != 0 {
                if parts.matches(digest.size, digest.modified) == Some(offset) {
                    return Ok((parts, false));
                }
            } else if !parts.data.try_exists()? && !parts.digest.try_exists()? {
                return Ok((parts, false));
            } else if matches!(parts.inspect(), Ok((meta, _)) if meta.geodomdesk) {
                return Ok((parts, true));
            }
        }
        if offset > 0 {
            bail!("Transfer resume state changed");
        }
        bail!("Transfer staging paths are in use. Choose another file name");
    }

    fn create(&self, digest: &FileDigest) -> ResultType<File> {
        let create = |path: &Path| OpenOptions::new().write(true).create_new(true).open(path);
        let file = create(&self.data)?;
        let result = create(&self.digest).and_then(|mut meta| {
            let encoded = serde_json::json!({
                "size": digest.size, "modified": digest.modified, "geodomdesk": true,
            });
            if let Err(error) = meta.write_all(encoded.to_string().as_bytes()) {
                drop(meta);
                let _ = fs::remove_file(&self.digest);
                return Err(error);
            }
            Ok(())
        });
        if let Err(error) = result {
            drop(file);
            let _ = fs::remove_file(&self.data);
            return Err(error.into());
        }
        Ok(file)
    }
}

pub(super) fn resume_offset(path: &Path, size: u64, modified: u64) -> Option<u64> {
    Parts::candidates(path)
        .iter()
        .find_map(|parts| parts.matches(size, modified))
}

// Uploads and downloads share the same in-process reservation, including
// sidecars which could themselves be the destination of a second transfer.
lazy_static::lazy_static! {
    static ref ACTIVE: Mutex<HashSet<PathBuf>> = Default::default();
}

#[derive(Debug)]
pub(super) struct Target {
    keys: [PathBuf; 3],
    path: PathBuf,
    parts: Parts,
    expected_size: Option<u64>,
    overwrite: bool,
}

impl Drop for Target {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap();
        for key in &self.keys {
            active.remove(key);
        }
    }
}

impl Target {
    fn open(
        path: PathBuf,
        digest: &FileDigest,
        offset: u64,
        overwrite: bool,
    ) -> ResultType<(Self, File)> {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("Missing destination directory"))?;
        fs::create_dir_all(parent)?;
        let dir = fs::canonicalize(parent)?;
        let (parts, replace) = Parts::select(&path, digest, offset)?;
        let key = |leaf: &Path| -> ResultType<PathBuf> {
            let key = dir.join(
                leaf.file_name()
                    .ok_or_else(|| anyhow!("Invalid destination"))?,
            );
            #[cfg(windows)]
            let key = PathBuf::from(key.to_string_lossy().to_lowercase());
            Ok(key)
        };
        let keys = [key(&path)?, key(&parts.data)?, key(&parts.digest)?];
        {
            let mut active = ACTIVE.lock().unwrap();
            if keys.iter().any(|key| active.contains(key)) {
                bail!("Another transfer is writing this file");
            }
            active.extend(keys.iter().cloned());
        }
        let target = Self {
            keys,
            path,
            parts,
            overwrite,
            expected_size: (digest.size != 0 || digest.modified != 0).then_some(digest.size),
        };
        let parts = &target.parts;
        let file = if offset == 0 {
            if replace {
                fs::remove_file(&parts.digest)?;
                fs::remove_file(&parts.data)?;
            }
            parts.create(digest)?
        } else {
            let mut file = OpenOptions::new().write(true).open(&parts.data)?;
            validate_resume_file(&file)?;
            if file.metadata()?.len() != offset {
                bail!("Transfer resume offset changed");
            }
            file.seek(std::io::SeekFrom::Start(offset))?;
            file
        };
        Ok((target, file))
    }

    pub(super) fn cancel(&self) {
        let _ = fs::remove_file(&self.parts.data);
        let _ = fs::remove_file(&self.parts.digest);
    }

    fn publish(self, file: File, modified: u64) -> ResultType<()> {
        if let Some(size) = self.expected_size {
            if file.metadata()?.len() != size {
                bail!("Incomplete file transfer");
            }
        }
        filetime::set_file_handle_times(
            &file,
            None,
            Some(filetime::FileTime::from_unix_time(modified as _, 0)),
        )?;
        file.sync_all()?;
        drop(file);
        if self.overwrite {
            fs::rename(&self.parts.data, &self.path)?;
        } else if let Err(error) = publish_new(&self.parts.data, &self.path) {
            if error.kind() == io::ErrorKind::AlreadyExists {
                bail!("File overwrite requires confirmation");
            }
            bail!("Could not publish the file without overwriting ({error}). The temporary file was kept.");
        }
        cleanup_published_part(&self.parts.digest);
        Ok(())
    }
}

// The destination is already committed. Cleanup errors must not trigger a retry.
fn cleanup_published_part(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != io::ErrorKind::NotFound {
            hbb_common::throttled_log!(
                std::time::Duration::from_secs(60),
                warn,
                "Could not clean up a completed file transfer ({})",
                error
            );
        }
    }
}

#[cfg(windows)]
fn publish_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    // Canonicalizing the existing parent keeps the extended prefix for long
    // paths. Both names are siblings in the same staging directory.
    let dir = fs::canonicalize(to.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let path = dir.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        Ok(path.as_os_str().encode_wide().chain(Some(0)).collect())
    };
    let from = wide(from)?;
    let to = wide(to)?;
    // SAFETY: Both terminated buffers stay alive during the call. Zero flags
    // disallow replacing an existing entry and copying across volumes.
    if unsafe { winapi::um::winbase::MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let source = CString::new(from.as_os_str().as_bytes())?;
        let target = CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: Both C strings live through the syscall. This also works on
        // systems whose libc predates the renameat2 wrapper.
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error(),
            Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
        ) {
            return Err(error);
        }
    }
    // A hard link creates the destination only if absent. If neither primitive
    // is supported, keep the received data and return the filesystem error.
    fs::hard_link(from, to)?;
    cleanup_published_part(from);
    Ok(())
}

fn validate_resume_file(file: &File) -> ResultType<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("Transfer staging path is not a regular file");
    }
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&metadata);
    #[cfg(windows)]
    let links = {
        use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
        use winapi::{
            shared::minwindef::FALSE,
            um::fileapi::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: file stays open and success initializes the entire output.
        unsafe {
            if GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) == FALSE {
                return Err(std::io::Error::last_os_error().into());
            }
            u64::from(info.assume_init().nNumberOfLinks)
        }
    };
    if links != 1 {
        bail!("Hard-linked transfer staging file is not allowed");
    }
    Ok(())
}

impl TransferJob {
    /// The sender was told this path was free. Receiving data in response
    /// does not authorize replacing a file created since that check.
    pub fn expect_new_upload(&mut self, index: i32) {
        if matches!(self.digest, Some((pending, _)) if pending == index) {
            self.new_upload = Some(index);
        }
    }

    fn receive_path(&self, index: i32) -> ResultType<PathBuf> {
        if self.is_download() {
            return self.download_target(index);
        }
        let entry = self
            .files
            .get(index as usize)
            .ok_or_else(|| anyhow!("Wrong file number"))?;
        let DataSource::FilePath(base) = &self.data_source else {
            bail!("Upload destination is not a file path");
        };
        let path = join_validated_path(base, &entry.name)?;
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("Missing upload directory"))?
            .to_path_buf();
        let leaf = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(|| anyhow!("Invalid upload destination"))?;
        for suffix in ["download", "digest"] {
            validate_no_symlink_components(&parent, &format!("{leaf}.{suffix}"))?;
        }
        Ok(path)
    }

    pub(super) async fn begin_receive(&mut self, index: i32, offset: u32) -> ResultType<()> {
        let path = self.receive_path(index)?;
        let digest = match &self.digest {
            Some((pending, _)) if *pending != index => bail!("Unexpected transfer file number"),
            Some((_, d)) => FileDigest {
                size: d.size,
                modified: d.modified,
            },
            None => FileDigest::default(),
        };
        self.finish_receive().await?;
        let confirmation = self.download_confirmation_offset(index);
        let download = self.is_download();
        let offset = u64::from(confirmation.unwrap_or(offset));
        // Upload senders decide whether to overwrite. A resume reply only
        // authorizes appending to the matching partial file.
        let overwrite = offset == 0
            && if download {
                confirmation == Some(0)
            } else {
                self.new_upload != Some(index)
            };
        let (target, file) = tokio::task::spawn_blocking(move || {
            if !overwrite
                && (path.try_exists()? || (download && confirmation.is_none() && has_parts(&path)?))
            {
                bail!("File overwrite requires confirmation");
            }
            Target::open(path, &digest, offset, overwrite)
        })
        .await??;
        self.finished_size += offset;
        self.transferred += offset;
        self.digest = None;
        self.new_upload = None;
        self.file_num = index;
        self.data_stream = Some(DataStream::FileStream(tokio::fs::File::from_std(file)));
        self.receiver = Some(target);
        Ok(())
    }

    pub async fn resume_upload(&mut self, index: i32, offset: u32) -> ResultType<()> {
        if offset == 0 {
            return Ok(());
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            bail!("Document transfers must be restarted after interruption");
        }
        // Consume a confirmation only once. A late reply must not finalize
        // the file currently being written or seek the next file.
        if !matches!(self.digest, Some((pending, _)) if pending == index) {
            return Ok(());
        }
        self.begin_receive(index, offset).await
    }

    pub async fn finish_receive(&mut self) -> ResultType<()> {
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.finish_document().await;
        }
        let Some(target) = self.receiver.take() else {
            return Ok(());
        };
        let Some(DataStream::FileStream(file)) = self.data_stream.take() else {
            bail!("Transfer file stream is missing");
        };
        let file = file.into_std().await;
        if self.receive_path(self.file_num)? != target.path {
            bail!("Transfer destination changed");
        }
        let modified = self.files[self.file_num as usize].modified_time;
        tokio::task::spawn_blocking(move || target.publish(file, modified)).await?
    }
}

pub(super) fn has_parts(path: &Path) -> ResultType<bool> {
    let [primary, _] = Parts::candidates(path);
    Ok(primary.data.try_exists()? || primary.digest.try_exists()?)
}
