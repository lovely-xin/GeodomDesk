//! One ordered writer for a desktop stream. If the socket blocks part-way
//! through a large frame, drive the same flush alongside receiving input.
//! There is no task, channel, extra frame copy or detached connection here.
use super::{Message, Stream, SEND_TIMEOUT_VIDEO};
use crate::common::media_timing::Durations;
use hbb_common::{bytes::BytesMut, tokio::time, ResultType};
use std::{
    collections::HashMap,
    io,
    time::{Duration, Instant},
};

type Sample = Option<(i32, Duration)>;

#[derive(Default)]
pub(super) struct VideoOutput {
    pending: Option<(Instant, Sample)>,
    timings: HashMap<i32, (Durations, Durations)>,
}

pub(super) enum Read {
    Packet(Option<io::Result<BytesMut>>),
    Flushed,
}

impl VideoOutput {
    pub fn idle(&self) -> bool {
        self.pending.is_none()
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
                self.pending = Some((now, sample));
                return Ok(());
            }
        } else {
            stream.send(msg).await?;
        }
        self.sample(now, sample);
        Ok(())
    }

    pub async fn next(&mut self, stream: &mut Stream) -> Read {
        let Some((started, sample)) = self.pending else {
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
        match time::timeout_at(deadline.into(), tcp.next_during_flush()).await {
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
    use base::message_proto::{Misc, MouseEvent};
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
        let mut misc = Misc::new();
        misc.set_close_reason("X".repeat(64 * 1024));
        let mut msg = Message::new();
        msg.set_misc(misc);
        msg
    }

    #[tokio::test]
    async fn reads_input_before_the_peer_drains_and_never_repeats_a_partial_write() {
        time::timeout(Duration::from_secs(3), async {
            let (mut server, mut peer) = pair();
            let mut out = VideoOutput::default();
            let frame = large();
            out.start(
                &mut server,
                &frame,
                Instant::now(),
                Some((2, Duration::ZERO)),
            )
            .await
            .unwrap();
            assert!(!out.idle());
            assert!(out
                .start(&mut server, &frame, Instant::now(), None)
                .await
                .is_err());
            // Losing a select to a timer must leave the partial frame intact.
            assert!(
                time::timeout(Duration::from_millis(2), out.next(&mut server))
                    .await
                    .is_err()
            );
            for x in 1..=5 {
                let mut key = Message::new();
                key.set_mouse_event(MouseEvent {
                    x,
                    ..Default::default()
                });
                peer.send(&key).await.unwrap();
                let Read::Packet(Some(Ok(bytes))) = out.next(&mut server).await else {
                    panic!()
                };
                assert_eq!(Message::parse_from_bytes(&bytes).unwrap(), key);
            }
            let (done, received) = tokio::join!(out.next(&mut server), peer.next());
            assert!(matches!(done, Read::Flushed));
            assert_eq!(
                Message::parse_from_bytes(&received.unwrap().unwrap()).unwrap(),
                frame
            );
            assert!(out.idle());
            assert!(out.timings.get_mut(&2).unwrap().1.take_p95_us().is_some());
            let mut last = Message::new();
            last.set_mouse_event(MouseEvent::new());
            out.start(&mut server, &last, Instant::now(), None)
                .await
                .unwrap();
            assert!(out.idle());
            assert_eq!(
                Message::parse_from_bytes(&peer.next().await.unwrap().unwrap()).unwrap(),
                last
            );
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
            out.start(&mut server, &large(), now, None).await.unwrap();
            if expired {
                out.pending = Some((now - Duration::from_millis(SEND_TIMEOUT_VIDEO), None));
            }
            drop(peer);
            let Read::Packet(Some(Err(e))) = out.next(&mut server).await else {
                panic!()
            };
            assert_eq!(e.kind() == io::ErrorKind::TimedOut, expired);
        }
    }
}
