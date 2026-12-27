//! Local, session-bound inspection for the CLI. Never consume an invitation or
//! establish a new session just to observe one.
use crate::state::{Link, Node, Phase, Signal, State};
use anyhow::Result;
use serde_json::{json, Value};
use std::{fmt, time::Duration};
use tokio::time::{timeout_at, Instant};

pub const MAX_WAIT: u16 = 90;
pub const SCHEMA: u8 = 1;

pub(crate) fn capabilities() -> Value {
    json!({
        "session": true,
        "devices": true,
        "ready_filter": true,
        "target_status": true,
        "wait_ready": true,
        "wait_signal": true,
        "mapping_id": true,
        "status_mapping": true,
        "terminal": false,
        "arbitrary_forwarding": false,
    })
}

#[derive(Debug)]
struct Failure(Value);
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0["error"].as_str().unwrap_or("请求失败"))
    }
}
impl std::error::Error for Failure {}

pub(crate) fn problem(code: &str, next: &str, message: &str) -> anyhow::Error {
    reply_error(json!({"ok":false,"code":code,"error":message,"next":next}))
}

pub(crate) fn reply_error(v: Value) -> anyhow::Error {
    Failure(v).into()
}

pub fn error(e: anyhow::Error) -> Value {
    if let Some(failure) = e.downcast_ref::<Failure>() {
        return failure.0.clone();
    }
    json!({"ok":false,"code":"operation_failed","error":e.to_string(),"next":"check_status"})
}

pub fn validate_target(id: &str) -> Result<()> {
    if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(problem(
            "invalid_id",
            "check_target",
            "请使用完整的 64 位设备标识，可在设备卡片上复制",
        ));
    }
    Ok(())
}

pub fn validate_duration(seconds: u16) -> Result<()> {
    if !(1..=MAX_WAIT).contains(&seconds) {
        return Err(problem(
            "invalid_wait",
            "check_arguments",
            &format!("等待时间应为 1 至 {MAX_WAIT} 秒"),
        ));
    }
    Ok(())
}

fn checked_link<'a>(
    s: &'a State,
    id: &str,
    expected: Option<&str>,
) -> Result<Option<&'a crate::state::Link>> {
    let link = s.links.get(id);
    if let Some(expected) = expected {
        match link {
            None => {
                return Err(problem(
                    "session_missing",
                    "refresh_status",
                    "会话已结束，请刷新状态",
                ))
            }
            Some(l) if l.session != expected => {
                return Err(problem(
                    "stale_session",
                    "refresh_status",
                    "会话已更换，请刷新",
                ))
            }
            _ => {}
        }
    }
    Ok(link)
}

fn inspect(s: &State, id: &str, expected: Option<&str>, require_ready: bool) -> Result<Value> {
    let peer = s.me.peers().get(id);
    let mut v = if let Some(l) = checked_link(s, id, expected)? {
        l.view(id, false)
    } else if let Some(p) = peer {
        json!({
            "id": id, "name": p.name, "os": p.os,
            "phase": "idle", "session": null, "ready": false,
            "next": if p.addr.is_some() { "reconnect" } else { "ask_peer" },
            "board": null, "terminal": false,
        })
    } else {
        return Err(problem(
            "device_unknown",
            "check_target",
            "未找到此设备，请核对标识和本机身份",
        ));
    };
    v["ok"] = json!(true);
    let blocked = s.pending_revocations.contains(id);
    v["trusted"] = json!(peer.is_some() && !blocked);
    v["revocation_pending"] = json!(blocked);
    if blocked {
        v["next"] = json!("retry_revocation");
    }
    v["addr"] = json!(peer.and_then(|p| p.addr));
    v["online"] = json!(s.online(id));
    if require_ready && v["ready"] != true {
        let (code, detail) = match v["phase"].as_str().unwrap_or_default() {
            "idle" => ("no_session", "当前没有活动会话"),
            "rejected" => ("rejected", "申请已被拒绝"),
            "revoked" => ("revoked", "互信已撤销"),
            "expired" => ("expired", "申请已过期"),
            "closed" => ("session_ended", "会话已经结束"),
            "failed" => ("connection_failed", "连接失败，请核对对端状态"),
            _ => ("wait_timeout", "等待到期，原会话仍在处理"),
        };
        v["ok"] = json!(false);
        v["code"] = json!(code);
        v["error"] = json!(v["message"]
            .as_str()
            .filter(|m| !m.is_empty())
            .unwrap_or(detail));
    }
    Ok(v)
}

pub fn validate_filter(query: &str, limit: usize) -> Result<()> {
    if !(1..=256).contains(&limit) || query.len() > 512 {
        return Err(problem(
            "invalid_arguments",
            "check_arguments",
            "数量应为 1 至 256，筛选内容不超过 512 字节",
        ));
    }
    Ok(())
}

fn folded(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

impl Node {
    /// Read only the current profile. A query never sends packets or picks
    /// the first result on behalf of a caller.
    pub fn devices(&self, query: &str, online: bool, ready: bool, limit: usize) -> Result<Value> {
        validate_filter(query, limit)?;
        let needle = folded(query);
        let mut s = self.state();
        s.tick();
        let known = s.me.peers();
        let ephemeral = s
            .links
            .iter()
            .filter(|(id, l)| l.phase.active() && !known.contains_key(*id))
            .map(|(id, l)| (id, &l.node));
        // Rank the lightweight references first. Building JSON for an entire
        // directory just to return the first few matches dominates large profiles.
        let mut rows = Vec::new();
        for (id, p) in known.iter().chain(ephemeral) {
            let available = s.online(id);
            let recent = s.links.get(id);
            let link = recent.filter(|l| l.phase.active());
            let is_ready = link.is_some_and(|l| l.phase == Phase::Ready);
            if (online && available != Some(true)) || (ready && !is_ready) {
                continue;
            }
            let name = s.display_name(id, p);
            let name_key = folded(name);
            if !needle.is_empty()
                && !id.contains(&needle)
                && !name_key.contains(&needle)
                && !p.os.contains(&needle)
                && !p.addr.is_some_and(|a| a.to_string().contains(&needle))
            {
                continue;
            }
            let rank = match link.map(|l| l.phase) {
                Some(Phase::Ready) => 0,
                Some(_) => 1,
                None if available == Some(true) => 2,
                None if available.is_none() => 3,
                _ => 4,
            };
            rows.push(((rank, name_key, id), name, p, available, recent));
        }
        let total = rows.len();
        if total > limit {
            rows.select_nth_unstable_by(limit, |a, b| a.0.cmp(&b.0));
            rows.truncate(limit);
        }
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut devices = Vec::with_capacity(rows.len());
        for ((_, _, id), name, peer, available, recent) in rows {
            let link = recent.filter(|l| l.phase.active());
            let blocked = s.pending_revocations.contains(id);
            let next = if blocked {
                "retry_revocation"
            } else if let Some(item) = recent {
                item.next()
            } else if peer.addr.is_some() {
                "reconnect"
            } else {
                "ask_peer"
            };
            let mut row = json!({
                "id": id, "name": name, "os": peer.os, "addr": peer.addr,
                "trusted": known.contains_key(id) && !blocked,
                "revocation_pending": blocked,
                "next": next,
                "last_phase": recent.filter(|l| !l.phase.active()).map(|l| l.phase),
                "online": available,
                "phase": link.map_or_else(|| json!("idle"), |l| json!(l.phase)),
                "session": link.map(|l| &l.session),
                "ready": link.is_some_and(|l| l.phase == Phase::Ready),
            });
            if let Some(active) = link {
                row["received"] = json!(active.received);
                row["sent"] = json!(active.sent);
                if let Some(board) = &active.board {
                    row["board"] = board.view(false);
                }
            }
            devices.push(row);
        }
        drop(s);
        let mut result = json!({
            "ok": true, "total": total, "truncated": total > limit,
            "refreshing": self.refresh_slot.available_permits() == 0,
            "terminal": false,
        });
        result["devices"] = Value::Array(devices);
        Ok(result)
    }
    pub async fn observe(
        &self,
        id: &str,
        expected: Option<&str>,
        seconds: u16,
        reconnect: bool,
    ) -> Result<Value> {
        self.observe_until(id, expected, seconds, reconnect, None)
            .await
    }

    /// Match current remote status on this session only. There is no implicit
    /// send, reconnect, new approval, or promise of an event history.
    pub async fn wait_signal(
        &self,
        id: &str,
        session: &str,
        value: Signal,
        seconds: u16,
    ) -> Result<Value> {
        self.observe_until(id, Some(session), seconds, false, Some(value))
            .await
    }
    async fn observe_until(
        &self,
        id: &str,
        expected: Option<&str>,
        seconds: u16,
        reconnect: bool,
        wanted: Option<Signal>,
    ) -> Result<Value> {
        validate_target(id)?;
        if seconds > 0 || wanted.is_some() {
            validate_duration(seconds)?;
        }
        let matched = |l: &Link| l.phase == Phase::Ready && wanted.is_none_or(|v| v == l.received);
        // A healthy session, a stale caller or a final result needs no waiter.
        // Do not create a new connection until a slot has actually been reserved.
        if seconds > 0 {
            let mut s = self.state();
            s.tick();
            let link = checked_link(&s, id, expected)?;
            let reusable = !reconnect
                || (s.me.peers().contains_key(id) && !s.pending_revocations.contains(id));
            if reusable && link.is_some_and(matched)
                || (!reconnect && link.is_none_or(|l| !l.phase.active()))
            {
                let mut result = inspect(&s, id, expected, true)?;
                if reconnect {
                    result["reused"] = json!(true);
                }
                return Ok(result);
            }
        }
        // Limit only the long waits, leaving capacity for status, signal and cleanup.
        let _slot = if seconds > 0 {
            Some(self.wait_slots.try_acquire().map_err(|_| {
                problem(
                    "wait_busy",
                    "check_status",
                    "等待请求较多，请先查询已有会话",
                )
            })?)
        } else {
            None
        };
        let deadline = Instant::now() + Duration::from_secs(seconds.into());
        let joined = if reconnect {
            Some(self.start_link(None, Some(id), true)?)
        } else {
            None
        };
        let mut session = joined
            .as_ref()
            .map(|j| j.session.clone())
            .or_else(|| expected.map(str::to_owned));
        let mut result = loop {
            let mut changed = {
                let mut s = self.state();
                s.tick();
                let link = checked_link(&s, id, session.as_deref())?;
                match link {
                    Some(l)
                        if seconds > 0
                            && l.phase.active()
                            && !matched(l)
                            && Instant::now() < deadline =>
                    {
                        if session.is_none() {
                            session = Some(l.session.clone());
                        }
                        l.transitions.subscribe()
                    }
                    _ => {
                        let mut response = inspect(&s, id, session.as_deref(), seconds > 0)?;
                        if wanted.is_some()
                            && link.is_some_and(|l| l.phase == Phase::Ready && !matched(l))
                        {
                            response["ok"] = json!(false);
                            response["code"] = json!("wait_timeout");
                            response["error"] = json!("等待到期，对方当前状态尚未匹配");
                            response["next"] = json!("wait");
                        }
                        break response;
                    }
                }
            };
            // Re-check under the lock after timeouts, state changes and replacement.
            let _ = timeout_at(deadline, changed.changed()).await;
        };
        if let Some(joined) = joined {
            result["reused"] = json!(joined.reused);
        }
        Ok(result)
    }
}
