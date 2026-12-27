//! The state owner closes the port before publishing "closed". Aborting a
//! Tokio task alone only schedules cancellation; the socket could still accept
//! a new connection or prevent an immediate rebind on another worker.
use std::{
    future::{poll_fn, Future},
    io,
    sync::{Arc, Mutex},
    task::Poll,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

type Socket = Arc<Mutex<Option<TcpListener>>>;

pub(crate) struct ListenerTask {
    socket: Socket,
    task: JoinHandle<()>,
}

pub(crate) struct Incoming(Socket);

impl Incoming {
    pub async fn accept(&self) -> io::Result<TcpStream> {
        poll_fn(|cx| {
            // Serialize just the non-blocking poll with close. Never hold
            // this lock across an await or while acquiring the node state.
            let slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
            match slot.as_ref() {
                Some(tcp) => tcp.poll_accept(cx).map(|r| r.map(|(stream, _)| stream)),
                None => Poll::Pending, // The owning task is being cancelled.
            }
        })
        .await
    }
}

impl ListenerTask {
    pub fn start<F>(tcp: TcpListener, serve: impl FnOnce(Incoming) -> F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let socket = Arc::new(Mutex::new(Some(tcp)));
        let task = tokio::spawn(serve(Incoming(socket.clone())));
        Self { socket, task }
    }

    pub fn close(&self) {
        let socket = self.socket.lock().unwrap_or_else(|e| e.into_inner()).take();
        if socket.is_some() {
            drop(socket);
            self.task.abort();
        }
    }

    pub async fn finish(&mut self) {
        self.close();
        let _ = (&mut self.task).await;
    }
}

impl Drop for ListenerTask {
    fn drop(&mut self) {
        self.close();
    }
}
