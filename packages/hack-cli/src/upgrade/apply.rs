//! Apply only the fixes offered by the current audit. File discovery is
//! shared by preview, snapshot coverage, filesystem checks and recovery.
mod journal;
mod plan;
mod render;
#[cfg(test)]
mod tests;
mod write;
use super::{Cli, Exit, check, plan::FIXES, report::Report, review::Selection, safe};
use crate::{
    agent,
    cli::Invocation,
    output,
    process::{self, QuitSignals},
    settings,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Fix {
    IgnoreRules,
    AgentIntegrations,
    EnvKeyPermissions,
}
impl Fix {
    fn parse(id: &str) -> Option<Self> {
        Some(match id {
            "ignore-rules" => Self::IgnoreRules,
            "agent-integrations" => Self::AgentIntegrations,
            "env-key-permissions" => Self::EnvKeyPermissions,
            _ => return None,
        })
    }
    fn label(self) -> &'static str {
        match self {
            Self::IgnoreRules => ".hack/.gitignore",
            Self::AgentIntegrations => "agent files",
            Self::EnvKeyPermissions => "env key permissions",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Planned,
    Started,
    Applied,
    Unchanged,
    Skipped,
    Refused,
    Failed,
}
impl State {
    fn finished(self) -> bool {
        matches!(self, Self::Applied | Self::Unchanged)
    }
    fn label(self) -> &'static str {
        match self {
            Self::Planned => "would change",
            Self::Started => "started",
            Self::Applied => "applied",
            Self::Unchanged => "unchanged",
            Self::Skipped => "skipped",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Reason {
    OtherFilesystem,
    FilesystemUnknown,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    fix: Fix,
    scope: String,
    #[serde(deserialize_with = "super::manifest::required")]
    project: Option<String>,
    root: PathBuf,
    status: State,
    #[serde(deserialize_with = "super::manifest::required")]
    message: Option<String>,
    #[serde(deserialize_with = "super::manifest::required")]
    backup_manifest: Option<PathBuf>,
    #[serde(
        default,
        deserialize_with = "files",
        skip_serializing_if = "Option::is_none"
    )]
    files: Option<Vec<PathBuf>>,
    reason: Option<Reason>,
    #[serde(skip)]
    dir: Option<PathBuf>,
}

fn files<'de, D: serde::Deserializer<'de>>(data: D) -> Result<Option<Vec<PathBuf>>, D::Error> {
    Vec::deserialize(data).map(Some)
}

impl Target {
    fn new(
        fix: Fix,
        scope: &str,
        project: Option<String>,
        root: &Path,
        dir: Option<PathBuf>,
    ) -> Self {
        Self {
            fix,
            scope: scope.into(),
            project,
            root: root.into(),
            dir,
            status: State::Planned,
            message: None,
            backup_manifest: None,
            files: None,
            reason: None,
        }
    }
    fn paths(&self) -> &[PathBuf] {
        self.files.as_deref().unwrap_or_default()
    }
    fn outcome(&mut self, status: State, message: Option<String>) {
        self.status = status;
        self.message = message;
        self.backup_manifest = None;
    }
}

struct Work {
    targets: Vec<Target>,
    notes: Vec<String>,
}
struct Request<'a> {
    cli: &'a Cli,
    home: &'a Path,
    root: &'a Path,
    signal: &'a AtomicUsize,
    dry: bool,
    verbose: bool,
}

impl Request<'_> {
    fn refuse(&self, reason: &str, message: &str) -> Exit {
        if self.cli.machine {
            output::result(json!({"status":"refused","reason":reason,"message":message}))?
        } else {
            output::text(&safe(message))?
        }
        Ok(ExitCode::FAILURE)
    }

    fn run(
        &self,
        selection: Selection,
        report: &Report,
        explicit_root: bool,
        resume: Option<&Path>,
        exe: &Path,
    ) -> Exit {
        let recovery = if let Some(path) = resume {
            let Some(prior) = journal::Recovery::load(path) else {
                return self.refuse(
                    "snapshot",
                    "The apply journal or snapshot is invalid; nothing was changed.",
                );
            };
            if explicit_root || !selection.only.is_empty() || selection.project.is_some() {
                return self.refuse("snapshot","Resume uses the saved selection and snapshot; do not combine --resume with --only, --project or --snapshot-root.");
            }
            Some(prior)
        } else {
            None
        };
        let selection = recovery
            .as_ref()
            .map(journal::Recovery::selection)
            .unwrap_or(selection);
        if selection.only.iter().any(|id| Fix::parse(id).is_none()) {
            return self.refuse(
                "unknown-fix",
                &format!("--only takes {}; nothing was changed.", FIXES.join(" or ")),
            );
        }
        if let Err((reason, message)) = selection.validate(report) {
            return self.refuse(reason, &message);
        }
        let mut work = match &recovery {
            Some(saved) => {
                let mut work = saved.work();
                plan::recover(report, self.home, &mut work);
                work
            }
            None => plan::select(report, &selection, self.home),
        };
        let root = recovery
            .as_ref()
            .map(journal::Recovery::directory)
            .unwrap_or(self.root);
        plan::volumes(self, root, &mut work);
        if let Some(code) = process::interrupted_exit(self.signal) {
            return Ok(code);
        }
        if explicit_root
            && work
                .targets
                .iter()
                .any(|t| t.reason == Some(Reason::OtherFilesystem))
        {
            return self.refuse("filesystem","The selected targets span filesystems or do not share the chosen snapshot root's filesystem. Select one project on that volume; nothing was written.");
        }
        if work.targets.is_empty() {
            return self.finish("nothing-to-do", &work);
        }
        if self.dry {
            for t in &mut work.targets {
                if t.status != State::Skipped {
                    t.outcome(State::Planned, None)
                }
                if t.files.is_none() {
                    t.files = Some(plan::files(t, self))
                }
            }
            return self.finish("dry-run", &work);
        }
        if work.targets.iter().all(|t| t.status == State::Skipped) {
            return self.finish("blocked", &work);
        }
        let recovery = match recovery {
            Some(saved) => saved,
            None => match journal::Recovery::create(self, selection, &work) {
                Ok(created) => created,
                Err(message) => return self.refuse("snapshot", &message),
            },
        };
        let path = recovery.manifest_path().to_owned();
        let result = journal::execute(self, recovery, work);
        if let Some(code) = process::interrupted_exit(self.signal) {
            return Ok(code);
        }
        let Some((coverage, work, done)) = result else {
            return output::failure(
                self.cli.machine,
                "E_UPGRADE_APPLY",
                &format!(
                    "Apply could not verify exclusive access to the snapshot and journal. Inspect {} before retrying.",
                    safe(&path.to_string_lossy())
                ),
            );
        };
        let after = check::run(self.cli, exe, self.signal);
        if let Some(code) = process::interrupted_exit(self.signal) {
            return Ok(code);
        }
        self.completed(&work, &coverage, done, after.as_ref())
    }
}

fn snapshot_error(root: &Path, detail: &serde_json::Value) -> String {
    if detail["reason"] == "root" {
        let reason = detail["rootReason"].as_str().unwrap_or("unwritable");
        return format!(
            "The snapshot directory {} cannot be used ({reason}); nothing was changed.",
            root.display()
        );
    }
    let files = detail["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            format!(
                "{} ({})",
                row["label"].as_str().unwrap_or_default(),
                row["reason"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("These files cannot be snapshotted, so nothing was changed: {files}.")
}

pub(super) fn command(cli: &Cli, cmd: &Invocation, exe: &Path) -> Option<Exit> {
    if !cmd.only(&[
        "dry-run",
        "verbose",
        "json",
        "project",
        "only",
        "snapshot-root",
        "resume",
    ]) {
        return None;
    }
    let selection = match Selection::parse(cmd) {
        Ok(s) => s,
        Err(message) => return output::argument(cmd, exe, message),
    };
    for (option, message) in [
        ("resume", "--resume needs a snapshot manifest path."),
        ("snapshot-root", "--snapshot-root needs a directory path."),
    ] {
        if cmd
            .value(option)
            .is_some_and(|s| settings::trim(s).is_empty())
        {
            return output::argument(cmd, exe, message);
        }
    }
    let home = settings::absolute(Path::new(&settings::var("HOME")?))?;
    let resume = match cmd.value("resume") {
        Some(s) => Some(settings::absolute(Path::new(s))?),
        None => None,
    };
    let explicit = cmd.value("snapshot-root");
    let root = match explicit {
        Some(s) => settings::absolute(Path::new(s))?,
        None => cli.root.clone(),
    };
    let signals = QuitSignals::listen().ok()?;
    let report = check::run(cli, exe, &signals.status)?;
    if let Some(code) = process::interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    let request = Request {
        cli,
        home: &home,
        root: &root,
        signal: &signals.status,
        dry: cmd.flag("dry-run"),
        verbose: cmd.flag("verbose"),
    };
    Some(request.run(
        selection,
        &report,
        explicit.is_some(),
        resume.as_deref(),
        exe,
    ))
}
