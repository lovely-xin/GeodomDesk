use base::message_proto::TerminalExecResult;
use hbb_common::{anyhow, ResultType};
use serde_json::{json, Value};
use std::{io::Write, time::Duration};

pub(super) fn line(message: impl std::fmt::Display) -> ResultType<()> {
    let mut output = std::io::stdout().lock();
    writeln!(output, "{message}")
        .and_then(|_| output.flush())
        .map_err(|error| super::stage::wrap(error.into(), "output", "finished"))
}

// Losing a diagnostic stream must not cancel a running command or its cleanup.
pub(super) fn notice(message: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr().lock(), "{message}");
}

pub(super) fn write(value: Value) -> ResultType<()> {
    write_to(std::io::stdout().lock(), &value, false)
}

pub(super) fn write_pretty(value: Value) -> ResultType<()> {
    write_to(std::io::stdout().lock(), &value, true)
}

fn write_to(mut output: impl Write, value: &Value, pretty: bool) -> ResultType<()> {
    let mut publish = || -> ResultType<()> {
        let mut data = if pretty {
            serde_json::to_vec_pretty(value)?
        } else {
            serde_json::to_vec(value)?
        };
        data.push(b'\n');
        output.write_all(&data)?;
        output.flush()?;
        Ok(())
    };
    publish().map_err(|error| {
        let state = match value["execution_state"].as_str() {
            Some("finished") => "finished",
            Some("not_started") => "not_started",
            _ => "unknown",
        };
        super::stage::wrap(error, "output", state)
    })
}

pub(super) fn result(id: Option<Value>, result: &TerminalExecResult, elapsed: Duration) -> Value {
    let mut value = json!({"event": "result", "encoding": "base64",
        "stdout": crate::encode64(&result.stdout), "stderr": crate::encode64(&result.stderr),
        "exit_code": result.exit_code, "error": result.error, "fatal": false,
        "ok": result.error.is_empty() && result.exit_code == 0,
        "elapsed_ms": elapsed.as_millis(), "execution_state":"finished", "retry_safe":false, "code":if !result.error.is_empty(){"remote_error"}else if result.exit_code!=0{"remote_exit"}else{"ok"}});
    if !result.error.is_empty() || result.exit_code != 0 {
        value["phase"] = json!("execution");
    }
    if let Some(id) = id {
        value["id"] = id;
    }
    value
}

pub(super) fn failure(
    id: Option<Value>,
    error: &anyhow::Error,
    fatal: bool,
    elapsed: Duration,
) -> Value {
    let (code, phase, state) = super::stage::describe(error);
    let mut value = json!({"event": "result", "error": format!("{error:#}"),
        "fatal": fatal, "ok": false, "elapsed_ms": elapsed.as_millis(),
        "code":code,"phase":phase,"execution_state":state,"retry_safe":state=="not_started"});
    value["connection_id"] = json!(error
        .downcast_ref::<super::stage::ConnectionId>()
        .map(|id| id.0.clone()));
    if let Some(history) = error.downcast_ref::<super::stage::SetupHistory>() {
        value["setup_errors"] = json!(history.0);
    }
    if let Some(id) = id {
        value["id"] = id;
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct BrokenPipe {
        fail_write: bool,
        writes: usize,
        flushes: usize,
    }

    impl Write for BrokenPipe {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            if self.fail_write && self.writes == 1 {
                Err(std::io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(data.len())
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes += 1;
            if self.flushes == 1 {
                Err(std::io::ErrorKind::BrokenPipe.into())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn lost_receipt_preserves_execution_state_and_never_appends_a_second_line() {
        for state in ["not_started", "unknown", "finished"] {
            for fail_write in [false, true] {
                let mut pipe = BrokenPipe { fail_write, ..Default::default() };
                let receipt = json!({"id":7,"execution_state":state});
                let error = write_to(&mut pipe, &receipt, false).unwrap_err();
                assert_eq!(super::super::stage::describe(&error).1, "output");
                let failure = failure(Some(receipt["id"].clone()), &error, true, Duration::ZERO);
                assert_eq!(failure["execution_state"], state);
                assert_eq!(failure["retry_safe"], state == "not_started");
                assert_eq!(pipe.writes, 1);
                assert!(pipe.flushes <= 1);
            }
        }
    }

    #[test]
    fn remote_failures_are_terminal_responses_and_not_replayable() {
        for (exit_code, error, code) in [(37, "", "remote_exit"), (0, "timeout", "remote_error")] {
            let result = result(None, &TerminalExecResult {
                exit_code, error: error.into(), ..Default::default()
            }, Duration::ZERO);
            assert_eq!(result["code"], code);
            assert_eq!(result["phase"], "execution");
            assert_eq!(result["execution_state"], "finished");
            assert_eq!(result["retry_safe"], false);
            assert_eq!(result["ok"], false);
        }
    }
}
