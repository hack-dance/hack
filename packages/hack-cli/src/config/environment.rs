//! Names and paths for managed env layers. Listing a layer never resolves
//! references, fetches keys, decrypts data or starts a container engine.
mod access;
pub(crate) use access::HookBatch;
mod audit;
pub(crate) use audit::{audit_layers, layer_problems};
mod apply;
mod authority;
pub use apply::apply;
mod backend;
pub(crate) use backend::{BackendPurpose, daemon_auto_start, file_backend, login_wait};
pub use backend::{backend_status, backend_use};
pub(super) mod editor;
mod envelope;
mod execution;
mod keys;
pub(super) use execution::no_legacy;
mod host;
mod hydrate;
pub use hydrate::hydrate;
pub(super) mod input;
pub use host::HostEnv;
pub(super) mod layers;
mod materialize;
pub(crate) use materialize::generated as materialized_state;
pub use materialize::materialize;
pub(super) mod migration;
pub use migration::migrate;
mod external;
mod mutate;
mod overlay;
mod perms;
mod protect;
mod reference;
pub use perms::repair;
pub use protect::protect;
mod yaml;
pub(crate) use mutate::missing_input as missing_environment_input;
pub use mutate::run as mutate_environment;
mod show;
mod write;
use super::{bundle, resolve};
use crate::{
    cli::Invocation,
    compose::Compose,
    inputs, output,
    process::QuitSignals,
    project::{Project, slug},
    settings, worktree,
};
pub use execution::ExecutionEnv;
use hack_config_compiler::local::ResolveResult;
use hack_runtime_core::Hex;
pub use overlay::{add as add_overlay, menu as environment_menu};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
pub use show::inspect as inspect_environment;
use std::{
    collections::BTreeSet,
    env, fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};
pub(crate) use write::{READ_ONLY as IGNORE_READ_ONLY, merged as managed_ignore};

// A migration can replace several files independently. Its owner diagnoses
// incomplete journals. A partial publication must never be rendered as final.
pub(super) fn clear_journal(home: &Path, root: &Path) -> Option<()> {
    migration::clear(home, root)
}

#[derive(PartialEq)]
struct Selection {
    project: Project,
    name: String,
    home: PathBuf,
    primary: Option<PathBuf>,
    overlay: Option<String>,
    authored: bool,
    services: BTreeSet<String>,
}

pub(crate) fn legacy_default(config: &Value) -> Option<String> {
    let current = config.get("env");
    let first = |v: &Value, a: &str, b: &str| {
        [a, b]
            .into_iter()
            .find_map(|key| v.get(key).and_then(Value::as_str).map(str::to_owned))
            .and_then(|s| slug(&s))
    };
    current
        .and_then(|v| first(v, "defaultOverlay", "default_overlay"))
        .or_else(|| first(config, "defaultEnvConfig", "default_env_config"))
        .and_then(|s| resolve::overlay(&s).flatten())
}

pub(crate) fn compose_primary(
    project: &Project,
    config: &Value,
    signal: &AtomicUsize,
) -> Option<Option<PathBuf>> {
    let root = &project.root;
    if inputs::absent(&root.join(".git"))
        || !root.join(".git").symlink_metadata().ok()?.is_file()
        || !worktree::enabled()
        || matches!(
            settings::var("HACK_WORKTREE_INHERIT_LOCAL")?
                .to_ascii_lowercase()
                .as_str(),
            "0" | "false" | "off" | "no"
        )
    {
        return Some(None);
    }
    if let Some(worktree) = config.get("worktree")
        && let Some(flag) = worktree
            .get("inherit_local")
            .or_else(|| worktree.get("inheritLocal"))
        && !flag.as_bool()?
    {
        return Some(None);
    }
    let checkout = worktree::linked(root, signal)??;
    let dir = checkout.primary.join(".hack");
    if inputs::absent(&dir) {
        return Some(None);
    }
    if dir.symlink_metadata().ok()?.is_dir()
        && dir.canonicalize().ok()? == dir
        && checkout.unchanged(root, signal)
    {
        Some(Some(checkout.primary))
    } else {
        None
    }
}

struct InvalidProject;
impl InvalidProject {
    fn report(self, machine: bool) -> io::Result<ExitCode> {
        output::failure(
            machine,
            "E_CONFIG_INVALID",
            "The native project file does not validate, so its env selection is unknown. Run hack config validate.",
        )
    }
}
impl Selection {
    fn read(cmd: &Invocation, signal: &AtomicUsize) -> Option<Self> {
        Self::resolve(cmd, signal)?.ok()
    }
    fn resolve(cmd: &Invocation, signal: &AtomicUsize) -> Option<Result<Self, InvalidProject>> {
        let active = settings::activated_cli_home().ok()?;
        // A pending named selection belongs to the registry in the active
        // home, which can be different from the caller's registry.
        if cmd.value("project").is_some() && active.is_some() {
            return None;
        }
        let home = active.clone().or_else(settings::home)?;
        let project = Project::select(cmd).ok()?;
        clear_journal(&home, &project.root)?;
        let start = if cmd.value("project").is_some() {
            project.root.as_path()
        } else {
            Project::input_start(cmd)?
        };
        let (doc, overlay, primary, authored, services) =
            if inputs::absent(&project.dir.join("docker-compose.yml")) {
                if env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
                    return None;
                }
                let prepared = resolve::prepare(cmd, &[], signal, active)?;
                if prepared.root != project.root || !project.unchanged() {
                    return None;
                }
                let overlay = match prepared.result {
                    ResolveResult::Success {
                        local_resolution, ..
                    } => local_resolution.overlay,
                    // Explicit layer edits do not consult the project's default overlay.
                    // A linked checkout still needs a resolved inheritance policy.
                    ResolveResult::Failure { .. }
                        if matches!(cmd.path.as_str(), "env set" | "env add" | "env unset")
                            && !cmd.flag("secret")
                            && !cmd.flag("ref")
                            && cmd.value("@key").is_some()
                            && (inputs::absent(&project.root.join(".git"))
                                || project.root.join(".git").symlink_metadata().ok()?.is_dir()) =>
                    {
                        inputs::Authored::select(&project, start)?
                            .unchanged()
                            .then_some(())?;
                        no_legacy(&project.dir)?;
                        None
                    }
                    ResolveResult::Failure { .. } => return Some(Err(InvalidProject)),
                };

                let services = ["services", "jobs"]
                    .into_iter()
                    .filter_map(|name| prepared.input.get(name)?.as_object())
                    .flat_map(|group| group.keys().cloned())
                    .collect();
                (prepared.input, overlay, prepared.primary, true, services)
            } else {
                let compose = Compose::read(&project, start)?;
                let config = compose.settings;
                let primary = compose_primary(&project, &config, signal)?;
                let overlay = legacy_default(&config);
                (
                    config,
                    overlay,
                    primary,
                    false,
                    compose.services.into_iter().collect(),
                )
            };
        let raw = doc
            .get("name")
            .and_then(Value::as_str)
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(project.label());
        if !raw.is_ascii() || !project.unchanged() {
            return None;
        }
        let name = slug(raw).unwrap_or_else(|| "project".to_owned());
        let selected = Self {
            project,
            name,
            home,
            primary,
            overlay,
            authored,
            services,
        };
        selected.unchanged()?;
        Some(Ok(selected))
    }

    fn unchanged(&self) -> Option<()> {
        if let Some(root) = &self.primary {
            clear_journal(&self.home, root)?;
        }
        clear_journal(&self.home, &self.project.root)?;
        self.project.unchanged().then_some(())
    }

    fn overlays(&self, signal: &AtomicUsize) -> Option<Vec<Overlay>> {
        let dir = &self.project.dir;
        let primary = self.primary.as_ref().map(|root| root.join(".hack"));
        let mut names = BTreeSet::new();
        collect_names(dir, false, &mut names)?;
        if let Some(parent) = &primary {
            collect_names(parent, true, &mut names)?;
        }
        // A tracked hack.env.local.yaml predates the checkout-local base
        // layer. Outside Git, its environment field distinguishes the two.
        if legacy_local(&self.project.root, signal)? {
            names.insert("local".into());
        }
        if let Some(default) = &self.overlay {
            names.insert(default.clone());
        }
        let mut all = Vec::new();
        for name in names {
            if resolve::overlay(&name).flatten().as_deref() != Some(name.as_str()) {
                continue;
            }
            let path = dir.join(format!("hack.env.{name}.yaml"));
            let local = format!("hack.env.{name}.local.yaml");
            let local_path = dir.join(&local);
            let inherited_local_path = primary.as_ref().map(|p| p.join(&local));
            all.push(Overlay {
                default: self.overlay.as_ref() == Some(&name),
                name,
                exists: path.symlink_metadata().is_ok(),
                path,
                local_exists: local_path.symlink_metadata().is_ok(),
                local_path,
                inherited_local_exists: inherited_local_path
                    .as_ref()
                    .is_some_and(|p| p.symlink_metadata().is_ok()),
                inherited_local_path,
            });
        }
        self.unchanged()?;
        Some(all)
    }
}

/// Names visible for an unselected Compose invocation, including the
/// primary checkout's local layers and the tracked legacy local overlay.
pub(crate) fn available_overlays(
    project: &Project,
    config: &Value,
    signal: &AtomicUsize,
) -> Option<Vec<String>> {
    let primary = compose_primary(project, config, signal)?;
    let mut names = editor_names(
        project,
        primary.as_deref(),
        legacy_default(config).as_deref(),
        legacy_local(&project.root, signal)?,
    )?;
    names.sort_by(|a, b| crate::output::locale_cmp(a, b));
    Some(names)
}

pub(super) fn editor_names(
    project: &Project,
    primary: Option<&Path>,
    default: Option<&str>,
    tracked: bool,
) -> Option<Vec<String>> {
    let mut names = BTreeSet::new();
    collect_names(&project.dir, false, &mut names)?;
    if let Some(root) = primary {
        collect_names(&root.join(".hack"), true, &mut names)?;
    }
    if tracked {
        names.insert("local".into());
    }
    if let Some(default) = default {
        names.insert(default.to_owned());
    }
    Some(names.into_iter().collect())
}

fn collect_names(dir: &Path, inherited: bool, names: &mut BTreeSet<String>) -> Option<()> {
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let kind = entry.file_type().ok()?;
        if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        let file = entry.file_name();
        let Some(layer) = file
            .to_str()
            .and_then(|s| s.strip_prefix("hack.env."))
            .and_then(|s| s.strip_suffix(".yaml"))
        else {
            continue;
        };
        let name = match layer.strip_suffix(".local") {
            Some(name) => name,
            None if inherited => continue,
            None => layer,
        };
        if name != "local" && resolve::overlay(name).flatten().as_deref() == Some(name) {
            names.insert(name.into());
        }
    }
    Some(())
}

fn nested_compose(root: &Path) -> bool {
    inputs::absent(&root.join(".git")) && !inputs::absent(&root.join(".hack/docker-compose.yml"))
}

// CLI commands use the index that owns the project path, including a
// nested project. The native service compiler has a separate reader.
fn local_tracking(root: &Path, signal: &AtomicUsize) -> Option<Option<bool>> {
    if inputs::absent(&root.join(".git")) {
        Some(worktree::project_local_role(root, signal)?.tracked)
    } else {
        worktree::tracked_local(root, signal)
    }
}

pub(super) fn editor_local(root: &Path, signal: &AtomicUsize) -> Option<bool> {
    let path = root.join(".hack/hack.env.local.yaml");
    if inputs::absent(&path) {
        return Some(false);
    }
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    if let Some(tracked) = local_tracking(root, signal)? {
        return Some(tracked);
    }
    let text = inputs::document(&path)??;
    Some(
        serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text)
            .ok()
            .is_some_and(|doc| doc.get("environment").and_then(|v| v.as_str()) == Some("local")),
    )
}

fn legacy_local(root: &Path, signal: &AtomicUsize) -> Option<bool> {
    let path = root.join(".hack/hack.env.local.yaml");
    if inputs::absent(&path) {
        return Some(false);
    }
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    if let Some(tracked) = local_tracking(root, signal)? {
        return Some(tracked);
    }
    let text = inputs::document(&path)??;
    if !crate::inputs::ordinary_yaml(&text) {
        return None;
    }
    let doc = yaml::metadata(&text)?;
    Some(doc.get("environment").and_then(|v| v.as_str()) == Some("local"))
}

#[derive(Serialize)]
struct Overlay {
    name: String,
    path: PathBuf,
    exists: bool,
    local_path: PathBuf,
    local_exists: bool,
    inherited_local_path: Option<PathBuf>,
    inherited_local_exists: bool,
    default: bool,
}

impl Overlay {
    fn row(&self) -> String {
        let flags = [
            (self.exists, "committed"),
            (self.local_exists, "local"),
            (self.inherited_local_exists, "inherited"),
            (self.default, "default"),
        ];
        let states = flags
            .into_iter()
            .filter_map(|(present, label)| present.then_some(label))
            .collect::<Vec<_>>()
            .join(",");
        let state = if states.is_empty() {
            "configured"
        } else {
            &states
        };
        format!("{}\t{state}\t.hack/hack.env.{}.yaml", self.name, self.name)
    }
}

pub fn list_overlays(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["path", "project", "json", "no-interactive"]) {
        return None;
    }
    let machine = cmd.flag("json");
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let prepared = Selection::resolve(cmd, signal);
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    let selected = match prepared? {
        Ok(p) => p,
        Err(failure) => return Some(failure.report(machine)),
    };
    if selected.authored
        && let Some(error) = bundle::check(exe, machine, signal)
    {
        return Some(error);
    }
    let listed = selected.overlays(signal);
    if let Some(exit) = bundle::interrupted(signal) {
        return Some(Ok(exit));
    }
    let overlays = listed?;
    #[derive(Serialize)]
    struct Report {
        project: String,
        overlays: Vec<Overlay>,
        schema: &'static str,
    }
    let result = if machine {
        output::result(Report {
            project: selected.name,
            overlays,
            schema: "hack.env-overlays.v1",
        })
    } else if overlays.is_empty() {
        output::text("No env overlays.")
    } else {
        output::text(
            &overlays
                .iter()
                .map(Overlay::row)
                .collect::<Vec<_>>()
                .join("\n"),
        )
    };
    Some(result.map(|()| ExitCode::SUCCESS))
}
