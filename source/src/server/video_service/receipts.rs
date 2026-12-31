//! Per-connection flow control. Processing an encoded packet is distinct from
//! submitting a decoded picture to a renderer. Old clients have only a boolean.
use super::FrameReceipt;
use crate::client::adaptive_video::RECEIPT_WINDOW as MAX_WINDOW;
use base::message_proto::{message, Message, VideoReceipt};
use hbb_common::protobuf::Message as _;
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

// One indivisible packet may cross this watermark. Never split a reference frame.
const BYTE_WATERMARK: u64 = 4 * 1024 * 1024;
pub(super) const ACK_TIMEOUT: Duration = Duration::from_millis(1400);

#[derive(Default)]
pub(in crate::server) struct VideoReceipts {
    legacy_ack_required: bool,
    capacity: u32,
    next_epoch: u32,
    legacy: HashMap<i32, FrameReceipt>,
    windows: HashMap<i32, Window>,
}

struct Packet {
    sequence: u32,
    bytes: u64,
    sent: Instant,
    acked: bool,
    tail_eligible: bool,
}

struct Window {
    stream: u32,
    epoch: u32,
    sequence: u32,
    packets: VecDeque<Packet>,
    bytes: u64,
    limit: u32,
    clean: u8,
    period: Duration,
    delay_budget: Duration,
    byte_budget: u64,
    // Only the newest AV1 frame can authorize additional quiet-time refinements.
    latest: Option<(std::sync::Weak<super::VideoFrameController>, u64)>,
    held: Option<FrameReceipt>,
}

impl Window {
    fn new(stream: u32, epoch: u32) -> Self {
        Self {
            stream,
            epoch,
            sequence: 0,
            packets: VecDeque::with_capacity(MAX_WINDOW as usize),
            bytes: 0,
            limit: 1,
            clean: 0,
            period: Duration::ZERO,
            delay_budget: ACK_TIMEOUT / 2,
            byte_budget: BYTE_WATERMARK,
            latest: None,
            held: None,
        }
    }

    fn full(&self) -> bool {
        self.packets.len() >= self.limit as usize || self.bytes >= self.byte_budget
    }

    // Track a large write even with older packets in flight. Only the sole
    // outstanding packet can permit sampling another change.
    fn update_tail_window(&self, now: Instant) {
        let Some(receipt) = &self.held else {
            return;
        };
        let Some(packet) = self.packets.back().filter(|p| p.tail_eligible) else {
            return;
        };
        let mut pending = receipt.owner.pending.lock().unwrap();
        if pending.isolate_slow && pending.generation == receipt.batch.generation {
            let deadline = packet.sent + ACK_TIMEOUT;
            // A late ACK must not replace or extend the wait set at flush.
            if now >= deadline && pending.last_write.is_some() {
                return;
            }
            pending.tail_window = Some(if self.packets.len() == 1 {
                super::TailWindow::SampleUntil(deadline)
            } else {
                super::TailWindow::AwaitEarlier(deadline)
            });
            // A previous packet can drain after this one has already been written.
            if pending.last_write.is_some() {
                receipt.owner.ready.notify_one();
            }
        }
    }

    fn ack(&mut self, ack: VideoReceipt, now: Instant, capacity: u32, native: bool) {
        if ack.epoch != self.epoch {
            return;
        }
        let Some(packet) = self.packets.iter_mut().find(|p| p.sequence == ack.sequence) else {
            return;
        };
        if packet.acked {
            return;
        }
        packet.acked = true;
        let elapsed = now.saturating_duration_since(packet.sent);
        // A long propagation time can justify more packets in flight.
        // Serialization or decoder backlog should shrink the window instead.
        let congested = ack.slow || elapsed >= self.delay_budget;
        if ack.slow {
            // A decoder backlog applies to the entire pending batch even
            // if an older receipt arrives later.
            if let Some(last) = self.packets.back_mut() {
                last.tail_eligible = false;
            }
        }
        if congested {
            self.limit = 1;
            self.clean = 0;
        } else if self.packets.front().is_some_and(|p| p.acked) {
            // Native receipts include scheduler jitter on both machines. Keep
            // half a capture period in reserve across frame boundaries.
            let horizon = if native {
                elapsed + self.period / 2
            } else {
                elapsed
            };
            let needed = horizon
                .as_micros()
                .div_ceil(self.period.as_micros().max(1))
                .clamp(1, capacity as u128) as u32;
            if needed > self.limit {
                self.clean += 1;
                if self.clean == 2 {
                    self.limit += 1;
                    self.clean = 0;
                }
            } else {
                self.clean = 0;
                self.limit = needed;
            }
        }
        while self.packets.front().is_some_and(|p| p.acked) {
            if let Some(p) = self.packets.pop_front() {
                self.bytes -= p.bytes;
            }
        }
        if self.packets.is_empty() && ack.sequence == self.sequence && !congested {
            if let Some((owner, generation)) = self.latest.take() {
                if let Some(owner) = owner.upgrade() {
                    let mut pending = owner.pending.lock().unwrap();
                    if pending.generation == generation {
                        pending.delivery = Some(elapsed);
                    }
                }
            }
        }
        if self.full() {
            self.update_tail_window(now);
        } else {
            self.held = None;
        }
    }
}

impl VideoReceipts {
    pub(in crate::server) fn negotiate(legacy_ack_required: bool, requested: u32) -> Self {
        Self {
            legacy_ack_required,
            capacity: if requested <= MAX_WINDOW {
                requested
            } else {
                0
            },
            ..Self::default()
        }
    }

    pub(in crate::server) fn capacity(&self) -> u32 {
        self.capacity
    }

    pub(in crate::server) fn prepare(
        &mut self,
        mut msg: Arc<Message>,
        receipt: &mut Option<FrameReceipt>,
        now: Instant,
    ) -> Arc<Message> {
        if !self.legacy_ack_required && self.capacity == 0 {
            return msg;
        }
        let Some(message::Union::VideoFrame(frame)) = &msg.union else {
            return msg;
        };
        let display = frame.display;
        // A shared encoder cannot pace all viewers by one decoder's receipt.
        // Keep the local ticket through the write, as for pre-window peers.
        // A new single-viewer window starts in a fresh epoch.
        if !self.legacy_ack_required && receipt.as_ref().is_some_and(|r| r.batch.shared) {
            self.windows.remove(&display);
            return msg;
        }
        let Some(receipt) = receipt.take() else {
            return msg;
        };
        if self.capacity == 0 {
            self.legacy.insert(display, receipt);
            return msg;
        }

        // A slow acknowledgement may shrink the window after the next frame
        // was admitted. A held ticket normally signals a capture timeout.
        // One trailing change can still share the live window and its deadline.
        let slot = self.windows.entry(display);
        let window = match slot {
            std::collections::hash_map::Entry::Occupied(e)
                if e.get().stream == receipt.stream
                    && (e.get().held.is_none()
                        || (receipt.batch.tail
                            && e.get().packets.front().is_some_and(|p| {
                                now.saturating_duration_since(p.sent) < ACK_TIMEOUT
                            })))
                    && e.get().sequence < u32::MAX =>
            {
                e.into_mut()
            }
            entry => {
                self.next_epoch = self.next_epoch.wrapping_add(1).max(1);
                let new = Window::new(receipt.stream, self.next_epoch);
                entry.insert_entry(new).into_mut()
            }
        };
        let (period, budget, kbps) = receipt
            .owner
            .qos
            .lock()
            .unwrap()
            .receipt_timing(receipt.conn_id);
        window.period = period;
        window.delay_budget = budget.min(ACK_TIMEOUT / 2);
        if !self.legacy_ack_required {
            // Allow a full desktop update, but wait for it to drain before
            // capturing more deltas. kbps * milliseconds gives bits.
            window.byte_budget = if kbps == 0 {
                BYTE_WATERMARK
            } else {
                (kbps as u64 * window.delay_budget.as_millis() as u64 / 8)
                    .clamp(64 * 1024, BYTE_WATERMARK)
            };
            window.latest = frame
                .has_av1s()
                .then(|| (Arc::downgrade(&receipt.owner), receipt.batch.generation));
        }
        if receipt.batch.tail {
            // Keep both packets ordered, even if the last ACK arrives first.
            // Do not admit another capture until both have drained.
            window.limit = 1;
            window.clean = 0;
        }
        window.sequence += 1;
        if let Some(message::Union::VideoFrame(frame)) = &mut Arc::make_mut(&mut msg).union {
            frame.receipt = Some(VideoReceipt {
                display,
                epoch: window.epoch,
                sequence: window.sequence,
                ..Default::default()
            })
            .into();
            let bytes = frame.compute_size();
            window.packets.push_back(Packet {
                sequence: window.sequence,
                sent: now,
                bytes,
                acked: false,
                tail_eligible: !self.legacy_ack_required
                    && self.capacity >= 2
                    && kbps > 0
                    && window.sequence > 1
                    && !receipt.batch.tail
                    && (window.byte_budget..BYTE_WATERMARK).contains(&bytes)
                    && frame.has_av1s()
                    && frame.av1s().frames.first().is_some_and(|f| !f.key),
            });
            window.bytes += bytes;
            if window.full() {
                window.held = Some(receipt);
                window.update_tail_window(now);
            }
        }
        msg
    }

    pub(in crate::server) fn legacy_ack(&mut self) {
        self.legacy.clear();
    }

    pub(in crate::server) fn ack(&mut self, ack: VideoReceipt, now: Instant) {
        if let Some(window) = self.windows.get_mut(&ack.display) {
            window.ack(ack, now, self.capacity, !self.legacy_ack_required);
        }
    }

    pub(in crate::server) fn expire(&mut self, now: Instant) -> Vec<usize> {
        let mut overdue = Vec::new();
        let legacy_ack_required = self.legacy_ack_required;
        self.windows.retain(|display, window| {
            if window
                .packets
                .front()
                .is_some_and(|p| now.saturating_duration_since(p.sent) >= ACK_TIMEOUT)
            {
                // Native receipts gate capture on a reliable stream. A delayed
                // packet does not break the reference chain. Forcing a keyframe
                // here can keep a narrow link permanently behind.
                if window.held.as_ref().is_some_and(|receipt| {
                    let pending = receipt.owner.pending.lock().unwrap();
                    pending.generation == receipt.batch.generation
                        && pending.drain_deadline().is_some_and(|until| now < until)
                }) {
                    return true;
                }
                let paused = window
                    .held
                    .as_ref()
                    .is_some_and(|receipt| receipt.retry_paused(now));
                if legacy_ack_required && !paused {
                    overdue.push(*display as usize);
                }
                return false;
            }
            true
        });
        overdue
    }

    pub(in crate::server) fn retain_displays(&mut self, keep: impl Fn(usize) -> bool) {
        self.windows.retain(|&display, _| keep(display as usize));
        self.legacy.retain(|&display, _| keep(display as usize));
    }

    pub(in crate::server) fn clear(&mut self) {
        self.legacy.clear();
        self.windows.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CaptureWait, VideoFrameController};
    use super::*;
    use base::message_proto::VideoFrame;

    fn send(
        v: &mut VideoReceipts,
        c: &Arc<VideoFrameController>,
        display: i32,
        now: Instant,
    ) -> Option<VideoReceipt> {
        let mut msg = Message::new();
        msg.set_video_frame(VideoFrame {
            display,
            ..Default::default()
        });
        let receipt = c.receipt(c.begin([5].into_iter()), 5);
        let result = v.prepare(Arc::new(msg), &mut Some(receipt), now);
        let packet = result.write_to_bytes().unwrap();
        let saved = Message::parse_from_bytes(&packet).unwrap();
        saved.video_frame().receipt.as_ref().cloned()
    }

    #[test]
    fn negotiated_receipts_are_isolated_by_screen_stream_and_sequence() {
        let mut v = VideoReceipts::negotiate(true, 2);
        let (a, b) = (
            Arc::new(VideoFrameController::default()),
            Arc::new(VideoFrameController::default()),
        );
        let now = Instant::now();
        let first = send(&mut v, &a, 0, now).unwrap();
        let second = send(&mut v, &b, 1, now).unwrap();
        v.legacy_ack();
        v.ack(
            VideoReceipt {
                display: 1,
                ..first.clone()
            },
            now,
        );
        v.ack(
            VideoReceipt {
                sequence: 100,
                ..second.clone()
            },
            now,
        );
        assert!(!a.wait(Duration::ZERO) && !b.wait(Duration::ZERO));
        v.ack(first.clone(), now);
        assert!(a.wait(Duration::ZERO) && !b.wait(Duration::ZERO));
        a.stream.store(8, std::sync::atomic::Ordering::Relaxed);
        let current = send(&mut v, &a, 0, now).unwrap();
        assert_ne!(current.epoch, first.epoch);
        v.ack(first, now);
        assert!(!a.wait(Duration::ZERO));
        v.ack(second, now);
        assert!(b.wait(Duration::ZERO));
        assert_eq!(v.expire(now + ACK_TIMEOUT), vec![0]);
        assert!(v.expire(now + ACK_TIMEOUT * 2).is_empty());
        assert!(a.wait(Duration::ZERO));
        let next = send(&mut v, &a, 0, now).unwrap();
        assert_ne!(next.epoch, current.epoch);
        v.ack(current, now);
        assert!(!a.wait(Duration::ZERO));
        v.retain_displays(|index| index == 1);
        assert!(a.wait(Duration::ZERO));
        assert!(v.expire(now + ACK_TIMEOUT).is_empty());
        v.clear();
    }

    #[test]
    fn expired_numbered_reply_rejoins_on_the_next_repair_without_stalling_other_viewers() {
        use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};
        let controller = Arc::new(VideoFrameController::default());
        let mut slow = VideoReceipts::negotiate(true, 1);
        let expired = Instant::now();
        let start = expired - ACK_TIMEOUT;
        let mut delta = Message::new();
        delta.set_video_frame(VideoFrame::new());
        let (generation, _) = controller.begin_frame([1, 2].into_iter(), &delta);
        let sent = slow.prepare(
            Arc::new(delta.clone()),
            &mut Some(controller.receipt(generation, 2)),
            start,
        );
        let stale = sent.video_frame().receipt.as_ref().unwrap().clone();
        drop(controller.receipt(generation, 1));
        assert!(controller.pause_late(start, expired));
        assert!(!controller.reserve_repair(expired));
        let (generation, skipped) = controller.begin_frame([1, 2].into_iter(), &delta);
        assert_eq!(skipped, [2]);
        drop(controller.receipt(generation, 1));
        assert!(controller.wait(Duration::ZERO));

        // The socket has drained. There is no matching window for a later ACK.
        assert!(slow.expire(expired).is_empty());
        assert!(controller.reserve_repair(expired));
        assert!(!controller.reserve_repair(expired + Duration::from_millis(50)));
        let mut key = Message::new();
        key.mut_video_frame().set_vp9s(EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                key: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        let (generation, skipped) = controller.begin_frame([1, 2].into_iter(), &key);
        assert!(skipped.is_empty());
        let repair = slow.prepare(
            Arc::new(key),
            &mut Some(controller.receipt(generation, 2)),
            expired,
        );
        drop(controller.receipt(generation, 1));
        assert!(controller.wait(Duration::ZERO));
        slow.ack(stale, expired);
        assert!(controller.pending.lock().unwrap().paused.contains_key(&2));
        slow.ack(
            repair.video_frame().receipt.as_ref().unwrap().clone(),
            expired,
        );
        assert!(controller.pending.lock().unwrap().paused.is_empty());
    }

    #[test]
    fn a_zero_or_unknown_window_preserves_the_legacy_flag() {
        for (required, requested) in [(false, 0), (false, 4), (true, 0), (true, 4)] {
            let mut v = VideoReceipts::negotiate(required, requested);
            assert_eq!(v.capacity(), 0);
            let c = Arc::new(VideoFrameController::default());
            assert!(send(&mut v, &c, 0, Instant::now()).is_none());
            assert_eq!(c.wait(Duration::ZERO), !required);
            v.legacy_ack();
            assert!(c.wait(Duration::ZERO));
        }
    }

    #[test]
    fn native_window_limits_a_burst_and_late_packets_do_not_force_keyframes() {
        let mut v = VideoReceipts::negotiate(false, MAX_WINDOW);
        let c = Arc::new(VideoFrameController::default());
        let now = Instant::now();
        for _ in 0..4 {
            let r = send(&mut v, &c, 0, now).unwrap();
            v.windows.get_mut(&0).unwrap().period = Duration::from_millis(30);
            v.ack(r, now + Duration::from_millis(65));
        }
        assert_eq!(v.windows[&0].limit, MAX_WINDOW);
        let r = send(&mut v, &c, 0, now).unwrap();
        v.ack(r, now + Duration::from_millis(450));
        assert_eq!(v.windows[&0].limit, 1);
        let stale = send(&mut v, &c, 0, now).unwrap();
        assert!(!c.wait(Duration::ZERO));
        let end = now + ACK_TIMEOUT;
        assert!(v.expire(end).is_empty());
        assert!(c.wait(Duration::ZERO));
        let next = send(&mut v, &c, 0, end).unwrap();
        v.ack(stale, end);
        assert!(!c.wait(Duration::ZERO));
        v.ack(next, end);
        assert!(c.wait(Duration::ZERO));
    }

    #[test]
    fn jitter_near_two_periods_keeps_a_native_slot_without_expanding_the_web_window() {
        for legacy in [true, false] {
            let mut v = VideoReceipts::negotiate(legacy, MAX_WINDOW);
            let c = Arc::new(VideoFrameController::default());
            let now = Instant::now();
            for ms in [63, 65, 68, 64, 67, 62] {
                let r = send(&mut v, &c, 0, now).unwrap();
                v.windows.get_mut(&0).unwrap().period = Duration::from_millis(33);
                v.ack(r, now + Duration::from_millis(ms));
            }
            assert_eq!(v.windows[&0].limit, if legacy { 2 } else { 3 });
        }
    }

    #[test]
    fn a_large_native_frame_waits_for_delivery_and_only_the_latest_can_refine() {
        use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};

        let (mut v, c, now) = open_three_packet_window();
        v.legacy_ack_required = false;
        c.set_isolation(true);
        {
            let mut qos = c.qos.lock().unwrap();
            qos.new_display("monitor0".into());
            qos.on_connection_open(5);
            qos.store_bitrate("monitor0", 1200);
        }
        let enqueue = |v: &mut VideoReceipts, size| {
            let mut msg = Message::new();
            msg.mut_video_frame().set_av1s(EncodedVideoFrames {
                frames: vec![EncodedVideoFrame {
                    data: vec![42; size].into(),
                    ..Default::default()
                }],
                ..Default::default()
            });
            let r = c.receipt(c.begin([5].into_iter()), 5);
            let write = r.track_write(size);
            let msg = v.prepare(Arc::new(msg), &mut Some(r), now);
            write.complete();
            msg.video_frame().receipt.as_ref().unwrap().clone()
        };
        let first = enqueue(&mut v, 900);
        assert!(c.wait(Duration::ZERO));
        let large = enqueue(&mut v, 256 * 1024);
        let rtt = Duration::from_millis(65);
        assert!(!c.can_sample_tail());
        v.ack(first, now + rtt);
        assert!(c.can_sample_tail());
        assert!(!c.wait(Duration::ZERO));
        assert!(c.pending.lock().unwrap().delivery.is_none());
        v.ack(large, now + rtt);
        assert!(!c.can_sample_tail());
        assert!(c.wait(Duration::ZERO));
        assert_eq!(c.pending.lock().unwrap().delivery, Some(rtt));
        // A slow decoder must drain the entire window, even when its
        // congestion report arrives ahead of the oldest receipt.
        for reversed in [false, true] {
            v.windows.get_mut(&0).unwrap().limit = 3;
            let first = enqueue(&mut v, 512);
            let busy = enqueue(&mut v, 512);
            let large = enqueue(&mut v, 256 * 1024);
            let busy = VideoReceipt { slow: true, ..busy };
            let pair = if reversed {
                [busy, first]
            } else {
                [first, busy]
            };
            for ack in pair {
                v.ack(ack, now + rtt);
                assert!(!c.can_sample_tail());
            }
            assert!(!c.wait(Duration::ZERO));
            v.ack(large, now + rtt);
            assert!(c.wait(Duration::ZERO));
        }
        let slow = enqueue(&mut v, 512);
        v.ack(VideoReceipt { slow: true, ..slow }, now + rtt);
        assert!(c.pending.lock().unwrap().delivery.is_none());

        // A shared source still uses the original byte limit so that a single
        // slow viewer does not impose its drain time on the other viewer.
        c.qos.lock().unwrap().on_connection_open(6);
        let _ = enqueue(&mut v, 256 * 1024);
        assert_eq!(v.windows[&0].byte_budget, BYTE_WATERMARK);
    }

    #[test]
    fn one_written_delta_can_be_followed_by_one_change_before_its_ack() {
        use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames};
        for reversed in [false, true] {
            let c = Arc::new(VideoFrameController::default());
            c.set_isolation(true);
            {
                let mut qos = c.qos.lock().unwrap();
                qos.new_display("monitor0".into());
                qos.on_connection_open(5);
                qos.store_bitrate("monitor0", 1200);
            }
            let mut v = VideoReceipts::negotiate(false, 2);
            let now = Instant::now();
            let start_write = |v: &mut VideoReceipts, at: Instant, key: bool| {
                let mut msg = Message::new();
                msg.mut_video_frame().set_av1s(EncodedVideoFrames {
                    frames: vec![EncodedVideoFrame {
                        data: vec![42; 128 * 1024].into(),
                        key,
                        ..Default::default()
                    }],
                    ..Default::default()
                });
                let r = c.receipt(c.begin([5].into_iter()), 5);
                let mut write = r.track_write(128 * 1024);
                let msg = v.prepare(Arc::new(msg), &mut Some(r), at);
                write.blocked(None);
                assert!(!c.can_sample_tail());
                (write, msg.video_frame().receipt.as_ref().unwrap().clone())
            };
            let enqueue = |v: &mut VideoReceipts, at, key| {
                let (write, receipt) = start_write(v, at, key);
                write.complete();
                receipt
            };
            for (legacy, capacity, key) in [(true, 2, false), (false, 1, false), (false, 2, true)] {
                let mut other = VideoReceipts::negotiate(legacy, capacity);
                let start = send(&mut other, &c, 0, now).unwrap();
                other.ack(start, now);
                let receipt = enqueue(&mut other, now, key);
                assert!(!c.can_sample_tail());
                other.ack(receipt, now);
            }
            let start = enqueue(&mut v, now, false);
            assert!(!c.can_sample_tail());
            v.ack(start, now);
            // A full one-packet window isn't necessarily over the byte budget.
            c.qos.lock().unwrap().store_bitrate("monitor0", 16000);
            let ordinary = enqueue(&mut v, now, false);
            assert!(v.windows[&0].bytes < v.windows[&0].byte_budget);
            assert!(!c.can_sample_tail());
            v.ack(ordinary, now);
            c.qos.lock().unwrap().store_bitrate("monitor0", 1200);
            c.set_isolation(false);
            let recorded = enqueue(&mut v, now, false);
            assert!(!c.can_sample_tail());
            v.ack(recorded, now);
            c.set_isolation(true);
            // An overdue write has just flushed. A maintenance tick must not
            // release it before the viewer can return the actual receipt.
            let started = now - ACK_TIMEOUT;
            let late = if reversed {
                v.windows.get_mut(&0).unwrap().limit = 2;
                let small = send(&mut v, &c, 0, started).unwrap();
                let (write, large) = start_write(&mut v, started, false);
                v.ack(small, now);
                write.complete();
                large
            } else {
                enqueue(&mut v, started, false)
            };
            assert!(v.expire(now).is_empty());
            assert!(c.wait_remaining(ACK_TIMEOUT) <= ACK_TIMEOUT);
            assert_eq!(
                c.wait_for_delivery(Duration::ZERO, true),
                CaptureWait::Pending
            );
            assert!(!c.wait_remaining(Duration::from_secs(4)).is_zero());
            v.ack(late, now);
            assert!(c.wait(Duration::ZERO));

            // A preceding receipt and the expiry tick may both race the flush.
            v.windows.get_mut(&0).unwrap().limit = 2;
            let small = send(&mut v, &c, 0, started).unwrap();
            let (write, large) = start_write(&mut v, started, false);
            write.complete();
            if reversed {
                v.ack(small.clone(), now);
            }
            assert!(v.expire(now).is_empty());
            assert!(!c.wait(Duration::ZERO));
            assert!(!c.can_sample_tail());
            v.ack(small, now);
            assert!(!c.wait_remaining(Duration::from_secs(4)).is_zero());
            v.ack(large, now);
            assert!(c.wait(Duration::ZERO));

            let lost = enqueue(&mut v, now - ACK_TIMEOUT, false);
            let deadline = c.pending.lock().unwrap().drain_deadline().unwrap();
            assert!(v.expire(deadline).is_empty());
            assert!(c.wait(Duration::ZERO));
            let restart = enqueue(&mut v, now, false);
            assert_ne!(restart.epoch, lost.epoch);
            assert!(!c.can_sample_tail());
            v.ack(lost, now);
            assert!(!c.wait(Duration::ZERO));
            v.ack(restart, now);
            assert!(c.wait(Duration::ZERO));

            let scroll = enqueue(&mut v, now, false);
            assert!(c.can_sample_tail());
            assert!(!c.wait(Duration::ZERO));
            let tail = enqueue(&mut v, now + Duration::from_millis(300), false);
            assert!(!c.can_sample_tail());
            assert_eq!(tail.epoch, scroll.epoch);
            assert_eq!(tail.sequence, scroll.sequence + 1);
            assert_eq!(v.windows[&0].packets.len(), 2);
            let (first, last) = if reversed {
                (tail, scroll)
            } else {
                (scroll, tail)
            };
            v.ack(first, now + Duration::from_millis(400));
            assert!(!c.wait(Duration::ZERO));
            v.ack(last, now + Duration::from_millis(420));
            assert!(c.wait(Duration::ZERO));

            let next = enqueue(&mut v, now, false);
            assert!(c.can_sample_tail());
            let _ = enqueue(&mut v, now + Duration::from_millis(300), false);
            assert!(v.expire(now + ACK_TIMEOUT).is_empty());
            assert!(c.wait(Duration::ZERO));
            let fresh = enqueue(&mut v, now + ACK_TIMEOUT, true);
            assert_ne!(fresh.epoch, next.epoch);
            v.ack(next, now + ACK_TIMEOUT);
            assert!(!c.wait(Duration::ZERO));
        }
    }

    fn open_three_packet_window() -> (VideoReceipts, Arc<VideoFrameController>, Instant) {
        let mut v = VideoReceipts::negotiate(true, 3);
        let c = Arc::new(VideoFrameController::default());
        let now = Instant::now();
        let later = now + Duration::from_millis(70);
        for _ in 0..4 {
            let r = send(&mut v, &c, 0, now).unwrap();
            v.windows.get_mut(&0).unwrap().period = Duration::from_millis(20);
            v.ack(r, later);
        }
        assert_eq!(v.windows[&0].limit, 3);
        (v, c, later)
    }

    #[test]
    fn a_slow_reply_does_not_reset_an_already_admitted_frame() {
        for reordered in [false, true] {
            let (mut v, c, now) = open_three_packet_window();
            let a = send(&mut v, &c, 0, now).unwrap();
            let b = send(&mut v, &c, 0, now).unwrap();
            assert!(c.wait(Duration::ZERO));
            let (slow, other) = if reordered { (b, a) } else { (a, b) };
            v.ack(VideoReceipt { slow: true, ..slow }, now);
            assert_eq!(v.windows[&0].limit, 1);

            let next = send(&mut v, &c, 0, now).unwrap();
            assert_eq!(next.epoch, other.epoch);
            assert_eq!(v.windows[&0].packets.len(), if reordered { 3 } else { 2 });
            v.ack(other, now);
            assert!(!c.wait(Duration::ZERO));
            v.ack(next, now);
            assert!(c.wait(Duration::ZERO));
        }
    }

    #[test]
    fn window_bounds_bytes_handles_reordering_and_backs_off_on_slow_processing() {
        let (mut v, c, now) = open_three_packet_window();
        let later = now + Duration::from_millis(70);
        let a = send(&mut v, &c, 0, now).unwrap();
        let b = send(&mut v, &c, 0, now).unwrap();
        assert!(c.wait(Duration::ZERO));
        let d = send(&mut v, &c, 0, now).unwrap();
        assert!(!c.wait(Duration::ZERO));
        v.ack(b.clone(), later);
        v.ack(b, later);
        assert_eq!(v.windows[&0].packets.len(), 3);
        assert!(!c.wait(Duration::ZERO));
        v.ack(VideoReceipt { slow: true, ..a }, later);
        assert_eq!(v.windows[&0].limit, 1);
        assert!(!c.wait(Duration::ZERO));
        v.ack(d, later);
        assert!(c.wait(Duration::ZERO));
        let w = v.windows.get_mut(&0).unwrap();
        w.bytes = BYTE_WATERMARK;
        assert!(w.full());
    }
}
