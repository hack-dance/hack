//! Structured Compose config for local editor clients. Capturing a snapshot
//! never mutates the registry, resolves a provider, or unlocks a layer.
mod env;
mod field;
mod form;
mod layer;
mod layout;
pub(crate) mod patch;
mod port;
mod privacy;
pub(super) use privacy::private;
mod service;
mod source;
mod syntax;

use super::{environment, legacy, resolve};
use crate::{
    cli::Invocation,
    inputs, output,
    process::{QuitSignals, interrupted_exit},
    project::{Project, slug},
    settings, worktree,
};
use indexmap::IndexMap;
use layer::Layer;
use serde::Serialize;
use serde_json::{Value, json};
use serde_yaml_ng::Value as Yaml;
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

const SCHEMA: &str = "hack.config.v1";
#[derive(PartialEq)]
struct Snapshot {
    project: Project,
    layers: Vec<Layer>,
    branch: Option<String>,
    overlay: Option<String>,
    default: String,
    overlays: Vec<String>,
    primary: Option<PathBuf>,
    issue: Option<Value>,
    fallback: Option<zeroize::Zeroizing<String>>,
}

fn selected(cmd: &Invocation, signal: &AtomicUsize) -> Option<legacy::Family> {
    let start = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    let start = start.canonicalize().ok()?;
    let family = legacy::discover(&start)?;
    if let legacy::Family::Compose(project) = &family
        && let Some(raw) = cmd
            .value("branch")
            .map(settings::trim)
            .filter(|s| !s.is_empty())
        && let Some(path) = worktree::named(&project.root, raw, signal)?
    {
        let dir = path.join(project.dir.file_name()?);
        let other = Project::exact(&path, &dir)?;
        if legacy::discover(&path)? != legacy::Family::Compose(other) {
            return None;
        }
        return Some(legacy::Family::Compose(Project::exact(&path, &dir)?));
    }
    Some(family)
}

fn branch(
    cmd: &Invocation,
    project: &Project,
    config: &Value,
    signal: &AtomicUsize,
) -> Option<Option<String>> {
    if let Some(raw) = cmd
        .value("branch")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(Some(slug(raw)?));
    }
    let tree = &config["worktree"];
    let auto = tree
        .get("autoBranch")
        .or_else(|| tree.get("auto_branch"))
        .and_then(Value::as_bool)
        != Some(false);
    Some(worktree::observe(&project.root, auto, signal)?.automatic)
}
fn protected_overlays(config: &Value) -> BTreeSet<String> {
    [
        config.get("defaultEnvConfig"),
        config.get("default_env_config"),
        config["env"].get("defaultOverlay"),
        config["env"].get("default_overlay"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .filter(|n| privacy::private(n))
    .filter_map(slug)
    .collect()
}
impl Snapshot {
    fn capture(cmd: &Invocation, project: Project, signal: &AtomicUsize) -> Option<Self> {
        Self::read(cmd, project, signal, None)
    }
    fn read(
        cmd: &Invocation,
        project: Project,
        signal: &AtomicUsize,
        proposed: Option<&str>,
    ) -> Option<Self> {
        let dir = &project.dir;
        let root = &project.root;
        if !dir.ends_with(".hack") {
            return None;
        }
        let home = settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?;
        environment::clear_journal(&home, root)?;
        let mut shared = Layer::read(root, dir.join("hack.config.json"), "1", true)?;
        if shared.text.is_none() && !inputs::absent(&dir.join("hack.toml")) {
            shared = Layer::read(root, dir.join("hack.toml"), "1", true)?;
        }
        if let Some(text) = proposed {
            if shared.legacy() {
                return None;
            }
            shared.text = Some(zeroize::Zeroizing::new(text.to_owned()));
        }
        let issue = if shared.legacy() {
            None
        } else {
            shared.contents().and_then(syntax::issue)
        };
        if issue.is_some() {
            let branch = branch(cmd, &project, &json!({}), signal)?;
            let overlay = match cmd.value("env") {
                Some(raw) => resolve::overlay(raw)?,
                None => None,
            }
            .filter(|n| !privacy::private(n));
            return Some(Self {
                project,
                layers: vec![shared],
                branch,
                overlay,
                primary: None,
                overlays: vec![],
                default: String::new(),
                issue,
                fallback: None,
            });
        }
        let cfg = Self::project_value(&shared)?;
        if !cfg.is_object() {
            return None;
        }
        let branch = branch(cmd, &project, &cfg, signal)?;
        let hidden = protected_overlays(&cfg);
        let default = environment::legacy_default(&cfg);
        let redact = default
            .as_ref()
            .is_some_and(|n| hidden.contains(n) || privacy::private(n))
            || [
                cfg["env"].get("defaultOverlay"),
                cfg["env"].get("default_overlay"),
                cfg.get("defaultEnvConfig"),
                cfg.get("default_env_config"),
            ]
            .into_iter()
            .flatten()
            .find_map(Value::as_str)
            .is_some_and(privacy::private);
        let default = default.filter(|_| !redact);
        let primary = environment::compose_primary(&project, &cfg, signal)?;
        if let Some(main) = &primary {
            environment::clear_journal(&home, main)?;
        }
        let overlay = match cmd.value("env") {
            Some(raw) => resolve::overlay(raw)?,
            None => default.clone(),
        }
        .filter(|name| !privacy::private(name) && !hidden.contains(name));
        let tracked = environment::editor_local(root, signal)?;
        let mut overlays =
            environment::editor_names(&project, primary.as_deref(), default.as_deref(), tracked)?;
        if let Some(name) = &overlay
            && !overlays.contains(name)
        {
            overlays.push(name.clone());
        }
        overlays.retain(|n| !privacy::private(n) && !hidden.contains(n));
        if overlays.len() > 256 {
            return None;
        }
        let mut layers = vec![
            shared,
            Layer::read(root, dir.join("docker-compose.yml"), "2", true)?,
            Layer::read(root, dir.join("hack.env.default.yaml"), "3", true)?,
        ];
        for name in &overlays {
            if name == "local" && !tracked {
                continue;
            }
            layers.push(Layer::read(
                root,
                dir.join(format!("hack.env.{name}.yaml")),
                &format!("3:{name}"),
                overlay.as_ref() == Some(name),
            )?);
        }
        for (id, checkout) in [("4", primary.as_deref()), ("5", Some(root.as_path()))] {
            if let Some(checkout) = checkout {
                let local = checkout.join(".hack");
                layers.push(Layer::read(
                    root,
                    local.join(if environment::editor_local(checkout, signal)? {
                        "hack.env.default.local.yaml"
                    } else {
                        "hack.env.local.yaml"
                    }),
                    id,
                    true,
                )?);
                if let Some(name) = &overlay {
                    layers.push(Layer::read(
                        root,
                        local.join(format!("hack.env.{name}.local.yaml")),
                        &format!("{id}:{name}"),
                        true,
                    )?);
                }
            }
        }
        if let Some(name) = &branch {
            layers.push(Layer::read(
                root,
                dir.join(format!(".branch/compose.{name}.override.yml")),
                "6",
                true,
            )?);
        }
        layers.push(Layer::read(
            root,
            dir.join(".internal/compose.override.yml"),
            "7",
            true,
        )?);
        layers.push(Layer::read(
            root,
            dir.join(".internal/extra-hosts.json"),
            "8",
            true,
        )?);
        let fallback = if cfg
            .get("devHost")
            .or_else(|| cfg.get("dev_host"))
            .and_then(Value::as_str)
            .is_none()
        {
            inputs::document(&dir.join(".env"))?.map(zeroize::Zeroizing::new)
        } else {
            None
        };
        Some(Self {
            issue: None,
            fallback,
            project,
            layers,
            branch,
            overlay,
            primary,
            overlays,
            default: if redact {
                "[redacted]".into()
            } else {
                default.unwrap_or_else(|| "default".into())
            },
        })
    }

    fn project_value(shared: &Layer) -> Option<Value> {
        match shared.contents() {
            None => Some(json!({})),
            Some(text) if shared.legacy() => toml::from_str(text).ok(),
            Some(text) => serde_json::from_str(text).ok(),
        }
    }

    fn current(&self, cmd: &Invocation, signal: &AtomicUsize) -> Option<()> {
        let legacy::Family::Compose(project) = selected(cmd, signal)? else {
            return None;
        };
        (project == self.project
            && self.project.unchanged()
            && &Self::capture(cmd, project, signal)? == self)
            .then_some(())
    }
    fn view(&self) -> Option<Value> {
        let mut issues = vec![];
        let shared = &self.layers[0];
        if let Some(issue) = &self.issue {
            let branch = self
                .branch
                .as_deref()
                .map(|b| if privacy::private(b) { "[redacted]" } else { b });
            return Some(
                json!({"schema":SCHEMA,"state":"invalid","project":{},"services":[],"env":[],"issues":[issue],"layers":[shared.public(&BTreeSet::new(),true)?],"branch":branch,"overlay":self.overlay,"default_overlay":null,"overlays":[],"checkout":privacy::file(&self.project.root)?,"writable":shared.writable}),
            );
        }
        let cfg = Self::project_value(shared)?;
        let project = match shared.contents() {
            None => json!({}),
            Some(_) if shared.legacy() => {
                let mut project = cfg.clone();
                privacy::legacy(&mut project)?;
                project
            }
            Some(raw) => privacy::json(raw)?.0,
        };
        let mut cfg = cfg;
        if let Some(host) = cfg
            .get("devHost")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            cfg["dev_host"] = json!(host);
        } else if cfg.get("dev_host").and_then(Value::as_str).is_none()
            && let Some(raw) = &self.fallback
            && let Some(host) = crate::legacy_env::parse(raw)?
                .get("DEV_HOST")
                .filter(|s| !s.is_empty())
        {
            cfg["dev_host"] = json!(host.as_str());
        }
        let missing = self.branch.is_some()
            && cfg
                .get("devHost")
                .or_else(|| cfg.get("dev_host"))
                .and_then(Value::as_str)
                .is_none();
        if missing {
            issues.push(json!({"layer":"1","path":["dev_host"],"line":null,"code":"E_CONFIG_INVALID","message":"Set dev_host before starting or restarting this branch."}));
        }
        let qualify = match self.branch.as_deref().filter(|_| !missing) {
            Some(name) => Some(crate::compose::branch_routes(&self.project, &cfg, name)?),
            None => None,
        };
        let services = service::rows(
            self.layers[1].contents()?,
            qualify.as_ref(),
            missing,
            &mut issues,
        )?;
        let (env, keys) = env::rows(&self.layers, &mut issues)?;
        let invalid = |id: &str| {
            issues
                .iter()
                .any(|i| i["code"] == "E_CONFIG_PARSE" && i["layer"] == id)
        };
        let layers = self
            .layers
            .iter()
            .map(|l| l.public(&keys, invalid(&l.id)))
            .collect::<Option<Vec<_>>>()?;
        Some(json!({
            "schema":SCHEMA,"state":if issues.iter().any(|i|i["code"]=="E_CONFIG_PARSE"){"invalid"}else{"ready"},"project":project,"services":services,"env":env,"issues":issues,"layers":layers,
            "branch":self.branch.as_deref().map(|b|if privacy::private(b){"[redacted]"}else{b}),
            "overlay":self.overlay,"default_overlay":self.default,"overlays":self.overlays,
            "checkout":privacy::file(&self.project.root)?,"writable":self.layers.iter().any(|l|l.writable),
        }))
    }
}

fn read_error(cmd: &Invocation, signal: &AtomicUsize) -> Option<io::Result<ExitCode>> {
    let legacy::Family::Compose(project) = selected(cmd, signal)? else {
        return None;
    };
    let home = settings::activated_cli_home()
        .ok()?
        .or_else(settings::home)?;
    if !project.dir.ends_with(".hack") {
        return None;
    }
    let value = legacy::read(&project.dir)?;
    let primary = value
        .as_ref()
        .ok()
        .and_then(|v| environment::compose_primary(&project, v, signal))
        .flatten();
    for root in std::iter::once(&project.root).chain(primary.iter()) {
        if let Some(message) = environment::migration::editor_error(&home, root) {
            return Some(output::failure(true, "E_CONFIG_INVALID", message));
        }
    }
    // Only report an input error for a file the editor actually reads.
    // Unsupported selectors and checkout layouts can still transfer.
    let files = [
        "hack.config.json",
        "docker-compose.yml",
        "hack.env.default.yaml",
    ];
    let unreadable = |name: &str| {
        inputs::document(&project.dir.join(name))
            .is_none_or(|current| current.is_some_and(|raw| raw.len() > 512 * 1024))
    };
    let needs_host = value.as_ref().is_ok_and(|cfg| {
        cfg.get("devHost")
            .or_else(|| cfg.get("dev_host"))
            .and_then(Value::as_str)
            .is_none()
    });
    if files.iter().any(|name| unreadable(name))
        || needs_host && inputs::document(&project.dir.join(".env")).is_none()
    {
        return Some(output::failure(
            true,
            "E_PERMISSION",
            "Could not read a regular config file within the size limit.",
        ));
    }
    None
}

pub fn show(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["json", "path", "branch", "env", "no-interactive"]) {
        return None;
    }
    if !cmd.flag("json") {
        return Some(output::usage(
            false,
            &cmd.path,
            "Use hack config show --json.",
        ));
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let result = show_selected(cmd, signal);
    result.or_else(|| interrupted_exit(signal).map(Ok))
}

fn show_selected(cmd: &Invocation, signal: &AtomicUsize) -> Option<io::Result<ExitCode>> {
    let data = match selected(cmd, signal)? {
        legacy::Family::Native => return Some(inputs::legacy_only(true)),
        legacy::Family::Conflict => return Some(inputs::conflict(true)),
        legacy::Family::Absent => {
            json!({"schema":SCHEMA,"state":"missing","project":{},"services":[],"env":[],"issues":[],"layers":[],"branch":null,"overlay":null,"default_overlay":null,"overlays":[],"checkout":null,"writable":false})
        }
        legacy::Family::Compose(project) => {
            let Some(saved) = Snapshot::capture(cmd, project, signal) else {
                return interrupted_exit(signal)
                    .map(Ok)
                    .or_else(|| read_error(cmd, signal));
            };
            let view = saved.view()?;
            saved.current(cmd, signal)?;
            view
        }
    };
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    Some(output::result(data).map(|()| ExitCode::SUCCESS))
}
