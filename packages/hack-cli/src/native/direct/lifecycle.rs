use super::{
    Client, Invocation, Path, Store,
    definition::Definition,
    directories::{Prepared, Visit},
    intent::Intent,
    interrupted_exit, io, output, owner, prepare,
    state::{self, Admission},
    status::{LifecycleReport, Status},
    submit::Start,
};
use crate::{
    activity::Lifecycle,
    authored::timings::{Destination, Timeline, Timings},
    inputs::absent,
    native::{
        setup::consent::{self, Answer},
        share,
    },
};
use std::process::ExitCode;
use std::time::Instant;

const SHARE: &str = "Native foreground up requires HACK_NATIVE_SHARED_SOURCE=1 or sharedSource in the native machine settings to share this exact project, including ignored files. Grant that share and run the command again.";

const UNSAFE_GRANT: &str = "The checkout or machine settings changed or are unsafe. Could not confirm a source grant. Nothing was started.";

struct Active {
    status: Status,
    local: Option<owner::Monitor>,
    https: Option<u16>,
}
enum Outcome {
    Pool,
    NoPreviousRun,
    HookFailed(crate::compose::HookFailure),
    Running(Box<Active>),
    Stopped(state::Stopped),
}

struct Request<'a> {
    cmd: &'a Invocation,
    exe: &'a Path,
    client: &'a Client<'a>,
    definition: &'a Definition,
    activity: &'a Intent,
    local: Option<&'a super::directories::Plan>,
    initial: Option<&'a crate::config::GraphPlan>,
    build: Option<&'a prepare::BuildPlan>,
}

impl Start<'_> {
    fn remember_compose_up(
        &self,
        root: &Path,
        cmd: &Invocation,
        store: &Store,
        compose: &super::Compose,
    ) -> Option<()> {
        if store.authored() || store.run()?.direct.phase != super::Phase::Running {
            return None;
        }
        let project = self.client.project;
        let source = self.review.input.compose()?;
        // Use the same settings as an in-project list. A different document
        // after launch must not introduce a project under the old name.
        crate::project::registration::ready_up(
            root,
            cmd,
            project,
            &compose.settings,
            self.client.signal,
            || {
                self.lock.check()?;
                self.client.check(store)?;
                (super::input::document(project)?.0 == source.original
                    && super::Compose::settings(project, project.origin(cmd))? == compose.settings)
                    .then_some(())
            },
        )
    }

    #[cfg(direct_authored)]
    pub(super) fn remember_authored_up(
        &self,
        root: &Path,
        cmd: &Invocation,
        store: &Store,
        doc: &serde_json::Value,
    ) -> Option<()> {
        if !store.authored() || store.run()?.direct.phase != crate::saved::direct::Phase::Running {
            return None;
        }
        crate::project::registration::authored_up(
            root,
            cmd,
            self.client.project,
            doc,
            self.client.signal,
            || {
                self.lock.check()?;
                self.client.check(store)
            },
        )
    }
}

impl Request<'_> {
    fn execute(&self, store: &mut Store, time: &mut Timings) -> Option<Outcome> {
        let client = self.client;
        let cmd = self.cmd;
        if crate::saved::direct::hooks::Journal::interrupted(store)? {
            return Some(Outcome::HookFailed(
                crate::compose::HookFailure::Interrupted,
            ));
        }
        if cmd.path == "down" {
            self.activity.publish(cmd, client, self.definition)?;
            let hooks = match (store.run()?, self.definition.legacy()) {
                (run, Some(compose))
                    if matches!(
                        run.direct.phase,
                        crate::saved::direct::Phase::Running
                            | crate::saved::direct::Phase::Starting
                            | crate::saved::direct::Phase::Idle
                    ) =>
                {
                    crate::compose::NativeHooks::for_stop(
                        client.project,
                        &crate::native::selected_cli_home()?,
                        compose,
                        client.branch,
                        run,
                        client.signal,
                        cmd.flag("json"),
                    )?
                }
                #[cfg(direct_authored)]
                (run, None)
                    if store.authored()
                        && run.direct.phase == crate::saved::direct::Phase::Running
                        && crate::saved::direct::hooks::Journal::load(store)?
                            .step()
                            .is_some() =>
                {
                    super::authored::stop_hooks(client, run, None)?
                }
                #[cfg(direct_authored)]
                (run, None) if store.authored() && run.host_processes.is_some() => {
                    crate::compose::NativeHooks::recover_processes(
                        client.project,
                        client.branch,
                        self.definition.name(),
                        run,
                    )?
                }
                _ => crate::compose::NativeHooks::default(),
            };
            return Some(
                match time.observe("runtime.request", || state::down(client, store, &hooks))? {
                    Ok(stopped) => Outcome::Stopped(stopped),
                    Err(error) => Outcome::HookFailed(error),
                },
            );
        }
        #[cfg(direct_authored)]
        let started = Instant::now();
        let mut lock = store.acquire_for(client.signal)?;
        let candidate = client.candidate()?;
        let home = crate::native::selected_cli_home()?;
        let launch = prepare::launch(
            cmd,
            client,
            self.definition.name(),
            self.definition.config(),
            &home,
            store.run(),
            &candidate,
        )?;
        let mut review = time.observe("runtime.request", || launch.review(client))?;
        if let Some(source) = review.input.compose_mut() {
            source.local.bind(self.local?)?;
        }
        if let Some(build) = self.build {
            build.check(&review)?;
        }
        if let Some(first) = self.initial {
            first.check(client.signal)?;
        }
        if let Some(known) = store.run()
            && (review.profiles != known.profiles || review.input.name != known.effective_env_name)
        {
            return None;
        }
        let detached = cmd.flag("detach")
            || cmd.flag("json")
            || (cmd.path == "restart" && self.initial.is_none());
        if !self.activity.admitted() {
            return None;
        }
        let hooks = if store
            .run()
            .is_some_and(|run| run.direct.phase == crate::saved::direct::Phase::Running)
        {
            // An in-place restart never replays startup hooks.
            crate::compose::NativeHooks::default()
        } else {
            match self.definition {
                Definition::Legacy(compose) => crate::compose::NativeHooks::prepare(
                    client.project,
                    &home,
                    compose,
                    client.branch,
                    review.input.name.clone(),
                    client.signal,
                    detached,
                )?,
                #[cfg(direct_authored)]
                Definition::Authored { .. } => {
                    let end =
                        started.checked_add(std::time::Duration::from_millis(launch.timeout_ms))?;
                    super::authored::start_hooks(client, &review, end)?
                }
            }
        };
        if !hooks.is_empty() {
            lock.uncover()?;
        }
        let change = Start {
            launch: &launch,
            client,
            review: &review,
            lock: &lock,
        };
        let prepared = change.prepare_directories(store, detached)?;
        let review = match &prepared {
            Prepared::Pool => return Some(Outcome::Pool),
            Prepared::Created(next) => next.as_ref(),
            Prepared::Original => &review,
        };
        let change = Start { review, ..change };
        let mut visit = Visit::Start;
        let result = match change.bind_after(store, detached, || {
            self.activity.publish(cmd, client, self.definition)
        })? {
            // A changed checkout has already been acted on. A second
            // eligibility check cannot transfer it to another engine.
            Admission::Pool if matches!(prepared, Prepared::Created(_)) => return None,
            Admission::Pool => Outcome::Pool,
            Admission::Resume(run) => {
                visit = if cmd.path == "restart" {
                    Visit::Restart
                } else {
                    Visit::Running
                };
                let mut start = || {
                    time.observe("runtime.request", || {
                        change.start(store, &run, cmd.path == "restart")
                    })
                };
                let status = match change.routes()? {
                    Some(routes) => routes.resume(
                        &client.project.root,
                        &candidate,
                        &run,
                        || client.check(store).is_some() && lock.check().is_some(),
                        start,
                    )?,
                    None => start()?,
                };
                if cmd.path == "restart" {
                    let _ = super::environment::record(store, &lock, &run, &review.input);
                }
                Outcome::Running(Box::new(Active {
                    status,
                    local: None,
                    https: review.https,
                }))
            }
            Admission::Fresh(run) => {
                let (status, local) = match time.observe("runtime.request", || {
                    owner::launch(self.exe, &change, store, &run, hooks)
                })? {
                    Ok(active) => active,
                    Err(error) => {
                        lock.release()?;
                        return Some(Outcome::HookFailed(error));
                    }
                };
                if let Some(live) = store.run() {
                    let _ = super::environment::record(store, &lock, live, &review.input);
                }
                Outcome::Running(Box::new(Active {
                    status,
                    local,
                    https: review.https,
                }))
            }
        };
        if matches!(result, Outcome::Running(_))
            && cmd.path == "up"
            && let Some(root) = crate::project::registration::home()
        {
            let _ = match self.definition {
                Definition::Legacy(compose) => {
                    change.remember_compose_up(&root, cmd, store, compose)
                }
                #[cfg(direct_authored)]
                Definition::Authored { doc, .. } => {
                    change.remember_authored_up(&root, cmd, store, doc)
                }
            };
        }
        if matches!(result, Outcome::Running(_))
            && let Some(source) = review.input.compose()
            && let Some(notice) =
                source
                    .local
                    .remember(client.project, client.branch, visit, || {
                        lock.check()?;
                        client.check(store)
                    })
            && let Ok(writer) = output::stream::Writer::open(io::stderr(), client.signal)
        {
            let _ = writer.write(format!("{notice}\n").into_bytes());
        }
        lock.release()?;
        Some(result)
    }
}

pub(super) fn run(
    cmd: &Invocation,
    exe: &Path,
    client: &Client<'_>,
    since: Instant,
    dashboard: Option<&str>,
    initial_restart: Option<crate::saved::EmptyStore>,
) -> Option<io::Result<ExitCode>> {
    let project = client.project;
    let home = client.home;
    let branch = client.branch;
    let definition = Definition::read(cmd, project)?;
    let stop = cmd.path == "down";
    let restart = cmd.path == "restart";
    if definition.legacy().is_some()
        && crate::saved::direct::settle(project, branch)
        && !cmd.flag("json")
    {
        output::diagnostic(super::SETTLED);
    }
    let mut existing = Store::open(project, home, branch, false);
    if dashboard.is_some() {
        existing.as_ref()?.dashboard_matches(dashboard)?;
    }
    if existing.is_none() && !absent(&project.dir.join(definition.runs())) {
        // Existing pool mappings and older layouts retain their own reader.
        return None;
    }
    let vacant = existing.as_ref().and_then(Store::run).is_none();
    if let Some(empty) = &initial_restart {
        empty.check()?;
    } else if restart && vacant && definition.legacy().is_none() {
        return None;
    }
    if !stop && let Some(refusal) = definition.reject_host_inputs(project, cmd) {
        return Some(refusal);
    }
    // Resolve source mounts before preparing a home. Stop uses the saved
    // workload even when a source directory has since disappeared.
    let local = (!stop).then(|| definition.local_plan(project));
    let local = match local {
        Some(Some(plan)) => Some(plan),
        Some(None) if !vacant => return Some(super::closed(cmd, super::REFUSED)),
        Some(None) => return None,
        None => None,
    };
    let build = if !stop && definition.legacy().is_some() {
        match prepare::BuildPlan::inspect(cmd, client, existing.as_ref().and_then(Store::run)) {
            Some(plan) => plan,
            None if !vacant => return Some(super::closed(cmd, super::REFUSED)),
            None => return None,
        }
    } else {
        None
    };
    if !stop {
        if let Err(message) = crate::native::boot::PoolBoot::read() {
            return Some(output::failure(
                cmd.flag("json"),
                "E_CONFIG_INVALID",
                message,
            ));
        }
        prepare::helpers(client.binary)?;
        let running = existing
            .as_ref()
            .and_then(Store::run)
            .is_some_and(|run| run.direct.phase == crate::saved::direct::Phase::Running);
        if !running
            && let Some(reason) =
                super::host::platform_refusal(cmd, client, existing.as_ref().and_then(Store::run))
        {
            return Some(super::host::refuse(cmd, &reason));
        }
        if cmd.path == "up"
            && !running
            && let Some(reason) = super::host::boot_refusal()
        {
            return Some(super::host::refuse(cmd, &reason));
        }
        if definition.fresh(client, build.as_ref()).is_none() {
            return (!vacant).then(|| super::closed(cmd, super::REFUSED));
        }
        if let Err(source) = prepare::timeout(definition.config()) {
            return Some(output::failure(
                cmd.flag("json"),
                "E_CONFIG_INVALID",
                &format!("{source} must be a whole number of seconds from 60 to 600."),
            ));
        }
        if !share::direct(&project.root, definition.name(), home)? {
            let current = || {
                (client.validate)().is_some()
                    && Definition::read(cmd, project)
                        .is_some_and(|latest| latest.name() == definition.name())
            };
            // The dashboard owns its terminal and reports the refusal itself.
            let answer = dashboard.is_none().then(|| {
                consent::at_start(cmd, project, definition.name(), client.signal, &current)
            });
            match answer.flatten() {
                // Read every input again. The prompt can stay open for a long
                // time. The settings now exist, so this cannot ask twice.
                Some(Ok(Answer::Granted)) => {
                    return run(cmd, exe, client, Instant::now(), None, None);
                }
                Some(Ok(Answer::Unsafe)) => {
                    return Some(output::closed(false, UNSAFE_GRANT));
                }
                Some(Err(code)) => return Some(Ok(code)),
                Some(Ok(Answer::Declined | Answer::Kept)) | None => (),
            }
            let message = if definition.legacy().is_some() {
                crate::native::machine::share_guidance(definition.name(), &cmd.path)?
            } else {
                SHARE.to_owned()
            };
            return Some(output::failure(cmd.flag("json"), "E_PERMISSION", &message));
        }
    }
    let mut time = Timings::start()?;
    let destination =
        Destination::prepare(cmd.value("timings-file"), Timeline::lifecycle(cmd), home)?;
    let activity = time.observe("cli.autostart", || Lifecycle::select(cmd, project))?;
    let activity = match Intent::select(activity, cmd, client, &definition)? {
        Ok(selected) => selected,
        Err(error) => return Some(error),
    };
    let validate = || {
        client.pin.check(client.binary)?;
        (client.validate)()?;
        if !activity.admitted() {
            return None;
        }
        if let Some(plan) = &local {
            plan.current(project)?;
            if &definition.local_plan(project)? != plan {
                return None;
            }
            definition.fresh(client, build.as_ref())?;
            if !share::direct(&project.root, definition.name(), home)? {
                return None;
            }
        }
        Some(())
    };
    let client = Client {
        project,
        branch,
        home,
        binary: client.binary,
        pin: super::RuntimeFile::open(client.binary)?,
        signal: client.signal,
        validate: &validate,
        authority: client.authority,
    };
    // A first installation has no candidate home yet. Pin the authored files,
    // selectors and managed layers without requiring or creating that home.
    let initial = if !stop
        && definition.legacy().is_none()
        && existing.as_ref().and_then(Store::run).is_none()
    {
        let selectors = prepare::selectors(cmd)?;
        let graph = crate::config::GraphPlan::for_start(
            project,
            branch,
            selectors.profiles.as_deref().unwrap_or_default(),
            selectors.overlay,
            client.signal,
        )?;
        if (graph.route.is_some()
            && prepare::https_for(project, home, definition.name())?.is_none())
            || graph.external_issue().is_some()
            || graph.plan.name != definition.name()
            || super::input::build::authored_policy(&graph).is_none()
        {
            return None;
        }
        Some(graph)
    } else {
        None
    };
    let outcome = (|| {
        // A Compose-format restart can only address a retained run. Observe
        // the same empty slot as ps and down, including the second check for
        // a late owner or an interrupted operation. Never set up a new home.
        if restart && vacant && initial_restart.is_none() {
            return state::vacant(&client, existing.as_ref(), |_| Some(Outcome::NoPreviousRun));
        }
        if stop && vacant {
            return state::vacant(&client, existing.as_ref(), |_| {
                activity.publish(cmd, &client, &definition)?;
                Some(Outcome::Stopped(state::Stopped::default()))
            });
        }
        if let Some(empty) = &initial_restart {
            initial.as_ref()?.check(client.signal)?;
            empty.check()?;
        }
        if !stop && (!restart || initial_restart.is_some()) {
            time.observe("runtime.request", || prepare::home(&client))?;
        }
        // Preparing a previously absent home invalidates its absence proof.
        // Reject a late owner before opening a new branch slot. In particular,
        // never turn a first start into a restart of a different command's VM.
        #[cfg(direct_authored)]
        if initial_restart.is_some()
            && !matches!(
                super::authored::select(cmd, &client, definition.config())?,
                super::authored::Decision::InitialRestart(_)
            )
        {
            return None;
        }
        if existing.is_none() {
            existing = Some(Store::open(project, home, branch, true)?);
        }
        if initial_restart.is_some() {
            existing.as_ref()?.vacant()?;
        }
        Request {
            cmd,
            exe,
            client: &client,
            definition: &definition,
            activity: &activity,
            local: local.as_ref(),
            initial: initial.as_ref(),
            build: build.as_ref(),
        }
        .execute(existing.as_mut()?, &mut time)
    })();
    if matches!(outcome, Some(Outcome::Pool)) {
        return None;
    }
    let published = destination.publish(
        time.complete(outcome.is_none() || matches!(outcome, Some(Outcome::HookFailed(_))))
            .unwrap_or_default(),
        client.signal,
    );
    let report = LifecycleReport {
        cmd,
        project: definition.name(),
        initial_restart: initial_restart.is_some(),
        branch,
        since,
        signal: client.signal,
    };
    let result = match outcome {
        Some(Outcome::Running(active)) => {
            let Active {
                status,
                local,
                https,
            } = *active;
            let printed = report.ready(&status, &published, https);
            if let Some(owner) = local {
                let Some(store) = existing.as_mut() else {
                    unreachable!()
                };
                if owner::serve(&client, store, owner).is_none() {
                    output::closed(cmd.flag("json"), super::REFUSED)
                } else {
                    printed
                }
            } else {
                printed
            }
        }
        Some(Outcome::Stopped(stopped)) => report.stopped(&stopped, &published),
        Some(Outcome::NoPreviousRun) if interrupted_exit(client.signal).is_none() => {
            const MESSAGE: &str =
                "Native restart has no existing run; use hack up for initial startup.";
            if cmd.flag("json") {
                output::failure(true, "E_STARTUP_INCOMPLETE", MESSAGE)
            } else {
                output::closed(false, MESSAGE)
            }
        }
        Some(Outcome::HookFailed(error)) if interrupted_exit(client.signal).is_none() => {
            error.show(cmd.flag("json"))
        }
        None | Some(Outcome::HookFailed(_) | Outcome::NoPreviousRun)
            if interrupted_exit(client.signal).is_some() =>
        {
            let message = if stop {
                "Project shutdown interrupted."
            } else if restart {
                "Project restart interrupted."
            } else {
                "Project startup interrupted."
            };
            if cmd.flag("json") {
                output::failure(true, "E_CANCELLED", message)
            } else {
                output::diagnostic(message);
                Ok(ExitCode::FAILURE)
            }
        }
        _ => output::closed(cmd.flag("json"), super::refusal(existing.as_ref(), stop)),
    };
    let result = interrupted_exit(client.signal).map_or(result, Ok);
    activity.finish(&result, cmd);
    Some(result)
}

#[cfg(test)]
mod inventory_test;
