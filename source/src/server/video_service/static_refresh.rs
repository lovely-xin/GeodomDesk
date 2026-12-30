use super::{GenericService, VideoSource};
use base::message_proto::Message;
use scrap::{
    codec::{Encoder, EncoderCfg, BR_BALANCED, BR_BEST, BR_SPEED},
    record::Recorder,
    CodecFormat, EncodeInput,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const INITIAL_REPEAT_INTERVAL: Duration = Duration::from_millis(100);
const SWITCH_SETTLE: Duration = Duration::from_millis(300);
// Screen-content AV1 refreshes different blocks in successive inter frames.
// Only a sustained burst of real updates earns this small stop-time budget.
const AV1_MOTION_FRAMES: u8 = 6;
const AV1_DETAIL_FRAMES: usize = 5;
const MAX_REPEAT_FPS: u32 = 30;
const MAX_REPEAT_FAILURES: usize = 3;
const MAX_REPEAT_NO_OUTPUTS: usize = 100;
// Small adaptive bitrate steps should not restart idle encoding every few seconds.
const REFINEMENT_RATIO: f32 = 1.5;
const EXTRA_REFINEMENTS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HardwareBackend {
    Nvenc,
    Qsv,
    Amf,
    Vaapi,
    VideoToolbox,
    MediaCodec,
    Other,
}

fn max_repeat_frames(codec: CodecFormat, quality: f32, backend: HardwareBackend) -> usize {
    use HardwareBackend::*;
    // Output budgets for low, speed, balanced and best quality at each backend.
    let (low, low_to_balanced, balanced_to_best, best) = match (codec, backend) {
        (CodecFormat::VP8, _) => (20, 20, 20, 30),
        (CodecFormat::VP9, _) => (40, 20, 20, 20),
        (CodecFormat::H264, Nvenc) => (80, 50, 60, 30),
        (CodecFormat::H264, Qsv) => (80, 70, 130, 110),
        (CodecFormat::H264, Amf) => (150, 150, 170, 110),
        (CodecFormat::H264, Vaapi) => (150, 100, 90, 60),
        (CodecFormat::H265, Nvenc) => (160, 90, 60, 30),
        (CodecFormat::H265, Qsv) => (150, 30, 30, 30),
        (CodecFormat::H265, Amf) => (200, 200, 200, 120),
        // The capture loop already repeats ten frames to drain VideoToolbox latency.
        (CodecFormat::H265, VideoToolbox) => (90, 90, 50, 90),
        (CodecFormat::H264, MediaCodec) => (50, 20, 20, 10),
        (CodecFormat::H265, MediaCodec) => (90, 20, 20, 20),
        (CodecFormat::H264 | CodecFormat::H265, _) => (90, 60, 60, 30),
        (CodecFormat::AV1 | CodecFormat::Unknown, _) => return 0,
    };
    if quality >= BR_BEST {
        best
    } else if quality >= BR_BALANCED {
        balanced_to_best
    } else if quality >= BR_SPEED {
        low_to_balanced
    } else {
        low
    }
}

#[derive(Debug)]
pub(super) struct FrameEncodeResult {
    pub(super) sent: bool,
    pub(super) vpx_no_output: bool,
}

pub(super) struct StaticRefresh<'a> {
    source: VideoSource,
    codec_format: CodecFormat,
    hardware_backend: HardwareBackend,
    sp: &'a GenericService,
    recorder: &'a Arc<Mutex<Option<Recorder>>>,
    display_idx: usize,
    width: usize,
    height: usize,
    last_encode: Instant,
    #[cfg(test)]
    elapsed_since_encode: Duration,
    motion_frames: u8,
    recovering: bool,
    repeat_output_counter: usize,
    repeat_output_limit: usize,
    refined_quality: f32,
    viewer_quality: Option<(i32, f32)>,
    manual_refresh: bool,
    repeat_no_outputs: usize,
    repeat_failures: usize,
    source_ready: bool,
    #[cfg(all(windows, feature = "vram"))]
    has_texture: bool,
}

impl<'a> StaticRefresh<'a> {
    pub(super) fn new(
        source: VideoSource,
        codec_format: CodecFormat,
        encoder_config: &EncoderCfg,
        sp: &'a GenericService,
        recorder: &'a Arc<Mutex<Option<Recorder>>>,
        display_idx: usize,
        width: usize,
        height: usize,
    ) -> Self {
        let hardware_backend = match encoder_config {
            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(config) => match config.name.as_str() {
                "h264_nvenc" | "hevc_nvenc" => HardwareBackend::Nvenc,
                "h264_qsv" | "hevc_qsv" => HardwareBackend::Qsv,
                "h264_amf" | "hevc_amf" => HardwareBackend::Amf,
                "h264_vaapi" => HardwareBackend::Vaapi,
                "hevc_videotoolbox" => HardwareBackend::VideoToolbox,
                "h264_mediacodec" | "hevc_mediacodec" => HardwareBackend::MediaCodec,
                _ => HardwareBackend::Other,
            },
            #[cfg(feature = "vram")]
            // The FFMPEG VRAM driver selects the encoder from the adapter vendor.
            EncoderCfg::VRAM(config) => match config.feature.vendor {
                scrap::vram::Driver::NV => HardwareBackend::Nvenc,
                scrap::vram::Driver::MFX => HardwareBackend::Qsv,
                scrap::vram::Driver::AMF => HardwareBackend::Amf,
                _ => HardwareBackend::Other,
            },
            _ => HardwareBackend::Other,
        };
        Self {
            source,
            codec_format,
            hardware_backend,
            sp,
            recorder,
            display_idx,
            width,
            height,
            last_encode: Instant::now(),
            #[cfg(test)]
            elapsed_since_encode: Duration::ZERO,
            motion_frames: 0,
            recovering: false,
            repeat_output_counter: 0,
            repeat_output_limit: 0,
            refined_quality: 0.0,
            viewer_quality: None,
            manual_refresh: false,
            repeat_no_outputs: 0,
            repeat_failures: 0,
            source_ready: false,
            #[cfg(all(windows, feature = "vram"))]
            has_texture: false,
        }
    }

    pub(super) fn on_frame(&mut self, _frame: &EncodeInput) {
        self.repeat_output_counter = 0;
        self.repeat_output_limit = 0;
        self.refined_quality = 0.0;
        self.manual_refresh = false;
        self.recovering = false;
        self.repeat_no_outputs = 0;
        self.source_ready = false;
        #[cfg(all(windows, feature = "vram"))]
        {
            self.has_texture =
                matches!(_frame, EncodeInput::Texture((texture, 0)) if !texture.is_null());
        }
    }

    fn elapsed(&self) -> Duration {
        #[cfg(test)]
        {
            self.elapsed_since_encode
        }
        #[cfg(not(test))]
        {
            self.last_encode.elapsed()
        }
    }

    pub(super) fn cancel_motion(&mut self) {
        self.motion_frames = 0;
        // Keep the one-time display switch recovery independent of QoS.
        if self.codec_format == CodecFormat::AV1 && self.repeat_output_limit > 1 {
            self.repeat_output_limit = 0;
        }
    }

    pub(super) fn on_frame_encoded(
        &mut self,
        result: &FrameEncodeResult,
        spare: bool,
        quality: f32,
    ) {
        if self.codec_format == CodecFormat::AV1 && self.source.is_monitor() {
            if result.sent {
                self.refined_quality = quality;
            }
            self.motion_frames = if !result.sent || !spare {
                0
            } else if self.elapsed() > INITIAL_REPEAT_INTERVAL {
                1
            } else {
                self.motion_frames.saturating_add(1)
            };
            if self.motion_frames >= AV1_MOTION_FRAMES {
                self.repeat_output_limit = AV1_DETAIL_FRAMES;
            }
        }
        // VP8/VP9 rate control may drop a frame without an encoding error.
        // The latest input is still cached, so allow repeats even without output;
        // otherwise the final update may never be sent once capture becomes idle.
        self.on_encoded(
            result.sent
                || (matches!(self.codec_format, CodecFormat::VP8 | CodecFormat::VP9)
                    && result.vpx_no_output),
        );
    }

    pub(super) fn on_stream_start(&mut self, recording: bool) {
        // Older viewers can decode the first frame before the new texture is
        // attached. Allow one inter frame from this stream's YUV buffer.
        // A new capture always supersedes the switch recovery.
        if self.sp.take_display_switch()
            && self.source.is_monitor()
            && self.codec_format == CodecFormat::AV1
            && self.source_ready
            && !recording
        {
            self.repeat_output_limit = 1;
        }
    }

    pub(super) fn observe_quality(
        &mut self,
        choice: Option<(i32, f32)>,
        previous: f32,
        quality: f32,
        ready: impl FnOnce() -> bool,
    ) {
        if quality > previous {
            self.on_quality_increase(quality);
        }
        if choice != self.viewer_quality || quality != previous {
            let upgrade = match (self.viewer_quality, choice) {
                (Some((id, old)), Some((next, new)))
                    if id == next && new > old && new > previous =>
                {
                    Some(new)
                }
                _ => None,
            };
            // Keep the old selection while set_quality is waiting for a retry.
            // A withdrawn choice or a different viewer always resets the baseline.
            if upgrade.is_none() || quality != previous {
                self.viewer_quality = choice;
            }
            self.manual_refresh =
                upgrade == Some(quality) && self.source_ready && self.source.is_monitor();
        }
        if self.manual_refresh && !ready() {
            self.manual_refresh = false;
        }
    }

    fn on_quality_increase(&mut self, quality: f32) {
        if !self.source_ready
            || self.repeat_output_counter == 0
            || self.codec_format == CodecFormat::AV1
        {
            return;
        }
        // Preserve outstanding work across backend quality bands. Once idle,
        // refine again only for a substantial gain over the best repeat already
        // encoded, so oscillating bitrate cannot keep a static monitor busy.
        let mut remaining = self
            .repeat_output_limit
            .saturating_sub(self.repeat_output_counter);
        if remaining == 0 && quality >= self.refined_quality * REFINEMENT_RATIO {
            remaining = EXTRA_REFINEMENTS;
        }
        self.repeat_output_limit = self.repeat_output_limit.max(max_repeat_frames(
            self.codec_format,
            quality,
            self.hardware_backend,
        ));
        self.repeat_output_counter = self.repeat_output_limit.saturating_sub(remaining);
    }

    // AV1 rotates the blocks it refines. Allow a first attempt on recovery,
    // then continue only while each packet reaches the viewer within one
    // interval. A new capture supersedes the entire sequence.
    pub(super) fn recover_idle_quality(
        &mut self,
        quality: f32,
        spare: bool,
        quiet: impl FnOnce(Duration, Option<usize>, Duration) -> bool,
    ) {
        if self.recovering {
            if self.repeat_output_counter < self.repeat_output_limit
                && self.elapsed() >= INITIAL_REPEAT_INTERVAL
                && (!spare || !quiet(SWITCH_SETTLE, None, INITIAL_REPEAT_INTERVAL))
            {
                self.repeat_output_limit = 0;
            }
            return;
        }
        // A static desktop cannot produce a newer CPU sample. After a slow
        // encode, wait for a full second of quiet and allow just one attempt.
        let (settle, attempts) = if spare {
            (SWITCH_SETTLE, 1 + EXTRA_REFINEMENTS)
        } else {
            (Duration::from_secs(1), 1)
        };
        // Reserve up to one repeat interval for a dense text update
        // (~325 kB for a 1080p I444 screen). Never discard an encoded delta.
        let bytes = self.width.saturating_mul(self.height).div_ceil(6);
        if self.codec_format == CodecFormat::AV1
            && self.source_ready
            && self.refined_quality > 0.0
            && self.refined_quality < BR_SPEED
            && quality >= BR_BALANCED
            && self.repeat_output_limit <= self.repeat_output_counter
            && self.elapsed() >= settle
            && quiet(settle, Some(bytes), INITIAL_REPEAT_INTERVAL)
        {
            self.recovering = true;
            self.repeat_output_limit = self.repeat_output_counter + attempts;
            self.refined_quality = quality;
        }
    }

    pub(super) fn on_encoded(&mut self, success: bool) {
        self.last_encode = Instant::now();
        #[cfg(test)]
        {
            self.elapsed_since_encode = Duration::ZERO;
        }
        if success {
            self.source_ready = true;
            self.repeat_failures = 0;
        }
    }

    fn repeat_interval(&self, spf: Duration) -> Duration {
        let first = self.repeat_output_counter == 0;
        if self.codec_format == CodecFormat::AV1 && first {
            SWITCH_SETTLE.max(spf)
        } else if matches!(
            self.codec_format,
            CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1
        ) || (first && self.repeat_no_outputs == 0)
        {
            INITIAL_REPEAT_INTERVAL.max(spf)
        } else {
            spf
        }
    }

    pub(super) fn try_encode(
        &mut self,
        yuv: &[u8],
        spf: Duration,
        quality: f32,
        now: Instant,
        ms: i64,
        encoder: &mut Encoder,
    ) -> bool {
        let spf = spf.max(Duration::from_secs(1) / MAX_REPEAT_FPS);
        self.repeat_output_limit = self.repeat_output_limit.max(max_repeat_frames(
            self.codec_format,
            quality,
            self.hardware_backend,
        ));
        if !self.source.is_monitor()
            || !self.source_ready
            || (self.repeat_failures >= MAX_REPEAT_FAILURES
                && !matches!(
                    self.codec_format,
                    CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1
                ))
            || self.repeat_no_outputs >= MAX_REPEAT_NO_OUTPUTS
        {
            self.manual_refresh = false;
            return false;
        }
        let elapsed = self.elapsed();
        if (self.repeat_output_counter >= self.repeat_output_limit
            && !(self.manual_refresh && elapsed >= SWITCH_SETTLE))
            || elapsed < self.repeat_interval(spf)
        {
            return false;
        }
        // An explicit upgrade buys one attempt, even if the encoder emits
        // no output. A normal repeat also satisfies the request.
        self.manual_refresh = false;
        if self.codec_format == CodecFormat::AV1 {
            self.motion_frames = 0;
            if yuv.is_empty() {
                self.repeat_output_limit = 0;
                return false;
            }
        }
        let frame = if yuv.is_empty() {
            None
        } else {
            Some(EncodeInput::YUV(yuv))
        };
        #[cfg(all(windows, feature = "vram"))]
        let frame = frame.or_else(|| self.has_texture.then_some(EncodeInput::Repeat));
        if let Some(frame) = frame {
            let detail_start = (self.codec_format == CodecFormat::AV1).then(Instant::now);
            let result = encoder.encode_to_message(frame, ms);
            self.last_encode = if matches!(self.codec_format, CodecFormat::VP8 | CodecFormat::VP9) {
                Instant::now()
            } else {
                // Align with the capture loop so encoding time does not skip the next tick.
                now
            };
            #[cfg(test)]
            {
                self.elapsed_since_encode = Duration::ZERO;
            }
            // Never spin on a stale source or block the next real update. A
            // failed switch recovery also consumes its single opportunity.
            if self.codec_format == CodecFormat::AV1
                && (!matches!(&result, Ok(vf) if vf.union.is_some())
                    || detail_start.is_some_and(|start| start.elapsed() > spf))
            {
                self.repeat_output_limit = 0;
            }
            let mut vf = match result {
                Ok(vf) if vf.union.is_none() => {
                    self.repeat_no_outputs += 1;
                    return false;
                }
                Ok(vf) => vf,
                Err(error) => {
                    self.repeat_no_outputs += 1;
                    self.repeat_failures += 1;
                    if error.is::<scrap::VpxNoOutput>() {
                        hbb_common::throttled_log!(
                            Duration::from_secs(60),
                            trace,
                            "static refresh produced no output: {error:?}"
                        );
                    } else {
                        hbb_common::throttled_log!(
                            Duration::from_secs(60),
                            debug,
                            "static refresh failed ({}): {error:?}",
                            self.repeat_failures
                        );
                    }
                    return false;
                }
            };
            self.refined_quality = self.refined_quality.max(quality);
            self.repeat_output_counter += 1;
            self.repeat_failures = 0;
            vf.display = self.display_idx as _;
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            // Static refinement must not count as motion for adaptive bitrate.
            return super::send_and_record(self.sp, msg, self.recorder, self.width, self.height);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{connection::ConnInner, service::Service};
    use base::message_proto::VideoFrame;
    use hbb_common::{tokio::sync::mpsc, ResultType};
    use scrap::{
        codec::{EncoderApi, EncoderCfg, BR_BALANCED},
        vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
        EncodeYuvFormat,
    };
    use std::{cell::Cell, rc::Rc};

    pub(super) fn new_refresh<'a>(
        source: VideoSource,
        codec_format: CodecFormat,
        sp: &'a GenericService,
        recorder: &'a Arc<Mutex<Option<Recorder>>>,
        display_idx: usize,
        width: usize,
        height: usize,
    ) -> StaticRefresh<'a> {
        // The mock encoders simulate each format without a hardware backend.
        let config = EncoderCfg::VPX(VpxEncoderConfig {
            width: width as _,
            height: height as _,
            quality: BR_BALANCED,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        });
        StaticRefresh::new(
            source,
            codec_format,
            &config,
            sp,
            recorder,
            display_idx,
            width,
            height,
        )
    }

    struct CountingEncoder(Rc<Cell<usize>>);

    impl EncoderApi for CountingEncoder {
        fn new(_: EncoderCfg, _: bool) -> ResultType<Self> {
            unreachable!()
        }

        fn encode_to_message(&mut self, frame: EncodeInput, _: i64) -> ResultType<VideoFrame> {
            match frame {
                EncodeInput::YUV(yuv) => assert_eq!(yuv, &[1]),
                #[cfg(all(windows, feature = "vram"))]
                EncodeInput::Repeat => {}
                _ => panic!("unexpected encoder input"),
            }
            self.0.set(self.0.get() + 1);
            let mut vf = VideoFrame::new();
            vf.set_h264s(Default::default());
            Ok(vf)
        }

        fn yuvfmt(&self) -> EncodeYuvFormat {
            unreachable!()
        }

        #[cfg(feature = "vram")]
        fn input_texture(&self) -> bool {
            false
        }

        fn set_quality(&mut self, _: f32) -> ResultType<()> {
            unreachable!()
        }

        fn bitrate(&self) -> u32 {
            0
        }

        fn support_changing_quality(&self) -> bool {
            false
        }

        fn latency_free(&self) -> bool {
            true
        }

        fn is_hardware(&self) -> bool {
            false
        }

        fn disable(&self) {
            unreachable!()
        }
    }

    fn attempt(
        refresh: &mut StaticRefresh<'_>,
        calls: &Rc<Cell<usize>>,
        yuv: &[u8],
        spf: Duration,
    ) {
        let mut encoder = Encoder {
            codec: Box::new(CountingEncoder(Rc::clone(calls))),
        };
        refresh.try_encode(yuv, spf, BR_BALANCED, Instant::now(), 0, &mut encoder);
    }

    #[test]
    fn long_network_waits_preserve_budget_and_new_frames_restart_it() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::VP9,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let calls = Rc::new(Cell::new(0));
        let spf = Duration::from_millis(100);
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        let limit = max_repeat_frames(CodecFormat::VP9, BR_BALANCED, HardwareBackend::Other);
        for _ in 0..limit {
            refresh.elapsed_since_encode = Duration::from_secs(60);
            attempt(&mut refresh, &calls, &[1], spf);
        }
        assert_eq!(calls.get(), limit);

        refresh.elapsed_since_encode = Duration::from_secs(600);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), limit);

        refresh.on_quality_increase(BR_BALANCED * 1.15);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), limit);
        let mut encoder = Encoder {
            codec: Box::new(CountingEncoder(Rc::clone(&calls))),
        };
        for _ in 0..4 {
            refresh.on_quality_increase(BR_BEST);
            refresh.elapsed_since_encode = Duration::from_secs(1);
            refresh.try_encode(&[1], spf, BR_BEST, Instant::now(), 0, &mut encoder);
        }
        assert_eq!(calls.get(), limit + EXTRA_REFINEMENTS);
        assert_eq!(refresh.refined_quality, BR_BEST);

        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        refresh.elapsed_since_encode = Duration::from_secs(1);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), limit + EXTRA_REFINEMENTS + 1);
        assert_eq!(refresh.refined_quality, BR_BALANCED);
    }

    #[test]
    fn initial_delay_repeat_interval_and_qos_limit_refresh_rate() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let calls = Rc::new(Cell::new(0));
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 0);

        refresh.elapsed_since_encode = Duration::from_millis(50);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 0);

        refresh.elapsed_since_encode = Duration::from_millis(100);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 1);

        refresh.elapsed_since_encode = Duration::from_millis(33);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 1);

        refresh.elapsed_since_encode = Duration::from_secs(1) / 30;
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 2);

        refresh.elapsed_since_encode = Duration::from_millis(49);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(50));
        assert_eq!(calls.get(), 2);
        refresh.elapsed_since_encode = Duration::from_millis(50);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(50));
        assert_eq!(calls.get(), 3);

        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        refresh.elapsed_since_encode = Duration::from_millis(50);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 3);

        refresh.elapsed_since_encode = Duration::from_secs(1);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 3);

        refresh.elapsed_since_encode = Duration::from_secs(3);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 4);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 4);
        refresh.elapsed_since_encode = Duration::from_millis(1999);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 4);
        refresh.elapsed_since_encode = Duration::from_millis(2000);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 5);
    }

    #[test]
    #[cfg(all(windows, feature = "vram"))]
    fn texture_frames_request_repeats_without_accessing_capture_resources() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let calls = Rc::new(Cell::new(0));
        // Deliberately not a D3D resource: neither hook may dereference it.
        let texture = std::ptr::NonNull::<u8>::dangling().as_ptr() as _;
        for _ in 0..60 {
            refresh.on_frame(&EncodeInput::Texture((texture, 0)));
        }
        refresh.on_encoded(true);
        refresh.elapsed_since_encode = Duration::from_secs(1);
        attempt(&mut refresh, &calls, &[], Duration::from_millis(16));
        assert_eq!(calls.get(), 1);

        for frame in [
            EncodeInput::YUV(&[1]),
            EncodeInput::Texture((texture, 90)),
            EncodeInput::Texture((std::ptr::null_mut(), 0)),
        ] {
            refresh.on_frame(&frame);
            refresh.on_encoded(true);
            refresh.elapsed_since_encode = Duration::from_secs(1);
            attempt(&mut refresh, &calls, &[], Duration::from_millis(16));
            assert_eq!(calls.get(), 1);
        }
    }

    #[test]
    fn explicit_upgrade_refreshes_the_settled_monitor_once() {
        let sp = GenericService::new("quality-selection".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        for (format, old, new, retries) in [
            (CodecFormat::H265, BR_SPEED, BR_BALANCED, 0),
            (CodecFormat::H265, BR_SPEED, BR_BALANCED, 2),
            (CodecFormat::AV1, BR_BALANCED, BR_BEST, 0),
            (CodecFormat::AV1, BR_BALANCED, BR_BEST, 2),
        ] {
            let mut refresh = new_refresh(VideoSource::Monitor, format, &sp, &recorder, 0, 1, 1);
            refresh.hardware_backend = HardwareBackend::Nvenc;
            refresh.on_encoded(true);
            refresh.refined_quality = old;
            refresh.repeat_output_limit = max_repeat_frames(format, old, refresh.hardware_backend);
            refresh.repeat_output_counter = refresh.repeat_output_limit;
            let calls = Rc::new(Cell::new(0));
            let mut encoder = Encoder {
                codec: Box::new(CountingEncoder(calls.clone())),
            };
            let spf = Duration::from_millis(33);
            refresh.observe_quality(Some((1, old)), old, old, || true);
            // The driver can reject the change and keep the old ratio through a retry.
            for _ in 0..retries {
                refresh.observe_quality(Some((1, new)), old, old, || true);
                refresh.elapsed_since_encode = Duration::from_secs(1);
                refresh.try_encode(&[1], spf, old, Instant::now(), 0, &mut encoder);
                assert_eq!(calls.get(), 0, "{format:?} before application");
            }
            refresh.observe_quality(Some((1, new)), old, new, || true);
            for (idle, expected) in [
                (SWITCH_SETTLE / 2, 0),
                (SWITCH_SETTLE, 1),
                (SWITCH_SETTLE, 1),
            ] {
                refresh.observe_quality(Some((1, new)), new, new, || true);
                refresh.elapsed_since_encode = idle;
                refresh.try_encode(&[1], spf, new, Instant::now(), 0, &mut encoder);
                assert_eq!(calls.get(), expected, "{format:?}, retries={retries}");
            }
        }
    }

    #[test]
    fn automatic_recovery_and_superseded_choices_cannot_replay_a_frame() {
        let sp = GenericService::new("quality-cancel".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let calls = Rc::new(Cell::new(0));
        let low = Some((1, BR_SPEED));
        let balanced = Some((1, BR_BALANCED));
        for (before, after, ready, changed) in [
            (balanced, balanced, true, false),
            (Some((2, BR_SPEED)), balanced, true, false),
            (low, None, true, false),
            (low, low, true, false),
            (low, Some((2, BR_BALANCED)), true, false),
            (low, balanced, false, false),
            (low, balanced, true, true),
        ] {
            let mut refresh = new_refresh(
                VideoSource::Monitor,
                CodecFormat::AV1,
                &sp,
                &recorder,
                0,
                1,
                1,
            );
            refresh.on_encoded(true);
            refresh.observe_quality(before, BR_SPEED, BR_SPEED, || true);
            refresh.observe_quality(balanced, BR_SPEED, BR_BALANCED, || true);
            if changed {
                refresh.on_frame(&EncodeInput::YUV(&[1]));
                refresh.on_encoded(true);
            }
            refresh.observe_quality(after, BR_BALANCED, BR_BALANCED, || ready);
            refresh.elapsed_since_encode = SWITCH_SETTLE;
            attempt(&mut refresh, &calls, &[1], Duration::from_millis(33));
        }
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn av1_only_refines_a_recent_motion_stop_without_pressure() {
        let sp = GenericService::new("detail".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let calls = Rc::new(Cell::new(0));
        let spf = Duration::from_millis(33);
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::AV1,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let frame = FrameEncodeResult {
            sent: true,
            vpx_no_output: false,
        };
        let motion = |refresh: &mut StaticRefresh<'_>, interval| {
            for _ in 0..AV1_MOTION_FRAMES {
                refresh.elapsed_since_encode = interval;
                refresh.on_frame(&EncodeInput::YUV(&[1]));
                refresh.on_frame_encoded(&frame, true, BR_BALANCED);
            }
        };
        motion(&mut refresh, Duration::from_millis(450)); // blinking caret
        assert_eq!(refresh.repeat_output_limit, 0);
        motion(&mut refresh, spf);
        refresh.elapsed_since_encode = SWITCH_SETTLE - Duration::from_millis(1);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), 0);
        for _ in 0..AV1_DETAIL_FRAMES + 2 {
            refresh.elapsed_since_encode = SWITCH_SETTLE;
            attempt(&mut refresh, &calls, &[1], spf);
        }
        assert_eq!(calls.get(), AV1_DETAIL_FRAMES);
        motion(&mut refresh, spf);
        refresh.cancel_motion();
        assert_eq!(refresh.repeat_output_limit, 0);
        motion(&mut refresh, spf);
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_frame_encoded(&frame, false, BR_BALANCED);
        assert_eq!(refresh.repeat_output_limit, 0);
    }

    #[test]
    fn av1_idle_recovery_needs_real_headroom_and_only_uses_the_latest_frame() {
        let sp = GenericService::new("idle-recovery".into(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::AV1,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let frame = FrameEncodeResult {
            sent: true,
            vpx_no_output: false,
        };
        let calls = Rc::new(Cell::new(0));
        let spf = Duration::from_millis(33);
        for quality in [0.167, BR_BALANCED, BR_SPEED] {
            refresh.on_frame(&EncodeInput::YUV(&[1]));
            refresh.on_frame_encoded(&frame, false, quality);
            refresh.recover_idle_quality(BR_BALANCED, true, |_, _, _| true);
            assert_eq!(refresh.repeat_output_limit, 0);
            refresh.elapsed_since_encode = SWITCH_SETTLE;
            refresh.recover_idle_quality(BR_SPEED, true, |_, _, _| true);
            refresh.recover_idle_quality(BR_BALANCED, true, |_, _, _| false);
            assert_eq!(refresh.repeat_output_limit, 0);
            for q in [BR_BALANCED, BR_BEST, BR_BALANCED] {
                refresh.elapsed_since_encode = SWITCH_SETTLE;
                // A slow or missing receipt cancels the rest, even if QoS improves again.
                refresh.recover_idle_quality(q, true, |_, estimate, _| estimate.is_some());
                attempt(&mut refresh, &calls, &[1], spf);
            }
            assert_eq!(calls.get(), 1);
        }
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        // One 30% cut reaches 0.469; returning to Balanced must also restore this frame.
        refresh.on_frame_encoded(&frame, false, BR_BALANCED * 0.7);
        for _ in 0..10 {
            refresh.elapsed_since_encode = SWITCH_SETTLE;
            refresh.recover_idle_quality(BR_BALANCED, true, |_, _, _| true);
            attempt(&mut refresh, &calls, &[1], spf);
        }
        assert_eq!(calls.get(), 2 + EXTRA_REFINEMENTS);

        // A higher requested frame rate can consume the remaining headroom.
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_frame_encoded(&frame, false, BR_BALANCED * 0.7);
        for spare in [true, false, true] {
            refresh.elapsed_since_encode = SWITCH_SETTLE;
            refresh.recover_idle_quality(BR_BALANCED, spare, |_, _, _| true);
            attempt(&mut refresh, &calls, &[1], spf);
        }
        assert_eq!(calls.get(), 3 + EXTRA_REFINEMENTS);
    }

    #[test]
    fn slow_av1_frame_gets_one_idle_attempt_when_the_link_recovers() {
        let sp = GenericService::new("idle-after-slow-encode".into(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::AV1,
            &sp,
            &recorder,
            0,
            3840,
            2160,
        );
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_frame_encoded(
            &FrameEncodeResult {
                sent: true,
                vpx_no_output: false,
            },
            false,
            0.4,
        );
        let spf = Duration::from_millis(33);
        let calls = Rc::new(Cell::new(0));
        for (elapsed, ready, expected) in [
            (SWITCH_SETTLE, true, 0),
            (Duration::from_secs(1), false, 0),
            (Duration::from_secs(2), true, 1),
            (Duration::from_secs(20), true, 1),
        ] {
            refresh.elapsed_since_encode = elapsed;
            refresh.recover_idle_quality(BR_BALANCED, false, |quiet, bytes, budget| {
                assert!(quiet >= Duration::from_secs(1));
                assert_eq!(bytes, Some(3840 * 2160 / 6));
                assert_eq!(budget, INITIAL_REPEAT_INTERVAL);
                ready
            });
            attempt(&mut refresh, &calls, &[1], spf);
            assert_eq!(calls.get(), expected);
        }
    }

    #[test]
    fn av1_idle_switch_has_one_delayed_opportunity_per_subscription() {
        let sp = GenericService::new("switch-test".to_owned(), true);
        let recorder = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::unbounded_channel();
        let viewer = ConnInner::new(1, None, Some(tx));
        sp.on_subscribe(viewer.for_display_switch());
        assert!(!sp.take_display_switch());
        sp.begin_video_stream();
        let calls = Rc::new(Cell::new(0));
        let spf = Duration::from_millis(16);
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::AV1,
            &sp,
            &recorder,
            1,
            1,
            1,
        );
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        refresh.on_stream_start(false);
        refresh.elapsed_since_encode = SWITCH_SETTLE - Duration::from_millis(1);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), 0);
        refresh.elapsed_since_encode = SWITCH_SETTLE;
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(rx.len(), 1);
        refresh.on_quality_increase(BR_BEST * 2.0);
        for _ in 0..3 {
            refresh.elapsed_since_encode = Duration::from_secs(10);
            attempt(&mut refresh, &calls, &[1], spf);
        }
        assert_eq!(calls.get(), 1);
        assert!(!sp.take_display_switch());
        sp.on_unsubscribe(1);
        sp.on_subscribe(viewer.for_display_switch());
        sp.on_unsubscribe(1);
        sp.on_subscribe(viewer);
        sp.begin_video_stream();
        assert!(!sp.take_display_switch());
    }

    #[test]
    fn pending_viewer_never_receives_an_existing_static_refinement() {
        let sp = GenericService::new("refinement-join".to_owned(), true);
        let recorder = Arc::new(Mutex::new(None));
        let (a, first) = mpsc::unbounded_channel();
        let (b, waiting) = mpsc::unbounded_channel();
        sp.on_subscribe(ConnInner::new(706, None, Some(a)));
        sp.begin_video_stream();
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::VP9,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        refresh.elapsed_since_encode = Duration::from_secs(1);
        sp.on_subscribe(ConnInner::new(707, None, Some(b)));
        let calls = Rc::new(Cell::new(0));
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(33));
        assert_eq!(first.len(), 1);
        assert!(waiting.is_empty());
        assert!(!sp.can_capture_video(false));
        sp.on_unsubscribe(706);
        sp.on_unsubscribe(707);
    }

    #[test]
    fn av1_redraw_excludes_recording_cameras_failure_and_later_captures() {
        let sp = GenericService::new("switch-cancel".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let calls = Rc::new(Cell::new(0));
        let m = VideoSource::Monitor;
        for (source, recording, sent, next, data) in [
            (VideoSource::Camera, false, true, false, &[1][..]),
            (m, true, true, false, &[1][..]),
            (m, false, false, false, &[1][..]),
            (m, false, true, true, &[1][..]),
            (m, false, true, false, &[][..]),
        ] {
            sp.on_subscribe(ConnInner::new(1, None, None).for_display_switch());
            let mut refresh = new_refresh(source, CodecFormat::AV1, &sp, &recorder, 0, 1, 1);
            refresh.on_frame(&EncodeInput::YUV(&[1]));
            refresh.on_encoded(sent);
            refresh.on_stream_start(recording);
            if next {
                refresh.on_frame(&EncodeInput::YUV(&[1]));
                refresh.on_encoded(true);
            }
            for frame in [data, &[1][..]] {
                refresh.elapsed_since_encode = Duration::from_secs(10);
                attempt(&mut refresh, &calls, frame, Duration::from_millis(33));
            }
            assert!(!sp.take_display_switch());
            sp.on_unsubscribe(1);
        }
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn cameras_av1_and_missing_frames_are_not_refreshed() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let calls = Rc::new(Cell::new(0));
        for (source, codec_format, yuv) in [
            (VideoSource::Camera, CodecFormat::VP9, &[1][..]),
            (VideoSource::Monitor, CodecFormat::AV1, &[1][..]),
            (VideoSource::Monitor, CodecFormat::VP9, &[][..]),
        ] {
            let mut refresh = new_refresh(source, codec_format, &sp, &recorder, 0, 1, 1);
            refresh.on_frame(&EncodeInput::YUV(yuv));
            refresh.on_encoded(true);
            refresh.elapsed_since_encode = Duration::from_secs(60);
            attempt(&mut refresh, &calls, yuv, Duration::from_millis(100));
        }
        assert_eq!(calls.get(), 0);
    }

    fn assert_output_budget(
        refresh: &mut StaticRefresh<'_>,
        sp: &GenericService,
        quality: f32,
        expected: usize,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        sp.on_subscribe(ConnInner::new(1, None, Some(tx)));
        let mut encoder = Encoder {
            codec: Box::new(CountingEncoder(Rc::new(Cell::new(0)))),
        };
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        for _ in 0..=expected {
            refresh.elapsed_since_encode = Duration::from_secs(1);
            refresh.try_encode(
                &[1],
                Duration::from_millis(33),
                quality,
                Instant::now(),
                0,
                &mut encoder,
            );
        }
        assert_eq!(rx.len(), expected);
        sp.on_unsubscribe(1);
    }

    #[test]
    fn idle_quality_band_change_cannot_restart_a_full_refresh_burst() {
        let sp = GenericService::new("idle-quality".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        refresh.hardware_backend = HardwareBackend::Qsv;
        refresh.on_encoded(true);
        refresh.repeat_output_limit = 70;
        refresh.repeat_output_counter = 69;
        refresh.refined_quality = BR_SPEED;
        refresh.on_quality_increase(BR_BALANCED);
        assert_eq!(refresh.repeat_output_limit, 130);
        assert_eq!(refresh.repeat_output_counter, 129);
        refresh.repeat_output_counter = 130;
        refresh.on_quality_increase(BR_BALANCED);
        assert_eq!(refresh.repeat_output_counter, 130);
        refresh.on_quality_increase(BR_BEST);
        assert_eq!(
            refresh.repeat_output_limit - refresh.repeat_output_counter,
            2
        );
        refresh.on_frame(&EncodeInput::YUV(&[1]));
        refresh.on_encoded(true);
        refresh.on_quality_increase(BR_BALANCED);
        assert_eq!(refresh.repeat_output_counter, 0);
    }

    #[test]
    fn quality_changes_preserve_the_largest_budget_until_a_new_frame() {
        let sp = GenericService::new("repeat-quality-change-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        refresh.hardware_backend = HardwareBackend::MediaCodec;
        let (tx, rx) = mpsc::unbounded_channel();
        sp.on_subscribe(ConnInner::new(1, None, Some(tx)));
        let mut encoder = Encoder {
            codec: Box::new(CountingEncoder(Rc::new(Cell::new(0)))),
        };
        for (new_frame, quality, attempts, expected) in [
            (true, BR_BALANCED, 11, 11),
            (false, BR_BEST, 20, 20),
            (false, 0.1, 50, 50),
            (false, BR_BEST, 50, 50),
            (false, 0.1, 50, 50),
            (true, BR_BEST, 20, 60),
        ] {
            if new_frame {
                refresh.on_frame(&EncodeInput::YUV(&[1]));
                refresh.on_encoded(true);
            }
            for _ in 0..attempts {
                refresh.elapsed_since_encode = Duration::from_secs(1);
                refresh.try_encode(
                    &[1],
                    Duration::from_millis(33),
                    quality,
                    Instant::now(),
                    0,
                    &mut encoder,
                );
            }
            assert_eq!(rx.len(), expected);
        }
        sp.on_unsubscribe(1);
    }

    #[test]
    fn quality_bands_stop_each_backend_at_its_output_budget() {
        let sp = GenericService::new("repeat-quality-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        assert_eq!(
            [0.1, BR_SPEED, BR_BALANCED, BR_BEST]
                .map(|q| { max_repeat_frames(CodecFormat::H264, q, HardwareBackend::Vaapi) }),
            [150, 100, 90, 60]
        );
        assert_eq!(
            [0.1, BR_SPEED, BR_BALANCED, BR_BEST]
                .map(|q| { max_repeat_frames(CodecFormat::H264, q, HardwareBackend::MediaCodec) }),
            [50, 20, 20, 10]
        );
        assert_eq!(
            [0.1, BR_SPEED, BR_BALANCED, BR_BEST]
                .map(|q| { max_repeat_frames(CodecFormat::H265, q, HardwareBackend::MediaCodec) }),
            [90, 20, 20, 20]
        );
        for codec in [
            CodecFormat::VP8,
            CodecFormat::VP9,
            CodecFormat::H264,
            CodecFormat::H265,
        ] {
            for backend in [
                HardwareBackend::Nvenc,
                HardwareBackend::Qsv,
                HardwareBackend::Amf,
                HardwareBackend::Vaapi,
                HardwareBackend::VideoToolbox,
                HardwareBackend::MediaCodec,
                HardwareBackend::Other,
            ] {
                let mut refresh = new_refresh(VideoSource::Monitor, codec, &sp, &recorder, 0, 1, 1);
                refresh.hardware_backend = backend;
                for quality in [
                    0.1,
                    BR_BEST,
                    BR_SPEED,
                    BR_BALANCED,
                    BR_SPEED + 0.01,
                    BR_BEST + 0.1,
                ] {
                    let limit = max_repeat_frames(codec, quality, backend);
                    assert_output_budget(&mut refresh, &sp, quality, limit);
                }
            }
        }
    }

    #[test]
    fn speed_boundary_uses_the_speed_preset_for_all_backends() {
        for codec in [
            CodecFormat::VP8,
            CodecFormat::VP9,
            CodecFormat::H264,
            CodecFormat::H265,
        ] {
            for backend in [
                HardwareBackend::Nvenc,
                HardwareBackend::Qsv,
                HardwareBackend::Amf,
                HardwareBackend::Vaapi,
                HardwareBackend::VideoToolbox,
                HardwareBackend::MediaCodec,
                HardwareBackend::Other,
            ] {
                assert_eq!(
                    max_repeat_frames(codec, BR_SPEED, backend),
                    max_repeat_frames(codec, BR_SPEED + 0.01, backend),
                    "{codec:?} {backend:?}"
                );
            }
        }
    }

    #[test]
    #[cfg(feature = "hwcodec")]
    fn ram_config_selects_the_actual_backend_and_preserves_other_encoders() {
        let sp = GenericService::new("repeat-backend-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        for (name, expected) in [
            ("h264_nvenc", HardwareBackend::Nvenc),
            ("hevc_nvenc", HardwareBackend::Nvenc),
            ("h264_qsv", HardwareBackend::Qsv),
            ("hevc_qsv", HardwareBackend::Qsv),
            ("h264_amf", HardwareBackend::Amf),
            ("hevc_amf", HardwareBackend::Amf),
            ("h264_vaapi", HardwareBackend::Vaapi),
            ("hevc_vaapi", HardwareBackend::Other),
            ("hevc_videotoolbox", HardwareBackend::VideoToolbox),
            ("h264_videotoolbox", HardwareBackend::Other),
            ("h264_mediacodec", HardwareBackend::MediaCodec),
            ("hevc_mediacodec", HardwareBackend::MediaCodec),
        ] {
            let config = EncoderCfg::HWRAM(scrap::hwcodec::HwRamEncoderConfig {
                name: name.to_owned(),
                mc_name: None,
                width: 1920,
                height: 1080,
                quality: BR_BALANCED,
                keyframe_interval: None,
            });
            let codec_format = if name.starts_with("hevc_") {
                CodecFormat::H265
            } else {
                CodecFormat::H264
            };
            let mut refresh = StaticRefresh::new(
                VideoSource::Monitor,
                codec_format,
                &config,
                &sp,
                &recorder,
                0,
                1920,
                1080,
            );
            for quality in [0.1, BR_SPEED, BR_BALANCED, BR_BEST] {
                let limit = max_repeat_frames(codec_format, quality, expected);
                assert_output_budget(&mut refresh, &sp, quality, limit);
            }
        }
    }

    #[test]
    #[cfg(feature = "vram")]
    fn vram_config_resolves_ffmpeg_to_the_actual_hardware_backend() {
        let sp = GenericService::new("repeat-vram-backend-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        for (vendor, expected) in [
            ("NV", HardwareBackend::Nvenc),
            ("MFX", HardwareBackend::Qsv),
            ("AMF", HardwareBackend::Amf),
            ("FFMPEG", HardwareBackend::Other),
        ] {
            let config = EncoderCfg::VRAM(scrap::vram::VRamEncoderConfig {
                device: Default::default(),
                width: 1920,
                height: 1080,
                quality: BR_BALANCED,
                keyframe_interval: None,
                feature: serde_json::from_value(serde_json::json!({
                    "driver": "FFMPEG",
                    "vendor": vendor,
                    "luid": 0,
                    "data_format": "H264",
                }))
                .unwrap(),
            });
            let mut refresh = StaticRefresh::new(
                VideoSource::Monitor,
                CodecFormat::H264,
                &config,
                &sp,
                &recorder,
                0,
                1920,
                1080,
            );
            for quality in [0.1, BR_SPEED, BR_BALANCED, BR_BEST] {
                let limit = max_repeat_frames(CodecFormat::H264, quality, expected);
                assert_output_budget(&mut refresh, &sp, quality, limit);
            }
        }
    }
}

#[cfg(test)]
mod error_tests;
