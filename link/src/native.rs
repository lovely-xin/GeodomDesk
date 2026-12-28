//! Optional, local GeodomDesk integration. No peer request can start a process.
//! Never open a tunnel, guess a program from PATH, or kill the owner's process.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

pub fn cli_path() -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .map(|p| p.join("GeodomDesk").join("geodomdesk-cli.exe"))
        .into_iter();
    #[cfg(unix)]
    let candidates = [
        "/usr/bin/geodomdesk-cli",
        "/opt/geodomdesk/geodomdesk-cli",
        "/usr/local/bin/geodomdesk-cli",
    ]
    .into_iter()
    .map(PathBuf::from);
    candidates.filter(|p| p.is_absolute()).find(|p| p.is_file())
}

fn invoke(path: &Path, args: &[&str]) -> Result<Value> {
    let mut cmd = Command::new(path);
    cmd.args(args)
        .args(["--non-interactive", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().context("不能启动本机 GeodomDesk CLI")?;
    let bytes = collect_stdout(&mut child).inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    let value: Value = serde_json::from_slice(&bytes).context("本机 CLI 输出格式异常")?;
    ensure!(value["ok"] == true, "GeodomDesk 没有确认操作");
    Ok(value)
}

// The launcher's descendants may retain stdout. Drain exactly the bytes
// the CLI wrote without waiting for an unrelated process to close its handle.
fn collect_stdout(child: &mut Child) -> Result<Vec<u8>> {
    const LIMIT: usize = 1024 * 1024;
    let mut out = child.stdout.take().context("无法读取 CLI 输出")?;
    let mut data = Vec::new();
    let start = Instant::now();
    loop {
        ensure!(
            start.elapsed() < Duration::from_secs(8),
            "GeodomDesk 响应超时，请刷新列表核对"
        );
        let status = child.try_wait()?;
        let count = available(&out)?;
        if count != 0 {
            ensure!(count <= LIMIT - data.len(), "本机 CLI 返回的列表过大");
            out.by_ref().take(count as u64).read_to_end(&mut data)?;
        } else if let Some(exit) = status {
            ensure!(
                exit.success(),
                "获取 GeodomDesk 映射失败，请核对本机版本与权限"
            );
            return Ok(data);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(unix)]
fn available(out: &ChildStdout) -> std::io::Result<usize> {
    use std::os::fd::AsRawFd;
    let mut count: libc::c_int = 0;
    // SAFETY: out owns the read end for this call. FIONREAD writes one int.
    if unsafe { libc::ioctl(out.as_raw_fd(), libc::FIONREAD, &mut count) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(count as usize)
}

#[cfg(windows)]
fn available(out: &ChildStdout) -> std::io::Result<usize> {
    use std::{io, os::windows::io::AsRawHandle, ptr::null_mut};
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;

    let mut count = 0;
    // SAFETY: out is the only reader. No pending reads share this handle.
    let ok = unsafe {
        PeekNamedPipe(
            out.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut count,
            null_mut(),
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::BrokenPipe {
            return Err(err);
        }
    }
    Ok(count as usize)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Mapping {
    pub tunnel_id: String,
    pub device_id: String,
    pub owner_pid: u32,
    pub local_host: String,
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    #[serde(default)]
    pub private_stream: bool,
}
#[derive(Deserialize, Serialize)]
pub struct Entry {
    #[serde(flatten)]
    pub mapping: Mapping,
    pub owner: String,
    pub state: String,
    pub active_connections: Option<u32>,
    pub direct: Option<bool>,
    pub relay: Option<bool>,
    #[serde(skip_deserializing, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}
impl Mapping {
    fn valid(&self) -> bool {
        let uuid = self.tunnel_id.as_bytes();
        uuid.len() == 36
            && uuid.iter().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    *c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
            && self.owner_pid > 0
            && valid_device_id(&self.device_id)
            && self.local_host == "127.0.0.1"
            && self.remote_port != 0
            && !self.remote_host.is_empty()
            && self.remote_host.len() < 256
            && !self
                .remote_host
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            && (self.private_stream == (self.local_port == 0))
    }
}
fn valid_device_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    // Preserve legacy numeric IDs. Custom IDs follow Desk's server-side rules.
    if (1..=32).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_digit) {
        return true;
    }
    (6..=16).contains(&bytes.len())
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}
// A server-qualified ID is a display hint, never an argument for tunnel close.
fn valid_server(server: &str) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let address = server
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(server);
    if address.parse::<Ipv6Addr>().is_ok() {
        return true;
    }
    let host = match server.rsplit_once(':') {
        Some((host, port)) => {
            if port.len() > 5
                || !port.bytes().all(|b| b.is_ascii_digit())
                || !port.parse::<u16>().is_ok_and(|p| p != 0)
            {
                return false;
            }
            host
        }
        None => server,
    };
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return ip.parse::<Ipv6Addr>().is_ok();
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return host.parse::<Ipv4Addr>().is_ok();
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
fn decode(mut value: Value) -> Result<Vec<Entry>> {
    ensure!(
        value["event"] == "tunnel_list" && value["ok"] == true,
        "映射列表异常"
    );
    let mut rows: Vec<Entry> =
        serde_json::from_value(value["tunnels"].take()).context("本机映射格式不支持")?;
    for row in &mut rows {
        if let Some((id, server)) = row.mapping.device_id.split_once('@') {
            ensure!(valid_server(server), "入口设备标识异常，请先核对");
            row.mapping.device_id.truncate(id.len());
            row.read_only = true;
        }
        ensure!(
            row.owner == "cli"
                && row.mapping.valid()
                && matches!(
                    row.state.as_str(),
                    "listening" | "active" | "unresponsive" | "closed"
                ),
            "映射所有者或地址异常，请先核对"
        );
        if row.read_only {
            // Keep the UUID for rechecks. A redacted ID cannot match a plain ID.
            row.mapping.device_id.push_str("@…");
        }
    }
    Ok(rows)
}
fn list_from(path: &Path) -> Result<Vec<Entry>> {
    decode(invoke(path, &["tunnel", "list"])?)
}
pub fn list() -> Result<Value> {
    match cli_path() {
        Some(path) => Ok(json!({"ok":true,"installed":true,"tunnels":list_from(&path)?})),
        None => Ok(json!({"ok":true,"installed":false,"tunnels":[]})),
    }
}
fn recheck(rows: &[Entry], target: &Mapping) -> Result<bool> {
    ensure!(target.valid() && !target.private_stream, "仅可关闭显式映射");
    let mut found = rows
        .iter()
        .filter(|r| r.mapping.tunnel_id == target.tunnel_id);
    let Some(row) = found.next() else {
        return Ok(false);
    };
    ensure!(
        found.next().is_none()
            && !row.read_only
            && &row.mapping == target
            && row.owner == "cli"
            && matches!(row.state.as_str(), "active" | "listening"),
        "映射已变化或暂时无响应，请先刷新"
    );
    Ok(true)
}
pub fn close(target: Mapping) -> Result<Value> {
    let path = cli_path().context("未安装 GeodomDesk CLI")?;
    if !recheck(&list_from(&path)?, &target)? {
        return Ok(json!({"ok":true,"already_closed":true}));
    }
    let result = invoke(
        &path,
        &[
            "tunnel",
            "close",
            "--id",
            &target.device_id,
            "--tunnel-id",
            &target.tunnel_id,
        ],
    );
    let after = list_from(&path).context("未能复核关闭结果，请刷新列表，不要重复提交")?;
    ensure!(
        !after
            .iter()
            .any(|r| r.mapping.tunnel_id == target.tunnel_id),
        "映射仍在列表中，请刷新核对"
    );
    let confirmed =
        result.is_ok_and(|v| v["event"] == "tunnel_closed" && v["tunnel_id"] == target.tunnel_id);
    Ok(json!({"ok":true,"absent":true,"acknowledged":confirmed}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row() -> Value {
        json!({"ok":true,"event":"tunnel_list","tunnels":[{"owner":"cli","owner_pid":42,
 "state":"active","tunnel_id":"6ef68bab-3305-439e-bb8e-a0eca3165d60","device_id":"700010101",
 "local_host":"127.0.0.1","local_port":39180,"remote_host":"app.invalid","remote_port":8080,"private_stream":false,
 "secret":"hidden","active_connections":1}]})
    }
    #[test]
    fn mixed_desk_ids_preserve_mapping_ownership() -> Result<()> {
        let mut list = row();
        let entries = list["tunnels"].as_array_mut().unwrap();
        for (i, id) in ["Lab_9-A", "Lab_9-A@server.invalid", "Lab_9-A"]
            .into_iter()
            .enumerate()
        {
            let mut entry = entries[0].clone();
            entry["device_id"] = json!(id);
            entry["tunnel_id"] = json!(format!("6ef68bab-3305-439e-bb8e-a0eca3165d8{i}"));
            entry["local_port"] = json!(39181 + i);
            entries.push(entry);
        }
        entries[3]["private_stream"] = json!(true);
        entries[3]["local_port"] = json!(0);
        let rows = decode(list)?;
        assert!(recheck(&rows, &rows[0].mapping)?);
        assert_eq!(rows[1].mapping.device_id, "Lab_9-A");
        assert!(recheck(&rows, &rows[1].mapping)?);
        assert_eq!(rows[2].mapping.device_id, "Lab_9-A@…");
        assert!(rows[2].read_only);
        let mut target = rows[1].mapping.clone();
        target.device_id = "lab_9-a".into();
        assert!(recheck(&rows, &target).is_err());
        let mut shortened = rows[2].mapping.clone();
        shortened.device_id = "Lab_9-A".into();
        assert!(recheck(&rows, &shortened).is_err());
        assert!(recheck(&rows, &rows[3].mapping).is_err());
        Ok(())
    }
    #[test]
    fn desk_id_boundaries() {
        for id in [
            "1",
            "12345678901234567890123456789012",
            "A12345",
            "z123456789012345",
        ] {
            let mut list = row();
            list["tunnels"][0]["device_id"] = json!(id);
            assert!(decode(list).is_ok(), "{id}");
        }
        for id in [
            "A1234",
            "A1234567890123456",
            "1bcdef",
            "_abcde",
            "-abcde",
            "Ab.cd1",
            "Abcd中",
            "Abcdef/r",
            "Abcdef@host?key=x",
        ] {
            let mut list = row();
            list["tunnels"][0]["device_id"] = json!(id);
            assert!(decode(list).is_err(), "{id}");
        }
    }
    #[test]
    fn server_qualified_mappings_remain_distinct_and_read_only() -> Result<()> {
        let mut list = row();
        let rows = list["tunnels"].as_array_mut().unwrap();
        for (i, server) in ["a.invalid:21116", "b.invalid", "[::1]:21116", "[::1]"]
            .into_iter()
            .enumerate()
        {
            let mut entry = rows[0].clone();
            entry["device_id"] = json!(format!("700010101@{server}"));
            entry["tunnel_id"] = json!(format!("6ef68bab-3305-439e-bb8e-a0eca3165d7{i}"));
            rows.push(entry);
        }
        let mut rows = decode(list)?;
        assert_eq!(rows.len(), 5);
        let original = &rows[0].mapping;
        assert!(recheck(&rows, original)?);
        for row in &rows[1..] {
            assert_eq!(serde_json::to_value(row)?["read_only"], true);
            assert_eq!(row.mapping.device_id, "700010101@…");
            assert!(recheck(&rows, &row.mapping).is_err());
            let mut shortened = row.mapping.clone();
            shortened.device_id.clone_from(&original.device_id);
            assert!(recheck(&rows, &shortened).is_err());
        }
        let rendered = serde_json::to_string(&rows)?;
        assert!(!rendered.contains("a.invalid") && !rendered.contains("b.invalid"));
        assert!(!rendered.contains("21116") && !rendered.contains("hidden"));
        rows[1].mapping.tunnel_id = rows[0].mapping.tunnel_id.clone();
        assert!(recheck(&rows, &rows[0].mapping).is_err());
        Ok(())
    }
    #[test]
    fn stale_or_private_mapping_never_closed() -> Result<()> {
        let original = decode(row())?;
        let mut m = original[0].mapping.clone();
        assert!(recheck(&original, &m)?);
        assert!(!recheck(&[], &m)?);
        m.owner_pid = 5;
        assert!(recheck(&original, &m).is_err());
        m.local_port = 0;
        m.private_stream = true;
        assert!(recheck(&original, &m).is_err());
        assert!(!serde_json::to_string(&original)?.contains("hidden"));
        for (key, value) in [
            ("device_id", "-x"),
            ("device_id", "@a.invalid"),
            ("device_id", "1@"),
            ("device_id", "1@a?key=test"),
            ("device_id", "1@b@a"),
            ("device_id", "1@a:65536"),
            ("device_id", "1@a:0"),
            ("device_id", "1@-a"),
            ("device_id", "1@a b"),
            ("device_id", "1@a..b"),
            ("device_id", "123456789012345678901234567890123@a"),
            ("owner", "other"),
            ("local_host", "0.0.0.0"),
            ("tunnel_id", "--help"),
        ] {
            let mut v = row();
            v["tunnels"][0][key] = json!(value);
            assert!(decode(v).is_err())
        }
        Ok(())
    }
}
