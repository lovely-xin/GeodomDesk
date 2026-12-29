use super::{config, probe_nat_type, test_ipv6_sync, Config, NatType};
use hbb_common::{
    log,
    tokio::{
        self,
        sync::{watch, Notify},
        time::{sleep, Duration},
    },
};
use std::sync::Mutex;

fn direct_allowed() -> bool {
    Config::get_socks().is_none() && !config::use_ws()
}

pub struct CheckTestNatType {
    is_direct: bool,
}

impl CheckTestNatType {
    pub fn new() -> Self {
        Self {
            is_direct: direct_allowed(),
        }
    }
}

impl Drop for CheckTestNatType {
    fn drop(&mut self) {
        if self.is_direct != direct_allowed() {
            refresh_nat_type();
        }
    }
}

static ACTIVE: Mutex<Option<watch::Sender<bool>>> = Mutex::new(None);
static REGISTERED: Notify = Notify::const_new();

pub fn test_nat_type() {
    start(false);
}

pub(crate) fn refresh_nat_type() {
    start(true);
}

pub(crate) fn registration_restored() {
    // Wake only a sleeping retry. A successful test leaves no background task.
    REGISTERED.notify_waiters();
}

fn start(changed: bool) {
    let mut active = ACTIVE.lock().unwrap();
    let Some(mut refresh) = request(&mut active, changed) else {
        return;
    };
    std::thread::spawn(move || loop {
        let changed = *refresh.borrow_and_update();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        if !super::is_server_running() {
            crate::ipc::get_socks_ws();
        }
        let Some(result) = test_current_network(&mut refresh, changed) else {
            continue;
        };

        // Finish under the same lock as request, so a last-minute change either
        // invalidates this result or starts its own worker after publication.
        let mut active = ACTIVE.lock().unwrap();
        if matches!(refresh.has_changed(), Ok(true)) {
            continue;
        }
        Config::set_nat_type(result as i32);
        *active = None;
        break;
    });
}

fn request(
    active: &mut Option<watch::Sender<bool>>,
    changed: bool,
) -> Option<watch::Receiver<bool>> {
    if let Some(worker) = active {
        if !worker.is_closed() && (!changed || worker.send(true).is_ok()) {
            return None;
        }
    }
    let (tx, rx) = watch::channel(changed);
    *active = Some(tx);
    Some(rx)
}

#[tokio::main(flavor = "current_thread")]
async fn test_current_network(
    refresh: &mut watch::Receiver<bool>,
    changed: bool,
) -> Option<NatType> {
    tokio::select! {
        biased;
        _ = refresh.changed() => None,
        result = observe(changed) => Some(result),
    }
}

async fn observe(changed: bool) -> NatType {
    if !direct_allowed() {
        return NatType::SYMMETRIC;
    }
    if changed {
        // A proxy forces SYMMETRIC. Do not let that cached value force relay
        // while a newly direct interface is waiting for its first response.
        Config::set_nat_type(NatType::UNKNOWN_NAT as i32);
    }
    if crate::client::native_udp_allowed() {
        test_ipv6_sync();
    }
    let mut delay = 0u64;
    loop {
        // A registration reply can arrive before this probe reports its failure.
        let registered = REGISTERED.notified();
        match probe_nat_type().await {
            Ok(Some(result)) => return result,
            Ok(None) => {}
            Err(err) if delay == 0 => log::warn!("NAT test failed; retrying: {err}"),
            Err(err) => log::debug!("NAT retry failed: {err}"),
        }
        delay = wait_for_retry(registered, delay).await;
        if !direct_allowed() {
            return NatType::SYMMETRIC;
        }
    }
}

async fn wait_for_retry(registered: impl std::future::Future<Output = ()>, previous: u64) -> u64 {
    let seconds = (previous * 2 + 1).min(300);
    tokio::select! {
        _ = registered => 0,
        _ = sleep(Duration::from_secs(seconds)) => seconds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_starts_but_supersedes_an_old_network() {
        let mut active = None;
        let mut worker = request(&mut active, false).unwrap();
        assert!(request(&mut active, false).is_none());
        assert!(!worker.has_changed().unwrap());
        for _ in 0..3 {
            assert!(request(&mut active, true).is_none());
        }
        assert!(test_current_network(&mut worker, false).is_none());
        assert!(*worker.borrow_and_update());
        assert!(!worker.has_changed().unwrap());
        drop(worker);
        assert!(request(&mut active, true).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn registration_interrupts_backoff_without_preloading_future_retries() {
        let online = Notify::new();
        let mut delay = 0;
        for expected in [1, 3, 7, 15, 31, 63, 127, 255, 300, 300] {
            delay = wait_for_retry(online.notified(), delay).await;
            assert_eq!(delay, expected);
        }
        let during_probe = online.notified();
        online.notify_waiters();
        assert_eq!(wait_for_retry(during_probe, delay).await, 0);

        let retry = wait_for_retry(online.notified(), delay);
        tokio::pin!(retry);
        tokio::select! {
            biased;
            _ = &mut retry => panic!("retry did not wait"),
            _ = std::future::ready(()) => {}
        }
        online.notify_waiters();
        assert_eq!(retry.await, 0);
        online.notify_waiters();
        assert_eq!(wait_for_retry(online.notified(), 0).await, 1);
    }
}
