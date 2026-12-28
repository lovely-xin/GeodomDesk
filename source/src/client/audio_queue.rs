//! The audio device can stall during startup or a default-device change.
//! Keep a short queue of recent Opus packets without delaying the peer loop.
use super::{AudioFormat, AudioFrame, MediaData};
use std::{
    collections::VecDeque,
    sync::{mpsc::RecvTimeoutError, Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

// Capture normally emits one packet per 10 ms. Bound both bursts and the
// age of the last packet when the source has since gone silent.
const CAPACITY: usize = 20;
const MAX_AGE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Pending {
    format: Option<AudioFormat>,
    frames: VecDeque<(Instant, AudioFrame)>,
    closed: bool,
}

impl Pending {
    fn idle(&self) -> bool {
        self.frames.is_empty() && self.format.is_none() && !self.closed
    }

    fn pop(&mut self) -> Option<MediaData> {
        if let Some(format) = self.format.take() {
            return Some(MediaData::AudioFormat(format));
        }
        while let Some((at, frame)) = self.frames.pop_front() {
            if at.elapsed() < MAX_AGE {
                return Some(MediaData::AudioFrame(frame));
            }
        }
        None
    }
}

#[derive(Default)]
struct Queue {
    pending: Mutex<Pending>,
    ready: Condvar,
}

pub(crate) struct MediaSender(Arc<Queue>);
pub(super) struct MediaReceiver(Arc<Queue>);

pub(super) fn channel() -> (MediaSender, MediaReceiver) {
    let queue = Arc::new(Queue::default());
    (MediaSender(queue.clone()), MediaReceiver(queue))
}

impl MediaSender {
    pub(crate) fn send(&self, data: MediaData) {
        let mut q = self.0.pending.lock().unwrap();
        let wake = q.idle();
        match data {
            MediaData::AudioFormat(format) => {
                // A new format starts a fresh decoder even at the same rate.
                q.frames.clear();
                q.format = Some(format);
            }
            MediaData::AudioFrame(frame) => {
                if q.frames.len() == CAPACITY {
                    q.frames.pop_front();
                }
                q.frames.push_back((Instant::now(), frame));
            }
        }
        drop(q);
        if wake {
            self.0.ready.notify_one();
        }
    }
}

impl Drop for MediaSender {
    fn drop(&mut self) {
        self.0.pending.lock().unwrap().closed = true;
        self.0.ready.notify_one();
    }
}

impl MediaReceiver {
    pub(super) fn receive(
        &self,
        interval: Option<Duration>,
    ) -> Result<MediaData, RecvTimeoutError> {
        let mut q = self.0.pending.lock().unwrap();
        loop {
            if q.closed {
                return Err(RecvTimeoutError::Disconnected);
            }
            if let Some(data) = q.pop() {
                return Ok(data);
            }
            if let Some(interval) = interval {
                let (next, timeout) = self
                    .0
                    .ready
                    .wait_timeout_while(q, interval, |q| q.idle())
                    .unwrap();
                if timeout.timed_out() && next.idle() {
                    return Err(RecvTimeoutError::Timeout);
                }
                q = next;
            } else {
                q = self.0.ready.wait(q).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(value: u8) -> MediaData {
        MediaData::AudioFrame(AudioFrame {
            data: vec![value].into(),
            ..Default::default()
        })
    }

    #[test]
    fn format_precedes_only_the_latest_frames() {
        let (tx, rx) = channel();
        tx.send(frame(99));
        tx.send(MediaData::AudioFormat(AudioFormat::default()));
        tx.send(frame(98));
        tx.send(MediaData::AudioFormat(AudioFormat {
            sample_rate: 48_000,
            ..Default::default()
        }));
        for i in 0..CAPACITY + 3 {
            tx.send(frame(i as u8));
        }
        assert!(
            matches!(rx.receive(None), Ok(MediaData::AudioFormat(f)) if f.sample_rate == 48_000)
        );
        {
            let q = rx.0.pending.lock().unwrap();
            assert_eq!(q.frames.len(), CAPACITY);
            assert_eq!(q.frames.front().unwrap().1.data[0], 3);
        }
        drop(tx);
        assert!(matches!(
            rx.receive(None),
            Err(RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn stale_audio_is_discarded_before_the_recovery_timer_fires() {
        let (tx, rx) = channel();
        tx.send(frame(1));
        rx.0.pending.lock().unwrap().frames[0].0 -= MAX_AGE;
        assert!(matches!(
            rx.receive(Some(Duration::ZERO)),
            Err(RecvTimeoutError::Timeout)
        ));
    }
}
