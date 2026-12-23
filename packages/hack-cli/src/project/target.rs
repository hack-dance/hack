//! Read-only target references. No Docker, daemon, registration or env
//! resolution is permitted when identifying an instance.
use super::generation::{Documents, Generation};
use super::{
    inspection::{
        CHANGED, Failure,
        Failure::{Defer, Target as Refuse},
        Read, Request, Selected,
    },
    owner, registry, slug,
};
use crate::{cli::Invocation, config, output, settings, worktree};
use serde::Serialize;
use serde_json::Value;
use serde_yaml_ng::Value as Yaml;
use std::{
    io,
    path::{Path, PathBuf},
};

pub(super) fn identifier(value: &str, branch: bool) -> bool {
    value.len() <= 253
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b) || (branch && b == b'/'))
}

pub(super) fn validate(cmd: &Invocation) -> Read<()> {
    if cmd
        .value("path")
        .is_some_and(|p| settings::trim(p).is_empty())
        || cmd.value("branch").is_some_and(|s| !identifier(s, true))
        || cmd.value("service").is_some_and(|s| !identifier(s, false))
        || cmd.value("expect-generation").is_some_and(|s| {
            !s.strip_prefix("cfg-v0:").is_some_and(|id| {
                id.len() == 32
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
        })
    {
        return Err(Refuse("invalid_selector"));
    }
    Ok(())
}

#[derive(Serialize)]
struct Selector {
    kind: &'static str,
    branch_explicit: bool,
    env_explicit: bool,
    expected_generation: Option<String>,
}

#[derive(Serialize)]
struct Registration {
    id: String,
    name: String,
    r#match: &'static str,
}

#[derive(Serialize)]
pub(super) struct Project {
    pub name: String,
    registration: Option<Registration>,
    project_dir: PathBuf,
}

#[derive(Serialize)]
struct Checkout {
    root: PathBuf,
    kind: &'static str,
    git_branch: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Instance {
    branch: Option<String>,
    source: &'static str,
    pub compose_project: String,
}

#[derive(Serialize)]
pub(super) struct Environment {
    pub overlay: Option<String>,
    source: &'static str,
}

#[derive(Serialize)]
struct Service {
    name: String,
}

#[derive(Serialize)]
struct Runtime {
    observed: bool,
    reason: &'static str,
}

#[derive(Serialize)]
pub(super) struct Target {
    schema: &'static str,
    provisional: bool,
    observed_at: String,
    authority: &'static str,
    selector: Selector,
    pub project: Project,
    checkout: Checkout,
    pub instance: Instance,
    service: Option<Service>,
    pub services: Vec<String>,
    pub env: Environment,
    generation: Generation,
    runtime: Runtime,
}

fn same_root(raw: &str, root: &Path) -> Read<bool> {
    let path = Path::new(raw);
    let canonical = path
        .canonicalize()
        .ok()
        .or_else(|| settings::absolute(path))
        .ok_or(Defer)?;
    Ok(canonical == root)
}

fn registration(selected: &Selected) -> Read<Option<Registration>> {
    let root = &selected.project.root;
    let mut primary = None;
    let mut linked = None;
    let mut count = 0;
    let mut multiple = false;
    // An exact registration wins even when several stale worktree entries
    // claim the same path. Never match a path by its display name.
    for (row, name) in registry::entries(&selected.registry) {
        count += 1;
        if count > 1024 {
            return Err(Defer);
        }
        let id = row["id"].as_str().ok_or(Defer)?.to_owned();
        if same_root(row["repoRoot"].as_str().ok_or(Defer)?, root)? {
            if primary.is_some() {
                return Err(Refuse("ambiguous_project"));
            }
            primary = Some(Registration {
                id,
                name,
                r#match: "root",
            });
        } else if primary.is_none() {
            for tree in row["worktrees"].as_array().into_iter().flatten() {
                let Some(path) = tree["path"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                if !tree["lastSeenAt"].as_str().is_some_and(|s| !s.is_empty()) {
                    continue;
                }
                count += 1;
                if count > 1024 {
                    return Err(Defer);
                }
                if same_root(path, root)? {
                    multiple |= linked.is_some();
                    linked = Some(Registration {
                        id,
                        name,
                        r#match: "worktree",
                    });
                    break;
                }
            }
        }
    }
    if primary.is_none() && multiple {
        return Err(Refuse("ambiguous_project"));
    }
    Ok(primary.or(linked))
}

fn environment(cmd: &Invocation, cfg: &Value) -> Read<Environment> {
    let (overlay, source) = match cmd.value("env") {
        Some(value) => (config::overlay(value).ok_or(Defer)?, "explicit"),
        None => (config::legacy_default(cfg), "project_default"),
    };
    Ok(Environment {
        source: if overlay.is_some() { source } else { "base" },
        overlay,
    })
}

fn instance(
    request: &Request<'_>,
    root: &Path,
    cfg: &Value,
    base: String,
) -> Read<(Checkout, Instance)> {
    let explicit = request.cmd.value("branch");
    let worktree = &cfg["worktree"];
    let enabled = worktree
        .get("auto_branch")
        .filter(|v| !v.is_null())
        .or_else(|| worktree.get("autoBranch"))
        .and_then(Value::as_bool)
        != Some(false);
    let auto = enabled && explicit.is_none();
    let git = worktree::observe(root, auto, request.signal).ok_or(Defer)?;
    if git.kind == "linked" && auto && git.git_branch.is_none() {
        return Err(Refuse("detached_checkout"));
    }
    let (branch, source) = match (explicit, git.automatic) {
        (Some(name), _) => (
            Some(slug(name).unwrap_or_else(|| "branch".into())),
            "explicit",
        ),
        (None, Some(name)) => (Some(name), "worktree"),
        _ => (None, "default"),
    };
    let compose_project = match &branch {
        Some(s) => format!("{base}--{s}"),
        None => base,
    };
    Ok((
        Checkout {
            root: root.to_owned(),
            kind: git.kind,
            git_branch: git.git_branch,
        },
        Instance {
            branch,
            source,
            compose_project,
        },
    ))
}

impl Target {
    pub fn read(request: &Request, selected: &Selected) -> Read<(Self, Yaml)> {
        let cmd = request.cmd;
        let project = &selected.project;
        let before = Documents::read(project)?;
        let (mut compose, definitions) = before.parse(project)?;
        compose.services.sort_by(|a, b| output::locale_cmp(a, b));
        let registration = registration(selected)?;
        let cfg = &compose.settings;
        let (checkout, instance) = instance(request, &project.root, cfg, compose.name)?;
        if cmd
            .value("service")
            .is_some_and(|s| !compose.services.iter().any(|n| n == s))
        {
            return Err(Refuse("service_not_found"));
        }
        let env = environment(cmd, cfg)?;
        let generation = before.generation;
        if !unchanged(request, selected, &generation.id) {
            return Err(Refuse(CHANGED));
        }
        let expected_generation = cmd.value("expect-generation").map(str::to_owned);
        if expected_generation
            .as_ref()
            .is_some_and(|id| id != &generation.id)
        {
            return Err(Failure::Stale(generation.id));
        }
        let name = cfg["name"]
            .as_str()
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| project.label());
        let kind = if request.name.is_some() {
            "project"
        } else if cmd.value("path").is_some() {
            "path"
        } else {
            "cwd"
        };
        let data = Self {
            schema: "hack.target.v0",
            provisional: true,
            observed_at: output::now(),
            authority: "none",
            selector: Selector {
                kind,
                branch_explicit: cmd.value("branch").is_some(),
                env_explicit: cmd.value("env").is_some(),
                expected_generation,
            },
            project: Project {
                name: owner::project_slug(name),
                registration,
                project_dir: project.dir.clone(),
            },
            checkout,
            instance,
            service: cmd.value("service").map(|s| Service { name: s.to_owned() }),
            services: compose.services,
            env,
            generation,
            runtime: Runtime {
                observed: false,
                reason: "not_probed",
            },
        };
        Ok((data, definitions))
    }

    pub fn recheck(&self, request: &Request, selected: &Selected) -> Read<()> {
        // The config digest does not cover Git state. A linked checkout can
        // lose its implicit branch while Git is checking the recipe inputs.
        // Reapply target selection, including the detached checkout rule.
        if !selected.project.unchanged() {
            return Err(Refuse(CHANGED));
        }
        match Self::read(request, selected) {
            Ok((current, _)) if current.generation.id == self.generation.id => Ok(()),
            Err(Defer) if unchanged(request, selected, &self.generation.id) => Err(Defer),
            _ => Err(Refuse(CHANGED)),
        }
    }

    pub fn emit(&self, json: bool) -> io::Result<()> {
        if json {
            return output::result(self);
        }
        let registration = self.project.registration.as_ref().map_or_else(
            || "unregistered".into(),
            |r| format!("{} ({})", r.id, r.r#match),
        );
        output::display::kv(
            "Target",
            &[
                ("Project", &self.project.name),
                ("Registration", &registration),
                (
                    "Checkout",
                    &format!("{} ({})", self.checkout.root.display(), self.checkout.kind),
                ),
                (
                    "Git branch",
                    self.checkout.git_branch.as_deref().unwrap_or("-"),
                ),
                (
                    "Instance",
                    &format!(
                        "{} ({})",
                        self.instance.compose_project, self.instance.source
                    ),
                ),
                (
                    "Service",
                    self.service.as_ref().map_or("-", |s| s.name.as_str()),
                ),
                (
                    "Env overlay",
                    &format!(
                        "{} ({})",
                        self.env.overlay.as_deref().unwrap_or("base"),
                        self.env.source
                    ),
                ),
                ("Generation", &self.generation.id),
                ("Runtime", "not probed"),
            ],
        )
    }
}

fn unchanged(request: &Request, selected: &Selected, id: &str) -> bool {
    selected.unchanged(request)
        && Documents::read(&selected.project).is_ok_and(|now| now.generation.id == id)
        && selected.project.unchanged()
}
