//! Android receives key events through its input method. Some controllers send
//! individual modifier edges, others attach modifiers to each key. Accept both.
use base::message_proto::{key_event, ControlKey, KeyEvent, KeyboardMode};

#[derive(Default)]
pub(super) struct Modifiers(Vec<ControlKey>);

fn modifier(event: &KeyEvent) -> Option<ControlKey> {
    match (&event.union, event.mode.enum_value()) {
        (Some(key_event::Union::Chr(code)), Ok(KeyboardMode::Map | KeyboardMode::Translate)) => {
            let key = crate::keyboard::keycode_to_rdev_key(*code & 0xffff);
            crate::keyboard::client::map_key_to_control_key(&key)
        }
        (Some(key_event::Union::ControlKey(key)), _) if crate::is_modifier(event) => {
            key.enum_value().ok()
        }
        _ => None,
    }
}

impl Modifiers {
    pub(super) fn apply(&mut self, event: &mut KeyEvent) {
        // A press is already a complete down/up pair in InputService. Only a
        // physical down remains held across messages. Never retain text.
        if !event.press {
            if let Some(key) = modifier(event) {
                if event.down {
                    if !self.0.contains(&key) {
                        self.0.push(key);
                    }
                } else {
                    self.0.retain(|held| *held != key);
                    event.modifiers.retain(|m| m.enum_value() != Ok(key));
                }
            }
        }
        for &key in &self.0 {
            if !event.modifiers.iter().any(|m| m.enum_value() == Ok(key)) {
                event.modifiers.push(key.into());
            }
        }
    }

    pub(super) fn release(&mut self, mut send: impl FnMut(&KeyEvent)) {
        while let Some(key) = self.0.pop() {
            let mut event = KeyEvent::new();
            event.mode = KeyboardMode::Legacy.into();
            event.set_control_key(key);
            for &other in &self.0 {
                event.modifiers.push(other.into());
            }
            send(&event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: ControlKey, down: bool) -> KeyEvent {
        let mut event = KeyEvent::new();
        event.mode = KeyboardMode::Legacy.into();
        event.set_control_key(code);
        event.down = down;
        event
    }

    #[test]
    fn combines_explicit_and_held_modifiers_without_repeating_or_sticking() {
        let mut held = Modifiers::default();
        held.apply(&mut key(ControlKey::RControl, true));
        held.apply(&mut key(ControlKey::RControl, true));
        let mut event = key(ControlKey::Tab, true);
        event.modifiers.push(ControlKey::Shift.into());
        held.apply(&mut event);
        held.apply(&mut event);
        assert_eq!(event.modifiers.len(), 2);
        assert_eq!(event.modifiers[1].enum_value(), Ok(ControlKey::RControl));
        let mut up = key(ControlKey::RControl, false);
        up.modifiers.push(ControlKey::RControl.into());
        held.apply(&mut up);
        assert!(up.modifiers.is_empty());
        for code in [ControlKey::Shift, ControlKey::Alt, ControlKey::RWin] {
            let mut click = key(code, true);
            click.press = true;
            held.apply(&mut click);
        }
        held.release(|_| panic!("no outstanding modifiers"));
    }

    #[test]
    fn permission_loss_only_releases_this_sessions_modifiers_once() {
        let mut held = Modifiers::default();
        held.apply(&mut key(ControlKey::Control, true));
        held.apply(&mut key(ControlKey::RShift, true));
        let mut text = KeyEvent::new();
        text.set_seq("输入".into());
        held.apply(&mut text);
        let mut other = Modifiers::default();
        other.apply(&mut key(ControlKey::Meta, true));
        let mut released = vec![];
        held.release(|up| {
            assert!(!up.down && !up.press && !up.has_seq());
            released.push((up.control_key(), up.modifiers.len()));
        });
        assert_eq!(
            released,
            [(ControlKey::RShift, 1), (ControlKey::Control, 0)]
        );
        held.release(|_| panic!("a key cannot be released twice"));
        assert_eq!(other.0, [ControlKey::Meta]);
        let mut next = key(ControlKey::Return, true);
        held.apply(&mut next);
        assert!(next.modifiers.is_empty());
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn mapped_keys_and_translated_keys_use_physical_edges() {
        let mut held = Modifiers::default();
        let scan = if cfg!(windows) { 42 } else { 50 };
        for mode in [KeyboardMode::Map, KeyboardMode::Translate] {
            let mut event = KeyEvent::new();
            event.mode = mode.into();
            event.set_chr(scan);
            event.down = true;
            held.apply(&mut event);
            assert_eq!(held.0, [ControlKey::Shift]);
            event.down = false;
            held.apply(&mut event);
            assert!(event.modifiers.is_empty() && held.0.is_empty());
        }
    }
}
