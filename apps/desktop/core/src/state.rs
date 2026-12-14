//! Display state of a project, derived from a project row plus what this app
//! knows about its own in-flight action and the last action result.
//!
//! This derivation exists only until the CLI reports a `state` field itself
//! (design request R2). Rules, in order:
//! 1. An action this app is running wins (`Starting` / `Stopping`).
//! 2. Always-on gave up, the checkout is missing, or the config has an input
//!    diagnostic → `NeedsAttention`.
//! 3. The last `up` reported failed services, or a defined service exited
//!    non-zero and none run → `FailedStart`.
//! 4. Runtime unreadable → `Unknown` (never `Stopped`).
//! 5. An observed native start can still be warming after containers start.
//! 6. Some but not all defined services running, or one unhealthy →
//!    `Degraded`; all running → `Running`; none → `Stopped`.

use crate::models::{NativePs, ProjectRow};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProjectState {
    Stopped,
    Starting,
    /// Native `ps` reports a live startup still waiting for readiness.
    Warming,
    /// `exited_ok`: services that exited 0 while the rest run. Their
    /// completion role is unknown until the CLI reports it (design R2).
    Running {
        uptime: Option<String>,
        exited_ok: Vec<String>,
    },
    Degraded {
        down: Vec<String>,
    },
    Stopping,
    FailedStart {
        services: Vec<String>,
    },
    NeedsAttention {
        reason: String,
    },
    Unknown {
        reason: String,
    },
}

impl ProjectState {
    /// Short label for the state pill.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Stopped => "Stopped".into(),
            Self::Starting => "Starting…".into(),
            Self::Warming => "Warming…".into(),
            Self::Running { exited_ok, .. } if !exited_ok.is_empty() => {
                format!("Running · {} exited (0)", exited_ok.join(", "))
            }
            Self::Running {
                uptime: Some(u), ..
            } => format!("Running · {u}"),
            Self::Running { uptime: None, .. } => "Running".into(),
            Self::Degraded { down } => format!("Degraded · {} down", down.join(", ")),
            Self::Stopping => "Stopping…".into(),
            Self::FailedStart { services } => {
                format!("Failed to start: {}", services.join(", "))
            }
            Self::NeedsAttention { .. } => "Needs attention".into(),
            Self::Unknown { .. } => "Status unknown".into(),
        }
    }

    /// Sidebar group: running-like states go under "Running".
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Running { .. }
                | Self::Degraded { .. }
                | Self::Starting
                | Self::Warming
                | Self::Stopping
        )
    }

    #[must_use]
    pub fn tone(&self) -> Tone {
        match self {
            Self::Running { .. } => Tone::Ok,
            Self::Degraded { .. } => Tone::Warn,
            Self::Starting | Self::Warming | Self::Stopping => Tone::Busy,
            Self::FailedStart { .. } | Self::NeedsAttention { .. } => Tone::Error,
            Self::Stopped | Self::Unknown { .. } => Tone::Idle,
        }
    }

    /// Which actions the header offers in this state.
    #[must_use]
    pub fn actions(&self) -> &'static [Action] {
        match self {
            Self::Stopped | Self::Unknown { .. } => &[Action::Start],
            Self::Starting => &[Action::Stop],
            Self::Running { .. } | Self::Degraded { .. } => {
                &[Action::Open, Action::Restart, Action::Stop]
            }
            Self::Warming | Self::Stopping => &[],
            Self::FailedStart { .. } | Self::NeedsAttention { .. } => {
                &[Action::Start, Action::Stop]
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    Ok,
    Warn,
    Busy,
    Error,
    Idle,
}

/// v0 project actions. Each maps to exactly one CLI command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Stop,
    Restart,
    Open,
}

impl Action {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Open => "Open",
        }
    }

    /// CLI arguments (after `hack`), run with `--path <repo_root>`.
    #[must_use]
    pub fn cli_args(self) -> &'static [&'static str] {
        match self {
            Self::Start => &["up", "--detach", "--json", "--no-interactive"],
            Self::Stop => &["down", "--json", "--no-interactive"],
            Self::Restart => &["restart", "--json", "--no-interactive"],
            Self::Open => &["open", "--json", "--no-interactive"],
        }
    }
}

/// What the app itself knows beyond the row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalContext {
    pub in_flight: Option<Action>,
    /// Failed services from the last `up`/`restart` this app ran.
    pub last_failed: Vec<String>,
    /// Container executions confirmed stopped by a service action in this session.
    pub(crate) service_stops: std::collections::BTreeMap<String, ServiceStopEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServiceStopEvidence {
    pub started_at: String,
    pub stopped_at: String,
}

/// A native owner can still be starting containers or waiting for health.
/// Compose container ownership and display strings are independent of this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeStartup {
    Starting,
    Warming,
}

fn native_startup(ps: &NativePs, item: &crate::models::NativePsItem) -> Option<NativeStartup> {
    if !ps.warming() || item.exit_code.is_some() || item.health.as_deref() == Some("unhealthy") {
        return None;
    }
    match item.state.as_str() {
        // A restart policy takes effect only after an exit. Preserve "restarting".
        "created" => Some(NativeStartup::Starting),
        "absent"
            if item.container_id.is_none()
                && matches!(ps.phase.as_deref(), Some("preparing" | "restoring")) =>
        {
            Some(NativeStartup::Starting)
        }
        // Match the per-service rule in displayNativeServiceRows.
        "running"
            if item.readiness.as_deref() == Some("healthy")
                && item.health.as_deref() != Some("healthy") =>
        {
            Some(NativeStartup::Warming)
        }
        _ => None,
    }
}

/// One service row for the Services table.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ServiceView {
    pub name: String,
    pub running: bool,
    pub status: String,
    pub exit_code: Option<i32>,
    /// Exited 0 and not running: never "down", but its completion role is
    /// unknown until the CLI reports it (shown as "exited (0)").
    pub completed: bool,
    /// A container (or native observation) exists for it. A defined service
    /// with none may simply be in an inactive Compose profile.
    pub created: bool,
    pub route: Option<String>,
    #[serde(skip)]
    pub compose_container: bool,
    #[serde(skip)]
    pub native_startup: Option<NativeStartup>,
    #[serde(skip)]
    pub intentionally_stopped: bool,
}

impl ServiceView {
    /// A service with evidence of being down: it has a container that is
    /// not running and did not exit 0. A defined service that was never
    /// created is not counted: it may sit in an inactive profile, and which
    /// services are expected is only known once the CLI reports it (R2).
    #[must_use]
    pub fn is_down(&self) -> bool {
        self.created
            && !self.running
            && !self.completed
            && !self.intentionally_stopped
            && self.native_startup.is_none()
    }
}

#[must_use]
pub fn services(row: &ProjectRow) -> Vec<ServiceView> {
    services_with_stops(row, &Default::default())
}

pub(crate) fn services_with_stops(row: &ProjectRow, local: &LocalContext) -> Vec<ServiceView> {
    if let Some(ps) = row.native.as_ref().filter(|_| row.is_native()) {
        // Only a record that names its failed services makes the others
        // "stopped with the run"; one that names none keeps every row as is.
        let names_failed = !ps.failed_services().is_empty();
        let mut out: Vec<ServiceView> = ps
            .items
            .iter()
            .map(|i| {
                let running = i.state == "running";
                // After a failure record, the service it names carries its
                // reason (`not ready`, `exited (1)`, ...). Every other
                // stopped container was stopped with the run: `stopped`,
                // its exit code (the stop's) not a failure of its own.
                let reason = ps.failure_reason(&i.service);
                let failed_here = reason.is_some();
                let stopped_with_run = names_failed && !running && !failed_here;
                let native_startup = native_startup(ps, i);
                let status = match (reason, native_startup, &i.health) {
                    (Some(reason), _, _) => reason,
                    (None, _, _) if stopped_with_run => "stopped".into(),
                    (None, Some(NativeStartup::Starting), _) => "starting".into(),
                    (None, Some(NativeStartup::Warming), _) => "warming".into(),
                    (None, None, Some(h)) => format!("{} ({h})", i.state),
                    (None, None, None) => i.state.clone(),
                };
                // The failed service shows the record's own exit code (with
                // `exited` only), never the stop's: a `not ready` service the
                // run's cleanup stopped would otherwise read `exited 137`.
                let exit_code = if failed_here {
                    ps.failure.as_ref().and_then(|f| {
                        f.exit_code
                            .filter(|_| f.reason.as_deref() == Some("exited"))
                    })
                } else {
                    i.exit_code
                        .filter(|&code| !stopped_with_run && (i.state == "exited" || code != 0))
                };
                ServiceView {
                    created: true,
                    compose_container: false,
                    // Stopped with the run, not by a failure of its own.
                    intentionally_stopped: stopped_with_run,
                    name: i.service.clone(),
                    running,
                    status,
                    exit_code,
                    completed: i.state == "exited" && exit_code == Some(0),
                    native_startup,
                    route: row
                        .service_hosts
                        .get(&i.service)
                        .and_then(|h| h.first().cloned()),
                }
            })
            .collect();
        out.sort_by(|a, b| b.is_down().cmp(&a.is_down()).then(a.name.cmp(&b.name)));
        return out;
    }
    let mut names: Vec<String> = row.defined_services.clone();
    if let Some(rt) = &row.runtime {
        for s in &rt.services {
            if !names.contains(&s.service) {
                names.push(s.service.clone());
            }
        }
    }
    let mut out: Vec<ServiceView> = names
        .into_iter()
        .map(|name| {
            let containers = row
                .runtime
                .as_ref()
                .and_then(|rt| rt.services.iter().find(|s| s.service == name))
                .map(|s| s.containers.as_slice())
                .unwrap_or_default();
            let running = containers.iter().any(|c| c.is_running());
            let failed = containers.iter().find(|c| {
                !explicitly_stopped(c, local)
                    && !stop_evidence_pending(c, local)
                    && (c.exit_code().is_some_and(|code| code != 0)
                        || matches!(c.state.as_str(), "dead" | "restarting"))
            });
            let representative = containers
                .iter()
                .find(|c| c.is_running())
                .or(failed)
                .or_else(|| containers.iter().find(|c| !explicitly_stopped(c, local)))
                .or_else(|| containers.first());
            let awaiting_stop_evidence = !running
                && failed.is_none()
                && containers.iter().any(|c| stop_evidence_pending(c, local));
            let exit_code = representative
                .filter(|_| !awaiting_stop_evidence)
                .and_then(|c| c.exit_code());
            let intentionally_stopped = containers.iter().any(|c| explicitly_stopped(c, local))
                && containers.iter().all(|c| {
                    explicitly_stopped(c, local)
                        || (c.state.eq_ignore_ascii_case("exited") && c.exit_code() == Some(0))
                });
            ServiceView {
                created: representative.is_some(),
                native_startup: None,
                compose_container: !row.is_native()
                    && representative.is_some()
                    && containers.iter().all(|c| c.is_compose_service_container()),
                intentionally_stopped,
                completed: !running
                    && !intentionally_stopped
                    && representative.is_some()
                    && containers.iter().all(|c| {
                        c.state.eq_ignore_ascii_case("exited") && c.exit_code() == Some(0)
                    }),
                route: row
                    .service_hosts
                    .get(&name)
                    .and_then(|h| h.first().cloned()),
                running,
                status: if intentionally_stopped {
                    "Stopped".into()
                } else if awaiting_stop_evidence {
                    "Status unknown".into()
                } else {
                    representative.map_or_else(|| "not created".into(), |c| c.status.clone())
                },
                exit_code,
                name,
            }
        })
        .collect();
    // Down services first, then by name.
    out.sort_by(|a, b| b.is_down().cmp(&a.is_down()).then(a.name.cmp(&b.name)));
    out
}

fn explicitly_stopped(container: &crate::models::Container, local: &LocalContext) -> bool {
    container.state.eq_ignore_ascii_case("exited")
        && container
            .id
            .as_ref()
            .and_then(|id| local.service_stops.get(id))
            .zip(container.started_at.as_ref())
            .is_some_and(|(receipt, started_at)| started_at == &receipt.started_at)
}

fn stop_evidence_pending(container: &crate::models::Container, local: &LocalContext) -> bool {
    container.state.eq_ignore_ascii_case("exited")
        && container.started_at.is_none()
        && container
            .id
            .as_ref()
            .is_some_and(|id| local.service_stops.contains_key(id))
}

#[must_use]
pub fn derive(row: &ProjectRow, local: &LocalContext) -> ProjectState {
    match local.in_flight {
        Some(Action::Start | Action::Restart) => return ProjectState::Starting,
        Some(Action::Stop) => return ProjectState::Stopping,
        Some(Action::Open) | None => {}
    }
    if let Some(a) = &row.autostart
        && a.state == "needs_attention"
    {
        return ProjectState::NeedsAttention {
            reason: format!(
                "Always-on stopped trying after {} failures",
                a.failures.count
            ),
        };
    }
    if row.status == "missing" {
        return ProjectState::NeedsAttention {
            reason: "The project folder is missing".into(),
        };
    }
    if row.is_native() {
        // Listed, its `hack ps` not back yet, and no earlier observation.
        if row.native_pending && row.native.is_none() {
            return ProjectState::Unknown {
                reason: "Reading native status…".into(),
            };
        }
        return native_state(row.native.as_ref());
    }
    if let Some(d) = &row.input_diagnostic {
        return ProjectState::NeedsAttention {
            reason: d.message.clone(),
        };
    }
    match row.status.as_str() {
        "running" | "stopped" => {}
        "unknown" | "unavailable" => {
            return ProjectState::Unknown {
                reason: "The container runtime could not be read".into(),
            };
        }
        // Missing or unfamiliar status: no evidence, so not "stopped".
        "" => {
            return ProjectState::Unknown {
                reason: "The CLI reported no status".into(),
            };
        }
        other => {
            return ProjectState::Unknown {
                reason: format!("Unrecognised status {other:?}"),
            };
        }
    }

    let svcs = services_with_stops(row, local);
    let running: Vec<&ServiceView> = svcs.iter().filter(|s| s.running).collect();
    let mut failed_exit: Vec<String> = svcs
        .iter()
        .filter(|s| !s.running && !s.intentionally_stopped && s.exit_code.is_some_and(|c| c != 0))
        .map(|s| s.name.clone())
        .collect();
    // Docker's summary counts only `running`. A crash loop or a dead
    // container is failure evidence even when the summary says stopped.
    let mut uncertain = Vec::new();
    for service in row.runtime.iter().flat_map(|r| &r.services) {
        for c in &service.containers {
            if stop_evidence_pending(c, local) {
                uncertain.push(service.service.clone());
                continue;
            }
            match c.state.to_ascii_lowercase().as_str() {
                "restarting" | "dead" => failed_exit.push(service.service.clone()),
                "exited"
                    if !explicitly_stopped(c, local)
                        && c.exit_code().is_some_and(|code| code != 0) =>
                {
                    failed_exit.push(service.service.clone())
                }
                "running" | "exited" => {}
                _ => uncertain.push(service.service.clone()),
            }
        }
    }
    failed_exit.sort();
    failed_exit.dedup();

    // The CLI named these as failed: trust that, created or not.
    if !local.last_failed.is_empty()
        && local.last_failed.iter().any(|f| {
            !svcs
                .iter()
                .any(|s| &s.name == f && (s.running || s.intentionally_stopped))
        })
    {
        return ProjectState::FailedStart {
            services: local.last_failed.clone(),
        };
    }
    if running.is_empty() {
        if !failed_exit.is_empty() {
            return ProjectState::FailedStart {
                services: failed_exit,
            };
        }
        if !uncertain.is_empty() {
            return ProjectState::Unknown {
                reason: format!("Containers are not stopped: {}", uncertain.join(", ")),
            };
        }
        // Summary rows carry counts, not services.
        if row.running_container_count.unwrap_or(0) > 0 || row.status == "running" {
            return ProjectState::Running {
                uptime: None,
                exited_ok: vec![],
            };
        }
        return ProjectState::Stopped;
    }
    let unhealthy = row
        .runtime
        .iter()
        .flat_map(|rt| rt.services.iter())
        .filter(|s| s.containers.iter().any(|c| c.is_unhealthy()))
        .map(|s| s.service.clone());
    let mut down: Vec<String> = svcs
        .iter()
        .filter(|s| s.is_down())
        .map(|s| s.name.clone())
        .chain(unhealthy)
        .chain(failed_exit)
        .chain(uncertain)
        .collect();
    down.sort();
    down.dedup();
    if down.is_empty() {
        let uptime = row
            .runtime
            .iter()
            .flat_map(|rt| rt.services.iter())
            .flat_map(|s| s.containers.iter())
            .find_map(|c| c.uptime().map(str::to_owned));
        let exited_ok = svcs
            .iter()
            .filter(|s| s.completed)
            .map(|s| s.name.clone())
            .collect();
        ProjectState::Running { uptime, exited_ok }
    } else {
        ProjectState::Degraded { down }
    }
}

/// Map native `hack ps --json` `data.status` (and items) to a display state.
#[must_use]
pub fn native_state(ps: Option<&NativePs>) -> ProjectState {
    let Some(ps) = ps else {
        return ProjectState::Unknown {
            reason: "Native status was not read".into(),
        };
    };
    let unknown = |why: &str| ProjectState::Unknown {
        reason: format!("Native runtime: {why}"),
    };
    match ps.status.as_str() {
        "not_started" => ProjectState::Stopped,
        "pending" => ProjectState::Starting,
        "runtime_degraded" => ProjectState::Degraded {
            down: native_down(ps),
        },
        "observed" => {
            // A failure after `up` returned stops the whole run: every
            // container is stopped, but only the services the record names
            // failed (their reason: `NativePs::failure_reason`).
            let failed = ps.failed_services();
            if !failed.is_empty() {
                let running_other = ps
                    .items
                    .iter()
                    .any(|i| i.state == "running" && !failed.contains(&i.service));
                return if running_other {
                    let mut down = native_down(ps);
                    down.extend(failed);
                    down.sort();
                    down.dedup();
                    ProjectState::Degraded { down }
                } else {
                    ProjectState::FailedStart { services: failed }
                };
            }
            let down = native_down(ps);
            // A preparing or restoring owner can report no containers yet.
            // Never obscure a failed or unhealthy service with a warm-up label.
            if ps.warming() && down.is_empty() {
                ProjectState::Warming
            } else if ps.items.is_empty() {
                ProjectState::Stopped
            } else if down.is_empty() {
                let exited_ok = ps
                    .items
                    .iter()
                    .filter(|i| i.state == "exited" && i.exit_code == Some(0))
                    .map(|i| i.service.clone())
                    .collect();
                ProjectState::Running {
                    uptime: None,
                    exited_ok,
                }
            } else if !ps.items.iter().any(|i| i.state == "running") {
                ProjectState::FailedStart { services: down }
            } else {
                ProjectState::Degraded { down }
            }
        }
        "provider_pin_changed" => ProjectState::NeedsAttention {
            reason: "The native runtime provider changed; run hack doctor".into(),
        },
        "runtime_not_running" => unknown("not running"),
        "runtime_busy" => unknown("busy"),
        "owner_unconfirmed" => unknown("owner not confirmed"),
        other => unknown(other),
    }
}

fn native_down(ps: &NativePs) -> Vec<String> {
    let mut down: Vec<String> = ps
        .items
        .iter()
        .filter(|i| {
            // A completed goal describes what we want. Only exit 0 proves it.
            let completed = i.state == "exited" && i.exit_code == Some(0);
            let starting = native_startup(ps, i) == Some(NativeStartup::Starting);
            (i.state != "running" && !completed && !starting)
                || i.health.as_deref() == Some("unhealthy")
        })
        .map(|i| i.service.clone())
        .collect();
    down.sort();
    down.dedup();
    down
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;

    fn row(name: &str) -> ProjectRow {
        fixtures::project(fixtures::Fixture::Running)
            .projects
            .into_iter()
            .find(|p| p.name == name)
            .unwrap()
    }

    #[test]
    fn running_has_uptime() {
        let s = derive(&row("storefront"), &LocalContext::default());
        assert_eq!(
            s,
            ProjectState::Running {
                uptime: Some("2 hours".into()),
                exited_ok: vec![],
            }
        );
        assert_eq!(s.actions(), &[Action::Open, Action::Restart, Action::Stop]);
    }

    #[test]
    fn in_flight_action_wins() {
        let local = LocalContext {
            in_flight: Some(Action::Stop),
            ..LocalContext::default()
        };
        assert_eq!(derive(&row("storefront"), &local), ProjectState::Stopping);
    }

    #[test]
    fn unfamiliar_or_missing_status_is_unknown() {
        for status in ["", "unregistered", "something_new"] {
            let mut r = row("storefront");
            r.status = status.into();
            assert!(
                matches!(
                    derive(&r, &LocalContext::default()),
                    ProjectState::Unknown { .. }
                ),
                "{status:?}"
            );
        }
    }

    #[test]
    fn unknown_is_not_stopped() {
        let mut r = row("storefront");
        r.status = "unknown".into();
        r.runtime = None;
        assert!(matches!(
            derive(&r, &LocalContext::default()),
            ProjectState::Unknown { .. }
        ));
    }

    #[test]
    fn every_fixture_state_derives_as_designed() {
        use fixtures::Fixture::*;
        let cases = [
            (Stopped, "Stopped"),
            (Running, "Running · 2 hours"),
            (Degraded, "Degraded · worker down"),
            (FailedStart, "Failed to start: api, worker"),
            (NeedsAttention, "Needs attention"),
        ];
        for (fx, label) in cases {
            let p = fixtures::project(fx);
            let sel = fixtures::selected(fx);
            let r = p.projects.iter().find(|r| r.name == sel).unwrap();
            assert_eq!(
                derive(r, &fixtures::local(fx)).label(),
                label,
                "fixture {fx:?}"
            );
        }
        let s = fixtures::project(Starting);
        let r = s
            .projects
            .iter()
            .find(|r| r.name == fixtures::selected(Starting))
            .unwrap();
        assert_eq!(
            derive(r, &fixtures::local(Starting)),
            ProjectState::Starting
        );
    }

    #[test]
    fn completed_one_shot_is_not_down() {
        let mut r = row("storefront");
        let rt = r.runtime.as_mut().unwrap();
        rt.services[1].containers[0].state = "exited".into();
        rt.services[1].containers[0].status = "Exited (0) 2 hours ago".into();
        let st = derive(&r, &LocalContext::default());
        assert_eq!(st.label(), "Running · db exited (0)");
        assert!(matches!(st, ProjectState::Running { .. }));
    }

    #[test]
    fn a_native_project_can_be_warming_before_and_after_its_containers_start() {
        let mut ps: NativePs = serde_json::from_str(
            r#"{"status":"observed","phase":"preparing","readiness":"warming","items":[]}"#,
        )
        .unwrap();
        assert_eq!(native_state(Some(&ps)), ProjectState::Warming);
        ps = serde_json::from_str(
            r#"{"status":"observed","phase":"started-observed","readiness":"warming",
              "items":[
                {"service":"web","state":"running","health":"starting","readiness":"healthy"},
                {"service":"api","state":"running","health":null,"readiness":"healthy"},
                {"service":"db","state":"running","health":"healthy","readiness":"healthy"},
                {"service":"worker","state":"running","health":"starting","readiness":"started"},
                {"service":"migrate","state":"exited","exitCode":0,"readiness":"completed"}]}"#,
        )
        .unwrap();
        let mut row = ProjectRow {
            backend: Some("native".into()),
            native: Some(ps),
            ..ProjectRow::default()
        };
        let state = derive(&row, &LocalContext::default());
        assert_eq!(state, ProjectState::Warming);
        assert!(state.is_active());
        assert_eq!(state.tone(), Tone::Busy);
        assert!(state.actions().is_empty());
        let views = services(&row);
        let warming: Vec<_> = views
            .iter()
            .filter(|s| s.status == "warming" && s.running && !s.is_down())
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(warming, ["api", "web"]);

        let ps = row.native.as_mut().unwrap();
        ps.readiness = Some("ready".into());
        ps.items[0].health = Some("healthy".into());
        ps.items[1].health = Some("healthy".into());
        assert!(matches!(
            native_state(Some(ps)),
            ProjectState::Running { .. }
        ));
        assert!(services(&row).iter().all(|s| s.status != "warming"));
    }

    fn warming_row() -> ProjectRow {
        ProjectRow {
            backend: Some("native".into()),
            native: Some(
                serde_json::from_str(
                    r#"{"status":"observed","readiness":"warming","phase":"preparing","items":[
                     {"service":"api","state":"absent","container":null},
                     {"service":"db","state":"absent","container":null}]}"#,
                )
                .unwrap(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn only_unallocated_containers_during_preparation_can_be_absent_and_starting() {
        for phase in ["preparing", "restoring"] {
            let mut row = warming_row();
            row.native.as_mut().unwrap().phase = Some(phase.into());
            assert_eq!(native_state(row.native.as_ref()), ProjectState::Warming);
            assert!(
                services(&row)
                    .iter()
                    .all(|s| s.status == "starting" && !s.is_down())
            );
            row.native.as_mut().unwrap().items[1].state = "running".into();
            assert_eq!(native_state(row.native.as_ref()), ProjectState::Warming);
            row.native.as_mut().unwrap().items[0].container_id = Some("allocated".into());
            assert_eq!(
                native_state(row.native.as_ref()),
                ProjectState::Degraded {
                    down: vec!["api".into()]
                }
            );
        }
        for phase in [Some("started-observed"), Some("ready-observed"), None] {
            let mut row = warming_row();
            let ps = row.native.as_mut().unwrap();
            ps.phase = phase.map(String::from);
            assert!(matches!(
                native_state(Some(ps)),
                ProjectState::FailedStart { .. }
            ));
            ps.items[1].state = "running".into();
            assert!(matches!(
                native_state(Some(ps)),
                ProjectState::Degraded { .. }
            ));
            assert!(services(&row)[0].is_down());
        }
    }

    #[test]
    fn a_warming_project_never_hides_an_exit_a_restart_or_unhealthy_service() {
        let mut row = warming_row();
        row.native.as_mut().unwrap().items[0].state = "created".into();
        assert_eq!(native_state(row.native.as_ref()), ProjectState::Warming);
        assert_eq!(services(&row)[0].status, "starting");
        for (state, exit_code, health) in [
            ("created", Some(1), None),
            ("created", Some(0), None),
            ("created", None, Some("unhealthy")),
            ("restarting", None, None),
            ("restarting", Some(0), None),
            ("dead", Some(0), None),
            ("exited", None, None),
            ("exited", Some(1), None),
        ] {
            let mut row = row.clone();
            let ps = row.native.as_mut().unwrap();
            let api = &mut ps.items[0];
            api.state = state.into();
            api.readiness = Some("completed".into());
            api.exit_code = exit_code;
            api.health = health.map(String::from);
            assert_eq!(
                native_state(Some(ps)),
                ProjectState::FailedStart {
                    services: vec!["api".into()]
                }
            );
            ps.items[1].state = "running".into();
            ps.phase = Some("started-observed".into());
            for readiness in ["warming", "ready"] {
                ps.readiness = Some(readiness.into());
                assert_eq!(
                    native_state(Some(ps)),
                    ProjectState::Degraded {
                        down: vec!["api".into()]
                    }
                );
            }
            ps.readiness = Some("warming".into());
            let api = &services(&row)[0];
            assert!(api.is_down() && !api.completed && api.native_startup.is_none());
            if state == "restarting" {
                assert_eq!(api.status, "restarting");
            }
        }
        let ps = row.native.as_mut().unwrap();
        ps.items[0].state = "running".into();
        ps.items[0].health = Some("unhealthy".into());
        ps.items[0].readiness = Some("healthy".into());
        assert_eq!(
            native_state(Some(ps)),
            ProjectState::Degraded {
                down: vec!["api".into()]
            }
        );
        assert_eq!(services(&row)[0].status, "running (unhealthy)");
    }

    #[test]
    fn failures_and_unavailable_snapshots_never_show_native_startup_progress() {
        let mut row = warming_row();
        for service in [Some("api"), None] {
            let ps = row.native.as_mut().unwrap();
            ps.failure = Some(crate::models::NativeFailure {
                service: service.map(String::from),
                code: "graph_timeout".into(),
                ..Default::default()
            });
            assert!(matches!(
                native_state(Some(ps)),
                ProjectState::FailedStart { .. }
            ));
            assert!(
                services(&row)
                    .iter()
                    .all(|item| item.native_startup.is_none())
            );
        }
        row.native.as_mut().unwrap().failure = None;
        row.native.as_mut().unwrap().items[0].state = "created".into();
        for status in [
            "owner_unconfirmed",
            "runtime_degraded",
            "not_started",
            "pending",
            "runtime_not_running",
            "runtime_busy",
            "runtime_not_set_up",
            "provider_pin_changed",
        ] {
            row.native.as_mut().unwrap().status = status.into();
            assert_ne!(native_state(row.native.as_ref()), ProjectState::Warming);
            assert!(
                services(&row)
                    .iter()
                    .all(|item| item.native_startup.is_none())
            );
        }
        for payload in [
            r#"{"status":"observed"}"#,
            r#"{"status":"observed","readiness":false,"phase":42}"#,
            r#"{"status":"observed","readiness":"future"}"#,
        ] {
            let mut legacy: NativePs = serde_json::from_str(payload).unwrap();
            assert_eq!(native_state(Some(&legacy)), ProjectState::Stopped);
            legacy.items.push(crate::models::NativePsItem {
                state: "running".into(),
                ..Default::default()
            });
            assert!(matches!(
                native_state(Some(&legacy)),
                ProjectState::Running { .. }
            ));
        }
    }

    /// A native run that failed after `up` returned is stopped whole: both
    /// containers are stopped, but only the service the failure record
    /// names is failed, and it carries the CLI's reason.
    #[test]
    fn native_failure_after_started_names_only_the_failed_service() {
        use crate::models::NativePs;
        let ps: NativePs = serde_json::from_str(
            r#"{"backend":"native","status":"observed","run":"r1","phase":"stopped",
              "items":[
                {"service":"web","state":"exited","exitCode":137},
                {"service":"api","state":"exited","exitCode":137}],
              "failure":{"code":"graph_timeout","service":"api","services":["api"],
                         "reason":"not_ready","at":1},
              "failed":["api"]}"#,
        )
        .unwrap();
        assert_eq!(ps.failed_services(), vec!["api".to_owned()]);
        assert_eq!(ps.failure_reason("api").as_deref(), Some("not ready"));
        assert_eq!(ps.failure_reason("web"), None);
        assert_eq!(
            native_state(Some(&ps)),
            ProjectState::FailedStart {
                services: vec!["api".into()]
            }
        );
        let row = ProjectRow {
            name: "n".into(),
            backend: Some("native".into()),
            native: Some(ps.clone()),
            ..ProjectRow::default()
        };
        let svcs = services(&row);
        let api = svcs.iter().find(|s| s.name == "api").unwrap();
        assert_eq!(api.status, "not ready");
        // The 137 is the run's stop, not the failure: not shown.
        assert_eq!(api.exit_code, None);
        assert!(api.is_down());
        let web = svcs.iter().find(|s| s.name == "web").unwrap();
        assert_eq!((web.status.as_str(), web.exit_code), ("stopped", None));
        assert!(web.intentionally_stopped && !web.is_down());
        assert_eq!(
            derive(&row, &LocalContext::default()).label(),
            "Failed to start: api"
        );

        // A record that names no service marks no row stopped with the run.
        let unnamed = NativePs {
            failure: Some(crate::models::NativeFailure {
                code: "graph_service_failed".into(),
                at: Some(1),
                ..Default::default()
            }),
            failed: vec![],
            ..ps.clone()
        };
        let unnamed_row = ProjectRow {
            native: Some(unnamed),
            ..row.clone()
        };
        assert!(
            services(&unnamed_row)
                .iter()
                .all(|s| !s.intentionally_stopped && s.is_down())
        );

        // Without the record, both stopped containers read as failed.
        let bare = NativePs {
            failure: None,
            failed: vec![],
            ..ps
        };
        assert_eq!(
            native_state(Some(&bare)),
            ProjectState::FailedStart {
                services: vec!["api".into(), "web".into()]
            }
        );
    }

    #[test]
    fn native_failure_wording_matches_the_cli() {
        use crate::models::NativeFailure;
        let f = |reason: Option<&str>, exit_code: Option<i32>| NativeFailure {
            code: "graph_failed".into(),
            reason: reason.map(Into::into),
            exit_code,
            ..NativeFailure::default()
        };
        assert_eq!(f(Some("exited"), Some(1)).describe(), "exited (1)");
        assert_eq!(f(Some("not_ready"), None).describe(), "not ready");
        assert_eq!(f(Some("unhealthy"), None).describe(), "unhealthy");
        assert_eq!(f(Some("dead"), None).describe(), "dead");
        assert_eq!(f(Some("exited"), None).describe(), "graph_failed");
        assert_eq!(f(Some("later"), None).describe(), "graph_failed");
        assert_eq!(f(None, None).describe(), "graph_failed");
    }

    #[test]
    fn malformed_native_failure_fields_are_ignored() {
        use crate::models::NativePs;
        for raw in [
            r#"{"status":"observed","failure":"x","failed":"api"}"#,
            r#"{"status":"observed","failure":{"service":"api"},"failed":["api"]}"#,
            r#"{"status":"observed","failure":null,"failed":null}"#,
            r#"{"status":"observed","failure":{"code":7},"failed":[1,null]}"#,
        ] {
            let ps: NativePs = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(ps.failure, None, "{raw}");
            assert!(ps.failed_services().is_empty(), "{raw}");
        }
        // Wrong-typed optional fields inside a valid record are dropped.
        let ps: NativePs = serde_json::from_str(
            r#"{"status":"observed","failure":{"code":"graph_timeout","service":3,
              "services":["api",4],"at":"soon","reason":"not_ready","exitCode":"x"},
              "failed":[null,"api"]}"#,
        )
        .unwrap();
        let failure = ps.failure.as_ref().unwrap();
        assert_eq!(failure.service, None);
        assert_eq!(failure.services, vec!["api".to_owned()]);
        assert_eq!(failure.at, None);
        assert_eq!(ps.failure_reason("api").as_deref(), Some("not ready"));
        // An older payload without the fields still parses.
        let ps: NativePs = serde_json::from_str(r#"{"status":"observed","items":[]}"#).unwrap();
        assert_eq!((ps.failure, ps.failed), (None, vec![]));
    }

    #[test]
    fn native_status_mapping() {
        use crate::models::{NativePs, NativePsItem};
        let ps = |status: &str, items: Vec<(&str, &str)>| NativePs {
            status: status.into(),
            items: items
                .into_iter()
                .map(|(s, st)| NativePsItem {
                    service: s.into(),
                    state: st.into(),
                    ..NativePsItem::default()
                })
                .collect(),
            ..NativePs::default()
        };
        assert_eq!(
            native_state(Some(&ps("not_started", vec![]))),
            ProjectState::Stopped
        );
        assert_eq!(
            native_state(Some(&ps("pending", vec![]))),
            ProjectState::Starting
        );
        assert!(matches!(
            native_state(Some(&ps("observed", vec![("app", "running")]))),
            ProjectState::Running { .. }
        ));
        assert_eq!(
            native_state(Some(&ps(
                "observed",
                vec![("app", "running"), ("job", "exited")]
            ))),
            ProjectState::Degraded {
                down: vec!["job".into()]
            }
        );
        assert!(matches!(
            native_state(Some(&ps("runtime_busy", vec![]))),
            ProjectState::Unknown { .. }
        ));
        assert!(matches!(native_state(None), ProjectState::Unknown { .. }));
        assert!(matches!(
            native_state(Some(&ps("provider_pin_changed", vec![]))),
            ProjectState::NeedsAttention { .. }
        ));
    }

    #[test]
    fn native_rows_show_native_services_and_exited_ok() {
        use crate::models::{InputDiagnostic, NativePs, NativePsItem, ProjectRow};
        let row = ProjectRow {
            name: "n".into(),
            status: "unavailable".into(),
            input_diagnostic: Some(InputDiagnostic {
                code: crate::models::NATIVE_PROJECT_CODE.into(),
                message: "m".into(),
            }),
            native: Some(NativePs {
                status: "observed".into(),
                items: vec![
                    NativePsItem {
                        service: "web".into(),
                        state: "running".into(),
                        health: Some("healthy".into()),
                        ..NativePsItem::default()
                    },
                    NativePsItem {
                        service: "migrate".into(),
                        state: "exited".into(),
                        exit_code: Some(0),
                        ..NativePsItem::default()
                    },
                ],
                ..NativePs::default()
            }),
            ..ProjectRow::default()
        };
        let svcs = services(&row);
        assert_eq!(svcs.len(), 2);
        assert_eq!(
            svcs.iter().find(|s| s.name == "web").unwrap().status,
            "running (healthy)"
        );
        assert!(svcs.iter().find(|s| s.name == "migrate").unwrap().completed);
        assert_eq!(
            derive(&row, &LocalContext::default()).label(),
            "Running · migrate exited (0)"
        );
    }

    #[test]
    fn inactive_profile_services_are_not_down() {
        // `toolchain` is defined (another profile) but has no container.
        let mut r = row("storefront");
        r.defined_services.push("toolchain".into());
        let st = derive(&r, &LocalContext::default());
        assert!(matches!(st, ProjectState::Running { .. }), "{st:?}");
        let svc = services(&r)
            .into_iter()
            .find(|s| s.name == "toolchain")
            .unwrap();
        assert!(!svc.created && !svc.is_down());
        assert_eq!(svc.status, "not created");
    }

    #[test]
    fn services_sort_down_first() {
        let p = fixtures::project(fixtures::Fixture::Degraded);
        let r = p.projects.iter().find(|r| r.name == "storefront").unwrap();
        let s = services(r);
        assert_eq!(s[0].name, "worker");
        assert!(!s[0].running);
        assert_eq!(s[1].route.as_deref(), Some("api.storefront.hack"));
    }
    #[test]
    fn docker_non_running_states_are_not_stopped() {
        for (state, status, failed) in [
            ("restarting", "Restarting (1) 5 seconds ago", true),
            ("dead", "Dead", true),
            ("created", "Created", false),
            ("paused", "Up 2 minutes (Paused)", false),
        ] {
            let row: ProjectRow = serde_json::from_value(serde_json::json!({
                    "name": "sample", "status": "stopped", "defined_services": ["api"],
                    "runtime": {"services": [{"service":"api", "containers":[{"state":state,"status":status}]}]}
                })).unwrap();
            let observed = derive(&row, &LocalContext::default());
            if failed {
                assert_eq!(
                    observed,
                    ProjectState::FailedStart {
                        services: vec!["api".into()]
                    },
                    "{state}"
                );
            } else {
                assert!(
                    matches!(observed, ProjectState::Unknown { .. }),
                    "{state}: {observed:?}"
                );
            }
            assert!(!services(&row)[0].completed);
        }
    }

    #[test]
    fn unhealthy_replica_is_degraded_even_when_another_replica_runs() {
        let row: ProjectRow = serde_json::from_value(serde_json::json!({
            "name":"sample", "status":"running", "defined_services":["api"],
            "runtime":{"services":[{"service":"api","containers":[
                {"state":"running","status":"Up 2 minutes"},
                {"state":"restarting","status":"Restarting (1) 5 seconds ago"}
            ]}]}
        }))
        .unwrap();
        assert_eq!(
            derive(&row, &LocalContext::default()),
            ProjectState::Degraded {
                down: vec!["api".into()]
            }
        );
    }

    #[test]
    fn any_failed_exited_replica_prevents_a_healthy_or_stopped_project() {
        for (first_state, first_status, expected) in [
            (
                "running",
                "Up 2 minutes",
                ProjectState::Degraded {
                    down: vec!["api".into()],
                },
            ),
            (
                "exited",
                "Exited (0) 1 minute ago",
                ProjectState::FailedStart {
                    services: vec!["api".into()],
                },
            ),
        ] {
            for reversed in [false, true] {
                let mut containers = vec![
                    serde_json::json!({"state":first_state,"status":first_status}),
                    serde_json::json!({"state":"exited","status":"Exited (1) 30 seconds ago"}),
                ];
                if reversed {
                    containers.reverse();
                }
                let row: ProjectRow = serde_json::from_value(serde_json::json!({
                    "name":"sample", "status":if first_state == "running" { "running" } else { "stopped" },
                    "defined_services":["api"], "runtime":{"services":[{"service":"api","containers":containers}]}
                })).unwrap();
                assert_eq!(
                    derive(&row, &LocalContext::default()),
                    expected,
                    "{first_state}, reversed={reversed}"
                );
            }
        }
    }
}
