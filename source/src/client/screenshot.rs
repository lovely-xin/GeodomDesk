#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::clipboard::{update_clipboard, ClipboardSide};
use base::message_proto::*;

#[cfg(target_os = "linux")]
fn save_png(path: &std::path::Path, data: &[u8], replace: bool) -> std::io::Result<()> {
    use std::io::{ErrorKind, Write};

    // The original image must survive write failures, including a full disk.
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    if replace {
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => return Err(ErrorKind::InvalidInput.into()),
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        file.persist(path).map_err(|e| e.error)?;
    } else {
        file.persist_noclobber(path).map_err(|e| e.error)?;
    }
    Ok(())
}

#[derive(Default)]
pub struct Screenshot {
    data: Option<bytes::Bytes>,
}

impl Screenshot {
    pub(crate) fn set_screenshot(&mut self, data: bytes::Bytes) {
        self.data.replace(data);
    }

    pub(crate) fn handle_screenshot(&mut self, action: String) -> String {
        let Some(data) = self.data.as_ref().cloned() else {
            return "No cached screenshot".to_owned();
        };
        match Self::handle_screenshot_(data, action) {
            Ok(()) => {
                self.data = None;
                "".to_owned()
            }
            #[cfg(target_os = "linux")]
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => "file-exists".to_owned(),
            Err(e) => e.to_string(),
        }
    }

    fn handle_screenshot_(data: bytes::Bytes, action: String) -> std::io::Result<()> {
        // These actions are local UI commands. Keep the original 0 / 1 / 2
        // contract for native pickers that already confirm replacement.
        let (kind, path) = action.split_once(':').unwrap_or((&action, ""));
        match kind {
            #[cfg(target_os = "linux")]
            "new" | "0" if !path.is_empty() => save_png(path.as_ref(), &data, kind == "0")?,
            #[cfg(not(target_os = "linux"))]
            "0" if !path.is_empty() => std::fs::write(path, data)?,
            "1" => {
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                {
                    let clips = vec![Clipboard {
                        compress: false,
                        content: data,
                        format: ClipboardFormat::ImagePng.into(),
                        ..Default::default()
                    }];
                    update_clipboard(clips, ClipboardSide::Client);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Screenshot;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(target_os = "linux")]
    #[test]
    fn save_requires_explicit_replacement_and_preserves_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("截屏:1.png");
        let action = |kind: &str| format!("{kind}:{}", path.display());
        let mut screen = Screenshot::default();
        screen.set_screenshot(bytes::Bytes::from_static(b"original"));
        assert_eq!(screen.handle_screenshot(action("new")), "");
        screen.set_screenshot(bytes::Bytes::from_static(b"updated"));
        assert_eq!(screen.handle_screenshot(action("new")), "file-exists");
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        let link = dir.path().join("shortcut.png");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(!screen
            .handle_screenshot(format!("0:{}", link.display()))
            .is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(screen.handle_screenshot(action("0")), "");
        assert_eq!(std::fs::read(&path).unwrap(), b"updated");
        assert!(screen.data.is_none());
        assert_eq!(dir.path().read_dir().unwrap().count(), 2);
    }

    #[test]
    fn preserves_cached_screenshot_when_save_fails() {
        let data = bytes::Bytes::from_static(b"screenshot data");
        let mut screenshot = Screenshot {
            data: Some(data.clone()),
        };
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let missing_parent = std::env::temp_dir()
            .join(format!("rustdesk-screenshot-missing-parent-{unique}"))
            .join("screenshot.png");
        let valid_path = std::env::temp_dir().join(format!("rustdesk-screenshot-{unique}.png"));

        let error = screenshot.handle_screenshot(format!("0:{}", missing_parent.display()));

        assert!(!error.is_empty());
        assert_eq!(screenshot.data.as_deref(), Some(data.as_ref()));
        assert_eq!(
            screenshot.handle_screenshot(format!("0:{}", valid_path.display())),
            ""
        );
        assert!(screenshot.data.is_none());
        assert_eq!(std::fs::read(&valid_path).unwrap(), data.as_ref());
        std::fs::remove_file(valid_path).unwrap();
    }
}
