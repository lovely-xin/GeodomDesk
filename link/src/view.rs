//! The local GUI already owns its last snapshot. Compare only visible state
//! before rebuilding the device directory or crossing the FFI boundary.
//! A missed/old cursor always gets a complete replacement, never a patch.
use crate::state::{Link, Phase, Signal, State};
use serde_json::{json, Value};
use std::net::SocketAddrV4;

#[derive(Default)]
pub(crate) struct DesktopView {
    revision: u64,
    last: Option<Visible>,
}

#[derive(PartialEq)]
struct Visible {
    directory: u64,
    availability: Vec<(Option<bool>, bool)>,
    local_name: String,
    reopen: Option<SocketAddrV4>,
    generation: u64,
    offer_seconds: Option<u64>,
    notice: String,
    refreshing: bool,
    links: Vec<Row>,
}

// Identity, direction, request and endpoint are constant within a session.
// Use the mapping id, never a private URL or an invitation, in this key.
#[derive(PartialEq)]
struct Row {
    id: String,
    session: String,
    name: String,
    os: String,
    phase: Phase,
    permanent: bool,
    signals: (Signal, Signal),
    message: String,
    map: Option<String>,
    remaining: Option<u64>,
    last_seen: u64,
    rtt: Option<u64>,
}

impl Row {
    fn read(id: &str, l: &Link) -> Self {
        let seen = l.seen.elapsed().as_secs();
        Self {
            id: id.into(),
            session: l.session.clone(),
            name: l.node.name.clone(),
            os: l.node.os.clone(),
            phase: l.phase,
            permanent: l.permanent,
            signals: (l.sent, l.received),
            message: l.message.clone(),
            map: l.board.as_ref().map(|b| b.id.clone()),
            remaining: l.remaining_seconds(),
            last_seen: if l.phase == Phase::Ready && seen >= 2 {
                seen
            } else {
                0
            },
            rtt: l.latency,
        }
    }
}

impl State {
    pub(crate) fn desktop_snapshot(&mut self, cursor: Option<u64>, refreshing: bool) -> Value {
        self.tick();
        let mut visible = Visible {
            directory: self.me.directory_revision,
            availability: self
                .me
                .peers()
                .keys()
                .map(|id| (self.online(id), self.pending_revocations.contains(id)))
                .collect(),
            local_name: self.me.name().into(),
            reopen: self.me.reopen(),
            generation: self.generation,
            offer_seconds: self
                .host
                .as_ref()
                .and_then(|h| h.offer.as_ref())
                .map(|o| o.seconds()),
            notice: self.notice().to_owned(),
            refreshing,
            links: self.links.iter().map(|(id, l)| Row::read(id, l)).collect(),
        };
        if let Some(last) = self
            .view
            .last
            .as_ref()
            .filter(|_| cursor == Some(self.view.revision))
        {
            // Tiny jitter should not rebuild a whole workspace. Compare with the
            // last delivered value, so gradual cumulative changes still surface.
            for (row, old) in visible.links.iter_mut().zip(&last.links) {
                if let (Some(new), Some(prev)) = (row.rtt, old.rtt) {
                    if new.abs_diff(prev) < 3 {
                        row.rtt = old.rtt;
                    }
                }
            }
            if last == &visible {
                return json!({"ok":true,"revision":self.view.revision,"unchanged":true});
            }
            for (row, link) in visible.links.iter_mut().zip(self.links.values()) {
                row.rtt = link.latency;
            }
        }
        self.view.revision = self.view.revision.wrapping_add(1);
        self.view.last = Some(visible);
        let mut value = self.render_snapshot(true);
        value["revision"] = json!(self.view.revision);
        value["refreshing"] = json!(refreshing);
        value
    }
    pub(crate) fn invalidate_offer(&mut self) {
        // Renewing twice during one second also changes the invitation text.
        self.view.last = None;
    }
}
