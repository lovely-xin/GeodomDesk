//! Expose a single approved service on loopback. A mapped request can only read
//! the current peer's session status. No request bytes or destinations go to the peer.
use crate::{
    agent::problem,
    identity::token,
    listener::ListenerTask,
    state::{Board, Node, Phase},
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
    time::timeout,
};

impl Node {
    pub async fn map_status(&self, id: &str, session: &str, port: u16) -> Result<Value> {
        if port != 0 && port < 1024 {
            return Err(problem(
                "invalid_port",
                "check_arguments",
                "自动端口填 0，指定端口范围为 1024–65535",
            ));
        }
        // Serialize the short loopback bind/publish and removal sequence. Two
        // callers choosing the same fixed port should observe one shared mapping.
        let _guard = self.map_lock.lock().await;
        {
            let mut s = self.state();
            let l = s.session_mut(id, session)?;
            l.expire();
            l.require_ready()?;
            if let Some(b) = &l.board {
                if port != 0 && port != b.port {
                    return Err(problem(
                        "mapping_exists",
                        "check_status",
                        "此设备已有映射，请先核对现有端口",
                    ));
                }
                return Ok(
                    json!({"ok":true,"id":id,"session":session,"port":b.port,"mapping_id":b.id,"mapping_id_required":b.needs_id,"reused":true}),
                );
            }
        }
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| {
                problem(
                    "port_unavailable",
                    "choose_port",
                    "本地端口已占用或不可用，可改用自动分配",
                )
            })?;
        let chosen = tcp.local_addr()?.port();
        let mut s = self.state();
        let l = s.session_mut(id, session)?;
        l.expire();
        l.require_ready()?;
        let key = token();
        let mapping_id = token();
        let host = self.clone();
        let peer = id.to_owned();
        let nonce = session.to_owned();
        let job = ListenerTask::start(tcp, |incoming| async move {
            // Request tasks belong to this exact mapping. Dropping the listener
            // cancels partial HTTP reads too, even if the port is reused.
            let mut readers = JoinSet::new();
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = readers.join_next(), if !readers.is_empty() => continue,
                    accepted = incoming.accept() => accepted,
                };
                let Ok(socket) = accepted else {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    continue;
                };
                if readers.len() >= 8 {
                    continue;
                }
                let server = host.clone();
                let p = peer.clone();
                let n = nonce.clone();
                readers.spawn(async move {
                    let _ = timeout(
                        Duration::from_secs(2),
                        server.read_board(socket, p, n, chosen),
                    )
                    .await;
                });
            }
        });
        // A delayed, port-only request cannot identify a replacement.
        let needs_id = !l.used_ports.insert(chosen);
        l.board = Some(Board {
            needs_id,
            port: chosen,
            access: key,
            id: mapping_id.clone(),
            listener: job,
        });
        Ok(
            json!({"ok":true,"id":id,"session":session,"mapping_id":mapping_id,"mapping_id_required":needs_id,"port":chosen,"reused":false}),
        )
    }

    pub async fn unmap(
        &self,
        id: &str,
        session: &str,
        port: u16,
        mapping_id: Option<&str>,
    ) -> Result<Value> {
        let _guard = self.map_lock.lock().await;
        let mut board = {
            let mut s = self.state();
            let link = s.session_mut(id, session)?;
            let Some(active) = &link.board else {
                return Ok(json!({"ok":true,"already_closed":true}));
            };
            if mapping_id.is_none() && active.needs_id && active.port == port {
                return Err(problem(
                    "mapping_id_required",
                    "refresh_status",
                    "端口已重新使用，请核对并提供原映射标识",
                ));
            }
            if active.port != port || mapping_id.is_some_and(|value| value != active.id) {
                return Err(problem(
                    "stale_mapping",
                    "refresh_status",
                    "映射已更换，请刷新",
                ));
            }
            active.listener.close();
            link.board.take().context("映射已关闭")?
        };
        board.listener.finish().await;
        Ok(json!({"ok":true,"already_closed":false,"port":port,"mapping_id":board.id}))
    }
    async fn read_board(
        &self,
        mut io: TcpStream,
        id: String,
        nonce: String,
        port: u16,
    ) -> Result<()> {
        let mut buf = [0u8; 4096];
        let mut used = 0usize;
        while used < buf.len() {
            let n = io.read(&mut buf[used..]).await?;
            if n == 0 {
                return Ok(());
            }
            let start = used.saturating_sub(3);
            used += n;
            if buf[start..used].windows(4).any(|q| q == b"\r\n\r\n") {
                break;
            }
        }
        let headers = std::str::from_utf8(&buf[..used])?;
        let mut lines = headers.split("\r\n");
        let line = lines.next().unwrap_or_default();
        let address = format!("127.0.0.1:{port}");
        let mut host = None;
        for h in lines.take_while(|s| !s.is_empty()) {
            if let Some((key, value)) = h.split_once(':') {
                if key.eq_ignore_ascii_case("host") {
                    ensure!(host.is_none(), "请求头重复");
                    host = Some(value.trim());
                }
            }
        }
        let (status, payload) = {
            let mut s = self.state();
            let link = s.session_mut(&id, &nonce)?;
            link.expire();
            let Some(board) = &link.board else {
                return Ok(());
            };
            if !headers.ends_with("\r\n\r\n")
                || host != Some(address.as_str())
                || board.port != port
                || line != format!("GET /{} HTTP/1.1", board.access)
            {
                ("404 Not Found", json!({"ok":false}))
            } else if link.phase != Phase::Ready {
                (
                    "503 Service Unavailable",
                    json!({"ok":false,"phase":link.phase}),
                )
            } else {
                (
                    "200 OK",
                    json!({"ok":true,"service":"link_status","id":id,"name":link.node.name,"os":link.node.os,
     "phase":link.phase,"signal":link.received,"rtt_ms":link.latency,"last_seen_ms":link.seen.elapsed().as_millis()}),
                )
            }
        };
        let body = serde_json::to_string(&payload)?;
        let head=format!("HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",body.len());
        io.write_all(head.as_bytes()).await?;
        io.write_all(body.as_bytes()).await?;
        io.shutdown().await?;
        Ok(())
    }
}
