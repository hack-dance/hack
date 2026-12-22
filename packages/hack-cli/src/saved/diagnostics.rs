//! Retire only stderr artifacts of an earlier failed detached launch. Both
//! stores belong to the project, across branches and native homes. Hold names
//! and identities across the read-only decision without reading stderr bytes.
use super::{Directory, Id, RECORD_LIMIT, Record, absent};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString},
    fs::{self, File, Metadata},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
};

fn hex(b: u8) -> bool {
    b.is_ascii_digit() || matches!(b, b'a'..=b'f')
}

fn failed(name: &str) -> bool {
    let Some(id) = name.strip_prefix("failed-start-") else {
        return false;
    };
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'7',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => hex(b),
        })
}

fn legacy(name: &str) -> bool {
    let Some((key, rest)) = name
        .strip_suffix(".owner-stderr")
        .and_then(|s| s.split_once(".json."))
    else {
        return false;
    };
    let Some((hash, id)) = rest.split_once('.') else {
        return false;
    };
    [key, hash]
        .iter()
        .all(|s| s.len() == 64 && s.bytes().all(hex))
        && id.len() == 36
        && id.bytes().all(|b| b == b'-' || hex(b))
}

pub(super) fn entry(name: &str) -> bool {
    failed(name) || legacy(name)
}

fn names(store: &Directory) -> Option<BTreeSet<String>> {
    store.check()?;
    let mut names = BTreeSet::new();
    for item in fs::read_dir(&store.path).ok()? {
        let name = item.ok()?.file_name().into_string().ok()?;
        if name.starts_with("failed-start-") || name.ends_with(".owner-stderr") {
            // Bound the descriptors we retain. A normal store keeps at most
            // three failures. Leave unusual or much older layouts to the owner.
            (entry(&name) && names.len() < 32).then_some(())?;
            names.insert(name);
        }
    }
    store.check()?;
    Some(names)
}

struct Tail {
    file: File,
    before: Metadata,
}

impl Tail {
    fn hold(parent: &Directory, name: &CStr) -> Option<Self> {
        let info = parent
            .path
            .join(name.to_str().ok()?)
            .symlink_metadata()
            .ok()?;
        if !info.is_file() || info.mode() & 0o777 != 0o600 || info.len() > RECORD_LIMIT as u64 {
            return None;
        }
        let file = parent.file(name, libc::O_RDONLY).ok()?;
        let tail = Self { file, before: info };
        tail.check(parent, name)?;
        Some(tail)
    }

    fn check(&self, parent: &Directory, name: &CStr) -> Option<()> {
        let stamp = |m: &Metadata| {
            (
                Id::from(m),
                m.len(),
                m.uid(),
                m.mode(),
                m.ctime(),
                m.ctime_nsec(),
                m.mtime(),
                m.mtime_nsec(),
            )
        };
        let current = self.file.metadata().ok()?;
        (current.nlink() == 1
            && stamp(&self.before) == stamp(&current)
            && parent.names(name, &current))
        .then_some(())
    }
}

enum Attempt {
    Legacy(Tail),
    Failed(Directory, Option<Tail>),
}

impl Attempt {
    fn hold(parent: &Directory, name: &str) -> Option<Self> {
        if legacy(name) {
            return Some(Self::Legacy(Tail::hold(parent, &CString::new(name).ok()?)?));
        }
        failed(name).then_some(())?;
        let dir = Directory::hold(&parent.path.join(name), true)?;
        let file = if absent(&dir.path.join("owner.stderr")) {
            None
        } else {
            Some(Tail::hold(&dir, c"owner.stderr")?)
        };
        Some(Self::Failed(dir, file))
    }

    fn check(&self, parent: &Directory, name: &CStr) -> Option<()> {
        match self {
            Self::Legacy(tail) => tail.check(parent, name),
            Self::Failed(dir, file) => {
                dir.check()?;
                let mut entries = fs::read_dir(&dir.path).ok()?;
                if let Some(tail) = file {
                    (entries.next()?.ok()?.file_name() == "owner.stderr").then_some(())?;
                    tail.check(dir, c"owner.stderr")?;
                }
                entries.next().is_none().then_some(())?;
                dir.check()?;
                parent.names(name, &dir.file.metadata().ok()?).then_some(())
            }
        }
    }

    fn remove(&self, parent: &Directory, name: &CStr, valid: impl Fn() -> bool) -> Option<()> {
        valid().then_some(())?;
        self.check(parent, name)?;
        match self {
            Self::Legacy(_) => parent.unlink(name),
            Self::Failed(dir, file) => {
                if let Some(tail) = file {
                    tail.check(dir, c"owner.stderr")?;
                    dir.unlink(c"owner.stderr");
                }
                valid().then_some(())?;
                dir.check()?;
                parent
                    .names(name, &dir.file.metadata().ok()?)
                    .then_some(())?;
                // SAFETY: one exact UUIDv7 component of a held directory.
                // AT_REMOVEDIR never removes a new file or a nonempty tree.
                unsafe {
                    libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR);
                }
            }
        }
        Some(())
    }
}

struct Store {
    dir: Directory,
    marker: Option<Record>,
    attempts: BTreeMap<String, Attempt>,
}

impl Store {
    fn hold(dir: Directory) -> Option<Self> {
        let mut attempts = BTreeMap::new();
        let names = names(&dir)?;
        let marker = if names.is_empty() {
            None
        } else {
            let marker = Record::read(&dir.path.join(".gitignore"), 2)?;
            (marker.bytes == b"*\n").then_some(())?;
            Some(marker)
        };
        for name in names {
            let attempt = Attempt::hold(&dir, &name)?;
            attempts.insert(name, attempt);
        }
        Some(Self {
            dir,
            marker,
            attempts,
        })
    }

    fn current(&self) -> Option<()> {
        self.dir.check()?;
        if let Some(marker) = &self.marker {
            marker.unchanged()?;
        }
        Some(())
    }
}

pub(crate) struct Diagnostics {
    internal: Option<Directory>,
    missing: Vec<PathBuf>,
    stores: Vec<Store>,
}

impl Diagnostics {
    pub(crate) fn capture(dir: &Path) -> Option<Self> {
        let internal = dir.join(".internal");
        let mut plan = Self {
            internal: None,
            missing: Vec::new(),
            stores: Vec::new(),
        };
        if absent(&internal) {
            plan.missing.push(internal);
        } else {
            plan.internal = Some(Directory::hold(&internal, false)?);
            for store in ["native-authored-runs", "native-runs"] {
                let path = internal.join(store);
                if absent(&path) {
                    plan.missing.push(path);
                } else {
                    plan.stores
                        .push(Store::hold(Directory::hold(&path, true)?)?);
                }
            }
        }
        plan.check()?;
        Some(plan)
    }

    pub(crate) fn empty(&self) -> bool {
        self.stores.iter().all(|store| store.attempts.is_empty())
    }

    pub(crate) fn check(&self) -> Option<()> {
        if let Some(internal) = &self.internal {
            internal.check()?;
        }
        self.missing.iter().all(|p| absent(p)).then_some(())?;
        for store in &self.stores {
            store.current()?;
            names(&store.dir)?
                .iter()
                .eq(store.attempts.keys())
                .then_some(())?;
            for (name, attempt) in &store.attempts {
                attempt.check(&store.dir, &CString::new(name.as_str()).ok()?)?;
            }
            store.current()?;
        }
        Some(())
    }

    /// Best effort after accepting the command. Never reclaim newly observed
    /// names, replay the command or turn a diagnostic failure into a run failure.
    pub(crate) fn retire(self, valid: impl Fn() -> bool) {
        if self.empty() || self.check().is_none() {
            return;
        }
        for store in &self.stores {
            let current = || {
                valid()
                    && self.internal.as_ref().and_then(Directory::check).is_some()
                    && store.current().is_some()
            };
            for (name, attempt) in &store.attempts {
                if let Ok(component) = CString::new(name.as_str()) {
                    let _ = attempt.remove(&store.dir, &component, current);
                }
            }
        }
    }
}
