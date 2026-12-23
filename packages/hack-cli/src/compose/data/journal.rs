//! The existing import lock and journal are shared with the TypeScript
//! client. The lock protects every preparation and write. A journal only
//! authorizes recovery with the matching Docker source label.
use super::{
    archive::{self, Backup},
    *,
};
use crate::{
    inputs,
    registry_lock::{Claim, wait},
};
use std::ffi::CString;

const SCHEMA: &str = "hack.data-import-journal.v1";
#[derive(Serialize, Deserialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum State {
    Started,
    Failed,
    Complete,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    schema: String,
    backup_id: String,
    backup: PathBuf,
    key: String,
    target_sha256: String,
    state: State,
    updated_at: String,
}
pub(super) struct Lock<'a> {
    dir: &'a Directory,
    path: PathBuf,
    claim: Claim<'a>,
}
impl Lock<'_> {
    pub fn with<T>(scope: &Scope, work: impl FnOnce(&Lock) -> Answer<T>) -> Answer<T> {
        let instance = scope.instance_name();
        let name = CString::new(instance.as_str()).map_err(|_| Failure::changed())?;
        let root =
            project::registration::directory(&scope.home, true).ok_or_else(Failure::changed)?;
        root.ensure_child(c"data-imports")
            .and_then(|_| root.sync())
            .map_err(|_| Failure::changed())?;
        let base = scope.home.join("data-imports");
        let imports = Directory::hold(&base, true).ok_or_else(Failure::changed)?;
        imports
            .ensure_child(&name)
            .and_then(|_| imports.sync())
            .map_err(|_| Failure::changed())?;
        let path = base.join(&instance);
        let dir = Directory::hold(&path, true).ok_or_else(Failure::changed)?;
        let claim=wait::acquire(&dir,c".lock",scope.signal,Duration::from_secs(1)).map_err(|e|match e{
          wait::Error::Changed=>Failure::changed(),
          wait::Error::Timeout{..}=>Failure::new("E_LOCKED",format!("Another hack data import of Compose project {instance} is running (lock {}/.lock); nothing was changed. Retry when it finishes.",path.display()))
      })?;
        let lock = Lock {
            dir: &dir,
            path,
            claim,
        };
        lock.check()?;
        work(&lock)
    }
    pub fn check(&self) -> Answer<()> {
        self.dir
            .check()
            .and_then(|_| self.claim.owns())
            .ok_or_else(Failure::changed)
    }
    pub fn read(&self, key: &str, name: &str) -> Answer<Journal> {
        self.check()?;
        let file = format!("{key}.{}", if key.len() <= 250 { "json" } else { "jrn" });
        let path = self.path.join(&file);
        let saved = if inputs::absent(&path) {
            None
        } else {
            Some(Record::read(&path, 1024 * 1024).ok_or_else(Failure::changed)?)
        };
        Ok(Journal {
            file: CString::new(file).map_err(|_| Failure::changed())?,
            target: archive::hash(name),
            path,
            key: key.into(),
            saved,
        })
    }
}

pub(super) struct Journal {
    file: CString,
    path: PathBuf,
    key: String,
    target: String,
    saved: Option<Record>,
}
impl Journal {
    pub fn state(&self, backup: &Backup) -> Option<State> {
        let record: Entry = serde_json::from_slice(self.saved.as_ref()?.contents()).ok()?;
        (record.schema == SCHEMA
            && record.key == self.key
            && record.backup_id == backup.id
            && record.target_sha256 == self.target)
            .then_some(record.state)
    }
    pub fn current(&self, lock: &Lock) -> Answer<()> {
        lock.check()?;
        match &self.saved {
            Some(record) => record.unchanged().ok_or_else(Failure::changed),
            None if inputs::absent(&self.path) => Ok(()),
            None => Err(Failure::changed()),
        }
    }
    pub fn write(&mut self, lock: &Lock, backup: &Backup, state: State) -> Answer<()> {
        self.current(lock)?;
        let entry = Entry {
            schema: SCHEMA.into(),
            backup_id: backup.id.clone(),
            backup: backup.path.clone(),
            key: self.key.clone(),
            target_sha256: self.target.clone(),
            state,
            updated_at: output::now(),
        };
        let mut bytes = serde_json::to_vec_pretty(&entry).map_err(|_| Failure::changed())?;
        bytes.push(b'\n');
        lock.dir
            .publish_secret(&self.file, &bytes, self.saved.is_none(), || {
                self.current(lock)
                    .map_err(|_| io::ErrorKind::InvalidData.into())
            })
            .and_then(|_| lock.dir.sync())
            .map_err(|_| Failure::changed())?;
        let next = Record::read(&self.path, 1024 * 1024).ok_or_else(Failure::changed)?;
        if next.contents() != bytes {
            return Err(Failure::changed());
        }
        self.saved = Some(next);
        self.current(lock)
    }
}
