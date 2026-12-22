//! Group decisions by remedy, retaining per-checkout commands and eligibility.
use super::{
    Cli,
    report::{Finding, Project, Status},
};
use serde::Serialize;

pub(super) const FIXES: &[&str] = &["ignore-rules", "agent-integrations", "env-key-permissions"];
const MACHINE_ORDER: &[&str] = &[
    "host-probes",
    "install-companions",
    "registry",
    "registry-unchecked",
    "secret-store",
    "registry-dead",
    "registry-rejected",
    "docker",
    "global-infra",
    "linux-dns",
    "proxy-ports",
    "daemon",
];
const PROJECT_ORDER: &[&str] = &[
    "project-config",
    "project-store",
    "env-secrets",
    "env-format",
    "env-key",
    "env-key-permissions",
    "tracked-files",
    "ignore-rules",
    "agent-integrations",
];
pub(super) const REASONS: &[(&str, &str)] = &[
    (
        "env-secrets",
        "A person must choose the existing key that opens these values; never create or rotate one by guessing.",
    ),
    (
        "env-format",
        "Migration must use its resumable env owner; review tracked-file consent and recovery before applying.",
    ),
    (
        "env-key",
        "Key identity, ownership, exposure or rotation needs a decision; only verified permission-only repairs can be automatic.",
    ),
    (
        "tracked-files",
        "Untracking changes the Git index and may affect staged work; the file snapshot alone cannot safely reverse that decision.",
    ),
];

fn why(id: &str) -> Option<&'static str> {
    Some(match id {
        "env-key-permissions" => {
            "Remove group/other access from verified weak, owner-held, untracked env keys; preserve owner bits and exact bytes and snapshot the original mode."
        }
        "project-config" => "These live checkouts cannot be read.",
        "project-store" => "The project's own secret store or its key needs attention.",
        "env-secrets" => "Env layer secrets must open under the project env key.",
        "env-format" => "Env uses the legacy format; migrate it to YAML layers.",
        "env-key" => "The env key is missing, not private, or tracked.",
        "tracked-files" => "Machine-local or sensitive files are tracked or not ignored.",
        "ignore-rules" => "The committed .hack/.gitignore is missing or out of date.",
        "agent-integrations" => {
            "Standalone Hack agent files are stale; the hack plugin replaces them."
        }
        _ => return None,
    })
}

#[derive(Serialize)]
pub(super) struct Target {
    pub scope: String,
    pub project: String,
    pub root: String,
    pub status: Status,
    pub apply_eligible: bool,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub action: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Step {
    pub kind: &'static str,
    pub order: usize,
    pub id: &'static str,
    pub scope: String,
    pub status: &'static str,
    pub count: usize,
    pub targets: Vec<Target>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub action: Option<String>,
    pub why: String,
    pub blocker: bool,
    pub applies: bool,
}

fn rank(order: &[&str], id: &str) -> usize {
    order
        .iter()
        .position(|&key| key == id)
        .unwrap_or(order.len())
}

fn without_path(target: &Target) -> Option<Vec<String>> {
    let args = target.args.as_ref()?;
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--path" && args.get(i + 1) == Some(&target.root) {
            i += 2
        } else {
            out.push(args[i].clone());
            i += 1
        }
    }
    Some(out)
}

impl Step {
    fn machine(f: &Finding) -> Self {
        Self {
            kind: f.kind,
            order: 0,
            id: f.id,
            scope: "machine".into(),
            status: f.status.as_str(),
            count: 0,
            targets: vec![],
            command: f.command.clone(),
            args: f.args.clone(),
            action: f.action.clone(),
            why: f.summary.clone(),
            blocker: f.status == Status::Blocker,
            applies: false,
        }
    }
    fn set_args(&mut self, cli: &Cli, args: &[&str]) {
        self.command = Some(cli.command(args));
        self.args = Some(args.iter().map(|s| s.to_string()).collect());
    }
    fn manual(&self, cli: &Cli) -> String {
        let count = self.count;
        let list = cli.command(&["upgrade", "check", "--verbose"]);
        if let Some(first) = self.targets.first()
            && let Some(shared) = without_path(first)
            && first
                .args
                .as_ref()
                .is_some_and(|args| args.contains(&first.root))
            && self
                .targets
                .iter()
                .all(|t| without_path(t).as_ref() == Some(&shared))
        {
            let advice = if self.targets.iter().any(|t| t.action.is_some()) {
                " Each checkout's finding says what else to do."
            } else {
                ""
            };
            return format!(
                "Run {} --path <checkout> for each of the {count} checkouts ({list} lists them).{advice}",
                cli.command(&shared)
            );
        }
        format!("See the finding in each of the {count} checkouts ({list} lists them).")
    }
    fn group(&mut self, cli: &Cli) {
        self.count = self.targets.len();
        self.scope = if self.count == 1 {
            self.targets[0].scope.clone()
        } else {
            "projects".into()
        };
        self.kind = "manual";
        let severity = self
            .targets
            .iter()
            .map(|t| t.status)
            .min()
            .unwrap_or(Status::Info);
        self.status = severity.as_str();
        self.blocker = severity == Status::Blocker;
        if FIXES.contains(&self.id) {
            self.set_args(cli, &["upgrade", "apply", "--only", self.id]);
            self.action = None;
            self.applies = true;
            if self.targets.iter().all(|t| t.apply_eligible) {
                self.kind = "safe"
            }
        } else if let Some((_, reason)) = REASONS.iter().find(|(id, _)| *id == self.id) {
            self.set_args(cli, &["upgrade", "review", "--only", self.id]);
            self.action = Some((*reason).into());
        } else if self.count == 1 {
            return;
        } else {
            self.command = None;
            self.args = None;
            self.action = Some(self.manual(cli));
        }
        if let Some(summary) = why(self.id) {
            self.why = summary.into()
        }
    }
}

pub(super) fn build(cli: &Cli, machine: &[Finding], projects: &[Project]) -> Vec<Step> {
    let mut steps = machine
        .iter()
        .filter(|f| f.actionable())
        .map(Step::machine)
        .collect::<Vec<_>>();
    steps.sort_by_key(|s| rank(MACHINE_ORDER, s.id));
    let mut groups: Vec<Step> = Vec::new();
    for project in projects {
        let eligible = !project.findings.iter().any(|f| f.status.required());
        for finding in project.findings.iter().filter(|f| f.actionable()) {
            let key = finding.apply_fix.unwrap_or(finding.id);
            let i = groups.iter().position(|g| g.id == key).unwrap_or_else(|| {
                let index = groups.len();
                groups.push(Step {
                    id: key,
                    ..Step::machine(finding)
                });
                index
            });
            groups[i].targets.push(Target {
                scope: project.name.clone(),
                project: project.project.clone(),
                root: project.root.clone(),
                status: finding.status,
                apply_eligible: eligible,
                command: finding.command.clone(),
                args: finding.args.clone(),
                action: finding.action.clone(),
            });
        }
    }
    groups.sort_by_key(|s| rank(PROJECT_ORDER, s.id));
    for group in &mut groups {
        group.group(cli)
    }
    steps.extend(groups);
    steps.sort_by_key(|s| match s.status {
        "blocker" => 0,
        "incomplete" => 1,
        _ => 2,
    });
    if !steps.is_empty() {
        let mut snapshot = Step::machine(&Finding::new(
            "snapshot",
            Status::Info,
            "Keep a private copy of the files the following steps change, so the upgrade rollback command can put them back.",
        ));
        snapshot.kind = "safe";
        snapshot.status = "step";
        snapshot.set_args(cli, &["upgrade", "snapshot"]);
        steps.insert(0, snapshot);
    }
    for (index, step) in steps.iter_mut().enumerate() {
        step.order = index + 1
    }
    steps
}
