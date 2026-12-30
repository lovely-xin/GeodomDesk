use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use serde_json::Value;

// Amyuni reports a count (one zero per monitor). Numbered drivers report slots 1..=4.
const MAX: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Driver {
    Amyuni,
    Numbered,
}

impl Driver {
    fn from_id(id: &str) -> Option<Self> {
        match id {
            "amyuni_idd" => Some(Self::Amyuni),
            "rustdesk_idd" => Some(Self::Numbered),
            _ => None,
        }
    }

    fn accepts(self, index: i32) -> bool {
        match self {
            Self::Amyuni => index == 0,
            Self::Numbered => (1..=MAX as i32).contains(&index),
        }
    }

    fn slots(self, indices: impl IntoIterator<Item = i32>) -> Vec<i32> {
        let mut slots = Vec::new();
        for index in indices {
            if self.accepts(index) && (index == 0 || !slots.contains(&index)) {
                slots.push(index);
                if slots.len() == MAX {
                    break;
                }
            }
        }
        slots
    }

    fn attached(self, additions: &HashMap<String, Value>) -> Option<Vec<i32>> {
        let id = additions.get("idd_impl");
        if let Some(id) = id {
            if Self::from_id(id.as_str()?) != Some(self) {
                return None;
            }
        }
        // A supported driver omits its count/list at zero. An unrelated update isn't a snapshot.
        match self {
            Self::Amyuni => match additions.get("amyuni_virtual_displays") {
                Some(n) => Some(vec![0; n.as_u64()?.min(MAX as u64) as usize]),
                None => id.map(|_| Vec::new()),
            },
            Self::Numbered => match additions.get("rustdesk_virtual_displays") {
                Some(indices) => Some(
                    self.slots(
                        indices
                            .as_array()?
                            .iter()
                            .filter_map(|v| i32::try_from(v.as_u64()?).ok()),
                    ),
                ),
                None => id.map(|_| Vec::new()),
            },
        }
    }
}

pub(super) enum Event {
    Restore,
    Toggle(i32, bool),
    Report(Vec<i32>),
    AddFailed { temporary: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Send(i32),
    HideRestoreError,
}

struct Add {
    index: i32,
    restore: bool,
}

pub(super) struct Displays {
    driver: Driver,
    attached: Vec<i32>,
    // Legacy errors have no request ID. Only the first addition is on the wire.
    pending: Vec<Add>,
    sent: Instant,
}

fn remove(slots: &mut Vec<i32>, index: i32) {
    if let Some(i) = slots.iter().position(|&slot| slot == index) {
        slots.remove(i);
    }
}

impl Displays {
    pub(super) fn from_peer(platform: &str, additions: &HashMap<String, Value>) -> Option<Self> {
        if platform != "Windows" || !additions.get("is_installed")?.as_bool()? {
            return None;
        }
        let driver = Driver::from_id(additions.get("idd_impl")?.as_str()?)?;
        Some(Self {
            driver,
            attached: driver.attached(additions)?,
            pending: Vec::new(),
            sent: Instant::now(),
        })
    }

    pub(super) fn report(&self, additions: &str) -> Option<Event> {
        let values = serde_json::from_str(additions).ok()?;
        self.driver.attached(&values).map(Event::Report)
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn cancel(&mut self) {
        self.pending.clear();
    }

    fn next(&mut self) -> Action {
        let Some(add) = self.pending.first() else {
            return Action::None;
        };
        self.sent = Instant::now();
        Action::Send(add.index)
    }

    pub(super) fn apply(&mut self, event: Event, preference: &str) -> (Action, Option<String>) {
        // Some legacy drivers return neither an error nor a display update. Allow a
        // later explicit attempt without resending an unconfirmed request on a timer.
        if matches!(event, Event::Toggle(..)) && self.sent.elapsed() >= Duration::from_secs(30) {
            self.cancel();
        }
        let mut saved = self
            .driver
            .slots(preference.split(',').filter_map(|s| s.parse().ok()));
        let before = saved.clone();
        let action = match event {
            Event::Restore if self.pending.is_empty() => {
                for &index in &self.attached {
                    remove(&mut saved, index);
                }
                self.pending = saved
                    .into_iter()
                    .map(|index| Add {
                        index,
                        restore: true,
                    })
                    .collect();
                return (self.next(), None);
            }
            Event::Toggle(index, true) if self.driver.accepts(index) => {
                if self.attached.len() + self.pending.len() >= MAX
                    || (index != 0
                        && (self.attached.contains(&index)
                            || self.pending.iter().any(|p| p.index == index)))
                {
                    return (Action::None, None);
                }
                self.pending.push(Add {
                    index,
                    restore: false,
                });
                if self.pending.len() == 1 {
                    self.next()
                } else {
                    Action::None
                }
            }
            Event::Toggle(-1, false) => {
                self.cancel();
                return (Action::Send(-1), (!preference.is_empty()).then(String::new));
            }
            Event::Toggle(index, false) if self.driver.accepts(index) => {
                // A minus cancels the latest unconfirmed plus before a saved Amyuni display.
                let pending = self.pending.iter().rposition(|p| p.index == index);
                if pending.is_none() || pending.is_some_and(|i| self.pending[i].restore) {
                    remove(&mut saved, index);
                }
                match pending {
                    Some(0) => {
                        self.cancel();
                        Action::Send(index)
                    }
                    Some(i) => {
                        self.pending.remove(i);
                        Action::None
                    }
                    None => Action::Send(index),
                }
            }
            Event::Report(indices) => {
                let mut added = indices.clone();
                for &index in &self.attached {
                    remove(&mut added, index);
                }
                self.attached = indices;
                let confirmed = self
                    .pending
                    .first()
                    .is_some_and(|p| added.contains(&p.index));
                if confirmed && !self.pending[0].restore {
                    saved.push(self.pending[0].index);
                }
                for index in added {
                    if let Some(i) = self.pending.iter().position(|p| p.index == index) {
                        self.pending.remove(i);
                    }
                }
                if confirmed {
                    self.next()
                } else {
                    Action::None
                }
            }
            Event::AddFailed { temporary } => {
                let Some(failed) = self.pending.first() else {
                    return (Action::None, None);
                };
                if failed.restore && !temporary {
                    if failed.index == 0 {
                        saved.truncate(self.attached.len());
                    } else {
                        remove(&mut saved, failed.index);
                    }
                }
                let restore_only = self.pending.iter().all(|p| p.restore);
                self.cancel();
                if restore_only {
                    Action::HideRestoreError
                } else {
                    Action::None
                }
            }
            _ => Action::None,
        };
        let saved = self.driver.slots(saved);
        let update = (saved != before).then(|| {
            saved
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(",")
        });
        (action, update)
    }
}

pub(super) fn add_failure(kind: &str, title: &str, text: &str, link: &str) -> Option<Event> {
    if kind != "nook-nocancel-hasclose" || title != "Virtual display" || !link.is_empty() {
        return None;
    }
    let temporary = text != "idd_not_support_under_win10_2004_tip"
        && matches!(
            text.strip_prefix("Failed to plug in virtual display: ")?,
            "No permission" | "Privacy mode is active." | "Display change in progress"
        );
    Some(Event::AddFailed { temporary })
}

#[cfg(test)]
mod tests {
    use super::{
        Action::{self, HideRestoreError, Send},
        Event::*,
        *,
    };

    fn displays(id: &str) -> Displays {
        let data = serde_json::json!({"is_installed": true, "idd_impl": id});
        Displays::from_peer("Windows", &serde_json::from_value(data).unwrap()).unwrap()
    }

    fn failure(reason: &str) -> Event {
        add_failure(
            "nook-nocancel-hasclose",
            "Virtual display",
            &format!("Failed to plug in virtual display: {reason}"),
            "",
        )
        .unwrap()
    }

    #[test]
    fn temporary_refusals_end_the_attempt_without_forgetting_confirmed_preferences() {
        for reason in [
            "No permission",
            "Privacy mode is active.",
            "Display change in progress",
        ] {
            let mut d = displays("rustdesk_idd");
            assert_eq!(d.apply(Restore, "1,2"), (Send(1), None));
            assert_eq!(d.apply(failure(reason), "1,2"), (HideRestoreError, None));
            assert!(!d.has_pending());
            assert_eq!(d.apply(Toggle(1, true), "1,2"), (Send(1), None));
            assert_eq!(d.apply(failure(reason), "1,2"), (Action::None, None));
        }
    }

    #[test]
    fn amyuni_restores_only_missing_displays_and_drops_failed_extras() {
        let mut d = displays("amyuni_idd");
        let existing = d.report(r#"{"amyuni_virtual_displays":1}"#).unwrap();
        d.apply(existing, "");
        assert_eq!(d.apply(Restore, ",0,0,0,0,0,2"), (Send(0), None));
        assert_eq!(
            d.apply(failure("Failed to install driver."), ",0,0,0,0,0,2"),
            (HideRestoreError, Some("0".into()))
        );
        assert_eq!(d.apply(Restore, "0"), (Action::None, None));
        assert_eq!(d.apply(Toggle(0, true), "0"), (Send(0), None));
        assert_eq!(
            d.apply(failure("Failed to install driver."), "0"),
            (Action::None, None)
        );
        assert!(add_failure(
            "nook-nocancel-hasclose",
            "Virtual display",
            "Failed to plug out virtual displays: in use",
            ""
        )
        .is_none());
    }

    #[test]
    fn numbered_displays_save_confirmed_slots_and_do_not_remove_an_unsent_request() {
        let mut d = displays("rustdesk_idd");
        assert_eq!(d.apply(Restore, ",0"), (Action::None, None));
        assert_eq!(d.apply(Toggle(2, true), ""), (Send(2), None));
        assert_eq!(d.apply(Toggle(2, true), ""), (Action::None, None));
        assert_eq!(d.apply(Toggle(3, true), ""), (Action::None, None));
        assert_eq!(d.apply(Toggle(3, false), ""), (Action::None, None));
        assert!(d.report(r#"{"idd_impl":"amyuni_idd"}"#).is_none());
        assert!(d.report("{}").is_none());
        assert_eq!(d.apply(Report(vec![1]), ""), (Action::None, None));
        let ack = d
            .report(r#"{"idd_driver":"mttvdd","rustdesk_virtual_displays":[1,2,2,5]}"#)
            .unwrap();
        assert_eq!(d.apply(ack, ""), (Action::None, Some("2".into())));
        assert_eq!(d.apply(Restore, "1,2,3,4"), (Send(3), None));
        assert_eq!(
            d.apply(failure("Failed to install driver."), "1,2,3,4"),
            (HideRestoreError, Some("1,2,4".into()))
        );
    }

    #[test]
    fn pending_additions_wait_for_confirmation_and_stop_on_cancel() {
        let mut d = displays("rustdesk_idd");
        assert_eq!(d.apply(Restore, "1,3"), (Send(1), None));
        assert_eq!(d.apply(Report(vec![1]), "1,3"), (Send(3), None));
        d.sent -= Duration::from_secs(31);
        assert_eq!(d.apply(Toggle(3, true), "1,3"), (Send(3), None));
        assert_eq!(
            d.apply(Toggle(-1, false), "1,3"),
            (Send(-1), Some(String::new()))
        );
        assert_eq!(d.apply(Report(vec![1, 3]), ""), (Action::None, None));
    }
}
