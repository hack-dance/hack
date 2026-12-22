//! The command that starts a migration owns the rest of the request.
//! User input is consumed after preflight. Never dispatch it a second time.
use super::super::{Selection, mutate};
use super::*;
use journal::{Journal, Kind};
use plan::Plan;

type Reply = io::Result<ExitCode>;

fn messages(plan: &Plan, root: &Path) -> Outcome<Vec<String>> {
    let relative = |p: &Path| {
        p.strip_prefix(root)
            .ok()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .ok_or_else(refuse)
    };
    let paths = plan
        .writes
        .iter()
        .map(|w| relative(&w.before.path))
        .collect::<Outcome<Vec<_>>>()?;
    let mut lines = vec![format!(
        "Migrated legacy env config to {}",
        paths.join(", ")
    )];
    for w in &plan.writes {
        if w.kind == Kind::LocalLayer {
            let path = relative(&w.before.path)?;
            lines.extend(
                w.keys
                    .iter()
                    .map(|key| format!("Moved {key} to {path} (values omitted).")),
            );
        }
    }
    lines.push("Legacy env files were kept. After validating the project, preview the separate cleanup step with hack env migrate --cleanup.".into());
    lines.extend(plan.retained.iter().cloned());
    Ok(lines)
}

fn apply(
    current: impl Fn() -> bool,
    selected: &Selection,
    ctx: &Context,
    plan: &Plan,
    previous: &Option<Journal>,
) -> Outcome<()> {
    let verify = || {
        if !current() || mutate::modern(selected) != Some(false) {
            return Err(refuse());
        }
        plan.recheck(ctx, false)?;
        if plan.writes.iter().any(|w| ctx.tracked(&w.before.path)) {
            return Err(Failure::Closed(CONSENT));
        }
        Ok(())
    };
    // Stdin or a terminal prompt may have blocked for a long time. Reject
    // stale input before creating recovery directories, then verify in lock.
    verify()?;
    storage::locked(ctx, |lock| {
        if &journal::read(&ctx.journal_path, &ctx.project.project_root)? != previous {
            return Err(refuse());
        }
        let (mut j, mut snapshot) = publish::start(lock, plan, previous.as_ref(), verify)?;
        publish::finish(lock, &mut j, &mut snapshot, false)?;
        payloads::purge(lock);
        j.sources_match(lock)
    })
}

fn failed(cmd: &Invocation, error: Failure) -> Reply {
    match error {
        Failure::Closed(message) => output::closed(cmd.flag("json"), message),
        Failure::Invalid(message) => {
            output::failure(cmd.flag("json"), "E_CONFIG_INVALID", &message)
        }
        Failure::Message(message) => output::closed(cmd.flag("json"), &message),
        Failure::Transfer => output::closed(cmd.flag("json"), REFUSAL),
    }
}

pub(in crate::config::environment) fn run<T>(
    cmd: &Invocation,
    signal: &AtomicUsize,
    selected: Selection,
    read: impl FnOnce() -> Result<T, Reply>,
    action: impl FnOnce(Selection, Option<T>) -> Option<Reply>,
) -> Option<Reply> {
    run_checked(
        cmd,
        signal,
        selected,
        |s| Selection::read(cmd, signal).as_ref() == Some(s),
        read,
        action,
    )
}

/// A session can refer to a different checkout than the invoking directory.
/// Keep that binding through the same lock and journal as other implicit edits.
pub(in crate::config::environment) fn run_checked<T>(
    cmd: &Invocation,
    signal: &AtomicUsize,
    selected: Selection,
    current: impl Fn(&Selection) -> bool,
    read: impl FnOnce() -> Result<T, Reply>,
    action: impl FnOnce(Selection, Option<T>) -> Option<Reply>,
) -> Option<Reply> {
    let project = &selected.project;
    if selected.authored
        || inputs::absent(&project.dir.join("hack.env.json"))
        || mutate::modern(&selected)?
    {
        return action(selected, None);
    }
    if selected.primary.is_some() || project.dir != project.root.join(".hack") {
        return None;
    }
    inputs::present(&project.dir.join("hack.env.json"))?.then_some(())?;
    let runtime = matches!(
        cmd.path.as_str(),
        "host exec"
            | "env exec"
            | "env shell"
            | "host shell"
            | "up"
            | "restart"
            | "down"
            | "run"
            | "exec"
            | "pull"
    );
    let confirm = runtime && crate::prompt::available(cmd)?;
    let ctx = Context {
        selected: project,
        project: Identity::discover(project)?,
        journal_path: journal::path(&selected.home, &project.root)?,
        home: selected.home.clone(),
        signal,
    };
    let previous = journal::read(&ctx.journal_path, &project.root).ok()?;
    if previous
        .as_ref()
        .is_some_and(|j| j.state != State::RolledBack)
    {
        return None;
    }
    let plan = match Plan::prepare(&ctx, false) {
        Ok(p) => p,
        Err(Failure::Transfer) => return None,
        Err(error) => return Some(failed(cmd, error)),
    };
    if confirm {
        let answer = crate::prompt::ask(signal, |p| {
            p.confirm(
                "Legacy env format detected. Migrate to the new Hack env config files now?",
                true,
            )
        });
        if let Some(exit) = bundle::interrupted(signal) {
            return Some(Ok(exit));
        }
        let Ok(accepted) = answer else {
            return Some(output::usage(false, &cmd.path, "Canceled."));
        };
        if !accepted {
            if plan.recheck(&ctx, false).is_err()
                || Selection::read(cmd, signal).as_ref() != Some(&selected)
            {
                return Some(output::closed(false, REFUSAL));
            }
            return Some(action(selected, None).unwrap_or_else(|| {
                output::closed(
                    false,
                    "The selected legacy env could not be used safely. No migration was run.",
                )
            }));
        }
    }
    if plan.writes.iter().any(|w| ctx.tracked(&w.before.path)) {
        return Some(output::closed(cmd.flag("json"), CONSENT));
    }
    let lines = messages(&plan, &project.root).ok()?;
    let input = match read() {
        Ok(v) => v,
        Err(reply) => return Some(reply),
    };
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    if let Err(error) = apply(|| current(&selected), &selected, &ctx, &plan, &previous) {
        return Some(bundle::interrupted(signal).map_or_else(|| failed(cmd, error), Ok));
    }
    for line in lines {
        if cmd.flag("json") && cmd.path != "env hydrate" {
            output::diagnostic(&format!("INFO: {line}"));
        } else if let Err(error) = output::text(&line) {
            return Some(Err(error));
        }
    }
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    if !current(&selected) {
        return Some(output::closed(cmd.flag("json"), REFUSAL));
    }
    Some(action(selected,Some(input)).unwrap_or_else(||output::closed(cmd.flag("json"),
        "The legacy env migration completed, but the command could not continue safely. Check the project and its layers before retrying.")))
}

/// Replacing a legacy input is safe only while the exact original can be
/// recovered. Keep the migration lock across both output publications.
pub(in crate::config::environment) fn materialize(
    selected: &Selection,
    signal: &AtomicUsize,
    publish: impl FnOnce() -> Reply,
) -> Reply {
    let project = &selected.project;
    let Some(identity) = Identity::discover(project) else {
        return output::closed(false, REFUSAL);
    };
    let Some(journal_path) = journal::path(&selected.home, &project.root) else {
        return output::closed(false, REFUSAL);
    };
    let ctx = Context {
        selected: project,
        project: identity,
        journal_path,
        home: selected.home.clone(),
        signal,
    };
    storage::locked(&ctx, |lock| {
        let journal = journal::read(&ctx.journal_path, &project.root)?.ok_or_else(refuse)?;
        if journal.state != State::Complete || !journal.declared() || journal.project != ctx.project
        {
            return Err(refuse());
        }
        let file = journal::FileState::read(&project.dir.join(".env"))?;
        if file.sha256.is_none()
            || !journal
                .sources
                .iter()
                .any(|original| rollback::matches(&file, original))
        {
            return Err(refuse());
        }
        let snapshot = snapshot::Snapshot::load(lock, &journal)?;
        snapshot.original(&file)?.ok_or_else(refuse)?;
        journal.current(lock)?;
        receipt::local_inputs(&project.dir).ok_or_else(refuse)?;
        Ok(publish())
    })
    .unwrap_or_else(|_| output::closed(false, REFUSAL))
}
