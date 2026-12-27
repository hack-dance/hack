//! Detached Compose lifecycle. No start is attempted
//! until create has finished and the engine, files and ownership have
//! been verified again. A scoped create never starts dependencies.
mod attached;
pub(super) use attached::Attached;
mod budget;
mod dependency;
mod global;
pub(super) mod login;
mod progress;
use progress::Progress;
mod networks;
mod observe;
use super::*;
use crate::compose::run::{Startup, bootstrap};
use budget::Budgets;
use std::path::PathBuf;

pub(super) struct Start {
    interactive_dns: bool,
    files: Startup,
    budgets: Budgets,
    completion: completion::Rules,
}

/// Only announce the final selection. After any output the command must
/// finish here, even if the caller cancels during the inventory read.
pub(super) fn announce_instance(scope: &Scope) -> Result<(), Error> {
    let Some(message) = scope.selection.instance.notice_text() else {
        return Ok(());
    };
    scope.initial().ok_or_else(conflict)?;
    let json = scope.cmd.flag("json");
    let logger = settings::var("HACK_LOGGER").unwrap_or_default();
    let line = if json {
        stream::line(io::stderr(), &message, scope.signal)
    } else if logger.eq_ignore_ascii_case("plain") || logger.eq_ignore_ascii_case("console") {
        stream::line(io::stderr(), &format!("INFO: {message}"), scope.signal)
    } else {
        stream::line(io::stdout(), &message, scope.signal)
    };
    line.map_err(|_| Error::compose("Could not report the selected branch instance."))?;
    scope.initial().ok_or_else(conflict)?;
    let warning = observe::retarget_warning(scope);
    scope.initial().ok_or_else(conflict)?;
    if let Some(warning) = warning {
        let prefix = if json { "WARNING" } else { "WARN" };
        stream::line(io::stderr(), &format!("{prefix}: {warning}"), scope.signal)
            .map_err(|_| Error::compose("Could not report the existing branch instances."))?;
        scope.initial().ok_or_else(conflict)?;
    }
    Ok(())
}

fn plain(selection: &Selection) -> Option<()> {
    let yaml = &selection.yaml;
    if selection.compose.name.contains('$')
        || !settings::var("COMPOSE_PROJECT_NAME")?.is_empty()
        || selection
            .globals
            .get("COMPOSE_PROJECT_NAME")
            .is_some_and(|s| !s.is_empty())
        || ["configs", "secrets"]
            .iter()
            .any(|key| yaml.get(*key).is_some())
    {
        return None;
    }
    for spec in yaml.get("services")?.as_mapping()?.values() {
        if [
            "volumes_from",
            "develop",
            "post_start",
            "pre_stop",
            "provider",
        ]
        .iter()
        .any(|key| spec.get(*key).is_some())
        {
            return None;
        }
    }
    Some(())
}

impl Start {
    pub fn installers(&self) -> &[String] {
        &self.files.cache.installers
    }
    pub fn prepare(
        selection: &Selection,
        cmd: &Invocation,
        requested: &[&str],
        name: &str,
        signal: &AtomicUsize,
    ) -> Option<Result<Self, Error>> {
        let interactive_dns = cmd.path == "up"
            && crate::prompt::available(cmd)?
            && selection
                .compose
                .settings
                .pointer("/internal/dns")
                .and_then(Value::as_bool)
                != Some(false);
        plain(selection)?;
        if requested.is_empty()
            && (selection.compose.services.is_empty()
                || selection
                    .compose
                    .services
                    .iter()
                    .any(|name| !crate::compose::service_name(name))
                || selection.yaml.get("include").is_some())
        {
            return None;
        }
        let mut files = match Startup::prepare(selection, requested, name, signal)? {
            Ok(files) => files,
            Err(error) => return Some(Err(error)),
        };
        if !requested.is_empty() && attached(cmd) {
            files.attached_service(selection)?;
        }
        Some(Ok(Self {
            interactive_dns,
            completion: completion::Rules::prepare(selection, cmd, requested)?,
            budgets: Budgets::select(selection)?,
            files,
        }))
    }

    pub(super) fn validate_services(scope: &Scope) -> Result<(), Error> {
        let sel = scope.selection;
        let unknown: Vec<_> = scope
            .requested
            .iter()
            .copied()
            .filter(|name| !sel.compose.services.iter().any(|s| s == name))
            .collect();
        if !unknown.is_empty() {
            let suffix = if unknown.len() == 1 { "" } else { "s" };
            return Err(Error::Usage(format!(
                "Unknown compose service{suffix}: {}",
                unknown.join(", ")
            )));
        }
        Ok(())
    }

    pub fn run(mut self, scope: &Scope) -> Result<Dispatch, Error> {
        let sel = scope.selection;
        if scope.cmd.path == "restart" {
            Self::validate_services(scope)?;
        }
        if scope.cmd.path == "up" {
            self.offer_global(scope)?;
            observe::preflight(scope, &self.files)?;
        }
        let engine = launch::Evidence::capture(&scope.client()).map_err(Error::Usage)?;
        scope.engine()?;
        scope.initial().ok_or_else(conflict)?;
        let cache_inputs = self.files.cache.inputs.clone();
        let valid = || {
            cache_inputs.current(sel)?;
            engine.check_settings(&scope.client()).ok()?;
            plain(sel)?;
            scope.initial()
        };
        self.files
            .remote(scope.remotes, sel, scope.cmd, scope.signal, valid)?;
        scope.registry.check(sel, self.files.targets())?;
        sel.sync_aliases(scope.signal, valid)?;
        self.files
            .cache
            .warn(scope.signal)
            .map_err(|_| conflict())?;
        let targeted_restart = scope.cmd.path == "restart" && !scope.requested.is_empty();
        if targeted_restart {
            // Restart resolves the internal networking override first.
            self.files
                .configure(sel, scope.cmd, scope.signal, valid)
                .ok_or_else(conflict)?;
        }
        observe::proxy(scope)?;
        let verify = || {
            engine
                .verify(&scope.client())
                .map_err(|message| Error::Reported("E_DOCKER_UNAVAILABLE", message))?;
            valid().ok_or_else(conflict)
        };
        if scope.cmd.path == "restart" || scope.cmd.value("expect-compose-project").is_some() {
            owned(scope, &self.files, &[], verify)?;
        }
        // An operator can decline before any lifecycle hook, installer or
        // replacement runs. No reference lock has been taken at this point.
        let warning = self.completion.interruption(
            scope,
            || {
                verify()?;
                let mut cmd = compose(
                    scope,
                    &self.files,
                    &[],
                    &["ps", "--all", "--format", "json"],
                )?;
                let result = ownership::listing(&mut cmd, scope.signal, true);
                verify()?;
                result
            },
            None,
            false,
        )?;
        if warning.is_some() {
            verify()?;
        }
        if !targeted_restart {
            if scope.hooks.persistent()
                && controller::runner(&sel.compose.settings).ok_or_else(conflict)?
            {
                crate::compose::supervisor::preflight(scope.signal).ok_or_else(|| {
                    Error::Reported(
                        "E_LIFECYCLE_FAILED",
                        "Lifecycle supervisor is unavailable. Install it alongside Hack.".into(),
                    )
                })?;
            } else if scope.hooks.persistent()
                && crate::compose::mux::lookup(
                    &format!("{}--lifecycle", scope.project),
                    scope.signal,
                )
                .is_none()
            {
                return Err(Error::Reported("E_LIFECYCLE_FAILED","Could not inspect tmux. Check the sessions backend before starting persistent commands.".into()));
            }
            let check = || {
                verify()?;
                owned(scope, &self.files, &[], verify)
            };
            if scope.cmd.path == "restart" {
                scope.phase("stopping")?;
                scope.hooks(Phase::DownBefore, None, check)?;
                scope.hooks.controller.stop(scope, check)?;
                scope.hooks(Phase::DownAfter, None, check)?;
                scope.phase("stopped")?;
            }
            scope.start_helpers(check)?;
            scope.hooks(Phase::UpBefore, None, check)?;
            scope.record_helper_session()?;
            self.files
                .configure(sel, scope.cmd, scope.signal, valid)
                .ok_or_else(conflict)?;
        }
        sel.verify_delivery(scope.signal)?;
        self.files.publish(valid).ok_or_else(conflict)?;
        if attached(scope.cmd) {
            return self.attach(scope, engine).map(Dispatch::Attached);
        }
        self.files
            .with_references(sel, scope.signal, valid, |files, lock| {
                let plan = Plan {
                    scope,
                    engine: &engine,
                    files,
                    lock,
                    completion: &self.completion,
                    budgets: &self.budgets,
                    paths: files.paths().ok_or_else(conflict)?,
                };
                plan.run(warning).map(Dispatch::Done)
            })
            .ok_or_else(conflict)?
    }
}

fn attached(cmd: &Invocation) -> bool {
    cmd.path == "up" && !cmd.flag("json") && !cmd.flag("detach")
}

struct Plan<'a> {
    scope: &'a Scope<'a>,
    engine: &'a launch::Evidence,
    files: &'a Startup,
    lock: Option<&'a dyn locks::Held>,
    completion: &'a completion::Rules,
    budgets: &'a Budgets,
    paths: Vec<PathBuf>,
}

// A targeted restart uses the execution target. Leave an ordinary base to
// Compose, but keep the resolved project for locks and ownership checks.
pub(super) fn selected_name<'a>(scope: &'a Scope) -> Option<&'a str> {
    let selection = scope.selection;
    if attached(scope.cmd)
        && !scope.remotes.enabled()
        && scope.requested.is_empty()
        && selection.instance.branch.is_none()
        && scope.cmd.value("expect-compose-project").is_none()
        && scope.base == selection.compose.name
    {
        return None;
    }
    let pinned = selection.requested.is_none()
        && selection.launch.selected.as_ref().is_some_and(|s| s.pinned);
    (scope.cmd.path != "restart"
        || scope.requested.is_empty()
        || selection.instance.branch.is_some()
        || pinned
        || scope.cmd.value("expect-compose-project").is_some())
    .then_some(scope.project)
}

fn configured_compose(
    scope: &Scope,
    files: &Startup,
    paths: &[PathBuf],
    args: &[&str],
) -> Result<Command, Error> {
    let mut cmd =
        scope
            .selection
            .compose_command(scope.cmd, scope.signal, selected_name(scope), paths);
    if scope.login.is_some() {
        cmd.args(["--env-file", "/dev/null"]);
    }
    cmd.envs(files.environment()).args(args);
    if matches!(args.first(), Some(&"run" | &"up")) && scope.selection.delivery_active() {
        cmd.envs(
            scope
                .selection
                .delivery_values(files.environment())
                .ok_or_else(conflict)?,
        );
    }
    Ok(cmd)
}

fn compose_program(
    scope: &Scope,
    files: &Startup,
    paths: &[PathBuf],
    args: &[&str],
) -> Result<Program, Error> {
    Program::prepare(&configured_compose(scope, files, paths, args)?).ok_or_else(conflict)
}

fn compose(
    scope: &Scope,
    files: &Startup,
    paths: &[PathBuf],
    args: &[&str],
) -> Result<Command, Error> {
    Ok(compose_program(scope, files, paths, args)?.into_command())
}

fn owned(
    scope: &Scope,
    files: &Startup,
    paths: &[PathBuf],
    verify: impl Fn() -> Result<(), Error>,
) -> Result<(), Error> {
    let mut cmd = compose(
        scope,
        files,
        paths,
        &["ps", "--all", "--no-trunc", "--format", "json"],
    )?;
    verify()?;
    let listing = ownership::listing(&mut cmd, scope.signal, true);
    verify()?;
    let dir = &scope.selection.project.dir;
    if scope.cmd.path == "restart" {
        let services: Vec<_> = scope
            .requested
            .iter()
            .copied()
            .chain(files.cache.installers.iter().map(String::as_str))
            .collect();
        ownership::require(&listing?, dir, &services, "restart")
    } else {
        ownership::require(&listing?, dir, &[], "start")
    }
}
impl Plan<'_> {
    fn warn_build(&self) -> Result<(), Error> {
        let scope = self.scope;
        if crate::compose::build::possible(scope.selection) {
            let cmd = self.compose(
                &self.paths,
                &crate::compose::build::arguments(scope.requested),
            )?;
            crate::compose::build::warn(
                scope.selection,
                cmd,
                scope.requested,
                !scope.requested.is_empty(),
                scope.cmd.flag("json"),
                scope.signal,
            );
            self.verify()?;
        }
        Ok(())
    }
    fn record_start(&self) {
        let scope = self.scope;
        if scope.requested.is_empty()
            && scope
                .selection
                .environment
                .record_migration(scope.signal)
                .is_none()
            && !scope.cmd.flag("json")
        {
            output::diagnostic(
                "Could not record successful env migration startup; legacy cleanup remains blocked (values omitted).",
            );
        }
    }

    fn unchanged(&self) -> Option<()> {
        self.scope.valid()?;
        plain(self.scope.selection)?;
        self.files.valid(self.scope.selection, self.lock)?;
        self.engine.check_settings(&self.scope.client()).ok()
    }
    fn verify(&self) -> Result<(), Error> {
        let client = self.scope.client();
        self.engine
            .verify(&client)
            .and_then(|_| self.engine.check_settings(&client))
            .map_err(|message| Error::Reported("E_DOCKER_UNAVAILABLE", message))?;
        self.scope.selection.verify_delivery(self.scope.signal)?;
        self.unchanged().ok_or_else(conflict)
    }
    fn compose(&self, paths: &[PathBuf], args: &[&str]) -> Result<Command, Error> {
        compose(self.scope, self.files, paths, args)
    }
    fn owned(&self) -> Result<(), Error> {
        owned(self.scope, self.files, &self.paths, || self.verify())
    }
    fn bootstrap(&self) -> Result<(), Error> {
        let scope = self.scope;
        let names = &self.files.cache.installers;
        if names.is_empty() {
            return Ok(());
        }
        let runs = bootstrap::Bootstrap::prepare(names, |args| {
            compose_program(scope, self.files, &self.paths, args).ok()
        })
        .ok_or_else(conflict)?;
        let timeout = (!attached(scope.cmd)).then_some(self.budgets.startup);
        let exit = runs.execute(scope.signal, timeout, || self.owned())?;
        if exit != 0 {
            let restart = (scope.cmd.path == "restart").then_some(scope.requested);
            return Err(bootstrap::failure(exit, timeout, restart));
        }
        self.owned()
    }
    fn step(
        &self,
        revision: &mut mutation::Revision,
        command: &mut Command,
        mut progress: Option<&mut Progress>,
        mut dependency: Option<&mut dependency::Feed<'_>>,
    ) -> Result<i32, Error> {
        self.verify()?;
        if let Some(job) = self.scope.login {
            self.check_login(job)?;
        }
        let mut task = revision.spawn(command, Kind::Follow, || self.unchanged())?;
        self.scope.hooks.helpers.keep();
        loop {
            if interrupted_exit(self.scope.signal).is_some() {
                return Err(conflict());
            }
            // Neither a chatty pull nor a progress bar may exhaust the
            // limit used for JSON documents. Do not relay interpolated data.
            if let Some(result) = task.poll_stream(|_, _| Ok(())).map_err(|_| {
                Error::compose("The Compose operation did not return a complete result.")
            })? {
                let code = result.code().ok_or_else(conflict)?;
                if let (Some(progress), Some(feed)) = (&mut progress, &mut dependency) {
                    // The Compose child has already exited. Collecting its final
                    // diagnostic must not consume the remaining readiness budget.
                    let drain = Instant::now();
                    feed.finish(self.scope, code != 0)?;
                    progress.last += drain.elapsed();
                }
                return Ok(code);
            }
            if let Some(feed) = &mut dependency {
                feed.poll(self.scope)?;
            }
            let expired = match &mut progress {
                Some(progress) => progress.expired(self, task.elapsed())?,
                None => task.elapsed() >= self.budgets.images,
            };
            if expired {
                return Ok(124);
            }
        }
    }
    fn stop_inactive(&self) -> Result<(), Error> {
        if self.files.inactive().is_empty() {
            return Ok(());
        }
        self.owned()?;
        let scope = self.scope;
        let mut cmd = scope.client().compose(Some(scope.project));
        cmd.args(["--profile", "*", "stop"])
            .args(self.files.inactive())
            .envs(self.files.environment());
        self.verify()?;
        let reply = crate::compose::docker::read(
            &mut Program::prepare(&cmd).ok_or_else(conflict)?.into_command(),
            scope.signal,
            Instant::now() + Duration::from_secs(15),
        );
        self.verify()?;
        if !reply.is_ok_and(|r| r.code == 0) {
            return Err(Error::compose(
                "Could not stop unselected remote backing services.",
            ));
        }
        self.owned()
    }

    fn commands(&self, force: bool) -> Result<(Command, Command), Error> {
        let mut create = vec!["up", "--no-start"];
        let mut start = vec!["up", "-d", "--no-build"];
        if self.scope.login.is_some() {
            create.extend(["--no-build", "--pull", "never"]);
            start.extend(["--pull", "never"]);
        }
        if self.scope.cmd.flag("wait") {
            start.push("--wait");
        }
        if force {
            create.push("--force-recreate")
        }
        if !self.scope.requested.is_empty() {
            for args in [&mut create, &mut start] {
                args.push("--no-deps");
                args.extend_from_slice(self.scope.requested);
            }
        } else {
            create.extend(self.files.targets().iter().map(String::as_str));
            start.extend(self.files.targets().iter().map(String::as_str));
        }
        Ok((
            self.compose(&self.paths, &create)?,
            self.compose(&self.paths, &start)?,
        ))
    }

    /// No live resource or owner may still need the generation. Treat
    /// every failed or changed observation as a reason to retain it.
    fn release_if_absent(&self, revision: &mutation::Revision) -> Option<()> {
        let scope = self.scope;
        if !scope.hooks.helpers.active() {
            return Some(());
        }
        self.verify().ok()?;
        revision.check()?;
        let mut cmd = self
            .compose(
                &[],
                &[
                    "--profile",
                    "*",
                    "ps",
                    "--all",
                    "--no-trunc",
                    "--format",
                    "json",
                ],
            )
            .ok()?;
        let text = ownership::listing(&mut cmd, scope.signal, true).ok()?;
        if ownership::rows(&text).ok()?.iter().all(|row| {
            row["State"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("exited") || s.eq_ignore_ascii_case("dead"))
        }) {
            self.verify().ok()?;
            revision.check()?;
            scope.hooks.helpers.allow_rollback();
        }
        Some(())
    }

    fn discard_absent(&self, revision: &mut mutation::Revision) -> Option<()> {
        let scope = self.scope;
        if !scope.requested.is_empty() {
            return None;
        }
        self.verify().ok()?;
        revision.check()?;
        let mut command = self
            .compose(
                &[],
                &[
                    "--profile",
                    "*",
                    "ps",
                    "--all",
                    "--no-trunc",
                    "--format",
                    "json",
                ],
            )
            .ok()?;
        let text = ownership::listing(&mut command, scope.signal, true).ok()?;
        if !ownership::rows(&text).ok()?.is_empty() {
            return None;
        }
        let label = format!("label=com.docker.compose.project={}", scope.project);
        let mut networks = scope
            .docker(
                &["network", "ls", "--filter", &label, "--format", "{{.Name}}"],
                &[],
            )
            .ok()?;
        let read = Task::capture(&mut networks, &[], scope.signal, Duration::from_secs(5)).ok()?;
        if !read.status.success() || !read.stdout.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        self.verify().ok()?;
        revision.retire(scope)
    }

    /// The whole-project restart contract allows a single, non-forced
    /// repair after failure or timeout of the first client. Both phases
    /// recheck the launch, files and engine. Never repair a cancellation,
    /// a service action or a lost inspection. Keep the original exit code.
    fn failed(
        &self,
        revision: &mut mutation::Revision,
        images: bool,
        exit: i32,
        in_progress: &[String],
    ) -> Result<io::Result<ExitCode>, Error> {
        let scope = self.scope;
        let error = self.budgets.failure(scope, images, exit, in_progress);
        if !scope.requested.is_empty()
            || (exit == 124 && scope.cmd.path != "restart")
            || interrupted_exit(scope.signal).is_some()
        {
            return Err(error);
        }
        if scope.cmd.path == "restart" {
            self.budgets.announce(scope, true)?;
            let (mut create, mut start) = self.commands(false)?;
            self.owned()?;
            let mut feed = dependency::Feed::start(scope, &self.files.cache.progress_services);
            let mut result = self.step(revision, &mut create, None, feed.as_mut())?;
            if result == 0 {
                self.owned()?;
                result = self.step(
                    revision,
                    &mut start,
                    Some(&mut Progress::new(self.budgets.startup)),
                    feed.as_mut(),
                )?;
            }
            drop(feed);
            self.verify()?;
            revision.check().ok_or_else(conflict)?;
            if result == 0 {
                let _ = stream::line(
                    io::stderr(),
                    "WARN: Restart failed, but Hack repaired the Compose runtime to a startable state.",
                    scope.signal,
                );
                return Err(error);
            }
            let _ = stream::line(
                io::stderr(),
                &format!(
                    "ERROR: Restart failed and automatic runtime repair also failed (exit {result}). Run 'hack doctor --fix'."
                ),
                scope.signal,
            );
        }
        self.release_if_absent(revision);
        self.discard_absent(revision);
        Err(error)
    }

    fn run(&self, warning: Option<completion::Warning>) -> Result<io::Result<ExitCode>, Error> {
        let scope = self.scope;
        let restart = scope.cmd.path == "restart";
        let (mut create, mut start) = self.commands(restart)?;
        if restart && !scope.requested.is_empty() {
            self.owned()?
        }
        self.warn_build()?;
        self.budgets.announce(scope, false)?;
        self.owned()?;
        let login = self.prepare_login()?;
        self.bootstrap()?;
        self.stop_inactive()?;
        let mut revision = if !scope.requested.is_empty() {
            scope.begin()?
        } else {
            mutation::Revision::launch(scope, self.engine).ok_or_else(conflict)?
        };
        let receipts = receipts::Capture::begin(scope);
        let mut feed = dependency::Feed::start(scope, &self.files.cache.progress_services);
        scope.phase("images")?;
        let images = Instant::now();
        let exit = self.step(&mut revision, &mut create, None, feed.as_mut())?;
        if exit != 0 {
            drop(feed);
            return self.failed(&mut revision, true, exit, &[]);
        }
        self.owned()?;
        let width = scope
            .requested
            .iter()
            .map(|s| s.len())
            .max()
            .unwrap_or_else(|| {
                scope
                    .selection
                    .compose
                    .services
                    .iter()
                    .map(String::len)
                    .max()
                    .unwrap_or_default()
            });
        if !restart && !scope.cmd.flag("json") {
            // Report a completed create even when the next phase fails.
            let text = format!(
                "✓ images  {:width$}    ready · {}",
                "",
                output::duration(images.elapsed().as_secs_f64())
            );
            stream::line(io::stdout(), &text, scope.signal).map_err(|_| conflict())?;
        }
        if let Some(inputs) = &login {
            self.storage(inputs, self.budgets.startup)?;
        }
        scope.phase("starting")?;
        let mut progress = Progress::new(self.budgets.startup);
        let exit = self.step(
            &mut revision,
            &mut start,
            Some(&mut progress),
            feed.as_mut(),
        )?;
        drop(feed);
        let since = progress.last;
        let in_progress = std::mem::take(&mut progress.running);
        drop(progress);
        if exit != 0 {
            return self.failed(&mut revision, false, exit, &in_progress);
        }
        self.verify()?;
        if !scope.requested.is_empty() {
            revision
                .applied(scope, &self.files.current)
                .ok_or_else(conflict)?;
        }
        if let Some(receipts) = receipts {
            let _ = receipts.finish(scope, self.engine, || {
                revision.check()?;
                self.unchanged()
            });
        }
        scope.hooks(Phase::UpAfter, self.lock, || {
            revision.check().ok_or_else(conflict)?;
            self.verify()
        })?;
        let mut started = self
            .observe(since + self.budgets.startup)
            .inspect_err(|_| {
                self.discard_absent(&mut revision);
            })?;
        revision.record_remotes(scope).ok_or_else(conflict)?;
        self.record_start();
        if scope.cmd.flag("json") {
            started.running.sort();
            started.completed.sort();
            let mut data=scope.data(json!({"started":started.running,"completed":started.completed,"stopped":[],"failed":[]}));
            if let Some(warning) = warning {
                warning.report(&mut data);
            }
            return Ok(scope.result(data));
        }
        if restart {
            return Ok(Ok(ExitCode::SUCCESS));
        }
        let text = format!(
            "{}\nno address  up in {} · compose",
            started.render(width),
            output::duration(scope.start.elapsed().as_secs_f64())
        );
        Ok(stream::line(io::stdout(), &text, scope.signal))
    }
}
