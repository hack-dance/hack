//! Store retention uses the same two locks as admission. A result can be
//! discarded before its request key. Publish the tombstone first so a crash
//! cannot turn cleanup into permission to replay the command.
use super::{
    Journal, files,
    format::{Event, Meta, Offsets, command_id, millis, stamp},
};
use crate::{inputs, registry_lock, saved::Directory};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    path::Path,
};

const WEEK: i64 = 7 * 24 * 60 * 60 * 1000;
const PAYLOAD: &[&str] = &[
    "events.jsonl",
    "stdout",
    "stderr",
    "launch.json",
    "reserve",
    "cancel.json",
    "owner.json",
    "child.json",
    "spawning.json",
    "stopping",
    "exit-confirmed",
    "end-unsynced",
    "end-unsynced.pending",
    "output-cut",
    "output-cut.pending",
];

pub(super) enum Problem {
    Absent,
    Private,
    Version(String, u64),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Tombstone {
    expired_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hold_until: Option<String>,
}

fn changed() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

impl Journal {
    pub(super) fn load(root: &Path, id: &str) -> Result<Self, Problem> {
        if !command_id(id) || inputs::absent(&root.join(id)) {
            return Err(Problem::Absent);
        }
        let store = Directory::hold(root, true).ok_or(Problem::Private)?;
        let path = root.join(id);
        let dir = Directory::hold(&path, true).ok_or(Problem::Private)?;
        let record = files::entry(&path.join("meta.json"), &dir)
            .ok_or(Problem::Private)?
            .ok_or(Problem::Absent)?;
        let raw =
            serde_json::from_slice::<Value>(record.contents()).map_err(|_| Problem::Absent)?;
        if let Some(v) = raw["formatVersion"].as_u64().filter(|v| *v > 1) {
            return Err(Problem::Version(
                raw["writerVersion"].as_str().unwrap_or("newer").to_owned(),
                v,
            ));
        }
        if raw.get("requestKey").is_none() || raw.get("workdir").is_none() {
            return Err(Problem::Absent);
        }
        let meta = serde_json::from_value::<Meta>(raw).map_err(|_| Problem::Absent)?;
        if !meta.valid(id) {
            return Err(Problem::Absent);
        }
        Ok(Self {
            store,
            path,
            dir,
            record,
            meta,
        })
    }

    pub(super) fn locked(&self) -> io::Result<File> {
        // New supervisors publish a lock with the journal. Two readers of
        // an older journal can both be the first to create it. On Darwin,
        // openat with O_CREAT can return ENOENT while the other open wins.
        // Only accept an existing, verified lock in the original directory.
        let open = || files::open(&self.dir, "lock", libc::O_RDWR);
        let lock = match open() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.named()?;
                match files::open(
                    &self.dir,
                    "lock",
                    libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                ) {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                        ) =>
                    {
                        open()?
                    }
                    result => result?,
                }
            }
            result => result?,
        };
        lock.try_lock()?;
        if !self.dir.names(c"lock", &lock.metadata()?)
            || !inputs::absent(&self.path.join("lock.owner"))
        {
            return Err(changed());
        }
        self.named()?;
        Ok(lock)
    }

    pub(super) fn holds(&self, end: &Event, now: i64) -> bool {
        end.field("containerProcess") == "not_confirmed"
            && end.field("outcome") != "succeeded"
            && self.meta.deadline().is_some_and(|deadline| now < deadline)
    }

    fn remove_payload(&self) -> io::Result<()> {
        self.named()?;
        if !self.meta.argv.is_empty() || self.meta.workdir.is_some() {
            let mut scrubbed = serde_json::from_slice::<Value>(self.record.contents())?;
            scrubbed["argv"] = Value::Array(Vec::new());
            scrubbed["workdir"] = Value::Null;
            self.dir.publish_secret(
                c"meta.json",
                &serde_json::to_vec(&scrubbed)?,
                false,
                || self.named(),
            )?;
        }
        for name in PAYLOAD {
            let leaf = CString::new(*name)?;
            if let Ok(file) = files::open(&self.dir, name, libc::O_RDONLY)
                && self.dir.names(&leaf, &file.metadata()?)
            {
                self.dir.unlink(&leaf)
            }
        }
        Ok(())
    }

    pub(super) fn expire(&self, end: &Event, now: i64) -> io::Result<()> {
        let hold_until = if self.holds(end, now) {
            self.meta.deadline().and_then(stamp)
        } else {
            None
        };
        let tombstone = Tombstone {
            expired_at: stamp(now).ok_or_else(changed)?,
            hold_until,
        };
        self.dir
            .create_record(c"expired.json", &serde_json::to_vec(&tombstone)?, || {
                self.current()
            })?;
        self.remove_payload()
    }

    pub(super) fn scrub(&self, events: &[Event], mark: bool) -> io::Result<bool> {
        let offsets = Offsets::collect(events.iter().filter(|e| e.field("unsupervised") != true));
        let mut cut = false;
        for (name, end) in [
            ("stdout", offsets.stdout_bytes),
            ("stderr", offsets.stderr_bytes),
        ] {
            if let Ok(file) = files::open(&self.dir, name, libc::O_WRONLY)
                && file.metadata()?.len() > end
            {
                self.current()?;
                if mark && !cut {
                    self.mark_cut()?;
                }
                file.set_len(end)?;
                cut = true;
            }
        }
        Ok(cut)
    }

    fn forget(&self, root: &Path) -> io::Result<()> {
        self.named()?;
        // A key may already be associated with another command. Never remove
        // a replacement or recursively remove unrecognized entries.
        if let Some(key) = self.meta.request_key.as_deref().filter(|k| !k.is_empty()) {
            let keys = root.join("keys");
            if !inputs::absent(&keys) {
                let dir = Directory::hold(&keys, true).ok_or_else(changed)?;
                let name = key_name(&self.meta.project_root, key);
                if let Some(entry) = files::entry(&keys.join(&name), &dir).ok_or_else(changed)? {
                    let saved = serde_json::from_slice::<Value>(entry.contents())?;
                    if saved["commandId"] == self.meta.command_id {
                        entry.unchanged().ok_or_else(changed)?;
                        dir.unlink(&CString::new(name.clone())?);
                        if !inputs::absent(&keys.join(&name)) {
                            return Err(changed());
                        }
                    }
                }
            }
        }
        self.named()?;
        self.dir.unlink(c"meta.json");
        self.dir.unlink(c"expired.json");
        self.dir.unlink(c"lock");
        let name = CString::new(self.meta.command_id.as_str())?;
        self.dir.check().ok_or_else(changed)?;
        // SAFETY: the store is pinned, name is one validated component and
        // AT_REMOVEDIR only removes an empty directory.
        if unsafe { libc::unlinkat(self.store.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn prune(
        &self,
        root: &Path,
        now: i64,
        signal: &std::sync::atomic::AtomicUsize,
    ) -> io::Result<()> {
        if let Some(mark) =
            files::entry(&self.path.join("expired.json"), &self.dir).ok_or_else(changed)?
        {
            let _lock = self.locked()?;
            mark.unchanged().ok_or_else(changed)?;
            self.remove_payload()?;
            if let Ok(data) = serde_json::from_slice::<Tombstone>(mark.contents())
                && millis(&data.expired_at).is_some_and(|time| now.saturating_sub(time) > WEEK)
                && let Ok(journal) = Self::load(root, &self.meta.command_id)
            {
                journal.forget(root)?
            }
            return Ok(());
        }
        let events = self.events()?;
        if let Some(end) = events.iter().find(|e| e.ended()) {
            let _lock = self.locked()?;
            self.current()?;
            if self.due(end, now) {
                self.expire(end, now)?;
            } else if self.needs_scrub() {
                self.scrub(&self.events()?, false)?;
            }
        } else if self.needs_scrub() {
            self.refresh(signal)?;
        }
        Ok(())
    }
    pub(super) fn due(&self, end: &Event, now: i64) -> bool {
        millis(&end.time).is_none_or(|time| now.saturating_sub(time) >= self.meta.retention_ms)
    }
}

pub(super) fn key_name(root: &str, key: &str) -> String {
    let digest = Sha256::new()
        .chain_update(root)
        .chain_update([0])
        .chain_update(key)
        .finalize();
    format!("{:x}.json", hack_runtime_core::Hex(digest))
}

pub(super) fn prune(root: &Path, now: i64, signal: &std::sync::atomic::AtomicUsize) {
    let Some(store) = Directory::hold(root, true) else {
        return;
    };
    let Ok(claim) = registry_lock::try_claim(&store, c"store.lock") else {
        return;
    };
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for item in entries.flatten() {
        if claim.owns().is_none() || crate::process::interrupted_exit(signal).is_some() {
            break;
        }
        if let Some(id) = item.file_name().to_str()
            && let Ok(journal) = Journal::load(root, id)
        {
            let _ = journal.prune(root, now, signal);
        }
    }
}
