//! One ordered writer for a desktop stream. If the socket blocks part-way
//! through a large frame, drive the same flush alongside receiving input.
//! There is no task, channel, extra frame copy or detached connection here.
use super::{Message, Stream, SEND_TIMEOUT_VIDEO};
use crate::common::media_timing::Durations;
use crate::server::video_service::{FrameReceipt, FrameWrite, VideoReceipts};
use base::message_proto::video_frame;
use hbb_common::{bytes::BytesMut, tokio::time, ResultType};
use std::{
    collections::HashMap,
    io,
    sync::Arc,
    time::{Duration, Instant},
};

type Sample = Option<(i32, Duration)>;

#[derive(Default)]
pub(super) struct VideoOutput {
    pending: Option<(Instant, Sample)>,
    timings: HashMap<i32, (Durations, Durations)>,
    write: Option<FrameWrite>,
    local: Option<FrameReceipt>,
}

pub(super) enum Read {
    Packet(Option<io::Result<BytesMut>>),
    Flushed,
}

impl VideoOutput {
    pub fn idle(&self) -> bool {
        self.pending.is_none()
    }

    // A partial write suppresses new probes. Use its age only in that gap so
    // a single stall cannot count twice or turn into a synthetic RTT reply.
    pub fn feedback_age(&self, probe: Option<Duration>) -> Option<Duration> {
        probe.or_else(|| self.pending.map(|(started, _)| started.elapsed()))
    }

    pub fn prepare(
        &mut self,
        acks: &mut VideoReceipts,
        msg: Arc<Message>,
        receipt: Option<FrameReceipt>,
        now: Instant,
    ) -> Arc<Message> {
        self.write = receipt.as_ref().map(|r| {
            let bytes = match &msg.video_frame().union {
                Some(video_frame::Union::Av1s(frames) | video_frame::Union::Av1Page(frames)) => {
                    frames.frames.iter().map(|f| f.data.len()).sum()
                }
                _ => 0,
            };
            r.track_write(bytes)
        });
        // Peers without protocol ACKs use the local flush as their receipt.
        // A blocked writer must not queue another stale desktop behind it.
        self.local = receipt;
        acks.prepare(msg, &mut self.local, now)
    }

    pub async fn start(
        &mut self,
        stream: &mut Stream,
        msg: &Message,
        now: Instant,
        sample: Sample,
    ) -> ResultType<()> {
        if !self.idle() {
            hbb_common::bail!("previous video frame still pending");
        }
        // KCP also uses FramedStream. Keep websocket and WebRTC transports
        // on their original message-oriented path.
        if let Stream::Tcp(tcp) = stream {
            if !tcp.start_frame(msg).await? {
                if let Some(write) = &mut self.write {
                    write.blocked(self.local.as_ref());
                }
                self.pending = Some((now, sample));
                return Ok(());
            }
        } else {
            stream.send(msg).await?;
        }
        self.sample(now, sample);
        Ok(())
    }

    pub async fn next(
        &mut self,
        stream: &mut Stream,
        read_permit: impl std::future::Future<Output = ()>,
    ) -> Read {
        let Some((started, sample)) = self.pending else {
            read_permit.await;
            return Read::Packet(stream.next().await);
        };
        let Stream::Tcp(tcp) = stream else {
            return Read::Packet(Some(Err(io::ErrorKind::BrokenPipe.into())));
        };
        // A steady stream of input must never prolong the write deadline.
        let deadline = started + Duration::from_millis(SEND_TIMEOUT_VIDEO);
        if Instant::now() >= deadline {
            return Read::Packet(Some(Err(io::ErrorKind::TimedOut.into())));
        }
        match time::timeout_at(deadline.into(), tcp.next_during_flush(read_permit)).await {
            Ok(Ok(Some(bytes))) => Read::Packet(Some(Ok(bytes))),
            Ok(Ok(None)) => {
                self.pending = None;
                self.sample(started, sample);
                Read::Flushed
            }
            Ok(Err(e)) => Read::Packet(Some(Err(e))),
            Err(_) => Read::Packet(Some(Err(io::ErrorKind::TimedOut.into()))),
        }
    }

    fn sample(&mut self, started: Instant, sample: Sample) {
        if let Some(write) = self.write.take() {
            write.complete();
        }
        self.local = None;
        if let Some((display, queued)) = sample {
            let (queue, write) = self.timings.entry(display).or_default();
            queue.push(queued);
            write.push(started.elapsed());
        }
    }

    pub fn report(&mut self, id: i32) {
        for (display, (queue, write)) in &mut self.timings {
            if let (Some(queued), Some(written)) = (queue.take_p95_us(), write.take_p95_us()) {
                hbb_common::log::info!("video send session={id} display={display} p95_us queue={queued} write={written}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::video_service::VideoFrameController;
    use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, MouseEvent};
    use hbb_common::{protobuf::Message as _, sodiumoxide, tcp::FramedStream, tokio};

    fn pair() -> (Stream, Stream) {
        sodiumoxide::init().unwrap();
        let key = sodiumoxide::crypto::secretbox::gen_key();
        let (tx, rx) = tokio::io::duplex(256);
        let wrap = |s| {
            let mut stream = Stream::Tcp(FramedStream::from(s, "127.0.0.1:1".parse().unwrap()));
            stream.set_key(key.clone());
            stream
        };
        (wrap(tx), wrap(rx))
    }

    fn large() -> Message {
        let mut msg = Message::new();
        msg.mut_video_frame().set_av1s(EncodedVideoFrames {
            frames: vec![EncodedVideoFrame {
                data: vec![42; 64 * 1024].into(),
                key: true,
                ..Default::default()
            }],
            ..Default::default()
        });
        msg
    }

    #[tokio::test]
    async fn reads_input_before_the_peer_drains_and_never_repeats_a_partial_write() {
        time::timeout(Duration::from_secs(3), async {
            let (mut server, mut peer) = pair();
            let mut out = VideoOutput::default();
            let capture = Arc::new(VideoFrameController::default());
            let mut acks = VideoReceipts::default();
            let now = Instant::now();
            let frame = Arc::new(large());
            let (generation, _) = capture.begin_frame([7].into_iter(), &frame);
            let frame = out.prepare(&mut acks, frame, Some(capture.receipt(generation, 7)), now);
            out.start(&mut server, &frame, now, Some((2, Duration::ZERO)))
                .await
                .unwrap();
            assert!(!out.idle());
            let late = Duration::from_secs(4);
            assert!(!capture.wait_remaining(late).is_zero());
            assert!(capture
                .wait_remaining(Duration::from_millis(SEND_TIMEOUT_VIDEO))
                .is_zero());
            assert!(out.feedback_age(None).is_some());
            let probe = Duration::from_secs(5);
            assert_eq!(out.feedback_age(Some(probe)), Some(probe));
            assert!(out
                .start(&mut server, &frame, Instant::now(), None)
                .await
                .is_err());
            // Losing a select to a timer must leave the partial frame intact.
            assert!(time::timeout(
                Duration::from_millis(2),
                out.next(&mut server, std::future::ready(()))
            )
            .await
            .is_err());
            for x in 1..=5 {
                let mut key = Message::new();
                key.set_mouse_event(MouseEvent {
                    x,
                    ..Default::default()
                });
                peer.send(&key).await.unwrap();
                let Read::Packet(Some(Ok(bytes))) =
                    out.next(&mut server, std::future::ready(())).await
                else {
                    panic!()
                };
                assert_eq!(Message::parse_from_bytes(&bytes).unwrap(), key);
            }
            assert!(!capture.wait(Duration::ZERO));
            let (done, received) =
                tokio::join!(out.next(&mut server, std::future::ready(())), peer.next());
            assert!(capture.wait(Duration::ZERO));
            assert!(matches!(done, Read::Flushed));
            assert_eq!(
                Message::parse_from_bytes(&received.unwrap().unwrap()).unwrap(),
                *frame
            );
            assert!(out.idle());
            assert_eq!(out.feedback_age(None), None);
            assert!(capture.wait_remaining(late).is_zero());
            assert!(out.timings.get_mut(&2).unwrap().1.take_p95_us().is_some());
            let mut last = Message::new();
            last.mut_video_frame().set_vp9s(EncodedVideoFrames::new());
            let (generation, _) = capture.begin_frame([7].into_iter(), &last);
            let last = out.prepare(
                &mut acks,
                Arc::new(last),
                Some(capture.receipt(generation, 7)),
                Instant::now(),
            );
            out.start(&mut server, &last, Instant::now(), None)
                .await
                .unwrap();
            assert!(out.idle());
            assert!(capture.wait(Duration::ZERO));
            assert_eq!(
                Message::parse_from_bytes(&peer.next().await.unwrap().unwrap()).unwrap(),
                *last
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn shared_native_stream_waits_for_the_write_but_not_a_stalled_viewer() {
        let (mut server, mut peer) = pair();
        let capture = Arc::new(VideoFrameController::default());
        let mut out = VideoOutput::default();
        let mut acks = VideoReceipts::negotiate(false, 2);
        capture.set_isolation(true);
        let frame = Arc::new(large());
        let (generation, _) = capture.begin_frame([1, 2].into_iter(), &frame);
        let receipt = capture.receipt(generation, 1);
        let other = capture.receipt(generation, 2);
        let now = Instant::now();
        let frame = out.prepare(&mut acks, frame, Some(receipt), now);
        assert!(frame.video_frame().receipt.is_none());
        out.start(&mut server, &frame, now, None).await.unwrap();
        assert!(!capture.wait(Duration::ZERO));
        let (done, bytes) = time::timeout(Duration::from_secs(3), async {
            tokio::join!(out.next(&mut server, std::future::ready(())), peer.next())
        })
        .await
        .unwrap();
        assert!(matches!(done, Read::Flushed));
        assert_eq!(
            Message::parse_from_bytes(&bytes.unwrap().unwrap()).unwrap(),
            *frame
        );
        assert!(!capture.wait(Duration::ZERO));
        drop(other);
        assert!(capture.wait(Duration::ZERO));
        let (generation, _) = capture.begin_frame([1].into_iter(), &frame);
        let single = out.prepare(&mut acks, frame, Some(capture.receipt(generation, 1)), now);
        assert!(single.video_frame().receipt.is_some());
        assert!(!capture.wait(Duration::ZERO));
    }

    #[tokio::test]
    async fn a_local_flush_never_substitutes_for_a_negotiated_receipt() {
        let (mut server, mut peer) = pair();
        let capture = Arc::new(VideoFrameController::default());
        let mut out = VideoOutput::default();
        for window in [0, 2] {
            let mut acks = VideoReceipts::negotiate(true, window);
            let frame = Arc::new(large());
            let (generation, _) = capture.begin_frame([1].into_iter(), &frame);
            let now = Instant::now();
            let frame = out.prepare(&mut acks, frame, Some(capture.receipt(generation, 1)), now);
            out.start(&mut server, &frame, now, None).await.unwrap();
            let (done, bytes) = time::timeout(Duration::from_secs(3), async {
                tokio::join!(out.next(&mut server, std::future::ready(())), peer.next())
            })
            .await
            .unwrap();
            assert!(matches!(done, Read::Flushed));
            assert!(!capture.wait(Duration::ZERO));
            let msg = Message::parse_from_bytes(&bytes.unwrap().unwrap()).unwrap();
            if window == 0 {
                acks.legacy_ack();
            } else {
                acks.ack(
                    msg.video_frame().receipt.as_ref().unwrap().clone(),
                    Instant::now(),
                );
            }
            assert!(capture.wait(Duration::ZERO));
        }
    }

    #[tokio::test]
    async fn input_backpressure_allows_the_pending_frame_to_finish() {
        time::timeout(Duration::from_secs(3), async {
            let (mut server, mut peer) = pair();
            let mut out = VideoOutput::default();
            let frame = large();
            out.start(&mut server, &frame, Instant::now(), None)
                .await
                .unwrap();
            assert!(!out.idle());
            let mut input = Message::new();
            input.set_mouse_event(MouseEvent {
                x: 123,
                ..Default::default()
            });
            peer.send(&input).await.unwrap();

            let (done, received) =
                tokio::join!(out.next(&mut server, std::future::pending()), peer.next());
            assert!(matches!(done, Read::Flushed));
            assert_eq!(
                Message::parse_from_bytes(&received.unwrap().unwrap()).unwrap(),
                frame
            );
            let Read::Packet(Some(Ok(bytes))) = out.next(&mut server, std::future::ready(())).await
            else {
                panic!()
            };
            assert_eq!(Message::parse_from_bytes(&bytes).unwrap(), input);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn input_does_not_extend_deadline_and_peer_close_is_observable() {
        for expired in [true, false] {
            let (mut server, peer) = pair();
            let mut out = VideoOutput::default();
            let now = Instant::now();
            let capture = Arc::new(VideoFrameController::default());
            let frame = Arc::new(large());
            let (generation, _) = capture.begin_frame([3].into_iter(), &frame);
            let frame = out.prepare(
                &mut VideoReceipts::default(),
                frame,
                Some(capture.receipt(generation, 3)),
                now,
            );
            out.start(&mut server, &frame, now, None).await.unwrap();
            if expired {
                out.pending = Some((now - Duration::from_millis(SEND_TIMEOUT_VIDEO), None));
            }
            drop(peer);
            let Read::Packet(Some(Err(e))) = out.next(&mut server, std::future::ready(())).await
            else {
                panic!()
            };
            assert_eq!(e.kind() == io::ErrorKind::TimedOut, expired);
            drop(out);
            assert!(capture.wait_remaining(Duration::from_secs(4)).is_zero());
            assert!(capture.wait(Duration::ZERO));
        }
    }
}
