//! Read the inputs that identify an existing Compose checkout. This is a
//! name for local settings. The running Compose project can have a different
//! name after environment interpolation, branch selection or a -p override.
pub(super) const NO_COMPOSE: &str = "Docker is running, but `docker compose version` failed: Hack needs the Docker Compose v2 plugin. Install it (on Ubuntu or Debian, the `docker-compose-v2` or `docker-compose-plugin` package), check with `docker compose version`, then retry.";
pub(super) const NO_DOCKER: &str = "This machine has no `docker` command, and Hack's Compose runtime needs Docker Engine with Docker Compose v2. Install them, or turn on the Docker option of the cloud or sandbox environment you are in, then check with `docker info` and `docker compose version` and retry. Without a container engine, Hack still resolves the project's env and runs host commands with it: `hack env exec --service <service> -- <command>` and `hack env explain <key> --service <service>`. See https://hack.foo/docs/v5/guides/cloud-environments";
mod aliases;
pub(crate) mod authored;
pub(crate) use aliases::project_aliases;
mod branches;
pub use aliases::manage as extra_hosts;
pub(crate) use branches::branch_metadata;
pub use branches::branches;
mod build;
mod client;
pub(crate) use client::{adoption_protocol, transport_env};
mod data;
mod docker;
mod error;
mod evidence;
mod external;
pub(crate) mod legacy_commands;
use error::Error;
pub(crate) use evidence::{authored_evidence, evidence};
mod exec;
mod files;
mod foreground;
mod freshness;
pub use exec::execute;
pub(crate) use foreground::internal_store;
pub(crate) use freshness::{Record as ImageFingerprint, service_digest, service_name};
pub(crate) use target::valid as valid_project;
mod ingress;
mod launch;
mod lifecycle;
pub(crate) use lifecycle::definition::Definition;
pub(crate) use lifecycle::hooks::worker as lifecycle_worker;
pub(crate) use lifecycle::hooks::{HookFailure, NativeHooks, only_logs};
pub use lifecycle::scoped;
pub(crate) use lifecycle::{Hygiene, ManualIntent, PRIMARY, parse_stop_timeout, wait_refusal};
pub(crate) use run::AtRest;
pub(crate) use target::file_override;
pub(crate) mod global;
mod log_snapshot;
pub(crate) use log_snapshot::lifecycle::lifecycle_records;
mod managed;
pub(crate) mod mux;
mod open;
pub(crate) mod supervisor;
pub use open::open;
pub(crate) use open::{NativeSite, caddy, native_site, ports};
pub(crate) use status::environment::{
    Report as EnvironmentReport, direct_freshness, listing as listing_env,
};
pub(crate) use status::plain_line;
pub(crate) fn route_labels(service: &serde_yaml_ng::Value) -> Vec<(String, String)> {
    run::metadata::labels(service, false)
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.starts_with("caddy"))
        .map(|(key, val)| (key.to_owned(), val.to_owned()))
        .collect()
}
mod oauth;
mod ownership;
mod pull;
pub use pull::pull;
pub(crate) mod inventory;
mod prune;
mod resource;
pub use prune::prune;
mod registry;
mod remotes;
mod resources;
pub(crate) use remotes::refuse as refuse_remote;
pub use resources::{list_resources, remove};
mod run;
pub(crate) use run::Addition as Exclusion;
pub(crate) use run::metadata::native::NativeIdentity;
pub(crate) use run::metadata::{branch_routes, concrete_host, site_label};
pub use run::one_off;
pub(crate) use run::ordinary_config;
mod metrics;
mod usage;
pub use log_snapshot::read as logs;
pub use metrics::usage;
mod status;
mod target;
pub use status::ps;
pub(crate) use status::retained_table;

use crate::{
    inputs::{absent, document},
    project::{Project, slug},
    settings,
};
use serde_json::Value;
use std::path::Path;

#[derive(PartialEq)]
pub struct Compose {
    pub name: String,
    pub settings: Value,
    pub services: Vec<String>,
}

impl Compose {
    pub(crate) fn retained_file_store(&self) -> bool {
        self.settings
            .pointer("/controlPlane/secrets/backend")
            .and_then(Value::as_str)
            == Some("encrypted_file")
    }

    pub fn read(project: &Project, start: &Path) -> Option<Self> {
        Self::parse(project, start).map(|(compose, _)| compose)
    }

    // Alias management selects the same legacy input family without needing
    // to interpret service definitions or open a Docker connection.
    pub(crate) fn settings(project: &Project, start: &Path) -> Option<Value> {
        let root = &project.root;
        let start = std::path::absolute(start).ok()?;
        // Leave mixed, adopted, legacy TOML and ambiguous directories with
        // the input selector that owns their migration diagnostics.
        if project.dir != root.join(".hack")
            || start.canonicalize().ok()? != start
            || !start.starts_with(root)
            || !absent(&project.dir.join("hack.project.json"))
            || !absent(&project.dir.join("hack.toml"))
            || start
                .ancestors()
                .take_while(|p| p.starts_with(root))
                .any(|p| !absent(&p.join(".hack/.internal/legacy-compose-adoption-v1")))
        {
            return None;
        }
        let settings = match document(&project.dir.join("hack.config.json"))? {
            None => Value::Object(Default::default()),
            Some(text) => serde_json::from_str::<Value>(&text).ok()?,
        };
        if settings.as_object()?.contains_key("schema_version") {
            return None;
        }
        Some(settings)
    }

    pub(crate) fn parse(project: &Project, start: &Path) -> Option<(Self, serde_yaml_ng::Value)> {
        let settings = Self::settings(project, start)?;
        let compose = document(&project.dir.join("docker-compose.yml"))??;
        if !crate::inputs::ordinary_yaml(&compose) {
            return None;
        }
        let yaml = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&compose).ok()?;
        Self::from_document(project, settings, &yaml).map(|compose| (compose, yaml))
    }

    /// Project inspection fingerprints the bytes before parsing. Use that
    /// same observation for names instead of reopening either input.
    pub(crate) fn from_document(
        project: &Project,
        settings: Value,
        yaml: &serde_yaml_ng::Value,
    ) -> Option<Self> {
        let root = &project.root;
        let name = match yaml.as_mapping()?.get("name") {
            None => "",
            Some(v) => settings::trim(v.as_str()?),
        };
        let name = if name.is_empty() {
            match settings.get("name") {
                None => "",
                Some(v) => settings::trim(v.as_str()?),
            }
        } else {
            name
        };
        let name = if name.is_empty() {
            slug(root.file_name()?.to_str()?)?
        } else {
            name.to_owned()
        };
        if !name.is_ascii() || name.chars().any(char::is_control) || !project.unchanged() {
            return None;
        }
        let services = match yaml.get("services") {
            Some(value) if !value.is_null() => value
                .as_mapping()?
                .keys()
                .map(|key| key.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
            _ => Vec::new(),
        };
        Some(Self {
            name,
            settings,
            services,
        })
    }
}

/// Resolve a branch before consulting Docker. A detached worktree still
/// needs the existing interactive notice or refusal from the project resolver.
#[derive(PartialEq)]
pub(crate) struct Instance {
    pub(crate) branch: Option<String>,
    automatic: bool,
}
impl Instance {
    /// Authored runs share the raw branch key with the compiler and pool.
    /// A Compose slug could silently select another authored instance.
    #[cfg(direct_authored)]
    pub(crate) fn authored(cmd: &crate::cli::Invocation) -> Option<Self> {
        let branch = cmd.value("branch");
        if let Some(name) = branch {
            hack_runtime_core::validate_branch(name).ok()?;
        }
        Some(Self {
            branch: branch.map(str::to_owned),
            automatic: false,
        })
    }
    pub(crate) fn select(
        cmd: &crate::cli::Invocation,
        project: &Project,
        config: &Value,
        signal: &std::sync::atomic::AtomicUsize,
    ) -> Option<Self> {
        Self::resolve(cmd, project, config, signal, false)?.ok()
    }

    /// A host without a shared pool must explain a missing branch to the
    /// caller. Other dispatchers can defer to the full project resolver.
    pub(crate) fn select_direct(
        cmd: &crate::cli::Invocation,
        project: &Project,
        config: &Value,
        signal: &std::sync::atomic::AtomicUsize,
    ) -> Option<Result<Self, &'static str>> {
        Self::resolve(cmd, project, config, signal, false)
    }

    /// The packaged engine probe and dispatch must agree. Inventory stays
    /// silent and only a committed Compose launch prints the notice.
    fn for_selection(
        cmd: &crate::cli::Invocation,
        project: &Project,
        config: &Value,
        signal: &std::sync::atomic::AtomicUsize,
    ) -> Option<Self> {
        let text_start = matches!(cmd.path.as_str(), "up" | "restart");
        Self::resolve(cmd, project, config, signal, text_start)?.ok()
    }

    fn resolve(
        cmd: &crate::cli::Invocation,
        project: &Project,
        config: &Value,
        signal: &std::sync::atomic::AtomicUsize,
        text_start: bool,
    ) -> Option<Result<Self, &'static str>> {
        let explicit = cmd
            .value("branch")
            .map(settings::trim)
            .filter(|s| !s.is_empty());
        let mut automatic = false;
        let branch = if let Some(name) = explicit {
            if !name.is_ascii() {
                return None;
            }
            Some(crate::project::slug(name).unwrap_or_else(|| "branch".to_owned()))
        } else {
            let enabled = match config
                .get("worktree")
                .and_then(|w| w.get("auto_branch").or_else(|| w.get("autoBranch")))
            {
                Some(v) => v.as_bool()?,
                None => true,
            };
            if enabled && let Some(root) = crate::worktree::enclosing(&project.root)? {
                // Only Compose startup can emit the text notice and check for
                // conflicting instances before it starts services.
                if !text_start
                    && !cmd.flag("json")
                    && !matches!(
                        cmd.path.as_str(),
                        "use"
                            | "exec"
                            | "run"
                            | "commands show"
                            | "commands read"
                            | "commands cancel"
                    )
                {
                    return Some(Err(
                        "Linked Git worktree detected. Pass --branch <name> to select the project instance.",
                    ));
                }
                automatic = true;
                let branch = crate::worktree::linked(root, signal)??.branch(root, signal)?;
                if crate::worktree::enclosing(&project.root)? != Some(root) {
                    return None;
                }
                Some(branch)
            } else {
                None
            }
        };
        Some(Ok(Self { branch, automatic }))
    }

    fn name(&self, base: &str) -> String {
        self.branch
            .as_ref()
            .map_or_else(|| base.to_owned(), |branch| format!("{base}--{branch}"))
    }

    fn notice_text(&self) -> Option<String> {
        if !self.automatic {
            return None;
        }
        let branch = self.branch.as_ref()?;
        Some(format!(
            "Linked worktree detected → using branch instance \"{branch}\" (override with --branch <name>, disable with worktree.auto_branch=false)"
        ))
    }

    pub(crate) fn notice(&self) {
        if let Some(message) = self.notice_text() {
            crate::output::diagnostic(&message);
        }
    }
}

/// The start preflight's plugin diagnosis without a project. There are no
/// managed values to redact from an engine diagnostic.
pub(crate) fn doctor_plugin(
    file: Option<&std::path::Path>,
    signal: &std::sync::atomic::AtomicUsize,
) -> Result<String, String> {
    use std::{
        io::ErrorKind,
        time::{Duration, Instant},
    };
    const HUNG: &str = "docker compose version did not finish within Hack's inspection time limit, so it was stopped. The Docker engine may be hung or heavily loaded; check `docker info` and retry.";
    let Some(file) = file else {
        return Err("docker not found in PATH".into());
    };
    let mut command = docker::command_at(file);
    command.args(["compose", "version", "--short"]);
    match docker::read(
        &mut command,
        signal,
        Instant::now() + Duration::from_secs(8),
    ) {
        Ok(reply) if reply.code == 0 => {
            let version = crate::settings::trim(&reply.stdout);
            Ok(if version.is_empty() {
                "docker compose version succeeded".into()
            } else {
                version.to_owned()
            })
        }
        Ok(reply) => {
            let (code, message) = status::engine_failure(&reply, &[]);
            Err(
                if code == "E_DOCKER_UNAVAILABLE"
                    || message.starts_with("Permission denied connecting")
                {
                    message.replacen("docker compose ps did", "docker compose version did", 1)
                } else {
                    NO_COMPOSE.into()
                },
            )
        }
        Err(e) => Err(match e.kind() {
            ErrorKind::TimedOut => HUNG.into(),
            ErrorKind::NotFound | ErrorKind::PermissionDenied => NO_DOCKER.into(),
            _ => crate::process::spawn_failure(&e, "docker").unwrap_or_else(|| NO_COMPOSE.into()),
        }),
    }
}

pub(crate) fn doctor_probe(args: &[&str], signal: &std::sync::atomic::AtomicUsize) -> bool {
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    let client = client::Client {
        cwd: &cwd,
        globals: &managed::Values::new(),
        signal,
    };
    let Some(mut command) = crate::host::Program::isolated(&client.helper(args)) else {
        return false;
    };
    crate::process::Task::capture_bounded(
        &mut command,
        &[],
        signal,
        std::time::Duration::from_secs(5),
        4096,
        4096,
    )
    .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
}
