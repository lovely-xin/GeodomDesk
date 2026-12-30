//! Local, per-session limits for paired desktop clients. No saved preference
//! is changed here. Measurements use the receiver's monotonic clock.
use std::time::{Duration, Instant};

pub(super) const BASE: usize = 30;
pub(crate) const RECEIPT_WINDOW: u32 = 3;

pub(crate) struct VideoMode {
    pub enabled: bool,
    pub high_refresh: bool,
}

pub(crate) fn mode() -> &'static VideoMode {
    static MODE: std::sync::OnceLock<VideoMode> = std::sync::OnceLock::new();
    MODE.get_or_init(|| {
        let value = std::env::var("GEODOMDESK_VIDEO_MODE").unwrap_or_default();
        VideoMode {
            enabled: value != "classic",
            high_refresh: value == "high-refresh",
        }
    })
}

pub(super) struct Observation {
    pub hz: usize,
    pub submitted: i32,
    pub throughput: usize,
    pub peak_wait: Duration,
    pub combined: usize,
}

pub(super) struct AdaptiveVideo {
    delay: Option<(Instant, u32)>,
    got_probe: bool,
    target: usize,
    healthy: u8,
    slow: u8,
    quiet: u8,
    cooldown: u8,
    limit: Option<&'static str>,
}

impl Default for AdaptiveVideo {
    fn default() -> Self {
        Self {
            delay: None,
            got_probe: false,
            target: BASE,
            healthy: 0,
            slow: 0,
            quiet: 0,
            cooldown: 0,
            limit: None,
        }
    }
}

impl AdaptiveVideo {
    pub fn probe(&mut self, ms: u32) {
        // A zero in the first TestDelay is not evidence of a fast path.
        if ms != 0 || self.got_probe {
            self.delay = Some((Instant::now(), ms));
        }
        self.got_probe = true;
    }

    pub fn reset(&mut self) {
        *self = Self {
            delay: self.delay,
            got_probe: self.got_probe,
            ..Self::default()
        };
    }

    pub fn limit_reason(&self, wire_cap: Option<usize>) -> Option<&'static str> {
        if self.limit == Some("Display") && wire_cap.is_some_and(|fps| fps < self.target) {
            None
        } else {
            self.limit
        }
    }

    pub(super) fn on_backlog(&mut self) {
        self.limit = Some("Decode queue");
        self.healthy = 0;
    }

    pub fn target(&mut self, sample: Observation, high_refresh: bool) -> usize {
        let Observation {
            hz,
            submitted,
            throughput,
            peak_wait,
            combined,
        } = sample;
        let ceiling = match hz {
            0 => BASE, // the UI has not attached a display yet
            1..=59 => hz,
            140..=150 if high_refresh => hz / 2,
            _ if high_refresh && hz >= 120 => 120,
            _ => 60,
        };
        let base = BASE.min(ceiling);
        self.target = self.target.clamp(base, ceiling);
        let delay = self
            .delay
            .and_then(|(at, ms)| (at.elapsed() < Duration::from_millis(3500)).then_some(ms));
        let period = Duration::from_secs(1) / self.target as u32;
        let congested = peak_wait >= period * 3 || combined > (self.target / 6).max(2);
        let slow = !delay.is_some_and(|ms| ms <= 80) || throughput < self.target || congested;

        // Throughput is measured in batches of frames and may predate a
        // reading pause. Age the backoff, but don't count a blink as load.
        self.cooldown = self.cooldown.saturating_sub(1);
        if submitted <= 0 || (submitted < 10 && !congested && !delay.is_some_and(|ms| ms > 80)) {
            self.limit = None;
            self.healthy = 0;
            self.slow = 0;
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet >= 3 {
                self.target = base;
            }
            return self.target;
        }
        self.quiet = 0;
        let next = if self.target < 60 {
            ceiling.min(60)
        } else {
            ceiling
        };
        let running = submitted as usize * 5 >= self.target * 4;
        let probe_delay = if next > 60 { 15 } else { 45 };
        // Explain local limits only. A requested ceiling is not a measurement
        // of the source refresh rate, achieved FPS or available bandwidth.
        self.limit = if congested || combined > 1 || peak_wait >= period + period / 2 {
            Some("Decode queue")
        } else if delay.is_some_and(|ms| ms > 80 || (next > self.target && ms > probe_delay)) {
            Some("Delay")
        } else if throughput < self.target || (next > self.target && throughput < next * 5 / 4) {
            Some("Decode / submit")
        } else if self.target == hz {
            Some("Display")
        } else {
            None
        };
        if slow {
            self.healthy = 0;
            self.slow = self.slow.saturating_add(1);
            if self.slow >= 2 && self.target > base {
                self.target = if self.target > 60 { 60 } else { base };
                self.cooldown = 5;
                self.slow = 0;
            }
            return self.target;
        }
        self.slow = 0;
        if self.cooldown == 0
            && next > self.target
            && running
            && throughput >= next * 5 / 4
            && combined <= 1
            && peak_wait < period + period / 2
            && delay.is_some_and(|ms| ms <= probe_delay)
        {
            self.healthy = self.healthy.saturating_add(1);
            if self.healthy >= if next > 60 { 5 } else { 2 } {
                self.target = next;
                self.limit = (next == hz).then_some("Display");
                self.healthy = 0;
            }
        } else {
            self.healthy = 0;
        }
        self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(hz: usize, fps: i32) -> Observation {
        Observation {
            hz,
            submitted: fps,
            throughput: 175,
            peak_wait: Duration::from_millis(1),
            combined: 0,
        }
    }

    #[test]
    fn no_unmeasured_probe_and_static_or_slow_screens_stay_capped() {
        let mut v = AdaptiveVideo::default();
        v.probe(0);
        for _ in 0..10 {
            assert_eq!(v.target(sample(144, 30), true), 30);
        }
        v.probe(5);
        for _ in 0..10 {
            assert_eq!(v.target(sample(60, 1), true), 30);
        }
        assert_eq!(v.target(sample(60, 30), false), 30);
        assert_eq!(v.target(sample(60, 29), false), 60);
        assert_eq!(v.limit_reason(Some(60)), Some("Display"));
        assert_eq!(v.limit_reason(Some(20)), None);
        let mut busy = sample(60, 60);
        busy.peak_wait = Duration::from_millis(55);
        assert_eq!(v.target(busy, false), 60);
        assert_eq!(v.limit_reason(Some(20)), Some("Decode queue"));
        for _ in 0..3 {
            v.target(sample(60, 0), false);
        }
        assert_eq!(v.limit_reason(Some(30)), None);
        assert_eq!(v.limit_reason(Some(27)), None);
        assert_eq!(v.target(sample(60, 1), false), 30);
        assert_eq!(v.target(sample(24, 24), false), 24);
        assert_eq!(v.target(sample(0, 24), false), 30);
    }

    #[test]
    fn reading_pauses_are_not_congestion_or_evidence_of_capacity() {
        let mut v = AdaptiveVideo::default();
        for _ in 0..3 {
            assert_eq!(v.target(sample(60, 30), false), 30);
        }
        v.probe(8);
        assert_eq!(v.target(sample(60, 27), false), 30);
        assert_eq!(v.target(sample(60, 28), false), 60);
        for fps in [0, 5, 40, 8, 1] {
            assert_eq!(v.target(sample(60, fps), false), 60);
        }
        assert_eq!(v.target(sample(60, 0), false), 30);
        assert_eq!(v.target(sample(60, 26), false), 30);
        assert_eq!(v.target(sample(60, 30), false), 60);

        // A real backlog during low activity still triggers the normal brake.
        for cap in [60, 30] {
            let mut blocked = sample(60, 4);
            blocked.peak_wait = Duration::from_millis(110);
            assert_eq!(v.target(blocked, false), cap);
        }
        assert_eq!(v.target(sample(60, 30), false), 30);
        assert_eq!(v.target(sample(60, 30), false), 30);
    }

    #[test]
    fn a_pause_ages_backoff_without_reusing_stale_throughput() {
        let mut v = AdaptiveVideo::default();
        v.probe(5);
        for fps in [30, 30, 60, 60] {
            let mut s = sample(60, fps);
            if fps == 60 {
                s.peak_wait = Duration::from_millis(60);
            }
            v.target(s, false);
        }
        assert_eq!(v.target, 30);
        for _ in 0..6 {
            let mut blink = sample(60, 1);
            blink.throughput = 12;
            assert_eq!(v.target(blink, false), 30);
            assert_eq!(v.limit_reason(Some(10)), None);
        }
        assert_eq!(v.target(sample(60, 30), false), 30);
        assert_eq!(v.target(sample(60, 30), false), 60);
    }

    #[test]
    fn high_refresh_is_optional_and_congestion_needs_confirmation() {
        for (hz, high, cap) in [(120, false, 60), (120, true, 120), (144, true, 72)] {
            let mut v = AdaptiveVideo::default();
            v.probe(7);
            for _ in 0..8 {
                v.target(sample(hz, 60), high);
            }
            assert_eq!(v.target, cap);
            v.probe(100);
            assert_eq!(v.target(sample(hz, 60), high), cap);
            assert_eq!(v.limit_reason(Some(cap)), Some("Delay"));
            assert_eq!(
                v.target(sample(hz, 60), high),
                if cap > 60 { 60 } else { 30 }
            );
            let reduced = v.target;
            v.probe(7);
            for _ in 0..4 {
                assert_eq!(v.target(sample(hz, 60), high), reduced);
            }
            v.reset();
            let mut blocked = sample(hz, 30);
            blocked.peak_wait = Duration::from_millis(150);
            assert_eq!(v.target(blocked, high), 30);
        }
    }
}
