//! Read-only selection proof for an installed home used exclusively by Direct VMs.
//! A stopped project still owns its volumes. It is never a setup-only home.
//! The manager holds the channel's exclusive lifetime lock while asking for this proof.
use super::{Candidate, CandidateError, Phase, changed, hex, ownership, reclaim, state};
use crate::provider::{direct_vmm::stacks_root, identity};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

mod receipts;

type Result<T> = std::result::Result<T, CandidateError>;
const MAX_ENTRIES: usize = 4096;

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or_else(changed)
}

fn absent(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(state::io(e)),
        Ok(_) => Ok(false),
    }
}

// Recheck both the set of names and the identity of each entry, including
// directories that didn't exist at the start. An atomic replacement invalidates
// the proof even if the new file happens to have identical bytes.
#[derive(PartialEq, Eq)]
struct Snapshot {
    dev: u64,
    ino: u64,
    directory: bool,
    changed: (i64, i64),
}
fn snapshot(meta: &fs::Metadata) -> Result<Snapshot> {
    require(meta.is_dir() || (meta.is_file() && meta.nlink() == 1))?;
    require(meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o7077 == 0)?;
    Ok(Snapshot {
        dev: meta.dev(),
        ino: meta.ino(),
        directory: meta.is_dir(),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}
type Entries = BTreeMap<String, Snapshot>;
fn entries(root: &Path) -> Result<Entries> {
    state::check_private_directory(root)?;
    let mut seen = BTreeMap::new();
    for entry in fs::read_dir(root).map_err(state::io)? {
        require(seen.len() < MAX_ENTRIES)?;
        let entry = entry.map_err(state::io)?;
        let name = entry.file_name().into_string().map_err(|_| changed())?;
        let meta = entry.path().symlink_metadata().map_err(state::io)?;
        require(seen.insert(name, snapshot(&meta)?).is_none())?;
    }
    Ok(seen)
}

#[derive(Default)]
struct Proof {
    checked: BTreeMap<PathBuf, Entries>,
    locks: Vec<(PathBuf, state::Lock)>,
    missing: Vec<PathBuf>,
    total: usize,
}

impl Proof {
    fn visit(&mut self, root: &Path) -> Result<BTreeSet<String>> {
        require(self.checked.len() < MAX_ENTRIES)?;
        let seen = entries(root)?;
        self.total += seen.len();
        require(self.total <= 8 * MAX_ENTRIES)?;
        let names = seen.keys().cloned().collect();
        require(self.checked.insert(root.to_owned(), seen).is_none())?;
        Ok(names)
    }

    fn only(&mut self, root: &Path, directories: &[&str], files: &[&str]) -> Result<()> {
        self.visit(root)?;
        for (name, snapshot) in &self.checked[root] {
            let allowed = if snapshot.directory {
                directories
            } else {
                files
            };
            require(allowed.contains(&name.as_str()))?;
        }
        Ok(())
    }

    fn missing(&mut self, path: PathBuf) -> Result<()> {
        require(absent(&path)?)?;
        self.missing.push(path);
        Ok(())
    }

    fn lock(&mut self, root: &Path, name: &str) -> Result<()> {
        state::check_private_directory(root)?;
        // Acquiring these existing leases must not create files or write holder labels.
        let path = root.join(name);
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(state::io)?;
        let lock = state::Lock::from_file(file)?;
        let current = path.symlink_metadata().map_err(state::io)?;
        require(
            current.mode() & 0o7777 == 0o600 && lock.identity()? == (current.dev(), current.ino()),
        )?;
        self.locks.push((path, lock));
        Ok(())
    }

    fn verify(&self) -> Result<()> {
        // Lock acquisition and directory enumeration are separate operations.
        // Reject a replacement that raced in between them, too.
        for (path, lock) in &self.locks {
            let m = path.symlink_metadata().map_err(state::io)?;
            require(m.mode() & 0o7777 == 0o600 && (m.dev(), m.ino()) == lock.identity()?)?;
        }
        for path in &self.missing {
            require(absent(path)?)?;
        }
        for (root, before) in &self.checked {
            require(*before == entries(root)?)?;
        }
        Ok(())
    }

    fn layout(&mut self, candidate: &Candidate) -> Result<()> {
        let root = &candidate.state_root;
        self.only(&candidate.checkout, &[".hack-local", "native-https"], &[])?;
        self.only(
            root,
            &[
                "providers",
                "setup",
                "run",
                "direct",
                "frontend-finalization",
                "artifacts",
                "cache",
            ],
            &[],
        )?;
        let run = root.join("run");
        self.only(&run, &["smolvm", "hack-vmm"], &[])?;
        self.only(&run.join("hack-vmm"), &["stacks"], &[])?;
        let direct = root.join("direct");
        self.only(
            &direct,
            &["projects", "routes", "certificate-admission"],
            &[],
        )?;
        for (path, directories, files) in [
            (
                "setup",
                &["downloads", "staging"][..],
                &["operation.lock"][..],
            ),
            ("run/smolvm", &[][..], &["operation.lock"][..]),
            (
                "direct/routes",
                &[][..],
                &["operation.lock", "state.json"][..],
            ),
            (
                "direct/certificate-admission",
                &[][..],
                &["operation.lock", "state.json"][..],
            ),
        ] {
            let dir = root.join(path);
            if !absent(&dir)? {
                self.lock(&dir, "operation.lock")?;
                self.only(&dir, directories, files)?;
            }
        }
        if !absent(&root.join("direct/routes"))? {
            require(super::routes::vacant(candidate)?)?;
        }
        let budget = direct.join("certificate-admission");
        if !absent(&budget)? {
            crate::provider::hostname_authority::certificates::check_retained(
                &budget,
                &super::routes::binding(candidate)?.0,
            )?;
        }
        let artifacts = root.join("artifacts");
        if !absent(&artifacts)? {
            self.only(
                &artifacts,
                &[
                    "direct-images",
                    "direct-builds",
                    "images",
                    "image-proofs",
                    "image-staging",
                ],
                &[],
            )?;
            for store in ["images", "direct-images"] {
                let path = artifacts.join(store);
                if !absent(&path)? {
                    self.lock(&path, "operation.lock")?;
                }
            }
            let builds = artifacts.join("direct-builds");
            if !absent(&builds)? {
                for key in self.visit(&builds)? {
                    require(hex(&key, 64))?;
                    let dir = builds.join(key);
                    self.lock(&dir, "operation.lock")?;
                    self.only(&dir, &[], &["operation.lock", "image.json"])?;
                    require(!absent(&dir.join("image.json"))?)?;
                }
                // Reuse the build store's own key, digest and receipt checks.
                crate::provider::image_build::direct::retain_outputs(
                    candidate,
                    &mut BTreeSet::new(),
                )?;
            }
        }
        if !absent(&root.join("cache"))? {
            self.only(&root.join("cache"), &["erofs-store"], &[])?;
        }
        Ok(())
    }
}

fn idle(candidate: &Candidate, workers: &[PathBuf]) -> Result<()> {
    let mut proof = Proof::default();
    proof.layout(candidate)?;
    let root = candidate.state_root.join("direct/projects");
    let inventory = reclaim::inventory(candidate, libc::LOCK_EX)?;
    let meta = inventory.metadata().map_err(state::io)?;
    let projects = proof.visit(&root)?;
    require(!projects.is_empty() && projects.len() <= 256)?;
    let mut stacks = proof.visit(&stacks_root(candidate))?;
    let mut owners = BTreeMap::new();
    for name in projects {
        require(hex(&name, 64))?;
        let path = root.join(&name);
        proof.lock(&path, "operation.lock")?;
        let mut files = proof.visit(&path)?;
        let (owner, stack) = ownership::inventory_owner(candidate, &path)?;
        require(
            owner.phase == Phase::Idle
                && owner.boot.is_none()
                && owner.plan.as_ref().is_some_and(|id| hex(id, 64))
                && owner.execution.as_ref().is_some_and(|id| hex(id, 64))
                && !owner.services.is_empty(),
        )?;
        for volume in owner.retained_volumes(&path)? {
            require(files.remove(&volume))?;
        }
        require(
            files
                == BTreeSet::from([
                    "owner.json".into(),
                    "images.json".into(),
                    "operation.lock".into(),
                ]),
        )?;
        reclaim::selection(&path, &owner)?;
        let id = stack
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(changed)?;
        require(stacks.remove(id))?;
        proof.lock(&stack, ".stack.lock")?;
        proof.only(
            &stack,
            &["rootfs"],
            &[
                ".stack.lock",
                "console.log",
                "proxy-spec.json",
                "proxy.log",
                "vm-config.json",
            ],
        )?;
        // Neither an absent stack-state.json nor an empty stack ps excludes
        // an interrupted launch. Reject active and orphaned socket state too.
        let short = hack_vm_protocol::stack_sockets::directory(&stack).map_err(state::io)?;
        if short != stack {
            proof.missing(short)?;
        }
        owners.insert(name, owner);
    }
    require(stacks.is_empty())?;
    receipts::check(&mut proof, candidate, &owners)?;
    for worker in workers {
        require(!identity::executable_running(worker)?)?;
    }
    let after = root.symlink_metadata().map_err(state::io)?;
    require((after.dev(), after.ino()) == (meta.dev(), meta.ino()))?;
    proof.verify()
}

/// The manager supplies the VMM executable of every installed bundle using
/// this same native home. These paths are only used for process observation.
pub fn inspect_idle(home: &Path, reader: impl Read) -> Result<()> {
    let mut bytes = Vec::new();
    const LIMIT: u64 = 128 * 1024;
    reader
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(state::io)?;
    require(bytes.len() as u64 <= LIMIT)?;
    let workers: Vec<PathBuf> = serde_json::from_slice(&bytes).map_err(|_| changed())?;
    require(!workers.is_empty() && workers.len() <= 256)?;
    for worker in &workers {
        require(
            worker.file_name().is_some_and(|name| name == "hack-vmm")
                && worker.is_absolute()
                && worker.is_file()
                && worker.canonicalize().map_err(state::io)? == *worker,
        )?;
    }
    let this = std::env::current_exe()
        .map_err(state::io)?
        .with_file_name("hack-vmm");
    require(workers.contains(&this))?;
    idle(&Candidate::discover_installed(home)?, &workers)
}

#[cfg(test)]
mod tests;
