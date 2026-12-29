//! Resolve a local Compose copy before any action. A saved launch owns its
//! overlay and base. Ambiguous legacy identities need the full resolver.
use super::{Compose, Instance, client::Client, launch::State};
use crate::{
    cli::Invocation,
    config::{self, Engine, ExecutionEnv},
    inputs::{self, absent},
    process,
    project::Project,
    settings,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env, path::Path, sync::atomic::AtomicUsize};

#[derive(Clone, Copy)]
pub(super) enum Purpose {
    Dispatch,
    Inventory,
}

impl Purpose {
    // Inventory may read through a linked checkout to establish the owner.
    // Keep that read policy for rechecks, without granting dispatch the link.
    fn origin<'a>(self, cmd: &'a Invocation, project: &'a Project) -> &'a Path {
        match self {
            Self::Inventory => project.engine_origin(cmd),
            Self::Dispatch => start(cmd, project),
        }
    }
}

pub(super) struct Selection {
    purpose: Purpose,
    pub project: Project,
    pub(super) compose: Compose,
    pub(super) yaml: serde_yaml_ng::Value,
    pub(super) instance: Instance,
    pub launch: State,
    // Distinguish an omitted overlay from an explicit base selection.
    pub requested: Option<Option<String>>,
    pub(super) environment: ExecutionEnv,
    pub(super) oauth: Option<super::oauth::Patch>,
    pub(super) delivery: super::external::Delivery,
    pub(super) globals: BTreeMap<String, String>,
}

pub(super) struct Target {
    pub name: Option<String>,
    pub expected: Option<String>,
}

pub(super) fn start<'a>(cmd: &'a Invocation, project: &'a Project) -> &'a Path {
    project.origin(cmd)
}

pub(super) fn engine(cmd: &Invocation, doc: &Value) -> Option<Engine> {
    match config::configured_engine(Some(doc))? {
        Some(engine) => Some(engine),
        None if settings::pending_candidate() && cmd.value("expect-compose-project").is_none() => {
            crate::standard::candidate::compose(cmd)
        }
        None => Some(Engine::Compose),
    }
}

// Managed layers have already selected their provider in ExecutionEnv.
// A legacy store pointer is kept for rollback until cleanup is complete.
fn provider_only(config: &Value, project: &Project) -> Option<()> {
    if let Some(control) = config.as_object()?.get("controlPlane") {
        crate::config::local_control(control)?;
        if let Some(secrets) = control.get("secrets")
            && (!secrets.is_object()
                || (absent(&project.dir.join("hack.env.default.yaml"))
                    && absent(&project.dir.join("hack.env.json"))))
        {
            return None;
        }
    }
    Some(())
}

fn ordinary(cmd: &Invocation, project: &Project, config: &Value, purpose: Purpose) -> Option<()> {
    if ["requires", "remotes", "min_cli_version", "tools"]
        .iter()
        .any(|k| config.get(k).is_some())
    {
        if matches!(purpose, Purpose::Dispatch) {
            crate::config::legacy::prerequisites::validate(config).ok()?;
        }
        // Automatic inventory validates declarations but never runs a tool
        // or a login. Leave remote selection with its existing owner.
        let local_inventory = matches!(purpose, Purpose::Inventory)
            && config["remotes"].as_object().is_none_or(|v| v.is_empty());
        if !local_inventory
            && !matches!(
                cmd.path.as_str(),
                "exec" | "logs" | "up" | "down" | "restart" | "run"
            )
        {
            return None;
        }
        if matches!(cmd.path.as_str(), "run" | "restart")
            && config["remotes"].as_object().is_some_and(|v| !v.is_empty())
        {
            return None;
        }
    }
    // Exec, run and ps never control persistent project processes. Lifecycle
    // writers recheck the selected owner before every mutation. An empty
    // directory without a journal can still mean a writer is starting.
    if (!matches!(cmd.path.as_str(), "logs" | "ps" | "exec" | "run")
        && super::lifecycle::hooks::only_logs(&project.dir).is_none()
        && (absent(&project.dir.join(".internal/lifecycle/state.json"))
            || super::lifecycle_records(&project.dir).is_none()))
        || !absent(
            &settings::config_path()?
                .with_file_name("registry")
                .join("nodes.json"),
        )
        || match purpose {
            Purpose::Dispatch => engine(cmd, config)? != Engine::Compose,
            Purpose::Inventory => config::configured_engine(Some(config))?.is_some(),
        }
    {
        return None;
    }
    provider_only(config, project)?;
    if let Some(doc) = inputs::global_document(None)? {
        let value: Value = serde_json::from_str(&doc).ok()?;
        provider_only(&value, project)?;
    }
    Some(())
}

pub(super) const CHANGED: &str =
    "The Compose project changed since the desktop listing. Refresh and try again.";
pub(super) const UNRESOLVED: &str = "Could not resolve the Compose project name.";

fn yaml_name(yaml: &serde_yaml_ng::Value) -> Option<&str> {
    yaml.get("name")
        .and_then(|v| v.as_str())
        .map(settings::trim)
        .filter(|s| !s.is_empty())
}

fn requires_name_probe(
    configured: &str,
    branch: Option<&str>,
    globals: &BTreeMap<String, String>,
) -> bool {
    let overridden = globals
        .get("COMPOSE_PROJECT_NAME")
        .map(|v| !v.is_empty())
        .unwrap_or_else(|| env::var_os("COMPOSE_PROJECT_NAME").is_some_and(|s| !s.is_empty()));
    configured.contains('$') || (branch.is_none() && overridden)
}

fn literal(configured: &str, yaml: Option<&str>, branch: Option<&str>) -> String {
    if branch.is_some() {
        configured.to_owned()
    } else {
        normalize(yaml.unwrap_or(".hack"))
    }
}

pub(super) fn project_name(
    base: String,
    branch: Option<&str>,
    expected: Option<&str>,
) -> Result<String, &'static str> {
    if !valid(&base) {
        return Err(UNRESOLVED);
    }
    let name = match branch {
        Some(branch) => format!("{base}--{branch}"),
        None => base,
    };
    if expected.is_some_and(|e| e != name) {
        return Err(CHANGED);
    }
    Ok(name)
}

impl Selection {
    pub fn prepare(
        cmd: &Invocation,
        project: Project,
        signal: &AtomicUsize,
    ) -> Option<Result<Self, super::error::Error>> {
        use super::error::Error;
        let mut selected =
            match Self::prepare_with(cmd, project, signal, Purpose::Dispatch, |exact, overlay| {
                Some(Ok(ExecutionEnv::for_compose(
                    cmd,
                    exact,
                    settings::home()?,
                    overlay,
                    signal,
                )?))
            })? {
                Ok(selected) => selected,
                Err(message) => return Some(Err(Error::compose(message))),
            };
        // Explicit Compose skips engine inventory. A base can spell the
        // same label as a branch, but cannot authorize that branch's work.
        if matches!(
            cmd.path.as_str(),
            "up" | "restart" | "down" | "logs" | "exec" | "run"
        ) && cmd.value("expect-compose-project").is_none()
            && let Some(name) = selected.log_project()
            && let Err(error) = selected.launch.bind_label(name)
        {
            return Some(Err(error));
        }
        Some(Ok(selected))
    }

    pub(super) fn prepare_with(
        cmd: &Invocation,
        project: Project,
        signal: &AtomicUsize,
        purpose: Purpose,
        environment: impl FnOnce(
            Project,
            Option<Option<String>>,
        ) -> Option<Result<ExecutionEnv, &'static str>>,
    ) -> Option<Result<Self, &'static str>> {
        let origin = purpose.origin(cmd, &project);
        let (compose, mut yaml) = Compose::parse(&project, origin)?;
        // Reject a known config error before selecting an overlay, opening a
        // store or handing the first observation to Docker. The inventory
        // caller reports a generic refusal, never the project's values.
        if matches!(purpose, Purpose::Inventory)
            && config::legacy::validate(&compose.settings).is_err()
        {
            return Some(Err(UNRESOLVED));
        }
        ordinary(cmd, &project, &compose.settings, purpose)?;
        let instance = Instance::for_selection(cmd, &project, &compose.settings, signal)?;
        // A stale desktop key is refused before looking up any saved
        // launch. Only a literal name can be resolved without Docker.
        let explicit = cmd.value("expect-compose-project");
        let branch = instance.branch.as_deref();
        let literal_key = !compose.name.contains('$')
            && (branch.is_some()
                || (absent(&project.dir.join(".env"))
                    && settings::var("COMPOSE_ENV_FILES")?.is_empty()
                    && env::var_os("COMPOSE_PROJECT_NAME").is_none_or(|s| s.is_empty())));
        // The file browser can resolve a dynamic name with a separate
        // Docker probe. Logs and exec only admit a preflight literal here.
        if explicit.is_some() && !literal_key && matches!(cmd.path.as_str(), "logs" | "exec") {
            return None;
        }
        if explicit.is_some()
            && literal_key
            && let Err(message) = project_name(
                literal(&compose.name, yaml_name(&yaml), branch),
                branch,
                explicit,
            )
        {
            // A branch exec records usage before a stale-key refusal.
            // Leave this early failure with its owner, before any notice.
            if cmd.path == "exec" && branch.is_some() {
                return None;
            }
            if matches!(cmd.path.as_str(), "up" | "restart")
                || (cmd.path == "down" && cmd.value("service").is_none())
            {
                let _ = crate::project::registration::touch_compose(&project, &compose.settings);
            }
            instance.notice();
            return Some(Err(message));
        }
        let requested = match cmd.value("env") {
            Some(name) => Some(config::overlay(name)?),
            None => None,
        };
        let inventory = matches!(purpose, Purpose::Inventory) && explicit.is_none();
        let requested_inventory = inventory && requested.is_some();
        let current = literal(&compose.name, yaml_name(&yaml), branch);
        // An explicit --env must resolve today's name even if a saved launch
        // was pinned. Inventory never invokes Compose for interpolation.
        if requested_inventory && compose.name.contains('$') {
            return Some(Err(UNRESOLVED));
        }
        let mut launch = if inventory
            && branch.is_none()
            && requested.is_none()
            && !settings::var("COMPOSE_PROJECT_NAME")?.is_empty()
        {
            State::pinned_inventory(&project.dir, &compose.name)?
        } else if inventory
            && (literal_key
                || requested_inventory
                || cmd.path == "ps"
                    && !compose.name.contains('$')
                    && settings::var("COMPOSE_PROJECT_NAME")?.is_empty())
            && current == compose.name
        {
            match State::inventory(&project.dir, branch, &current, requested_inventory)? {
                Ok(launch) => launch,
                Err(reason) => return Some(Err(reason)),
            }
        } else {
            State::read(&project.dir, branch, explicit)?
        };
        // Remember whether there was a saved copy even if today's literal
        // label has no entry. An environment override can still change it.
        let requested_dispatch = matches!(purpose, Purpose::Dispatch)
            && requested.is_some()
            && explicit.is_none()
            && launch.selected.is_some();
        if requested.is_some()
            && let Some(saved) = &launch.selected
        {
            if compose.name.contains('$') {
                return None;
            }
            if saved.base != current {
                // A lossy slug or a rendered name may need the legacy resolver.
                if !requested_dispatch
                    || !literal_key
                    || current != compose.name
                    || crate::project::slug(&current).as_deref() != Some(current.as_str())
                {
                    return None;
                }
                launch.select_current(&current)?;
            }
        }
        let overlay = requested
            .clone()
            .or_else(|| launch.selected.as_ref().map(|s| s.overlay.clone()));
        let exact = Project::exact(&project.root, &project.dir)?;
        let environment = match environment(exact, overlay)? {
            Ok(env) => env,
            Err(reason) => return Some(Err(reason)),
        };
        let globals = environment.compose_globals(signal)?;
        let needs_probe = requires_name_probe(&compose.name, branch, &globals);
        // Only use a different overlay for a scoped change if it still
        // selects the same literal project. A pinned name must not hide
        // interpolation or a dotenv override.
        let scoped = match cmd.path.as_str() {
            "down" => cmd.value("service").is_some(),
            "up" | "restart" => cmd.values("@services").next().is_some(),
            _ => false,
        };
        if scoped
            && let (Some(overlay), Some(saved)) = (&requested, &launch.selected)
            && overlay != &saved.overlay
            && (!literal_key || needs_probe || saved.base != compose.name)
        {
            return None;
        }
        if needs_probe {
            if requested_inventory {
                return Some(Err(UNRESOLVED));
            }
            if requested_dispatch {
                return None;
            }
        }
        // Named dotenv files can change the base independently of these layers.
        if !settings::var("COMPOSE_ENV_FILES")?.is_empty()
            || globals
                .get("COMPOSE_ENV_FILES")
                .is_some_and(|v| !v.is_empty())
        {
            return None;
        }
        let oauth = if matches!(cmd.path.as_str(), "up" | "restart") {
            super::oauth::Patch::plan(&project.dir, &compose.settings, &mut yaml)?
        } else {
            None
        };
        let selected = Self {
            purpose,
            oauth,
            project,
            compose,
            yaml,
            instance,
            launch,
            requested,
            environment,
            delivery: Default::default(),
            globals,
        };
        if explicit.is_some() && cmd.path != "logs" {
            selected.client(signal).selection_dir()?;
        }
        selected.recheck(cmd, signal)?;
        Some(Ok(selected))
    }

    pub fn recheck(&self, cmd: &Invocation, signal: &AtomicUsize) -> Option<()> {
        self.launch.recheck(&self.project.dir)?;
        self.recheck_inputs(cmd, signal)
    }
    pub fn recheck_inputs(&self, cmd: &Invocation, signal: &AtomicUsize) -> Option<()> {
        let project = &self.project;
        let (compose, yaml) = Compose::parse(project, self.purpose.origin(cmd, project))?;
        ordinary(cmd, project, &compose.settings, self.purpose)?;
        if compose != self.compose
            || self.yaml_current(&yaml).is_none()
            || Project::select(cmd).ok()? != *project
            || Instance::for_selection(cmd, project, &compose.settings, signal)? != self.instance
            || self.environment.compose_globals(signal)? != self.globals
        {
            return None;
        }
        Some(())
    }

    pub fn client<'a>(&'a self, signal: &'a AtomicUsize) -> Client<'a> {
        Client {
            cwd: &self.project.dir,
            globals: &self.globals,
            signal,
        }
    }

    /// A transport-only reader passes a resolved project name, even for
    /// an unpinned base. A dynamic name needs the full interpolation probe.
    /// A branch may share environment references with the default copy.
    /// Never use the branch's project name to validate that copy.
    pub(super) fn main_project(&self) -> Option<String> {
        if requires_name_probe(&self.compose.name, None, &self.globals) {
            return None;
        }
        project_name(
            literal(&self.compose.name, yaml_name(&self.yaml), None),
            None,
            None,
        )
        .ok()
    }

    pub fn log_project(&self) -> Option<String> {
        let branch = self.instance.branch.as_deref();
        if let Some(saved) = &self.launch.selected {
            return project_name(saved.base.clone(), branch, None).ok();
        }
        if requires_name_probe(&self.compose.name, branch, &self.globals) {
            return None;
        }
        project_name(
            literal(&self.compose.name, yaml_name(&self.yaml), branch),
            branch,
            None,
        )
        .ok()
    }

    /// A branch always passes -p. Only a pinned selection also constrains
    /// the returned project label. A plain base is named by Compose itself.
    pub fn target(&self, client: &Client, explicit: Option<&str>) -> Result<Target, &'static str> {
        let configured = &self.compose.name;
        let yaml = yaml_name(&self.yaml);
        let branch = self.instance.branch.as_deref();
        let ambient = explicit.is_some();
        let overridden = if !ambient && let Some(value) = self.globals.get("COMPOSE_PROJECT_NAME") {
            !value.is_empty()
        } else {
            env::var_os("COMPOSE_PROJECT_NAME").is_some_and(|s| !s.is_empty())
        };
        let dynamic = configured.contains('$') || (branch.is_none() && overridden);
        let saved = self
            .launch
            .selected
            .as_ref()
            .filter(|_| !ambient && self.requested.is_none());
        let base = if let Some(saved) = saved {
            Some(saved.base.clone())
        } else if dynamic {
            probe(client, yaml, configured, branch.is_some(), ambient)
        } else {
            Some(literal(configured, yaml, branch))
        };
        let name = project_name(base.ok_or(UNRESOLVED)?, branch, explicit)?;
        let pinned =
            saved.is_some_and(|s| s.pinned || s.base != *configured || s.overlay.is_some());
        let expected = (explicit.is_some() || dynamic || pinned).then(|| name.clone());
        Ok(Target {
            name: (branch.is_some() || expected.is_some()).then_some(name),
            expected,
        })
    }
}

fn normalize(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect::<String>()
        .trim_start_matches(['-', '_'])
        .to_owned()
}

pub(crate) fn valid(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
}

fn references_name(name: &str) -> bool {
    name.split('$').skip(1).any(|s| {
        s.strip_prefix('{')
            .unwrap_or(s)
            .strip_prefix("COMPOSE_PROJECT_NAME")
            .is_some_and(|tail| {
                tail.as_bytes()
                    .first()
                    .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
            })
    })
}

/// Render just the configured name and, for a branch, a label containing
/// its original expression. A self-reference must not consume a synthetic
/// project name supplied by our own probe.
fn probe(
    client: &Client,
    yaml: Option<&str>,
    configured: &str,
    branch: bool,
    ambient: bool,
) -> Option<String> {
    let sentinel = if branch && references_name(configured) {
        Some(format!("hack-name-{}", process::uuid().ok()?))
    } else {
        None
    };
    let mut config = json!({"services":{"probe":{"image":"scratch"}}});
    if let Some(name) = sentinel.as_deref().or(yaml) {
        config["name"] = json!(name);
    }
    if branch {
        config["services"]["probe"]["labels"] = json!({"hack.compose.configured-name":configured});
    }
    let rendered = client.probe(&serde_json::to_vec(&config).ok()?, ambient)?;
    let effective = rendered.get("name").and_then(Value::as_str);
    if sentinel.is_some() && effective == sentinel.as_deref() {
        return probe(client, yaml, configured, false, ambient);
    }
    if branch {
        Some(normalize(
            rendered
                .pointer("/services/probe/labels/hack.compose.configured-name")?
                .as_str()?,
        ))
    } else {
        Some(effective?.to_owned())
    }
}

/// Check the command shape and target before asking. Once a key is read,
/// the continuation owns any failure, including a failed second preflight.
pub(super) fn with_environment(
    cmd: &Invocation,
    signal: &AtomicUsize,
    run: impl FnOnce() -> Option<std::io::Result<std::process::ExitCode>>,
) -> Option<std::io::Result<std::process::ExitCode>> {
    let dispatch = || {
        if !crate::prompt::available(cmd)? {
            return run();
        }
        let project = Project::select(cmd).ok()?;
        if absent(&project.dir.join("hack.env.json"))
            || absent(&project.dir.join("docker-compose.yml"))
        {
            return run();
        }
        let selected = match cmd.path.as_str() {
            "exec" | "run" => Selection::foreground(cmd, signal)?.ok()?.0,
            _ => Selection::prepare(cmd, project, signal)?.ok()?,
        };
        if !selected.environment.legacy_contract() {
            return run();
        }
        // A legacy contract delivers each value under its own name. Its
        // interpolation map is already the complete child environment.
        if matches!(cmd.path.as_str(), "exec" | "run")
            && let Err(error) = super::managed::check(&selected.globals)?
        {
            return Some(error.show(cmd.flag("json"), &cmd.path, signal));
        }
        if matches!(cmd.path.as_str(), "up" | "restart" | "down")
            && let Err(error) = super::lifecycle::before_migration(&selected, cmd, signal)?
        {
            return Some(error.show(cmd.flag("json"), &cmd.path, signal));
        }
        selected.recheck(cmd, signal)?;
        selected.environment.confirm(cmd, signal, run)
    };
    // A signal can abort worktree or layer selection before a command
    // exists. Never interpret that cancellation as a compatibility request.
    dispatch().or_else(|| process::interrupted_exit(signal).map(Ok))
}

// Inventory must account for both the unbranched Compose name and the
// configured name used as the base of a branch instance. Never run a
// project file merely to find its name.
pub(super) fn resource_names(project: &Project, signal: &AtomicUsize) -> Option<[String; 2]> {
    let dir = &project.dir;
    let cfg = config::legacy::read(dir)?.ok()?;
    let raw = inputs::document(&dir.join("docker-compose.yml"))??;
    if !inputs::ordinary_yaml(&raw) {
        return None;
    }
    let yaml = serde_yaml_ng::from_str(&raw).ok()?;
    let config = Compose::from_document(project, cfg, &yaml)?;
    let configured = &config.name;
    let name = yaml_name(&yaml);
    let client = Client {
        cwd: dir,
        globals: &BTreeMap::new(),
        signal,
    };
    let dynamic = configured.contains('$');
    let effective =
        if dynamic || !settings::var("COMPOSE_PROJECT_NAME")?.is_empty() || file_override(dir)? {
            probe(&client, name, configured, false, true)?
        } else {
            normalize(name.unwrap_or(dir.file_name()?.to_str()?))
        };
    let branch = if dynamic {
        probe(&client, name, configured, true, true)?
    } else {
        configured.to_owned()
    };
    (valid(&branch) && valid(&effective)).then_some([effective, branch])
}

pub(crate) fn file_override(dir: &Path) -> Option<bool> {
    let paths = settings::var("COMPOSE_ENV_FILES")?;
    let mut files = paths
        .split(',')
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if files.is_empty()
        && !matches!(
            settings::var("COMPOSE_DISABLE_ENV_FILE")?.as_str(),
            "1" | "t" | "T" | "true" | "TRUE" | "True"
        )
    {
        files.push(".env");
    }
    for f in files {
        let file = settings::absolute(&dir.join(f))?;
        if inputs::absent(&file) {
            continue;
        }
        let Some(doc) = inputs::document(&file)? else {
            continue;
        };
        if doc.lines().any(|line| {
            let text = line.trim_start_matches([' ', '\t']);
            let text = text
                .strip_prefix("export")
                .filter(|s| s.starts_with([' ', '\t']))
                .unwrap_or(text)
                .trim_start_matches([' ', '\t']);
            text.strip_prefix("COMPOSE_PROJECT_NAME").is_some_and(|s| {
                let s = s.trim_start_matches([' ', '\t']);
                s.is_empty() || s.starts_with(['=', ':'])
            })
        }) {
            return Some(true);
        }
    }
    Some(false)
}
