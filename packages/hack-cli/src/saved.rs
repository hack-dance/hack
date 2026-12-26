//! Pinned handles for the authored run store. Keep the original directories
//! and files open through a request. A name reused for a different inode, a
//! changed record or a recovery intent invalidates the read. Only Compose
//! status may observe a pinned stop while its writer holds the lock.
mod admission;
pub(crate) mod direct;
pub(crate) mod legacy;
pub(crate) fn instance_key(branch: Option<&str>) -> Option<String> {
    Some(format!(
        "{:x}",
        Hex(Sha256::digest(serde_json::to_vec(&branch).ok()?))
    ))
}
mod claim;
mod files;
mod lease;
pub(crate) use claim::Holder;
pub(crate) use lease::Lease;
#[cfg(target_os = "linux")]
pub(crate) fn login_boot(signal: &std::sync::atomic::AtomicUsize) -> Option<String> {
    lease::boot(signal)
}
mod notice;
#[cfg(direct_authored)]
pub(crate) mod recovery;
pub(crate) use admission::Admission;
pub(crate) use notice::RestartNotice;
mod diagnostics;
mod live_stop;
pub(crate) use diagnostics::Diagnostics;
pub(crate) use live_stop::process_image;
mod write;
pub(crate) use live_stop::{Endpoint, Frontend, StopOwner};

use crate::{inputs::absent, project::Project};
use hack_runtime_core::{Candidate, Hex, provider::graph::native::Receipt};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, Metadata, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const RECORD_LIMIT: usize = 64 * 1024;

#[derive(Deserialize, serde::Serialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Id {
    dev: u64,
    ino: u64,
}
impl From<&Metadata> for Id {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
        }
    }
}

fn open(path: &Path, extra: i32) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | extra)
        .open(path)
        .ok()
}

pub(crate) struct Directory {
    file: File,
    path: PathBuf,
    private: bool,
    id: Id,
}
// Compare the captured identities. Directory::check separately verifies
// that a named path still resolves to the pinned descriptor.
impl PartialEq for Directory {
    fn eq(&self, other: &Self) -> bool {
        self.same_directory(other) && self.private == other.private
    }
}

impl std::os::fd::AsRawFd for Directory {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.file.as_raw_fd()
    }
}
impl Directory {
    pub(crate) fn same_directory(&self, other: &Self) -> bool {
        self.path == other.path && self.id == other.id
    }
    pub(crate) fn same_location(&self, named: &std::fs::Metadata) -> bool {
        named.is_dir() && Id::from(named) == self.id
    }
    pub(crate) fn hold(path: &Path, private: bool) -> Option<Self> {
        let file = open(path, libc::O_DIRECTORY)?;
        let id = Id::from(&file.metadata().ok()?);
        let held = Self {
            file,
            path: path.into(),
            private,
            id,
        };
        held.check()?;
        Some(held)
    }
    pub(crate) fn check(&self) -> Option<()> {
        let named = self.path.symlink_metadata().ok()?;
        let m = self.file.metadata().ok()?;
        (named.is_dir() && m.is_dir()
            && Id::from(&named) == self.id && Id::from(&m) == self.id
            // SAFETY: getuid has no inputs or preconditions.
            && m.uid() == unsafe { libc::getuid() }
            && m.mode() & 0o022 == 0
            && (!self.private || m.mode() & 0o777 == 0o700)
            && self.path.canonicalize().ok()? == self.path)
            .then_some(())
    }
}

/// Read a single stable private record without retaining its descriptor.
pub(crate) fn private_bytes(path: &Path, limit: usize) -> Option<Vec<u8>> {
    Some(Record::read(path, limit)?.bytes)
}

pub(crate) struct Record {
    file: File,
    path: PathBuf,
    before: Metadata,
    bytes: Vec<u8>,
}
impl Record {
    pub(crate) fn read(path: &Path, limit: usize) -> Option<Self> {
        Self::open_checked(path, limit, 1, |mode| mode & 0o777 == 0o600)
    }

    // Legacy project registries can be readable by other users, but
    // never writable by them. All other state keeps its strict 0600 rule.
    pub(crate) fn registry(path: &Path, limit: usize) -> Option<Self> {
        Self::open_checked(path, limit, 1, |mode| mode & 0o022 == 0)
    }

    pub(crate) fn registry_unchanged(&self) -> Option<()> {
        self.check()?;
        (Self::registry(&self.path, self.bytes.len())?.contents() == self.contents())
            .then_some(())?;
        self.check()
    }

    pub(crate) fn observed(&self) -> &Metadata {
        &self.before
    }
    pub(crate) fn contents(&self) -> &[u8] {
        &self.bytes
    }

    /// A published candidate can temporarily have exactly two names.
    /// Only admit the pair while *both* names still refer to the same file.
    pub(crate) fn pair(left: &Path, right: &Path, limit: usize) -> Option<Self> {
        if left == right {
            return None;
        }
        let a = Self::open_checked(left, limit, 2, |m| m & 0o022 == 0)?;
        let b = Self::open_checked(right, limit, 2, |m| m & 0o022 == 0)?;
        if Id::from(&a.before) != Id::from(&b.before) || a.bytes != b.bytes {
            return None;
        }
        a.check()?;
        b.check()?;
        Some(a)
    }
    fn open_checked(
        path: &Path,
        limit: usize,
        links: u64,
        mode: impl FnOnce(u32) -> bool,
    ) -> Option<Self> {
        let named = path.symlink_metadata().ok()?;
        if !named.is_file() {
            return None;
        }
        let file = open(path, 0)?;
        let m = file.metadata().ok()?;
        if !m.is_file() || Id::from(&m) != Id::from(&named) || m.nlink() != links
            // SAFETY: getuid has no inputs or preconditions.
            || m.uid() != unsafe { libc::getuid() }
            || !mode(m.mode()) || m.len() == 0 || m.len() > limit as u64
        {
            return None;
        }
        let mut bytes = Vec::with_capacity(m.len() as usize);
        (&file).take(m.len() + 1).read_to_end(&mut bytes).ok()?;
        let record = Self {
            file,
            path: path.into(),
            before: m,
            bytes,
        };
        record.check()?;
        Some(record)
    }
    pub(crate) fn unchanged(&self) -> Option<()> {
        self.check()?;
        // Detect an in-place write even on filesystems with coarse times.
        (Self::read(&self.path, self.bytes.len())?.bytes == self.bytes).then_some(())?;
        self.check()
    }
    fn check(&self) -> Option<()> {
        let id = |m: &Metadata| {
            (
                Id::from(m),
                m.len(),
                m.ctime(),
                m.ctime_nsec(),
                m.mtime(),
                m.mtime_nsec(),
                m.mode(),
                m.nlink(),
                m.uid(),
            )
        };
        let named = self.path.symlink_metadata().ok()?;
        let current = self.file.metadata().ok()?;
        (self.bytes.len() as u64 == self.before.len()
            && id(&self.before) == id(&current)
            && id(&current) == id(&named))
        .then_some(())
    }
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Scope {
    project_root: PathBuf,
    project_dir: PathBuf,
    native_home: PathBuf,
    // A base instance must include the explicit null.
    branch: serde_json::Value,
    directories: [Id; 3],
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Stored<T> {
    scope: Scope,
    record: T,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    version: u8,
    kind: String,
    receipt: Receipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detached: Option<bool>,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Start<T = serde_json::Value> {
    version: u8,
    kind: String,
    review: T,
}

/// Keep startup selectors separate from the Ready receipt. They must
/// still match before a send. Once the owner confirms completion, an
/// advisory update must never swallow the result of the command.
pub(crate) struct EnvRecord {
    parent: Option<Directory>,
    file: Option<Record>,
    missing: Option<PathBuf>,
}
impl EnvRecord {
    pub fn read(dir: &Path, branch: Option<&str>) -> Option<Self> {
        Self::load(dir, branch, "authored")
    }
    fn load(dir: &Path, branch: Option<&str>, owner: &str) -> Option<Self> {
        #[derive(serde::Serialize)]
        struct Key<'a> {
            owner: &'a str,
            branch: Option<&'a str>,
        }
        let key = serde_json::to_vec(&Key { owner, branch }).ok()?;
        let parent = dir.join(".internal/native-env-fingerprints");
        if absent(&parent) {
            return Some(Self {
                parent: None,
                file: None,
                missing: Some(parent),
            });
        }
        let held = Directory::hold(&parent, true)?;
        let path = parent.join(format!("{:x}.json", Hex(Sha256::digest(key))));
        let (file, missing) = if absent(&path) {
            (None, Some(path))
        } else {
            (Some(Record::read(&path, 256 * 1024)?), None)
        };
        let pinned = Self {
            parent: Some(held),
            file,
            missing,
        };
        pinned.check()?;
        Some(pinned)
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        self.file.as_ref().map(|file| file.bytes.as_slice())
    }
    pub fn check(&self) -> Option<()> {
        if let Some(parent) = &self.parent {
            parent.check()?;
        }
        if let Some(file) = &self.file {
            file.unchanged()?;
        }
        if let Some(path) = &self.missing {
            absent(path).then_some(())?;
        }
        if let Some(parent) = &self.parent {
            parent.check()?;
        }
        Some(())
    }
}

pub struct Selection {
    environment: Option<EnvRecord>,
    dirs: Vec<Directory>,
    records: Vec<Record>,
    missing: Vec<PathBuf>,
    pub receipt: Option<Receipt>,
    pub run: Option<String>,
    pub detached: bool,
    pending: bool,
    pub prefix: PathBuf,
}
impl Selection {
    /// A retiring run may lose its receipt while its read-only log stream
    /// drains. A replacement must still name the original checkout and home.
    pub fn log_roots_unchanged(&self) -> Option<()> {
        for dir in self.dirs.get(..3)? {
            dir.check()?;
        }
        Some(())
    }

    /// Launch, stop and follow may never mistake a retained intent for
    /// an empty checkout or a published generation.
    pub fn read(
        project: &Project,
        home: &Path,
        branch: Option<&str>,
        candidate: &Candidate,
    ) -> Option<Self> {
        Self::inspect(project, home, branch, candidate).filter(|selected| !selected.pending)
    }

    pub fn pending(&self) -> bool {
        self.pending
    }

    /// A read-only caller can report an exact startup intent without
    /// opening a provider connection. The intent grants no run authority.
    pub fn inspect(
        project: &Project,
        home: &Path,
        branch: Option<&str>,
        candidate: &Candidate,
    ) -> Option<Self> {
        if branch.is_some_and(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return None;
        }
        let branch_json = serde_json::to_value(branch).ok()?;
        let key = instance_key(branch)?;
        let internal = project.dir.join(".internal");
        let root = internal.join("native-authored-runs");
        let prefix = root.join(key);
        let mut saved = Self {
            environment: None,
            dirs: vec![
                Directory::hold(&project.root, false)?,
                Directory::hold(&project.dir, false)?,
                Directory::hold(home, false)?,
            ],
            records: Vec::new(),
            missing: Vec::new(),
            receipt: None,
            run: None,
            detached: false,
            pending: false,
            prefix,
        };
        for (dir, private) in [(&internal, false), (&root, true)] {
            if absent(dir) {
                saved.missing.push(dir.clone());
                saved.check()?;
                return Some(saved);
            }
            saved.dirs.push(Directory::hold(dir, private)?);
        }
        let marker = Record::read(&root.join(".gitignore"), 2)?;
        if marker.bytes != b"*\n" {
            return None;
        }
        saved.records.push(marker);
        for extension in [
            "lock",
            "recovery",
            "lock.recovery",
            "admission.recovery",
            "admission.recovery.recovery",
            "json.recovery.json",
            "json.recovery.json.pending",
        ] {
            saved.missing.push(saved.prefix.with_extension(extension));
        }
        let scope_matches = |scope: &Scope| {
            scope.project_root == project.root
                && scope.project_dir == project.dir
                && scope.native_home == home
                && scope.branch == branch_json
                && scope
                    .directories
                    .iter()
                    .eq(saved.dirs[..3].iter().map(|d| &d.id))
        };
        let path = saved.prefix.with_extension("json");
        let start = saved.prefix.with_extension("start.json");
        if absent(&path) {
            saved.missing.push(path);
            if absent(&start) {
                saved
                    .missing
                    .extend([start, saved.prefix.with_extension("admission.lock")]);
            } else {
                // Admission may still be in progress. Only the canonical
                // record published by this checkout can prove pending status.
                use hack_runtime_core::provider::native_input::Review;
                let file = Record::read(&start, RECORD_LIMIT)?;
                let intent = serde_json::from_slice::<Stored<Start<Review>>>(&file.bytes).ok()?;
                if !scope_matches(&intent.scope)
                    || intent.record.version != 2
                    || intent.record.kind != "native-authored-project-start"
                    || serde_json::to_vec(&intent).ok()? != file.bytes
                {
                    return None;
                }
                let namespace = candidate
                    .plan_with_branch(&project.root, branch)
                    .ok()?
                    .namespace;
                intent
                    .record
                    .review
                    .validate_for_namespace(&namespace)
                    .ok()?;
                saved.records.push(file);
                saved.pending = true;
            }
        } else {
            let file = Record::read(&path, RECORD_LIMIT)?;
            let Stored { scope, record } =
                serde_json::from_slice::<Stored<Ready>>(&file.bytes).ok()?;
            if !scope_matches(&scope)
                || record.kind != "native-authored-project-run"
                || record.version != 2
                || record.detached == Some(false)
            {
                return None;
            }
            let wire: serde_json::Value = serde_json::from_slice(&file.bytes).ok()?;
            if wire["record"].get("detached").is_some() && record.detached != Some(true) {
                return None;
            }
            // Refuse lossy decoding (unknown fields, explicit null in optional
            // fields, omitted defaults) before using any member of a receipt.
            if serde_json::to_value(&record.receipt).ok()? != wire["record"]["receipt"] {
                return None;
            }
            let namespace = candidate
                .plan_with_branch(&project.root, branch)
                .ok()?
                .namespace;
            saved.run = Some(record.receipt.ready_run(&namespace).ok()?.to_owned());
            if absent(&start) {
                saved.missing.push(start);
            } else {
                let pending = Record::read(&start, RECORD_LIMIT)?;
                let parsed = serde_json::from_slice::<Stored<Start>>(&pending.bytes).ok()?;
                if !scope_matches(&parsed.scope)
                    || parsed.record.kind != "native-authored-project-start"
                    || parsed.record.version != 2
                    || parsed.record.review != serde_json::to_value(record.receipt.review()).ok()?
                {
                    return None;
                }
                saved.records.push(pending);
            }
            saved.records.push(file);
            saved.receipt = Some(record.receipt);
            saved.detached = record.detached == Some(true);
        }
        saved.check()?;
        Some(saved)
    }

    /// An earlier HTTPS intent needs the recovery path, even if a
    /// previous frontend already retired its start record. Other branch
    /// instances keep their own namespace and lease.
    pub(crate) fn route_history_clear(&self) -> Option<()> {
        let dir = self.prefix.parent()?;
        if absent(dir) {
            return self.check();
        }
        let start = format!("{}.", self.prefix.file_name()?.to_str()?);
        let allowed = self
            .run
            .as_ref()
            .map(|run| format!("{start}{run}.https-lease.json"));
        for item in std::fs::read_dir(dir).ok()? {
            let name = item.ok()?.file_name().into_string().ok()?;
            if name.starts_with(&start)
                && name.ends_with(".https-lease.json")
                && allowed.as_deref() != Some(name.as_str())
            {
                return None;
            }
        }
        self.check()
    }
    /// Pin the branch's optional startup record, including a missing parent.
    pub fn fingerprint(&mut self, dir: &Path, branch: Option<&str>) -> Option<Option<&[u8]>> {
        self.environment = Some(EnvRecord::read(dir, branch)?);
        Some(self.environment.as_ref()?.bytes())
    }

    pub fn check(&self) -> Option<()> {
        if let Some(record) = &self.environment {
            record.check()?;
        }
        self.check_run()
    }

    pub fn check_run(&self) -> Option<()> {
        for dir in &self.dirs {
            dir.check()?;
        }
        for record in &self.records {
            record.unchanged()?;
        }
        if !self.missing.iter().all(|p| absent(p)) {
            return None;
        }
        for dir in &self.dirs {
            dir.check()?;
        }
        Some(())
    }
}

/// A stop needs proof that the selected branch has no generation. Other
/// branches count as separate only for verified Direct VM mappings.
/// A lease, interrupted write or an unfamiliar name belongs to recovery.
pub(super) struct EmptyStore {
    held: Vec<Directory>,
    missing: Vec<PathBuf>,
    marker: Option<Record>,
    siblings: std::collections::BTreeMap<std::ffi::OsString, Record>,
}

impl EmptyStore {
    pub(super) fn select(root: &Path, dir: &Path, home: &Path) -> Option<Self> {
        Self::inspect(root, dir, home, None)
    }

    pub(super) fn for_branch(project: &Project, home: &Path, branch: Option<&str>) -> Option<Self> {
        Self::inspect(&project.root, &project.dir, home, Some((project, branch)))
    }

    fn inspect(
        root: &Path,
        dir: &Path,
        home: &Path,
        selection: Option<(&Project, Option<&str>)>,
    ) -> Option<Self> {
        let mut store = Self {
            held: vec![Directory::hold(root, false)?, Directory::hold(dir, false)?],
            missing: Vec::new(),
            marker: None,
            siblings: Default::default(),
        };
        if absent(home) {
            store.missing.push(home.into());
        } else {
            store.held.push(Directory::hold(home, false)?);
        }
        let internal = dir.join(".internal");
        let runs = internal.join("native-authored-runs");
        for (path, private) in [(internal, false), (runs.clone(), true)] {
            if absent(&path) {
                store.missing.push(path);
                store.check()?;
                return Some(store);
            }
            store.held.push(Directory::hold(&path, private)?);
        }
        let marker = Record::read(&runs.join(".gitignore"), 2)?;
        if marker.bytes != b"*\n" {
            return None;
        }
        store.marker = Some(marker);
        if let Some((project, branch)) = selection {
            let mut target = None;
            for entry in std::fs::read_dir(&runs).ok()? {
                let name = entry.ok()?.file_name();
                if name == ".gitignore" || diagnostics::entry(name.to_str()?) {
                    continue;
                }
                if target.is_none() {
                    let selected = direct::Store::open(project, home, branch, false)?;
                    selected.vacant()?;
                    target = Some(selected);
                }
                let record = target.as_ref()?.sibling(project, home, name.to_str()?)?;
                store.siblings.insert(name, record);
            }
        }
        store.check()?;
        Some(store)
    }

    pub(super) fn check(&self) -> Option<()> {
        for dir in &self.held {
            dir.check()?;
        }
        for path in &self.missing {
            absent(path).then_some(())?;
        }
        if let Some(marker) = &self.marker {
            marker.check()?;
            for item in std::fs::read_dir(marker.path.parent()?).ok()? {
                let name = item.ok()?.file_name();
                if name != ".gitignore"
                    && !diagnostics::entry(name.to_str()?)
                    && !self.siblings.contains_key(&name)
                {
                    return None;
                }
            }
            for record in self.siblings.values() {
                record.unchanged()?;
            }
            marker.unchanged()?;
        }
        for dir in &self.held {
            dir.check()?;
        }
        Some(())
    }
}

/// The candidate may choose native by default only with proof that an
/// authored Compose generation cannot exist. A store for any branch (even a
/// stopped one), adoption, an unsafe directory or an ambiguous checkout stays
/// with the full Compose inventory. This check never starts Docker.
pub(crate) mod compose;
pub use compose::no_compose_store;

pub fn log_restart_pending(home: &Path, root: &Path, branch: Option<&str>, now: i64) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Notice {
        version: u8,
        created_at: i64,
        expires_at: i64,
    }
    let read = || {
        let directory = home.join("log-restart-notices");
        let held = Directory::hold(&directory, true)?;
        let key = Hex(Sha256::digest(serde_json::to_vec(&(root, branch)).ok()?));
        let record = Record::read(&directory.join(format!("{key:x}.json")), 256)?;
        let notice: Notice = serde_json::from_slice(&record.bytes).ok()?;
        record.check()?;
        held.check()?;
        Some(
            notice.version == 1
                && notice.created_at <= now
                && now < notice.expires_at
                && notice.expires_at.checked_sub(notice.created_at)? <= 330_000,
        )
    };
    read().unwrap_or(false)
}

impl EnvRecord {
    pub(crate) fn started_ms(&self) -> Option<i128> {
        self.check()?;
        let meta = self.file.as_ref()?.file.metadata().ok()?;
        Some(i128::from(meta.mtime()) * 1000 + i128::from(meta.mtime_nsec()).div_euclid(1_000_000))
    }

    /// Commit a single advisory file under the caller's existing admission
    /// or operation lock. Never replace an entry that changed after selection.
    fn publish(self, bytes: &[u8], check: impl Fn() -> Option<()>) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > 256 * 1024 {
            return None;
        }
        let parent = self.parent.as_ref()?;
        let path = self
            .file
            .as_ref()
            .map(|r| &r.path)
            .or(self.missing.as_ref())?;
        let name = std::ffi::CString::new(path.file_name()?.to_str()?).ok()?;
        let valid = || {
            check()
                .and_then(|_| self.check())
                .ok_or(std::io::ErrorKind::InvalidData.into())
        };
        let file = if self.file.is_none() {
            valid().ok()?;
            Record::create(parent, &name, bytes, 256 * 1024)?
        } else {
            parent.replace(&name, bytes, valid).ok()?;
            let file = Record::read(path, 256 * 1024)?;
            if file.contents() != bytes {
                return None;
            }
            file
        };
        Some(Self {
            parent: self.parent,
            file: Some(file),
            missing: None,
        })
    }

    fn forget(&self) -> Option<()> {
        self.check()?;
        self.file.as_ref()?.retire(self.parent.as_ref()?)
    }
}
