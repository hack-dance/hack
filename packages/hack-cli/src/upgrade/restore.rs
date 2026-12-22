//! Crash-recoverable rollback. Preserve an open writer's inode, stage
//! privately on the same filesystem, and never publish over a late edit.
mod messages;
use super::{
    manifest::{self, Entry, Image},
    snapshot::{self, Snapshot, inspect},
};
use crate::{output, process::uuid, saved::Directory};
use messages::*;
use std::{
    ffi::CString,
    fs::{self, File, Permissions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub(super) struct Outcome {
    pub status: &'static str,
    pub message: Option<&'static str>,
    pub kept: Option<PathBuf>,
}

impl Outcome {
    pub fn done(&self) -> bool {
        matches!(self.status, "already-restored" | "restored" | "moved-aside")
    }
    fn new(status: &'static str, message: Option<&'static str>, kept: Option<PathBuf>) -> Self {
        Self {
            status,
            message,
            kept,
        }
    }
    fn conflict(message: &'static str) -> Self {
        Self::new("conflict", Some(message), None)
    }
    fn error(message: &'static str) -> Self {
        Self::new("error", Some(message), None)
    }
}

fn part(path: &Path) -> Option<CString> {
    CString::new(path.file_name()?.to_str()?).ok()
}

fn prefix(path: &Path) -> Option<String> {
    Some(format!(
        "{}-",
        &manifest::hash(path.to_str()?.as_bytes())[..16]
    ))
}

fn suffix(path: &Path) -> Option<String> {
    Some(format!(
        "{}-{}-{}",
        output::now().replace(['-', ':'], ""),
        &uuid().ok()?[..8],
        path.file_name()?.to_str()?
    ))
}

fn displaced(snapshot: &Snapshot, path: &Path) -> Option<(Directory, Vec<PathBuf>)> {
    let dir = Directory::hold(&snapshot.dir.path().join("displaced"), true)?;
    let key = prefix(path)?;
    let end = format!("-{}", path.file_name()?.to_str()?);
    let mut files = Vec::new();
    for item in fs::read_dir(dir.path()).ok()? {
        let file = item.ok()?;
        if file
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with(&key) && s.ends_with(&end))
        {
            files.push(file.path())
        }
    }
    files.sort();
    dir.check()?;
    Some((dir, files))
}

// Remove the path key only after the target is back in its recorded
// state. Retain every displaced inode, including older interrupted moves.
fn settle(snapshot: &Snapshot, path: &Path, out: &mut Outcome) {
    let Some((dir, files)) = displaced(snapshot, path) else {
        return;
    };
    let mut newest = None;
    for file in files {
        let Some(source) = part(&file) else { continue };
        let Some(raw) = file.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        for name in [raw.get(17..).map(str::to_owned), suffix(path)]
            .into_iter()
            .flatten()
        {
            let Ok(target) = CString::new(name.as_str()) else {
                continue;
            };
            if dir.move_exclusive(&source, &dir, &target).is_err() {
                continue;
            }
            let to = dir.path().join(name);
            if out.kept.as_ref() == Some(&file) {
                out.kept = Some(to.clone())
            }
            newest = Some(to);
            break;
        }
    }
    let _ = dir.sync();
    if out.kept.is_none() {
        out.kept = newest
    }
}

fn start(
    snapshot: &Snapshot,
    entry: &Entry,
    overwrite: bool,
) -> Result<(Image, Option<PathBuf>), Outcome> {
    let (current, _) = inspect(&entry.path).map_err(|reason| match reason {
        "unreadable" | "too-large" => Outcome::error(ERROR),
        _ => Outcome::new("not-a-file", Some(NOT_A_FILE), None),
    })?;
    if current == entry.before {
        return Err(Outcome::new("already-restored", None, None));
    }
    if entry.after.as_ref() == Some(&current) {
        return Ok((current, None));
    }
    if current == Image::Absent
        && let Some(file) = displaced(snapshot, &entry.path).and_then(|(_, mut files)| files.pop())
    {
        let matches = entry
            .after
            .as_ref()
            .is_some_and(|after| inspect(&file).is_ok_and(|(image, _)| &image == after));
        if overwrite || matches {
            return Ok((current, Some(file)));
        }
        return Err(Outcome::new(
            "conflict",
            Some(INTERRUPTED_ASIDE),
            Some(file),
        ));
    }
    if overwrite {
        return Ok((current, None));
    }
    Err(Outcome::conflict(if entry.after.is_none() {
        NO_AFTER
    } else {
        CONFLICT
    }))
}

struct Work {
    parent: Directory,
    staging: Directory,
    displaced: Directory,
    name: CString,
}

impl Work {
    fn prepare(snapshot: &Snapshot, path: &Path) -> Result<Self, Outcome> {
        if snapshot::git_environment() {
            return Err(Outcome::error(GIT_ENVIRONMENT));
        }
        let bad = || Outcome::error(NO_WORK_DIR);
        if snapshot::inside_git(snapshot.dir.path()) || path.starts_with(snapshot.dir.path()) {
            return Err(bad());
        }
        let staging = snapshot.dir.private_child("staging").ok_or_else(bad)?;
        let displaced = snapshot.dir.private_child("displaced").ok_or_else(bad)?;
        let parent = path.parent().ok_or_else(bad)?;
        snapshot::mkdir(parent).map_err(|_| bad())?;
        let parent = parent.canonicalize().map_err(|_| bad())?;
        if parent.starts_with(snapshot.dir.path()) {
            return Err(bad());
        }
        if staging.path().metadata().map_err(|_| bad())?.dev()
            != parent.metadata().map_err(|_| bad())?.dev()
        {
            return Err(Outcome::error(CROSS_FILESYSTEM));
        }
        Ok(Self {
            parent: Directory::hold(&parent, false).ok_or_else(bad)?,
            name: part(path).ok_or_else(bad)?,
            staging,
            displaced,
        })
    }

    fn put_back(&self, path: &Path) -> bool {
        part(path).is_some_and(|name| {
            self.displaced
                .move_exclusive(&name, &self.parent, &self.name)
                .is_ok()
        })
    }

    fn displace(&self, path: &Path, current: &Image) -> Result<Option<PathBuf>, Outcome> {
        let bad = || Outcome::error(ERROR);
        let kept = self.displaced.path().join(format!(
            "{}{}",
            prefix(path).ok_or_else(bad)?,
            suffix(path).ok_or_else(bad)?
        ));
        let aside = part(&kept).ok_or_else(bad)?;
        if path.parent().and_then(|p| p.canonicalize().ok()).as_deref() != Some(self.parent.path())
        {
            return Err(bad());
        }
        if current == &Image::Absent {
            return match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                _ => Err(Outcome::conflict(CONFLICT)),
            };
        }
        match self
            .parent
            .move_exclusive(&self.name, &self.displaced, &aside)
        {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Outcome::conflict(CONFLICT));
            }
            Err(_) => return Err(bad()),
        }
        if !kept.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(Outcome::new("not-a-file", Some(NON_FILE_ASIDE), Some(kept)));
        }
        if !inspect(&kept).is_ok_and(|(m, _)| &m == current) {
            if self.put_back(&kept) {
                return Err(Outcome::conflict(CONFLICT));
            }
            return Err(Outcome::new("conflict", Some(STRANDED_AT), Some(kept)));
        }
        if self
            .displaced
            .sync()
            .and_then(|()| self.parent.sync())
            .is_err()
        {
            return Err(Outcome::new("error", Some(NOT_PUBLISHED), Some(kept)));
        }
        Ok(Some(kept))
    }

    fn publish(&self, path: &Path, stage: Option<&Stage<'_>>, kept: Option<PathBuf>) -> Outcome {
        let Some(stage) = stage else {
            if !path
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                return Outcome::new("conflict", Some(REOCCUPIED), kept);
            }
            return Outcome::new(
                if kept.is_some() {
                    "moved-aside"
                } else {
                    "already-restored"
                },
                None,
                kept,
            );
        };
        let result = stage.file.metadata().and_then(|m| {
            self.staging
                .link_exclusive(&stage.name, &self.parent, &self.name, &m)
        });
        match result {
            Ok(()) => Outcome::new("restored", None, kept),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Outcome::new("conflict", Some(CONFLICT), kept)
            }
            Err(_) if kept.as_deref().is_some_and(|k| self.put_back(k)) => {
                Outcome::error(PUT_BACK_UNRESTORED)
            }
            Err(_) => Outcome::new("error", Some(NOT_PUBLISHED), kept),
        }
    }
}

struct Stage<'a> {
    dir: &'a Directory,
    name: CString,
    file: File,
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        if self
            .file
            .metadata()
            .is_ok_and(|m| self.dir.names(&self.name, &m))
        {
            self.dir.unlink(&self.name)
        }
    }
}

impl<'a> Stage<'a> {
    fn write(dir: &'a Directory, bytes: &[u8], mode: u32) -> io::Result<Self> {
        let name = CString::new(format!("restore-{}", uuid()?))?;
        let file = dir.file(&name, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)?;
        let mut stage = Self { dir, name, file };
        stage.file.write_all(bytes)?;
        stage.file.set_permissions(Permissions::from_mode(mode))?;
        stage.file.sync_all()?;
        let meta = stage.file.metadata()?;
        if meta.mode() & 0o7777 != mode {
            return Err(io::Error::other("Mode changed"));
        }
        let probe = CString::new(format!("probe-{}", uuid()?))?;
        dir.link_exclusive(&stage.name, dir, &probe, &meta)?;
        if !dir.names(&probe, &meta) {
            return Err(io::Error::other("Probe changed"));
        }
        dir.unlink(&probe);
        Ok(stage)
    }
}

fn restore(
    snapshot: &Snapshot,
    entry: &Entry,
    overwrite: bool,
    valid: &impl Fn() -> bool,
) -> Result<Outcome, Outcome> {
    let (current, resumed) = start(snapshot, entry, overwrite)?;
    let work = Work::prepare(snapshot, &entry.path)?;
    let stage = match &entry.before {
        Image::Absent => None,
        Image::File { mode, .. } => {
            let bytes = snapshot
                .blob(&entry.before)
                .ok_or_else(|| Outcome::new("backup-damaged", Some(DAMAGED), None))?;
            Some(
                Stage::write(&work.staging, &bytes, *mode)
                    .map_err(|_| Outcome::error(NO_HARD_LINKS))?,
            )
        }
    };
    if !valid() {
        return Err(Outcome::error(ERROR));
    }
    let stage_valid = || {
        stage.as_ref().is_none_or(|stage| {
            let bytes = stage.name.to_bytes();
            let Ok(name) = std::str::from_utf8(bytes) else {
                return false;
            };
            inspect(&work.staging.path().join(name)).is_ok_and(|(s, _)| s == entry.before)
        })
    };
    if !stage_valid() {
        return Err(Outcome::error(ERROR));
    }
    let kept = work.displace(&entry.path, &current)?.or(resumed);
    if !valid() || !stage_valid() {
        return Err(Outcome::new("error", Some(NOT_PUBLISHED), kept));
    }
    let out = work.publish(&entry.path, stage.as_ref(), kept);
    drop(stage);
    if out.done()
        && (work.parent.sync().is_err()
            || !inspect(&entry.path).is_ok_and(|(state, _)| state == entry.before))
    {
        return Err(Outcome::new("conflict", Some(CONFLICT), out.kept));
    }
    Ok(out)
}

pub(super) fn entry(
    snapshot: &Snapshot,
    entry: &Entry,
    overwrite: bool,
    valid: impl Fn() -> bool,
) -> Outcome {
    if !valid() {
        return Outcome::error(ERROR);
    }
    let mut out = restore(snapshot, entry, overwrite, &valid).unwrap_or_else(|e| e);
    if out.done() && valid() {
        settle(snapshot, &entry.path, &mut out)
    }
    if let Some(path) = &out.kept
        && let Ok(name) = path.strip_prefix(snapshot.dir.path())
        && let Some(parent) = snapshot.path.parent()
    {
        out.kept = Some(parent.join(name));
    }
    out
}

#[cfg(test)]
mod tests;
