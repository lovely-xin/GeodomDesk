use crate::{error::Error, ffi::*};
use std::ptr::NonNull;
// Use the updater's clock for ikcp_update, ikcp_flush and the next deadline.
// A paused runtime must advance ACK and resend timers with its scheduled tasks.
use tokio::time::Instant;

use bytes::BytesMut;

const MTU_SIZE: i32 = 1200;

#[derive(Debug, Clone, Copy)]
pub struct KcpConfig {
    pub conv: IUINT32,
    pub mtu: Option<i32>,

    pub sndwnd: Option<i32>,
    pub rcvwnd: Option<i32>,

    pub nodelay: Option<i32>,
    pub interval: Option<i32>,
    pub resend: Option<i32>,
    pub nc: Option<i32>,
}

impl KcpConfig {
    pub fn new(conv: IUINT32) -> Self {
        Self {
            conv,
            mtu: None,
            sndwnd: None,
            rcvwnd: None,
            nodelay: None,
            interval: None,
            resend: None,
            nc: None,
        }
    }

    pub fn new_turbo(conv: IUINT32) -> Self {
        Self {
            conv,
            mtu: Some(MTU_SIZE),
            sndwnd: Some(1024),
            rcvwnd: Some(1024),
            nodelay: Some(1),
            interval: Some(10),
            resend: Some(2),
            nc: Some(1),
        }
    }
}

pub type OutputCb = Box<dyn Fn(u32, &[u8]) -> Result<(), Error> + Send>;

struct OutputContext {
    conv: IUINT32,
    callback: Option<OutputCb>,
}

pub struct Kcp {
    kcp: *mut ikcpcb,
    config: KcpConfig,
    now: Instant,
    output: NonNull<OutputContext>,
    video: Option<crate::video_window::VideoWindow>,
}

// The C state and callback belong exclusively to this Kcp. C invokes the
// callback synchronously inside calls that hold exclusive access to Kcp.
unsafe impl Send for Kcp {}

unsafe extern "C" fn ikcp_output(
    buf: *const ::std::os::raw::c_char,
    len: ::std::os::raw::c_int,
    _kcp: *mut ikcpcb,
    context: *mut ::std::os::raw::c_void,
) -> i32 {
    if len <= 0 || buf.is_null() || context.is_null() {
        return 0;
    }

    // This allocation remains separate from the Rust object borrowed by the caller.
    let output = &*context.cast::<OutputContext>();
    if let Some(callback) = &output.callback {
        let data = std::slice::from_raw_parts(buf.cast::<u8>(), len as usize);
        let _ = callback(output.conv, data);
    }
    0
}

impl Kcp {
    pub fn new(config: KcpConfig) -> Result<Box<Self>, Error> {
        let output = Box::new(OutputContext {
            conv: config.conv,
            callback: None,
        });
        let output = NonNull::from(Box::leak(output));
        let kcp = unsafe { ikcp_create(config.conv, output.as_ptr().cast()) };
        if kcp.is_null() {
            unsafe { drop(Box::from_raw(output.as_ptr())); }
            return Err(Error::CreateConnectionFailed);
        }
        let mut connection = Box::new(Self {
            kcp,
            config,
            now: Instant::now(),
            output,
            video: None,
        });
        unsafe {
            (*kcp).stream = 1;
            ikcp_setoutput(kcp, Some(ikcp_output));
        }
        connection.apply_config()?;
        Ok(connection)
    }

    pub fn set_output_cb(&mut self, callback: OutputCb) {
        unsafe { self.output.as_mut().callback = Some(callback); }
    }

    /// Installs a KCP 2.0 congestion control implementation.
    ///
    /// # Safety
    ///
    /// KCP stores the provided operations pointer and calls it from C. The caller must ensure the
    /// `IKCPOPS` value outlives every `Kcp` using it, and that its callbacks preserve KCP's aliasing
    /// and thread-safety requirements.
    pub unsafe fn set_congestion_control(
        &mut self,
        ops: Option<&'static IKCPOPS>,
    ) -> Result<(), Error> {
        let ops = ops.map_or(std::ptr::null(), |ops| ops as *const IKCPOPS);
        let ret = unsafe { ikcp_setcc(self.kcp, ops) };
        if ret < 0 {
            Err(anyhow::anyhow!("setcc failed, return: {}", ret).into())
        } else {
            Ok(())
        }
    }

    pub fn reset_congestion_control(&mut self) -> Result<(), Error> {
        let ret = unsafe { ikcp_setcc(self.kcp, std::ptr::null()) };
        if ret < 0 {
            Err(anyhow::anyhow!("reset setcc failed, return: {}", ret).into())
        } else {
            Ok(())
        }
    }

    pub fn handle_input(&mut self, data: &[u8]) -> Result<(), Error> {
        let ret = unsafe { ikcp_input(self.kcp, data.as_ptr() as *const _, data.len() as _) };
        if ret < 0 {
            Err(anyhow::anyhow!("input failed, return: {}", ret).into())
        } else {
            Ok(())
        }
    }

    pub(crate) fn begin_video(&mut self) {
        // Do not override a custom window, KCP congestion control or other services.
        if self.video.is_none() && self.config.nc == Some(1) && self.sendwnd() == 1024 {
            // SAFETY: the caller holds the live connection's exclusive KCP lock.
            let k = unsafe { &*self.kcp };
            self.video = Some(crate::video_window::VideoWindow::new(
                self.now.elapsed().as_millis() as u32,
                k.snd_una,
                k.rx_srtt,
            ));
        }
    }

    pub fn update(&mut self) {
        let now = self.now.elapsed().as_millis() as IUINT32;
        // SAFETY: exclusive access, and only read the feedback before calling
        // KCP. A zero receive window argument leaves that direction untouched.
        unsafe {
            if let Some(video) = &mut self.video {
                let k = &*self.kcp;
                if let Some(limit) = video.observe(
                    now,
                    k.snd_una,
                    k.rx_srtt,
                    ikcp_waitsnd(self.kcp),
                    k.snd_wnd as i32,
                ) {
                    ikcp_wndsize(self.kcp, limit, 0);
                }
            }
            ikcp_update(self.kcp, now);
        }
    }

    pub fn next_update_delay_ms(&self) -> IUINT32 {
        let now = self.now.elapsed().as_millis() as IUINT32;
        let kcp = unsafe { &*self.kcp };
        if kcp.updated == 0 {
            return 0;
        }
        // ikcp_update only services resend timers at ts_flush. ikcp_check may
        // return an earlier, already-due resend and keep the updater spinning.
        let delay = kcp.ts_flush.wrapping_sub(now) as i32;
        if (1..=10_000).contains(&delay) { delay as IUINT32 } else { 0 }
    }

    pub fn send(&mut self, data: &[u8]) -> Result<usize, Error> {
        let ret = unsafe { ikcp_send(self.kcp, data.as_ptr() as *const _, data.len() as _) };
        if ret < 0 {
            Err(anyhow::anyhow!("send failed, return: {}", ret).into())
        } else {
            Ok(ret as usize)
        }
    }

    pub fn flush(&mut self) {
        unsafe {
            (*self.kcp).current = self.now.elapsed().as_millis() as IUINT32;
            ikcp_flush(self.kcp);
        }
    }

    pub fn peeksize(&self) -> i32 {
        unsafe { ikcp_peeksize(self.kcp) }
    }

    pub fn recv(&mut self, buf: &mut BytesMut) -> Result<(), Error> {
        let ret = unsafe { ikcp_recv(self.kcp, buf.as_mut_ptr() as *mut _, buf.capacity() as _) };
        if ret < 0 {
            Err(anyhow::anyhow!("recv failed, return: {}", ret).into())
        } else {
            unsafe {
                buf.set_len(ret as usize);
            }
            Ok(())
        }
    }

    pub fn waitsnd(&self) -> i32 {
        unsafe { ikcp_waitsnd(self.kcp) }
    }

    pub fn sendwnd(&self) -> i32 {
        // KCP's actual window (IKCP_WND_SND = 32 when unset), not the raw config
        // value: ikcp_wndsize silently ignores non-positive values and keeps its
        // default, so echoing the config would let sndwnd Some(-1)/Some(0) make
        // the flow-control comparison `waitsnd() > 2 * sendwnd()` permanently
        // true and stall sending forever.
        unsafe { (*self.kcp).snd_wnd as i32 }
    }

    pub fn max_chunk_size(&self) -> usize {
        // https://github.com/skywind3000/kcp/blob/f4f3a89cc632647dabdcb146932d2afd5591e62e/ikcp.c#L512
        // https://github.com/skywind3000/kcp/issues/428
        const IKCP_WND_RCV: u32 = 128; // kcp uses IKCP_WND_RCV -1 as the max count of mss
        const MIN_CHUNK_SIZE: usize = 1024;
        let mss = unsafe { (*self.kcp).mss };
        let sndwnd = unsafe { (*self.kcp).snd_wnd };
        let rcvwnd = unsafe { (*self.kcp).rcv_wnd };
        let max_count = std::cmp::min(IKCP_WND_RCV - 1, std::cmp::min(sndwnd, rcvwnd));
        let truncate_size = (max_count as usize) * (mss as usize);
        truncate_size.max(MIN_CHUNK_SIZE)
    }

    fn apply_config(&mut self) -> Result<(), Error> {
        unsafe {
            let ret = ikcp_setmtu(self.kcp, self.config.mtu.unwrap_or(MTU_SIZE));
            if ret < 0 {
                return Err(anyhow::anyhow!("setmtu failed, return: {}", ret).into());
            }

            let ret = ikcp_wndsize(
                self.kcp,
                self.config.sndwnd.unwrap_or(-1),
                self.config.rcvwnd.unwrap_or(-1),
            );
            if ret < 0 {
                return Err(anyhow::anyhow!("wndsize failed, return: {}", ret).into());
            }

            let ret = ikcp_nodelay(
                self.kcp,
                self.config.nodelay.unwrap_or(-1),
                self.config.interval.unwrap_or(-1),
                self.config.resend.unwrap_or(-1),
                self.config.nc.unwrap_or(-1),
            );
            if ret < 0 {
                return Err(anyhow::anyhow!("nodelay failed, return: {}", ret).into());
            }

            if let Some(interval) = self.config.interval {
                if interval > 0 {
                    (*self.kcp).interval = interval as _;
                }
            }
        }

        Ok(())
    }
}

impl Drop for Kcp {
    fn drop(&mut self) {
        unsafe {
            ikcp_release(self.kcp);
            drop(Box::from_raw(self.output.as_ptr()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn kcp_flush_tracks_the_updater_clock() {
        let mut config = KcpConfig::new_turbo(1);
        config.interval = Some(10);
        let mut kcp = Kcp::new(config).unwrap();
        kcp.update();
        assert_eq!(kcp.next_update_delay_ms(), 10);
        tokio::time::advance(std::time::Duration::from_millis(9)).await;
        assert_eq!(kcp.next_update_delay_ms(), 1);
        tokio::time::advance(std::time::Duration::from_millis(1)).await;
        assert_eq!(kcp.next_update_delay_ms(), 0);
        kcp.update();
        assert_eq!(kcp.next_update_delay_ms(), 10);
    }

    #[test]
    fn reset_congestion_control_uses_builtin_algorithm() {
        let mut kcp = Kcp::new(KcpConfig::new(1)).unwrap();

        kcp.reset_congestion_control().unwrap();
    }

    #[test]
    fn sendwnd_reports_the_effective_window() {
        // ikcp_wndsize accepts non-positive values as "keep the default", so a
        // factory config of Some(-1)/Some(0) passes apply_config while KCP runs
        // on IKCP_WND_SND = 32. sendwnd() must report what KCP actually uses:
        // echoing the raw config made `waitsnd() > 2 * sendwnd()` permanently
        // true and stalled sending forever.
        for bad in [Some(-1), Some(0), None] {
            let mut config = KcpConfig::new_turbo(1);
            config.sndwnd = bad;
            let kcp = Kcp::new(config).expect("non-positive sndwnd is accepted");
            assert_eq!(kcp.sendwnd(), 32, "effective default for {bad:?}");
            assert!(
                kcp.waitsnd() <= 2 * kcp.sendwnd(),
                "flow control must be satisfiable on an idle conn ({bad:?})"
            );
        }

        let mut config = KcpConfig::new_turbo(1);
        config.sndwnd = Some(1024);
        assert_eq!(Kcp::new(config).unwrap().sendwnd(), 1024);

        // Extreme factory value: ikcp_wndsize accepts it, and the flow-control
        // comparison must still be satisfiable - `2 * sendwnd()` would wrap
        // negative (or panic under overflow checks) without saturation.
        let mut config = KcpConfig::new_turbo(1);
        config.sndwnd = Some(i32::MAX);
        let kcp = Kcp::new(config).unwrap();
        assert_eq!(kcp.sendwnd(), i32::MAX);
        assert!(kcp.waitsnd() <= kcp.sendwnd().saturating_mul(2));
    }
}
