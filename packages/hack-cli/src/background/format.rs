//! The on-disk command journal is shared with the supervisor and MCP readers.
//! Only newline-committed records count, even after a partial ENOSPC write.
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) const FRAME: usize = 16 * 1024;
pub(super) const RECORD: usize = 1024 * 1024;
pub(super) const MAX_SAFE: u64 = (1u64 << 53) - 1;

pub(super) fn token(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

pub(super) fn command_id(s: &str) -> bool {
    s.strip_prefix("cmd_").is_some_and(|x| token(x, 26))
}

pub(super) fn millis(s: &str) -> Option<i64> {
    let stamp = OffsetDateTime::parse(s, &Rfc3339).ok()?;
    i64::try_from(stamp.unix_timestamp_nanos() / 1_000_000).ok()
}

pub(super) fn stamp(ms: i64) -> Option<String> {
    let t = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).ok()?;
    Some(crate::output::timestamp(t))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Meta {
    pub format_version: u64,
    pub writer_version: String,
    pub command_id: String,
    pub generation: String,
    pub request_key: Option<String>,
    pub fingerprint: String,
    pub operation: String,
    pub backend: String,
    pub project_id: String,
    pub project_root: String,
    pub instance_id: String,
    pub service: String,
    pub argv: Vec<String>,
    pub workdir: Option<String>,
    pub caller: String,
    pub accepted_at: String,
    pub timeout_ms: i64,
    pub stall_after_ms: i64,
    pub capture: String,
    pub retention_ms: i64,
    pub live_output: String,
    pub stall_detection: String,
    pub redaction: Redaction,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Redaction {
    pub values: u64,
}

impl Meta {
    pub fn valid(&self, id: &str) -> bool {
        self.format_version == 1
            && self.command_id == id
            && token(&self.generation, 8)
            && matches!(self.operation.as_str(), "exec" | "run")
            && matches!(self.backend.as_str(), "compose" | "native")
            && matches!(self.capture.as_str(), "full" | "metadata")
            && [&self.live_output, &self.stall_detection]
                .iter()
                .all(|s| matches!(s.as_str(), "available" | "unavailable"))
            && self.timeout_ms > 0
            && self.stall_after_ms >= 0
            && self.retention_ms >= 0
            && self.expires().is_some()
    }
    pub fn deadline(&self) -> Option<i64> {
        millis(&self.accepted_at)?.checked_add(self.timeout_ms)
    }
    pub fn expires(&self) -> Option<String> {
        stamp(self.deadline()?.checked_add(self.retention_ms)?)
    }
    pub fn cursor(&self, seq: u64) -> String {
        format!("{}:{}:{seq}", self.command_id, self.generation)
    }
    pub fn after(&self, cursor: Option<&str>) -> Option<(u64, bool)> {
        let Some(cursor) = cursor else {
            return Some((0, false));
        };
        let mut fields = cursor.split(':');
        let (id, generation, seq) = (fields.next()?, fields.next()?, fields.next()?);
        if fields.next().is_some()
            || id != self.command_id
            || !token(generation, 8)
            || seq.len() > 12
            || !seq.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        Some((seq.parse().ok()?, generation != self.generation))
    }
    pub fn envelope(&self, seq: u64, kind: &str, payload: IndexMap<String, Value>) -> Event {
        let suffix = if kind == "gap" {
            "gap".to_owned()
        } else {
            seq.to_string()
        };
        Event {
            v: 1,
            id: format!("{}.{}.{suffix}", self.command_id, self.generation),
            seq,
            cursor: self.cursor(seq),
            time: crate::output::now(),
            project_id: self.project_id.clone(),
            instance_id: self.instance_id.clone(),
            command_id: self.command_id.clone(),
            service: self.service.clone(),
            kind: kind.to_owned(),
            payload,
        }
    }
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct Event {
    pub v: u32,
    pub id: String,
    pub seq: u64,
    pub cursor: String,
    pub time: String,
    pub project_id: String,
    pub instance_id: String,
    pub command_id: String,
    pub service: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: IndexMap<String, Value>,
}

impl Event {
    pub fn parse(meta: &Meta, line: &[u8]) -> Option<Self> {
        let e = serde_json::from_slice::<Self>(line).ok()?;
        (e.v == 1
            && e.seq > 0
            && e.seq <= MAX_SAFE
            && e.command_id == meta.command_id
            && e.cursor == meta.cursor(e.seq)
            && e.project_id == meta.project_id
            && e.instance_id == meta.instance_id
            && e.service == meta.service
            && matches!(
                e.kind.as_str(),
                "command.accepted"
                    | "command.started"
                    | "command.output"
                    | "command.stalled"
                    | "command.resumed"
                    | "command.output_truncated"
                    | "command.ended"
            ))
        .then_some(e)
    }
    pub fn field(&self, key: &str) -> &Value {
        self.payload.get(key).unwrap_or(&Value::Null)
    }
    pub fn range(&self) -> Option<(&str, u64, u64)> {
        if self.kind != "command.output" {
            return None;
        }
        let stream = self.field("stream").as_str()?;
        let offset = self.field("offset").as_u64()?;
        let length = self.field("length").as_u64()?;
        (matches!(stream, "stdout" | "stderr") && offset <= MAX_SAFE && length <= MAX_SAFE)
            .then_some((stream, offset, length))
    }
    pub fn ended(&self) -> bool {
        self.kind == "command.ended"
    }
}

pub(super) fn state(events: &[Event], through: u64) -> &'static str {
    let mut state = "accepted";
    for event in events.iter().filter(|e| e.seq <= through) {
        match event.kind.as_str() {
            "command.started" | "command.resumed" => state = "running",
            "command.stalled" => state = "stalled",
            "command.ended" => return "ended",
            _ => {}
        }
    }
    state
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Offsets {
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub captured_bytes: u64,
    pub truncated: bool,
}

impl Offsets {
    pub fn collect<'a>(events: impl Iterator<Item = &'a Event>) -> Self {
        let mut result = Self::default();
        for event in events {
            result.truncated |= event.kind == "command.output_truncated";
            if let Some((stream, start, len)) = event.range() {
                let position = if stream == "stdout" {
                    &mut result.stdout_bytes
                } else {
                    &mut result.stderr_bytes
                };
                *position = (*position).max(start + len);
                result.captured_bytes = result.captured_bytes.saturating_add(len);
            }
        }
        result
    }
}
