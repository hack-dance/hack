use super::*;
use crate::config;
use std::{io::Write, os::unix::fs::PermissionsExt};

fn writable(path: &Path, mode: u32) -> bool {
    if mode & 0o222 == 0 {
        return false;
    }
    let Ok(path) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: path is a live, NUL-terminated string. Check the file
    // again immediately before publication.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

fn merged(run: &Session<'_>, entry: &Entry) -> Option<(String, u32)> {
    match &entry.before {
        Image::Absent => Some((config::managed_ignore(None)?, 0o644)),
        Image::File { mode, .. } => {
            let bytes = run.snapshot.blob(&entry.before)?;
            Some((
                config::managed_ignore(Some(std::str::from_utf8(&bytes).ok()?))?,
                mode & 0o777,
            ))
        }
    }
}

fn publish(run: &Session<'_>, path: &Path, before: &Image, text: &str, mode: u32) -> Option<()> {
    let dir = parent(path)?;
    let stage = &run.snapshot.dir;
    let id = format!("ignore-{}", process::uuid().ok()?);
    let holding = CString::new(id.as_str()).ok()?;
    let mut file = stage
        .file(&holding, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
        .ok()?;
    file.write_all(text.as_bytes()).ok()?;
    file.set_permissions(fs::Permissions::from_mode(mode))
        .ok()?;
    file.sync_all().ok()?;
    let written = file.metadata().ok()?;
    let output = Image::file(text.as_bytes(), mode);
    let staged = stage.path().join(id);
    if &state(path)? != before || state(&staged)? != output || !stage.names(&holding, &written) {
        return None;
    }
    available(run, &dir, path)?;
    let target = c".gitignore";
    if *before == Image::Absent {
        stage.move_exclusive(&holding, &dir, target).ok()?;
    } else {
        stage.exchange(&holding, &dir, target).ok()?;
        // A non-cooperating writer may have replaced the old file at
        // publication. Never discard its inode or adopt it in the journal.
        if state(&staged).as_ref() != Some(before) {
            if dir.names(target, &written) && state(path) == Some(output.clone()) {
                let _ = stage.exchange(&holding, &dir, target);
            }
            return None;
        }
    }
    dir.sync().ok()?;
    stage.sync().ok()?;
    available(run, &dir, path)?;
    (dir.names(target, &written) && state(path)? == output).then_some(())
}

pub(super) fn apply(
    req: &Request<'_>,
    run: &mut Session<'_>,
    target: &mut Target,
    resume: bool,
) -> Option<()> {
    let path = target.dir.as_ref()?.join(".gitignore");
    if target.paths() != std::slice::from_ref(&path) {
        return None;
    }
    let entry = original(run, &path)?;
    let current = state(&path)?;
    let (text, mode) = merged(run, entry)?;
    let expected = Image::file(text.as_bytes(), mode);
    let interrupted = resume && entry.after.is_none() && current == expected;
    if current != *entry.after.as_ref().unwrap_or(&entry.before) && !interrupted {
        return None;
    }
    if target.status.finished() {
        return (current == expected && entry.after.as_ref() == Some(&current)).then_some(());
    }
    let readonly = current != Image::Absent && current != expected && !writable(&path, mode);
    let changed = current != expected && !readonly;
    if changed && publish(run, &path, &current, &text, mode).is_none() {
        failed(
            target,
            "The target changed outside this run; its after state was not adopted.",
        );
        return Some(());
    }
    let output = if readonly { current } else { expected };
    if run.record(&[(path, output)]).is_none() {
        failed(target, &not_recorded(req));
    } else if readonly {
        target.outcome(State::Refused,Some("Not changed: .hack/.gitignore is read-only; make it writable or update it yourself.".into()));
    } else {
        target.outcome(
            if changed {
                State::Applied
            } else {
                State::Unchanged
            },
            None,
        )
    }
    Some(())
}
