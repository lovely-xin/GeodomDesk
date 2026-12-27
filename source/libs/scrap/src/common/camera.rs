use std::{io, sync::Mutex};

#[cfg(target_os = "linux")]
use nokhwa::utils::CameraInfo;

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use nokhwa::{
    pixel_format::RgbAFormat,
    query,
    utils::{ApiBackend, CameraIndex, RequestedFormat, RequestedFormatType},
    Camera,
};

use base::message_proto::{DisplayInfo, Resolution};

#[cfg(feature = "vram")]
use crate::AdapterDevice;

use crate::common::{bail, ResultType};
use crate::{Frame, TraitCapturer};
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use crate::{PixelBuffer, Pixfmt};

pub const PRIMARY_CAMERA_IDX: usize = 0;

#[derive(Default)]
struct CameraList {
    displays: Vec<DisplayInfo>,
    #[cfg(target_os = "linux")]
    primary: Option<(CameraInfo, (u64, u64))>,
}

lazy_static::lazy_static! {
    static ref SYNC_CAMERAS: Mutex<CameraList> = Mutex::new(CameraList::default());
}

#[cfg(target_os = "linux")]
fn primary_camera(cameras: &[CameraInfo]) -> Option<&CameraInfo> {
    cameras
        .iter()
        .find(|info| matches!(info.index(), CameraIndex::Index(0)))
        .or_else(|| cameras.first())
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn linux_primary_camera_keeps_the_enumerated_name_and_device_together() {
    let cameras = [
        CameraInfo::new("external", "", "", CameraIndex::Index(2)),
        CameraInfo::new("integrated", "", "", CameraIndex::Index(0)),
    ];
    assert_eq!(primary_camera(&[]), None);
    assert_eq!(primary_camera(&cameras[..1]), Some(&cameras[0]));
    assert_eq!(primary_camera(&cameras), Some(&cameras[1]));
}

#[cfg(target_os = "linux")]
fn camera_node(index: &CameraIndex) -> ResultType<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let CameraIndex::Index(number) = index else {
        bail!("Expected a Video4Linux device index");
    };
    let node = std::fs::metadata(format!("/dev/video{number}"))?;
    Ok((node.dev(), node.ino()))
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
const CAMERA_NOT_SUPPORTED: &str = "This platform doesn't support camera yet";

pub struct Cameras;

// pre-condition
pub fn primary_camera_exists() -> bool {
    Cameras::exists(PRIMARY_CAMERA_IDX)
}

/// nokhwa's AVFoundation query uses `AVCaptureDeviceDiscoverySession`, which exists only on
/// macOS 10.15+. Without it `class!` panics, and the release profile aborts the process.
#[cfg(target_os = "macos")]
pub fn is_camera_supported() -> bool {
    objc::runtime::Class::get("AVCaptureDeviceDiscoverySession").is_some()
}

/// AVFoundation requires the camera permission to be requested (and granted) before any
/// other nokhwa call. Blocks up to 30s while the system prompt is shown.
#[cfg(target_os = "macos")]
fn ensure_macos_camera_permission() -> ResultType<()> {
    if nokhwa::nokhwa_check() {
        return Ok(());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    nokhwa::nokhwa_initialize(move |granted| {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(granted);
        }
    });
    match rx.recv_timeout(std::time::Duration::from_secs(30)) {
        Ok(true) => Ok(()),
        Ok(false) => bail!("Camera permission denied"),
        Err(_) => bail!("Timed out waiting for camera permission"),
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
impl Cameras {
    pub fn all_info() -> ResultType<Vec<DisplayInfo>> {
        #[cfg(target_os = "macos")]
        if !is_camera_supported() {
            return Ok(Vec::new());
        }
        #[cfg(target_os = "macos")]
        ensure_macos_camera_permission()?;
        match query(ApiBackend::Auto) {
            Ok(cameras) => {
                let mut list = SYNC_CAMERAS.lock().unwrap();
                *list = CameraList::default();
                // FIXME: nokhwa returns duplicate info for one physical camera on linux for now.
                // issue: https://github.com/l1npengtul/nokhwa/issues/171
                // Use only one camera as a temporary hack.
                cfg_if::cfg_if! {
                    if #[cfg(target_os = "linux")] {
                        let Some(info) = primary_camera(&cameras) else {
                            bail!("No camera found")
                        };
                        // Logical display 0 need not be /dev/video0.
                        let node = camera_node(info.index())?;
                        let camera = Self::create_camera(info.index())?;
                        if camera_node(info.index())? != node {
                            bail!("Camera changed during enumeration");
                        }
                        list.primary = Some((camera.info().clone(), node));
                        let resolution = camera.resolution();
                        let (width, height) = (resolution.width() as i32, resolution.height() as i32);
                        list.displays.push(DisplayInfo {
                            x: 0,
                            y: 0,
                            name: info.human_name().clone(),
                            width,
                            height,
                            online: true,
                            cursor_embedded: false,
                            scale:1.0,
                            original_resolution: Some(Resolution {
                                width,
                                height,
                                ..Default::default()
                            }).into(),
                            ..Default::default()
                        });
                    } else {
                        let mut x = 0;
                        for info in &cameras {
                            let camera = Self::create_camera(info.index())?;
                            let resolution = camera.resolution();
                            let (width, height) = (resolution.width() as i32, resolution.height() as i32);
                            list.displays.push(DisplayInfo {
                                x,
                                y: 0,
                                name: info.human_name().clone(),
                                width,
                                height,
                                online: true,
                                cursor_embedded: false,
                                scale:1.0,
                                original_resolution: Some(Resolution {
                                    width,
                                    height,
                                    ..Default::default()
                                }).into(),
                                ..Default::default()
                            });
                            x += width;
                        }
                    }
                }
                Ok(list.displays.clone())
            }
            Err(e) => {
                bail!("Query cameras error: {}", e)
            }
        }
    }

    pub fn exists(index: usize) -> bool {
        #[cfg(target_os = "macos")]
        if !is_camera_supported() || !nokhwa::nokhwa_check() {
            return false;
        }
        match query(ApiBackend::Auto) {
            Ok(cameras) => index < cameras.len(),
            _ => return false,
        }
    }

    fn create_camera(index: &CameraIndex) -> ResultType<Camera> {
        #[cfg(target_os = "macos")]
        if !is_camera_supported() {
            bail!("Camera is not supported on this macOS version");
        }
        #[cfg(target_os = "macos")]
        if !nokhwa::nokhwa_check() {
            bail!("Camera permission not granted");
        }
        let format_type = if cfg!(target_os = "linux") {
            RequestedFormatType::None
        } else {
            RequestedFormatType::AbsoluteHighestResolution
        };
        let result = Camera::new(
            index.clone(),
            RequestedFormat::new::<RgbAFormat>(format_type),
        );
        match result {
            Ok(camera) => Ok(camera),
            Err(e) => bail!("create camera{} error:  {}", index, e),
        }
    }

    fn open_selected(index: usize) -> ResultType<Camera> {
        #[cfg(target_os = "linux")]
        {
            let Some((expected, node)) = SYNC_CAMERAS.lock().unwrap().primary.clone() else {
                bail!("No camera selected");
            };
            // A removed device can be replaced by a different one at the same
            // path. Never fall back to the first available device on reopen.
            if index != PRIMARY_CAMERA_IDX || camera_node(expected.index())? != node {
                bail!("Selected camera is no longer available");
            }
            let camera = Self::create_camera(expected.index())?;
            if camera.info() != &expected || camera_node(expected.index())? != node {
                bail!("Selected camera changed");
            }
            Ok(camera)
        }
        #[cfg(not(target_os = "linux"))]
        Self::create_camera(&CameraIndex::Index(index as u32))
    }

    pub fn get_camera_resolution(index: usize) -> ResultType<Resolution> {
        let camera = Self::open_selected(index)?;
        let resolution = camera.resolution();
        Ok(Resolution {
            width: resolution.width() as i32,
            height: resolution.height() as i32,
            ..Default::default()
        })
    }

    pub fn get_sync_cameras() -> Vec<DisplayInfo> {
        SYNC_CAMERAS.lock().unwrap().displays.clone()
    }

    pub fn get_capturer(current: usize) -> ResultType<Box<dyn TraitCapturer>> {
        Ok(Box::new(CameraCapturer::new(current)?))
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
impl Cameras {
    pub fn all_info() -> ResultType<Vec<DisplayInfo>> {
        return Ok(Vec::new());
    }

    pub fn exists(_index: usize) -> bool {
        false
    }

    pub fn get_camera_resolution(_index: usize) -> ResultType<Resolution> {
        bail!(CAMERA_NOT_SUPPORTED);
    }

    pub fn get_sync_cameras() -> Vec<DisplayInfo> {
        vec![]
    }

    pub fn get_capturer(_current: usize) -> ResultType<Box<dyn TraitCapturer>> {
        bail!(CAMERA_NOT_SUPPORTED);
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub struct CameraCapturer {
    camera: Camera,
    data: Vec<u8>,
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
pub struct CameraCapturer;

impl CameraCapturer {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    fn new(current: usize) -> ResultType<Self> {
        let camera = Cameras::open_selected(current)?;
        Ok(CameraCapturer {
            camera,
            data: Vec::new(),
        })
    }

    #[allow(dead_code)]
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    fn new(_current: usize) -> ResultType<Self> {
        bail!(CAMERA_NOT_SUPPORTED);
    }
}

impl TraitCapturer for CameraCapturer {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    fn frame<'a>(&'a mut self, _timeout: std::time::Duration) -> std::io::Result<Frame<'a>> {
        // TODO: move this check outside `frame`.
        if !self.camera.is_stream_open() {
            if let Err(e) = self.camera.open_stream() {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("Camera open stream error: {}", e),
                ));
            }
        }
        match self.camera.frame() {
            Ok(buffer) => {
                match buffer.decode_image::<RgbAFormat>() {
                    Ok(decoded) => {
                        if &self.data == decoded.as_raw() {
                            return Err(io::ErrorKind::WouldBlock.into());
                        }
                        let (width, height) = decoded.dimensions();
                        self.data = decoded.into_raw();
                        cfg_if::cfg_if! {
                            if #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))] {
                                Ok(Frame::PixelBuffer(PixelBuffer::new(
                                    &self.data,
                                    Pixfmt::RGBA,
                                    width as usize,
                                    height as usize,
                                )))
                            } else {
                                Err(io::Error::new(
                                    io::ErrorKind::Other,
                                    format!("Camera is not supported on this platform yet"),
                                ))
                            }
                        }
                    }
                    Err(e) => Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("Camera frame decode error: {}", e),
                    )),
                }
            }
            Err(e) => Err(io::Error::new(
                io::ErrorKind::Other,
                format!("Camera frame error: {}", e),
            )),
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    fn frame<'a>(&'a mut self, _timeout: std::time::Duration) -> std::io::Result<Frame<'a>> {
        Err(io::Error::new(
            io::ErrorKind::Other,
            CAMERA_NOT_SUPPORTED.to_string(),
        ))
    }

    #[cfg(windows)]
    fn is_gdi(&self) -> bool {
        true
    }

    #[cfg(windows)]
    fn set_gdi(&mut self) -> bool {
        true
    }

    #[cfg(feature = "vram")]
    fn device(&self) -> AdapterDevice {
        AdapterDevice::default()
    }

    #[cfg(feature = "vram")]
    fn set_output_texture(&mut self, _texture: bool) {}
}
