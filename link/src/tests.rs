use crate::{
    identity::Invite,
    state::{Node, Phase, Signal},
};
use anyhow::Result;
use std::{
    net::Ipv4Addr,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};

struct Machine {
    node: Node,
    dir: tempfile::TempDir,
    id: String,
}
impl Machine {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let node = Node::load(dir.path())?;
        let id = node.state().me.id.clone();
        Ok(Self { node, dir, id })
    }
    async fn offer(&self) -> Result<Invite> {
        if self.node.state().host.is_some() {
            self.node.refresh_offer()?
        } else {
            self.node
                .listen(std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
                .await?
        }
        let state = self.node.state().snapshot(true);
        Invite::parse(state["host"]["invite"].as_str().unwrap())
    }
    async fn wait(&self, peer: &Self, phase: Phase) -> Result<()> {
        let start = Instant::now();
        loop {
            if self
                .node
                .state()
                .links
                .get(&peer.id)
                .is_some_and(|l| l.phase == phase)
            {
                return Ok(());
            }
            if start.elapsed() > Duration::from_secs(7) {
                let s = self.node.state();
                let l = s.links.get(&peer.id);
                anyhow::bail!(
                    "expected {phase:?} on {}, got {:?} {:?}",
                    &self.id[..6],
                    l.map(|l| l.phase),
                    l.map(|l| &l.message)
                )
            }
            sleep(Duration::from_millis(30)).await
        }
    }
    async fn pair(&self, client: &Self, permanent: bool) -> Result<String> {
        let code = self.offer().await?;
        let nonce = client.node.start_link(Some(code), None, true)?.session;
        self.wait(client, Phase::Pending).await?;
        self.node.state().approve(&client.id, &nonce, permanent)?;
        client.wait(self, Phase::Ready).await?;
        Ok(nonce)
    }
}
impl Drop for Machine {
    fn drop(&mut self) {
        self.node.shutdown()
    }
}
async fn fetch(port: u16, path: &str) -> Result<String> {
    let mut io = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    io.write_all(format!("GET /{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes())
        .await?;
    let mut out = String::new();
    timeout(Duration::from_secs(3), io.read_to_string(&mut out)).await??;
    Ok(out)
}
async fn released(port: u16) -> Result<()> {
    timeout(Duration::from_secs(2), async {
        loop {
            if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(25)).await
        }
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_approval_for_both_ends_and_maps() -> Result<()> {
    let a = Machine::new()?;
    let b = Machine::new()?;
    let invite = a.offer().await?;
    let nonce = b.node.start_link(Some(invite.clone()), None, true)?.session;
    for _ in 0..10 {
        let joined = b.node.start_link(Some(invite.clone()), None, true)?;
        assert_eq!(joined.session, nonce);
        assert!(joined.reused);
    }
    a.wait(&b, Phase::Pending).await?;
    assert!(b.node.map_status(&a.id, &nonce, 0).await.is_err());
    a.node.state().approve(&b.id, &nonce, true)?;
    b.wait(&a, Phase::Ready).await?;
    assert_eq!(a.node.state().links.len(), 1);
    assert!(a.node.state().me.peers().contains_key(&b.id));
    assert!(b.node.state().me.peers().contains_key(&a.id));
    let inbound = a.node.start_link(None, Some(&b.id), true)?;
    assert!(inbound.reused && inbound.session == nonce);
    let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    assert!(b
        .node
        .map_status(&a.id, &nonce, busy.local_addr()?.port())
        .await
        .is_err());
    let x = b.node.map_status(&a.id, &nonce, 0).await?;
    let p = x["port"].as_u64().unwrap() as u16;
    let co = b.node.map_status(&a.id, &nonce, 0).await?;
    assert_eq!(co["port"], p);
    assert_eq!(co["reused"], true);
    let other = a.node.map_status(&b.id, &nonce, 0).await?;
    let q = other["port"].as_u64().unwrap() as u16;
    let key = b.node.state().links[&a.id]
        .board
        .as_ref()
        .unwrap()
        .access
        .clone();
    assert!(fetch(p, "bad").await?.starts_with("HTTP/1.1 404"));
    assert!(fetch(p, &key).await?.contains(&a.id));
    let brief = b.node.state().snapshot(false).to_string();
    assert!(!brief.contains(&key) && !brief.contains(&invite.ticket));
    a.node.state().revoke(&b.id)?;
    b.wait(&a, Phase::Revoked).await?;
    assert!(a.node.state().me.peers().is_empty() && b.node.state().me.peers().is_empty());
    released(p).await?;
    released(q).await?;
    Ok(())
}

#[tokio::test]
async fn reopen_is_interactive_opt_in_and_never_changes_address() -> Result<()> {
    use crate::ipc::Action;
    let mut host = Machine::new()?;
    let other = Machine::new()?;
    let addr = host.offer().await?.addr;
    host.node.state().me.set_reopen(Some(addr))?;
    host.node.shutdown();
    released(addr.port()).await?;
    host.node = Node::load(host.dir.path())?;
    host.node.restore_interface().await;
    assert!(host.node.state().host.is_none(), "no paired device yet");
    host.node.listen(addr).await?;
    host.pair(&other, true).await?;
    host.node.shutdown();
    released(addr.port()).await?;
    let conflict = TcpListener::bind(addr).await?;
    host.node = Node::load(host.dir.path())?;
    host.node.restore_interface().await;
    assert!(host.node.state().host.is_none());
    assert!(!host.node.state().status.is_empty());
    drop(conflict);
    host.node.restore_interface().await;
    {
        let state = host.node.state();
        let listener = state.host.as_ref().unwrap();
        assert_eq!(listener.addr, addr);
        assert!(listener.offer.is_none());
    }
    host.node.act(Action::Pause, true).await?;
    released(addr.port()).await?;
    host.node = Node::load(host.dir.path())?;
    host.node.restore_interface().await;
    assert!(host.node.state().host.is_none());
    assert!(host.node.state().me.reopen().is_none());
    Ok(())
}

#[tokio::test]
async fn one_session_is_not_a_grant() -> Result<()> {
    let a = Machine::new()?;
    let b = Machine::new()?;
    let v = a.offer().await?;
    let nonce = b.node.start_link(Some(v.clone()), None, false)?.session;
    a.wait(&b, Phase::Pending).await?;
    assert!(a.node.state().approve(&b.id, &nonce, true).is_err());
    a.node.state().approve(&b.id, &nonce, false)?;
    b.wait(&a, Phase::Ready).await?;
    assert!(a.node.state().me.peers().is_empty() && b.node.state().me.peers().is_empty());
    a.node.state().end(&b.id, &nonce, Phase::Closed)?;
    b.wait(&a, Phase::Closed).await?;
    assert!(b.node.start_link(None, Some(&a.id), true).is_err());
    b.node.start_link(Some(v), None, true)?;
    b.wait(&a, Phase::Expired).await?;
    Ok(())
}
#[tokio::test]
async fn persistent_after_restart_and_verifies_identity() -> Result<()> {
    let mut a = Machine::new()?;
    let mut b = Machine::new()?;
    let nonce = a.pair(&b, true).await?;
    let addr = a.node.state().host.as_ref().unwrap().addr;
    b.node.state().end(&a.id, &nonce, Phase::Closed)?;
    a.wait(&b, Phase::Closed).await?;
    a.node.shutdown();
    b.node.shutdown();
    released(addr.port()).await?;
    a.node = Node::load(a.dir.path())?;
    b.node = Node::load(b.dir.path())?;
    a.node.listen(addr).await?;
    b.node.refresh_presence().await;
    assert!(b.node.state().presence[&a.id].0);
    let fresh = b.node.start_link(None, Some(&a.id), true)?.session;
    assert_ne!(nonce, fresh);
    b.wait(&a, Phase::Ready).await?;
    assert!(b.node.state().end(&a.id, &nonce, Phase::Closed).is_err());
    a.node.state().end(&b.id, &fresh, Phase::Closed)?;
    b.wait(&a, Phase::Closed).await?;
    a.node.shutdown();
    released(addr.port()).await?;
    let intruder = Machine::new()?;
    intruder.node.listen(addr).await?;
    b.node.start_link(None, Some(&a.id), true)?;
    b.wait(&a, Phase::Failed).await?;
    assert!(intruder.node.state().links.is_empty());
    Ok(())
}
#[tokio::test]
async fn independent_concurrent_participants_and_denial() -> Result<()> {
    let a = Machine::new()?;
    let b = Machine::new()?;
    let c = Machine::new()?;
    let session = a.pair(&b, true).await?;
    let secret = a.offer().await?;
    let denied = c.node.start_link(Some(secret), None, true)?.session;
    a.wait(&c, Phase::Pending).await?;
    a.node.state().end(&c.id, &denied, Phase::Rejected)?;
    c.wait(&a, Phase::Rejected).await?;
    a.wait(&b, Phase::Ready).await?;
    let fresh = a.pair(&c, true).await?;
    a.node.state().revoke(&c.id)?;
    c.wait(&a, Phase::Revoked).await?;
    assert!(a.node.state().end(&c.id, &fresh, Phase::Closed).is_err());
    // Use the same send-and-wake path as both the CLI and the desktop.
    a.node
        .act(
            crate::ipc::Action::Signal {
                id: b.id.clone(),
                session: session.clone(),
                value: Signal::Received,
            },
            false,
        )
        .await?;
    timeout(Duration::from_millis(1450), async {
        loop {
            {
                let s = b.node.state();
                let other = &s.links[&a.id];
                assert_eq!(other.phase, Phase::Ready);
                assert_eq!(other.session, session);
                if other.received == Signal::Received {
                    break;
                }
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn manipulated_invite_and_stale_request_cannot_grant() -> Result<()> {
    let a = Machine::new()?;
    let b = Machine::new()?;
    let mut invite = a.offer().await?;
    invite.ticket = crate::identity::token();
    b.node.start_link(Some(invite), None, true)?;
    b.wait(&a, Phase::Expired).await?;
    assert!(a.node.state().links.is_empty());
    let nonce = b
        .node
        .start_link(Some(a.offer().await?), None, true)?
        .session;
    a.wait(&b, Phase::Pending).await?;
    {
        let mut s = a.node.state();
        s.session_mut(&b.id, &nonce)?.created = Instant::now() - Duration::from_secs(100);
        assert!(s.approve(&b.id, &nonce, true).is_err());
    }
    b.wait(&a, Phase::Expired).await?;
    assert!(a.node.state().me.peers().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_session_resumes_without_losing_local_board() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let session = host.pair(&guest, false).await?;
    let mapping = guest.node.map_status(&host.id, &session, 0).await?;
    host.node
        .drop_next
        .store(true, std::sync::atomic::Ordering::SeqCst);
    timeout(Duration::from_secs(8), async {
        loop {
            let restored = {
                let s = host.node.state();
                let link = &s.links[&guest.id];
                assert_eq!(link.session, session);
                link.epoch > 0 && link.attached && link.phase == Phase::Ready
            };
            if restored {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await?;
    guest.wait(&host, Phase::Ready).await?;
    let again = guest.node.map_status(&host.id, &session, 0).await?;
    assert_eq!(again["port"], mapping["port"]);
    assert_eq!(again["reused"], true);
    assert!(host.node.state().me.peers().is_empty());
    {
        let mut state = guest.node.state();
        let l = state.session_mut(&host.id, &session)?;
        l.transition(Phase::Recovering);
        l.seen = Instant::now() - crate::state::GRACE - Duration::from_secs(1);
        state.tick();
        assert_eq!(state.links[&host.id].phase, Phase::Failed);
    }
    released(mapping["port"].as_u64().unwrap() as u16).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn immediate_reconnect_does_not_lose_to_an_old_socket() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let mut session = host.pair(&guest, true).await?;
    for _ in 0..4 {
        guest.node.state().end(&host.id, &session, Phase::Closed)?;
        let new = guest.node.start_link(None, Some(&host.id), true)?.session;
        assert_ne!(new, session);
        guest.wait(&host, Phase::Ready).await?;
        assert_eq!(host.node.state().links[&guest.id].session, new);
        assert!(guest
            .node
            .state()
            .end(&host.id, &session, Phase::Closed)
            .is_err());
        session = new;
    }
    guest.node.state().end(&host.id, &session, Phase::Closed)?;
    host.wait(&guest, Phase::Closed).await?;
    guest
        .node
        .start_link(Some(host.offer().await?), None, false)?;
    guest.wait(&host, Phase::Ready).await?;
    assert!(!host.node.state().links[&guest.id].permanent);
    assert!(host.node.state().me.peers().contains_key(&guest.id));
    Ok(())
}

#[tokio::test]
async fn revocation_is_scoped_and_stale_approval_is_blocked() -> Result<()> {
    let host = Machine::new()?;
    let former = Machine::new()?;
    let newcomer = Machine::new()?;
    host.pair(&former, true).await?;
    let invitation = host.offer().await?;
    let other_cert = newcomer.node.state().me.certificate().to_owned();
    {
        let mut state = host.node.state();
        state
            .host
            .as_mut()
            .unwrap()
            .offer
            .as_mut()
            .unwrap()
            .candidate = Some(other_cert);
        state.revoke(&former.id)?;
        assert!(state.host.as_ref().unwrap().offer.is_some());
    }
    let session = newcomer
        .node
        .start_link(Some(invitation), None, true)?
        .session;
    host.wait(&newcomer, Phase::Pending).await?;
    {
        let mut s = host.node.state();
        s.session_mut(&newcomer.id, &session)?.attached = false;
        assert!(s.approve(&newcomer.id, &session, true).is_err());
        s.session_mut(&newcomer.id, &session)?.seen = Instant::now() - Duration::from_secs(7);
        s.tick();
        assert_eq!(s.links[&newcomer.id].phase, Phase::Expired);
        assert!(s.me.peers().is_empty());
    }
    newcomer.wait(&host, Phase::Expired).await?;
    former.wait(&host, Phase::Revoked).await
}

#[tokio::test]
async fn presence_is_coalesced_and_cli_cannot_grant_trust() -> Result<()> {
    use crate::ipc::{Action, Choice};
    let a = Machine::new()?;
    let b = Machine::new()?;
    let session = b
        .node
        .start_link(Some(a.offer().await?), None, true)?
        .session;
    a.wait(&b, Phase::Pending).await?;
    let action = Action::Decide {
        id: b.id.clone(),
        session: session.clone(),
        choice: Choice::Trust,
    };
    assert!(a.node.act(action, false).await.is_err());
    assert!(a.node.state().me.peers().is_empty());
    let slot = a.node.refresh_slot.clone().try_acquire_owned()?;
    assert_eq!(a.node.act(Action::Refresh, false).await?["reused"], true);
    drop(slot);
    assert_eq!(
        a.node.act(Action::Refresh, false).await?["refreshing"],
        false
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_fixed_port_is_shared_and_old_cleanup_is_harmless() -> Result<()> {
    let host = Machine::new()?;
    let b = Machine::new()?;
    let sid = host.pair(&b, true).await?;
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await?
        .local_addr()?
        .port();
    let map = || b.node.map_status(&host.id, &sid, port);
    let (a, c, d, e) = tokio::try_join!(map(), map(), map(), map())?;
    let results = [a, c, d, e];
    assert_eq!(results.iter().filter(|v| v["reused"] == false).count(), 1);
    assert!(results
        .iter()
        .all(|v| v["mapping_id"] == results[0]["mapping_id"] && v["port"] == port));
    let id = results[0]["mapping_id"].as_str().unwrap();
    assert!(!b.node.state().snapshot(true)["links"][0]["board"]["url"]
        .as_str()
        .unwrap()
        .contains(id));
    b.node.unmap(&host.id, &sid, port, Some(id)).await?;
    let fresh = map().await?;
    assert_ne!(fresh["mapping_id"], id);
    assert_eq!(fresh["mapping_id_required"], true);
    let no_id = b.node.unmap(&host.id, &sid, port, None).await.unwrap_err();
    assert_eq!(crate::error(no_id)["code"], "mapping_id_required");
    let stale = b
        .node
        .unmap(&host.id, &sid, port, Some(id))
        .await
        .unwrap_err();
    assert_eq!(crate::error(stale)["code"], "stale_mapping");
    assert!(map().await?["reused"] == true);
    b.node
        .unmap(&host.id, &sid, port, fresh["mapping_id"].as_str())
        .await?;
    assert_eq!(
        b.node.unmap(&host.id, &sid, port, None).await?["already_closed"],
        true
    );
    released(port).await
}

#[tokio::test]
async fn wait_is_read_only_and_survives_timeout_then_approval() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let code = host.offer().await?;
    let sid = guest
        .node
        .start_link(Some(code.clone()), None, false)?
        .session;
    host.wait(&guest, Phase::Pending).await?;
    let status = host.node.observe(&guest.id, None, 0, false).await?;
    assert_eq!(status["next"], "review_locally");
    assert_eq!(status["ready"], false);
    assert!(!status.to_string().contains(&code.ticket));
    let timed = guest.node.observe(&host.id, Some(&sid), 1, false).await?;
    assert_eq!(timed["ok"], false);
    assert_eq!(timed["code"], "wait_timeout");
    assert_eq!(timed["session"], sid);
    assert_eq!(timed["next"], "wait");
    let wait = || guest.node.observe(&host.id, Some(&sid), 3, false);
    let approval = async {
        sleep(Duration::from_millis(30)).await;
        host.node.state().approve(&guest.id, &sid, false)
    };
    let (a, b, ()) = tokio::try_join!(wait(), wait(), approval)?;
    for response in [a, b] {
        assert_eq!(response["ready"], true);
        assert_eq!(response["session"], sid);
        assert_eq!(response["trusted"], false);
    }
    assert_eq!(guest.node.wait_slots.available_permits(), 12);
    Ok(())
}

#[tokio::test]
async fn wait_returns_denial_and_never_follows_a_replacement() -> Result<()> {
    let a = Machine::new()?;
    let b = Machine::new()?;
    let sid = b
        .node
        .start_link(Some(a.offer().await?), None, true)?
        .session;
    a.wait(&b, Phase::Pending).await?;
    let (r, ()) = tokio::try_join!(b.node.observe(&a.id, Some(&sid), 4, false), async {
        sleep(Duration::from_millis(40)).await;
        a.node.state().end(&b.id, &sid, Phase::Rejected)
    })?;
    assert_eq!(r["code"], "rejected");
    assert_eq!(r["next"], "stop");
    let next = b
        .node
        .start_link(Some(a.offer().await?), None, true)?
        .session;
    a.wait(&b, Phase::Pending).await?;
    let (r, ()) = tokio::join!(b.node.observe(&a.id, Some(&next), 3, false), async {
        sleep(Duration::from_millis(40)).await;
        let mut state = b.node.state();
        let row = state.links.get_mut(&a.id).unwrap();
        row.session = "replacement".into();
        row.transition(Phase::Ready);
    });
    assert_eq!(crate::error(r.unwrap_err())["code"], "stale_session");
    Ok(())
}

#[tokio::test]
async fn trusted_only_and_cancel_do_not_issue_or_tear_down_existing_sessions() -> Result<()> {
    use crate::ipc::Action;
    let a = Machine::new()?;
    let b = Machine::new()?;
    let c = Machine::new()?;
    let trusted = |port| Action::Listen {
        ip: Ipv4Addr::LOCALHOST,
        port,
        reopen: true,
        trusted_only: true,
    };
    assert!(a.node.act(trusted(0), true).await.is_err());
    let sid = a.pair(&b, true).await?;
    let stale = a.offer().await?;
    assert!(a.node.act(Action::CancelInvite, false).await.is_err());
    a.node.act(Action::CancelInvite, true).await?;
    c.node.start_link(Some(stale), None, true)?;
    c.wait(&a, Phase::Expired).await?;
    assert_eq!(
        b.node.observe(&a.id, Some(&sid), 0, false).await?["ready"],
        true
    );
    let port = a.node.state().host.as_ref().unwrap().addr.port();
    a.node.act(Action::Pause, true).await?;
    b.wait(&a, Phase::Closed).await?;
    released(port).await?;
    assert!(a.node.act(trusted(port), false).await.is_err());
    a.node.act(trusted(port), true).await?;
    assert!(a.node.state().snapshot(true)["host"]["invite"].is_null());
    b.node.state().me.rename("现场 · 新名称")?;
    let v = b.node.observe(&a.id, None, 4, true).await?;
    assert_eq!(v["ready"], true);
    assert_eq!(v["reused"], false);
    assert_ne!(v["session"], sid);
    assert_eq!(
        a.node.state().snapshot(false)["peers"][0]["name"],
        "现场 · 新名称"
    );
    assert_eq!(
        crate::identity::Identity::load(a.dir.path())?.peers()[&b.id].name,
        "现场 · 新名称"
    );
    Ok(())
}

#[tokio::test]
async fn recovery_suppresses_previous_presence_and_forbids_stale_status() -> Result<()> {
    let a = Machine::new()?;
    let b = Machine::new()?;
    let sid = a.pair(&b, true).await?;
    b.node.map_status(&a.id, &sid, 0).await?;
    let (port, key) = {
        let mut state = b.node.state();
        state.presence.insert(a.id.clone(), (true, Instant::now()));
        let l = state.session_mut(&a.id, &sid)?;
        l.transition(Phase::Recovering);
        let map = l.board.as_ref().unwrap();
        (map.port, map.access.clone())
    };
    let target = b.node.observe(&a.id, Some(&sid), 0, false).await?;
    assert!(target["online"].is_null());
    assert_eq!(target["ready"], false);
    assert!(target["remaining_seconds"].as_u64().unwrap() <= 35);
    assert!(target["board"]["url"].is_null());
    assert!(!target.to_string().contains(&key));
    assert!(fetch(port, &key).await?.starts_with("HTTP/1.1 503"));
    Ok(())
}

#[tokio::test]
async fn device_results_are_bounded_distinct_and_exclude_private_fields() -> Result<()> {
    let host = Machine::new()?;
    let a = Machine::new()?;
    let b = Machine::new()?;
    for peer in [&a, &b] {
        peer.node.state().me.rename("同名 设备")?;
    }
    let sid = host.pair(&a, true).await?;
    host.pair(&b, false).await?;
    host.node.map_status(&a.id, &sid, 0).await?;
    let first = host.node.devices("同名设备", true, false, 1)?;
    assert_eq!(first["total"], 2);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["devices"].as_array().unwrap().len(), 1);
    let query = format!("{} {}", &a.id[..4], &a.id[4..12]).to_uppercase();
    let result = host.node.devices(&query, true, false, 2)?;
    assert_eq!(result["truncated"], false);
    assert_eq!(result["devices"][0]["id"], a.id);
    assert_eq!(result["devices"][0]["session"], sid);
    assert_eq!(result["devices"][0]["ready"], true);
    let raw = result.to_string();
    assert!(result["devices"][0]["board"]["mapping_id"].is_string());
    assert!(result["devices"][0]["board"].get("url").is_none());
    for k in ["invite", "ticket", "cert", "access", "url", "mapping_id"] {
        assert!(result.get(k).is_none() && result["devices"][0].get(k).is_none());
    }
    let inspect = host.node.observe(&a.id, Some(&sid), 1, false).await?;
    assert!(raw.len() < host.node.state().snapshot(false).to_string().len());
    assert_eq!(inspect["board"]["mapping_id"].as_str().unwrap().len(), 32);
    assert!(inspect["board"]["url"].is_null());
    assert!(host.node.devices("", false, false, 0).is_err());
    host.node.state().end(&a.id, &sid, Phase::Closed)?;
    assert_eq!(host.node.devices("", true, false, 12)?["total"], 1);
    let x = host.node.devices("", false, false, 12)?;
    assert_eq!(x["total"], 2);
    assert_eq!(x["devices"][1]["phase"], "idle");
    assert_eq!(x["devices"][1]["last_phase"], "closed");
    assert_eq!(x["devices"][1]["next"], "stop");
    assert_eq!(x["devices"][0]["next"], "use_session");
    Ok(())
}

#[tokio::test]
async fn wait_capacity_never_starts_unowned_connections() -> Result<()> {
    let a = Machine::new()?;
    let b = Machine::new()?;
    let sid = a.pair(&b, true).await?;
    let permits = b.node.wait_slots.acquire_many(12).await?;
    assert_eq!(
        b.node.observe(&a.id, Some(&sid), 4, false).await?["ready"],
        true
    );
    let reused = b.node.observe(&a.id, None, 4, true).await?;
    assert_eq!(reused["session"], sid);
    assert_eq!(reused["reused"], true);
    let stale = b
        .node
        .observe(&a.id, Some("old"), 4, false)
        .await
        .unwrap_err();
    assert_eq!(crate::error(stale)["code"], "stale_session");
    assert_eq!(
        b.node.observe(&a.id, Some(&sid), 0, false).await?["ready"],
        true
    );
    b.node.state().end(&a.id, &sid, Phase::Closed)?;
    a.wait(&b, Phase::Closed).await?;
    let result = b.node.observe(&a.id, None, 1, true).await.unwrap_err();
    assert_eq!(crate::error(result)["code"], "wait_busy");
    assert_eq!(b.node.state().links[&a.id].phase, Phase::Closed);
    drop(permits);
    let resumed = b.node.observe(&a.id, None, 4, true).await?;
    assert_eq!(resumed["ready"], true);
    assert_ne!(resumed["session"], sid);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn normal_exit_lets_both_sides_finish_and_release_resources() -> Result<()> {
    for close_guest in [true, false] {
        let host = Machine::new()?;
        let guest = Machine::new()?;
        let sid = host.pair(&guest, false).await?;
        let (closing, survivor) = if close_guest {
            (&guest, &host)
        } else {
            (&host, &guest)
        };
        let board = survivor.node.map_status(&closing.id, &sid, 0).await?;
        assert_eq!(closing.node.transports.receiver_count(), 1);
        closing.node.shutdown();
        timeout(
            Duration::from_millis(1800),
            closing.node.transports.closed(),
        )
        .await?;
        timeout(
            Duration::from_millis(500),
            survivor.wait(closing, Phase::Closed),
        )
        .await??;
        let v = survivor
            .node
            .observe(&closing.id, Some(&sid), 0, false)
            .await?;
        assert!(v["board"].is_null());
        released(board["port"].as_u64().unwrap() as u16).await?;
    }
    Ok(())
}

#[tokio::test]
async fn delayed_reply_cannot_revive_a_timed_out_connection() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, true).await?;
    let port = guest.node.map_status(&host.id, &sid, 0).await?["port"]
        .as_u64()
        .unwrap() as u16;
    {
        let mut s = guest.node.state();
        let link = s.session_mut(&host.id, &sid)?;
        link.seen = Instant::now() - crate::state::GRACE - Duration::from_secs(1);
        assert!(!link.active_now());
        assert_eq!(link.phase, Phase::Failed);
    }
    released(port).await?;
    host.wait(&guest, Phase::Closed).await?;
    assert_eq!(
        guest.node.observe(&host.id, Some(&sid), 1, false).await?["code"],
        "connection_failed"
    );
    Ok(())
}

#[tokio::test]
async fn partial_board_reads_are_cancelled_on_unmap() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, false).await?;
    let m = guest.node.map_status(&host.id, &sid, 0).await?;
    let port = m["port"].as_u64().unwrap() as u16;
    let mut io = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    io.write_all(b"GET /partial HTTP/1.1\r\n").await?;
    sleep(Duration::from_millis(50)).await;
    guest
        .node
        .unmap(&host.id, &sid, port, m["mapping_id"].as_str())
        .await?;
    let mut byte = [0u8; 1];
    assert!(matches!(
        timeout(Duration::from_millis(750), io.read(&mut byte)).await?,
        Ok(0) | Err(_)
    ));
    assert!(guest.node.observe(&host.id, Some(&sid), 0, false).await?["board"].is_null());
    released(port).await?;
    Ok(())
}

#[tokio::test]
async fn replacement_can_use_its_own_slot_at_capacity_and_exit_stops_listening() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    host.pair(&guest, true).await?;
    {
        let mut s = host.node.state();
        let row = s.links[&guest.id].node.clone();
        let addr = s.host.as_ref().unwrap().addr;
        for i in 1..crate::state::LIMIT {
            s.links.insert(
                format!("synthetic-{i}"),
                crate::state::Link::new(row.clone(), false, format!("s{i}"), false, addr),
            );
        }
        assert!(s.check_limit("extra").is_err());
        assert!(s.check_limit(&guest.id).is_ok());
    }
    host.node.shutdown();
    assert!(host.offer().await.is_err());
    Ok(())
}

#[tokio::test]
async fn unsaved_revocation_reports_retry_until_saved() -> Result<()> {
    use crate::{identity::Peer, state::Link};

    let owner = Machine::new()?;
    let peer = Machine::new()?;
    let id = &peer.id;
    let record = Peer {
        cert: peer.node.state().me.certificate().into(),
        name: "测试设备".into(),
        os: "linux".into(),
        addr: None,
    };
    let node = &owner.node;
    node.state().me.trust(id, record.clone())?;
    let link = Link::new(record, false, "s".into(), true, "127.0.0.1:41866".parse()?);
    node.state().links.insert(id.clone(), link);

    let path = owner.dir.path().join("identity.bin");
    let backup = owner.dir.path().join("saved.bin");
    std::fs::rename(&path, &backup)?;
    std::fs::create_dir(&path)?;
    let failure = crate::error(node.state().revoke(id).unwrap_err());
    assert_eq!(failure["code"], "revocation_pending");
    let status = node.observe(id, Some("s"), 0, false).await?;
    let wait = node.observe(id, Some("s"), 1, false).await?;
    assert_eq!(status["ok"], true);
    assert_eq!(status["message"], failure["error"]);
    assert_eq!(wait["ok"], false);
    assert_eq!(wait["next"], "retry_revocation");
    assert_eq!(wait["error"], failure["error"]);
    assert_eq!(wait["code"], "revoked");
    for ui in [false, true] {
        let snapshot = node.state().snapshot(ui);
        assert_eq!(snapshot["links"][0]["next"], "retry_revocation");
        assert_eq!(snapshot["links"][0]["message"], failure["error"]);
    }
    std::fs::remove_dir(&path)?;
    std::fs::rename(&backup, &path)?;
    // The failed save left the old grant on disk. Retry against that profile.
    let disk = crate::identity::Identity::load(owner.dir.path())?;
    assert!(disk.peers().contains_key(id));
    node.state().revoke(id)?;
    let saved = node.observe(id, Some("s"), 0, false).await?;
    assert_eq!(saved["next"], "stop");
    assert_eq!(saved["revocation_pending"], false);
    assert_ne!(saved["message"], failure["error"]);
    let restarted = Node::load(owner.dir.path())?;
    assert_eq!(restarted.state().me.id, owner.id);
    assert_eq!(restarted.devices(id, false, false, 1)?["total"], 0);
    Ok(())
}

#[tokio::test]
async fn revocation_stops_access_even_when_the_profile_cannot_be_saved() -> Result<()> {
    for host_revokes in [true, false] {
        let host = Machine::new()?;
        let guest = Machine::new()?;
        let sid = host.pair(&guest, true).await?;
        let (owner, peer) = if host_revokes {
            (&host, &guest)
        } else {
            (&guest, &host)
        };
        let result = owner.node.map_status(&peer.id, &sid, 0).await?;
        let port = result["port"].as_u64().unwrap() as u16;
        // A directory at the identity's destination simulates a write error on
        // both Windows and Unix without changing any permissions on the machine.
        let dest = owner.dir.path().join("identity.bin");
        let saved = owner.dir.path().join("old.bin");
        std::fs::rename(&dest, &saved)?;
        std::fs::create_dir(&dest)?;
        assert!(owner.node.state().revoke(&peer.id).is_err());
        let brief = owner.node.observe(&peer.id, Some(&sid), 0, false).await?;
        assert_eq!(brief["phase"], "revoked");
        assert_eq!(brief["trusted"], false);
        assert_eq!(brief["revocation_pending"], true);
        assert!(brief["board"].is_null());
        let blocked = owner
            .node
            .observe(&peer.id, None, 1, true)
            .await
            .unwrap_err();
        assert_eq!(crate::error(blocked)["code"], "revocation_pending");
        assert_eq!(owner.node.devices("", true, false, 12)?["total"], 0);
        assert_eq!(
            owner.node.devices("", false, false, 12)?["devices"][0]["next"],
            "retry_revocation"
        );
        released(port).await?;
        peer.wait(owner, Phase::Revoked).await?;
        std::fs::remove_dir(&dest)?;
        std::fs::rename(&saved, &dest)?;
        owner.node.state().revoke(&peer.id)?;
        let after = owner.node.state().snapshot(true);
        assert_eq!(after["peers"].as_array().unwrap().len(), 0);
        assert_eq!(after["notice"], "");
        assert!(crate::identity::Identity::load(owner.dir.path())?
            .peers()
            .is_empty());
    }
    Ok(())
}

// Refuse a false "closed": do not yield to the executor between the state
// transition and a new owner binding the same port.
#[tokio::test]
async fn synchronously_release_revoked_mapping_before_return() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, true).await?;
    let m = host.node.map_status(&guest.id, &sid, 0).await?;
    let port = m["port"].as_u64().unwrap() as u16;
    let mut state = host.node.state();
    state.revoke(&guest.id)?;
    assert_eq!(state.links[&guest.id].phase, Phase::Revoked);
    let _bound = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    Ok(())
}

#[tokio::test]
async fn synchronously_release_paused_listener_before_return() -> Result<()> {
    let host = Machine::new()?;
    let addr = host.offer().await?.addr;
    host.node.state().pause();
    let _bound = std::net::TcpListener::bind(addr)?;
    Ok(())
}

#[tokio::test]
async fn desktop_poll_is_exact_and_replacing_any_invite_is_visible() -> Result<()> {
    use crate::ipc::Action;
    let host = Machine::new()?;
    let node = &host.node;
    let full = node.act(Action::Snapshot, true).await?;
    let revision = full["revision"].as_u64().unwrap();
    let unchanged = node.act(Action::Poll { revision }, true).await?;
    assert_eq!(unchanged["unchanged"], true);
    assert_eq!(unchanged.as_object().unwrap().len(), 3);
    assert!(node.act(Action::Poll { revision }, false).await.is_err());
    assert!(node
        .act(Action::Snapshot, false)
        .await?
        .get("revision")
        .is_none());
    let recovered = node
        .act(
            Action::Poll {
                revision: revision + 1000,
            },
            true,
        )
        .await?;
    assert_eq!(recovered["name"], full["name"]);
    let revision = recovered["revision"].as_u64().unwrap();
    host.offer().await?;
    let a = node.act(Action::Poll { revision }, true).await?;
    let revision = a["revision"].as_u64().unwrap();
    node.refresh_offer()?;
    let b = node.act(Action::Poll { revision }, true).await?;
    assert!(a["host"]["invite"].is_string());
    assert_ne!(a["host"]["invite"], b["host"]["invite"]);
    let revision = b["revision"].as_u64().unwrap();
    node.act(Action::CancelInvite, true).await?;
    let c = node.act(Action::Poll { revision }, true).await?;
    assert_eq!(c["host"]["offering"], false);
    let revision = c["revision"].as_u64().unwrap();
    let busy = node.refresh_slot.acquire().await?;
    let v = node.act(Action::Poll { revision }, true).await?;
    assert_eq!(v["refreshing"], true);
    drop(busy);
    let revision = v["revision"].as_u64().unwrap();
    assert_eq!(
        node.act(Action::Poll { revision }, true).await?["refreshing"],
        false
    );
    Ok(())
}

#[tokio::test]
async fn directory_and_session_updates_always_invalidate_the_desktop_view() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, true).await?;
    let revision = host.node.state().desktop_snapshot(None, false)["revision"]
        .as_u64()
        .unwrap();
    let mapping = host.node.map_status(&guest.id, &sid, 0).await?;
    let view = host.node.state().desktop_snapshot(Some(revision), false);
    assert_eq!(
        view["links"][0]["board"]["mapping_id"],
        mapping["mapping_id"]
    );
    let revision = view["revision"].as_u64().unwrap();
    let mut s = host.node.state();
    s.session_mut(&guest.id, &sid)?.received = Signal::Available;
    let v = s.desktop_snapshot(Some(revision), false);
    assert_eq!(v["links"][0]["received"], "available");
    let revision = v["revision"].as_u64().unwrap();
    s.end(&guest.id, &sid, Phase::Closed)?;
    let v = s.desktop_snapshot(Some(revision), false);
    assert_eq!(v["links"][0]["phase"], "closed");
    assert!(v["links"][0]["board"].is_null());
    let revision = v["revision"].as_u64().unwrap();
    s.presence.insert(guest.id.clone(), (true, Instant::now()));
    let active = s.desktop_snapshot(Some(revision), false);
    assert_eq!(active["peers"][0]["online"], true);
    let revision = active["revision"].as_u64().unwrap();
    s.pending_revocations.insert(guest.id.clone());
    let blocked = s.desktop_snapshot(Some(revision), false);
    assert_eq!(blocked["peers"][0]["revocation_pending"], true);
    let revision = blocked["revision"].as_u64().unwrap();
    s.revoke(&guest.id)?;
    let removed = s.desktop_snapshot(Some(revision), false);
    assert_eq!(removed["peers"].as_array().unwrap().len(), 0);
    s.me.sync_pending = true;
    let warning = s.desktop_snapshot(removed["revision"].as_u64(), false);
    assert!(warning["notice"].as_str().unwrap().contains("目录同步"));
    s.me.rename("已恢复保存")?;
    let updated = s.desktop_snapshot(warning["revision"].as_u64(), false);
    assert_eq!(updated["notice"], "");
    Ok(())
}

#[tokio::test]
async fn peer_changes_arrive_before_a_heartbeat_even_during_full_duplex_updates() -> Result<()> {
    use crate::ipc::Action;
    let host = Machine::new()?;
    let client = Machine::new()?;
    let sid = host.pair(&client, true).await?;
    let signal = |id: &str, value| Action::Signal {
        id: id.into(),
        session: sid.clone(),
        value,
    };
    for i in 0..15 {
        let (one, two) = if i % 2 == 0 {
            (Signal::NeedHelp, Signal::Available)
        } else {
            (Signal::Finished, Signal::Received)
        };
        let (a, b) = tokio::join!(
            host.node.act(signal(&client.id, one), false),
            client.node.act(signal(&host.id, two), false)
        );
        a?;
        b?;
        timeout(Duration::from_secs(2), async {
            loop {
                if host.node.state().links[&client.id].received == two
                    && client.node.state().links[&host.id].received == one
                {
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
    }
    sleep(Duration::from_millis(70)).await;
    host.node
        .act(signal(&client.id, Signal::None), false)
        .await?;
    timeout(Duration::from_millis(1000), async {
        while client.node.state().links[&host.id].received != Signal::None {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    host.node.state().revoke(&client.id)?;
    client.wait(&host, Phase::Revoked).await?;
    assert!(client.node.state().me.peers().is_empty());
    Ok(())
}

#[tokio::test]
async fn waiting_for_a_peer_signal_is_session_bound_and_cancellable() -> Result<()> {
    use crate::ipc::Action;
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, true).await?;
    let wait = |value| guest.node.wait_signal(&host.id, &sid, value, 5);
    let signal = |value| {
        host.node.act(
            Action::Signal {
                id: guest.id.clone(),
                session: sid.clone(),
                value,
            },
            false,
        )
    };
    let (a, b, change) = tokio::join!(wait(Signal::Available), wait(Signal::Available), async {
        sleep(Duration::from_millis(20)).await;
        assert_eq!(guest.node.wait_slots.available_permits(), 10);
        signal(Signal::Available).await
    });
    change?;
    for result in [a?, b?] {
        assert_eq!(result["ready"], true);
        assert_eq!(result["received"], "available");
        assert_eq!(result["session"], sid);
    }
    {
        let _all = guest.node.wait_slots.acquire_many(12).await?;
        assert_eq!(wait(Signal::Available).await?["ok"], true);
        assert_eq!(
            crate::error(wait(Signal::Finished).await.unwrap_err())["code"],
            "wait_busy"
        );
    }
    assert!(timeout(Duration::from_millis(20), wait(Signal::Received))
        .await
        .is_err());
    assert_eq!(guest.node.wait_slots.available_permits(), 12);
    let (ended, closed) = tokio::join!(wait(Signal::Received), async {
        sleep(Duration::from_millis(20)).await;
        guest.node.state().end(&host.id, &sid, Phase::Closed)
    });
    closed?;
    assert_eq!(ended?["code"], "session_ended");
    assert_eq!(guest.node.wait_slots.available_permits(), 12);
    Ok(())
}

#[tokio::test]
async fn occupied_listen_port_keeps_the_retry_local_and_allocates_no_invite() -> Result<()> {
    use crate::ipc::Action;
    let m = Machine::new()?;
    let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let listen = |port| {
        m.node.act(
            Action::Listen {
                ip: Ipv4Addr::LOCALHOST,
                port,
                trusted_only: false,
                reopen: true,
            },
            true,
        )
    };
    let e = crate::error(listen(busy.local_addr()?.port()).await.unwrap_err());
    assert_eq!(e["code"], "port_unavailable");
    assert!(m.node.state().host.is_none());
    assert!(m.node.state().me.reopen().is_none());
    listen(0).await?;
    let chosen = m.node.state().me.reopen().unwrap();
    assert_ne!(chosen.port(), busy.local_addr()?.port());
    m.node.act(Action::Pause, true).await?;
    TcpListener::bind(chosen).await?;
    Ok(())
}

#[tokio::test]
async fn temporary_peer_does_not_change_trust_with_a_wait_option() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, false).await?;
    for wait in [0, 3] {
        let e = guest
            .node
            .observe(&host.id, None, wait, true)
            .await
            .unwrap_err();
        assert_eq!(crate::error(e)["code"], "not_trusted");
        assert_eq!(
            guest
                .node
                .observe(&host.id, Some(&sid), wait, false)
                .await?["ready"],
            true
        );
    }
    assert!(guest.node.state().me.peers().is_empty());
    Ok(())
}

#[tokio::test]
async fn live_name_and_visible_latency_follow_the_same_cursor() -> Result<()> {
    use crate::ipc::Action;
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, true).await?;
    let revision = guest.node.state().desktop_snapshot(None, false)["revision"]
        .as_u64()
        .unwrap();
    host.node
        .act(
            Action::Rename {
                name: " 新名称 ".into(),
            },
            true,
        )
        .await?;
    timeout(Duration::from_secs(2), async {
        while guest.node.state().links[&host.id].node.name != "新名称" {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    let query = guest.node.devices("新名称", false, true, 12)?;
    assert_eq!(query["total"], 1);
    let mut s = guest.node.state();
    s.session_mut(&host.id, &sid)?.latency = Some(20);
    let view = s.desktop_snapshot(Some(revision), false);
    assert_eq!(view["peers"][0]["name"], query["devices"][0]["name"]);
    let cursor = view["revision"].as_u64();
    for v in [21, 22] {
        s.session_mut(&host.id, &sid)?.latency = Some(v);
        assert_eq!(s.desktop_snapshot(cursor, false)["unchanged"], true);
    }
    s.session_mut(&host.id, &sid)?.latency = Some(23);
    assert_eq!(s.desktop_snapshot(cursor, false)["links"][0]["rtt_ms"], 23);
    s.end(&host.id, &sid, Phase::Closed)?;
    assert_eq!(s.snapshot(false)["peers"][0]["name"], "新名称");
    let saved = crate::identity::Identity::load(guest.dir.path())?;
    assert_eq!(saved.peers()[&host.id].name, "新名称");
    assert_eq!(saved.peers()[&host.id].addr, s.links[&host.id].node.addr);
    Ok(())
}
#[tokio::test]
async fn stale_presence_does_not_overwrite_a_new_connection_or_a_revocation() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, true).await?;
    guest.node.state().end(&host.id, &sid, Phase::Closed)?;
    host.wait(&guest, Phase::Closed).await?;
    guest.node.refresh_presence().await;
    assert_eq!(guest.node.state().online(&host.id), Some(true));
    let addr = host.node.state().host.as_ref().unwrap().addr;
    host.node.state().pause();
    let waiting = TcpListener::bind(addr).await?;
    for revoke in [false, true] {
        let refresh = guest.node.refresh_presence();
        let intervene = async {
            let (socket, _) = waiting.accept().await?;
            {
                let mut s = guest.node.state();
                s.presence.remove(&host.id);
                if revoke {
                    s.revoke(&host.id)?;
                } else {
                    let l = s.session_mut(&host.id, &sid)?;
                    l.session = crate::identity::token();
                }
            }
            drop(socket);
            Ok::<_, anyhow::Error>(())
        };
        let ((), result) = timeout(Duration::from_secs(3), async {
            tokio::join!(refresh, intervene)
        })
        .await?;
        result?;
        assert!(guest.node.state().online(&host.id).is_none());
    }
    Ok(())
}

#[tokio::test]
async fn disconnect_stops_stalled_enrollment() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let invite = host.offer().await?;
    let addr = invite.addr;
    host.node.state().pause();
    let listener = TcpListener::bind(addr).await?;
    let sid = guest.node.start_link(Some(invite), None, true)?.session;
    let (mut socket, _) = timeout(Duration::from_secs(2), listener.accept()).await??;
    let mut pending = [0; 1024];
    assert!(timeout(Duration::from_secs(2), socket.read(&mut pending)).await?? > 0);
    guest.node.state().end(&host.id, &sid, Phase::Closed)?;
    timeout(Duration::from_secs(1), guest.node.transports.closed()).await?;
    assert_eq!(guest.node.state().links[&host.id].phase, Phase::Closed);
    assert!(guest.node.state().me.peers().is_empty());
    Ok(())
}

#[tokio::test]
async fn failed_first_save_withdraws_only_the_new_grant() -> Result<()> {
    let host = Machine::new()?;
    let known = Machine::new()?;
    let guest = Machine::new()?;
    let original = host.pair(&known, true).await?;
    let invite = host.offer().await?;
    let sid = guest.node.start_link(Some(invite), None, true)?.session;
    host.wait(&guest, Phase::Pending).await?;
    let file = guest.dir.path().join("identity.bin");
    let backup = guest.dir.path().join("saved.bin");
    std::fs::rename(&file, &backup)?;
    std::fs::create_dir(&file)?;
    host.node.state().approve(&guest.id, &sid, true)?;
    guest.wait(&host, Phase::Failed).await?;
    host.wait(&guest, Phase::Revoked).await?;
    let saved = crate::identity::Identity::load(host.dir.path())?;
    assert!(!saved.peers().contains_key(&guest.id));
    assert!(saved.peers().contains_key(&known.id));
    assert_eq!(host.node.state().links[&known.id].session, original);
    assert!(guest.node.state().me.peers().is_empty());
    std::fs::remove_dir(&file)?;
    std::fs::rename(&backup, &file)?;
    assert_ne!(host.pair(&guest, true).await?, sid);
    Ok(())
}

#[tokio::test]
async fn failed_rename_save_keeps_the_authorized_session() -> Result<()> {
    let host = Machine::new()?;
    let guest = Machine::new()?;
    let sid = host.pair(&guest, true).await?;
    let path = guest.dir.path().join("identity.bin");
    std::fs::rename(&path, guest.dir.path().join("saved.bin"))?;
    std::fs::create_dir(path)?;
    host.node
        .act(
            crate::ipc::Action::Rename {
                name: "临时名称".into(),
            },
            true,
        )
        .await?;
    timeout(Duration::from_secs(3), async {
        while guest.node.state().links[&host.id].node.name != "临时名称" {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    let s = guest.node.state();
    assert_eq!(s.links[&host.id].session, sid);
    assert_eq!(s.links[&host.id].phase, Phase::Ready);
    assert!(s.me.peers().contains_key(&host.id));
    assert!(!s.status.is_empty());
    Ok(())
}
