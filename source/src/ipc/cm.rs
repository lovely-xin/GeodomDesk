//! Ordered connection-manager IPC. Both sides can stream files over the same
//! pipe. Waiting for disk or network capacity must leave the other half live.
use super::{ConnectionTmpl, Data, FS};
use hbb_common::{
    bail,
    bytes::Bytes,
    futures::StreamExt,
    futures_util::sink::SinkExt,
    tokio::{
        self,
        io::{AsyncRead, AsyncWrite},
        sync::{mpsc, Notify, OwnedSemaphorePermit, Semaphore},
        time::{timeout, Duration},
    },
    ResultType,
};
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc,
};

// Eight normal blocks are 1 MiB. Control messages share FIFO order without
// needing a file slot, including cancellation and the final Close.
const BLOCKS: usize = 8;
type Pending = (Data, Option<OwnedSemaphorePermit>);

pub(crate) struct ManagerSender {
    tx: mpsc::UnboundedSender<Pending>,
    slots: Arc<Semaphore>,
}

pub(crate) struct Pipe {
    outgoing: mpsc::UnboundedReceiver<Pending>,
    pub(crate) incoming: mpsc::Sender<Data>,
}

pub(crate) fn channel() -> (ManagerSender, Pipe, mpsc::Receiver<Data>) {
    let (tx, outgoing) = mpsc::unbounded_channel();
    let (incoming, rx) = mpsc::channel(BLOCKS);
    let sender = ManagerSender {
        tx,
        slots: Arc::new(Semaphore::new(BLOCKS)),
    };
    (sender, Pipe { outgoing, incoming }, rx)
}

impl ManagerSender {
    // Only the connection loop submits blocks, at most one per peer packet.
    // Wait before reading the next packet, never inside its handler.
    pub(crate) async fn ready(&self) {
        if self.slots.available_permits() == 0 {
            drop(self.slots.acquire().await);
        }
    }

    pub(crate) fn send(&self, data: Data) -> ResultType<()> {
        let slot = if matches!(data, Data::FS(FS::WriteBlock { .. })) {
            Some(self.slots.clone().try_acquire_owned()?)
        } else {
            None
        };
        self.tx
            .send((data, slot))
            .map_err(|_| hbb_common::anyhow::anyhow!("Connection manager closed"))
    }
}

impl Pipe {
    pub(crate) async fn run<T>(
        self,
        stream: ConnectionTmpl<T>,
        click_time: &AtomicI64,
        drain_timeout: Duration,
    ) -> ResultType<()>
    where
        T: AsyncRead + AsyncWrite + Unpin,
    {
        let Self {
            mut outgoing,
            incoming,
        } = self;
        let (mut sink, mut source) = stream.inner.split();
        let click = Notify::new();
        let read = async {
            while let Some(bytes) = source.next().await {
                let Ok(mut msg) = serde_json::from_slice::<Data>(&bytes?) else {
                    continue;
                };
                match &mut msg {
                    Data::ClickTime(_) => {
                        click.notify_one();
                        continue;
                    }
                    Data::FileBlockFromCM { data, .. } => {
                        let Some(frame) = source.next().await else {
                            bail!("Connection manager closed during file block");
                        };
                        *data = frame?.freeze();
                    }
                    _ => {}
                }
                // Keep draining if the peer has gone away. CM can be blocked
                // writing this block while we are sending its final Close.
                let _ = incoming.send(msg).await;
            }
            bail!("Connection manager closed")
        };
        let write = async {
            loop {
                let (mut msg, _slot) = tokio::select! {
                    packet = outgoing.recv() => match packet {
                        Some(p) => p,
                        None => return Ok(()),
                    },
                    _ = click.notified() => (Data::ClickTime(click_time.load(Ordering::SeqCst)), None),
                };
                let payload = match &mut msg {
                    Data::FS(FS::WriteBlock { data, .. }) => Some(std::mem::take(data)),
                    _ => None,
                };
                sink.send(Bytes::from(serde_json::to_vec(&msg)?)).await?;
                if let Some(data) = payload {
                    sink.send(data).await?;
                }
            }
        };
        let transfer = async {
            tokio::select! { r = read => r, r = write => r }
        };
        tokio::pin!(transfer);
        tokio::select! {
            res = &mut transfer => res,
            _ = incoming.closed() => timeout(drain_timeout, transfer).await?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::futures::FutureExt;

    fn block(file_num: i32, data: Bytes) -> Data {
        Data::FS(FS::WriteBlock {
            id: 1,
            file_num,
            data,
            compressed: false,
        })
    }

    #[tokio::test]
    async fn stalled_writer_keeps_order_and_accepts_disconnect() {
        let (tx, pipe, mut events) = channel();
        let (here, peer) = tokio::io::duplex(257);
        let mut cm = ConnectionTmpl::new(peer);
        let payload = Bytes::from(vec![0x5a; 128 * 1024]);
        for i in 0..BLOCKS {
            tx.send(block(i as i32, payload.clone())).unwrap();
        }
        assert!(tx.ready().now_or_never().is_none());
        tx.send(Data::Close).unwrap();
        let clock = AtomicI64::new(0);
        let transfer = pipe.run(ConnectionTmpl::new(here), &clock, Duration::from_secs(2));
        let test = async {
            // This response exceeds the pipe capacity, just like the upload
            // already waiting for the manager to read it.
            cm.send(&Data::FileBlockFromCM {
                id: 2,
                file_num: 0,
                data: Bytes::new(),
                compressed: false,
                conn_id: 3,
            })
            .await
            .unwrap();
            cm.send_raw(payload.clone()).await.unwrap();
            assert!(
                matches!(events.recv().await, Some(Data::FileBlockFromCM { data, .. }) if data == payload)
            );
            assert!(tx.ready().now_or_never().is_none());
            for i in 0..BLOCKS {
                assert!(
                    matches!(cm.next().await.unwrap(), Some(Data::FS(FS::WriteBlock { file_num, data, .. })) if file_num == i as i32 && data.is_empty())
                );
                assert_eq!(cm.next_raw().await.unwrap(), payload);
                tx.ready().await;
            }
            assert!(matches!(cm.next().await.unwrap(), Some(Data::Close)));
            drop(tx);
        };
        let (result, ()) = timeout(Duration::from_secs(8), async {
            tokio::join!(transfer, test)
        })
        .await
        .unwrap();
        result.unwrap();
    }

    #[tokio::test]
    async fn stalled_reader_preserves_empty_blocks_and_flushes_close() {
        let (tx, pipe, events) = channel();
        let (here, peer) = tokio::io::duplex(1024);
        let mut cm = ConnectionTmpl::new(peer);
        let clock = AtomicI64::new(19);
        let transfer = pipe.run(ConnectionTmpl::new(here), &clock, Duration::from_secs(2));
        let test = async {
            cm.send(&Data::ClickTime(0)).await.unwrap();
            assert!(matches!(
                cm.next().await.unwrap(),
                Some(Data::ClickTime(19))
            ));
            for i in 0..BLOCKS + 1 {
                cm.send(&Data::FileBlockFromCM {
                    id: 2,
                    file_num: i as i32,
                    data: Bytes::new(),
                    compressed: false,
                    conn_id: 3,
                })
                .await
                .unwrap();
                cm.send_raw(Bytes::new()).await.unwrap();
            }
            tx.send(block(0, Bytes::new())).unwrap();
            assert!(matches!(
                cm.next().await.unwrap(),
                Some(Data::FS(FS::WriteBlock { .. }))
            ));
            assert!(cm.next_raw().await.unwrap().is_empty());
            let mut events = events;
            for i in 0..BLOCKS + 1 {
                assert!(
                    matches!(events.recv().await, Some(Data::FileBlockFromCM { file_num, data, .. }) if file_num == i as i32 && data.is_empty())
                );
            }
            tx.send(Data::Close).unwrap();
            drop(tx);
            drop(events);
            assert!(matches!(cm.next().await.unwrap(), Some(Data::Close)));
        };
        let (result, ()) = timeout(Duration::from_secs(4), async {
            tokio::join!(transfer, test)
        })
        .await
        .unwrap();
        result.unwrap();
    }
}
