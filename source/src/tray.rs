use crate::client::translate;
#[cfg(windows)]
use crate::ipc::Data;
#[cfg(windows)]
use hbb_common::tokio;
use hbb_common::{allow_err, log};
use base::config::keys;
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::ensure_running;

pub fn start_tray() {
    if crate::ui_interface::get_builtin_option(keys::OPTION_HIDE_TRAY) == "Y" {
        #[cfg(not(target_os = "macos"))]
        {
            return;
        }
    }

    #[cfg(target_os = "linux")]
    allow_err!(linux::run());
    #[cfg(not(target_os = "linux"))]
    allow_err!(make_tray());
}

#[cfg(any(windows, test))]
fn is_repeat_tray_click(previous: Option<Instant>, now: Instant) -> bool {
    previous.is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(1))
}

#[cfg(test)]
#[test]
fn first_tray_click_opens_immediately_and_only_repeats_are_filtered() {
    let first = Instant::now();
    assert!(!is_repeat_tray_click(None, first));
    assert!(is_repeat_tray_click(Some(first), first + Duration::from_millis(999)));
    assert!(!is_repeat_tray_click(Some(first), first + Duration::from_secs(1)));
}

fn make_tray() -> hbb_common::ResultType<()> {
    // https://github.com/tauri-apps/tray-icon/blob/dev/examples/tao.rs
    use hbb_common::anyhow::Context;
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem},
        TrayIcon, TrayIconBuilder, TrayIconEvent as TrayEvent,
    };

    // Duplicated tray icons kept piling up through the blind spots of
    // `check_process("--tray", ..)`. https://github.com/rustdesk/rustdesk/issues/15689
    #[cfg(windows)]
    if !crate::platform::windows::try_lock_tray_single_instance() {
        log::info!("Another tray process is already running in this session, exit");
        return Ok(());
    }

    let icon;
    #[cfg(target_os = "macos")]
    {
        icon = include_bytes!("../res/mac-tray-dark-x2.png"); // use as template, so color is not important
    }
    #[cfg(not(target_os = "macos"))]
    {
        icon = include_bytes!("../res/tray-icon.ico");
    }

    let (icon_rgba, icon_width, icon_height) = {
        let image = match load_icon_from_asset() {
            Some(custom) => custom,
            None => image::load_from_memory(icon).context("Failed to open icon path")?,
        }
        .into_rgba8();
        let (width, height) = image.dimensions();
        let rgba = image.into_raw();
        (rgba, width, height)
    };
    let icon = tray_icon::Icon::from_rgba(icon_rgba, icon_width, icon_height)
        .context("Failed to open icon")?;

    let mut event_loop = EventLoopBuilder::new().build();

    let tray_menu = Menu::new();
    let hide_stop_service = crate::ui_interface::get_builtin_option(
        keys::OPTION_HIDE_STOP_SERVICE,
    ) == "Y";
    // The tray icon is only shown when the service is running, so we don't need to check
    // the `stop-service` option here.
    let quit_i = if !hide_stop_service {
        Some(MenuItem::new(translate("Stop service".to_owned()), true, None))
    } else {
        None
    };
    let open_i = MenuItem::new(translate("Open".to_owned()), true, None);
    let connections_i = cfg!(feature = "flutter").then(|| {
        MenuItem::new(translate("Connection manager".to_owned()), true, None)
    });
    tray_menu.append(&open_i)?;
    if let Some(connections_i) = &connections_i {
        tray_menu.append(connections_i)?;
    }
    if let Some(quit_i) = &quit_i {
        tray_menu.append(quit_i)?;
    }
    let tooltip = |count: Option<usize>| match count {
        Some(count) if count > 0 => format!(
            "{} - {}\n{}",
            crate::get_app_name(),
            translate("Ready".to_owned()),
            translate("{".to_string() + &format!("{count}") + "} sessions"),
        ),
        _ => {
            let status = if count.is_some() { "Service is running" } else { "Disconnected" };
            format!("{} {}", crate::get_app_name(), translate(status.to_owned()))
        }
    };
    // All tray events and IPC updates are consumed on this event loop.
    let mut _tray_icon: Option<TrayIcon> = None;

    let menu_channel = MenuEvent::receiver();
    let tray_channel = TrayEvent::receiver();
    #[cfg(feature = "flutter")]
    let (open_main_tx, open_main_rx) = std::sync::mpsc::channel();
    #[cfg(windows)]
    let (ipc_sender, ipc_receiver) = std::sync::mpsc::channel::<Option<usize>>();

    let open_func = move || {
        if cfg!(not(feature = "flutter")) {
            if let Ok(child) = crate::run_me::<&str>(vec![]) {
                crate::server::track_child(child);
            }
            return;
        }
        #[cfg(target_os = "macos")]
        crate::platform::macos::handle_application_should_open_untitled_file();
        #[cfg(target_os = "windows")]
        {
            // The Windows runner reuses the main window on argument-free launch.
            crate::run_me::<&str>(vec![]).ok();
        }
        #[cfg(target_os = "linux")]
        {
            // Do not use "xdg-open", it won't read the config.
            if crate::dbus::invoke_new_connection(crate::get_uri_prefix()).is_err() {
                if let Ok(task) = crate::run_me::<&str>(vec![]) {
                    crate::server::track_child(task);
                }
            }
        }
    };

    #[cfg(windows)]
    std::thread::spawn(move || {
        start_query_session_count(ipc_sender);
    });
    #[cfg(windows)]
    let mut last_click = None;
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::EventLoopExtMacOS;
        event_loop.set_activation_policy(tao::platform::macos::ActivationPolicy::Accessory);
    }
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(
            std::time::Instant::now() + std::time::Duration::from_millis(100),
        );

        if let tao::event::Event::NewEvents(tao::event::StartCause::Init) = event {
            // for fixing https://github.com/rustdesk/rustdesk/discussions/10210#discussioncomment-14600745
            // so we start tray, but not to show it
            if crate::ui_interface::get_builtin_option(keys::OPTION_HIDE_TRAY) == "Y" {
                return;
            }
            // We create the icon once the event loop is actually running
            // to prevent issues like https://github.com/tauri-apps/tray-icon/issues/90
            let mut builder = TrayIconBuilder::new()
                .with_id(crate::get_app_name().to_lowercase())
                .with_menu(Box::new(tray_menu.clone()))
                .with_tooltip(tooltip(Some(0)))
                .with_icon(icon.clone());
            #[cfg(target_os = "macos")]
            {
                builder = builder.with_icon_as_template(true);
            }
            #[cfg(target_os = "windows")]
            {
                // Required since tray-icon 0.17
                // Fixes #15215, #15222, #15410
                builder = builder.with_menu_on_left_click(false);
            }
            let tray = builder.build();
            match tray {
                Ok(tray) => _tray_icon = Some(tray),
                Err(err) => {
                    log::error!("Failed to create tray icon: {}", err);
                    #[cfg(target_os = "linux")]
                    {
                        *control_flow = ControlFlow::Exit;
                        return;
                    }
                }
            };

            // We have to request a redraw here to have the icon actually show up.
            // Tao only exposes a redraw method on the Window so we use core-foundation directly.
            #[cfg(target_os = "macos")]
            unsafe {
                use core_foundation::runloop::{CFRunLoopGetMain, CFRunLoopWakeUp};

                let rl = CFRunLoopGetMain();
                CFRunLoopWakeUp(rl);
            }
        }

        #[cfg(feature = "flutter")]
        if open_main_rx.try_recv().is_ok() {
            open_func();
        }
        if let Ok(event) = menu_channel.try_recv() {
            if connections_i
                .as_ref()
                .is_some_and(|item| event.id == item.id())
            {
                #[cfg(feature = "flutter")]
                if let Ok(runtime) = crate::flutter_ffi::desktop_ipc_runtime() {
                    let open_main_tx = open_main_tx.clone();
                    runtime.spawn(async move {
                        if !crate::ui_cm_interface::show_connection_manager().await {
                            open_main_tx.send(()).ok();
                        }
                    });
                } else {
                    open_func();
                }
            } else if let Some(quit_i) = &quit_i {
                if event.id == quit_i.id() {
                    // Remove the icon first: on success `uninstall_service()` ends
                    // this process with `std::process::exit`, which skips the
                    // destructor that would remove it, leaving a ghost icon behind.
                    #[cfg(windows)]
                    let _ = _tray_icon
                        .as_mut()
                        .map(|t| t.set_visible(false));
                    if !crate::platform::uninstall_service(false, false) {
                        *control_flow = ControlFlow::Exit;
                    }
                    // Still alive, so stopping the service failed or was cancelled
                    // in the UAC prompt. Show the icon again.
                    #[cfg(windows)]
                    let _ = _tray_icon
                        .as_mut()
                        .map(|t| t.set_visible(true));
                } else if event.id == open_i.id() {
                    open_func();
                }
            } else if event.id == open_i.id() {
                open_func();
            }
        }

        if let Ok(_event) = tray_channel.try_recv() {
            #[cfg(target_os = "windows")]
            match _event {
                TrayEvent::Click {
                    button,
                    button_state,
                    ..
                } => {
                    if button == tray_icon::MouseButton::Left
                        && button_state == tray_icon::MouseButtonState::Up
                        && !is_repeat_tray_click(last_click, Instant::now())
                    {
                        open_func();
                        last_click = Some(Instant::now());
                    }
                }
                _ => {}
            }
        }

        #[cfg(windows)]
        if let (Some(tray), Some(count)) = (_tray_icon.as_mut(), ipc_receiver.try_iter().last()) {
            let _ = tray.set_tooltip(Some(tooltip(count)));
        }
    });
}

#[cfg(windows)]
#[tokio::main(flavor = "current_thread")]
async fn start_query_session_count(sender: std::sync::mpsc::Sender<Option<usize>>) {
    let mut last = Some(0);
    let mut connection = None;
    loop {
        if connection.is_none() {
            connection = crate::ipc::connect(1000, "").await.ok();
        }
        let count = match &mut connection {
            Some(c) => {
                let query = async {
                    c.send(&Data::ControlledSessionCount(0)).await?;
                    c.next().await
                };
                match tokio::time::timeout(Duration::from_secs(3), query).await {
                    Ok(Ok(Some(Data::ControlledSessionCount(n)))) => Some(n),
                    _ => None,
                }
            }
            None => None,
        };
        if count.is_none() {
            connection = None;
        }
        if last != count {
            if sender.send(count).is_err() {
                break;
            }
            last = count;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn load_icon_from_asset() -> Option<image::DynamicImage> {
    let Some(path) = std::env::current_exe().map_or(None, |x| x.parent().map(|x| x.to_path_buf()))
    else {
        return None;
    };
    #[cfg(target_os = "macos")]
    let path = path.join("../Frameworks/App.framework/Resources/flutter_assets/assets/icon.png");
    #[cfg(windows)]
    let path = path.join(r"data\flutter_assets\assets\icon.ico");
    #[cfg(target_os = "linux")]
    let path = path.join(r"data/flutter_assets/assets/icon.png");
    if path.exists() {
        if let Ok(image) = image::open(path) {
            return Some(image);
        }
    }
    None
}
