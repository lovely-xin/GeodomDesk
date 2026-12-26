//! Limit new bursts only after measured queueing on a turbo desktop sender.
//! Use the existing KCP tick and contiguous ACK progress, without an extra timer
//! or another packet queue. This never discards an encoded reference.
const TURBO: i32 = 1024;
const FLOOR: i32 = 16;

pub(crate) struct VideoWindow {
    last_ms: u32,
    last_ack: u32,
    best_rtt: u32,
    baseline_ms: u32,
    clean: u8,
}

impl VideoWindow {
    pub(crate) fn new(now: u32, ack: u32, srtt: i32) -> Self {
        Self {
            last_ms: now,
            last_ack: ack,
            best_rtt: if srtt > 0 { srtt as u32 } else { u32::MAX },
            baseline_ms: now,
            clean: 0,
        }
    }

    pub(crate) fn observe(
        &mut self,
        now: u32,
        ack: u32,
        srtt: i32,
        pending: i32,
        current: i32,
    ) -> Option<i32> {
        let elapsed = now.wrapping_sub(self.last_ms);
        if elapsed < 50 {
            return None;
        }
        self.last_ms = now;
        let delivered = ack.wrapping_sub(std::mem::replace(&mut self.last_ack, ack));
        if srtt <= 0 || (pending == 0 && delivered == 0) {
            return None;
        }
        let rtt = srtt as u32;
        if rtt < self.best_rtt || now.wrapping_sub(self.baseline_ms) >= 20_000 {
            self.best_rtt = rtt;
            self.baseline_ms = now;
        }
        let excess = rtt - self.best_rtt;
        let tolerance = (self.best_rtt / 2).max(20);
        let next = if excess > tolerance && pending >= 8 {
            self.clean = 0;
            // A gap in the ACK sequence is not a zero-throughput sample.
            // Keep at least a small flight even after a burst of losses.
            let limit = if delivered == 0 {
                current.min(64)
            } else {
                let horizon = self.best_rtt.saturating_add(tolerance);
                (delivered.saturating_mul(horizon) / elapsed).clamp(FLOOR as u32, TURBO as u32)
                    as i32
            };
            current.min(limit)
        } else if current < TURBO && delivered != 0 && excess < tolerance / 2 {
            self.clean += 1;
            if self.clean < 3 {
                return None;
            }
            self.clean = 0;
            (current * 2).min(TURBO)
        } else {
            self.clean = 0;
            current
        };
        (next != current).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_growth_bounds_only_future_bursts_and_recovers_on_progress() {
        let mut window = VideoWindow::new(0, 0, 20);
        assert_eq!(window.observe(50, 50, 24, 80, TURBO), None);
        assert_eq!(window.observe(100, 70, 95, 200, TURBO), Some(16));
        assert_eq!(window.observe(150, 70, 95, 200, 16), None);
        assert_eq!(window.observe(200, 70, 20, 0, 16), None);
        assert_eq!(window.observe(250, 85, 22, 0, 16), None);
        assert_eq!(window.observe(300, 100, 21, 0, 16), None);
        assert_eq!(window.observe(350, 115, 20, 0, 16), Some(32));
    }

    #[test]
    fn handles_clock_and_sequence_wrap_and_path_change() {
        let mut window = VideoWindow::new(u32::MAX - 24, u32::MAX - 10, 20);
        assert_eq!(window.observe(24, 19, 90, 240, TURBO), None);
        assert_eq!(window.observe(25, 19, 90, 240, TURBO), Some(24));
        assert_eq!(window.observe(20_025, 69, 180, 50, 24), None);
        assert_eq!(window.best_rtt, 180);
    }

    #[test]
    fn no_penalty_for_a_steady_high_rtt_or_silence() {
        let mut window = VideoWindow::new(0, 0, 0);
        for i in 1..=100 {
            assert_eq!(window.observe(i * 50, i * 35, 120, 150, TURBO), None);
        }
        assert_eq!(window.observe(6000, 3500, 320, 0, TURBO), None);
    }
}
