//! One session per remote identity. Network operations must never hold the state lock.
use crate::agent::problem;
use crate::identity::{self, Identity, Invite, Peer, CAP};
use crate::listener::ListenerTask;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Write,
    net::SocketAddrV4,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub const WAIT: Duration = Duration::from_secs(90);
pub const GRACE: Duration = Duration::from_secs(35);
pub const INVITE_LIFE: Duration = Duration::from_secs(300);
pub const LIMIT: usize = 24;
const UNSAVED_REVOCATION: &str =
    "撤销尚未保存，本次运行已阻止此设备。请检查配置目录和可用空间，退出前重试撤销。";

#[derive(Clone)]
pub struct Node {
    pub inner: Arc<Mutex<State>>,
    pub incoming: Arc<Semaphore>,
    pub refresh_slot: Arc<Semaphore>,
    pub map_lock: Arc<tokio::sync::Mutex<()>>,
    pub wait_slots: Arc<Semaphore>,
    /// Each transport holding a live session keeps one receiver until its socket
    /// has sent the final response. Unauthenticated sockets never delay exit.
    pub transports: tokio::sync::watch::Sender<()>,
    #[cfg(test)]
    pub drop_next: Arc<std::sync::atomic::AtomicBool>,
}

pub struct State {
    pub me: Identity,
    pub host: Option<Host>,
    pub links: BTreeMap<String, Link>,
    pub presence: HashMap<String, (bool, Instant)>,
    /// Exclude a device immediately even if saving its removal failed.
    /// Keep the old row visible only so the local operator can retry.
    pub pending_revocations: HashSet<String>,
    pub generation: u64,
    pub closing: bool,
    pub status: String,
    pub(crate) view: crate::view::DesktopView,
}
pub struct Host {
    pub addr: SocketAddrV4,
    pub _listener: ListenerTask,
    pub(crate) trusted_tls: Option<(u64, Arc<rustls::ServerConfig>)>,
    pub offer: Option<Offer>,
}
pub struct Offer {
    pub ticket: String,
    pub until: Instant,
    pub candidate: Option<String>,
}

impl Offer {
    pub(crate) fn seconds(&self) -> u64 {
        let left = self.until.saturating_duration_since(Instant::now());
        left.as_secs() + u64::from(left.subsec_nanos() != 0)
    }
}

pub struct Board {
    pub port: u16,
    pub access: String,
    pub id: String,
    pub needs_id: bool,
    pub listener: ListenerTask,
}

impl Board {
    pub fn view(&self, interactive: bool) -> Value {
        let mut value = json!({"host":"127.0.0.1","port":self.port,"mapping_id":self.id,"mapping_id_required":self.needs_id,"service":"link_status"});
        if interactive {
            value["url"] = json!(format!("http://127.0.0.1:{}/{}", self.port, self.access));
        }
        value
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Connecting,
    Pending,
    Ready,
    Recovering,
    Closed,
    Rejected,
    Revoked,
    Expired,
    Failed,
}
impl Phase {
    pub fn active(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Pending | Self::Ready | Self::Recovering
        )
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    #[default]
    None,
    Available,
    NeedHelp,
    Received,
    Finished,
}

pub struct Link {
    pub node: Peer,
    pub outbound: bool,
    pub session: String,
    pub phase: Phase,
    pub requested: bool,
    pub permanent: bool,
    pub seen: Instant,
    pub created: Instant,
    pub sent: Signal,
    pub received: Signal,
    pub message: String,
    pub latency: Option<u64>,
    pub board: Option<Board>,
    pub used_ports: HashSet<u16>,
    pub epoch: u64,
    pub attached: bool,
    pub changed: Arc<tokio::sync::Notify>,
    pub transitions: tokio::sync::watch::Sender<()>,
    pub path: SocketAddrV4,
}
impl Link {
    pub fn new(
        node: Peer,
        outbound: bool,
        session: String,
        requested: bool,
        path: SocketAddrV4,
    ) -> Self {
        Self {
            node,
            outbound,
            session,
            requested,
            permanent: false,
            phase: Phase::Connecting,
            seen: Instant::now(),
            created: Instant::now(),
            sent: Signal::None,
            received: Signal::None,
            message: String::new(),
            latency: None,
            board: None,
            used_ports: HashSet::new(),
            epoch: 0,
            attached: false,
            changed: Arc::new(tokio::sync::Notify::new()),
            transitions: tokio::sync::watch::channel(()).0,
            path,
        }
    }
    /// Check the actual deadline before accepting network replies. A sleeping
    /// machine can resume a socket before the next periodic cleanup tick.
    pub fn active_now(&mut self) -> bool {
        self.expire();
        self.phase.active()
    }
    pub fn require_ready(&self) -> Result<()> {
        if self.phase == Phase::Ready {
            return Ok(());
        }
        Err(problem(
            if self.phase.active() {
                "not_ready"
            } else {
                "session_ended"
            },
            self.next(),
            if self.phase.active() {
                "协作尚未就绪，请核对会话状态"
            } else {
                "会话已经结束"
            },
        ))
    }
    pub fn transition(&mut self, next: Phase) {
        if self.phase != next {
            self.phase = next;
            // An agent can wait for a specific session without occupying the UI worker
            // or consuming the transport's signal/disconnect notification.
            self.transitions.send_replace(());
        }
    }
    pub fn receive_signal(&mut self, value: Signal) {
        if self.received != value {
            self.received = value;
            self.transitions.send_replace(());
        }
    }
    pub fn end(&mut self, reason: Phase, detail: &str) {
        debug_assert!(!reason.active());
        self.board = None;
        self.message = detail.to_owned();
        self.seen = Instant::now();
        self.transition(reason);
        self.changed.notify_one();
    }
    pub fn expire(&mut self) {
        let age = self.seen.elapsed();
        if matches!(self.phase, Phase::Connecting | Phase::Pending) && self.created.elapsed() > WAIT
        {
            self.end(Phase::Expired, "申请已超时");
        } else if self.phase == Phase::Pending && !self.outbound && age > Duration::from_secs(6) {
            self.end(Phase::Expired, "申请方已离开");
        } else if matches!(self.phase, Phase::Ready | Phase::Recovering) && age > GRACE {
            self.end(Phase::Failed, "连接超时，可重新连接");
        } else if self.phase == Phase::Ready && age > Duration::from_secs(6) {
            self.transition(Phase::Recovering);
        }
    }
    pub(crate) fn remaining_seconds(&self) -> Option<u64> {
        let remaining = match self.phase {
            Phase::Pending => WAIT.saturating_sub(self.created.elapsed()),
            Phase::Recovering => GRACE.saturating_sub(self.seen.elapsed()),
            _ => return None,
        };
        Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0))
    }
    pub fn next(&self) -> &'static str {
        match self.phase {
            Phase::Ready => "use_session",
            Phase::Pending if !self.outbound => "review_locally",
            Phase::Connecting | Phase::Pending | Phase::Recovering => "wait",
            Phase::Failed => "check_connection",
            Phase::Expired => "request_invite",
            Phase::Closed | Phase::Rejected | Phase::Revoked => "stop",
        }
    }
    pub fn view(&self, id: &str, interactive: bool) -> Value {
        let map = self.board.as_ref().map(|board| board.view(interactive));
        json!({
            "id": id, "name": self.node.name, "os": self.node.os,
            "direction": if self.outbound { "out" } else { "in" },
            "phase": self.phase, "session": self.session,
            "permanent": self.permanent, "requested": self.requested,
            "rtt_ms": self.latency, "age": self.created.elapsed().as_secs(),
            "last_seen": self.seen.elapsed().as_secs(),
            "ready": self.phase == Phase::Ready, "next": self.next(),
            "remaining_seconds": self.remaining_seconds(),
            "sent": self.sent, "received": self.received,
            "message": self.message, "board": map, "endpoint": self.path,
            "service": "collaboration", "terminal": false,
        })
    }
}
impl State {
    pub fn check_limit(&mut self, replacement: &str) -> Result<()> {
        ensure!(!self.closing, "程序正在退出");
        ensure!(
            self.links
                .iter()
                .filter(|(id, l)| id.as_str() != replacement && l.phase.active())
                .count()
                < LIMIT,
            "会话已满，请先断开闲置会话"
        );
        if self.links.len() >= CAP && !self.links.contains_key(replacement) {
            if let Some(id) = self
                .links
                .iter()
                .filter(|(_, l)| !l.phase.active())
                .min_by_key(|(_, l)| l.seen)
                .map(|(id, _)| id.clone())
            {
                self.links.remove(&id);
            }
        }
        Ok(())
    }
    pub fn tick(&mut self) {
        if let Some(host) = self.host.as_mut() {
            if host
                .offer
                .as_ref()
                .is_some_and(|o| o.until <= Instant::now())
            {
                host.offer = None;
            }
        }
        self.links.retain(|_, link| {
            link.expire();
            link.phase.active() || link.seen.elapsed() < Duration::from_secs(180)
        });
        self.presence
            .retain(|_, (_, seen)| seen.elapsed() < Duration::from_secs(120));
    }
    pub(crate) fn online(&self, id: &str) -> Option<bool> {
        if self.pending_revocations.contains(id) {
            return None;
        }
        match self.links.get(id).map(|l| l.phase) {
            Some(Phase::Ready) => Some(true),
            Some(Phase::Connecting | Phase::Pending | Phase::Recovering) => None,
            _ => self.presence.get(id).map(|v| v.0),
        }
    }
    pub(crate) fn display_name<'a>(&'a self, id: &str, p: &'a Peer) -> &'a str {
        self.links
            .get(id)
            .filter(|l| l.phase.active() && !l.node.name.is_empty())
            .map_or(p.name.as_str(), |l| l.node.name.as_str())
    }
    pub fn snapshot(&mut self, ui: bool) -> Value {
        self.tick();
        self.render_snapshot(ui)
    }
    pub(crate) fn notice(&self) -> &str {
        if !self.pending_revocations.is_empty() {
            "已阻止相关设备接入，但撤销记录未能写入。请检查配置目录，在退出前前往「互信设备」重试撤销。"
        } else if self.me.sync_pending {
            "配置文件已更新，但系统未确认目录同步。请检查磁盘，异常断电可能丢失最近的更改。"
        } else {
            &self.status
        }
    }
    // A session can end before the revocation is saved, or leave the history
    // while the operator is still fixing the storage error.
    pub(crate) fn apply_revocation_notice(&self, id: &str, row: &mut Value) -> bool {
        let pending = self.pending_revocations.contains(id);
        if pending {
            row["next"] = json!("retry_revocation");
            row["message"] = json!(UNSAVED_REVOCATION);
        }
        pending
    }
    pub(crate) fn render_snapshot(&self, ui: bool) -> Value {
        let host = self.host.as_ref().map(|h| {
            let mut v = json!({"addr":h.addr,"offering":h.offer.is_some()});
            if ui {
                if let Some(o) = &h.offer {
                    v["invite"] = json!(Invite {
                        addr: h.addr,
                        ticket: o.ticket.clone(),
                        cert: self.me.certificate().into()
                    }
                    .encode()
                    .ok());
                    v["seconds"] = json!(o.seconds().max(1));
                }
            }
            v
        });
        let peers = self
            .me
            .peers()
            .iter()
            .map(|(id, p)| {
                let online = self.online(id);
                json!({"id":id,"name":self.display_name(id,p),"os":p.os,"addr":p.addr,"online":online,
                    "revocation_pending":self.pending_revocations.contains(id)})
            })
            .collect::<Vec<_>>();
        let links = self
            .links
            .iter()
            .map(|(id, l)| {
                let mut row = l.view(id, ui);
                self.apply_revocation_notice(id, &mut row);
                row
            })
            .collect::<Vec<_>>();
        let mut value = json!({
            "ok": true, "version": crate::VERSION, "id": self.me.id,
            "name": self.me.name(), "os": std::env::consts::OS,
            "host": host, "notice": self.notice(), "reopen": self.me.reopen(),
            "capabilities": crate::agent::capabilities(),
        });
        value["links"] = Value::Array(links);
        value["peers"] = Value::Array(peers);
        value
    }
    pub fn session_mut(&mut self, id: &str, nonce: &str) -> Result<&mut Link> {
        let link = self.links.get_mut(id).ok_or_else(|| {
            problem(
                "session_missing",
                "refresh_status",
                "会话已结束，请刷新状态",
            )
        })?;
        if link.session != nonce {
            return Err(problem(
                "stale_session",
                "refresh_status",
                "会话已更换，请刷新",
            ));
        }
        Ok(link)
    }
    pub fn approve(&mut self, id: &str, nonce: &str, permanent: bool) -> Result<()> {
        self.tick();
        let link = self.session_mut(id, nonce)?;
        ensure!(!link.outbound && link.phase == Phase::Pending, "申请已结束");
        ensure!(link.attached, "申请方暂时离线，请等待其重新连接");
        ensure!(!permanent || link.requested, "对方仅申请本次协作");
        if permanent {
            let peer = link.node.clone();
            self.me.trust(id, peer)?;
        }
        let l = self.session_mut(id, nonce)?;
        l.transition(Phase::Ready);
        l.permanent = permanent;
        l.seen = Instant::now();
        l.changed.notify_one();
        Ok(())
    }
    pub fn end(&mut self, id: &str, nonce: &str, why: Phase) -> Result<()> {
        let link = self.session_mut(id, nonce)?;
        match why {
            Phase::Rejected => ensure!(
                !link.outbound && link.phase == Phase::Pending,
                "没有待处理的申请"
            ),
            Phase::Closed if !link.phase.active() => {
                return Err(problem("session_ended", "stop", "会话已经关闭"))
            }
            Phase::Closed => (),
            _ => bail!("无效操作"),
        }
        link.end(why, "");
        self.presence.remove(id);
        Ok(())
    }
    pub fn revoke(&mut self, id: &str) -> Result<()> {
        let cert = self
            .me
            .peers()
            .get(id)
            .context("设备没有长期互信")?
            .cert
            .clone();
        if let Some(l) = self.links.get_mut(id) {
            l.end(Phase::Revoked, "互信已撤销");
        }
        if let Some(host) = self.host.as_mut() {
            if host
                .offer
                .as_ref()
                .and_then(|o| o.candidate.as_ref())
                .is_some_and(|candidate| candidate == &cert)
            {
                host.offer = None
            }
        }
        self.remove_trust(id)
    }
    pub(crate) fn remove_trust(&mut self, id: &str) -> Result<()> {
        self.presence.remove(id);
        match self.me.forget(id) {
            Ok(()) => {
                self.pending_revocations.remove(id);
                Ok(())
            }
            Err(_) => {
                self.pending_revocations.insert(id.to_owned());
                Err(problem(
                    "revocation_pending",
                    "retry_revocation",
                    UNSAVED_REVOCATION,
                ))
            }
        }
    }
    pub(crate) fn retry_pending_revocations(&mut self) -> Result<()> {
        if !self.pending_revocations.is_empty() {
            self.me.retry_revocations(&self.pending_revocations)?;
            self.pending_revocations.clear();
        }
        Ok(())
    }
    pub fn pause(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.host = None;
        for l in self
            .links
            .values_mut()
            .filter(|l| !l.outbound && l.phase.active())
        {
            l.end(Phase::Closed, "已暂停接入")
        }
    }
}

impl Node {
    pub fn load(dir: &Path) -> Result<Self> {
        let me = Identity::load(dir)?;
        let state = State {
            me,
            host: None,
            links: BTreeMap::new(),
            presence: HashMap::new(),
            pending_revocations: HashSet::new(),
            generation: 0,
            closing: false,
            status: String::new(),
            view: Default::default(),
        };
        Ok(Self {
            inner: Arc::new(Mutex::new(state)),
            incoming: Arc::new(Semaphore::new(48)),
            refresh_slot: Arc::new(Semaphore::new(1)),
            map_lock: Arc::new(tokio::sync::Mutex::new(())),
            wait_slots: Arc::new(Semaphore::new(12)),
            transports: tokio::sync::watch::channel(()).0,
            #[cfg(test)]
            drop_next: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn refresh_offer(&self) -> Result<()> {
        let mut s = self.state();
        let host = s.host.as_mut().context("请先允许本机接入")?;
        host.offer = Some(Offer {
            ticket: identity::token(),
            until: Instant::now() + INVITE_LIFE,
            candidate: None,
        });
        s.invalidate_offer();
        Ok(())
    }
    pub fn shutdown(&self) {
        let mut s = self.state();
        if s.closing {
            return;
        }
        s.closing = true;
        s.pause();
        for l in s.links.values_mut().filter(|l| l.phase.active()) {
            l.end(Phase::Closed, "程序已退出")
        }
        // A late revocation can arrive after the last window update.
        if s.retry_pending_revocations().is_err() {
            drop(s);
            let _ = writeln!(
                std::io::stderr().lock(),
                "GeodomLink 退出时未能保存撤销。下次打开时原互信可能再次生效，请核对互信设备。"
            );
        }
    }
}
