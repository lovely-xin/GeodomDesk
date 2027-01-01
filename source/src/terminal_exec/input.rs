use super::MAX_SCRIPT;
use hbb_common::{anyhow::Context, bail, ResultType};
use std::io::Read;

pub(super) fn read_script(path: &str, stdin: bool) -> ResultType<Vec<u8>> {
    let input: Box<dyn Read> = if path == "-" {
        if !stdin {
            bail!("Session script_file cannot read stdin; send script text or a local file path");
        }
        Box::new(std::io::stdin())
    } else {
        let metadata =
            std::fs::metadata(path).with_context(|| format!("Cannot inspect script: {path}"))?;
        if !metadata.is_file() {
            bail!("Script path must be a regular file; pipe to exec --script -, or send script text in session");
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // A path can change after metadata inspection; opening a FIFO must not block.
            options.custom_flags(hbb_common::libc::O_NONBLOCK);
        }
        let file = options
            .open(path)
            .with_context(|| format!("Cannot open script: {path}"))?;
        if !file.metadata()?.is_file() {
            bail!("Script path must be a regular file");
        }
        Box::new(file)
    };
    let mut script = Vec::new();
    input.take(MAX_SCRIPT as u64 + 1).read_to_end(&mut script)?;
    if script.len() > MAX_SCRIPT {
        bail!("Script exceeds {MAX_SCRIPT} bytes");
    }
    Ok(script)
}

pub(super) const VALUE_FLAGS: &[&str] = &[
    "--id",
    "--shell",
    "--script",
    "--command",
    "--transport",
    "--ssh-user",
    "--ssh-host",
    "--ssh-port",
    "--ssh-identity",
    "--ssh-known-hosts",
    #[cfg(feature = "embedded-ssh")]
    "--ssh-host-fingerprint",
    "--local-port",
    "--remote-port",
    "--remote-host",
    "--connect-timeout",
    "--timeout",
    "--account-user",
    "--admin-user",
    "--prelogin-user",
    "--expect-platform",
    "--expect-hostname",
    "--tunnel-id",
];

pub(super) fn takes_value(flag: &str) -> bool {
    VALUE_FLAGS.contains(&flag)
}

// Keep parsing and JSON error routing in sync. A missing argument must
// not consume the next switch. Keep the command and SSH host assertions
// verbatim, including text that looks like a flag.
fn separate_value(flag: &str, value: &str) -> bool {
    matches!(flag, "--command" | "--ssh-host" | "--ssh-host-fingerprint")
        || !(value.trim_start().starts_with("--") || value.trim() == "-h")
}

pub(super) fn take_value(
    flag: &str,
    inline: Option<String>,
    args: &mut impl Iterator<Item = String>,
) -> ResultType<String> {
    inline
        .or_else(|| args.next().filter(|value| separate_value(flag, value)))
        .with_context(|| format!("Missing value for {flag}"))
}

pub(super) fn wants_json(args: &[String]) -> bool {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        let flag = arg.split_once('=').map_or(arg, |(name, _)| name);
        if flag == "--json"
            || (flag == "--pretty"
                && args.first().is_some_and(|arg| arg == "account")
                && matches!(args.get(1).map(String::as_str), Some("status" | "whoami")))
        {
            return true;
        }
        if !arg.contains('=')
            && takes_value(flag)
            && args.get(index + 1).is_some_and(|v| separate_value(flag, v))
        {
            index += 2;
        } else {
            index += 1;
        }
    }
    false
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn regression_nonregular_script_is_rejected_without_waiting_for_a_writer() {
        use std::{io::Write, sync::mpsc, time::Duration};
        let path = std::env::temp_dir().join(format!("geodomdesk-fifo-{}", uuid::Uuid::new_v4()));
        assert!(std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success());
        let (tx, rx) = mpsc::channel();
        let source = path.clone();
        let reader = std::thread::spawn(move || {
            tx.send(read_script(&source.to_string_lossy(), false))
                .unwrap()
        });
        let mut result = rx.recv_timeout(Duration::from_secs(2));
        if matches!(result, Err(mpsc::RecvTimeoutError::Timeout)) {
            // Release an old blocking implementation so a regression fails without hanging CI.
            let mut writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            writer.write_all(b"printf SHOULD_NOT_BE_ACCEPTED").unwrap();
            drop(writer);
            result = rx.recv_timeout(Duration::from_secs(2));
        }
        reader.join().unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(
            result.unwrap().is_err(),
            "A FIFO must be refused, not read as a script"
        );
    }
}


#[cfg(test)]
mod json_flag_tests {
    use super::*;
    #[test]
    fn missing_typed_values_preserve_json_and_never_swallow_non_interactive() {
        for flag in [
            "--shell", "--script", "--transport", "--timeout", "--connect-timeout",
            "--local-port", "--remote-port", "--ssh-port", "--tunnel-id", "--id",
            "--expect-hostname", "--expect-platform", "--account-user", "--admin-user",
            "--prelogin-user", "--ssh-user", "--ssh-identity", "--ssh-known-hosts",
            "--remote-host", "--user", "--query",
        ] {
            assert!(wants_json(&["exec", flag, "--json"].map(str::to_owned)));
            let inline = format!("{flag}=--json");
            assert!(!wants_json(&["exec".to_owned(), inline]));
            assert_eq!(take_value(flag, Some("--json".into()), &mut std::iter::empty()).unwrap(), "--json");
            for next in ["--json", "--non-interactive", "-h"] {
                let mut rest = std::iter::once(next.to_owned());
                let error = take_value(flag, None, &mut rest).unwrap_err();
                assert_eq!(error.to_string(), format!("Missing value for {flag}"));
            }
        }
    }

    #[test]
    fn ssh_switches_preserve_json_failures_without_treating_script_text_as_flags() {
        for args in [
            vec!["--json", "--help"],
            vec!["exec", "--ask-ssh-password", "--json"],
            vec!["exec", "--id", "--json"],
            vec!["exec", "--ssh-strict-host-key", "--json"],
            vec!["exec", "--unknown-flag", "--json"],
            vec!["account", "status", "--pretty"],
            vec!["account", "whoami", "--pretty"],
        ] {
            assert!(wants_json(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()));
        }
        assert!(!wants_json(&["exec", "--id=--json"].map(str::to_owned)));
        assert!(!wants_json(&["exec","--command","--json"].into_iter().map(str::to_owned).collect::<Vec<_>>()));
        assert!(!wants_json(&["exec","--ssh-host","--json"].into_iter().map(str::to_owned).collect::<Vec<_>>()));
        #[cfg(feature = "embedded-ssh")]
        assert!(!wants_json(&["exec","--ssh-host-fingerprint","--json"].into_iter().map(str::to_owned).collect::<Vec<_>>()));
    }
}
