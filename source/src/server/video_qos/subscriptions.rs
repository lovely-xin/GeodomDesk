//! Viewer preferences follow the connection. Congestion history, encoder state
//! and recording requests apply only to sources the viewer actually watches.
//! Lock order: service -> subscriptions -> one source. The capture loop only
//! locks its own source, and never holds that lock while calling a driver.
use super::{FeedbackStall, VideoQoS, MAX_FPS, MIN_FPS};
use crate::server::video_service::VideoFrameController;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

#[derive(Default)]
pub(in crate::server) struct Subscriptions {
    preferences: VideoQoS,
    routes: HashMap<i32, Vec<Weak<VideoFrameController>>>,
}

impl Subscriptions {
    pub(in crate::server) fn on_connection_open(&mut self, id: i32) {
        self.preferences.on_connection_open(id);
    }

    pub(in crate::server) fn on_connection_close(&mut self, id: i32) {
        self.preferences.on_connection_close(id);
        self.for_each(id, |qos| qos.unsubscribe(id));
        self.routes.remove(&id);
    }

    pub(in crate::server) fn subscribe(&mut self, id: i32, source: &Arc<VideoFrameController>) {
        let Some(viewer) = self.preferences.users.get(&id) else {
            return;
        };
        let routes = self.routes.entry(id).or_default();
        routes.retain(|route| route.strong_count() > 0);
        let weak = Arc::downgrade(source);
        if routes.iter().any(|other| other.ptr_eq(&weak)) {
            return;
        }
        routes.push(weak);
        let mut qos = source.qos.lock().unwrap();
        let previous = qos.latest_quality().ratio();
        let first = qos.users.is_empty();
        let mut viewer = viewer.clone();
        viewer.joined_at = Some(qos.now());
        qos.users.insert(id, viewer);
        qos.abr_config = self.preferences.abr_config;
        let target = qos.latest_quality().ratio();
        // Keep an existing source's congestion reduction when a viewer joins.
        qos.ratio = if first || qos.ratio >= previous {
            target
        } else {
            qos.ratio.min(target)
        };
        qos.adjust_fps();
    }

    pub(in crate::server) fn unsubscribe(&mut self, id: i32, source: &Arc<VideoFrameController>) {
        if let Some(routes) = self.routes.get_mut(&id) {
            routes
                .retain(|other| other.strong_count() > 0 && other.as_ptr() != Arc::as_ptr(source));
            if routes.is_empty() {
                self.routes.remove(&id);
            }
        }
        source.qos.lock().unwrap().unsubscribe(id);
    }

    fn sources(&self, id: i32) -> impl Iterator<Item = Arc<VideoFrameController>> + '_ {
        self.routes
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(Weak::upgrade)
    }

    fn for_each(&self, id: i32, mut f: impl FnMut(&mut VideoQoS)) {
        for source in self.sources(id) {
            f(&mut source.qos.lock().unwrap());
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(in crate::server) fn on_input(&self, id: i32) {
        if !self
            .preferences
            .users
            .get(&id)
            .is_some_and(|v| v.adaptive && !v.record)
        {
            return;
        }
        for source in self.sources(id) {
            source.signal_input();
        }
    }

    pub(in crate::server) fn bitrate(&self, id: i32) -> u32 {
        self.sources(id).fold(0u32, |sum, source| {
            sum.saturating_add(source.qos.lock().unwrap().bitrate())
        })
    }

    pub(in crate::server) fn user_network_delay(&self, id: i32, delay: u32) {
        self.for_each(id, |qos| qos.user_network_delay(id, delay));
    }

    pub(in crate::server) fn user_delay_response_elapsed(
        &self,
        id: i32,
        elapsed: u128,
        source: FeedbackStall,
    ) {
        self.for_each(id, |qos| {
            qos.user_delay_response_elapsed(id, elapsed, source)
        });
    }

    pub(in crate::server) fn user_record(&mut self, id: i32, record: bool) {
        self.preferences.user_record(id, record);
        self.for_each(id, |qos| qos.user_record(id, record));
    }

    pub(in crate::server) fn user_auto_adjust_fps(&mut self, id: i32, fps: u32) {
        self.preferences.user_auto_adjust_fps(id, fps);
        self.for_each(id, |qos| qos.user_auto_adjust_fps(id, fps));
    }

    pub(in crate::server) fn user_custom_fps(&mut self, id: i32, fps: u32, adaptive: bool) {
        if !(MIN_FPS..=MAX_FPS).contains(&fps) {
            return;
        }
        let update = |qos: &mut VideoQoS| {
            if let Some(viewer) = qos.users.get_mut(&id) {
                viewer.adaptive = adaptive;
            }
            qos.user_custom_fps(id, fps);
        };
        update(&mut self.preferences);
        self.for_each(id, update);
    }

    pub(in crate::server) fn user_image_quality(&mut self, id: i32, quality: i32) {
        self.preferences.user_image_quality(id, quality);
        // Keep the ordering of preferences even when a viewer changes screens.
        let Some(choice) = self.preferences.users.get(&id).and_then(|u| u.quality) else {
            return;
        };
        self.for_each(id, |qos| {
            if let Some(user) = qos.users.get_mut(&id) {
                user.quality = Some(choice);
                qos.ratio = choice.1.ratio();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_growth_checks_both_screens_and_respects_manual_limits() {
        let mut viewers = Subscriptions::default();
        let source = Arc::new(VideoFrameController::default());
        viewers.on_connection_open(3);
        viewers.subscribe(3, &source);
        viewers.user_custom_fps(3, 30, true);
        assert!(!source.qos.lock().unwrap().allow_input_wake());
        for _ in 0..3 {
            source.qos.lock().unwrap().advance_ms(1000);
            viewers.user_network_delay(3, 10);
        }
        assert!(source.qos.lock().unwrap().allow_input_wake());
        viewers.user_custom_fps(3, 120, true);
        for _ in 0..4 {
            viewers.user_network_delay(3, 11);
        }
        {
            let mut qos = source.qos.lock().unwrap();
            assert_eq!(qos.fps(), 120);
            assert_eq!(qos.spf().as_millis(), 16);
            qos.set_source_hz(Some(120));
            assert_eq!(qos.spf().as_millis(), 8);
            qos.set_source_hz(Some(30));
            assert_eq!(qos.spf().as_millis(), 33);
        }
        viewers.user_record(3, true);
        assert!(!source.qos.lock().unwrap().allow_input_wake());
        viewers.user_record(3, false);
        viewers.user_custom_fps(3, 12, false);
        let qos = source.qos.lock().unwrap();
        assert_eq!(qos.fps(), 12);
        assert!(!qos.allow_input_wake());
    }

    #[test]
    fn only_subscribed_sources_share_caps_recording_and_delay() {
        let mut viewers = Subscriptions::default();
        for id in [1, 2] {
            viewers.on_connection_open(id);
        }
        let a = Arc::new(VideoFrameController::default());
        let b = Arc::new(VideoFrameController::default());
        viewers.user_custom_fps(1, 60, true);
        viewers.user_custom_fps(2, 3, false);
        viewers.user_record(2, true);
        viewers.subscribe(1, &a);
        viewers.subscribe(2, &b);
        viewers.subscribe(2, &b);
        viewers.user_network_delay(2, 30);
        viewers.user_delay_response_elapsed(2, 4000, FeedbackStall::NativeProbe);
        assert_eq!(viewers.routes[&2].len(), 1);
        {
            let mut qos = a.qos.lock().unwrap();
            assert_eq!(qos.highest_fps(), 60);
            assert!(!qos.record());
            assert!(qos.users[&1].delay.fps.is_none());
            qos.new_display("screen".into());
            qos.store_bitrate("screen", 1200);
        }
        assert_eq!(viewers.bitrate(2), 0);
        viewers.subscribe(2, &a);
        assert_eq!(viewers.bitrate(2), 1200);
        assert_eq!(a.qos.lock().unwrap().fps(), 3);
        assert!(a.qos.lock().unwrap().record());
        viewers.unsubscribe(2, &a);
        assert_eq!(a.qos.lock().unwrap().highest_fps(), 60);
        assert!(!a.qos.lock().unwrap().record());
        assert!(b.qos.lock().unwrap().record());
        viewers.on_connection_close(1);
        assert!(a.qos.lock().unwrap().users.is_empty());
        viewers.subscribe(2, &a);
        assert_eq!(viewers.bitrate(2), 1200);
        drop(b);
        viewers.on_connection_close(2);
        assert!(viewers.routes.is_empty());
        assert!(a.qos.lock().unwrap().users.is_empty());
    }
}
