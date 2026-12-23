//! Private, descriptor-relative journal, snapshot and payload storage.
//! Nothing in a checkout can serve as the recovery directory.
use super::*;
use crate::{
    registry_lock::{Claim, wait},
    saved,
};
use std::{
    ffi::{CStr, CString},
    io::Read,
    os::unix::fs::MetadataExt,
    time::Duration,
};

pub(super) const LIMIT: usize = 32 * 1024 * 1024;
pub(super) const WAIT: Duration = Duration::from_secs(10);
const OUTSIDE: &str = "Env migration requires private journal and snapshot storage outside Git working trees. Choose a HACK_HOME outside your repositories; preview remains read-only.";

pub(super) fn outside(ctx: &Context, path: &Path) -> Outcome<()> {
    if !path.is_absolute()
        || path.starts_with(&ctx.project.project_root)
        || path
            .ancestors()
            .skip(1)
            .any(|p| !inputs::absent(&p.join(".git")))
    {
        return Err(Failure::Closed(OUTSIDE));
    }
    if settings::absolute(path).as_deref() != Some(path) {
        return Err(refuse());
    }
    Ok(())
}

pub(super) fn component(path: &Path) -> Outcome<CString> {
    CString::new(
        path.file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(refuse)?,
    )
    .map_err(|_| refuse())
}

pub(super) fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn home(path: &Path) -> Option<Directory> {
    let existing = path.ancestors().find(|v| !inputs::absent(v))?;
    let mut dir = Directory::hold(existing, false)?;
    for part in path.strip_prefix(existing).ok()?.iter() {
        dir = dir.private_child(part.to_str()?)?;
    }
    Some(dir)
}

pub(super) struct Lock<'a> {
    pub ctx: &'a Context<'a>,
    pub home: &'a Directory,
    pub project: &'a Directory,
    pub slot: &'a Directory,
    pub claim: &'a Claim<'a>,
}

impl Lock<'_> {
    pub fn check(&self) -> Outcome<()> {
        outside(self.ctx, &self.ctx.journal_path)?;
        if !self.ctx.selected.unchanged() || bundle::interrupted(self.ctx.signal).is_some() {
            return Err(refuse());
        }
        self.project
            .check()
            .and_then(|()| self.home.check())
            .and_then(|()| self.slot.check())
            .and_then(|()| self.claim.owns())
            .ok_or_else(refuse)
    }
}

pub(super) fn locked<T>(ctx: &Context, run: impl FnOnce(&Lock) -> Outcome<T>) -> Outcome<T> {
    outside(ctx, &ctx.journal_path)?;
    let project = Directory::hold(&ctx.project.project_dir, false).ok_or_else(refuse)?;
    let home = home(&ctx.home).ok_or_else(refuse)?;
    let parent = home.private_child("env-migrations").ok_or_else(refuse)?;
    let name = ctx
        .journal_path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .ok_or_else(refuse)?;
    let slot = parent.private_child(name).ok_or_else(refuse)?;
    let claim =
        wait::acquire(&slot, c"journal.json.lock", ctx.signal, WAIT).map_err(|_| refuse())?;
    let lock = Lock {
        ctx,
        home: &home,
        project: &project,
        slot: &slot,
        claim: &claim,
    };
    lock.check()?;
    // Acquiring a lock can recover an abandoned owner. Once inside this
    // boundary an error must never replay the request in a second CLI.
    run(&lock).map_err(|e| {
        if matches!(e, Failure::Transfer) {
            refuse()
        } else {
            e
        }
    })
}

pub(super) fn write(dir: &Directory, name: &CStr, bytes: &[u8]) -> Outcome<()> {
    if bytes.len() > LIMIT {
        return Err(refuse());
    }
    dir.publish_secret(name, bytes, true, || Ok(()))
        .and_then(|()| dir.sync())
        .map_err(|_| refuse())
}

/// The original may be empty. Record::read intentionally rejects an
/// empty metadata record, so blobs require their own bounded read.
pub(super) fn blob(
    dir: &Directory,
    name: &CStr,
    hash: &str,
    size: usize,
) -> Outcome<Zeroizing<Vec<u8>>> {
    if size > LIMIT {
        return Err(refuse());
    }
    dir.check().ok_or_else(refuse)?;
    let file = dir.file(name, libc::O_RDONLY).map_err(|_| refuse())?;
    let before = file.metadata().map_err(|_| refuse())?;
    if before.mode() & 0o7777 != 0o600 || before.len() != size as u64 {
        return Err(refuse());
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(size));
    (&file)
        .take(size as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| refuse())?;
    if bytes.len() != size
        || digest(&bytes) != hash
        || !dir.names(name, &before)
        || file.metadata().map(|m| inputs::identity(&m)).ok() != Some(inputs::identity(&before))
    {
        return Err(refuse());
    }
    dir.check().ok_or_else(refuse)?;
    Ok(bytes)
}

/// Publish an initial document exclusively. For a revision, bind the
/// replacement to the exact previous contents and inode until rename.
pub(super) fn metadata<T: Serialize + for<'de> Deserialize<'de> + PartialEq>(
    dir: &Directory,
    name: &CStr,
    before: Option<&T>,
    next: &T,
    limit: usize,
) -> Outcome<()> {
    let path = dir.path().join(name.to_str().map_err(|_| refuse())?);
    let data = serde_json::to_vec(next).map_err(|_| refuse())?;
    if data.len() > limit {
        return Err(refuse());
    }
    if let Some(previous) = before {
        let record = saved::Record::read(&path, limit).ok_or_else(refuse)?;
        if serde_json::from_slice::<T>(record.contents()).ok().as_ref() != Some(previous) {
            return Err(refuse());
        }
        dir.publish_secret(name, &data, false, || {
            record.unchanged().ok_or_else(invalid)
        })
        .and_then(|()| dir.sync())
        .map_err(|_| refuse())?;
    } else {
        write(dir, name, &data)?
    }
    if saved::private_bytes(&path, limit).as_deref() != Some(&data) {
        return Err(refuse());
    }
    Ok(())
}
