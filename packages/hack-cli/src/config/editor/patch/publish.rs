//! One checkout, one revision check across the request and one publication
//! per changed layer. Never re-dispatch a request once publication starts.
use super::*;
use crate::{inputs::update::Update, registry_lock::wait, saved::Directory};
use environment::migration::implicit;
use std::{ffi::CString, time::Duration};

fn changed(ids: &[String]) -> io::Result<ExitCode> {
    output::with_detail(true, CONFLICT, CHANGED, json!({"changed":ids}))
}

pub(super) fn save(
    saved: &Snapshot,
    plan: &mut Assessment<'_>,
    patch: &Patch,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let Some(migration) = plan.migration.take() else {
        return write(saved, plan, patch, cmd, signal, vec![], None);
    };
    let mut files = vec![];
    let report = |paths: &[PathBuf]| {
        let mut ids = Vec::new();
        let hidden = Snapshot::project_value(&saved.layers[0])
            .map(|v| protected_overlays(&v))
            .unwrap_or_default();
        for path in paths {
            let id = if let Some(layer) = saved.layers.iter().find(|l| l.file == *path) {
                layer.id.clone()
            } else {
                let Some(name) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_prefix("hack.env."))
                    .and_then(|n| n.strip_suffix(".yaml"))
                else {
                    continue;
                };
                let (prefix, overlay) = name
                    .strip_suffix(".local")
                    .map_or(("3", name), |n| ("5", n));
                let overlay = if hidden.contains(overlay) {
                    "[redacted]"
                } else {
                    public(overlay)
                };
                format!("{prefix}:{overlay}")
            };
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    };
    let result = migration.publish(
        &saved.project,
        signal,
        &mut files,
        || saved.current(cmd, signal),
        |edits, files| {
            let ids = report(files);
            let Some(current) = migrated(saved, &migration, cmd, signal) else {
                return changed(&ids);
            };
            if let Some(writer) = plan.writer.as_mut()
                && writer.migrated(&current.project.root, signal).is_none()
            {
                return changed(&ids);
            }
            write(&current, plan, patch, cmd, signal, ids, Some(edits))
        },
    );
    result.unwrap_or_else(|| changed(&report(&files)))
}

fn migrated(
    saved: &Snapshot,
    migration: &implicit::Preview,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> Option<Snapshot> {
    let legacy::Family::Compose(project) = selected(cmd, signal)? else {
        return None;
    };
    if project != saved.project || !saved.project.unchanged() {
        return None;
    }
    for layer in &saved.layers {
        if let Some(text) = migration.output(&layer.file) {
            if inputs::document(&layer.file)?? != text {
                return None;
            }
        } else {
            layer.current(&project.root)?;
        }
    }
    Snapshot::capture(cmd, project, signal)
}
fn write(
    saved: &Snapshot,
    plan: &mut Assessment<'_>,
    patch: &Patch,
    cmd: &Invocation,
    signal: &AtomicUsize,
    mut ids: Vec<String>,
    mut edits: Option<&mut implicit::Edits<'_>>,
) -> io::Result<ExitCode> {
    let mut published = BTreeSet::new();

    let Some(next) = &plan.projected else {
        return changed(&ids);
    };
    let mut jobs = plan
        .files
        .values()
        .filter(|f| f.text.as_deref().map(String::as_str) != f.before())
        .collect::<Vec<_>>();
    jobs.sort_by_key(|f| f.layer.kind == "env");
    if !jobs.is_empty() {
        let dir = &saved.project.dir;
        let Some(root) = Directory::hold(dir, false) else {
            return changed(&ids);
        };
        if saved.current(cmd, signal).is_none() || root.ensure_child(c".internal").is_err() {
            return changed(&ids);
        }
        let Some(internal) = Directory::hold(&dir.join(".internal"), false) else {
            return changed(&ids);
        };
        let Some(locks) = jobs
            .iter()
            .map(|f| {
                let name = f.layer.file.file_name()?.to_str()?;
                CString::new(format!("{name}.lock")).ok()
            })
            .collect::<Option<BTreeSet<_>>>()
        else {
            return changed(&ids);
        };
        let mut claims = vec![];
        for name in &locks {
            let Ok(claim) = wait::acquire(&internal, name, signal, Duration::from_secs(10)) else {
                return changed(&ids);
            };
            claims.push(claim);
        }
        let Some(updates) = jobs
            .iter()
            .map(|f| Update::read(&f.layer.file).filter(|file| file.previous() == f.before()))
            .collect::<Option<Vec<_>>>()
        else {
            return changed(&ids);
        };
        let valid = || {
            if let Some(edits) = edits.as_deref() {
                edits.current()?;
            }
            root.check()?;
            internal.check()?;
            for claim in &claims {
                claim.owns()?;
            }
            saved.current(cmd, signal)
        };
        if valid().is_none() {
            return changed(&ids);
        }
        if let Some(writer) = &mut plan.writer
            && writer
                .activate(&saved.project.root, signal, valid)
                .is_none()
        {
            return changed(&ids);
        }
        let mut actual = IndexMap::new();
        for file in &jobs {
            let body = if file.env.iter().any(batch::Change::encrypts) {
                file.batch(next.primary.is_some())
                    .render(plan.writer.as_ref())
                    .flatten()
            } else {
                file.text.clone()
            };
            let Some(text) = body.filter(|s| s.len() <= LIMIT) else {
                return changed(&ids);
            };
            actual.insert(file.layer.id.as_str(), text);
        }
        let mut repair = false;
        for file in jobs.iter().filter(|f| f.layer.owner == "local") {
            let root = &saved.project.root;
            repair |= file.env.iter().any(|c| c.value.is_some())
                || worktree::repository(root, signal).is_some_and(|repo| repo.is_some())
                    && worktree::ignored(root, &file.layer.file, signal) != Some(true);
        }
        if repair {
            let Some(ignore) = Update::read(&dir.join(".gitignore")) else {
                return changed(&ids);
            };
            let Some(text) = batch::ignore(ignore.previous()) else {
                return changed(&ids);
            };
            if ignore.publish_local(&text, signal, valid).is_err() {
                return changed(&ids);
            }
        }
        for (file, update) in jobs.iter().zip(&updates) {
            let Some(text) = actual.get(file.layer.id.as_str()) else {
                return changed(&ids);
            };
            if let Some(edits) = edits.as_deref_mut()
                && edits
                    .intent(&file.layer.file, text, file.layer.owner == "local")
                    .is_none()
            {
                return changed(&ids);
            }
            let check = || {
                if let Some(edits) = edits.as_deref() {
                    edits.current()?;
                }
                root.check()?;
                internal.check()?;
                for claim in &claims {
                    claim.owns()?;
                }
                if published.is_empty() {
                    saved.current(cmd, signal)?;
                }
                let legacy::Family::Compose(current) = selected(cmd, signal)? else {
                    return None;
                };
                if current != saved.project || !current.unchanged() {
                    return None;
                }
                if let Some(writer) = &plan.writer {
                    writer.check(&current.root, signal)?;
                }
                if file.layer.owner == "local" {
                    worktree::untracked(&current.root, &file.layer.file, signal)?;
                    if worktree::repository(&current.root, signal)?.is_some()
                        && !worktree::ignored(&current.root, &file.layer.file, signal)?
                    {
                        return None;
                    }
                }
                let home = settings::activated_cli_home()
                    .ok()?
                    .or_else(settings::home)?;
                for project in std::iter::once(&current.root)
                    .chain(saved.primary.iter())
                    .chain(next.primary.iter())
                {
                    environment::clear_journal(&home, project)?;
                }
                for layer in saved.layers.iter().chain(&next.layers) {
                    if published.contains(layer.id.as_str()) {
                        let text = actual.get(layer.id.as_str())?.as_str();
                        if inputs::document(&layer.file)?? != text {
                            return None;
                        }
                    } else if let Some(original) =
                        saved.layers.iter().find(|l| l.file == layer.file)
                    {
                        original.current(&current.root)?;
                    } else {
                        layer.current(&current.root)?;
                    }
                }
                if overlay_conflict(saved, next, None)?.is_some() {
                    return None;
                }
                Some(())
            };
            let result = if file.layer.owner == "local" {
                update.publish_local(text, signal, check)
            } else {
                update.publish(text, signal, check)
            };
            match result {
                Ok(true) => {
                    published.insert(file.layer.id.as_str());
                    if !ids.contains(&file.layer.id) {
                        ids.push(file.layer.id.clone())
                    }
                    if let Some(edits) = edits.as_deref_mut()
                        && edits.commit(&file.layer.file).is_none()
                    {
                        return changed(&ids);
                    }
                }
                Ok(false) => {}
                Err(error) if error.kind() == io::ErrorKind::InvalidData => return changed(&ids),
                Err(_) => {
                    return output::with_detail(
                        true,
                        INVALID,
                        "Could not write the selected config layer.",
                        json!({"changed":ids}),
                    );
                }
            }
        }
    } else if saved.current(cmd, signal).is_none() {
        return changed(&ids);
    }
    let restart = ids.iter().any(|s| s == "2")
        || ids.iter().any(|s| s == "1")
            && patch.changes.iter().any(|c| {
                c.layer == "1"
                    && !matches!(&c.edit,Edit::Project{path,..} if path.starts_with("env."))
            });
    output::result(json!({"schema":SCHEMA,"changed":ids,"restart_offered":restart}))
        .map(|()| ExitCode::SUCCESS)
}
