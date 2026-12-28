//! Bounded per-source timings. All durations use the local monotonic clock.
//! There are no cross-machine timestamp differences or per-frame log entries.
use std::time::{Duration, Instant};

const SAMPLES: usize = 128;

#[derive(Default)]
pub(crate) struct Durations {
    values: Vec<u32>,
    cursor: usize,
}

impl Durations {
    pub fn push(&mut self, d: Duration) {
        let us = d.as_micros().min(u32::MAX as u128) as u32;
        if self.values.len() < SAMPLES {
            self.values.push(us);
        } else {
            self.values[self.cursor] = us;
            self.cursor = (self.cursor + 1) % SAMPLES;
        }
    }

    pub fn take_p95_us(&mut self) -> Option<u32> {
        if self.values.is_empty() {
            return None;
        }
        let index = (self.values.len() * 95).div_ceil(100) - 1;
        let result = *self.values.select_nth_unstable(index).1;
        self.values.clear();
        self.cursor = 0;
        Some(result)
    }
}

pub(crate) fn trace_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("GEODOMDESK_MEDIA_TRACE").as_deref() == Ok("1"))
}

#[derive(Default)]
pub(crate) struct Receiver {
    queue: Durations,
    decode: Durations,
    submit: Durations,
    interval: Durations,
    input: Durations,
    input_queue: Durations,
    input_write: Durations,
    input_gaps: u32,
    last_submit: Option<Instant>,
    pending: Option<Instant>,
}

#[derive(Debug, serde::Serialize)]
pub struct FrameTimes {
    queue_us: u32,
    decode_us: u32,
    submit_us: u32,
    interval_us: Option<u32>,
    input_us: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_queue_us: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_write_us: Option<u32>,
    input_gaps: u32,
}

impl Receiver {
    pub fn input_write(&mut self, queued: Instant, started: Instant, sent: Instant) {
        self.input_queue.push(started.saturating_duration_since(queued));
        self.input_write.push(sent.saturating_duration_since(started));
    }

    pub fn mark_input(&mut self, sent: Instant) {
        if !self
            .pending
            .is_some_and(|t| sent.saturating_duration_since(t) < Duration::from_secs(1))
        {
            if self.pending.replace(sent).is_some() {
                self.input_gaps += 1;
            }
        }
    }

    pub fn frame(
        &mut self,
        arrived: Instant,
        start: Instant,
        decoded: Instant,
        submitted: Instant,
    ) {
        self.queue.push(start.saturating_duration_since(arrived));
        self.decode.push(decoded.saturating_duration_since(start));
        self.submit
            .push(submitted.saturating_duration_since(decoded));
        if let Some(last) = self.last_submit.replace(submitted) {
            self.interval
                .push(submitted.saturating_duration_since(last));
        }
        if let Some(input) = self.pending.filter(|t| *t <= arrived) {
            self.pending = None;
            // This is only the next incoming frame after an input write, not
            // evidence the remote app reacted or the display has scanned out.
            let elapsed = submitted.saturating_duration_since(input);
            if elapsed <= Duration::from_secs(1) {
                self.input.push(elapsed);
            } else {
                self.input_gaps += 1;
            }
        }
    }

    pub fn take(&mut self) -> Option<FrameTimes> {
        let Some(queue_us) = self.queue.take_p95_us() else {
            self.last_submit = None;
            return None;
        };
        Some(FrameTimes {
            queue_us,
            decode_us: self.decode.take_p95_us()?,
            submit_us: self.submit.take_p95_us()?,
            interval_us: self.interval.take_p95_us(),
            input_us: self.input.take_p95_us(),
            input_queue_us: self.input_queue.take_p95_us(),
            input_write_us: self.input_write.take_p95_us(),
            input_gaps: std::mem::take(&mut self.input_gaps),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_p95_keeps_the_last_samples_and_resets_on_read() {
        let mut d = Durations::default();
        assert_eq!(d.take_p95_us(), None);
        for n in 0..256 {
            d.push(Duration::from_micros(n));
        }
        assert_eq!(d.take_p95_us(), Some(249));
        assert_eq!(d.take_p95_us(), None);
        d.push(Duration::MAX);
        assert_eq!(d.take_p95_us(), Some(u32::MAX));
    }

    #[test]
    fn input_does_not_match_an_already_queued_picture_or_a_long_idle_gap() {
        let mut samples = Receiver::default();
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        samples.input_write(t(0), t(3), t(5));
        samples.mark_input(t(5));
        samples.mark_input(t(6));
        samples.frame(t(2), t(9), t(12), t(14));
        let sample = samples.take().unwrap();
        assert_eq!(sample.input_us, None);
        assert_eq!(
            (sample.queue_us, sample.decode_us, sample.submit_us),
            (7000, 3000, 2000)
        );
        assert_eq!(sample.input_queue_us, Some(3000));
        assert_eq!(sample.input_write_us, Some(2000));
        assert_eq!(sample.input_gaps, 0);
        samples.frame(t(12), t(13), t(18), t(20));
        assert_eq!(samples.take().unwrap().input_us, Some(15000));
        samples.mark_input(t(21));
        assert!(samples.take().is_none());
        samples.frame(t(2000), t(2001), t(2002), t(2004));
        let sample = samples.take().unwrap();
        assert_eq!(sample.input_us, None);
        assert_eq!(sample.interval_us, None);
        assert_eq!(sample.input_gaps, 1);
        assert_eq!(sample.input_write_us, None);
    }
}
