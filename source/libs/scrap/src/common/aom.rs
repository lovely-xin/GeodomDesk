#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]
#![allow(improper_ctypes)]
#![allow(dead_code)]

include!(concat!(env!("OUT_DIR"), "/aom_ffi.rs"));

use crate::codec::{base_bitrate, codec_thread_num};
use crate::{codec::EncoderApi, EncodeFrame, STRIDE_ALIGN};
use crate::{common::GoogleImage, generate_call_macro, generate_call_ptr_macro, Error, Result};
use crate::{EncodeInput, EncodeYuvFormat, Pixfmt};
use hbb_common::{
    anyhow::{anyhow, Context},
    bytes::Bytes,
    log, ResultType,
};
use base::message_proto::{Chroma, EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use std::{ptr, slice};

generate_call_macro!(call_aom, false);
generate_call_macro!(call_aom_allow_err, true);
generate_call_ptr_macro!(call_aom_ptr);

impl Default for aom_codec_enc_cfg_t {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

impl Default for aom_codec_ctx_t {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

impl Default for aom_image_t {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AomEncoderConfig {
    pub width: u32,
    pub height: u32,
    pub quality: f32,
    pub keyframe_interval: Option<usize>,
}

pub struct AomEncoder {
    ctx: aom_codec_ctx_t,
    width: usize,
    height: usize,
    i444: bool,
    yuvfmt: EncodeYuvFormat,
    force_keyframe: bool,
    has_encoded: bool,
    live_4k: bool,
    screen_ref: Option<usize>,
    speed: Option<u32>,
}

// https://webrtc.googlesource.com/src/+/refs/heads/main/modules/video_coding/codecs/av1/libaom_av1_encoder.cc
mod webrtc {
    use super::*;

    const kUsageProfile: u32 = AOM_USAGE_REALTIME;
    const kBitDepth: u32 = 8;
    const kLagInFrames: u32 = 0; // No look ahead.
    pub(super) const kTimeBaseDen: i64 = 1000;

    pub(super) fn get_cpu_speed(width: u32, height: u32) -> u32 {
        if width * height <= 320 * 180 {
            8
        } else if width * height <= 640 * 360 {
            9
        } else {
            10
        }
    }

    fn tile_log2(threads: u32) -> std::os::raw::c_uint {
        (threads as f64).log2().ceil() as _
    }

    fn get_super_block_size(width: u32, height: u32, threads: u32) -> aom_superblock_size_t {
        use aom_superblock_size::*;
        let resolution = width * height;
        if threads >= 4 && resolution >= 960 * 540 && resolution < 1920 * 1080 {
            AOM_SUPERBLOCK_SIZE_64X64
        } else {
            AOM_SUPERBLOCK_SIZE_DYNAMIC
        }
    }

    pub fn enc_cfg(
        i: *const aom_codec_iface,
        cfg: AomEncoderConfig,
        i444: bool,
    ) -> ResultType<aom_codec_enc_cfg> {
        let mut c = unsafe { std::mem::MaybeUninit::zeroed().assume_init() };
        call_aom!(aom_codec_enc_config_default(i, &mut c, kUsageProfile));

        // Overwrite default config with input encoder settings & RTC-relevant values.
        c.g_w = cfg.width;
        c.g_h = cfg.height;
        c.g_threads = codec_thread_num(64) as _;
        c.g_timebase.num = 1;
        c.g_timebase.den = kTimeBaseDen as _;
        c.g_input_bit_depth = kBitDepth;
        if let Some(keyframe_interval) = cfg.keyframe_interval {
            c.kf_min_dist = 0;
            c.kf_max_dist = keyframe_interval as _;
        } else {
            c.kf_mode = aom_kf_mode::AOM_KF_DISABLED;
        }
        let (q_min, q_max) = AomEncoder::calc_q_values(cfg.quality);
        c.rc_min_quantizer = q_min;
        c.rc_max_quantizer = q_max;
        c.rc_target_bitrate = AomEncoder::bitrate(cfg.width as _, cfg.height as _, cfg.quality);
        c.rc_undershoot_pct = 50;
        c.rc_overshoot_pct = 50;
        c.rc_buf_initial_sz = 600;
        c.rc_buf_optimal_sz = 600;
        c.rc_buf_sz = 1000;
        c.g_usage = kUsageProfile;
        c.g_error_resilient = 0;
        // Low-latency settings.
        c.rc_end_usage = aom_rc_mode::AOM_CBR; // Constant Bit Rate (CBR) mode
        c.g_pass = aom_enc_pass::AOM_RC_ONE_PASS; // One-pass rate control
        c.g_lag_in_frames = kLagInFrames; // No look ahead when lag equals 0.

        // https://aomedia.googlesource.com/aom/+/refs/tags/v3.6.0/av1/common/enums.h#82
        c.g_profile = if i444 { 1 } else { 0 };

        Ok(c)
    }

    pub fn set_controls(ctx: *mut aom_codec_ctx_t, cfg: &aom_codec_enc_cfg) -> ResultType<()> {
        use aom_tune_content::*;
        use aome_enc_control_id::*;
        macro_rules! call_ctl {
            ($ctx:expr, $av1e:expr, $arg:expr) => {{
                call_aom_allow_err!(aom_codec_control($ctx, $av1e as i32, $arg));
            }};
        }

        call_ctl!(ctx, AOME_SET_CPUUSED, get_cpu_speed(cfg.g_w, cfg.g_h));
        call_ctl!(ctx, AV1E_SET_ENABLE_CDEF, 1);
        call_ctl!(ctx, AV1E_SET_ENABLE_TPL_MODEL, 0);
        call_ctl!(ctx, AV1E_SET_DELTAQ_MODE, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_ORDER_HINT, 0);
        call_ctl!(ctx, AV1E_SET_AQ_MODE, 3);
        call_ctl!(ctx, AOME_SET_MAX_INTRA_BITRATE_PCT, 300);
        call_ctl!(ctx, AV1E_SET_COEFF_COST_UPD_FREQ, 3);
        call_ctl!(ctx, AV1E_SET_MODE_COST_UPD_FREQ, 3);
        call_ctl!(ctx, AV1E_SET_MV_COST_UPD_FREQ, 3);
        // kScreensharing
        call_ctl!(ctx, AV1E_SET_TUNE_CONTENT, AOM_CONTENT_SCREEN);
        call_ctl!(ctx, AV1E_SET_ENABLE_PALETTE, 1);
        let tile_set = if cfg.g_threads == 4 && cfg.g_w == 640 && (cfg.g_h == 360 || cfg.g_h == 480)
        {
            AV1E_SET_TILE_ROWS
        } else {
            AV1E_SET_TILE_COLUMNS
        };
        call_ctl!(ctx, tile_set, tile_log2(cfg.g_threads));
        call_ctl!(ctx, AV1E_SET_ROW_MT, 1);
        call_ctl!(ctx, AV1E_SET_ENABLE_OBMC, 0);
        call_ctl!(ctx, AV1E_SET_NOISE_SENSITIVITY, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_WARPED_MOTION, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_GLOBAL_MOTION, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_REF_FRAME_MVS, 0);
        call_ctl!(
            ctx,
            AV1E_SET_SUPERBLOCK_SIZE,
            get_super_block_size(cfg.g_w, cfg.g_h, cfg.g_threads)
        );
        call_ctl!(ctx, AV1E_SET_ENABLE_CFL_INTRA, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_SMOOTH_INTRA, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_ANGLE_DELTA, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_FILTER_INTRA, 0);
        call_ctl!(ctx, AV1E_SET_INTRA_DEFAULT_TX_ONLY, 1);
        call_ctl!(ctx, AV1E_SET_DISABLE_TRELLIS_QUANT, 1);
        call_ctl!(ctx, AV1E_SET_ENABLE_DIST_WTD_COMP, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_DIFF_WTD_COMP, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_DUAL_FILTER, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_INTERINTRA_COMP, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_INTERINTRA_WEDGE, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_INTRA_EDGE_FILTER, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_INTRABC, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_MASKED_COMP, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_PAETH_INTRA, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_QM, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_RECT_PARTITIONS, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_RESTORATION, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_SMOOTH_INTERINTRA, 0);
        call_ctl!(ctx, AV1E_SET_ENABLE_TX64, 0);
        call_ctl!(ctx, AV1E_SET_MAX_REFERENCE_FRAMES, 3);

        Ok(())
    }
}

impl EncoderApi for AomEncoder {
    fn new(cfg: crate::codec::EncoderCfg, i444: bool) -> ResultType<Self>
    where
        Self: Sized,
    {
        match cfg {
            crate::codec::EncoderCfg::AOM(config) => {
                let i = call_aom_ptr!(aom_codec_av1_cx());
                let c = webrtc::enc_cfg(i, config, i444)?;

                let mut ctx = Default::default();
                // Flag options: AOM_CODEC_USE_PSNR and AOM_CODEC_USE_HIGHBITDEPTH
                let flags: aom_codec_flags_t = 0;
                call_aom!(aom_codec_enc_init_ver(
                    &mut ctx,
                    i,
                    &c,
                    flags,
                    AOM_ENCODER_ABI_VERSION as _
                ));
                webrtc::set_controls(&mut ctx, &c)?;
                Ok(Self {
                    ctx,
                    width: config.width as _,
                    height: config.height as _,
                    i444,
                    yuvfmt: Self::get_yuvfmt(config.width, config.height, i444),
                    force_keyframe: false,
                    has_encoded: false,
                    live_4k: !i444 && config.keyframe_interval.is_none()
                        && u64::from(config.width) * u64::from(config.height) >= 3840 * 2160,
                    screen_ref: None,
                    speed: Some(webrtc::get_cpu_speed(config.width, config.height)),
                })
            }
            _ => Err(anyhow!("encoder type mismatch")),
        }
    }

    fn encode_to_message(&mut self, input: EncodeInput, ms: i64) -> ResultType<VideoFrame> {
        let mut frames = Vec::new();
        for ref frame in self
            .encode(ms, input.yuv()?, STRIDE_ALIGN)
            .with_context(|| "Failed to encode")?
        {
            frames.push(Self::create_frame(frame));
        }
        if frames.len() > 0 {
            Ok(Self::create_video_frame(frames))
        } else {
            Err(anyhow!("no valid frame"))
        }
    }

    fn page_key(&mut self, input: &EncodeInput, ms: i64) -> ResultType<Option<VideoFrame>> {
        if !self.live_4k
            || self.i444
            || (self.width, self.height) != (3840, 2160)
            || self.screen_ref.is_none()
            || self.force_keyframe
            || self.yuvfmt.stride[..3] != [3840, 1920, 1920]
            || (self.yuvfmt.u, self.yuvfmt.v) != (SEED_AREA, SEED_AREA * 5 / 4)
        {
            return Ok(None);
        }
        let src = input
            .yuv()?
            .get(..SEED_AREA * 3 / 2)
            .ok_or_else(|| anyhow!("invalid seed length"))?;
        self.request_keyframe();
        let picture =
            self.encode_to_message(EncodeInput::YUV(&vec![128; SEED_AREA * 3 / 2]), ms)?;
        let packets = &picture.av1s().frames;
        if packets.len() != 1 || !packets[0].key || self.screen_ref.is_none() {
            return Err(anyhow!("independent key required"));
        }
        install_page(&mut self.ctx, src)?;
        Ok(Some(picture))
    }

    fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    fn yuvfmt(&self) -> crate::EncodeYuvFormat {
        self.yuvfmt.clone()
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        false
    }

    fn tune_for_screen(&mut self) -> ResultType<()> {
        if self.live_4k && !self.has_encoded {
            self.screen_ref = Some(0);
        }
        Ok(())
    }

    fn set_cyclic_refresh(&mut self, enabled: bool) -> ResultType<()> {
        // AQ 3 refines a rotating set of blocks, including regions with no damage.
        call_aom!(aom_codec_control(
            &mut self.ctx,
            aome_enc_control_id::AV1E_SET_AQ_MODE as i32,
            if enabled { 3u32 } else { 0u32 }
        ));
        Ok(())
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        let mut c = unsafe { *self.ctx.config.enc.to_owned() };
        let (q_min, q_max) = Self::calc_q_values(ratio);
        c.rc_min_quantizer = q_min;
        c.rc_max_quantizer = q_max;
        c.rc_target_bitrate = Self::bitrate(self.width as _, self.height as _, ratio);
        call_aom!(aom_codec_enc_config_set(&mut self.ctx, &c));
        Ok(())
    }

    fn bitrate(&self) -> u32 {
        let c = unsafe { *self.ctx.config.enc.to_owned() };
        c.rc_target_bitrate
    }

    fn support_changing_quality(&self) -> bool {
        true
    }

    fn latency_free(&self) -> bool {
        true
    }

    fn is_hardware(&self) -> bool {
        false
    }

    fn disable(&self) {}
}

impl AomEncoder {
    // Keep the previous two desktop pictures available to libaom. When a
    // window briefly covers the screen, GOLDEN can still match its contents.
    fn select_screen_refs(&mut self, frame: usize) -> Result<()> {
        let slot = frame & 1;
        let mut refs = aom_svc_ref_frame_config_t {
            reference: [0; 7],
            ref_idx: [(1 - slot) as i32; 7],
            refresh: [0; 8],
        };
        refs.reference[0] = (frame > 0) as i32; // LAST
        refs.reference[3] = (frame > 1) as i32; // GOLDEN
        refs.ref_idx[3] = slot as i32;
        refs.refresh[slot] = 1;
        call_aom!(aom_codec_control(
            &mut self.ctx,
            aome_enc_control_id::AV1E_SET_SVC_REF_FRAME_CONFIG as i32,
            &mut refs as *mut _,
        ));
        Ok(())
    }

    pub fn encode<'a>(&'a mut self, ms: i64, data: &[u8], stride_align: usize) -> Result<EncodeFrames<'a>> {
        let bpp = if self.i444 { 24 } else { 12 };
        if data.len() < self.width * self.height * bpp / 8 {
            return Err(Error::FailedCall("len not enough".to_string()));
        }
        let fmt = if self.i444 {
            aom_img_fmt::AOM_IMG_FMT_I444
        } else {
            aom_img_fmt::AOM_IMG_FMT_I420
        };

        let mut image = Default::default();
        call_aom_ptr!(aom_img_wrap(
            &mut image,
            fmt,
            self.width as _,
            self.height as _,
            stride_align as _,
            data.as_ptr() as _,
        ));
        if let Some(frame) = self.screen_ref {
            if let Err(err) = self.select_screen_refs(frame) {
                log::warn!("AV1 screen references unavailable: {err}");
                // Resume automatic references at a clean boundary.
                self.screen_ref = None;
                self.force_keyframe |= self.has_encoded;
            }
        }
        // At speed 10, libaom can leave a stale 32x32 block even during
        // continuous motion. Keep the faster setting for startup and repairs.
        let base = webrtc::get_cpu_speed(self.width as _, self.height as _);
        let speed = if self.has_encoded && !self.force_keyframe {
            base.min(9)
        } else {
            base
        };
        if self.speed.is_some_and(|current| current != speed) {
            // Some system builds only accept the control at initialization.
            // Keep encoding at the existing speed if the runtime change fails.
            let status = call_aom_allow_err!(aom_codec_control(
                &mut self.ctx,
                aome_enc_control_id::AOME_SET_CPUUSED as i32,
                speed as i32
            ));
            self.speed = (status == aom_codec_err_t::AOM_CODEC_OK).then_some(speed);
        }
        let pts = webrtc::kTimeBaseDen / 1000 * ms;
        let duration = webrtc::kTimeBaseDen / 1000;
        let flags = if std::mem::take(&mut self.force_keyframe) {
            AOM_EFLAG_FORCE_KF
        } else {
            0
        };
        call_aom!(aom_codec_encode(
            &mut self.ctx,
            &image,
            pts as _,
            duration as _, // Duration
            flags as _,
        ));

        if let Some(frame) = &mut self.screen_ref {
            *frame = frame.wrapping_add(1);
        }
        self.has_encoded = true;
        Ok(EncodeFrames {
            ctx: &mut self.ctx,
            iter: ptr::null(),
        })
    }

    #[inline]
    pub fn create_video_frame(frames: Vec<EncodedVideoFrame>) -> VideoFrame {
        let mut vf = VideoFrame::new();
        let av1s = EncodedVideoFrames {
            frames: frames.into(),
            ..Default::default()
        };
        vf.set_av1s(av1s);
        vf
    }

    #[inline]
    fn create_frame(frame: &EncodeFrame) -> EncodedVideoFrame {
        EncodedVideoFrame {
            data: Bytes::from(frame.data.to_vec()),
            key: frame.key,
            pts: frame.pts,
            ..Default::default()
        }
    }

    fn bitrate(width: u32, height: u32, ratio: f32) -> u32 {
        let bitrate = base_bitrate(width, height) as f32;
        (bitrate * ratio) as u32
    }

    #[inline]
    fn calc_q_values(ratio: f32) -> (u32, u32) {
        let b = (ratio * 100.0) as u32;
        let b = std::cmp::min(b, 200);
        let q_min1 = 24;
        let q_min2 = 5;
        let q_max1 = 45;
        let q_max2 = 25;

        let t = b as f32 / 200.0;

        let mut q_min: u32 = ((1.0 - t) * q_min1 as f32 + t * q_min2 as f32).round() as u32;
        let mut q_max = ((1.0 - t) * q_max1 as f32 + t * q_max2 as f32).round() as u32;

        q_min = q_min.clamp(q_min2, q_min1);
        q_max = q_max.clamp(q_max2, q_max1);

        (q_min, q_max)
    }

    fn get_yuvfmt(width: u32, height: u32, i444: bool) -> EncodeYuvFormat {
        let mut img = Default::default();
        let fmt = if i444 {
            aom_img_fmt::AOM_IMG_FMT_I444
        } else {
            aom_img_fmt::AOM_IMG_FMT_I420
        };
        unsafe {
            aom_img_wrap(
                &mut img,
                fmt,
                width as _,
                height as _,
                crate::STRIDE_ALIGN as _,
                0x1 as _,
            );
        }
        let pixfmt = if i444 { Pixfmt::I444 } else { Pixfmt::I420 };
        EncodeYuvFormat {
            pixfmt,
            w: img.w as _,
            h: img.h as _,
            stride: img.stride.map(|s| s as usize).to_vec(),
            u: img.planes[1] as usize - img.planes[0] as usize,
            v: img.planes[2] as usize - img.planes[0] as usize,
        }
    }
}

impl Drop for AomEncoder {
    fn drop(&mut self) {
        unsafe {
            let result = aom_codec_destroy(&mut self.ctx);
            if result != aom_codec_err_t::AOM_CODEC_OK {
                panic!("failed to destroy aom codec");
            }
        }
    }
}

pub struct EncodeFrames<'a> {
    ctx: &'a mut aom_codec_ctx_t,
    iter: aom_codec_iter_t,
}

impl<'a> Iterator for EncodeFrames<'a> {
    type Item = EncodeFrame<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            unsafe {
                let pkt = aom_codec_get_cx_data(self.ctx, &mut self.iter);
                if pkt.is_null() {
                    return None;
                } else if (*pkt).kind == aom_codec_cx_pkt_kind::AOM_CODEC_CX_FRAME_PKT {
                    let f = &(*pkt).data.frame;
                    return Some(Self::Item {
                        data: slice::from_raw_parts(f.buf as _, f.sz as _),
                        key: (f.flags & AOM_FRAME_IS_KEY) != 0,
                        pts: f.pts,
                    });
                } else {
                    // Ignore the packet.
                }
            }
        }
    }
}

pub struct AomDecoder {
    ctx: aom_codec_ctx_t,
}

impl AomDecoder {
    pub fn new() -> Result<Self> {
        let i = call_aom_ptr!(aom_codec_av1_dx());
        let mut ctx = Default::default();
        let cfg = aom_codec_dec_cfg_t {
            threads: codec_thread_num(64) as _,
            w: 0,
            h: 0,
            allow_lowbitdepth: 1,
        };
        call_aom!(aom_codec_dec_init_ver(
            &mut ctx,
            i,
            &cfg,
            0,
            AOM_DECODER_ABI_VERSION as _,
        ));
        Ok(Self { ctx })
    }

    pub fn decode<'a>(&'a mut self, data: &[u8]) -> Result<DecodeFrames<'a>> {
        call_aom!(aom_codec_decode(
            &mut self.ctx,
            data.as_ptr(),
            data.len() as _,
            ptr::null_mut(),
        ));

        Ok(DecodeFrames {
            ctx: &mut self.ctx,
            iter: ptr::null(),
        })
    }

    /// Notify the decoder to return any pending frame
    pub fn flush<'a>(&'a mut self) -> Result<DecodeFrames<'a>> {
        call_aom!(aom_codec_decode(
            &mut self.ctx,
            ptr::null(),
            0,
            ptr::null_mut(),
        ));
        Ok(DecodeFrames {
            ctx: &mut self.ctx,
            iter: ptr::null(),
        })
    }
}

impl Drop for AomDecoder {
    fn drop(&mut self) {
        unsafe {
            let result = aom_codec_destroy(&mut self.ctx);
            if result != aom_codec_err_t::AOM_CODEC_OK {
                panic!("failed to destroy aom codec");
            }
        }
    }
}

pub struct DecodeFrames<'a> {
    ctx: &'a mut aom_codec_ctx_t,
    iter: aom_codec_iter_t,
}

impl<'a> Iterator for DecodeFrames<'a> {
    type Item = Image<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        let img = unsafe { aom_codec_get_frame(self.ctx, &mut self.iter) };
        // The decoder owns the frame list until the next decode (including flush).
        unsafe { img.as_ref() }.map(Image)
    }
}

pub struct Image<'a>(&'a aom_image_t);
impl Image<'_> {
    #[inline]
    pub fn format(&self) -> aom_img_fmt_t {
        self.inner().fmt
    }

    #[inline]
    pub fn inner(&self) -> &aom_image_t {
        self.0
    }
}

impl GoogleImage for Image<'_> {
    #[inline]
    fn width(&self) -> usize {
        self.inner().d_w as _
    }

    #[inline]
    fn height(&self) -> usize {
        self.inner().d_h as _
    }

    #[inline]
    fn stride(&self) -> Vec<i32> {
        self.inner().stride.iter().map(|x| *x as i32).collect()
    }

    #[inline]
    fn planes(&self) -> Vec<*mut u8> {
        self.inner().planes.iter().map(|p| *p as *mut u8).collect()
    }

    fn chroma(&self) -> Chroma {
        match self.inner().fmt {
            aom_img_fmt::AOM_IMG_FMT_I444 => Chroma::I444,
            _ => Chroma::I420,
        }
    }
}

unsafe impl Send for aom_codec_ctx_t {}

const SEED_AREA: usize = 3840 * 2160;
fn install_page(ctx: &mut aom_codec_ctx_t, yuv: &[u8]) -> ResultType<()> {
    if yuv.len() != SEED_AREA * 3 / 2 {
        return Err(anyhow!("unexpected planar length"));
    }
    let mut frame = av1_ref_frame_t {
        idx: 0,
        use_external_ref: 0,
        img: Default::default(),
    };
    let fmt = aom_img_fmt::AOM_IMG_FMT_I420;
    call_aom_ptr!(aom_img_wrap(
        &mut frame.img,
        fmt,
        3840,
        2160,
        64,
        yuv.as_ptr() as _
    ));
    if frame.img.stride[..3] != [3840, 1920, 1920] {
        return Err(anyhow!("unexpected strides"));
    }
    // A new AV1 key refreshes every reference. libaom owns and copies this image.
    call_aom!(aom_codec_control(
        ctx,
        aom_com_control_id::AV1_SET_REFERENCE as i32,
        &mut frame as *mut _
    ));
    for idx in 0..2 {
        let mut installed = av1_ref_frame_t {
            idx,
            use_external_ref: 0,
            img: Default::default(),
        };
        call_aom!(aom_codec_control(
            ctx,
            aom_com_control_id::AV1_GET_REFERENCE as i32,
            &mut installed as *mut _
        ));
        let img = installed.img;
        if img.fmt != fmt || (img.d_w, img.d_h) != (3840, 2160) {
            return Err(anyhow!("unexpected seed geometry"));
        }
        let mut pos = 0;
        for (i, dim) in [(0, 1usize), (1, 2), (2, 2)] {
            let pitch = img.stride[i];
            let width = 3840 / dim;
            if img.planes[i].is_null() || pitch < width as i32 || pitch > 8192 {
                return Err(anyhow!("invalid AV1 pitch"));
            }
            for row in 0..2160 / dim {
                // SAFETY: The current libaom context retains a valid plane until next control/encode.
                let line = unsafe {
                    slice::from_raw_parts(img.planes[i].add(row * (pitch as usize)), width)
                };
                if line != &yuv[pos..pos + width] {
                    return Err(anyhow!("AV1 seed readback mismatch"));
                }
                pos += width;
            }
        }
    }
    Ok(())
}
impl AomDecoder {
    pub(crate) fn load_page(&mut self, key: &[u8], yuv: &[u8]) -> ResultType<()> {
        if key.is_empty() || key.len() > 8192 {
            return Err(anyhow!("wrong picture length"));
        }
        let mut info = aom_codec_stream_info_t {
            w: 0,
            h: 0,
            is_kf: 0,
            number_spatial_layers: 0,
            number_temporal_layers: 0,
            is_annexb: 0,
        };
        let iface = call_aom_ptr!(aom_codec_av1_dx());
        call_aom!(aom_codec_peek_stream_info(
            iface,
            key.as_ptr(),
            key.len(),
            &mut info
        ));
        if (info.w, info.h, info.is_kf) != (3840, 2160, 1) {
            return Err(anyhow!("not an independent 4K picture"));
        }
        // Decode into a fresh context. Never expose a partially installed reference.
        let mut fresh = Self::new()?;
        {
            let mut sequence = fresh.decode(key)?;
            let one = sequence.next().ok_or_else(|| anyhow!("missing keyframe"))?;
            if (one.inner().d_w, one.inner().d_h, one.format())
                != (3840, 2160, aom_img_fmt::AOM_IMG_FMT_I420)
                || sequence.next().is_some()
            {
                return Err(anyhow!("wrong AV1 page geometry"));
            }
        }
        install_page(&mut fresh.ctx, yuv)?;
        *self = fresh;
        Ok(())
    }
}
