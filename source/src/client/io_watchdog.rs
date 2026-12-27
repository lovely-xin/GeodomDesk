use super::{SEC30, WEBRTC_SUSPECT_GRACE};
use hbb_common::{
    tokio::{
        self,
        time::{self, Duration, Instant},
    },
    tokio_util::sync::CancellationToken,
};
use std::future::Future;

#[derive(Default)]
pub(super) struct IceHealth {
    suspect_since: Option<Instant>,
    progress: u64,
}

impl IceHealth {
    pub(super) fn stopped(&mut self, disconnected: bool, progress: u64) -> bool {
        if disconnected && progress == self.progress {
            self.suspect_since.get_or_insert_with(Instant::now);
        } else {
            self.suspect_since = None;
        }
        self.progress = progress;
        self.suspect_since
            .is_some_and(|since| since.elapsed() >= WEBRTC_SUSPECT_GRACE)
    }
}

/// Only an operation that yields arms a timer. On interruption the caller
/// must discard the stream, including any partially flushed frame.
pub(super) async fn drive<F: Future>(
    operation: F,
    cancel: &CancellationToken,
    stopped: &mut impl FnMut() -> bool,
) -> Option<F::Output> {
    tokio::pin!(operation);
    tokio::select! {
        biased;
        result = &mut operation => Some(result),
        // Allow an already-started frame to finish so the session can
        // still send its normal close reason when the peer is responsive.
        _ = cancel.cancelled() => time::timeout(Duration::from_millis(150), operation).await.ok(),
        _ = async {
            let deadline = Instant::now() + SEC30;
            loop {
                time::sleep_until(deadline.min(Instant::now() + Duration::from_secs(1))).await;
                if Instant::now() >= deadline || stopped() {
                    return;
                }
            }
        } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn cancellation_drops_a_partly_written_frame() {
        let (mut writer, mut reader) = tokio::io::duplex(1);
        let cancel = CancellationToken::new();
        let stop = async {
            assert_eq!(reader.read_u8().await.unwrap(), 1);
            cancel.cancel();
        };
        let mut healthy = || false;
        let operation = drive(writer.write_all(&[1, 2, 3, 4]), &cancel, &mut healthy);
        let (result, ()) = time::timeout(Duration::from_secs(2), async {
            tokio::join!(operation, stop)
        })
        .await
        .unwrap();
        assert!(result.is_none());
        drop(writer);
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).await.unwrap();
        assert!(tail.len() <= 1);
    }

    #[tokio::test]
    async fn responsive_writer_can_finish_before_the_close_reason() {
        let (mut writer, mut reader) = tokio::io::duplex(1);
        let cancel = CancellationToken::new();
        let drain = async {
            assert_eq!(reader.read_u8().await.unwrap(), 1);
            cancel.cancel();
            tokio::task::yield_now().await;
            assert_eq!(reader.read_u8().await.unwrap(), 2);
            assert_eq!(reader.read_u8().await.unwrap(), 3);
        };
        let mut healthy = || false;
        let op = drive(writer.write_all(&[1, 2, 3]), &cancel, &mut healthy);
        let (result, ()) = time::timeout(Duration::from_secs(2), async { tokio::join!(op, drain) })
            .await
            .unwrap();
        result.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_immediate_operation_needs_no_probe() {
        let value = drive(async { 7 }, &CancellationToken::new(), &mut || panic!()).await;
        assert_eq!(value, Some(7));
    }

    #[test]
    fn progress_during_ice_disconnect_resets_the_grace_window() {
        let mut health = IceHealth::default();
        assert!(!health.stopped(true, 0));
        health.suspect_since = Some(Instant::now() - WEBRTC_SUSPECT_GRACE);
        assert!(!health.stopped(true, 1));
        assert!(health.suspect_since.is_none());
        health.suspect_since = Some(Instant::now() - WEBRTC_SUSPECT_GRACE);
        assert!(health.stopped(true, 1));
        assert!(!health.stopped(false, 1));
    }
}
