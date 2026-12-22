//! The selected repair can only update the managed block in this checkout.
//! It reuses the environment writer, with a fresh comparison before rename.
use super::*;
use crate::{inputs::Prior, saved::Directory, worktree};

const ID: &str = "hack gitignore";

pub(super) struct Plan {
    prior: Prior,
    next: String,
}

impl Plan {
    fn inspect(project: &Project) -> Option<Self> {
        let prior = Prior::read(&project.dir.join(".gitignore"))?;
        let next = config::managed_ignore(prior.text.as_deref())?;
        Some(Self { prior, next })
    }
    fn current(&self) -> bool {
        self.prior.text.as_deref() == Some(self.next.as_str())
    }
}

pub(super) enum Ignore {
    Unavailable,
    Outside,
    Unsafe,
    File {
        repo: worktree::Repository,
        plan: Box<Plan>,
    },
}

impl Ignore {
    pub(super) fn inspect(project: &Project, signal: &AtomicUsize) -> Self {
        match worktree::repository(&project.root, signal) {
            None => Self::Unavailable,
            Some(None) => Self::Outside,
            Some(Some(repo)) => match Plan::inspect(project) {
                Some(plan) => Self::File {
                    repo,
                    plan: Box::new(plan),
                },
                None => Self::Unsafe,
            },
        }
    }
    pub(super) fn describe(&self) -> (bool, &'static str) {
        match self {
            Self::Outside => (true, "Skipped (not a git checkout)"),
            Self::Unavailable => (false, "Could not verify the Git checkout."),
            Self::Unsafe => (
                false,
                "Could not verify .hack/.gitignore. Replace symlinks or unsafe entries with a regular file.",
            ),
            Self::File { plan, .. } if plan.current() => {
                (true, ".hack/.gitignore has the managed block")
            }
            Self::File { plan, .. } if plan.prior.readonly() => (
                false,
                ".hack/.gitignore is read-only. Hack leaves it unchanged.",
            ),
            Self::File { plan, .. } if plan.prior.text.is_none() => (
                false,
                ".hack/.gitignore is missing. Run 'hack doctor --fix' to create it.",
            ),
            Self::File { .. } => (
                false,
                ".hack/.gitignore lacks Hack's current managed block. Run 'hack doctor --fix' to update it (your own lines are kept).",
            ),
        }
    }

    pub(super) fn needed(&self) -> bool {
        matches!(self,Self::File{plan,..} if !plan.current() && !plan.prior.readonly())
    }

    pub(super) fn apply(
        &self,
        target: &Target,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> (bool, bool) {
        let Self::File { repo, plan } = self else {
            return (false, false);
        };
        let project = &target.project;
        let valid = || {
            if interrupted_exit(signal).is_some() || !repo.unchanged(signal) {
                return None;
            }
            let selected = Project::select(cmd).ok()?;
            if selected.root != project.root || selected.dir != project.dir {
                return None;
            }
            target.current()
        };
        let mut changed = false;
        if self.needed() {
            let Some(dir) = Directory::hold(&project.dir, false) else {
                return (false, false);
            };
            let file = project.dir.join(".gitignore");
            let check = || {
                if valid().is_none()
                    || Prior::read(&file).as_ref() != Some(&plan.prior)
                    || dir.check().is_none()
                {
                    return Err(io::Error::other("Selected repair inputs changed."));
                }
                Ok(())
            };
            if check().is_err()
                || dir
                    .publish_ignored(
                        c".gitignore",
                        plan.next.as_bytes(),
                        plan.prior.perms(),
                        check,
                    )
                    .is_err()
            {
                return (false, false);
            }
            changed = true;
        }
        let confirmed = valid().is_some()
            && Plan::inspect(project)
                .is_some_and(|after| after.current() && after.next == plan.next);
        (changed, confirmed)
    }
}

pub(super) fn selected(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    if matches!(
        cmd.value("only"),
        Some("polling watchers" | "install-leftovers" | "install-daemon-version")
    ) {
        return None;
    }
    if !cmd.only(&["path", "fix", "only", "yes", "json", "no-interactive"])
        || !cmd.flag("fix")
        || !cmd.flag("yes")
        || cmd.value("only") != Some(ID)
    {
        return Some(output::failure(
            json,
            "E_USAGE",
            "Use --fix --only 'hack gitignore' --yes, or --fix --only 'install-leftovers', 'install-daemon-version' or 'polling watchers' to preview (add --yes to apply), for the supported selected repairs. Other check IDs and repair modes are refused.",
        ));
    }
    let target = Target::select(cmd)?;
    let signals = match QuitSignals::listen() {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let signal = &signals.status;
    let start = Instant::now();
    let plan = Ignore::inspect(&target.project, signal);
    if matches!(plan, Ignore::Outside | Ignore::Unavailable) {
        return Some(output::failure(
            json,
            "E_CONFIG_INVALID",
            "Selected repair requires a Git checkout.",
        ));
    }
    let (changed, confirmed) = plan.apply(&target, cmd, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let mut audit = Audit::default();
    let (status, message) = if confirmed {
        (
            "ok",
            "Managed ignore block verified. Existing user lines preserved.",
        )
    } else {
        (
            "error",
            "Selected repair could not verify the managed ignore block. Unsafe, unreadable and read-only files are left unchanged.",
        )
    };
    audit.record(ID, start, status, message);
    let fix = json!({"id":ID,"changed":changed,"confirmed":confirmed});
    Some(audit.emit(target.source, json, Some(fix)))
}
