use super::*;

struct DownloadDir(PathBuf);

impl DownloadDir {
    fn new() -> Self {
        static NEXT_DIRECTORY: AtomicI32 = AtomicI32::new(1);
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rustdesk_download_{}_{nonce}_{sequence}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn job(&self) -> TransferJob {
        self.job_with_files(vec![FileEntry::default()])
    }

    fn upload(&self) -> TransferJob {
        TransferJob::new_write(
            1,
            JobType::Generic,
            String::new(),
            DataSource::FilePath(self.0.join("file.txt")),
            0,
            false,
            false,
            true,
        )
        .with_files(vec![FileEntry::default()])
        .unwrap()
    }

    fn job_with_files(&self, files: Vec<FileEntry>) -> TransferJob {
        TransferJob::new_write(
            1,
            JobType::Generic,
            "/remote/file.txt".into(),
            DataSource::FilePath(self.0.join("file.txt")),
            0,
            false,
            true,
            true,
        )
        .with_files(files)
        .unwrap()
    }
}

impl Drop for DownloadDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn block() -> FileTransferBlock {
    FileTransferBlock {
        id: 1,
        file_num: 0,
        data: b"received".to_vec().into(),
        ..Default::default()
    }
}

fn approval(file_num: i32, offset: u32) -> FileTransferSendConfirmRequest {
    FileTransferSendConfirmRequest {
        id: 1,
        file_num,
        union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)),
        ..Default::default()
    }
}

#[tokio::test]
async fn upload_only_commits_its_own_complete_file() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    let staging = dir.0.join("file.txt.download");
    std::fs::write(&target, b"original").unwrap();
    std::fs::write(&staging, b"interrupted").unwrap();
    let mut job = dir.upload();
    job.finish_receive().await.unwrap();
    job.remove_download_file();
    assert!(job
        .write(FileTransferBlock {
            compressed: true,
            ..block()
        })
        .await
        .is_err());
    assert_eq!(std::fs::read(&staging).unwrap(), b"interrupted");
    job.set_digest(0, 9, 1);
    job.write(block()).await.unwrap();
    assert!(dir.upload().write(block()).await.is_err());
    let mut other = dir.upload();
    other.data_source = DataSource::FilePath(dir.0.join("file.txt.geodomdesk-part"));
    assert!(other.write(block()).await.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert!(job.finish_receive().await.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    let mut resume = dir.upload();
    resume.set_digest(0, 9, 1);
    assert!(resume.resume_upload(0, 8).await.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    // Explicit overwrite starts from byte zero, even when a partial file matches.
    resume.resume_upload(0, 0).await.unwrap();
    resume
        .write(FileTransferBlock {
            data: b"received!".to_vec().into(),
            ..block()
        })
        .await
        .unwrap();
    resume.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"received!");
    assert_eq!(std::fs::read(staging).unwrap(), b"interrupted");
    assert!(!dir.0.join("file.txt.digest").exists());
}

async fn new_upload(dir: &DownloadDir) -> TransferJob {
    let mut job = dir.upload();
    let digest = FileTransferDigest {
        id: job.id(),
        file_size: 8,
        last_modified: 1,
        ..Default::default()
    };
    assert!(job.set_digest(0, digest.file_size, digest.last_modified));
    assert!(matches!(
        job.receive_digest(false, &digest).await.unwrap(),
        DigestCheckResult::NoSuchFile
    ));
    job
}

#[tokio::test]
async fn a_new_upload_cannot_replace_a_file_created_after_the_digest_check() {
    for before_first_block in [true, false] {
        let dir = DownloadDir::new();
        let path = dir.0.join("file.txt");
        let mut job = new_upload(&dir).await;
        if !before_first_block {
            job.write(block()).await.unwrap();
        }
        std::fs::write(&path, b"created locally").unwrap();
        if before_first_block {
            assert!(job.write(block()).await.is_err());
        } else {
            assert!(job.finish_receive().await.is_err());
            assert_eq!(
                std::fs::read(dir.0.join("file.txt.download")).unwrap(),
                b"received"
            );
            assert!(dir.0.join("file.txt.digest").exists());
        }
        assert_eq!(std::fs::read(path).unwrap(), b"created locally");
    }
}

#[tokio::test]
async fn cleanup_failure_does_not_turn_a_committed_upload_into_an_error() {
    let dir = DownloadDir::new();
    let mut job = new_upload(&dir).await;
    job.write(block()).await.unwrap();
    let metadata = dir.0.join("file.txt.digest");
    std::fs::remove_file(&metadata).unwrap();
    std::fs::create_dir(&metadata).unwrap();
    job.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    assert!(metadata.is_dir());
    assert!(!dir.0.join("file.txt.download").exists());
}

#[tokio::test]
async fn upload_resume_never_replaces_a_new_destination() {
    let dir = DownloadDir::new();
    let path = dir.0.join("file.txt");
    let mut job = dir.upload();
    job.set_digest(0, 9, 1);
    job.write(block()).await.unwrap();
    drop(job);
    let digest = FileTransferDigest {
        id: 1,
        file_size: 9,
        last_modified: 1,
        ..Default::default()
    };
    std::fs::write(&path, b"new").unwrap();
    let result = is_write_need_confirmation(true, &get_string(&path), &digest).unwrap();
    assert!(matches!(result, DigestCheckResult::NeedConfirm(d)
        if d.transferred_size == 0 && d.file_size == 3));

    std::fs::remove_file(&path).unwrap();
    let mut resume = dir.upload();
    resume.set_digest(0, 9, 1);
    assert!(resume.resume_upload(0, 7).await.is_err());
    resume.resume_upload(0, 8).await.unwrap();
    std::fs::write(&path, b"new").unwrap();
    resume
        .write(FileTransferBlock {
            data: b"!".to_vec().into(),
            ..block()
        })
        .await
        .unwrap();
    assert!(resume.finish_receive().await.is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"new");
    assert_eq!(
        std::fs::read(dir.0.join("file.txt.download")).unwrap(),
        b"received!"
    );
}

#[tokio::test]
async fn duplicate_and_delayed_resume_replies_do_not_switch_files() {
    let dir = DownloadDir::new();
    let mut job = dir.upload();
    job.set_files(
        ["first", "second"]
            .map(|name| FileEntry {
                name: name.into(),
                ..Default::default()
            })
            .to_vec(),
    )
    .unwrap();
    let folder = dir.0.join("file.txt");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("first.download"), b"rec").unwrap();
    std::fs::write(
        folder.join("first.digest"),
        br#"{"size":8,"modified":1}"#,
    )
    .unwrap();
    assert!(job.set_digest(0, 8, 1));
    assert!(!job.set_digest(0, 8, 1));
    job.resume_upload(1, 3).await.unwrap();
    job.resume_upload(0, 3).await.unwrap();
    assert!(!job.set_digest(0, 8, 1));
    job.resume_upload(0, 3).await.unwrap();
    assert_eq!((job.finished_size(), job.transferred()), (3, 0));
    job.write(FileTransferBlock {
        data: b"eived".to_vec().into(),
        ..block()
    })
    .await
    .unwrap();
    assert!(job.set_digest(1, 8, 2));
    assert!(!job.set_digest(0, 8, 1));
    job.resume_upload(0, 3).await.unwrap();
    job.write(FileTransferBlock {
        file_num: 1,
        ..block()
    })
    .await
    .unwrap();
    job.resume_upload(0, 3).await.unwrap();
    assert!(!folder.join("second").exists());
    job.finish_receive().await.unwrap();
    assert_eq!((job.finished_size(), job.transferred()), (16, 13));
    for name in ["first", "second"] {
        assert_eq!(std::fs::read(folder.join(name)).unwrap(), b"received");
    }
}

fn sender(path: PathBuf, id: i32, detect_overwrite: bool) -> TransferJob {
    TransferJob::new_read(
        id, JobType::Generic, String::new(), DataSource::FilePath(path),
        0, false, false, detect_overwrite,
    ).unwrap()
}

#[test]
fn a_directory_checkpoint_keeps_its_entry_across_two_reconnects() {
    let dir = DownloadDir::new();
    for name in ["one", "two", "three"] {
        std::fs::write(dir.0.join(name), b"same size").unwrap();
    }
    let mut source = sender(dir.0.clone(), 1, true);
    source.file_num = 1;
    let saved = serde_json::to_string(&source.gen_meta()).unwrap();
    let meta: TransferJobMeta = serde_json::from_str(&saved).unwrap();
    assert!(meta.entry_name.is_some());
    let mut changed = source.files().clone();
    changed.swap(1, 2);
    source.files = changed.clone();
    assert!(source.restore_entry(meta.entry_name).is_err());
    let legacy: TransferJobMeta = serde_json::from_str(r#"{"file_num":1}"#).unwrap();
    source.restore_entry(legacy.entry_name).unwrap();

    let reopen = |checkpoint: TransferJobMeta| {
        let mut job = TransferJob::new_write(
            1,
            JobType::Generic,
            String::new(),
            DataSource::FilePath(dir.0.join("local")),
            checkpoint.file_num,
            false,
            true,
            true,
        );
        job.restore_entry(checkpoint.entry_name).unwrap();
        job
    };
    let mut waiting = reopen(meta);
    let again = waiting.gen_meta();
    assert!(again.entry_name.is_some());
    assert!(waiting.set_files(changed.clone()).is_err());
    let mut retried = reopen(again);
    changed.swap(1, 2);
    changed[1].size += 1;
    retried.set_files(changed).unwrap();
    assert_eq!(retried.gen_meta().file_num, 1);
}

#[test]
fn a_saved_file_index_must_still_select_a_file_when_reopened() {
    let dir = DownloadDir::new();
    let source = dir.0.join("source");
    std::fs::create_dir(&source).unwrap();
    let open = |index| {
        TransferJob::new_read(
            1,
            JobType::Generic,
            String::new(),
            DataSource::FilePath(source.clone()),
            index,
            false,
            false,
            true,
        )
    };
    assert!(open(0).is_ok());
    std::fs::write(source.join("first"), b"sent").unwrap();
    std::fs::write(source.join("second"), b"waiting").unwrap();
    let batch = open(1).unwrap();
    let saved = batch.gen_meta();
    std::fs::remove_file(source.join(&batch.files()[0].name)).unwrap();
    let remaining = open(0).unwrap().files().clone();
    for index in [saved.file_num, 2, -1] {
        assert!(open(index).is_err());
        for download in [false, true] {
            let mut target = TransferJob::new_write(
                1,
                JobType::Generic,
                String::new(),
                DataSource::FilePath(dir.0.join("target")),
                index,
                false,
                download,
                true,
            );
            assert!(target.set_files(remaining.clone()).is_err());
        }
    }
}

#[tokio::test]
async fn an_upload_checkpoint_waits_for_the_receiver_to_advance() {
    let dir = DownloadDir::new();
    for name in ["first", "second"] {
        std::fs::write(dir.0.join(name), b"file").unwrap();
    }
    for confirm_each in [true, false] {
        let mut job = sender(dir.0.clone(), 1, confirm_each);
        job.init_data_stream_for_cm().await.unwrap();
        if confirm_each {
            assert!(job.confirm(&approval(0, 0)).await);
        }
        assert!(!job.read().await.unwrap().unwrap().data.is_empty());
        assert!(job.read().await.unwrap().unwrap().data.is_empty());
        assert_eq!(job.file_num(), 1);
        let saved = job.gen_meta();
        assert_eq!((saved.file_num, saved.paused), (0, true));

        job.init_data_stream_for_cm().await.unwrap();
        assert!(!job.confirm(&approval(0, 0)).await);
        assert_eq!(job.gen_meta().file_num, 0);
        if confirm_each {
            assert!(job.confirm(&approval(1, 0)).await);
            let saved = job.gen_meta();
            assert_eq!((saved.file_num, saved.paused), (1, false));
        }
        job.read().await.unwrap().unwrap();
        assert!(job.read().await.unwrap().unwrap().data.is_empty());
        let saved = job.gen_meta();
        assert_eq!(
            (saved.file_num, saved.paused),
            (i32::from(confirm_each), true)
        );
    }
}

#[tokio::test]
async fn missing_source_fails_once_and_does_not_skip_the_next_job() {
    use hbb_common::tcp::FramedStream;
    use protobuf::Message as _;
    use tokio::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let socket = TcpStream::connect(addr).await.unwrap();
    let (peer, _) = listener.accept().await.unwrap();
    let mut stream = Stream::Tcp(FramedStream::from(socket, addr));
    let mut peer = Stream::Tcp(FramedStream::from(peer, addr));
    let dir = DownloadDir::new();
    let batch = dir.0.join("batch");
    std::fs::create_dir(&batch).unwrap();
    for name in ["a.txt", "b.txt"] {
        std::fs::write(batch.join(name), b"files").unwrap();
    }
    let failed = sender(batch.clone(), 7, true);
    std::fs::remove_file(batch.join(&failed.files()[0].name)).unwrap();
    let next = dir.0.join("next.txt");
    std::fs::write(&next, b"next").unwrap();
    let mut jobs = vec![failed, sender(next, 8, false)];
    let mut activity = FileActivity::default();
    let log = handle_read_jobs(&mut jobs, &mut stream, &mut activity)
        .await
        .unwrap();
    let status: serde_json::Value = serde_json::from_str(&log).unwrap();
    assert_eq!(status["done"], false);
    assert!(!status["error"].as_str().unwrap().is_empty());
    assert_eq!(jobs.len(), 1);
    handle_read_jobs(&mut jobs, &mut stream, &mut activity)
        .await
        .unwrap();
    let mut events = Vec::new();
    for _ in 0..2 {
        let bytes = tokio::time::timeout(Duration::from_secs(3), peer.next())
            .await.unwrap().unwrap().unwrap();
        let msg = Message::parse_from_bytes(&bytes).unwrap();
        events.push(msg.file_response().clone());
    }
    let failed = events[0].error();
    assert_eq!((failed.id, failed.file_num), (7, 0));
    assert_eq!(events[1].block().id, 8);
    assert_eq!(events[1].block().data.as_ref(), b"next");
}

#[tokio::test]
async fn invalid_resume_does_not_send_the_whole_file_at_the_wrong_offset() {
    let dir = DownloadDir::new();
    let path = dir.0.join("resume.txt");
    std::fs::write(&path, b"visible").unwrap();
    let mut job = sender(path, 1, true);
    job.init_data_stream_for_cm().await.unwrap();
    assert!(!job.confirm(&approval(0, 8)).await);
    assert!(!job.file_confirmed());
    assert_eq!(job.transferred(), 0);
    assert!(job.job_error().is_some());
    assert!(job.read().await.is_err());
}

#[tokio::test]
async fn resume_rejects_a_source_changed_while_waiting_for_confirmation() {
    for (replacement, seconds, nanos) in [
        ("modified", 2, 0),
        ("modified", 0, 500_000_000),
        ("longer text", 0, 0),
    ] {
        let dir = DownloadDir::new();
        let path = dir.0.join("resume.txt");
        let stamp = |s: i64, ns| filetime::FileTime::from_unix_time(1_700_000_000 + s, ns);
        std::fs::write(&path, b"original").unwrap();
        filetime::set_file_mtime(&path, stamp(0, 0)).unwrap();
        let original_time = path.metadata().unwrap().modified().unwrap();
        let mut jobs = vec![sender(path.clone(), 1, true)];
        let offer = next_read_event(&mut jobs).await.unwrap().into_message();
        assert_eq!(offer.file_response().digest().file_size, 8);

        // Write in place. A path replacement leaves the opened handle unchanged.
        std::fs::write(&path, replacement).unwrap();
        filetime::set_file_mtime(&path, stamp(seconds, nanos)).unwrap();
        if nanos > 0 && path.metadata().unwrap().modified().unwrap() == original_time {
            // This volume cannot represent the subsecond change.
            continue;
        }
        assert!(!jobs[0].confirm(&approval(0, 3)).await);
        assert!(!jobs[0].file_confirmed());
        assert_eq!((jobs[0].finished_size(), jobs[0].transferred()), (0, 0));
        assert!(read_ready(&jobs));
        let failure = next_read_event(&mut jobs).await.unwrap().into_message();
        assert!(failure.file_response().has_error());
        assert!(jobs.is_empty());
    }
}

#[tokio::test]
async fn resume_keeps_the_confirmed_source_and_ignores_a_duplicate_offset() {
    let dir = DownloadDir::new();
    let path = dir.0.join("resume.txt");
    std::fs::write(&path, b"original").unwrap();
    let mut job = sender(path.clone(), 1, true);
    job.init_data_stream_for_cm().await.unwrap();
    std::fs::rename(&path, dir.0.join("moved.txt")).unwrap();
    std::fs::write(&path, b"replaced").unwrap();
    assert!(job.confirm(&approval(0, 3)).await);
    assert!(!job.confirm(&approval(0, 3)).await);
    assert_eq!((job.finished_size(), job.transferred()), (3, 0));
    assert_eq!(job.read().await.unwrap().unwrap().data.as_ref(), b"ginal");
    assert_eq!((job.finished_size(), job.transferred()), (8, 5));
}

#[tokio::test]
async fn sender_resume_ignores_unrelated_staging_and_digest_files() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"original").unwrap();
    std::fs::write(dir.0.join("file.txt.download"), b"partial").unwrap();
    std::fs::write(dir.0.join("file.txt.digest"), b"unrelated").unwrap();
    let mut sender = TransferJob::new_read(
        1,
        JobType::Generic,
        String::new(),
        DataSource::FilePath(target),
        0,
        false,
        false,
        true,
    )
    .unwrap();
    sender.open_data_stream().await.unwrap();
    sender.confirm(&approval(0, 3)).await;
    let block = sender.read().await.unwrap().unwrap();
    assert_eq!(&block.data[..], b"ginal");
    assert_eq!(
        std::fs::read(dir.0.join("file.txt.download")).unwrap(),
        b"partial"
    );
}

#[tokio::test]
async fn upload_flushes_on_switch_and_reports_failed_publication() {
    let dir = DownloadDir::new();
    let mut job = dir.upload();
    let target = dir.0.join("file.txt");
    job.set_files(
        ["first", "second"]
            .map(|name| FileEntry {
                name: name.into(),
                ..Default::default()
            })
            .to_vec(),
    )
    .unwrap();
    job.write(FileTransferBlock {
        data: Default::default(),
        ..block()
    })
    .await
    .unwrap();
    job.write(FileTransferBlock {
        file_num: 1,
        ..block()
    })
    .await
    .unwrap();
    assert_eq!(std::fs::metadata(target.join("first")).unwrap().len(), 0);
    std::fs::create_dir(target.join("second")).unwrap();
    assert!(job.finish_receive().await.is_err());
    assert!(target.join("second").is_dir());
    assert_eq!(
        std::fs::read(target.join("second.download")).unwrap(),
        b"received"
    );
    assert!(target.join("second.digest").exists());
}

#[test]
fn download_listing_rejects_unsafe_names_and_keeps_drive_rows() {
    for name in ["../outside", "/outside", ".", "..", "", "dir/file"] {
        let entry = FileEntry {
            name: name.into(),
            ..Default::default()
        };
        assert!(
            download::validate_listing(&[entry], false).is_err(),
            "{}",
            name
        );
    }
    let entries = [
        FileEntry {
            name: "report.txt".into(),
            ..Default::default()
        },
        FileEntry {
            name: "report:notes".into(),
            ..Default::default()
        },
        FileEntry {
            name: "C:".into(),
            entry_type: FileType::DirDrive.into(),
            ..Default::default()
        },
    ];
    download::validate_listing(&entries, true).unwrap();
}

#[tokio::test]
async fn download_requires_confirmation_to_overwrite() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"original").unwrap();
    let mut job = dir.job();
    assert!(job.write(block()).await.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert!(!dir.0.join("file.txt.download").exists());

    job.confirm(&approval(0, 0)).await;
    job.write(block()).await.unwrap();
    assert!(job.set_files(vec![FileEntry::default()]).is_err());
    job.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"received");
}

#[tokio::test]
async fn download_requires_separate_confirmation_for_each_existing_file() {
    let dir = DownloadDir::new();
    let mut job = dir.job_with_files(vec![
        FileEntry {
            name: "first.txt".into(),
            ..Default::default()
        },
        FileEntry {
            name: "second.txt".into(),
            ..Default::default()
        },
    ]);
    job.write(block()).await.unwrap();
    let second = dir.0.join("file.txt/second.txt");
    std::fs::write(&second, b"original").unwrap();
    let next = FileTransferDigest {
        id: 1,
        file_num: 1,
        file_size: 8,
        last_modified: 2,
        ..Default::default()
    };
    assert!(job.set_digest(next.file_num, next.file_size, next.last_modified));
    assert!(!job.set_digest(0, 8, 1));
    assert!(matches!(
        job.download_digest(true, &next).await.unwrap(),
        DigestCheckResult::NeedConfirm(_)
    ));
    assert!(job
        .write(FileTransferBlock {
            file_num: 1,
            ..block()
        })
        .await
        .is_err());
    assert_eq!(std::fs::read(&second).unwrap(), b"original");
    assert_eq!(
        std::fs::read(dir.0.join("file.txt/first.txt")).unwrap(),
        b"received"
    );
    job.confirm(&approval(1, 0)).await;
    job.write(FileTransferBlock {
        file_num: 1,
        ..block()
    })
    .await
    .unwrap();
    job.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(&second).unwrap(), b"received");
}

#[tokio::test]
async fn download_preserves_received_files_when_publication_fails() {
    for next_is_digest in [false, true] {
        let dir = DownloadDir::new();
        let files = ["first.txt", "second.txt"]
            .iter()
            .map(|&name| FileEntry {
                name: name.into(),
                ..Default::default()
            })
            .collect();
        let mut job = dir.job_with_files(files);
        job.write(block()).await.unwrap();
        let target = dir.0.join("file.txt/first.txt");
        std::fs::write(&target, b"existing").unwrap();
        if next_is_digest {
            assert!(job
                .download_digest(
                    true,
                    &FileTransferDigest {
                        id: 1,
                        file_num: 1,
                        ..Default::default()
                    },
                )
                .await
                .is_err());
        } else {
            assert!(job
                .write(FileTransferBlock {
                    file_num: 1,
                    ..block()
                })
                .await
                .is_err());
        }
        job.remove_download_file();
        assert_eq!(std::fs::read(target).unwrap(), b"existing");
        assert_eq!(
            std::fs::read(dir.0.join("file.txt/first.txt.download")).unwrap(),
            b"received"
        );
        assert!(dir.0.join("file.txt/first.txt.digest").exists());
    }
}

#[tokio::test]
async fn failed_publication_stays_failed_until_a_new_job() {
    for download in [false, true] {
        let dir = DownloadDir::new();
        let path = dir.0.join("file.txt");
        std::fs::write(&path, b"original").unwrap();
        let mut job = if download { dir.job() } else { dir.upload() };
        let digest = FileTransferDigest {
            id: 1,
            file_size: 8,
            last_modified: 32,
            ..Default::default()
        };
        assert!(job.set_digest(0, 8, 32));
        job.receive_digest(false, &digest).await.unwrap();
        if download {
            assert!(job.confirm(&approval(0, 0)).await);
        }
        job.write(block()).await.unwrap();
        std::fs::write(&path, b"new local contents").unwrap();
        let eof = || FileTransferBlock {
            data: Default::default(),
            ..block()
        };
        let failed = job.write(eof()).await.unwrap_err().to_string();
        assert_eq!(job.job_error(), Some(failed.clone()));
        assert_eq!(job.finish_receive().await.unwrap_err().to_string(), failed);
        assert!(job.write(eof()).await.is_err());
        job.remove_download_file();
        assert_eq!(std::fs::read(&path).unwrap(), b"new local contents");
        assert_eq!(
            std::fs::read(dir.0.join("file.txt.download")).unwrap(),
            b"received"
        );
        assert!(dir.0.join("file.txt.digest").exists());
    }
}

#[tokio::test]
async fn download_recovers_interrupted_transfer() {
    for (resuming, changed) in [(false, false), (true, true), (true, false)] {
        let dir = DownloadDir::new();
        let mut digest = FileTransferDigest {
            id: 1,
            file_size: block().data.len() as _,
            last_modified: 1,
            ..Default::default()
        };
        let mut interrupted = dir.job();
        interrupted.set_digest(digest.file_num, digest.file_size, digest.last_modified);
        let partial = FileTransferBlock {
            data: b"rec".to_vec().into(),
            ..block()
        };
        interrupted.write(partial).await.unwrap();
        drop(interrupted);

        let mut job = dir.job();
        job.is_resume = resuming;
        digest.last_modified += u64::from(changed);
        job.set_digest(digest.file_num, digest.file_size, digest.last_modified);
        let confirmation = match job.download_digest(true, &digest).await.unwrap() {
            DigestCheckResult::NeedConfirm(confirmation) => confirmation,
            _ => panic!("interrupted download must require confirmation"),
        };
        let offset = if resuming && !changed {
            b"rec".len()
        } else {
            0
        };
        assert_eq!(confirmation.is_identical, offset > 0);
        assert_eq!(confirmation.transferred_size, offset as u64);
        assert!(job.write(block()).await.is_err());
        assert_eq!(
            std::fs::read(dir.0.join("file.txt.download")).unwrap(),
            b"rec"
        );
        job.confirm(&approval(0, offset as _)).await;
        job.write(FileTransferBlock {
            data: block().data.slice(offset..),
            ..block()
        })
        .await
        .unwrap();
        assert_eq!(job.finished_size(), digest.file_size);
        assert_eq!(job.transferred(), digest.file_size - offset as u64);
        job.finish_receive().await.unwrap();
        assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    }
}

#[tokio::test]
async fn failed_download_keeps_only_complete_blocks_but_cancel_discards_them() {
    for failed in [false, true] {
        let dir = DownloadDir::new();
        let mut job = dir.job();
        job.set_digest(0, 16, 32);
        job.write(block()).await.unwrap();
        if failed {
            // A short OS write left bytes from a block whose flush failed.
            let stream = job.data_stream.as_mut().unwrap();
            stream.write_all(b"part").await.unwrap();
            job.preserve_download().await.unwrap();
        }
        job.remove_download_file();
        drop(job);
        if failed {
            assert_eq!(
                std::fs::read(dir.0.join("file.txt.download")).unwrap(),
                b"received"
            );
            assert!(dir.0.join("file.txt.digest").exists());
        } else {
            assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
        }
    }
}

#[tokio::test]
async fn download_does_not_publish_or_remove_unreceived_staging_files() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    let staging = dir.0.join("file.txt.download");
    std::fs::write(&target, b"original").unwrap();
    std::fs::write(&staging, b"another transfer").unwrap();
    let mut job = dir.job();
    job.finish_receive().await.unwrap();
    job.remove_download_file();
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert_eq!(std::fs::read(&staging).unwrap(), b"another transfer");
}

#[test]
#[cfg(windows)]
fn download_rejects_windows_streams_and_ambiguous_components() {
    let dir = DownloadDir::new();
    for name in ["nested/file:stream", "nested/.. /outside", "nested/file."] {
        assert!(
            download::validated_target(&dir.0.join("docs"), name).is_err(),
            "{}",
            name
        );
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "requires symlink privilege")]
async fn download_refuses_symlink_destination_directory() {
    let dir = DownloadDir::new();
    let outside = dir.0.join("outside");
    let link = dir.0.join("file.txt");
    std::fs::create_dir_all(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&outside, &link).unwrap();
    let mut job = dir.job_with_files(vec![FileEntry {
        name: "child.txt".into(),
        ..Default::default()
    }]);
    assert!(job.write(block()).await.is_err());
    job.finish_receive().await.unwrap();
    assert!(!outside.join("child.txt").exists());
    assert!(!outside.join("child.txt.download").exists());
}

#[tokio::test]
#[cfg_attr(windows, ignore = "requires symlink privilege")]
async fn download_refuses_linked_target_and_staging_files() {
    for suffix in ["", ".download", ".digest"] {
        let dir = DownloadDir::new();
        let outside = dir.0.join("outside.txt");
        let link = dir.0.join(format!("file.txt{suffix}"));
        std::fs::write(&outside, b"original").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&outside, &link).unwrap();
        let mut job = dir.job();
        assert!(job.write(block()).await.is_err());
        job.finish_receive().await.unwrap();
        job.remove_download_file();
        assert_eq!(std::fs::read(&outside).unwrap(), b"original");
        assert!(std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink());
    }
}

#[tokio::test]
async fn receiving_preserves_sibling_files_even_after_overwrite_approval() {
    for download in [true, false] {
        for (data, metadata) in [(true, false), (false, true), (true, true)] {
            let dir = DownloadDir::new();
            let path = dir.0.join("file.txt");
            let sibling = dir.0.join("file.txt.download");
            let sidecar = dir.0.join("file.txt.digest");
            if data {
                std::fs::write(&sibling, b"user data").unwrap();
            }
            if metadata {
                std::fs::write(&sidecar, br#"{"size":9,"modified":1}"#).unwrap();
            }
            let mut job = if download { dir.job() } else { dir.upload() };
            if download {
                job.confirm(&approval(0, 0)).await;
            }
            job.set_digest(0, 8, 2);
            job.write(block()).await.unwrap();
            job.finish_receive().await.unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"received");
            if data {
                assert_eq!(std::fs::read(&sibling).unwrap(), b"user data");
            }
            if metadata {
                assert_eq!(
                    std::fs::read(&sidecar).unwrap(),
                    br#"{"size":9,"modified":1}"#
                );
            }
            assert_eq!(
                std::fs::read_dir(&dir.0).unwrap().count(),
                1 + data as usize + metadata as usize
            );
        }
    }
}

#[tokio::test]
async fn interrupted_transfer_uses_the_same_private_pair_after_a_collision() {
    for download in [true, false] {
        let dir = DownloadDir::new();
        let sidecar = dir.0.join("file.txt.digest");
        std::fs::write(&sidecar, b"notes").unwrap();
        let create = || if download { dir.job() } else { dir.upload() };
        let mut job = create();
        job.set_digest(0, 8, 20);
        if download {
            job.confirm(&approval(0, 0)).await;
        }
        job.write(FileTransferBlock {
            data: b"rec".to_vec().into(),
            ..block()
        })
        .await
        .unwrap();
        assert!(job.finish_receive().await.is_err());
        let digest = FileTransferDigest {
            id: 1,
            file_size: 8,
            last_modified: 20,
            ..Default::default()
        };
        let path = dir.0.join("file.txt");
        let result = is_write_need_confirmation(true, &get_string(&path), &digest).unwrap();
        assert!(matches!(result, DigestCheckResult::NeedConfirm(m) if m.transferred_size == 3));
        let mut job = create();
        job.set_digest(0, 8, 20);
        if download {
            job.confirm(&approval(0, 3)).await;
        } else {
            job.resume_upload(0, 3).await.unwrap();
        }
        job.write(FileTransferBlock {
            data: b"eived".to_vec().into(),
            ..block()
        })
        .await
        .unwrap();
        job.finish_receive().await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"received");
        assert_eq!(std::fs::read(&sidecar).unwrap(), b"notes");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}

#[tokio::test]
async fn cancellation_and_new_blocks_do_not_delete_foreign_or_active_files() {
    let dir = DownloadDir::new();
    let sidecar = dir.0.join("file.txt.digest");
    std::fs::write(&sidecar, b"private").unwrap();
    let mut first = dir.upload();
    first.write(block()).await.unwrap();
    let mut other = dir.job();
    other.confirm(&approval(0, 0)).await;
    assert!(other.write(block()).await.is_err());
    other.remove_download_file();
    first.remove_download_file();
    drop(first);
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"private");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[tokio::test]
async fn legacy_pairs_resume_only_with_a_matching_digest_and_offset() {
    for download in [true, false] {
        let dir = DownloadDir::new();
        let staging = dir.0.join("file.txt.download");
        let digest = dir.0.join("file.txt.digest");
        std::fs::write(&staging, b"rec").unwrap();
        std::fs::write(&digest, br#"{"size":8,"modified":32}"#).unwrap();
        let mut job = if download { dir.job() } else { dir.upload() };
        job.set_digest(0, 8, 30);
        let rest = FileTransferBlock {
            data: b"eived".to_vec().into(),
            ..block()
        };
        if download {
            job.confirm(&approval(0, 3)).await;
            assert!(job.write(rest.clone()).await.is_err());
        } else {
            assert!(job.resume_upload(0, 3).await.is_err());
        }
        assert_eq!(std::fs::read(&staging).unwrap(), b"rec");
        job.set_digest(0, 8, 32);
        if download {
            job.confirm(&approval(0, 3)).await;
        } else {
            job.resume_upload(0, 3).await.unwrap();
        }
        job.write(rest).await.unwrap();
        job.finish_receive().await.unwrap();
        assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn choosing_restart_after_a_legacy_resume_offer_preserves_the_old_pair() {
    let dir = DownloadDir::new();
    let staging = dir.0.join("file.txt.download");
    let sidecar = dir.0.join("file.txt.digest");
    let metadata = br#"{"size":8,"modified":32}"#;
    std::fs::write(&staging, b"old").unwrap();
    std::fs::write(&sidecar, metadata).unwrap();
    let mut job = dir.job();
    job.is_resume = true;
    job.set_digest(0, 8, 32);
    let digest = FileTransferDigest {
        id: 1,
        file_size: 8,
        last_modified: 32,
        ..Default::default()
    };
    let DigestCheckResult::NeedConfirm(reply) = job.download_digest(true, &digest).await.unwrap()
    else {
        panic!("expected a resume offer");
    };
    assert_eq!(reply.transferred_size, 3);
    assert!(job.confirm(&approval(0, 0)).await);
    job.write(block()).await.unwrap();
    job.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    assert_eq!(std::fs::read(staging).unwrap(), b"old");
    assert_eq!(std::fs::read(sidecar).unwrap(), metadata);
}

#[tokio::test]
async fn new_download_uses_free_staging_without_asking_to_replace_a_neighbour() {
    for suffix in [".download", ".digest"] {
        let dir = DownloadDir::new();
        let neighbour = dir.0.join(format!("file.txt{suffix}"));
        std::fs::write(&neighbour, b"keep").unwrap();
        let mut job = dir.job();
        let digest = FileTransferDigest {
            id: 1,
            file_size: 8,
            last_modified: 20,
            ..Default::default()
        };
        assert!(job.set_digest(0, digest.file_size, digest.last_modified));
        assert!(matches!(
            job.download_digest(true, &digest).await.unwrap(),
            DigestCheckResult::NoSuchFile
        ));
        job.write(block()).await.unwrap();
        job.finish_receive().await.unwrap();
        assert_eq!(std::fs::read(&neighbour).unwrap(), b"keep");
        assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}

#[tokio::test]
async fn restarting_an_interrupted_upload_requires_a_decision_even_after_preflight() {
    let dir = DownloadDir::new();
    let path = dir.0.join("file.txt");
    let digest = FileTransferDigest {
        id: 1,
        file_size: 8,
        last_modified: 2,
        ..Default::default()
    };
    let mut pending = new_upload(&dir).await;

    let mut other = dir.upload();
    other.set_digest(0, 9, 1);
    other.write(block()).await.unwrap();
    assert!(other.finish_receive().await.is_err());

    let mut restart = dir.upload();
    restart.set_digest(0, digest.file_size, digest.last_modified);
    assert!(matches!(
        restart.receive_digest(false, &digest).await.unwrap(),
        DigestCheckResult::NeedConfirm(_)
    ));
    assert!(pending.write(block()).await.is_err());
    assert_eq!(
        std::fs::read(dir.0.join("file.txt.download")).unwrap(),
        b"received"
    );
    assert!(!path.exists());

    std::fs::write(&path, b"created locally").unwrap();
    assert!(restart.write(block()).await.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"created locally");
    std::fs::remove_file(&path).unwrap();
    restart.write(block()).await.unwrap();
    restart.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"received");
}

#[tokio::test]
async fn a_conflict_on_the_next_upload_keeps_the_finished_file() {
    let dir = DownloadDir::new();
    let mut job = dir.upload();
    let files = ["first.txt", "second.txt"]
        .iter()
        .map(|name| FileEntry {
            name: name.to_string(),
            ..Default::default()
        })
        .collect();
    job.set_files(files).unwrap();
    job.set_digest(0, 8, 1);
    job.write(block()).await.unwrap();
    let target = dir.0.join("file.txt");
    std::fs::create_dir(target.join("second.txt")).unwrap();
    let next = FileTransferDigest {
        id: job.id(),
        file_num: 1,
        file_size: 8,
        last_modified: 2,
        ..Default::default()
    };
    assert!(job.set_digest(next.file_num, next.file_size, next.last_modified));
    assert!(job.receive_digest(false, &next).await.is_err());
    assert_eq!(
        std::fs::read(target.join("first.txt")).unwrap(),
        b"received"
    );
    assert!(target.join("second.txt").is_dir());
}

#[tokio::test]
async fn resume_prefers_the_known_partial_if_an_old_pair_has_the_same_size_and_time() {
    let dir = DownloadDir::new();
    let data = dir.0.join("file.txt.download");
    let info = dir.0.join("file.txt.digest");
    let legacy = br#"{"size":8,"modified":32}"#;
    std::fs::write(&data, b"old").unwrap();
    std::fs::write(&info, legacy).unwrap();
    let mut original = dir.upload();
    original.set_digest(0, 8, 32);
    original
        .write(FileTransferBlock {
            data: b"rec".to_vec().into(),
            ..block()
        })
        .await
        .unwrap();
    assert!(original.finish_receive().await.is_err());

    let mut next = dir.job();
    next.is_resume = true;
    next.set_digest(0, 8, 32);
    let digest = FileTransferDigest {
        id: 1,
        file_size: 8,
        last_modified: 32,
        ..Default::default()
    };
    assert!(matches!(
        next.download_digest(true, &digest).await.unwrap(),
        DigestCheckResult::NeedConfirm(d) if d.transferred_size == 3
    ));
    next.confirm(&approval(0, 3)).await;
    next.write(FileTransferBlock {
        data: b"eived".to_vec().into(),
        ..block()
    })
    .await
    .unwrap();
    next.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    assert_eq!(std::fs::read(&data).unwrap(), b"old");
    assert_eq!(std::fs::read(&info).unwrap(), legacy);
}

#[tokio::test]
async fn delayed_download_decisions_cannot_discard_a_pending_resume() {
    for stale in [0, 1] {
        let dir = DownloadDir::new();
        let folder = dir.0.join("file.txt");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("second.download"), b"rec").unwrap();
        std::fs::write(
            folder.join("second.digest"),
            br#"{"size":8,"modified":32,"geodomdesk":true}"#,
        )
        .unwrap();
        let mut job = dir.job_with_files(
            ["first", "second"]
                .map(|name| FileEntry {
                    name: name.into(),
                    ..Default::default()
                })
                .to_vec(),
        );
        job.is_resume = true;
        let digest = FileTransferDigest {
            id: 1,
            file_num: 1,
            file_size: 8,
            last_modified: 32,
            ..Default::default()
        };
        job.set_digest(1, 8, 32);
        job.download_digest(true, &digest).await.unwrap();
        assert!(job.confirm(&approval(1, 3)).await);
        assert!(!job.confirm(&approval(stale, 0)).await);
        job.write(FileTransferBlock {
            file_num: 1,
            data: b"eived".to_vec().into(),
            ..block()
        })
        .await
        .unwrap();
        job.finish_receive().await.unwrap();
        assert_eq!(std::fs::read(folder.join("second")).unwrap(), b"received");
    }
}

#[tokio::test]
async fn moving_staging_files_cannot_publish_or_remove_their_replacements() {
    for cancel in [false, true] {
        let dir = DownloadDir::new();
        let mut job = new_upload(&dir).await;
        job.write(block()).await.unwrap();
        let data = dir.0.join("file.txt.download");
        let info = dir.0.join("file.txt.digest");
        std::fs::rename(&data, dir.0.join("moved")).unwrap();
        std::fs::rename(&info, dir.0.join("moved.digest")).unwrap();
        std::fs::write(&data, b"new data").unwrap();
        std::fs::write(&info, b"my notes").unwrap();
        if cancel {
            job.remove_download_file();
        } else {
            assert!(job.finish_receive().await.is_err());
        }
        assert!(!dir.0.join("file.txt").exists());
        assert_eq!(std::fs::read(&data).unwrap(), b"new data");
        assert_eq!(std::fs::read(&info).unwrap(), b"my notes");
    }
}

#[tokio::test]
async fn a_completed_file_survives_disconnect_before_the_next_digest() {
    let dir = DownloadDir::new();
    let mut job = new_upload(&dir).await;
    job.write(block()).await.unwrap();
    job.write(FileTransferBlock {
        data: Default::default(),
        ..block()
    })
    .await
    .unwrap();
    drop(job);
    assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[tokio::test]
async fn a_decision_only_applies_to_the_file_checked_before_confirmation() {
    for partial in [true, false] {
        let dir = DownloadDir::new();
        let target = dir.0.join("file.txt");
        let mut job = dir.job();
        let original = if partial {
            job.is_resume = true;
            std::fs::write(
                dir.0.join("file.txt.digest"),
                br#"{"size":8,"modified":32,"geodomdesk":true}"#,
            )
            .unwrap();
            dir.0.join("file.txt.download")
        } else {
            target.clone()
        };
        std::fs::write(&original, b"rec").unwrap();
        let digest = FileTransferDigest {
            id: 1,
            file_size: 8,
            last_modified: 32,
            ..Default::default()
        };
        job.set_digest(0, 8, 32);
        let DigestCheckResult::NeedConfirm(reply) =
            job.download_digest(true, &digest).await.unwrap()
        else {
            panic!("expected an existing file");
        };
        std::fs::rename(&original, dir.0.join("old")).unwrap();
        std::fs::write(&original, b"new").unwrap();
        job.confirm(&approval(0, reply.transferred_size as u32))
            .await;
        let mut next = block();
        next.data = next.data.slice(reply.transferred_size as usize..);
        assert!(job.write(next).await.is_err());
        assert_eq!(std::fs::read(original).unwrap(), b"new");
    }
}

#[tokio::test]
async fn replacing_an_existing_file_leaves_other_hard_links_unchanged() {
    let dir = DownloadDir::new();
    let path = dir.0.join("file.txt");
    let other = dir.0.join("archive");
    std::fs::write(&path, b"old").unwrap();
    std::fs::hard_link(&path, &other).unwrap();
    let mut job = dir.job();
    job.confirm(&approval(0, 0)).await;
    job.write(block()).await.unwrap();
    job.finish_receive().await.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"received");
    assert_eq!(std::fs::read(other).unwrap(), b"old");
}
