use std::{collections::HashSet, ffi::c_void, sync::Mutex};

use crate::{
    codec::{enable_vram_option, EncoderApi, EncoderCfg},
    hwcodec::HwCodecConfig,
    AdapterDevice, CodecFormat, EncodeInput, EncodeYuvFormat, Pixfmt,
};
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{
    anyhow::{anyhow, bail, Context},
    bytes::Bytes,
    log, ResultType,
};
pub use hwcodec::common::Driver;
use hwcodec::{
    common::{DataFormat, MAX_GOP},
    vram::{
        decode::{self, DecodeFrame, Decoder},
        encode::{self, EncodeFrame, Encoder},
        Available, DecodeContext, DynamicContext, EncodeContext, FeatureContext,
    },
};

#[cfg(test)]
mod repeat_tests;

// https://www.reddit.com/r/buildapc/comments/d2m4ny/two_graphics_cards_two_monitors/
// https://www.reddit.com/r/techsupport/comments/t2v9u6/dual_monitor_setup_with_dual_gpu/
// https://cybersided.com/two-monitors-two-gpus/
// https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device-getadapterluid#remarks
lazy_static::lazy_static! {
    static ref CPU_CAPTURE_SOURCES: Mutex<HashSet<String>> = Default::default();
}

#[derive(Debug, Clone)]
pub struct VRamEncoderConfig {
    pub device: AdapterDevice,
    pub width: usize,
    pub height: usize,
    pub quality: f32,
    pub feature: FeatureContext,
    pub keyframe_interval: Option<usize>,
}

pub struct VRamEncoder {
    encoder: Encoder,
    pub format: DataFormat,
    ctx: EncodeContext,
    bitrate: u32,
}

impl EncoderApi for VRamEncoder {
    fn new(cfg: EncoderCfg, _i444: bool) -> ResultType<Self>
    where
        Self: Sized,
    {
        match cfg {
            EncoderCfg::VRAM(config) => {
                let bitrate = Self::bitrate(
                    config.feature.data_format,
                    config.width,
                    config.height,
                    config.quality,
                );
                let gop = config.keyframe_interval.unwrap_or(MAX_GOP as _) as i32;
                let ctx = EncodeContext {
                    f: config.feature.clone(),
                    d: DynamicContext {
                        device: Some(config.device.device),
                        width: config.width as _,
                        height: config.height as _,
                        kbitrate: bitrate as _,
                        framerate: 30,
                        gop,
                    },
                };
                match Encoder::new(ctx.clone()) {
                    Ok(encoder) => Ok(VRamEncoder {
                        encoder,
                        ctx,
                        format: config.feature.data_format,
                        bitrate,
                    }),
                    Err(_) => Err(anyhow!(format!("Failed to create encoder"))),
                }
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    fn encode_to_message(
        &mut self,
        frame: EncodeInput,
        ms: i64,
    ) -> ResultType<base::message_proto::VideoFrame> {
        #[cfg(all(windows, feature = "vram"))]
        let repeated = matches!(&frame, EncodeInput::Repeat);
        #[cfg(not(all(windows, feature = "vram")))]
        let repeated = false;
        let (texture, rotation) = if repeated {
            (std::ptr::null_mut(), 0)
        } else {
            frame.texture()?
        };
        if rotation != 0 {
            // to-do: support rotation
            // Both the encoder and display(w,h) information need to be changed.
            bail!("rotation not supported");
        }
        let mut vf = VideoFrame::new();
        let mut frames = Vec::new();
        let result = if repeated {
            self.encode_repeat(ms)
        } else {
            self.encode(texture, ms)
        };
        for frame in result.with_context(|| "Failed to encode")? {
            frames.push(EncodedVideoFrame {
                data: Bytes::from(frame.data),
                pts: frame.pts,
                key: frame.key == 1,
                ..Default::default()
            });
        }
        if repeated && frames.is_empty() {
            return Ok(vf);
        }
        if frames.len() > 0 {
            let frames = EncodedVideoFrames {
                frames: frames.into(),
                ..Default::default()
            };
            match self.format {
                DataFormat::H264 => vf.set_h264s(frames),
                DataFormat::H265 => vf.set_h265s(frames),
                _ => bail!("{:?} not supported", self.format),
            }
            Ok(vf)
        } else {
            Err(anyhow!("no valid frame"))
        }
    }

    fn yuvfmt(&self) -> EncodeYuvFormat {
        // useless
        EncodeYuvFormat {
            pixfmt: Pixfmt::BGRA,
            w: self.ctx.d.width as _,
            h: self.ctx.d.height as _,
            stride: Vec::new(),
            u: 0,
            v: 0,
        }
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        true
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let bitrate = Self::bitrate(
            self.ctx.f.data_format,
            self.ctx.d.width as _,
            self.ctx.d.height as _,
            ratio,
        );
        if bitrate > 0 && bitrate != self.bitrate {
            self.encoder
                .set_bitrate(bitrate as _)
                .map_err(|code| anyhow!("VRAM encoder bitrate update failed: {code:?}"))?;
            self.bitrate = bitrate;
        }
        Ok(())
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }

    fn support_changing_quality(&self) -> bool {
        true
    }

    fn latency_free(&self) -> bool {
        true
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn disable(&self) {
        HwCodecConfig::clear(true, true);
    }
}

impl VRamEncoder {
    pub fn try_get(device: &AdapterDevice, format: CodecFormat) -> Option<FeatureContext> {
        let v: Vec<_> = Self::available(format)
            .drain(..)
            .filter(|e| e.luid == device.luid)
            .collect();
        if v.len() > 0 {
            // prefer ffmpeg
            if let Some(ctx) = v.iter().find(|c| c.driver == Driver::FFMPEG) {
                return Some(ctx.clone());
            }
            Some(v[0].clone())
        } else {
            None
        }
    }

    pub fn available(format: CodecFormat) -> Vec<FeatureContext> {
        if !CPU_CAPTURE_SOURCES.lock().unwrap().is_empty() {
            return vec![];
        }
        let data_format = match format {
            CodecFormat::H264 => DataFormat::H264,
            CodecFormat::H265 => DataFormat::H265,
            _ => return vec![],
        };
        let v: Vec<_> = crate::hwcodec::HwCodecConfig::get()
            .vram_encode
            .drain(..)
            .filter(|c| c.driver == Driver::FFMPEG)
            .filter(|c| c.data_format == data_format)
            .collect();
        if crate::hwcodec::HwRamEncoder::try_get(format).is_some() {
            // has fallback, no need to require all adapters support
            v
        } else {
            let Ok(displays) = crate::Display::all() else {
                log::error!("failed to get displays");
                return vec![];
            };
            if displays.is_empty() {
                log::error!("no display found");
                return vec![];
            }
            let luids = displays
                .iter()
                .map(|d| d.adapter_luid())
                .collect::<Vec<_>>();
            if luids
                .iter()
                .all(|luid| v.iter().any(|f| Some(f.luid) == *luid))
            {
                v
            } else {
                log::info!("not all adapters support {data_format:?}, luids = {luids:?}");
                vec![]
            }
        }
    }

    pub fn encode(
        &mut self,
        texture: *mut c_void,
        ms: i64,
    ) -> ResultType<std::vec::Drain<'_, EncodeFrame>> {
        match self.encoder.encode(texture, ms) {
            Ok(frames) => Ok(frames.drain(..)),
            Err(code) => Err(anyhow!("VRAM encode failed: {}", code)),
        }
    }

    fn encode_repeat(&mut self, ms: i64) -> ResultType<std::vec::Drain<'_, EncodeFrame>> {
        match self.encoder.encode_repeat(ms) {
            Ok(frames) => Ok(frames.drain(..)),
            Err(code) => Err(anyhow!("VRAM repeat encode failed: {}", code)),
        }
    }

    pub fn bitrate(fmt: DataFormat, width: usize, height: usize, ratio: f32) -> u32 {
        crate::hwcodec::HwRamEncoder::calc_bitrate(width, height, ratio, fmt == DataFormat::H264)
    }

    pub fn set_not_use(video_service_name: String, not_use: bool) {
        log::info!("set {video_service_name} not use vram encode to {not_use}");
        let mut sources = CPU_CAPTURE_SOURCES.lock().unwrap();
        if not_use {
            sources.insert(video_service_name);
        } else {
            sources.remove(&video_service_name);
        }
    }
}

// hwcodec polls a D3D11 query with Sleep(1). At the default timer
// resolution that wait can consume most of a frame at 60 Hz. Limit the
// request to the decode call so a paused or idle session holds no timer.
#[cfg(windows)]
struct DecodeTimer;

#[cfg(windows)]
impl DecodeTimer {
    fn acquire() -> Option<Self> {
        // SAFETY: The API takes a period by value. Only successful requests
        // create a guard and each guard releases the same period once.
        (unsafe { winapi::um::timeapi::timeBeginPeriod(1) } == 0).then(|| Self)
    }
}

#[cfg(windows)]
impl Drop for DecodeTimer {
    fn drop(&mut self) {
        // SAFETY: This guard owns one successful 1 ms request.
        unsafe { winapi::um::timeapi::timeEndPeriod(1) };
    }
}

pub struct VRamDecoder {
    decoder: Decoder,
}

impl VRamDecoder {
    // A delayed capability report may upgrade a working RAM decoder once.
    // Devices that failed initialization or texture sharing never enter this path.
    pub(crate) fn take_ready_adapter(
        format: CodecFormat,
        pending: &mut Option<i64>,
    ) -> Option<i64> {
        if pending.is_none() || !HwCodecConfig::already_set() {
            return None;
        }
        let luid = pending.take()?;
        if enable_vram_option(false) && Self::try_get(format, Some(luid)).is_some() {
            Some(luid)
        } else {
            log::debug!("No matching live VRAM decoder for {format:?} on adapter {luid}");
            None
        }
    }

    pub fn try_get(format: CodecFormat, luid: Option<i64>) -> Option<DecodeContext> {
        Self::available(format, luid).into_iter().next()
    }

    pub fn available(format: CodecFormat, luid: Option<i64>) -> Vec<DecodeContext> {
        Self::matching(format, luid).unwrap_or_default()
    }

    // Capability queries are frequent. Only the constructor reports a mismatch.
    fn matching(
        format: CodecFormat,
        luid: Option<i64>,
    ) -> Result<Vec<DecodeContext>, &'static str> {
        let luid = luid.filter(|id| *id != 0).ok_or("missing renderer LUID")?;
        let data_format = match format {
            CodecFormat::H264 => DataFormat::H264,
            CodecFormat::H265 => DataFormat::H265,
            _ => return Err("unsupported codec"),
        };
        let mut contexts = HwCodecConfig::get().vram_decode;
        if contexts.is_empty() {
            return Err("no VRAM decoder capabilities");
        }
        contexts.retain(|c| c.driver == Driver::FFMPEG && c.data_format == data_format);
        if contexts.is_empty() {
            return Err("no FFmpeg decoder for this codec");
        }
        contexts.retain(|c| c.luid == luid);
        Ok(contexts)
    }

    pub fn possible_available_without_check() -> (bool, bool) {
        if !enable_vram_option(false) {
            return (false, false);
        }
        let v = crate::hwcodec::HwCodecConfig::get().vram_decode;
        (
            v.iter()
                .any(|d| d.driver == Driver::FFMPEG && d.data_format == DataFormat::H264),
            v.iter()
                .any(|d| d.driver == Driver::FFMPEG && d.data_format == DataFormat::H265),
        )
    }

    pub fn new(format: CodecFormat, luid: Option<i64>) -> ResultType<Self> {
        let ctx = Self::matching(format, luid)
            .and_then(|v| v.into_iter().next().ok_or("renderer LUID mismatch"))
            .map_err(|reason| {
                anyhow!(
                    "{reason}: format={format:?} luid={luid:?} ipc_ready={}",
                    HwCodecConfig::already_set()
                )
            })?;
        match Decoder::new(ctx) {
            Ok(decoder) => {
                log::info!(
                    "VRAM decoder ready: format={format:?} hwdevice=D3D11VA driver={:?} vendor={:?} luid={}",
                    decoder.ctx.driver,
                    decoder.ctx.vendor,
                    decoder.ctx.luid
                );
                Ok(Self { decoder })
            }
            Err(_) => {
                bail!("FFmpeg D3D11VA init failed: format={format:?} luid={luid:?}");
            }
        }
    }

    fn decode_frames(&mut self, data: &[u8]) -> ResultType<&[DecodeFrame]> {
        #[cfg(windows)]
        let _timer = DecodeTimer::acquire();
        Ok(self
            .decoder
            .decode(data)
            .map_err(|e| anyhow!(e))?
            .as_slice())
    }

    // The backend owns the vector until the next packet. Avoid building a
    // second vector of wrappers when only the last picture will be displayed.
    pub(super) fn decode_last(&mut self, data: &[u8]) -> ResultType<Option<&DecodeFrame>> {
        Ok(self.decode_frames(data)?.last())
    }

    pub fn decode<'a>(&'a mut self, data: &[u8]) -> ResultType<Vec<VRamDecoderImage<'a>>> {
        Ok(self
            .decode_frames(data)?
            .iter()
            .map(|frame| VRamDecoderImage { frame })
            .collect())
    }
}

pub struct VRamDecoderImage<'a> {
    pub frame: &'a DecodeFrame,
}

impl VRamDecoderImage<'_> {}

pub(crate) fn check_available_vram() -> (Vec<FeatureContext>, Vec<DecodeContext>, String) {
    let d = DynamicContext {
        device: None,
        width: 1280,
        height: 720,
        kbitrate: 5000,
        framerate: 60,
        gop: MAX_GOP as _,
    };
    let encoders = encode::available(d);
    let decoders = decode::available();
    let available = Available {
        e: encoders.clone(),
        d: decoders.clone(),
    };
    (
        encoders,
        decoders,
        available.serialize().unwrap_or_default(),
    )
}
