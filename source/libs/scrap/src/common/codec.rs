use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex},
    time::Instant,
};

#[cfg(feature = "hwcodec")]
use crate::hwcodec::*;
#[cfg(feature = "mediacodec")]
use crate::mediacodec::{MediaCodecDecoder, H264_DECODER_SUPPORT, H265_DECODER_SUPPORT};
#[cfg(feature = "vram")]
use crate::vram::*;
use crate::{
    aom::{AomDecoder, AomEncoder, AomEncoderConfig},
    vpxcodec::{VpxDecoder, VpxDecoderConfig, VpxEncoder, VpxEncoderConfig, VpxVideoCodecId},
    CodecFormat, EncodeInput, EncodeYuvFormat, ImageRgb, ImageTexture,
};

use base::message_proto::{
    supported_decoding::PreferCodec, video_frame, Chroma, CodecAbility, EncodedVideoFrames,
    SupportedDecoding, SupportedEncoding, VideoFrame,
};
#[cfg(any(
    feature = "hwcodec",
    feature = "mediacodec",
    feature = "vram",
    target_os = "windows"
))]
use hbb_common::config::option2bool;
use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{Config, PeerConfig},
    lazy_static, log,
    sysinfo::System,
    ResultType,
};

mod batch;

lazy_static::lazy_static! {
    static ref PEER_DECODINGS: Arc<Mutex<HashMap<i32, SupportedDecoding>>> = Default::default();
    static ref ENCODING: Mutex<EncodingChoice> = Mutex::new(EncodingChoice {
        format: CodecFormat::VP9, vp9_444: false, av1_444: false,
    });
    static ref THREAD_LOG_TIME: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    static ref USABLE_ENCODING: Arc<Mutex<Option<SupportedEncoding>>> = Arc::new(Mutex::new(None));
}

// The capture loop reads these together. Only a decoder update needs to
// walk the peers, including during a hardware probe or a reconnect.
struct EncodingChoice {
    format: CodecFormat,
    vp9_444: bool,
    av1_444: bool,
}

impl EncodingChoice {
    fn update_chroma(&mut self, decodings: &HashMap<i32, SupportedDecoding>) {
        let prefer = !decodings.is_empty()
            && decodings
                .values()
                .all(|s| s.prefer_chroma == Chroma::I444.into());
        self.vp9_444 = prefer && decodings.values().all(|s| s.i444.vp9);
        self.av1_444 = prefer && decodings.values().all(|s| s.i444.av1);
    }
}

// Votes have already been filtered against the joint decoder and encoder
// capabilities. A tie should not restart a working stream on a map rehash.
fn preferred_codec(votes: impl Iterator<Item = PreferCodec>, current: CodecFormat) -> PreferCodec {
    let mut choices = [
        (PreferCodec::H265, CodecFormat::H265, 0usize),
        (PreferCodec::H264, CodecFormat::H264, 0),
        (PreferCodec::AV1, CodecFormat::AV1, 0),
        (PreferCodec::VP9, CodecFormat::VP9, 0),
        (PreferCodec::VP8, CodecFormat::VP8, 0),
    ];
    for vote in votes {
        if let Some((_, _, count)) = choices.iter_mut().find(|entry| entry.0 == vote) {
            *count += 1;
        }
    }
    choices
        .iter()
        .rev()
        .filter(|entry| entry.2 != 0)
        .max_by_key(|entry| (entry.2, entry.1 == current))
        .map_or(PreferCodec::Auto, |entry| entry.0)
}

pub const ENCODE_NEED_SWITCH: &'static str = "ENCODE_NEED_SWITCH";

#[derive(Debug, Clone)]
pub enum EncoderCfg {
    VPX(VpxEncoderConfig),
    AOM(AomEncoderConfig),
    #[cfg(feature = "hwcodec")]
    HWRAM(HwRamEncoderConfig),
    #[cfg(feature = "vram")]
    VRAM(VRamEncoderConfig),
}

pub trait EncoderApi {
    fn new(cfg: EncoderCfg, i444: bool) -> ResultType<Self>
    where
        Self: Sized;

    fn encode_to_message(&mut self, frame: EncodeInput, ms: i64) -> ResultType<VideoFrame>;

    // Only software AV1 can establish a reference from a lossless screen page.
    fn page_key(&mut self, _src: &EncodeInput, _ms: i64) -> ResultType<Option<VideoFrame>> {
        Ok(None)
    }

    // Only used for a stalled viewer rejoining a running software stream.
    fn request_keyframe(&mut self) {}

    fn yuvfmt(&self) -> EncodeYuvFormat;

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool;

    /// Select screen-specific motion search before encoding the first monitor frame.
    fn tune_for_screen(&mut self) -> ResultType<()> {
        Ok(())
    }

    /// Allow screen encoders to defer refinements of unchanged blocks under congestion.
    fn set_cyclic_refresh(&mut self, _enabled: bool) -> ResultType<()> {
        Ok(())
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()>;

    fn bitrate(&self) -> u32;

    fn support_changing_quality(&self) -> bool;

    fn latency_free(&self) -> bool;

    fn is_hardware(&self) -> bool;

    fn disable(&self);
}

pub struct Encoder {
    pub codec: Box<dyn EncoderApi>,
}

impl Deref for Encoder {
    type Target = Box<dyn EncoderApi>;

    fn deref(&self) -> &Self::Target {
        &self.codec
    }
}

impl DerefMut for Encoder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.codec
    }
}

pub struct Decoder {
    vp8: Option<VpxDecoder>,
    vp9: Option<VpxDecoder>,
    av1: Option<AomDecoder>,
    // One decoder owns one negotiated format. H.264 and H.265 use the same
    // backends and only one backend can be active at a time.
    #[cfg(feature = "hwcodec")]
    ram: Option<HwRamDecoder>,
    #[cfg(feature = "vram")]
    vram: Option<VRamDecoder>,
    #[cfg(feature = "vram")]
    pending_adapter: Option<i64>,
    #[cfg(feature = "mediacodec")]
    media_codec: Option<MediaCodecDecoder>,
    format: CodecFormat,
    valid: bool,
}

#[derive(Debug, Clone)]
pub enum EncodingUpdate {
    Update(i32, SupportedDecoding),
    Remove(i32),
    NewOnlyVP9(i32),
    Check,
}

impl Encoder {
    pub fn new(config: EncoderCfg, i444: bool) -> ResultType<Encoder> {
        log::info!("new encoder: {config:?}, i444: {i444}");
        match config {
            EncoderCfg::VPX(_) => Ok(Encoder {
                codec: Box::new(VpxEncoder::new(config, i444)?),
            }),
            EncoderCfg::AOM(_) => Ok(Encoder {
                codec: Box::new(AomEncoder::new(config, i444)?),
            }),

            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(_) => match HwRamEncoder::new(config, i444) {
                Ok(hw) => Ok(Encoder {
                    codec: Box::new(hw),
                }),
                Err(e) => {
                    log::error!("new hw encoder failed: {e:?}, clear config");
                    HwCodecConfig::clear(false, true);
                    ENCODING.lock().unwrap().format = CodecFormat::VP9;
                    Err(e)
                }
            },
            #[cfg(feature = "vram")]
            EncoderCfg::VRAM(_) => match VRamEncoder::new(config, i444) {
                Ok(tex) => Ok(Encoder {
                    codec: Box::new(tex),
                }),
                Err(e) => {
                    log::error!("new vram encoder failed: {e:?}, clear config");
                    HwCodecConfig::clear(true, true);
                    ENCODING.lock().unwrap().format = CodecFormat::VP9;
                    Err(e)
                }
            },
        }
    }

    pub fn update(update: EncodingUpdate) {
        log::info!("update:{:?}", update);
        let mut decodings = PEER_DECODINGS.lock().unwrap();
        match update {
            EncodingUpdate::Update(id, decoding) => {
                decodings.insert(id, decoding);
            }
            EncodingUpdate::Remove(id) => {
                decodings.remove(&id);
            }
            EncodingUpdate::NewOnlyVP9(id) => {
                decodings.insert(
                    id,
                    SupportedDecoding {
                        ability_vp9: 1,
                        ..Default::default()
                    },
                );
            }
            EncodingUpdate::Check => {}
        }

        let vp8_useable = decodings.len() > 0 && decodings.iter().all(|(_, s)| s.ability_vp8 > 0);
        let av1_useable = decodings.len() > 0
            && decodings.iter().all(|(_, s)| s.ability_av1 > 0)
            && !disable_av1();
        let _all_support_h264_decoding =
            decodings.len() > 0 && decodings.iter().all(|(_, s)| s.ability_h264 > 0);
        let _all_support_h265_decoding =
            decodings.len() > 0 && decodings.iter().all(|(_, s)| s.ability_h265 > 0);
        #[allow(unused_mut)]
        let mut h264vram_encoding = false;
        #[allow(unused_mut)]
        let mut h265vram_encoding = false;
        #[cfg(feature = "vram")]
        if enable_vram_option(true) {
            if _all_support_h264_decoding {
                if VRamEncoder::available(CodecFormat::H264).len() > 0 {
                    h264vram_encoding = true;
                }
            }
            if _all_support_h265_decoding {
                if VRamEncoder::available(CodecFormat::H265).len() > 0 {
                    h265vram_encoding = true;
                }
            }
        }
        #[allow(unused_mut)]
        let mut h264hw_encoding: Option<String> = None;
        #[allow(unused_mut)]
        let mut h265hw_encoding: Option<String> = None;
        #[cfg(feature = "hwcodec")]
        if enable_hwcodec_option() {
            if _all_support_h264_decoding {
                h264hw_encoding =
                    HwRamEncoder::try_get(CodecFormat::H264).map_or(None, |c| Some(c.name));
            }
            if _all_support_h265_decoding {
                h265hw_encoding =
                    HwRamEncoder::try_get(CodecFormat::H265).map_or(None, |c| Some(c.name));
            }
        }
        let h264_useable =
            _all_support_h264_decoding && (h264vram_encoding || h264hw_encoding.is_some());
        let h265_useable =
            _all_support_h265_decoding && (h265vram_encoding || h265hw_encoding.is_some());
        let preferences = decodings
            .iter()
            .filter(|(_, s)| {
                s.prefer == PreferCodec::VP9.into()
                    || s.prefer == PreferCodec::VP8.into() && vp8_useable
                    || s.prefer == PreferCodec::AV1.into() && av1_useable
                    || s.prefer == PreferCodec::H264.into() && h264_useable
                    || s.prefer == PreferCodec::H265.into() && h265_useable
            })
            .map(|(_, s)| s.prefer.enum_value_or(PreferCodec::Auto));
        *USABLE_ENCODING.lock().unwrap() = Some(SupportedEncoding {
            vp8: vp8_useable,
            av1: av1_useable,
            h264: h264_useable,
            h265: h265_useable,
            ..Default::default()
        });

        // auto: h265 > h264 > av1/vp9/vp8
        let av1_test = Config::get_option(base::config::keys::OPTION_AV1_TEST) != "N";
        let mut auto_codec = if av1_useable && av1_test {
            CodecFormat::AV1
        } else {
            CodecFormat::VP9
        };
        if h264_useable {
            auto_codec = CodecFormat::H264;
        }
        if h265_useable {
            auto_codec = CodecFormat::H265;
        }
        if auto_codec == CodecFormat::VP9 || auto_codec == CodecFormat::AV1 {
            let mut system = System::new();
            system.refresh_memory();
            if vp8_useable && system.total_memory() <= 4 * 1024 * 1024 * 1024 {
                // 4 Gb
                auto_codec = CodecFormat::VP8
            }
        }

        let mut choice = ENCODING.lock().unwrap();
        let preference = preferred_codec(preferences, choice.format);
        choice.update_chroma(&decodings);
        choice.format = match preference {
            PreferCodec::VP8 => CodecFormat::VP8,
            PreferCodec::VP9 => CodecFormat::VP9,
            PreferCodec::AV1 => CodecFormat::AV1,
            PreferCodec::H264 => {
                if h264vram_encoding || h264hw_encoding.is_some() {
                    CodecFormat::H264
                } else {
                    auto_codec
                }
            }
            PreferCodec::H265 => {
                if h265vram_encoding || h265hw_encoding.is_some() {
                    CodecFormat::H265
                } else {
                    auto_codec
                }
            }
            PreferCodec::Auto => auto_codec,
        };
        let format = choice.format;
        drop(choice);
        if !decodings.is_empty() {
            log::info!(
                "usable: vp8={vp8_useable}, av1={av1_useable}, h264={h264_useable}, h265={h265_useable}",
            );
            log::info!(
                "connection count: {}, used preference: {:?}, encoder: {:?}",
                decodings.len(),
                preference,
                format
            )
        }
    }

    #[inline]
    pub fn negotiated_codec() -> CodecFormat {
        ENCODING.lock().unwrap().format
    }

    pub fn supported_encoding() -> SupportedEncoding {
        #[allow(unused_mut)]
        let mut encoding = SupportedEncoding {
            vp8: true,
            av1: !disable_av1(),
            i444: Some(CodecAbility {
                vp9: true,
                av1: true,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        #[cfg(feature = "hwcodec")]
        if enable_hwcodec_option() {
            encoding.h264 |= HwRamEncoder::try_get(CodecFormat::H264).is_some();
            encoding.h265 |= HwRamEncoder::try_get(CodecFormat::H265).is_some();
        }
        #[cfg(feature = "vram")]
        if enable_vram_option(true) {
            encoding.h264 |= VRamEncoder::available(CodecFormat::H264).len() > 0;
            encoding.h265 |= VRamEncoder::available(CodecFormat::H265).len() > 0;
        }
        encoding
    }

    pub fn usable_encoding() -> Option<SupportedEncoding> {
        USABLE_ENCODING.lock().unwrap().clone()
    }

    pub fn set_fallback(config: &EncoderCfg) {
        let format = match config {
            EncoderCfg::VPX(vpx) => match vpx.codec {
                VpxVideoCodecId::VP8 => CodecFormat::VP8,
                VpxVideoCodecId::VP9 => CodecFormat::VP9,
            },
            EncoderCfg::AOM(_) => CodecFormat::AV1,
            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(hw) => {
                let name = hw.name.to_lowercase();
                if name.contains("vp8") {
                    CodecFormat::VP8
                } else if name.contains("vp9") {
                    CodecFormat::VP9
                } else if name.contains("av1") {
                    CodecFormat::AV1
                } else if name.contains("h264") {
                    CodecFormat::H264
                } else {
                    CodecFormat::H265
                }
            }
            #[cfg(feature = "vram")]
            EncoderCfg::VRAM(vram) => match vram.feature.data_format {
                hwcodec::common::DataFormat::H264 => CodecFormat::H264,
                hwcodec::common::DataFormat::H265 => CodecFormat::H265,
                _ => {
                    log::error!(
                        "should not reach here, vram not support {:?}",
                        vram.feature.data_format
                    );
                    return;
                }
            },
        };
        let mut current = ENCODING.lock().unwrap();
        if current.format != format {
            log::info!("codec fallback: {:?} -> {:?}", current.format, format);
            current.format = format;
        }
    }

    pub fn negotiated_encoding(config: &EncoderCfg) -> (CodecFormat, bool) {
        let choice = ENCODING.lock().unwrap();
        let i444 = match config {
            EncoderCfg::VPX(vpx) => matches!(vpx.codec, VpxVideoCodecId::VP9) && choice.vp9_444,
            EncoderCfg::AOM(_) => choice.av1_444,
            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(_) => false,
            #[cfg(feature = "vram")]
            EncoderCfg::VRAM(_) => false,
        };
        (choice.format, i444)
    }

    pub fn use_i444(config: &EncoderCfg) -> bool {
        Self::negotiated_encoding(config).1
    }
}

#[cfg(test)]
mod negotiation_tests {
    use super::*;

    #[test]
    fn av1_restores_the_desktop_across_a_new_viewer_keyframe() {
        use crate::{GoogleImage, ImageFormat};
        let (w, h) = (3840usize, 2160usize);
        let cfg = EncoderCfg::AOM(AomEncoderConfig {
            width: w as _,
            height: h as _,
            quality: BR_BALANCED,
            keyframe_interval: None,
        });
        let mut encoder = AomEncoder::new(cfg, false).unwrap();
        encoder.tune_for_screen().unwrap();
        let mut decoder = AomDecoder::new().unwrap();
        let mut input = vec![128; w * h * 3 / 2];
        input[..w * h].fill(16);
        let mut rgb = ImageRgb::new(ImageFormat::Raw, 1);
        // Alternate a panel over the desktop. The marker changes only at
        // the join, so an old reference must not bring the old marker back.
        for id in 0..6 {
            for row in input[..w * h].chunks_exact_mut(w).skip(64).take(256) {
                row[64..960].fill(if id % 2 == 0 { 220 } else { 16 });
                row[1000..1128].fill(if id < 3 { 16 } else { 220 });
            }
            if id == 3 {
                encoder.request_keyframe();
                decoder = AomDecoder::new().unwrap();
            }
            let packet = encoder
                .encode((id * 33) as _, &input, 1)
                .unwrap()
                .next()
                .unwrap();
            if id == 3 {
                assert!(packet.key);
            }
            let image = decoder.decode(packet.data).unwrap().next().unwrap();
            image.to(&mut rgb);
            assert_eq!((rgb.w, rgb.h), (w, h));
            let row = &rgb.raw[175 * w * 3..];
            for (x, light) in [(125, id % 2 == 0), (1040, id >= 3)] {
                let pixel = row[x * 3];
                assert!(if light { pixel > 174 } else { pixel < 82 });
            }
        }
    }

    #[test]
    fn av1_preserves_small_contrast_changes_during_motion() {
        use crate::{GoogleImage, ImageFormat};
        let (w, h) = (2560usize, 1440usize);
        let cfg = EncoderCfg::AOM(AomEncoderConfig {
            width: w as _,
            height: h as _,
            quality: BR_BALANCED,
            keyframe_interval: None,
        });
        let mut encoder = AomEncoder::new(cfg, false).unwrap();
        let mut decoder = AomDecoder::new().unwrap();
        let mut input = vec![128; w * h * 3 / 2];
        input[..w * h].fill(16);
        let mut rgb = ImageRgb::new(ImageFormat::Raw, 1);
        // A binary counter of adjacent light/dark pairs crosses a 32-pixel
        // boundary. In the fast screen mode, 98 could decode as 99.
        for id in 0..=98 {
            if id > 0 {
                for row in input.chunks_exact_mut(w).skip(702).take(44) {
                    for (i, tile) in row[1020..1500].chunks_exact_mut(20).enumerate() {
                        tile.fill(if ((id >> (i / 2)) ^ i) & 1 == 1 {
                            220
                        } else {
                            16
                        });
                    }
                }
            }
            let packet = encoder
                .encode((id * 33) as _, &input, 1)
                .unwrap()
                .next()
                .unwrap();
            let image = decoder.decode(packet.data).unwrap().next().unwrap();
            if id == 98 {
                image.to(&mut rgb);
                assert_eq!((rgb.w, rgb.h), (w, h));
                let row = &rgb.raw[723 * w * 3..];
                assert!(row[1029 * 3] < 82 && row[1049 * 3] > 174);
            }
        }
    }

    #[test]
    fn hidden_tail_preserves_the_last_picture_with_odd_padded_planes() {
        use crate::{GoogleImage, ImageFormat};
        struct Picture(Chroma, [u8; 72]);
        impl GoogleImage for Picture {
            fn width(&self) -> usize {
                5
            }
            fn height(&self) -> usize {
                3
            }
            fn stride(&self) -> Vec<i32> {
                vec![8; 3]
            }
            fn planes(&self) -> Vec<*mut u8> {
                [0, 24, 48]
                    .map(|i| self.1[i..].as_ptr().cast_mut())
                    .to_vec()
            }
            fn chroma(&self) -> Chroma {
                self.0
            }
        }
        for format in [Chroma::I420, Chroma::I444] {
            let image = Picture(format, std::array::from_fn(|i| 7 * (i % 31) as u8));
            let mut expected = ImageRgb::new(ImageFormat::ABGR, 1);
            image.to(&mut expected);
            let mut out = ImageRgb::new(ImageFormat::ABGR, 1);
            let mut batch = batch::Pictures::default();
            batch.push(Some(image), false, &mut out).unwrap();
            batch.push(None::<Picture>, true, &mut out).unwrap();
            let mut chroma = None;
            assert!(batch.finish(&mut out, &mut chroma));
            assert_eq!(chroma, Some(format));
            assert_eq!(out.raw, expected.raw);
        }
    }

    #[test]
    fn same_votes_do_not_restart_the_current_codec() {
        use PreferCodec::{H264, H265, VP9};
        for votes in [[H264, H265], [H265, H264]] {
            assert_eq!(
                preferred_codec(votes.iter().copied(), CodecFormat::H264),
                H264
            );
            assert_eq!(
                preferred_codec(votes.iter().copied(), CodecFormat::VP9),
                H265
            );
        }
        assert_eq!(
            preferred_codec([H264, VP9, VP9].iter().copied(), CodecFormat::H264),
            VP9
        );
        assert_eq!(
            preferred_codec(std::iter::empty(), CodecFormat::H264),
            PreferCodec::Auto
        );
    }

    #[test]
    fn chroma_tracks_join_leave_and_last_disconnect() {
        let mut choice = EncodingChoice {
            format: CodecFormat::VP9,
            vp9_444: false,
            av1_444: false,
        };
        let mut peers = HashMap::from([(
            1,
            SupportedDecoding {
                prefer_chroma: Chroma::I444.into(),
                i444: Some(CodecAbility {
                    vp9: true,
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            },
        )]);
        choice.update_chroma(&peers);
        assert!(choice.vp9_444 && !choice.av1_444);
        peers.insert(2, SupportedDecoding::default());
        choice.update_chroma(&peers);
        assert!(!choice.vp9_444);
        peers.remove(&2);
        choice.update_chroma(&peers);
        assert!(choice.vp9_444);
        peers.clear();
        choice.update_chroma(&peers);
        assert!(!choice.vp9_444 && !choice.av1_444);
    }
}

impl Decoder {
    pub fn load_page(&mut self, key: &[u8], yuv: &[u8]) -> ResultType<()> {
        self.av1
            .as_mut()
            .ok_or_else(|| anyhow!("AV1 required"))?
            .load_page(key, yuv)
    }

    pub fn supported_decodings(
        id_for_perfer: Option<&str>,
        _use_texture_render: bool,
        _luid: Option<i64>,
        mark_unsupported: &Vec<CodecFormat>,
    ) -> SupportedDecoding {
        let (prefer, prefer_chroma) = Self::preference(id_for_perfer);

        #[allow(unused_mut)]
        let mut decoding = SupportedDecoding {
            ability_vp8: 1,
            ability_vp9: 1,
            ability_av1: if disable_av1() { 0 } else { 1 },
            i444: Some(CodecAbility {
                vp9: true,
                av1: true,
                ..Default::default()
            })
            .into(),
            prefer: prefer.into(),
            prefer_chroma: prefer_chroma.into(),
            ..Default::default()
        };
        #[cfg(feature = "hwcodec")]
        {
            decoding.ability_h264 |= if HwRamDecoder::try_get(CodecFormat::H264).is_some() {
                1
            } else {
                0
            };
            decoding.ability_h265 |= if HwRamDecoder::try_get(CodecFormat::H265).is_some() {
                1
            } else {
                0
            };
        }
        #[cfg(feature = "vram")]
        if enable_vram_option(false) && _use_texture_render {
            decoding.ability_h264 |= if VRamDecoder::available(CodecFormat::H264, _luid).len() > 0 {
                1
            } else {
                0
            };
            decoding.ability_h265 |= if VRamDecoder::available(CodecFormat::H265, _luid).len() > 0 {
                1
            } else {
                0
            };
        }
        #[cfg(feature = "mediacodec")]
        if enable_hwcodec_option() {
            decoding.ability_h264 =
                if H264_DECODER_SUPPORT.load(std::sync::atomic::Ordering::SeqCst) {
                    1
                } else {
                    0
                };
            decoding.ability_h265 =
                if H265_DECODER_SUPPORT.load(std::sync::atomic::Ordering::SeqCst) {
                    1
                } else {
                    0
                };
        }
        for unsupported in mark_unsupported {
            match unsupported {
                CodecFormat::VP8 => decoding.ability_vp8 = 0,
                CodecFormat::VP9 => decoding.ability_vp9 = 0,
                CodecFormat::AV1 => decoding.ability_av1 = 0,
                CodecFormat::H264 => decoding.ability_h264 = 0,
                CodecFormat::H265 => decoding.ability_h265 = 0,
                _ => {}
            }
        }
        decoding
    }

    pub fn new(format: CodecFormat, _luid: Option<i64>) -> Decoder {
        log::info!("try create new decoder, format: {format:?}, _luid: {_luid:?}");
        let (mut vp8, mut vp9, mut av1) = (None, None, None);
        #[cfg(feature = "hwcodec")]
        let mut ram = None;
        #[cfg(feature = "vram")]
        let mut vram = None;
        #[cfg(feature = "vram")]
        let mut pending_adapter = None;
        #[cfg(feature = "mediacodec")]
        let mut media_codec = None;
        let mut valid = false;

        match format {
            CodecFormat::VP8 => {
                match VpxDecoder::new(VpxDecoderConfig {
                    codec: VpxVideoCodecId::VP8,
                }) {
                    Ok(v) => vp8 = Some(v),
                    Err(e) => log::error!("create VP8 decoder failed: {}", e),
                }
                valid = vp8.is_some();
            }
            CodecFormat::VP9 => {
                match VpxDecoder::new(VpxDecoderConfig {
                    codec: VpxVideoCodecId::VP9,
                }) {
                    Ok(v) => vp9 = Some(v),
                    Err(e) => log::error!("create VP9 decoder failed: {}", e),
                }
                valid = vp9.is_some();
            }
            CodecFormat::AV1 => {
                match AomDecoder::new() {
                    Ok(v) => av1 = Some(v),
                    Err(e) => log::error!("create AV1 decoder failed: {}", e),
                }
                valid = av1.is_some();
            }
            CodecFormat::H264 | CodecFormat::H265 => {
                #[cfg(feature = "vram")]
                if !enable_hwcodec_option() {
                    log::info!("{format:?} using RAM with hardware codecs disabled");
                } else if !allow_d3d_render() {
                    log::info!("{format:?} using RAM with D3D presentation disabled");
                } else if let Some(luid) = _luid.filter(|id| *id != 0) {
                    if !HwCodecConfig::already_set()
                        && VRamDecoder::try_get(format, Some(luid)).is_none()
                    {
                        pending_adapter = Some(luid);
                        log::info!(
                            "{format:?} using RAM until adapter detection completes, luid={luid}"
                        );
                    } else {
                        match VRamDecoder::new(format, Some(luid)) {
                            Ok(decoder) => vram = Some(decoder),
                            Err(e) => log::warn!("{format:?} VRAM setup failed, using RAM: {e}"),
                        }
                    }
                    valid = vram.is_some();
                } else {
                    log::info!("{format:?} using RAM without a GPU render target");
                }
                #[cfg(feature = "hwcodec")]
                if !valid {
                    match HwRamDecoder::new(format) {
                        Ok(decoder) => ram = Some(decoder),
                        Err(e) => log::error!("create {format:?} RAM decoder failed: {e}"),
                    }
                    valid = ram.is_some();
                }
                #[cfg(feature = "mediacodec")]
                if !valid && enable_hwcodec_option() {
                    media_codec = MediaCodecDecoder::new(format);
                    valid = media_codec.is_some();
                }
            }
            CodecFormat::Unknown => {
                log::error!("unknown codec format, cannot create decoder");
            }
        }
        if !valid {
            log::error!("failed to create {format:?} decoder");
        } else {
            log::info!("create {format:?} decoder success");
        }
        Decoder {
            vp8,
            vp9,
            av1,
            #[cfg(feature = "hwcodec")]
            ram,
            #[cfg(feature = "vram")]
            vram,
            #[cfg(feature = "vram")]
            pending_adapter,
            #[cfg(feature = "mediacodec")]
            media_codec,
            format,
            valid,
        }
    }

    #[cfg(feature = "vram")]
    pub fn take_ready_adapter(&mut self) -> Option<i64> {
        VRamDecoder::take_ready_adapter(self.format, &mut self.pending_adapter)
    }

    pub fn format(&self) -> CodecFormat {
        self.format
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    #[cfg(feature = "vram")]
    pub fn can_present_on(&self, luid: i64) -> bool {
        self.vram.is_some()
            && enable_vram_option(false)
            && VRamDecoder::try_get(self.format, Some(luid)).is_some()
    }

    pub fn output_path(&self) -> Option<&'static str> {
        #[cfg(feature = "vram")]
        if self.vram.is_some() {
            return Some("D3D11VA → GPU");
        }
        #[cfg(feature = "hwcodec")]
        if let Some(decoder) = &self.ram {
            return Some(decoder.output_path());
        }
        #[cfg(feature = "mediacodec")]
        if self.media_codec.is_some() {
            return Some("MediaCodec");
        }
        None
    }

    /// Conversion is timed separately only when the RAM backend has tracing enabled.
    pub fn last_rgb_time(&self) -> Option<std::time::Duration> {
        #[cfg(feature = "hwcodec")]
        if let Some(decoder) = &self.ram {
            return decoder.last_rgb_time();
        }
        None
    }

    /// Only RGB decoders which retain the last decoded picture can batch.
    /// GPU textures and MediaCodec keep their own presentation lifetimes.
    pub fn batch_codec(&self) -> Option<CodecFormat> {
        match self.format {
            CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1 if self.valid => {
                Some(self.format)
            }
            #[cfg(feature = "hwcodec")]
            CodecFormat::H264 | CodecFormat::H265 if self.ram.is_some() => Some(self.format),
            _ => None,
        }
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    pub fn handle_video_frame(
        &mut self,
        frame: &video_frame::Union,
        rgb: &mut ImageRgb,
        _texture: &mut ImageTexture,
        _pixelbuffer: &mut bool,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        match (self.format, frame) {
            (CodecFormat::VP8, video_frame::Union::Vp8s(vp8s)) => {
                if let Some(vp8) = &mut self.vp8 {
                    Decoder::handle_vpxs_video_frame(vp8, vp8s, rgb, chroma)
                } else {
                    bail!("vp8 decoder not available");
                }
            }
            (CodecFormat::VP9, video_frame::Union::Vp9s(vp9s)) => {
                if let Some(vp9) = &mut self.vp9 {
                    Decoder::handle_vpxs_video_frame(vp9, vp9s, rgb, chroma)
                } else {
                    bail!("vp9 decoder not available");
                }
            }
            (CodecFormat::AV1, video_frame::Union::Av1s(av1s)) => {
                if let Some(av1) = &mut self.av1 {
                    Decoder::handle_av1s_video_frame(av1, av1s, rgb, chroma)
                } else {
                    bail!("av1 decoder not available");
                }
            }
            #[cfg(any(feature = "hwcodec", feature = "vram", feature = "mediacodec"))]
            (CodecFormat::H264, video_frame::Union::H264s(packets))
            | (CodecFormat::H265, video_frame::Union::H265s(packets)) => {
                *chroma = Some(Chroma::I420);
                #[cfg(feature = "vram")]
                if let Some(decoder) = &mut self.vram {
                    *_pixelbuffer = false;
                    return Self::handle_vram_video_frame(decoder, packets, _texture);
                }
                #[cfg(feature = "hwcodec")]
                if let Some(decoder) = &mut self.ram {
                    return decoder.decode_to_rgb(packets, rgb);
                }
                #[cfg(feature = "mediacodec")]
                if let Some(decoder) = &mut self.media_codec {
                    return Self::handle_mediacodec_video_frame(decoder, packets, rgb);
                }
                bail!("{:?} decoder not available", self.format)
            }
            _ => Err(anyhow!("unsupported video frame type!")),
        }
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    fn handle_vpxs_video_frame(
        decoder: &mut VpxDecoder,
        vpxs: &EncodedVideoFrames,
        rgb: &mut ImageRgb,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        let mut batch = batch::Pictures::default();
        for (i, packet) in vpxs.frames.iter().enumerate() {
            let image = decoder.decode(&packet.data)?.last();
            batch.push(image, i + 1 == vpxs.frames.len(), rgb)?;
        }
        batch.push(decoder.flush()?.last(), true, rgb)?;
        Ok(batch.finish(rgb, chroma))
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    fn handle_av1s_video_frame(
        decoder: &mut AomDecoder,
        av1s: &EncodedVideoFrames,
        rgb: &mut ImageRgb,
        chroma: &mut Option<Chroma>,
    ) -> ResultType<bool> {
        let mut batch = batch::Pictures::default();
        for (i, packet) in av1s.frames.iter().enumerate() {
            let image = decoder.decode(&packet.data)?.last();
            batch.push(image, i + 1 == av1s.frames.len(), rgb)?;
        }
        batch.push(decoder.flush()?.last(), true, rgb)?;
        Ok(batch.finish(rgb, chroma))
    }

    // Decode every reference but submit only the latest complete texture.
    #[cfg(feature = "vram")]
    fn handle_vram_video_frame(
        decoder: &mut VRamDecoder,
        frames: &EncodedVideoFrames,
        texture: &mut ImageTexture,
    ) -> ResultType<bool> {
        let mut produced = false;
        for packet in &frames.frames {
            if let Some(frame) = decoder.decode_last(&packet.data)? {
                if frame.texture.is_null() || frame.width <= 0 || frame.height <= 0 {
                    bail!("invalid D3D decoder texture");
                }
                *texture = ImageTexture {
                    texture: frame.texture,
                    w: frame.width as _,
                    h: frame.height as _,
                };
                produced = true;
            }
        }
        Ok(produced)
    }

    // rgb [in/out] fmt and stride must be set in ImageRgb
    #[cfg(feature = "mediacodec")]
    fn handle_mediacodec_video_frame(
        decoder: &mut MediaCodecDecoder,
        frames: &EncodedVideoFrames,
        rgb: &mut ImageRgb,
    ) -> ResultType<bool> {
        let mut ret = false;
        for h264 in frames.frames.iter() {
            return decoder.decode(&h264.data, rgb);
        }
        return Ok(false);
    }

    fn preference(id: Option<&str>) -> (PreferCodec, Chroma) {
        let id = id.unwrap_or_default();
        if id.is_empty() {
            return (PreferCodec::Auto, Chroma::I420);
        }
        let options = PeerConfig::load(id).options;
        let codec = options
            .get("codec-preference")
            .map_or("".to_owned(), |c| c.to_owned());
        let codec = if codec == "vp8" {
            PreferCodec::VP8
        } else if codec == "vp9" {
            PreferCodec::VP9
        } else if codec == "av1" {
            PreferCodec::AV1
        } else if codec == "h264" {
            PreferCodec::H264
        } else if codec == "h265" {
            PreferCodec::H265
        } else {
            PreferCodec::Auto
        };
        let chroma = if options.get("i444") == Some(&"Y".to_string()) {
            Chroma::I444
        } else {
            Chroma::I420
        };
        (codec, chroma)
    }
}

#[cfg(any(feature = "hwcodec", feature = "mediacodec"))]
pub fn enable_hwcodec_option() -> bool {
    use base::config::keys::OPTION_ENABLE_HWCODEC;

    if !cfg!(target_os = "ios") {
        return option2bool(
            OPTION_ENABLE_HWCODEC,
            &Config::get_option(OPTION_ENABLE_HWCODEC),
        );
    }
    false
}
#[cfg(feature = "vram")]
pub fn enable_vram_option(encode: bool) -> bool {
    use base::config::keys::OPTION_ENABLE_HWCODEC;

    if cfg!(windows) {
        let enable = option2bool(
            OPTION_ENABLE_HWCODEC,
            &Config::get_option(OPTION_ENABLE_HWCODEC),
        );
        if encode {
            enable && enable_directx_capture()
        } else {
            enable && allow_d3d_render()
        }
    } else {
        false
    }
}

#[cfg(windows)]
pub fn enable_directx_capture() -> bool {
    use base::config::keys::OPTION_ENABLE_DIRECTX_CAPTURE as OPTION;
    option2bool(OPTION, &Config::get_option(OPTION))
}

#[cfg(windows)]
pub fn allow_d3d_render() -> bool {
    use base::config::keys::OPTION_ALLOW_D3D_RENDER as OPTION;
    option2bool(OPTION, &hbb_common::config::LocalConfig::get_option(OPTION))
}

pub const BR_BEST: f32 = 1.5;
pub const BR_BALANCED: f32 = 0.67;
pub const BR_SPEED: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Quality {
    Best,
    Balanced,
    Low,
    Custom(f32),
}

impl Default for Quality {
    fn default() -> Self {
        Self::Balanced
    }
}

impl Quality {
    pub fn is_custom(&self) -> bool {
        match self {
            Quality::Custom(_) => true,
            _ => false,
        }
    }

    pub fn ratio(&self) -> f32 {
        match self {
            Quality::Best => BR_BEST,
            Quality::Balanced => BR_BALANCED,
            Quality::Low => BR_SPEED,
            Quality::Custom(v) => *v,
        }
    }
}

pub fn base_bitrate(width: u32, height: u32) -> u32 {
    const RESOLUTION_PRESETS: &[(u32, u32, u32)] = &[
        (640, 480, 400),     // VGA, 307k pixels
        (800, 600, 500),     // SVGA, 480k pixels
        (1024, 768, 800),    // XGA, 786k pixels
        (1280, 720, 1000),   // 720p, 921k pixels
        (1366, 768, 1100),   // HD, 1049k pixels
        (1440, 900, 1300),   // WXGA+, 1296k pixels
        (1600, 900, 1500),   // HD+, 1440k pixels
        (1920, 1080, 2073),  // 1080p, 2073k pixels
        (2048, 1080, 2200),  // 2K DCI, 2211k pixels
        (2560, 1440, 3000),  // 2K QHD, 3686k pixels
        (3440, 1440, 4000),  // UWQHD, 4953k pixels
        (3840, 2160, 5000),  // 4K UHD, 8294k pixels
        (7680, 4320, 12000), // 8K UHD, 33177k pixels
    ];
    let pixels = width * height;

    let (preset_pixels, preset_bitrate) = RESOLUTION_PRESETS
        .iter()
        .map(|(w, h, bitrate)| (w * h, bitrate))
        .min_by_key(|(preset_pixels, _)| {
            if *preset_pixels >= pixels {
                preset_pixels - pixels
            } else {
                pixels - preset_pixels
            }
        })
        .unwrap_or(((1920 * 1080) as u32, &2073)); // default 1080p

    let bitrate = (*preset_bitrate as f32 * (pixels as f32 / preset_pixels as f32)).round() as u32;

    #[cfg(target_os = "android")]
    {
        let fix = crate::Display::fix_quality() as u32;
        log::debug!("Android screen, fix quality:{}", fix);
        bitrate * fix
    }
    #[cfg(not(target_os = "android"))]
    {
        bitrate
    }
}

pub fn codec_thread_num(limit: usize) -> usize {
    let max: usize = num_cpus::get();
    let mut res;
    let info;
    let mut s = System::new();
    s.refresh_memory();
    let memory = s.available_memory() / 1024 / 1024 / 1024;
    #[cfg(windows)]
    {
        res = 0;
        let percent = base::platform::windows::cpu_uage_one_minute();
        info = format!("cpu usage: {:?}", percent);
        if let Some(pecent) = percent {
            if pecent < 100.0 {
                res = ((100.0 - pecent) * (max as f64) / 200.0).round() as usize;
            }
        }
    }
    #[cfg(not(windows))]
    {
        // load_average reads the system counters directly. No per-core sample is needed.
        let avg = s.load_average();
        info = format!("cpu loadavg: {}", avg.one);
        res = (((max as f64) - avg.one) * 0.5).round() as usize;
    }
    res = std::cmp::min(res, max / 2);
    res = std::cmp::min(res, memory as usize / 2);
    //  Use common thread count
    res = match res {
        _ if res >= 64 => 64,
        _ if res >= 32 => 32,
        _ if res >= 16 => 16,
        _ if res >= 8 => 8,
        _ if res >= 4 => 4,
        _ if res >= 2 => 2,
        _ => 1,
    };
    // https://aomedia.googlesource.com/aom/+/refs/heads/main/av1/av1_cx_iface.c#677
    // https://aomedia.googlesource.com/aom/+/refs/heads/main/aom_util/aom_thread.h#26
    // https://chromium.googlesource.com/webm/libvpx/+/refs/heads/main/vp8/vp8_cx_iface.c#148
    // https://chromium.googlesource.com/webm/libvpx/+/refs/heads/main/vp9/vp9_cx_iface.c#190
    // https://github.com/FFmpeg/FFmpeg/blob/7c16bf0829802534004326c8e65fb6cdbdb634fa/libavcodec/pthread.c#L65
    // https://github.com/FFmpeg/FFmpeg/blob/7c16bf0829802534004326c8e65fb6cdbdb634fa/libavcodec/pthread_internal.h#L26
    // libaom: MAX_NUM_THREADS = 64
    // libvpx: MAX_NUM_THREADS = 64
    // ffmpeg: MAX_AUTO_THREADS = 16
    res = std::cmp::min(res, limit);
    let mut last = THREAD_LOG_TIME.lock().unwrap();
    if last.map_or(true, |t| t.elapsed().as_secs() > 1) {
        *last = Some(Instant::now());
        drop(last);
        log::info!("cpu num: {max}, {info}, available memory: {memory}G, codec thread: {res}");
    }
    res
}

fn disable_av1() -> bool {
    // aom is very slow for x86 sciter version on windows x64
    // disable it for all 32 bit platforms
    std::mem::size_of::<usize>() == 4
}

#[cfg(not(target_os = "ios"))]
pub fn test_av1() {
    use base::config::keys::OPTION_AV1_TEST;
    use hbb_common::rand::Rng;
    use std::{sync::Once, time::Duration};

    if disable_av1() || !Config::get_option(OPTION_AV1_TEST).is_empty() {
        log::info!("skip test av1");
        return;
    }

    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let f = || {
            let (width, height, quality, keyframe_interval, i444) = (1920, 1080, 1.0, None, false);
            let frame_count = 10;
            let block_size = 300;
            let move_step = 50;
            let generate_fake_data =
                |frame_index: u32, dst_fmt: EncodeYuvFormat| -> ResultType<Vec<u8>> {
                    let mut rng = hbb_common::rand::thread_rng();
                    let mut bgra = vec![0u8; (width * height * 4) as usize];
                    let gradient = frame_index as f32 / frame_count as f32;
                    // floating block
                    let x0 = (frame_index * move_step) % (width - block_size);
                    let y0 = (frame_index * move_step) % (height - block_size);
                    // Fill the block with random colors
                    for y in 0..block_size {
                        for x in 0..block_size {
                            let index = (((y0 + y) * width + x0 + x) * 4) as usize;
                            if index + 3 < bgra.len() {
                                let noise = rng.gen_range(0..255) as f32 / 255.0;
                                let value = (255.0 * gradient + noise * 50.0) as u8;
                                bgra[index] = value;
                                bgra[index + 1] = value;
                                bgra[index + 2] = value;
                                bgra[index + 3] = 255;
                            }
                        }
                    }
                    let dst_stride_y = dst_fmt.stride[0];
                    let dst_stride_uv = dst_fmt.stride[1];
                    let mut dst = vec![0u8; (dst_fmt.h * dst_stride_y * 2) as usize];
                    let dst_y = dst.as_mut_ptr();
                    let dst_u = dst[dst_fmt.u..].as_mut_ptr();
                    let dst_v = dst[dst_fmt.v..].as_mut_ptr();
                    let res = unsafe {
                        crate::ARGBToI420(
                            bgra.as_ptr(),
                            (width * 4) as _,
                            dst_y,
                            dst_stride_y as _,
                            dst_u,
                            dst_stride_uv as _,
                            dst_v,
                            dst_stride_uv as _,
                            width as _,
                            height as _,
                        )
                    };
                    if res != 0 {
                        bail!("ARGBToI420 failed: {}", res);
                    }
                    Ok(dst)
                };
            let Ok(mut av1) = AomEncoder::new(
                EncoderCfg::AOM(AomEncoderConfig {
                    width,
                    height,
                    quality,
                    keyframe_interval,
                }),
                i444,
            ) else {
                return false;
            };
            let mut key_frame_time = Duration::ZERO;
            let mut non_key_frame_time_sum = Duration::ZERO;
            let pts = Instant::now();
            let yuvfmt = av1.yuvfmt();
            for i in 0..frame_count {
                let Ok(yuv) = generate_fake_data(i, yuvfmt.clone()) else {
                    return false;
                };
                let start = Instant::now();
                if av1
                    .encode(pts.elapsed().as_millis() as _, &yuv, super::STRIDE_ALIGN)
                    .is_err()
                {
                    log::debug!("av1 encode failed");
                    if i == 0 {
                        return false;
                    }
                }
                if i == 0 {
                    key_frame_time = start.elapsed();
                } else {
                    non_key_frame_time_sum += start.elapsed();
                }
            }
            let non_key_frame_time = non_key_frame_time_sum / (frame_count - 1);
            log::info!(
                "av1 time: key: {:?}, non-key: {:?}, consume: {:?}",
                key_frame_time,
                non_key_frame_time,
                pts.elapsed()
            );
            key_frame_time < Duration::from_millis(90)
                && non_key_frame_time < Duration::from_millis(30)
        };
        std::thread::spawn(move || {
            let v = f();
            Config::set_option(
                OPTION_AV1_TEST.to_string(),
                if v { "Y" } else { "N" }.to_string(),
            );
        });
    });
}
