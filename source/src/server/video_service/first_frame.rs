//! The helper's IPC heartbeat can keep running while its capture worker is stuck.
use std::time::{Duration, Instant};

pub(crate) const HELPER_GRACE: Duration = Duration::from_secs(2);
pub(crate) const STREAM_GRACE: Duration = Duration::from_secs(4);

/// Scoped to one capture attempt. Neither an idle desktop nor an outstanding
/// network acknowledgement starts a new deadline.
#[derive(Default)]
pub(crate) struct FirstFrame(Option<Instant>);

impl FirstFrame {
    pub(crate) fn start(now: Instant, grace: Duration) -> Self {
        Self(Some(now + grace))
    }

    pub(crate) fn pending(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn timed_out(&mut self, now: Instant, delivered: bool) -> bool {
        if delivered {
            self.0 = None;
        }
        if self.0.is_some_and(|deadline| now >= deadline) {
            self.0 = None;
            return true;
        }
        false
    }
}

// A still GDI screen yields WouldBlock. Only a sustained sequence of
// hard errors should ask the consumer to recreate the capture session.
#[derive(Default)]
pub(crate) struct GdiFailures {
    first: Option<Instant>,
    count: u32,
}

impl GdiFailures {
    pub(crate) fn failed(&mut self, now: Instant) -> bool {
        let first = self.first.get_or_insert(now);
        self.count = self.count.saturating_add(1);
        self.count >= 3 && now.duration_since(*first) >= HELPER_GRACE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdi_recovery_requires_both_repeated_errors_and_a_grace_period() {
        let t = Instant::now();
        let mut failures = GdiFailures::default();
        for i in 0..100 {
            assert!(!failures.failed(t + Duration::from_millis(i * 20)));
        }
        assert!(failures.failed(t + HELPER_GRACE));
        failures = GdiFailures::default();
        assert!(!failures.failed(t));
        assert!(!failures.failed(t + HELPER_GRACE));
        assert!(failures.failed(t + HELPER_GRACE * 2));
    }

    #[test]
    fn a_live_helper_without_pixels_cannot_keep_the_stream_waiting() {
        let start = Instant::now();
        let mut worker = FirstFrame::start(start, HELPER_GRACE);
        let mut stream = FirstFrame::start(start, STREAM_GRACE);
        for ms in (0..2000).step_by(25) {
            let now = start + Duration::from_millis(ms);
            assert!(!worker.timed_out(now, false));
            assert!(!stream.timed_out(now, false));
        }
        assert!(worker.timed_out(start + HELPER_GRACE, false));
        assert!(!worker.timed_out(start + STREAM_GRACE, false));
        assert!(stream.timed_out(start + STREAM_GRACE, false));
        assert!(!stream.timed_out(start + STREAM_GRACE, false));
    }

    #[test]
    fn a_first_packet_at_the_deadline_disarms_recovery_even_on_a_still_desktop() {
        let start = Instant::now();
        let mut stream = FirstFrame::start(start, STREAM_GRACE);
        let mut stalled = FirstFrame::start(start, STREAM_GRACE);
        assert!(!stream.timed_out(start + STREAM_GRACE, true));
        assert!(!stream.pending());
        let later = start + Duration::from_secs(572);
        assert!(!stream.timed_out(later, false));
        assert!(stalled.timed_out(later, false));
    }

    #[test]
    fn publishing_pixels_does_not_disarm_the_video_packet_deadline() {
        let start = Instant::now();
        let mut worker = FirstFrame::start(start, HELPER_GRACE);
        let mut stream = FirstFrame::start(start, STREAM_GRACE);
        assert!(!worker.timed_out(start, true));
        assert!(!worker.timed_out(start + HELPER_GRACE, false));
        assert!(stream.timed_out(start + STREAM_GRACE, false));
    }
}
