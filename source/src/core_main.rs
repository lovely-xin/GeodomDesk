#[cfg(target_os = "windows")]
use crate::client::translate;
#[cfg(not(debug_assertions))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::platform::breakdown_callback;
use base::config::keys;
#[cfg(not(debug_assertions))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use base::platform::register_breakdown_handler;
use hbb_common::{config, log};
#[cfg(windows)]
use tauri_winrt_notification::{Duration, Sound, Toast};

#[macro_export]
macro_rules! my_println{
    ($($arg:tt)*) => {
        #[cfg(not(windows))]
        println!("{}", format_args!($($arg)*));
        #[cfg(windows)]
        crate::platform::message_box(
            &format!("{}", format_args!($($arg)*))
        );
    };
}

pub enum CoreMainAction {
    StartUi(Vec<String>),
    ExitFailure(hbb_common::anyhow::Error),
}

#[cfg(target_os = "macos")]
fn finish_macos_update(result: hbb_common::ResultType<()>) -> Option<CoreMainAction> {
    match result {
        Ok(()) => None,
        Err(err) => Some(CoreMainAction::ExitFailure(err)),
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn assign_device(args: &[String]) -> hbb_common::ResultType<()> {
    if config::Config::no_register_device() {
        hbb_common::bail!("Cannot assign an unregistrable device!");
    }
    if !crate::platform::is_installed() || !is_root() {
        hbb_common::bail!("Installation and administrative privileges required!");
    }
    let (header, mut body) = assignment_options(args)?;
    body["id"] = serde_json::json!(crate::ipc::get_id());
    body["uuid"] = serde_json::json!(crate::encode64(hbb_common::get_uuid()));
    let url = crate::ui_interface::get_api_server() + "/api/devices/cli";
    let (status, text) = crate::common::post_mutation_sync(&url, &body.to_string(), &header)?;
    println!("{}", assignment_response(status, &text)?);
    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn assignment_options(args: &[String]) -> hbb_common::ResultType<(String, serde_json::Value)> {
    const OPTIONS: &[&str] = &[
        "token",
        "user_name",
        "strategy_name",
        "address_book_name",
        "address_book_tag",
        "address_book_alias",
        "address_book_password",
        "address_book_note",
        "device_group_name",
        "note",
        "device_username",
        "device_name",
    ];
    let option = |s: &str| {
        let name = s.strip_prefix("--")?;
        OPTIONS.iter().copied().find(|&key| key == name)
    };
    let mut fields = std::collections::BTreeMap::new();
    let mut pairs = args.iter();
    while let Some(flag) = pairs.next() {
        let Some(name) = option(flag) else {
            hbb_common::bail!("Unknown --assign option");
        };
        let Some(value) = pairs.next().filter(|s| option(s).is_none()) else {
            hbb_common::bail!("Missing value for {flag}");
        };
        if fields.insert(name, value.as_str()).is_some() {
            hbb_common::bail!("Duplicate {flag}");
        }
    }
    let Some(token) = fields.remove("token") else {
        hbb_common::bail!("--token is required!");
    };
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        hbb_common::bail!("Invalid assignment token");
    }
    if !fields.contains_key("address_book_name") {
        fields.retain(|name, _| !name.starts_with("address_book_"));
    }
    if fields.is_empty() {
        hbb_common::bail!(
            "Specify --user_name, --strategy_name, --address_book_name, --device_group_name, \
             --note, --device_username or --device_name"
        );
    }
    Ok((format!("Authorization: Bearer {token}"), serde_json::json!(fields)))
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn assignment_response(status: u16, text: &str) -> hbb_common::ResultType<&str> {
    if !(200..300).contains(&status) {
        hbb_common::bail!("Device assignment failed (HTTP {status})");
    }
    Ok(if text.is_empty() { "Done!" } else { text })
}

/// shared by flutter and sciter main function
///
/// [Note]
/// If it returns [`None`], then the process will terminate, and flutter gui will not be started.
/// If it returns [`Some`], the action determines whether to start the UI or report failure.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn core_main() -> Option<CoreMainAction> {
    // Before global_init: with drm its is_x11() can read Config (allow-drm-capture), and Config
    // loads from a path named after the custom client's app name. global_init's first two steps
    // run first, for the custom client: its signature check uses libsodium, and the probe child
    // must not get past its dispatch. global_init repeats both.
    #[cfg(all(target_os = "linux", feature = "drm"))]
    {
        crate::common::init_sodium();
        crate::platform::linux::dispatch_wayland_display_probe();
        crate::load_custom_client();
    }
    if !crate::common::global_init() {
        return None;
    }
    #[cfg(not(all(target_os = "linux", feature = "drm")))]
    crate::load_custom_client();
    #[cfg(any(windows, target_os = "linux"))]
    if std::env::args().nth(1).as_deref() == Some("--terminal-exec-helper") {
        #[cfg(windows)]
        {
            let helper_args: Vec<String> = std::env::args().skip(2).collect();
            if let Err(error) = crate::terminal_exec::run_helper(&helper_args) {
                log::error!("Terminal exec helper failed: {error}");
            }
        }
        crate::common::global_clean();
        return None;
    }
    #[cfg(any(windows, target_os = "linux"))]
    if std::env::args().nth(1).as_deref() == Some("--terminal-cli") {
        let result = crate::terminal_exec::run_cli_process();
        crate::common::global_clean();
        std::process::exit(match result {
            Ok(code) => code,
            Err(error) => {
                eprintln!("geodomdesk-cli: {error:#}");
                1
            }
        });
    }
    #[cfg(windows)]
    if !crate::platform::windows::bootstrap() {
        // return None to terminate the process
        return None;
    }
    let mut args = Vec::new();
    let mut flutter_args = Vec::new();
    let mut _is_elevate = false;
    let mut _is_run_as_system = false;
    let mut _is_quick_support = false;
    let mut _is_flutter_invoke_new_connection = false;
    let mut no_server = false;
    let mut command_line = std::env::args();
    let arg_exe = command_line.next().unwrap_or_default();
    for arg in command_line.by_ref() {
        // Leave assignment values (including --connect or --noinstall) for
        // the assignment parser. The launcher must not act on them.
        if args.is_empty() && arg == "--assign" {
            args.push(arg);
            break;
        }
        #[cfg(feature = "flutter")]
        if [
            "--connect",
            "--play",
            "--file-transfer",
            "--view-camera",
            "--port-forward",
            "--terminal",
            "--terminal-admin",
            "--rdp",
        ]
        .contains(&arg.as_str())
        {
            _is_flutter_invoke_new_connection = true;
        }
        if arg == "--elevate" {
            _is_elevate = true;
        } else if arg == "--run-as-system" {
            _is_run_as_system = true;
        } else if arg == "--quick_support" {
            _is_quick_support = true;
        } else if arg == "--no-server" {
            no_server = true;
        } else {
            args.push(arg);
        }
    }
    #[cfg(target_os = "linux")]
    if args.is_empty() && crate::check_process("--server", false) {
        crate::tray::ensure_running();
    }
    // The Windows service runs as SYSTEM, so we cannot read its arguments.
    #[cfg(target_os = "windows")]
    if args.is_empty()
        && crate::platform::is_self_service_running()
        && crate::platform::is_cur_exe_the_installed()
        && !crate::check_process("--tray", true)
    {
        hbb_common::allow_err!(crate::run_me(vec!["--tray"]));
    }
    #[cfg(not(debug_assertions))]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    register_breakdown_handler(breakdown_callback);
    #[cfg(target_os = "linux")]
    #[cfg(feature = "flutter")]
    {
        let (k, v) = ("LIBGL_ALWAYS_SOFTWARE", "1");
        if config::option2bool(
            "allow-always-software-render",
            &config::Config::get_option("allow-always-software-render"),
        ) {
            std::env::set_var(k, v);
        } else {
            std::env::remove_var(k);
        }
    }
    #[cfg(windows)]
    if args.contains(&"--connect".to_string()) || args.contains(&"--view-camera".to_string()) {
        base::platform::windows::start_cpu_performance_monitor();
    }
    #[cfg(feature = "flutter")]
    if _is_flutter_invoke_new_connection {
        return core_main_invoke_new_connection(std::env::args()).map(CoreMainAction::StartUi);
    }
    let click_setup = cfg!(windows) && args.is_empty() && crate::common::is_setup(&arg_exe);
    if click_setup && !config::is_disable_installation() {
        args.push("--install".to_owned());
        flutter_args.push("--install".to_string());
    }
    if args.contains(&"--noinstall".to_string()) {
        args.clear();
    }
    // The portable wrapper injects `--install` when its name ends with `install.exe`,
    // including `no-install.exe`. Drop the argument instead of exiting so disabled
    // clients can continue running as portable applications.
    if config::is_disable_installation() {
        args.retain(|arg| arg != "--install");
        flutter_args.retain(|arg| arg != "--install");
    }
    if args.len() > 0 {
        if args[0] == "--version" {
            println!("{}", crate::VERSION);
            return None;
        } else if args[0] == "--build-date" {
            println!("{}", crate::BUILD_DATE);
            return None;
        }
    }
    #[cfg(windows)]
    {
        _is_quick_support |= !crate::platform::is_installed()
            && args.is_empty()
            && (is_quick_support_exe(&arg_exe)
                || config::LocalConfig::get_option("pre-elevate-service") == "Y"
                || (!click_setup && crate::platform::is_elevated(None).unwrap_or(false)));
        crate::portable_service::client::set_quick_support(_is_quick_support);
    }
    let mut log_name = "".to_owned();
    // Keep portable-service logs under a stable directory name.
    let has_portable_service_shmem_arg = args
        .iter()
        .any(|arg| arg.starts_with("--portable-service-shmem-name="));
    if has_portable_service_shmem_arg {
        log_name = "portable-service".to_owned();
    } else if args.len() > 0 && args[0].starts_with("--") {
        let name = args[0].replace("--", "");
        if !name.is_empty() {
            log_name = name;
        }
    }
    hbb_common::init_log(false, &log_name);

    // linux uni (url) go here.
    #[cfg(all(target_os = "linux", feature = "flutter"))]
    if args.len() > 0 && args[0].starts_with(&crate::get_uri_prefix()) {
        return try_send_by_dbus(args[0].clone()).map(CoreMainAction::StartUi);
    }

    #[cfg(windows)]
    if !crate::platform::is_installed()
        && args.is_empty()
        && _is_quick_support
        && !_is_elevate
        && !_is_run_as_system
    {
        use crate::portable_service::client;
        if let Err(e) = client::start_portable_service(client::StartPara::Direct) {
            log::error!("Failed to start portable service: {:?}", e);
        }
    }
    #[cfg(windows)]
    if !crate::platform::is_installed() && (_is_elevate || _is_run_as_system) {
        crate::platform::elevate_or_run_as_system(click_setup, _is_elevate, _is_run_as_system);
        return None;
    }
    if args.is_empty() || crate::common::is_empty_uni_link(&args[0]) {
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        crate::geodomdesk_import::import_on_first_run();
        #[cfg(target_os = "macos")]
        {
            crate::platform::macos::try_remove_temp_update_dir(None);
        }

        #[cfg(windows)]
        {
            crate::platform::try_remove_temp_update_files();
            hbb_common::config::PeerConfig::preload_peers();
        }
        std::thread::spawn(move || crate::start_server(false, no_server));
    } else {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        // Root CLI management commands must talk to the user `--server` main IPC.
        // Example: `sudo rustdesk --option custom-rendezvous-server` should query the
        // user's IPC instead of root's `/tmp/<app>-0/ipc`; `connect()` still limits this
        // routing to empty-postfix main IPC only.
        let _user_main_ipc_scope = if crate::platform::is_installed()
            && is_root()
            && is_user_main_ipc_scope_cli_command(&args)
        {
            Some(crate::ipc::UserMainIpcScope::new())
        } else {
            None
        };

        #[cfg(windows)]
        {
            use crate::platform;
            if args[0] == "--uninstall" {
                if let Err(err) = platform::uninstall_me(true) {
                    log::error!("Failed to uninstall: {}", err);
                }
                return None;
            } else if args[0] == "--update" {
                // The elevated updater cannot delete its running verified copy.
                if let Err(err) = platform::schedule_current_verified_update_file_cleanup() {
                    log::warn!("Failed to schedule verified update file cleanup: {}", err);
                }
                if config::is_disable_installation() {
                    return None;
                }

                let result = platform::update_me(false);
                if !args.iter().any(|arg| arg == platform::UPDATE_CHILD_ARG) {
                    let text = if result.is_ok() { "Updated successfully!" } else { "Update failed!" };
                    Toast::new(Toast::POWERSHELL_APP_ID)
                        .title(&config::APP_NAME.read().unwrap())
                        .text1(&translate(text.to_owned()))
                        .sound(Some(Sound::Default))
                        .duration(Duration::Short)
                        .show()
                        .ok();
                }
                return result.err().map(CoreMainAction::ExitFailure);
            } else if args[0] == "--after-install" {
                if let Err(err) = platform::run_after_install() {
                    log::error!("Failed to after-install: {}", err);
                }
                return None;
            } else if args[0] == "--before-uninstall" {
                if let Err(err) = platform::run_before_uninstall() {
                    log::error!("Failed to before-uninstall: {}", err);
                }
                return None;
            } else if args[0] == "--silent-install" {
                if config::is_disable_installation() {
                    return None;
                }
                let (printer_override, debug) = parse_silent_install_args(&args);
                let options = platform::get_silent_install_options(printer_override);
                let res = platform::install_me(options, "".to_owned(), true, debug);
                let text = match res {
                    Ok(_) => translate("Installation Successful!".to_string()),
                    Err(err) => {
                        println!("Failed with error: {err}");
                        translate("Installation failed!".to_string())
                    }
                };
                Toast::new(Toast::POWERSHELL_APP_ID)
                    .title(&config::APP_NAME.read().unwrap())
                    .text1(&text)
                    .sound(Some(Sound::Default))
                    .duration(Duration::Short)
                    .show()
                    .ok();
                return None;
            } else if args[0] == "--uninstall-cert" {
                #[cfg(windows)]
                hbb_common::allow_err!(crate::platform::windows::uninstall_cert());
                return None;
            } else if args[0] == "--install-idd" {
                #[cfg(windows)]
                if crate::virtual_display_manager::is_virtual_display_supported() {
                    hbb_common::allow_err!(
                        crate::virtual_display_manager::rustdesk_idd::install_update_driver()
                    );
                }
                return None;
            } else if args[0] == "--portable-service" {
                crate::platform::elevate_or_run_as_system(
                    click_setup,
                    _is_elevate,
                    _is_run_as_system,
                );
                return None;
            } else if args[0] == "--uninstall-amyuni-idd" {
                #[cfg(windows)]
                hbb_common::allow_err!(
                    crate::virtual_display_manager::amyuni_idd::uninstall_driver()
                );
                return None;
            } else if args[0] == "--install-remote-printer" {
                #[cfg(windows)]
                if crate::platform::is_win_10_or_greater() {
                    match remote_printer::install_update_printer(&crate::get_app_name()) {
                        Ok(_) => {
                            log::info!("Remote printer installed/updated successfully");
                        }
                        Err(e) => {
                            log::error!("Failed to install/update the remote printer: {}", e);
                        }
                    }
                } else {
                    log::error!("Win10 or greater required!");
                }
                return None;
            } else if args[0] == "--uninstall-remote-printer" {
                #[cfg(windows)]
                if crate::platform::is_win_10_or_greater() {
                    remote_printer::uninstall_printer(&crate::get_app_name());
                    log::info!("Remote printer uninstalled");
                }
                return None;
            }
        }
        #[cfg(target_os = "macos")]
        {
            if args[0] == "--update" {
                return finish_macos_update(crate::manual_update::execute_macos_update(&args));
            }
        }
        if args[0] == "--remove" {
            if args.len() == 2 {
                // sleep a while so that process of removed exe exit
                std::thread::sleep(std::time::Duration::from_secs(1));
                std::fs::remove_file(&args[1]).ok();
                return None;
            }
        } else if args[0] == "--tray" {
            #[cfg(not(target_os = "linux"))]
            if crate::check_process("--tray", true) {
                return None;
            }
            crate::tray::start_tray();
            return None;
        } else if args[0] == "--install-service" {
            log::info!("start --install-service");
            crate::platform::install_service();
            return None;
        } else if args[0] == "--uninstall-service" {
            log::info!("start --uninstall-service");
            crate::platform::uninstall_service(false, true);
            return None;
        } else if args[0] == "--service" {
            log::info!("start --service");
            crate::start_os_service();
            return None;
        } else if args[0] == "--server" {
            log::info!("start --server with user {}", crate::username());
            #[cfg(target_os = "linux")]
            crate::tray::ensure_running();
            #[cfg(windows)]
            crate::privacy_mode::restore_reg_connectivity(true, false);
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            {
                crate::start_server(true, false);
            }
            #[cfg(target_os = "macos")]
            {
                let handler = std::thread::spawn(move || crate::start_server(true, false));
                crate::tray::start_tray();
                // prevent server exit when encountering errors from tray
                hbb_common::allow_err!(handler.join());
            }
            return None;
        } else if args[0] == "--import-config" {
            if args.len() == 2 {
                if let Err(err) = config::Config::import(std::path::Path::new(&args[1])) {
                    log::error!("Configuration import failed: {err}");
                    return Some(CoreMainAction::ExitFailure(err));
                }
            }
            return None;
        } else if args[0] == "--password" {
            if is_cli_setting_change_disabled() {
                println!("Settings are disabled!");
                return None;
            }
            if config::Config::is_disable_change_permanent_password() {
                println!("Changing permanent password is disabled!");
                return None;
            }
            if args.len() == 2 {
                if crate::platform::is_installed() && is_root() {
                    if let Err(err) = crate::ipc::set_permanent_password(args[1].to_owned()) {
                        println!("{err}");
                    } else {
                        println!("Done!");
                    }
                } else {
                    println!("Installation and administrative privileges required!");
                }
            }
            return None;
        } else if args[0] == "--set-unlock-pin" {
            if config::Config::is_disable_unlock_pin() {
                println!("Unlock PIN is disabled!");
                return None;
            }
            #[cfg(feature = "flutter")]
            if args.len() == 2 {
                if crate::platform::is_installed() && is_root() {
                    if let Err(err) = crate::ipc::set_unlock_pin(args[1].to_owned(), false) {
                        println!("{err}");
                    } else {
                        println!("Done!");
                    }
                } else {
                    println!("Installation and administrative privileges required!");
                }
            }
            return None;
        } else if args[0] == "--get-id" {
            println!("{}", crate::ipc::get_id());
            return None;
        } else if args[0] == "--set-id" {
            if is_cli_setting_change_disabled() {
                println!("Settings are disabled!");
                return None;
            }
            if config::Config::is_disable_change_id() {
                println!("Changing ID is disabled!");
                return None;
            }
            if args.len() == 2 {
                if crate::platform::is_installed() && is_root() {
                    let old_id = crate::ipc::get_id();
                    let mut res = crate::ui_interface::change_id_shared(args[1].to_owned(), old_id);
                    if res.is_empty() {
                        res = "Done!".to_owned();
                    }
                    println!("{}", res);
                } else {
                    println!("Installation and administrative privileges required!");
                }
            }
            return None;
        } else if args[0] == "--config" {
            if args.len() == 2 && !args[0].contains("host=") {
                if crate::platform::is_installed() && is_root() {
                    // encrypted string used in renaming exe.
                    let name = if args[1].ends_with(".exe") {
                        args[1].to_owned()
                    } else {
                        format!("{}.exe", args[1])
                    };
                    if let Ok(lic) = crate::custom_server::get_custom_server_from_string(&name) {
                        if !lic.host.is_empty() {
                            crate::ui_interface::set_option("key".into(), lic.key);
                            crate::ui_interface::set_option(
                                "custom-rendezvous-server".into(),
                                lic.host,
                            );
                            crate::ui_interface::set_option("api-server".into(), lic.api);
                            crate::ui_interface::set_option("relay-server".into(), lic.relay);
                        }
                    }
                } else {
                    println!("Installation and administrative privileges required!");
                }
            }
            return None;
        } else if args[0] == "--option" {
            if is_cli_setting_change_disabled() {
                println!("Settings are disabled!");
                return None;
            }
            if crate::platform::is_installed() && is_root() {
                if args.len() == 2 {
                    let options = crate::ipc::get_options();
                    println!("{}", options.get(&args[1]).unwrap_or(&"".to_owned()));
                } else if args.len() == 3 {
                    #[cfg(all(target_os = "linux", feature = "drm"))]
                    let drm_capture_was_on = crate::platform::linux::drm_capture_enabled();
                    crate::ipc::set_option(&args[1], &args[2]);
                    #[cfg(all(target_os = "linux", feature = "drm"))]
                    crate::ipc::sync_drm_capture_to_service_blocking(drm_capture_was_on);
                }
            } else {
                println!("Installation and administrative privileges required!");
            }
            return None;
        } else if args[0] == "--assign" {
            return assign_device(&command_line.collect::<Vec<_>>())
                .err()
                .map(CoreMainAction::ExitFailure);
        } else if args[0] == "--deploy" {
            if config::Config::no_register_device() {
                println!("Cannot deploy an unregistrable device!");
            } else if config::is_outgoing_only() {
                println!("Cannot deploy Outgoing-only clients.");
            } else if crate::platform::is_installed() && is_root() {
                let max = args.len() - 1;
                let pos = args.iter().position(|x| x == "--token").unwrap_or(max);
                if pos >= max {
                    println!("--token is required!");
                    return None;
                }
                let token = args[pos + 1].to_owned();
                let get_value = |c: &str| {
                    let pos = args.iter().position(|x| x == c).unwrap_or(max);
                    if pos < max {
                        Some(args[pos + 1].to_owned())
                    } else {
                        None
                    }
                };
                // An empty --id (e.g. an unset var) would deploy a blank id; the Android flow guards this too (#15146).
                let new_id = get_value("--id").filter(|s| !s.is_empty());
                match crate::ui_interface::deploy_device(token, new_id) {
                    crate::ui_interface::DeployResult::Ok => {
                        println!("Device deployed.");
                    }
                    crate::ui_interface::DeployResult::NotEnabled => {
                        println!("Server does not require deployment.");
                        std::process::exit(3);
                    }
                    crate::ui_interface::DeployResult::InvalidInput => {
                        println!("Invalid input.");
                        std::process::exit(5);
                    }
                    crate::ui_interface::DeployResult::IdTaken(id) => {
                        println!(
                            "Id `{}` is already used by another machine on the server.",
                            id
                        );
                        std::process::exit(6);
                    }
                    crate::ui_interface::DeployResult::Error(err) => {
                        println!("{}", err);
                        std::process::exit(1);
                    }
                }
            } else {
                println!("Installation and administrative privileges required!");
            }
            return None;
        } else if args[0] == "--check-hwcodec-config" {
            #[cfg(feature = "hwcodec")]
            crate::ipc::hwcodec_process();
            return None;
        } else if args[0] == "--terminal-helper" {
            // Terminal helper process - runs as user to create ConPTY
            // This is needed because ConPTY has compatibility issues with CreateProcessAsUserW
            #[cfg(target_os = "windows")]
            {
                let helper_args: Vec<String> = args[1..].to_vec();
                if let Err(e) = crate::server::terminal_helper::run_terminal_helper(&helper_args) {
                    log::error!("Terminal helper failed: {}", e);
                }
            }
            return None;
        } else if args[0] == "--cm" {
            // call connection manager to establish connections
            // meanwhile, return true to call flutter window to show control panel
            crate::ui_interface::start_option_status_sync();
        } else if args[0] == "--whiteboard" {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                crate::whiteboard::run();
            }
            return None;
        } else if args[0] == "-gtk-sudo" {
            // rustdesk service kill `rustdesk --` processes
            #[cfg(target_os = "linux")]
            if args.len() > 2 {
                crate::platform::gtk_sudo::exec();
            }
            return None;
        }
    }
    //_async_logger_holder.map(|x| x.flush());
    #[cfg(feature = "flutter")]
    return Some(CoreMainAction::StartUi(flutter_args));
    #[cfg(not(feature = "flutter"))]
    return Some(CoreMainAction::StartUi(args));
}

#[cfg(any(feature = "flutter", test))]
fn connection_uri(mut args: impl Iterator<Item = String>) -> Option<String> {
    let mut authority = None;
    let mut id = None;
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--connect" | "--play" | "--file-transfer" | "--view-camera" | "--port-forward"
            | "--terminal" | "--terminal-admin" | "--rdp" => {
                authority = Some(arg[2..].to_owned());
                id = args.next();
            }
            "--password" => {
                if let Some(password) = args.next() {
                    params.append_pair("password", &password);
                }
            }
            "--relay" => {
                params.append_pair("relay", "true");
            }
            "--request-approval" => {
                params.append_pair("request-approval", "true");
            }
            // inner
            "--switch_uuid" => {
                if let Some(switch_uuid) = args.next() {
                    params.append_pair("switch_uuid", &switch_uuid);
                }
            }
            _ => {}
        }
    }
    let id = id?;
    // The device ID can already contain an escaped query. Only encode the
    // extra CLI arguments and insert them before any fragment.
    let (target, fragment) = id.split_at(id.find('#').unwrap_or(id.len()));
    let (path, query) = target.split_at(target.find('?').unwrap_or(target.len()));
    let ext = format!(".{}", crate::get_app_name().to_lowercase());
    let path = path.strip_suffix(&ext).unwrap_or(path);
    let mut uri = format!("{}{}/{path}{query}", crate::get_uri_prefix(), authority?);
    let params = params.finish();
    if !params.is_empty() {
        if query.is_empty() {
            uri.push('?');
        } else if query != "?" && !query.ends_with('&') {
            uri.push('&');
        }
        uri.push_str(&params);
    }
    uri.push_str(fragment);
    Some(uri)
}

/// Forward the connection to a running Flutter window. Start the UI locally
/// if the platform transport cannot deliver the link.
#[cfg(feature = "flutter")]
fn core_main_invoke_new_connection(args: std::env::Args) -> Option<Vec<String>> {
    let uni_links = connection_uri(args)?;

    #[cfg(target_os = "linux")]
    return try_send_by_dbus(uni_links);

    #[cfg(windows)]
    {
        use winapi::um::winuser::WM_USER;
        let res = crate::platform::send_message_to_hnwd(
            &crate::platform::FLUTTER_RUNNER_WIN32_WINDOW_CLASS,
            &crate::get_app_name(),
            (WM_USER + 2) as _, // referred from unilinks desktop pub
            uni_links.as_str(),
            false,
        );
        return if res { None } else { Some(Vec::new()) };
    }
    #[cfg(target_os = "macos")]
    {
        return if let Err(_) = crate::ipc::send_url_scheme(uni_links) {
            Some(Vec::new())
        } else {
            None
        };
    }
}

#[cfg(all(target_os = "linux", feature = "flutter"))]
fn try_send_by_dbus(uni_links: String) -> Option<Vec<String>> {
    use crate::dbus::invoke_new_connection;

    match invoke_new_connection(uni_links) {
        Ok(()) => {
            return None;
        }
        Err(err) => {
            log::error!("{}", err.as_ref());
            // return Some to invoke this url by self
            return Some(Vec::new());
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn is_root() -> bool {
    #[cfg(windows)]
    {
        return crate::platform::is_elevated(None).unwrap_or_default()
            || crate::platform::is_root();
    }
    #[allow(unreachable_code)]
    crate::platform::is_root()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn is_user_main_ipc_scope_cli_command(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some("--password")
            | Some("--set-unlock-pin")
            | Some("--get-id")
            | Some("--set-id")
            | Some("--config")
            | Some("--option")
            | Some("--assign")
            | Some("--deploy")
    )
}

#[inline]
fn is_cli_setting_change_disabled() -> bool {
    let option = keys::OPTION_ALLOW_COMMAND_LINE_SETTINGS_WHEN_SETTINGS_DISABLED;
    let allow_command_line_settings =
        config::option2bool(option, &crate::get_builtin_option(option));
    config::is_disable_settings() && !allow_command_line_settings
}

#[cfg(windows)]
fn parse_silent_install_args(args: &[String]) -> (Option<bool>, bool) {
    let mut printer_override = None;
    let mut debug = false;

    for arg in args.iter().skip(1) {
        match arg.as_str() {
            "printer=1" => printer_override = Some(true),
            "printer=0" => printer_override = Some(false),
            "debug" => debug = true,
            _ => {}
        }
    }

    (printer_override, debug)
}

/// Check if the executable is a Quick Support version.
/// Note: This function must be kept in sync with `libs/portable/src/main.rs`.
#[cfg(windows)]
#[inline]
fn is_quick_support_exe(exe: &str) -> bool {
    let exe = exe.to_lowercase();
    exe.contains("-qs-") || exe.contains("-qs.exe") || exe.contains("_qs.exe")
}

#[cfg(test)]
mod tests {
    use super::connection_uri;

    #[test]
    fn assignment_requires_complete_pairs_before_sending_any_changes() {
        let parse = |options: &[&str]| {
            let args = options.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            super::assignment_options(&args)
        };
        for args in [
            &["--token", "fixture", "--note", "--device_name", "office"][..],
            &["--token", "fixture", "--note", "office", "--device_name"],
            &["--token", "--note", "office", "--device_name", "name"],
            &["--token", "fixture", "--note", "a", "--note", "b"],
            &["--token", "fixture", "--note", "a", "--unknown", "b"],
        ] {
            assert!(parse(args).is_err());
        }
        let (_, fields) = parse(&["--note", "", "--token", "--example"]).unwrap();
        assert_eq!(fields, serde_json::json!({"note": ""}));
        let (_, fields) = parse(&["--token", "--noinstall", "--note", "--connect"]).unwrap();
        assert_eq!(fields["note"], "--connect");
    }

    #[test]
    fn assignment_keeps_book_details_scoped_and_requires_http_success() {
        let args = "--token fixture --note clinic --address_book_tag tag --address_book_name book"
            .split_whitespace()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let (header, fields) = super::assignment_options(&args).unwrap();
        assert_eq!(header, "Authorization: Bearer fixture");
        assert_eq!(
            fields,
            serde_json::json!({"note":"clinic","address_book_tag":"tag","address_book_name":"book"})
        );
        let (_, fields) = super::assignment_options(&args[..6]).unwrap();
        assert_eq!(fields, serde_json::json!({"note":"clinic"}));
        assert!(super::assignment_options(&args[2..]).is_err());
        assert!(super::assignment_options(&args[..2]).is_err());
        assert_eq!(super::assignment_response(204, "").unwrap(), "Done!");
        assert_eq!(super::assignment_response(200, "ok").unwrap(), "ok");
        for status in [301, 401, 404, 409, 500, 503] {
            assert!(super::assignment_response(status, "").is_err());
            assert!(super::assignment_response(status, "sensitive detail").is_err());
        }
    }

    #[test]
    fn connection_arguments_round_trip_alongside_an_escaped_device_query() {
        let value = "+#&=%2B 雪";
        let args = [
            "--connect",
            "peer/r@host?key=a%2Bb%3D#part",
            "--switch_uuid",
            value,
            "--relay",
            "--request-approval",
        ];
        let link = connection_uri(args.into_iter().map(str::to_owned)).unwrap();
        assert!(link.contains("connect/peer/r@host?key=a%2Bb%3D&switch_uuid="));
        let uri = url::Url::parse(&link).unwrap();
        assert_eq!(uri.fragment(), Some("part"));
        let mut query = uri.query_pairs();
        for (name, expected) in [
            ("key", "a+b="),
            ("switch_uuid", value),
            ("relay", "true"),
            ("request-approval", "true"),
        ] {
            let (key, val) = query.next().unwrap();
            assert_eq!((key.as_ref(), val.as_ref()), (name, expected));
        }
        assert!(query.next().is_none());
    }

    #[test]
    fn connection_links_preserve_empty_values_and_file_associations() {
        let id = format!("peer.{}", crate::get_app_name().to_lowercase());
        let args = ["--play", &id, "--password", ""];
        let link = connection_uri(args.into_iter().map(str::to_owned)).unwrap();
        assert!(link.ends_with("play/peer?password="));
        let args = ["--terminal-admin", "peer"];
        let link = connection_uri(args.into_iter().map(str::to_owned)).unwrap();
        assert!(link.ends_with("terminal-admin/peer"));
        assert!(connection_uri(["--connect"].into_iter().map(str::to_owned)).is_none());
    }
}
