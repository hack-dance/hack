//! Scoped local Compose changes. A lock timeout is terminal. Never restart
//! the admission wait or repeat an operation after the first observation.
mod completion;
mod controller;
pub(crate) use controller::hygiene::Hygiene;
pub(crate) mod definition;
pub(super) mod hooks;
use hooks::{Hooks, Phase};
pub(in crate::compose) mod events;
mod helpers;
mod intent;
pub(crate) use intent::{ManualIntent, PRIMARY};
pub(super) mod locks;
mod mutation;
mod ndjson;
mod receipts;
mod shutdown;
mod start;
mod stop;
pub(crate) use stop::parse_stop_timeout;

use super::{
    Error,
    client::{Client, PROTOCOL},
    launch, ownership,
    remotes::lifecycle::Targets,
    target::{self, Selection},
};
use crate::{
    activity::Lifecycle,
    cli::Invocation,
    host::Program,
    output::{self, stream},
    process::{Kind, QuitSignals, Task, interrupted_exit},
    project::Project,
    projects::autostart::Login,
    settings,
};
use serde_json::{Value, json};
use std::{
    io,
    process::{Command, ExitCode},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

fn conflict() -> Error {
    Error::compose(
        "The Compose project changed before the operation could start. Retry the command.",
    )
}
fn changed() -> io::Error {
    io::Error::other("runtime state changed")
}

enum Dispatch {
    Done(io::Result<ExitCode>),
    Attached(Box<start::Attached>),
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    progress: Option<&'a ndjson::Progress<'a>>,
    cmd: &'a Invocation,
    signal: &'a AtomicUsize,
    selection: &'a Selection,
    held: Option<&'a dyn locks::Held>,
    activity: &'a Lifecycle,
    login: Option<&'a Login>,
    hooks: &'a Hooks,
    remotes: &'a Targets,
    registry: &'a super::registry::Registry,
    project: &'a str,
    requested: &'a [&'a str],
    base: &'a str,
    start: Instant,
}
impl Scope<'_> {
    fn locked<T>(
        &self,
        locks: &locks::Locks,
        run: impl FnOnce(&Scope) -> T,
    ) -> Result<T, locks::WaitError> {
        locks.run(self.signal, |held| {
            run(&Scope {
                held: Some(held),
                ..*self
            })
        })
    }
    // Never hold an admission claim across a human decision. Re-read
    // the selected checkout and launch after acquiring the claims again.
    fn confirm(&self, message: &str, default: bool) -> Result<Option<bool>, Error> {
        let answer = std::cell::Cell::new(None);
        self.initial().ok_or_else(conflict)?;
        self.held.ok_or_else(conflict)?.outside(&|| {
            match crate::prompt::ask(self.signal, |p| p.confirm(message, default)) {
                Ok(choice) => answer.set(Some(choice)),
                Err(crate::prompt::Error::Canceled) => {}
                Err(_) => return Err(Error::compose("Unable to read the terminal confirmation.")),
            }
            Ok(())
        })?;
        self.initial().ok_or_else(conflict)?;
        Ok(answer.get())
    }

    fn client(&self) -> Client<'_> {
        self.selection.client(self.signal)
    }
    fn docker(&self, args: &[&str], ids: &[String]) -> Result<Command, Error> {
        let mut command = self.client().transport().ok_or_else(conflict)?;
        command.args(args).args(ids);
        // The literal execve program freezes argv as well as the environment.
        Program::isolated(&command)
            .ok_or_else(|| Error::compose("Unable to start the Docker client."))
    }
    fn valid(&self) -> Option<()> {
        if interrupted_exit(self.signal).is_some() || !self.activity.admitted() {
            return None;
        }
        if let Some(login) = self.login {
            login.current().ok()?;
        }
        self.selection.recheck_inputs(self.cmd, self.signal)?;
        self.held?.check()?;
        if self.requested.is_empty() {
            self.hooks.controller.check(self)?;
            self.hooks.helpers.current()?;
        }
        self.remotes.valid(self.selection)?;
        self.registry.current(self.selection)?;
        interrupted_exit(self.signal).is_none().then_some(())
    }
    fn initial(&self) -> Option<()> {
        self.selection.launch.recheck(&self.selection.project.dir)?;
        self.valid()
    }
    fn engine(&self) -> Result<(), Error> {
        self.selection
            .launch
            .verify(&self.client())
            .map_err(Error::Usage)?;
        Ok(())
    }
    fn data(&self, services: Value) -> Value {
        json!({"action":self.cmd.path,"project":self.base,"branch":self.selection.instance.branch,
    "composeProject":self.project,"services":services,"durationMs":self.start.elapsed().as_millis()})
    }
    fn begin(&self) -> Result<mutation::Revision, Error> {
        mutation::Revision::begin(
            self.selection,
            (!self.requested.is_empty()).then_some(self.project),
            if self.cmd.path == "down" {
                &[]
            } else {
                self.requested
            },
            || self.initial(),
        )
        .ok_or_else(conflict)
    }
    fn dispatch(
        &self,
        mutation: &mut mutation::Revision,
        command: &mut Command,
        limit: Duration,
    ) -> Result<std::process::Output, Error> {
        self.engine()?;
        let task = mutation.spawn(command, Kind::Capture, || self.valid())?;
        task.wait_capture(self.signal, limit).map_err(|_| {
            Error::compose(
                "The Docker operation did not return a complete result. Check the service state.",
            )
        })
    }
}

fn requested(cmd: &Invocation) -> Vec<&str> {
    if cmd.path == "down" {
        return cmd.value("service").into_iter().collect();
    }
    let mut names = std::collections::HashSet::new();
    cmd.values("@services")
        .map(settings::trim)
        .filter(|name| !name.is_empty() && names.insert(*name))
        .collect()
}

// Check startup support before interactive migration consumes input.
pub(super) fn before_migration(
    selection: &Selection,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> Option<Result<(), Error>> {
    let requested = requested(cmd);
    Hooks::prepare(cmd, selection, requested.first().copied(), signal)?;
    let name = selection.log_project()?;
    if cmd
        .value("expect-compose-project")
        .is_some_and(|expected| expected != name)
    {
        return None;
    }
    if cmd.path == "down" {
        if cmd.value("service").is_none() {
            shutdown::Shutdown::prepare(selection, cmd)?;
        }
    } else {
        return Some(start::Start::prepare(selection, cmd, &requested, &name, signal)?.map(drop));
    }
    Some(Ok(()))
}

pub(crate) fn wait_refusal(cmd: &Invocation) -> Option<&'static str> {
    if !cmd.flag("wait") {
        return None;
    }
    match cmd.path.as_str() {
        "restart" => Some(
            "hack restart --wait applies to the native backend. On Compose, run hack up -d --wait after the restart.",
        ),
        "up" if !cmd.flag("detach") && !cmd.flag("json") => Some(
            "On the Compose backend, --wait needs -d (or --json): docker compose up --wait runs detached.",
        ),
        _ => None,
    }
}
pub fn scoped(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let starting = cmd.path != "down";
    let mut allowed = vec![
        "no-interactive",
        "path",
        "branch",
        "expect-compose-project",
        "target",
        "json",
        "env",
    ];
    if cmd.flag("json") && cmd.value("service").is_none() {
        allowed.push("progress");
    }
    if starting {
        allowed.push("wait");
        if cmd.path == "up" {
            allowed.extend(["detach", "use", "always"]);
        }
        allowed.extend(["profile", "@services"]);
    } else {
        allowed.extend(["timeout", "service", "profile"]);
    }
    let requested = requested(cmd);
    let service = requested.first().copied();
    if !cmd.only(&allowed)
        || cmd.value("target").is_some_and(|s| s != "local")
        || requested.iter().any(|s| !super::service_name(s))
    {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let login = if settings::var("HACK_AUTOSTART_LOGIN")? == "1" {
        if cmd.path != "up"
            || !cmd.flag("detach")
            || !cmd.flag("no-interactive")
            || !cmd.only(&["path", "branch", "no-interactive", "json", "detach"])
        {
            return None;
        }
        if Login::authored_checkout(signal).is_some() {
            return Some(start::login::manual_start().show(cmd.flag("json"), &cmd.path, signal));
        }
        match Login::select(cmd, signal) {
            Ok(t) => Some(t),
            Err(reason) => {
                return Some(start::login::refusal(reason).show(
                    cmd.flag("json"),
                    &cmd.path,
                    signal,
                ));
            }
        }
    } else {
        None
    };
    if let Some(expected) = cmd.value("expect-compose-project")
        && (cmd.value("target") != Some("local") || !target::valid(expected))
    {
        return Some(Error::Usage("--expect-compose-project requires a nonempty name valid for Compose and --target local on Compose.".into()).show(cmd.flag("json"),&cmd.path,signal));
    }
    super::target::with_environment(cmd, signal, || {
        let prepared = Selection::prepare(cmd, Project::select(cmd).ok()?, signal);
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        let prepared = prepared?;
        let mut activity = Lifecycle::compose(cmd)?;
        let mut selection = match prepared {
            Ok(selected) => selected,
            Err(error) => return Some(finish(activity, cmd, signal, None, Err(error))),
        };
        if let Some(job) = &login
            && !job.matches(&selection.project, selection.instance.branch.as_deref())
        {
            return Some(start::login::refusal("target_changed").show(
                cmd.flag("json"),
                &cmd.path,
                signal,
            ));
        }
        if let Err(error) = selection.plan_delivery(cmd, signal) {
            return Some(error.show(cmd.flag("json"), &cmd.path, signal));
        }
        if let Err(message) = crate::shared_host::validate(&selection.compose.settings) {
            return Some(Error::Reported("E_LIFECYCLE_FAILED", message).show(
                cmd.flag("json"),
                &cmd.path,
                signal,
            ));
        }
        if selection.environment.private_profile_selection()? {
            return Some(Error::Usage("COMPOSE_PROFILES is part of the saved Compose selection and cannot be a managed secret.".into()).show(cmd.flag("json"),&cmd.path,signal));
        }
        if let Some(message) = wait_refusal(cmd) {
            return Some(finish(
                activity,
                cmd,
                signal,
                None,
                Err(Error::Usage(message.into())),
            ));
        }
        let project = selection.log_project()?;
        let branch = selection.instance.branch.as_deref();
        if cmd
            .value("expect-compose-project")
            .is_some_and(|e| e != project)
        {
            if starting || service.is_none() {
                let _ = crate::project::registration::touch_compose(
                    &selection.project,
                    &selection.compose.settings,
                );
            }
            return Some(finish(
                activity,
                cmd,
                signal,
                None,
                Err(Error::compose(target::CHANGED)),
            ));
        }
        let base = match branch {
            None => project.as_str(),
            Some(b) => project.strip_suffix(&format!("--{b}"))?,
        };
        // Require engine evidence for a saved launch, including an implicit
        // selection. For a new label keep the view bound by prepare. Another
        // base on this branch neither owns that label nor proves it is free.
        if selection.launch.selected.is_some() {
            let state = launch::State::read(&selection.project.dir, branch, Some(&project))?;
            selection.launch.recheck(&selection.project.dir)?;
            selection.launch = state;
        } else {
            selection.launch.recheck(&selection.project.dir)?;
        }
        selection.client(signal).selection_dir()?;
        selection.client(signal).transport()?;
        if starting && branch.is_some() && selection.compose.settings.get("dev_host").is_none() {
            let path = selection.project.dir.join("hack.config.json");
            let message = format!(
                "Missing dev_host in {} (or hack.toml). Run: hack init",
                path.to_str()?
            );
            return Some(Error::Reported("E_UNEXPECTED", message).show(
                cmd.flag("json"),
                &cmd.path,
                signal,
            ));
        }
        let remotes = match Targets::prepare(cmd, &selection) {
            Ok(r) => r,
            Err(error) => return Some(error.show(cmd.flag("json"), &cmd.path, signal)),
        };

        // Even an empty project must report the selected target's prerequisite
        // failure before resolving Compose metadata or invoking any hook.
        if login.is_some() && remotes.enabled() {
            return None;
        }
        let empty = remotes.enabled()
            && selection.compose.services.is_empty()
            && selection.yaml.get("include").is_none();
        // Stopping one service addresses verified container IDs directly.
        // It never reads or writes the generated Compose environment file.
        if starting || service.is_none() {
            super::run::wait_environment(&selection, signal)?;
        }
        let startup = if starting && !empty {
            match start::Start::prepare(&selection, cmd, &requested, &project, signal)? {
                Ok(startup) => Some(startup),
                Err(error) => return Some(error.show(cmd.flag("json"), &cmd.path, signal)),
            }
        } else {
            None
        };
        let shutdown = if !starting && service.is_none() {
            Some(shutdown::Shutdown::prepare(&selection, cmd)?)
        } else {
            None
        };
        if login.is_some() && startup.as_ref().is_none_or(|s| !s.installers().is_empty()) {
            return Some(
                start::login::refusal("host_commands_require_manual_start").show(
                    cmd.flag("json"),
                    &cmd.path,
                    signal,
                ),
            );
        }
        let mut hooks = Hooks::prepare(cmd, &selection, service, signal)?;
        if service.is_none() {
            hooks.helpers = match crate::shared_host::Helpers::prepare_in(
                Some(activity.registry_home()?),
                &selection.compose.settings,
                &project,
                !starting,
            ) {
                Ok(helpers) => helpers,
                Err(message) => {
                    return Some(Error::Reported("E_LIFECYCLE_FAILED", message).show(
                        cmd.flag("json"),
                        &cmd.path,
                        signal,
                    ));
                }
            };
            if starting
                && hooks.helpers.enabled()
                && !settings::var("HACK_AUTOSTART_LOGIN")?.is_empty()
            {
                return None;
            }
        }
        let locks = locks::Locks::select(&selection, &project, activity.registry_home()?)?;
        let registry = if starting {
            super::registry::Registry::prepare(
                &selection,
                &requested,
                startup.as_ref().map_or(&[][..], start::Start::installers),
            )?
        } else {
            super::registry::Registry::default()
        };

        let intent_saved = if login.is_some() {
            false
        } else {
            match intent::publish(&mut activity, cmd, &selection, signal)? {
                Ok(saved) => saved,
                Err(error) => return Some(finish(activity, cmd, signal, None, Err(error))),
            }
        };
        if hooks.any() {
            selection.warn_host()
        }
        if starting && let Err(error) = selection.authorize(cmd, signal) {
            return Some(error.show(cmd.flag("json"), &cmd.path, signal));
        }
        let mut progress = None;
        let request = Scope {
            progress: None,
            registry: &registry,
            remotes: &remotes,
            cmd,
            signal,
            selection: &selection,
            held: None,
            activity: &activity,
            login: login.as_ref(),
            hooks: &hooks,
            project: &project,
            requested: &requested,
            base,
            start: Instant::now(),
        };
        let action = request.locked(&locks, |scope| {
            if let Some(job) = scope.login {
                job.validate(signal).map_err(start::login::refusal)?;
            }
            if starting {
                crate::standard::notice();
            }
            if remotes.enabled() {
                scope.initial().ok_or_else(conflict)?;
                remotes.confirm(cmd, signal)?;
                scope.initial().ok_or_else(conflict)?;
                if remotes.checks() {
                    scope
                        .held
                        .ok_or_else(conflict)?
                        .outside(&|| remotes.enforce(cmd, &selection, signal))?;
                    scope.initial().ok_or_else(conflict)?;
                }
                if empty {
                    return Err(Error::Closed(
                        "E_USAGE",
                        "No Compose service is available with this remote selection.",
                    ));
                }
            }
            if starting || selection.environment.legacy_inputs() {
                selection.environment.warn_permissions();
            }
            if starting || service.is_none() {
                let _ = crate::project::registration::touch_compose(
                    &selection.project,
                    &selection.compose.settings,
                );
            }
            if !starting {
                selection.instance.notice();
            }
            scope.initial().ok_or_else(conflict)?;
            scope.engine()?;
            if starting {
                start::announce_instance(scope)?;
            }
            // Up validates service names before opening the stream. Restart
            // resolves its targets after admission and reports errors in-band.
            if cmd.path == "up" {
                start::Start::validate_services(scope)?;
            }
            progress = ndjson::Progress::start(cmd, &project, signal)?;
            let scope = &Scope {
                progress: progress.as_ref(),
                ..*scope
            };
            match startup {
                Some(plan) => plan.run(scope),
                None => match shutdown {
                    Some(plan) => plan.run(scope).map(Dispatch::Done),
                    None => stop::run(scope).map(Dispatch::Done),
                },
            }
        });
        match action {
            Ok(out) => {
                let result = out.and_then(|dispatch| match dispatch {
                    Dispatch::Done(code) => Ok(code),
                    Dispatch::Attached(job) => job.wait(&request, &locks),
                });
                let result = if starting && result.is_err() && hooks.helpers.superseded() {
                    if hooks.helpers.committed() {
                        Err(Error::Reported(
                            "E_CANCELLED",
                            "A newer command superseded this Compose launch.".into(),
                        ))
                    } else {
                        Err(Error::Reported("E_LIFECYCLE_FAILED","A concurrent hack down released this instance's shared helpers. Run hack up again.".into()))
                    }
                } else {
                    result
                };
                if starting
                    && !matches!(&result, Ok(Ok(code)) if *code==ExitCode::SUCCESS)
                    && !hooks.helpers.abort(
                        || hooks.controller.abort(&request).is_ok(),
                        cmd.flag("json"),
                    )
                {
                    eprintln!(
                        "Lifecycle cleanup was not confirmed. Check hack host ps and retry hack down."
                    );
                }
                Some(finish(activity, cmd, signal, progress.as_ref(), result))
            }
            Err(locks::WaitError::Timeout { recovery_busy }) => {
                let message = if recovery_busy {
                    "Timed out waiting for Project start/stop lock; recovery guard is busy (interrupted recovery requires offline inspection)"
                } else {
                    "Timed out waiting for Project start/stop lock"
                };
                let error = Error::Prerequisite {
                    code: "E_UNEXPECTED",
                    message: if cmd.flag("json") {
                        message.into()
                    } else {
                        format!("ERROR: {message}")
                    },
                    detail: None,
                };
                Some(finish(activity, cmd, signal, None, Err(error)))
            }
            Err(locks::WaitError::Changed)
                if login.is_some() || selection.delivery_active() || intent_saved =>
            {
                Some(conflict().show(cmd.flag("json"), &cmd.path, signal))
            }
            Err(locks::WaitError::Changed) => None,
        }
    })
}

fn finish(
    activity: Lifecycle,
    cmd: &Invocation,
    signal: &AtomicUsize,
    progress: Option<&ndjson::Progress<'_>>,
    action: Result<io::Result<ExitCode>, Error>,
) -> io::Result<ExitCode> {
    let mut phase = None;
    let mut failed = vec![];
    let (result, failure) = match action {
        Ok(out) => (out, "E_COMPOSE_FAILED"),
        Err(err) => {
            let code = match &err {
                Error::Usage(_) | Error::EnvironmentSize { .. } => err.report().code,
                Error::Prerequisite { code, .. }
                | Error::Closed(code, _)
                | Error::Reported(code, _) => *code,
                Error::Compose(_) => {
                    if cmd.path == "up" && cmd.value("expect-compose-project").is_none() {
                        phase = Some("compose.up")
                    }
                    "E_COMPOSE_FAILED"
                }
                Error::Lifecycle { code, detail, .. } => {
                    if cmd.path == "down" {
                        phase = Some("compose.down")
                    } else if cmd.path == "up"
                        || *code == "E_STARTUP_INCOMPLETE"
                        || detail["phase"] == "up"
                    {
                        phase = Some("compose.up")
                    }
                    if *code == "E_STARTUP_INCOMPLETE" {
                        failed = detail[if detail.get("services").is_some() {
                            "services"
                        } else {
                            "failed"
                        }]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .take(32)
                        .map(str::to_owned)
                        .collect();
                    }
                    *code
                }
            };
            let result = match progress {
                Some(events) => events.failure(&err),
                None => err.show(cmd.flag("json"), &cmd.path, signal),
            };
            (result, code)
        }
    };
    activity.finish_compose(&result, &cmd.path, Some(failure), phase, failed);
    result
}
