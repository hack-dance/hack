//! Interoperate with the v1 append protocol. Recovery holds the same flock
//! as the supervisor. An unterminated record is invisible until the whole
//! envelope and its sequence have been checked and the newline is committed.
use super::{
    Journal, files,
    format::{Event, RECORD},
};
use crate::{inputs, output};
use indexmap::IndexMap;
use serde_json::Value;
use std::{
    ffi::CStr,
    fs::File,
    io::{self, Write},
    os::unix::fs::FileExt,
};

pub(super) type Payload = IndexMap<String, Value>;

pub(super) fn full(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

fn append(mut file: &File, bytes: &[u8]) -> io::Result<()> {
    let at = file.metadata()?.len();
    if file.write(bytes)? != bytes.len() {
        file.set_len(at)?;
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    Ok(())
}

impl Journal {
    fn mark(&self, pending: &CStr, target: &CStr) -> io::Result<()> {
        if self.dir.move_exclusive(pending, &self.dir, target).is_err() {
            self.dir.file(target, libc::O_CREAT | libc::O_WRONLY)?;
        }
        Ok(())
    }
    pub(super) fn mark_cut(&self) -> io::Result<()> {
        self.mark(c"output-cut.pending", c"output-cut")
    }
    fn sync_end(&self, file: &File) -> io::Result<()> {
        if file.sync_all().is_err() {
            self.mark(c"end-unsynced.pending", c"end-unsynced")?;
        }
        Ok(())
    }
    fn reserve(&self, operation: impl Fn() -> io::Result<()>) -> io::Result<()> {
        match operation() {
            Err(error) if full(&error) => {
                self.dir.unlink(c"reserve");
                operation()
            }
            result => result,
        }
    }

    pub(super) fn reconcile(&self) -> io::Result<Vec<Event>> {
        let mut events = self.events()?;
        if inputs::absent(&self.path.join("events.jsonl")) {
            return Ok(events);
        }
        let file = files::open(&self.dir, "events.jsonl", libc::O_RDWR | libc::O_APPEND)?;
        let length = file.metadata()?.len();
        let mut tail = vec![0; length.min(RECORD as u64 + 1) as usize];
        let begin = length - tail.len() as u64;
        file.read_exact_at(&mut tail, begin)?;
        let start = tail.iter().rposition(|v| *v == b'\n').map_or(0, |i| i + 1);
        if start == tail.len() {
            return Ok(events);
        }
        if start == 0 && length > RECORD as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let committed = length - (tail.len() - start) as u64;
        self.current()?;
        if !self.dir.names(c"events.jsonl", &file.metadata()?) || file.metadata()?.len() != length {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Some(next) = Event::parse(&self.meta, &tail[start..])
            && next.seq == events.last().map_or(1, |e| e.seq + 1)
            && !events.iter().any(Event::ended)
        {
            let commit = || append(&file, b"\n");
            let result = if next.ended() {
                self.reserve(commit)
            } else {
                commit()
            };
            match result {
                Ok(()) => {
                    if next.ended() {
                        self.sync_end(&file)?
                    } else {
                        file.sync_all()?
                    }
                    events.push(next);
                    return Ok(events);
                }
                Err(err) if !full(&err) => return Err(err),
                Err(_) => {}
            }
        }
        file.set_len(committed)?;
        if let Err(error) = file.sync_all()
            && !full(&error)
        {
            return Err(error);
        }
        Ok(events)
    }

    pub(super) fn audit(&self, kind: &str, event: Option<&Event>, outcome: Option<&str>) {
        let meta = &self.meta;
        let mut fields: Payload = [
            ("ts".into(), output::now().into()),
            ("event".into(), kind.into()),
            ("commandId".into(), meta.command_id.clone().into()),
            ("operation".into(), meta.operation.clone().into()),
            ("projectId".into(), meta.project_id.clone().into()),
            ("instanceId".into(), meta.instance_id.clone().into()),
            ("service".into(), meta.service.clone().into()),
            ("caller".into(), meta.caller.clone().into()),
        ]
        .into();
        if let Some(item) = event {
            for key in ["outcome", "reason", "exitCode"] {
                if let Some(value) = item.payload.get(key) {
                    fields.insert(key.into(), value.clone());
                }
            }
        } else if let Some(value) = outcome {
            fields.insert("outcome".into(), value.into());
        }
        if let Ok(mut line) = serde_json::to_vec(&fields)
            && let Ok(mut log) = files::open(
                &self.store,
                "audit.log",
                libc::O_CREAT | libc::O_APPEND | libc::O_WRONLY,
            )
        {
            line.push(b'\n');
            // Commands write the shared audit file concurrently. Never
            // truncate another writer's entry to repair a short append.
            let _ = log.write(&line);
        }
    }
}

pub(super) struct Writer<'a> {
    journal: &'a Journal,
    file: File,
    seq: u64,
    ended: bool,
}
impl<'a> Writer<'a> {
    pub(super) fn new(journal: &'a Journal, events: &[Event]) -> io::Result<Self> {
        journal.current()?;
        let file = files::open(
            &journal.dir,
            "events.jsonl",
            libc::O_CREAT | libc::O_APPEND | libc::O_RDWR,
        )?;
        Ok(Self {
            journal,
            file,
            seq: events.last().map_or(0, |e| e.seq),
            ended: events.iter().any(Event::ended),
        })
    }
    pub(super) fn write(&mut self, kind: &str, payload: Payload) -> io::Result<Event> {
        let journal = self.journal;
        journal.current()?;
        if self.ended || !journal.dir.names(c"events.jsonl", &self.file.metadata()?) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let event = journal.meta.envelope(self.seq + 1, kind, payload);
        let mut line = serde_json::to_vec(&event)?;
        if line.len() > RECORD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        line.push(b'\n');
        let commit = || append(&self.file, &line);
        if event.ended() {
            journal.reserve(commit)?;
            self.ended = true;
            journal.sync_end(&self.file)?;
            journal.audit("end", Some(&event), None);
        } else {
            commit()?
        }
        self.seq = event.seq;
        Ok(event)
    }
}
