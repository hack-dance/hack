//! Private host-command receipts. All opens, replacements and removals are
//! relative to one held directory. A receipt names only its own UUID.
use super::{
    processes::Snapshot,
    record::{Record, Status, timestamp, valid_id},
};
use crate::{inputs::absent, output, saved::Directory};
use std::{
    ffi::CString,
    fs,
    io::{self, Read},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::{Duration, SystemTime},
};

pub(super) struct Store {
    path: PathBuf,
    dir: Directory,
}
const MAX_RECORD: u64 = 64 * 1024;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl Store {
    pub fn open(home: &Path) -> Option<Option<Self>> {
        let path = home.join("host-commands");
        if absent(&path) {
            return Some(None);
        }
        let dir = Directory::hold(&path, false)?;
        Some(Some(Self { path, dir }))
    }

    /// Called only for a child that has actually started. The read-only
    /// listing never creates a home or a diagnostic directory.
    pub fn create(home: &Path) -> io::Result<Self> {
        if absent(home) {
            for parent in home.ancestors().skip(1) {
                if !absent(parent) {
                    if parent.canonicalize()? != parent {
                        return Err(invalid());
                    }
                    break;
                }
            }
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(home)?;
        }
        let root = Directory::hold(home, false).ok_or_else(invalid)?;
        root.ensure_child(c"host-commands")?;
        let store = Self::open(home).flatten().ok_or_else(invalid)?;
        root.check().ok_or_else(invalid)?;
        Ok(store)
    }

    fn current(&self) -> io::Result<()> {
        self.dir.check().ok_or_else(invalid)
    }

    fn read(&self, id: &str) -> io::Result<Record> {
        if !valid_id(id) {
            return Err(invalid());
        }
        let name = CString::new(format!("{id}.json")).map_err(|_| invalid())?;
        let file = self.dir.file(&name, libc::O_RDONLY)?;
        if file.metadata()?.len() > MAX_RECORD {
            return Err(invalid());
        }
        let mut data = Vec::new();
        (&file).take(MAX_RECORD + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_RECORD {
            return Err(invalid());
        }
        Record::parse(id, &data).ok_or_else(invalid)
    }
    pub fn records(&self) -> Option<Vec<Record>> {
        let mut all = Vec::new();
        let mut remaining = 16usize * 1024 * 1024;
        self.dir.check()?;
        for (i, entry) in fs::read_dir(&self.path).ok()?.enumerate() {
            if i >= 32768 {
                return None;
            }
            let entry = entry.ok()?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
                continue;
            };
            if !valid_id(id) {
                continue;
            }
            if entry.file_type().ok()?.is_file() {
                remaining =
                    remaining.checked_sub(usize::try_from(entry.metadata().ok()?.len()).ok()?)?;
                if let Ok(record) = self.read(id) {
                    all.push(record);
                }
            }
        }
        self.dir.check()?;
        all.sort_by(|a, b| output::locale_cmp(&b.started_at, &a.started_at));
        Some(all)
    }

    pub fn write(&self, new: &Record, prior: Option<&Record>) -> io::Result<()> {
        self.current()?;
        if !valid_id(&new.id) {
            return Err(invalid());
        }
        let target = CString::new(format!("{}.json", new.id)).map_err(|_| invalid())?;
        let bytes = serde_json::to_vec(new)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(invalid());
        }
        self.dir.replace(&target, &bytes, || {
            self.current()?;
            match prior {
                Some(record) if self.read(&new.id)? == *record => Ok(()),
                None if self
                    .read(&new.id)
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
                {
                    Ok(())
                }
                _ => Err(invalid()),
            }
        })
    }

    fn recent_scan(&self) -> bool {
        self.dir
            .file(c".reconcile-stamp", libc::O_RDONLY)
            .and_then(|file| file.metadata()?.modified())
            .is_ok_and(|time| time.elapsed().unwrap_or_default() < Duration::from_secs(5 * 60))
    }

    /// Throttle only the extra process census. A finished receipt is
    /// eligible for expiry after a week, even during that five-minute gap.
    pub fn expire(&self) -> io::Result<()> {
        let stamp = output::now();
        let now = timestamp(&stamp).ok_or_else(invalid)?;
        let mut records = self.records().ok_or_else(invalid)?;
        if records.iter().any(|row| row.status == Status::Running) && !self.recent_scan() {
            if let Some(snapshot) = Snapshot::read(None, &AtomicUsize::new(0)) {
                self.reconcile(&mut records, &snapshot, &stamp);
            }
            self.current()?;
            if let Ok(file) = self
                .dir
                .file(c".reconcile-stamp", libc::O_CREAT | libc::O_WRONLY)
                && file.metadata().is_ok_and(|m| m.len() == 0)
            {
                let _ = file.set_modified(SystemTime::now());
            }
        }
        self.remove_expired(records, now)
    }

    fn remove_expired(&self, records: Vec<Record>, now: i64) -> io::Result<()> {
        const WEEK: i64 = 7 * 24 * 60 * 60 * 1000;
        for row in records {
            if row.status == Status::Running
                || !row
                    .end()
                    .or_else(|| timestamp(&row.started_at))
                    .is_some_and(|t| t < now - WEEK)
            {
                continue;
            }
            self.current()?;
            if self.read(&row.id).is_ok_and(|current| current == row) {
                let name = CString::new(format!("{}.json", row.id)).map_err(|_| invalid())?;
                self.dir.unlink(&name);
            }
        }
        Ok(())
    }

    /// Only a complete snapshot can establish absence. A fresh exit, a
    /// changed identity or a removed name wins over this observation.
    pub fn reconcile(&self, records: &mut Vec<Record>, snapshot: &Snapshot, stamp: &str) {
        let Some(now) = timestamp(stamp) else { return };
        records.retain_mut(|r| {
            if !r.stale(snapshot, now) {
                return true;
            }
            let Ok(mut current) = self.read(&r.id) else {
                return false;
            };
            if current != *r {
                *r = current;
                return true;
            }
            current.status = Status::Interrupted;
            current.interrupted_at = Some(stamp.to_owned());
            if self.write(&current, Some(r)).is_ok() {
                *r = current;
                true
            } else if let Ok(latest) = self.read(&r.id) {
                *r = latest;
                true
            } else {
                false
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::record::tests::{ID, example};
    use super::*;
    use crate::process::uuid;
    use std::os::unix::fs::symlink;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(uuid().unwrap());
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn expiry_keeps_running_recent_and_changed_receipts_even_when_a_scan_is_due() {
        let fixture = Fixture::new();
        let store = Store::create(&fixture.0).unwrap();
        let now = timestamp("2026-01-10T00:00:00.000Z").unwrap();
        let running = example();
        store.write(&running, None).unwrap();
        let mut old = running.clone();
        old.id = uuid().unwrap();
        old.status = Status::Exited;
        old.finished_at = Some("2026-01-02T23:59:59.999Z".into());
        store.write(&old, None).unwrap();
        let mut recent = old.clone();
        recent.id = uuid().unwrap();
        recent.status = Status::Interrupted;
        recent.finished_at = None;
        recent.interrupted_at = Some("2026-01-03T00:00:00.000Z".into());
        store.write(&recent, None).unwrap();
        let mut changed = old.clone();
        changed.id = uuid().unwrap();
        store.write(&changed, None).unwrap();
        let before = store.records().unwrap();
        let replacement = Record {
            status: Status::Running,
            finished_at: None,
            ..changed.clone()
        };
        store.write(&replacement, Some(&changed)).unwrap();
        store.remove_expired(before, now).unwrap();
        assert!(store.read(&running.id).unwrap() == running);
        assert!(store.read(&recent.id).unwrap() == recent);
        assert!(store.read(&changed.id).unwrap() == replacement);
        assert!(
            store
                .read(&old.id)
                .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        );
    }

    #[test]
    fn a_recent_scan_delays_only_running_receipt_reconciliation() {
        let fixture = Fixture::new();
        let store = Store::create(&fixture.0).unwrap();
        store
            .dir
            .file(
                c".reconcile-stamp",
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            )
            .unwrap();
        assert!(store.recent_scan());
        let mut running = example();
        running.started_at = "2001-01-01T00:00:00.000Z".into();
        store.write(&running, None).unwrap();
        let mut expired = running.clone();
        expired.id = uuid().unwrap();
        expired.status = Status::Exited;
        expired.finished_at = Some("2001-01-02T00:00:00.000Z".into());
        store.write(&expired, None).unwrap();
        store.expire().unwrap();
        assert!(store.read(&running.id).unwrap() == running);
        assert!(
            store
                .read(&expired.id)
                .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        );
    }

    #[test]
    fn interrupted_observation_cannot_replace_a_clean_exit_or_resurrect_a_missing_receipt() {
        let Fixture(ref home) = Fixture::new();
        let dir = home.join("host-commands");
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let store = Store::open(home).unwrap().unwrap();
        let file = dir.join(format!("{ID}.json"));
        let stamp = "2026-01-01T00:04:00.000Z";
        let empty = Snapshot::parse("").unwrap();
        let before = example();
        store.write(&before, None).unwrap();
        let mut rows = store.records().unwrap();
        let mut later = example();
        later.status = Status::Exited;
        later.finished_at = Some(stamp.into());
        store.write(&later, Some(&before)).unwrap();
        store.reconcile(&mut rows, &empty, stamp);
        assert!(rows[0] == later);
        assert!(store.read(ID).unwrap() == later);
        assert!(store.write(&before, Some(&before)).is_err());
        fs::remove_file(&file).unwrap();
        let mut stale = vec![example()];
        store.reconcile(&mut stale, &empty, stamp);
        assert!(stale.is_empty() && !file.exists());
        let other = home.join("other");
        fs::write(&other, serde_json::to_vec(&before).unwrap()).unwrap();
        symlink(&other, &file).unwrap();
        assert!(store.records().unwrap().is_empty());
        assert!(store.write(&before, None).is_err());
        assert!(file.is_symlink());
    }
}
