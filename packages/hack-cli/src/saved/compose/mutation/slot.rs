//! Create and lock the same per-checkout location used by saved operations.
//! A missing checkout, marker or project directory must not be silently
//! replaced between selection and acquisition of the private writer lock.
use super::super::{absent, instance_name, marker, observe};
use super::{Directory, Id, Lease, Mutation, RECORD_LIMIT, Record, Snapshot, State, matches};
use crate::{process::interrupted_exit, worktree};
use hack_runtime_core::Hex;
use serde_json::{Value, json};
use std::{
    ffi::CString,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

pub(crate) struct Slot {
    root: Directory,
    project: Directory,
    marker: Option<Id>,
    linked: Option<worktree::Checkout>,
    primary: PathBuf,
    branch: Option<String>,
    id: String,
    pub name: String,
}
pub(super) fn token() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:x}", Hex(bytes)))
}
impl Slot {
    pub(crate) fn root(&self) -> &Path {
        &self.root.path
    }
    pub(crate) fn select(root: &Path, branch: Option<&str>, signal: &AtomicUsize) -> Option<Self> {
        let project = Directory::hold(&root.join(".hack"), false)?;
        let root = Directory::hold(root, false)?;
        let id = instance_name(&root, branch)?;
        let name = format!("hack-nc-{}", &id[..32]);
        let git = marker(&root.path)?;
        let linked = if git.is_some() && root.path.join(".git").symlink_metadata().ok()?.is_file() {
            Some(worktree::linked(&root.path, signal)??)
        } else {
            None
        };
        let primary = linked
            .as_ref()
            .map_or_else(|| root.path.clone(), |link| link.primary.clone());
        let saved = Self {
            root,
            project,
            linked,
            primary,
            branch: branch.map(str::to_owned),
            id,
            name,
            marker: git,
        };
        saved.check(signal)?;
        Some(saved)
    }
    pub(crate) fn check(&self, signal: &AtomicUsize) -> Option<()> {
        self.root.check()?;
        self.project.check()?;
        if interrupted_exit(signal).is_some()
            || marker(&self.root.path)? != self.marker
            || self
                .linked
                .as_ref()
                .is_some_and(|link| !link.unchanged(&self.root.path, signal))
            || !absent(
                &self
                    .primary
                    .join(".hack/.internal/legacy-compose-adoption-v1"),
            )
            || !absent(
                &self
                    .project
                    .path
                    .join(".internal/legacy-compose-adoption-v1"),
            )
        {
            return None;
        }
        Some(())
    }
    fn create(&self) -> Option<Directory> {
        self.project.ensure_child(c".internal").ok()?;
        let internal = Directory::hold(&self.project.path.join(".internal"), false)?;
        internal.ensure_child(c"native-compose").ok()?;
        let path = internal.path.join("native-compose");
        let store = Directory::hold(&path, true)?;
        let ignored = path.join(".gitignore");
        let ignore = if absent(&ignored) {
            Record::create(&store, c".gitignore", b"*\n", 2)?
        } else {
            Record::read(&ignored, 2)?
        };
        if ignore.contents() != b"*\n" {
            return None;
        }
        store
            .create_child(&CString::new(self.id.as_str()).ok()?)
            .ok()?;
        let dir = Directory::hold(&path.join(&self.id), true)?;
        dir.create_child(c"generations").ok()?;
        dir.create_child(c"leases").ok()?;
        for held in [&dir, &store, &internal, &self.project] {
            held.sync().ok()?;
            held.check()?;
        }
        ignore.unchanged()?;
        Some(dir)
    }
    pub(crate) fn acquire<'a>(
        &self,
        snapshot: &Snapshot,
        signal: &'a AtomicUsize,
    ) -> Option<Mutation<'a>> {
        self.check(signal)?;
        let root = &self.root.path;
        let branch = self.branch.as_deref();
        if &observe(root, branch, signal)? != snapshot {
            return None;
        }
        let dir = match snapshot.state {
            State::Absent => self.create()?,
            State::Vacant { before: false, .. } | State::MissingReceipt | State::Generation(_) => {
                Directory::hold(
                    &self
                        .project
                        .path
                        .join(".internal/native-compose")
                        .join(&self.id),
                    true,
                )?
            }
            _ => return None,
        };
        let lock = Lease::mutation(&dir, signal)?;
        self.check(signal)?;
        let record = if snapshot.receipt.is_some() {
            let record = Record::read(&dir.path.join("receipt.json"), RECORD_LIMIT)?;
            if !matches(&record, snapshot) {
                return None;
            }
            record
        } else {
            let initial = json!({"version":1,"identity":{"checkoutRoot":root,"repositoryRoot":self.primary,
 "instance":branch,"instanceId":self.id,"composeProject":self.name,"ownerToken":token()?},
 "checkout":{"dev":self.root.id.dev,"ino":self.root.id.ino,"projectDirectory":self.project.id,"gitMarker":self.marker},
 "current":null,"stopped":true,"pending":null,"beforeHooks":null});
            lock.check()?;
            Record::create(
                &dir,
                c"receipt.json",
                &serde_json::to_vec(&initial).ok()?,
                RECORD_LIMIT,
            )?
        };
        let value: Value = serde_json::from_slice(record.contents()).ok()?;
        if !value["pending"].is_null() || !value["beforeHooks"].is_null() {
            return None;
        }
        let writer = Mutation {
            root: root.clone(),
            branch: branch.map(str::to_owned),
            signal,
            dir,
            lock,
            record,
            value,
            projection: None,
            retain_storage: false,
        };
        let actual = writer.inspect()?;
        if snapshot.receipt.is_some() && actual != *snapshot {
            return None;
        }
        Some(writer)
    }
}
