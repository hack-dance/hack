//! Lifecycle events are emitted only by the command holding the Compose
//! admission. From the first line on, every path owns its terminal envelope.
use super::*;
use serde::Serialize;
use std::{cell::Cell, sync::atomic::Ordering};

#[derive(Serialize)]
struct Start<'a> {
    schema: &'static str,
    r#type: &'static str,
    ts: String,
    action: &'a str,
    project: &'a str,
}

#[derive(Serialize)]
struct Event<'a> {
    r#type: &'static str,
    ts: String,
    service: Option<&'a str>,
    phase: &'a str,
}

pub(super) struct Progress<'a> {
    signal: &'a AtomicUsize,
    writer: stream::Writer<'static>,
    disconnected: Cell<bool>,
}

impl<'a> Progress<'a> {
    pub(super) fn start(
        cmd: &Invocation,
        project: &str,
        signal: &'a AtomicUsize,
    ) -> Result<Option<Self>, Error> {
        if !cmd.flag("progress") {
            return Ok(None);
        }
        // Never abandon half a JSON line on cancellation, or queue another
        // write after a timeout. Even the final cancellation line is bounded.
        static UNINTERRUPTED: AtomicUsize = AtomicUsize::new(0);
        let events = Self {
            signal,
            writer: stream::Writer::stdout(&UNINTERRUPTED).map_err(|_| unavailable())?,
            disconnected: Cell::new(false),
        };
        if interrupted_exit(signal).is_some() {
            return Err(unavailable());
        }
        events
            .line(Start {
                schema: "hack.lifecycle-progress.v1",
                r#type: "start",
                ts: output::now(),
                action: &cmd.path,
                project,
            })
            .map_err(|_| unavailable())?;
        Ok(Some(events))
    }

    fn line(&self, item: impl Serialize) -> io::Result<()> {
        if self.disconnected.get() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let mut line = serde_json::to_vec(&item)?;
        line.push(b'\n');
        self.writer
            .write_until(line, Some(Instant::now() + Duration::from_secs(2)))
            .inspect_err(|_| self.disconnected.set(true))
    }

    fn event(&self, service: Option<&str>, phase: &str) -> io::Result<()> {
        self.line(Event {
            r#type: "progress",
            ts: output::now(),
            service,
            phase,
        })
    }

    fn close(
        &self,
        lists: Option<&Value>,
        document: impl Serialize,
        exit: ExitCode,
    ) -> io::Result<ExitCode> {
        if let Some(lists) = lists {
            for (key, phase) in [
                ("started", "running"),
                ("running", "running"),
                ("completed", "completed"),
                ("stopped", "stopped"),
                ("failed", "failed"),
            ] {
                for name in lists[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if interrupted_exit(self.signal).is_some() {
                        return self.cancelled();
                    }
                    self.event(Some(name), phase)?;
                }
            }
        }
        if interrupted_exit(self.signal).is_some() {
            return self.cancelled();
        }
        self.line(document)?;
        Ok(exit)
    }

    fn cancelled(&self) -> io::Result<ExitCode> {
        let message = match self.signal.load(Ordering::Relaxed) as i32 {
            libc::SIGINT => "Interrupted by SIGINT.",
            libc::SIGTERM => "Interrupted by SIGTERM.",
            libc::SIGHUP => "Interrupted by SIGHUP.",
            _ => "Interrupted.",
        };
        self.line(output::error_document("E_CANCELLED", message, None::<()>))?;
        Ok(interrupted_exit(self.signal).unwrap_or(ExitCode::FAILURE))
    }

    pub(super) fn failure(&self, error: &Error) -> io::Result<ExitCode> {
        if self.disconnected.get() {
            return Ok(interrupted_exit(self.signal).unwrap_or(ExitCode::FAILURE));
        }
        let report = error.report();
        self.close(
            report.detail,
            output::error_document(report.code, report.message, report.detail),
            report.exit,
        )
    }
}

fn unavailable() -> Error {
    Error::Closed("E_CANCELLED", "Failed to write lifecycle progress.")
}

impl Scope<'_> {
    pub(super) fn phase(&self, phase: &str) -> Result<(), Error> {
        self.phase_for(None, phase)
    }

    pub(super) fn phase_for(&self, service: Option<&str>, phase: &str) -> Result<(), Error> {
        if let Some(progress) = self.progress {
            if interrupted_exit(self.signal).is_some() {
                return Err(unavailable());
            }
            progress.event(service, phase).map_err(|_| unavailable())?;
        }
        Ok(())
    }

    pub(super) fn result(&self, data: Value) -> io::Result<ExitCode> {
        match self.progress {
            Some(progress) => progress.close(
                data.get("services"),
                output::success_document(&data),
                ExitCode::SUCCESS,
            ),
            None => stream::result(data, self.signal),
        }
    }
}
