//! Display changes and capture subscriptions for one connection.
use super::*;

/// A request can have multiple populated fields. Choose the effective list
/// before creating services. In particular, "sub" keeps existing subscriptions
/// in its list without starting any new sources.
struct CapturePlan {
    displays: Vec<usize>,
    include: bool,
    exclude: bool,
}

impl CapturePlan {
    fn new(request: &CaptureDisplays, source: VideoSource, count: usize) -> Option<Self> {
        let (ids, include, exclude) = if !request.add.is_empty() {
            (&request.add, true, false)
        } else if !request.sub.is_empty() {
            (&request.sub, false, true)
        } else {
            (&request.set, true, true)
        };
        let displays: Vec<_> = ids
            .iter()
            .map(|&id| id as usize)
            .filter(|&id| id < count)
            .collect();
        if ids.len() != displays.len() {
            log::warn!(
                "Ignore {} invalid {:?} indices, available source count: {}",
                ids.len() - displays.len(),
                source,
                count
            );
            // An explicit empty set clears all subscriptions. An entirely
            // invalid list must never turn into that operation.
            if displays.is_empty() {
                return None;
            }
        }
        Some(Self {
            displays,
            include,
            exclude,
        })
    }

    fn services_to_ensure(&self) -> &[usize] {
        if self.include {
            &self.displays
        } else {
            &[]
        }
    }
}

impl Connection<'_> {
    pub(super) fn refresh_video_display(&self, display: Option<usize>) {
        video_service::refresh();
        self.server.upgrade().map(|s| {
            s.read().unwrap().set_video_service_opt(
                display.map(|d| (self.video_source(), d)),
                video_service::OPTION_REFRESH,
                crate::server::service::SERVICE_OPTION_VALUE_TRUE,
            );
        });
    }

    pub(super) async fn handle_switch_display(&mut self, s: SwitchDisplay) {
        let display_idx = s.display as usize;
        if self.display_idx != display_idx {
            if let Some(server) = self.server.upgrade() {
                if !self.switch_display_to(display_idx, server.clone()) {
                    return;
                }

                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                if !self.view_camera && s.width != 0 && s.height != 0 {
                    self.change_resolution(
                        None,
                        &Resolution {
                            width: s.width,
                            height: s.height,
                            ..Default::default()
                        },
                    );
                }
            }

            // Send display changed message.
            // 1. For compatibility with old versions ( < 1.2.4 ).
            // 2. Sciter version.
            // 3. Update `SupportedResolutions`.
            if let Some(msg_out) =
                video_service::make_display_changed_msg(self.display_idx, None, self.video_source())
            {
                self.send(msg_out).await;
            }
        }
    }

    fn video_source_count(video_source: VideoSource) -> usize {
        match video_source {
            VideoSource::Monitor => display_service::get_sync_displays().len(),
            VideoSource::Camera => camera::Cameras::get_sync_cameras().len(),
        }
    }

    pub(super) fn video_source(&self) -> VideoSource {
        if self.view_camera {
            VideoSource::Camera
        } else {
            VideoSource::Monitor
        }
    }

    fn switch_display_to(&mut self, display_idx: usize, server: Arc<RwLock<Server>>) -> bool {
        let source_count = Self::video_source_count(self.video_source());
        if display_idx >= source_count {
            // Do not remap an explicit switch: its resolution belongs to the requested source.
            log::warn!(
                "Ignore switch to invalid {:?} index {}, available source count: {}",
                self.video_source(),
                display_idx,
                source_count
            );
            return false;
        }

        let new_service_name = video_service::get_service_name(self.video_source(), display_idx);
        let old_service_name =
            video_service::get_service_name(self.video_source(), self.display_idx);
        let mut lock = server.write().unwrap();
        if !lock.contains(&new_service_name) {
            lock.add_service(Box::new(video_service::new(
                self.video_source(),
                display_idx,
            )));
        }
        // For versions greater than 1.2.4, a `CaptureDisplays` message will be sent immediately.
        // Unnecessary capturers will be removed then.
        if !crate::common::is_support_multi_ui_session(&self.lr.version) {
            lock.subscribe(&old_service_name, self.inner.clone(), false);
        }
        lock.subscribe(&new_service_name, self.inner.for_display_switch(), true);
        self.display_idx = display_idx;
        true
    }

    pub(super) fn capture_displays(&mut self, request: &CaptureDisplays) {
        let source = self.video_source();
        let Some(plan) = CapturePlan::new(request, source, Self::video_source_count(source)) else {
            return;
        };
        if let Some(server) = self.server.upgrade() {
            let mut lock = server.write().unwrap();
            for &display in plan.services_to_ensure() {
                let name = video_service::get_service_name(source, display);
                if !lock.contains(&name) {
                    lock.add_service(Box::new(video_service::new(source, display)));
                }
            }
            lock.capture_displays(
                self.inner.for_display_switch(),
                source,
                &plan.displays,
                plan.include,
                plan.exclude,
            );
            if plan.exclude {
                self.video_receipts
                    .retain_displays(|d| plan.displays.contains(&d));
            }
            self.multi_ui_session = lock.get_subbed_displays_count(self.inner.id()) > 1;
            if self.follow_remote_window {
                lock.subscribe(
                    NAME_WINDOW_FOCUS,
                    self.inner.clone(),
                    !self.multi_ui_session,
                );
            }
            drop(lock);
        }
    }

    #[cfg(windows)]
    pub(super) async fn toggle_virtual_display(&mut self, t: ToggleVirtualDisplay) {
        let on = t.on;
        let slot = t.display;
        let error = if on && !virtual_display_manager::is_virtual_display_supported() {
            Some("idd_not_support_under_win10_2004_tip".to_owned())
        } else {
            let result = if !self.is_authed_remote_conn() || !self.peer_keyboard_enabled() {
                Err(hbb_common::anyhow::anyhow!("No permission"))
            } else if self.privacy_preparation.is_some() || privacy_mode::is_in_privacy_mode() {
                Err(hbb_common::anyhow::anyhow!("Privacy mode is active."))
            } else {
                hbb_common::tokio::task::spawn_blocking(move || {
                    virtual_display_manager::toggle_monitor(slot, on)
                })
                .await
                .unwrap_or_else(|e| Err(e.into()))
            };
            result.err().map(|e| {
                let prefix = if on {
                    "Failed to plug in virtual display"
                } else {
                    "Failed to plug out virtual displays"
                };
                log::error!("{prefix} {slot}: {e}");
                format!("{prefix}: {e}")
            })
        };
        if error.is_none() {
            display_service::request_display_sync();
        }
        if let Some(reply) = virtual_display_reply(&t, error) {
            self.send(reply).await;
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(super) fn change_resolution(&mut self, d: Option<usize>, r: &Resolution) {
        if self.is_authed_remote_conn()
            && self.peer_keyboard_enabled()
            && r.width > 0
            && r.height > 0
        {
            if let Ok(displays) = display_service::try_get_displays() {
                let display_idx = d.unwrap_or(self.display_idx);
                if let Some(display) = displays.get(display_idx) {
                    let name = display.name();
                    #[cfg(windows)]
                    if let Some(_ok) =
                        virtual_display_manager::rustdesk_idd::change_resolution_if_is_virtual_display(
                            &name,
                            r.width as _,
                            r.height as _,
                        )
                    {
                        return;
                    }
                    if let Err(e) =
                        display_service::set_remote_resolution(&name, r, self.inner.id())
                    {
                        log::error!(
                            "Failed to change resolution '{}' to ({},{}): {:?}",
                            &name,
                            r.width,
                            r.height,
                            e
                        );
                    }
                }
            }
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(super) async fn handle_cursor_switch_display(&mut self, pos: CursorPosition) {
        if self.multi_ui_session {
            return;
        }
        let displays = display_service::get_sync_displays();
        let d_index = displays.iter().position(|d| {
            let scale = d.scale;
            pos.x >= d.x
                && pos.y >= d.y
                && (pos.x - d.x) as f64 * scale < d.width as f64
                && (pos.y - d.y) as f64 * scale < d.height as f64
        });
        if let Some(d_index) = d_index {
            if self.display_idx != d_index {
                let mut misc = Misc::new();
                misc.set_follow_current_display(d_index as i32);
                let mut msg_out = Message::new();
                msg_out.set_misc(misc);
                self.send(msg_out).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_effective_capture_list_can_start_sources() {
        let mut request = CaptureDisplays {
            add: vec![1, -1],
            sub: vec![2],
            set: vec![0, 3],
            ..Default::default()
        };
        let add = CapturePlan::new(&request, VideoSource::Monitor, 4).unwrap();
        assert_eq!(add.services_to_ensure(), [1]);
        assert!(!add.exclude);

        request.add.clear();
        let keep = CapturePlan::new(&request, VideoSource::Monitor, 4).unwrap();
        assert!(keep.services_to_ensure().is_empty());
        assert_eq!(keep.displays, [2]);
        assert!(keep.exclude);

        request.sub.clear();
        let set = CapturePlan::new(&request, VideoSource::Monitor, 4).unwrap();
        assert_eq!(set.services_to_ensure(), [0, 3]);
        assert!(set.exclude);
    }

    #[test]
    fn invalid_requests_do_not_clear_or_fall_through() {
        let mut request = CaptureDisplays {
            add: vec![2],
            sub: vec![-1],
            set: vec![0],
            ..Default::default()
        };
        assert!(CapturePlan::new(&request, VideoSource::Camera, 2).is_none());
        request.add.clear();
        assert!(CapturePlan::new(&request, VideoSource::Camera, 2).is_none());
        request.sub.clear();
        assert!(CapturePlan::new(&request, VideoSource::Camera, 0).is_none());
        request.set.clear();
        let clear = CapturePlan::new(&request, VideoSource::Camera, 0).unwrap();
        assert!(clear.exclude && clear.displays.is_empty());
    }
}
