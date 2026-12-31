#[cfg(windows)]
use std::os::windows::prelude::*;
use std::{
    fmt::{Debug, Display},
    io::Cursor,
    path::{Path, PathBuf},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_derive::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufStream as TokioBufStream},
    time::Instant,
};

use crate::message_proto::*;
// https://doc.rust-lang.org/std/os/windows/fs/trait.MetadataExt.html
use hbb_common::{
    anyhow::anyhow,
    bail,
    compress::{compress, decompress_checked},
    config::Config,
    get_version_number, ResultType, Stream,
};

static NEXT_JOB_ID: AtomicI32 = AtomicI32::new(1);

#[cfg(any(target_os = "android", test))]
pub mod android;

#[cfg(any(target_os = "android", all(test, unix)))]
mod android_transfer;

#[cfg(any(target_os = "android", all(test, unix)))]
mod android_descriptor;

pub mod download;
mod receive;

#[cfg(test)]
#[path = "fs/download_tests.rs"]
mod download_tests;

pub fn get_next_job_id() -> i32 {
    NEXT_JOB_ID.fetch_add(1, Ordering::SeqCst)
}

pub fn update_next_job_id(id: i32) {
    NEXT_JOB_ID.store(id, Ordering::SeqCst);
}

pub fn read_dir(path: &Path, include_hidden: bool) -> ResultType<FileDirectory> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(path) {
        return android::read_dir(&get_string(path), include_hidden);
    }
    read_folder(path, include_hidden, true)
}

fn modified_seconds(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs())
}

// Browsing can show the remaining entries. A transfer or deletion must have
// a complete list before reporting its size or requesting confirmation.
fn read_folder(
    path: &Path,
    include_hidden: bool,
    allow_partial: bool,
) -> ResultType<FileDirectory> {
    let mut dir = FileDirectory {
        path: get_string(path),
        ..Default::default()
    };
    #[cfg(windows)]
    if dir.path == "/" {
        let drives = unsafe { winapi::um::fileapi::GetLogicalDrives() };
        for i in 0..32 {
            if drives & (1 << i) != 0 {
                let name = format!(
                    "{}:",
                    std::char::from_u32('A' as u32 + i as u32).unwrap_or('A')
                );
                dir.entries.push(FileEntry {
                    name,
                    entry_type: FileType::DirDrive.into(),
                    ..Default::default()
                });
            }
        }
        return Ok(dir);
    }
    for entry in path.read_dir()? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) if allow_partial => continue,
            Err(err) => return Err(err.into()),
        };
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(_) if allow_partial => continue,
            Err(err) => return Err(err.into()),
        };
        let name = entry.file_name();
        #[cfg(windows)]
        let is_hidden = meta.file_attributes() & 0x2 != 0;
        #[cfg(not(windows))]
        let is_hidden = name.as_encoded_bytes().first() == Some(&b'.');
        if is_hidden && !include_hidden {
            continue;
        }
        let name = match name.into_string() {
            Ok(name) => name,
            Err(_) if allow_partial => continue,
            Err(_) => bail!("File name is not valid UTF-8"),
        };
        let (entry_type, size) = if meta.is_dir() {
            (FileType::Dir.into(), 0)
        } else if meta.file_type().is_symlink() {
            let kind = if entry.path().is_dir() {
                FileType::DirLink
            } else {
                FileType::FileLink
            };
            (kind.into(), 0)
        } else if meta.is_file() {
            (FileType::File.into(), meta.len())
        } else {
            // Pipes, devices and sockets cannot be copied as regular files.
            continue;
        };
        let modified_time = modified_seconds(&meta);
        dir.entries.push(FileEntry {
            name,
            entry_type,
            is_hidden,
            size,
            modified_time,
            ..Default::default()
        });
    }
    Ok(dir)
}

#[inline]
pub fn get_file_name(p: &Path) -> String {
    p.file_name()
        .map(|p| p.to_str().unwrap_or(""))
        .unwrap_or("")
        .to_owned()
}

#[inline]
pub fn get_string(path: &Path) -> String {
    path.to_str().unwrap_or("").to_owned()
}

#[inline]
pub fn get_path(path: &str) -> PathBuf {
    Path::new(path).to_path_buf()
}

#[inline]
pub fn get_home_as_string() -> String {
    #[cfg(target_os = "android")]
    match android::home() {
        Ok(Some(path)) => return path,
        Ok(None) => {}
        Err(error) => {
            log::trace!("Unable to load the selected document location: {}", error);
            return android::ROOT.trim_end_matches('/').to_owned();
        }
    }
    get_string(&Config::get_home())
}

fn read_dir_recursive(path: &Path, include_hidden: bool) -> ResultType<Vec<FileEntry>> {
    let meta = std::fs::metadata(path)?;
    if meta.is_file() {
        return Ok(vec![FileEntry {
            entry_type: FileType::File.into(),
            size: meta.len(),
            modified_time: modified_seconds(&meta),
            ..Default::default()
        }]);
    }
    if !meta.is_dir() {
        bail!("Expected a regular file or directory");
    }

    // File indices are part of the resume protocol. Keep depth-first order
    // without retaining a call frame or copying every subtree at each level.
    let mut files = Vec::new();
    let mut pending = read_folder(path, include_hidden, false)?.entries;
    pending.reverse();
    while let Some(entry) = pending.pop() {
        match entry.entry_type.enum_value() {
            Ok(FileType::File) => files.push(entry),
            Ok(FileType::Dir) => {
                let prefix = Path::new(&entry.name);
                let folder = read_folder(&path.join(prefix), include_hidden, false)?;
                pending.extend(folder.entries.into_iter().rev().map(|mut child| {
                    child.name = get_string(&prefix.join(child.name));
                    child
                }));
            }
            _ => {}
        }
    }
    Ok(files)
}

pub fn get_recursive_files(path: &str, include_hidden: bool) -> ResultType<Vec<FileEntry>> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(path)) {
        return android::recursive_files(path, include_hidden);
    }
    read_dir_recursive(Path::new(path), include_hidden)
}

pub fn get_empty_dirs_recursive(
    path: &str,
    include_hidden: bool,
) -> ResultType<Vec<FileDirectory>> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(path)) {
        return android::empty_dirs(path, include_hidden);
    }
    let root = get_path(path);
    let mut dirs = Vec::new();
    if root.is_file() {
        return Ok(dirs);
    }
    let mut pending = vec![root];
    while let Some(dir) = pending.pop() {
        let fd = read_folder(&dir, include_hidden, false)?;
        if fd.entries.is_empty() {
            dirs.push(fd);
        } else {
            for entry in fd.entries.iter().rev() {
                if entry.entry_type.enum_value() == Ok(FileType::Dir) {
                    pending.push(dir.join(&entry.name));
                }
            }
        }
    }
    Ok(dirs)
}

#[inline]
pub fn is_file_exists(file_path: &str) -> bool {
    return Path::new(file_path).exists();
}

#[inline]
pub fn can_enable_overwrite_detection(version: i64) -> bool {
    version >= get_version_number("1.1.10")
}

#[repr(i32)]
#[derive(Copy, Clone, Serialize, Debug, PartialEq)]
pub enum JobType {
    Generic = 0,
    Printer = 1,
}

impl Default for JobType {
    fn default() -> Self {
        JobType::Generic
    }
}

impl From<JobType> for file_transfer_send_request::FileType {
    fn from(t: JobType) -> Self {
        match t {
            JobType::Generic => file_transfer_send_request::FileType::Generic,
            JobType::Printer => file_transfer_send_request::FileType::Printer,
        }
    }
}

impl From<i32> for JobType {
    fn from(value: i32) -> Self {
        match value {
            0 => JobType::Generic,
            1 => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

impl Into<i32> for JobType {
    fn into(self) -> i32 {
        self as i32
    }
}

impl JobType {
    pub fn from_proto(t: ::protobuf::EnumOrUnknown<file_transfer_send_request::FileType>) -> Self {
        match t.enum_value() {
            Ok(file_transfer_send_request::FileType::Generic) => JobType::Generic,
            Ok(file_transfer_send_request::FileType::Printer) => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

#[derive(Debug)]
pub enum DataSource {
    FilePath(PathBuf),
    MemoryCursor(Cursor<Vec<u8>>),
}

impl Default for DataSource {
    fn default() -> Self {
        DataSource::FilePath(PathBuf::new())
    }
}

impl serde::Serialize for DataSource {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            DataSource::FilePath(p) => serializer.serialize_str(p.to_str().unwrap_or("")),
            DataSource::MemoryCursor(_) => serializer.serialize_str(""),
        }
    }
}

impl Display for DataSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataSource::FilePath(p) => write!(f, "File: {}", p.to_string_lossy().to_string()),
            DataSource::MemoryCursor(_) => write!(f, "Bytes"),
        }
    }
}

impl DataSource {
    fn to_meta(&self) -> String {
        match self {
            DataSource::FilePath(p) => p.to_string_lossy().to_string(),
            DataSource::MemoryCursor(_) => "".to_string(),
        }
    }
}

enum DataStream {
    FileStream(File),
    BufStream(TokioBufStream<Cursor<Vec<u8>>>),
}

impl Debug for DataStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataStream::FileStream(fs) => write!(f, "{:?}", fs),
            DataStream::BufStream(_) => write!(f, "BufStream"),
        }
    }
}

impl DataStream {
    async fn write_all(&mut self, buf: &[u8]) -> ResultType<()> {
        match self {
            DataStream::FileStream(file) => {
                file.write_all(buf).await?;
                // Finish Tokio's pending write before reporting progress. A disconnect
                // can drop the job and reopen its staging file at this boundary.
                file.flush().await?;
            }
            DataStream::BufStream(bs) => bs.write_all(buf).await?,
        }
        Ok(())
    }

    async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            DataStream::FileStream(fs) => fs.read(buf).await,
            DataStream::BufStream(bs) => bs.read(buf).await,
        }
    }
}

#[derive(Default, Serialize, Deserialize, Debug)]
pub struct FileDigest {
    pub size: u64,
    pub modified: u64,
}

impl FileDigest {
    fn expected_size(&self) -> Option<u64> {
        (self.size != 0 || self.modified != 0).then_some(self.size)
    }
}

#[derive(Default, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TransferJob {
    #[cfg(any(target_os = "android", all(test, unix)))]
    #[serde(skip)]
    document_transfer: android_transfer::DocumentTransfer,
    pub id: i32,
    pub r#type: JobType,
    pub remote: String,
    pub data_source: DataSource,
    // A local print destination belongs to this receive job, never to a peer or checkpoint.
    #[serde(skip)]
    pub printer_name: Option<String>,
    pub show_hidden: bool,
    pub is_remote: bool,
    pub is_last_job: bool,
    pub is_resume: bool,
    pub file_num: i32,
    #[serde(skip_serializing)]
    files: Vec<FileEntry>,
    pub conn_id: i32, // server only

    #[serde(skip)]
    resume_error: Option<String>,
    // Keep the handle's full timestamp locally. The wire digest rounds it to seconds.
    #[serde(skip)]
    offered_source: Option<(u64, SystemTime)>,
    #[serde(skip)]
    pending_eof: Option<i32>,
    #[serde(skip_serializing)]
    data_stream: Option<DataStream>,
    pub total_size: u64,
    finished_size: u64,
    // Speed samples count block payloads after compression, excluding resumed bytes.
    transferred: u64,
    enable_overwrite_detection: bool,
    file_confirmed: bool,
    // indicating the last file is skipped
    file_skipped: bool,
    file_is_waiting: bool,
    default_overwrite_strategy: Option<bool>,
    #[serde(skip_serializing)]
    digest: Option<(i32, FileDigest)>,
    #[serde(skip)]
    write_mode: Option<receive::WriteMode>,
    #[serde(skip)]
    download: Option<download::DownloadState>,
    #[serde(skip)]
    receiver: Option<receive::Target>,
    #[serde(skip)]
    expected_entry: Option<[u8; 32]>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct TransferJobMeta {
    #[serde(default)]
    pub id: i32,
    #[serde(default)]
    pub remote: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub show_hidden: bool,
    #[serde(default)]
    pub file_num: i32,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_name: Option<[u8; 32]>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct RemoveJobMeta {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default)]
    pub no_confirm: bool,
}

#[inline]
fn get_ext(name: &str) -> &str {
    if let Some(i) = name.rfind('.') {
        return &name[i + 1..];
    }
    ""
}

#[inline]
fn is_compressed_file(name: &str) -> bool {
    let compressed_exts = ["xz", "gz", "zip", "7z", "rar", "bz2", "tgz", "png", "jpg"];
    let ext = get_ext(name);
    compressed_exts.iter().any(|x| ext.eq_ignore_ascii_case(x))
}

pub fn validate_file_name_no_traversal(name: &str) -> ResultType<()> {
    if name.bytes().any(|b| b == 0) {
        bail!("file name contains null bytes");
    }
    let has_traversal = name
        .split(|c: char| c == '/' || (cfg!(windows) && c == '\\'))
        .filter(|s| !s.is_empty())
        .any(|s| s == "..");
    if has_traversal {
        bail!("path traversal detected in file name");
    }
    #[cfg(windows)]
    {
        if name.len() >= 2 {
            let bytes = name.as_bytes();
            if bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                bail!("absolute path detected in file name");
            }
        }
        if name.starts_with('/') || name.starts_with('\\') {
            bail!("absolute path detected in file name");
        }
    }
    #[cfg(not(windows))]
    if name.starts_with('/') {
        bail!("absolute path detected in file name");
    }
    Ok(())
}

pub const TRANSFER_LIST_CHANGED: &str = "Transfer file list changed. Restart the transfer.";

// Opening a saved cursor at the end of a shorter listing would report
// success without sending the interrupted file. Fresh empty batches start at 0.
fn validate_transfer_start(file_num: i32, files: &[FileEntry]) -> ResultType<()> {
    if file_num != 0 && files.get(file_num as usize).is_none() {
        bail!("{}", TRANSFER_LIST_CHANGED);
    }
    Ok(())
}

// Only the checkpoint's relative path matters here. Changes to the same
// file still go through the existing size and modification-time checks.
fn entry_name(files: &[FileEntry], index: i32) -> Option<[u8; 32]> {
    use hbb_common::sha2::{Digest, Sha256};
    let name = &files.get(index as usize)?.name;
    (!name.is_empty()).then(|| Sha256::digest(name.as_bytes()).into())
}

fn validate_transfer_file_names(files: &[FileEntry]) -> ResultType<()> {
    // Single-file transfer may use an empty relative name, because
    // the destination file path is carried by transfer metadata.
    if files.len() == 1 && files.first().map_or(false, |f| f.name.is_empty()) {
        return Ok(());
    }
    for file in files {
        if file.name.is_empty() {
            bail!("empty file name in multi-file transfer");
        }
        validate_file_name_no_traversal(&file.name)?;
    }
    Ok(())
}

#[inline]
fn validate_fs_path_argument(path: &str, arg_name: &str) -> ResultType<()> {
    if path.is_empty() {
        bail!("{arg_name} cannot be empty");
    }
    if path.bytes().any(|b| b == 0) {
        bail!("{arg_name} contains null bytes");
    }
    Ok(())
}

fn validate_no_symlink_components(base: &PathBuf, name: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(base) {
        // Document IDs are resolved and confined to their grant by Android, not the OS filesystem.
        return Ok(());
    }
    if name.is_empty() {
        return Ok(());
    }
    let mut current = base.clone();
    for component in Path::new(name).components() {
        match component {
            std::path::Component::Normal(seg) => {
                current.push(seg);
                // Best-effort guard: path-based checks are inherently TOCTOU-prone
                // if local filesystem state changes between validation and write.
                match std::fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        // This is inherent to filesystem-based checks and acknowledged as a limitation.
                        // For true protection, you'd need openat(2) / O_NOFOLLOW at write time.
                        if meta.file_type().is_symlink() {
                            bail!("symlink path component is not allowed");
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        // Component does not exist yet, continue best-effort validation.
                    }
                    Err(err) => {
                        bail!(
                            "failed to validate path component '{}': {}",
                            current.display(),
                            err
                        );
                    }
                }
            }
            std::path::Component::CurDir => {}
            _ => {
                bail!("invalid file name component");
            }
        }
    }
    Ok(())
}

async fn remove_previous_transfer_file(path: &Path) -> ResultType<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.file_type().is_file() => {
            #[cfg(windows)]
            if metadata.file_attributes() & 0x400 != 0 {
                bail!("Transfer staging path is a reparse point: {}", path.display());
            }
            tokio::fs::remove_file(path).await?;
            Ok(())
        }
        Ok(_) => bail!("Transfer staging path is not a regular file: {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Validate an untrusted relative file name and existing path components before joining it.
pub fn join_validated_path(base: &PathBuf, name: &str) -> ResultType<PathBuf> {
    validate_file_name_no_traversal(name)?;
    validate_no_symlink_components(base, name)?;
    Ok(TransferJob::join(base, name))
}

impl TransferJob {
    #[allow(clippy::too_many_arguments)]
    pub fn new_write(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        enable_overwrite_detection: bool,
    ) -> Self {
        log::debug!("Created receive job {id}");
        let is_download = is_remote && r#type == JobType::Generic;
        #[cfg(any(target_os = "android", all(test, unix)))]
        let is_download = is_download
            && !matches!(&data_source, DataSource::FilePath(path) if android::is_path(path));
        Self {
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files: Vec::new(),
            total_size: 0,
            enable_overwrite_detection,
            download: is_download.then(Default::default),
            ..Default::default()
        }
    }

    pub fn with_files(mut self, files: Vec<FileEntry>) -> ResultType<Self> {
        self.set_files(files)?;
        Ok(self)
    }

    pub fn new_read(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        enable_overwrite_detection: bool,
    ) -> ResultType<Self> {
        log::debug!("Created send job {id}");
        let (files, total_size) = match &data_source {
            DataSource::FilePath(p) => {
                let p = p.to_str().ok_or(anyhow!("Invalid path"))?;
                let files = get_recursive_files(p, show_hidden)?;
                if r#type == JobType::Generic {
                    validate_transfer_start(file_num, &files)?;
                }
                let total_size = files.iter().map(|x| x.size).sum();
                (files, total_size)
            }
            DataSource::MemoryCursor(c) => (Vec::new(), c.get_ref().len() as u64),
        };
        Ok(Self {
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files,
            total_size,
            enable_overwrite_detection,
            ..Default::default()
        })
    }

    pub async fn get_buf_data(self) -> ResultType<Option<Vec<u8>>> {
        match self.data_stream {
            Some(DataStream::BufStream(mut bs)) => {
                bs.flush().await?;
                Ok(Some(bs.into_inner().into_inner()))
            }
            _ => Ok(None),
        }
    }

    #[inline]
    pub fn files(&self) -> &Vec<FileEntry> {
        &self.files
    }

    pub fn restore_entry(&mut self, expected: Option<[u8; 32]>) -> ResultType<()> {
        if self.is_remote {
            // The download listing arrives later, possibly after another reconnect.
            self.expected_entry = expected;
        } else if expected.is_some() && expected != entry_name(&self.files, self.file_num) {
            bail!("{}", TRANSFER_LIST_CHANGED);
        }
        Ok(())
    }

    #[inline]
    pub fn set_files(&mut self, files: Vec<FileEntry>) -> ResultType<()> {
        if self.is_download() && !self.files.is_empty() {
            bail!("cannot replace an accepted download file list");
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_remote
            && self.r#type == JobType::Generic
            && self.is_document()
            && !self.files.is_empty()
        {
            bail!("cannot replace an accepted download file list");
        }
        validate_transfer_file_names(&files)?;
        if let DataSource::FilePath(base) = &self.data_source {
            if self.r#type == JobType::Generic {
                validate_transfer_start(self.file_num, &files)?;
                if self.expected_entry.is_some()
                    && self.expected_entry != entry_name(&files, self.file_num)
                {
                    bail!("{}", TRANSFER_LIST_CHANGED);
                }
            }
            for file in &files {
                validate_no_symlink_components(base, &file.name)?;
            }
        }
        self.expected_entry = None;
        self.total_size = files.iter().map(|x| x.size).sum();
        self.files = files;
        Ok(())
    }

    fn is_receiving(&self) -> bool {
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.document_transfer.is_writing() {
            return true;
        }
        self.receiver.is_some()
    }

    /// The next digest can arrive while the current file is still open.
    /// Ignore older or repeated requests before they can finish that file.
    pub fn set_digest(&mut self, file_num: i32, size: u64, modified: u64) -> bool {
        if file_num < self.file_num
            || (file_num == self.file_num && self.is_receiving())
            || self.digest.as_ref().is_some_and(|(pending, digest)| {
                file_num < *pending
                    || (file_num == *pending && size == digest.size && modified == digest.modified)
            })
        {
            return false;
        }
        if self.digest.is_some() {
            if let Some(download) = &mut self.download {
                download.confirmation = None;
            }
        }
        self.digest = Some((file_num, FileDigest { size, modified }));
        self.write_mode = None;
        true
    }

    #[inline]
    pub fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    #[inline]
    pub fn finished_size(&self) -> u64 {
        self.finished_size
    }

    #[inline]
    pub fn transferred(&self) -> u64 {
        self.transferred
    }

    #[inline]
    pub fn file_num(&self) -> i32 {
        self.file_num
    }


    pub fn remove_download_file(&self) {
        if let Some(target) = &self.receiver {
            target.cancel();
        }
    }

    #[inline]
    pub fn set_finished_size_on_resume(&mut self) {
        if self.is_resume && self.file_num > 0 {
            let finished_size: u64 = self
                .files
                .iter()
                .take(self.file_num as usize)
                .map(|file| file.size)
                .sum();
            self.finished_size = finished_size;
        }
    }

    pub async fn write(&mut self, block: FileTransferBlock) -> ResultType<()> {
        if let Some(error) = &self.resume_error {
            bail!("{}", error);
        }
        if block.id != self.id {
            bail!("Wrong id");
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.write_document(block).await;
        }
        let data = if block.compressed {
            std::borrow::Cow::Owned(decompress_checked(&block.data)?)
        } else {
            std::borrow::Cow::Borrowed(block.data.as_ref())
        };
        if self.r#type == JobType::Generic && matches!(self.data_source, DataSource::FilePath(_)) {
            if block.file_num < self.file_num {
                bail!("Unexpected transfer file number");
            }
            if block.file_num != self.file_num || self.receiver.is_none() {
                self.begin_receive(block.file_num, 0).await?;
            }
        } else {
            self.open_output_stream(block.file_num).await?;
        }
        let stream = self
            .data_stream
            .as_mut()
            .ok_or_else(|| anyhow!("data stream is None"))?;
        if let Err(error) = stream.write_all(&data).await {
            if self.is_download() && self.receiver.is_some() {
                self.resume_error = Some(error.to_string());
                self.preserve_download().await?;
            }
            return Err(error);
        }
        if let Some(target) = &mut self.receiver {
            target.confirmed += data.len() as u64;
        }
        self.finished_size += data.len() as u64;
        self.transferred += block.data.len() as u64;
        // Commit at EOF. A disconnect before the next digest must not leave
        // a completed file behind under its temporary name.
        if block.data.is_empty() && self.receiver.is_some() {
            self.finish_receive().await?;
            self.file_num += 1;
            self.set_file_confirmed(false);
        }
        Ok(())
    }

    async fn open_output_stream(&mut self, index: i32) -> ResultType<()> {
        match &self.data_source {
            DataSource::FilePath(p) => {
                let file_num = index as usize;
                if file_num >= self.files.len() {
                    bail!("Wrong file number");
                }
                if file_num != self.file_num as usize || self.data_stream.is_none() {
                    if let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() {
                        file.sync_all().await?;
                    }
                    self.file_num = index;
                    remove_previous_transfer_file(p).await?;
                    let file = OpenOptions::new().write(true).create_new(true).open(p).await?;
                    self.data_stream = Some(DataStream::FileStream(file));
                }
            }
            DataSource::MemoryCursor(c) => {
                if self.data_stream.is_none() {
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(c.clone())));
                }
            }
        }
        Ok(())
    }

    #[inline]
    pub fn join(p: &PathBuf, name: &str) -> PathBuf {
        if name.is_empty() {
            p.clone()
        } else {
            p.join(name)
        }
    }

    /// Open the data stream for the current file.
    /// Returns Ok(true) if job is done, Ok(false) otherwise.
    async fn open_data_stream(&mut self) -> ResultType<bool> {
        if let Some(error) = &self.resume_error {
            bail!("{}", error);
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.open_document_stream().await;
        }
        let file_num = self.file_num as usize;
        match &mut self.data_source {
            DataSource::FilePath(p) => {
                if file_num >= self.files.len() {
                    // job done
                    self.data_stream.take();
                    return Ok(true);
                };
                if self.data_stream.is_none() {
                    let name = &self.files[file_num].name;
                    let path = if self.r#type == JobType::Generic {
                        join_validated_path(p, name)?
                    } else {
                        Self::join(p, name)
                    };
                    let file = File::open(path).await?;
                    self.data_stream = Some(DataStream::FileStream(file));
                    self.offered_source = None;
                    self.file_confirmed = false;
                    self.file_is_waiting = false;
                }
            }
            DataSource::MemoryCursor(c) => {
                if self.data_stream.is_none() {
                    let mut t = std::io::Cursor::new(Vec::new());
                    std::mem::swap(&mut t, c);
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(t)));
                }
            }
        }
        Ok(false)
    }

    /// Get current file's digest (last_modified, file_size) for overwrite detection.
    async fn get_current_digest(&mut self) -> ResultType<(u64, u64)> {
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            let entry = self
                .files
                .get(self.file_num as usize)
                .ok_or(anyhow!("Wrong file number"))?;
            return Ok((entry.modified_time, entry.size));
        }
        let meta = match self.data_stream.as_ref().ok_or(anyhow!("file is None"))? {
            DataStream::FileStream(file) => file.metadata().await?,
            DataStream::BufStream(_) => bail!("No digest for buf stream"),
        };
        let modified = meta.modified()?;
        let last_modified = modified.duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
        self.offered_source = Some((meta.len(), modified));
        Ok((last_modified, meta.len()))
    }

    /// Open once and request confirmation before reading any bytes. Both
    /// the IPC and network senders consume the same digest and stream.
    pub async fn init_data_stream_for_cm(&mut self) -> ResultType<Option<(u64, u64)>> {
        if self.open_data_stream().await? {
            return Ok(None);
        }
        // For overwrite detection, return digest info instead of sending via stream
        if self.r#type == JobType::Generic
            && self.enable_overwrite_detection
            && !self.file_confirmed()
            && !self.file_is_waiting()
        {
            let digest = self.get_current_digest().await?;
            self.set_file_is_waiting(true);
            return Ok(Some(digest));
        }
        Ok(None)
    }

    pub async fn read(&mut self) -> ResultType<Option<FileTransferBlock>> {
        if let Some(error) = &self.resume_error {
            bail!("{}", error);
        }
        if self.r#type == JobType::Generic {
            if self.enable_overwrite_detection && !self.file_confirmed() {
                return Ok(None);
            }
        }

        let file_num = self.file_num as usize;
        let name = match &self.data_source {
            DataSource::FilePath(p) => {
                if file_num >= self.files.len() {
                    self.data_stream.take();
                    return Ok(None);
                };
                if self.files.len() == 1 && self.files[file_num].name.is_empty() {
                    p.file_name()
                        .map(|p| p.to_str().unwrap_or(""))
                        .unwrap_or("")
                } else {
                    &self.files[file_num].name
                }
            }
            DataSource::MemoryCursor(..) => "",
        };
        const BUF_SIZE: usize = 128 * 1024;
        let mut buf: Vec<u8> = vec![0; BUF_SIZE];
        let mut compressed = false;
        let mut offset: usize = 0;
        loop {
            match self
                .data_stream
                .as_mut()
                .ok_or(anyhow!("data stream is None"))?
                .read(&mut buf[offset..])
                .await
            {
                Err(err) => {
                    self.data_stream = None;
                    self.file_confirmed = false;
                    self.file_is_waiting = false;
                    #[cfg(any(target_os = "android", all(test, unix)))]
                    if self.is_document() {
                        self.fail_document_read(err.to_string());
                    }
                    return Err(err.into());
                }
                Ok(n) => {
                    offset += n;
                    if n == 0 || offset == BUF_SIZE {
                        break;
                    }
                }
            }
        }
        buf.truncate(offset);
        if offset == 0 {
            #[cfg(any(target_os = "android", all(test, unix)))]
            if self.is_document() {
                self.finish_document_read().await?;
            }
            if matches!(self.data_source, DataSource::MemoryCursor(_)) {
                self.data_stream.take();
                return Ok(None);
            }
            // Reading EOF advances the local cursor before the block reaches
            // the receiver. Legacy peers may only acknowledge the whole batch.
            if self.r#type == JobType::Generic && !self.is_remote {
                self.pending_eof.get_or_insert(self.file_num);
            }
            self.file_num += 1;
            self.data_stream = None;
            self.file_confirmed = false;
            self.file_is_waiting = false;
        } else {
            self.finished_size += offset as u64;
            if matches!(self.data_source, DataSource::FilePath(_)) && !is_compressed_file(name) {
                let tmp = compress(&buf);
                if tmp.len() < buf.len() {
                    buf = tmp;
                    compressed = true;
                }
            }
            self.transferred += buf.len() as u64;
        }
        Ok(Some(FileTransferBlock {
            id: self.id,
            file_num: file_num as _,
            data: buf.into(),
            compressed,
            ..Default::default()
        }))
    }



    pub fn set_overwrite_strategy(&mut self, overwrite_strategy: Option<bool>) {
        self.default_overwrite_strategy = overwrite_strategy;
    }

    pub fn default_overwrite_strategy(&self) -> Option<bool> {
        self.default_overwrite_strategy
    }

    pub fn set_file_confirmed(&mut self, file_confirmed: bool) {
        self.file_confirmed = file_confirmed;
        self.file_skipped = false;
    }

    pub fn set_file_is_waiting(&mut self, file_is_waiting: bool) {
        self.file_is_waiting = file_is_waiting;
    }

    #[inline]
    pub fn file_is_waiting(&self) -> bool {
        self.file_is_waiting
    }

    #[inline]
    pub fn file_confirmed(&self) -> bool {
        self.file_confirmed
    }

    /// Indicating whether the last file is skipped
    #[inline]
    pub fn file_skipped(&self) -> bool {
        self.file_skipped
    }

    /// Indicating whether the whole task is skipped
    #[inline]
    pub fn job_skipped(&self) -> bool {
        self.file_skipped() && self.files.len() == 1
    }

    /// Check whether the job is completed after `read` returns `None`
    /// This is a helper function which gives additional lifecycle when the job reads `None`.
    /// If returns `true`, it means we can delete the job automatically. `False` otherwise.
    ///
    /// [`Note`]
    /// Conditions:
    /// 1. Files are not waiting for confirmation by peers.
    #[inline]
    pub fn job_completed(&self) -> bool {
        // has no error, Condition 2
        !self.enable_overwrite_detection || (!self.file_confirmed && !self.file_is_waiting)
    }

    /// Get job error message, useful for getting status when job had finished
    pub fn job_error(&self) -> Option<String> {
        if let Some(error) = &self.resume_error {
            return Some(error.clone());
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if let Some(error) = &self.document_transfer.error {
            return Some(error.clone());
        }
        if self.job_skipped() {
            return Some("skipped".to_string());
        }
        None
    }

    pub fn set_file_skipped(&mut self) -> bool {
        log::debug!("skip file {} in job {}", self.file_num, self.id);
        self.data_stream.take();
        self.set_file_confirmed(false);
        self.set_file_is_waiting(false);
        self.file_num += 1;
        self.file_skipped = true;
        true
    }

    async fn set_stream_offset(&mut self, offset: u64) -> ResultType<()> {
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.seek_document(offset).await;
        }
        // Seek the exact handle used for the digest, even if the path was
        // replaced while the receiver was waiting for confirmation.
        let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() else {
            bail!("Missing transfer source for resume");
        };
        let meta = file.metadata().await?;
        if offset > meta.len() {
            bail!("Resume offset exceeds the source file size");
        }
        if let Some(offered) = self.offered_source {
            if offered != (meta.len(), meta.modified()?) {
                bail!("Transfer source changed. Restart the transfer.");
            }
        }
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        self.finished_size += offset;
        Ok(())
    }

    pub async fn confirm(&mut self, r: &FileTransferSendConfirmRequest) -> bool {
        if r.id != self.id || self.resume_error.is_some() {
            return false;
        }
        if self.is_remote
            && (r.file_num < self.file_num
                || self.digest.as_ref().is_some_and(|(i, _)| *i != r.file_num)
                || self.is_receiving()
                || self.download_confirmation_offset(r.file_num).is_some())
        {
            return false;
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() && self.is_remote {
            self.confirm_document(r);
        }
        if self.is_download() {
            self.confirm_download(r);
            // Open receiver resume streams in write() so validation errors reach the caller.
            if matches!(r.union, Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)) if offset > 0) {
                return true;
            }
        }
        if self.file_num != r.file_num || self.file_confirmed {
            return false;
        }
        // A reply to the next digest confirms receipt of the previous EOF.
        if self.file_is_waiting && r.union.is_some() {
            self.pending_eof = None;
        }
        match r.union {
            Some(file_transfer_send_confirm_request::Union::Skip(true)) => {
                return self.set_file_skipped();
            }
            Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)) if offset != 0 => {
                if let Err(err) = self.set_stream_offset(u64::from(offset)).await {
                    self.file_is_waiting = false;
                    #[cfg(any(target_os = "android", all(test, unix)))]
                    if self.is_document() {
                        self.fail_document_read(err.to_string());
                        return false;
                    }
                    self.resume_error = Some(err.to_string());
                    return false;
                }
            }
            None => return false,
            _ => {}
        }
        self.set_file_confirmed(true);
        true
    }

    #[inline]
    pub fn gen_meta(&self) -> TransferJobMeta {
        // Keep the final file until Done, even after a local skip. Restored
        // downloads awaiting their file list already have the correct cursor.
        let awaiting_done = self.r#type == JobType::Generic
            && !self.files.is_empty()
            && self.file_num > 0
            && self.file_num as usize >= self.files.len();
        let pending = self
            .pending_eof
            .or_else(|| awaiting_done.then(|| self.file_num - 1));
        let file_num = pending.unwrap_or(self.file_num);
        TransferJobMeta {
            id: self.id,
            remote: self.remote.clone(),
            to: self.data_source.to_meta(),
            file_num,
            entry_name: self
                .expected_entry
                .or_else(|| entry_name(&self.files, file_num)),
            show_hidden: self.show_hidden,
            is_remote: self.is_remote,
            paused: self.is_last_job || pending.is_some(),
        }
    }
}

#[inline]
pub fn new_error<T: std::string::ToString>(id: i32, err: T, file_num: i32) -> Message {
    let mut resp = FileResponse::new();
    resp.set_error(FileTransferError {
        id,
        error: err.to_string(),
        file_num,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

pub fn new_directory_error(path: &str, empty_dirs: bool, err: impl ToString) -> Message {
    let mut msg = new_error(if empty_dirs { -1 } else { 0 }, err, -1);
    msg.mut_file_response().mut_error().directory_path = Some(path.to_owned());
    msg
}

#[inline]
pub fn new_dir(id: i32, path: String, files: Vec<FileEntry>) -> Message {
    let mut resp = FileResponse::new();
    resp.set_dir(FileDirectory {
        id,
        path,
        entries: files,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_block(block: FileTransferBlock) -> Message {
    let mut resp = FileResponse::new();
    resp.set_block(block);
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_send_confirm(r: FileTransferSendConfirmRequest) -> Message {
    let mut msg_out = Message::new();
    let mut action = FileAction::new();
    action.set_send_confirm(r);
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_receive(
    id: i32,
    path: String,
    file_num: i32,
    files: Vec<FileEntry>,
    total_size: u64,
) -> Message {
    let mut action = FileAction::new();
    action.set_receive(FileTransferReceiveRequest {
        id,
        path,
        files,
        file_num,
        total_size,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_send(
    id: i32,
    r#type: JobType,
    path: String,
    file_num: i32,
    include_hidden: bool,
) -> Message {
    log::debug!("Requested transfer {id}");
    let mut action = FileAction::new();
    let t: file_transfer_send_request::FileType = r#type.into();
    action.set_send(FileTransferSendRequest {
        id,
        path,
        include_hidden,
        file_num,
        file_type: t.into(),
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_done(id: i32, file_num: i32) -> Message {
    let mut resp = FileResponse::new();
    resp.set_done(FileTransferDone {
        id,
        file_num,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn remove_job(id: i32, jobs: &mut Vec<TransferJob>) -> Option<TransferJob> {
    jobs.iter()
        .position(|x| x.id() == id)
        .map(|index| jobs.remove(index))
}

#[inline]
pub fn get_job(id: i32, jobs: &mut [TransferJob]) -> Option<&mut TransferJob> {
    jobs.iter_mut().find(|x| x.id() == id)
}

#[inline]
pub fn get_job_immutable(id: i32, jobs: &[TransferJob]) -> Option<&TransferJob> {
    jobs.iter().find(|x| x.id() == id)
}

/// A read job leaves the queue exactly once, on completion or on any file
/// error. The caller translates the event to its network or IPC transport.
pub enum ReadEvent {
    Digest(FileTransferDigest),
    Block(FileTransferBlock),
    Finished {
        job: Box<TransferJob>,
        file_num: i32,
        error: Option<String>,
    },
}

impl ReadEvent {
    pub fn into_message(self) -> Message {
        match self {
            Self::Digest(digest) => {
                let mut response = FileResponse::new();
                response.set_digest(digest);
                let mut msg = Message::new();
                msg.set_file_response(response);
                msg
            }
            Self::Block(block) => new_block(block),
            Self::Finished { job, file_num, error } => match error {
                Some(err) => new_error(job.id, err, file_num),
                None => new_done(job.id, file_num),
            },
        }
    }
}

/// Only poll the timer while a block can be read. Do not replay missed
/// ticks after a long overwrite prompt or a paused transfer.
pub fn read_interval(period: Duration) -> tokio::time::Interval {
    let mut timer = tokio::time::interval(period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    timer
}

pub fn read_ready(jobs: &[TransferJob]) -> bool {
    jobs.iter()
        .find(|job| !job.is_last_job)
        .is_some_and(|job| !job.file_is_waiting() || job.file_confirmed())
}

pub async fn next_read_event(jobs: &mut Vec<TransferJob>) -> Option<ReadEvent> {
    let index = jobs.iter().position(|job| !job.is_last_job)?;
    let job = &mut jobs[index];
    let file_num = job.file_num;
    let error = match job.init_data_stream_for_cm().await {
        Ok(Some((last_modified, file_size))) => {
            return Some(ReadEvent::Digest(FileTransferDigest {
                id: job.id,
                file_num,
                last_modified,
                file_size,
                is_resume: job.is_resume,
                ..Default::default()
            }));
        }
        Ok(None) => match job.read().await {
            Ok(Some(block)) => return Some(ReadEvent::Block(block)),
            Ok(None) if !job.job_completed() => return None,
            Ok(None) => job.job_error(),
            Err(err) => Some(err.to_string()),
        },
        Err(err) => Some(err.to_string()),
    };
    Some(ReadEvent::Finished {
        job: Box::new(jobs.remove(index)),
        file_num,
        error,
    })
}

pub async fn handle_read_jobs(
    jobs: &mut Vec<TransferJob>,
    stream: &mut Stream,
    activity: &mut FileActivity,
) -> ResultType<String> {
    let Some(event) = next_read_event(jobs).await else {
        return Ok(String::new());
    };
    let log = match &event {
        ReadEvent::Finished { job, error, .. } => {
            serialize_transfer_job(job, error.is_none(), false, error.as_deref().unwrap_or(""))
        }
        _ => String::new(),
    };
    activity.send(stream, event).await?;
    Ok(log)
}

// Recursive deletion must not turn selecting a folder link into deleting its target.
fn check_removal_directory(path: &Path) -> ResultType<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        bail!("Expected a directory");
    }
    #[cfg(windows)]
    if meta.file_attributes() & 0x400 != 0 {
        bail!("Cannot recursively remove a reparse point");
    }
    Ok(())
}

pub fn files_for_removal(path: &str, include_hidden: bool) -> ResultType<Vec<FileEntry>> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(path)) {
        return android::recursive_files(path, include_hidden);
    }
    let path = Path::new(path);
    check_removal_directory(path)?;
    read_dir_recursive(path, include_hidden)
}

pub fn remove_all_empty_dir(path: &Path) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(path) {
        return android::remove_empty_tree(&get_string(path));
    }
    // Post-order removal leaves newly created files and links untouched.
    let mut pending = vec![(path.to_path_buf(), false)];
    while let Some((dir, visited)) = pending.pop() {
        check_removal_directory(&dir)?;
        if visited {
            std::fs::remove_dir(&dir)?;
        } else {
            let children = std::fs::read_dir(&dir)?;
            pending.push((dir, true));
            for child in children {
                let child = child?;
                if child.file_type()?.is_dir() {
                    pending.push((child.path(), false));
                }
            }
        }
    }
    Ok(())
}

#[inline]
pub fn remove_file(file: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(file)) {
        return android::remove_file(file);
    }
    validate_fs_path_argument(file, "file path")?;
    std::fs::remove_file(get_path(file))?;
    Ok(())
}

#[inline]
pub fn create_dir(dir: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(dir)) {
        return android::operation("mkdir", dir);
    }
    validate_fs_path_argument(dir, "directory path")?;
    std::fs::create_dir_all(get_path(dir))?;
    Ok(())
}

#[inline]
pub fn rename_file(path: &str, new_name: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(path)) {
        return android::rename(path, new_name);
    }
    validate_fs_path_argument(path, "path")?;
    if new_name.is_empty() {
        bail!("new file name cannot be empty");
    }
    validate_file_name_no_traversal(new_name)?;
    let path = std::path::Path::new(&path);
    if path.exists() {
        let dir = path
            .parent()
            .ok_or(anyhow!("Parent directoy of {path:?} not exists"))?;
        let new_path = dir.join(&new_name);
        std::fs::rename(&path, &new_path)?;
        Ok(())
    } else {
        bail!("{path:?} not exists");
    }
}

#[inline]
pub fn transform_windows_path(entries: &mut Vec<FileEntry>) {
    for entry in entries {
        entry.name = entry.name.replace('\\', "/");
    }
}

pub enum DigestCheckResult {
    IsSame,
    NeedConfirm(FileTransferDigest),
    NoSuchFile,
}

#[inline]
pub fn is_write_need_confirmation(
    is_resume: bool,
    file_path: &str,
    digest: &FileTransferDigest,
) -> ResultType<DigestCheckResult> {
    Ok(check_destination(is_resume, Path::new(file_path), digest)?.1)
}

fn check_destination(
    resume: bool,
    path: &Path,
    digest: &FileTransferDigest,
) -> ResultType<(receive::WriteMode, DigestCheckResult)> {
    use receive::WriteMode;
    let mut reply = FileTransferDigest {
        id: digest.id,
        file_num: digest.file_num,
        ..Default::default()
    };
    #[cfg(any(target_os = "android", test))]
    if android::is_path(path) {
        let file_path = get_string(path);
        android::validate(&file_path)?;
        if resume {
            bail!("Document transfers must be restarted after interruption");
        }
        let Some(entry) = android::stat(&file_path)? else {
            return Ok((WriteMode::Create, DigestCheckResult::NoSuchFile));
        };
        reply.last_modified = entry.modified_time;
        reply.file_size = entry.size;
        reply.is_identical = entry.modified_time != 0
            && entry.modified_time == digest.last_modified
            && entry.size == digest.file_size;
        return Ok((WriteMode::Document, DigestCheckResult::NeedConfirm(reply)));
    }

    // A completed file takes precedence even if a resumable partial exists.
    match receive::FileStamp::read(path) {
        Ok(file) => {
            reply.last_modified = file.modified.duration_since(UNIX_EPOCH)?.as_secs();
            reply.file_size = file.size;
            reply.is_identical =
                reply.last_modified == digest.last_modified && reply.file_size == digest.file_size;
            return Ok((
                WriteMode::Replace(file),
                DigestCheckResult::NeedConfirm(reply),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some((part, offset)) =
        receive::partial(path, resume, digest.file_size, digest.last_modified)?
    {
        if offset > 0 {
            reply.last_modified = digest.last_modified;
            reply.file_size = digest.file_size;
            reply.is_identical = true;
            reply.transferred_size = offset;
        }
        Ok((
            WriteMode::Restart(part),
            DigestCheckResult::NeedConfirm(reply),
        ))
    } else {
        Ok((WriteMode::Create, DigestCheckResult::NoSuchFile))
    }
}

#[derive(Default)]
pub struct FileActivity {
    sent: Option<Instant>,
    notified: Option<Instant>,
}

impl FileActivity {
    pub async fn send(&mut self, stream: &mut Stream, event: ReadEvent) -> ResultType<()> {
        let data = matches!(&event, ReadEvent::Block(block) if !block.data.is_empty());
        stream.send(&event.into_message()).await?;
        if data {
            self.sent = Some(Instant::now());
        }
        Ok(())
    }

    /// Older receivers only answer a ping after the preceding file data drains.
    /// Allow one extra interval, always bounded by the last real peer response.
    pub fn deadline(&self, received: Instant, timeout: Duration) -> Instant {
        // A reply may correspond to a ping ahead of the final block. Allow
        // the tail to drain too, without renewing the grace on every packet.
        let idle = received + timeout;
        self.sent
            .map_or(idle, |sent| idle.max(sent.min(received) + timeout * 2))
    }

    /// An empty FileResponse keeps older senders alive without acknowledging a
    /// write, completing a job or eliciting a reply.
    pub fn on_block(&mut self, now: Instant) -> Option<Message> {
        let last = self.notified.get_or_insert(now);
        if now.saturating_duration_since(*last) < Duration::from_secs(5) {
            return None;
        }
        *last = now;
        let mut msg = Message::new();
        msg.set_file_response(FileResponse::new());
        Some(msg)
    }
}

/// Emit a queue snapshot on changes and at most four times per second
/// between them. Completions, errors and cancellations have their own events.
#[derive(Default)]
pub struct TransferProgress {
    last: Option<(i32, usize, std::time::Instant)>,
}

impl TransferProgress {
    pub fn snapshot(&mut self, jobs: &[TransferJob]) -> Option<String> {
        let Some(first) = jobs.first() else {
            self.last = None;
            return None;
        };
        if self.last.is_some_and(|(id, count, at)| {
            id == first.id && count == jobs.len() && at.elapsed() < Duration::from_millis(250)
        }) {
            return None;
        }
        self.last = Some((first.id, jobs.len(), std::time::Instant::now()));
        serde_json::to_string(jobs).ok()
    }
}

pub fn serialize_transfer_job(job: &TransferJob, done: bool, cancel: bool, error: &str) -> String {
    let mut value = serde_json::to_value(job).unwrap_or_default();
    value["done"] = json!(done);
    value["cancel"] = json!(cancel);
    value["error"] = json!(error);
    serde_json::to_string(&value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_file_blocks_can_only_extend_one_receive_interval() {
        let mut activity = FileActivity::default();
        let start = Instant::now();
        let timeout = Duration::from_secs(30);
        assert_eq!(activity.deadline(start, timeout), start + timeout);
        for second in [1, 29, 59, 61] {
            activity.sent = Some(start + Duration::from_secs(second));
            assert_eq!(activity.deadline(start, timeout), start + timeout * 2);
        }
        let reply = start + Duration::from_secs(62);
        assert_eq!(
            activity.deadline(reply, timeout),
            start + Duration::from_secs(121)
        );
        let drained = reply + timeout;
        assert_eq!(activity.deadline(drained, timeout), drained + timeout);
    }

    #[test]
    fn sustained_file_activity_is_rate_limited_and_never_confirms_a_job() {
        use hbb_common::protobuf::Message as _;
        let mut activity = FileActivity::default();
        let start = tokio::time::Instant::now();
        let mut notices = 0;
        for n in 0..=180 {
            let now = start + Duration::from_millis(500 * n);
            if let Some(notice) = activity.on_block(now) {
                let wire = notice.write_to_bytes().unwrap();
                let decoded = Message::parse_from_bytes(&wire).unwrap();
                assert!(decoded.has_file_response());
                assert!(decoded.file_response().union.is_none());
                notices += 1;
                assert_eq!(n, notices * 10);
            }
        }
        assert_eq!(notices, 18);
        // A new session must not inherit a previous sender's activity.
        let mut other = FileActivity::default();
        assert!(other.on_block(start + Duration::from_secs(90)).is_none());
    }

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            Self {
                path: unique_temp_dir(prefix),
            }
        }

        fn join(&self, path: &str) -> PathBuf {
            self.path.join(path)
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), timestamp))
    }

    #[cfg(unix)]
    #[test]
    fn incomplete_folder_is_browsable_but_never_reported_as_fully_enumerated() {
        use std::os::unix::ffi::OsStrExt;
        let root = TestTempDir::new("unrepresentable-name");
        let child = root.join("sub");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("readable"), b"known").unwrap();
        let other = child.join(std::ffi::OsStr::from_bytes(b"item-\xff"));
        std::fs::write(&other, b"local").unwrap();
        let visible = read_dir(&child, true).unwrap().entries;
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "readable");
        let name = root.path.to_str().unwrap();
        assert!(get_recursive_files(name, true).is_err());
        assert!(get_empty_dirs_recursive(name, true).is_err());
        assert!(files_for_removal(name, true).is_err());
        assert_eq!(std::fs::read(other).unwrap(), b"local");
    }

    #[test]
    fn transfer_listing_keeps_relative_names_and_matches_single_file_metadata() {
        let root = TestTempDir::new("transfer-folders");
        let relative = Path::new("docs").join("中文").join("report.txt");
        let file = root.join(relative.to_str().unwrap());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"data").unwrap();
        let entries = get_recursive_files(root.path.to_str().unwrap(), true).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, relative.to_str().unwrap());
        let single = get_recursive_files(file.to_str().unwrap(), true).unwrap();
        assert_eq!(single.len(), 1);
        assert!(single[0].name.is_empty());
        assert_eq!(entries[0].size, 4);
        assert_eq!(single[0].size, 4);
        assert_eq!(entries[0].modified_time, single[0].modified_time);
    }

    #[test]
    fn directory_removal_reports_a_new_file_and_keeps_it() {
        let root = TestTempDir::new("remove-dirs");
        std::fs::create_dir_all(root.join("one/two")).unwrap();
        assert!(files_for_removal(root.path.to_str().unwrap(), true)
            .unwrap()
            .is_empty());
        let path = root.join("one/two/new");
        std::fs::write(&path, b"keep").unwrap();
        assert!(remove_all_empty_dir(&root.path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        std::fs::remove_file(path).unwrap();
        remove_all_empty_dir(&root.path).unwrap();
        assert!(!root.path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn folder_links_are_not_enumerated_or_removed_as_empty_directories() {
        let root = TestTempDir::new("remove-links");
        let parent = root.join("parent");
        let outside = root.join("target");
        let link = parent.join("link");
        std::fs::create_dir_all(outside.join("empty")).unwrap();
        std::fs::create_dir(&parent).unwrap();
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(files_for_removal(link.to_str().unwrap(), true).is_err());
        assert!(remove_all_empty_dir(&link).is_err());
        assert!(remove_all_empty_dir(&parent).is_err());
        assert!(link.is_symlink() && outside.join("empty").is_dir());
    }

    fn new_file_entry(name: &str) -> FileEntry {
        let mut entry = FileEntry::new();
        entry.name = name.to_string();
        entry
    }

    fn new_validation_job(id: i32) -> TransferJob {
        TransferJob::new_write(
            id,
            JobType::Generic,
            "/fake/remote".to_string(),
            DataSource::FilePath(std::env::temp_dir().join(format!("rustdesk_validation_{id}"))),
            0,
            false,
            true,
            false,
        )
    }

    fn new_write_job(id: i32, download_dir: PathBuf, name: &str) -> ResultType<TransferJob> {
        let job = TransferJob::new_write(
            id,
            JobType::Generic,
            "/fake/remote".to_string(),
            DataSource::FilePath(download_dir),
            0,
            false,
            true,
            false,
        )
        .with_files(vec![new_file_entry(name)])?;
        Ok(job)
    }

    fn assert_err_contains(err: anyhow::Error, expected: &str) {
        assert!(
            err.to_string().contains(expected),
            "expected error containing '{}', got: {}",
            expected,
            err
        );
    }

    #[test]
    fn path_traversal_e2e_write_rejects_relative_escape() {
        let tmp_root = TestTempDir::new("rustdesk_e2e_relative");
        let downloads = tmp_root.join("downloads");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");

        let err = new_write_job(1, downloads, "../traversal_proof.txt")
            .expect_err("relative path traversal must be rejected");
        assert_err_contains(err, "path traversal");
        assert!(!tmp_root.join("traversal_proof.txt").exists());
    }

    #[test]
    fn path_traversal_e2e_write_rejects_absolute_path() {
        let tmp_root = TestTempDir::new("rustdesk_e2e_absolute");
        let downloads = tmp_root.join("downloads");
        let absolute_target = tmp_root.join("fake_ssh").join("authorized_keys");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");

        let err = new_write_job(2, downloads, &absolute_target.to_string_lossy())
            .expect_err("absolute path must be rejected");
        assert_err_contains(err, "absolute path");
        assert!(!absolute_target.exists());
    }

    #[test]
    #[cfg_attr(windows, ignore = "requires symlink privilege to create test symlink")]
    fn path_traversal_e2e_write_rejects_symlink_escape() {
        let tmp_root = TestTempDir::new("rustdesk_e2e_symlink");
        let downloads = tmp_root.join("downloads");
        let outside = tmp_root.join("outside");
        let escaped_target = outside.join("escape.txt");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");
        std::fs::create_dir_all(&outside).expect("create outside dir");

        let symlink_path = downloads.join("link");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&outside, &symlink_path).expect("create symlink for test");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_dir;
            symlink_dir(&outside, &symlink_path).expect("create directory symlink for test");
        }

        let err = new_write_job(3, downloads, "link/escape.txt")
            .expect_err("symlink traversal must be rejected");
        assert_err_contains(err, "symlink");
        assert!(!escaped_target.exists());
    }

    #[test]
    fn set_files_allows_single_empty_name_for_single_file_transfer() {
        let mut job = new_validation_job(101);
        assert!(job.set_files(vec![new_file_entry("")]).is_ok());
    }

    #[test]
    fn set_files_rejects_empty_name_in_multi_file_transfer() {
        let mut job = new_validation_job(102);
        let err = job
            .set_files(vec![new_file_entry(""), new_file_entry("ok.txt")])
            .expect_err("empty name in multi-file transfer must be rejected");
        assert_err_contains(err, "empty file name");
    }

    #[test]
    fn set_files_rejects_mixed_entries_when_one_is_traversal() {
        let mut job = new_validation_job(104);
        let err = job
            .set_files(vec![
                new_file_entry("safe/file.txt"),
                new_file_entry("../../escape.txt"),
            ])
            .expect_err("any traversal entry must reject the full file list");
        assert_err_contains(err, "path traversal");
    }

    #[cfg(windows)]
    #[test]
    fn set_files_rejects_unc_absolute_path() {
        let mut job = new_validation_job(105);
        let err = job
            .set_files(vec![new_file_entry("\\\\server\\share\\payload.txt")])
            .expect_err("UNC absolute path must be rejected");
        assert_err_contains(err, "absolute path");
    }

    #[test]
    fn rename_file_rejects_invalid_new_name() {
        let tmp_root = TestTempDir::new("rustdesk_rename_invalid");
        let src = tmp_root.join("source.txt");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        std::fs::write(&src, b"content").expect("create source file");

        let src_str = src.to_string_lossy().to_string();

        let err_empty =
            rename_file(&src_str, "").expect_err("empty new file name must be rejected");
        assert_err_contains(err_empty, "cannot be empty");

        let err_traversal = rename_file(&src_str, "../escape.txt")
            .expect_err("traversal new file name must be rejected");
        assert_err_contains(err_traversal, "path traversal");

        let err_null = rename_file(&src_str, "bad\0name.txt")
            .expect_err("null byte in new file name must be rejected");
        assert_err_contains(err_null, "null bytes");

        #[cfg(windows)]
        {
            let err_abs = rename_file(&src_str, "C:\\Windows\\Temp\\payload.txt")
                .expect_err("absolute new file name must be rejected");
            assert_err_contains(err_abs, "absolute path");
        }
        #[cfg(not(windows))]
        {
            let err_abs = rename_file(&src_str, "/tmp/payload.txt")
                .expect_err("absolute new file name must be rejected");
            assert_err_contains(err_abs, "absolute path");
        }
    }

    #[test]
    fn rename_file_accepts_valid_new_name() {
        let tmp_root = TestTempDir::new("rustdesk_rename_ok");
        let src = tmp_root.join("rename_src.txt");
        let dst = tmp_root.join("renamed.txt");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        std::fs::write(&src, b"content").expect("create source file");

        let src_str = src.to_string_lossy().to_string();
        rename_file(&src_str, "renamed.txt").expect("rename should succeed");

        assert!(!src.exists());
        assert!(dst.exists());
    }

    #[test]
    fn write_confirmation_compares_modified_time_in_seconds() {
        let tmp_root = TestTempDir::new("rustdesk_digest_secs");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        let file = tmp_root.join("same.txt");
        std::fs::write(&file, b"content").expect("create file");
        let mtime = filetime::FileTime::from_unix_time(1_700_000_000, 500_000_000);
        filetime::set_file_mtime(&file, mtime).expect("set mtime");
        let digest = FileTransferDigest {
            last_modified: 1_700_000_000,
            file_size: 7,
            ..Default::default()
        };
        assert!(matches!(
            is_write_need_confirmation(false, &file.to_string_lossy(), &digest).unwrap(),
            DigestCheckResult::NeedConfirm(d) if d.is_identical
        ));
    }

    #[test]
    fn compressed_file_extensions_ignore_case() {
        // Cameras and phones name their photos IMG_0001.JPG.
        assert!(is_compressed_file("IMG_0001.JPG"));
        assert!(is_compressed_file("Backup.ZIP"));
    }
}
