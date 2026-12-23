//! Repair permission-only findings on an existing untracked file.
//! The original descriptor is held through verification and chmod.
use super::*;
use crate::upgrade::{check::project::key, report::Status};
use std::{
    fs::{OpenOptions, Permissions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    time::{Duration, Instant},
};

fn eligible(run: &Session<'_>, target: &Target) -> Option<()> {
    let audit = key::inspect(
        &target.root,
        run.signal,
        Instant::now() + Duration::from_secs(8),
    );
    if audit.status != Status::Ok && audit.apply_fix != Some("env-key-permissions") {
        return None;
    }
    let candidates = key::candidates(&target.root, run.signal);
    if target.paths().is_empty()
        || target
            .paths()
            .iter()
            .any(|p| !candidates.iter().any(|(_, file)| file == p))
    {
        return None;
    }
    run.valid()
}

fn desired(run: &Session<'_>, path: &Path, resume: bool, finished: bool) -> Option<(Image, Image)> {
    let entry = original(run, path)?;
    let mut desired = entry.before.clone();
    let Image::File { mode, .. } = &mut desired else {
        return None;
    };
    if *mode & 0o077 == 0 {
        return None;
    }
    *mode &= !0o077;
    let current = state(path)?;
    if let Some(after) = &entry.after {
        if *after != desired || current != desired {
            return None;
        }
    } else if finished || current != entry.before && (!resume || current != desired) {
        return None;
    }
    Some((current, desired))
}

fn chmod(run: &Session<'_>, path: &Path, before: &Image, expected: &Image) -> Option<()> {
    let dir = parent(path)?;
    let name = name(path)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: getuid takes no arguments.
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { libc::getuid() }
        || !dir.names(&name, &meta)
    {
        return None;
    }
    let Image::File { mode, .. } = expected else {
        return None;
    };
    if &state(path)? != before
        || !snapshot::same(&meta, &file.metadata().ok()?)
        || !dir.names(&name, &meta)
    {
        return None;
    }
    available(run, &dir, path)?;
    file.set_permissions(Permissions::from_mode(*mode)).ok()?;
    file.sync_all().ok()?;
    available(run, &dir, path)?;
    (dir.names(&name, &meta) && &state(path)? == expected).then_some(())
}

pub(super) fn apply(run: &mut Session<'_>, target: &mut Target, resume: bool) -> Option<()> {
    eligible(run, target)?;
    let inputs = target
        .paths()
        .iter()
        .map(|p| desired(run, p, resume, target.status.finished()))
        .collect::<Option<Vec<_>>>()?;
    if target.status.finished() {
        return Some(());
    }
    let mut changed = false;
    for (path, (before, expected)) in target.paths().iter().zip(inputs) {
        let write = before != expected;
        if (write && chmod(run, path, &before, &expected).is_none())
            || run.record(&[(path.clone(), expected)]).is_none()
        {
            failed(
                target,
                "Permission repair could not be verified; no key was created, rotated, moved or untracked. Review this checkout before retrying.",
            );
            return Some(());
        }
        changed |= write;
    }
    target.outcome(
        if changed {
            State::Applied
        } else {
            State::Unchanged
        },
        None,
    );
    Some(())
}
