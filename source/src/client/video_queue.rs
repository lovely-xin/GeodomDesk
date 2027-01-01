//! One FIFO for a display's encoded frames and decoder controls. Only the
//! dedicated decoder thread waits. Network I/O never waits for a free slot.
use super::VIDEO_QUEUE_SIZE;
use base::message_proto::{video_frame::Union, VideoFrame};
use scrap::CodecFormat;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Condvar, Mutex,
    },
    time::{Duration, Instant},
};

const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const MAX_DECODE_BATCH: usize = 3;

pub(super) struct FrameStamp {
    bytes: usize,
    pub(super) key: bool,
    pub(super) reset_decoder: bool,
    pub(super) arrived: Instant,
    generation: usize,
}

#[derive(Default)]
pub(super) struct QueueSample {
    pub(super) depth: usize,
    pub(super) oldest: Duration,
    pub(super) peak_wait: Duration,
    pub(super) coalesced: usize,
}

pub(super) enum VideoData {
    Frame(VideoFrame, FrameStamp),
    Reset,
    RecordScreen(bool),
}

// A single in-flight request can serve several consumers. Only loss of
// a decoder reference requires dropping deltas. Stopping a recording must
// not cancel a pending switch to the RAM renderer.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum KeyReason {
    Recording,
    Rendering,
    Decoding,
}

#[derive(Default)]
struct State {
    pending: VecDeque<VideoData>,
    bytes: usize,
    sample: QueueSample,
    refresh: Option<(KeyReason, Instant)>,
    replace_hidden_frame: bool,
    reset_on_key: bool,
    // Earlier generations may drain to a recorder across a display reset,
    // but never across a privacy change or a non-recording switch.
    record_from: usize,
    closed: bool,
}

impl State {
    fn discard_frames(&mut self) {
        // Without the intervening pictures, only the last command of each
        // kind is meaningful. Keep those commands in their original order.
        let reset = self
            .pending
            .iter()
            .rposition(|v| matches!(v, VideoData::Reset));
        let record = self
            .pending
            .iter()
            .rposition(|v| matches!(v, VideoData::RecordScreen(_)));
        let mut position = 0;
        self.pending.retain(|_| {
            let keep = Some(position) == reset || Some(position) == record;
            position += 1;
            keep
        });
        self.bytes = 0;
    }

    // Drain only packets already waiting for the *current* RGB decoder.
    // Decode every reference, but convert only the last picture to RGB.
    // Don't cross a keyframe, display switch, decoder reset or recording command.
    fn batch_deltas(&mut self, frame: &mut VideoFrame, stamp: &mut FrameStamp) {
        for _ in 1..MAX_DECODE_BATCH {
            let Some(VideoData::Frame(next, next_stamp)) = self.pending.front_mut() else {
                break;
            };
            if next.display != frame.display || next_stamp.generation != stamp.generation {
                break;
            }
            let (batch, tail) = match (&mut frame.union, &mut next.union) {
                (Some(Union::Vp8s(a)), Some(Union::Vp8s(b)))
                | (Some(Union::Vp9s(a)), Some(Union::Vp9s(b)))
                | (Some(Union::Av1s(a)), Some(Union::Av1s(b)))
                | (Some(Union::H264s(a)), Some(Union::H264s(b)))
                | (Some(Union::H265s(a)), Some(Union::H265s(b))) => (&mut a.frames, &mut b.frames),
                _ => break,
            };
            if batch.is_empty()
                || batch.len() >= MAX_DECODE_BATCH
                || batch.iter().any(|p| p.key)
                || !matches!(&tail[..], [packet] if !packet.key)
            {
                break;
            }
            batch.append(tail);
            if let Some(VideoData::Frame(_, tail)) = self.pending.pop_front() {
                self.bytes -= tail.bytes;
                // Peak pressure uses the oldest frame. Handoff latency belongs
                // to the last visible picture, not an earlier reference.
                stamp.arrived = tail.arrived;
                self.sample.coalesced += 1;
            }
        }
    }

    fn request_render_key(&mut self, generation: usize) -> bool {
        if self.closed || self.pending.iter().any(|item| {
            matches!(item, VideoData::Frame(_, s) if s.key && s.generation == generation)
        }) {
            return false;
        }
        self.request_key(KeyReason::Rendering)
    }

    fn request_key(&mut self, reason: KeyReason) -> bool {
        if let Some((pending, sent)) = &mut self.refresh {
            *pending = (*pending).max(reason);
            if sent.elapsed() < REFRESH_INTERVAL {
                return false;
            }
            *sent = Instant::now();
        } else {
            self.refresh = Some((reason, Instant::now()));
        }
        true
    }
}

pub(super) struct FrameStatus {
    pub slow: bool,
    pub refresh: bool,
}

#[derive(Default)]
pub(super) struct VideoQueue {
    state: Mutex<State>,
    ready: Condvar,
    generation: AtomicUsize,
}

impl VideoQueue {
    pub(super) fn is_idle(&self) -> bool {
        self.state.lock().unwrap().pending.is_empty()
    }

    // Only recv records peak_wait. Counting a pending frame here and again
    // when it leaves would turn one stall into two slow intervals.
    pub(super) fn sample(&self) -> QueueSample {
        let mut state = self.state.lock().unwrap();
        let mut sample = std::mem::take(&mut state.sample);
        for data in &state.pending {
            if let VideoData::Frame(_, stamp) = data {
                if sample.depth == 0 {
                    sample.oldest = stamp.arrived.elapsed();
                }
                sample.depth += 1;
            }
        }
        sample
    }

    #[cfg(test)]
    pub(super) fn frame_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .pending
            .iter()
            .filter(|item| matches!(item, VideoData::Frame(..)))
            .count()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.state.lock().unwrap().pending.len()
    }

    pub(super) fn push_frame(&self, frame: VideoFrame) -> FrameStatus {
        let (key, bytes) = match &frame.union {
            Some(
                Union::Vp8s(f)
                | Union::Vp9s(f)
                | Union::Av1s(f)
                | Union::Av1Page(f)
                | Union::H264s(f)
                | Union::H265s(f),
            ) => f.frames.iter().fold((false, 0), |(key, bytes), packet| {
                (key || packet.key, bytes + packet.data.len())
            }),
            _ => (false, 0),
        };
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return FrameStatus {
                slow: true,
                refresh: false,
            };
        }
        // Measure pressure under the queue lock. A discarded delta is still
        // congestion even while another refresh request is rate-limited.
        let slow = !state.pending.is_empty();
        if !key && matches!(state.refresh, Some((KeyReason::Decoding, _))) {
            return FrameStatus {
                slow: true,
                refresh: state.request_key(KeyReason::Decoding),
            };
        }
        // Never evict just one reference frame. The latest key can start a
        // new sequence immediately, even if the previous sequence filled up.
        if state.pending.len() >= VIDEO_QUEUE_SIZE || state.bytes + bytes > MAX_QUEUED_BYTES {
            state.discard_frames();
            if !key {
                return FrameStatus {
                    slow: true,
                    refresh: state.request_key(KeyReason::Decoding),
                };
            }
        }
        if key {
            state.refresh = None;
        }
        let refresh = state
            .refresh
            .is_some_and(|(reason, _)| state.request_key(reason));
        state.replace_hidden_frame = false;
        state.bytes += bytes;
        state.pending.push_back(VideoData::Frame(
            frame,
            FrameStamp {
                bytes,
                key,
                reset_decoder: false,
                arrived: Instant::now(),
                generation: self.generation.load(Ordering::Acquire),
            },
        ));
        drop(state);
        self.ready.notify_one();
        FrameStatus {
            slow: slow || refresh,
            refresh,
        }
    }

    pub(super) fn is_current(&self, stamp: &FrameStamp) -> bool {
        stamp.generation == self.generation.load(Ordering::Acquire)
    }

    pub(super) fn can_record(&self, stamp: &FrameStamp) -> bool {
        let state = self.state.lock().unwrap();
        !state.closed && stamp.generation >= state.record_from
    }

    pub(super) fn request_record_key(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed
            || state.refresh.is_some()
            || state.pending.iter().any(|item| {
                matches!(item, VideoData::Frame(_, s) if s.key && s.generation >= state.record_from)
            })
        {
            return false;
        }
        state.request_key(KeyReason::Recording)
    }

    pub(super) fn request_render_key(&self, failed: &FrameStamp) -> bool {
        let mut state = self.state.lock().unwrap();
        self.is_current(failed) && state.request_render_key(failed.generation)
    }

    // A privacy transition can reuse the codec. Decode queued references
    // in order, but never publish or merge them with the next visible frame.
    pub(super) fn invalidate_output(&self) {
        let mut state = self.state.lock().unwrap();
        state.record_from = self
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
    }

    // A rotation may not change the byte count. Do not present old pixels
    // under new geometry, even if a decode was already in flight. A recorder
    // still sees every picture before the ordered reset.
    pub(super) fn switch_display(&self, recording: bool) {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        state.replace_hidden_frame = false;
        if matches!(state.refresh, Some((KeyReason::Rendering, _))) {
            state.refresh = None;
        }
        let previous = self.generation.fetch_add(1, Ordering::AcqRel);
        if !recording {
            state.record_from = previous.wrapping_add(1);
            state.discard_frames();
        }
        state.sample = QueueSample::default();
        if !matches!(state.pending.back(), Some(VideoData::Reset)) {
            state.pending.push_back(VideoData::Reset);
        }
        drop(state);
        self.ready.notify_one();
    }

    // A presentation setting can change while deltas from the old stream
    // are in flight. Keep their references until a new key is actually here.
    pub(super) fn reset_decoder_on_key(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        state.reset_on_key = true;
        state.request_render_key(self.generation.load(Ordering::Acquire))
    }

    pub(super) fn control(&self, command: VideoData) {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        // At most one reset and one recording transition between frames.
        for item in state.pending.iter_mut().rev() {
            if matches!(item, VideoData::Frame(..)) {
                break;
            }
            if std::mem::discriminant(item) == std::mem::discriminant(&command) {
                *item = command;
                return;
            }
        }
        state.pending.push_back(command);
        drop(state);
        self.ready.notify_one();
    }

    pub(super) fn expect_key(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        state.discard_frames();
        state.request_key(KeyReason::Decoding)
    }

    // A decode can finish after the next display has already queued its key.
    // Check ownership under the same lock as switch_display and push_frame.
    pub(super) fn recover_after_error(&self, failed: &FrameStamp) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed || !self.is_current(failed) {
            return false;
        }
        let mut found = false;
        let mut discarded = 0;
        state.pending.retain(|item| {
            if let VideoData::Frame(_, stamp) = item {
                found |= stamp.key;
                if !found {
                    discarded += stamp.bytes;
                    return false;
                }
            }
            true
        });
        state.bytes -= discarded;
        !found && state.request_key(KeyReason::Decoding)
    }

    // A privacy transition can hide the last update on a motionless desktop.
    // A newer picture or display reset supersedes it. Keep decoding deltas.
    pub(super) fn request_hidden_frame_replacement(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed
            || state.refresh.is_some()
            || state.replace_hidden_frame
            || state
                .pending
                .iter()
                .any(|item| matches!(item, VideoData::Frame(..) | VideoData::Reset))
        {
            return false;
        }
        state.replace_hidden_frame = true;
        true
    }

    // Only the video worker waits here. Do not keep a second decoder on
    // an idle connection beyond the outstanding refresh interval.
    #[cfg(any(feature = "vram", test))]
    pub(super) fn wait_for_next(&self, source: &FrameStamp) -> bool {
        let Some(left) = REFRESH_INTERVAL.checked_sub(source.arrived.elapsed()) else {
            return false;
        };
        let (state, _) = self
            .ready
            .wait_timeout_while(self.state.lock().unwrap(), left, |s| {
                !s.closed && s.pending.is_empty() && self.is_current(source)
            })
            .unwrap();
        !state.closed && self.is_current(source) && !state.pending.is_empty()
    }

    pub(super) fn take_refresh_request(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        let replace = std::mem::take(&mut state.replace_hidden_frame);
        !state.closed && (replace || state.refresh.is_some())
    }

    // The UI paints one picture per result, while feedback measures the
    // number of original frames drained from the queue.
    pub(super) fn recv(&self, batch_codec: Option<CodecFormat>) -> Option<(VideoData, usize)> {
        let state = self.state.lock().unwrap();
        let mut state = self
            .ready
            .wait_while(state, |s| !s.closed && s.pending.is_empty())
            .unwrap();
        let before = state.pending.len();
        let mut data = state.pending.pop_front()?;
        // Bind a renderer change to the actual key and its format. A display
        // reset still runs in FIFO order and supersedes the pending change.
        match &mut data {
            VideoData::Frame(_, stamp) if stamp.key => {
                stamp.reset_decoder = std::mem::take(&mut state.reset_on_key);
            }
            VideoData::Reset => state.reset_on_key = false,
            _ => {}
        }
        if matches!(data, VideoData::RecordScreen(false))
            && matches!(state.refresh, Some((KeyReason::Recording, _)))
        {
            state.refresh = None;
        }
        if let VideoData::Frame(frame, stamp) = &mut data {
            state.bytes -= stamp.bytes;
            state.sample.peak_wait = state.sample.peak_wait.max(stamp.arrived.elapsed());
            if !state.pending.is_empty() && batch_codec == Some(CodecFormat::from(&*frame)) {
                state.batch_deltas(frame, stamp);
            }
        }
        Some((data, before - state.pending.len()))
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.generation.fetch_add(1, Ordering::AcqRel);
        state.pending.clear();
        state.bytes = 0;
        drop(state);
        self.ready.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};

    fn frame(key: bool, display: i32) -> VideoFrame {
        let mut frame = VideoFrame::new();
        frame.display = display as _;
        frame.set_vp9s(EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                key,
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        });
        frame
    }

    #[test]
    fn renderer_change_keeps_deltas_until_one_reset_before_the_next_key() {
        let queue = VideoQueue::default();
        queue.push_frame(frame(false, 0));
        assert!(queue.reset_decoder_on_key());
        queue.control(VideoData::RecordScreen(true));
        assert!(!queue.reset_decoder_on_key());
        queue.push_frame(frame(false, 0));
        assert!(queue.take_refresh_request());
        queue.push_frame(frame(true, 0));
        assert!(!queue.take_refresh_request());
        queue.push_frame(frame(false, 0));
        assert!(matches!(queue.recv(None), Some((VideoData::Frame(_, s), 1)) if !s.key));
        assert!(matches!(
            queue.recv(None),
            Some((VideoData::RecordScreen(true), 1))
        ));
        assert!(matches!(queue.recv(None), Some((VideoData::Frame(_, s), 1)) if !s.key));
        assert!(matches!(
            queue.recv(None),
            Some((VideoData::Frame(_, s), 1)) if s.key && s.reset_decoder
        ));
        assert!(matches!(queue.recv(None), Some((VideoData::Frame(_, s), 1)) if !s.key));
        queue.push_frame(frame(true, 0));
        assert!(!queue.reset_decoder_on_key());
        queue.switch_display(false);
        queue.push_frame(frame(true, 0));
        assert!(matches!(queue.recv(None), Some((VideoData::Reset, 1))));
        assert!(matches!(
            queue.recv(None),
            Some((VideoData::Frame(_, _), 1))
        ));
        queue.close();
        assert!(queue.recv(None).is_none());
    }

    #[test]
    fn catch_up_preserves_references_controls_and_the_last_picture() {
        let queue = VideoQueue::default();
        for i in 0..6 {
            let mut next = frame(i == 0, 0);
            next.mut_vp9s().frames[0].pts = i;
            next.mut_vp9s().frames[0].data = vec![1, 2, 3].into();
            assert!(!queue.push_frame(next).refresh);
        }
        queue.control(VideoData::RecordScreen(true));
        queue.push_frame(frame(false, 0));
        queue.push_frame(frame(false, 0));
        assert_eq!(queue.frame_count(), 8);
        let read = |allow: bool| match queue.recv(allow.then_some(CodecFormat::VP9)).unwrap() {
            (VideoData::Frame(f, _), drained) => {
                let frames = &f.vp9s().frames;
                assert_eq!(frames.len(), drained);
                frames.iter().map(|p| p.pts).collect::<Vec<_>>()
            }
            _ => panic!("expected a frame"),
        };
        assert_eq!(read(true), [0]);
        assert_eq!(read(true), [1, 2, 3]);
        assert_eq!(queue.state.lock().unwrap().bytes, 6);
        assert_eq!(read(true), [4, 5]);
        assert_eq!(queue.state.lock().unwrap().bytes, 0);
        assert!(matches!(
            queue.recv(Some(CodecFormat::VP9)),
            Some((VideoData::RecordScreen(true), 1))
        ));
        assert_eq!(read(false).len(), 1);
        assert_eq!(read(false).len(), 1);
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn privacy_change_preserves_references_without_suppressing_the_last_update() {
        let q = VideoQueue::default();
        q.push_frame(frame(false, 0));
        q.invalidate_output();
        q.push_frame(frame(false, 0));
        let Some((VideoData::Frame(_, before), 1)) = q.recv(Some(CodecFormat::VP9)) else {
            panic!()
        };
        assert!(!q.is_current(&before));
        assert!(!q.can_record(&before));
        assert!(!q.request_hidden_frame_replacement());
        let Some((VideoData::Frame(_, after), 1)) = q.recv(Some(CodecFormat::VP9)) else {
            panic!()
        };
        assert!(q.is_current(&after));
        assert!(q.can_record(&after));
        assert!(q.is_idle());
        q.switch_display(true);
        assert!(!q.can_record(&before));
        assert!(q.can_record(&after));
        q.invalidate_output();
        assert!(!q.can_record(&after));
    }

    #[test]
    fn replacing_a_hidden_last_frame_is_one_shot_and_yields_to_new_output() {
        let q = VideoQueue::default();
        q.push_frame(frame(false, 0));
        q.push_frame(frame(false, 0));
        q.invalidate_output();
        q.recv(None).unwrap();
        assert!(!q.request_hidden_frame_replacement());
        q.recv(None).unwrap();
        assert!(q.request_hidden_frame_replacement());
        assert!(!q.request_hidden_frame_replacement());
        assert!(!q.push_frame(frame(false, 0)).refresh);
        assert!(!q.take_refresh_request());
        assert_eq!(q.frame_count(), 1);

        q.recv(None).unwrap();
        q.invalidate_output();
        assert!(q.request_hidden_frame_replacement());
        q.switch_display(false);
        assert!(!q.take_refresh_request());
        assert!(!q.request_hidden_frame_replacement());
        q.recv(None).unwrap();

        assert!(q.request_record_key());
        assert!(!q.request_hidden_frame_replacement());
        assert!(q.take_refresh_request());
    }

    #[test]
    fn privacy_recording_refresh_keeps_live_deltas_and_respects_queued_keys() {
        let q = VideoQueue::default();
        q.push_frame(frame(true, 0));
        q.invalidate_output();
        assert!(q.request_record_key()); // The queued key predates the privacy change.
        assert!(!q.request_record_key());
        assert!(!q.push_frame(frame(false, 0)).refresh);
        assert_eq!(q.frame_count(), 2);
        q.state.lock().unwrap().refresh.as_mut().unwrap().1 -= REFRESH_INTERVAL;
        assert!(q.push_frame(frame(false, 0)).refresh);
        assert_eq!(q.frame_count(), 3);
        assert!(!q.push_frame(frame(true, 0)).refresh);
        assert!(!q.take_refresh_request());
        assert!(!q.request_record_key());
    }

    #[test]
    fn renderer_recovery_survives_stop_recording_and_yields_to_new_output() {
        let q = VideoQueue::default();
        q.push_frame(frame(false, 0));
        let (VideoData::Frame(_, failed), _) = q.recv(None).unwrap() else {
            unreachable!();
        };
        assert!(q.request_record_key());
        assert!(!q.request_render_key(&failed));
        q.control(VideoData::RecordScreen(false));
        assert!(matches!(
            q.recv(None),
            Some((VideoData::RecordScreen(false), _))
        ));
        assert!(q.take_refresh_request());
        q.push_frame(frame(false, 0));
        assert_eq!(q.frame_count(), 1);
        q.push_frame(frame(true, 0));
        assert!(!q.take_refresh_request());
        assert!(!q.request_render_key(&failed));
        q.switch_display(false);
        assert!(!q.request_render_key(&failed));
        assert!(!q.take_refresh_request());
    }

    #[test]
    fn adapter_detection_keeps_deltas_and_borrows_the_recording_refresh() {
        let q = VideoQueue::default();
        assert!(q.request_record_key());
        assert!(!q.reset_decoder_on_key());
        q.control(VideoData::RecordScreen(false));
        assert!(matches!(
            q.recv(None),
            Some((VideoData::RecordScreen(false), _))
        ));
        assert!(q.take_refresh_request());
        q.push_frame(frame(false, 0));
        q.push_frame(frame(true, 0));
        assert!(!q.take_refresh_request());
        assert!(matches!(q.recv(None), Some((VideoData::Frame(_, s), _)) if !s.key));
        assert!(matches!(
            q.recv(None),
            Some((VideoData::Frame(_, s), 1)) if s.key && s.reset_decoder
        ));
    }

    #[test]
    fn prepared_decoder_expires_without_losing_the_next_key_or_crossing_a_switch() {
        let q = VideoQueue::default();
        q.push_frame(frame(false, 0));
        let Some((VideoData::Frame(_, mut source), _)) = q.recv(None) else {
            panic!();
        };
        assert!(q.reset_decoder_on_key());
        q.push_frame(frame(true, 0));
        assert!(q.wait_for_next(&source));
        source.arrived -= REFRESH_INTERVAL;
        assert!(!q.wait_for_next(&source));
        assert!(matches!(
            q.recv(None),
            Some((VideoData::Frame(_, s), 1)) if s.key && s.reset_decoder
        ));
        source.arrived = Instant::now();
        assert!(q.reset_decoder_on_key());
        q.switch_display(false);
        q.push_frame(frame(true, 0));
        assert!(!q.wait_for_next(&source));
        assert!(matches!(q.recv(None), Some((VideoData::Reset, 1))));
        assert!(matches!(
            q.recv(None),
            Some((VideoData::Frame(_, s), 1)) if s.key && !s.reset_decoder
        ));
    }

    #[test]
    fn stopping_recording_only_cancels_its_own_refresh() {
        for decoder_lost_reference in [false, true] {
            let q = VideoQueue::default();
            assert!(q.request_record_key());
            if decoder_lost_reference {
                assert!(!q.expect_key());
            }
            q.control(VideoData::RecordScreen(false));
            assert!(matches!(
                q.recv(None),
                Some((VideoData::RecordScreen(false), _))
            ));
            assert_eq!(q.take_refresh_request(), decoder_lost_reference);
            q.push_frame(frame(false, 0));
            assert_eq!(q.is_idle(), decoder_lost_reference);
        }
    }

    #[test]
    fn switch_invalidates_old_output_but_keeps_ordered_recording() {
        for recording in [false, true] {
            let queue = VideoQueue::default();
            queue.push_frame(frame(true, 0));
            let Some((VideoData::Frame(_, stamp), _)) = queue.recv(None) else {
                panic!()
            };
            assert!(queue.is_current(&stamp));
            queue.push_frame(frame(false, 0));
            queue.switch_display(recording);
            assert!(!queue.is_current(&stamp));
            assert_eq!(queue.can_record(&stamp), recording);
            assert_eq!(queue.frame_count(), usize::from(recording));
            if recording {
                assert!(matches!(queue.recv(None), Some((VideoData::Frame(..), 1))));
            }
            assert!(matches!(queue.recv(None), Some((VideoData::Reset, 1))));
            queue.push_frame(frame(true, 0));
            let Some((VideoData::Frame(_, stamp), _)) = queue.recv(None) else {
                panic!()
            };
            assert!(queue.is_current(&stamp));
            queue.close();
            assert!(!queue.is_current(&stamp));
            assert!(!queue.can_record(&stamp));
        }
    }

    #[test]
    fn stale_decode_errors_cannot_erase_a_new_stream_or_its_recording() {
        for recording in [false, true] {
            let q = VideoQueue::default();
            q.push_frame(frame(true, 0));
            let Some((VideoData::Frame(_, old), _)) = q.recv(None) else {
                panic!()
            };
            q.push_frame(frame(false, 0));
            q.switch_display(recording);
            q.push_frame(frame(true, 1));
            assert!(!q.recover_after_error(&old));
            assert!(!q.take_refresh_request());
            if recording {
                assert!(matches!(q.recv(None), Some((VideoData::Frame(..), 1))));
            }
            assert!(matches!(q.recv(None), Some((VideoData::Reset, 1))));
            let Some((VideoData::Frame(f, current), _)) = q.recv(None) else {
                panic!()
            };
            assert_eq!(f.display, 1);
            assert!(q.recover_after_error(&current));
            assert!(q.take_refresh_request());
            q.push_frame(frame(true, 1));
            assert!(!q.take_refresh_request());
            assert_eq!(q.frame_count(), 1);
        }
    }

    #[test]
    fn queued_key_repairs_failed_reference_without_another_refresh() {
        let q = VideoQueue::default();
        q.push_frame(frame(true, 0));
        let Some((VideoData::Frame(_, failed), _)) = q.recv(None) else {
            panic!()
        };
        let mut delta = frame(false, 0);
        delta.mut_vp9s().frames[0].data = vec![1, 2, 3].into();
        q.push_frame(delta.clone());
        q.control(VideoData::RecordScreen(true));
        q.push_frame(frame(true, 0));
        q.push_frame(delta);
        assert!(!q.recover_after_error(&failed));
        assert_eq!(q.state.lock().unwrap().bytes, 3);
        assert!(matches!(
            q.recv(None),
            Some((VideoData::RecordScreen(true), _))
        ));
        assert!(matches!(q.recv(None), Some((VideoData::Frame(_, stamp), _)) if stamp.key));
        assert_eq!(q.frame_count(), 1);
    }

    #[test]
    fn sampling_distinguishes_live_backlog_from_completed_catch_up() {
        let queue = VideoQueue::default();
        queue.control(VideoData::Reset);
        for _ in 0..3 {
            queue.push_frame(frame(false, 1));
        }
        let sample = queue.sample();
        assert_eq!(sample.depth, 3);
        assert!(sample.peak_wait.is_zero());
        assert!(matches!(
            queue.recv(Some(CodecFormat::VP9)),
            Some((VideoData::Reset, 1))
        ));
        assert!(matches!(
            queue.recv(Some(CodecFormat::VP9)),
            Some((VideoData::Frame(..), 3))
        ));
        let drained = queue.sample();
        assert_eq!(drained.depth, 0);
        assert!(drained.oldest.is_zero());
        assert!(drained.peak_wait >= sample.oldest);
        assert_eq!(drained.coalesced, 2);
        assert_eq!(queue.sample().coalesced, 0);
    }

    #[test]
    fn throughput_counts_inputs_even_when_batches_cross_a_sample_boundary() {
        let mut rate = super::super::DecodeRate::default();
        for _ in 0..6 {
            assert_eq!(rate.observe(Duration::from_millis(30), 3), None);
        }
        assert_eq!(rate.observe(Duration::from_millis(30), 3), Some(100));
    }

    #[test]
    fn decoder_stall_ages_out_without_hiding_a_sustained_slowdown() {
        let mut rate = super::super::DecodeRate::default();
        for _ in 0..3 {
            assert_eq!(rate.observe(Duration::from_secs(1), 1), None);
        }
        for _ in 0..9 {
            assert_eq!(rate.observe(Duration::from_millis(5), 1), None);
        }
        assert_eq!(rate.observe(Duration::from_secs(3), 1), Some(3));
        for _ in 0..2 {
            assert_eq!(rate.observe(Duration::from_millis(250), 1), None);
            assert_eq!(rate.observe(Duration::from_millis(500), 2), Some(4));
        }
        assert_eq!(rate.observe(Duration::from_millis(20), 2), None);
        assert_eq!(rate.observe(Duration::from_millis(10), 1), Some(100));
        assert_eq!(rate.observe(Duration::from_millis(30), 3), None);
    }

    #[test]
    fn batching_stops_at_codec_display_key_and_reset_boundaries() {
        let queue = VideoQueue::default();
        queue.push_frame(frame(false, 0));
        queue.push_frame(frame(false, 1));
        queue.push_frame(frame(true, 1));
        queue.push_frame(frame(false, 1));
        let mut h264 = frame(false, 1);
        h264.set_h264s(h264.vp9s().clone());
        queue.push_frame(h264.clone());
        queue.push_frame(h264);
        queue.control(VideoData::Reset);
        queue.push_frame(frame(false, 1));
        for remaining in (2..=7).rev() {
            assert!(matches!(
                queue.recv(Some(CodecFormat::VP9)),
                Some((VideoData::Frame(..), 1))
            ));
            assert_eq!(queue.len(), remaining);
        }
        assert!(matches!(
            queue.recv(Some(CodecFormat::VP9)),
            Some((VideoData::Reset, 1))
        ));
        assert!(matches!(
            queue.recv(Some(CodecFormat::VP9)),
            Some((VideoData::Frame(..), 1))
        ));
    }

    #[test]
    fn h26x_batching_is_opt_in_and_never_merges_another_codec() {
        for codec in [CodecFormat::H264, CodecFormat::H265] {
            let queue = VideoQueue::default();
            let mut packet = frame(false, 1);
            let data = packet.take_vp9s();
            match codec {
                CodecFormat::H264 => packet.set_h264s(data),
                _ => packet.set_h265s(data),
            }
            for _ in 0..5 {
                assert!(!queue.push_frame(packet.clone()).refresh);
            }
            assert!(matches!(queue.recv(None), Some((VideoData::Frame(..), 1))));
            assert!(matches!(
                queue.recv(Some(CodecFormat::AV1)),
                Some((VideoData::Frame(..), 1))
            ));
            assert!(matches!(
                queue.recv(Some(codec)),
                Some((VideoData::Frame(..), 3))
            ));
            assert_eq!(queue.frame_count(), 0);
        }
    }

    #[test]
    fn missing_reference_reports_backpressure_even_if_the_queue_is_empty() {
        let q = VideoQueue::default();
        q.expect_key();
        let _ = q.push_frame(frame(false, 1));
        assert!(q.is_idle());
        let dropped = q.push_frame(frame(false, 2));
        assert!(dropped.slow && !dropped.refresh);
        let key = q.push_frame(frame(true, 3));
        assert!(!key.slow && !key.refresh);
    }

    #[test]
    fn overflow_preserves_controls_and_waits_for_a_new_reference() {
        let queue = VideoQueue::default();
        queue.control(VideoData::RecordScreen(true));
        assert!(!queue.push_frame(frame(true, 1)).refresh);
        queue.control(VideoData::Reset);
        for _ in 3..VIDEO_QUEUE_SIZE {
            assert!(!queue.push_frame(frame(false, 2)).refresh);
        }
        assert!(queue.push_frame(frame(false, 3)).refresh);
        let discarded = queue.push_frame(frame(false, 4));
        assert!(discarded.slow && !discarded.refresh);
        assert!(!queue.push_frame(frame(true, 5)).refresh);
        assert!(!queue.push_frame(frame(false, 6)).refresh);
        assert_eq!(queue.len(), 4);
        assert!(matches!(
            queue.recv(None),
            Some((VideoData::RecordScreen(true), 1))
        ));
        assert!(matches!(queue.recv(None), Some((VideoData::Reset, 1))));
        for expected in [5, 6] {
            assert!(
                matches!(queue.recv(None), Some((VideoData::Frame(f, _), 1)) if f.display == expected)
            );
        }
    }

    #[test]
    fn refresh_keeps_the_latest_recording_state_across_repeated_overload() {
        let queue = VideoQueue::default();
        for i in 0..VIDEO_QUEUE_SIZE * 4 {
            queue.control(VideoData::RecordScreen(i % 2 == 0));
            queue.push_frame(frame(true, 0));
        }
        queue.expect_key();
        assert_eq!(queue.len(), 1);
        assert!(matches!(
            queue.recv(None),
            Some((VideoData::RecordScreen(false), 1))
        ));
    }

    #[test]
    fn key_frame_burst_is_bounded_and_a_closed_decoder_cannot_restart() {
        let queue = VideoQueue::default();
        for i in 0..=VIDEO_QUEUE_SIZE {
            assert!(!queue.push_frame(frame(true, i as i32)).refresh);
        }
        assert_eq!(queue.len(), 1);
        assert!(
            matches!(queue.recv(None), Some((VideoData::Frame(f, _), 1)) if f.display as usize == VIDEO_QUEUE_SIZE)
        );
        assert!(queue.expect_key());
        assert!(!queue.expect_key());
        queue.close();
        assert!(!queue.push_frame(frame(true, 1)).refresh);
        assert!(queue.recv(None).is_none());
    }
}
