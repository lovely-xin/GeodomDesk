use base::message_proto::Message;
use std::sync::Arc;

#[cfg(not(target_os = "ios"))]
use crate::audio_service::VoiceCapture;
#[cfg(target_os = "ios")]
type VoiceCapture = ();

// Both sides must retire the pending invitation on cancellation, even if a
// local approval or a response from the peer is still queued.
#[derive(Default)]
pub(crate) enum VoiceCall {
    #[default]
    Idle,
    Pending {
        timestamp: i64,
        request_id: uuid::Uuid,
    },
    Active(VoiceCapture),
}

impl VoiceCall {
    pub(crate) fn invite(&mut self, timestamp: i64) -> Option<uuid::Uuid> {
        if !matches!(self, Self::Idle) {
            return None;
        }
        let request_id = uuid::Uuid::new_v4();
        *self = Self::Pending {
            timestamp,
            request_id,
        };
        Some(request_id)
    }

    pub(crate) fn pending(&self) -> Option<i64> {
        match self {
            Self::Pending { timestamp, .. } => Some(*timestamp),
            _ => None,
        }
    }

    // A cancelled invitation can be followed immediately by another one on
    // the same connection. A late click belongs to the original prompt.
    pub(crate) fn answer_local(&mut self, id: &str, accepted: bool) -> Option<i64> {
        let Self::Pending { request_id, .. } = self else {
            return None;
        };
        if uuid::Uuid::parse_str(id).ok().as_ref() != Some(&*request_id) {
            return None;
        }
        self.answer(accepted)
    }

    pub(crate) fn answer(&mut self, accepted: bool) -> Option<i64> {
        let timestamp = self.pending()?;
        *self = if accepted {
            #[cfg(not(target_os = "ios"))]
            let capture = VoiceCapture::start();
            #[cfg(target_os = "ios")]
            let capture = ();
            Self::Active(capture)
        } else {
            Self::Idle
        };
        Some(timestamp)
    }

    pub(crate) fn active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    pub(crate) fn close(&mut self) -> bool {
        !matches!(std::mem::take(self), Self::Idle)
    }

    pub(crate) async fn next(&mut self) -> Option<Arc<Message>> {
        #[cfg(not(target_os = "ios"))]
        if let Self::Active(call) = self {
            return call.next().await;
        }
        std::future::pending().await
    }
}

#[cfg(test)]
mod tests {
    use super::VoiceCall;

    #[test]
    fn cancelling_or_declining_an_invitation_retires_its_approval() {
        let mut call = VoiceCall::default();
        let old = call.invite(35).unwrap().to_string();
        assert!(call.invite(36).is_none());
        assert_eq!(call.pending(), Some(35));
        assert!(call.close());
        assert_eq!(call.answer(true), None);
        assert!(!call.close());
        let current = call.invite(35).unwrap().to_string();
        assert_eq!(call.answer_local(&old, true), None);
        assert_eq!(call.answer_local(&current, false), Some(35));
        assert_eq!(call.answer(true), None);
        assert!(!call.active());
    }
}
