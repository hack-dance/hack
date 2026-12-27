use super::{
    Journal, files,
    format::{Event, Offsets, state},
};
use crate::output;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io, process::ExitCode};

#[derive(Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Identity {
    pub pid: u32,
    #[serde(skip_serializing)]
    pub birth: String,
    pub process_group_id: u32,
}
#[derive(Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Owner {
    #[serde(flatten)]
    pub identity: Identity,
    #[serde(skip_serializing)]
    pub session_id: Option<u32>,
    pub new_session: bool,
}

impl Identity {
    fn valid(&self) -> bool {
        self.pid > 0 && self.process_group_id > 0 && !self.birth.is_empty()
    }
}
impl Journal {
    pub(super) fn owner(&self) -> Option<Option<Owner>> {
        let Some(record) = files::identity(&self.path.join("owner.json"), &self.dir)? else {
            return Some(None);
        };
        Some(
            serde_json::from_slice::<Owner>(record.contents())
                .ok()
                .filter(|value| value.identity.valid() && value.session_id != Some(0)),
        )
    }
    pub(super) fn child(&self) -> Option<Option<Identity>> {
        let Some(record) = files::identity(&self.path.join("child.json"), &self.dir)? else {
            return Some(None);
        };
        Some(
            serde_json::from_slice::<Identity>(record.contents())
                .ok()
                .filter(Identity::valid),
        )
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Limits {
    timeout_ms: i64,
    stall_after_ms: i64,
    retention_ms: i64,
}
impl super::format::Meta {
    pub(super) fn limits(&self) -> Limits {
        Limits {
            timeout_ms: self.timeout_ms,
            stall_after_ms: self.stall_after_ms,
            retention_ms: self.retention_ms,
        }
    }
}
#[derive(Serialize)]
struct Redaction {
    values: u64,
    partial: bool,
}
use super::identity::Ownership;
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Inspection<'a> {
    command_id: &'a str,
    state: &'static str,
    operation: &'a str,
    backend: &'a str,
    project_id: &'a str,
    instance_id: &'a str,
    service: &'a str,
    argv: &'a [String],
    workdir: Option<&'a str>,
    accepted_at: &'a str,
    started_at: Option<&'a str>,
    ended_at: Option<&'a str>,
    expires_at: Option<String>,
    writer_version: &'a str,
    format_version: u64,
    limits: Limits,
    capture: &'a str,
    live_output: &'a str,
    stall_detection: &'a str,
    redaction: Redaction,
    output: Offsets,
    stalls: usize,
    supervisor: Option<Owner>,
    child: Option<Identity>,
    ownership: Ownership,
    latest_cursor: Option<&'a str>,
    earliest_cursor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended: Option<&'a indexmap::IndexMap<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_durability: Option<&'static str>,
}

pub(super) fn show(
    journal: &Journal,
    events: &[Event],
    ownership: Ownership,
    machine: bool,
) -> io::Result<ExitCode> {
    let meta = &journal.meta;
    let ended = events.iter().find(|e| e.ended());
    let data = Inspection {
        command_id: &meta.command_id,
        state: state(events, u64::MAX),
        operation: &meta.operation,
        backend: &meta.backend,
        project_id: &meta.project_id,
        instance_id: &meta.instance_id,
        service: &meta.service,
        argv: &meta.argv,
        workdir: meta.workdir.as_deref(),
        accepted_at: &meta.accepted_at,
        started_at: events
            .iter()
            .find(|e| e.kind == "command.started")
            .map(|e| e.time.as_str()),
        ended_at: ended.map(|e| e.time.as_str()),
        expires_at: meta.expires(),
        writer_version: &meta.writer_version,
        format_version: meta.format_version,
        limits: meta.limits(),
        capture: &meta.capture,
        live_output: &meta.live_output,
        stall_detection: &meta.stall_detection,
        redaction: Redaction {
            values: meta.redaction.values,
            partial: true,
        },
        output: Offsets::collect(events.iter()),
        stalls: events
            .iter()
            .filter(|e| e.kind == "command.stalled")
            .count(),
        supervisor: journal.owner().ok_or(io::ErrorKind::PermissionDenied)?,
        child: journal.child().ok_or(io::ErrorKind::PermissionDenied)?,
        ownership,
        latest_cursor: events.last().map(|e| e.cursor.as_str()),
        earliest_cursor: meta.cursor(0),
        ended: ended.map(|e| &e.payload),
        end_durability: ended
            .filter(|_| journal.path.join("end-unsynced").symlink_metadata().is_ok())
            .map(|_| "not_confirmed"),
    };
    journal.current()?;
    if machine {
        output::result(data)?
    } else {
        output::json(data)?
    }
    Ok(ExitCode::SUCCESS)
}
