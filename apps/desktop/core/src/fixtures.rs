//! Canned data for every state in `apps/desktop/DESIGN.md`, so each view can
//! be shown and tested without a daemon, Docker or a Hack home.
//!
//! Project and host names are placeholders.

use std::collections::BTreeMap;

use crate::models::{
    Autostart, AutostartFailures, BranchCheckout, BranchCopy, BranchRuntime, Container,
    DaemonApiStatus, DoctorCheck, DoctorReport, InputDiagnostic, LogEntry, ProjectRow,
    ProjectRuntime, ProjectsPayload, RuntimeService, Worktree,
};
use crate::source::{Snapshot, SourceError};
use crate::state::{Action, LocalContext};

/// Every designed state that can be shown with `--fixtures <name>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(enum_iterator::Sequence))]
pub enum Fixture {
    EnvLoading,
    EnvError,
    EnvNormal,
    EnvMissing,
    EnvLocked,
    EnvEmpty,
    EnvOverlays,
    EnvRunning,
    EnvLong,
    EnvEdit,
    EnvRevealed,
    /// The Declared by list open as a choice, two services ticked.
    EnvDeclare,
    // List states.
    Loading,
    Empty,
    DaemonDown,
    DaemonMismatch,
    EngineDown,
    Error,
    CliMissing,
    /// More projects than fit in the sidebar, and more services than fit
    /// in the detail pane (both scroll).
    ManyProjects,
    // Detail states (selected project).
    Stopped,
    Starting,
    NativeWarming,
    Running,
    Remotes,
    Files,
    Degraded,
    Stopping,
    FailedStart,
    ImageRefused,
    BuildBaseRefused,
    BuildCopyRefused,
    StartupReady,
    StartupPartial,
    NeedsAttention,
    /// The selected project's base instance is stopped while two branch
    /// instances (`hack up --branch <name>`) run.
    Branches,
    ConfigProject,
    ConfigGlobal,
    ConfigInvalid,
    ConfigSaved,
    ConfigError,
    ConfigLoading,
    ResourcesUnavailable,
    ResourcesLoading,
    ResourcesEmpty,
    ResourcesReady,
    ResourcesInventory,
    ResourcesConfirm,
    ResourcesPartial,
    GroupedSidebar,
    CatalogNative,
    CatalogNativeSaved,
    CatalogAll,
    CatalogEmpty,
    CatalogPreview,
    CatalogSearch,
    CatalogDiff,
    CatalogSaved,
    ChangesError,
    ChangesLoading,
    ChangesClean,
    ChangesDirty,
    CopiesEmpty,
    CopiesError,
    CopiesLoading,
    CopiesPartial,
    CopiesReady,
    // Doctor pane.
    /// Findings across areas, machine and project scoped, one failed run.
    Doctor,
    /// Every check passed.
    DoctorClean,
    PoolUnknown,
    PoolStopped,
    PoolRunning,
    PoolIdle,
    /// A project whose header links to its doctor findings.
    DoctorLink,
    /// No projects registered: the Doctor pane still shows machine checks.
    DoctorEmpty,
    BannerDns,
    BannersSheet,
    DoctorHealth,
    DoctorFixAll,
    ErrorsSheet,
    // hackd pane (HACK-2288 item 6).
    /// hackd running, a login run under way, always-on projects in every
    /// state the summary shows.
    Hackd,
    /// hackd stopped with a login service that is out of date.
    HackdOff,
    // Upgrade pane (HACK-2289).
    /// A ready upgrade check, with a snapshot to restore.
    Upgrade,
    /// A check with a blocker and a check that could not run.
    UpgradeBlocked,
    /// Running, with CPU and memory per service and one emulated service.
    Usage,
}

impl Fixture {
    /// Every fixture in display order.
    pub const ALL: &'static [Self] = &[
        Self::EnvLoading,
        Self::EnvError,
        Self::EnvNormal,
        Self::EnvMissing,
        Self::EnvLocked,
        Self::EnvEmpty,
        Self::EnvOverlays,
        Self::EnvRunning,
        Self::EnvLong,
        Self::EnvEdit,
        Self::EnvRevealed,
        Self::EnvDeclare,
        Self::Loading,
        Self::Empty,
        Self::DaemonDown,
        Self::DaemonMismatch,
        Self::EngineDown,
        Self::Error,
        Self::CliMissing,
        Self::ManyProjects,
        Self::Stopped,
        Self::Starting,
        Self::NativeWarming,
        Self::Running,
        Self::Remotes,
        Self::Files,
        Self::Degraded,
        Self::Stopping,
        Self::FailedStart,
        Self::ImageRefused,
        Self::BuildBaseRefused,
        Self::BuildCopyRefused,
        Self::StartupReady,
        Self::StartupPartial,
        Self::NeedsAttention,
        Self::Branches,
        Self::ConfigProject,
        Self::ConfigGlobal,
        Self::ConfigInvalid,
        Self::ConfigSaved,
        Self::ConfigError,
        Self::ConfigLoading,
        Self::ResourcesUnavailable,
        Self::ResourcesLoading,
        Self::ResourcesEmpty,
        Self::ResourcesReady,
        Self::ResourcesInventory,
        Self::ResourcesConfirm,
        Self::ResourcesPartial,
        Self::GroupedSidebar,
        Self::CatalogNative,
        Self::CatalogNativeSaved,
        Self::CatalogAll,
        Self::CatalogEmpty,
        Self::CatalogPreview,
        Self::CatalogSearch,
        Self::CatalogDiff,
        Self::CatalogSaved,
        Self::ChangesError,
        Self::ChangesLoading,
        Self::ChangesClean,
        Self::ChangesDirty,
        Self::CopiesEmpty,
        Self::CopiesError,
        Self::CopiesLoading,
        Self::CopiesPartial,
        Self::CopiesReady,
        Self::Doctor,
        Self::DoctorClean,
        Self::PoolUnknown,
        Self::PoolStopped,
        Self::PoolRunning,
        Self::PoolIdle,
        Self::DoctorLink,
        Self::DoctorEmpty,
        Self::BannerDns,
        Self::BannersSheet,
        Self::DoctorHealth,
        Self::DoctorFixAll,
        Self::ErrorsSheet,
        Self::Hackd,
        Self::HackdOff,
        Self::Upgrade,
        Self::UpgradeBlocked,
        Self::Usage,
    ];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::EnvLoading => "env-loading",
            Self::EnvError => "env-error",
            Self::EnvNormal => "env-normal",
            Self::EnvMissing => "env-missing",
            Self::EnvLocked => "env-locked",
            Self::EnvEmpty => "env-empty",
            Self::EnvOverlays => "env-overlays",
            Self::EnvRunning => "env-running",
            Self::EnvLong => "env-long",
            Self::EnvEdit => "env-edit",
            Self::EnvRevealed => "env-revealed",
            Self::EnvDeclare => "env-declare",
            Self::Loading => "loading",
            Self::Empty => "empty",
            Self::DaemonDown => "daemon-down",
            Self::DaemonMismatch => "daemon-mismatch",
            Self::EngineDown => "engine-down",
            Self::Error => "error",
            Self::CliMissing => "cli-missing",
            Self::ManyProjects => "many-projects",
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::NativeWarming => "native-warming",
            Self::Running => "running",
            Self::Remotes => "remotes",
            Self::Files => "files",
            Self::Degraded => "degraded",
            Self::Stopping => "stopping",
            Self::FailedStart => "failed-start",
            Self::ImageRefused => "image-refused",
            Self::BuildBaseRefused => "build-base-refused",
            Self::BuildCopyRefused => "build-copy-refused",
            Self::StartupReady => "startup-ready",
            Self::StartupPartial => "startup-partial",
            Self::NeedsAttention => "needs-attention",
            Self::Branches => "branches",
            Self::ConfigProject => "config-project",
            Self::ConfigGlobal => "config-global",
            Self::ConfigInvalid => "config-invalid",
            Self::ConfigSaved => "config-saved",
            Self::ConfigError => "config-error",
            Self::ConfigLoading => "config-loading",
            Self::ResourcesUnavailable => "resources-unavailable",
            Self::ResourcesLoading => "resources-loading",
            Self::ResourcesEmpty => "resources-empty",
            Self::ResourcesReady => "resources-ready",
            Self::ResourcesInventory => "resources-inventory",
            Self::ResourcesConfirm => "resources-confirm",
            Self::ResourcesPartial => "resources-partial",
            Self::GroupedSidebar => "grouped-sidebar",
            Self::CatalogNative => "catalog-native",
            Self::CatalogNativeSaved => "catalog-native-saved",
            Self::CatalogAll => "catalog-all",
            Self::CatalogEmpty => "catalog-empty",
            Self::CatalogPreview => "catalog-preview",
            Self::CatalogSearch => "catalog-search",
            Self::CatalogDiff => "catalog-diff",
            Self::CatalogSaved => "catalog-saved",
            Self::ChangesError => "changes-error",
            Self::ChangesLoading => "changes-loading",
            Self::ChangesClean => "changes-clean",
            Self::ChangesDirty => "changes-dirty",
            Self::CopiesEmpty => "copies-empty",
            Self::CopiesError => "copies-error",
            Self::CopiesLoading => "copies-loading",
            Self::CopiesPartial => "copies-partial",
            Self::CopiesReady => "copies-ready",
            Self::Doctor => "doctor",
            Self::DoctorClean => "doctor-clean",
            Self::PoolUnknown => "pool-unknown",
            Self::PoolStopped => "pool-stopped",
            Self::PoolRunning => "pool-running",
            Self::PoolIdle => "pool-idle",
            Self::DoctorLink => "doctor-link",
            Self::DoctorEmpty => "doctor-empty",
            Self::BannerDns => "h17-app-banner-dns",
            Self::BannersSheet => "h18-banners-sheet",
            Self::DoctorHealth => "h19-doctor",
            Self::DoctorFixAll => "h20-doctor-fix-all",
            Self::ErrorsSheet => "h25-errors-sheet",
            Self::Hackd => "hackd",
            Self::HackdOff => "hackd-off",
            Self::Upgrade => "upgrade",
            Self::UpgradeBlocked => "upgrade-blocked",
            Self::Usage => "usage",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|f| f.name() == name)
    }
}

pub const CLI_VERSION: &str = "5.0.0";

fn container(state: &str, status: &str) -> Container {
    Container {
        state: state.into(),
        status: status.into(),
        labels: BTreeMap::new(),
        ..Container::default()
    }
}

/// A branch-instance container routed at `caddy` (comma-separated hosts).
fn routed(state: &str, status: &str, caddy: &str) -> Container {
    let mut c = container(state, status);
    c.labels.insert("caddy".into(), caddy.into());
    c
}

/// The registered linked worktree of storefront (placeholder path).
const STOREFRONT_WORKTREE: &str = "/work/storefront-wt/fix-login";

/// Compose's working directory for a branch instance: `fix-login` was
/// started from the registered linked worktree, others from the checkout.
fn checkout_dir(branch: &str) -> String {
    if branch == "fix-login" {
        format!("{STOREFRONT_WORKTREE}/.hack")
    } else {
        "/work/storefront/.hack".into()
    }
}

/// A running branch instance of storefront with web and api routes.
fn running_branch(branch: &str) -> BranchRuntime {
    let mut api = routed(
        "running",
        "Up 2 hours (healthy)",
        &format!("api.{branch}.storefront.hack"),
    );
    api.name = Some(format!("storefront--{branch}-api-1"));
    api.image = Some("storefront-api:dev".into());
    api.labels
        .insert("caddy.reverse_proxy".into(), "{{upstreams 3000}}".into());
    api.labels.insert(
        "com.docker.compose.project".into(),
        format!("storefront--{branch}"),
    );
    api.mounts.push(crate::models::ContainerMount {
        source: checkout_dir(branch).trim_end_matches("/.hack").into(),
        destination: "/app".into(),
        kind: "bind".into(),
        name: None,
    });
    BranchRuntime {
        branch: branch.into(),
        runtime: ProjectRuntime {
            project: Some(format!("storefront--{branch}")),
            working_dir: Some(checkout_dir(branch)),
            services: vec![
                svc("api", api),
                svc("db", container("running", "Up 20 minutes")),
                svc(
                    "web",
                    routed(
                        "running",
                        "Up 20 minutes",
                        &format!("{branch}.storefront.hack"),
                    ),
                ),
            ],
        },
        ..BranchRuntime::default()
    }
}

/// A branch instance whose api exited non-zero.
fn failed_branch(branch: &str) -> BranchRuntime {
    BranchRuntime {
        branch: branch.into(),
        runtime: ProjectRuntime {
            project: Some(format!("storefront--{branch}")),
            working_dir: Some(checkout_dir(branch)),
            services: vec![
                svc(
                    "api",
                    routed(
                        "exited",
                        "Exited (1) 5 minutes ago",
                        &format!("api.{branch}.storefront.hack"),
                    ),
                ),
                svc("db", container("exited", "Exited (0) 5 minutes ago")),
            ],
        },
        ..BranchRuntime::default()
    }
}

/// A running branch instance whose routes are all service subdomains
/// (nothing is routed on the bare instance host).
fn subdomain_branch(branch: &str) -> BranchRuntime {
    let routed_at = |service: &str| {
        svc(
            service,
            routed(
                "running",
                "Up 1 hour",
                &format!("{service}.{branch}.storefront.hack"),
            ),
        )
    };
    BranchRuntime {
        branch: branch.into(),
        runtime: ProjectRuntime {
            project: Some(format!("storefront--{branch}")),
            working_dir: Some(checkout_dir(branch)),
            services: vec![
                routed_at("core"),
                routed_at("search"),
                routed_at("temporal-server"),
            ],
        },
        ..BranchRuntime::default()
    }
}

/// Every container of each runtime carries its runtime's working directory,
/// as Compose reports it.
fn owned(mut branches: Vec<BranchRuntime>) -> Vec<BranchRuntime> {
    for b in &mut branches {
        let dir = b.runtime.working_dir.clone();
        for c in b
            .runtime
            .services
            .iter_mut()
            .flat_map(|s| &mut s.containers)
        {
            c.working_dir.clone_from(&dir);
        }
    }
    branches
}

fn svc(name: &str, c: Container) -> RuntimeService {
    RuntimeService {
        service: name.into(),
        containers: vec![c],
    }
}

fn storefront(services: Vec<RuntimeService>, status: &str) -> ProjectRow {
    let mut hosts = BTreeMap::new();
    hosts.insert("api".into(), vec!["api.storefront.hack".into()]);
    hosts.insert("web".into(), vec!["storefront.hack".into()]);
    ProjectRow {
        project_id: Some("p-storefront".into()),
        name: "storefront".into(),
        dev_host: Some("storefront.hack".into()),
        repo_root: Some("/work/storefront".into()),
        status: status.into(),
        runtime_status: Some(status.into()),
        kind: Some("registered".into()),
        defined_services: vec!["api".into(), "db".into(), "web".into(), "worker".into()],
        service_hosts: hosts,
        runtime: Some(ProjectRuntime {
            project: Some("storefront".into()),
            working_dir: None,
            services,
        }),
        backend: Some("compose".into()),
        ..ProjectRow::default()
    }
}

fn all_up() -> Vec<RuntimeService> {
    vec![
        svc("api", container("running", "Up 2 hours (healthy)")),
        svc("db", container("running", "Up 2 hours")),
        svc("web", container("running", "Up 2 hours")),
        svc("worker", container("running", "Up 2 hours")),
    ]
}

fn simple(name: &str, status: &str, backend: &str, always_on: bool) -> ProjectRow {
    let up = status == "running";
    ProjectRow {
        project_id: Some(format!("p-{name}")),
        name: name.into(),
        dev_host: Some(format!("{name}.hack")),
        repo_root: Some(format!("/work/{name}")),
        status: if backend == "native" {
            "unavailable".into()
        } else {
            status.into()
        },
        // Native rows carry no Compose data; services come from native ps.
        defined_services: if backend == "native" {
            vec![]
        } else {
            vec!["app".into()]
        },
        runtime: (backend != "native").then(|| ProjectRuntime {
            project: Some(name.into()),
            working_dir: None,
            services: if up {
                vec![svc("app", container("running", "Up 3 days"))]
            } else {
                vec![]
            },
        }),
        backend: (backend != "native").then(|| backend.into()),
        // Legacy project views refuse native projects with this diagnostic;
        // the source then reads native `hack ps`.
        input_diagnostic: (backend == "native").then(|| InputDiagnostic {
            code: crate::models::NATIVE_PROJECT_CODE.into(),
            message: "Native hack.project.json marks this project.".into(),
        }),
        native: (backend == "native").then(|| crate::models::NativePs {
            status: if up { "observed" } else { "not_started" }.into(),
            items: if up {
                vec![crate::models::NativePsItem {
                    service: "app".into(),
                    state: "running".into(),
                    ..Default::default()
                }]
            } else {
                vec![]
            },
            ..Default::default()
        }),
        autostart: always_on.then(|| Autostart {
            enabled: true,
            state: "on".into(),
            ..Autostart::default()
        }),
        ..ProjectRow::default()
    }
}

fn others() -> Vec<ProjectRow> {
    vec![
        simple("docs-site", "running", "native", true),
        simple("billing-api", "stopped", "compose", false),
        simple("notes", "stopped", "compose", false),
    ]
}

/// The projects payload for a fixture.
#[must_use]
pub fn project(f: Fixture) -> ProjectsPayload {
    let main = match f {
        Fixture::Stopped | Fixture::Starting => storefront(vec![], "stopped"),
        Fixture::StartupReady | Fixture::StartupPartial => {
            simple("storefront", "running", "native", false)
        }
        Fixture::ImageRefused | Fixture::BuildBaseRefused | Fixture::BuildCopyRefused => {
            simple("storefront", "stopped", "native", false)
        }

        Fixture::Degraded => {
            let mut s = all_up();
            s[3] = svc("worker", container("exited", "Exited (1) 4 minutes ago"));
            storefront(s, "running")
        }
        Fixture::FailedStart => storefront(
            vec![
                svc("api", container("exited", "Exited (1) 20 seconds ago")),
                svc("db", container("exited", "Exited (0) 20 seconds ago")),
                svc("worker", container("exited", "Exited (2) 20 seconds ago")),
            ],
            "stopped",
        ),
        Fixture::NeedsAttention => {
            let mut r = storefront(vec![], "stopped");
            r.autostart = Some(Autostart {
                enabled: true,
                state: "needs_attention".into(),
                paused_reason: None,
                failures: AutostartFailures {
                    count: 3,
                    last_at: Some("2026-01-01T09:00:00Z".into()),
                    failed_services: vec!["api".into()],
                    last_error_code: Some("E_STARTUP_INCOMPLETE".into()),
                },
                max_failures: Some(3),
                ..Autostart::default()
            });
            r
        }
        Fixture::EngineDown => {
            let mut r = storefront(vec![], "unknown");
            r.runtime = None;
            r
        }
        Fixture::NativeWarming => {
            let mut row = simple("storefront", "running", "native", false);
            row.native = Some(
                serde_json::from_str(
                    r#"{"status":"observed","phase":"started-observed","readiness":"warming",
                        "items":[
                          {"service":"api","state":"running","readiness":"healthy","health":"starting"},
                          {"service":"db","state":"running","readiness":"healthy","health":"healthy"},
                          {"service":"web","state":"running","readiness":"started"}
                        ]}"#,
                )
                .expect("native warming fixture"),
            );
            row
        }
        Fixture::Running | Fixture::Files => {
            let mut r = storefront(all_up(), "running");
            r.branch_runtime = owned(vec![
                running_branch("feature-search"),
                failed_branch("fix-login"),
            ]);
            r.worktrees = vec![crate::models::Worktree {
                path: Some(STOREFRONT_WORKTREE.into()),
                branch: Some("fix-login".into()),
            }];
            r
        }
        Fixture::CatalogNative | Fixture::CatalogNativeSaved => {
            let mut row = storefront(vec![], "stopped");
            row.backend = Some("native".into());
            if f == Fixture::CatalogNative {
                row.input_diagnostic = Some(crate::models::InputDiagnostic {
                    code: crate::models::NATIVE_PROJECT_CODE.into(),
                    message: "This project declares native workloads.".into(),
                });
            }
            row
        }
        Fixture::Remotes => {
            let mut row = storefront(all_up(), "running");
            row.remotes = serde_json::from_str(r#"[
              {"service":"redis","target":"unknown","state":"declared","probe":"not checked",
               "address":null},
              {"service":"database","target":"staging","state":"declared","probe":"not checked",
               "address":{"kind":"env_ref","name":"STAGING_DB_HOST","port":5432}},
              {"service":"search","target":"preview","state":"tunnel not started by this version",
               "probe":"not checked","address":{"kind":"hostname","hostname":"search.example.invalid","port":443}}
            ]"#).expect("remote descriptors fixture");
            row
        }
        Fixture::Branches | Fixture::ResourcesReady => {
            let mut r = storefront(vec![], "stopped");
            r.branch_runtime = owned(vec![
                running_branch("feature-search"),
                running_branch("fix-login"),
                subdomain_branch("release-2"),
            ]);
            r.worktrees = vec![crate::models::Worktree {
                path: Some(STOREFRONT_WORKTREE.into()),
                branch: Some("fix-login".into()),
            }];
            r
        }
        Fixture::GroupedSidebar => {
            let mut r = storefront(vec![], "stopped");
            let root = "/work/storefront/.worktrees/feature-search";
            let mut feature = running_branch("feature-search");
            feature.runtime.working_dir = Some(format!("{root}/.hack"));
            feature
                .runtime
                .services
                .push(svc("worker", container("exited", "Exited (0) an hour ago")));
            r.worktrees = vec![
                Worktree {
                    path: Some(root.into()),
                    branch: Some("feature-search".into()),
                },
                Worktree {
                    path: Some(STOREFRONT_WORKTREE.into()),
                    branch: Some("fix-login".into()),
                },
            ];
            r.branch_runtime = owned(vec![feature, failed_branch("fix-login")]);
            r.branch_copies = vec![BranchCopy {
                branch: Some("release-2".into()),
                branch_name: "release-2".into(),
                checkout: BranchCheckout {
                    root: "/work/storefront".into(),
                    kind: "primary".into(),
                },
                url: Some("https://release-2.storefront.hack".into()),
                defined_services: vec!["deploy".into()],
                ..BranchCopy::default()
            }];
            r.runtime_status = Some("stopped".into());
            r
        }
        _ => storefront(all_up(), "running"),
    };
    let mut projects = vec![main];
    projects.extend(others());
    if f == Fixture::GroupedSidebar {
        projects.push(simple("example-sync", "stopped", "compose", false));
        // Stale entries: test checkouts under a temp dir that no longer
        // exist, and a removed worktree. The list archives them.
        for name in ["capacity-3f9c1e2a", "e2e-8d41b7c0"] {
            let mut gone = simple(name, "missing", "compose", false);
            gone.repo_root = Some(format!("/private/var/folders/xy/T/{name}"));
            projects.push(gone);
        }
        let old = "/work/storefront/.worktrees/old-spike";
        projects[0].worktrees.push(Worktree {
            path: Some(old.into()),
            branch: Some("old-spike".into()),
        });
        projects[0].gone_checkouts.insert(old.into());
    }
    if f == Fixture::NeedsAttention {
        // Unrelated: a second way to need attention.
        projects[3].input_diagnostic = Some(InputDiagnostic {
            code: "E_CONFIG_INVALID".into(),
            message: "hack.config.json is not valid JSON".into(),
        });
    }
    if f == Fixture::EngineDown {
        for p in &mut projects {
            p.status = "unknown".into();
            p.runtime = None;
            if p.native.is_some() {
                p.native = Some(crate::models::NativePs {
                    status: "runtime_not_running".into(),
                    items: vec![],
                    ..Default::default()
                });
            }
        }
    }
    ProjectsPayload {
        registry_only: false,
        generated_at: Some("2026-01-01T09:00:00Z".into()),
        detail_level: None,
        runtime_ok: Some(f != Fixture::EngineDown),
        runtime_checked_at: None,
        runtime_error: (f == Fixture::EngineDown)
            .then(|| "Cannot connect to the Docker daemon".into()),
        projects,
        autostart_global: None,
    }
}

/// The project a fixture selects in the detail pane.
#[must_use]
pub fn selected(_f: Fixture) -> &'static str {
    "storefront"
}

/// Native disk usage for the Resources fixtures.
#[must_use]
pub fn native_disk_usage(
    name: &str,
) -> Option<Result<crate::resources::NativeDiskUsage, &'static str>> {
    match name {
            "resources-loading" => None,
            "resources-unavailable" => Some(Err("Could not read disk usage. Check `hack native disk-usage` in a terminal.")),
            name => Some(Ok(serde_json::from_value(serde_json::json!({
                "scope": "native-home-host-files",
                "complete": name != "resources-empty",
                "allocatedBytes": 2684354560_u64,
                "logicalBytes": 6442450944_u64,
                "categories": [
                    {"label":"Artifacts","allocatedBytes":536870912,"logicalBytes":1073741824},
                    {"label":"Runtime state and VM disks","allocatedBytes":2147483648_u64,"logicalBytes":5368709120_u64}
                ]
            })).expect("native disk fixture"))),
    }
}

/// Synthetic examples of refusals returned by the CLI result envelope.
#[must_use]
pub fn action_refusal(f: Fixture) -> Option<SourceError> {
    let (code, message) = match f {
        Fixture::ImageRefused => (
            "E_LIFECYCLE_FAILED",
            concat!(
                "Image preparation failed.\n",
                "- docker.io/library/alpine:3 for service web field image (registry_image): ",
                "Registry layer download from registry.example.test failed after 3 attempt(s): the transfer timed out. ",
                "Run hack pull when the registry is reachable, then retry hack up.\n",
                "- docker.io/library/redis:7 for service db field image (image_cache): ",
                "Conflicting image cache receipt; no entry was adopted or removed. Inspect hack doctor, then retry hack up."
            ),
        ),
        Fixture::BuildBaseRefused => (
            "E_UNEXPECTED",
            concat!(
                "Image unavailable: could not resolve build base docker.io/library/alpine:3 (registry rate limit reached).\n",
                "Already present: none confirmed.\n",
                "Retry hack up when the registry is reachable."
            ),
        ),
        Fixture::BuildCopyRefused => (
            "E_STARTUP_INCOMPLETE",
            concat!(
                "Native detached startup failed (native_build_copy_private); inspect hack ps before retrying; ",
                "retained owners and recovery evidence are preserved.\n",
                "Remove COPY sources that explicitly name Hack's machine-local files or directories from the Dockerfile, then retry hack up.\n",
                "The native VM pool may still be running; when no other native project uses it, stop it with runtime down --json on this native home."
            ),
        ),
        _ => return None,
    };
    Some(SourceError::Cli {
        code: code.into(),
        message: message.into(),
        failed: vec![],
    })
}

/// The app-side context (in-flight action, last failure) for a fixture.
#[must_use]
pub fn local(f: Fixture) -> LocalContext {
    match f {
        Fixture::Starting => LocalContext {
            in_flight: Some(Action::Start),
            ..LocalContext::default()
        },
        Fixture::Stopping => LocalContext {
            in_flight: Some(Action::Stop),
            ..LocalContext::default()
        },
        _ => LocalContext::default(),
    }
}

fn doctor(f: Fixture) -> DoctorReport {
    let mut checks = vec![
        DoctorCheck {
            native_pool: None,
            id: "docker daemon".into(),
            status: if f == Fixture::EngineDown {
                "error"
            } else {
                "ok"
            }
            .into(),
            detail: String::new(),
            fix: None,
        },
        DoctorCheck {
            native_pool: None,
            id: "caddy local ca".into(),
            status: "warn".into(),
            detail: "Local CA is not trusted by the system".into(),
            fix: None,
        },
    ];
    if f == Fixture::NeedsAttention {
        checks.push(DoctorCheck {
            native_pool: None,
            id: "project config".into(),
            status: "error".into(),
            detail: "notes: hack.config.json is not valid JSON".into(),
            fix: None,
        });
    }
    DoctorReport {
        checks,
        summary: vec![],
    }
}

/// A complete snapshot for a fixture, as the live source would produce it.
///
/// # Errors
/// Returns the error a live source would report for `Error` and `CliMissing`.
pub fn snapshot(f: Fixture) -> Result<Snapshot, SourceError> {
    match f {
        Fixture::Loading => return Err(SourceError::Pending),
        Fixture::CliMissing => return Err(SourceError::CliMissing),
        Fixture::Error => {
            return Err(SourceError::Cli {
                code: "E_UNEXPECTED".into(),
                message: "projects registry could not be read".into(),
                failed: vec![],
            });
        }
        _ => {}
    }
    let mut projects = project(f);
    if matches!(f, Fixture::Hackd | Fixture::HackdOff) {
        always_on_fixture(&mut projects);
    }
    if matches!(
        f,
        Fixture::Empty | Fixture::DoctorEmpty | Fixture::ResourcesEmpty
    ) {
        projects.projects.clear();
    }
    if f == Fixture::ResourcesReady
        && let Some(project) = projects.projects.first_mut()
    {
        let mut id = 0_u32;
        for branch in &mut project.branch_runtime {
            for service in &mut branch.runtime.services {
                for container in &mut service.containers {
                    container.name =
                        Some(format!("storefront-{}-{}", branch.branch, service.service));
                    id += 1;
                    container.id = Some(format!("{id:012x}"));
                    container.image = Some("example.invalid/storefront:1".into());
                    container.mounts = vec![crate::models::ContainerMount {
                        kind: "volume".into(),
                        name: Some("storefront-cache".into()),
                        ..Default::default()
                    }];
                    container.networks = vec![crate::models::ContainerNetwork {
                        name: format!("storefront-{}", branch.branch),
                    }];
                }
            }
        }
    }
    if f == Fixture::ManyProjects {
        // The selected project also has more services than fit (scrolling).
        if let Some(main) = projects.projects.first_mut() {
            for i in 1..=24 {
                let name = format!("job-{i:02}");
                main.defined_services.push(name.clone());
                if let Some(rt) = main.runtime.as_mut() {
                    rt.services
                        .push(svc(&name, container("running", "Up 2 hours")));
                }
            }
        }
        for i in 1..=40 {
            let status = if i % 3 == 0 { "running" } else { "stopped" };
            projects
                .projects
                .push(simple(&format!("project-{i:02}"), status, "compose", false));
        }
    }
    let daemon = match f {
        Fixture::DaemonDown => None,
        Fixture::DaemonMismatch => Some(DaemonApiStatus {
            status: "ok".into(),
            version: "4.3.0".into(),
            ..DaemonApiStatus::default()
        }),
        _ => Some(DaemonApiStatus {
            status: "ok".into(),
            version: CLI_VERSION.into(),
            ..DaemonApiStatus::default()
        }),
    };
    Ok(Snapshot {
        cli_version: CLI_VERSION.into(),
        daemon_compatible: daemon.as_ref().map(|d| d.version == CLI_VERSION),
        projects,
        daemon,
        doctor: Some(doctor(f)),
    })
}

/// A short log tail for the selected project.
#[must_use]
pub fn log_tail(f: Fixture) -> Vec<LogEntry> {
    let line = |service: &str, level: &str, message: &str| LogEntry {
        service: Some(service.into()),
        message: message.into(),
        stream: Some("stdout".into()),
        timestamp: Some("09:00:01".into()),
        level: Some(level.into()),
        truncated: None,
    };
    match f {
        Fixture::Stopped
        | Fixture::Loading
        | Fixture::Empty
        | Fixture::CliMissing
        | Fixture::EngineDown => vec![],
        Fixture::FailedStart => vec![
            line(
                "db",
                "info",
                "database system is ready to accept connections",
            ),
            line("api", "error", "Error: connect ECONNREFUSED 127.0.0.1:6379"),
            line("worker", "error", "fatal: missing required env QUEUE_URL"),
        ],
        Fixture::Degraded => vec![
            line("api", "info", "GET /health 200 2ms"),
            line("worker", "error", "panic: queue connection lost"),
            line("web", "info", "ready on :3000"),
        ],
        _ => vec![
            line("db", "info", "checkpoint complete"),
            line("api", "info", "GET /health 200 2ms"),
            line("web", "info", "ready on :3000"),
            line("worker", "info", "processed 12 jobs"),
        ],
    }
}

/// Fixtures that open the Doctor pane instead of a project.
#[must_use]
pub fn opens_doctor(f: Fixture) -> bool {
    matches!(
        f,
        Fixture::Doctor
            | Fixture::DoctorClean
            | Fixture::DoctorEmpty
            | Fixture::PoolIdle
            | Fixture::PoolRunning
            | Fixture::PoolStopped
            | Fixture::PoolUnknown
    )
}

/// Fixtures that load per-service usage.
#[must_use]
pub fn loads_usage(f: Fixture) -> bool {
    f == Fixture::Usage
}

/// `hack usage --json --by-service` as a fixture reports it: the
/// storefront's services (no value for `worker` from one sample) and one
/// branch instance.
///
/// # Errors
/// Never for a fixture; the signature matches the live source.
pub fn service_usage(_f: Fixture) -> Result<crate::usage::UsageReport, String> {
    const MIB: u64 = 1024 * 1024;
    crate::usage::UsageReport::from_value(serde_json::json!({
        "schema": crate::usage::USAGE_SCHEMA, "project": "storefront", "backend": "compose",
        "services": [
            {"composeProject": "storefront", "service": "api", "containers": 1, "cpuPercent": 3.2, "memUsedBytes": 212 * MIB, "memLimitBytes": 2048 * MIB},
            {"composeProject": "storefront", "service": "db", "containers": 1, "cpuPercent": 1.4, "memUsedBytes": 388 * MIB, "memLimitBytes": null},
            {"composeProject": "storefront", "service": "web", "containers": 1, "cpuPercent": 0.6, "memUsedBytes": 96 * MIB, "memLimitBytes": null},
            {"composeProject": "storefront", "service": "worker", "containers": 1, "cpuPercent": 87.5, "memUsedBytes": 640 * MIB, "memLimitBytes": null},
            {"composeProject": "storefront--feature-search", "service": "api", "containers": 1, "cpuPercent": 2.0, "memUsedBytes": 180 * MIB, "memLimitBytes": null},
            {"composeProject": "storefront--feature-search", "service": "web", "containers": 1, "cpuPercent": 0.4, "memUsedBytes": 96 * MIB, "memLimitBytes": null},
            {"composeProject": "storefront--feature-search", "service": "db", "containers": 1, "cpuPercent": 0.9, "memUsedBytes": 212 * MIB, "memLimitBytes": null}
        ]
    }))
}

/// The services `hack ps --json` marks emulated in a fixture.
#[must_use]
pub fn emulated_services(f: Fixture) -> std::collections::BTreeSet<String> {
    if f == Fixture::Usage {
        std::collections::BTreeSet::from(["worker".to_owned()])
    } else {
        std::collections::BTreeSet::new()
    }
}

/// Fixtures that open the Upgrade pane.
#[must_use]
pub fn opens_upgrade(f: Fixture) -> bool {
    matches!(f, Fixture::Upgrade | Fixture::UpgradeBlocked)
}

const UPGRADE_CHECK: &str = include_str!("../tests/fixtures/upgrade/check-v2.json");
const FIXTURE_SNAPSHOT: &str = "20260101T090000Z-fixture";

/// `hack upgrade check --json` as a fixture reports it.
///
/// # Errors
/// Never for a fixture; the signature matches the live source.
pub fn upgrade_check(f: Fixture) -> Result<crate::upgrade::CheckReport, String> {
    let mut v: serde_json::Value =
        serde_json::from_str(UPGRADE_CHECK).map_err(|e| e.to_string())?;
    if f == Fixture::UpgradeBlocked {
        v["data"]["ready"] = false.into();
        v["data"]["blockers"] = serde_json::json!([
            {"scope": "alpha", "id": "env-key", "summary": "The env key for alpha is missing; values cannot be read."}
        ]);
        v["data"]["incomplete"] = serde_json::json!([
            {"scope": "machine", "id": "docker", "summary": "Docker did not answer; the engine checks could not run."}
        ]);
    }
    crate::upgrade::CheckReport::parse(&v.to_string())
}

/// `hack upgrade review --json` as a fixture reports it.
#[must_use]
pub fn upgrade_review() -> crate::upgrade::Review {
    serde_json::from_value(serde_json::json!({
        "status": "review",
        "checkouts": [{"scope": "alpha", "project": "alpha", "root": "/work/alpha", "findings": [
            {"id": "env-format", "status": "warn", "summary": "Legacy .env layers; hack env migrate converts them.", "kind": "manual", "command": "hack env migrate", "action": "Check the converted layers before committing them."}
        ]}],
        "reasons": [{"id": "env-format", "reason": "Converting env layers rewrites files the team commits; review the change first."}]
    }))
    .unwrap_or_default()
}

/// `hack upgrade snapshot --json` as a fixture reports it.
#[must_use]
pub fn upgrade_snapshot() -> crate::upgrade::Snapshot {
    crate::upgrade::Snapshot {
        status: "created".into(),
        id: Some(FIXTURE_SNAPSHOT.into()),
        manifest_path: Some(format!(
            "/work/.hack/upgrade/snapshots/{FIXTURE_SNAPSHOT}/manifest.json"
        )),
        files: vec![
            crate::upgrade::SnapshotFile {
                path: "/work/.hack/hack.config.json".into(),
                label: "global: hack.config.json".into(),
                reason: None,
            },
            crate::upgrade::SnapshotFile {
                path: "/work/.hack/projects.json".into(),
                label: "global: projects.json".into(),
                reason: None,
            },
        ],
        complete: true,
        ..crate::upgrade::Snapshot::default()
    }
}

/// The snapshot listing as a fixture reports it.
#[must_use]
pub fn upgrade_snapshots() -> crate::upgrade::SnapshotList {
    crate::upgrade::SnapshotList {
        status: "choose".into(),
        snapshots: vec![crate::upgrade::SnapshotEntry {
            id: FIXTURE_SNAPSHOT.into(),
            created_at: Some("2026-01-01T09:00:00.000Z".into()),
            purpose: Some("hack upgrade snapshot".into()),
            files: 2,
            manifest_path: format!(
                "/work/.hack/upgrade/snapshots/{FIXTURE_SNAPSHOT}/manifest.json"
            ),
        }],
    }
}

/// A restore as a fixture reports it: one file back, one left as it is.
#[must_use]
pub fn upgrade_restore() -> crate::upgrade::Rollback {
    serde_json::from_value(serde_json::json!({
        "status": "incomplete",
        "results": [
            {"path": "/work/.hack/hack.config.json", "label": "global: hack.config.json", "status": "restored"},
            {"path": "/work/.hack/projects.json", "label": "global: projects.json", "status": "conflict",
             "message": "changed since the snapshot; left as it is"}
        ]
    }))
    .unwrap_or_default()
}

/// Fixtures that open the hackd pane.
#[must_use]
pub fn opens_hackd(f: Fixture) -> bool {
    matches!(f, Fixture::Hackd | Fixture::HackdOff)
}

/// `hack daemon status --json` as a fixture reports it.
#[must_use]
pub fn daemon_status(f: Fixture) -> Option<crate::models::DaemonStatus> {
    let json = match f {
        Fixture::HackdOff => serde_json::json!({
            "status": "stopped", "running": false,
            "service": {"manager": "launchd", "available": true, "installed": true,
                "summary": "the unit's program no longer exists",
                "next_step": "hack daemon install"}
        }),
        Fixture::DaemonDown => serde_json::json!({
            "status": "stopped", "running": false,
            "service": {"manager": "launchd", "available": true, "installed": false}
        }),
        Fixture::Loading | Fixture::CliMissing => return None,
        _ => serde_json::json!({
            "status": "running", "running": true, "api_ok": true, "pid": 4242,
            "version": "5.0.0", "cli_version": "5.0.0",
            "service": {"manager": "launchd", "available": true, "installed": true, "enabled": true}
        }),
    };
    serde_json::from_value(json).ok()
}

/// Always-on in every state the hackd pane summarises, and a login run
/// under way.
fn always_on_fixture(payload: &mut ProjectsPayload) {
    use crate::models::{AutostartGlobal, AutostartLoginRun, AutostartResult};
    for p in &mut payload.projects {
        p.autostart = match p.name.as_str() {
            "docs-site" => Some(Autostart {
                enabled: true,
                state: "on".into(),
                ..Autostart::default()
            }),
            "storefront" => Some(Autostart {
                enabled: true,
                state: "on".into(),
                last_result: Some(AutostartResult {
                    status: "skipped".into(),
                    reason: Some("engine_timeout".into()),
                    at: Some("2026-01-01T08:58:00Z".into()),
                }),
                ..Autostart::default()
            }),
            "notes" => Some(Autostart {
                enabled: true,
                state: "paused".into(),
                paused_reason: Some("manual_stop".into()),
                paused: true,
                ..Autostart::default()
            }),
            "billing-api" => Some(Autostart {
                enabled: true,
                state: "needs_attention".into(),
                failures: AutostartFailures {
                    count: 3,
                    last_at: Some("2026-01-01T08:59:00Z".into()),
                    failed_services: vec!["api".into()],
                    last_error_code: Some("start_failed".into()),
                },
                max_failures: Some(3),
                ..Autostart::default()
            }),
            _ => None,
        };
    }
    payload.autostart_global = Some(AutostartGlobal {
        paused: false,
        login_run: AutostartLoginRun {
            in_progress: true,
            started_at: Some("2026-01-01T08:57:00Z".into()),
            pending: vec!["storefront-id".into()],
            started: vec!["docs-site-id".into()],
            failed: vec!["billing-api-id".into()],
            waiting_for_engine: false,
        },
        service_ready: true,
    });
}

/// Fixtures that load doctor results (and may still show a project).
#[must_use]
pub fn loads_doctor(f: Fixture) -> bool {
    opens_doctor(f) || f == Fixture::DoctorLink
}

/// Canned doctor runs (machine run first, then per project).
#[must_use]
pub fn doctor_runs(f: Fixture) -> Vec<crate::doctor::DoctorRun> {
    use crate::doctor::DoctorRun;
    let c = |id: &str, status: &str, detail: &str| DoctorCheck {
        native_pool: None,
        id: id.into(),
        status: status.into(),
        detail: detail.into(),
        fix: None,
    };
    let report = |checks: Vec<DoctorCheck>| {
        Ok(DoctorReport {
            checks,
            summary: vec![],
        })
    };
    let ok_machine = || {
        vec![
            c("bun", "ok", ""),
            c("docker", "ok", ""),
            c("docker compose", "ok", ""),
            c("docker daemon", "ok", ""),
            c("daemon", "ok", ""),
            c("caddy local ca", "ok", ""),
            c("resolver:hack", "ok", ""),
            c("dnsmasq:53", "ok", ""),
        ]
    };
    use crate::models::{NativePoolReport, NativePoolState};
    let pool = match f {
        Fixture::PoolIdle => Some((NativePoolState::Idle, "warn", "The native VM pool is idle.")),
        Fixture::PoolRunning => Some((
            NativePoolState::InUse,
            "ok",
            "The native VM pool is in use.",
        )),
        Fixture::PoolStopped => Some((
            NativePoolState::Stopped,
            "ok",
            "The native VM pool is stopped.",
        )),
        Fixture::PoolUnknown => Some((
            NativePoolState::Unknown,
            "warn",
            "Native VM pool status unavailable.",
        )),
        _ => None,
    };
    if let Some((state, status, detail)) = pool {
        let running = matches!(state, NativePoolState::Idle | NativePoolState::InUse);
        let mut check = c("native pool idle", status, detail);
        check.native_pool = Some(NativePoolReport {
            state,
            graph_runs: if running {
                Some(u64::from(state == NativePoolState::InUse))
            } else {
                None
            },
            memory_bytes: running.then_some(512 * 1024 * 1024),
            guest_memory_mib: running.then_some(4096),
        });
        return vec![DoctorRun::machine(report(vec![check]))];
    }
    if f == Fixture::DoctorEmpty {
        let mut machine = ok_machine();
        machine[5] = c(
            "caddy local ca",
            "warn",
            "Local CA is not trusted by the system",
        );
        return vec![DoctorRun::machine(report(machine))];
    }
    if f == Fixture::DoctorClean {
        return vec![
            DoctorRun::machine(report(ok_machine())),
            DoctorRun::project(
                "storefront",
                "/work/storefront",
                report(vec![
                    c(
                        "project",
                        "ok",
                        "Found .hack/ (or legacy .dev/) at /work/storefront/.hack",
                    ),
                    c("env key", "ok", ""),
                ]),
            ),
        ];
    }
    let machine = vec![
        c("bun", "ok", ""),
        c("docker", "ok", ""),
        c("docker daemon", "ok", ""),
        c(
            "daemon",
            "warn",
            "hackd is running but incompatible with this CLI version",
        ),
        c(
            "caddy local ca",
            "warn",
            "Local CA is not trusted by the system",
        ),
        c(
            "resolver:hack",
            "error",
            "No resolver file routes .hack to the local DNS server",
        ),
        c("dnsmasq:53", "ok", ""),
        c(
            "brand new check",
            "warn",
            "A check this app does not know yet",
        ),
    ];
    vec![
        DoctorRun::machine(report(machine)),
        DoctorRun::project(
            "storefront",
            "/work/storefront",
            report(vec![
                c(
                    "project",
                    "ok",
                    "Found .hack/ (or legacy .dev/) at /work/storefront/.hack",
                ),
                c("env key", "error", "The env key file is missing"),
                c(
                    "caddy local ca",
                    "warn",
                    "Local CA is not trusted by the system",
                ),
                c(
                    "generated files",
                    "warn",
                    "A generated file is tracked by git",
                ),
            ]),
        ),
        DoctorRun::project(
            "billing-api",
            "/work/billing-api",
            report(vec![
                c(
                    "project",
                    "ok",
                    "Found .hack/ (or legacy .dev/) at /work/billing-api/.hack",
                ),
                c("env key", "error", "The env key file is missing"),
            ]),
        ),
        DoctorRun::project(
            "notes",
            "/work/notes",
            Err("hack did not answer within 60s".into()),
        ),
        DoctorRun::project(
            "capacity-3f9c1e2a",
            "/private/var/folders/xy/T/capacity-3f9c1e2a",
            Err(crate::doctor::NOT_CHECKED_MISSING.into()),
        ),
        DoctorRun::project(
            "e2e-8d41b7c0",
            "/private/var/folders/xy/T/e2e-8d41b7c0",
            Err(crate::doctor::NOT_CHECKED_MISSING.into()),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_fixtures_aggregate_as_designed() {
        let v = crate::doctor::aggregate(&doctor_runs(Fixture::Doctor));
        // daemon, caddy ca, resolver, unknown (machine); env key, generated files (project).
        assert_eq!(v.attention_count(), 6);
        assert_eq!(v.failed_runs.len(), 3);
        assert_eq!(
            v.stale_projects().collect::<Vec<_>>(),
            ["capacity-3f9c1e2a", "e2e-8d41b7c0"]
        );
        assert_eq!(v.unchecked_runs().count(), 1);
        let clean = crate::doctor::aggregate(&doctor_runs(Fixture::DoctorClean));
        assert_eq!(clean.attention_count(), 0);
        assert!(clean.passed >= 8);
        assert!(opens_doctor(Fixture::Doctor) && !opens_doctor(Fixture::Running));
    }

    #[test]
    fn all_lists_every_variant_once() {
        for fixture in enum_iterator::all::<Fixture>() {
            assert!(
                Fixture::ALL.contains(&fixture),
                "missing fixture {fixture:?}"
            );
        }
        assert_eq!(Fixture::ALL.len(), enum_iterator::cardinality::<Fixture>());
    }

    #[test]
    fn names_round_trip() {
        for &f in Fixture::ALL {
            assert_eq!(Fixture::parse(f.name()), Some(f));
        }
        assert_eq!(Fixture::parse("nope"), None);
    }

    #[test]
    fn every_fixture_has_a_snapshot_or_designed_error() {
        for &f in Fixture::ALL {
            match (f, snapshot(f)) {
                (Fixture::Loading, Err(SourceError::Pending))
                | (Fixture::CliMissing, Err(SourceError::CliMissing))
                | (Fixture::Error, Err(SourceError::Cli { .. })) => {}
                (_, Ok(s)) => assert_eq!(
                    s.projects.projects.is_empty(),
                    matches!(
                        f,
                        Fixture::Empty | Fixture::DoctorEmpty | Fixture::ResourcesEmpty
                    )
                ),
                (f, other) => panic!("{f:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn fixtures_hold_no_private_paths() {
        for &f in Fixture::ALL {
            let json = serde_json::to_string(&project(f)).unwrap();
            assert!(!json.contains("/home/") && !json.contains("/Users/"));
        }
    }
}
