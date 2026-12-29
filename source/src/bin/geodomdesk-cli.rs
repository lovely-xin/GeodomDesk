#[cfg(not(feature = "embedded-ssh"))]
#[path = "geodomdesk_cli/launcher.rs"]
mod launcher;

#[cfg(not(feature = "embedded-ssh"))]
fn main() {
    launcher::main()
}

#[cfg(all(feature = "embedded-ssh", any(windows, target_os = "linux")))]
fn main() -> std::process::ExitCode {
    match librustdesk::terminal_exec::run_standalone_cli() {
        Ok(code) if (0..=255).contains(&code) => std::process::ExitCode::from(code as u8),
        Ok(_) => std::process::ExitCode::FAILURE,
        Err(error) => {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "geodomdesk-cli: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(all(feature = "embedded-ssh", not(any(windows, target_os = "linux"))))]
fn main() -> std::process::ExitCode {
    eprintln!("GeodomDesk CLI requires Windows or Linux");
    std::process::ExitCode::FAILURE
}
