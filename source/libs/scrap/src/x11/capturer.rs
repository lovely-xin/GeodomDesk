use super::ffi::*;
use super::{Display, Server};
use hbb_common::libc;
use std::{io, ptr, rc::Rc, slice};

pub struct Capturer {
    display: Display,
    size: usize,
    source: Source,
}

enum Source {
    // Capture directly into the spare segment. The last complete image
    // stays read-only until its replacement has been checked.
    Pair {
        active: Segment,
        spare: Segment,
        ready: bool,
    },
    // A SysV quota can permit a single segment but not a second one.
    Single(Segment, Vec<u8>),
    // Some local X servers run under a different uid. Use the same X
    // connection instead of granting other users access to our pixels.
    Xcb(Option<Reply>),
}

fn image_size(width: usize, height: usize, pixel_width: usize) -> io::Result<usize> {
    // X11 ZPixmap scanlines on the supported visuals are padded to 32 bits.
    width
        .checked_mul(pixel_width)
        .and_then(|n| n.checked_add(3))
        .and_then(|row| (row & !3).checked_mul(height))
        .filter(|&n| n > 0 && n <= i32::MAX as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid X11 image size"))
}

impl Capturer {
    pub fn new(display: Display) -> io::Result<Capturer> {
        let size = image_size(display.w(), display.h(), display.pixfmt().bytes_per_pixel())?;
        let source = match Segment::new(&display, size) {
            Ok(active) => match Segment::new(&display, size) {
                Ok(spare) => Source::Pair {
                    active,
                    spare,
                    ready: false,
                },
                Err(_) => Source::Single(active, Vec::new()),
            },
            Err(e) if unsafe { xcb_connection_has_error(display.server().raw()) } != 0 => {
                return Err(e)
            }
            Err(_) => Source::Xcb(None),
        };
        Ok(Capturer {
            display,
            size,
            source,
        })
    }

    pub fn display(&self) -> &Display {
        &self.display
    }

    pub(crate) fn reset_frame_comparison(&mut self) {
        match &mut self.source {
            Source::Pair { ready, .. } => *ready = false,
            Source::Single(_, last) => last.clear(),
            Source::Xcb(last) => *last = None,
        }
    }

    pub fn frame(&mut self) -> io::Result<&[u8]> {
        match &mut self.source {
            Source::Pair {
                active,
                spare,
                ready,
            } => {
                spare.read(&self.display)?;
                if *ready && spare.bytes() == active.bytes() {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                std::mem::swap(active, spare);
                *ready = true;
                Ok(active.bytes())
            }
            Source::Single(slot, last) => {
                slot.read(&self.display)?;
                let bytes = slot.bytes();
                crate::would_block_if_equal(last, bytes)?;
                Ok(bytes)
            }
            Source::Xcb(last) => {
                let frame = Reply::get(&self.display, self.size)?;
                if last.as_ref().is_some_and(|v| v.bytes() == frame.bytes()) {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                Ok(last.insert(frame).bytes())
            }
        }
    }
}

// Both ends must have attached before IPC_RMID. Once marked, a segment is
// reclaimed on the last detach even if the capture process exits abruptly.
struct Segment {
    server: Rc<Server>,
    id: xcb_shm_seg_t,
    buffer: *const u8,
    size: usize,
}

impl Segment {
    fn new(display: &Display, size: usize) -> io::Result<Self> {
        unsafe {
            let server = display.server();
            if server.get_shm_status().is_err() {
                return Err(io::ErrorKind::Unsupported.into());
            }
            let id = xcb_generate_id(server.raw());
            if id == u32::MAX || id == 0 {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let shmid = libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600);
            if shmid == -1 {
                return Err(io::Error::last_os_error());
            }
            let buffer = libc::shmat(shmid, ptr::null(), libc::SHM_RDONLY);
            if buffer as isize == -1 {
                let err = io::Error::last_os_error();
                libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
                return Err(err);
            }
            let cookie = xcb_shm_attach_checked(server.raw(), id, shmid as u32, 0);
            let error = xcb_request_check(server.raw(), cookie);
            let removed = libc::shmctl(shmid, libc::IPC_RMID, ptr::null_mut());
            if !error.is_null() || xcb_connection_has_error(server.raw()) != 0 {
                libc::free(error.cast());
                libc::shmdt(buffer);
                return Err(io::ErrorKind::ConnectionRefused.into());
            }
            let slot = Self {
                server: server.clone(),
                id,
                buffer: buffer.cast(),
                size,
            };
            if removed != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(slot)
        }
    }

    fn read(&mut self, display: &Display) -> io::Result<()> {
        let r = display.rect();
        unsafe {
            let server = self.server.raw();
            let request = xcb_shm_get_image(
                server,
                display.root(),
                r.x,
                r.y,
                r.w,
                r.h,
                !0,
                XCB_IMAGE_FORMAT_Z_PIXMAP,
                self.id,
                0,
            );
            let reply = xcb_shm_get_image_reply(server, request, ptr::null_mut());
            if reply.is_null() {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            let len = (*reply).size as usize;
            libc::free(reply.cast());
            if len != self.size {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        }
    }

    fn bytes(&self) -> &[u8] {
        // A checked GetImage reply completes the server write. The next
        // write into this slot needs an exclusive borrow of the capturer.
        unsafe { slice::from_raw_parts(self.buffer, self.size) }
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        unsafe {
            xcb_shm_detach(self.server.raw(), self.id);
            xcb_flush(self.server.raw());
            libc::shmdt(self.buffer.cast());
        }
    }
}

struct Reply {
    raw: *mut xcb_get_image_reply_t,
    size: usize,
}

impl Reply {
    fn get(display: &Display, size: usize) -> io::Result<Self> {
        let r = display.rect();
        unsafe {
            let server = display.server().raw();
            let request = xcb_get_image(
                server,
                XCB_IMAGE_FORMAT_Z_PIXMAP,
                display.root(),
                r.x,
                r.y,
                r.w,
                r.h,
                !0,
            );
            let raw = xcb_get_image_reply(server, request, ptr::null_mut());
            if raw.is_null() {
                return Err(io::ErrorKind::ConnectionReset.into());
            }
            let frame = Self { raw, size };
            if xcb_get_image_data_length(raw) != size as i32 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(frame)
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(xcb_get_image_data(self.raw), self.size) }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        unsafe { libc::free(self.raw) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_pads_16_bit_scanlines_and_rejects_invalid_lengths() {
        assert_eq!(image_size(3840, 2160, 4).unwrap(), 33_177_600);
        assert_eq!(image_size(641, 480, 2).unwrap(), 1284 * 480);
        for (w, h) in [
            (0, 1),
            (20, 0),
            (usize::MAX, 1),
            (1, usize::MAX),
            (65535, 65535),
        ] {
            assert_eq!(
                image_size(w, h, 4).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    fn check_still_capture(c: &mut Capturer, image: &[u8]) {
        assert_eq!(c.frame().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        c.reset_frame_comparison();
        assert_eq!(c.frame().unwrap(), image);
        assert_eq!(c.frame().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    // The build job runs this on its own synthetic X11 display.
    #[test]
    fn checked_frames_repeat_cleanly_and_reject_a_lost_output() {
        if std::env::var("DESK_ISOLATED_DISPLAY").as_deref() != Ok("1") {
            return;
        }
        let server = Server::default().unwrap();
        let display = Server::displays(server.clone()).next().unwrap();
        let mut c = Capturer::new(display).unwrap();
        if std::env::var("DESK_EXPECT_NO_SHM").as_deref() == Ok("1") {
            assert!(matches!(c.source, Source::Xcb(None)));
            let first = c.frame().unwrap().to_vec();
            assert_eq!(first.len(), c.size);
            check_still_capture(&mut c, &first);
            return;
        }
        assert!(matches!(c.source, Source::Pair { .. }));
        let first = c.frame().unwrap().to_vec();
        check_still_capture(&mut c, &first);
        let mut r = c.display.rect();
        r.x = i16::MAX;
        let missing = unsafe {
            Display::new(
                server,
                false,
                r,
                c.display.root(),
                "gone".into(),
                c.display.pixfmt(),
            )
        };
        if let Source::Pair { spare, .. } = &mut c.source {
            assert!(spare.read(&missing).is_err());
        }
        assert!(Reply::get(&missing, c.size).is_err());
        assert_eq!(c.frame().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        c.source = Source::Single(Segment::new(&c.display, c.size).unwrap(), Vec::new());
        assert_eq!(c.frame().unwrap(), first.as_slice());
        check_still_capture(&mut c, &first);
        c.source = Source::Xcb(None);
        assert_eq!(c.frame().unwrap(), first.as_slice());
        check_still_capture(&mut c, &first);
    }
}
