use super::*;
use crate::common::get_next_nonkeyexchange_msg;

type RelayCandidate = (Stream, Option<KcpStream>, &'static str, bool);
const RELAY_PRECONNECT_IDLE: Duration = Duration::from_secs(5);
const RELAY_PRECONNECT_DELAY: Duration = Duration::from_millis(200);
const BROKER_PRECONNECT_IDLE: Duration = Duration::from_secs(6);

#[derive(Debug)]
pub(super) enum DirectFailure {
    Transport(hbb_common::anyhow::Error),
    Handshake(hbb_common::anyhow::Error, &'static str, bool),
}

impl std::fmt::Display for DirectFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(error) | Self::Handshake(error, _, _) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for DirectFailure {}

impl DirectFailure {
    pub(super) fn into_error(self) -> hbb_common::anyhow::Error {
        match self {
            Self::Transport(error) | Self::Handshake(error, _, _) => error,
        }
    }
}

impl Client {
    pub(super) async fn secure_candidate(
        candidate: impl std::future::Future<Output = ResultType<RelayCandidate>>,
        peer: &str,
        signed_id: &[u8],
        key: &str,
    ) -> ResultType<Transport> {
        let (mut stream, kcp, transport, direct) =
            candidate.await.map_err(DirectFailure::Transport)?;
        let key = if transport == "LAN" && !signed_id.is_empty() && key.is_empty() {
            // A broker-signed LAN candidate must complete the signed peer handshake.
            config::RS_PUB_KEY
        } else {
            key
        };
        let peer_key = Self::secure_connection(peer, signed_id.to_vec(), key, &mut stream)
            .await
            .map_err(|error| DirectFailure::Handshake(error, transport, direct))?;
        Ok((stream, direct, peer_key, kcp, transport))
    }

    pub(super) async fn request_relay(
        peer: &str,
        relay_server: String,
        rendezvous_server: &str,
        secure: bool,
        key: &str,
        token: &str,
        conn_type: ConnType,
        switch_code: &str,
        mut prepared_broker: Option<Stream>,
    ) -> ResultType<Stream> {
        for attempt in 1..=3 {
            // Each signaling retry uses a fresh address and a fresh pairing ID.
            let used_prepared = prepared_broker.is_some();
            let mut socket = match prepared_broker.take() {
                Some(socket) => socket,
                None => {
                    Self::connect_relay_broker(
                        rendezvous_server,
                        key,
                        !token.is_empty() || !switch_code.is_empty(),
                    )
                    .await?
                }
            };
            let ipv4 = socket.local_addr().is_ipv4();
            let uuid = Uuid::new_v4().to_string();
            log::info!("#{attempt} request relay attempt, id: {peer}, uuid: {uuid}, relay_server: {relay_server}, secure: {secure}");
            let mut message = RendezvousMessage::new();
            message.set_request_relay(RequestRelay {
                id: peer.to_owned(),
                token: token.to_owned(),
                uuid: uuid.clone(),
                relay_server: relay_server.clone(),
                secure,
                switch_code: switch_code.to_owned(),
                ..Default::default()
            });
            let approval = async {
                if let Err(err) = socket.send(&message).await {
                    if used_prepared {
                        log::debug!("Preconnected relay broker send failed ({err}), retrying fresh broker");
                        return Ok(None);
                    }
                    return Err(err);
                }
                let Some(response) =
                    get_next_nonkeyexchange_msg(&mut socket, Some(CONNECT_TIMEOUT)).await
                else {
                    return Ok(None);
                };
                let Some(rendezvous_message::Union::RelayResponse(response)) = response.union
                else {
                    return Ok(None);
                };
                if !response.refuse_reason.is_empty() {
                    bail!(response.refuse_reason);
                }
                Ok(Some(()))
            };
            let prepare = Self::connect_relay_socket(&relay_server, ipv4, false);
            let Some(((), prepared)) = transport_race::prepare_while_authorizing(
                approval,
                prepare,
                RELAY_PRECONNECT_IDLE,
                || Self::report_relay_socket_failure(&relay_server),
            )
            .await? else {
                continue;
            };
            // A failed or expired preconnection leaves the original dial path available.
            let conn = match prepared {
                Some(conn) => conn,
                None => Self::connect_relay_socket(&relay_server, ipv4, true).await?,
            };
            return Self::join_relay_socket(conn, peer, uuid, key, conn_type).await;
        }
        bail!("Timeout")
    }

    pub(super) async fn prepare_relay_broker_during<T>(
        direct: impl std::future::Future<Output = T>,
        server: &str,
        key: &str,
        needs_secure: bool,
        expected_wait: Duration,
    ) -> (T, Option<Stream>) {
        let delay = expected_wait
            .saturating_sub(Duration::from_millis(800))
            .max(RELAY_PRECONNECT_DELAY);
        let prepare = async move {
            tokio::time::sleep(delay).await;
            Self::connect_relay_broker(server, key, needs_secure).await
        };
        transport_race::prepare_during(direct, prepare, BROKER_PRECONNECT_IDLE).await
    }

    async fn connect_relay_broker(
        server: &str,
        key: &str,
        needs_secure: bool,
    ) -> ResultType<Stream> {
        let mut socket = connect_tcp(server, CONNECT_TIMEOUT)
            .await
            .context("Failed to connect to rendezvous server")?;
        if needs_secure {
            secure_tcp_required(&mut socket, key).await?;
        }
        Ok(socket)
    }

    pub(super) async fn create_relay(
        peer: &str,
        uuid: String,
        relay_server: String,
        key: &str,
        conn_type: ConnType,
        ipv4: bool,
    ) -> ResultType<Stream> {
        crate::common::check_relay_uuid(&uuid)?;
        let conn = Self::connect_relay_socket(&relay_server, ipv4, true).await?;
        Self::join_relay_socket(conn, peer, uuid, key, conn_type).await
    }

    async fn connect_relay_socket(
        server: &str,
        ipv4: bool,
        report_failure: bool,
    ) -> ResultType<Stream> {
        let raw_server = server;
        let server = check_port(server, RELAY_PORT);
        match connect_tcp_with_nat64(server, ipv4, CONNECT_TIMEOUT).await {
            Ok(stream) => Ok(stream),
            Err(err) => {
                if report_failure {
                    Self::report_relay_socket_failure(raw_server);
                }
                Err(err).context("Failed to connect to relay server")
            }
        }
    }

    fn report_relay_socket_failure(_server: &str) {
        #[cfg(not(target_os = "ios"))]
        if !Config::is_proxy() && !use_ws() {
            crate::geodomdesk_relay_probe::report_relay_failure(_server);
        }
    }

    async fn join_relay_socket(
        mut conn: Stream,
        peer: &str,
        uuid: String,
        key: &str,
        conn_type: ConnType,
    ) -> ResultType<Stream> {
        let mut message = RendezvousMessage::new();
        message.set_request_relay(RequestRelay {
            licence_key: key.to_owned(),
            id: peer.to_owned(),
            uuid,
            conn_type: conn_type.into(),
            ..Default::default()
        });
        conn.send(&message).await?;
        Ok(conn)
    }
}
