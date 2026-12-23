//! One owned process group per tool invocation. Never reissue work after
//! spawn. Cancellation, a deadline and output limits all drain the same pipes.
use super::{Session, arguments::Plan, budget, projection};
use crate::{
    host::Program,
    output,
    process::{self, Kind, Task},
    settings,
};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub(super) const LIMIT: usize = 8 * 1024 * 1024;

fn invocation(session: &Session, plan: &Plan<'_>) -> io::Result<(Command, String)> {
    let bin = settings::var("HACK_MCP_COMMAND")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            if settings::var("HACK_CANDIDATE_DEFAULT").as_deref() == Some("native") {
                None
            } else {
                Program::on_path("hack")
            }
        })
        .unwrap_or_else(|| session.exe.clone());
    let command = std::iter::once(bin.to_string_lossy().to_string())
        .chain(plan.argv.iter().cloned())
        .map(|arg| {
            if arg.contains(' ') {
                json!(arg).to_string()
            } else {
                arg
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let own = fs::metadata(&bin)
        .ok()
        .zip(fs::metadata(&session.exe).ok())
        .is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino());
    let mut cmd = Command::new(if own { &session.exe } else { &bin });
    cmd.current_dir(env::current_dir()?)
        .args(&plan.argv)
        .env("HACK_NO_INTERACTIVE", "1");
    if env::var_os("HACK_ORIGIN").is_none() {
        cmd.env("HACK_ORIGIN", "agent");
    }
    // Only a deliberate re-exec of this executable can inherit material for
    // decrypting managed layers. Never forward it to a PATH replacement.
    if !own {
        for key in process::KEY_MATERIAL {
            cmd.env_remove(key);
        }
    }
    process::login_context(&mut cmd);
    if plan.tool == "command.start" {
        cmd.env("HACK_COMMAND_CALLER", &session.caller);
    }
    let program = Program::prepare(&cmd).ok_or(io::ErrorKind::NotFound)?;
    Ok((program.into_command(), command))
}

fn audit(session: &Session, tool: &str, command: &str, exit: i32) -> io::Result<()> {
    fs::create_dir_all(&session.home)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(session.home.join("mcp-audit.log"))?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
        return Ok(());
    }
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    let mut record = serde_json::to_vec(
        &json!({"ts":output::now(),"tool":tool,"command":command,"exit_code":exit}),
    )?;
    record.push(b'\n');
    file.write_all(&record)
}

#[derive(Default)]
struct Logs {
    events: Vec<Value>,
    cursor: usize,
    scanned: usize,
    count: u64,
    max: Option<u64>,
    failed: bool,
    full: bool,
}
impl Logs {
    fn consume(&mut self, bytes: &mut Vec<u8>, finished: bool, ignore_failure: bool) {
        if self.full {
            bytes.truncate(self.cursor);
            return;
        }
        while self.cursor < bytes.len() {
            let rest = &bytes[self.cursor..];
            let end = match bytes[self.scanned..].iter().position(|b| *b == b'\n') {
                Some(n) => self.scanned - self.cursor + n + 1,
                None if finished => rest.len(),
                None => {
                    self.scanned = bytes.len();
                    break;
                }
            };
            self.cursor += end;
            self.scanned = self.cursor;
            let Ok(event) = serde_json::from_slice::<Value>(&rest[..end]) else {
                continue;
            };
            if !event.is_object() {
                continue;
            }
            let kind = &event["type"];
            if !ignore_failure
                && (kind == "error"
                    || kind == "end"
                        && event["reason"]
                            .as_str()
                            .is_some_and(|r| !matches!(r, "eof" | "closed")))
            {
                self.failed = true;
            }
            if kind == "log" {
                self.count += 1;
            }
            self.events.push(event);
            if self.max == Some(self.count) {
                bytes.truncate(self.cursor);
                self.full = true;
                break;
            }
        }
    }
    fn project(self, payload: &mut Value, stop: &str, elapsed: u128, timeout: u64, tail: &Value) {
        let mut limits = json!({"tail":tail});
        let mut data = json!({"count":self.events.len(),"cutoff":null});
        data["events"] = Value::Array(self.events);
        if let Some(max) = self.max {
            limits["maxEvents"] = json!(max);
            limits["maxMs"] = json!(timeout);
            data["stop_reason"] = json!(stop);
            data["duration_ms"] = json!(elapsed);
        }
        data["limits"] = limits;
        let failed = self.failed || stop == "eof" && payload["exitCode"] != 0;
        payload["ok"] = json!(!failed);
        if failed {
            payload["error"] = json!({"code":"E_UNEXPECTED","reason":"backend_error","message":"Log backend failed. Run 'hack logs' for details."});
        } else {
            data["cutoff"] = match stop {
                "max_events" => json!({"bound":"events","limit":self.max}),
                "timeout" => json!({"bound":"time","limit":timeout}),
                "output_limit" => json!({"bound":"bytes","limit":LIMIT}),
                _ => Value::Null,
            };
        }
        payload["data"] = data;
    }
}

#[derive(Default)]
struct Capture {
    out: Vec<u8>,
    err: Vec<u8>,
    received: usize,
    logs: Option<Logs>,
}
impl Capture {
    fn push(&mut self, stderr: bool, chunk: Option<&[u8]>, stop: &str) {
        let bytes = chunk.unwrap_or_default();
        let keep = bytes.len().min(LIMIT.saturating_sub(self.received));
        self.received = self.received.saturating_add(bytes.len());
        if stderr {
            self.err.extend_from_slice(&bytes[..keep]);
            return;
        }
        if self.logs.as_ref().is_some_and(|l| l.full) {
            return;
        }
        self.out.extend_from_slice(&bytes[..keep]);
        if let Some(logs) = self.logs.as_mut() {
            logs.consume(
                &mut self.out,
                chunk.is_none(),
                !matches!(stop, "eof" | "output_limit"),
            );
        }
    }
}

fn text(mut bytes: Vec<u8>, logs: bool, truncated: bool) -> String {
    if logs
        && truncated
        && let Err(e) = std::str::from_utf8(&bytes)
        && e.error_len().is_none()
    {
        bytes.truncate(e.valid_up_to());
    }
    let mut result = String::from_utf8_lossy(&bytes).into_owned();
    if logs {
        result = result.replace("\r\n", "\n");
        if !result.is_empty() && !result.ends_with('\n') {
            result.push('\n');
        }
    }
    result
}

pub(super) fn execute(
    session: &Session,
    plan: &Plan<'_>,
    input: &Value,
    cancel: &AtomicBool,
) -> io::Result<Value> {
    let (mut cmd, command) = invocation(session, plan)?;
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut task = Task::start(&mut cmd, Kind::Follow)?;
    let mut capture = Capture::default();
    if plan.tool.starts_with("logs.") {
        let max = (plan.tool == "logs.tail").then(|| input["maxEvents"].as_u64().unwrap_or(200));
        capture.logs = Some(Logs {
            max,
            ..Logs::default()
        });
    }
    let mut stop = "eof";
    let mut stopping = None;
    let status = loop {
        let finished = task.poll_stream(|err, chunk| {
            capture.push(err, chunk, stop);
            Ok(())
        })?;
        if stop == "eof" {
            stop = if cancel.load(Ordering::Acquire) {
                "cancelled"
            } else if capture.received > LIMIT {
                "output_limit"
            } else if capture.logs.as_ref().is_some_and(|logs| logs.full) {
                "max_events"
            } else if finished.is_none() && task.elapsed() >= Duration::from_millis(plan.timeout) {
                "timeout"
            } else {
                "eof"
            };
            if stop != "eof" && finished.is_none() {
                task.stop_and_sweep();
                stopping = Some(Instant::now());
            }
        }
        if let Some(status) = finished {
            break status;
        }
        if stopping.is_some_and(|time| time.elapsed() >= Duration::from_secs(2)) {
            task.signal_owned_group(libc::SIGKILL);
            stopping = None;
        }
    };
    let elapsed = task.elapsed().as_millis();
    let mut exit = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    let truncated = capture.received > LIMIT;
    let logs = capture.logs.is_some();
    let stdout = text(capture.out, logs, truncated);
    let mut stderr = text(capture.err, logs, truncated);
    if truncated {
        if logs {
            stderr.push_str("MCP output exceeded the 8 MiB capture limit; narrow the request with tail, since, until or service, or use the CLI for full output.\n");
        } else {
            exit = 1;
            stderr.push_str(
                "\nMCP output exceeded the 8 MiB capture limit; use the CLI for full output.\n",
            );
        }
    }
    let timeout = stop == "timeout" && !logs;
    if timeout {
        if exit == 0 {
            exit = 124;
        }
        stderr.push_str(&format!("\nStopped by the MCP server after timeoutMs ({} ms). Pass a larger timeoutMs (at most 600000) or start it in the background with hack.project.command.start.\n",plan.timeout));
    }
    if let Some(line) = plan.audit(input, &command) {
        let _ = audit(session, plan.name, &line, exit);
    }
    let mut payload = json!({"ok":exit==0&&!timeout,"command":command,"exitCode":exit,"stdout":stdout,"stderr":stderr});
    if truncated {
        payload["outputTruncated"] = json!(true);
    }
    if timeout {
        payload["timedOut"] = json!(true);
    }
    if let Some(logs) = capture.logs {
        logs.project(&mut payload, stop, elapsed, plan.timeout, &input["tail"]);
    } else {
        projection::project(plan, &mut payload);
    }
    Ok(budget::bound(payload))
}
