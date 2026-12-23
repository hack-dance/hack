//! Preserve customized files. Only move an owned integration if the
//! replacing plugin still qualifies and the snapshot can restore it.
use super::*;

fn remove(run: &Session<'_>, path: &Path, expected: &Image) -> Option<()> {
    let dir = parent(path)?;
    let source = name(path)?;
    let id = format!("agent-{}", process::uuid().ok()?);
    let dest = CString::new(id.as_str()).ok()?;
    let hold = &run.snapshot.dir;
    let file = dir.file(&source, libc::O_RDONLY).ok()?;
    let meta = file.metadata().ok()?;
    if &state(path)? != expected
        || !dir.names(&source, &meta)
        || !snapshot::same(&file.metadata().ok()?, &meta)
    {
        return None;
    }
    available(run, &dir, path)?;
    dir.move_exclusive(&source, hold, &dest).ok()?;
    if !hold.names(&dest, &meta) || state(&hold.path().join(id)).as_ref() != Some(expected) {
        let _ = hold.move_exclusive(&dest, &dir, &source);
        return None;
    }
    hold.sync().ok()?;
    dir.sync().ok()?;
    available(run, &dir, path)?;
    (state(path)? == Image::Absent).then_some(())
}

pub(super) fn apply(req: &Request<'_>, run: &mut Session<'_>, target: &mut Target) -> Option<()> {
    let prefix = format!("agent {}: ", target.root.display());
    let mut originals = Vec::new();
    for entry in &run.snapshot.manifest.entries {
        if !entry.label.starts_with(&prefix) {
            continue;
        }
        if !target.paths().contains(&entry.path) {
            return None;
        }
        let before = &original(run, &entry.path)?.before;
        let current = state(&entry.path)?;
        if let Some(after) = &entry.after {
            if *after != current {
                return None;
            }
        } else if target.status.finished() || current != Image::Absent && current != *before {
            return None;
        }
        originals.push((entry.path.clone(), current));
    }
    if target.status.finished() {
        return Some(());
    }
    let global = target.project.is_none();
    let cli = &req.cli.prefix;
    let where_to = if global {
        "--global"
    } else {
        "--path <checkout>"
    };
    let plan = agent::upgrade_files(&target.root, req.home, global);
    let message = |why: &str| {
        format!("Not changed: {why}. {cli} setup migrate {where_to} shows the details.")
    };
    if plan.iter().any(|file| file.blocked) {
        target.outcome(
            State::Refused,
            Some(message(
                "the hack plugin that replaces these files is not verified for a client",
            )),
        );
        return Some(());
    }
    let mut removed = false;
    for file in &plan {
        let (path, current) = originals.iter().find(|(p, _)| p == &file.path)?;
        let entry = original(run, path)?;
        if current != &entry.before || entry.label != format!("{prefix}{}", file.target) {
            return None;
        }
    }
    for file in &plan {
        let (path, current) = originals.iter_mut().find(|(p, _)| p == &file.path)?;
        let authorized = agent::upgrade_files(&target.root, req.home, global)
            .into_iter()
            .any(|f| f.path == file.path && !f.blocked);
        if !authorized || remove(run, path, current).is_none() {
            failed(
                target,
                &format!(
                    "Some files were not removed; {cli} setup migrate {where_to} shows them. Removed files are backed up in the manifest."
                ),
            );
            target.backup_manifest = Some(run.snapshot.path.clone());
            return Some(());
        }
        *current = Image::Absent;
        removed = true;
    }
    if run.record(&originals).is_none() {
        failed(target, &not_recorded(req));
    } else if removed {
        target.outcome(State::Applied, None);
    } else {
        target.outcome(State::Unchanged,Some(format!("No standalone Hack agent file to remove here; a stale AGENTS.md or CLAUDE.md section is refreshed by {cli} setup, not by apply.")));
    }
    if removed {
        target.backup_manifest = Some(run.snapshot.path.clone())
    }
    Some(())
}
