mod cursor;
use super::{Client, Run, Snapshot, Store};
use crate::{
    cli::Invocation,
    output::{self, stream::Writer},
    process::interrupted_exit,
};
use cursor::{Cursor, Item};
use serde_json::{Value, json};
use std::{
    io,
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(in crate::native::direct) fn follow(
    cmd: &Invocation,
    client: &Client<'_>,
    store: &Store,
    run: &Run,
) -> io::Result<ExitCode> {
    let json = cmd.flag("json");
    let Some((service, tail)) = select(cmd) else {
        let message = "Direct VM follow accepts a service and --tail 0..1000. Use --no-follow for a bounded snapshot.";
        return if json {
            output::stream_error("E_USAGE", message)
        } else {
            output::usage(false, "logs", message)
        };
    };
    let writer = Writer::stdout(client.signal)?;
    let reporter = Reporter {
        writer,
        diagnostic: Writer::open(io::stderr(), client.signal)?,
        interruptible: std::cell::Cell::new(false),
        json,
        branch: client.branch,
        many: service.is_none(),
    };
    let mut state = Cursor::default();
    let mut started = false;
    let result = (|| loop {
        reporter.writer.check()?;
        let Some(snapshot) = Snapshot::read(client, store, run, service, 0) else {
            break reporter.fail(
                started,
                "native_log_unavailable",
                "The Direct VM could not confirm the log source. Check hack ps.",
            );
        };
        if !started {
            let services = snapshot
                .services
                .iter()
                .map(|(row, _)| &row.service)
                .collect::<Vec<_>>();
            reporter.event(
                json!({"schema":"hack.logs.v1","type":"start","services":services,"follow":true}),
            )?;
            started = true;
        }
        let finished = match state.update(&snapshot, tail, |item| reporter.item(item)) {
            Ok(finished) => finished,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let message = "Direct VM log history changed or reached its limit. Read the available tail with hack logs --no-follow.";
                break reporter.fail(true, "native_log_history_gap", message);
            }
            Err(error) => break Err(error),
        };
        if finished {
            state.finish(|item| reporter.item(item))?;
            reporter.event(json!({"type":"end","reason":"native_log_service_stopped"}))?;
            break Ok(ExitCode::SUCCESS);
        }
        for _ in 0..10 {
            reporter.writer.check()?;
            std::thread::sleep(Duration::from_millis(50));
        }
    })();
    if let Some(code) = interrupted_exit(client.signal) {
        if started && json {
            let status = 128 + client.signal.load(Ordering::Relaxed);
            reporter.interrupted(status, io::stdout());
        }
        return Ok(code);
    }
    match result {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
        _ => result,
    }
}

fn select(cmd: &Invocation) -> Option<(Option<&str>, u16)> {
    let tail = cmd.native_tail(true)?;
    let service = cmd.value("@service");
    (cmd.only(&[
        "follow",
        "@service",
        "tail",
        "path",
        "project",
        "branch",
        "json",
        "no-interactive",
    ]) && service.is_none_or(super::super::status::service_name))
    .then_some((service, tail))
}

struct Reporter<'a> {
    writer: Writer<'a>,
    diagnostic: Writer<'a>,
    interruptible: std::cell::Cell<bool>,
    json: bool,
    branch: Option<&'a str>,
    many: bool,
}
impl Reporter<'_> {
    fn record(&self, mut event: Value) -> io::Result<Vec<u8>> {
        event["backend"] = "native".into();
        if let Some(branch) = self.branch
            && event["type"] != "notice"
        {
            event["branch"] = branch.into();
        }
        if event.get("ts").is_none() {
            event["ts"] = output::now().into();
        }
        let mut bytes = serde_json::to_vec(&event)?;
        bytes.push(b'\n');
        Ok(bytes)
    }
    fn event(&self, event: Value) -> io::Result<()> {
        if self.json {
            // Do not race an in-flight write or append a second end record.
            let may_end = event["type"] != "end";
            self.writer
                .write_tracked(self.record(event)?, None, || self.interruptible.set(false))?;
            self.interruptible.set(may_end);
        }
        Ok(())
    }
    fn interrupted(&self, status: usize, destination: impl std::os::fd::AsFd) {
        if !self.interruptible.replace(false) {
            return;
        }
        let signal = AtomicUsize::new(0);
        if let Ok(bytes) = self.record(json!({"type":"end","reason":format!("exit:{status}")}))
            && let Ok(writer) = Writer::open(destination, &signal)
        {
            let _ = writer.write_until(bytes, Some(Instant::now() + Duration::from_millis(100)));
        }
    }
    fn fail(&self, started: bool, reason: &str, message: &str) -> io::Result<ExitCode> {
        if started {
            self.event(json!({"type":"end","reason":reason}))?;
        }
        self.diagnostic.write(format!("{message}\n").into_bytes())?;
        Ok(ExitCode::FAILURE)
    }
    fn item(&self, item: Item<'_>) -> io::Result<()> {
        match item {
            Item::Restart(name) => {
                let message = format!("Service {name} restarted. Following the new container.");
                if self.json {
                    self.event(
                        json!({"type":"notice","reason":"native_log_restarted","message":message}),
                    )
                } else {
                    self.diagnostic.write(format!("{message}\n").into_bytes())?;
                    Ok(())
                }
            }
            Item::Log(name, stream, line) if self.json => {
                let entry = line.entry(name, stream);
                let ts = entry["timestamp"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(output::now);
                self.event(json!({"type":"log","ts":ts,"entry":entry}))
            }
            Item::Log(name, _, line) => {
                let prefix = if self.many {
                    format!("{name} | ")
                } else {
                    String::new()
                };
                self.writer
                    .write(format!("{prefix}{}\n", line.text).into_bytes())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, io::Read, os::unix::net::UnixStream};

    #[test]
    fn interrupt_during_a_snapshot_closes_exactly_one_completed_stream() {
        for finished in [false, true] {
            let signal = AtomicUsize::new(0);
            let (mut reader, out) = UnixStream::pair().unwrap();
            reader
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let reporter = Reporter {
                writer: Writer::open(&out, &signal).unwrap(),
                diagnostic: Writer::open(&out, &signal).unwrap(),
                interruptible: Cell::new(false),
                json: true,
                branch: None,
                many: false,
            };
            reporter.event(json!({"type":"start"})).unwrap();
            if finished {
                reporter
                    .event(json!({"type":"end","reason":"native_log_service_stopped"}))
                    .unwrap();
            }
            // An interrupted snapshot returns no data. The failure frame
            // must never be submitted to the canceled writer.
            signal.store(libc::SIGINT as usize, Ordering::Relaxed);
            let result = reporter.fail(true, "native_log_unavailable", "interrupted");
            assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Interrupted));
            reporter.interrupted(130, &out);
            drop(reporter);
            drop(out);
            let mut bytes = String::new();
            reader.read_to_string(&mut bytes).unwrap();
            let events = bytes
                .lines()
                .map(|s| serde_json::from_str::<Value>(s).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(events.len(), 2);
            assert_eq!(events[0]["type"], "start");
            assert_eq!(events[1]["type"], "end");
            assert_eq!(
                events[1]["reason"],
                if finished {
                    "native_log_service_stopped"
                } else {
                    "exit:130"
                }
            );
        }
    }
}
