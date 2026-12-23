//! Hold the checkout and the same mutation lease as the retained runtime.
//! A receipt update is conditional on the last observed inode and bytes.
use super::*;

pub(super) enum Access {
    Adopt { create: bool },
    Retained,
}

pub(super) struct Store<'a> {
    access: Access,
    pub root: &'a Path,
    pub project: Directory,
    checkout: Checkout,
    folders: Vec<Directory>,
    state: Directory,
    ignore: Record,
    pub generations: Directory,
    pub lease: Lease,
    receipt: Record,
    pub current: Receipt,
    pub signal: &'a AtomicUsize,
}
fn identity(path: &Path) -> Option<Id> {
    let meta = path.symlink_metadata().ok()?;
    meta.is_dir().then_some(())?;
    Id::of(&meta)
}
fn checkout(root: &Path) -> Option<Checkout> {
    Some(Checkout {
        root: identity(root)?,
        project: identity(&root.join(".hack"))?,
        git: identity(&root.join(".git"))?,
    })
}
fn child(
    parent: &Directory,
    root: &Path,
    name: &CStr,
    private: bool,
    create: bool,
) -> Option<Directory> {
    let path = root.join(name.to_str().ok()?);
    if create && absent(&path) {
        parent.create_child(name).ok()?;
        parent.sync().ok()?;
    }
    let held = Directory::hold(&path, private)?;
    parent.check()?;
    Some(held)
}

pub(super) fn state_root(root: &Path) -> PathBuf {
    root.join(".hack/.internal/legacy-compose-adoption-v1")
}

/// Inspect the published checkout without taking the mutation lease.
/// An active log follower holds that lease. Only the command itself can
/// decide whether to wait, acquire it, or refuse an operation.
#[derive(PartialEq)]
pub(crate) enum Presence {
    Absent,
    Active([u8; 32]),
    Pending,
}

fn decode(bytes: &[u8], id: &Checkout) -> Option<Receipt> {
    let current: Receipt = serde_json::from_slice(bytes).ok()?;
    if current.kind != wire::KIND
        || &current.checkout != id
        || !matches!(current.adoption_receipt_version, 1 | 6)
        || serde_json::to_vec(&current).ok()? != bytes
    {
        return None;
    }
    Some(current)
}

pub(crate) fn presence(root: &Path) -> Option<Presence> {
    use sha2::{Digest, Sha256};
    let path = state_root(root);
    if absent(&path) {
        return Some(Presence::Absent);
    }
    let id = checkout(root)?;
    let held = [
        Directory::hold(root, false)?,
        Directory::hold(&root.join(".hack"), false)?,
        Directory::hold(&root.join(".hack/.internal"), false)?,
        Directory::hold(&path, true)?,
    ];
    let receipt = Record::read(&path.join("receipt.json"), STATE)?;
    let state = decode(receipt.contents(), &id)?;
    let published = state.publication?;
    let anchor = state.prepared?;
    if published.generation != anchor || published.phase != Phase::Active {
        return None;
    }
    let saved = Saved::read(root, &anchor)?;
    if saved.meta.adoption_generation_version != state.adoption_receipt_version {
        return None;
    }
    for dir in held {
        dir.check()?;
    }
    receipt.unchanged()?;
    if id != checkout(root)? {
        return None;
    }
    Some(if state.pending.is_some() {
        Presence::Pending
    } else {
        Presence::Active(Sha256::digest(receipt.contents()).into())
    })
}

impl<'a> Store<'a> {
    pub fn open(root: &'a Path, access: Access, signal: &'a AtomicUsize) -> Option<Self> {
        let create = matches!(access, Access::Adopt { create: true });
        let base = Directory::hold(root, false)?;
        let project = Directory::hold(&root.join(".hack"), false)?;
        let git = Directory::hold(&root.join(".git"), false)?;
        let id = checkout(root)?;
        let internal = root.join(".hack/.internal");
        let state_root = state_root(root);
        let internal_dir = child(&project, &root.join(".hack"), c".internal", false, create)?;
        let state = child(
            &internal_dir,
            &internal,
            c"legacy-compose-adoption-v1",
            true,
            create,
        )?;
        let ignore_path = state_root.join(".gitignore");
        let ignore = if create && absent(&ignore_path) {
            Record::create(&state, c".gitignore", b"*\n", 2)?
        } else {
            Record::read(&ignore_path, 2)?
        };
        if ignore.contents() != b"*\n" {
            return None;
        }
        let generations = child(&state, &state_root, c"generations", true, create)?;
        let folders = vec![base, git, internal_dir];
        for folder in &folders {
            folder.check()?;
        }
        project.check()?;
        let lease = Lease::mutation(&state, signal)?;
        let path = state_root.join("receipt.json");
        let receipt = if create && absent(&path) {
            let data = serde_json::to_vec(&Receipt::initial(id.clone())).ok()?;
            Record::create(&state, c"receipt.json", &data, STATE)?
        } else {
            Record::read(&path, STATE)?
        };
        let current = decode(receipt.contents(), &id)?;
        let store = Self {
            root,
            access,
            project,
            checkout: id,
            folders,
            state,
            ignore,
            generations,
            lease,
            receipt,
            current,
            signal,
        };
        store.check()?;
        Some(store)
    }
    pub fn check(&self) -> Option<()> {
        if self.signal.load(Ordering::SeqCst) != 0 || checkout(self.root)? != self.checkout {
            return None;
        }
        match self.access {
            Access::Adopt { .. } => layout::no_overrides(self.root, true)?,
            Access::Retained => layout::retained(self.root)?,
        }
        self.lease.check()?;
        for dir in &self.folders {
            dir.check()?;
        }
        self.project.check()?;
        self.state.check()?;
        self.generations.check()?;
        self.ignore.unchanged()?;
        self.receipt.unchanged()
    }
    pub fn save(&mut self, value: Receipt, verify: impl FnOnce() -> Option<()>) -> Option<()> {
        self.check()?;
        let data = serde_json::to_vec(&value).ok()?;
        if data.len() > STATE {
            return None;
        }
        self.state
            .publish_secret(c"receipt.json", &data, false, || {
                verify()
                    .and_then(|()| self.check())
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
            })
            .ok()?;
        self.state.sync().ok()?;
        let record = Record::read(&state_root(self.root).join("receipt.json"), STATE)?;
        if record.contents() != data {
            return None;
        }
        self.receipt = record;
        self.current = value;
        self.check()
    }
}
