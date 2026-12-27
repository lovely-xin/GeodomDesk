//! One input worker per desktop session. Keep discrete events ordered, but
//! replace stale hover coordinates when injection falls behind the sender.
use super::{InputMouse, MessageInput};
use crate::common::input::*;
use base::message_proto::{key_event, ControlKey, KeyEvent, KeyboardMode};
use hbb_common::{protobuf::Message as _, tokio};
use std::{
    collections::VecDeque,
    sync::{mpsc::RecvTimeoutError, Arc, Condvar, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Pending {
    events: VecDeque<(MessageInput, u64)>,
    bytes: u64,
    buttons: i32,
    closed: bool,
}

fn size(event: &MessageInput) -> u64 {
    match event {
        MessageInput::Mouse(m) => m.msg.compute_size() + m.username.len() as u64,
        MessageInput::Key((key, _)) => key.compute_size(),
        MessageInput::Pointer((pointer, _)) => pointer.compute_size(),
        _ => 0,
    }
}

// IME commits carry no physical key-down edge. Mirror the modes that
// inject text in input_service without waking the encoder for key releases.
pub(super) fn key_wakes_video(key: &KeyEvent, press: bool) -> bool {
    if press || key.down {
        return true;
    }
    let mode = key.mode.enum_value_or(KeyboardMode::Legacy);
    match &key.union {
        Some(key_event::Union::Seq(text)) => mode != KeyboardMode::Map && !text.is_empty(),
        Some(key_event::Union::Unicode(c)) => {
            !matches!(mode, KeyboardMode::Map | KeyboardMode::Translate)
                && char::from_u32(*c).is_some()
        }
        _ => false,
    }
}

fn hover(m: &InputMouse) -> bool {
    m.simulate && !m.show_cursor && m.msg.mask == MOUSE_TYPE_MOVE && m.msg.modifiers.is_empty()
}

impl Pending {
    fn full(&self) -> bool {
        // Backpressure stops reading more peer messages. Approval, revocation
        // and disconnect from the local connection manager remain live.
        self.events.len() >= 512 || self.bytes >= 8 * 1024 * 1024
    }

    fn revoke(&mut self) {
        // Physical non-modifier keys may already be down. Keep their pending
        // key-ups, never text, taps or new actions. HeldInput owns drag cleanup.
        self.events.retain(|(event, _)| matches!(event,
            MessageInput::Key((key, false)) if !key.down && !key.press && !crate::is_modifier(key)
                && !matches!(key.control_key(), ControlKey::CtrlAltDel | ControlKey::LockScreen)
                && matches!(key.union,
                    Some(key_event::Union::Chr(_) | key_event::Union::ControlKey(_) | key_event::Union::Win2winHotkey(_)))
        ));
        self.events.push_front((MessageInput::Release, 0));
        self.buttons = 0;
        self.bytes = self.events.iter().map(|(_, bytes)| bytes).sum();
    }

    fn push(&mut self, event: MessageInput, bytes: u64) {
        match &event {
            MessageInput::Release => {
                self.revoke();
                return;
            }
            MessageInput::BlockOff => {
                self.events
                    .retain(|(e, _)| !matches!(e, MessageInput::BlockOn | MessageInput::BlockOff));
                self.events.push_front((event, 0));
                return;
            }
            MessageInput::Mouse(m) if m.simulate => match m.msg.mask & MOUSE_TYPE_MASK {
                MOUSE_TYPE_DOWN => self.buttons |= m.msg.mask >> 3,
                MOUSE_TYPE_UP => self.buttons &= !(m.msg.mask >> 3),
                MOUSE_TYPE_MOVE if self.buttons == 0 && self.events.len() > 1 && hover(m) => {
                    if let Some((MessageInput::Mouse(last), previous)) = self.events.back() {
                        if hover(last) && last.display == m.display {
                            self.bytes -= previous;
                            self.events.pop_back();
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
        self.bytes += bytes;
        self.events.push_back((event, bytes));
    }
}

#[derive(Default)]
pub(super) struct Worker {
    pending: Mutex<Pending>,
    available: Condvar,
    space: tokio::sync::Notify,
}

pub(super) struct InputSender(Arc<Worker>);

pub(super) fn channel() -> (InputSender, Arc<Worker>) {
    let worker = Arc::new(Worker::default());
    (InputSender(worker.clone()), worker)
}

impl InputSender {
    pub(super) fn send(&self, event: MessageInput) {
        // Account for the payload once, outside the worker lock.
        let bytes = size(&event);
        let mut pending = self.0.pending.lock().unwrap();
        let was_empty = pending.events.is_empty();
        let was_full = pending.full();
        pending.push(event, bytes);
        if was_full && !pending.full() {
            self.0.space.notify_one();
        }
        if was_empty {
            self.0.available.notify_one();
        }
    }

    pub(super) async fn ready(&self) {
        while self.0.pending.lock().unwrap().full() {
            self.0.space.notified().await;
        }
    }
}

impl Drop for InputSender {
    fn drop(&mut self) {
        let mut pending = self.0.pending.lock().unwrap();
        pending.closed = true;
        pending.revoke();
        self.0.available.notify_one();
    }
}

impl Worker {
    pub(super) fn next(&self, maintain_block: bool) -> Result<MessageInput, RecvTimeoutError> {
        let mut q = self.pending.lock().unwrap();
        let idle = |p: &mut Pending| p.events.is_empty() && !p.closed;
        if maintain_block {
            let (guard, timed) = self
                .available
                .wait_timeout_while(q, Duration::from_millis(500), idle)
                .unwrap();
            if timed.timed_out() {
                return Err(RecvTimeoutError::Timeout);
            }
            q = guard;
        } else {
            q = self.available.wait_while(q, idle).unwrap();
        }
        let full = q.full();
        let (event, bytes) = q.events.pop_front().ok_or(RecvTimeoutError::Disconnected)?;
        q.bytes -= bytes;
        if full && !q.full() {
            self.space.notify_one();
        }
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::MouseEvent;

    fn mouse(mask: i32, x: i32) -> MessageInput {
        MessageInput::Mouse(InputMouse {
            msg: MouseEvent {
                mask,
                x,
                ..Default::default()
            },
            display: 0,
            conn_id: 1,
            username: String::new(),
            argb: 0,
            simulate: true,
            show_cursor: false,
        })
    }

    #[test]
    fn hover_keeps_the_target_before_a_click_but_drag_and_deltas_are_lossless() {
        let (sender, worker) = channel();
        for x in 0..1000 {
            sender.send(mouse(MOUSE_TYPE_MOVE, x));
        }
        let left = MOUSE_BUTTON_LEFT << 3;
        sender.send(mouse(left | MOUSE_TYPE_DOWN, 0));
        for x in 1..5 {
            sender.send(mouse(MOUSE_TYPE_MOVE, x));
        }
        sender.send(mouse(left | MOUSE_TYPE_UP, 0));
        for _ in 0..3 {
            sender.send(mouse(MOUSE_TYPE_MOVE_RELATIVE, -1));
        }
        for expected in [0, 999, 0, 1, 2, 3, 4, 0, -1, -1, -1] {
            let MessageInput::Mouse(m) = worker.next(false).unwrap() else {
                panic!()
            };
            assert_eq!(m.msg.x, expected);
        }
        let pending = worker.pending.lock().unwrap();
        assert!(pending.events.is_empty());
        assert_eq!(pending.bytes, 0);
    }

    #[test]
    fn composed_text_requests_a_frame_without_a_physical_key_down() {
        let mut key = KeyEvent::new();
        key.set_control_key(ControlKey::Tab);
        assert!(!key_wakes_video(&key, false));
        assert!(key_wakes_video(&key, true));
        key.set_unicode('字' as u32);
        assert!(key_wakes_video(&key, false));
        key.mode = KeyboardMode::Translate.into();
        assert!(!key_wakes_video(&key, false));
        key.set_seq(String::new());
        assert!(!key_wakes_video(&key, false));
        key.set_seq("中文".into());
        assert!(key_wakes_video(&key, false));
        key.mode = KeyboardMode::Map.into();
        assert!(!key_wakes_video(&key, false));
    }

    #[test]
    fn revoking_permission_cancels_queued_text_and_block_requests_before_regrant() {
        let (sender, worker) = channel();
        sender.send(MessageInput::BlockOn);
        let mut text = KeyEvent::new();
        text.set_seq("pending".into());
        sender.send(MessageInput::Key((text, false)));
        sender.send(mouse(MOUSE_TYPE_MOVE, 10));
        let mut release = KeyEvent::new();
        release.set_control_key(ControlKey::Tab);
        sender.send(MessageInput::Key((release, false)));
        sender.send(MessageInput::Release);
        sender.send(mouse(MOUSE_TYPE_MOVE, 20));
        assert!(matches!(worker.next(false), Ok(MessageInput::Release)));
        let Ok(MessageInput::Key((key, _))) = worker.next(false) else {
            panic!()
        };
        assert_eq!(key.control_key(), ControlKey::Tab);
        let Ok(MessageInput::Mouse(m)) = worker.next(false) else {
            panic!()
        };
        assert_eq!(m.msg.x, 20);
        drop(sender);
        assert!(matches!(worker.next(false), Ok(MessageInput::Release)));
        assert!(matches!(
            worker.next(false),
            Err(RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn overload_applies_backpressure_until_the_worker_makes_room() {
        let (sender, worker) = channel();
        for _ in 0..512 {
            sender.send(mouse(MOUSE_TYPE_WHEEL, 1));
        }
        let mut ready = Box::pin(sender.ready());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        use std::future::Future;
        assert!(ready.as_mut().poll(&mut cx).is_pending());
        let _ = worker.next(false).unwrap();
        assert!(ready.as_mut().poll(&mut cx).is_ready());
    }
}
