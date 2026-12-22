//! Routes are private, append-only records. Claim paths are shared between
//! projects, so pin each read to its bytes and inode but allow verified
//! retirement followed by legitimate reuse of the hostname.
use super::token;
use super::{Anchor, Claim, Directory, Entry, Record, digest, hex};
use crate::saved::{Id, absent, open};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
const LIMIT: usize = 64 * 1024;
const READ_LIMIT: usize = 8 * 1024 * 1024;

struct Ancestor(PathBuf, File);
impl Ancestor {
    fn check(&self) -> Option<()> {
        let observed = self.1.metadata().ok()?;
        let named = self.0.symlink_metadata().ok()?;
        (named.is_dir()
            && Id::from(&observed) == Id::from(&named)
            && (observed.uid() == 0 || observed.uid() == unsafe { libc::getuid() })
            && (observed.mode() & 0o022 == 0
                || (observed.uid() == 0 && observed.mode() & 0o1000 != 0)))
            .then_some(())
    }
}
fn child(parent: &Directory, name: &str) -> Option<Directory> {
    let dir = parent.private_child(name)?;
    dir.sync().ok()?;
    parent.sync().ok()?;
    Some(dir)
}
impl Anchor {
    fn of(record: &Record) -> Option<Self> {
        let m = record.observed();
        let anchor = Self {
            dev: m.dev(),
            ino: m.ino(),
            hash: digest(record.contents()),
        };
        anchor.valid().then_some(anchor)
    }
}

pub(super) struct Files {
    ancestors: Vec<Ancestor>,
    path: Vec<Directory>,
    claims: Directory,
    attempts: Directory,
    releases: Directory,
    held: BTreeMap<String, Directory>,
    immutable: RefCell<BTreeMap<PathBuf, Anchor>>,
}

pub(super) struct Read<'a> {
    files: &'a Files,
    remaining: usize,
}
pub(super) fn names(dir: &Directory) -> Option<Vec<String>> {
    dir.check()?;
    let mut names = fs::read_dir(dir.path())
        .ok()?
        .map(|file| file.ok()?.file_name().into_string().ok())
        .collect::<Option<Vec<_>>>()?;
    names.sort_unstable();
    dir.check()?;
    Some(names)
}
impl Files {
    pub(super) fn open(parent: &Path, engine: &str, owner: &str, create: bool) -> Option<Self> {
        let child = |parent: &Directory, name: &str| {
            if create {
                child(parent, name)
            } else {
                parent.check()?;
                let opened = Directory::hold(&parent.path().join(name), true)?;
                parent.check()?;
                Some(opened)
            }
        };
        let ancestors = parent
            .ancestors()
            .skip(1)
            .map(|p| {
                let dir = Ancestor(p.to_owned(), open(p, libc::O_DIRECTORY)?);
                dir.check()?;
                Some(dir)
            })
            .collect::<Option<Vec<_>>>()?;
        let base = Directory::hold(parent, false)?;
        let root = child(&base, "compose-routing")?;
        let scope = child(&root, engine)?;
        let claims = child(&scope, "claims")?;
        let owners = child(&scope, "owners")?;
        let project = child(&owners, owner)?;
        let attempts = child(&project, "attempts")?;
        let retired = child(&project, "retired")?;
        let releases = child(&project, "releases")?;
        let this = Self {
            ancestors,
            path: vec![base, root, scope, owners, project, retired],
            claims,
            attempts,
            releases,
            held: BTreeMap::new(),
            immutable: RefCell::default(),
        };
        this.check()?;
        Some(this)
    }
    pub(super) fn check(&self) -> Option<()> {
        self.ancestors.iter().try_for_each(Ancestor::check)?;
        self.path
            .iter()
            .chain([&self.claims, &self.attempts, &self.releases])
            .chain(self.held.values())
            .try_for_each(Directory::check)
    }
    pub(super) fn refresh(&mut self) -> Option<()> {
        self.check()?;
        for id in names(&self.attempts)? {
            if !hex(&id, 32) {
                return None;
            }
            if !self.held.contains_key(&id) {
                let dir = Directory::hold(&self.attempts.path().join(&id), true)?;
                self.held.insert(id, dir);
            }
        }
        self.check()
    }
    pub(super) fn attempts(&self) -> &BTreeMap<String, Directory> {
        &self.held
    }
    pub(super) fn releases(&self) -> &Directory {
        &self.releases
    }
    pub(super) fn reader(&self) -> Read<'_> {
        Read {
            files: self,
            remaining: READ_LIMIT,
        }
    }
    fn remember(&self, path: &Path, anchor: &Anchor) -> Option<()> {
        let mut held = self.immutable.borrow_mut();
        match held.get(path) {
            Some(saved) => (saved == anchor).then_some(()),
            None => {
                held.insert(path.to_owned(), anchor.clone());
                Some(())
            }
        }
    }
}
impl Files {
    fn publish(&self, dir: &Directory, name: &str, value: &impl Serialize) -> Option<Anchor> {
        self.check()?;
        let bytes = serde_json::to_vec(value).ok()?;
        let record = dir.publish_bytes(name, &bytes, LIMIT, &format!("{}.tmp", token()?))?;
        let anchor = Anchor::of(&record)?;
        if dir.path() != self.claims.path() {
            self.remember(&dir.path().join(name), &anchor)?;
        }
        record.unchanged()?;
        self.check()?;
        Some(anchor)
    }
    pub(super) fn start(&mut self, id: &str) -> Option<()> {
        self.check()?;
        let dir = self.attempts.claim_child(id)??;
        dir.sync().ok()?;
        self.held.insert(id.to_owned(), dir);
        self.check()
    }
    pub(super) fn append(&self, id: &str, name: &str, value: &impl Serialize) -> Option<Anchor> {
        self.publish(self.held.get(id)?, name, value)
    }
    pub(super) fn release(&self, id: &str, value: &impl Serialize) -> Option<()> {
        self.publish(&self.releases, &filename(id), value)?;
        Some(())
    }
    pub(super) fn claim(&self, claim: &Claim) -> Option<Entry> {
        let anchor = self.publish(&self.claims, &filename(&claim.hostname), claim)?;
        Some(Entry {
            claim: claim.clone(),
            anchor,
        })
    }
}
impl Files {
    pub(super) fn lookup(&self, name: &str) -> Option<Option<Entry>> {
        self.claims.check()?;
        let path = self.claims.path().join(filename(name));
        if absent(&path) {
            return Some(None);
        }
        let record = Record::read(&path, LIMIT)?;
        let claim: Claim = serde_json::from_slice(record.contents()).ok()?;
        if !claim.valid() || claim.hostname != name {
            return None;
        }
        let anchor = Anchor::of(&record)?;
        record.unchanged()?;
        self.claims.check()?;
        Some(Some(Entry { claim, anchor }))
    }
    pub(super) fn remove(&self, entries: &[Entry]) -> Option<()> {
        for entry in entries {
            self.check()?;
            let path = self.claims.path().join(filename(&entry.claim.hostname));
            let record = Record::read(&path, LIMIT)?;
            if Anchor::of(&record)? != entry.anchor
                || record.contents() != serde_json::to_vec(&entry.claim).ok()?
            {
                return None;
            }
            record.retire(&self.claims)?;
        }
        self.check()
    }
}
fn filename(key: &str) -> String {
    format!("{}.json", digest(key.as_bytes()))
}
impl Read<'_> {
    pub(super) fn read<T: DeserializeOwned>(
        &mut self,
        dir: &Directory,
        name: &str,
    ) -> Option<Option<(T, Anchor)>> {
        dir.check()?;
        let path = dir.path().join(name);
        if absent(&path) {
            return (!self.files.immutable.borrow().contains_key(&path)).then_some(None);
        }
        let record = Record::read(&path, LIMIT)?;
        self.remaining = self.remaining.checked_sub(record.contents().len())?;
        let anchor = Anchor::of(&record)?;
        self.files.remember(&path, &anchor)?;
        let value = serde_json::from_slice(record.contents()).ok()?;
        record.unchanged()?;
        dir.check()?;
        Some(Some((value, anchor)))
    }
}
