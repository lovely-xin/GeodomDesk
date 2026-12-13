//! One FIFO for a display's encoded frames and decoder controls. Only the
//! dedicated decoder thread waits. Network I/O never waits for a free slot.
use super::VIDEO_QUEUE_SIZE;
use base::message_proto::{video_frame::Union, VideoFrame};
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

pub(super) enum VideoData {
    Frame(VideoFrame, usize),
    Reset,
    RecordScreen(bool),
}

#[derive(Default)]
struct State {
    pending: VecDeque<VideoData>,
    bytes: usize,
    refresh: Option<Instant>,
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

    fn request_key(&mut self) -> bool {
        if self
            .refresh
            .is_some_and(|last| last.elapsed() < REFRESH_INTERVAL)
        {
            return false;
        }
        self.refresh = Some(Instant::now());
        true
    }
}

#[derive(Default)]
pub(super) struct VideoQueue {
    state: Mutex<State>,
    ready: Condvar,
}

impl VideoQueue {
    pub(super) fn len(&self) -> usize {
        self.state.lock().unwrap().pending.len()
    }

    // Return true only when the producer needs to request a fresh key frame.
    pub(super) fn push_frame(&self, frame: VideoFrame) -> bool {
        let (key, bytes) = match &frame.union {
            Some(
                Union::Vp8s(f)
                | Union::Vp9s(f)
                | Union::Av1s(f)
                | Union::H264s(f)
                | Union::H265s(f),
            ) => f.frames.iter().fold((false, 0), |(key, bytes), packet| {
                (key || packet.key, bytes + packet.data.len())
            }),
            _ => (false, 0),
        };
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        if !key && state.refresh.is_some() {
            return state.request_key();
        }
        // Never evict just one reference frame. The latest key can start a
        // new sequence immediately, even if the previous sequence filled up.
        if state.pending.len() >= VIDEO_QUEUE_SIZE || state.bytes + bytes > MAX_QUEUED_BYTES {
            state.discard_frames();
            if !key {
                return state.request_key();
            }
        }
        state.refresh = None;
        state.bytes += bytes;
        state.pending.push_back(VideoData::Frame(frame, bytes));
        drop(state);
        self.ready.notify_one();
        false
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
        state.request_key()
    }

    pub(super) fn recv(&self) -> Option<VideoData> {
        let state = self.state.lock().unwrap();
        let mut state = self
            .ready
            .wait_while(state, |s| !s.closed && s.pending.is_empty())
            .unwrap();
        let data = state.pending.pop_front()?;
        if let VideoData::Frame(_, bytes) = &data {
            state.bytes -= *bytes;
        }
        Some(data)
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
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
    fn overflow_preserves_controls_and_waits_for_a_new_reference() {
        let queue = VideoQueue::default();
        queue.control(VideoData::RecordScreen(true));
        assert!(!queue.push_frame(frame(true, 1)));
        queue.control(VideoData::Reset);
        for _ in 3..VIDEO_QUEUE_SIZE {
            assert!(!queue.push_frame(frame(false, 2)));
        }
        assert!(queue.push_frame(frame(false, 3)));
        assert!(!queue.push_frame(frame(false, 4)));
        assert!(!queue.push_frame(frame(true, 5)));
        assert!(!queue.push_frame(frame(false, 6)));
        assert_eq!(queue.len(), 4);
        assert!(matches!(queue.recv(), Some(VideoData::RecordScreen(true))));
        assert!(matches!(queue.recv(), Some(VideoData::Reset)));
        for expected in [5, 6] {
            assert!(matches!(queue.recv(), Some(VideoData::Frame(f, _)) if f.display == expected));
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
        assert!(matches!(queue.recv(), Some(VideoData::RecordScreen(false))));
    }

    #[test]
    fn key_frame_burst_is_bounded_and_a_closed_decoder_cannot_restart() {
        let queue = VideoQueue::default();
        for i in 0..=VIDEO_QUEUE_SIZE {
            assert!(!queue.push_frame(frame(true, i as i32)));
        }
        assert_eq!(queue.len(), 1);
        assert!(
            matches!(queue.recv(), Some(VideoData::Frame(f, _)) if f.display as usize == VIDEO_QUEUE_SIZE)
        );
        assert!(queue.expect_key());
        assert!(!queue.expect_key());
        queue.close();
        assert!(!queue.push_frame(frame(true, 1)));
        assert!(queue.recv().is_none());
    }
}
