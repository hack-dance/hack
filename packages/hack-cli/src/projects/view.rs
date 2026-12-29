//! Preserve the public field order of both listing schemas. No runtime
//! observation means each defined service reports unknown state.
use super::{
    Engines,
    autostart::{Global, Intent},
    checkout::{BranchSelection, Checkout, Hosts, Worktree},
    live::{self, state},
    sessions::{self, Session},
};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

mod text;

#[derive(Serialize)]
pub(super) struct Observation<'a> {
    #[serde(flatten)]
    pub engine: Option<super::status::Engine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<&'a str>,
    pub autostart_global: &'a Global<'a>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub observe: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_requested: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail_level: Option<&'static str>,
    pub generated_at: String,
    pub filter: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub filter_redacted: bool,
    pub include_global: bool,
    pub include_unregistered: bool,
    pub include_meta: bool,
    #[serde(flatten)]
    pub runtime: Report,
    pub projects: Rows<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<&'static str>,
}

/// A single session may belong to several registered checkouts. Flatten
/// one project at a time so these matches cannot multiply resident memory.
pub(super) struct Rows<'a> {
    pub projects: &'a [Project<'a>],
    pub summary: bool,
    pub global: &'a Global<'a>,
    pub timings: &'a crate::output::Timings,
    pub engines: &'a Engines,
    pub sessions: &'a [sessions::Seen],
}
impl Serialize for Rows<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.projects.iter().map(|project| {
            self.timings.measure("projection_ms", || {
                project.serialize(self.summary, self.global, self.engines, self.sessions)
            })
        }))
    }
}

#[derive(Serialize, Clone, Default)]
pub(super) struct Report {
    runtime_ok: bool,
    runtime_error: Option<String>,
    runtime_checked_at: Option<String>,
    runtime_last_ok_at: Option<String>,
    runtime_reset_at: (),
    runtime_reset_count: usize,
    runtime_reset_summary: (),
    runtime_reset_changes: [(); 0],
    runtime_last_repair_at: (),
    runtime_repair_action: (),
    runtime_repair_outcome: (),
    runtime_next_step: (),
}

impl Report {
    pub fn observed(checked: String, error: Option<String>) -> Self {
        Self {
            runtime_ok: error.is_none(),
            runtime_last_ok_at: error.is_none().then(|| checked.clone()),
            runtime_checked_at: Some(checked),
            runtime_error: error,
            ..Self::default()
        }
    }
}

#[derive(Serialize)]
pub(super) struct Row<'a> {
    backend: &'static str,
    state: state::State,
    state_reason: Option<&'static str>,
    started_at: Option<&'a str>,
    services: Vec<state::Service<'a>>,
    engine: &'static str,
    engine_source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    engine_reason: Option<&'static str>,
    project_id: Option<&'a str>,
    autostart: Intent<'a>,
    name: &'a str,
    #[serde(flatten)]
    projection: Projection<'a>,
    #[serde(flatten)]
    status: Option<&'a super::status::Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<&'a Option<super::meta::Meta>>,
    provider: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Projection<'a> {
    Summary {
        repo_root: Option<&'a str>,
        dev_host: Option<&'a str>,
        status: &'static str,
        runtime_status: &'static str,
        defined_service_count: Option<usize>,
        host_process_count: usize,
        container_count: usize,
        running_container_count: usize,
        branch_count: usize,
        session_count: usize,
    },
    Full {
        dev_host: Option<&'a str>,
        repo_root: Option<&'a str>,
        project_dir: Option<&'a str>,
        ownership: Option<&'static Ownership>,
        defined_services: Option<&'a [String]>,
        extensions_enabled: Option<[(); 0]>,
        features: Option<[(); 0]>,
        service_hosts: Option<&'a Hosts>,
        runtime_configured: Option<bool>,
        runtime_status: &'static str,
        runtime: Option<&'a live::Runtime>,
        compose_project: Option<&'a str>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        compose_project_unresolved: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        compose_auto_branch: Option<&'a str>,
        branch_runtime: &'a [live::Branch],
        branch_copies: Copies<'a>,
        native_branch_runtime: &'a [live::recorded::Recorded],
        open_url: Option<&'a str>,
        open_url_host: Option<&'static str>,
        sessions: Vec<Session>,
        worktrees: Option<&'a [Worktree]>,
        lifecycle: Option<&'a crate::compose::Definition>,
        kind: &'static str,
        status: &'static str,
    },
}

#[derive(Serialize)]
struct Ownership {
    mode: &'static str,
    owner_type: &'static str,
    owner_id: (),
    managed_by: &'static str,
}

static LOCAL_OWNERSHIP: Ownership = Ownership {
    mode: "local",
    owner_type: "user",
    owner_id: (),
    managed_by: "local",
};

pub(super) struct Project<'a> {
    pub row: &'a Value,
    pub name: String,
    pub checkout: Checkout,
    pub live: live::Listing,
}

impl Project<'_> {
    fn host(&self) -> Option<&str> {
        self.live
            .dev_host
            .as_deref()
            .or_else(|| self.row["devHost"].as_str().filter(|s| !s.is_empty()))
    }
    fn status(&self) -> &'static str {
        if self.row.is_null() {
            "unregistered"
        } else if !self.checkout.present {
            "missing"
        } else if !self.live.available {
            "unknown"
        } else if self.live.runtime().is_some_and(|r| r.running() > 0) {
            "running"
        } else {
            "stopped"
        }
    }

    pub fn serialize<'a>(
        &'a self,
        summary: bool,
        global: &Global<'a>,
        engines: &Engines,
        all: &[sessions::Seen],
    ) -> Row<'a> {
        let info = &self.checkout;
        let name = &self.name;
        let row = self.row;
        let registered = !row.is_null();
        let repo_root = row["repoRoot"].as_str();
        let project_dir = row["projectDir"].as_str();
        let project_id = row["id"].as_str();
        let dev_host = self.host();
        let (engine, engine_source) = if self.live.implicit_direct {
            ("native", "default")
        } else if registered {
            engines.select(info.engine)
        } else {
            ("compose", "default")
        };
        let backend = if engine == "native" || self.live.native_branch {
            "native"
        } else if registered && !info.present {
            "unknown"
        } else {
            "compose"
        };
        let available = backend == "compose" && self.live.available;
        let runtime = self.live.runtime();
        let (observation, state_reason) = if let Some(native) = &self.live.observation {
            state::direct(native)
        } else {
            (
                state::observe(info, runtime, available),
                if available {
                    None
                } else if backend == "native" {
                    Some("native-observer-required")
                } else {
                    Some("observation-unavailable")
                },
            )
        };
        // A projected Native branch has its own observation. The
        // unfiltered listing retains the registry's Compose inventory status.
        let status = if (self.live.native_branch || self.live.observation.is_some()) && info.present
        {
            use state::State;
            match self.live.observation.as_ref().map(|_| observation.state) {
                None | Some(State::Unknown) => "unknown",
                Some(State::Stopped | State::Failed) => "stopped",
                _ => "running",
            }
        } else {
            self.status()
        };
        let defined_services = info.services.as_deref();
        let runtime_configured = defined_services.is_some();
        let runtime_status = if !registered {
            if runtime.is_some_and(|r| r.running() > 0) {
                "running"
            } else {
                "stopped"
            }
        } else if info.present && !runtime_configured {
            "not_configured"
        } else {
            status
        };
        let sessions = repo_root
            .map(|path| sessions::collect(name, Path::new(path), all))
            .unwrap_or_default();
        let (host_process_count, container_count, running_container_count) = self.live.counts();
        let projection = if summary {
            Projection::Summary {
                repo_root,
                dev_host,
                status,
                runtime_status,
                defined_service_count: defined_services.map(<[String]>::len),
                host_process_count,
                container_count,
                running_container_count,
                branch_count: self.live.branches.len(),
                session_count: sessions.len(),
            }
        } else {
            let configured = info.present && !info.native;
            Projection::Full {
                dev_host,
                repo_root,
                project_dir,
                ownership: info.present.then_some(&LOCAL_OWNERSHIP),
                defined_services,
                extensions_enabled: configured.then_some([]),
                features: configured.then_some([]),
                service_hosts: info.hosts.as_ref(),
                runtime_configured: registered.then_some(runtime_configured),
                runtime_status,
                runtime,
                compose_project: info.compose.as_deref(),
                compose_project_unresolved: registered
                    && !info.native
                    && (info.compose.is_none()
                        || backend == "compose" && info.selection == BranchSelection::Unresolved),
                compose_auto_branch: match &info.selection {
                    BranchSelection::Automatic(slug) if registered && backend == "compose" => {
                        Some(slug)
                    }
                    _ => None,
                },
                branch_runtime: &self.live.branches,
                branch_copies: Copies(self),
                native_branch_runtime: &self.live.recorded,
                open_url: info.url.as_deref(),
                open_url_host: info.url.as_ref().map(|_| "dev"),
                sessions,
                worktrees: (!info.worktrees.is_empty()).then_some(&info.worktrees),
                lifecycle: info.lifecycle.as_ref(),
                kind: if registered {
                    "registered"
                } else {
                    "unregistered"
                },
                status,
            }
        };
        Row {
            backend,
            state: observation.state,
            state_reason,
            started_at: observation.started,
            services: observation.services,
            engine,
            engine_source,
            engine_reason: if self.live.implicit_direct {
                Some("eligible")
            } else {
                engines.scoped.map(|choice| choice.1)
            },
            project_id,
            autostart: global.project(row),
            name,
            projection,
            status: self.live.status.as_ref(),
            meta: self.live.meta.as_ref(),
            provider: self.live.provider.filter(|_| engine == "compose"),
        }
    }
}

/// Borrow the owning checkout's services for each copy.
struct Copies<'a>(&'a Project<'a>);
impl Serialize for Copies<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let p = self.0;
        #[derive(Serialize)]
        struct Row<'a> {
            branch: Option<&'a str>,
            branch_name: &'a str,
            checkout: &'a Value,
            url: Option<&'a str>,
            defined_services: &'a [String],
            recorded: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            compose_project: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            runtime: Option<&'a live::Runtime>,
        }
        let checkout = serde_json::json!({"root":p.row["repoRoot"],"project_dir":p.row["projectDir"],"kind":"primary"});
        serializer.collect_seq(p.checkout.copies.iter().map(|copy| Row {
            branch: copy.branch.as_deref(),
            branch_name: &copy.name,
            checkout: copy.peer.as_ref().map_or(&checkout, |p| &p.location),
            url: copy.url.as_deref(),
            defined_services: copy.peer.as_ref().map_or_else(
                || p.checkout.services.as_deref().unwrap_or_default(),
                |p| p.services.as_slice(),
            ),
            recorded: copy.recorded,
            compose_project: copy.compose.as_deref(),
            runtime: if copy.branch.is_none() {
                copy.peer
                    .as_ref()
                    .and_then(|peer| p.live.bases.get(&peer.root))
                    .map(|r| r.as_ref())
            } else {
                None
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_direct_owner_supplies_both_full_and_summary_status() {
        use crate::native::direct::listing::{Item, Observation};

        let row = serde_json::json!({"id":"id", "name":"lab"});
        let mut project = Project {
            name: "lab".into(),
            row: &row,
            checkout: Checkout {
                present: true,
                services: Some(vec!["web".into()]),
                ..Checkout::default()
            },
            live: live::Listing::default(),
        };
        project.live.provider = Some("Docker Engine");
        project.live.implicit_direct = true;
        let engines = Engines {
            environment: None,
            global: None,
            scoped: None,
        };
        let global = Global::default();
        for (observation, expected) in [
            (
                Observation::Observed(vec![Item {
                    service: "web".into(),
                    state: "running".into(),
                    completed: false,
                    exit_code: None,
                }]),
                "running",
            ),
            (Observation::NotStarted, "stopped"),
            (Observation::Unavailable, "unknown"),
        ] {
            project.live.observation = Some(observation);
            for summary in [true, false] {
                let entry =
                    serde_json::to_value(project.serialize(summary, &global, &engines, &[]))
                        .unwrap();
                assert_eq!(entry["engine"], "native");
                assert_eq!(entry["engine_source"], "default");
                assert_eq!(entry["engine_reason"], "eligible");
                assert_eq!(entry["backend"], "native");
                assert_eq!(entry["provider"], Value::Null);
                for field in ["status", "runtime_status", "state"] {
                    assert_eq!(entry[field], expected, "{field} in summary={summary}");
                }
            }
        }
    }

    #[test]
    fn a_docker_inventory_does_not_make_it_the_native_provider() {
        let row = serde_json::json!({"id":"id", "name":"lab"});
        let global = Global::default();
        let mut project = Project {
            name: "lab".into(),
            row: &row,
            checkout: Checkout::default(),
            live: live::Listing::default(),
        };
        project.live.provider = Some("Docker Engine");
        for summary in [true, false] {
            for engine in ["native", "compose"] {
                let engines = Engines {
                    environment: Some(engine),
                    global: None,
                    scoped: None,
                };
                let view = project.serialize(summary, &global, &engines, &[]);
                let entry = serde_json::to_value(view).unwrap();
                let expected = (engine == "compose").then_some("Docker Engine");
                assert_eq!(entry["provider"], serde_json::json!(expected));
            }
        }
    }
}
