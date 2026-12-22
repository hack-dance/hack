//! Public version 2 upgrade report. Finding severity, available command
//! and permission to apply an action are separate decisions.
use super::{
    Cli,
    plan::{self, Step},
};
use crate::{cli::VERSION, launcher, output, settings};
use serde::Serialize;
use serde_json::Value;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Status {
    Blocker,
    Incomplete,
    Warn,
    Info,
    Ok,
}
impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Incomplete => "incomplete",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Ok => "ok",
        }
    }
    pub fn needs_work(self) -> bool {
        self <= Self::Warn
    }
    pub fn required(self) -> bool {
        self <= Self::Incomplete
    }
}

#[derive(Clone, Serialize)]
pub(super) struct Finding {
    pub id: &'static str,
    pub status: Status,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<Value>,
    pub args: Option<Vec<String>>,
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_fix: Option<&'static str>,
    pub kind: &'static str,
    pub command: Option<String>,
}

impl Finding {
    pub fn new(id: &'static str, status: Status, summary: impl Into<String>) -> Self {
        Self {
            id,
            status,
            summary: summary.into(),
            diagnostic: None,
            args: None,
            action: None,
            apply_fix: None,
            kind: "manual",
            command: None,
        }
    }
    pub fn args(mut self, words: &[&str]) -> Self {
        self.args = Some(words.iter().map(|s| s.to_string()).collect());
        self
    }
    pub fn action(mut self, value: impl Into<String>) -> Self {
        self.action = Some(value.into());
        self
    }
    pub fn actionable(&self) -> bool {
        self.status.needs_work() && (self.args.is_some() || self.action.is_some())
    }
    fn render(&mut self, cli: &Cli) {
        let Some(args) = &self.args else { return };
        self.command = Some(cli.command(args));
        if let [first, second] = args.as_slice() {
            self.kind = match (first.as_str(), second.as_str()) {
                ("global", "install" | "up")
                | ("daemon", "install" | "uninstall" | "restart" | "start") => "admin",
                ("upgrade", "snapshot") | ("daemon", "status") if self.action.is_none() => "safe",
                _ => "manual",
            };
        }
    }
}

impl Cli {
    pub(super) fn command(&self, words: &[impl AsRef<str>]) -> String {
        std::iter::once(self.prefix.clone())
            .chain(words.iter().map(|s| launcher::quote(s.as_ref())))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Serialize)]
pub(super) struct Project {
    pub name: String,
    pub project: String,
    pub root: String,
    pub project_dir: Option<String>,
    pub state: &'static str,
    pub reason: Option<String>,
    pub findings: Vec<Finding>,
}
#[derive(Serialize)]
pub(super) struct Summary {
    pub name: String,
    pub project: String,
    pub root: String,
    pub reason: String,
}

#[derive(Default, Serialize)]
pub(super) struct Registry {
    pub state: &'static str,
    pub projects: usize,
    pub total: usize,
    pub live: usize,
    pub missing: Vec<Summary>,
    pub unreadable: Vec<Summary>,
    pub unchecked: Vec<Summary>,
    pub rejected: usize,
}

#[derive(Serialize)]
pub(super) struct Identity {
    pub version: &'static str,
    pub channel: &'static str,
    pub candidate_run: bool,
    pub build: &'static str,
    pub command: String,
}

#[derive(Serialize)]
pub(super) struct Scoped {
    pub scope: String,
    pub id: &'static str,
    pub summary: String,
}

#[derive(Serialize)]
pub(super) struct Report {
    pub report_version: u8,
    pub generated_at: String,
    pub duration_ms: u128,
    pub cli: Identity,
    pub host_probes: &'static str,
    pub machine: Vec<Finding>,
    pub registry: Registry,
    pub projects: Vec<Project>,
    pub blockers: Vec<Scoped>,
    pub incomplete: Vec<Scoped>,
    pub plan: Vec<Step>,
    pub next_command: Option<String>,
    pub next_action: Option<String>,
    pub ready: bool,
}

pub(super) struct Checks {
    pub started: Instant,
    pub generated: String,
    pub disabled: bool,
    pub machine: Vec<Finding>,
    pub registry: Registry,
    pub projects: Vec<Project>,
}

impl Checks {
    pub fn finish(mut self, cli: &Cli) -> Report {
        self.projects
            .sort_by(|a, b| output::locale_cmp(&a.name, &b.name));
        let mut blockers = Vec::new();
        let mut incomplete = Vec::new();
        let groups = std::iter::once(("machine", &mut self.machine)).chain(
            self.projects
                .iter_mut()
                .map(|p| (p.name.as_str(), &mut p.findings)),
        );
        for (scope, findings) in groups {
            for f in findings {
                f.render(cli);
                let items = match f.status {
                    Status::Blocker => &mut blockers,
                    Status::Incomplete => &mut incomplete,
                    _ => continue,
                };
                items.push(Scoped {
                    scope: scope.into(),
                    id: f.id,
                    summary: f.summary.clone(),
                });
            }
        }
        let plan = plan::build(cli, &self.machine, &self.projects);
        let next_command = plan.first().and_then(|s| s.command.clone());
        let next_action = plan
            .first()
            .filter(|s| s.command.is_none())
            .and_then(|s| s.action.clone());
        let ready = blockers.is_empty() && incomplete.is_empty();
        Report {
            report_version: 2,
            generated_at: self.generated,
            duration_ms: self.started.elapsed().as_millis(),
            cli: Identity {
                version: VERSION,
                channel: if VERSION.contains("-next.") {
                    "next"
                } else {
                    "stable"
                },
                candidate_run: settings::var("HACK_CANDIDATE_ENTRYPOINT")
                    .is_some_and(|s| !s.is_empty()),
                build: "release",
                command: cli.prefix.clone(),
            },
            host_probes: if self.disabled { "disabled" } else { "enabled" },
            machine: self.machine,
            registry: self.registry,
            projects: self.projects,
            blockers,
            incomplete,
            plan,
            next_command,
            next_action,
            ready,
        }
    }
}
