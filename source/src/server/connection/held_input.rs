//! The OS shares one pointer and keyboard between remote control sessions.
//! Serialize only button/modifier edges, including their dispatch, so an old
//! worker cannot deliver an up after a new owner has already pressed down.
use super::{handle_key, handle_mouse, InputMouse};
use crate::common::input::*;
use base::message_proto::{key_event, ControlKey, KeyEvent, KeyboardMode, MouseEvent};
use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Control {
    Button(i32),
    Modifier(ControlKey),
}

// Keep just the physical code for mapped keys. Never retain text, passwords,
// shortcuts, command events or arbitrary peer-provided protobuf fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Code {
    Plain,
    Raw(KeyboardMode, u32),
}

type Owners = HashMap<Control, (usize, Code)>;

lazy_static::lazy_static! {
    static ref HOLDERS: Mutex<Owners> = Mutex::new(HashMap::new());
}

#[derive(Default)]
pub(super) struct HeldInput(HashSet<Control>);

fn button(mask: i32) -> Option<(Control, bool)> {
    let down = match mask & MOUSE_TYPE_MASK {
        MOUSE_TYPE_DOWN => true,
        MOUSE_TYPE_UP => false,
        _ => return None,
    };
    match mask >> 3 {
        b @ (MOUSE_BUTTON_LEFT | MOUSE_BUTTON_RIGHT | MOUSE_BUTTON_WHEEL | MOUSE_BUTTON_BACK
        | MOUSE_BUTTON_FORWARD) => Some((Control::Button(b), down)),
        _ => None,
    }
}

fn modifier(msg: &KeyEvent) -> Option<(Control, Code)> {
    match (msg.mode.enum_value(), &msg.union) {
        (
            Ok(mode @ (KeyboardMode::Map | KeyboardMode::Translate)),
            Some(key_event::Union::Chr(code)),
        ) => {
            let scan = if mode == KeyboardMode::Translate {
                *code & 0xffff
            } else {
                *code
            };
            let key = crate::keyboard::keycode_to_rdev_key(scan);
            crate::keyboard::client::map_key_to_control_key(&key)
                .map(|key| (Control::Modifier(key), Code::Raw(mode, *code)))
        }
        (Ok(KeyboardMode::Map | KeyboardMode::Translate), _) => None,
        (_, Some(key_event::Union::ControlKey(key))) if crate::is_modifier(msg) => {
            Some((Control::Modifier(key.enum_value().ok()?), Code::Plain))
        }
        _ => None,
    }
}

fn modifier_up(key: ControlKey, code: Code) -> KeyEvent {
    let mut up = KeyEvent::new();
    match code {
        Code::Plain => {
            up.mode = KeyboardMode::Legacy.into();
            up.set_control_key(key);
        }
        Code::Raw(mode, raw) => {
            up.mode = mode.into();
            up.set_chr(raw);
        }
    }
    up
}

impl HeldInput {
    // Only the first down and last up reach the OS. Retain the original
    // injection mode even if the last viewer uses a different keyboard mode.
    fn edge(&mut self, owners: &mut Owners, key: Control, code: Code, down: bool) -> Option<Code> {
        if down {
            if !self.0.insert(key) {
                return None;
            }
            let (count, _) = owners.entry(key).or_insert((0, code));
            *count += 1;
            return (*count == 1).then_some(code);
        }
        // An unmatched up may repair stale state but never release a peer's key.
        if !self.0.remove(&key) {
            return (!owners.contains_key(&key)).then_some(code);
        }
        let (count, _) = owners.get_mut(&key)?;
        *count -= 1;
        if *count == 0 {
            return owners.remove(&key).map(|(_, code)| code);
        }
        None
    }

    pub(super) fn mouse_wakes_video(&self, mask: i32) -> bool {
        match mask & MOUSE_TYPE_MASK {
            MOUSE_TYPE_DOWN | MOUSE_TYPE_UP | MOUSE_TYPE_TRACKPAD | MOUSE_TYPE_WHEEL => true,
            MOUSE_TYPE_MOVE | MOUSE_TYPE_MOVE_RELATIVE => {
                self.0.iter().any(|key| matches!(key, Control::Button(_)))
            }
            _ => false,
        }
    }

    pub(super) fn mouse(&mut self, input: InputMouse) {
        let edge = input.simulate.then(|| button(input.msg.mask)).flatten();
        let send = |simulate| {
            if simulate || input.show_cursor {
                handle_mouse(
                    &input.msg,
                    input.conn_id,
                    input.username,
                    input.argb,
                    simulate,
                    input.show_cursor,
                );
            }
        };
        if let Some((key, down)) = edge {
            let mut owners = HOLDERS.lock().unwrap_or_else(|e| e.into_inner());
            send(self.edge(&mut owners, key, Code::Plain, down).is_some());
        } else {
            send(input.simulate);
        }
    }

    // Only the last owner can make a modifier release visible to the OS.
    pub(super) fn key(&mut self, msg: &KeyEvent) -> bool {
        if let Some((key @ Control::Modifier(k), code)) = modifier(msg) {
            let released = !msg.down && self.0.contains(&key);
            let mut owners = HOLDERS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(original) = self.edge(&mut owners, key, code, msg.down) {
                if original == code {
                    handle_key(msg);
                } else {
                    handle_key(&modifier_up(k, original));
                }
                return released;
            }
        } else {
            handle_key(msg);
        }
        false
    }

    fn release_owned(&mut self, owners: &mut Owners, mut dispatch: impl FnMut(Control, Code)) {
        // Finish a drag with its original modifiers still held.
        let mut pending: Vec<_> = self.0.iter().copied().collect();
        pending.sort_unstable_by_key(|k| matches!(k, Control::Modifier(_)));
        for key in pending {
            if let Some(original) = self.edge(owners, key, Code::Plain, false) {
                dispatch(key, original);
            }
        }
    }

    pub(super) fn release(&mut self, conn: i32) {
        if self.0.is_empty() {
            return;
        }
        let mut owners = HOLDERS.lock().unwrap_or_else(|e| e.into_inner());
        self.release_owned(&mut owners, |key, code| match key {
            Control::Button(b) => {
                let up = MouseEvent {
                    mask: (b << 3) | MOUSE_TYPE_UP,
                    ..Default::default()
                };
                handle_mouse(&up, conn, String::new(), 0, true, false);
            }
            Control::Modifier(k) => handle_key(&modifier_up(k, code)),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Control = Control::Button(MOUSE_BUTTON_LEFT);
    const RIGHT: Control = Control::Button(MOUSE_BUTTON_RIGHT);
    const SHIFT: Control = Control::Modifier(ControlKey::Shift);

    fn release(peer: &mut HeldInput, owners: &mut Owners) -> Vec<(Control, Code)> {
        let mut log = Vec::new();
        peer.release_owned(owners, |key, code| log.push((key, code)));
        log
    }

    #[test]
    fn motion_only_needs_new_pixels_while_dragging() {
        let (mut peer, mut owners) = (HeldInput::default(), Owners::new());
        assert!(!peer.mouse_wakes_video(MOUSE_TYPE_MOVE));
        peer.edge(&mut owners, SHIFT, Code::Plain, true);
        assert!(!peer.mouse_wakes_video(MOUSE_TYPE_MOVE_RELATIVE));
        peer.edge(&mut owners, LEFT, Code::Plain, true);
        assert!(peer.mouse_wakes_video(MOUSE_TYPE_MOVE));
        assert!(peer.mouse_wakes_video(MOUSE_TYPE_MOVE_RELATIVE));
        peer.edge(&mut owners, LEFT, Code::Plain, false);
        assert!(!peer.mouse_wakes_video(MOUSE_TYPE_MOVE));
        assert!(peer.mouse_wakes_video(MOUSE_TYPE_UP));
        assert!(peer.mouse_wakes_video(MOUSE_TYPE_WHEEL));
    }

    #[test]
    fn only_single_button_edges_are_claimed() {
        for b in [
            MOUSE_BUTTON_LEFT,
            MOUSE_BUTTON_RIGHT,
            MOUSE_BUTTON_WHEEL,
            MOUSE_BUTTON_BACK,
            MOUSE_BUTTON_FORWARD,
        ] {
            for (kind, down) in [(MOUSE_TYPE_DOWN, true), (MOUSE_TYPE_UP, false)] {
                assert_eq!(button((b << 3) | kind), Some((Control::Button(b), down)));
            }
        }
        for k in [
            MOUSE_TYPE_MOVE,
            MOUSE_TYPE_WHEEL,
            MOUSE_TYPE_TRACKPAD,
            MOUSE_TYPE_MOVE_RELATIVE,
        ] {
            assert!(button((MOUSE_BUTTON_LEFT << 3) | k).is_none());
        }
        for b in [0, 3, 9, 32, -1] {
            assert!(button((b << 3) | MOUSE_TYPE_DOWN).is_none());
        }
    }

    #[test]
    fn disconnect_while_dragging_releases_button_before_modifier_once() {
        let (mut a, mut owners) = (HeldInput::default(), Owners::new());
        for key in [SHIFT, LEFT] {
            assert_eq!(
                a.edge(&mut owners, key, Code::Plain, true),
                Some(Code::Plain)
            );
            assert_eq!(a.edge(&mut owners, key, Code::Plain, true), None);
        }
        assert_eq!(
            release(&mut a, &mut owners),
            vec![(LEFT, Code::Plain), (SHIFT, Code::Plain)]
        );
        assert!(release(&mut a, &mut owners).is_empty());
        assert!(owners.is_empty());
        assert!(a.edge(&mut owners, LEFT, Code::Plain, true).is_some());
        assert!(a.edge(&mut owners, LEFT, Code::Plain, false).is_some());
        assert!(release(&mut a, &mut owners).is_empty());
    }

    #[test]
    fn shared_control_survives_unrelated_up_and_permission_revocation() {
        let mut owners = Owners::new();
        let (mut a, mut b) = (HeldInput::default(), HeldInput::default());
        assert!(a.edge(&mut owners, LEFT, Code::Plain, true).is_some());
        assert!(b.edge(&mut owners, LEFT, Code::Plain, false).is_none());
        assert!(b.edge(&mut owners, LEFT, Code::Plain, true).is_none());
        assert!(a.edge(&mut owners, RIGHT, Code::Plain, true).is_some());
        assert_eq!(release(&mut a, &mut owners), vec![(RIGHT, Code::Plain)]);
        assert!(a.edge(&mut owners, LEFT, Code::Plain, false).is_none());
        assert_eq!(release(&mut b, &mut owners), vec![(LEFT, Code::Plain)]);
        assert!(owners.is_empty());
    }

    #[test]
    fn shared_modifier_uses_original_keyboard_mode_until_last_owner_leaves() {
        let mut owners = Owners::new();
        let (mut a, mut b) = (HeldInput::default(), HeldInput::default());
        let raw = Code::Raw(KeyboardMode::Map, 42);
        assert_eq!(a.edge(&mut owners, SHIFT, raw, true), Some(raw));
        assert_eq!(b.edge(&mut owners, SHIFT, Code::Plain, true), None);
        assert!(release(&mut a, &mut owners).is_empty());
        assert_eq!(release(&mut b, &mut owners), vec![(SHIFT, raw)]);
        let up = modifier_up(ControlKey::Shift, raw);
        assert_eq!(up.chr(), 42);
        assert_eq!(up.mode.enum_value(), Ok(KeyboardMode::Map));
        assert!(!up.down && !up.press && up.modifiers.is_empty());
    }

    #[test]
    fn cleanup_never_replays_actions_or_text() {
        let mut key = modifier_up(ControlKey::Shift, Code::Plain);
        assert_eq!(modifier(&key), Some((SHIFT, Code::Plain)));
        for k in [
            ControlKey::CtrlAltDel,
            ControlKey::LockScreen,
            ControlKey::CapsLock,
            ControlKey::Tab,
        ] {
            key.set_control_key(k);
            assert_eq!(modifier(&key), None);
        }
        key.set_seq("ab".into());
        assert_eq!(modifier(&key), None);
        key.set_unicode(70);
        assert_eq!(modifier(&key), None);
        key.set_chr(65);
        assert_eq!(modifier(&key), None);
    }
}
