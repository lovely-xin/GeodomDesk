use hbb_common::{
    anyhow::{self, Context},
    tokio, ResultType,
};
use std::{
    fmt,
    future::Future,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Debug)]
pub(super) struct Stage {
    pub phase: &'static str,
    pub state: &'static str,
}
#[derive(Debug)]
pub(super) struct ConnectionId(pub String);
impl fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "connection {}", self.0)
    }
}
impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed", self.phase)
    }
}
pub(super) fn wrap(
    error: anyhow::Error,
    phase: &'static str,
    state: &'static str,
) -> anyhow::Error {
    error.context(Stage { phase, state })
}
// An interrupt can win the select after dispatch, outside the transport.
pub(super) fn during_execution(error: anyhow::Error) -> anyhow::Error {
    if error.is::<Stage>() {
        error
    } else {
        wrap(error, "execution", "unknown")
    }
}

pub(super) fn describe(error: &anyhow::Error) -> (String, &'static str, &'static str) {
    let stage = error.downcast_ref::<Stage>();
    let phase = stage.map(|s| s.phase).unwrap_or("request");
    let state = stage.map(|s| s.state).unwrap_or("not_started");
    let timeout = error
        .chain()
        .any(|cause| cause.is::<tokio::time::error::Elapsed>());
    (
        format!("{phase}_{}", if timeout { "timeout" } else { "failed" }),
        phase,
        state,
    )
}

#[derive(Debug)]
pub(super) struct PeerClosed(pub String);
impl fmt::Display for PeerClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Remote device closed the connection: {}", self.0)
    }
}
impl std::error::Error for PeerClosed {}

#[derive(Debug)]
pub(super) struct PeerDisconnected;
impl fmt::Display for PeerDisconnected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Remote device closed the connection")
    }
}

#[derive(Debug)]
struct ConnectAttemptTimeout;
impl fmt::Display for ConnectAttemptTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Connection attempt timed out")
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct SetupError {
    phase: &'static str,
    error: String,
    elapsed_ms: u128,
}
impl SetupError {
    pub fn new(error: &anyhow::Error, elapsed: Duration) -> Self {
        Self {
            phase: describe(error).1,
            error: format!("{error:#}"),
            elapsed_ms: elapsed.as_millis(),
        }
    }
}
#[derive(Debug)]
pub(super) struct SetupHistory(pub Vec<SetupError>);
impl fmt::Display for SetupHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} setup attempt(s) failed", self.0.len())
    }
}

pub(super) fn transient_setup_error(error: &anyhow::Error) -> bool {
    if error.is::<PeerClosed>() {
        return false;
    }
    if error.downcast_ref::<Stage>().is_some_and(|stage| {
        stage.state != "not_started" || !matches!(stage.phase, "connect" | "prepare")
    }) {
        return false;
    }
    error.downcast_ref::<PeerDisconnected>().is_some()
        || error.downcast_ref::<ConnectAttemptTimeout>().is_some()
        || error.downcast_ref::<tokio::time::error::Elapsed>().is_some()
        || error.chain().any(|cause| {
            // The shared client exposes an exhausted rendezvous exchange as this stable message.
            cause
                .to_string()
                .starts_with("Failed to connect via rendezvous server")
                || cause.downcast_ref::<io::Error>().is_some_and(|error| {
                    matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::NotConnected
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::TimedOut
                    )
                })
        })
}

// Dialling may be retried. Once a login can reach the peer, keep the same
// future alive for the remaining overall budget, even with saved credentials.
pub(super) struct LoginProgress {
    pub(super) deadline: tokio::time::Instant,
    started: AtomicBool,
    awaiting_approval: AtomicBool,
}

impl LoginProgress {
    pub(super) fn new(budget: Duration) -> Self {
        Self {
            deadline: tokio::time::Instant::now() + budget,
            started: AtomicBool::new(false),
            awaiting_approval: AtomicBool::new(false),
        }
    }

    pub(super) fn timeout_message(&self) -> &'static str {
        if self.awaiting_approval() {
            "Timed out waiting for device approval. Ask the operator to accept or use --ask-device-password"
        } else {
            "Timed out connecting or authenticating"
        }
    }

    pub(super) fn begin(&self) {
        self.started.store(true, Ordering::Release);
    }

    pub(super) fn started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub(super) fn request_approval(&self) {
        self.begin();
        if !self.awaiting_approval.swap(true, Ordering::AcqRel) {
            super::output::notice("Waiting for device authentication...");
        }
    }

    pub(super) fn awaiting_approval(&self) -> bool {
        self.awaiting_approval.load(Ordering::Acquire)
    }
}

pub(super) async fn connect_with_recovery<T, F, Fut>(
    budget: Duration,
    credential_bound: bool,
    mut connect: F,
) -> ResultType<(T, Vec<SetupError>)>
where
    F: FnMut(Arc<LoginProgress>) -> Fut,
    Fut: Future<Output = ResultType<T>>,
{
    let started = Instant::now();
    let mut last_attempt = started;
    let max_attempts = (budget.as_secs() / 5).clamp(1, 3) as usize;
    let login = Arc::new(LoginProgress::new(budget));
    let setup_phase = || {
        if credential_bound || login.started() { "authentication" } else { "connect" }
    };
    let mut history = Vec::new();
    let outcome = tokio::time::timeout_at(login.deadline, async {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let connecting = Instant::now();
            last_attempt = connecting;
            let remaining = budget.saturating_sub(started.elapsed());
            let attempt_budget = remaining / (max_attempts - attempt + 1) as u32;
            let mut pending = std::pin::pin!(connect(login.clone()));
            let result = match tokio::time::timeout(attempt_budget, pending.as_mut()).await {
                Ok(result) => result,
                Err(_) if login.started() => pending.await,
                Err(elapsed) => Err(wrap(
                    anyhow::Error::new(elapsed).context(ConnectAttemptTimeout),
                    "connect",
                    "not_started",
                )),
            };
            match result {
                Ok(connection) => return Ok(connection),
                Err(error) => {
                    let error = if error.downcast_ref::<Stage>().is_none() {
                        wrap(error, setup_phase(), "not_started")
                    } else { error };
                    let pre_auth_phase = describe(&error).1 == "connect";
                    let allow_retry = !login.started() && (!credential_bound || pre_auth_phase);
                    let retry = allow_retry && attempt < max_attempts && transient_setup_error(&error);
                    history.push(SetupError::new(&error, connecting.elapsed()));
                    if !retry { return Err(error); }
                    super::output::notice(format_args!("Temporary connection setup failure; retrying before command execution ({attempt}/{max_attempts}): {error:#}"));
                    tokio::time::sleep(Duration::from_millis(if attempt == 1 { 200 } else { 500 })).await;
                }
            }
        }
    }).await;
    let total_timeout = outcome.is_err();
    let result = outcome
        .context(login.timeout_message())
        .and_then(|result| result);
    match result {
        Ok(connection) => Ok((connection, history)),
        Err(error) => {
            let error = if error.downcast_ref::<Stage>().is_none() {
                let phase = if total_timeout && !login.started() { "connect" } else { setup_phase() };
                wrap(error, phase, "not_started")
            } else {
                error
            };
            if total_timeout || history.is_empty() {
                history.push(SetupError::new(&error, last_attempt.elapsed()));
            }
            Err(error.context(SetupHistory(history)))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn interrupt_cannot_authorize_replay_but_known_preparation_errors_are_preserved() {
        for (error, phase, retry_safe) in [
            (anyhow::anyhow!("Interrupted"), "execution", false),
            (wrap(anyhow::anyhow!("Rejected"), "prepare", "not_started"), "prepare", true),
            (wrap(anyhow::anyhow!("Broken pipe"), "output", "finished"), "output", false),
        ] {
            let failure = super::super::output::failure(None, &during_execution(error), true, Duration::ZERO);
            assert_eq!(failure["phase"], phase);
            assert_eq!(failure["retry_safe"], retry_safe);
        }
    }

    use super::*;
    #[tokio::test]
    async fn inner_setup_timeout_recovers_but_authentication_timeout_does_not() {
        let calls = std::cell::Cell::new(0);
        let (value, history) = connect_with_recovery(Duration::from_secs(30), false, |_| {
            calls.set(calls.get() + 1);
            let attempt = calls.get();
            async move {
                if attempt == 1 {
                    tokio::time::timeout(Duration::ZERO, std::future::pending::<()>()).await?;
                }
                Ok(12)
            }
        }).await.unwrap();
        assert_eq!(value, 12);
        assert_eq!(calls.get(), 2);
        assert_eq!(history.len(), 1);
        let elapsed = tokio::time::timeout(Duration::ZERO, std::future::pending::<()>()).await.unwrap_err();
        let error = wrap(elapsed.into(), "authentication", "not_started");
        assert!(!transient_setup_error(&error));
    }

    #[tokio::test]
    async fn explicit_credentials_never_repeat_a_login_after_transport_failure() {
        let calls = std::cell::Cell::new(0);
        let error = connect_with_recovery(Duration::from_secs(30), true, |_| {
            calls.set(calls.get() + 1);
            std::future::ready(Err::<u8, _>(anyhow::Error::new(io::Error::new(
                io::ErrorKind::ConnectionReset, "lost authentication response",
            ))))
        }).await.unwrap_err();
        assert_eq!(calls.get(), 1);
        assert_eq!(describe(&error).1, "authentication");
        assert!(!transient_setup_error(&error));
    }

    #[tokio::test]
    async fn setup_recovery_preserves_failures_and_succeeds_on_a_new_attempt() {
        let calls = std::cell::Cell::new(0);
        let (value, history) = connect_with_recovery(Duration::from_secs(30), false, |_| {
            calls.set(calls.get() + 1);
            std::future::ready(if calls.get() < 3 {
                Err(anyhow::Error::new(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "test disconnect",
                )))
            } else {
                Ok(7)
            })
        })
        .await
        .unwrap();
        assert_eq!(value, 7);
        assert_eq!(calls.get(), 3);
        assert_eq!(history.len(), 2);
    }

    #[tokio::test]
    async fn setup_recovery_abandons_a_stuck_handshake_before_the_total_budget() {
        let calls = std::cell::Cell::new(0);
        let (value, history) = connect_with_recovery(Duration::from_secs(10), false, |_| {
            calls.set(calls.get() + 1);
            let attempt = calls.get();
            async move {
                if attempt == 1 {
                    std::future::pending::<ResultType<u8>>().await
                } else {
                    Ok(9)
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(value, 9);
        assert_eq!(calls.get(), 2);
        assert_eq!(history.len(), 1);
    }

    #[tokio::test]
    async fn setup_recovery_never_retries_rejection_unknown_execution_or_an_expired_budget() {
        let calls = std::cell::Cell::new(0);
        let rejected = connect_with_recovery(Duration::from_secs(30), false, |_| {
            calls.set(calls.get() + 1);
            std::future::ready(Err::<u8, _>(anyhow::anyhow!("Wrong Password")))
        })
        .await
        .unwrap_err();
        assert_eq!(calls.get(), 1);
        assert_eq!(describe(&rejected).2, "not_started");
        let unknown = connect_with_recovery(Duration::from_secs(30), false, |_| {
            std::future::ready(Err::<u8, _>(wrap(
                anyhow::Error::new(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "lost result",
                )),
                "execution",
                "unknown",
            )))
        })
        .await
        .unwrap_err();
        assert_eq!(describe(&unknown).2, "unknown");
        assert_eq!(unknown.downcast_ref::<SetupHistory>().unwrap().0.len(), 1);
        let timeout = connect_with_recovery(Duration::from_millis(10), false, |_| {
            std::future::pending::<ResultType<u8>>()
        })
        .await
        .unwrap_err();
        assert_eq!(
            describe(&timeout),
            ("connect_timeout".into(), "connect", "not_started")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn credentials_do_not_turn_a_dial_timeout_into_a_login_attempt() {
        let calls = std::cell::Cell::new(0);
        let (_, history) = connect_with_recovery(Duration::from_secs(60), true, |_| {
            calls.set(calls.get() + 1);
            let attempt = calls.get();
            async move {
                if attempt == 1 {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        }).await.unwrap();
        assert_eq!(calls.get(), 2);
        assert_eq!(history[0].phase, "connect");
        assert!(!transient_setup_error(&PeerClosed("closed".into()).into()));
    }

    #[tokio::test(start_paused = true)]
    async fn device_approval_uses_the_remaining_budget_on_one_connection() {
        let calls = std::cell::Cell::new(0);
        let (value, history) = connect_with_recovery(Duration::from_secs(24), false, |login| {
            calls.set(calls.get() + 1);
            async move {
                login.request_approval();
                tokio::time::sleep(Duration::from_secs(17)).await;
                Ok(9)
            }
        })
        .await
        .unwrap();
        assert_eq!(value, 9);
        assert_eq!(calls.get(), 1);
        assert!(history.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn approval_timeout_and_disconnect_never_redial() {
        for timeout in [false, true] {
            let calls = std::cell::Cell::new(0);
            let err = connect_with_recovery(Duration::from_secs(24), false, |login| {
                calls.set(calls.get() + 1);
                async move {
                    login.request_approval();
                    if timeout {
                        std::future::pending::<()>().await;
                    }
                    Err::<u8, _>(anyhow::anyhow!("closed").context(PeerDisconnected))
                }
            })
            .await
            .unwrap_err();
            assert_eq!(calls.get(), 1);
            assert_eq!(describe(&err).1, "authentication");
            assert_eq!(describe(&err).2, "not_started");
            assert_eq!(err.downcast_ref::<SetupHistory>().unwrap().0.len(), 1);
            assert_eq!(describe(&err).0 == "authentication_timeout", timeout);
        }
    }

    #[tokio::test]
    async fn saved_device_login_is_not_replayed_on_a_transport_error() {
        let calls = std::cell::Cell::new(0);
        let error = connect_with_recovery(Duration::from_secs(30), false, |login| {
            calls.set(calls.get() + 1);
            login.begin();
            std::future::ready(Err::<u8, _>(anyhow::Error::new(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "lost approval response",
            ))))
        })
        .await
        .unwrap_err();
        assert_eq!(calls.get(), 1);
        assert_eq!(describe(&error).1, "authentication");
    }

    #[tokio::test]
    async fn execution_timeout_remains_unknown_through_connection_context() {
        let elapsed = tokio::time::timeout(std::time::Duration::ZERO, std::future::pending::<()>())
            .await
            .unwrap_err();
        let error = wrap(anyhow::Error::new(elapsed), "execution", "unknown")
            .context(ConnectionId("test".into()));
        assert_eq!(
            describe(&error),
            ("execution_timeout".into(), "execution", "unknown")
        );
        let value = super::super::output::failure(None, &error, false, std::time::Duration::ZERO);
        assert_eq!(value["execution_state"], "unknown");
        assert_eq!(value["retry_safe"], false);
        assert_eq!(value["connection_id"], "test");
    }
}
