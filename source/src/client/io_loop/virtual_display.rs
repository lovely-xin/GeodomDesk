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
    Accepted,
    AddFailed { temporary: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Send(i32),
    HideRestoreError,
    ShowAddError,
}

struct Add {
    index: i32,
    restore: bool,
}

// The connection-specific reply and the shared display list can arrive in either order.
#[derive(Default)]
struct Receipt {
    id: u64,
    accepted: bool,
    visible: bool,
}

pub(super) struct Displays {
    driver: Driver,
    attached: Vec<i32>,
    // Legacy errors have no request ID. Only the first addition is on the wire.
    pending: Vec<Add>,
    sent: Instant,
    receipt: Option<Receipt>,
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
            receipt: (additions
                .get("virtual_display_receipts")
                .and_then(Value::as_bool)
                == Some(true))
            .then(Receipt::default),
        })
    }

    pub(super) fn report(&self, additions: &str) -> Option<Event> {
        let values = serde_json::from_str(additions).ok()?;
        self.driver.attached(&values).map(Event::Report)
    }

    pub(super) fn request_id(&self) -> u64 {
        self.receipt.as_ref().map_or(0, |r| r.id)
    }

    pub(super) fn expects(&self, id: u64, index: i32) -> bool {
        self.receipt
            .as_ref()
            .is_some_and(|r| id != 0 && r.id == id && !r.accepted)
            && self.pending.first().is_some_and(|add| add.index == index)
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
        if let Some(r) = &mut self.receipt {
            r.id = r.id.wrapping_add(1).max(1);
            r.accepted = false;
            r.visible = false;
        }
        self.sent = Instant::now();
        Action::Send(add.index)
    }

    fn confirm(&mut self, saved: &mut Vec<i32>) -> Action {
        if self
            .receipt
            .as_ref()
            .is_some_and(|r| !r.visible || !r.accepted)
        {
            return Action::None;
        }
        let add = self.pending.remove(0);
        if !add.restore {
            saved.push(add.index);
        }
        self.next()
    }

    pub(super) fn apply(&mut self, event: Event, preference: &str) -> (Action, Option<String>) {
        if self.pending.is_empty() {
            if let Event::Report(indices) = event {
                self.attached = indices;
                return (Action::None, None);
            }
        }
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
                // The shared list can include the first addition before its private receipt.
                let listed = self.has_pending() && self.receipt.as_ref().is_some_and(|r| r.visible);
                let count = self.attached.len() + self.pending.len() - usize::from(listed);
                if count >= MAX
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
                let index = self.pending[0].index;
                let mut appeared = added.contains(&index);
                if let Some(r) = &mut self.receipt {
                    // A count-only driver cannot identify which display disappeared.
                    if r.visible
                        && (!indices.contains(&index)
                            || (index == 0 && indices.len() < self.attached.len()))
                    {
                        self.cancel();
                        self.attached = indices;
                        return (Action::None, None);
                    }
                    // Subsequent Amyuni count increases belong to other additions.
                    appeared &= !r.visible;
                    r.visible |= appeared;
                }
                self.attached = indices;
                if appeared {
                    remove(&mut added, index);
                }
                // An unsent addition may already have been made by another viewer.
                for index in added {
                    if let Some(i) = self.pending[1..].iter().position(|p| p.index == index) {
                        self.pending.remove(i + 1);
                    }
                }
                if appeared {
                    self.confirm(&mut saved)
                } else {
                    Action::None
                }
            }
            Event::Accepted => {
                let Some(r) = &mut self.receipt else {
                    return (Action::None, None);
                };
                if self.pending.is_empty() {
                    return (Action::None, None);
                }
                r.accepted = true;
                self.confirm(&mut saved)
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
                } else if self.receipt.is_some() {
                    Action::ShowAddError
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
    // An unrecognized driver error ends this attempt. Only a known setup
    // failure invalidates previously confirmed slots on the next connection.
    let temporary = text != "idd_not_support_under_win10_2004_tip"
        && !matches!(
            text.strip_prefix("Failed to plug in virtual display: ")?,
            "Failed to install driver."
                | "Virtual display driver files changed. Repair the installation."
                | "Invalid driver manifest"
                | "Invalid virtual display index"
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
            "The virtual display is managed by other processes.",
            "Windows did not enumerate the virtual display in time",
            "Unexpected driver error",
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
    fn shared_display_lists_do_not_acknowledge_another_viewers_addition() {
        for (driver, index) in [("rustdesk_idd", 1), ("amyuni_idd", 0)] {
            let data = serde_json::json!({
                "is_installed": true, "idd_impl": driver, "virtual_display_receipts": true
            });
            let peer = serde_json::from_value(data).unwrap();
            let mut d = Displays::from_peer("Windows", &peer).unwrap();
            assert_eq!(d.apply(Toggle(index, true), ""), (Send(index), None));
            let first = d.request_id();
            assert!(d.expects(first, index));
            assert!(!d.expects(0, index));
            assert!(!d.expects(first, index + 1));
            assert_eq!(d.apply(Report(vec![index]), ""), (Action::None, None));
            assert_eq!(
                d.apply(failure("Display change in progress"), ""),
                (Action::ShowAddError, None)
            );
            assert!(!d.expects(first, index));

            d.apply(Report(vec![]), "");
            assert_eq!(d.apply(Toggle(index, true), ""), (Send(index), None));
            assert!(!d.expects(first, index));
            assert_eq!(d.apply(Accepted, ""), (Action::None, None));
            assert!(!d.expects(d.request_id(), index));
            assert_eq!(
                d.apply(Report(vec![index]), ""),
                (Action::None, Some(index.to_string()))
            );
        }
    }

    #[test]
    fn a_reverted_amyuni_count_cannot_confirm_an_earlier_addition() {
        let data = serde_json::json!({
            "is_installed": true, "idd_impl": "amyuni_idd", "virtual_display_receipts": true,
            "amyuni_virtual_displays": 1
        });
        let mut d = Displays::from_peer("Windows", &serde_json::from_value(data).unwrap()).unwrap();
        assert_eq!(d.apply(Toggle(0, true), "0"), (Send(0), None));
        let id = d.request_id();
        assert_eq!(d.apply(Report(vec![0, 0]), "0"), (Action::None, None));
        assert_eq!(d.apply(Report(vec![0]), "0"), (Action::None, None));
        assert!(!d.expects(id, 0));
        assert_eq!(d.apply(Report(vec![0, 0]), "0"), (Action::None, None));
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
        assert_eq!(d.apply(Toggle(1, true), ""), (Action::None, None));
        assert_eq!(d.apply(Report(vec![3]), ""), (Action::None, None));
        assert_eq!(d.apply(Toggle(1, true), ""), (Send(1), None));
    }

    #[test]
    fn a_listed_addition_waiting_for_its_receipt_only_uses_one_slot() {
        for (driver, listed, third, fourth) in [
            ("rustdesk_idd", vec![1, 2, 3], 3, 4),
            ("amyuni_idd", vec![0; 3], 0, 0),
        ] {
            let mut d = displays(driver);
            d.receipt = Some(Receipt::default());
            d.apply(Report(listed[..2].to_vec()), "");
            assert_eq!(d.apply(Toggle(third, true), ""), (Send(third), None));
            assert_eq!(d.apply(Report(listed), ""), (Action::None, None));
            assert_eq!(d.apply(Toggle(fourth, true), ""), (Action::None, None));
            assert_eq!(d.apply(Accepted, "").0, Send(fourth));
        }
    }

    #[test]
    fn another_amyuni_display_can_fill_the_last_slot_before_the_receipt() {
        let mut d = displays("amyuni_idd");
        d.receipt = Some(Receipt::default());
        d.apply(Report(vec![0; 2]), "");
        d.apply(Toggle(0, true), "");
        d.apply(Report(vec![0; 3]), "");
        d.apply(Toggle(0, true), "");
        assert_eq!(d.apply(Report(vec![0; 4]), ""), (Action::None, None));
        assert_eq!(d.apply(Accepted, ""), (Action::None, Some("0".into())));
    }
}
