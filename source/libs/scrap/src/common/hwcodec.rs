use crate::{
    codec::{base_bitrate, codec_thread_num, enable_hwcodec_option, EncoderApi, EncoderCfg},
    convert::*,
    CodecFormat, EncodeInput, ImageFormat, ImageRgb, Pixfmt, HW_STRIDE_ALIGN,
};
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{
    anyhow::{anyhow, bail, Context},
    bytes::Bytes,
    log,
    serde_derive::{Deserialize, Serialize},
    serde_json, ResultType,
};
use hwcodec::{
    common::{
        DataFormat, HwcodecErrno,
        Quality::{self, *},
        RateControl::{self, *},
    },
    ffmpeg::{AVHWDeviceType, AVPixelFormat},
    ffmpeg_ram::{
        decode::{DecodeContext, DecodeFrame, Decoder},
        encode::{EncodeContext, EncodeFrame, Encoder},
        CodecInfo, CodecInfos,
    },
};

#[cfg(all(test, windows, feature = "vram"))]
mod tests;

const DEFAULT_PIXFMT: AVPixelFormat = AVPixelFormat::AV_PIX_FMT_NV12;
pub const DEFAULT_FPS: i32 = 30;
const DEFAULT_GOP: i32 = i32::MAX;
const DEFAULT_HW_QUALITY: Quality = Quality_Default;
pub const ERR_HEVC_POC: i32 = HwcodecErrno::HWCODEC_ERR_HEVC_COULD_NOT_FIND_POC as i32;

crate::generate_call_macro!(call_yuv, false);

#[cfg(not(target_os = "android"))]
lazy_static::lazy_static! {
    static ref CONFIG: std::sync::Arc<std::sync::Mutex<Option<HwCodecConfig>>> = Default::default();
    static ref CONFIG_SET_BY_IPC: std::sync::Arc<std::sync::Mutex<bool>> = Default::default();
}

#[derive(Debug, Clone)]
pub struct HwRamEncoderConfig {
    pub name: String,
    pub mc_name: Option<String>,
    pub width: usize,
    pub height: usize,
    pub quality: f32,
    pub keyframe_interval: Option<usize>,
}

pub struct HwRamEncoder {
    encoder: Encoder,
    pub format: DataFormat,
    pub pixfmt: AVPixelFormat,
    bitrate: u32, //kbs
    config: HwRamEncoderConfig,
}

impl EncoderApi for HwRamEncoder {
    fn new(cfg: EncoderCfg, _i444: bool) -> ResultType<Self>
    where
        Self: Sized,
    {
        match cfg {
            EncoderCfg::HWRAM(config) => {
                let rc = Self::rate_control(&config);
                let mut bitrate =
                    Self::bitrate(&config.name, config.width, config.height, config.quality);
                bitrate = Self::check_bitrate_range(&config, bitrate);
                let gop = config.keyframe_interval.unwrap_or(DEFAULT_GOP as _) as i32;
                let ctx = EncodeContext {
                    name: config.name.clone(),
                    mc_name: config.mc_name.clone(),
                    width: config.width as _,
                    height: config.height as _,
                    pixfmt: DEFAULT_PIXFMT,
                    align: HW_STRIDE_ALIGN as _,
                    kbs: bitrate as i32,
                    fps: DEFAULT_FPS,
                    gop,
                    quality: DEFAULT_HW_QUALITY,
                    rc,
                    q: -1,
                    thread_count: codec_thread_num(16) as _, // ffmpeg's thread_count is used for cpu
                };
                let format = match Encoder::format_from_name(config.name.clone()) {
                    Ok(format) => format,
                    Err(_) => {
                        return Err(anyhow!(format!(
                            "failed to get format from name:{}",
                            config.name
                        )))
                    }
                };
                match Encoder::new(ctx.clone()) {
                    Ok(encoder) => Ok(HwRamEncoder {
                        encoder,
                        format,
                        pixfmt: ctx.pixfmt,
                        bitrate,
                        config,
                    }),
                    Err(_) => Err(anyhow!(format!("Failed to create encoder"))),
                }
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    fn encode_to_message(&mut self, input: EncodeInput, ms: i64) -> ResultType<VideoFrame> {
        let mut vf = VideoFrame::new();
        let mut frames = Vec::new();
        for frame in self
            .encode(input.yuv()?, ms)
            .with_context(|| "Failed to encode")?
        {
            frames.push(EncodedVideoFrame {
                data: Bytes::from(frame.data),
                pts: frame.pts,
                key: frame.key == 1,
                ..Default::default()
            });
        }
        if frames.len() > 0 {
            let frames = EncodedVideoFrames {
                frames: frames.into(),
                ..Default::default()
            };
            match self.format {
                DataFormat::H264 => vf.set_h264s(frames),
                DataFormat::H265 => vf.set_h265s(frames),
                _ => bail!("unsupported format: {:?}", self.format),
            }
            Ok(vf)
        } else {
            Err(anyhow!("no valid frame"))
        }
    }

    fn yuvfmt(&self) -> crate::EncodeYuvFormat {
        let pixfmt = if self.pixfmt == AVPixelFormat::AV_PIX_FMT_NV12 {
            Pixfmt::NV12
        } else {
            Pixfmt::I420
        };
        let stride = self
            .encoder
            .linesize
            .clone()
            .drain(..)
            .map(|i| i as usize)
            .collect();
        crate::EncodeYuvFormat {
            pixfmt,
            w: self.encoder.ctx.width as _,
            h: self.encoder.ctx.height as _,
            stride,
            u: self.encoder.offset[0] as _,
            v: if pixfmt == Pixfmt::NV12 {
                0
            } else {
                self.encoder.offset[1] as _
            },
        }
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        false
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let mut bitrate = Self::bitrate(
            &self.config.name,
            self.config.width,
            self.config.height,
            ratio,
        );
        if bitrate > 0 {
            bitrate = Self::check_bitrate_range(&self.config, bitrate);
            if bitrate != self.bitrate {
                self.encoder
                    .set_bitrate(bitrate as _)
                    .map_err(|code| anyhow!("RAM encoder bitrate update failed: {code:?}"))?;
                self.bitrate = bitrate;
            }
        }
        self.config.quality = ratio;
        Ok(())
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }

    fn support_changing_quality(&self) -> bool {
        ["vaapi"].iter().all(|&x| !self.config.name.contains(x))
    }

    fn latency_free(&self) -> bool {
        ["mediacodec", "videotoolbox"]
            .iter()
            .all(|&x| !self.config.name.contains(x))
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn disable(&self) {
        HwCodecConfig::clear(false, true);
    }
}

impl HwRamEncoder {
    pub fn try_get(format: CodecFormat) -> Option<CodecInfo> {
        let mut info = None;
        let best = CodecInfo::prioritized(HwCodecConfig::get().ram_encode);
        match format {
            CodecFormat::H264 => {
                if let Some(v) = best.h264 {
                    info = Some(v);
                }
            }
            CodecFormat::H265 => {
                if let Some(v) = best.h265 {
                    info = Some(v);
                }
            }
            _ => {}
        }
        info
    }

    pub fn encode(&mut self, yuv: &[u8], ms: i64) -> ResultType<Vec<EncodeFrame>> {
        match self.encoder.encode(yuv, ms) {
            Ok(v) => {
                let mut data = Vec::<EncodeFrame>::new();
                data.append(v);
                Ok(data)
            }
            Err(code) => Err(anyhow!("RAM encode failed: {}", code)),
        }
    }

    fn rate_control(_config: &HwRamEncoderConfig) -> RateControl {
        #[cfg(target_os = "android")]
        if _config.name.contains("mediacodec") {
            return RC_VBR;
        }
        RC_CBR
    }

    pub fn bitrate(name: &str, width: usize, height: usize, ratio: f32) -> u32 {
        Self::calc_bitrate(width, height, ratio, name.contains("h264"))
    }

    pub fn calc_bitrate(width: usize, height: usize, ratio: f32, h264: bool) -> u32 {
        let base = base_bitrate(width as _, height as _) as f32 * ratio;
        let threshold = 2000.0;
        let decay_rate = 0.001; // 1000 * 0.001 = 1
        let factor: f32 = if cfg!(target_os = "android") {
            // https://stackoverflow.com/questions/26110337/what-are-valid-bit-rates-to-set-for-mediacodec?rq=3
            if base > threshold {
                1.0 + 4.0 / (1.0 + (base - threshold) * decay_rate)
            } else {
                5.0
            }
        } else if h264 {
            if base > threshold {
                1.0 + 1.0 / (1.0 + (base - threshold) * decay_rate)
            } else {
                2.0
            }
        } else {
            if base > threshold {
                1.0 + 0.5 / (1.0 + (base - threshold) * decay_rate)
            } else {
                1.5
            }
        };
        (base * factor) as u32
    }

    pub fn check_bitrate_range(_config: &HwRamEncoderConfig, bitrate: u32) -> u32 {
        #[cfg(target_os = "android")]
        if _config.name.contains("mediacodec") {
            let info = crate::android::ffi::get_codec_info();
            if let Some(info) = info {
                if let Some(codec) = info
                    .codecs
                    .iter()
                    .find(|c| Some(c.name.clone()) == _config.mc_name && c.is_encoder)
                {
                    if codec.max_bitrate > codec.min_bitrate {
                        if bitrate > codec.max_bitrate {
                            return codec.max_bitrate;
                        }
                        if bitrate < codec.min_bitrate {
                            return codec.min_bitrate;
                        }
                    }
                }
            }
        }
        bitrate
    }
}

pub struct HwRamDecoder {
    decoder: Decoder,
    pub info: CodecInfo,
    trace_rgb: bool,
    last_rgb_time: Option<std::time::Duration>,
}

impl HwRamDecoder {
    fn candidate(format: CodecFormat, codecs: CodecInfos) -> Option<CodecInfo> {
        match format {
            CodecFormat::H264 => codecs.h264,
            CodecFormat::H265 => codecs.h265,
            _ => None,
        }
    }

    pub fn try_get(format: CodecFormat) -> Option<CodecInfo> {
        if enable_hwcodec_option() {
            let best = CodecInfo::prioritized(HwCodecConfig::get().ram_decode);
            if let Some(info) = Self::candidate(format, best) {
                return Some(info);
            }
        }
        Self::candidate(format, CodecInfo::soft())
    }

    pub fn new(format: CodecFormat) -> ResultType<Self> {
        let Some(info) = Self::try_get(format) else {
            bail!("unsupported format: {format:?}");
        };
        let hardware = info.hwdevice != AVHWDeviceType::AV_HWDEVICE_TYPE_NONE;
        match Self::open(format, info) {
            Err(error) if hardware => {
                // A busy device must not invalidate other displays or formats
                // in the process-wide capability list.
                let Some(cpu) = Self::candidate(format, CodecInfo::soft()) else {
                    return Err(error);
                };
                log::warn!("{format:?} hardware decoder unavailable, using software: {error}");
                Self::open(format, cpu)
            }
            result => result,
        }
    }

    fn open(format: CodecFormat, info: CodecInfo) -> ResultType<Self> {
        // hwcodec's FFmpeg RAM decoder forces one thread for every hardware
        // device. Only software decoding uses the CPU-based thread budget.
        let (mode, thread_count) = if info.hwdevice == AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
            ("software", codec_thread_num(16) as i32)
        } else {
            ("hardware", 1)
        };
        let ctx = DecodeContext {
            name: info.name.clone(),
            device_type: info.hwdevice,
            thread_count,
        };
        match Decoder::new(ctx) {
            Ok(decoder) => {
                log::info!(
                    "RAM decoder ready: format={format:?} name={} hwdevice={:?} mode={mode} threads={thread_count}",
                    decoder.ctx.name,
                    decoder.ctx.device_type
                );
                Ok(Self {
                    decoder,
                    info,
                    trace_rgb: std::env::var("GEODOMDESK_MEDIA_TRACE").as_deref() == Ok("1"),
                    last_rgb_time: None,
                })
            }
            Err(_) => {
                bail!(
                    "FFmpeg init failed: name={} hwdevice={:?}",
                    info.name,
                    info.hwdevice
                );
            }
        }
    }

    pub(super) fn output_path(&self) -> &'static str {
        match self.info.hwdevice {
            AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA => "D3D11VA → RAM",
            AVHWDeviceType::AV_HWDEVICE_TYPE_NONE => "CPU",
            _ => "HW → RAM",
        }
    }

    pub(super) fn last_rgb_time(&self) -> Option<std::time::Duration> {
        self.last_rgb_time
    }

    pub fn decode<'a>(&'a mut self, data: &[u8]) -> ResultType<Vec<HwRamDecoderImage<'a>>> {
        let frames = self.decoder.decode(data).map_err(|e| anyhow!(e))?;
        Ok(frames
            .iter()
            .map(|frame| HwRamDecoderImage { frame })
            .collect())
    }

    pub(super) fn decode_to_rgb(
        &mut self,
        packets: &EncodedVideoFrames,
        rgb: &mut ImageRgb,
    ) -> ResultType<bool> {
        self.last_rgb_time = None;
        // The backend clears its output vector on every call. Take ownership
        // without copying. A delayed packet must not erase an earlier picture.
        let mut latest = None;
        for packet in &packets.frames {
            let frames = self.decoder.decode(&packet.data).map_err(|e| anyhow!(e))?;
            if let Some(frame) = frames.pop() {
                latest = Some(frame);
            }
        }
        let Some(frame) = latest else {
            return Ok(false);
        };
        // Hardware readback and plane copies are inside decoder.decode().
        // Only the final RGB conversion can be timed independently.
        let start = self.trace_rgb.then(std::time::Instant::now);
        HwRamDecoderImage { frame: &frame }.to_rgb(rgb)?;
        self.last_rgb_time = start.map(|t| t.elapsed());
        Ok(true)
    }
}

pub struct HwRamDecoderImage<'a> {
    frame: &'a DecodeFrame,
}

impl HwRamDecoderImage<'_> {
    // Preserve the public API for callers with an existing scratch buffer.
    pub fn to_fmt(&self, rgb: &mut ImageRgb, _i420: &mut Vec<u8>) -> ResultType<()> {
        self.to_rgb(rgb)
    }

    fn to_rgb(&self, rgb: &mut ImageRgb) -> ResultType<()> {
        let frame = self.frame;
        let (width, height) = (frame.width, frame.height);
        let align = rgb.align();
        if width <= 0 || height <= 0 || !align.is_power_of_two() {
            bail!("invalid decoded image dimensions or alignment");
        }
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let fits = |index: usize, bytes: usize, rows: usize| {
            frame
                .linesize
                .get(index)
                .zip(frame.data.get(index))
                .is_some_and(|(&stride, data)| {
                    stride > 0 && stride as usize >= bytes && data.len() / stride as usize >= rows
                })
        };
        let nv12 = match frame.pixfmt {
            AVPixelFormat::AV_PIX_FMT_NV12 => true,
            AVPixelFormat::AV_PIX_FMT_YUV420P => false,
        };
        let chroma_ok = if nv12 {
            fits(1, cw * 2, ch)
        } else {
            fits(1, cw, ch) && fits(2, cw, ch)
        };
        if !fits(0, w, h) || !chroma_ok {
            bail!("incomplete decoded image planes");
        }
        let stride = w
            .checked_mul(4)
            .and_then(|row| row.checked_add(align - 1))
            .map(|row| row & !(align - 1))
            .filter(|&row| row <= i32::MAX as usize)
            .ok_or_else(|| anyhow!("invalid RGB stride"))?;
        let len = h
            .checked_mul(stride)
            .ok_or_else(|| anyhow!("invalid RGB size"))?;
        rgb.raw.resize(len, 0);
        // The pinned libyuv converts padded NV12 directly. No per-frame
        // FFmpeg layout query, Y-plane copy or full I420 scratch is needed.
        if nv12 {
            let convert = match rgb.fmt() {
                ImageFormat::ARGB => NV12ToARGB,
                ImageFormat::ABGR => NV12ToABGR,
                _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
            };
            call_yuv!(convert(
                frame.data[0].as_ptr(),
                frame.linesize[0],
                frame.data[1].as_ptr(),
                frame.linesize[1],
                rgb.raw.as_mut_ptr(),
                stride as _,
                width,
                height,
            ));
        } else {
            let convert = match rgb.fmt() {
                ImageFormat::ARGB => I420ToARGB,
                ImageFormat::ABGR => I420ToABGR,
                _ => bail!("unsupported format: {:?} -> {:?}", frame.pixfmt, rgb.fmt()),
            };
            call_yuv!(convert(
                frame.data[0].as_ptr(),
                frame.linesize[0],
                frame.data[1].as_ptr(),
                frame.linesize[1],
                frame.data[2].as_ptr(),
                frame.linesize[2],
                rgb.raw.as_mut_ptr(),
                stride as _,
                width,
                height,
            ));
        }
        rgb.w = w;
        rgb.h = h;
        Ok(())
    }
}

#[cfg(test)]
mod rgb_tests {
    use super::*;

    fn images(width: i32, height: i32) -> (DecodeFrame, DecodeFrame) {
        let (w, h) = (width as usize, height as usize);
        let stride = (w + 15) & !15;
        let uv_len = stride * h.div_ceil(2);
        let y: Vec<u8> = (0..stride * h).map(|n| (n * 37 + 91) as u8).collect();
        let uv: Vec<u8> = (0..uv_len).map(|n| (n * 67 + 3) as u8).collect();
        let u = uv.iter().step_by(2).copied().collect();
        let v = uv.iter().skip(1).step_by(2).copied().collect();
        let stride = stride as i32;
        let nv12 = DecodeFrame {
            width,
            height,
            pixfmt: AVPixelFormat::AV_PIX_FMT_NV12,
            data: vec![y.clone(), uv],
            linesize: vec![stride, stride],
            key: true,
        };
        let planar = DecodeFrame {
            width,
            height,
            pixfmt: AVPixelFormat::AV_PIX_FMT_YUV420P,
            data: vec![y, u, v],
            linesize: vec![stride, stride / 2, stride / 2],
            key: true,
        };
        (nv12, planar)
    }

    #[test]
    fn padded_nv12_matches_planar_in_both_channel_orders() {
        for (w, h) in [(5, 3), (1366, 9), (1920, 16)] {
            let (nv12, planar) = images(w, h);
            for fmt in [ImageFormat::ABGR, ImageFormat::ARGB] {
                for align in [1, 64] {
                    let mut a = ImageRgb::new(fmt, align);
                    let mut b = ImageRgb::new(fmt, align);
                    HwRamDecoderImage { frame: &nv12 }.to_rgb(&mut a).unwrap();
                    HwRamDecoderImage { frame: &planar }.to_rgb(&mut b).unwrap();
                    assert_eq!((a.w, a.h), (w as usize, h as usize));
                    assert!(
                        a.raw == b.raw,
                        "{}x{}, {:?}, align {}",
                        w, h, fmt, align
                    );
                }
            }
        }
    }

    #[test]
    fn malformed_frames_leave_the_last_picture_intact() {
        let (mut nv12, mut planar) = images(5, 3);
        let mut rgb = ImageRgb::new(ImageFormat::ABGR, 1);
        HwRamDecoderImage { frame: &nv12 }.to_rgb(&mut rgb).unwrap();
        let old = rgb.clone();
        nv12.linesize[1] = 5; // Odd luma width needs a final pair of UV samples.
        planar.data[2].pop();
        for frame in [&nv12, &planar] {
            assert!(HwRamDecoderImage { frame }.to_rgb(&mut rgb).is_err());
            assert_eq!((rgb.w, rgb.h, &rgb.raw), (old.w, old.h, &old.raw));
        }
        nv12.linesize[1] = 16;
        HwRamDecoderImage { frame: &nv12 }.to_rgb(&mut rgb).unwrap();
        assert_eq!(old.raw, rgb.raw);
    }
}

#[cfg(target_os = "android")]
fn get_mime_type(codec: DataFormat) -> &'static str {
    match codec {
        DataFormat::VP8 => "video/x-vnd.on2.vp8",
        DataFormat::VP9 => "video/x-vnd.on2.vp9",
        DataFormat::AV1 => "video/av01",
        DataFormat::H264 => "video/avc",
        DataFormat::H265 => "video/hevc",
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct HwCodecConfig {
    #[serde(default)]
    pub signature: u64,
    #[serde(default)]
    pub ram_encode: Vec<CodecInfo>,
    #[serde(default)]
    pub ram_decode: Vec<CodecInfo>,
    #[cfg(feature = "vram")]
    #[serde(default)]
    pub vram_encode: Vec<hwcodec::vram::FeatureContext>,
    #[cfg(feature = "vram")]
    #[serde(default)]
    pub vram_decode: Vec<hwcodec::vram::DecodeContext>,
}

// HwCodecConfig2 is used to store the config in json format,
// confy can't serde HwCodecConfig successfully if the non-first struct Vec is empty due to old toml version.
// struct T { a: Vec<A>, b: Vec<String>} will fail if b is empty, but struct T { a: Vec<String>, b: Vec<String>} is ok.
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
struct HwCodecConfig2 {
    #[serde(default)]
    pub config: String,
}

// ipc server process start check process once, other process get from ipc server once
// install: --server start check process, check process send to --server,  ui get from --server
// portable: ui start check process, check process send to ui
// sciter and unilink: get from ipc server
impl HwCodecConfig {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn set(config: String) {
        let config = serde_json::from_str(&config).unwrap_or_default();
        log::info!("set hwcodec config");
        log::debug!("{config:?}");
        #[cfg(any(windows, target_os = "macos"))]
        hbb_common::config::common_store(
            &HwCodecConfig2 {
                config: serde_json::to_string_pretty(&config).unwrap_or_default(),
            },
            "_hwcodec",
        );
        *CONFIG.lock().unwrap() = Some(config);
        *CONFIG_SET_BY_IPC.lock().unwrap() = true;
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn cached_or_load(
        cache: &std::sync::Mutex<Option<Self>>,
        load: impl FnOnce() -> Option<Self>,
    ) -> Self {
        if let Some(config) = cache.lock().unwrap().as_ref() {
            return config.clone();
        }
        // Disk and adapter queries may block. IPC can publish fresher data meanwhile.
        let loaded = load();
        let mut slot = cache.lock().unwrap();
        if slot.is_none() {
            *slot = loaded;
        }
        slot.clone().unwrap_or_default()
    }

    pub fn get() -> HwCodecConfig {
        #[cfg(target_os = "android")]
        {
            let info = crate::android::ffi::get_codec_info();
            log::info!("all codec info: {info:?}");
            struct T {
                name_prefix: &'static str,
                data_format: DataFormat,
            }
            let ts = vec![
                T {
                    name_prefix: "h264",
                    data_format: DataFormat::H264,
                },
                T {
                    name_prefix: "hevc",
                    data_format: DataFormat::H265,
                },
            ];
            let mut e = vec![];
            if let Some(info) = info {
                ts.iter().for_each(|t| {
                    let codecs: Vec<_> = info
                        .codecs
                        .iter()
                        .filter(|c| {
                            c.is_encoder
                                && c.mime_type.as_str() == get_mime_type(t.data_format)
                                && c.nv12
                                && c.hw == Some(true) //only use hardware codec
                        })
                        .collect();
                    let screen_wh = std::cmp::max(info.w, info.h);
                    let mut best = None;
                    if let Some(codec) = codecs
                        .iter()
                        .find(|c| c.max_width >= screen_wh && c.max_height >= screen_wh)
                    {
                        best = Some(codec.name.clone());
                    } else {
                        // find the max resolution
                        let mut max_area = 0;
                        for codec in codecs.iter() {
                            if codec.max_width * codec.max_height > max_area {
                                best = Some(codec.name.clone());
                                max_area = codec.max_width * codec.max_height;
                            }
                        }
                    }
                    if let Some(best) = best {
                        e.push(CodecInfo {
                            name: format!("{}_mediacodec", t.name_prefix),
                            mc_name: Some(best),
                            format: t.data_format,
                            hwdevice: hwcodec::ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_NONE,
                            priority: 0,
                        });
                    }
                });
            }
            log::debug!("e: {e:?}");
            HwCodecConfig {
                ram_encode: e,
                ..Default::default()
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            Self::cached_or_load(&CONFIG, || {
                let file = hbb_common::config::common_load::<HwCodecConfig2>("_hwcodec");
                let cached: Self = serde_json::from_str(&file.config).ok()?;
                let signature = hwcodec::common::get_gpu_signature();
                if cached.signature != signature {
                    log::info!("gpu signature changed, {} -> {signature}", cached.signature);
                    return None;
                }
                Some(cached)
            })
        }
        #[cfg(target_os = "linux")]
        {
            CONFIG.lock().unwrap().clone().unwrap_or_default()
        }
        #[cfg(target_os = "ios")]
        {
            HwCodecConfig::default()
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn get_set_value() -> Option<HwCodecConfig> {
        let set = CONFIG_SET_BY_IPC.lock().unwrap().clone();
        if set {
            CONFIG.lock().unwrap().clone()
        } else {
            None
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub fn already_set() -> bool {
        CONFIG_SET_BY_IPC.lock().unwrap().clone()
    }

    pub fn clear(vram: bool, encode: bool) {
        log::info!("clear hwcodec config, vram: {vram}, encode: {encode}");
        #[cfg(target_os = "android")]
        crate::android::ffi::clear_codec_info();
        #[cfg(not(target_os = "android"))]
        {
            let mut c = CONFIG.lock().unwrap();
            if let Some(c) = c.as_mut() {
                if vram {
                    #[cfg(feature = "vram")]
                    if encode {
                        c.vram_encode = vec![];
                    } else {
                        c.vram_decode = vec![];
                    }
                } else {
                    if encode {
                        c.ram_encode = vec![];
                    } else {
                        c.ram_decode = vec![];
                    }
                }
            }
        }
        crate::codec::Encoder::update(crate::codec::EncodingUpdate::Check);
    }
}

pub fn check_available_hwcodec() -> String {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    hwcodec::common::setup_parent_death_signal();
    let ctx = EncodeContext {
        name: String::from(""),
        mc_name: None,
        width: 1280,
        height: 720,
        pixfmt: DEFAULT_PIXFMT,
        align: HW_STRIDE_ALIGN as _,
        kbs: 1000,
        fps: DEFAULT_FPS,
        gop: DEFAULT_GOP,
        quality: DEFAULT_HW_QUALITY,
        rc: RC_CBR,
        q: -1,
        thread_count: 4,
    };
    #[cfg(feature = "vram")]
    let vram = crate::vram::check_available_vram();
    #[cfg(feature = "vram")]
    let vram_string = vram.2;
    #[cfg(not(feature = "vram"))]
    let vram_string = "".to_owned();
    let c = HwCodecConfig {
        ram_encode: Encoder::available_encoders(ctx, Some(vram_string)),
        ram_decode: Decoder::available_decoders(),
        #[cfg(feature = "vram")]
        vram_encode: vram.0,
        #[cfg(feature = "vram")]
        vram_decode: vram.1,
        signature: hwcodec::common::get_gpu_signature(),
    };
    log::debug!("{c:?}");
    serde_json::to_string(&c).unwrap_or_default()
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn start_check_process() {
    if !enable_hwcodec_option() || HwCodecConfig::already_set() {
        return;
    }
    use hbb_common::allow_err;
    use std::sync::Once;
    let f = || {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(_) = exe.file_name().to_owned() {
                let arg = "--check-hwcodec-config";
                if let Ok(mut child) = std::process::Command::new(exe).arg(arg).spawn() {
                    #[cfg(windows)]
                    hwcodec::common::child_exit_when_parent_exit(child.id());
                    // wait up to 30 seconds, it maybe slow on windows startup for poorly performing machines
                    for _ in 0..30 {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        if let Ok(Some(_)) = child.try_wait() {
                            break;
                        }
                    }
                    allow_err!(child.kill());
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            log::info!("Check hwcodec config, exit with: {status}")
                        }
                        Ok(None) => {
                            log::info!(
                                "Check hwcodec config, status not ready yet, let's really wait"
                            );
                            let res = child.wait();
                            log::info!("Check hwcodec config, wait result: {res:?}");
                        }
                        Err(e) => {
                            log::error!("Check hwcodec config, error attempting to wait: {e}")
                        }
                    }
                }
            }
        };
    };
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(f);
    });
}
