//! Fresh setup evidence. Skips only affect this view; they never satisfy a check.
use crate::{
    doctor::DoctorRun,
    models::{DoctorCheck, ProjectsPayload},
    source::Snapshot,
};
use serde::Serialize;

pub const NATIVE_DOC: &str =
    "https://github.com/hack-dance/hack/blob/next/docs/guides/native-candidate.md";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Status {
    Passed,
    NeedsAttention,
    Unknown,
    /// A prerequisite did not pass, so this step could not run.
    #[serde(rename = "blocked")]
    Blocked,
    #[serde(rename = "version-mismatch")]
    VersionMismatch,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SafeAction {
    StartDaemon,
    InstallDaemon,
}
impl SafeAction {
    pub fn args(self) -> &'static [&'static str] {
        match self {
            Self::StartDaemon => &["daemon", "start"],
            Self::InstallDaemon => &["daemon", "install"],
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Remedy {
    None,
    Copy(String),
    Admin(Vec<String>),
    Review(Vec<String>),
    Run(SafeAction),
    Doc(String),
    DockerEngines(Vec<crate::docker_engine::Engine>),
}
/// One DNS check, including passing and unobserved pieces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub id: String,
    pub status: Status,
    pub detail: String,
    /// Doctor has no check for this piece (a project's own domain). It is
    /// shown as not checked and neither counts toward nor blocks the step.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub not_checked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Card {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub detail: String,
    pub remedy: Remedy,
    pub checks: Vec<Check>,
}
/// Read scope for an arrival check. The CLI and service evidence are
/// refreshed whenever a step depends on them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CheckScope {
    #[default]
    Full,
    Cli,
    Daemon,
    Docker,
    Network,
    Login,
}

impl CheckScope {
    pub fn includes(self, id: &str) -> bool {
        self == Self::Full
            || id == "cli" || (id.starts_with("install-") && id != "install-backend")
            || (id == "daemon" && self != Self::Cli)
            // Both scopes run machine Doctor and retain all its setup findings.
            || (matches!(self, Self::Docker | Self::Network)
                && matches!(id, "docker" | "routing" | "trust" | "runtime-native" | "machine-doctor" | "install-backend"))
            || match self {
                Self::Docker => id.starts_with("native:"),
                Self::Network => id.starts_with("dns:") || id.starts_with("trust:"),
                Self::Login => id == "login",
                _ => false,
            }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Projects behind the routing cards. This identity is local to the desktop.
    #[serde(skip)]
    pub routing_targets: Option<Vec<crate::doctor::TargetKey>>,
    pub cards: Vec<Card>,
    pub cli_program: Option<String>,
    pub cli_version: Option<String>,
    pub backend: Option<String>,
    pub context: Option<crate::execution::ExecutionContext>,
    pub force_cli_gate: bool,
    /// A successful registry read can confirm that a previous project was removed.
    #[serde(skip)]
    pub project_registry_read: bool,
}
// Compose checks also depend on the project host suffix.
fn routing_targets(projects: &ProjectsPayload) -> Vec<crate::doctor::TargetKey> {
    let mut targets: Vec<_> = projects
        .projects
        .iter()
        .map(|project| {
            (
                project.name.clone(),
                project.repo_root.clone().unwrap_or_default().into(),
                project.is_native(),
                project.status == "missing" || project.repo_root.is_none(),
                project.dev_host.clone(),
            )
        })
        .collect();
    targets.sort();
    targets
}
impl Report {
    #[must_use]
    pub fn routing_matches(&self, projects: &ProjectsPayload) -> bool {
        self.routing_targets
            .as_ref()
            .is_some_and(|checked| *checked == routing_targets(projects))
    }

    /// The selected CLI, its version and, when the CLI reports it, the
    /// engine it uses. An unreported engine is left out, not named.
    pub fn selection_label(&self) -> Option<String> {
        let mut label = format!(
            "{} · Hack {}",
            self.cli_program.as_deref()?,
            self.cli_version.as_deref().unwrap_or("version unknown"),
        );
        if let Some(engine) = self.backend.as_deref().filter(|b| !b.trim().is_empty()) {
            label.push_str(&format!(" · {engine}"));
        }
        Some(label)
    }

    pub fn needed(&self) -> bool {
        self.cards.is_empty() || self.cards.iter().any(|c| c.status != Status::Passed)
    }
    fn same_cli(&self, prior: &Self) -> bool {
        self.cli_ready()
            && self.cards.first() == prior.cards.first()
            && self.cli_program == prior.cli_program
            && self.backend == prior.backend
            && self.context == prior.context
    }

    /// Keep observations from the same CLI and execution context. If a
    /// registry read failed, keep previously known project checks unresolved.
    pub fn with_prior(mut self, prior: &Self, scope: CheckScope) -> Self {
        if self.same_cli(prior) {
            self.cards.extend(prior.cards.iter().filter_map(|card| {
                if !scope.includes(&card.id) {
                    return Some(card.clone());
                }
                let project_card = ["native:", "dns:", "trust:"]
                    .iter()
                    .any(|prefix| card.id.starts_with(prefix));
                if !self.project_registry_read && project_card {
                    let mut unchecked = card.clone();
                    unchecked.status = Status::Unknown;
                    unchecked.detail = "The project registry could not be checked.".into();
                    return Some(unchecked);
                }
                None
            }));
        }
        self
    }

    /// Bind authored argv to the executable and non-secret context actually checked.
    pub fn command(&self, args: Vec<String>) -> Result<crate::terminal::CommandSpec, String> {
        if !self.cli_ready() {
            return Err("The CLI has not been checked".into());
        }
        // A bound command runs later in a terminal or from the clipboard, so
        // its PATH keeps only directories no other user can change.
        let context = &self
            .context
            .as_ref()
            .ok_or("Execution context has not been checked")?
            .with_controlled_path()?;
        let compose = if args.first().is_some_and(|s| s == "global")
            && args.get(1).is_some_and(|s| s == "install" || s == "trust")
        {
            Some(context.with_backend("compose")?)
        } else {
            None
        };
        let program = self
            .cli_program
            .clone()
            .ok_or("CLI executable has not been checked")?;
        let mut spec = compose
            .as_ref()
            .unwrap_or(context)
            .bind(&crate::terminal::CommandSpec {
                program: program.clone(),
                args,
            })?;
        // The CLI restarts or starts the daemon by invoking itself and would
        // otherwise prefer whatever `hack` is first on PATH: pin the checked one.
        let at = spec
            .args
            .iter()
            .position(|a| *a == program)
            .ok_or("Bound command lost its executable")?;
        spec.args.insert(at, format!("HACK_MCP_COMMAND={program}"));
        Ok(spec)
    }
    pub fn cli_ready(&self) -> bool {
        self.cards
            .first()
            .is_some_and(|c| c.id == "cli" && c.status == Status::Passed)
    }
}
#[derive(Debug, Clone, Default)]
pub struct Pane {
    pub report: Report,
    pub loading: bool,
    pub action_busy: bool,
    pub refresh_again: bool,
    pub pending_fix: bool,
    pub result: Option<String>,
    pub dns_details_open: bool,
    pub skipped: std::collections::BTreeSet<String>,
    generation: u64,
    started_at: Option<std::time::Instant>,
    /// Start time of the check that observed routing for these targets.
    pub routing_observed_at: Option<std::time::Instant>,
    pub checked_at: Option<std::time::Instant>,
    /// Bumped when the app switches CLI: an action started under the
    /// previous one compares it on completion and is dropped.
    source_epoch: u64,
}
impl Pane {
    pub fn begin(&mut self) -> u64 {
        self.generation += 1;
        self.started_at = Some(std::time::Instant::now());
        self.loading = true;
        if !self.pending_fix {
            self.result = None;
        }
        self.generation
    }
    pub fn finish(&mut self, generation: u64, report: Report) {
        if generation == self.generation {
            self.report = report;
            self.loading = false;
            self.routing_observed_at = self.started_at;
            self.checked_at = Some(std::time::Instant::now());
        }
    }
    /// A later CLI, daemon or login check can carry earlier DNS observations
    /// forward, but it cannot renew their age or change their project identity.
    pub fn finish_scoped(&mut self, generation: u64, report: Report, scope: CheckScope) {
        if !self.is_current(generation) {
            return;
        }
        let mut report = report;
        // Older version reports omit backend. A daemon/login-only check never
        // observed a new one, so keep the last selection for this exact CLI.
        if matches!(scope, CheckScope::Daemon | CheckScope::Login)
            && report.backend.is_none()
            && report.cli_ready()
            && report.cli_program == self.report.cli_program
            && report.cli_version == self.report.cli_version
            && report.context == self.report.context
        {
            report.backend.clone_from(&self.report.backend);
        }
        let keep_routing = !scope.includes("routing") && report.same_cli(&self.report);
        let old_start = self.routing_observed_at;
        let mut report = report.with_prior(&self.report, scope);
        if keep_routing {
            report
                .routing_targets
                .clone_from(&self.report.routing_targets);
        }
        // Docker reads machine Doctor, but skips per-project DNS. Its
        // combined routing result is authoritative only for Compose alone.
        if scope == CheckScope::Docker
            && report
                .cards
                .iter()
                .any(|card| card.id.starts_with("native:") || card.id.starts_with("dns:"))
        {
            report.routing_targets = None;
        }
        self.finish(generation, report);
        if keep_routing {
            self.routing_observed_at = old_start;
        }
    }

    /// The app switched CLI: the report, its bound commands and anything
    /// in flight belong to the previous install. A check still running is
    /// dropped by the generation; an action by [`Self::source_epoch`].
    pub fn source_changed(&mut self) {
        let generation = self.generation + 1;
        let source_epoch = self.source_epoch + 1;
        *self = Self {
            generation,
            source_epoch,
            ..Self::default()
        };
    }

    /// Whether `generation` is the check now expected (not one a later
    /// check or a CLI switch replaced).
    #[must_use]
    pub fn is_current(&self, generation: u64) -> bool {
        generation == self.generation
    }

    #[must_use]
    pub fn source_epoch(&self) -> u64 {
        self.source_epoch
    }

    pub fn skip(&mut self, id: &str) {
        if id != "cli"
            && self
                .report
                .cards
                .iter()
                .any(|c| c.id == id && c.status != Status::Blocked)
        {
            self.skipped.insert(id.into());
        }
    }
}
#[derive(Debug, Clone, Copy)]
pub enum Platform {
    Mac,
    Linux,
    Other,
}
impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

fn evidence(check: Option<&DoctorCheck>) -> (Status, String) {
    match check {
        Some(c) => (
            match c.status.as_str() {
                "ok" => Status::Passed,
                "warn" | "error" => Status::NeedsAttention,
                _ => Status::Unknown,
            },
            c.detail.chars().take(2048).collect(),
        ),
        None => (Status::Unknown, "Check missing; could not confirm".into()),
    }
}
fn check(runs: &[DoctorRun], project: Option<&str>, id: &str) -> (Status, String) {
    // Never borrow another project's evidence. Duplicate conflicting reports fail closed.
    let found: Vec<_> = runs
        .iter()
        .filter(|r| r.project.as_deref() == project)
        .filter_map(|r| r.result.as_ref().ok())
        .flat_map(|r| &r.checks)
        .filter(|c| c.id == id)
        .collect();
    if found.len() == 1 {
        evidence(found.first().copied())
    } else {
        (Status::Unknown, format!("{id}: missing or ambiguous check"))
    }
}
/// Where a shared-home hackd card points: how to give each install its own
/// home.
pub const SHARED_HOME_DOC: &str =
    "https://github.com/hack-dance/hack/blob/next/docs/versions/v5/install.md";
pub const PREVIEW_DAEMON_DOC: &str = "https://github.com/hack-dance/hack/blob/next/docs/versions/v5/guides/desktop-app.md#upgrade-the-preview-daemon";

/// Another install's CLI (`other`) shares this home and its hackd, which
/// runs another version than the app's CLI: the hackd card names it and
/// offers no restart, which would replace that install's daemon.
pub fn mark_shared_home(report: &mut Report, hackd: &str, cli: &str, other: &str) {
    let detail = format!(
        "hackd {hackd} here belongs to {other}, which shares this home with the app's CLI ({cli}). Use {other} in the app, or give each install its own home."
    );
    for card in &mut report.cards {
        if matches!(
            card.id.as_str(),
            "daemon" | "install-shared-home" | "install-daemon-version"
        ) {
            card.status = Status::NeedsAttention;
            card.detail.clone_from(&detail);
            card.remedy = Remedy::Doc(SHARED_HOME_DOC.into());
        }
    }
}

pub(crate) fn card(id: &str, title: &str, evidence: (Status, String), remedy: Remedy) -> Card {
    Card {
        id: id.into(),
        title: title.into(),
        status: evidence.0,
        detail: evidence.1,
        remedy,
        checks: Vec::new(),
    }
}
/// Older CLIs identify their backend through the checks their machine Doctor actually ran.
pub(crate) fn observed_backend(runs: &[DoctorRun]) -> Option<&'static str> {
    let report = runs
        .iter()
        .find(|run| run.project.is_none())?
        .result
        .as_ref()
        .ok()?;
    let has = |id| report.checks.iter().any(|check| check.id == id);
    match (has("native runtime setup"), has("docker daemon")) {
        (true, false) => Some("native"),
        (false, true) => Some("compose"),
        _ => None,
    }
}

/// Docker readiness for the engine Setup itself checks: the machine Doctor
/// run's `docker daemon` check, which runs with the app's checked Docker
/// selectors. A running hackd's `runtime_ok` is not used: it describes the
/// engine selected by the daemon's own environment, which may differ.
fn docker_evidence(runs: &[DoctorRun]) -> (Status, String) {
    let mut checks = runs
        .iter()
        .filter(|r| r.project.is_none())
        .filter_map(|r| r.result.as_ref().ok())
        .flat_map(|r| &r.checks);
    let mut engines = checks.clone().filter(|c| c.id == "docker daemon");
    let engine = engines.next();
    if engines.next().is_some() {
        return (
            Status::Unknown,
            "Doctor returned conflicting Docker engine checks. Check again.".into(),
        );
    }
    if let Some(c) = engine {
        return match evidence(Some(c)) {
            (Status::Passed, _) => (Status::Passed, "Docker reachable".into()),
            (Status::NeedsAttention, detail) => (
                Status::NeedsAttention,
                format!("Docker not reachable; Compose projects only. {detail}"),
            ),
            other => other,
        };
    }
    let reason = checks.find(|c| c.id == "desktop preflight" && c.detail.contains("Docker")).map(|c| c.detail.clone())
        .unwrap_or_else(|| "Doctor returned no Docker engine evidence. Check the selected CLI and backend, then check again.".into());
    (Status::Unknown, reason)
}
pub(crate) fn add_install_checks(
    report: &mut Report,
    observed: Result<crate::models::DoctorReport, String>,
) {
    let checks = match observed {
        Ok(result) => result.checks,
        Err(why) => {
            report.cards.push(card(
                "install-checks",
                "Install checks",
                (Status::Unknown, why),
                Remedy::None,
            ));
            return;
        }
    };
    // A preview cannot run a Doctor repair that replaces the other version.
    let handoff = report
        .cards
        .iter()
        .find(|c| {
            c.id == "daemon" && matches!(&c.remedy, Remedy::Doc(doc) if doc == PREVIEW_DAEMON_DOC)
        })
        .cloned();
    let daemon_unknown = report
        .cards
        .iter()
        .any(|c| c.id == "daemon" && c.status == Status::Unknown);
    let cards = [
        (
            "install-path",
            "CLI on PATH",
            &["doctor", "--fix", "--only", "install-path"][..],
        ),
        (
            "install-capabilities",
            "Desktop and CLI",
            &["update", "--check", "--json", "--observe"][..],
        ),
        (
            "install-shared-home",
            "Shared Hack home",
            &["doctor", "--fix", "--only", "install-shared-home"][..],
        ),
        (
            "install-daemon-version",
            "CLI and hackd versions",
            &["doctor", "--fix", "--only", "install-daemon-version"][..],
        ),
        (
            "install-home-version",
            "Hack home version",
            &["upgrade", "check", "--json"][..],
        ),
        (
            "install-global-stack",
            "Global stack version",
            &["global", "install", "--plan", "--json"][..],
        ),
        (
            "install-leftovers",
            "Leftover daemon state",
            &["doctor", "--fix", "--only", "install-leftovers"][..],
        ),
    ]
    .into_iter()
    .map(|(id, title, command)| {
        if id == "install-daemon-version"
            && let Some(owner) = &handoff
        {
            return card(
                id,
                title,
                (owner.status, owner.detail.clone()),
                owner.remedy.clone(),
            );
        }
        let mut matches = checks.iter().filter(|check| check.id == id);
        let found = matches.next();
        let state = if matches.next().is_none() {
            evidence(found)
        } else {
            (Status::Unknown, format!("Duplicate {id} evidence"))
        };
        let remedy = if state.0 == Status::NeedsAttention
            && !(id == "install-daemon-version" && daemon_unknown)
        {
            Remedy::Review(command.iter().map(|arg| (*arg).into()).collect())
        } else {
            Remedy::None
        };
        card(id, title, state, remedy)
    });
    let after_cli = report
        .cards
        .iter()
        .position(|card| card.id == "cli")
        .map_or(0, |index| index + 1);
    report.cards.splice(after_cli..after_cli, cards);
}

pub(crate) fn boolean(value: Option<bool>, yes: &str, no: &str) -> (Status, String) {
    match value {
        Some(true) => (Status::Passed, yes.into()),
        Some(false) => (Status::NeedsAttention, no.into()),
        None => (Status::Unknown, "Could not confirm".into()),
    }
}

/// Derive setup from fresh observations; exit codes alone never enter this decision.
/// `daemon` is the bare `daemon status --json`, `socket_version` is `/v1/status`.
pub fn derive(
    cli: Result<&str, &str>,
    projects: Option<&ProjectsPayload>,
    socket_version: Option<&str>,
    daemon: Option<&serde_json::Value>,
    runs: &[DoctorRun],
    platform: Platform,
) -> Report {
    derive_for_backend(
        cli,
        projects,
        socket_version,
        daemon,
        runs,
        platform,
        observed_backend(runs),
    )
}

pub(crate) fn derive_for_backend(
    cli: Result<&str, &str>,
    projects: Option<&ProjectsPayload>,
    socket_version: Option<&str>,
    daemon: Option<&serde_json::Value>,
    runs: &[DoctorRun],
    platform: Platform,
    machine_backend: Option<&str>,
) -> Report {
    const DAEMON: (&str, &str) = ("daemon", "hackd");
    const DOCKER: (&str, &str) = ("docker", "Docker · Compose");
    const ROUTING: (&str, &str) = ("routing", "Routing and DNS · Compose");
    const TRUST: (&str, &str) = ("trust", "Certificate trust · Compose");
    let (cli_status, detail) = match cli {
        Ok(v) if supported_cli(v) => (Status::Passed, format!("Hack {v}")),
        Ok(v) => (Status::NeedsAttention, unsupported_cli_detail(v)),
        Err(why) => (
            Status::Unknown,
            format!("Could not check the Hack CLI. {why}"),
        ),
    };
    let mut cards = vec![card(
        "cli",
        "Hack CLI · required",
        (cli_status, detail),
        Remedy::Doc(
            "https://github.com/hack-dance/hack/blob/next/docs/versions/v5/install.md".into(),
        ),
    )];
    if cli_status != Status::Passed {
        cards.extend(
            [DAEMON, DOCKER, ROUTING, TRUST, crate::setup_login::LOGIN]
                .into_iter()
                .map(|(id, title)| {
                    card(
                        id,
                        title,
                        (Status::Blocked, "Waits on step 1: Hack CLI".into()),
                        Remedy::None,
                    )
                }),
        );
        return Report {
            cards,
            force_cli_gate: cli_status == Status::NeedsAttention,
            ..Report::default()
        };
    }
    let native: Vec<_> = projects
        .into_iter()
        .flat_map(|p| &p.projects)
        .filter(|p| p.is_native())
        .collect();
    let native_machine = machine_backend == Some("native");
    let compose = if native_machine {
        projects.is_some_and(|p| p.projects.iter().any(|p| !p.is_native()))
    } else {
        projects.is_none_or(|p| p.projects.is_empty() || p.projects.iter().any(|p| !p.is_native()))
    };
    let running = daemon.and_then(daemon_running);
    // The CLI's own answer for differing versions (`api_compatible`), as the
    // window uses it: compatible versions need nothing.
    let compatible = daemon
        .and_then(|d| d.get("api_compatible"))
        .and_then(serde_json::Value::as_bool);
    let inconsistent = daemon.is_some_and(|d| {
        ["api_ok", "api_reachable"]
            .iter()
            .any(|key| d.get(key).and_then(serde_json::Value::as_bool) == Some(false))
            || d.get("stale").and_then(serde_json::Value::as_bool) == Some(true)
            || d.get("status")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| s != "running")
    });
    let restart = || Remedy::Copy("hack daemon restart".into());
    let (status, detail, remedy) = match (running, cli, socket_version) {
        // Differing versions first: the CLI reports an incompatible daemon
        // as `status: "incompatible"`, `api_ok: false`, so the remedy must
        // come from which side is older, never a blind restart.
        (Some(true), Ok(c), Some(v)) if !v.is_empty() && c != v => {
            if compatible == Some(true) && !inconsistent {
                (
                    Status::Passed,
                    format!("hackd {v}, CLI {c}: compatible"),
                    Remedy::None,
                )
            } else {
                match crate::source::UpdateSide::for_versions(v, c) {
                    crate::source::UpdateSide::Owner => (
                        Status::NeedsAttention,
                        crate::source::mismatch_text(v, c),
                        Remedy::Doc(PREVIEW_DAEMON_DOC.into()),
                    ),
                    // Never restart hackd from an older CLI: that downgrades it.
                    crate::source::UpdateSide::Cli => (
                        Status::NeedsAttention,
                        format!("hackd {v} is newer than CLI {c}; update the CLI"),
                        Remedy::Copy("hack update".into()),
                    ),
                    crate::source::UpdateSide::Daemon => (
                        Status::NeedsAttention,
                        format!("hackd {v} is older than CLI {c}; restart it from your terminal"),
                        restart(),
                    ),
                }
            }
        }
        (Some(true), _, _) if inconsistent || compatible == Some(false) => (
            Status::Unknown,
            "Could not confirm that hackd is ready. Check again.".into(),
            Remedy::None,
        ),
        (Some(true), Ok(_), Some(v)) if !v.is_empty() => {
            (Status::Passed, format!("hackd {v}"), Remedy::None)
        }
        (Some(false), _, _) => (
            Status::NeedsAttention,
            "hackd is not running".into(),
            Remedy::Run(SafeAction::StartDaemon),
        ),
        _ => (
            Status::Unknown,
            "Could not check hackd. Check again.".into(),
            Remedy::None,
        ),
    };
    cards.push(card(DAEMON.0, DAEMON.1, (status, detail), remedy));
    if compose {
        let mut docker = card(
            DOCKER.0,
            DOCKER.1,
            docker_evidence(runs),
            Remedy::Doc("https://docs.docker.com/engine/install/".into()),
        );
        for check in runs
            .iter()
            .filter(|r| r.project.is_none())
            .filter_map(|r| r.result.as_ref().ok())
            .flat_map(|r| &r.checks)
            .filter(|c| {
                matches!(c.id.as_str(), "docker" | "docker compose" | "docker daemon")
                    || c.id.starts_with("docker plugin: ")
            })
        {
            let (status, detail) = evidence(Some(check));
            if check.id == "docker compose"
                && docker.status == Status::Passed
                && status != Status::Passed
            {
                docker.status = status;
                docker.detail = format!("Docker reachable. Compose: {detail}");
            }
            docker.checks.push(Check {
                id: check.id.clone(),
                status,
                detail,
                not_checked: false,
            });
        }
        cards.push(docker);
    }
    if native_machine && compose {
        cards.push(card(
            "install-backend",
            "Setup backend",
            (
                Status::NeedsAttention,
                "Compose projects need a Docker engine check, but the selected CLI returned native runtime checks even with Compose selected. Select a CLI that supports Compose and check again.".into(),
            ),
            Remedy::Doc("https://github.com/hack-dance/hack/blob/next/docs/versions/v5/troubleshooting.md".into()),
        ));
    }
    if native_machine && !compose {
        let mut runtime = card(
            "runtime-native",
            "Native runtime",
            check(runs, None, "native runtime setup"),
            Remedy::Doc(NATIVE_DOC.into()),
        );
        if projects.is_none() {
            let detail =
                "Recheck after hackd can list projects to see whether any also need Docker.";
            runtime.checks.push(Check {
                id: "compose-projects".into(),
                status: Status::Unknown,
                detail: detail.into(),
                not_checked: false,
            });
            if runtime.status == Status::Passed {
                runtime.status = Status::Unknown;
                runtime.detail = format!("Native runtime is ready. {detail}");
                runtime.remedy = Remedy::None;
            }
        }
        cards.push(runtime);
        for (id, title, check_id) in [
            (
                "routing",
                "Routing and DNS · Native",
                "native hack.local route",
            ),
            ("trust", "Certificate trust · Native", "native root trust"),
        ] {
            cards.push(card(
                id,
                title,
                check(runs, None, check_id),
                Remedy::Doc(NATIVE_DOC.into()),
            ));
        }
    }
    for p in &native {
        let state = p
            .native
            .as_ref()
            .filter(|_| p.status != "missing" && p.repo_root.is_some())
            .map(|n| n.status.as_str())
            .unwrap_or("unreadable or missing project");
        cards.push(card(
            &format!("native:{}", p.name),
            &format!("Native runtime · {}", p.name),
            (
                if state == "observed" {
                    Status::Passed
                } else {
                    Status::Unknown
                },
                format!("{state}; native setup documentation"),
            ),
            Remedy::Doc(NATIVE_DOC.into()),
        ));
    }
    if compose {
        let (status, detail, checks) = routing(runs, projects, platform);
        let mut routing_card = card(
            ROUTING.0,
            ROUTING.1,
            (status, detail),
            Remedy::Admin(vec!["global".into(), "install".into()]),
        );
        routing_card.checks = checks;
        cards.push(routing_card);
    }
    for p in &native {
        cards.push(card(
            &format!("dns:{}", p.name),
            &format!("Routing and DNS · {}", p.name),
            check(runs, Some(&p.name), "native host dns"),
            Remedy::Doc(NATIVE_DOC.into()),
        ));
    }
    if compose {
        let mut trust = check(runs, None, "local ca trust");
        if trust.0 != Status::Passed {
            trust.1 = format!(
                "{}; browser may warn. An exported CA alone does not prove browser trust. Older CLIs may not be able to check trust.",
                trust.1
            );
        }
        cards.push(card(
            TRUST.0,
            TRUST.1,
            trust,
            Remedy::Admin(vec!["global".into(), "trust".into()]),
        ));
    }
    for p in &native {
        cards.push(card(
            &format!("trust:{}", p.name),
            &format!("Certificate trust · {}", p.name),
            check(runs, Some(&p.name), "native root trust"),
            Remedy::Doc(NATIVE_DOC.into()),
        ));
    }
    cards.push(crate::setup_login::login_card(daemon, None));
    Report {
        routing_targets: projects.map(routing_targets),
        cards,
        cli_program: cli
            .ok()
            .filter(|v| supported_cli(v))
            .map(|_| "/usr/local/bin/hack".into()),
        cli_version: cli.ok().map(str::to_owned),
        backend: machine_backend.map(str::to_owned),
        context: None,
        force_cli_gate: false,
        project_registry_read: projects.is_some(),
    }
}
fn routing(
    runs: &[DoctorRun],
    projects: Option<&ProjectsPayload>,
    platform: Platform,
) -> (Status, String, Vec<Check>) {
    // Project host suffixes Doctor reported nothing for: it checks only the
    // default domains' resolvers today, so their routing cannot be confirmed
    // and global install would not change that. They are shown as not
    // checked and leave the step's count and state alone.
    let mut unobserved: std::collections::BTreeMap<String, String> = Default::default();
    let mut ids: Vec<String> = match platform {
        Platform::Linux => vec!["linux dns route".into()],
        Platform::Other => return (Status::Unknown, "Unsupported platform".into(), Vec::new()),
        Platform::Mac => {
            let mut domains = std::collections::BTreeSet::from([
                "hack".to_owned(),
                "hack.local".into(),
                "hack.gy".into(),
            ]);
            // Include custom domains reported by doctor, never accept just one of
            // a resolver/dnsmasq pair. Project host suffixes add missing checks.
            for r in runs.iter().filter(|r| r.project.is_none()) {
                if let Ok(report) = &r.result {
                    for c in &report.checks {
                        if let Some(d) =
                            c.id.strip_prefix("resolver:")
                                .or_else(|| c.id.strip_prefix("dnsmasq.conf:"))
                        {
                            domains.insert(d.into());
                        }
                    }
                }
            }
            for p in projects
                .into_iter()
                .flat_map(|p| &p.projects)
                .filter(|p| !p.is_native())
            {
                if let Some(h) = &p.dev_host
                    && !domains.iter().any(|d| h.ends_with(&format!(".{d}")))
                    && let Some((_, suffix)) = h.split_once('.')
                {
                    domains.insert(suffix.into());
                    unobserved
                        .entry(suffix.to_owned())
                        .or_insert_with(|| h.clone());
                }
            }
            let mut v = vec!["dnsmasq:53".into(), "coredns forwarding".into()];
            for d in domains {
                v.push(format!("resolver:{d}"));
                v.push(format!("dnsmasq.conf:{d}"));
            }
            v
        }
    };
    ids.sort();
    let checks: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let (status, mut detail) = check(runs, None, &id);
            let domain = id
                .strip_prefix("resolver:")
                .or_else(|| id.strip_prefix("dnsmasq.conf:"));
            let mut not_checked = false;
            if status == Status::Unknown
                && let Some(host) = domain.and_then(|d| unobserved.get(d))
            {
                not_checked = true;
                detail = format!(
                    "Not checked: Doctor does not check project domains yet, so routing for {host} is not confirmed. This does not block setup."
                );
            }
            Check {
                id,
                status,
                detail,
                not_checked,
            }
        })
        .collect();
    let counted: Vec<&Check> = checks.iter().filter(|c| !c.not_checked).collect();
    let total = counted.len();
    let passed = counted
        .iter()
        .filter(|c| c.status == Status::Passed)
        .count();
    if passed == total {
        return (
            Status::Passed,
            format!("All {total} DNS pieces are set up"),
            checks,
        );
    }
    // A piece known to be missing needs its fix even while another piece
    // could not be checked: the step offers the install command.
    if counted.iter().any(|c| c.status == Status::Unknown)
        && !counted.iter().any(|c| c.status == Status::NeedsAttention)
    {
        return (
            Status::Unknown,
            format!("Confirmed {passed} of {total} DNS pieces"),
            checks,
        );
    }
    (
        Status::NeedsAttention,
        format!("{passed} of {total} DNS pieces are set up"),
        checks,
    )
}

/// Default fixture adapter; no machine reads or actions.
pub fn fixture(
    snapshot: Result<Snapshot, crate::source::SourceError>,
    runs: &[DoctorRun],
) -> Report {
    let daemon = serde_json::json!({"running":false,"service":{"installed":false}});
    derive(
        snapshot
            .as_ref()
            .map(|s| s.cli_version.as_str())
            .map_err(|_| "unreadable"),
        snapshot.as_ref().ok().map(|s| &s.projects),
        snapshot
            .as_ref()
            .ok()
            .and_then(|s| s.daemon.as_ref())
            .map(|d| d.version.as_str()),
        Some(&daemon),
        runs,
        Platform::Linux,
    )
}

/// Explicit preview compatibility range: semver 5.x (including prereleases).
pub(crate) fn supported_cli(version: &str) -> bool {
    semver::Version::parse(version).is_ok_and(|v| v.major == 5)
}

pub fn unsupported_cli_detail(version: &str) -> String {
    format!("Hack {version} is installed. This app needs Hack 5.")
}

/// How old a shown Setup pane's checks may get before they run again.
pub const RECHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// A Setup pane on screen in a visible window checks again once its result
/// is [`RECHECK_EVERY`] old (or it never finished), so a window left open
/// does not keep showing a state that has changed. Never while a check or
/// an action runs.
pub fn should_recheck_periodically(
    setup_shown: bool,
    window_visible: bool,
    pane: &Pane,
    now: std::time::Instant,
) -> bool {
    setup_shown
        && window_visible
        && !pane.loading
        && !pane.action_busy
        && pane
            .checked_at
            .is_none_or(|t| now.saturating_duration_since(t) >= RECHECK_EVERY)
}

/// Focus checks are scoped to visible setup or an outstanding explicit fix.
pub fn should_recheck_on_focus(
    setup_shown: bool,
    pending_fix: bool,
    loading: bool,
    busy: bool,
) -> bool {
    (setup_shown || pending_fix) && !loading && !busy
}

pub use crate::setup_login::{installation_refusal, qualify_login};

/// Whether `hack daemon status --json` says hackd runs. `running` is the
/// CLI's tracked-PID view; a hackd whose API answers (`status: "running"`
/// with `api_ok` or `api_reachable`) runs even without a tracked PID (one
/// started outside the CLI's PID file, for example). `None` when the report
/// says neither.
pub(crate) fn daemon_running(d: &serde_json::Value) -> Option<bool> {
    let flag = |key: &str| d.get(key).and_then(serde_json::Value::as_bool);
    let api_answers = matches!(
        d.get("status").and_then(serde_json::Value::as_str),
        Some("running" | "incompatible")
    ) && (flag("api_ok") == Some(true) || flag("api_reachable") == Some(true));
    match flag("running") {
        Some(true) => Some(true),
        _ if api_answers => Some(true),
        other => other,
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    use crate::models::{DoctorCheck, DoctorReport, ProjectRow, ProjectsPayload};

    #[test]
    fn docker_details_only_use_machine_docker_evidence() {
        let report = DoctorReport {
            checks: vec![
                DoctorCheck {
                    id: "install-global-stack".into(),
                    status: "warn".into(),
                    detail: "old proxy".into(),
                    ..Default::default()
                },
                DoctorCheck {
                    id: "docker daemon".into(),
                    status: "warn".into(),
                    detail: "engine unreachable".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let (status, detail) = docker_evidence(&[DoctorRun::machine(Ok(report))]);
        assert_eq!(status, Status::NeedsAttention);
        assert!(detail.contains("engine unreachable") && !detail.contains("old proxy"));
        let (status, detail) = docker_evidence(&[DoctorRun::machine(Err("unknown flag".into()))]);
        assert_eq!(status, Status::Unknown);
        assert!(!detail.contains("unknown flag"));
    }

    #[test]
    fn native_readiness_requires_known_project_coverage_before_setup_can_pass() {
        let runs = [DoctorRun::machine(Ok(DoctorReport {
            checks: vec![DoctorCheck {
                id: "native runtime setup".into(),
                status: "ok".into(),
                detail: "runtime ready".into(),
                ..DoctorCheck::default()
            }],
            ..DoctorReport::default()
        }))];
        let empty = ProjectsPayload::default();
        for (registry, expected) in [(None, Status::Unknown), (Some(&empty), Status::Passed)] {
            let report = derive(
                Ok("5.0.0-next.30"),
                registry,
                None,
                None,
                &runs,
                Platform::Mac,
            );
            let card = report
                .cards
                .iter()
                .find(|c| c.id == "runtime-native")
                .unwrap();
            assert_eq!(card.status, expected);
            assert_eq!(
                card.checks
                    .iter()
                    .any(|c| c.id == "compose-projects" && c.status == Status::Unknown),
                registry.is_none()
            );
            assert!(report.cards.iter().all(|c| c.id != "docker"));
        }
    }

    #[test]
    fn compose_project_with_native_machine_checks_names_the_backend_mismatch() {
        let project = ProjectsPayload {
            projects: vec![ProjectRow {
                name: "web".into(),
                backend: Some("compose".into()),
                ..ProjectRow::default()
            }],
            ..ProjectsPayload::default()
        };
        let runs = [DoctorRun::machine(Ok(DoctorReport {
            checks: vec![DoctorCheck {
                id: "native runtime setup".into(),
                status: "ok".into(),
                ..DoctorCheck::default()
            }],
            ..DoctorReport::default()
        }))];
        let report = derive(
            Ok("5.0.0"),
            Some(&project),
            None,
            None,
            &runs,
            Platform::Mac,
        );
        let finding = report
            .cards
            .iter()
            .find(|c| c.id == "install-backend")
            .unwrap();
        assert!(!CheckScope::Cli.includes(&finding.id));
        assert!(CheckScope::Docker.includes(&finding.id));
        assert_eq!(finding.status, Status::NeedsAttention);
        assert!(finding.detail.contains("returned native runtime checks"));
        assert!(matches!(finding.remedy, Remedy::Doc(_)));
        assert_eq!(
            report
                .cards
                .iter()
                .find(|c| c.id == "docker")
                .unwrap()
                .status,
            Status::Unknown
        );
    }

    #[test]
    fn preview_setup_explains_which_cli_can_stop_the_daemon() {
        let status = serde_json::json!({
            "status":"incompatible", "running":true, "api_compatible":false,
            "next_step":"hack daemon restart"
        });
        let mut report = derive(
            Ok("5.0.0-next.41"),
            None,
            Some("5.0.0-next.40"),
            Some(&status),
            &[],
            Platform::Mac,
        );
        add_install_checks(
            &mut report,
            Ok(DoctorReport {
                checks: vec![DoctorCheck {
                    id: "install-daemon-version".into(),
                    status: "warn".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        );
        for id in ["daemon", "install-daemon-version"] {
            let card = report.cards.iter().find(|c| c.id == id).unwrap();
            assert_eq!(card.status, Status::NeedsAttention);
            assert!(card.detail.contains("installation that started it"));
            assert_eq!(card.remedy, Remedy::Doc(PREVIEW_DAEMON_DOC.into()));
        }
    }

    #[test]
    fn unreadable_daemon_version_preserves_the_warning_without_a_repair() {
        let status = serde_json::json!({
            "status":"incompatible", "running":true, "api_compatible":false, "version":null
        });
        let mut report = derive(
            Ok("5.0.0-next.41"),
            None,
            None,
            Some(&status),
            &[],
            Platform::Mac,
        );
        add_install_checks(
            &mut report,
            Ok(DoctorReport {
                checks: vec![DoctorCheck {
                    id: "install-daemon-version".into(),
                    status: "warn".into(),
                    detail: "Version unknown".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        );
        let check = report
            .cards
            .iter()
            .find(|card| card.id == "install-daemon-version")
            .unwrap();
        assert_eq!(check.status, Status::NeedsAttention);
        assert_eq!(check.detail, "Version unknown");
        assert_eq!(check.remedy, Remedy::None);
    }

    #[test]
    fn install_findings_keep_their_own_evidence_and_authored_preview() {
        let ids = [
            "install-path",
            "install-capabilities",
            "install-daemon-version",
            "install-shared-home",
            "install-home-version",
            "install-global-stack",
            "install-leftovers",
        ];
        let mut report = Report::default();
        let checks = ids
            .iter()
            .map(|id| DoctorCheck {
                id: (*id).into(),
                status: "warn".into(),
                detail: format!("{id} evidence"),
                ..Default::default()
            })
            .collect();
        add_install_checks(
            &mut report,
            Ok(DoctorReport {
                checks,
                ..Default::default()
            }),
        );
        for id in ids {
            let card = report.cards.iter().find(|c| c.id == id).unwrap();
            assert_eq!(card.status, Status::NeedsAttention);
            assert_eq!(card.detail, format!("{id} evidence"));
            assert!(matches!(card.remedy, Remedy::Review(_)));
            assert!(CheckScope::Cli.includes(id));
        }
    }

    #[test]
    fn cli_only_recheck_preserves_the_original_dns_observation() {
        let mut pane = Pane::default();
        let ready = crate::setup_fixtures::load("ready").unwrap();
        let generation = pane.begin();
        pane.finish(generation, ready.clone());
        let old = std::time::Instant::now() - RECHECK_EVERY;
        pane.routing_observed_at = Some(old);
        let mut cli = ready.clone();
        cli.cards.retain(|card| card.id == "cli");
        cli.routing_targets = None;
        let generation = pane.begin();
        pane.finish_scoped(generation, cli, CheckScope::Cli);
        assert_eq!(pane.routing_observed_at, Some(old));
        assert_eq!(pane.report.routing_targets, ready.routing_targets);
        assert_eq!(pane.report.cards, ready.cards);
    }

    #[test]
    fn docker_only_check_cannot_confirm_dns_for_a_new_native_project() {
        let mut pane = Pane::default();
        let mut report = crate::setup_fixtures::load("native-unknown").unwrap();
        assert!(report.routing_targets.is_some());
        report
            .cards
            .retain(|card| CheckScope::Docker.includes(&card.id));
        assert!(report.cards.iter().all(|card| !card.id.starts_with("dns:")));
        let generation = pane.begin();
        pane.finish_scoped(generation, report, CheckScope::Docker);
        assert!(pane.report.routing_targets.is_none());
    }

    #[test]
    fn cached_routing_requires_the_same_registered_projects() {
        let row = |name: &str| ProjectRow {
            name: name.into(),
            repo_root: Some(format!("/work/{name}")),
            dev_host: Some(format!("{name}.example.test")),
            backend: Some("native".into()),
            ..Default::default()
        };
        let mut projects = ProjectsPayload {
            projects: vec![row("shop"), row("api")],
            ..Default::default()
        };
        let checked = derive(Ok("5.0.0"), Some(&projects), None, None, &[], Platform::Mac);
        projects.projects.reverse();
        assert!(checked.routing_matches(&projects));
        projects.projects.push(row("worker"));
        assert!(!checked.routing_matches(&projects));
        projects.projects.pop();
        projects.projects[0].repo_root = Some("/work/moved".into());
        assert!(!checked.routing_matches(&projects));
        projects.projects[0] = row("api");
        projects.projects[0].dev_host = Some("api.changed.test".into());
        assert!(!checked.routing_matches(&projects));
        projects.projects.remove(0);
        assert!(!checked.routing_matches(&projects));
        assert!(!Report::default().routing_matches(&ProjectsPayload::default()));
    }

    #[test]
    fn a_project_suffix_doctor_does_not_check_is_not_checked_and_does_not_count() {
        let ok = |id: &str| DoctorCheck {
            native_pool: None,
            id: id.into(),
            status: "ok".into(),
            detail: String::new(),
            fix: None,
        };
        let mut checks = vec![ok("dnsmasq:53"), ok("coredns forwarding")];
        for d in ["hack", "hack.local", "hack.gy"] {
            checks.push(ok(&format!("resolver:{d}")));
            checks.push(ok(&format!("dnsmasq.conf:{d}")));
        }
        let runs = [DoctorRun::machine(Ok(DoctorReport {
            checks,
            summary: vec![],
        }))];
        let projects = ProjectsPayload {
            projects: vec![ProjectRow {
                name: "shop".into(),
                dev_host: Some("shop.example.test".into()),
                ..ProjectRow::default()
            }],
            ..ProjectsPayload::default()
        };
        let (status, detail, checks) = routing(&runs, Some(&projects), Platform::Mac);
        // The project's own domain is shown, as not checked, and neither
        // lowers the count nor blocks the step.
        assert_eq!(status, Status::Passed);
        assert_eq!(detail, "All 8 DNS pieces are set up");
        let project: Vec<_> = checks.iter().filter(|c| c.not_checked).collect();
        assert_eq!(project.len(), 2, "its resolver and dnsmasq pieces");
        assert!(project.iter().all(|c| c.detail.starts_with("Not checked")
            && c.detail.contains("shop.example.test")
            && !c.detail.contains(".md")));
        assert_eq!(routing(&runs, None, Platform::Mac).0, Status::Passed);
    }

    #[test]
    fn a_missing_piece_offers_its_fix_even_beside_an_unchecked_one() {
        let doctor = |id: &str, status: &str| DoctorCheck {
            native_pool: None,
            id: id.into(),
            status: status.into(),
            detail: String::new(),
            fix: None,
        };
        let mut checks = vec![
            doctor("dnsmasq:53", "ok"),
            doctor("coredns forwarding", "ok"),
        ];
        for d in ["hack", "hack.local", "hack.gy"] {
            // The resolver file for hack.local is missing; brew could not run
            // for one dnsmasq piece.
            let resolver = if d == "hack.local" { "error" } else { "ok" };
            checks.push(doctor(&format!("resolver:{d}"), resolver));
            let dnsmasq = if d == "hack.gy" { "unknown" } else { "ok" };
            checks.push(doctor(&format!("dnsmasq.conf:{d}"), dnsmasq));
        }
        let runs = [DoctorRun::machine(Ok(DoctorReport {
            checks,
            summary: vec![],
        }))];
        let (status, detail, _) = routing(&runs, None, Platform::Mac);
        assert_eq!(
            status,
            Status::NeedsAttention,
            "so the step offers its command"
        );
        assert_eq!(detail, "6 of 8 DNS pieces are set up");
    }

    #[test]
    fn the_selection_line_names_the_engine_only_when_reported() {
        let mut report = Report {
            cli_program: Some("/usr/local/bin/hack".into()),
            cli_version: Some("5.0.0".into()),
            ..Report::default()
        };
        assert_eq!(
            report.selection_label().as_deref(),
            Some("/usr/local/bin/hack · Hack 5.0.0")
        );
        report.backend = Some("compose".into());
        assert_eq!(
            report.selection_label().as_deref(),
            Some("/usr/local/bin/hack · Hack 5.0.0 · compose")
        );
    }
}

#[cfg(test)]
mod pane_tests {
    use super::*;

    #[test]
    fn a_shown_setup_pane_checks_again_after_ten_minutes() {
        let now = std::time::Instant::now();
        let mut pane = Pane::default();
        assert!(
            should_recheck_periodically(true, true, &pane, now),
            "never finished"
        );
        let generation = pane.begin();
        assert!(
            !should_recheck_periodically(true, true, &pane, now),
            "a check runs"
        );
        pane.finish(generation, Report::default());
        let at = pane.checked_at.expect("finished");
        let later = at + RECHECK_EVERY;
        assert!(!should_recheck_periodically(
            true,
            true,
            &pane,
            at + RECHECK_EVERY - std::time::Duration::from_secs(1)
        ));
        assert!(should_recheck_periodically(true, true, &pane, later));
        assert!(
            !should_recheck_periodically(false, true, &pane, later),
            "another pane"
        );
        assert!(
            !should_recheck_periodically(true, false, &pane, later),
            "hidden window"
        );
        pane.action_busy = true;
        assert!(
            !should_recheck_periodically(true, true, &pane, later),
            "an action runs"
        );
    }

    #[test]
    fn a_cli_switch_drops_the_report_and_anything_in_flight() {
        let mut pane = Pane::default();
        let generation = pane.begin();
        pane.action_busy = true;
        pane.pending_fix = true;
        let epoch = pane.source_epoch();
        pane.source_changed();
        assert!(!pane.loading && !pane.action_busy && !pane.pending_fix);
        assert_ne!(
            pane.source_epoch(),
            epoch,
            "an action started before is dropped"
        );
        // A check started under the previous CLI does not land.
        let old = Report {
            cards: vec![card(
                "cli",
                "Hack CLI",
                (Status::Passed, String::new()),
                Remedy::Doc(String::new()),
            )],
            ..Report::default()
        };
        pane.finish(generation, old);
        assert!(pane.report.cards.is_empty());
        // A new check does.
        let next = pane.begin();
        assert_ne!(next, generation);
    }
}

#[cfg(test)]
mod shared_home_tests {
    use super::*;

    #[test]
    fn a_shared_hackd_is_named_and_never_offered_a_restart() {
        let mut report = Report {
            cards: vec![card(
                "daemon",
                "hackd",
                (
                    Status::NeedsAttention,
                    "hackd 4.2.1 is older than CLI 5.0.0".into(),
                ),
                Remedy::Copy("hack daemon restart".into()),
            )],
            ..Report::default()
        };
        mark_shared_home(&mut report, "4.2.1", "5.0.0", "hack 4.2.1 (stable)");
        let card = &report.cards[0];
        assert!(card.detail.contains("hack 4.2.1 (stable)") && card.detail.contains("5.0.0"));
        assert!(!matches!(
            card.remedy,
            Remedy::Copy(_) | Remedy::Run(_) | Remedy::Admin(_)
        ));
    }
}
