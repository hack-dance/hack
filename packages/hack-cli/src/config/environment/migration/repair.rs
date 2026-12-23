//! An implicit save preserves Compose. An explicit repair may extend the
//! original snapshot only if every source was already covered and each
//! legacy binding still reaches the same scopes.
use super::*;
use journal::{FileState, Journal, Kind};
use plan::Plan;
use snapshot::Snapshot;
use storage::Lock;

pub(super) fn pending(j: &Journal) -> bool {
    j.state == State::Complete && j.compose_repair.as_deref() == Some("deferred")
}

fn unchanged(j: &Journal) -> Outcome<()> {
    let dir = &j.project.project_dir;
    for source in &j.sources {
        let path = &source.path;
        if journal::edit_path(dir, path) && path.extension().is_some_and(|ext| ext == "yaml") {
            continue;
        }
        let current = FileState::read(path)?;
        let expected = match j.edit(path) {
            Some(e) if e.committed || current != e.before => &e.after,
            _ => j.revision(path).ok_or_else(refuse)?,
        };
        if !rollback::matches(&current, expected) {
            return Err(j.changed(path)?);
        }
    }
    Ok(())
}

pub(super) fn prepare(ctx: &Context, j: &Journal) -> Outcome<Plan> {
    j.scope(ctx)?;
    if !j.declared() || !pending(j) || j.writes.iter().any(|w| !w.done || w.kind == Kind::Compose) {
        return Err(refuse());
    }
    unchanged(j)?;
    let plan = Plan::prepare(ctx, true)?;
    if plan.writes.iter().any(|w| w.kind != Kind::Compose)
        || plan
            .sources
            .keys()
            .any(|p| !j.sources.iter().any(|s| s.path == *p))
        || plan.overlay_names != j.overlay_names
        || plan.store != j.store
    {
        return Err(refuse());
    }
    unchanged(j)?;
    Ok(plan)
}

pub(super) fn preview(ctx: &Context, j: &Journal, machine: bool) -> Outcome<io::Result<ExitCode>> {
    let mut files = vec![];
    let (status, compose_repair) = match prepare(ctx, j) {
        Ok(plan) if !plan.writes.is_empty() => {
            for item in &plan.writes {
                files.push(ctx.file(&item.before.path, item.before.action(), &item.keys))
            }
            for path in &plan.removable {
                files.push(ctx.file(path, "removable", &[]))
            }
            ("ready", None)
        }
        Ok(_) => {
            for path in &j.removable {
                files.push(ctx.file(path, "removable", &[]))
            }
            ("complete", None)
        }
        Err(_) => ("recovery_required", Some("unavailable")),
    };
    if let Some(exit) = bundle::interrupted(ctx.signal) {
        return Ok(Ok(exit));
    }
    Ok(emit(
        machine,
        Preview {
            version: 1,
            project: &ctx.project,
            status,
            files,
            compose_repair,
            journal_path: &ctx.journal_path,
            manifest_path: Some(&j.manifest_path),
            action: "preview",
            dry_run: true,
        },
    ))
}

pub(super) fn extend(lock: &Lock, j: &mut Journal, consent: bool) -> Outcome<()> {
    j.current(lock)?;
    let plan = prepare(lock.ctx, j)?;
    if plan.writes.is_empty() {
        return j.save(lock, |next| next.compose_repair = Some("complete".into()));
    }
    if !consent && plan.writes.iter().any(|w| lock.ctx.tracked(&w.before.path)) {
        return Err(Failure::Closed(CONSENT));
    }
    Snapshot::load(lock, j)?;
    let writes = payloads::stage(lock, &plan)?;
    if plan != prepare(lock.ctx, j)? {
        return Err(refuse());
    }
    let mut sources: Vec<_> = plan.sources.values().cloned().collect();
    sources.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
    j.save(lock, |next| {
        next.state = State::Applying;
        next.writes.extend(writes);
        next.removable = plan.removable;
        next.compose_repair = Some("applying".to_owned());
        next.compose_repair_sources = Some(sources);
        next.validated = None;
    })
}

pub(super) fn recover(lock: &Lock, j: &Journal, snapshot: &Snapshot) -> Outcome<()> {
    let Some((last, prior)) = j.writes.split_last() else {
        return Err(refuse());
    };
    if last.kind != Kind::Compose
        || prior.iter().any(|w| !w.done)
        || j.compose_repair.as_deref() != Some("applying")
    {
        return Err(refuse());
    }
    j.sources_match(lock)?;
    // Never regenerate a target already renamed across a crash boundary.
    if FileState::read(&last.after.path)? == last.after {
        contract::delivery::check(lock.ctx, j, snapshot)?;
    } else {
        let plan = Plan::prepare(lock.ctx, true)?;
        let [item] = plan.writes.as_slice() else {
            return Err(refuse());
        };
        if item.kind != Kind::Compose
            || item.before != last.before
            || plan.removable != j.removable
            || FileState::from_text(&item.before.path, &item.text, item.mode) != last.after
        {
            return Err(refuse());
        }
    }
    j.sources_match(lock)
}
