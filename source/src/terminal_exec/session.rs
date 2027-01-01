//! A replaceable transport with one in-flight command and responsive control requests.
use super::{cli, input, legacy, output, stage, validate, MAX_SCRIPT};
use base::message_proto::{message, ExecShell, TerminalExecRequest, TerminalExecResult};
use hbb_common::{anyhow::Context, bail, tokio, ResultType};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    future::pending,
    io::{BufRead, Read},
    time::{Duration, Instant},
};

const MAX_LINE: usize = MAX_SCRIPT * 6 + 1024;
const MAX_QUEUED: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    id: Option<Value>,
    op: Option<String>,
    connection: Option<String>,
    shell: Option<String>,
    script: Option<String>,
    script_file: Option<String>,
    timeout: Option<u32>,
}

impl Command {
    fn request(
        self,
        admin: bool,
        timeout: u32,
        shell: Option<ExecShell>,
    ) -> ResultType<TerminalExecRequest> {
        if !matches!(self.op.as_deref(), None | Some("exec")) {
            bail!("Unknown operation");
        }
        if !matches!(self.connection.as_deref(), None | Some("reuse" | "fresh")) {
            bail!("connection must be reuse or fresh");
        }
        let shell = match self.shell.as_deref() {
            Some("bash") => ExecShell::BASH,
            Some("powershell") => ExecShell::WINDOWS_POWERSHELL,
            Some("pwsh") => ExecShell::POWERSHELL_CORE,
            Some(shell) => bail!("Unknown shell: {shell}"),
            None => shell.context("Missing shell; specify it in the command or session --shell")?,
        };
        if admin && shell == ExecShell::BASH {
            bail!("--admin-user requires powershell or pwsh");
        }
        let script = match (self.script, self.script_file) {
            (Some(script), None) => script.into_bytes(),
            (None, Some(path)) => input::read_script(&path, false)?,
            _ => bail!("Specify exactly one of script or script_file"),
        };
        let request = TerminalExecRequest {
            shell: shell.into(),
            script: script.into(),
            timeout_seconds: self.timeout.unwrap_or(timeout),
            ..Default::default()
        };
        validate(&request)?;
        Ok(request)
    }
    fn control(&self) -> ResultType<()> {
        if self.connection.is_some()
            || self.shell.is_some()
            || self.script.is_some()
            || self.script_file.is_some()
            || self.timeout.is_some()
        {
            bail!("Control operations accept only op and id");
        }
        Ok(())
    }
}

async fn close_idle(connection: &mut Option<cli::Connection>) {
    if let Some(mut current) = connection.take() {
        current.finish_terminal().await;
    }
}

enum Completed {
    Connected(cli::Connection, Duration),
    Executed(cli::Connection, TerminalExecResult, Duration, bool),
}

type ActiveStage = std::sync::Arc<std::sync::Mutex<(&'static str, Option<String>)>>;

struct Worker {
    task: tokio::task::JoinHandle<ResultType<Completed>>,
    cancel: tokio::sync::oneshot::Sender<()>,
}

impl Worker {
    fn spawn<F>(run: impl FnOnce(tokio::sync::oneshot::Receiver<()>) -> F) -> Self
    where
        F: std::future::Future<Output = ResultType<Completed>> + Send + 'static,
    {
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        Self { task: tokio::spawn(run(cancelled)), cancel }
    }

    fn execute(
        saved: Option<cli::Connection>,
        options: cli::ConnectOptions,
        account: [u8; 32],
        request: TerminalExecRequest,
        terminal_id: i32,
        worker_stage: ActiveStage,
    ) -> Self {
        Self::spawn(move |cancelled| async move {
            let start = Instant::now();
            let reused = saved.is_some();
            let mut pending = saved;
            let work = async {
                let deadline = tokio::time::Instant::now()
                    + Duration::from_secs(options.timeout.into());
                let token = super::auth::session_account(options.current_token(), account)?;
                #[cfg(feature = "embedded-ssh")]
                tokio::time::timeout_at(deadline, super::auth::verify_active_session(&token))
                    .await
                    .map_err(|error| super::auth::account_error(error.into()))??;
                super::auth::session_account(options.current_token(), account)?;
                let pinned = cli::ConnectOptions { token_override: Some(token), ..options.clone() };
                if pending.is_none() {
                    *worker_stage.lock().unwrap_or_else(|p| p.into_inner()) = ("connect", None);
                    pending = Some(tokio::time::timeout_at(deadline, pinned.open())
                        .await
                        .map_err(|error| stage::wrap(error.into(), "connect", "not_started"))??);
                    super::auth::session_account(options.current_token(), account)?;
                }
                let current = pending.as_mut().context("Missing command connection")?;
                let original = current.id.clone();
                *worker_stage.lock().unwrap_or_else(|p| p.into_inner()) =
                    ("execution", Some(original.clone()));
                let result = execute_with_setup_recovery_stage(
                    current, &pinned, request, terminal_id, Some(&worker_stage),
                ).await.map_err(|error| current.command_error(stage::during_execution(error)))?;
                Ok((result, reused && current.id == original))
            };
            let outcome = tokio::select! {
                biased;
                _ = cancelled => Err(hbb_common::anyhow::anyhow!("Command cancelled")),
                result = work => result,
            };
            match outcome {
                Ok((result, reused)) => Ok(Completed::Executed(
                    pending.context("Missing completed connection")?, result, start.elapsed(), reused,
                )),
                Err(error) => {
                    close_idle(&mut pending).await;
                    Err(error)
                }
            }
        })
    }

    // Allow the owner to send a framed close while its KCP pump is still live.
    // A local stop is not evidence that a remote command has stopped.
    async fn stop(mut self) -> bool {
        let _ = self.cancel.send(());
        match tokio::time::timeout(Duration::from_secs(2), &mut self.task).await {
            Ok(Ok(Ok(Completed::Connected(mut current, _)
                | Completed::Executed(mut current, _, _, _)))) => {
                current.finish_terminal().await;
                true
            }
            Ok(Ok(Err(_))) => true,
            Ok(Err(_)) => false,
            Err(_) => {
                self.task.abort();
                let _ = tokio::time::timeout(Duration::from_secs(1), self.task).await;
                false
            }
        }
    }
}

fn rejected(id: Option<Value>, code: &str, message: &str) -> Value {
    let mut value = json!({"event":"result","ok":false,"fatal":false,"code":code,
        "phase":"request","execution_state":"not_started","retry_safe":true,"error":message});
    if let Some(id) = id {
        value["id"] = id;
    }
    value
}

// Decode strictly first. On schema errors recover only an unambiguous
// top-level label. Parsing via a Value first would collapse duplicate keys.
fn parse_command(
    line: &[u8],
    pending_id: impl FnOnce(&Value) -> bool,
) -> Result<(Option<Value>, Command), Value> {
    #[derive(Deserialize)]
    struct Label {
        id: Option<Value>,
    }

    // UTF-8 JSON Lines written by Windows PowerShell can start with a BOM.
    let line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
    if line.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(rejected(None, "invalid_request", "Expected a JSON object"));
    }
    let (command, id) = match serde_json::from_slice::<Command>(line) {
        Ok(mut command) => {
            let id = command.id.take();
            (Ok(command), id)
        }
        Err(error) => {
            let id = serde_json::from_slice::<Label>(line)
                .ok()
                .and_then(|label| label.id);
            (Err(error), id)
        }
    };
    if id.as_ref().is_some_and(pending_id) {
        let mut value = rejected(
            None,
            "duplicate_id",
            "id labels this request; choose a unique id, or omit id on control operations",
        );
        value["event"] = json!("rejected");
        value["rejected_id"] = json!(id);
        return Err(value);
    }
    match command {
        Ok(command) => Ok((id, command)),
        Err(error) => Err(rejected(
            id,
            "invalid_request",
            &format!("Invalid session command: {error}"),
        )),
    }
}

pub(super) async fn execute(
    connection: &mut cli::Connection,
    request: TerminalExecRequest,
    terminal_id: i32,
) -> ResultType<TerminalExecResult> {
    if let cli::Backend::Ssh(session)=&mut connection.backend {return session.execute(request).await;}
    if connection.peer.features.terminal_exec {
        tokio::time::timeout(
            Duration::from_secs(u64::from(request.timeout_seconds) + 25),
            cli::exchange(connection.terminal_stream()?, request),
        )
        .await
        .context("Timed out waiting for remote execution result")
        .and_then(|result| result)
        .map_err(|error| stage::wrap(error, "execution", "unknown"))
    } else if connection.peer.features.terminal {
        let platform=connection.peer.platform.clone();
        legacy::exchange(
            connection.terminal_stream()?,
            &platform,
            request,
            terminal_id,
        )
        .await
    } else {
        Err(stage::wrap(
            hbb_common::anyhow::anyhow!("Remote device does not support terminal commands"),
            "capability",
            "not_started",
        ))
    }
}

pub(super) async fn execute_with_setup_recovery(
    connection: &mut cli::Connection,
    options: &cli::ConnectOptions,
    request: TerminalExecRequest,
    terminal_id: i32,
) -> ResultType<TerminalExecResult> {
    execute_with_setup_recovery_stage(connection, options, request, terminal_id, None).await
}

pub(super) async fn execute_with_setup_recovery_stage(
    connection: &mut cli::Connection,
    options: &cli::ConnectOptions,
    request: TerminalExecRequest,
    terminal_id: i32,
    active_stage: Option<&ActiveStage>,
) -> ResultType<TerminalExecResult> {
    let started = Instant::now();
    #[cfg(feature = "embedded-ssh")]
    if matches!(&connection.backend, cli::Backend::Terminal(_)) {
        super::auth::verify_ssh_account(&options.current_token()?).await?;
    }
    let error = match execute(connection, request.clone(), terminal_id).await {
        Ok(result) => return Ok(result),
        Err(error) => error,
    };
    let (_, phase, state) = stage::describe(&error);
    if options.credential_bound()
        || connection.required_approval
        || phase != "prepare"
        || state != "not_started"
        || !stage::transient_setup_error(&error)
    {
        return Err(error);
    }
    let failed_prepare = stage::SetupError::new(&error, started.elapsed());
    let mut history=connection.setup_errors.clone();history.push(failed_prepare);
    super::output::notice(format_args!("Terminal preparation disconnected before script upload; opening a new connection once: {error:#}"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut next = match options.open().await {
        Ok(connection) => connection,
        Err(error) => {
            if let Some(attempts) = error.downcast_ref::<stage::SetupHistory>() { history.extend(attempts.0.clone()); }
            let old=history.len().saturating_sub(6);history.drain(..old).for_each(drop);
            return Err(error.context(stage::SetupHistory(history)));
        }
    };
    history.append(&mut next.setup_errors);
    let old=history.len().saturating_sub(6);history.drain(..old).for_each(drop);
    next.setup_errors=history;
    if let Some(stage_ref) = active_stage {
        let mut stage_guard = stage_ref.lock().unwrap_or_else(|p| p.into_inner());
        *stage_guard = ("execution", Some(next.id.clone()));
    }
    *connection = next;
    // Only preparation can reach this retry; no user script bytes have been uploaded.
    #[cfg(feature = "embedded-ssh")]
    if matches!(&connection.backend, cli::Backend::Terminal(_)) {
        super::auth::verify_ssh_account(&options.current_token()?).await?;
    }
    execute(connection, request, terminal_id).await
}

pub(super) async fn run(
    connection: cli::Connection,
    options: cli::ConnectOptions,
    account: [u8; 32],
    admin: bool,
    timeout: u32,
    shell: Option<ExecShell>,
    info: Value,
    continue_on_error: bool,
) -> ResultType<i32> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    std::thread::Builder::new()
        .name("terminal-cli-input".into())
        .spawn(move || {
            let mut input = std::io::stdin().lock();
            loop {
                let mut line = Vec::new();
                let result = input
                    .by_ref()
                    .take(MAX_LINE as u64 + 1)
                    .read_until(b'\n', &mut line);
                if matches!(result, Ok(0)) {
                    break;
                }
                let result = result
                    .map_err(hbb_common::anyhow::Error::from)
                    .and_then(|_| {
                        if line.len() > MAX_LINE {
                            bail!("Session command exceeds {MAX_LINE} bytes");
                        }
                        Ok(line)
                    });
                let failed = result.is_err();
                if tx.blocking_send(result).is_err() || failed {
                    break;
                }
            }
        })?;
    let mut connection = Some(connection);
    if let Err(error) = output::write(info) {
        close_idle(&mut connection).await;
        return Err(error);
    }
    let mut worker: Option<Worker> = None;
    let mut active_id: Option<Value> = None;
    let mut active_op = "";
    let mut active_connection: Option<String> = None;
    let mut terminal_id = 0i32;
    let mut queue: VecDeque<(Option<Value>, TerminalExecRequest, bool)> = VecDeque::new();
    let mut eof = false;
    let mut had_failure = false;
    let mut started = Instant::now();
    let active_stage = std::sync::Arc::new(std::sync::Mutex::new(("connect", None::<String>)));
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let result: ResultType<i32> = async {
        loop {
            if worker.is_none() {
                if let Some((id,request,fresh))=queue.pop_front() {
                if fresh {close_idle(&mut connection).await;}
                let saved=connection.take();
                active_connection=saved.as_ref().map(|c|c.id.clone());
                {
                    let mut stage_guard = active_stage.lock().unwrap_or_else(|p| p.into_inner());
                    *stage_guard = ("account_auth", active_connection.clone());
                }
                active_id=id;active_op="exec";started=Instant::now();
                terminal_id=terminal_id.checked_add(1).context("Session command limit reached")?;
                let terminal_id=terminal_id;
                let options = options.clone();
                let worker_stage = active_stage.clone();
                worker = Some(Worker::execute(
                    saved, options, account, request, terminal_id, worker_stage,
                ));
                }
            }
            if eof && worker.is_none() { return Ok(if had_failure{1}else{0}); }
            tokio::select! {
                line=async { if eof { pending().await } else { rx.recv().await } } => {
                    let Some(line)=line else { eof=true;continue; };
                    let line=line?;
                    if line.iter().all(u8::is_ascii_whitespace) { continue; }
                    let (id, command) = match parse_command(&line, |id| {
                        (worker.is_some() && active_id.as_ref() == Some(id))
                            || queue.iter().any(|(queued, _, _)| queued.as_ref() == Some(id))
                    }) {
                        Ok(parsed) => parsed,
                        Err(value) => {
                            had_failure = true;
                            output::write(value)?;
                            continue;
                        }
                    };
                    let op=command.op.as_deref().unwrap_or("exec").to_owned();
                    if op!="exec" {
                        if let Err(error)=command.control() {had_failure=true;output::write(rejected(id,"invalid_request",&error.to_string()))?;continue;}
                        if op=="status" {
                            let current_id = if worker.is_some() {
                                active_stage.lock().unwrap_or_else(|p| p.into_inner()).1.clone()
                            } else {
                                connection.as_ref().map(|c| c.id.clone())
                            };
                            let mut value=json!({"event":"status","state":if worker.is_some(){"busy"}else if connection.is_some(){"ready"}else{"disconnected"},
                                "connection_id":current_id,
                                "had_failure":had_failure,"queued_requests":queue.len(),"max_queued_requests":MAX_QUEUED,"active_request_id":active_id,"active_operation":active_op,"session_protocol":2});
                            if let Some(id)=id {value["id"]=id;}
                            output::write(value)?;continue;
                        }
                        if !matches!(op.as_str(),"reconnect"|"cancel"|"close"|"exit") {
                            had_failure=true;output::write(rejected(id,"invalid_request","Unknown operation; use exec, status, reconnect, cancel, close or exit"))?;continue;
                        }
                        if let Some(task)=worker.take() {
                            had_failure=true;
                            let stopped = task.stop().await;
                            let (interrupted_phase, interrupted_conn) = active_stage
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .clone();
                            let mut interrupted=rejected(active_id.take(),"cancelled","Request cancelled; it was not replayed. Verify remote state before retrying.");
                            let phase = match active_op {
                                "exec" if !stopped => "execution",
                                "exec" => interrupted_phase,
                                _ => "connect",
                            };
                            interrupted["phase"]=json!(phase);
                            if phase=="execution" {
                                interrupted["execution_state"]=json!("unknown");interrupted["retry_safe"]=json!(false);
                            }
                            interrupted["connection_id"]=json!(interrupted_conn.or_else(|| active_connection.take()));
                            interrupted["connection_lost"]=json!(true);
                            output::write(interrupted)?;
                        }
                        for (queued_id,_,_) in queue.drain(..) {
                            let mut cancelled=rejected(queued_id,"cancelled","Queued request cancelled before execution");
                            cancelled["phase"]=json!("queue");output::write(cancelled)?;
                        }
                        close_idle(&mut connection).await;
                        active_connection=None;active_op="";
                        if op=="reconnect" {
                            let mut options=options.clone();active_id=id;active_op="reconnect";started=Instant::now();
                            {
                                let mut stage_guard = active_stage.lock().unwrap_or_else(|p| p.into_inner());
                                *stage_guard = ("connect", None);
                            }
                            worker = Some(Worker::spawn(move |cancelled| async move {
                                let start = Instant::now();
                                let token = super::auth::session_account(options.current_token(), account)?;
                                options.token_override = Some(token);
                                tokio::select! {
                                    biased;
                                    _ = cancelled => bail!("Reconnect cancelled"),
                                    opened = options.open() => Ok(Completed::Connected(opened?, start.elapsed())),
                                }
                            }));
                        } else {
                            let mut value=json!({"event":if op=="cancel"{"cancelled"}else{"closed"},"ok":true,"state":"disconnected"});
                            if let Some(id)=id {value["id"]=id;}
                            output::write(value)?;
                            if op == "exit" {
                                return Ok(if had_failure { 1 } else { 0 });
                            }
                        }
                        continue;
                    }
                    let fresh=command.connection.as_deref()==Some("fresh");
                    let request=match command.request(admin,timeout,shell) {
                        Ok(request)=>request,
                        Err(error)=> {had_failure=true;output::write(rejected(id,"invalid_request",&format!("{error:#}")))?;continue;}
                    };
                    if queue.len()>=MAX_QUEUED {
                        had_failure=true;output::write(rejected(id,"busy","The bounded request queue is full; wait for a result before submitting more commands"))?;continue;
                    }
                    if options.ssh.as_ref().is_some_and(|_ssh| {
                        #[cfg(feature = "embedded-ssh")]
                        let shell = _ssh.shell;
                        #[cfg(not(feature = "embedded-ssh"))]
                        let shell = ExecShell::BASH;
                        request.shell.enum_value() != Ok(shell)
                    }) {
                        had_failure = true;
                        output::write(rejected(id, "invalid_request", "Use the shell selected when starting the SSH session"))?;
                        continue;
                    }
                    queue.push_back((id,request,fresh));
                },
                completed=async { match worker.as_mut(){Some(worker)=>(&mut worker.task).await,None=>pending().await} } => {
                    worker = None;
                    let outcome=completed.context("Session worker failed").map_err(|error|stage::wrap(error,"worker","unknown")).and_then(|result|result);
                    match outcome {
                        Ok(Completed::Connected(mut next,elapsed))=> {
                            let mut value=cli::connection_info(&next,timeout,elapsed,elapsed);
                            if let Some(id) = active_id.clone() { value["id"] = id; }
                            if let Err(error) = output::write(value) {
                                next.finish_terminal().await;
                                return Err(error);
                            }
                            next.setup_errors.clear();
                            connection = Some(next);
                        },
                        Ok(Completed::Executed(mut next,result,elapsed,reused))=> {
                            let failed=!result.error.is_empty() || result.exit_code!=0;
                            had_failure|=failed;
                            let mut value=output::result(active_id.clone(),&result,elapsed);
                            value["connection_id"]=json!(next.id);value["reused_connection"]=json!(reused);
                            if !next.setup_errors.is_empty(){value["setup_errors"]=json!(next.setup_errors);}
                            if !reused {
                                value["connection"] = cli::connection_info(
                                    &next, timeout, next.connect_elapsed, next.connect_elapsed,
                                );
                            }
                            if let Err(error) = output::write(value) {
                                next.finish_terminal().await;
                                return Err(error);
                            }
                            next.setup_errors.clear();
                            connection = Some(next);
                            if failed && !continue_on_error {
                                for (id,_,_) in queue.drain(..) {
                                    let mut cancelled=rejected(id,"cancelled","Queued request was not started because the preceding command failed; use --continue-on-error only for independent commands");
                                    cancelled["phase"]=json!("queue");output::write(cancelled)?;
                                }
                            }
                        },
                        Err(error)=> {
                            had_failure=true;
                            let fatal = error.is::<stage::PeerClosed>();
                            let mut value=output::failure(active_id.clone(),&error,fatal,started.elapsed());
                            value["connection_lost"]=json!(true);
                            output::write(value)?;connection=None;
                            for (id,_,_) in queue.drain(..) {
                                let mut cancelled=rejected(id,"cancelled","Queued request was not started because the preceding connection failed");
                                cancelled["phase"]=json!("queue");output::write(cancelled)?;
                            }
                            if fatal { return Ok(1); }
                        }
                    }
                    active_id = None;
                    active_op = "";
                    active_connection = None;
                },
                message=async { match connection.as_mut(){Some(connection)=>connection.receive_idle().await,None=>pending().await} } => {
                    match message {
                        Ok(message)=>if let Some(message::Union::TestDelay(delay))=message.union {
                            if let Some(connection)=connection.as_mut(){crate::client::handle_test_delay(delay,connection.terminal_stream()?).await;}
                        },
                        Err(error)=> {
                            had_failure=true;
                            let fatal = error.is::<stage::PeerClosed>();
                            output::write(json!({"event":"connection_lost","error":format!("{error:#}"),"fatal":fatal,
                                "connection_id":connection.as_ref().map(|c|c.id.clone()),"state":"disconnected"}))?;
                            connection=None;
                            for (id,_,_) in queue.drain(..) {
                                let mut cancelled=rejected(id,"cancelled","Queued request was not started because the connection was lost");
                                cancelled["phase"]=json!("queue");output::write(cancelled)?;
                            }
                            if fatal { return Ok(1); }
                        }
                    }
                }
                sig = tokio::signal::ctrl_c() => {
                    sig?;
                    hbb_common::bail!("Interrupted");
                }
                _ = async {
                    #[cfg(unix)]
                    { sigterm.recv().await; }
                    #[cfg(not(unix))]
                    { pending::<()>().await; }
                } => {
                    hbb_common::bail!("Terminated");
                }
            }
        }
    }.await;
    close_idle(&mut connection).await;
    // Stop the worker before sampling the phase. It could otherwise dispatch a
    // command between a "not_started" snapshot and the abort.
    let mut stopped = true;
    if let Some(worker) = worker {
        stopped = worker.stop().await;
    }
    let interrupted_stage = if active_op == "exec" && !stopped {
        Some(("execution", active_connection))
    } else if active_op == "exec" {
        Some(
            active_stage
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
        )
    } else {
        None
    };
    match result {
        Ok(code) => Ok(code),
        Err(error) if stage::describe(&error).1 == "output" => Err(error),
        Err(error) => {
            for (id, _, _) in queue.drain(..) {
                let mut value = rejected(
                    id,
                    "cancelled",
                    "Queued request cancelled because the session input failed",
                );
                value["phase"] = json!("queue");
                output::write(value)?;
            }
            let (exec_state, conn_id) = match interrupted_stage {
                Some(("execution", conn_id)) => ("unknown", conn_id),
                Some((_, conn_id)) => ("not_started", conn_id),
                None => ("not_started", None),
            };
            let error = stage::wrap(error, "input", exec_state);
            let mut value = output::failure(active_id, &error, true, started.elapsed());
            if let Some(conn_id) = conn_id {
                value["connection_id"] = json!(conn_id);
            }
            output::write(value)?;
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(not(feature = "embedded-ssh"))]
    #[tokio::test]
    async fn active_cancel_sends_a_kcp_close_after_exactly_one_dispatch() {
        use base::message_proto::Features;
        let ((pump, stream), (_remote, mut peer)) = crate::kcp_stream::tests::establish().await;
        let mut connection = cli::Connection::test_kcp(pump, stream);
        connection.peer.features = Some(Features {
            terminal_exec: true, ..Default::default()
        }).into();
        let options = cli::ConnectOptions {
            connect_id: "test".into(), id: "test".into(), relay: false,
            token_override: Some("test".into()), device_password: String::new(),
            admin: None, timeout: 1, expected_platform: None, expected_hostname: None, ssh: None,
        };
        let request = TerminalExecRequest {
            shell: ExecShell::BASH.into(), script: b"true".to_vec().into(),
            timeout_seconds: 30, ..Default::default()
        };
        let stage = std::sync::Arc::new(std::sync::Mutex::new(("connect", None)));
        let worker = Worker::execute(
            Some(connection), options, super::super::auth::account_digest("test"),
            request, 1, stage.clone(),
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            assert!(matches!(cli::receive(&mut peer).await.unwrap().union,
                Some(message::Union::TerminalAction(action)) if action.has_exec()));
            assert!(worker.stop().await);
            assert_eq!(stage.lock().unwrap().0, "execution");
            let close = cli::receive(&mut peer).await.unwrap_err();
            assert!(close.is::<stage::PeerClosed>());
        }).await.unwrap();
    }

    #[test]
    fn schema_errors_keep_only_unambiguous_request_ids() {
        for (line, id) in [
            (r#"{"id":"check","timeout":"15"}"#, json!("check")),
            (r#"{"typo":true,"id":42}"#, json!(42)),
            (r#"{"id":1,"id":2}"#, Value::Null),
            (r#"{"id":42,"script":"unfinished"#, Value::Null),
            (r#"[42,"exec",null,"bash","pwd",null,10]"#, Value::Null),
        ] {
            let receipt = parse_command(line.as_bytes(), |_| false).err().unwrap();
            assert_eq!(receipt["code"], "invalid_request");
            assert_eq!(receipt["execution_state"], "not_started");
            assert_eq!(receipt["id"], id);
            assert_eq!(receipt.get("id").is_some(), !id.is_null());
        }
    }

    #[test]
    fn invalid_commands_never_complete_an_in_flight_id() {
        for line in [r#"{"id":"x","op":"status"}"#, r#"{"typo":1,"id":"x"}"#] {
            let receipt = parse_command(line.as_bytes(), |id| id == "x").err().unwrap();
            assert_eq!(receipt["event"], "rejected");
            assert_eq!(receipt["code"], "duplicate_id");
            assert_eq!(receipt["rejected_id"], "x");
            assert!(receipt.get("id").is_none());
        }
        for prefix in ["", "\u{feff}"] {
            let line = format!(r#"{prefix}{{"id":7,"op":"status"}}"#);
            let (id, cmd) = parse_command(line.as_bytes(), |_| false).unwrap();
            assert_eq!(id, Some(json!(7)));
            assert_eq!(cmd.op.as_deref(), Some("status"));
        }
    }

    #[test]
    fn session_commands_preserve_limits_and_admin_scope() {
        let parse = |line: &[u8], admin, timeout| -> ResultType<TerminalExecRequest> {
            serde_json::from_slice::<Command>(line)?.request(admin, timeout, None)
        };
        let line = br#"{"shell":"bash","script":"printf ok"}"#;
        assert_eq!(parse(line, false, 120).unwrap().timeout_seconds, 120);
        assert!(parse(line, true, 30).is_err());
        for line in [
            br#"{"shell":"bash","script":"exit","timeout":301}"#.as_slice(),
            br#"{"shell":"bash","script":"exit","timeout":0}"#,
            br#"{"shell":"bash","script":"exit","typo":1}"#,
            br#"{"shell":"bash","script":""}"#,
        ] {
            assert!(parse(line, false, 30).is_err());
        }
        let line =
            serde_json::to_vec(&json!({"shell": "pwsh", "script": "x".repeat(MAX_SCRIPT + 1)}))
                .unwrap();
        assert!(parse(&line, true, 30).is_err());
        assert!(parse(
            r#"{"shell":"powershell","script":"Write-Output '你好'","timeout":5}"#.as_bytes(),
            true,
            30
        )
        .is_ok());
    }

    #[test]
    fn local_script_and_default_shell_are_validated_without_consuming_stdin() {
        let file = std::env::temp_dir().join(format!("geodomdesk-cli-{}.sh", uuid::Uuid::new_v4()));
        std::fs::write(&file, "printf '你好'").unwrap();
        let command: Command =
            serde_json::from_value(json!({"id": "check", "script_file": &file})).unwrap();
        assert_eq!(command.id.as_ref().unwrap(), "check");
        let request = command.request(false, 15, Some(ExecShell::BASH)).unwrap();
        assert_eq!(request.script.as_ref(), "printf '你好'".as_bytes());
        for value in [
            json!({"script_file": "-"}),
            json!({"script": "exit", "script_file": &file}),
        ] {
            let command: Command = serde_json::from_value(value).unwrap();
            assert!(command.request(false, 15, Some(ExecShell::BASH)).is_err());
        }
        std::fs::remove_file(&file).unwrap();
        assert!(!input::wants_json(
            &["exec", "--command", "--json"].map(String::from)
        ));
        assert!(input::wants_json(
            &["exec", "--command", "pwd", "--json"].map(String::from)
        ));
        let mut command: Command =
            serde_json::from_value(json!({"id": 7, "script": "exit"})).unwrap();
        let id = command.id.take();
        let result = output::result(id, &Default::default(), Duration::from_millis(23));
        assert_eq!(result["id"], 7);
        assert_eq!(result["elapsed_ms"], 23);
    }
    #[test]
    fn controls_cannot_silently_execute_or_ignore_scripts() {
        let command: Command =
            serde_json::from_value(json!({"op":"reconnect","id":"reset"})).unwrap();
        assert!(command.control().is_ok());
        for value in [
            json!({"op":"cancel","script":"exit"}),
            json!({"op":"status","timeout":1}),
        ] {
            let command: Command = serde_json::from_value(value).unwrap();
            assert!(command.control().is_err());
        }
        let command: Command =
            serde_json::from_value(json!({"script":"pwd","connection":"invalid"})).unwrap();
        assert!(command.request(false, 15, Some(ExecShell::BASH)).is_err());
    }
}
