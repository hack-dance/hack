//! Prune records and orphan containers from one reviewed selection.
//! Never include a newly missing path or a replacement container on apply.
use super::{inventory, resources::Engine};
use crate::{
    cli::Invocation,
    output::{self, display},
    process::{QuitSignals, interrupted_exit},
    project, prompt, settings,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

mod registry;
mod runtime;
use registry::Registry;
use runtime::Orphan;

fn ambiguous(name: &str) -> String {
    format!(
        "Ambiguous project name \"{name}\". Multiple registrations share this name or alias; use --path and inspect 'hack projects' before renaming or pruning an entry."
    )
}

struct Plan {
    registry: Registry,
    orphans: Vec<Orphan>,
    error: Option<String>,
    daemon: Option<String>,
}

impl Plan {
    fn count(&self) -> usize {
        self.orphans.iter().map(|o| o.container_ids.len()).sum()
    }
    fn preview(&self, machine: bool) -> io::Result<ExitCode> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Preview<'a> {
            dry_run: bool,
            runtime_ok: bool,
            registry_candidates: &'a [registry::Root],
            worktree_candidates: &'a [registry::Worktree],
            orphaned_projects: &'a [Orphan],
            candidate_container_count: usize,
        }
        let data = Preview {
            dry_run: true,
            runtime_ok: self.error.is_none(),
            registry_candidates: &self.registry.roots,
            worktree_candidates: &self.registry.worktrees,
            orphaned_projects: &self.orphans,
            candidate_container_count: self.count(),
        };
        if machine {
            output::result(data)?;
        } else {
            display::commands("Prune preview", &[&serde_json::to_string_pretty(&data)?])?;
        }
        Ok(ExitCode::SUCCESS)
    }
    fn summary(&self, machine: bool) -> io::Result<ExitCode> {
        let roots = &self.registry.roots;
        let copies = &self.registry.worktrees;
        if machine {
            let removed=roots.iter().map(|r|json!({"id":r.id,"name":r.name,"repoRoot":r.repo_root,"projectDir":r.project_dir,"reason":r.reason})).collect::<Vec<_>>();
            let worktrees = copies
                .iter()
                .map(|r| json!({"id":r.id,"name":r.name,"path":r.path,"reason":r.reason}))
                .collect::<Vec<_>>();
            let projects=self.orphans.iter().map(|r|json!({"project":r.project,"workingDir":r.working_dir,"reason":r.reason,"containerCount":r.container_ids.len()})).collect::<Vec<_>>();
            output::result(
                json!({"runtimeOk":self.error.is_none(),"runtimeError":self.error,"removedRegistryEntries":removed,"removedWorktreeRecords":worktrees,"removedOrphanedProjects":projects,"removedContainerCount":self.count()}),
            )?;
        } else {
            display::commands(
                "Prune complete",
                &[
                    &format!("Registry entries removed: {}", roots.len()),
                    &format!("Worktree records removed: {}", copies.len()),
                    &format!("Orphaned containers removed: {}", self.count()),
                ],
            )?;
        }
        Ok(ExitCode::SUCCESS)
    }
    fn confirm(&self, cmd: &Invocation, signal: &AtomicUsize) -> io::Result<Option<ExitCode>> {
        if let Some(msg) = &self.error {
            display::commands(
                "Runtime unavailable",
                &[
                    msg,
                    "Orphaned-container detection skipped; registry pruning continues.",
                ],
            )?;
        }
        let n = self.registry.roots.len();
        let w = self.registry.worktrees.len();
        let p = self.orphans.len();
        if n + w + p == 0 {
            display::commands(
                "Prune",
                &["No stale registry entries, worktree records or orphaned containers found."],
            )?;
            return Ok(Some(ExitCode::SUCCESS));
        }
        output::text("\nPrune candidates")?;
        let color = settings::color().unwrap_or(false);
        if n > 0 {
            output::text("\nRegistry entries")?;
            let rows = self
                .registry
                .roots
                .iter()
                .map(|r| {
                    [
                        r.name.as_str(),
                        r.repo_root.to_str().unwrap_or_default(),
                        r.reason,
                    ]
                })
                .collect::<Vec<_>>();
            display::table(["Project", "Repo Root", "Reason"], &rows, None, color)?;
        }
        if w > 0 {
            output::text("\nWorktree records")?;
            let rows = self
                .registry
                .worktrees
                .iter()
                .map(|r| {
                    [
                        r.name.as_str(),
                        r.path.to_str().unwrap_or_default(),
                        r.reason,
                    ]
                })
                .collect::<Vec<_>>();
            display::table(["Project", "Worktree", "Reason"], &rows, None, color)?;
        }
        if p > 0 {
            output::text("\nOrphaned containers")?;
            let counts = self
                .orphans
                .iter()
                .map(|r| r.container_ids.len().to_string())
                .collect::<Vec<_>>();
            let rows = self
                .orphans
                .iter()
                .zip(&counts)
                .map(|(r, count)| {
                    [
                        r.project.as_str(),
                        r.working_dir.to_str().unwrap_or_default(),
                        r.reason,
                        count.as_str(),
                    ]
                })
                .collect::<Vec<_>>();
            display::table(
                ["Compose Project", "Working Dir", "Reason", "Containers"],
                &rows,
                None,
                color,
            )?;
        }
        let plural = |num| if num == 1 { "" } else { "s" };
        let count = self.count();
        let message = format!(
            "Remove {n} registry entr{} and {w} worktree record{}, and stop {count} container{} from {p} orphaned project{}?",
            if n == 1 { "y" } else { "ies" },
            plural(w),
            plural(count),
            plural(p)
        );
        if !prompt::available(cmd).unwrap_or(false) {
            return output::failure(false,"E_INTERACTIVE_REQUIRED",&format!("Interactive input required: {message}. Non-interactive run detected (no TTY, HACK_NO_INTERACTIVE, or --no-interactive). Pass --json to apply the prune non-interactively.")).map(Some);
        }
        Ok(match prompt::ask(signal, |p| p.confirm(&message, false)) {
            Ok(true) => None,
            Ok(false) => Some(ExitCode::SUCCESS),
            Err(_) => Some(interrupted_exit(signal).unwrap_or(ExitCode::FAILURE)),
        })
    }
}

pub fn prune(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let machine = cmd.flag("json");
    let filter = match cmd.value("project").map(project::selector).transpose() {
        Ok(v) => v,
        Err(message) => return Some(output::failure(machine, "E_USAGE", message)),
    };
    let home = project::registration::home()?;
    let saved = project::registry::read(&home.join("projects.json"))?;
    let signals = QuitSignals::listen().ok()?;
    let engine = Engine::new(&signals.status)?;
    Some(execute(cmd, engine, filter.as_deref(), &home, &saved))
}

fn execute(
    cmd: &Invocation,
    mut engine: Engine<'_>,
    filter: Option<&str>,
    home: &Path,
    saved: &Value,
) -> io::Result<ExitCode> {
    let signal = engine.signal;
    let machine = cmd.flag("json");
    let dry = cmd.flag("dry-run");
    let global = cmd.flag("include-global");
    let fail = |msg: &str| match interrupted_exit(signal) {
        Some(exit) => Ok(exit),
        None => output::closed(machine, msg),
    };
    let registry = match Registry::select(saved, filter) {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    let daemon = if dry {
        None
    } else {
        engine.pin().and_then(|_| engine.daemon())
    };
    let (orphans, error) = match inventory::projects(&engine, global) {
        Ok(list) => match runtime::candidates(list, &registry, filter) {
            Ok(items) => (items, None),
            Err(e) => return fail(&e),
        },
        Err(error) => (vec![], Some(error)),
    };
    if let Some(exit) = interrupted_exit(signal) {
        return Ok(exit);
    }
    let mut plan = Plan {
        registry,
        orphans,
        error,
        daemon,
    };
    if dry {
        return plan.preview(machine);
    }
    if !machine && let Some(exit) = plan.confirm(cmd, signal)? {
        return Ok(exit);
    }
    if !plan.orphans.is_empty() {
        let current = project::registry::read(&home.join("projects.json"));
        let observed = inventory::projects(&engine, global)
            .and_then(|list| runtime::candidates(list, &plan.registry, filter));
        if current.as_ref() != Some(saved)
            || plan.daemon.is_none()
            || engine.daemon() != plan.daemon
            || observed.as_ref().ok() != Some(&plan.orphans)
        {
            return fail(
                "Docker project ownership changed during pruning. Inspect the remaining projects.",
            );
        }
    }
    if let Err(e) = plan
        .registry
        .apply(home, filter, signal)
        .and_then(|_| runtime::remove(&engine, &plan.orphans, plan.daemon.as_deref()))
    {
        return fail(&e);
    }
    plan.summary(machine)
}
