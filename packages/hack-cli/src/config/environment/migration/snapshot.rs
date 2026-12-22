//! Upgrade snapshots are readable by both CLIs. Capture every source
//! (including absent destinations) before claiming any project path.
use super::{
    journal::FileState,
    storage::{self, Lock, component},
    *,
};
use crate::{process::uuid, saved};
use std::{ffi::CString, os::fd::AsRawFd};

const LIMIT: usize = 16 * 1024 * 1024;
const FILESYSTEM: &str = "Env migration needs snapshot storage on the same filesystem and mount as every target, with hard links permitted, so rollback can restore it. Choose a private HACK_HOME on that filesystem outside Git working trees; no migration files were changed (values omitted).";

use crate::upgrade::manifest::{Entry, Image, Manifest};

impl Image {
    fn new(file: &FileState) -> Outcome<Self> {
        match (&file.sha256, file.mode) {
            (None, None) if file.size == 0 => Ok(Self::Absent),
            (Some(hash), Some(mode)) => Ok(Self::File {
                size: file.size,
                mode,
                sha256: hash.clone(),
            }),
            _ => Err(refuse()),
        }
    }
}

pub(super) struct Snapshot {
    dir: Directory,
    blobs: Directory,
    manifest: Manifest,
}

// A device number alone does not prove the mount permits hard links. Use
// an empty private file to check each parent before recording a migration.
fn link_test(source: &Directory, destination: &Directory) -> Option<()> {
    let name = CString::new(format!(".hack-env-restore-probe-{}", uuid().ok()?)).ok()?;
    source.check()?;
    destination.check()?;
    let file = source
        .file(&name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
        .ok()?;
    let info = file.metadata().ok()?;
    let ok = unsafe {
        libc::linkat(
            source.as_raw_fd(),
            name.as_ptr(),
            destination.as_raw_fd(),
            name.as_ptr(),
            0,
        )
    } == 0
        && destination.names(&name, &info);
    if ok {
        destination.unlink(&name)
    }
    if source.names(&name, &info) {
        source.unlink(&name)
    }
    (ok && !source.names(&name, &info) && !destination.names(&name, &info)).then_some(())
}

fn probe(dir: &Directory, sources: &[FileState]) -> Outcome<()> {
    let mut checked = BTreeSet::new();
    for s in sources {
        let parent = s
            .path
            .ancestors()
            .skip(1)
            .find(|p| !inputs::absent(p))
            .ok_or_else(refuse)?;
        if checked.insert(parent) {
            let target = Directory::hold(parent, false).ok_or_else(refuse)?;
            link_test(dir, &target).ok_or(Failure::Closed(FILESYSTEM))?
        }
    }
    Ok(())
}

fn root(lock: &Lock) -> Outcome<Directory> {
    let root = lock.home.path().join("upgrade/snapshots");
    storage::outside(lock.ctx, &root.join("manifest.json"))?;
    lock.check()?;
    lock.home.ensure_child(c"upgrade").map_err(|_| refuse())?;
    let upgrade = Directory::hold(&lock.home.path().join("upgrade"), false).ok_or_else(refuse)?;
    upgrade.private_child("snapshots").ok_or_else(refuse)
}

impl Snapshot {
    pub fn capture(lock: &Lock, sources: &[FileState]) -> Outcome<Self> {
        let root = root(lock)?;
        let stamp = output::now();
        let id = format!(
            "{}Z-{}",
            stamp[..19].replace(['-', ':'], ""),
            &uuid().map_err(|_| refuse())?[..8]
        );
        let dir = root.claim_child(&id).flatten().ok_or_else(refuse)?;
        probe(&dir, sources)?;
        let blobs = dir.private_child("blobs").ok_or_else(refuse)?;
        let mut seen = BTreeSet::new();
        let mut entries = vec![];
        for source in sources {
            lock.check()?;
            let (current, text) = FileState::load(&source.path)?;
            if &current != source {
                return Err(refuse());
            }
            if let Some(hash) = &source.sha256
                && seen.insert(hash)
            {
                let name = CString::new(hash.as_str()).map_err(|_| refuse())?;
                storage::write(&blobs, &name, text.as_ref().ok_or_else(refuse)?.as_bytes())?;
                storage::blob(&blobs, &name, hash, source.size)?;
            }
            let before = Image::new(source)?;
            entries.push(Entry {
                path: source.path.clone(),
                label: format!("env migration: {}", source.path.display()),
                after: Some(before.clone()),
                before,
            });
        }
        let manifest = Manifest {
            version: 1,
            kind: "hack-upgrade-snapshot".into(),
            id,
            purpose: "env-migration".into(),
            created_at: stamp.clone(),
            updated_at: stamp,
            entries,
        };
        storage::metadata(&dir, c"manifest.json", None, &manifest, LIMIT)?;
        root.sync().map_err(|_| refuse())?;
        Ok(Self {
            dir,
            blobs,
            manifest,
        })
    }
    pub fn private(&self, name: &str) -> Outcome<Directory> {
        self.dir.private_child(name).ok_or_else(refuse)
    }
    pub fn path(&self) -> PathBuf {
        self.dir.path().join("manifest.json")
    }
    pub fn load(lock: &Lock, journal: &journal::Journal) -> Outcome<Self> {
        let path = &journal.manifest_path;
        let dir = path.parent().ok_or_else(refuse)?;
        if path.file_name().is_none_or(|f| f != "manifest.json")
            || dir.parent() != Some(lock.home.path().join("upgrade/snapshots").as_path())
        {
            return Err(refuse());
        }
        storage::outside(lock.ctx, path)?;
        let dir = Directory::hold(dir, true).ok_or_else(refuse)?;
        let blobs = Directory::hold(&dir.path().join("blobs"), true).ok_or_else(refuse)?;
        let bytes = saved::private_bytes(path, LIMIT).ok_or_else(refuse)?;
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| refuse())?;
        if manifest.version != 1
            || manifest.kind != "hack-upgrade-snapshot"
            || manifest.purpose != "env-migration"
            || component(dir.path())?.to_str().ok() != Some(&manifest.id)
            || manifest.entries.len() != journal.sources.len()
        {
            return Err(refuse());
        }
        let snapshot = Self {
            dir,
            blobs,
            manifest,
        };
        let mut seen = BTreeSet::new();
        for file in &journal.sources {
            if !seen.insert(&file.path) {
                return Err(refuse());
            }
            let entry = snapshot
                .manifest
                .entries
                .iter()
                .find(|e| e.path == file.path)
                .ok_or_else(refuse)?;
            if entry.before != Image::new(file)? {
                return Err(refuse());
            }
            snapshot.original(file)?;
        }
        probe(&snapshot.dir, &journal.sources)?;
        Ok(snapshot)
    }
    pub fn original(&self, file: &FileState) -> Outcome<Option<Zeroizing<Vec<u8>>>> {
        let Some(hash) = file.sha256.as_ref() else {
            return Ok(None);
        };
        let name = CString::new(hash.as_str()).map_err(|_| refuse())?;
        Ok(Some(storage::blob(&self.blobs, &name, hash, file.size)?))
    }
    pub fn record(&mut self, source: &FileState) -> Outcome<()> {
        if &FileState::read(&source.path)? != source {
            return Err(refuse());
        }
        let mut next = self.manifest.clone();
        let entry = next
            .entries
            .iter_mut()
            .find(|e| e.path == source.path)
            .ok_or_else(refuse)?;
        entry.after = Some(Image::new(source)?);
        next.updated_at = output::now();
        storage::metadata(
            &self.dir,
            c"manifest.json",
            Some(&self.manifest),
            &next,
            LIMIT,
        )?;
        self.manifest = next;
        if &FileState::read(&source.path)? != source {
            return Err(refuse());
        }
        Ok(())
    }
}
