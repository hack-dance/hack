//! Every supervisor has a single durable acceptance point. A concurrent
//! caller either observes the prior receipt or reserves its own slot while
//! holding the same store lock as the other CLI and MCP writers.
use super::{
    Journal, files,
    format::{Event, Meta, RECORD, command_id, millis},
    recovery,
    request::{Failure, Key, Request},
};
use crate::{
    inputs,
    process::interrupted_exit,
    registry_lock::{self, Claim},
    saved::Directory,
};
use serde_json::Value;
use std::{
    ffi::{CStr, CString},
    fs, io,
    os::unix::fs::DirBuilderExt,
    path::Path,
    sync::atomic::AtomicUsize,
    time::Duration,
};

type Result<T> = std::result::Result<T, Failure>;

pub(super) fn bounded(value: &impl serde::Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value).map_err(|_| Failure::private())?;
    if bytes.len() > RECORD {
        return Err(Failure::new(
            "E_USAGE",
            "This background command is too large to record (its arguments, working directory and target exceed 1 MiB once serialized). Run it in the foreground or shorten its arguments.",
        ));
    }
    Ok(bytes)
}
fn limit(text: &str) -> Failure {
    Failure::new("E_ADMISSION_LIMIT", text)
}
fn changed() -> Failure {
    Failure::new(
        "E_COMPOSE_FAILED",
        "The selected project changed before launch. Retry the command.",
    )
}

pub(super) fn token<const N: usize>() -> io::Result<String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("request identity"))?;
    Ok(bytes
        .into_iter()
        .map(|x| ALPHABET[x as usize % ALPHABET.len()] as char)
        .collect())
}
struct Retained {
    id: String,
    ended_at: i64,
    bytes: u64,
}
#[derive(Default)]
struct Survey {
    total: usize,
    caller: usize,
    tombstones: usize,
    bytes: u64,
    retained: Vec<Retained>,
}

impl Survey {
    fn observe(
        &mut self,
        journal: &Journal,
        caller: &str,
        now: i64,
        signal: &AtomicUsize,
    ) -> Result<()> {
        let mark = files::entry(&journal.path.join("expired.json"), &journal.dir)
            .ok_or_else(Failure::private)?;
        let active = if let Some(mark) = mark {
            self.tombstones += 1;
            let data =
                serde_json::from_slice::<Value>(mark.contents()).map_err(|_| Failure::private())?;
            data["holdUntil"]
                .as_str()
                .and_then(millis)
                .is_some_and(|t| now < t)
        } else {
            let events = journal.for_admission(signal)?;
            if let Some(end) = events.iter().find(|e| e.ended()) {
                let mut bytes = 0u64;
                for name in ["events.jsonl", "stdout", "stderr"] {
                    if let Ok(m) = journal.path.join(name).symlink_metadata() {
                        bytes = bytes.saturating_add(m.len())
                    }
                }
                self.bytes = self.bytes.saturating_add(bytes);
                self.retained.push(Retained {
                    id: journal.meta.command_id.clone(),
                    ended_at: millis(&end.time).unwrap_or(0),
                    bytes,
                });
                journal.holds(end, now)
            } else {
                true
            }
        };
        if active {
            self.total += 1;
            self.caller += usize::from(journal.meta.caller == caller);
        }
        Ok(())
    }
    fn enforce(
        mut self,
        store: &Directory,
        claim: &Claim<'_>,
        now: i64,
        signal: &AtomicUsize,
    ) -> Result<()> {
        if self.caller >= 4 {
            return Err(limit(
                "This session already has 4 active background commands. Wait for one to end or cancel one, then retry.",
            ));
        }
        if self.total >= 16 {
            return Err(limit(
                "This Hack home already has 16 active background commands. Wait for one to end or cancel one, then retry.",
            ));
        }
        if self.tombstones >= 4096 {
            return Err(limit(
                "This Hack home remembers 4096 expired background commands (each request key is kept for seven days). Retry once older ones age out.",
            ));
        }
        let mut count = self.retained.len();
        self.retained.sort_by_key(|e| e.ended_at);
        for item in self.retained {
            if count < 64 && self.bytes <= 256 * 1024 * 1024 {
                break;
            }
            let journal = Journal::load(store.path(), &item.id).map_err(|_| Failure::private())?;
            let _lock = journal.recovery_lock(signal)?;
            let events = journal.events()?;
            let end = events
                .iter()
                .find(|e| e.ended())
                .ok_or_else(Failure::private)?;
            claim.owns().ok_or_else(Failure::private)?;
            journal.expire(end, now)?;
            count -= 1;
            self.bytes = self.bytes.saturating_sub(item.bytes);
        }
        Ok(())
    }
}
fn admission(
    store: &Directory,
    claim: &Claim<'_>,
    caller: &str,
    signal: &AtomicUsize,
) -> Result<()> {
    let now = recovery::now();
    let mut ids = Vec::new();
    for item in fs::read_dir(store.path())? {
        let name = item?.file_name();
        if let Some(id) = name.to_str().filter(|id| command_id(id)) {
            ids.push(id.to_owned())
        }
    }
    ids.sort_unstable();
    let mut survey = Survey::default();
    for id in ids {
        if interrupted_exit(signal).is_some() {
            return Err(changed());
        }
        claim.owns().ok_or_else(Failure::private)?;
        if let Ok(journal) = Journal::load(store.path(), &id) {
            survey.observe(&journal, caller, now, signal)?
        }
    }
    survey.enforce(store, claim, now, signal)
}

fn open_store(root: &Path) -> Result<(Directory, Directory)> {
    let home = root.parent().ok_or_else(Failure::private)?;
    if inputs::absent(home) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home)?;
    }
    let home = Directory::hold(home, false).ok_or_else(Failure::private)?;
    let store = home
        .private_child("commands")
        .ok_or_else(Failure::private)?;
    let keys = store.private_child("keys").ok_or_else(Failure::private)?;
    Ok((store, keys))
}
fn accepted(meta: &Meta) -> Event {
    let mut event = meta.envelope(
        1,
        "command.accepted",
        [
            ("operation".into(), meta.operation.clone().into()),
            ("backend".into(), meta.backend.clone().into()),
            ("capture".into(), meta.capture.clone().into()),
            ("timeoutMs".into(), meta.timeout_ms.into()),
            ("stallAfterMs".into(), meta.stall_after_ms.into()),
            ("liveOutput".into(), meta.live_output.clone().into()),
            ("stallDetection".into(), meta.stall_detection.clone().into()),
            ("requestKey".into(), meta.request_key.is_some().into()),
        ]
        .into(),
    );
    event.time = meta.accepted_at.clone();
    event
}

impl Request {
    pub(super) fn accept(
        &self,
        mut meta: Meta,
        launch: &[u8],
        signal: &AtomicUsize,
        verify: &impl Fn() -> bool,
    ) -> Result<(Journal, bool)> {
        let (store, keys) = open_store(&self.root)?;
        super::store::prune(&self.root, recovery::now(), signal);
        let lock =
            registry_lock::wait::acquire(&store, c"store.lock", signal, Duration::from_secs(10))
                .map_err(|_| {
                    Failure::new(
                        "E_UNEXPECTED",
                        "Unable to acquire the background command store lock.",
                    )
                })?;
        if let Some(found) = self.lookup()? {
            return Ok((found, true));
        }
        admission(&store, &lock, &meta.caller, signal)?;
        if !verify() || interrupted_exit(signal).is_some() {
            return Err(changed());
        }
        meta.accepted_at = crate::output::now();
        let bytes = bounded(&meta)?;
        let mut event = bounded(&accepted(&meta))?;
        event.push(b'\n');
        let check = || {
            if interrupted_exit(signal).is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            lock.owns()
                .and_then(|_| store.check())
                .and_then(|_| keys.check())
                .ok_or(io::ErrorKind::PermissionDenied.into())
        };
        check()?;
        let dir = store
            .claim_child(&meta.command_id)
            .flatten()
            .ok_or_else(Failure::private)?;
        let write = |name: &CStr, data: &[u8]| dir.create_record(name, data, check);
        write(c"meta.json", &bytes)?;
        write(c"reserve", &vec![0; 65536])?;
        for name in [c"lock", c"end-unsynced.pending", c"output-cut.pending"] {
            write(name, b"")?;
        }
        write(c"launch.json", launch)?;
        write(c"events.jsonl", &event)?;
        dir.sync()?;
        store.sync()?;
        let journal =
            Journal::load(&self.root, &meta.command_id).map_err(|_| Failure::private())?;
        if journal.record.contents() != bytes {
            return Err(Failure::private());
        }
        if let Some(name) = self.key_name() {
            let saved = Key {
                command_id: meta.command_id,
                fingerprint: meta.fingerprint,
            };
            let leaf = CString::new(name).map_err(|_| Failure::private())?;
            keys.create_record(&leaf, &bounded(&saved)?, || {
                check()?;
                journal.current()
            })?;
            keys.sync()?;
        }
        check()?;
        journal.current()?;
        Ok((journal, false))
    }
}
