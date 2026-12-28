use crate::CodecFormat;
use base::message_proto::{message, video_frame, EncodedVideoFrame, Message};
#[cfg(feature = "hwcodec")]
use hbb_common::anyhow::anyhow;
use hbb_common::{bail, chrono, log, ResultType};
#[cfg(feature = "hwcodec")]
use hwcodec::mux::{MuxContext, Muxer};
use std::{
    convert::TryFrom,
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
        Arc,
    },
    time::Instant,
};
use webm::mux::{self, Segment, Track, VideoTrack, Writer};

const MIN_SECS: u64 = 1;

// Replace characters that are invalid in Windows filename components so recordings remain portable.
// Control characters are also replaced because they can make filenames invalid
// on Windows or invisible and difficult to handle on Linux and macOS.
fn sanitize_filename_component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct RecorderContext {
    pub server: bool,
    pub id: String,
    pub dir: String,
    pub display_idx: usize,
    pub camera: bool,
    pub tx: Option<Sender<RecordState>>,
}

#[derive(Debug, Clone)]
pub struct RecorderContext2 {
    pub filename: String,
    pub width: usize,
    pub height: usize,
    pub format: CodecFormat,
}

impl RecorderContext2 {
    pub fn set_filename(&mut self, ctx: &RecorderContext) -> ResultType<()> {
        if !PathBuf::from(&ctx.dir).exists() {
            std::fs::create_dir_all(&ctx.dir)?;
        }
        let file = if ctx.server { "incoming" } else { "outgoing" }.to_string()
            + "_"
            + &sanitize_filename_component(&ctx.id)
            + &chrono::Local::now().format("_%Y%m%d%H%M%S%3f_").to_string()
            + &format!(
                "{}{}_",
                if ctx.camera { "camera" } else { "display" },
                ctx.display_idx
            )
            + &self.format.to_string().to_lowercase()
            + if self.format == CodecFormat::VP9
                || self.format == CodecFormat::VP8
                || self.format == CodecFormat::AV1
            {
                ".webm"
            } else {
                ".mp4"
            };
        let dir = PathBuf::from(&ctx.dir);
        let mut path = dir.join(&file);
        if path.try_exists()? {
            let Some((stem, ext)) = file.rsplit_once('.') else {
                bail!("missing recording extension");
            };
            for suffix in 1..=100 {
                path = dir.join(format!("{stem}_{suffix}.{ext}"));
                if !path.try_exists()? {
                    break;
                }
            }
            if path.try_exists()? {
                bail!("recording path already in use");
            }
        }
        self.filename = path.to_string_lossy().into_owned();
        Ok(())
    }
}

unsafe impl Send for Recorder {}
unsafe impl Sync for Recorder {}

pub trait RecorderApi {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self>
    where
        Self: Sized;
    fn write_video(&mut self, frame: &EncodedVideoFrame) -> bool;
}

#[derive(Debug)]
pub enum RecordState {
    NewFile(String),
    NewFrame,
    WriteTail,
    RemoveFile,
}

pub struct Recorder {
    pub inner: Option<Box<dyn RecorderApi>>,
    ctx: RecorderContext,
    ctx2: Option<RecorderContext2>,
    pts: Option<i64>,
    needs_key: bool,
}

impl Deref for Recorder {
    type Target = Option<Box<dyn RecorderApi>>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Recorder {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl Recorder {
    pub fn new(ctx: RecorderContext) -> ResultType<Self> {
        Ok(Self {
            inner: None,
            ctx,
            ctx2: None,
            pts: None,
            needs_key: true,
        })
    }

    // A skipped reference breaks the recording even when the live decoder
    // kept it. Preserve the last timestamp to detect a stream restart.
    pub fn require_key_frame(&mut self) {
        self.needs_key = true;
    }

    fn open(&mut self, width: usize, height: usize, format: CodecFormat) -> ResultType<()> {
        let mut ctx = RecorderContext2 {
            width,
            height,
            format,
            filename: String::new(),
        };
        ctx.set_filename(&self.ctx)?;
        self.inner = Some(match format {
            CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1 => {
                Box::new(WebmRecorder::new(self.ctx.clone(), ctx.clone())?)
            }
            #[cfg(feature = "hwcodec")]
            CodecFormat::H264 | CodecFormat::H265 => {
                Box::new(HwRecorder::new(self.ctx.clone(), ctx.clone())?)
            }
            _ => bail!("unsupported recording format"),
        });
        self.send_state(RecordState::NewFile(ctx.filename.clone()));
        self.ctx2 = Some(ctx);
        Ok(())
    }

    pub fn write_message(&mut self, msg: &Message, w: usize, h: usize) -> ResultType<()> {
        if let Some(message::Union::VideoFrame(vf)) = &msg.union {
            if let Some(frame) = &vf.union {
                self.write_frame(frame, w, h)?;
            }
        }
        Ok(())
    }

    pub fn write_frame(
        &mut self,
        frame: &video_frame::Union,
        w: usize,
        h: usize,
    ) -> ResultType<()> {
        use video_frame::Union::*;
        let format = CodecFormat::from(frame);
        let frames = match frame {
            Vp8s(v) | Vp9s(v) | Av1s(v) => v,
            #[cfg(feature = "hwcodec")]
            H264s(v) | H265s(v) => v,
            _ => bail!("unsupported frame type"),
        };
        let mut written = false;
        for f in &frames.frames {
            if self.pts.is_some_and(|p| f.pts < p)
                || self
                    .ctx2
                    .as_ref()
                    .is_some_and(|c| c.width != w || c.height != h || c.format != format)
            {
                self.inner = None;
                self.ctx2 = None;
                self.pts = None;
                self.needs_key = true;
                written = false;
            }
            // A recording may start mid-GOP. Wait for a decodable segment
            // before creating a file or notifying the uploader.
            if self.needs_key && !f.key {
                continue;
            }
            if w == 0 || h == 0 {
                bail!("invalid recording dimensions");
            }
            if self.inner.is_none() {
                self.open(w, h, format)?;
            }
            if !self.inner.as_mut().is_some_and(|mux| mux.write_video(f)) {
                bail!("failed to write {format:?} video");
            }
            self.pts = Some(f.pts);
            self.needs_key = false;
            written = true;
        }
        if written {
            self.send_state(RecordState::NewFrame);
        }
        Ok(())
    }

    fn send_state(&self, state: RecordState) {
        self.ctx.tx.as_ref().map(|tx| tx.send(state));
    }
}

// rust-webm treats a short Ok(n) as success and unwraps current-position
// queries in its native callback. This newly created file has one writer.
struct RecordingFile<T> {
    file: T,
    position: u64,
    failed: Arc<AtomicBool>,
}

impl<T: Write> Write for RecordingFile<T> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Err(err) = self.file.write_all(data) {
            self.failed.store(true, Ordering::Relaxed);
            return Err(err);
        }
        self.position += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl<T: Seek> Seek for RecordingFile<T> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if pos != SeekFrom::Current(0) {
            self.position = self.file.seek(pos).inspect_err(|_| {
                self.failed.store(true, Ordering::Relaxed);
            })?;
        }
        Ok(self.position)
    }
}

fn finish_recording(
    ctx: &RecorderContext,
    file: &RecorderContext2,
    written: bool,
    start: Instant,
    finalized: bool,
) {
    if !finalized {
        log::error!(
            "Failed to finalize recording on display {}",
            ctx.display_idx
        );
    }
    let short = !written || start.elapsed().as_secs() < MIN_SECS;
    if short {
        std::fs::remove_file(&file.filename).ok();
    }
    if let Some(tx) = &ctx.tx {
        // Each recorder owns a separate upload queue. Cancel only this
        // unfinished upload and keep any usable local data.
        let _ = tx.send(if short || !finalized {
            RecordState::RemoveFile
        } else {
            RecordState::WriteTail
        });
    }
}

struct WebmRecorder {
    vt: VideoTrack,
    webm: Option<Segment<Writer<RecordingFile<File>>>>,
    failed: Arc<AtomicBool>,
    ctx: RecorderContext,
    ctx2: RecorderContext2,
    key: bool,
    written: bool,
    start: Instant,
}

impl RecorderApi for WebmRecorder {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self> {
        let failed = Arc::new(AtomicBool::new(false));
        let out = RecordingFile {
            file: OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&ctx2.filename)?,
            position: 0,
            failed: failed.clone(),
        };
        let mut webm = match mux::Segment::new(mux::Writer::new(out)) {
            Some(v) => v,
            None => bail!("Failed to create webm mux"),
        };
        let vt = webm.add_video_track(
            ctx2.width as _,
            ctx2.height as _,
            None,
            if ctx2.format == CodecFormat::VP9 {
                mux::VideoCodecId::VP9
            } else if ctx2.format == CodecFormat::VP8 {
                mux::VideoCodecId::VP8
            } else {
                mux::VideoCodecId::AV1
            },
        );
        if ctx2.format == CodecFormat::AV1 {
            // [129, 8, 12, 0] in 3.6.0, but zero works
            let codec_private = vec![0, 0, 0, 0];
            if !webm.set_codec_private(vt.track_number(), &codec_private) {
                bail!("Failed to set codec private");
            }
        }
        Ok(WebmRecorder {
            vt,
            webm: Some(webm),
            failed,
            ctx,
            ctx2,
            key: false,
            written: false,
            start: Instant::now(),
        })
    }

    fn write_video(&mut self, frame: &EncodedVideoFrame) -> bool {
        if frame.key {
            self.key = true;
        }
        if self.key {
            let ok = u64::try_from(frame.pts)
                .ok()
                .and_then(|pts| pts.checked_mul(1_000_000))
                .is_some_and(|ns| self.vt.add_frame(&frame.data, ns, frame.key))
                && !self.failed.load(Ordering::Relaxed);
            if ok {
                self.written = true;
            } else {
                self.failed.store(true, Ordering::Relaxed);
            }
            ok
        } else {
            false
        }
    }
}

impl Drop for WebmRecorder {
    fn drop(&mut self) {
        let finalized = self.webm.take().is_some_and(|webm| {
            let result = webm.try_finalize(None);
            let success = result.is_ok();
            // Writer::unwrap releases rust-webm's native writer.
            drop(result.unwrap_or_else(|writer| writer).unwrap());
            success && !self.failed.load(Ordering::Relaxed)
        });
        finish_recording(&self.ctx, &self.ctx2, self.written, self.start, finalized);
    }
}

#[cfg(feature = "hwcodec")]
struct HwRecorder {
    muxer: Option<Muxer>,
    ctx: RecorderContext,
    ctx2: RecorderContext2,
    written: bool,
    failed: bool,
    key: bool,
    start: Instant,
}

#[cfg(feature = "hwcodec")]
impl RecorderApi for HwRecorder {
    fn new(ctx: RecorderContext, ctx2: RecorderContext2) -> ResultType<Self> {
        let muxer = Muxer::new(MuxContext {
            filename: ctx2.filename.clone(),
            width: ctx2.width,
            height: ctx2.height,
            is265: ctx2.format == CodecFormat::H265,
            framerate: crate::hwcodec::DEFAULT_FPS as _,
        })
        .map_err(|_| anyhow!("Failed to create hardware muxer"))?;
        Ok(HwRecorder {
            muxer: Some(muxer),
            ctx,
            ctx2,
            written: false,
            failed: false,
            key: false,
            start: Instant::now(),
        })
    }

    fn write_video(&mut self, frame: &EncodedVideoFrame) -> bool {
        if frame.key {
            self.key = true;
        }
        if self.key {
            let ok = self
                .muxer
                .as_mut()
                .map(|m| m.write_video(&frame.data, frame.key).is_ok())
                .unwrap_or_default();
            if ok {
                self.written = true;
            } else {
                self.failed = true;
            }
            ok
        } else {
            false
        }
    }
}

#[cfg(feature = "hwcodec")]
impl Drop for HwRecorder {
    fn drop(&mut self) {
        let finalized = self
            .muxer
            .take()
            .is_some_and(|mut m| m.write_tail().is_ok());
        finish_recording(
            &self.ctx,
            &self.ctx2,
            self.written,
            self.start,
            finalized && !self.failed,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::EncodedVideoFrames;

    #[test]
    fn recording_writer_completes_short_writes_and_reports_exhaustion() {
        struct Short(Vec<u8>);
        impl Write for Short {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let n = buf.len().min(2).min(5 - self.0.len());
                self.0.extend_from_slice(&buf[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut out = RecordingFile {
            file: Short(Vec::new()),
            position: 0,
            failed: Default::default(),
        };
        assert_eq!(out.write(b"abcd").unwrap(), 4);
        assert_eq!(out.position, 4);
        assert!(out.write(b"ef").is_err());
        assert!(out.failed.load(Ordering::Relaxed));
    }

    #[test]
    fn only_accepted_recording_packets_advance_the_uploader() {
        struct Sink;
        impl RecorderApi for Sink {
            fn new(_: RecorderContext, _: RecorderContext2) -> ResultType<Self> {
                Ok(Sink)
            }
            fn write_video(&mut self, frame: &EncodedVideoFrame) -> bool {
                frame.key
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let mut r = Recorder::new(RecorderContext {
            server: true,
            id: String::new(),
            dir: String::new(),
            display_idx: 0,
            camera: false,
            tx: Some(tx),
        })
        .unwrap();
        let frame = |pts, key| {
            video_frame::Union::Vp9s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame {
                    pts,
                    key,
                    ..Default::default()
                }]
                .into(),
                ..Default::default()
            })
        };
        r.write_frame(&frame(0, false), 4, 4).unwrap();
        assert!(r.inner.is_none() && rx.try_recv().is_err());
        r.inner = Some(Box::new(Sink));
        r.write_frame(&frame(1, true), 4, 4).unwrap();
        assert!(matches!(rx.try_recv(), Ok(RecordState::NewFrame)));
        r.require_key_frame();
        r.write_frame(&frame(2, false), 4, 4).unwrap();
        assert!(rx.try_recv().is_err());
        r.write_frame(&frame(3, true), 4, 4).unwrap();
        assert!(matches!(rx.try_recv(), Ok(RecordState::NewFrame)));
        assert!(r.write_frame(&frame(4, false), 4, 4).is_err());
        assert!(rx.try_recv().is_err());
        r.require_key_frame();
        r.write_frame(&frame(0, false), 4, 4).unwrap();
        assert!(r.inner.is_none() && rx.try_recv().is_err());
    }

    #[test]
    fn sanitize_recording_filename_component() {
        assert_eq!(
            sanitize_filename_component("192.168.1.2:21118"),
            "192.168.1.2_21118"
        );
        assert_eq!(
            sanitize_filename_component("[2001:db8::1]:21118"),
            "[2001_db8__1]_21118"
        );
        assert_eq!(
            sanitize_filename_component("peer/name\\with?bad\nchars"),
            "peer_name_with_bad_chars"
        );
    }
}
