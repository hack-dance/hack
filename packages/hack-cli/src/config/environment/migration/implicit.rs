//! A config patch preflights the same files as an implicit migration. A
//! preview needs only the legacy plaintext, never a store or project key.
use super::*;
use journal::Kind;
use plan::Plan;

pub(in crate::config) struct Preview {
    plan: Plan,
    previous: Option<Journal>,
}
impl Preview {
    pub(in crate::config) fn output(&self, path: &Path) -> Option<&str> {
        self.plan
            .writes
            .iter()
            .find(|w| w.before.path == path)
            .map(|w| w.text.as_str())
    }
}

const FAILED: &str = "Could not prepare the legacy env migration.";

fn diagnostic(error: Failure, hidden: &BTreeSet<String>) -> Option<String> {
    match error {
        Failure::Transfer => None,
        Failure::Closed(REFUSAL) | Failure::Message(_) => Some(FAILED.into()),
        Failure::Closed(text) => Some(text.into()),
        Failure::Invalid(mut text) => {
            let mut names = hidden.iter().collect::<Vec<_>>();
            names.sort_by_key(|n| std::cmp::Reverse(n.len()));
            for name in names {
                text = text.replace(name, "[redacted]");
            }
            if crate::config::editor::private(&text) {
                Some(FAILED.into())
            } else {
                Some(text)
            }
        }
    }
}
fn context<'a>(project: &'a Project, signal: &'a AtomicUsize) -> Option<Context<'a>> {
    let home = settings::activated_cli_home()
        .ok()?
        .or_else(settings::home)?;
    Some(Context {
        selected: project,
        project: Identity::discover(project)?,
        journal_path: journal::path(&home, &project.root)?,
        home,
        signal,
    })
}

fn checked(ctx: &Context, writes_local: bool, save: bool) -> Outcome<Plan> {
    let plan = contract::prepare(
        ctx,
        writes_local,
        if save {
            contract::Mode::Implicit
        } else {
            contract::Mode::EditorPreview
        },
    )?;
    if plan.writes.iter().any(|w| {
        matches!(
            w.kind,
            Kind::Layer | Kind::LocalLayer | Kind::Config | Kind::Compose
        ) && w.text.len() > 512 * 1024
    }) {
        return Err(Failure::Closed(
            "A migrated config file exceeds the 512 KiB limit.",
        ));
    }
    if plan.writes.iter().any(|w| ctx.tracked(&w.before.path)) {
        return Err(Failure::Closed(CONSENT));
    }
    Ok(plan)
}
pub(in crate::config) fn preview<'a>(
    project: &Project,
    signal: &AtomicUsize,
    writes_local: bool,
    hidden: &BTreeSet<String>,
    edits: impl Iterator<Item = (&'a Path, Option<&'a str>)>,
    save: bool,
) -> Option<Result<Preview, String>> {
    let ctx = context(project, signal)?;
    let prepare = || {
        let mut plan = checked(&ctx, writes_local, save)?;
        let previous = if save {
            let prior = journal::read(&ctx.journal_path, &project.root)?;
            if prior.as_ref().is_some_and(|j| j.state != State::RolledBack) {
                return Err(refuse());
            }
            for (path, old) in edits {
                if !plan.sources.contains_key(path) {
                    plan.extra_edits.push(path.to_path_buf());
                }
                if !journal::edit_path(&project.dir, path)
                    || plan.read(path)?.as_deref().map(String::as_str) != old
                {
                    return Err(refuse());
                }
            }
            plan.staging(&project.dir)?;
            if plan
                .writes
                .iter()
                .any(|w| w.before.path.parent() == Some(project.root.as_path()))
            {
                plan.staging(&project.root)?
            }
            plan.sort();
            if plan.writes.iter().any(|w| ctx.tracked(&w.before.path)) {
                return Err(Failure::Closed(CONSENT));
            }
            prior
        } else {
            None
        };
        Ok(Preview { plan, previous })
    };
    match prepare() {
        Ok(plan) => Some(Ok(plan)),
        Err(error) => Some(Err(diagnostic(error, hidden)?)),
    }
}

// Keep the migration journal lock until the requested edits are durable.
// A config edit records its two possible revisions before replacing a file.
// Recovery can then distinguish a lost acknowledgement from a later edit.
use journal::{ConfigEdit, FileState, Journal};
use storage::Lock;

pub(in crate::config) struct Edits<'a> {
    lock: &'a Lock<'a>,
    journal: Journal,
}
impl Edits<'_> {
    pub(in crate::config) fn current(&self) -> Option<()> {
        self.journal.sources_match(self.lock).ok()
    }
    pub(in crate::config) fn intent(
        &mut self,
        path: &Path,
        text: &str,
        private: bool,
    ) -> Option<()> {
        self.current()?;
        let dir = &self.journal.project.project_dir;
        if !journal::edit_path(dir, path) || self.journal.edit(path).is_some() {
            return None;
        }
        let before = self.journal.revision(path)?.clone();
        if FileState::read(path).ok()? != before {
            return None;
        }
        let mode = if private {
            0o600
        } else {
            before.mode.unwrap_or(0o644)
        };
        let after = FileState::from_text(path, text, mode);
        self.journal
            .save(self.lock, |j| {
                j.validated = None;
                j.config_edits.get_or_insert_default().push(ConfigEdit {
                    before,
                    after,
                    committed: false,
                })
            })
            .ok()
    }
    pub(in crate::config) fn commit(&mut self, path: &Path) -> Option<()> {
        self.current()?;
        let index = self
            .journal
            .config_edits
            .as_deref()?
            .iter()
            .position(|e| e.after.path == path)?;
        let edit = self.journal.edit(path)?;
        if edit.committed || FileState::read(path).ok()? != edit.after {
            return None;
        }
        self.journal
            .save(self.lock, |j| {
                if let Some(edits) = j.config_edits.as_mut() {
                    edits[index].committed = true
                }
            })
            .ok()
    }
}

impl Preview {
    pub(in crate::config) fn publish<T>(
        &self,
        project: &Project,
        signal: &AtomicUsize,
        changed: &mut Vec<PathBuf>,
        check: impl Fn() -> Option<()>,
        run: impl FnOnce(&mut Edits, &[PathBuf]) -> T,
    ) -> Option<T> {
        let ctx = context(project, signal)?;
        let sources = &self.plan.sources;
        let verify = || {
            check().ok_or_else(refuse)?;
            if Identity::discover(project).as_ref() != Some(&ctx.project) {
                return Err(refuse());
            }
            for source in sources.values() {
                if FileState::read(&source.path)? != *source {
                    return Err(refuse());
                }
            }
            if self.plan.writes.iter().any(|w| ctx.tracked(&w.before.path)) {
                return Err(Failure::Closed(CONSENT));
            }
            Ok(())
        };
        verify().ok()?;
        storage::locked(&ctx, |lock| {
            let current = journal::read(&ctx.journal_path, &project.root)?;
            if current != self.previous {
                return Err(refuse());
            }
            let (mut j, mut snapshot) = publish::start(lock, &self.plan, current.as_ref(), verify)?;
            let result = publish::finish(lock, &mut j, &mut snapshot, false);
            for entry in &j.writes {
                if entry.done
                    || FileState::read(&entry.after.path).as_ref().ok() == Some(&entry.after)
                {
                    changed.push(entry.after.path.clone());
                }
            }
            result?;
            payloads::purge(lock);
            let mut edits = Edits { lock, journal: j };
            edits.current().ok_or_else(refuse)?;
            Ok(run(&mut edits, changed))
        })
        .ok()
    }
}
