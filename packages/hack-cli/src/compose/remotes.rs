//! Checkout-local service targets, separate from machine or gateway settings.
//! A saved choice is pending until the next whole-project startup.
mod checkout;
mod inspect;
pub(super) mod lifecycle;
mod observation;
use super::{Compose, Error, Instance, target};
use crate::{
    cli::Invocation,
    config::{self, Engine},
    inputs,
    output::stream,
    process::{QuitSignals, interrupted_exit},
    project::Project,
};
use indexmap::IndexMap;
pub(super) use observation::{Observed, Report};
use serde_json::Value;
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize};

type Choices = IndexMap<String, String>;
const UNKNOWN: &str = "E_UNKNOWN_REMOTE_TARGET";
const TUNNEL: &str = " · tunnel not started by this version";
const CHANGED: Error = Error::Closed(
    "E_CONFIG_INVALID",
    "Remote selection inputs changed. Retry the command.",
);

fn name(s: &str) -> bool {
    config::legacy::prerequisites::name(s)
}
fn parse(input: Option<&str>) -> Result<Choices, Error> {
    let mut changes = Choices::new();
    let invalid = Error::Closed("E_USAGE", "Expected unique remote=target selections.");
    if let Some(text) = input {
        for pair in text.split(',') {
            let Some((key, value)) = pair.split_once('=') else {
                return Err(invalid);
            };
            if !name(key) || !name(value) || changes.insert(key.into(), value.into()).is_some() {
                return Err(invalid);
            }
        }
    }
    Ok(changes)
}

#[derive(PartialEq, Debug)]
pub(super) struct Choice {
    pub remote: String,
    pub target: String,
    pub source: &'static str,
    pub spec: Value,
    pub declaration: Value,
}
impl Choice {
    fn address(&self) -> String {
        let spec = &self.spec;
        let host = if let Some(s) = spec["service"].as_str() {
            s.to_string()
        } else if let Some(s) = spec["hostname"].as_str() {
            if s.contains(':') {
                format!("[{s}]")
            } else {
                s.into()
            }
        } else {
            format!(
                "${}",
                spec["hostname"]["env_ref"].as_str().unwrap_or_default()
            )
        };
        format!(
            "{host}:{}",
            spec["port"].as_f64().unwrap_or_default() as u16
        )
    }
    fn tunnel(&self) -> &'static str {
        if self.spec.get("via").is_some() {
            TUNNEL
        } else {
            ""
        }
    }
}

#[derive(serde::Deserialize)]
struct Declared {
    #[serde(default)]
    remotes: IndexMap<String, Value>,
}

fn declarations(path: &Path, cfg: &Value) -> Result<Choices, Error> {
    config::legacy::prerequisites::validate(cfg).map_err(|e| Error::Reported(e.code, e.message))?;
    let mut entries = Choices::new();
    if cfg.get("remotes").is_some() {
        let raw = inputs::document(&path.join("hack.config.json"))
            .flatten()
            .ok_or(CHANGED)?;
        if serde_json::from_str::<Value>(&raw).as_ref().ok() != Some(cfg) {
            return Err(CHANGED);
        }
        let declared: Declared = serde_json::from_str(&raw).map_err(|_| CHANGED)?;
        for (key, value) in declared.remotes {
            entries.insert(key, value["default"].as_str().ok_or(CHANGED)?.into());
        }
        // ECMAScript enumerates array indices before other own properties.
        entries.sort_by_cached_key(|k, _| {
            k.parse::<u32>()
                .ok()
                .filter(|i| i.to_string() == *k)
                .unwrap_or(u32::MAX)
        });
    }
    Ok(entries)
}

fn resolve(
    cfg: &Value,
    defaults: &Choices,
    saved: &Choices,
    explicit: &Choices,
) -> Result<Vec<Choice>, Error> {
    if explicit.keys().any(|k| !defaults.contains_key(k)) {
        return Err(Error::Closed(
            UNKNOWN,
            "A selection names an undeclared remote.",
        ));
    }
    defaults
        .iter()
        .map(|(remote, default)| {
            let (target, source) = if let Some(t) = explicit.get(remote) {
                (t, "--use")
            } else if let Some(t) = saved.get(remote) {
                (t, "checkout")
            } else {
                (default, "default")
            };
            let declaration = &cfg["remotes"][remote];
            let spec = declaration["targets"].get(target).ok_or_else(|| {
                Error::Reported(
                    UNKNOWN,
                    format!("Remote {remote} has no target named {target}."),
                )
            })?;
            Ok(Choice {
                remote: remote.clone(),
                target: target.clone(),
                source,
                spec: spec.clone(),
                declaration: declaration.clone(),
            })
        })
        .collect()
}

struct Context<'a> {
    cmd: &'a Invocation,
    project: Project,
    compose: Compose,
    instance: Instance,
    signal: &'a AtomicUsize,
}
impl Context<'_> {
    fn recheck(&self) -> Option<()> {
        let project = &self.project;
        (interrupted_exit(self.signal).is_none()
            && Project::select(self.cmd).ok()? == *project
            && Compose::read(project, target::start(self.cmd, project))? == self.compose
            && Instance::select(self.cmd, project, &self.compose.settings, self.signal)?
                == self.instance)
            .then_some(())
    }
    fn execute(
        &self,
        defaults: &Choices,
        input: Option<&str>,
        changes: &Choices,
        choices: &[Choice],
    ) -> Result<Vec<String>, Error> {
        self.recheck().ok_or(CHANGED)?;
        if input.is_some() {
            checkout::save(self, defaults, changes)?;
            return Ok(choices
                .iter()
                .filter(|c| c.source == "--use")
                .map(|c| {
                    format!(
                        "✓ {} → {} · saved for this checkout · applies on the next up{}",
                        c.remote,
                        c.target,
                        c.tunnel()
                    )
                })
                .collect());
        }
        let active = inspect::read(self).ok();
        Ok(choices
            .iter()
            .map(|c| {
                let description = active
                    .as_ref()
                    .map_or_else(|| "unknown".into(), |a| a.describe(&c.remote));
                format!(
                    "{} · running: {description} · pending: {} ({}) · {}{}",
                    c.remote,
                    c.target,
                    c.source,
                    c.address(),
                    c.tunnel()
                )
            })
            .collect())
    }
}

pub(super) fn select(cmd: &Invocation, project: Project) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["no-interactive", "path", "project", "@selection"]) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let compose = Compose::read(&project, target::start(cmd, &project))?;
    let fail = |e: Error| e.show(false, "use", signal);
    if target::engine(cmd, &compose.settings)? != Engine::Compose {
        return Some(fail(Error::Closed(
            "E_NATIVE_PROJECT_UNSUPPORTED",
            "Remote selection currently requires the Compose backend.",
        )));
    }
    let input = cmd.value("@selection");
    let prepared = (|| {
        let defaults = declarations(&project.dir, &compose.settings)?;
        let changes = parse(input)?;
        let saved = checkout::load(&project.dir)?.1;
        let pending = resolve(&compose.settings, &defaults, &saved, &changes)?;
        Ok((defaults, changes, pending))
    })();
    let (defaults, changes, choices) = match prepared {
        Ok(p) => p,
        Err(e) => return Some(fail(e)),
    };
    let result = if choices.is_empty() {
        Ok(vec!["No remotes declared for this project.".to_string()])
    } else {
        if compose.name.contains('$') {
            return None;
        }
        let Some(instance) = Instance::select(cmd, &project, &compose.settings, signal) else {
            return interrupted_exit(signal).map(Ok);
        };
        // Choose a writer before creating .internal, taking the lock or
        // inspecting services. The locked save checks again and never retries.
        if input.is_some() && super::Exclusion::for_selection(&project, signal).is_none() {
            return interrupted_exit(signal).map(Ok);
        }
        Context {
            cmd,
            project,
            compose,
            instance,
            signal,
        }
        .execute(&defaults, input, &changes, &choices)
    };
    Some((|| {
        for line in match result {
            Ok(lines) => lines,
            Err(e) => return fail(e),
        } {
            stream::line(io::stdout(), &line, signal)?;
        }
        Ok(interrupted_exit(signal).unwrap_or(ExitCode::SUCCESS))
    })())
}

/// Invalid scopes have no valid partial launch. Refuse before inspecting
/// the engine or asking a provider for any project inputs.
pub(crate) fn refuse(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !matches!(cmd.path.as_str(), "up" | "restart" | "run") {
        return None;
    }
    let project = Project::select(cmd).ok()?;
    let cfg = Compose::settings(&project, target::start(cmd, &project))?;
    if target::engine(cmd, &cfg)? != Engine::Compose {
        return None;
    }
    let explicit = cmd.value("use");
    if cfg.get("remotes").is_none() && explicit.is_none() {
        return None;
    }
    let defaults = declarations(&project.dir, &cfg).ok()?;
    let scoped = cmd.value("@services").is_some();
    let command = match cmd.path.as_str() {
        "run" if cmd.value("@service").is_some() => Some("hack run"),
        "restart" => Some("hack restart"),
        "up" if scoped => Some("Service-scoped hack up"),
        _ => None,
    };
    let error = if !defaults.is_empty()
        && let Some(command) = command
    {
        let stop = if cmd.path == "restart" {
            "hack down, then "
        } else {
            ""
        };
        Error::Reported(
            "E_REMOTE_START_UNSUPPORTED",
            format!(
                "{command} cannot start a project that declares remotes. Run {stop}hack up --detach for the whole project."
            ),
        )
    } else if cmd.path == "up" && scoped && explicit.is_some() {
        Error::Closed("E_USAGE", "--use requires whole-project up.")
    } else if cmd.path == "up" {
        (|| {
            let explicit = parse(explicit)?;
            let saved = if defaults.is_empty() {
                Choices::new()
            } else {
                checkout::load(&project.dir)?.1
            };
            resolve(&cfg, &defaults, &saved, &explicit)
        })()
        .err()?
    } else {
        return None;
    };
    let signals = QuitSignals::listen().ok()?;
    Some(error.show(cmd.flag("json"), &cmd.path, &signals.status))
}
