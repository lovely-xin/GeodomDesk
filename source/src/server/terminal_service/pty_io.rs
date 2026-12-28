//! Cancellable PTY I/O. Closing a session must never send a line terminator.
//! portable-pty's Unix writer appends a newline and VEOF on drop. A plain
//! duplicate of the master has no input side effects when closed.
use hbb_common::libc;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};

#[derive(Clone)]
pub(super) struct PtyIo {
    master: Arc<File>,
    stop: Arc<UnixStream>,
}

impl PtyIo {
    pub(super) fn new(master: BorrowedFd<'_>) -> io::Result<(Self, UnixStream)> {
        let master = File::from(master.try_clone_to_owned()?);
        // A write larger than the available PTY buffer could otherwise block
        // even after POLLOUT. Only the master is shared by our two workers.
        let enabled: libc::c_int = 1;
        // SAFETY: the duplicate is live and FIONBIO reads a single int.
        if unsafe { libc::ioctl(master.as_raw_fd(), libc::FIONBIO, &enabled) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let (stop, signal) = UnixStream::pair()?;
        Ok((
            Self {
                master: Arc::new(master),
                stop: Arc::new(stop),
            },
            signal,
        ))
    }

    fn ready(&self, events: libc::c_short) -> io::Result<bool> {
        let mut fds = [
            libc::pollfd {
                fd: self.master.as_raw_fd(),
                events,
                revents: 0,
            },
            libc::pollfd {
                fd: self.stop.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            // SAFETY: both descriptors belong to self and the array is valid
            // for the duration of poll. Closing the other endpoint wakes both workers.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } >= 0 {
                return Ok(fds[1].revents == 0);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
}

impl Read for PtyIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.ready(libc::POLLIN)? {
            match (&*self.master).read(buf) {
                Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                result => return result,
            }
        }
        Ok(0)
    }
}

impl Write for PtyIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        while self.ready(libc::POLLOUT)? {
            match (&*self.master).write(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::fd::AsFd, sync::mpsc, thread, time::Duration};

    #[test]
    fn disconnect_wakes_reader_without_submitting_partial_input() {
        let (master, mut peer) = UnixStream::pair().unwrap();
        let (mut reader, signal) = PtyIo::new(master.as_fd()).unwrap();
        drop(master);
        let mut writer = reader.clone();
        writer.write_all(b"pending").unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || tx.send(reader.read(&mut [0])).unwrap());
        drop(signal);
        drop(writer);
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap().unwrap(), 0);
        worker.join().unwrap();
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"pending");
    }

    #[test]
    fn disconnect_wakes_writer_when_the_peer_stops_reading() {
        let (master, mut peer) = UnixStream::pair().unwrap();
        let (mut writer, signal) = PtyIo::new(master.as_fd()).unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let block = [1; 8192];
            while writer.write_all(&block).is_ok() {}
            tx.send(()).unwrap();
        });
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        peer.read_exact(&mut [0]).unwrap();
        drop(signal);
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.join().unwrap();
    }
}
