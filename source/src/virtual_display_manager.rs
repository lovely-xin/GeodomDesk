use base::platform::windows::is_windows_version_or_greater;
use hbb_common::{bail, ResultType};

// This string is defined here.
//  https://github.com/rustdesk-org/RustDeskIddDriver/blob/b370aad3f50028b039aad211df60c8051c4a64d6/RustDeskIddDriver/RustDeskIddDriver.inf#LL73C1-L73C40
pub const RUSTDESK_IDD_DEVICE_STRING: &'static str = "RustDeskIddDriver Device\0";
pub const AMYUNI_IDD_DEVICE_STRING: &'static str = "USB Mobile Monitor Virtual Display\0";

mod mttvdd;

const IDD_IMPL: &str = IDD_IMPL_AMYUNI;
const IDD_IMPL_RUSTDESK: &str = "rustdesk_idd";
const IDD_IMPL_AMYUNI: &str = "amyuni_idd";
const IDD_PLUG_OUT_ALL_INDEX: i32 = -1;

pub fn is_amyuni_idd() -> bool {
    IDD_IMPL == IDD_IMPL_AMYUNI
}

pub fn get_cur_device_string() -> &'static str {
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => RUSTDESK_IDD_DEVICE_STRING,
        IDD_IMPL_AMYUNI => AMYUNI_IDD_DEVICE_STRING,
        _ => "",
    }
}

pub fn is_virtual_display_supported() -> bool {
    #[cfg(target_os = "windows")]
    {
        is_windows_version_or_greater(10, 0, 19041, 0, 0)
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

// The numbered menu is compatible with existing viewers. Privacy mode still
// uses its original driver and must never manage a session-owned adapter.
pub fn uses_session_driver() -> bool {
    IDD_IMPL == IDD_IMPL_AMYUNI && mttvdd::selected()
}

pub fn is_session_display(name: &str) -> bool {
    mttvdd::owns(name) || amyuni_idd::owns(name) || rustdesk_idd::is_virtual_display(name)
}

pub fn toggle_monitor(slot: i32, on: bool) -> ResultType<()> {
    if uses_session_driver() {
        mttvdd::toggle(slot, on)
    } else if on {
        plug_in_monitor(slot as _, Vec::new())
    } else {
        plug_out_monitor(slot, false, false)
    }
}

pub fn plug_in_headless() -> ResultType<()> {
    if uses_session_driver() {
        return mttvdd::headless();
    }
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => rustdesk_idd::plug_in_headless(),
        IDD_IMPL_AMYUNI => amyuni_idd::plug_in_headless(),
        _ => bail!("Unsupported virtual display implementation."),
    }
}

pub fn get_platform_additions() -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    if !crate::platform::windows::is_self_service_running() {
        return map;
    }
    if uses_session_driver() {
        map.insert("idd_impl".into(), serde_json::json!(IDD_IMPL_RUSTDESK));
        map.insert("idd_driver".into(), serde_json::json!("mttvdd"));
        map.insert(
            "rustdesk_virtual_displays".into(),
            serde_json::json!(mttvdd::indices()),
        );
        return map;
    }
    map.insert("idd_impl".into(), serde_json::json!(IDD_IMPL));
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => {
            let virtual_displays = rustdesk_idd::get_virtual_displays();
            if !virtual_displays.is_empty() {
                map.insert(
                    "rustdesk_virtual_displays".into(),
                    serde_json::json!(virtual_displays),
                );
            }
        }
        IDD_IMPL_AMYUNI => {
            let c = amyuni_idd::get_monitor_count();
            if c > 0 {
                map.insert("amyuni_virtual_displays".into(), serde_json::json!(c));
            }
        }
        _ => {}
    }
    map
}

#[inline]
pub fn plug_in_monitor(idx: u32, modes: Vec<virtual_display::MonitorMode>) -> ResultType<()> {
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => rustdesk_idd::plug_in_index_modes(idx, modes),
        IDD_IMPL_AMYUNI => amyuni_idd::plug_in_monitor(),
        _ => bail!("Unsupported virtual display implementation."),
    }
}

pub fn plug_out_monitor(index: i32, force_all: bool, force_one: bool) -> ResultType<()> {
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => {
            let indices = if index == IDD_PLUG_OUT_ALL_INDEX {
                rustdesk_idd::get_virtual_displays()
            } else {
                vec![index as _]
            };
            rustdesk_idd::plug_out_peer_request(&indices)
        }
        IDD_IMPL_AMYUNI => amyuni_idd::plug_out_monitor(index, force_all, force_one),
        _ => bail!("Unsupported virtual display implementation."),
    }
}

pub fn plug_in_peer_request(modes: Vec<Vec<virtual_display::MonitorMode>>) -> ResultType<Vec<u32>> {
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => rustdesk_idd::plug_in_peer_request(modes),
        IDD_IMPL_AMYUNI => {
            amyuni_idd::plug_in_monitor()?;
            Ok(vec![0])
        }
        _ => bail!("Unsupported virtual display implementation."),
    }
}

pub fn plug_out_monitor_indices(
    indices: &[u32],
    force_all: bool,
    force_one: bool,
) -> ResultType<()> {
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => rustdesk_idd::plug_out_peer_request(indices),
        IDD_IMPL_AMYUNI => {
            for _idx in indices.iter() {
                amyuni_idd::plug_out_monitor(0, force_all, force_one)?;
            }
            Ok(())
        }
        _ => bail!("Unsupported virtual display implementation."),
    }
}

pub fn reset_all(when_idle: impl Fn() -> bool) -> ResultType<()> {
    if !mttvdd::reset(&when_idle) {
        return Ok(());
    }
    match IDD_IMPL {
        IDD_IMPL_RUSTDESK => rustdesk_idd::reset_all(),
        IDD_IMPL_AMYUNI => amyuni_idd::reset_all(when_idle),
        _ => bail!("Unsupported virtual display implementation."),
    }
}

pub mod rustdesk_idd {
    use super::windows;
    use hbb_common::{allow_err, bail, lazy_static, log, ResultType};
    use std::{
        collections::{HashMap, HashSet},
        sync::{Arc, Mutex},
    };

    // virtual display index range: 0 - 2 are reserved for headless and other special uses.
    const VIRTUAL_DISPLAY_INDEX_FOR_HEADLESS: u32 = 0;
    const VIRTUAL_DISPLAY_START_FOR_PEER: u32 = 1;
    const VIRTUAL_DISPLAY_MAX_COUNT: u32 = 5;

    lazy_static::lazy_static! {
        static ref VIRTUAL_DISPLAY_MANAGER: Arc<Mutex<VirtualDisplayManager>> =
            Arc::new(Mutex::new(VirtualDisplayManager::default()));
    }

    #[derive(Default)]
    struct VirtualDisplayManager {
        headless_index_name: Option<(u32, String)>,
        peer_index_name: HashMap<u32, String>,
        is_driver_installed: bool,
    }

    impl VirtualDisplayManager {
        fn prepare_driver(&mut self) -> ResultType<()> {
            if !self.is_driver_installed {
                self.install_update_driver()?;
            }
            Ok(())
        }

        fn install_update_driver(&mut self) -> ResultType<()> {
            if let Err(e) = virtual_display::create_device() {
                if !e.to_string().contains("Device is already created") {
                    bail!("Create device failed {}", e);
                }
            }
            // Reboot is not required for this case.
            let mut _reboot_required = false;
            virtual_display::install_update_driver(&mut _reboot_required)?;
            self.is_driver_installed = true;
            Ok(())
        }

        fn plug_in_monitor(index: u32, modes: &[virtual_display::MonitorMode]) -> ResultType<()> {
            if let Err(e) = virtual_display::plug_in_monitor(index) {
                bail!("Plug in monitor failed {}", e);
            }
            if let Err(e) = virtual_display::update_monitor_modes(index, &modes) {
                log::error!("Update monitor modes failed {}", e);
            }
            Ok(())
        }
    }

    pub fn install_update_driver() -> ResultType<()> {
        VIRTUAL_DISPLAY_MANAGER
            .lock()
            .unwrap()
            .install_update_driver()
    }

    #[inline]
    fn get_device_names() -> Vec<String> {
        windows::get_device_names(Some(super::RUSTDESK_IDD_DEVICE_STRING))
    }

    pub fn plug_in_headless() -> ResultType<()> {
        let mut manager = VIRTUAL_DISPLAY_MANAGER.lock().unwrap();
        manager.prepare_driver()?;
        let modes = [virtual_display::MonitorMode {
            width: 1920,
            height: 1080,
            sync: 60,
        }];
        let device_names = get_device_names().into_iter().collect();
        VirtualDisplayManager::plug_in_monitor(VIRTUAL_DISPLAY_INDEX_FOR_HEADLESS, &modes)?;
        let device_name = get_new_device_name(&device_names);
        manager.headless_index_name = Some((VIRTUAL_DISPLAY_INDEX_FOR_HEADLESS, device_name));
        Ok(())
    }

    pub fn plug_out_headless() -> bool {
        let mut manager = VIRTUAL_DISPLAY_MANAGER.lock().unwrap();
        if let Some((index, _)) = manager.headless_index_name.take() {
            if let Err(e) = virtual_display::plug_out_monitor(index) {
                log::error!("Plug out monitor failed {}", e);
            }
            true
        } else {
            false
        }
    }

    fn get_new_device_name(device_names: &HashSet<String>) -> String {
        for _ in 0..3 {
            let device_names_af: HashSet<String> = get_device_names().into_iter().collect();
            let diff_names: Vec<_> = device_names_af.difference(&device_names).collect();
            if diff_names.len() == 1 {
                return diff_names[0].clone();
            } else if diff_names.len() > 1 {
                log::error!(
                    "Failed to get diff device names after plugin virtual display, more than one diff names: {:?}",
                    &diff_names
                );
                return "".to_string();
            }
            // Sleep is needed here to wait for the virtual display to be ready.
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        log::error!("Failed to get diff device names after plugin virtual display",);
        "".to_string()
    }

    pub fn get_virtual_displays() -> Vec<u32> {
        VIRTUAL_DISPLAY_MANAGER
            .lock()
            .unwrap()
            .peer_index_name
            .keys()
            .cloned()
            .collect()
    }

    pub fn plug_in_index_modes(
        idx: u32,
        mut modes: Vec<virtual_display::MonitorMode>,
    ) -> ResultType<()> {
        let mut manager = VIRTUAL_DISPLAY_MANAGER.lock().unwrap();
        manager.prepare_driver()?;
        if !manager.peer_index_name.contains_key(&idx) {
            let device_names = get_device_names().into_iter().collect();
            if modes.is_empty() {
                modes.push(virtual_display::MonitorMode {
                    width: 1920,
                    height: 1080,
                    sync: 60,
                });
            }
            VirtualDisplayManager::plug_in_monitor(idx, modes.as_slice())?;
            manager.peer_index_name.insert(idx, get_new_device_name(&device_names));
        }
        Ok(())
    }

    pub fn reset_all() -> ResultType<()> {
        if super::is_virtual_display_supported() {
            return Ok(());
        }

        if let Err(e) = plug_out_peer_request(&get_virtual_displays()) {
            log::error!("Failed to plug out virtual displays: {}", e);
        }
        let _ = plug_out_headless();
        Ok(())
    }

    pub fn plug_in_peer_request(
        modes: Vec<Vec<virtual_display::MonitorMode>>,
    ) -> ResultType<Vec<u32>> {
        let mut manager = VIRTUAL_DISPLAY_MANAGER.lock().unwrap();
        manager.prepare_driver()?;

        let mut indices: Vec<u32> = Vec::new();
        for m in modes.iter() {
            for idx in VIRTUAL_DISPLAY_START_FOR_PEER..VIRTUAL_DISPLAY_MAX_COUNT {
                if !manager.peer_index_name.contains_key(&idx) {
                    let device_names = get_device_names().into_iter().collect();
                    match VirtualDisplayManager::plug_in_monitor(idx, m) {
                        Ok(_) => {
                            let device_name = get_new_device_name(&device_names);
                            manager.peer_index_name.insert(idx, device_name);
                            indices.push(idx);
                        }
                        Err(e) => {
                            log::error!("Plug in monitor failed {}", e);
                        }
                    }
                    break;
                }
            }
        }

        Ok(indices)
    }

    pub fn plug_out_peer_request(indices: &[u32]) -> ResultType<()> {
        let mut manager = VIRTUAL_DISPLAY_MANAGER.lock().unwrap();
        for idx in indices.iter() {
            if manager.peer_index_name.contains_key(idx) {
                allow_err!(virtual_display::plug_out_monitor(*idx));
                manager.peer_index_name.remove(idx);
            }
        }
        Ok(())
    }

    pub fn is_virtual_display(name: &str) -> bool {
        let lock = VIRTUAL_DISPLAY_MANAGER.lock().unwrap();
        if let Some((_, device_name)) = &lock.headless_index_name {
            if windows::is_device_name(device_name, name) {
                return true;
            }
        }
        for (_, v) in lock.peer_index_name.iter() {
            if windows::is_device_name(v, name) {
                return true;
            }
        }
        false
    }

    fn change_resolution(index: u32, w: u32, h: u32) -> bool {
        let modes = [virtual_display::MonitorMode {
            width: w,
            height: h,
            sync: 60,
        }];
        match virtual_display::update_monitor_modes(index, &modes) {
            Ok(_) => true,
            Err(e) => {
                log::error!("Update monitor {} modes {:?} failed: {}", index, &modes, e);
                false
            }
        }
    }

    pub fn change_resolution_if_is_virtual_display(name: &str, w: u32, h: u32) -> Option<bool> {
        let lock = VIRTUAL_DISPLAY_MANAGER.lock().unwrap();
        if let Some((index, device_name)) = &lock.headless_index_name {
            if windows::is_device_name(device_name, name) {
                return Some(change_resolution(*index, w, h));
            }
        }

        for (k, v) in lock.peer_index_name.iter() {
            if windows::is_device_name(v, name) {
                return Some(change_resolution(*k, w, h));
            }
        }
        None
    }
}

pub mod amyuni_idd {
    use super::windows;
    use crate::platform::{reg_display_settings, win_device};
    use hbb_common::{bail, lazy_static, log, tokio::time::Instant, ResultType};
    use std::{
        ptr::null_mut,
        sync::{atomic, Arc, Mutex},
        time::Duration,
    };
    use winapi::{
        shared::{guiddef::GUID, winerror::ERROR_NO_MORE_ITEMS},
        um::shellapi::ShellExecuteA,
    };

    const INF_PATH: &str = r#"usbmmidd_v2\usbmmIdd.inf"#;
    const INTERFACE_GUID: GUID = GUID {
        Data1: 0xb5ffd75f,
        Data2: 0xda40,
        Data3: 0x4353,
        Data4: [0x8f, 0xf8, 0xb6, 0xda, 0xf6, 0xf1, 0xd8, 0xca],
    };
    const HARDWARE_ID: &str = "usbmmidd";
    const PLUG_MONITOR_IO_CONTROL_CODE: u32 = 2307084;
    const INSTALLER_EXE_FILE: &str = "deviceinstaller64.exe";
    const DIAGNOSTIC_LOG_INTERVAL: Duration = Duration::from_secs(1);
    const PRIVACY_INITIALIZATION_TIMEOUT: Duration = Duration::from_secs(20);
    // First-install traces show resets after PnP is idle and the monitor is visible.
    // This quiet interval is an empirical margin, not an initialization-complete signal.
    const PRIVACY_DISPLAY_STABLE_FOR: Duration = Duration::from_secs(5);
    const PRIVACY_INITIALIZATION_POLL: Duration = Duration::from_millis(300);
    const PRIVACY_MONITOR_TIMEOUT: Duration = Duration::from_secs(6);
    const PRIVACY_MONITOR_INDEX: u32 = 0;
    // Accessed under PREPARATION_LOCK; failed first-install work must survive retries.
    static PRIVACY_INITIALIZATION_PENDING: atomic::AtomicBool = atomic::AtomicBool::new(false);

    lazy_static::lazy_static! {
        static ref LOCK: Arc<Mutex<()>> = Default::default();
        static ref LAST_PLUG_IN_HEADLESS_TIME: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    }
    const VIRTUAL_DISPLAY_MAX_COUNT: usize = 4;
    const DISPLAY_CHANGE_TIMEOUT: Duration = Duration::from_secs(3);

    // Amyuni accepts only add/remove, with no output identifier. Keep the
    // topology check, driver request and local accounting in one critical section.
    struct MonitorState {
        owned: Vec<String>,
        revision: u64,
    }
    static MONITORS: Mutex<MonitorState> = Mutex::new(MonitorState {
        owned: Vec::new(),
        revision: 0,
    });

    fn get_deviceinstaller64_work_dir() -> ResultType<Option<Vec<u8>>> {
        let cur_exe = std::env::current_exe()?;
        let Some(cur_dir) = cur_exe.parent() else {
            bail!("Cannot get parent of current exe file.");
        };
        let work_dir = cur_dir.join("usbmmidd_v2");
        if !work_dir.exists() {
            return Ok(None);
        }
        let exe_path = work_dir.join(INSTALLER_EXE_FILE);
        if !exe_path.exists() {
            return Ok(None);
        }

        let Some(work_dir) = work_dir.to_str() else {
            bail!("Cannot convert work_dir to string.");
        };
        let mut work_dir2 = work_dir.as_bytes().to_vec();
        work_dir2.push(0);
        Ok(Some(work_dir2))
    }

    pub fn uninstall_driver() -> ResultType<()> {
        if let Ok(Some(work_dir)) = get_deviceinstaller64_work_dir() {
            if crate::platform::windows::is_x64() {
                log::info!("Uninstalling driver by deviceinstaller64.exe");
                install_if_x86_on_x64(&work_dir, "remove usbmmidd")?;
                // Sleep some time to wait for the driver to be uninstalled.
                std::thread::sleep(Duration::from_secs(2));
                return Ok(());
            }
        }

        log::info!("Uninstalling driver by SetupAPI");
        let mut reboot_required = false;
        let _ = unsafe { win_device::uninstall_driver(HARDWARE_ID, &mut reboot_required)? };
        Ok(())
    }

    // SetupDiCallClassInstaller() will always fail if current_exe() is built as x86 and running on x64.
    // So we need to call another x64 version exe to install and uninstall the driver.
    fn install_if_x86_on_x64(work_dir: &[u8], args: &str) -> ResultType<()> {
        const SW_HIDE: i32 = 0;
        let mut args = args.bytes().collect::<Vec<_>>();
        args.push(0);
        let mut exe_file = INSTALLER_EXE_FILE.bytes().collect::<Vec<_>>();
        exe_file.push(0);
        let hi = unsafe {
            ShellExecuteA(
                null_mut(),
                "open\0".as_ptr() as _,
                exe_file.as_ptr() as _,
                args.as_ptr() as _,
                work_dir.as_ptr() as _,
                SW_HIDE,
            ) as i32
        };
        if hi <= 32 {
            log::error!("Failed to run deviceinstaller: {}", hi);
            bail!("Failed to run deviceinstaller.")
        }
        Ok(())
    }

    // If the driver is installed by "deviceinstaller64.exe", the driver will be installed asynchronously.
    // The caller must wait some time before using the driver.
    // Returns whether this call started driver installation.
    fn check_install_driver(is_async: &mut bool) -> ResultType<bool> {
        let _l = LOCK.lock().unwrap();
        let drivers = windows::get_display_drivers();
        if drivers
            .iter()
            .any(|(s, c)| s == super::AMYUNI_IDD_DEVICE_STRING && *c == 0)
        {
            *is_async = false;
            return Ok(false);
        }

        if let Ok(Some(work_dir)) = get_deviceinstaller64_work_dir() {
            if crate::platform::windows::is_x64() {
                log::info!("Installing driver by deviceinstaller64.exe");
                install_if_x86_on_x64(&work_dir, "install usbmmidd.inf usbmmidd")?;
                *is_async = true;
                return Ok(true);
            }
        }

        let exe_file = std::env::current_exe()?;
        let Some(cur_dir) = exe_file.parent() else {
            bail!("Cannot get parent of current exe file");
        };
        let inf_path = cur_dir.join(INF_PATH);
        if !inf_path.exists() {
            bail!("Driver inf file not found.");
        }
        let inf_path = inf_path.to_string_lossy().to_string();

        log::info!("Installing driver by SetupAPI");
        let mut reboot_required = false;
        let _ =
            unsafe { win_device::install_driver(&inf_path, HARDWARE_ID, &mut reboot_required)? };
        *is_async = false;
        Ok(true)
    }

    pub(super) fn reset_all(when_idle: impl Fn() -> bool) -> ResultType<()> {
        // Privacy recovery can itself remove a monitor. Never hold MONITORS across it.
        crate::privacy_mode::release_if_idle(&when_idle);
        let mut state = MONITORS.lock().unwrap();
        if !when_idle() {
            return Ok(());
        }
        let result = unplug(&mut state, super::IDD_PLUG_OUT_ALL_INDEX, true, false);
        if let Err(err) = &result {
            log::warn!("Cannot release virtual displays on disconnect: {err}");
        }
        *LAST_PLUG_IN_HEADLESS_TIME.lock().unwrap() = None;
        result
    }

    fn active_monitors() -> Vec<String> {
        windows::get_device_names(Some(super::AMYUNI_IDD_DEVICE_STRING))
    }

    fn request_monitor(add: bool) -> Result<(), win_device::DeviceError> {
        let cmd = [if add { 0x10 } else { 0x00 }, 0, 0, 0];
        // The synchronous IOCTL reads this four-byte buffer and has no output.
        unsafe {
            win_device::device_io_control(&INTERFACE_GUID, PLUG_MONITOR_IO_CONTROL_CODE, &cmd, 0)?;
        }
        Ok(())
    }

    // A successful IOCTL only accepts the request. Never claim a display that
    // replaced a different output, or guess which of several changes is ours.
    fn changed_monitor<'a>(before: &[String], after: &'a [String]) -> Option<&'a String> {
        if after.len() != before.len() + 1 || !before.iter().all(|n| after.contains(n)) {
            return None;
        }
        after.iter().find(|n| !before.contains(n))
    }

    fn wait_for_monitor(before: &[String], add: bool, timeout: Duration) -> ResultType<String> {
        let start = Instant::now();
        loop {
            let active = active_monitors();
            let changed = if add {
                changed_monitor(before, &active)
            } else {
                changed_monitor(&active, before)
            };
            if let Some(name) = changed {
                return Ok(name.clone());
            }
            if start.elapsed() >= timeout {
                bail!("Windows did not confirm the virtual display change in time.");
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    impl MonitorState {
        fn refresh(&mut self) -> Vec<String> {
            let active = active_monitors();
            self.retain_active(&active);
            active
        }

        fn retain_active(&mut self, active: &[String]) {
            self.owned
                .retain(|name| active.iter().any(|s| windows::is_device_name(s, name)));
        }

        fn owns(&self, name: &str) -> bool {
            self.owned.iter().any(|s| windows::is_device_name(s, name))
        }

        fn remove(&mut self, before: &[String], timeout: Duration) -> ResultType<()> {
            request_monitor(false)?;
            self.revision = self.revision.wrapping_add(1);
            let removed = wait_for_monitor(before, false, timeout)?;
            self.owned.retain(|name| name != &removed);
            Ok(())
        }
    }

    fn plug_in_monitor_(is_driver_async_installed: bool, timeout: Duration) -> ResultType<()> {
        let mut state = MONITORS.lock().unwrap();
        let active = state.refresh();
        if active.len() != state.owned.len() {
            bail!("The virtual display is managed by other processes.");
        }
        if active.len() >= VIRTUAL_DISPLAY_MAX_COUNT {
            bail!("There are already {VIRTUAL_DISPLAY_MAX_COUNT} monitors plugged in.");
        }
        let initial = if active.is_empty() {
            reg_display_settings::read_reg_connectivity()
                .ok()
                .map(|r| r.len())
        } else {
            None
        };
        let start = Instant::now();
        loop {
            match request_monitor(true) {
                Ok(()) => break,
                Err(win_device::DeviceError::WinApiLastErr(_, ref err))
                    if is_driver_async_installed
                        && err.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as _)
                        && start.elapsed() < DISPLAY_CHANGE_TIMEOUT =>
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(err) => return Err(err.into()),
            }
        }
        state.revision = state.revision.wrapping_add(1);
        let name = match wait_for_monitor(&active, true, timeout) {
            Ok(name) => name,
            Err(err) => {
                // An inactive first monitor is invisible to enumeration. Undo
                // only that request, never an ambiguous multi-output change.
                if active.is_empty() && active_monitors().is_empty() {
                    request_monitor(false)?;
                }
                return Err(err);
            }
        };
        state.owned.push(name.clone());
        if let Some(initial) = initial {
            let revision = state.revision;
            if let Ok(mode) = crate::platform::current_resolution(&name) {
                let expected = (mode.width, mode.height);
                if expected != (1920, 1080) {
                    std::thread::spawn(move || {
                        set_first_monitor_mode(name, revision, initial, expected)
                    });
                }
            }
        }
        Ok(())
    }

    // Windows records the first topology asynchronously. A later hotplug or
    // an explicit resolution change supersedes the driver's initial mode.
    fn set_first_monitor_mode(name: String, revision: u64, initial: usize, expected: (i32, i32)) {
        for _ in 0..10 {
            if reg_display_settings::read_reg_connectivity().is_ok_and(|r| r.len() > initial) {
                let state = MONITORS.lock().unwrap();
                if state.revision == revision
                    && state.owned.contains(&name)
                    && active_monitors().as_slice() == std::slice::from_ref(&name)
                {
                    if let Err(err) = crate::platform::switch_resolution(
                        &name,
                        1920,
                        1080,
                        crate::platform::ModeChange::InitializeVirtual(expected),
                    ) {
                        log::warn!("Cannot initialize virtual display mode: {err}");
                    }
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    pub fn plug_in_headless() -> ResultType<()> {
        let mut tm = LAST_PLUG_IN_HEADLESS_TIME.lock().unwrap();
        if let Some(tm) = &mut *tm {
            if tm.elapsed() < Duration::from_secs(3) {
                bail!("Plugging in too frequently.");
            }
        }
        *tm = Some(Instant::now());
        drop(tm);
        plug_in_monitor()
    }

    pub fn plug_in_monitor() -> ResultType<()> {
        let mut is_async = false;
        if let Err(e) = check_install_driver(&mut is_async) {
            log::error!("Failed to install driver: {}", e);
            bail!("Failed to install driver.");
        }

        plug_in_monitor_(is_async, DISPLAY_CHANGE_TIMEOUT)
    }

    fn privacy_initialization_capturer(reason: &str) -> ResultType<scrap::Capturer> {
        use scrap::TraitCapturer;

        let started = Instant::now();
        // DXGI allows one duplication per output per process. The video service
        // may already own the physical output; observe the monitor we just created.
        let display = scrap::Display::all()?
            .into_iter()
            .find(|display| is_my_display(&display.name()))
            .ok_or_else(|| {
                hbb_common::anyhow::anyhow!("No active Amyuni display during initialization.")
            })?;
        let display_name = display.name();
        let capturer = scrap::Capturer::new(display)?;
        hbb_common::throttled_log!(
            DIAGNOSTIC_LOG_INTERVAL,
            info,
            "First-use DXGI probe created: display={}, reason={}, elapsed={:?}, gdi={}, pixel_readback=false",
            display_name,
            reason,
            started.elapsed(),
            capturer.is_gdi()
        );
        Ok(capturer)
    }

    // Observe independently: session capture may fall back to GDI during initialization.
    fn wait_for_privacy_display_stability() -> ResultType<()> {
        use scrap::TraitCapturer;
        use std::io::ErrorKind;

        let started = Instant::now();
        let mut capturer = privacy_initialization_capturer("initial");
        let mut stable_since = Instant::now();
        while started.elapsed() < PRIVACY_INITIALIZATION_TIMEOUT {
            let capture = match capturer.as_mut() {
                Ok(capture) if !capture.is_gdi() => capture,
                _ => {
                    hbb_common::throttled_log!(
                        DIAGNOSTIC_LOG_INTERVAL, warn,
                        "Cannot observe DXGI initialization (GDI or error: {:?}); retrying within {:?} first-install wait",
                        capturer.as_ref().err(), PRIVACY_INITIALIZATION_TIMEOUT
                    );
                    drop(capturer);
                    std::thread::sleep(PRIVACY_INITIALIZATION_POLL);
                    capturer = privacy_initialization_capturer("retry");
                    stable_since = Instant::now();
                    continue;
                }
            };
            // A static desktop can time out without losing the duplication interface.
            match capture.probe_frame() {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) if error.kind() == ErrorKind::ConnectionReset => {
                    drop(capturer);
                    capturer = privacy_initialization_capturer("access_lost");
                    stable_since = Instant::now();
                }
                Err(error) => {
                    capturer = Err(error.into());
                    continue;
                }
            }
            if stable_since.elapsed() >= PRIVACY_DISPLAY_STABLE_FOR {
                hbb_common::throttled_log!(
                    DIAGNOSTIC_LOG_INTERVAL,
                    info,
                    "First-use display capture stable for {:?} after {:?}",
                    PRIVACY_DISPLAY_STABLE_FOR,
                    started.elapsed()
                );
                return Ok(());
            }
            std::thread::sleep(PRIVACY_INITIALIZATION_POLL);
        }
        privacy_display_stability_timeout(&capturer)
    }

    fn privacy_display_stability_timeout(capturer: &ResultType<scrap::Capturer>) -> ResultType<()> {
        use scrap::TraitCapturer;

        if matches!(capturer, Ok(capture) if !capture.is_gdi()) {
            bail!("Timed out waiting for display initialization to stabilize.");
        }
        // GDI cannot establish readiness; retain the full-wait fallback only at the deadline.
        hbb_common::throttled_log!(
            DIAGNOSTIC_LOG_INTERVAL, warn,
            "Cannot observe DXGI initialization (GDI or error: {:?}); proceeding after {:?} first-install wait",
            capturer.as_ref().err(), PRIVACY_INITIALIZATION_TIMEOUT
        );
        Ok(())
    }

    fn finish_privacy_initialization() -> ResultType<()> {
        if PRIVACY_INITIALIZATION_PENDING.load(atomic::Ordering::Relaxed) {
            wait_for_privacy_display_stability()?;
            // The full-wait fallback can finish after reset_all removed the output.
            if get_monitor_count() == 0 {
                bail!("No active virtual displays after privacy mode preparation.");
            }
            PRIVACY_INITIALIZATION_PENDING.store(false, atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    fn lock_privacy_preparation<'a>(
        lock: &'a Mutex<()>,
        cancelled: impl Fn() -> bool,
    ) -> ResultType<std::sync::MutexGuard<'a, ()>> {
        // A cancelled first-install worker still finishes initialization. Let retries
        // wait for it, but release cancelled waiters without waiting for the lock.
        loop {
            if cancelled() {
                bail!("Privacy mode preparation cancelled.");
            }
            match lock.try_lock() {
                Ok(preparation) => return Ok(preparation),
                Err(std::sync::TryLockError::WouldBlock) => {
                    std::thread::sleep(PRIVACY_INITIALIZATION_POLL);
                }
                Err(error) => bail!("Privacy mode preparation is unavailable: {}", error),
            }
        }
    }

    fn cleanup_prepared_monitor() -> ResultType<()> {
        let mut state = MONITORS.lock().unwrap();
        let active = state.refresh();
        if active.is_empty() {
            return Ok(());
        }
        if active.len() != 1 || state.owned != active {
            bail!("Cannot identify the prepared privacy display.");
        }
        if windows::get_device_names(None).len() < 2 {
            bail!("This only virtual display cannot be plugged out.");
        }
        state.remove(&active, PRIVACY_MONITOR_TIMEOUT)
    }

    pub fn prepare_privacy_monitor(cancelled: impl Fn() -> bool) -> ResultType<Option<u32>> {
        static PREPARATION_LOCK: Mutex<()> = Mutex::new(());
        let _preparation = lock_privacy_preparation(&PREPARATION_LOCK, &cancelled)?;
        if cancelled() {
            bail!("Privacy mode preparation cancelled.");
        }
        if get_monitor_count() > 0 {
            finish_privacy_initialization()?;
            return Ok(None);
        }
        if windows::get_device_names(None).is_empty() {
            bail!(crate::privacy_mode::NO_PHYSICAL_DISPLAYS);
        }
        let mut is_async = false;
        if check_install_driver(&mut is_async)? {
            PRIVACY_INITIALIZATION_PENDING.store(true, atomic::Ordering::Relaxed);
        }
        plug_in_monitor_(is_async, PRIVACY_MONITOR_TIMEOUT)?;
        // Complete observation even if cancelled, so a retry can reuse the result.
        if let Err(error) = finish_privacy_initialization() {
            let cleanup = cleanup_prepared_monitor();
            hbb_common::throttled_log!(
                DIAGNOSTIC_LOG_INTERVAL,
                error,
                "First-use display initialization failed: {}; cleanup: {:?}",
                error,
                cleanup
            );
            return Err(error);
        }
        if cancelled() {
            cleanup_prepared_monitor()?;
            bail!("Privacy mode preparation cancelled.");
        }
        if get_monitor_count() == 0 {
            if let Err(error) = cleanup_prepared_monitor() {
                bail!(
                    "No active virtual displays; preparation cleanup failed: {}",
                    error
                );
            }
            bail!("No active virtual displays after privacy mode preparation.");
        }
        Ok(Some(PRIVACY_MONITOR_INDEX))
    }

    fn removal_count(
        owned: usize,
        active: usize,
        total: usize,
        all: bool,
        force_all: bool,
        force_one: bool,
    ) -> ResultType<usize> {
        if all && owned == 0 && (force_all || active == 0) {
            return Ok(0);
        }
        if active == 0 {
            bail!("No virtual displays to plug out.");
        }
        // The legacy driver cannot target one of several owners' outputs.
        if active != owned && !(force_one && !all && owned == 0 && active == 1) {
            bail!("The virtual display is managed by other processes.");
        }
        if total < active {
            bail!("Display change in progress");
        }
        let keep_one = total == active && !force_all;
        if keep_one && active == 1 {
            bail!("This only virtual display cannot be plugged out.");
        }
        Ok(if all {
            active - usize::from(keep_one)
        } else {
            1
        })
    }

    pub fn plug_out_monitor(index: i32, force_all: bool, force_one: bool) -> ResultType<()> {
        unplug(&mut MONITORS.lock().unwrap(), index, force_all, force_one)
    }

    fn unplug(
        state: &mut MonitorState,
        index: i32,
        force_all: bool,
        force_one: bool,
    ) -> ResultType<()> {
        let all = index == super::IDD_PLUG_OUT_ALL_INDEX;
        if all && force_all && state.owned.is_empty() {
            return Ok(());
        }
        loop {
            let active = state.refresh();
            let count = removal_count(
                state.owned.len(),
                active.len(),
                windows::get_device_names(None).len(),
                all,
                force_all,
                force_one,
            )?;
            if count == 0 {
                return Ok(());
            }
            state.remove(&active, DISPLAY_CHANGE_TIMEOUT)?;
            if count == 1 {
                return Ok(());
            }
        }
    }

    fn should_unplug_privacy_monitor(name: &str, active: &[String]) -> ResultType<bool> {
        let found = active
            .iter()
            .any(|device| windows::is_device_name(device, name));
        // The Amyuni unplug request takes no monitor identifier.
        if found && active.len() > 1 {
            bail!("Cannot select {name} among multiple active Amyuni displays");
        }
        Ok(found)
    }

    pub(crate) fn recover_privacy_monitor(name: &str) -> ResultType<()> {
        let mut state = MONITORS.lock().unwrap();
        let active = state.refresh();
        if !should_unplug_privacy_monitor(name, &active)? {
            return Ok(());
        }
        if windows::get_device_names(None).len() < 2 {
            bail!("This only virtual display cannot be plugged out.");
        }
        state.remove(&active, PRIVACY_MONITOR_TIMEOUT)
    }

    #[inline]
    pub fn get_monitor_count() -> usize {
        active_monitors().len()
    }

    #[inline]
    pub(super) fn owns(name: &str) -> bool {
        let mut state = MONITORS.lock().unwrap();
        if !state.owns(name) {
            return false;
        }
        state.refresh();
        state.owns(name)
    }

    fn is_my_display(name: &str) -> bool {
        active_monitors()
            .iter()
            .any(|s| windows::is_device_name(s, name))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::mpsc::{channel, RecvTimeoutError};

        #[test]
        fn an_active_amyuni_monitor_must_also_belong_to_this_session() {
            let owned = String::from("DISPLAY1\0");
            let external = String::from("DISPLAY2\0");
            let mut state = MonitorState {
                owned: vec![owned.clone()],
                revision: 0,
            };
            state.retain_active(&[owned, external.clone()]);
            assert!(state.owns("DISPLAY1"));
            assert!(!state.owns("DISPLAY2"));
            state.retain_active(&[external]);
            assert!(!state.owns("DISPLAY1"));
        }

        #[test]
        fn disconnect_rechecks_viewers_under_the_monitor_lock() {
            let checked = std::cell::Cell::new(false);
            reset_all(|| {
                assert!(MONITORS.try_lock().is_err());
                checked.set(true);
                false
            })
            .unwrap();
            assert!(checked.get());
        }

        #[test]
        fn counts_protect_unowned_outputs_and_the_last_visible_display() {
            assert!(removal_count(1, 2, 3, true, true, false).is_err());
            assert!(removal_count(2, 1, 2, true, true, false).is_err());
            assert!(removal_count(1, 1, 1, false, false, false).is_err());
            assert_eq!(removal_count(2, 2, 2, true, false, false).unwrap(), 1);
            assert_eq!(removal_count(2, 2, 3, true, false, false).unwrap(), 2);
            assert_eq!(removal_count(0, 1, 2, true, true, false).unwrap(), 0);
        }

        #[test]
        fn changes_require_one_new_output_and_preserve_existing_names() {
            let old = vec![String::from("A")];
            let mut active = vec![String::from("B")];
            assert_eq!(changed_monitor(&old, &active), None);
            active.push(String::from("C"));
            assert_eq!(changed_monitor(&old, &active), None);
            active[1] = String::from("A");
            assert_eq!(changed_monitor(&old, &active), Some(&active[0]));
            active.push(String::from("C"));
            assert_eq!(changed_monitor(&old, &active), None);
        }

        #[test]
        fn restart_unplugs_only_the_recorded_amyuni_display() {
            let saved = r"\\.\DISPLAY2";
            let display = format!("{saved}\0");
            let other = String::from("\\\\.\\DISPLAY3\0");
            let should_unplug = |active: &[String]| should_unplug_privacy_monitor(saved, active);
            assert!(should_unplug(std::slice::from_ref(&display)).unwrap());
            assert!(!should_unplug(&[]).unwrap());
            assert!(!should_unplug(std::slice::from_ref(&other)).unwrap());
            assert!(!should_unplug(&[other.clone(), String::from("\\\\.\\DISPLAY4\0")]).unwrap());
            assert!(should_unplug(&[display, other]).is_err());
        }

        #[test]
        fn privacy_preparation_waits_and_can_be_cancelled() {
            const PENDING_CHECK: Duration = Duration::from_millis(100);
            const COMPLETION_TIMEOUT: Duration = Duration::from_secs(2);
            for cancel in [false, true] {
                let lock = Mutex::new(());
                let mut held = Some(lock.lock().unwrap());
                let cancelled = atomic::AtomicBool::new(false);
                let (sender, receiver) = channel();
                std::thread::scope(|scope| {
                    scope.spawn(|| {
                        let result = lock_privacy_preparation(&lock, || {
                            cancelled.load(atomic::Ordering::Relaxed)
                        })
                        .map(|_| ());
                        sender.send(result).unwrap();
                    });
                    assert!(matches!(
                        receiver.recv_timeout(PENDING_CHECK),
                        Err(RecvTimeoutError::Timeout)
                    ));
                    if cancel {
                        cancelled.store(true, atomic::Ordering::Relaxed);
                    } else {
                        drop(held.take());
                    }
                    let result = receiver.recv_timeout(COMPLETION_TIMEOUT).unwrap();
                    if cancel {
                        assert!(result.unwrap_err().to_string().contains("cancelled"));
                    } else {
                        result.unwrap();
                    }
                });
            }
        }
    }
}

mod windows {
    use std::ptr::null_mut;
    use winapi::{
        shared::{
            devguid::GUID_DEVCLASS_DISPLAY,
            minwindef::{DWORD, FALSE},
            ntdef::ULONG,
        },
        um::{
            cfgmgr32::{CM_Get_DevNode_Status, CR_SUCCESS},
            cguid::GUID_NULL,
            setupapi::{
                SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
                SetupDiGetDeviceRegistryPropertyW, SP_DEVINFO_DATA,
            },
            wingdi::{
                DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICE_MIRRORING_DRIVER,
            },
            winnt::HANDLE,
            winuser::{EnumDisplayDevicesW, EnumDisplaySettingsExW, ENUM_CURRENT_SETTINGS},
        },
    };

    const DIGCF_PRESENT: DWORD = 0x00000002;
    const SPDRP_DEVICEDESC: DWORD = 0x00000000;
    const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

    #[inline]
    pub(super) fn is_device_name(device_name: &str, name: &str) -> bool {
        device_name.trim_end_matches('\0') == name.trim_end_matches('\0')
    }

    pub(super) fn get_device_names(device_string: Option<&str>) -> Vec<String> {
        let mut device_names = Vec::new();
        let mut dd: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        dd.cb = std::mem::size_of::<DISPLAY_DEVICEW>() as DWORD;
        let mut i_dev_num = 0;
        loop {
            let result = unsafe { EnumDisplayDevicesW(null_mut(), i_dev_num, &mut dd, 0) };
            if result == 0 {
                break;
            }
            i_dev_num += 1;

            if 0 == (dd.StateFlags & DISPLAY_DEVICE_ACTIVE)
                || (dd.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER) > 0
            {
                continue;
            }

            let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
            dm.dmSize = std::mem::size_of::<DEVMODEW>() as _;
            dm.dmDriverExtra = 0;
            let ok = unsafe {
                EnumDisplaySettingsExW(
                    dd.DeviceName.as_ptr(),
                    ENUM_CURRENT_SETTINGS,
                    &mut dm as _,
                    0,
                )
            };
            if ok == FALSE {
                continue;
            }
            if dm.dmPelsHeight == 0 || dm.dmPelsWidth == 0 {
                continue;
            }

            if let (Ok(device_name), Ok(ds)) = (
                String::from_utf16(&dd.DeviceName),
                String::from_utf16(&dd.DeviceString),
            ) {
                if let Some(s) = device_string {
                    if ds.starts_with(s) {
                        device_names.push(device_name);
                    }
                } else {
                    device_names.push(device_name);
                }
            }
        }
        device_names
    }

    pub(super) fn get_display_drivers() -> Vec<(String, u32)> {
        let mut display_drivers: Vec<(String, u32)> = Vec::new();

        let device_info_set = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVCLASS_DISPLAY,
                null_mut(),
                null_mut(),
                DIGCF_PRESENT,
            )
        };

        if device_info_set == INVALID_HANDLE_VALUE {
            println!(
                "Failed to get device information set. Error: {}",
                std::io::Error::last_os_error()
            );
            return display_drivers;
        }

        let mut device_info_data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ClassGuid: GUID_NULL,
            DevInst: 0,
            Reserved: 0,
        };

        let mut device_index = 0;
        loop {
            let result = unsafe {
                SetupDiEnumDeviceInfo(device_info_set, device_index, &mut device_info_data)
            };
            if result == 0 {
                break;
            }

            let mut data_type: DWORD = 0;
            let mut required_size: DWORD = 0;

            // Get the required buffer size for the driver description
            let mut buffer;
            unsafe {
                SetupDiGetDeviceRegistryPropertyW(
                    device_info_set,
                    &mut device_info_data,
                    SPDRP_DEVICEDESC,
                    &mut data_type,
                    null_mut(),
                    0,
                    &mut required_size,
                );

                buffer = vec![0; required_size as usize / 2];
                SetupDiGetDeviceRegistryPropertyW(
                    device_info_set,
                    &mut device_info_data,
                    SPDRP_DEVICEDESC,
                    &mut data_type,
                    buffer.as_mut_ptr() as *mut u8,
                    required_size,
                    null_mut(),
                );
            }

            let Ok(driver_description) = String::from_utf16(&buffer) else {
                println!("Failed to convert driver description to string");
                device_index += 1;
                continue;
            };

            let mut status: ULONG = 0;
            let mut problem_number: ULONG = 0;
            // Get the device status and problem number
            let config_ret = unsafe {
                CM_Get_DevNode_Status(
                    &mut status,
                    &mut problem_number,
                    device_info_data.DevInst,
                    0,
                )
            };
            if config_ret != CR_SUCCESS {
                println!(
                    "Failed to get device status. Error: {}",
                    std::io::Error::last_os_error()
                );
                device_index += 1;
                continue;
            }
            display_drivers.push((driver_description, problem_number));
            device_index += 1;
        }

        unsafe { SetupDiDestroyDeviceInfoList(device_info_set) };
        display_drivers
    }
}
