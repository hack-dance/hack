//! A foreground or supervised Compose one-off. Capture both possible invocations up front.
//! Once we start publishing local state, no failure may transfer the request
//! or repeat a command whose effects are unknown.
pub(super) mod bootstrap;
mod cache;
use cache::Cache;
mod environment;
pub(crate) use environment::AtRest;
pub(super) use environment::reference_input;
pub(super) use internal::recorded_internal;
mod exclude;
mod generated;
mod internal;
pub(super) mod metadata;
pub(super) use metadata::selected_host;
mod model;
pub(super) use model::Model;
mod startup;
pub(super) use startup::Startup;

use super::{Error, docker, foreground, target::Selection, usage::Update};
use crate::{
    cli::Invocation,
    host::Program,
    inputs,
    process::{Inherited, QuitSignals, interrupted_exit},
};
use environment::References;
pub(crate) use exclude::Addition;
pub(super) use generated::Generated;
use internal::Internal;
use serde_json::Value;
use std::{
    io,
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const CHANGED: &str = "The selected project changed before run. Retry the command.";

/// A branch can join an already running instance using the same generated
/// environment. Wait for its writer before checking the inputs again.
pub(super) fn wait_environment(selection: &Selection, signal: &AtomicUsize) -> Option<()> {
    let dir = selection.project.dir.join(".internal");
    let path = dir.join("compose.env.override.yml.lock");
    if inputs::absent(&path) {
        return Some(());
    }
    let parent = crate::saved::Directory::hold(&dir, false)?;
    let lock = crate::registry_lock::wait::acquire(
        &parent,
        c"compose.env.override.yml.lock",
        signal,
        Duration::from_secs(180),
    )
    .ok()?;
    lock.owns()
}

/// reviewRunConfig reports bad preferences, defaults and ownership, even
/// when an engine override would otherwise allow ordinary selection.
/// Stopping a modern project uses the base Compose file. Reject an
/// unrecognized legacy override before claiming the request.
pub(super) fn shutdown_environment(
    selection: &Selection,
) -> Option<(super::managed::Values, Option<Generated>)> {
    ordinary(selection)?;
    References::prepare(selection)?.ok()?.shutdown()
}

pub(crate) fn ordinary_config(config: &Value) -> Option<()> {
    for (path, allowed) in [
        ("/open/prefer", &["auto", "alias", "dev"][..]),
        ("/runtime/engine", &["compose", "native"][..]),
    ] {
        if let Some(value) = config.pointer(path)
            && !allowed.contains(&value.as_str()?)
        {
            return None;
        }
    }
    for path in [
        "/defaultEnvConfig",
        "/default_env_config",
        "/env/defaultOverlay",
        "/env/default_overlay",
    ] {
        if let Some(value) = config.pointer(path) {
            crate::config::overlay(value.as_str()?)?;
        }
    }
    Some(())
}

/// A custom trust bundle or busy reference file needs its own resolver.
fn ordinary(selection: &Selection) -> Option<()> {
    check_config(selection, false)
}

// Both Rust and TypeScript stage a UUIDv4 receipt before trying to publish
// the lock. A waiting writer can create or unlink that name during recheck.
// Only the already verified lock holder can disregard these staging names.
fn waiting_writer(suffix: &str) -> bool {
    let Some(id) = suffix
        .strip_prefix('.')
        .and_then(|s| s.strip_suffix(".owner"))
    else {
        return false;
    };
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_digit() || matches!(b, b'a'..=b'f'),
        })
}

fn check_config(selection: &Selection, locked: bool) -> Option<()> {
    let dir = &selection.project.dir;
    let config = &selection.compose.settings;
    ordinary_config(config)?;
    crate::config::legacy::local_project(config)?;
    if config.get("prerequisites").is_some() {
        return None;
    }
    if !inputs::absent(&dir.join("hack.local.json")) {
        return None;
    }
    if let Some(text) = inputs::global_document(None)? {
        let global = hack_config_compiler::read_document(text.as_bytes()).ok()?;
        if global.pointer("/containers/host_ca_bundle").is_some() {
            return None;
        }
    }
    let internal = dir.join(".internal");
    if !inputs::absent(&internal) {
        for entry in std::fs::read_dir(&internal).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_str()?;
            if name == "compose.override.yml"
                || name
                    .strip_prefix("compose.env.override.yml.lock")
                    .is_some_and(|suffix| !locked || !(suffix.is_empty() || waiting_writer(suffix)))
                || name.starts_with(".compose.env.override.yml.")
            {
                return None;
            }
        }
    }
    Some(())
}

/// Only individual JSON-line objects count here. Unlike status and exec,
/// run ignores malformed lines and treats an unsuccessful probe as
/// inconclusive, leaving dependency reconciliation to Compose.
fn running(
    ps: Program,
    service: &str,
    signal: &AtomicUsize,
    cache: &Cache,
    sel: &Selection,
) -> bool {
    let Ok(reply) = docker::read(
        &mut ps.into_command(),
        signal,
        Instant::now() + Duration::from_secs(15),
    ) else {
        return false;
    };
    reply.code == 0
        && reply
            .stdout
            .split('\n')
            .find_map(|line| {
                let row = serde_json::from_str::<Value>(crate::settings::trim(line)).ok()?;
                let field = |key: &str| {
                    row.get(key)
                        .and_then(Value::as_str)
                        .map(crate::settings::trim)
                };
                (field("Service") == Some(service)
                    && field("State").is_some_and(|s| s.eq_ignore_ascii_case("running")))
                .then_some(row)
            })
            .is_some_and(|row| cache.reuse(sel, service, &row, signal).is_some())
}

struct Reuse {
    ps: Program,
    no_deps: Program,
}

struct Commands {
    bootstrap: bootstrap::Bootstrap,
    full: Program,
    build: Option<Program>,
    detached: Option<Box<crate::background::Plan>>,
    reuse: Option<Reuse>,
}

struct Run<'a> {
    cmd: &'a Invocation,
    signal: &'a AtomicUsize,
    selection: Selection,
    service: &'a str,
    cache: Cache,
    usage: Option<Update>,
    internal: Internal,
    generated: Vec<Generated>,
    references: References,
    exclude: Option<Addition>,
    project: Option<String>,
    registry: super::registry::Registry,
}

impl<'a> Run<'a> {
    fn prepare(
        cmd: &'a Invocation,
        signal: &'a AtomicUsize,
        selection: Selection,
        service: &'a str,
    ) -> Option<Result<Self, Error>> {
        ordinary(&selection)?;
        let name = selection.log_project()?;
        let usage = selection.usage()?;
        let cache = Cache::prepare(
            &selection,
            &[service],
            crate::project::directories::Access::CreateLeaf,
        )?;
        let generated = metadata::render(&selection, &name)?.prepare(&selection)?;
        let internal = Internal::prepare(&selection)?;
        let references = match References::prepare(&selection)? {
            Ok(references) => references,
            Err(error) => return Some(Err(error)),
        };
        let exclude = Addition::for_selection(&selection.project, signal)?;
        let project = selection.target(&selection.client(signal), None).ok()?.name;
        let run = Self {
            registry: super::registry::Registry::prepare(
                &selection,
                &[service],
                &cache.installers,
            )?,
            cache,
            cmd,
            signal,
            selection,
            service,
            usage,
            internal,
            generated,
            references,
            exclude,
            project,
        };
        run.recheck()?;
        for file in &run.generated {
            file.ready()?;
        }
        if let Some(env) = &run.references.file {
            env.ready()?;
        }
        Some(Ok(run))
    }

    fn commands(&self, env: &super::managed::Values) -> Option<(Commands, Option<Commands>)> {
        let cmd = self.cmd;
        let signal = self.signal;
        let selection = &self.selection;
        let service = self.service;
        let generated = &self.generated;
        let internal = &self.internal;
        let references = &self.references;
        let cache = &self.cache;
        let saved = selection.launch.selected.as_ref();
        let prepare = |override_path: Option<&std::path::Path>| {
            let mut files: Vec<_> = generated.iter().map(|file| file.path.clone()).collect();
            // The optional branch labels come before the internal override.
            // Runtime metadata is always last among the project files.
            if let Some(path) = override_path {
                files.insert(files.len().checked_sub(1)?, path.to_owned());
            }
            cache.paths(&mut files)?;
            if let Some(path) = references.compose_file() {
                files.push(path.to_owned());
            }
            // A fresh base leaves -p out. Saved copies use the selected pin,
            // including a previous name after the checkout's name changed.
            let compose = || {
                let mut docker =
                    selection.compose_command(cmd, signal, self.project.as_deref(), &files);
                docker.envs(&references.env);
                docker
            };
            let program = |skip| {
                let mut docker = compose();
                docker.envs(env);
                // Only background runs force -T. A foreground one-off inherits
                // all three streams and leaves terminal negotiation to Compose.
                docker.args(["run", "--rm"]);
                if skip {
                    docker.arg("--no-deps");
                }
                foreground::arguments(&mut docker, cmd, service);
                Program::prepare(&docker)
            };
            let full = program(false)?;
            let reuse = if !cache.allow_probe()
                || saved
                    .zip(selection.requested.as_ref())
                    .is_some_and(|(s, r)| s.overlay != *r)
            {
                None
            } else {
                let mut ps = compose();
                ps.args(["ps", "--format", "json"]);
                Some(Reuse {
                    ps: Program::prepare(&ps)?,
                    no_deps: program(true)?,
                })
            };
            Some(Commands {
                bootstrap: bootstrap::Bootstrap::prepare(&cache.installers, |args| {
                    Program::prepare(compose().envs(env).args(args))
                })?,
                full,
                build: if super::build::possible(selection) {
                    Some(Program::prepare(
                        compose().args(super::build::arguments(&[service])),
                    )?)
                } else {
                    None
                },
                reuse,
                detached: selection.detached(cmd, compose().envs(env), env)?,
            })
        };
        let commands = prepare(internal.path())?;
        // The first inspection can find neither container. Resolve both
        // argv layouts before taking ownership, including the no-deps path.
        let without_internal = if internal.pending() {
            Some(prepare(None)?)
        } else {
            None
        };

        Some((commands, without_internal))
    }
    fn recheck(&self) -> Option<()> {
        self.selection.recheck(self.cmd, self.signal)?;
        self.registry.current(&self.selection)?;
        self.cache.inputs.current(&self.selection)?;
        ordinary(&self.selection)?;
        self.internal.recheck(&self.selection)
    }

    fn current(&self) -> Option<()> {
        self.recheck()?;
        self.internal.current()?;
        self.cache.current(&self.selection)?;
        for file in &self.generated {
            file.current()?;
        }
        self.references.current(&self.selection)
    }

    fn changed(&self) -> io::Result<ExitCode> {
        crate::background::Pending::keyed(
            self.cmd,
            &self.selection.project,
            self.selection.instance.branch.as_deref(),
        )
        .and_then(|pending| {
            // A concurrent writer can publish generated files before it
            // acquires the store lock. Wait only for its matching receipt.
            let limit = if interrupted_exit(self.signal).is_none()
                && self.selection.recheck(self.cmd, self.signal).is_some()
            {
                crate::background::ADMISSION_WAIT
            } else {
                Duration::from_secs(1)
            };
            pending.receipt(self.cmd, self.signal, limit)
        })
        .unwrap_or_else(|| Error::compose(CHANGED).show(self.cmd.flag("json"), "run", self.signal))
    }

    fn execute(
        mut self,
        events: Inherited,
        mut commands: Commands,
        mut without_internal: Option<Commands>,
    ) -> io::Result<ExitCode> {
        let signal = self.signal;
        if let Err(err) = self.registry.check(&self.selection, &[]) {
            return err.show(self.cmd.flag("json"), "run", signal);
        }
        if commands.detached.is_some() && !self.cache.installers.is_empty() {
            return bootstrap::DETACHED.show(self.cmd.flag("json"), "run", signal);
        }
        self.cache.warn(signal)?;
        self.selection.environment.warn_permissions();
        if let Some(update) = self.usage.take() {
            self.selection.record_usage(update, signal)?;
            if let Some(code) = interrupted_exit(signal) {
                return Ok(code);
            }
            if self.recheck().is_none() {
                return self.changed();
            }
        }
        let published = self.internal.publish(&self.selection, self.cmd, signal);
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        if published.is_none() {
            return self.changed();
        }
        if self.internal.path().is_none()
            && let Some(plain) = without_internal.take()
        {
            commands = plain;
        }
        let excluded = self
            .exclude
            .take()
            .is_none_or(|entry| entry.publish(signal).is_ok());
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        if !excluded || self.recheck().is_none() {
            return self.changed();
        }
        if self
            .cache
            .publish(|| self.selection.recheck(self.cmd, signal))
            .is_none()
        {
            return self.changed();
        }
        for file in &mut self.generated {
            if file.publish().is_err() {
                return self.changed();
            }
            if let Some(code) = interrupted_exit(signal) {
                return Ok(code);
            }
        }
        if self
            .references
            .publish(|| self.selection.recheck(self.cmd, self.signal))
            .is_err()
            || self.current().is_none()
        {
            return self.changed();
        }
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        if let Err(error) = self.selection.verify_delivery(signal) {
            return error.show(self.cmd.flag("json"), "run", signal);
        }
        if !self.cache.installers.is_empty() {
            let bootstrap = std::mem::take(&mut commands.bootstrap);
            match bootstrap.execute(signal, None, || {
                self.current().ok_or(Error::compose(CHANGED))
            }) {
                Err(e) => return e.show(self.cmd.flag("json"), "run", signal),
                Ok(0) => {}
                Ok(exit) => {
                    return Ok(interrupted_exit(signal)
                        .unwrap_or_else(|| ExitCode::from(u8::try_from(exit).unwrap_or(1))));
                }
            }
            if self.current().is_none() {
                return self.changed();
            }
        }
        let mut skip = None;
        if let Some(reuse) = commands.reuse.take() {
            if running(reuse.ps, self.service, signal, &self.cache, &self.selection) {
                skip = Some(reuse.no_deps);
            }
            if let Some(code) = interrupted_exit(signal) {
                return Ok(code);
            }
            if self.current().is_none() {
                return self.changed();
            }
        }
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        if let Some(config) = commands.build.take() {
            super::build::warn(
                &self.selection,
                config.into_command(),
                &[self.service],
                skip.is_some(),
                self.cmd.flag("json"),
                signal,
            );
            if let Some(code) = interrupted_exit(signal) {
                return Ok(code);
            }
            if self.current().is_none() {
                return self.changed();
            }
        }
        if let Err(error) = self.selection.verify_delivery(signal) {
            return error.show(self.cmd.flag("json"), "run", signal);
        }
        if let Some(plan) = commands.detached.take() {
            return plan.start(self.cmd, skip.is_some(), signal, || {
                self.current().is_some()
            });
        }
        let result = skip
            .unwrap_or(commands.full)
            .into_command()
            .spawn()
            .and_then(|child| events.wait(child));
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        match result {
            Ok(code) => {
                if code != 0
                    && self
                        .internal
                        .refresh(&self.selection, self.cmd, signal)
                        .is_none()
                    && interrupted_exit(signal).is_none()
                {
                    let _ = crate::output::stream::line(
                        io::stderr(),
                        "Hack: could not check the recorded proxy and DNS addresses after the command failed: the stack could not be read or updated safely.",
                        signal,
                    );
                }
                Ok(ExitCode::from(code))
            }
            Err(_) => Error::Closed("E_UNEXPECTED", "Unable to run docker compose run.").show(
                self.cmd.flag("json"),
                "run",
                signal,
            ),
        }
    }
}

pub fn one_off(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let events = Inherited::listen().ok()?;
    let signals = QuitSignals::listen().ok()?;
    super::target::with_environment(cmd, &signals.status, || {
        let (selection, service) = match Selection::foreground(cmd, &signals.status)? {
            Ok(pair) => pair,
            Err(error) => return Some(error.show(cmd.flag("json"), "run", &signals.status)),
        };
        if selection.instance.branch.is_some()
            && selection.compose.settings.get("dev_host").is_none()
        {
            return Some(crate::output::closed(
                cmd.flag("json"),
                &format!(
                    "Missing dev_host in {} (or hack.toml). Run: hack init",
                    selection.project.dir.join("hack.config.json").display(),
                ),
            ));
        }
        let pending = crate::background::Pending::keyed(
            cmd,
            &selection.project,
            selection.instance.branch.as_deref(),
        );
        let ready = Run::prepare(cmd, &signals.status, selection, service);
        if let Some(code) = interrupted_exit(&signals.status) {
            return Some(Ok(code));
        }
        match ready {
            Some(Err(error)) => Some(error.show(cmd.flag("json"), "run", &signals.status)),
            Some(Ok(run)) => {
                crate::standard::notice();
                let (mut commands, mut without_internal) = run.commands(&run.references.env)?;
                if run.selection.delivery_active() {
                    if commands.detached.is_some() && !run.cache.installers.is_empty() {
                        return Some(bootstrap::DETACHED.show(
                            cmd.flag("json"),
                            "run",
                            &signals.status,
                        ));
                    }
                    if let Err(error) = run.selection.authorize(cmd, &signals.status) {
                        return Some(error.show(cmd.flag("json"), "run", &signals.status));
                    }
                    let actual = run
                        .selection
                        .delivery_values(&run.references.env)
                        .and_then(|env| run.commands(&env));
                    let Some(pair) = actual else {
                        return Some(run.changed());
                    };
                    (commands, without_internal) = pair;
                    if run.recheck().is_none() {
                        return Some(run.changed());
                    }
                }
                Some(run.execute(events, commands, without_internal))
            }
            None => pending?.receipt(cmd, &signals.status, Duration::from_secs(1)),
        }
    })
}
