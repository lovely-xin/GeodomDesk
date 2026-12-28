//! One local identity, owned by the current OS user. No global service or startup entry.
use anyhow::{ensure, Context, Result};
use directories_next::ProjectDirs;
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const LIMIT: u64 = 4 * 1024 * 1024;

pub fn home() -> Result<PathBuf> {
    let path = if let Some(path) = std::env::var_os("GEODOMLINK_HOME") {
        let dir = PathBuf::from(path);
        ensure!(dir.is_absolute(), "请使用绝对路径指定独立目录");
        dir
    } else {
        ProjectDirs::from("cn", "Geodom", "GeodomLink")
            .context("无法定位当前用户目录")?
            .data_local_dir()
            .to_owned()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
        let meta = path.symlink_metadata()?;
        // Do not chmod a directory supplied by the user.
        ensure!(
            meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::geteuid() },
            "GeodomLink 配置目录须由当前用户独占（0700）"
        );
    }
    #[cfg(windows)]
    fs::create_dir_all(&path)?;
    Ok(path)
}

pub fn exclusive(dir: &Path) -> Result<File> {
    try_exclusive(dir)?.context("已有 GeodomLink 窗口在运行")
}

/// Only an actual sharing violation indicates a live owner. A permission or
/// disk error must not turn an old running.bin into a valid endpoint.
pub fn try_exclusive(dir: &Path) -> Result<Option<File>> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let f = match options.open(dir.join("owner.lock")) {
        Ok(f) => f,
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(32) => return Ok(None),
        Err(e) => return Err(e).context("无法读取本机配置锁，请检查用户目录权限"),
    };
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the file descriptor is valid as long as f is alive.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(error).context("无法核对本机配置锁");
        }
    }
    Ok(Some(f))
}

#[cfg(windows)]
fn protect(data: &[u8], encode: bool) -> Result<Vec<u8>> {
    use std::{ptr, slice};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len().try_into()?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: DPAPI borrows input during this call and returns an owned LocalAlloc buffer.
    let ok = unsafe {
        if encode {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(std::io::Error::last_os_error()).context("当前 Windows 用户无法访问本机身份");
    }
    // SAFETY: copy the complete output and release it exactly once.
    let result = unsafe { slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_owned();
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(result)
}

pub fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let mut data = zeroize::Zeroizing::new(Vec::new());
    Read::by_ref(&mut file)
        .take(LIMIT + 1)
        .read_to_end(&mut data)?;
    ensure!(
        !data.is_empty() && (data.len() as u64) <= LIMIT,
        "配置文件大小异常"
    );
    #[cfg(windows)]
    let data = zeroize::Zeroizing::new(protect(&data, false)?);
    Ok(Some(
        serde_json::from_slice(&data).context("本机数据异常，已保留原文件")?,
    ))
}

pub struct Publication {
    pub sync_pending: bool,
}

pub fn write<T: Serialize>(path: &Path, value: &T) -> Result<Publication> {
    let data = zeroize::Zeroizing::new(serde_json::to_vec(value)?);
    #[cfg(windows)]
    let data = zeroize::Zeroizing::new(protect(&data, true)?);
    ensure!((data.len() as u64) <= LIMIT, "本机数据超出容量");
    #[cfg(unix)]
    let directory = File::open(path.parent().context("无法定位配置目录")?)
        .context("无法打开配置目录，请检查用户权限")?;
    let tmp = path.with_extension(format!("tmp-{:016x}", rand::random::<u64>()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = (|| -> Result<Publication> {
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        // The new file is already visible. A durability warning must never
        // cause the caller to roll back only its in-memory permissions.
        #[cfg(unix)]
        let sync_pending = directory.sync_all().is_err();
        #[cfg(not(unix))]
        let sync_pending = false;
        Ok(Publication { sync_pending })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.context("保存失败，请检查本机目录权限和可用空间")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn directory_open_failure_does_not_publish_new_contents() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let file = dir.join("identity.bin");
        write(&file, &"old")?;
        let permissions = fs::metadata(dir)?.permissions();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o300))?;
        // Privileged test runners may still have directory read access.
        let blocked = File::open(dir).is_err();
        let result = write(&file, &"new");
        fs::set_permissions(dir, permissions)?;
        if blocked {
            assert!(result.is_err());
            assert_eq!(read::<String>(&file)?.as_deref(), Some("old"));
        } else {
            assert!(!result?.sync_pending);
        }
        Ok(())
    }

    #[test]
    fn writes_and_locks() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let lock = exclusive(tmp.path())?;
        assert!(exclusive(tmp.path()).is_err());
        let p = tmp.path().join("test");
        write(&p, &"value-a")?;
        write(&p, &"value-b")?;
        assert_eq!(read::<String>(&p)?.as_deref(), Some("value-b"));
        #[cfg(windows)]
        assert!(!fs::read(&p)?.windows(7).any(|w| w == b"value-b"));
        drop(lock);
        let _new = exclusive(tmp.path())?;
        Ok(())
    }
}
