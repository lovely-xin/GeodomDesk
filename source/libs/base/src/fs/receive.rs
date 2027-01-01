use super::{
    join_validated_path, validate_no_symlink_components, DataSource, DataStream, FileDigest,
    TransferJob,
};
use crate::message_proto::FileTransferDigest;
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

    fn for_resume(path: &Path, size: u64, modified: u64) -> Option<(Self, u64)> {
        let mut owned = None;
        let mut legacy = None;
        for (i, parts) in IntoIterator::into_iter(Self::candidates(path)).enumerate() {
            let Ok((saved, len)) = parts.inspect() else {
                continue;
            };
            if saved.size != size
                || saved.modified != modified
                || len == 0
                || len > size
                || len > u64::from(u32::MAX)
            {
                continue;
            }
            if saved.geodomdesk {
                // Two different prefixes could both pass the size check.
                if owned.is_some() {
                    return None;
                }
                owned = Some((parts, len));
            } else if i == 0 {
                legacy = Some((parts, len));
            }
        }
        owned.or(legacy)
    }

    fn for_new_transfer(path: &Path) -> ResultType<(Self, bool)> {
        for parts in Self::candidates(path) {
            if !parts.data.try_exists()? && !parts.digest.try_exists()? {
                return Ok((parts, false));
            }
            if matches!(parts.inspect(), Ok((meta, _)) if meta.geodomdesk) {
                return Ok((parts, true));
            }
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

// Approval to replace a partial file does not extend to a file that
// arrives at that path while the sender waits for a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WriteMode {
    Create,
    Restart(FileStamp),
    Replace(FileStamp),
    #[cfg(any(target_os = "android", test))]
    Document,
}

pub(super) fn partial(
    path: &Path,
    resume: bool,
    size: u64,
    modified: u64,
) -> ResultType<Option<(FileStamp, u64)>> {
    if resume {
        if let Some((parts, len)) = Parts::for_resume(path, size, modified) {
            return Ok(Some((FileStamp::read(&parts.data)?, len)));
        }
    }
    let (parts, replace) = Parts::for_new_transfer(path)?;
    if replace {
        Ok(Some((FileStamp::read(&parts.data)?, 0)))
    } else {
        Ok(None)
    }
}

// Uploads and downloads share the same in-process reservation, including
// sidecars which could themselves be the destination of a second transfer.
lazy_static::lazy_static! {
    static ref ACTIVE: Mutex<HashSet<PathBuf>> = Default::default();
}

#[derive(Debug)]
pub(super) struct Target {
    _reservation: Reservation,
    path: PathBuf,
    parts: Parts,
    data_id: FileId,
    digest_id: FileStamp,
    expected_size: Option<u64>,
    // Per file, including the resume offset, advanced only after a full block flush.
    pub(super) confirmed: u64,
    original: Option<FileStamp>,
}

#[derive(Debug)]
struct Reservation([PathBuf; 3]);

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap();
        for key in &self.0 {
            active.remove(key);
        }
    }
}

impl Target {
    fn open(
        path: PathBuf,
        digest: &FileDigest,
        offset: u64,
        mode: Option<WriteMode>,
    ) -> ResultType<(Self, File)> {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow!("Missing destination directory"))?;
        fs::create_dir_all(parent)?;
        let dir = fs::canonicalize(parent)?;
        let original = if path.try_exists()? {
            match mode {
                Some(WriteMode::Replace(file)) if offset == 0 && file.matches(&path) => Some(file),
                None if offset == 0 => Some(FileStamp::read(&path)?),
                _ => bail!("File overwrite requires confirmation"),
            }
        } else {
            None
        };
        let (parts, replace) = if offset == 0 {
            Parts::for_new_transfer(&path)?
        } else {
            let (parts, _) = Parts::for_resume(&path, digest.size, digest.modified)
                .filter(|(_, len)| *len == offset)
                .ok_or_else(|| anyhow!("Transfer resume state changed"))?;
            (parts, false)
        };
        if let Some(WriteMode::Restart(file)) = mode {
            // A restart can select an unused pair, leaving a legacy partial intact.
            if (offset != 0 || replace) && !file.matches(&parts.data) {
                bail!("Transfer resume state changed");
            }
        } else if replace && mode == Some(WriteMode::Create) {
            bail!("File overwrite requires confirmation");
        }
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
        let reservation = Reservation(keys);
        let file = if offset == 0 {
            if replace {
                fs::remove_file(&parts.digest)?;
                fs::remove_file(&parts.data)?;
            }
            parts.create(digest)?
        } else {
            let mut file = OpenOptions::new().write(true).open(&parts.data)?;
            if file.metadata()?.len() != offset {
                bail!("Transfer resume offset changed");
            }
            file.seek(std::io::SeekFrom::Start(offset))?;
            file
        };
        let data_id = file_id(&file)?;
        if data_id.links != 1 {
            bail!("Hard-linked transfer staging file is not allowed");
        }
        let target = Self {
            _reservation: reservation,
            path,
            data_id,
            digest_id: FileStamp::read(&parts.digest)?,
            parts,
            original,
            expected_size: digest.expected_size(),
            confirmed: offset,
        };
        Ok((target, file))
    }

    fn preserve_prefix(&self, file: &File) -> io::Result<bool> {
        // A partial write may have extended the file beyond the last reported block.
        // Never extend a shortened file with zeroes or modify a replacement.
        if self.confirmed == 0
            || self.confirmed > u64::from(u32::MAX)
            || !self.expected_size.is_some_and(|size| self.confirmed < size)
            || self.original.is_some()
            || !self.data_id.matches(&self.parts.data)
            || !self.digest_id.matches(&self.parts.digest)
            || file.metadata()?.len() < self.confirmed
        {
            return Ok(false);
        }
        file.set_len(self.confirmed)?;
        file.sync_all()?;
        Ok(true)
    }

    pub(super) fn cancel(&self) {
        if self.data_id.matches(&self.parts.data) {
            let _ = fs::remove_file(&self.parts.data);
        }
        self.remove_digest();
    }

    fn remove_digest(&self) {
        if self.digest_id.matches(&self.parts.digest) {
            cleanup_published_part(&self.parts.digest);
        }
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
        if !self.data_id.matches(&self.parts.data) {
            bail!("Transfer staging file changed");
        }
        drop(file);
        if let Some(original) = &self.original {
            if !original.matches(&self.path) {
                bail!("Destination changed during transfer");
            }
            fs::rename(&self.parts.data, &self.path)?;
        } else if let Err(error) = publish_new(&self.parts.data, &self.path) {
            if error.kind() == io::ErrorKind::AlreadyExists {
                bail!("File overwrite requires confirmation");
            }
            bail!("Could not publish the file without overwriting ({error}). The temporary file was kept.");
        }
        self.remove_digest();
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

// A user may move a partial file or save another file under the same name
// during a long transfer. Compare file identities before publishing or cleaning up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileId {
    device: u64,
    index: u64,
    links: u64,
}

impl FileId {
    fn matches(&self, path: &Path) -> bool {
        path_identity(path).is_ok_and(|(id, _)| &id == self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    id: FileId,
    pub size: u64,
    pub modified: std::time::SystemTime,
}

impl FileStamp {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let (id, meta) = path_identity(path)?;
        Ok(Self {
            id,
            size: meta.len(),
            modified: meta.modified()?,
        })
    }

    fn matches(&self, path: &Path) -> bool {
        Self::read(path).is_ok_and(|stamp| &stamp == self)
    }
}

fn path_identity(path: &Path) -> io::Result<(FileId, fs::Metadata)> {
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(path)?;
        Ok((regular_file_id(&meta)?, meta))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use winapi::um::winbase::FILE_FLAG_OPEN_REPARSE_POINT;
        let file = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        Ok((file_id(&file)?, file.metadata()?))
    }
}

#[cfg(unix)]
fn regular_file_id(meta: &fs::Metadata) -> io::Result<FileId> {
    use std::os::unix::fs::MetadataExt;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular file",
        ));
    }
    Ok(FileId {
        device: meta.dev(),
        index: meta.ino(),
        links: meta.nlink(),
    })
}

#[cfg(unix)]
fn file_id(file: &File) -> io::Result<FileId> {
    regular_file_id(&file.metadata()?)
}

#[cfg(windows)]
fn file_id(file: &File) -> io::Result<FileId> {
    let info = {
        use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
        use winapi::{
            shared::minwindef::FALSE,
            um::fileapi::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
        };
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: file stays open and success initializes the entire output.
        unsafe {
            if GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) == FALSE {
                return Err(io::Error::last_os_error());
            }
            info.assume_init()
        }
    };
    use winapi::um::winnt::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular file",
        ));
    }
    Ok(FileId {
        device: u64::from(info.dwVolumeSerialNumber),
        index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        links: u64::from(info.nNumberOfLinks),
    })
}

impl TransferJob {
    /// Limit the upcoming write to the conflict the peer was actually shown.
    pub async fn receive_digest(
        &mut self,
        resume: bool,
        digest: &FileTransferDigest,
    ) -> ResultType<super::DigestCheckResult> {
        // A conflict on the next file must not discard the previous one.
        if digest.file_num > self.file_num {
            self.finish_receive().await?;
            self.file_num = digest.file_num;
            self.set_file_confirmed(false);
        }
        let path = self.receive_path(digest.file_num)?;
        let digest = digest.clone();
        let (mode, result) =
            tokio::task::spawn_blocking(move || super::check_destination(resume, &path, &digest))
                .await??;
        self.write_mode = Some(mode);
        Ok(result)
    }

    fn receive_path(&self, index: i32) -> ResultType<PathBuf> {
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return Ok(self.document_path(index as usize)?.into());
        }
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
        let offset = u64::from(confirmation.unwrap_or(offset));
        // Upload senders decide whether to overwrite. A resume only
        // authorizes appending to the matching partial file.
        let mode = if self.is_download() && confirmation.is_none() {
            Some(WriteMode::Create)
        } else {
            self.write_mode
        };
        let (target, file) =
            tokio::task::spawn_blocking(move || Target::open(path, &digest, offset, mode))
                .await??;
        self.finished_size += offset;
        self.digest = None;
        self.write_mode = None;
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

    // The controller also cancels a job after a local write error. Detach the
    // recovered prefix first, so that cleanup still applies to explicit cancels.
    pub(super) async fn preserve_download(&mut self) -> ResultType<()> {
        let Some(DataStream::FileStream(file)) = self.data_stream.take() else {
            return Ok(());
        };
        let Some(target) = self.receiver.take() else {
            return Ok(());
        };
        let file = file.into_std().await;
        tokio::task::spawn_blocking(move || {
            if !matches!(target.preserve_prefix(&file), Ok(true)) {
                drop(file);
                target.cancel();
            }
        })
        .await?;
        Ok(())
    }

    pub async fn finish_receive(&mut self) -> ResultType<()> {
        if let Some(error) = &self.resume_error {
            bail!("{}", error);
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.finish_document().await;
        }
        let Some(target) = self.receiver.take() else {
            return Ok(());
        };
        let result = self.publish_received(target).await;
        if let Err(error) = &result {
            // A late EOF must not reopen this file as a fresh, empty transfer.
            self.resume_error = Some(error.to_string());
        }
        result
    }

    async fn publish_received(&mut self, target: Target) -> ResultType<()> {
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
