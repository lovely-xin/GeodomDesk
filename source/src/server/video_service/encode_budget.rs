//! Local budget for automatic desktop capture only. Measure conversion and
//! encoding, never the capture driver's wait or the wait for a viewer.
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(1);
const NORMAL: Duration = Duration::from_nanos(16_666_667);
const BASE: Duration = Duration::from_nanos(33_333_333);

#[derive(Default)]
pub(super) struct EncodeBudget {
    floor: Duration,
    window: Option<Instant>,
    samples: u32,
    expensive: u32,
    spare: u32,
    pressure: u8,
    healthy: u8,
}

impl EncodeBudget {
    pub fn period(&mut self, request: Duration, automatic: bool) -> Duration {
        if !automatic {
            *self = Self::default();
            return request;
        }
        request.max(self.floor)
    }

    pub fn observe(&mut self, now: Instant, request: Duration, work: Duration) {
        let start = *self.window.get_or_insert(now);
        let period = request.max(self.floor);
        let faster = if self.floor == BASE {
            NORMAL.max(request)
        } else {
            request
        };
        self.samples += 1;
        self.expensive += u32::from(work > period * 4 / 5);
        self.spare += u32::from(work < faster * 3 / 5);
        if now.duration_since(start) < INTERVAL {
            return;
        }
        // Isolated keyframes, static repairs, and a long pause between samples
        // are not evidence of a sustained encoder bottleneck or spare capacity.
        if self.samples >= 10 && now.duration_since(start) < INTERVAL * 2 {
            if self.expensive * 2 >= self.samples && period < BASE {
                self.healthy = 0;
                self.pressure += 1;
                if self.pressure == 2 {
                    self.floor = if period < NORMAL { NORMAL } else { BASE };
                    self.pressure = 0;
                }
            } else if self.floor > request && self.spare * 10 >= self.samples * 9 {
                self.pressure = 0;
                self.healthy += 1;
                if self.healthy == 3 {
                    self.floor = if self.floor == BASE && request < NORMAL {
                        NORMAL
                    } else {
                        Duration::ZERO
                    };
                    self.healthy = 0;
                }
            } else {
                self.pressure = 0;
                self.healthy = 0;
            }
        } else {
            self.pressure = 0;
            self.healthy = 0;
        }
        self.window = Some(now);
        self.samples = 0;
        self.expensive = 0;
        self.spare = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sustained_overload_costs_a_tier_and_recovery_needs_headroom() {
        let mut budget = EncodeBudget::default();
        let start = Instant::now();
        let mut run = |second: u64, work_ms: u64| {
            for frame in 0..30 {
                let at = start + Duration::from_secs(second) + INTERVAL * frame / 30;
                budget.observe(
                    at,
                    NORMAL,
                    Duration::from_millis(if frame == 0 { 50 } else { work_ms }),
                );
            }
            budget.period(NORMAL, true)
        };
        assert_eq!(run(0, 6), NORMAL);
        assert_eq!(run(1, 16), NORMAL);
        assert_eq!(run(2, 16), NORMAL);
        assert_eq!(run(3, 6), BASE);
        assert_eq!(run(4, 6), BASE);
        assert_eq!(run(5, 6), BASE);
        assert_eq!(run(6, 6), NORMAL);
    }

    #[test]
    fn manual_mode_and_static_pauses_do_not_inherit_stale_samples() {
        let mut budget = EncodeBudget::default();
        let start = Instant::now();
        for i in 0..100 {
            budget.observe(start + INTERVAL * i, NORMAL, INTERVAL);
        }
        assert_eq!(budget.period(NORMAL, true), NORMAL);
        budget.floor = BASE;
        assert_eq!(budget.period(NORMAL / 2, false), NORMAL / 2);
        assert_eq!(budget.period(NORMAL, true), NORMAL);
    }
}
