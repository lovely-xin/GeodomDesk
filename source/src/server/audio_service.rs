// both soundio and cpal use wasapi on windows and coreaudio on mac, they do not support loopback.
// libpulseaudio support loopback because pulseaudio is a standalone audio service with some
// configuration, but need to install the library and start the service on OS, not a good choice.
// windows: https://docs.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording
// mac: https://github.com/mattingalls/Soundflower
// https://docs.microsoft.com/en-us/windows/win32/api/audioclient/nn-audioclient-iaudioclient
// https://github.com/ExistentialAudio/BlackHole

// if pactl not work, please run
// sudo apt-get --purge --reinstall install pulseaudio
// https://askubuntu.com/questions/403416/how-to-listen-live-sounds-from-input-from-external-sound-card
// https://wiki.debian.org/audio-loopback
// https://github.com/krruzic/pulsectl

use super::*;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use hbb_common::anyhow::anyhow;
#[cfg(any(target_os = "linux", target_os = "android"))]
use magnum_opus::Application::LowDelay;
use magnum_opus::{Channels::*, Encoder};
use std::sync::atomic::{AtomicBool, Ordering};

pub const NAME: &str = "audio";
pub const AUDIO_DATA_SIZE_U8: usize = 960 * 4; // 10 ms of stereo f32 at 48 kHz

// The microphone is never a service of the desktop server. Only a call that
// both sides accepted can subscribe to it. Capture is shared across calls.
lazy_static::lazy_static! {
    static ref MICROPHONE: GenericService = capture(true);
    static ref VOICE_INPUT: Mutex<Option<String>> = Mutex::new(None);
}
static RESTART_AUDIO: AtomicBool = AtomicBool::new(false);
static RESTART_MIC: AtomicBool = AtomicBool::new(false);

pub fn new() -> GenericService {
    capture(false)
}

fn capture(voice: bool) -> GenericService {
    let name = if voice { "voice" } else { NAME };
    let svc = EmptyExtraFieldService::new(name.to_owned(), true);
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    GenericService::repeat::<cpal_impl::State, _, _>(&svc, 33, move |sp, state| {
        cpal_impl::run(sp, state, voice)
    });
    #[cfg(any(target_os = "linux", target_os = "android"))]
    GenericService::run(&svc, move |sp| pa_impl::run(sp, voice));
    svc.sp
}

type VoicePacket = (tokio::time::Instant, Arc<Message>);

#[derive(Clone)]
pub(super) struct VoiceSender {
    tx: tokio::sync::mpsc::Sender<VoicePacket>,
    pending_format: Option<Arc<Message>>,
}

impl VoiceSender {
    pub(super) fn send(&mut self, message: Arc<Message>) {
        // Never block the capture thread on a slow link. Keep the most recent
        // format until it has gone out ahead of any frame with that format.
        let now = tokio::time::Instant::now();
        if !message.has_audio_frame() {
            self.pending_format = Some(message.clone());
        }
        if let Some(format) = self.pending_format.as_ref() {
            if self.tx.try_send((now, format.clone())).is_err() {
                return;
            }
            self.pending_format = None;
        }
        if message.has_audio_frame() {
            let _ = self.tx.try_send((now, message));
        }
    }
}

pub(crate) struct VoiceCapture {
    service: GenericService,
    id: i32,
    frames: tokio::sync::mpsc::Receiver<VoicePacket>,
}

impl VoiceCapture {
    pub(crate) fn start() -> Self {
        Self::subscribe(&MICROPHONE)
    }

    pub(crate) async fn next(&mut self) -> Option<Arc<Message>> {
        while let Some((at, message)) = self.frames.recv().await {
            if !message.has_audio_frame() || at.elapsed() <= Duration::from_millis(200) {
                return Some(message);
            }
        }
        None
    }

    fn subscribe(service: &GenericService) -> Self {
        // Host and viewer connection ids are local to different servers.
        static NEXT_ID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, frames) = tokio::sync::mpsc::channel(20);
        let mut subscriber = ConnInner::new(id, None, None);
        subscriber.voice = Some(VoiceSender {
            tx,
            pending_format: None,
        });
        let _input = VOICE_INPUT.lock().unwrap();
        service.on_subscribe(subscriber);
        Self {
            service: service.clone(),
            id,
            frames,
        }
    }
}

impl Drop for VoiceCapture {
    fn drop(&mut self) {
        let mut input = VOICE_INPUT.lock().unwrap();
        self.service.on_unsubscribe(self.id);
        if !self.service.has_subscribes() {
            input.take();
            RESTART_MIC.store(true, Ordering::Release);
        }
    }
}

pub fn get_voice_call_input_device() -> Option<String> {
    let device = VOICE_INPUT.lock().unwrap().clone();
    device.or_else(crate::get_default_sound_input)
}

pub fn set_voice_call_input_device(device: String) {
    let mut input = VOICE_INPUT.lock().unwrap();
    if input.as_ref() != Some(&device) {
        *input = Some(device);
        RESTART_MIC.store(true, Ordering::Release);
    }
}

pub fn restart() {
    RESTART_AUDIO.store(true, Ordering::Release);
}

fn restart_requested(voice: bool) -> bool {
    let restart = if voice { &RESTART_MIC } else { &RESTART_AUDIO };
    restart.swap(false, Ordering::AcqRel)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod pa_impl {
    use super::*;

    /// Reading the sample bytes back as `f32` needs a 4-byte aligned pointer.
    /// Returns an aligned copy only when `data` is not already aligned; `None`
    /// means the caller can reinterpret `data` where it is, with no copy.
    fn align_to_32_if_needed(data: &[u8]) -> Option<hbb_common::mem::AlignedU8Vec> {
        if (data.as_ptr() as usize & 3) == 0 {
            return None;
        }
        let mut buf = hbb_common::mem::aligned_u8_vec(data.len(), 4);
        buf.extend_from_slice(data);
        Some(buf)
    }

    #[tokio::main(flavor = "current_thread")]
    pub async fn run(sp: EmptyExtraFieldService, voice: bool) -> ResultType<()> {
        // The `_pa` ipc is served by the cm, which is not started at a login
        // screen, so connecting there fails and logs an error every second.
        // Wait here instead; audio starts once a user logs in. Poll slowly,
        // `is_prelogin` spawns a process on every call.
        #[cfg(target_os = "linux")]
        while crate::is_server() && crate::platform::is_prelogin() {
            if !sp.ok() {
                return Ok(());
            }
            hbb_common::sleep(3.).await;
        }
        restart_requested(voice);
        let mut encoder = AudioEncoder::new(Encoder::new(
            crate::platform::PA_SAMPLE_RATE,
            Stereo,
            LowDelay,
        )?);
        let format = Arc::new(create_format_msg(crate::platform::PA_SAMPLE_RATE, 2));
        #[cfg(target_os = "linux")]
        if voice && !crate::is_server() {
            // The viewer already runs in the user's session. Starting another
            // CM listener here used to race the host for the same socket.
            let device = VOICE_INPUT.lock().unwrap().clone();
            let recorder = crate::ipc::pulse_recorder(true, device)?;
            let mut buf = [0; AUDIO_DATA_SIZE_U8];
            sp.send_format(&format, true);
            while sp.ok() && !restart_requested(true) {
                sp.send_format(&format, false);
                recorder
                    .read(&mut buf)
                    .map_err(|err| hbb_common::anyhow::anyhow!("Pulse read failed: {err}"))?;
                send_pcm(&buf, &mut encoder, &sp);
            }
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        let mut stream = {
            let device = if voice {
                VOICE_INPUT.lock().unwrap().clone()
            } else {
                Some(Config::get_option("audio-input"))
            };
            let endpoint = if voice { "_pa_voice" } else { "_pa" };
            let mut stream = crate::ipc::connect(1000, endpoint).await?;
            stream
                .send(&crate::ipc::Data::Config((
                    if voice {
                        "voice-call-input"
                    } else {
                        "audio-input"
                    }
                    .to_owned(),
                    device,
                )))
                .await?;
            stream
        };
        sp.send_format(&format, true);
        #[cfg(target_os = "linux")]
        let zero_audio_frame: Vec<f32> = vec![0.; AUDIO_DATA_SIZE_U8 / 4];
        #[cfg(target_os = "android")]
        let mut android_data = vec![];
        while sp.ok() && !restart_requested(voice) {
            sp.send_format(&format, false);
            #[cfg(target_os = "linux")]
            {
                // Keep the existing Pulse worker on silence, but let cancellation
                // and device switches through even if the device is suspended.
                let data = match timeout(250, stream.next_raw()).await {
                    Ok(data) => data?,
                    Err(_) => continue,
                };
                if data.is_empty() {
                    send_f32(&zero_audio_frame, &mut encoder, &sp);
                    continue;
                }

                if data.len() != AUDIO_DATA_SIZE_U8 {
                    continue;
                }

                send_pcm(&data, &mut encoder, &sp);
            }

            #[cfg(target_os = "android")]
            {
                if scrap::android::ffi::get_audio_raw(&mut android_data, voice)
                    .await
                    .is_none()
                    || android_data.len() != AUDIO_DATA_SIZE_U8
                {
                    continue;
                }
                send_pcm(&android_data, &mut encoder, &sp);
            }
        }
        Ok(())
    }

    fn send_pcm(data: &[u8], encoder: &mut AudioEncoder, sp: &GenericService) {
        let aligned = align_to_32_if_needed(data);
        let bytes = aligned.as_deref().unwrap_or(data);
        // SAFETY: the input has one whole frame of aligned stereo f32 samples.
        let samples =
            unsafe { std::slice::from_raw_parts::<f32>(bytes.as_ptr().cast(), bytes.len() / 4) };
        send_f32(samples, encoder, sp);
    }
}

#[inline]
#[cfg(feature = "screencapturekit")]
pub fn is_screen_capture_kit_available() -> bool {
    cpal::available_hosts()
        .iter()
        .any(|host| *host == cpal::HostId::ScreenCaptureKit)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod audio_capture;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod audio_capture_error;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod audio_capture_queue;

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod cpal_impl {
    use self::service::Reset;
    use super::audio_capture_error::CaptureErrorHandler;
    use super::*;
    use cpal::{
        traits::{DeviceTrait, HostTrait, StreamTrait},
        Device, Host, InputCallbackInfo, SupportedStreamConfig,
    };

    lazy_static::lazy_static! {
        static ref HOST: Host = cpal::default_host();
    }

    const AUDIO_PACKETS_PER_SECOND: usize = 100;

    #[cfg(feature = "screencapturekit")]
    lazy_static::lazy_static! {
        static ref HOST_SCREEN_CAPTURE_KIT: Result<Host, cpal::HostUnavailable> = cpal::host_from_id(cpal::HostId::ScreenCaptureKit);
    }

    #[derive(Default)]
    pub struct State {
        stream: Option<ActiveCaptureStream>,
    }

    struct ActiveCaptureStream {
        stream: Option<Box<dyn StreamTrait>>,
        format: Arc<Message>,
        _encoder_worker: audio_capture_queue::CaptureEncoderWorker,
        errors: CaptureErrorHandler,
    }

    impl Drop for ActiveCaptureStream {
        fn drop(&mut self) {
            self.stream.take();
        }
    }

    impl super::service::Reset for State {
        fn reset(&mut self) {
            self.stream.take();
        }
    }

    pub fn run(sp: EmptyExtraFieldService, state: &mut State, voice: bool) -> ResultType<()> {
        let restart = restart_requested(voice)
            || state
                .stream
                .as_ref()
                .is_some_and(|s| s.errors.needs_restart());
        if let Some(stream) = state.stream.as_ref().filter(|_| !restart) {
            sp.send_format(&stream.format, false);
            return Ok(());
        }
        // Recreate on the service thread, outside the capture callbacks.
        state.reset();
        let stream = play(&sp, voice)?;
        sp.send_format(&stream.format, true);
        state.stream = Some(stream);
        Ok(())
    }

    #[derive(Clone, Copy)]
    struct CaptureFrameProcessorConfig {
        input_rate: u32,
        output_rate: u32,
        device_channel: u16,
        encode_channel: u16,
    }

    struct CaptureFrameProcessor {
        config: CaptureFrameProcessorConfig,
        resampler: Option<crate::audio_resampler::FixedFrameAudioResampler>,
        sender: audio_capture_queue::CapturePcmSender,
        rechannel_buffer: Vec<f32>,
    }

    struct CaptureStreamOutput {
        sender: audio_capture_queue::CapturePcmSender,
        sample_rate: u32,
        encode_channel: magnum_opus::Channels,
    }

    impl CaptureFrameProcessor {
        fn new(
            config: CaptureFrameProcessorConfig,
            sender: audio_capture_queue::CapturePcmSender,
        ) -> ResultType<Self> {
            let resampler = if config.input_rate == config.output_rate {
                None
            } else {
                let output_frames = config.output_rate as usize / AUDIO_PACKETS_PER_SECOND;
                Some(crate::audio_resampler::FixedFrameAudioResampler::new(
                    crate::audio_resampler::AudioResamplerConfig {
                        input_rate: config.input_rate,
                        output_rate: config.output_rate,
                        channels: config.device_channel,
                    },
                    output_frames,
                )?)
            };
            Ok(Self {
                config,
                resampler,
                sender,
                rechannel_buffer: Vec::with_capacity(
                    capture_packet_layout(config.output_rate, config.encode_channel)?.1,
                ),
            })
        }

        fn process(&mut self, data: &[f32]) -> ResultType<()> {
            let config = self.config;
            let sender = &mut self.sender;
            let rechannel_buffer = &mut self.rechannel_buffer;
            let mut send_packet = |packet: &[f32]| {
                let packet =
                    audio_capture::rechannel(packet, config.device_channel, rechannel_buffer);
                sender.submit(packet);
            };
            if let Some(resampler) = self.resampler.as_mut() {
                resampler.process_with(data, send_packet).with_context(|| {
                    format!(
                        "Failed to resample captured audio from {} Hz to {} Hz",
                        config.input_rate, config.output_rate
                    )
                })?;
            } else {
                send_packet(data);
            }
            Ok(())
        }
    }

    fn capture_packet_layout(sample_rate: u32, channels: u16) -> ResultType<(usize, usize)> {
        if sample_rate < AUDIO_PACKETS_PER_SECOND as u32 || channels == 0 {
            bail!("Invalid audio capture layout: sample_rate={sample_rate}, channels={channels}");
        }
        let frames = sample_rate as usize / AUDIO_PACKETS_PER_SECOND;
        let samples = frames.checked_mul(channels as usize).with_context(|| {
            format!(
                "Audio capture frame size overflow: sample_rate={sample_rate}, channels={channels}"
            )
        })?;
        Ok((frames, samples))
    }

    #[cfg(feature = "screencapturekit")]
    fn get_device(audio_input: &str) -> ResultType<(Device, SupportedStreamConfig)> {
        if !audio_input.is_empty() {
            return get_audio_input(audio_input);
        }
        if !is_screen_capture_kit_available() {
            return get_audio_input("");
        }
        let device = HOST_SCREEN_CAPTURE_KIT
            .as_ref()?
            .default_input_device()
            .with_context(|| "Failed to get default input device for loopback")?;
        let format = device
            .default_input_config()
            .map_err(|e| anyhow!(e))
            .with_context(|| "Failed to get input output format")?;
        log::info!("Default input format: {:?}", format);
        Ok((device, format))
    }

    #[cfg(windows)]
    fn get_device(audio_input: &str) -> ResultType<(Device, SupportedStreamConfig)> {
        if !audio_input.is_empty() {
            return get_audio_input(audio_input);
        }
        // WASAPI event-driven loopback needs Windows 10 1703. Older systems
        // can still record a microphone through the input path.
        // https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording
        // https://learn.microsoft.com/en-us/windows/win32/coreaudio/capturesharedeventdriven
        let device = HOST
            .default_output_device()
            .with_context(|| "Failed to get default output device for loopback")?;
        log::info!(
            "Default output device: {}",
            device.name().unwrap_or("".to_owned())
        );
        let format = device
            .default_output_config()
            .map_err(|e| anyhow!(e))
            .with_context(|| "Failed to get default output format")?;
        log::info!("Default output format: {:?}", format);
        Ok((device, format))
    }

    #[cfg(not(any(windows, feature = "screencapturekit")))]
    fn get_device(audio_input: &str) -> ResultType<(Device, SupportedStreamConfig)> {
        get_audio_input(audio_input)
    }

    fn get_audio_input(audio_input: &str) -> ResultType<(Device, SupportedStreamConfig)> {
        let mut device = None;
        #[cfg(feature = "screencapturekit")]
        if !audio_input.is_empty() && is_screen_capture_kit_available() {
            for d in HOST_SCREEN_CAPTURE_KIT
                .as_ref()?
                .devices()
                .with_context(|| "Failed to get audio devices")?
            {
                if d.name().unwrap_or("".to_owned()) == audio_input {
                    device = Some(d);
                    break;
                }
            }
        }
        if device.is_none() && !audio_input.is_empty() {
            for d in HOST
                .input_devices()
                .with_context(|| "Failed to get audio devices")?
            {
                if d.name().unwrap_or("".to_owned()) == audio_input {
                    device = Some(d);
                    break;
                }
            }
        }
        let device = device
            .or_else(|| HOST.default_input_device())
            .context("No audio input device available")?;
        log::info!("Input device: {}", device.name().unwrap_or("".to_owned()));
        let format = device
            .default_input_config()
            .map_err(|e| anyhow!(e))
            .with_context(|| "Failed to get default input format")?;
        log::info!("Default input format: {:?}", format);
        Ok((device, format))
    }

    fn play(sp: &GenericService, voice: bool) -> ResultType<ActiveCaptureStream> {
        use cpal::SampleFormat::*;
        let (device, config) = if voice {
            let input = VOICE_INPUT.lock().unwrap().clone();
            match input {
                Some(device) => get_device(&device)?,
                None => get_audio_input("")?,
            }
        } else {
            get_device(&Config::get_option("audio-input"))?
        };
        let sp = sp.clone();
        // Sample rate must be one of 8000, 12000, 16000, 24000, or 48000.
        let sample_rate_0 = config.sample_rate().0;
        let sample_rate = if sample_rate_0 < 12000 {
            8000
        } else if sample_rate_0 < 16000 {
            12000
        } else if sample_rate_0 < 24000 {
            16000
        } else if sample_rate_0 < 48000 {
            24000
        } else {
            48000
        };
        let ch = if config.channels() > 1 { Stereo } else { Mono };
        let max_channels = config.channels().max(ch as u16);
        let (_, max_packet_samples) = capture_packet_layout(sample_rate, max_channels)?;
        let encoder_config = audio_capture_queue::CaptureEncoderConfig {
            sample_rate,
            encode_channel: ch,
            max_packet_samples,
        };
        let (sender, encoder_worker) =
            audio_capture_queue::start_capture_encoder(encoder_config, sp)?;
        let output = CaptureStreamOutput {
            sender,
            sample_rate,
            encode_channel: ch,
        };
        let (stream, errors) = match config.sample_format() {
            I8 => build_input_stream::<i8>(device, &config, output)?,
            I16 => build_input_stream::<i16>(device, &config, output)?,
            I32 => build_input_stream::<i32>(device, &config, output)?,
            I64 => build_input_stream::<i64>(device, &config, output)?,
            U8 => build_input_stream::<u8>(device, &config, output)?,
            U16 => build_input_stream::<u16>(device, &config, output)?,
            U32 => build_input_stream::<u32>(device, &config, output)?,
            U64 => build_input_stream::<u64>(device, &config, output)?,
            F32 => build_input_stream::<f32>(device, &config, output)?,
            F64 => build_input_stream::<f64>(device, &config, output)?,
            f => bail!("unsupported audio format: {:?}", f),
        };
        stream.play()?;
        #[cfg(target_os = "macos")]
        log::info!("Audio capture start call succeeded");
        Ok(ActiveCaptureStream {
            stream: Some(Box::new(stream)),
            format: Arc::new(create_format_msg(sample_rate, ch as _)),
            _encoder_worker: encoder_worker,
            errors,
        })
    }

    fn convert_input_samples<T>(data: &[T]) -> impl Iterator<Item = f32> + '_
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
    {
        data.iter()
            .map(|sample| <f32 as cpal::FromSample<T>>::from_sample_(*sample))
    }

    #[cfg(target_os = "macos")]
    fn log_capture_startup<T>(
        data: &[T],
        received_samples: bool,
        received_signal: bool,
    ) -> (bool, bool)
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
    {
        // Starting capture does not guarantee sample delivery or audible data.
        if !received_samples && !data.is_empty() {
            log::info!(
                "Audio capture received first PCM block: {} samples",
                data.len()
            );
        }
        let has_signal = received_signal
            || convert_input_samples(data).any(|sample| sample.is_finite() && sample != 0.0);
        if !received_signal && has_signal {
            log::info!("Audio capture received first nonzero PCM");
        }
        (received_samples || !data.is_empty(), has_signal)
    }

    fn build_input_stream<T>(
        device: cpal::Device,
        config: &cpal::SupportedStreamConfig,
        output: CaptureStreamOutput,
    ) -> ResultType<(cpal::Stream, CaptureErrorHandler)>
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
    {
        let errors = CaptureErrorHandler::default();
        let callback_errors = errors.clone();
        let err_fn = move |err| callback_errors.handle(err);
        let processor_errors = errors.clone();
        #[cfg(target_os = "macos")]
        let (mut received_samples, mut received_signal) = (false, false);
        let sample_rate_0 = config.sample_rate().0;
        log::debug!("Audio sample rate : {}", output.sample_rate);
        let device_channel = config.channels();
        let (_, capture_frame_samples) = capture_packet_layout(sample_rate_0, device_channel)?;
        let mut frame = audio_capture::CaptureFrameBuffer::new(capture_frame_samples)?;
        let processor_config = CaptureFrameProcessorConfig {
            input_rate: sample_rate_0,
            output_rate: output.sample_rate,
            device_channel,
            encode_channel: output.encode_channel as _,
        };
        let mut processor = CaptureFrameProcessor::new(processor_config, output.sender)?;
        let timeout = None;
        let stream = device.build_input_stream(
            &config.config(),
            move |data: &[T], _: &InputCallbackInfo| {
                if processor_errors.needs_restart() {
                    return;
                }
                #[cfg(target_os = "macos")]
                {
                    (received_samples, received_signal) =
                        log_capture_startup(data, received_samples, received_signal);
                }
                frame.process(convert_input_samples(data), |frame| {
                    processor_errors.process_frame(|| processor.process(frame));
                });
            },
            err_fn,
            timeout,
        )?;
        Ok((stream, errors))
    }
}

fn create_format_msg(sample_rate: u32, channels: u16) -> Message {
    let format = AudioFormat {
        sample_rate,
        channels: channels as _,
        ..Default::default()
    };
    let mut misc = Misc::new();
    misc.set_audio_format(format);
    let mut msg = Message::new();
    msg.set_misc(misc);
    msg
}

// Use a per-encoder counter for the Noise(Zero) Gate Attack Time.
// every audio data length is set to 480
// MAX_AUDIO_ZERO_COUNT=800 is similar as Gate Attack Time 3~5s(Linux) || 6~8s(Windows)
const MAX_AUDIO_ZERO_COUNT: u16 = 800;

struct AudioEncoder {
    encoder: Encoder,
    zero_count: u16,
}

impl AudioEncoder {
    fn new(encoder: Encoder) -> Self {
        Self {
            encoder,
            zero_count: 0,
        }
    }

    fn should_encode(&mut self, data: &[f32]) -> bool {
        if data.iter().any(|x| *x != 0.) {
            self.zero_count = 0;
        } else if self.zero_count > MAX_AUDIO_ZERO_COUNT {
            if self.zero_count == MAX_AUDIO_ZERO_COUNT + 1 {
                log::debug!("Audio Zero Gate Attack");
                self.zero_count += 1;
            }
            return false;
        } else {
            self.zero_count += 1;
        }
        true
    }
}

fn send_f32(data: &[f32], encoder: &mut AudioEncoder, sp: &GenericService) {
    if !encoder.should_encode(data) {
        return;
    }
    // Android and PulseAudio both deliver one 10 ms frame per read.
    match encoder.encoder.encode_vec_float(data, data.len() * 6) {
        Ok(data) => {
            let mut msg_out = Message::new();
            msg_out.set_audio_frame(AudioFrame {
                data: data.into(),
                ..Default::default()
            });
            sp.send(msg_out);
        }
        Err(error) => log::warn!("Failed to encode audio frame: {error:?}"),
    }
}

#[cfg(test)]
mod voice_tests {
    use super::*;

    fn frame() -> Message {
        let mut message = Message::new();
        message.set_audio_frame(AudioFrame::new());
        message
    }

    #[tokio::test]
    async fn one_call_can_end_without_stopping_another_or_feeding_desktop_listeners() {
        let calls = GenericService::new("voice".into(), true);
        let desktop = GenericService::new(NAME.into(), true);
        let (tx, mut desktop_rx) = tokio::sync::mpsc::unbounded_channel();
        desktop.on_subscribe(ConnInner::new(1, Some(tx), None));
        let format = Arc::new(create_format_msg(48000, 2));
        desktop.send_format(&format, true);
        assert!(Arc::ptr_eq(&desktop_rx.try_recv().unwrap().1, &format));

        let mut first = VoiceCapture::subscribe(&calls);
        calls.send_format(&format, false);
        let mut second = VoiceCapture::subscribe(&calls);
        calls.send_format(&format, false);
        calls.send(frame());
        for capture in [&mut first, &mut second] {
            assert!(Arc::ptr_eq(&capture.frames.try_recv().unwrap().1, &format));
            assert!(capture.frames.try_recv().unwrap().1.has_audio_frame());
        }
        drop(first);
        calls.send(frame());
        assert!(second.next().await.unwrap().has_audio_frame());
        assert!(desktop_rx.try_recv().is_err());
        drop(second);
        assert!(!calls.has_subscribes());
        assert!(desktop.has_subscribes());
    }

    #[test]
    fn slow_call_keeps_the_replacement_format_ahead_of_new_samples() {
        let service = GenericService::new("voice".into(), true);
        let mut call = VoiceCapture::subscribe(&service);
        service.send_format(&Arc::new(create_format_msg(48000, 2)), true);
        for _ in 0..100 {
            service.send(frame());
        }
        let replacement = Arc::new(create_format_msg(24000, 1));
        service.send_format(&replacement, true);
        assert_eq!(call.frames.len(), 20);
        while call.frames.try_recv().is_ok() {}
        service.send(frame());
        assert!(Arc::ptr_eq(
            &call.frames.try_recv().unwrap().1,
            &replacement
        ));
        assert!(call.frames.try_recv().unwrap().1.has_audio_frame());
    }
}
