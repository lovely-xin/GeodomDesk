//! A software device is the ownership token. Display numbers alone can be reused
//! by Windows after a hotplug and must never be used to remove an adapter.
use ::windows::{
    core::{w, HRESULT, PCWSTR},
    Win32::Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_Device_Interface_PropertyW, SetupCopyOEMInfW, SetupSetNonInteractiveMode,
            CR_SUCCESS, SPOST_PATH, SP_COPY_STYLE,
        },
        Display::{
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
            DISPLAYCONFIG_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
            QDC_ONLY_ACTIVE_PATHS,
        },
        Enumeration::Pnp::{
            SWDeviceCapabilitiesDriverRequired, SWDeviceCapabilitiesRemovable,
            SWDeviceCapabilitiesSilentInstall, SwDeviceClose, SwDeviceCreate, HSWDEVICE,
            SW_DEVICE_CREATE_INFO,
        },
        Properties::{DEVPKEY_Device_InstanceId, DEVPROP_TYPE_STRING},
    },
};
use hbb_common::{
    anyhow::{anyhow, Context},
    bail, ResultType,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    mem::{size_of, size_of_val},
    os::windows::ffi::OsStrExt,
    path::PathBuf,
    sync::{mpsc, Mutex, OnceLock},
    time::{Duration, Instant},
};

const HEADLESS: i32 = 0;
const MAX_SLOT: i32 = 4;

// Keep topology queries independent of potentially slow driver installation.
static CHANGE: Mutex<()> = Mutex::new(());
static ATTACHED: Mutex<BTreeMap<i32, Monitor>> = Mutex::new(BTreeMap::new());

fn directory() -> ResultType<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe
        .parent()
        .context("Missing application directory")?
        .join("virtual_display"))
}

pub(super) fn selected() -> bool {
    static SELECTED: OnceLock<bool> = OnceLock::new();
    *SELECTED.get_or_init(|| {
        cfg!(target_arch = "x86_64")
            && super::is_virtual_display_supported()
            && directory().is_ok_and(|dir| dir.join("MttVDD.inf").is_file())
            && !super::windows::get_display_drivers()
                .iter()
                .any(|(name, problem)| name == super::AMYUNI_IDD_DEVICE_STRING && *problem == 0)
    })
}

fn stage() -> ResultType<()> {
    let dir = directory()?;
    for line in include_str!("../../res/virtual_display/files.sha256").lines() {
        let (hash, name) = line.split_once("  ").context("Invalid driver manifest")?;
        let bytes = std::fs::read(dir.join(name))?;
        if format!("{:x}", Sha256::digest(bytes)) != hash {
            bail!("Virtual display driver files changed. Repair the installation.");
        }
    }
    let inf: Vec<u16> = dir
        .join("MttVDD.inf")
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // Only stage the signed package. PnP binds the new device without replacing
    // any driver already in use by a different application.
    unsafe {
        // The serving process cannot ask a local user to trust a publisher.
        // CHANGE serializes staging. Restore the process setting immediately.
        let previous = SetupSetNonInteractiveMode(true);
        let result = SetupCopyOEMInfW(
            PCWSTR(inf.as_ptr()),
            PCWSTR::null(),
            SPOST_PATH,
            SP_COPY_STYLE(0),
            None,
            None,
            None,
        );
        let _ = SetupSetNonInteractiveMode(previous.as_bool());
        result
    }
    .map_err(|e| {
        anyhow!(
            "Windows could not stage the driver ({:#x}). \
             Ask a local administrator to install virtual_display\\MttVDD.inf and retry.",
            e.code().0
        )
    })
}

type Created = mpsc::Sender<(HRESULT, String)>;

struct Device {
    handle: HSWDEVICE,
    _callback: Box<Created>,
}

// The owning handle moves between workers under CHANGE. No pointer is
// dereferenced on those workers. Windows can close it from any thread.
unsafe impl Send for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        // SwDeviceClose drains the callback before its boxed context is dropped.
        unsafe { SwDeviceClose(self.handle) }
    }
}

unsafe extern "system" fn created(
    _: HSWDEVICE,
    status: HRESULT,
    context: *const c_void,
    id: PCWSTR,
) {
    // The instance ID belongs to PnP and is valid only for this callback.
    let id = if status.is_ok() && !id.is_null() {
        unsafe { id.to_string() }.unwrap_or_default()
    } else {
        String::new()
    };
    let _ = unsafe { &*context.cast::<Created>() }.send((status, id));
}

struct Monitor {
    _device: Device,
    instance: String,
}

impl Monitor {
    fn attach(slot: i32) -> ResultType<Self> {
        let key: Vec<u16> = format!("VirtualDisplay{slot}\0").encode_utf16().collect();
        let info = SW_DEVICE_CREATE_INFO {
            cbSize: size_of::<SW_DEVICE_CREATE_INFO>() as u32,
            pszInstanceId: PCWSTR(key.as_ptr()),
            pszzHardwareIds: w!("MttVDD\0"), // MULTI_SZ
            pszDeviceDescription: w!("GeodomDesk Virtual Display"),
            CapabilityFlags: (SWDeviceCapabilitiesDriverRequired.0
                | SWDeviceCapabilitiesRemovable.0
                | SWDeviceCapabilitiesSilentInstall.0) as u32,
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        // Windows may call created before SwDeviceCreate returns.
        let callback: Box<Created> = Box::new(tx);
        let handle = unsafe {
            SwDeviceCreate(
                w!("GeodomDesk"),
                w!("HTREE\\ROOT\\0"),
                &info,
                None,
                Some(created),
                Some((&*callback as *const Created).cast()),
            )?
        };
        let device = Device {
            handle,
            _callback: callback,
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        let (status, instance) = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .context("Windows did not enumerate the virtual display in time")?;
        status.ok()?;
        if instance.is_empty() {
            bail!("Windows did not return a display instance");
        }
        // Enumeration precedes the actual monitor. Never acknowledge a pending
        // device as an active display, or persist it in the viewer's preferences.
        loop {
            if let Ok(outputs) = active_outputs() {
                if single_output(&outputs, &instance)?.is_some() {
                    return Ok(Self {
                        _device: device,
                        instance,
                    });
                }
            }
            if Instant::now() >= deadline {
                bail!("No active output for this virtual display. Check the driver in Device Manager.");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn single_output<'a>(
    outputs: &'a [(String, String)],
    instance: &str,
) -> ResultType<Option<&'a str>> {
    let mut names = outputs
        .iter()
        .filter(|(id, _)| instance.eq_ignore_ascii_case(id));
    let Some((_, name)) = names.next() else {
        return Ok(None);
    };
    if names.next().is_some() {
        bail!(
            "The virtual adapter has multiple outputs. Use a single-output driver configuration."
        );
    }
    if name.is_empty()
        || outputs.iter().any(|(id, other)| {
            other.eq_ignore_ascii_case(name) && !id.eq_ignore_ascii_case(instance)
        })
    {
        bail!("Extend the display instead of duplicating an existing screen.");
    }
    Ok(Some(name))
}

fn active_outputs() -> ResultType<Vec<(String, String)>> {
    let (mut npaths, mut nmodes) = (0, 0);
    // All arrays below have the lengths passed to the corresponding Windows
    // calls. A concurrent mode change can invalidate the size query.
    unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut npaths, &mut nmodes).ok()?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); npaths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nmodes as usize];
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut npaths,
            paths.as_mut_ptr(),
            &mut nmodes,
            modes.as_mut_ptr(),
            None,
        )
        .ok()?;
        let mut outputs = Vec::new();
        for path in paths.iter().take(npaths as usize) {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                bail!("Display layout is changing.");
            }
            let name = String::from_utf16_lossy(&source.viewGdiDeviceName)
                .trim_end_matches('\0')
                .to_owned();
            let mut adapter = DISPLAYCONFIG_ADAPTER_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
                    size: size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: 0,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut adapter.header) != 0 {
                outputs.push((String::new(), name));
                continue;
            }
            let mut id = [0u16; 200]; // MAX_DEVICE_ID_LEN
            let mut bytes = size_of_val(&id) as u32;
            let mut kind = Default::default();
            if CM_Get_Device_Interface_PropertyW(
                PCWSTR(adapter.adapterDevicePath.as_ptr()),
                &DEVPKEY_Device_InstanceId,
                &mut kind,
                Some(id.as_mut_ptr().cast()),
                &mut bytes,
                0,
            ) != CR_SUCCESS
                || kind != DEVPROP_TYPE_STRING
            {
                outputs.push((String::new(), name));
                continue;
            }
            let instance = String::from_utf16_lossy(&id)
                .trim_end_matches('\0')
                .to_owned();
            outputs.push((instance, name));
        }
        Ok(outputs)
    }
}

// The GDI name can move to a physical monitor after a hotplug. Match it
// against live PnP instances before advertising slots or persisting a mode.
fn live() -> Vec<(i32, String)> {
    if ATTACHED.lock().unwrap().is_empty() {
        return Vec::new();
    }
    let Ok(outputs) = active_outputs() else {
        return Vec::new();
    };
    ATTACHED
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(&slot, monitor)| {
            let name = single_output(&outputs, &monitor.instance).ok()??;
            Some((slot, name.to_owned()))
        })
        .collect()
}

pub(super) fn indices() -> Vec<i32> {
    live()
        .into_iter()
        .filter_map(|(i, _)| (i != HEADLESS).then_some(i))
        .collect()
}

pub(super) fn owns(name: &str) -> bool {
    live()
        .iter()
        .any(|(_, s)| s.eq_ignore_ascii_case(name.trim_end_matches('\0')))
}

fn add(slot: i32) -> ResultType<()> {
    if !crate::platform::is_cur_exe_the_installed()
        || !crate::platform::windows::is_self_service_running()
    {
        bail!("The installed GeodomDesk service is required.");
    }
    let current = ATTACHED
        .lock()
        .unwrap()
        .get(&slot)
        .map(|m| m.instance.clone());
    if let Some(instance) = current {
        if single_output(&active_outputs()?, &instance)?.is_some() {
            return Ok(());
        }
        // Only release our own inactive device. Never look it up by display number.
        let stale = ATTACHED.lock().unwrap().remove(&slot);
        drop(stale);
    }
    stage()?;
    let monitor = Monitor::attach(slot)?;
    ATTACHED.lock().unwrap().insert(slot, monitor);
    Ok(())
}

pub(super) fn headless() -> ResultType<()> {
    let _change = CHANGE
        .try_lock()
        .map_err(|_| anyhow!("Display change in progress"))?;
    add(HEADLESS)
}

fn check_request(slot: i32, on: bool) -> ResultType<()> {
    if !(1..=MAX_SLOT).contains(&slot) && (on || slot != super::IDD_PLUG_OUT_ALL_INDEX) {
        bail!("Invalid virtual display index");
    }
    Ok(())
}

pub(super) fn toggle(slot: i32, on: bool) -> ResultType<()> {
    check_request(slot, on)?;
    let _change = CHANGE
        .try_lock()
        .map_err(|_| anyhow!("Display change in progress"))?;
    if on {
        return add(slot);
    }
    let targets: Vec<_> = ATTACHED
        .lock()
        .unwrap()
        .keys()
        .copied()
        .filter(|&i| i != HEADLESS && (slot == super::IDD_PLUG_OUT_ALL_INDEX || slot == i))
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    let outputs = active_outputs()?;
    let mut map = ATTACHED.lock().unwrap();
    if !outputs.iter().any(|(instance, _)| {
        !instance.is_empty()
            && !targets
                .iter()
                .any(|i| map[i].instance.eq_ignore_ascii_case(instance))
    }) {
        bail!("This only virtual display cannot be plugged out.");
    }
    let pending: Vec<_> = targets.iter().filter_map(|i| map.remove(i)).collect();
    drop(map);
    drop(pending);
    Ok(())
}

pub(super) fn reset(when_idle: impl FnOnce() -> bool) -> bool {
    let _change = CHANGE.lock().unwrap();
    if !when_idle() {
        return false;
    }
    let monitors = std::mem::take(&mut *ATTACHED.lock().unwrap());
    drop(monitors);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_output_must_belong_to_the_reported_instance() {
        let mut paths = vec![("external".to_owned(), "DISPLAY1".to_owned())];
        assert!(single_output(&paths, "mine").unwrap().is_none());
        paths.push(("MINE".to_owned(), "DISPLAY2".to_owned()));
        assert_eq!(single_output(&paths, "mine").unwrap(), Some("DISPLAY2"));
        paths.push(("mine".to_owned(), "DISPLAY3".to_owned()));
        assert!(single_output(&paths, "mine").is_err());
    }

    #[test]
    fn remapped_or_cloned_sources_are_never_mistaken_for_owned_displays() {
        let mut paths = vec![("mine".to_owned(), "DISPLAY2".to_owned())];
        paths[0].1 = "DISPLAY3".to_owned();
        paths.push(("physical".to_owned(), "DISPLAY2".to_owned()));
        assert_eq!(single_output(&paths, "mine").unwrap(), Some("DISPLAY3"));
        paths[0].1 = "DISPLAY2".to_owned();
        assert!(single_output(&paths, "mine").is_err());
        paths.remove(0);
        assert!(single_output(&paths, "mine").unwrap().is_none());
    }

    #[test]
    fn manual_requests_cannot_address_the_headless_slot() {
        for on in [true, false] {
            for i in [i32::MIN, -2, HEADLESS, 5, i32::MAX] {
                assert!(check_request(i, on).is_err());
            }
            for i in 1..=4 {
                assert!(check_request(i, on).is_ok());
            }
            assert_eq!(check_request(-1, on).is_ok(), !on);
        }
    }
}
