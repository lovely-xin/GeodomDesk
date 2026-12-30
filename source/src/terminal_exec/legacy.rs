//! One-shot commands for peers that expose only an interactive terminal.
use super::{cli, MAX_OUTPUT};
use base::message_proto::{
    terminal_response::Union, CloseTerminal, ExecShell, OpenTerminal, TerminalAction, TerminalData,
    TerminalExecRequest, TerminalExecResult,
};
use hbb_common::{
    anyhow::Context, bail, sodiumoxide::crypto::hash::sha256, tokio, ResultType, Stream,
};
use std::{time::Duration, vec};

const LINE_BYTES: usize = 1024;
const BATCH_LINES: usize = 16;
const WINDOWS_BOOTSTRAP_BATCH_LINES: usize = 8;
const WINDOWS_POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
const PREPARE_TIMEOUT: Duration = Duration::from_secs(15);

fn input_line_bytes(platform: &str) -> usize {
    if platform == "Windows" {
        // Older Windows consoles truncate ReadLine input at 254 characters.
        192
    } else {
        LINE_BYTES
    }
}

fn compact_powershell(script: &str) -> String {
    let mut out = String::with_capacity(script.len());
    for line in script.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(trimmed);
    }
    out
}

fn encode_powershell(script: &str) -> String {
    let compacted = compact_powershell(script);
    crate::encode64(
        compacted
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

fn command(
    platform: &str,
    request: &TerminalExecRequest,
    marker: &str,
) -> ResultType<(String, String)> {
    let shell = request.shell.enum_value().ok().context("Unknown shell")?;
    let script = request
        .script
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&request.script);
    if script.contains(&0) {
        bail!("Legacy terminal scripts cannot contain NUL bytes");
    }
    let encoded = crate::encode64(script);
    let (template, payload) = match (platform, shell) {
        ("Linux", ExecShell::BASH) => (include_str!("legacy_bootstrap.sh"), encoded),
        ("Windows", ExecShell::WINDOWS_POWERSHELL | ExecShell::POWERSHELL_CORE) => (
            include_str!("legacy_bootstrap.ps1"),
            format!(
                "{}:{encoded}",
                encode_powershell(include_str!("exec_bootstrap.ps1"))
            ),
        ),
        _ => bail!("Requested shell is unavailable on this legacy {platform} device"),
    };
    let bootstrap = template
        .replace("__MARKER__", marker)
        .replace(
            "__DIGEST__",
            &hex::encode(sha256::hash(payload.as_bytes()).0),
        )
        .replace(
            "__LINES__",
            &payload
                .len()
                .div_ceil(input_line_bytes(platform))
                .to_string(),
        )
        .replace("__BATCH__", &BATCH_LINES.to_string())
        .replace(
            "__CORE__",
            if shell == ExecShell::POWERSHELL_CORE {
                "$true"
            } else {
                "$false"
            },
        );
    Ok((bootstrap, payload))
}

fn bash_launcher(bootstrap: &str) -> String {
    format!(
        "env -u BASH_ENV -u ENV -u SHELLOPTS -u BASHOPTS bash --noprofile --norc -c 'eval \"$(printf %s {} | base64 -d)\"'",
        crate::encode64(bootstrap)
    )
}

struct WindowsBootstrap {
    loader: String,
    upload: String,
    encoded: String,
    verify: String,
}

fn windows_bootstrap(bootstrap: &str, marker: &str) -> WindowsBootstrap {
    // Split the marker so echoed input cannot contain a complete protocol record.
    let (prefix, suffix) = marker.split_at(2);
    let encoded = crate::encode64(bootstrap);
    let lines = encoded.len().div_ceil(input_line_bytes("Windows"));
    let batch = WINDOWS_BOOTSTRAP_BATCH_LINES;
    let digest = crate::encode64(sha256::hash(bootstrap.as_bytes()).0);
    WindowsBootstrap {
        loader: format!(
            "[Console]::WriteLine();[Console]::WriteLine('{prefix}'+'{suffix}:LOADER');iex([Console]::ReadLine())"
        ),
        upload: format!(
            "$b='';1..{lines}|%{{$b+=[Console]::ReadLine();if($_%{batch} -eq 0){{[Console]::WriteLine();[Console]::WriteLine('{prefix}'+'{suffix}:LOADACK')}}}};iex([Console]::ReadLine())"
        ),
        encoded,
        verify: format!(
            "$s=[Convert]::FromBase64String($b);if([Convert]::ToBase64String([Security.Cryptography.SHA256]::Create().ComputeHash($s)) -ne '{digest}'){{exit 1}};iex([Text.Encoding]::UTF8.GetString($s))"
        ),
    }
}

fn terminal_lines(data: &[u8], width: usize) -> Vec<u8> {
    let mut input = Vec::with_capacity(data.len() + data.len().div_ceil(width));
    for line in data.chunks(width) {
        input.extend_from_slice(line);
        input.push(b'\r');
    }
    input
}

async fn send_input(stream: &mut Stream, terminal_id: i32, data: Vec<u8>) -> ResultType<()> {
    let mut action = TerminalAction::new();
    action.set_data(TerminalData {
        terminal_id,
        data: data.into(),
        ..Default::default()
    });
    cli::send_terminal_action(stream, action).await
}

pub(super) async fn exchange(
    stream: &mut Stream,
    platform: &str,
    request: TerminalExecRequest,
    terminal_id: i32,
) -> ResultType<TerminalExecResult> {
    let marker = format!("GD{}", uuid::Uuid::new_v4().simple());
    let (bootstrap, payload) = command(platform, &request, &marker)
        .map_err(|error| super::stage::wrap(error, "prepare", "not_started"))?;
    let line_bytes = input_line_bytes(platform);
    let mut terminal = Transcript {
        terminal_id,
        windows_console: platform == "Windows",
        ..Default::default()
    };
    let result: ResultType<TerminalExecResult> = async {
        let mut preparing = "opening legacy terminal";
        tokio::time::timeout(PREPARE_TIMEOUT, async {
            let mut open = TerminalAction::new();
            open.set_open(OpenTerminal {
                terminal_id,
                rows: 24,
                cols: 160,
                ..Default::default()
            });
            cli::send_terminal_action(stream, open).await?;
            loop {
                match cli::receive_terminal_response(stream).await?.union {
                    Some(Union::Opened(opened)) if opened.terminal_id == terminal_id => {
                        if !opened.success {
                            bail!("Cannot open legacy terminal: {}", opened.message);
                        }
                        break;
                    }
                    Some(Union::Error(error)) => bail!("{}", error.message),
                    _ => {}
                }
            }
            if platform == "Linux" {
                preparing = "disabling legacy terminal echo";
                // Old PTY services drop output when echoed input fills their bounded queue.
                send_input(
                    stream,
                    terminal_id,
                    b"stty -echo && echo && echo GDINIT\r".to_vec(),
                )
                .await?;
                terminal.until(stream, "GDINIT", "", None).await?;
                preparing = "starting legacy Bash bootstrap";
                let launcher = bash_launcher(&bootstrap);
                send_input(stream, terminal_id, format!("{launcher}\r").into_bytes()).await?;
            } else {
                preparing = "starting legacy Windows loader";
                let loader = windows_bootstrap(&bootstrap, &marker);
                let launcher = format!(
                    "{WINDOWS_POWERSHELL} -NoLogo -NoProfile -NonInteractive -Command \"{}\"\r",
                    loader.loader
                );
                send_input(stream, terminal_id, launcher.into_bytes()).await?;
                terminal.until(stream, &marker, ":LOADER", None).await?;

                preparing = "uploading legacy Windows bootstrap";
                send_input(
                    stream,
                    terminal_id,
                    format!("{}\r", loader.upload).into_bytes(),
                )
                .await?;
                for batch in loader
                    .encoded
                    .as_bytes()
                    .chunks(line_bytes * WINDOWS_BOOTSTRAP_BATCH_LINES)
                {
                    send_input(stream, terminal_id, terminal_lines(batch, line_bytes)).await?;
                    if batch.len() > line_bytes * (WINDOWS_BOOTSTRAP_BATCH_LINES - 1) {
                        terminal.until(stream, &marker, ":LOADACK", None).await?;
                    }
                }
                preparing = "starting legacy Windows bootstrap";
                send_input(
                    stream,
                    terminal_id,
                    format!("{}\r", loader.verify).into_bytes(),
                )
                .await?;
            }
            terminal.until(stream, &marker, ":READY", None).await?;
            Ok::<(), hbb_common::anyhow::Error>(())
        })
        .await
        .with_context(|| format!("Timed out {preparing}"))
        .and_then(|result| result)
        .map_err(|error| super::stage::wrap(error, "prepare", "not_started"))?;

        for batch in payload.as_bytes().chunks(line_bytes * BATCH_LINES) {
            tokio::time::timeout(PREPARE_TIMEOUT, async {
                send_input(stream, terminal_id, terminal_lines(batch, line_bytes)).await?;
                if batch.len() > line_bytes * (BATCH_LINES - 1) {
                    terminal.until(stream, &marker, ":ACK", None).await?;
                }
                Ok::<(), hbb_common::anyhow::Error>(())
            })
            .await
            .context("Timed out uploading legacy script")
            .and_then(|result| result)
            .map_err(|error| super::stage::wrap(error, "upload", "unknown"))?;
        }
        tokio::time::timeout(
            PREPARE_TIMEOUT,
            terminal.until(stream, &marker, ":START", None),
        )
        .await
        .context("Timed out starting legacy command")
        .and_then(|result| result)
        .map_err(|error| super::stage::wrap(error, "start", "unknown"))?;

        tokio::time::timeout(Duration::from_secs(request.timeout_seconds.into()), async {
            let mut output = Vec::new();
            let status = terminal
                .until(stream, &marker, ":END:", Some(&mut output))
                .await?;
            let exit_code = std::str::from_utf8(&status)?
                .parse::<i32>()
                .context("Invalid legacy command exit code")?;
            Ok(TerminalExecResult {
                stdout: output.into(),
                exit_code,
                ..Default::default()
            })
        })
        .await
        .context("Timed out waiting for legacy command result")
        .and_then(|result| result)
        .map_err(|error| super::stage::wrap(error, "execution", "unknown"))
    }
    .await;
    let mut close = TerminalAction::new();
    close.set_close(CloseTerminal {
        terminal_id,
        ..Default::default()
    });
    let closed = tokio::time::timeout(
        Duration::from_secs(1),
        cli::send_terminal_action(stream, close),
    )
    .await
    .context("Timed out closing legacy terminal")
    .and_then(|result| result);
    let result = result?;
    // A cleanup failure must not erase an already received execution outcome.
    if let Err(error) = closed {
        super::output::notice(format_args!("Command completed; could not close legacy terminal: {error:#}"));
    }
    Ok(result)
}

#[derive(Default)]
struct Transcript {
    terminal_id: i32,
    windows_console: bool,
    frame: vec::IntoIter<u8>,
    escape: Escape,
}

impl Transcript {
    async fn line(&mut self, stream: &mut Stream) -> ResultType<Vec<u8>> {
        let mut line = Vec::new();
        loop {
            for byte in self.frame.by_ref() {
                if let Some(byte) = self.escape.text(byte) {
                    if byte == b'\n' {
                        if line.last() == Some(&b'\r') {
                            line.pop();
                        }
                        return Ok(line);
                    }
                    if line.len() == MAX_OUTPUT {
                        bail!("Legacy terminal output exceeded {MAX_OUTPUT} bytes");
                    }
                    line.push(byte);
                }
            }
            match cli::receive_terminal_response(stream).await?.union {
                Some(Union::Data(data)) if data.terminal_id == self.terminal_id => {
                    let bytes = if data.compressed {
                        zstd::bulk::decompress(&data.data, MAX_OUTPUT)
                            .context("Invalid compressed legacy terminal output")?
                    } else {
                        data.data.to_vec()
                    };
                    self.frame = bytes.into_iter();
                }
                Some(Union::Closed(closed)) if closed.terminal_id == self.terminal_id => {
                    bail!("Legacy terminal closed before reporting the command result");
                }
                Some(Union::Error(error)) => bail!("{}", error.message),
                _ => {}
            }
        }
    }

    async fn until(
        &mut self,
        stream: &mut Stream,
        marker: &str,
        event: &str,
        mut output: Option<&mut Vec<u8>>,
    ) -> ResultType<Vec<u8>> {
        let mut size = 0;
        loop {
            let line = self.line(stream).await?;
            // Older Windows consoles leave repaint residue around the protocol record.
            let line = if self.windows_console {
                line.windows(marker.len())
                    .position(|part| part == marker.as_bytes())
                    .map(|start| {
                        let record = &line[start..];
                        let end = record.iter().rposition(|byte| !byte.is_ascii_whitespace());
                        &record[..end.map_or(0, |index| index + 1)]
                    })
                    .unwrap_or(&line)
            } else {
                &line
            };
            if let Some(record) = line.strip_prefix(marker.as_bytes()) {
                if let Some(error) = record.strip_prefix(b":ERROR:") {
                    bail!("{}", String::from_utf8_lossy(error));
                }
                if let Some(value) = record.strip_prefix(event.as_bytes()) {
                    if event == ":END:" || value.is_empty() {
                        return Ok(value.to_vec());
                    }
                }
                if record == b":WINDOW" {
                    size = 0;
                    send_input(stream, self.terminal_id, b"GDOUTPUT\r".to_vec()).await?;
                    continue;
                }
                if let (Some(encoded), Some(output)) =
                    (record.strip_prefix(b":DATA:"), output.as_deref_mut())
                {
                    let data = crate::decode64(encoded).context("Invalid legacy command output")?;
                    if output.len() + data.len() > MAX_OUTPUT {
                        bail!("Legacy terminal output exceeded {MAX_OUTPUT} bytes");
                    }
                    output.extend_from_slice(&data);
                    size = 0;
                    continue;
                }
            }
            size += line.len() + 1;
            if size > MAX_OUTPUT + 1 {
                bail!("Legacy terminal output exceeded {MAX_OUTPUT} bytes");
            }
        }
    }
}

// ConPTY inserts terminal display controls between visible bytes.
#[derive(Clone, Copy, Default)]
enum Escape {
    #[default]
    Text,
    Start,
    Sequence,
    String,
    StringEnd,
}

impl Escape {
    fn text(&mut self, byte: u8) -> Option<u8> {
        use Escape::*;
        *self = match (*self, byte) {
            (Text, 0x1b) => Start,
            (Text, _) => return Some(byte),
            (Start, b'[' | 0x20..=0x2f) => Sequence,
            (Start, b']' | b'P' | b'X' | b'^' | b'_') => String,
            (Sequence, 0x20..=0x3f) => Sequence,
            (String, 0x07) | (StringEnd, b'\\') => Text,
            (String | StringEnd, 0x1b) => StringEnd,
            (String | StringEnd, _) => String,
            _ => Text,
        };
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    fn regression_strict_legacy_shell_initializes_its_output_window() {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let request = TerminalExecRequest {
            shell: ExecShell::BASH.into(),
            script: b"false; printf STRICT_OK; exit 7".to_vec().into(),
            timeout_seconds: 15,
            ..Default::default()
        };
        let (bootstrap, payload) = command("Linux", &request, "GDSTRICT").unwrap();
        let launcher = bash_launcher(&bootstrap);
        let mut child = Command::new("bash")
            .args(["--noprofile", "--norc", "-c", &launcher])
            .env("SHELLOPTS", "errexit:nounset:pipefail:posix")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{payload}\n").as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            String::from_utf8_lossy(&result.stdout).contains("GDSTRICT:END:7"),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[cfg(windows)]
    #[test]
    fn regression_legacy_windows_output_records_fit_terminal_width() {
        use std::{
            io::{BufRead, BufReader, Read, Write},
            process::{Command, Stdio},
        };
        let marker = format!("GD{}", uuid::Uuid::new_v4().simple());
        let request = TerminalExecRequest {
            shell: ExecShell::WINDOWS_POWERSHELL.into(),
            script: b"Write-Output ('W' * 1200)".to_vec().into(),
            timeout_seconds: 15,
            ..Default::default()
        };
        let (bootstrap, payload) = command("Windows", &request, &marker).unwrap();
        let loader = windows_bootstrap(&bootstrap, &marker);
        let mut child = Command::new(WINDOWS_POWERSHELL)
            .args(["-NoProfile", "-NonInteractive", "-Command", &loader.loader])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let data = payload
            .as_bytes()
            .chunks(input_line_bytes("Windows"))
            .flat_map(|chunk| chunk.iter().copied().chain(std::iter::once(b'\n')))
            .collect::<Vec<_>>();
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "{}", loader.upload).unwrap();
        for line in loader
            .encoded
            .as_bytes()
            .chunks(input_line_bytes("Windows"))
        {
            input.write_all(line).unwrap();
            input.write_all(b"\n").unwrap();
        }
        writeln!(input, "{}", loader.verify).unwrap();
        input.flush().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut output = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(stdout.read_line(&mut line).unwrap(), 0, "{output}");
            output.push_str(&line);
            if line.trim_end() == format!("{marker}:READY") {
                break;
            }
        }
        input.write_all(&data).unwrap();
        input.write_all(b"GDOUTPUT\n").unwrap();
        drop(input);
        stdout.read_to_string(&mut output).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(output.contains(&format!("{marker}:LOADER")));
        assert!(output.contains(&format!("{marker}:LOADACK")));
        assert!(output.contains(&format!("{marker}:READY")));
        let records = output
            .lines()
            .filter(|line| line.starts_with(&format!("{marker}:DATA:")))
            .collect::<Vec<_>>();
        assert!(
            !records.is_empty(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(
            records.iter().all(|line| line.len() <= 160),
            "A protocol record must fit the actual ConPTY width"
        );
        let received = records
            .iter()
            .flat_map(|line| crate::decode64(line.split_once(":DATA:").unwrap().1).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(received, format!("{}\n", "W".repeat(1200)).as_bytes());
        assert!(output.contains(&format!("{marker}:WINDOW")));
        assert!(output.contains(&format!("{marker}:END:0")));
    }

    #[test]
    fn regression_windows_upload_survives_legacy_console_line_limit() {
        let request = TerminalExecRequest {
            shell: ExecShell::WINDOWS_POWERSHELL.into(),
            script: vec![b'#'; super::super::MAX_SCRIPT].into(),
            timeout_seconds: 15,
            ..Default::default()
        };
        let marker = "GD0123456789abcdef0123456789abcdef";
        let (bootstrap, payload) = command("Windows", &request, marker).unwrap();
        let loader = windows_bootstrap(&bootstrap, marker);
        let launcher = format!(
            "{WINDOWS_POWERSHELL} -NoLogo -NoProfile -NonInteractive -Command \"{}\"",
            loader.loader
        );
        assert!(launcher.len() < 254 && loader.upload.len() < 254 && loader.verify.len() < 254);
        assert!(!launcher.contains(marker) && !loader.upload.contains(marker));
        assert_eq!(
            crate::decode64(&loader.encoded).unwrap(),
            bootstrap.as_bytes()
        );
        let received = payload
            .as_bytes()
            .chunks(input_line_bytes("Windows"))
            .flat_map(|line| line.iter().copied().take(254))
            .collect::<Vec<_>>();
        assert_eq!(sha256::hash(&received), sha256::hash(payload.as_bytes()));
    }

    const TERMINAL_ID: i32 = 1;
    use base::message_proto::{Message, TerminalResponse};
    use hbb_common::{sodiumoxide::crypto::secretbox, tcp::FramedStream};

    #[tokio::test]
    async fn legacy_windows_transcript_decodes_repainted_split_compressed_output() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (client, accepted) =
            tokio::join!(tokio::net::TcpStream::connect(endpoint), listener.accept());
        let (peer, address) = accepted.unwrap();
        let mut peer = Stream::Tcp(FramedStream::from(peer, address));
        let mut client = Stream::Tcp(FramedStream::from(client.unwrap(), endpoint));
        let key = secretbox::gen_key();
        peer.set_key(key.clone());
        client.set_key(key);
        let server = async {
            for raw in [
                "echoed script\r\n\x1b[",
                "1mGDtest:START\x1b[0m\r\n\rJJGDtest:DA",
                "TA:5L2g5aW9 \r\n\rWGDtest:END:7 \r\n",
            ] {
                let mut response = TerminalResponse::new();
                response.set_data(TerminalData {
                    terminal_id: TERMINAL_ID,
                    data: hbb_common::compress::compress(raw.as_bytes()).into(),
                    compressed: true,
                    ..Default::default()
                });
                let mut message = Message::new();
                message.set_terminal_response(response);
                peer.send(&message).await.unwrap();
            }
        };
        let controller = async {
            let mut terminal = Transcript {
                terminal_id: TERMINAL_ID,
                windows_console: true,
                ..Default::default()
            };
            terminal
                .until(&mut client, "GDtest", ":START", None)
                .await
                .unwrap();
            let mut output = Vec::new();
            let code = terminal
                .until(&mut client, "GDtest", ":END:", Some(&mut output))
                .await
                .unwrap();
            assert_eq!(output, "你好".as_bytes());
            assert_eq!(code, b"7");
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(server, controller);
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn legacy_slow_upload_and_consecutive_commands_reuse_the_stream() {
        use base::message_proto::{TerminalClosed, TerminalOpened};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (client, accepted) =
            tokio::join!(tokio::net::TcpStream::connect(endpoint), listener.accept());
        let (peer, address) = accepted.unwrap();
        let mut peer = Stream::Tcp(FramedStream::from(peer, address));
        let mut client = Stream::Tcp(FramedStream::from(client.unwrap(), endpoint));
        let key = secretbox::gen_key();
        peer.set_key(key.clone());
        client.set_key(key);
        let requests: Vec<_> = [
            vec![b'#'; super::super::MAX_SCRIPT],
            b"printf second".to_vec(),
        ]
        .into_iter()
        .map(|script| TerminalExecRequest {
            shell: ExecShell::BASH.into(),
            script: script.into(),
            timeout_seconds: 1,
            ..Default::default()
        })
        .collect();
        let server = async {
            for (index, request) in requests.iter().enumerate() {
                let id = index as i32 + 17;
                let Some(base::message_proto::message::Union::TerminalAction(mut action)) =
                    cli::receive(&mut peer).await.unwrap().union
                else {
                    panic!("Expected terminal open")
                };
                assert_eq!(action.take_open().terminal_id, id);
                let mut response = TerminalResponse::new();
                response.set_opened(TerminalOpened {
                    terminal_id: id,
                    success: true,
                    ..Default::default()
                });
                let mut message = Message::new();
                message.set_terminal_response(response);
                peer.send(&message).await.unwrap();
                let Some(base::message_proto::message::Union::TerminalAction(mut action)) =
                    cli::receive(&mut peer).await.unwrap().union
                else {
                    panic!("Expected bootstrap")
                };
                assert!(String::from_utf8(action.take_data().data.to_vec())
                    .unwrap()
                    .starts_with("stty -echo"));
                let mut initialized = TerminalResponse::new();
                initialized.set_data(TerminalData {
                    terminal_id: id,
                    data: b"\nGDINIT\n".to_vec().into(),
                    ..Default::default()
                });
                let mut initialized_message = Message::new();
                initialized_message.set_terminal_response(initialized);
                peer.send(&initialized_message).await.unwrap();
                let Some(base::message_proto::message::Union::TerminalAction(mut action)) =
                    cli::receive(&mut peer).await.unwrap().union
                else {
                    panic!("Expected bootstrap");
                };
                let launcher = String::from_utf8(action.take_data().data.to_vec()).unwrap();
                let encoded = launcher
                    .split("printf %s ")
                    .nth(1)
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap();
                let bootstrap = String::from_utf8(crate::decode64(encoded).unwrap()).unwrap();
                let marker = bootstrap
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("gd_marker=")
                    .unwrap();
                let send = |text: String| {
                    let mut response = TerminalResponse::new();
                    response.set_data(TerminalData {
                        terminal_id: id,
                        data: text.into_bytes().into(),
                        ..Default::default()
                    });
                    let mut message = Message::new();
                    message.set_terminal_response(response);
                    message
                };
                peer.send(&send(format!("{marker}:READY\n"))).await.unwrap();
                let (_, payload) = command("Linux", request, marker).unwrap();
                for batch in payload.as_bytes().chunks(LINE_BYTES * BATCH_LINES) {
                    let Some(base::message_proto::message::Union::TerminalAction(mut action)) =
                        cli::receive(&mut peer).await.unwrap().union
                    else {
                        panic!("Expected script batch")
                    };
                    let data = action.take_data();
                    assert_eq!(data.terminal_id, id);
                    assert_eq!(
                        data.data
                            .iter()
                            .copied()
                            .filter(|byte| *byte != b'\r')
                            .collect::<Vec<_>>(),
                        batch
                    );
                    if batch.len() > LINE_BYTES * (BATCH_LINES - 1) {
                        tokio::time::sleep(Duration::from_millis(1600)).await;
                        peer.send(&send(format!("{marker}:ACK\n"))).await.unwrap();
                    }
                }
                peer.send(&send(format!(
                    "{marker}:START\n{marker}:DATA:5L2g5aW9\n{marker}:END:7\n"
                )))
                .await
                .unwrap();
                let Some(base::message_proto::message::Union::TerminalAction(mut action)) =
                    cli::receive(&mut peer).await.unwrap().union
                else {
                    panic!("Expected terminal close")
                };
                assert_eq!(action.take_close().terminal_id, id);
                let mut response = TerminalResponse::new();
                response.set_closed(TerminalClosed {
                    terminal_id: id,
                    ..Default::default()
                });
                let mut message = Message::new();
                message.set_terminal_response(response);
                peer.send(&message).await.unwrap();
            }
        };
        let controller = async {
            for (index, request) in requests.iter().enumerate() {
                let result = exchange(&mut client, "Linux", request.clone(), index as i32 + 17)
                    .await
                    .unwrap();
                assert_eq!(result.stdout.as_ref(), "你好".as_bytes());
                assert_eq!(result.exit_code, 7);
            }
        };
        tokio::time::timeout(Duration::from_secs(25), async {
            tokio::join!(server, controller);
        })
        .await
        .unwrap();
    }
}
