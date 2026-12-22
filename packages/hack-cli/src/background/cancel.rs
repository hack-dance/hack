//! Commit the request before signalling. An existing terminal record wins,
//! including an exit that raced the request or lost its final newline.
use super::{
    Journal,
    format::{Event, Offsets},
    stop::{Attempt, pause},
    writer::Writer,
};
use crate::{inputs, output};
use serde::Serialize;
use serde_json::Value;
use std::{
    io,
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Confirmed<'a> {
    supervisor_signalled: bool,
    child_group_signalled: bool,
    child_exited: bool,
    container_process: &'a str,
    descendants: &'a str,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cancellation<'a> {
    command_id: &'a str,
    outcome: &'a str,
    already_ended: bool,
    confirmed: Confirmed<'a>,
    refused: Vec<&'static str>,
}
impl Cancellation<'_> {
    fn show(self, machine: bool) -> io::Result<ExitCode> {
        if machine {
            output::result(self)?
        } else {
            let note = if self.confirmed.container_process == "not_confirmed" {
                " The process inside the container is not confirmed stopped."
            } else {
                ""
            };
            let action = if self.already_ended {
                "already ended"
            } else {
                "cancel requested"
            };
            output::text(&format!(
                "{}: {action}; outcome {}.{note}",
                self.command_id, self.outcome
            ))?
        }
        Ok(ExitCode::SUCCESS)
    }
}
fn ended(end: &Event, machine: bool) -> io::Result<ExitCode> {
    let outcome = end.field("outcome").as_str().unwrap_or("unknown");
    let container_process = end
        .field("containerProcess")
        .as_str()
        .filter(|s| matches!(*s, "stopped" | "not_applicable"))
        .unwrap_or("not_confirmed");
    Cancellation {
        command_id: &end.command_id,
        outcome,
        already_ended: true,
        confirmed: Confirmed {
            supervisor_signalled: false,
            child_group_signalled: false,
            child_exited: true,
            container_process,
            descendants: "not_applicable",
        },
        refused: Vec::new(),
    }
    .show(machine)
}

impl Journal {
    fn end(&self) -> io::Result<Option<Event>> {
        Ok(self.events()?.into_iter().find(Event::ended))
    }
    fn settle(&self, attempt: &Attempt, signal: &AtomicUsize) -> io::Result<Option<Event>> {
        let begin = Instant::now();
        while attempt.supervisor && begin.elapsed() < Duration::from_secs(6) {
            if let Some(event) = self.end()? {
                return Ok(Some(event));
            }
            if !self.still_owned(attempt) {
                break;
            }
            pause(signal)?;
        }
        let _lock = self.recovery_lock(signal)?;
        if let Some(event) = self.end()? {
            return Ok(Some(event));
        }
        if !self.still_owned(attempt)
            || self.stopping(attempt.owner.as_ref(), signal)
            || !self.force_stop(attempt, signal)?
        {
            return Ok(None);
        }
        let events = self.reconcile()?;
        if let Some(end) = events.iter().find(|e| e.ended()) {
            if self.needs_scrub() {
                self.scrub(&events, false)?;
            }
            return Ok(Some(end.clone()));
        }
        let mut writer = Writer::new(self, &events)?;
        let truncated = if self.needs_scrub() {
            self.truncate_unverified(&mut writer, &events)?
        } else {
            Offsets::collect(events.iter()).truncated
        };
        if !self.still_owned(attempt) || !self.child_gone(signal) {
            return Ok(None);
        }
        let reason = if attempt.owner.is_some() {
            "supervisor_unresponsive"
        } else {
            "cancelled_before_start"
        };
        let mut payload = super::writer::Payload::from([
            ("outcome".into(), "cancelled".into()),
            ("reason".into(), reason.into()),
            ("exitCode".into(), Value::Null),
            ("signal".into(), Value::Null),
            ("durationMs".into(), self.elapsed().into()),
            ("truncated".into(), truncated.into()),
            (
                "suppressed".into(),
                (self.meta.capture == "metadata").into(),
            ),
            ("containerProcess".into(), "not_confirmed".into()),
        ]);
        if attempt.descendants == "not_confirmed" {
            payload.insert("descendants".into(), "not_confirmed".into());
        }
        writer.write("command.ended", payload).map(Some)
    }

    pub(super) fn mark_cancel(&self) -> io::Result<()> {
        if inputs::absent(&self.path.join("cancel.json")) {
            let record = serde_json::to_vec(&serde_json::json!({"requestedAt":output::now()}))?;
            if let Err(error) = self
                .dir
                .create_record(c"cancel.json", &record, || self.current())
                && error.kind() != io::ErrorKind::AlreadyExists
                && !super::writer::full(&error)
            {
                return Err(error);
            }
        }
        Ok(())
    }
    pub(super) fn cancel(&self, machine: bool, signal: &AtomicUsize) -> io::Result<ExitCode> {
        if let Some(event) = self.end()? {
            return ended(&event, machine);
        }
        self.mark_cancel()?;
        let owner = self.owner().ok_or(io::ErrorKind::PermissionDenied)?;
        let child = self.child().ok_or(io::ErrorKind::PermissionDenied)?;
        let attempt = self.request_stop(owner.as_ref(), child.as_ref(), signal)?;
        let event = self.settle(&attempt, signal)?;
        let outcome = event
            .as_ref()
            .and_then(|e| e.field("outcome").as_str())
            .unwrap_or_else(|| {
                if self.stopping(self.owner().flatten().as_ref(), signal) {
                    "cancelling"
                } else {
                    "unconfirmed"
                }
            });
        let stopped = event
            .as_ref()
            .is_some_and(|e| e.field("containerProcess") == "stopped");
        let child_exited = self.child_gone(signal);
        self.audit("cancel", None, Some(outcome));
        Cancellation {
            command_id: &self.meta.command_id,
            outcome,
            already_ended: false,
            confirmed: Confirmed {
                supervisor_signalled: attempt.supervisor,
                child_group_signalled: attempt.group,
                child_exited,
                container_process: if stopped { "stopped" } else { "not_confirmed" },
                descendants: attempt.descendants,
            },
            refused: attempt.refused,
        }
        .show(machine)
    }
}
