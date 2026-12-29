//! EXE updater. MSI packages retain the Windows Installer update path.
use super::acl::is_reparse_point as is_link;
use super::{
    get_custom_icon, get_directory_size_kb, get_install_info, get_process_executable_path,
    get_reg_msi_key, get_session_id_of_process, installer_handoff::directory, installer_shell,
    is_elevated, is_msi_installed, is_root, run_exe_direct, run_exe_in_session,
    validate_install_app_name, win_topmost_window, HKLM_PREFIX,
};
use hbb_common::{allow_err, bail, log, sysinfo::System, ResultType};
use std::{
    collections::BTreeSet,
    io,
    os::windows::process::CommandExt,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use winapi::shared::winerror::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE,
};
use windows_service::{
    service::{Service, ServiceAccess, ServiceState},
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};

mod files;

pub(crate) const UPDATE_CHILD_ARG: &str = "--update-child";

fn check_root(path: &Path) -> ResultType<()> {
    if !path.is_absolute() || directory::has_reparse_parent(path)? {
        bail!("Invalid update directory: {}", path.display());
    }
    Ok(())
}

fn service_uses_exe(command: &Path, expected: &str) -> bool {
    let value = command.to_string_lossy();
    let path = value
        .trim()
        .strip_suffix(" --service")
        .unwrap_or(value.trim());
    let path = path
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(path);
    Path::new(path)
        .as_os_str()
        .eq_ignore_ascii_case(Path::new(expected).as_os_str())
}

fn running_service(name: &str, expected: Option<&str>) -> ResultType<Option<Service>> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let mut access = ServiceAccess::QUERY_STATUS;
    if expected.is_some() {
        access |= ServiceAccess::QUERY_CONFIG;
    }
    let service = match manager.open_service(name, access) {
        Ok(service) => service,
        Err(windows_service::Error::Winapi(e))
            if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            if expected.is_some()
                && !super::config::is_outgoing_only()
                && super::Config::get_option("stop-service") != "Y"
            {
                bail!("The installed service is missing. Repair the installation before updating");
            }
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    if let Some(exe) = expected {
        if !service_uses_exe(&service.query_config()?.executable_path, exe) {
            bail!("The installed service points to a different application");
        }
    }
    match service.query_status()?.current_state {
        ServiceState::Running => Ok(Some(manager.open_service(
            name,
            ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP,
        )?)),
        ServiceState::Stopped => Ok(None),
        state => bail!("Cannot update while service is {state:?}"),
    }
}

// The SCM can acknowledge the request before the service reaches its new state.
fn set_running(service: Option<&Service>, running: bool) -> ResultType<()> {
    let Some(service) = service else {
        return Ok(());
    };
    transition(
        running,
        || Ok(service.query_status()?.current_state),
        || {
            let (result, already) = if running {
                (service.start::<&str>(&[]), ERROR_SERVICE_ALREADY_RUNNING)
            } else {
                (service.stop().map(|_| ()), ERROR_SERVICE_NOT_ACTIVE)
            };
            match result {
                Ok(()) => Ok(()),
                Err(windows_service::Error::Winapi(e))
                    if e.raw_os_error() == Some(already as i32) =>
                {
                    Ok(())
                }
                Err(e) => Err(e.into()),
            }
        },
    )
}

fn transition(
    running: bool,
    mut status: impl FnMut() -> ResultType<ServiceState>,
    mut request: impl FnMut() -> ResultType<()>,
) -> ResultType<()> {
    let goal = if running {
        ServiceState::Running
    } else {
        ServiceState::Stopped
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut requested = false;
    loop {
        let state = status()?;
        if state == goal {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("Service is still {state:?}, expected {goal:?}");
        }
        match state {
            ServiceState::StartPending | ServiceState::StopPending => {}
            // Older services acknowledge STOP without publishing STOP_PENDING.
            ServiceState::Running if requested && !running => {}
            ServiceState::Running | ServiceState::Stopped if !requested => {
                request()?;
                requested = true;
            }
            _ => bail!("Service entered {state:?}, expected {goal:?}"),
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn installed_process(pid: u32, exe: &str) -> bool {
    pid != std::process::id()
        && get_process_executable_path(pid).is_ok_and(|p| {
            p.as_os_str()
                .eq_ignore_ascii_case(Path::new(exe).as_os_str())
        })
}

fn sessions(name: &str, exe: &str, args: &[&str]) -> BTreeSet<u32> {
    crate::platform::get_pids_of_process_with_args(name, args)
        .into_iter()
        .map(|pid| pid.as_u32())
        .filter(|&pid| installed_process(pid, exe))
        .filter_map(get_session_id_of_process)
        .filter(|&id| id != 0)
        .collect()
}

fn close_installed_windows(name: &str, exe: &str) -> ResultType<()> {
    let mut system = System::new();
    system.refresh_processes();
    let mut closing = Vec::new();
    let taskkill = installer_shell::get_system_executable("taskkill.exe")?;
    for p in system.processes().values() {
        let pid = p.pid().as_u32();
        if p.name().eq_ignore_ascii_case(name) && installed_process(pid, exe) {
            // Do not close another portable copy or the independent CLI.
            let status = Command::new(&taskkill)
                .args([
                    "/F",
                    "/PID",
                    &pid.to_string(),
                    "/FI",
                    &format!("IMAGENAME eq {name}"),
                ])
                .creation_flags(winapi::um::winbase::CREATE_NO_WINDOW)
                .status()?;
            if !status.success() && installed_process(pid, exe) {
                bail!("Could not close the installed application (PID {pid})");
            }
            closing.push(pid);
        }
    }
    drop(system);
    let until = Instant::now() + Duration::from_secs(5);
    while closing.iter().any(|&pid| installed_process(pid, exe)) {
        if Instant::now() >= until {
            bail!("Installed application is still running");
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn restore_windows(name: &str, exe: &str, previous: BTreeSet<u32>, args: Vec<&str>) {
    if previous.is_empty() {
        return;
    }
    if args.is_empty() && super::is_self_service_running() {
        // SCM readiness precedes the per-session server. Opening the UI too
        // early makes it claim the main pipe and exit during server takeover.
        // This is a readiness hint only. The UI authenticates its own IPC.
        let pipe = super::wide_string(&hbb_common::config::Config::ipc_path(""));
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if unsafe {
                windows::Win32::System::Pipes::WaitNamedPipeW(
                    windows::core::PCWSTR(pipe.as_ptr()),
                    100,
                )
            }
            .as_bool()
            {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    let active = sessions(name, exe, &args);
    let system = is_root();
    for &id in previous.difference(&active) {
        if system {
            allow_err!(run_exe_in_session(exe, args.clone(), id, true));
        } else if super::get_current_process_session_id() == Some(id) {
            // A non-SYSTEM launcher can only restore its own interactive session.
            allow_err!(run_exe_direct(exe, args.clone(), args.is_empty()));
            break;
        }
    }
}

fn record_version(
    subkey: &str,
    msi_key: Option<&str>,
    msi: bool,
    exe: &str,
    size: u64,
) -> io::Result<()> {
    let open = |key: &str| {
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .create_subkey(key.strip_prefix(HKLM_PREFIX).unwrap_or(key))
            .map(|(key, _)| key)
    };
    let key = open(subkey)?;
    let version = crate::VERSION.replace('-', ".");
    if !msi {
        // Legacy EXE installers did not always write this marker.
        key.set_value(super::REG_NAME_WINDOWS_INSTALLER, &0u32)?;
        key.set_value(
            "DisplayIcon",
            &get_custom_icon("", exe).unwrap_or_else(|| exe.to_owned()),
        )?;
    }
    key.set_value("BuildDate", &crate::BUILD_DATE)?;
    for (field, part) in ["VersionMajor", "VersionMinor", "VersionBuild"]
        .into_iter()
        .zip(version.split('.'))
    {
        if let Ok(number) = part.parse::<u32>() {
            key.set_value(field, &number)?;
        }
    }
    key.set_value("EstimatedSize", &u32::try_from(size).unwrap_or(u32::MAX))?;
    key.set_value("Version", &version)?;
    key.set_value("DisplayVersion", &version)?;
    if let Some(key) = msi_key {
        open(key)?.set_value("DisplayVersion", &version)?;
    }
    Ok(())
}

pub fn update_me(debug: bool) -> ResultType<()> {
    replace(debug, None)
}

pub(super) struct Reinstall<'a> {
    pub(super) exe: &'a str,
    pub(super) printer: Option<bool>,
    pub(super) firewall: Option<bool>,
}

impl Reinstall<'_> {
    pub(super) fn run(self, debug: bool) -> ResultType<()> {
        replace(debug, Some(self))
    }

    pub(super) fn parameters(&self) -> String {
        let mut args = format!("--silent-install {UPDATE_CHILD_ARG}");
        if let Some(enable) = self.printer {
            args.push_str(if enable { " printer=1" } else { " printer=0" });
        }
        if let Some(enable) = self.firewall {
            args.push_str(if enable {
                " FIREWALLRULES=1"
            } else {
                " FIREWALLRULES=0"
            });
        }
        format!("{args} \"{}\"", self.exe)
    }
}

fn replace(debug: bool, reinstall: Option<Reinstall<'_>>) -> ResultType<()> {
    let app = crate::get_app_name();
    validate_install_app_name(&app)?;
    let source = std::env::current_exe()?;
    let (subkey, path, _, exe) = get_install_info();
    if !Path::new(&exe).is_file() {
        bail!("{app} is not installed");
    }
    if reinstall.as_ref().is_some_and(|request| request.exe != exe) {
        bail!("The installation changed during the update");
    }
    let child = std::env::args_os().any(|arg| arg == UPDATE_CHILD_ARG);
    let name = format!("{app}.exe");
    // Keep the original user's desktop and token across a manual UAC prompt.
    if !is_root() && !is_elevated(None)? {
        if child {
            bail!("Administrator permission required for update");
        }
        let main = sessions(&name, &exe, &[]);
        let tray = sessions(&name, &exe, &["--tray"]);
        let params = match &reinstall {
            Some(request) => request.parameters(),
            None => format!("--update {UPDATE_CHILD_ARG}"),
        };
        let code = installer_shell::launch_elevated(&source, &params, debug)?.wait()?;
        if !Path::new(&path).join(".geodomdesk-update").try_exists()? {
            restore_windows(&name, &exe, tray, vec!["--tray"]);
            restore_windows(&name, &exe, main, vec![]);
        }
        if code != 0 {
            bail!("Installer returned {code}");
        }
        return Ok(());
    }

    let is_msi = is_msi_installed()?;
    if is_msi && (reinstall.is_some() || !crate::is_custom_client()) {
        bail!("Cannot install the EXE package over an existing MSI installation");
    }
    let reg_msi_key = is_msi.then(|| get_reg_msi_key(&subkey)).transpose()?;
    // GeodomDesk uses a shared signed driver. An update leaves the queue,
    // its settings and pending jobs intact unless a reinstall requests a change.
    let refresh_printer = reinstall.is_none()
        && app != "GeodomDesk"
        && remote_printer::is_rd_printer_installed(&app).unwrap_or(false);
    if !directory::supports_acls(Path::new(&path))? {
        bail!("The installation volume cannot protect update backups");
    }
    let mut payload = files::Payload::stage(
        &source,
        Path::new(&exe),
        Some((
            Path::new(win_topmost_window::ORIGIN_PROCESS_EXE),
            win_topmost_window::INJECTED_PROCESS_EXE,
        )),
        is_msi,
        directory::create,
    )?;

    let original_windows = (!child).then(|| {
        (
            sessions(&name, &exe, &[]),
            sessions(&name, &exe, &["--tray"]),
        )
    });
    let service = running_service(&app, reinstall.as_ref().map(|request| request.exe))?;
    let stop = || set_running(service.as_ref(), false);
    let start = || set_running(service.as_ref(), true);
    if let Err(e) = stop() {
        allow_err!(start());
        return Err(e.context("Cannot stop service for update"));
    }
    let result = match close_installed_windows(&name, &exe) {
        Ok(()) => payload.apply(start, stop),
        Err(e) => {
            allow_err!(start());
            Err(e)
        }
    };
    let can_launch = payload.can_launch();
    drop(payload);
    if result.is_ok() {
        if let Err(e) = record_version(
            &subkey,
            reg_msi_key.as_deref(),
            is_msi,
            &exe,
            get_directory_size_kb(&path),
        ) {
            log::warn!("Cannot update installed version in Windows: {e}");
        }
        if refresh_printer {
            if let Err(e) = super::set_remote_printer(&app, true) {
                log::warn!("Printer refresh failed: {e}");
            }
        }
    }
    if let Some((main, tray)) = original_windows.filter(|_| can_launch) {
        restore_windows(&name, &exe, tray, vec!["--tray"]);
        restore_windows(&name, &exe, main, vec![]);
    }
    result?;
    if let Some(request) = reinstall {
        super::apply_install_choices(&app, &exe, request.printer, request.firewall)?;
    }
    log::info!("Update completed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reinstall_keeps_the_registered_service_and_explicit_choices() {
        let exe = r"C:\Program Files\R&D\GeodomDesk.exe";
        assert!(service_uses_exe(
            Path::new(r#""C:\Program Files\R&D\GEODOMDESK.exe" --service"#),
            exe
        ));
        assert!(!service_uses_exe(
            Path::new(r#""D:\GeodomDesk.exe" --service"#),
            exe
        ));
        assert!(!service_uses_exe(
            Path::new(&format!("{exe}.old --service")),
            exe
        ));
        let mut request = Reinstall {
            exe,
            printer: None,
            firewall: None,
        };
        assert_eq!(
            request.parameters(),
            format!("--silent-install --update-child \"{exe}\"")
        );
        request.printer = Some(false);
        request.firewall = Some(true);
        assert_eq!(
            request.parameters(),
            format!("--silent-install --update-child printer=0 FIREWALLRULES=1 \"{exe}\"")
        );
    }

    #[test]
    fn legacy_stop_can_stay_running_until_cleanup_finishes() {
        use ServiceState::*;
        let mut states = [Running, Running, Stopped].into_iter();
        let mut stops = 0;
        transition(
            false,
            || Ok(states.next().unwrap()),
            || {
                stops += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(stops, 1);
        assert!(states.next().is_none());
    }

    #[test]
    fn failed_start_is_not_reissued_before_rollback() {
        use ServiceState::*;
        let mut states = [Stopped, StartPending, Stopped].into_iter();
        let mut starts = 0;
        assert!(transition(
            true,
            || Ok(states.next().unwrap()),
            || {
                starts += 1;
                Ok(())
            }
        )
        .is_err());
        assert_eq!(starts, 1);
        assert!(states.next().is_none());
    }
}
