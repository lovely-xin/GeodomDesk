use super::*;
use std::{
    ops::{Deref, DerefMut},
    thread::{self, JoinHandle},
    time,
};

pub trait Service: Send + Sync {
    fn name(&self) -> String;
    fn on_subscribe(&self, sub: ConnInner);
    fn on_unsubscribe(&self, id: i32);
    fn is_subed(&self, id: i32) -> bool;
    fn request_screenshot(&self, id: i32, sid: &str, tx: &Sender) -> bool;
    fn join(&self);
    fn get_option(&self, opt: &str) -> Option<String>;
    fn set_option(&self, opt: &str, val: &str) -> Option<String>;
    fn ok(&self) -> bool;
}

pub trait Subscriber: Default + Send + Sync + 'static {
    fn id(&self) -> i32;
    fn send(&mut self, msg: Arc<Message>);
}

#[derive(Default)]
pub struct ServiceInner<T: Subscriber + From<ConnInner>> {
    name: String,
    handle: Option<JoinHandle<()>>,
    subscribes: HashMap<i32, T>,
    new_subscribes: HashMap<i32, T>,
    video: std::sync::OnceLock<Arc<super::video_service::VideoFrameController>>,
    active: bool,
    need_snapshot: bool,
    options: HashMap<String, String>,
}

pub trait Reset {
    fn reset(&mut self);
    fn init(&mut self) {}
}

pub struct ServiceTmpl<T: Subscriber + From<ConnInner>>(Arc<RwLock<ServiceInner<T>>>);
pub type GenericService = ServiceTmpl<ConnInner>;
pub const HIBERNATE_TIMEOUT: u64 = 30;
pub const MAX_ERROR_TIMEOUT: u64 = 1_000;
pub const SERVICE_OPTION_VALUE_TRUE: &str = "1";
pub const SERVICE_OPTION_VALUE_FALSE: &str = "0";

#[derive(Clone)]
pub struct EmptyExtraFieldService {
    pub sp: GenericService,
}

impl Deref for EmptyExtraFieldService {
    type Target = ServiceTmpl<ConnInner>;

    fn deref(&self) -> &Self::Target {
        &self.sp
    }
}

impl DerefMut for EmptyExtraFieldService {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sp
    }
}

impl EmptyExtraFieldService {
    pub fn new(name: String, need_snapshot: bool) -> Self {
        Self {
            sp: GenericService::new(name, need_snapshot),
        }
    }
}

impl<T: Subscriber + From<ConnInner>> ServiceInner<T> {
    fn deliver_snapshot(&mut self, msg: Arc<Message>) {
        for (id, mut subscriber) in self.new_subscribes.drain() {
            subscriber.send(msg.clone());
            self.subscribes.insert(id, subscriber);
        }
    }

    fn swap_new_subscribes(&mut self) {
        for (_, s) in self.new_subscribes.drain() {
            self.subscribes.insert(s.id(), s);
        }
        debug_assert!(self.new_subscribes.is_empty());
    }

    #[inline]
    fn has_subscribes(&self) -> bool {
        self.subscribes.len() > 0 || self.new_subscribes.len() > 0
    }
}

impl<T: Subscriber + From<ConnInner>> Service for ServiceTmpl<T> {
    #[inline]
    fn name(&self) -> String {
        self.0.read().unwrap().name.clone()
    }

    fn is_subed(&self, id: i32) -> bool {
        let lock = self.0.read().unwrap();
        lock.subscribes.contains_key(&id) || lock.new_subscribes.contains_key(&id)
    }

    fn request_screenshot(&self, id: i32, sid: &str, tx: &Sender) -> bool {
        let lock = self.0.read().unwrap();
        (lock.subscribes.contains_key(&id) || lock.new_subscribes.contains_key(&id))
            && lock
                .video
                .get()
                .is_some_and(|source| source.request_screenshot(id, sid, tx))
    }

    fn on_subscribe(&self, sub: ConnInner) {
        let mut lock = self.0.write().unwrap();
        if lock.subscribes.contains_key(&sub.id()) {
            return;
        }
        if let Some(source) = lock.video.get() {
            super::video_service::VIDEO_QOS
                .lock()
                .unwrap()
                .subscribe(sub.id(), source);
        }
        if lock.need_snapshot {
            lock.new_subscribes.insert(sub.id(), sub.into());
        } else {
            lock.subscribes.insert(sub.id(), sub.into());
        }
    }

    fn on_unsubscribe(&self, id: i32) {
        let mut lock = self.0.write().unwrap();
        if lock.subscribes.remove(&id).is_none() && lock.new_subscribes.remove(&id).is_none() {
            return;
        }
        if let Some(controller) = lock.video.get() {
            controller.acknowledge(id, None);
            controller.cancel_screenshot(id);
            super::video_service::VIDEO_QOS
                .lock()
                .unwrap()
                .unsubscribe(id, controller);
        }
    }

    fn join(&self) {
        self.0.write().unwrap().active = false;
        let handle = self.0.write().unwrap().handle.take();
        if let Some(handle) = handle {
            if let Err(e) = handle.join() {
                log::error!("Failed to join thread for service {}, {:?}", self.name(), e);
            }
        }
    }

    fn get_option(&self, opt: &str) -> Option<String> {
        self.0.read().unwrap().options.get(opt).cloned()
    }

    fn set_option(&self, opt: &str, val: &str) -> Option<String> {
        self.0
            .write()
            .unwrap()
            .options
            .insert(opt.to_string(), val.to_string())
    }

    #[inline]
    fn ok(&self) -> bool {
        let lock = self.0.read().unwrap();
        lock.active && lock.has_subscribes()
    }
}

impl<T: Subscriber + From<ConnInner>> Clone for ServiceTmpl<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl ServiceTmpl<ConnInner> {
    // Publish a capture format and admit the corresponding subscribers in one
    // critical section. A concurrent join must still get its format first.
    pub(super) fn send_format(&self, format: &Arc<Message>, restart: bool) {
        if !restart && self.0.read().unwrap().new_subscribes.is_empty() {
            return;
        }
        let mut state = self.0.write().unwrap();
        if restart {
            for subscriber in state.subscribes.values_mut() {
                subscriber.send(format.clone());
            }
        }
        state.deliver_snapshot(format.clone());
    }

    pub(super) fn frame_controller(&self) -> Arc<super::video_service::VideoFrameController> {
        self.0
            .read()
            .unwrap()
            .video
            .get_or_init(Default::default)
            .clone()
    }

    // A late viewer needs a fresh encoder even if capture keeps returning
    // WouldBlock. Check this together with the normal service liveness test.
    pub(super) fn can_capture_video(&self, first_frame: bool) -> bool {
        let lock = self.0.read().unwrap();
        lock.active && lock.has_subscribes() && (first_frame || lock.new_subscribes.is_empty())
    }

    // Admit the whole waiting group only at the first encoder input. A join
    // racing with a delta frame or a static refinement waits for the next stream.
    pub(super) fn begin_video_stream(&self) {
        self.0.write().unwrap().swap_new_subscribes();
    }

    // Only inspect the subscribers that received this stream's first frame.
    // A pending join still needs its own snapshot. Dropping a subscription also
    // drops its unconsumed hint, even if the same display is reused later.
    pub(super) fn take_display_switch(&self) -> bool {
        let mut switched = false;
        for subscriber in self.0.write().unwrap().subscribes.values_mut() {
            switched |= std::mem::take(&mut subscriber.display_switch);
        }
        switched
    }

    pub(super) fn page_viewer(&self) -> Option<crate::av1_page::Permit> {
        let lock = self.0.read().unwrap();
        if lock.subscribes.len() != 1 || !lock.new_subscribes.is_empty() {
            return None;
        }
        lock.subscribes.values().next()?.av1_page.as_ref()
            .filter(|permit| permit.available()).cloned()
    }

    pub(super) fn send_video_frame(&self, msg: impl Into<Arc<Message>>) -> bool {
        self.send_checked(msg.into(), None)
    }

    pub(super) fn send_checked(
        &self,
        msg: Arc<Message>,
        permit: Option<crate::av1_page::Permit>,
    ) -> bool {
        let lock = self.0.read().unwrap();
        if lock.subscribes.is_empty() {
            return false;
        }
        let controller = lock.video.get_or_init(Default::default);
        if let Some(permit) = permit {
            // A viewer might have joined or reconnected during compression.
            let owner = lock.subscribes.values().next().and_then(|c| c.av1_page.as_ref());
            if !msg.video_frame().has_av1_page()
                || !crate::av1_page::eligible(
                    lock.subscribes.len(),
                    !lock.new_subscribes.is_empty(),
                    controller.page_recording(),
                    controller.ready_for_refinement(),
                )
                || !permit.take(owner)
            {
                return false;
            }
        } else if msg.video_frame().has_av1_page() {
            return false;
        }
        let (batch, paused) = controller.begin_frame(lock.subscribes.keys().copied(), &msg);
        for (&id, subscriber) in &lock.subscribes {
            if paused.contains(&id) {
                continue;
            }
            subscriber.send_video(msg.clone(), Some(controller.receipt(batch, id)));
        }
        paused.len() < lock.subscribes.len()
    }
}

impl<T: Subscriber + From<ConnInner>> ServiceTmpl<T> {
    pub fn new(name: String, need_snapshot: bool) -> Self {
        Self(Arc::new(RwLock::new(ServiceInner::<T> {
            name,
            active: true,
            need_snapshot,
            ..Default::default()
        })))
    }

    #[inline]
    pub fn is_option_true(&self, opt: &str) -> bool {
        self.get_option(opt)
            .map_or(false, |v| v == SERVICE_OPTION_VALUE_TRUE)
    }

    #[inline]
    pub fn set_option_bool(&self, opt: &str, val: bool) {
        if val {
            self.set_option(opt, SERVICE_OPTION_VALUE_TRUE);
        } else {
            self.set_option(opt, SERVICE_OPTION_VALUE_FALSE);
        }
    }

    #[inline]
    pub fn has_subscribes(&self) -> bool {
        self.0.read().unwrap().has_subscribes()
    }

    // Sending and admitting viewers must be atomic. A join after delivery
    // waits for its own initial cursor, even on an entirely static screen.
    pub(super) fn send_snapshot(&self, make: impl FnOnce() -> Arc<Message>) {
        if self.0.read().unwrap().new_subscribes.is_empty() {
            return;
        }
        let snapshot = make();
        self.0.write().unwrap().deliver_snapshot(snapshot);
    }

    pub(super) fn admit_display_viewers(&self) -> bool {
        if self.0.read().unwrap().new_subscribes.is_empty() {
            return false;
        }
        let mut state = self.0.write().unwrap();
        let resend = !state.subscribes.is_empty() && !state.new_subscribes.is_empty();
        state.swap_new_subscribes();
        resend
    }

    #[inline]
    pub fn send(&self, msg: Message) {
        self.send_shared(Arc::new(msg));
    }

    pub fn send_to(&self, msg: Message, id: i32) {
        if let Some(s) = self.0.write().unwrap().subscribes.get_mut(&id) {
            s.send(Arc::new(msg));
        }
    }

    pub fn send_to_others(&self, msg: Message, id: i32) {
        let msg = Arc::new(msg);
        let mut lock = self.0.write().unwrap();
        for (sid, s) in lock.subscribes.iter_mut() {
            if *sid != id {
                s.send(msg.clone());
            }
        }
    }

    pub fn send_shared(&self, msg: Arc<Message>) {
        let mut lock = self.0.write().unwrap();
        for s in lock.subscribes.values_mut() {
            s.send(msg.clone());
        }
    }

    pub fn send_without(&self, msg: Message, sub: i32) {
        let mut lock = self.0.write().unwrap();
        let msg = Arc::new(msg);
        for s in lock.subscribes.values_mut() {
            if sub != s.id() {
                s.send(msg.clone());
            }
        }
    }

    pub fn repeat<S, F, Svc>(svc: &Svc, interval_ms: u64, callback: F)
    where
        F: 'static + FnMut(Svc, &mut S) -> ResultType<()> + Send,
        S: 'static + Default + Reset,
        Svc: 'static + Clone + Send + DerefMut<Target = ServiceTmpl<T>>,
    {
        let interval = time::Duration::from_millis(interval_ms);
        let mut callback = callback;
        let sp = svc.clone();
        let thread = thread::spawn(move || {
            let mut state = S::default();
            let mut may_reset = false;
            while sp.active() {
                let now = time::Instant::now();
                if sp.has_subscribes() {
                    if !may_reset {
                        may_reset = true;
                        state.init();
                    }
                    if let Err(err) = callback(sp.clone(), &mut state) {
                        log::error!("Error of {} service: {}", sp.name(), err);
                        thread::sleep(time::Duration::from_millis(MAX_ERROR_TIMEOUT));
                        #[cfg(windows)]
                        crate::platform::windows::try_change_desktop();
                    }
                } else if may_reset {
                    state.reset();
                    may_reset = false;
                }
                let elapsed = now.elapsed();
                if elapsed < interval {
                    thread::sleep(interval - elapsed);
                }
            }
            log::info!("Service {} exit", sp.name());
        });
        svc.0.write().unwrap().handle = Some(thread);
    }

    pub fn run<F, Svc>(svc: &Svc, callback: F)
    where
        F: 'static + FnMut(Svc) -> ResultType<()> + Send,
        Svc: 'static + Clone + Send + DerefMut<Target = ServiceTmpl<T>>,
    {
        let sp = svc.clone();
        let mut callback = callback;
        let thread = thread::spawn(move || {
            let mut error_timeout = HIBERNATE_TIMEOUT;
            while sp.active() {
                if sp.has_subscribes() {
                    log::debug!("Enter {} service inner loop", sp.name());
                    let tm = time::Instant::now();
                    if let Err(err) = callback(sp.clone()) {
                        log::error!("Error of {} service: {}", sp.name(), err);
                        if tm.elapsed() > time::Duration::from_millis(MAX_ERROR_TIMEOUT) {
                            error_timeout = HIBERNATE_TIMEOUT;
                        } else {
                            error_timeout *= 2;
                        }
                        if error_timeout > MAX_ERROR_TIMEOUT {
                            error_timeout = MAX_ERROR_TIMEOUT;
                        }
                        thread::sleep(time::Duration::from_millis(error_timeout));
                        #[cfg(windows)]
                        crate::platform::windows::try_change_desktop();
                    } else {
                        log::debug!("Exit {} service inner loop", sp.name());
                    }
                }
                thread::sleep(time::Duration::from_millis(HIBERNATE_TIMEOUT));
            }
            log::info!("Service {} exit", sp.name());
        });
        svc.0.write().unwrap().handle = Some(thread);
    }

    #[inline]
    pub fn active(&self) -> bool {
        self.0.read().unwrap().active
    }
}

#[cfg(test)]
#[test]
fn pending_viewers_receive_their_snapshot_before_live_updates() {
    let service = GenericService::new("snapshot".into(), true);
    let (tx1, mut first) = hbb_common::tokio::sync::mpsc::unbounded_channel();
    let (tx2, mut second) = hbb_common::tokio::sync::mpsc::unbounded_channel();
    let snapshot = Arc::new(Message::new());
    service.on_subscribe(ConnInner::new(1, Some(tx1), None));
    service.send_snapshot(|| snapshot.clone());
    service.on_subscribe(ConnInner::new(2, Some(tx2), None));
    service.send(Message::new());
    assert!(second.try_recv().is_err());
    service.send_snapshot(|| snapshot.clone());
    service.send_snapshot(|| panic!("no pending viewers"));
    assert!(Arc::ptr_eq(&first.try_recv().unwrap().1, &snapshot));
    assert!(Arc::ptr_eq(&second.try_recv().unwrap().1, &snapshot));
    assert!(!Arc::ptr_eq(&first.try_recv().unwrap().1, &snapshot));
    assert!(first.try_recv().is_err());
    assert!(second.try_recv().is_err());
}
