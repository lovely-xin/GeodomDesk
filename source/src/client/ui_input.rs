//! Preserve discrete UI events and the last target immediately before each one.
//! A busy socket can leave hundreds of absolute pointer locations in the queue.
use super::Data;
use crate::common::input::*;
use base::message_proto::{message, MouseEvent};
use hbb_common::tokio::sync::mpsc::UnboundedReceiver;

#[derive(Default)]
pub(super) struct UiInput {
    next: Option<Data>,
    buttons: i32,
}

fn mouse(data: &Data) -> Option<&MouseEvent> {
    let (Data::Message(msg) | Data::TimedInput(msg, _)) = data else {
        return None;
    };
    match &msg.union {
        Some(message::Union::MouseEvent(m)) => Some(m),
        _ => None,
    }
}

fn absolute(m: &MouseEvent) -> bool {
    m.mask == MOUSE_TYPE_MOVE && m.modifiers.is_empty()
}

impl UiInput {
    pub(super) async fn recv(
        &mut self,
        rx: &mut UnboundedReceiver<Data>,
        single_display: bool,
    ) -> Option<Data> {
        let mut event = match self.next.take() {
            Some(d) => d,
            None => rx.recv().await?,
        };
        if let Some(m) = mouse(&event) {
            match m.mask & MOUSE_TYPE_MASK {
                MOUSE_TYPE_DOWN => self.buttons |= m.mask >> 3,
                MOUSE_TYPE_UP => self.buttons &= !(m.mask >> 3),
                MOUSE_TYPE_MOVE if single_display && self.buttons == 0 && absolute(m) => {
                    // Inspect only the current backlog; let the network and timer make progress.
                    for _ in 0..rx.len().min(64) {
                        let Ok(next) = rx.try_recv() else { break };
                        if !mouse(&next).is_some_and(absolute) {
                            self.next = Some(next);
                            break;
                        }
                        event = next;
                    }
                }
                _ => {}
            }
        }
        Some(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::message_proto::Message;
    use hbb_common::tokio;

    #[tokio::test]
    async fn only_consecutive_hover_on_one_display_can_be_replaced() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut queue = UiInput::default();
        let button = MOUSE_BUTTON_LEFT << 3;
        let send = |mask, x| {
            let mut m = Message::new();
            m.set_mouse_event(MouseEvent {
                mask,
                x,
                ..Default::default()
            });
            assert!(tx.send(Data::Message(m)).is_ok());
        };
        send(MOUSE_TYPE_MOVE, 1);
        send(MOUSE_TYPE_MOVE, 2);
        send(button | MOUSE_TYPE_DOWN, 3);
        send(MOUSE_TYPE_MOVE, 4);
        send(MOUSE_TYPE_MOVE, 5);
        send(button | MOUSE_TYPE_UP, 6);
        send(MOUSE_TYPE_MOVE_RELATIVE, 7);
        send(MOUSE_TYPE_MOVE_RELATIVE, 8);
        send(MOUSE_TYPE_MOVE, 9);
        send(MOUSE_TYPE_MOVE, 10);
        assert!(tx.send(Data::Close).is_ok());
        drop(tx);
        for x in 2..=10 {
            let event = queue.recv(&mut rx, x < 9).await.unwrap();
            assert_eq!(mouse(&event).unwrap().x, x);
        }
        assert!(matches!(queue.recv(&mut rx, true).await, Some(Data::Close)));
        assert!(queue.recv(&mut rx, true).await.is_none());
    }
}
