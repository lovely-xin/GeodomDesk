//! One optional Linux wake-up between regular polling deadlines.
//! The ordinary capture path always compares the complete frame. Damage is
//! only a hint, never evidence for what pixels have changed.
use hbb_common::libc;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::{
    damage::{ConnectionExt as _, ReportLevel},
    Event,
};
use x11rb::rust_connection::RustConnection;

#[derive(Default)]
pub(super) struct Watch {
    opened: bool,
    source: Option<DamageHint>,
    until: Option<Instant>,
}

impl Watch {
    // Run only on a coalesced, authorized input wake. Lazy opening keeps
    // this connection off the startup, relay and recording paths.
    pub(super) fn arm(&mut self, now: Instant) {
        if !self.opened {
            self.opened = true;
            if super::is_x11() {
                self.source = DamageHint::open();
            }
        }
        if let Some(source) = &self.source {
            // Clear prior activity *before* we capture. An update arriving
            // during the capture either appears in it or wakes the retry.
            if source.arm().is_some() {
                self.until = Some(now + Duration::from_millis(36));
            } else {
                *self = Self::disabled();
            }
        }
    }

    fn disabled() -> Self {
        Self {
            opened: true,
            ..Self::default()
        }
    }

    pub(super) fn remaining(&mut self, empty: bool, end: Instant, wait: Duration) -> Duration {
        let Some(limit) = self.until else { return wait };
        if !empty || end >= limit {
            self.until = None;
            return wait;
        }
        if wait.is_zero() {
            return wait;
        }
        let due = end + wait;
        match self.source.as_ref().and_then(|s| s.changed(due.min(limit))) {
            Some(true) => {
                self.until = None;
                return Duration::ZERO;
            }
            Some(false) if due >= limit => self.until = None,
            Some(false) => (),
            None => *self = Self::disabled(),
        }
        due.saturating_duration_since(Instant::now())
    }
}

struct DamageHint {
    x: RustConnection,
    id: u32,
}

impl DamageHint {
    fn open() -> Option<Self> {
        // Only observe a local X server. Use a separate event queue.
        let display = std::env::var("DISPLAY").ok()?;
        if !display.starts_with(':') {
            return None;
        }
        let (x, index) = x11rb::connect(Some(&display)).ok()?;
        let root = x.setup().roots.get(index)?.root;
        x.damage_query_version(1, 1).ok()?.reply().ok()?;
        let id = x.generate_id().ok()?;
        x.damage_create(id, root, ReportLevel::NON_EMPTY)
            .ok()?
            .check()
            .ok()?;
        Some(Self { x, id })
    }

    // NonEmpty coalesces draws until the next subtract. Only drain a bounded
    // backlog on this dedicated connection, never the application event queue.
    fn arm(&self) -> Option<()> {
        for _ in 0..8 {
            if self.x.poll_for_event().ok()?.is_none() {
                self.x
                    .damage_subtract(self.id, 0_u32, 0_u32)
                    .ok()?
                    .check()
                    .ok()?;
                return Some(());
            }
        }
        None
    }

    fn changed(&self, deadline: Instant) -> Option<bool> {
        let mut fd = libc::pollfd {
            fd: self.x.stream().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Some(false);
            }
            if let Some(event) = self.x.poll_for_event().ok()? {
                if matches!(event, Event::DamageNotify(ref d) if d.damage == self.id) {
                    return Some(true);
                }
                continue;
            }
            let ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: left.min(Duration::from_millis(40)).as_nanos() as _,
            };
            // The connection owns the descriptor throughout this wait.
            let n = unsafe { libc::ppoll(&mut fd, 1, &ts, std::ptr::null()) };
            if n < 0 || (fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                return None;
            }
            if n == 0 {
                return Some(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_deadlines_survive_an_absent_or_expired_source() {
        let mut watch = Watch::disabled();
        let now = Instant::now();
        let interval = Duration::from_millis(16);
        watch.arm(now);
        assert_eq!(watch.remaining(true, now, interval), interval);
        watch.until = Some(now);
        assert_eq!(watch.remaining(true, now, interval), interval);
        assert!(watch.until.is_none());
        watch.until = Some(now + interval);
        assert_eq!(watch.remaining(false, now, interval), interval);
        assert!(watch.until.is_none());
    }

    #[test]
    #[ignore = "only on a private Xvfb display"]
    fn isolated_x11_hint() {
        use x11rb::protocol::xproto::{ConnectionExt as _, CreateGCAux, Rectangle};
        assert_eq!(std::env::var("DESK_ISOLATED_DISPLAY").as_deref(), Ok("1"));
        let source = DamageHint::open();
        if std::env::var("DESK_EXPECT_NO_DAMAGE").as_deref() == Ok("1") {
            assert!(source.is_none());
            return;
        }
        let mut watch = Watch {
            opened: true,
            source,
            until: None,
        };
        let draw = |w: &Watch| {
            let x = &w.source.as_ref().unwrap().x;
            let root = x.setup().roots[0].root;
            let gc = x.generate_id().unwrap();
            x.create_gc(gc, root, &CreateGCAux::new().foreground(0x44ff77u32))
                .unwrap()
                .check()
                .unwrap();
            x.poly_fill_rectangle(
                root,
                gc,
                &[Rectangle {
                    x: 3,
                    y: 5,
                    width: 9,
                    height: 7,
                }],
            )
            .unwrap()
            .check()
            .unwrap();
            x.free_gc(gc).unwrap().check().unwrap();
        };
        let interval = Duration::from_millis(2);
        for _ in 0..4 {
            // Old activity may not be re-used after a new arm.
            draw(&watch);
            watch.arm(Instant::now());
            let source = watch.source.as_ref().unwrap();
            assert_eq!(source.changed(Instant::now() + interval), Some(false));
            draw(&watch);
            assert_eq!(
                source.changed(Instant::now() + Duration::from_secs(1)),
                Some(true)
            );
            // No second event until another arm.
            draw(&watch);
            assert_eq!(source.changed(Instant::now() + interval), Some(false));
        }
        watch.arm(Instant::now());
        draw(&watch);
        // Test ownership of the one-shot without depending on runner scheduling.
        let now = Instant::now();
        watch.until = Some(now + Duration::from_secs(1));
        assert_eq!(
            watch.remaining(true, now, Duration::from_secs(1)),
            Duration::ZERO
        );
        assert!(watch.until.is_none());
        assert_eq!(watch.remaining(true, now, interval), interval);
    }
}
