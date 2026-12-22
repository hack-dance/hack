//! Optional progress for locked dependency caches. Helpers use the selected
//! Docker transport, never the Compose environment. Only the NDJSON writer
//! can fail the launch here. Losing the event feed grants no extra time.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const PROJECT: &str = "com.docker.compose.project";
const SERVICE: &str = "com.docker.compose.service";
const INSPECT: &str =
    r#"{"labels":{{json .Config.Labels}},"startedAt":{{json .State.StartedAt}},"id":{{json .Id}}}"#;
const LIMIT: usize = 1_048_576;
const LINE: usize = 4096;

pub(super) struct Feed {
    since: i128,
    events: Option<Reader>,
    services: BTreeMap<String, Watch>,
}

impl Feed {
    pub(super) fn start(scope: &Scope, services: &[String]) -> Option<Self> {
        scope.progress?;
        if !(1..=32).contains(&services.len())
            || !name(scope.project)
            || services.iter().any(|s| !name(s))
        {
            return None;
        }
        let readers: BTreeMap<_, _> = services
            .iter()
            .map(|s| (s.clone(), Watch::default()))
            .collect();
        if readers.len() != services.len() {
            return None;
        }
        let since = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
        let events = Reader::new(
            scope,
            &[
                "events",
                "--since",
                &(since / 1000).to_string(),
                "--filter",
                "type=container",
                "--filter",
                "event=start",
                "--filter",
                &format!("label={PROJECT}={}", scope.project),
                "--format",
                "{{json .}}",
            ],
            LIMIT,
        )?;
        Some(Self {
            since,
            events: Some(events),
            services: readers,
        })
    }

    pub(super) fn poll(&mut self, scope: &Scope) -> Result<(), Error> {
        if let Some(reader) = &mut self.events {
            let done = reader.drain(|line| {
                if let Some((service, id)) = event(line, scope.project, self.since)
                    && let Some(watch) = self.services.get_mut(&service)
                    && watch.attempts < 2
                    && !watch.claimed
                {
                    watch.queued = Some(id);
                }
            });
            if !matches!(done, Ok(false)) {
                self.events = None;
            }
        }
        for (service, watch) in &mut self.services {
            if interrupted_exit(scope.signal).is_some() {
                return Err(conflict());
            }
            watch.poll(scope, service, self.since)?;
        }
        Ok(())
    }
}

fn name(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn event(line: &[u8], project: &str, since: i128) -> Option<(String, String)> {
    let value: Value = serde_json::from_slice(line).ok()?;
    let actor = &value["Actor"];
    let labels = &actor["Attributes"];
    let service = labels[SERVICE].as_str()?;
    let id = actor["ID"].as_str()?;
    if value["Type"] != "container"
        || value["Action"] != "start"
        || labels[PROJECT] != project
        || id.len() != 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || value["timeNano"]
            .as_f64()
            .is_some_and(|n| n / 1_000_000.0 < since as f64)
    {
        return None;
    }
    Some((service.to_owned(), id.to_owned()))
}

// An event is only a hint. An exact inspect response binds the project,
// service and container incarnation before any log bytes are interpreted.
fn started_at(line: &[u8], project: &str, service: &str, id: &str, since: i128) -> Option<String> {
    let v: Value = serde_json::from_slice(line).ok()?;
    let stamp = v["startedAt"].as_str()?;
    let start = OffsetDateTime::parse(stamp, &Rfc3339).ok()?;
    (v["id"] == id
        && v["labels"][PROJECT] == project
        && v["labels"][SERVICE] == service
        && start.unix_timestamp_nanos() / 1_000_000 >= since)
        .then(|| stamp.to_owned())
}

#[derive(Default)]
struct Watch {
    attempts: u8,
    queued: Option<String>,
    inspection: Option<Inspection>,
    claimed: bool,
    logs: Option<Reader>,
    reported: BTreeSet<&'static str>,
}

struct Inspection {
    id: String,
    reader: Reader,
    rows: usize,
    stamp: Option<String>,
}

impl Watch {
    fn poll(&mut self, scope: &Scope, service: &str, since: i128) -> Result<(), Error> {
        if !self.claimed
            && self.inspection.is_none()
            && self.attempts < 2
            && let Some(id) = self.queued.take()
        {
            self.attempts += 1;
            self.inspection = Reader::new(scope, &["inspect", "--format", INSPECT, &id], 16_384)
                .map(|reader| Inspection {
                    id,
                    reader,
                    rows: 0,
                    stamp: None,
                });
        }
        if let Some(mut check) = self.inspection.take()
            && check.reader.task.elapsed() < Duration::from_secs(5)
        {
            match check.reader.drain(|line| {
                check.rows += 1;
                check.stamp = started_at(line, scope.project, service, &check.id, since);
            }) {
                Ok(false) => self.inspection = Some(check),
                Ok(true) if check.rows == 1 => {
                    if let Some(stamp) = check.stamp {
                        self.claimed = true;
                        self.logs = Reader::new(
                            scope,
                            &["logs", "--follow", "--since", &stamp, &check.id],
                            LIMIT,
                        );
                    }
                }
                _ => {}
            }
        }
        if let Some(logs) = &mut self.logs {
            let mut sent = Ok(());
            let done = logs.drain(|line| {
                let Some(phase) = phase(line) else {
                    return;
                };
                if sent.is_ok() && self.reported.insert(phase) {
                    sent = scope.phase_for(Some(service), phase);
                }
            });
            sent?;
            if !matches!(done, Ok(false)) {
                self.logs = None;
            }
        }
        Ok(())
    }
}

fn phase(line: &[u8]) -> Option<&'static str> {
    let name = line.strip_prefix(b"HACK_DEPENDENCY_PHASE_V1 ")?;
    ["waiting", "installing", "verifying", "ready", "failed"]
        .into_iter()
        .find(|p| p.as_bytes() == name)
}

struct Reader {
    task: Task,
    remaining: usize,
    pending: Vec<u8>,
}

impl Reader {
    fn new(scope: &Scope, args: &[&str], remaining: usize) -> Option<Self> {
        if interrupted_exit(scope.signal).is_some() {
            return None;
        }
        let mut cmd = scope.docker(args, &[]).ok()?;
        let mut task = Task::start(&mut cmd, Kind::Follow).ok()?;
        task.sweep_on_exit();
        Some(Self {
            task,
            remaining,
            pending: Vec::new(),
        })
    }

    // Keep at most one partial line and one overflow byte. Neither an
    // oversized suffix nor an unterminated final line is a protocol frame.
    fn drain(&mut self, mut accept: impl FnMut(&[u8])) -> io::Result<bool> {
        let (exit, _) = self.task.try_stream(|stderr, chunk| {
            let Some(chunk) = chunk.filter(|_| !stderr) else {
                return Ok(());
            };
            self.remaining = self
                .remaining
                .checked_sub(chunk.len())
                .ok_or(io::ErrorKind::InvalidData)?;
            for part in chunk.split_inclusive(|&b| b == b'\n') {
                let end = part.strip_suffix(b"\n");
                let bytes = end.unwrap_or(part);
                let take = bytes.len().min(LINE + 1 - self.pending.len());
                self.pending.extend_from_slice(&bytes[..take]);
                if end.is_some() {
                    if self.pending.len() <= LINE {
                        accept(&self.pending);
                    }
                    self.pending.clear();
                }
            }
            Ok(())
        })?;
        match exit {
            None => Ok(false),
            Some(status) if status.success() => Ok(true),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}
