//! Starts take a writer once. Every refusal after admission is
//! terminal, including a failed child or a changed file after it exits.
mod attach;
mod build;
mod oneoff;
pub(super) mod render;
use super::{
    Client, Engine, Error, Result, compose, hooks,
    inventory::{self, Inspection, Observation, Purpose},
    readiness, routes, stop,
};
use crate::{
    cli::Invocation,
    config::{self, GraphError, GraphPlan},
    output::{self, stream},
    process::interrupted_exit,
    project::Project,
    saved::compose::{Generation, HookPhase, Launch, Mutation, Slot, Snapshot, State},
    settings,
};
use render::Render;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub(crate) enum Issue {
    Invalid(&'static str),
    Readiness(config::UnsupportedCheck),
    Unsupported(&'static str),
    Render(render::Refusal),
    Before,
}

pub(crate) struct Start {
    launcher: String,
    project: Project,
    slot: Slot,
    graph: GraphPlan,
    budget: Duration,
    images: Option<Duration>,
    started: Instant,
}

impl Start {
    pub(crate) fn prepare(
        cmd: &Invocation,
        project: &Project,
        signal: &AtomicUsize,
        snapshot: &Snapshot,
        launcher: String,
    ) -> Option<std::result::Result<Self, Issue>> {
        if cmd.path == "run" && (cmd.flag("json") || cmd.value("@service").is_none()) {
            return None;
        }
        if cmd.value("use").is_some() {
            return None;
        }
        match &snapshot.state {
            State::Vacant { .. } | State::MissingReceipt | State::Absent => (),
            State::Generation(g) if g.pending.is_none() || g.hook.is_some() => (),
            _ => return None,
        }
        let started = Instant::now();
        let budget = stop::timeout()?;
        let images = if cmd.path == "run" {
            None
        } else {
            Some(stop::budget(
                "HACK_COMPOSE_IMAGE_TIMEOUT_MS",
                1800,
                14_400_000,
            )?)
        };
        let branch = cmd.value("branch");
        if branch.is_some_and(|b| {
            b.len() > 63
                || !b
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        }) {
            return None;
        }
        let slot = Slot::select(&project.root, branch, signal)?;
        let graph = match Self::compile(cmd, project, &slot, signal)? {
            Ok(graph) => graph,
            Err(GraphError::Invalid(message)) => return Some(Err(Issue::Invalid(message))),
            Err(GraphError::Unsupported(message)) => return Some(Err(Issue::Unsupported(message))),
        };
        let one_off = cmd.path == "run";
        let file_run =
            one_off && (!graph.plan.configs.is_empty() || !graph.plan.secrets.is_empty());
        let routed_run = one_off && graph.plan.routes.is_some();
        let saved_route = one_off
            && matches!(&snapshot.state,State::Generation(g) if g.ingress.is_some() && !g.stopped);
        if saved_route && !file_run && !render::supported_workloads(&graph, &project.root) {
            return None;
        }
        if !file_run && !routed_run && !render::eligible(&graph, &project.root) {
            return None;
        }
        let host = graph.plan.host.as_ref();
        if graph.environment().workloads.is_empty() {
            return Some(Err(Issue::Unsupported(
                "The selected native Compose profile has no workloads to execute.",
            )));
        }
        if host.is_some_and(|h| !h.processes.is_empty()) {
            return Some(Err(Issue::Unsupported(hooks::UNSUPPORTED)));
        }
        if let Some(issue) = config::unsupported_checks(&graph.plan).next() {
            return Some(Err(Issue::Readiness(issue)));
        }
        if let Some(issue) = render::refusal(&graph) {
            return Some(Err(Issue::Render(issue)));
        }
        if file_run {
            return Some(Err(Issue::Unsupported(
                "Native Compose one-off run with file material is not qualified. Use up or restart; no hook or engine operation ran. Values omitted.",
            )));
        }
        if let Some(h) = host
            && [&h.up.before, &h.up.after, &h.down.before, &h.down.after]
                .into_iter()
                .any(|phase| !hooks::supported(&graph, phase))
        {
            return Some(Err(Issue::Unsupported(hooks::UNSUPPORTED)));
        }
        let hooks = host.is_some_and(|h| {
            [&h.up, &h.down]
                .iter()
                .any(|phase| !phase.before.is_empty() || !phase.after.is_empty())
        });
        if cmd.path == "run" && hooks {
            return Some(Err(Issue::Unsupported(
                "Native Compose run with authored host hooks is not supported in this slice. No hook or engine operation ran. Values omitted.",
            )));
        }
        if routed_run && !saved_route {
            // Publishing a new route is never an effect of a one-off.
            let reason = if render::custom_network(&graph, cmd.value("@service")?) {
                Error::CustomNetwork.diagnostics().1
            } else {
                "Routed native Compose run requires an already-ready saved instance. Run up first; no hook or engine operation ran."
            };
            return Some(Err(Issue::Unsupported(reason)));
        }
        if matches!(&snapshot.state, State::Vacant { before: true, .. })
            || matches!(&snapshot.state,State::Generation(g) if g.hook.is_some())
        {
            return Some(Err(Issue::Before));
        }
        Some(Ok(Self {
            launcher,
            project: project.clone(),
            slot,
            graph,
            budget,
            images,
            started,
        }))
    }
    fn compile(
        cmd: &Invocation,
        project: &Project,
        slot: &Slot,
        signal: &AtomicUsize,
    ) -> Option<std::result::Result<GraphPlan, GraphError>> {
        let branch = cmd.value("branch");
        let overlay = match cmd.value("env") {
            Some(s) => Some(config::overlay(s)?),
            None => None,
        };
        let profiles: Vec<_> = cmd
            .value("profile")
            .unwrap_or_default()
            .split(',')
            .map(settings::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let runtime = crate::compose::run::metadata::authored(branch, &slot.name);
        GraphPlan::for_compose(project, &profiles, overlay, signal, &runtime)
    }
    fn resolve_values(&mut self, signal: &AtomicUsize) -> Result<()> {
        self.graph.check(signal).ok_or(Error::State)?;
        if let Some(message) = self.graph.external_issue() {
            return Err(Error::Source(message.to_owned()));
        }
        if self.graph.open_managed(signal).is_none() {
            self.graph.check(signal).ok_or(Error::State)?;
            return Err(Error::Inputs(
                "E_COMPOSE_FAILED",
                "Native Compose operation failed; saved ownership and persistent data are retained. Values omitted.",
            ));
        }
        Ok(())
    }

    fn before(
        &mut self,
        cmd: &Invocation,
        writer: &mut Mutation<'_>,
        signal: &AtomicUsize,
        admitted: &dyn Fn() -> bool,
    ) -> Result<()> {
        let Some(host) = self
            .graph
            .plan
            .host
            .as_ref()
            .filter(|h| !h.up.before.is_empty())
        else {
            return Ok(());
        };
        let commands =
            hooks::prepare(&self.graph, self.slot.root(), &host.up.before).ok_or(Error::State)?;
        let snapshot = writer.inspect().ok_or(Error::State)?;
        let client = Client {
            cwd: self.slot.root(),
            globals: &BTreeMap::new(),
            signal,
        };
        let mut engine = match &snapshot.state {
            State::Generation(g) => Some(Engine::bind(&client, g)?),
            State::Vacant { before: false, .. } => None,
            _ => return Err(Error::State),
        };
        let verify = || {
            admitted().then_some(())?;
            self.slot.check(signal)?;
            self.graph.check(signal)
        };
        let intent = writer
            .begin_hook(HookPhase::Before, verify)
            .ok_or(Error::State)?;
        verify().ok_or(Error::State)?;
        let outcome = hooks::execute(
            commands,
            cmd.flag("json"),
            Instant::now() + self.budget,
            signal,
            || admitted() && self.slot.check(signal).is_some() && writer.check().is_some(),
        );
        if !matches!(outcome, Err(hooks::Failure::Uncertain)) {
            writer.finish_hook(&intent).ok_or(Error::State)?;
        }
        outcome.map_err(Error::Hook)?;
        if let Some(engine) = engine.as_mut() {
            engine.confirm()?;
        }
        // Before hooks can produce new environment inputs. Resolve them
        // again, without authorizing a second invocation or a new project.
        let changed = || Error::Hook(hooks::Failure::Changed);
        // Recompilation is terminal after a hook. Preserve the same validator
        // refusal without handing an already executed command to another CLI.
        let next = match Self::compile(cmd, &self.project, &self.slot, signal) {
            Some(Ok(plan)) => plan,
            Some(Err(GraphError::Invalid(message))) => {
                return Err(Error::Inputs("E_CONFIG_INVALID", message));
            }
            Some(Err(GraphError::Unsupported(message))) => {
                return Err(Error::Inputs("E_NATIVE_PROJECT_UNSUPPORTED", message));
            }
            None => {
                use crate::inputs::Format;
                return Err(match config::legacy::inspect_root(&self.project.root) {
                    Some(Format::Conflict) => {
                        Error::Inputs("E_NATIVE_PROJECT_CONFLICT", crate::inputs::CONFLICT)
                    }
                    Some(Format::Legacy) => {
                        Error::Inputs("E_NATIVE_PROJECT_UNSUPPORTED", config::legacy::UNSUPPORTED)
                    }
                    Some(Format::Native) => {
                        config::command_diagnostics(cmd, &self.project, &self.launcher, signal)
                            .map(|(message, detail)| Error::Diagnostics(message, detail))
                            .unwrap_or_else(changed)
                    }
                    None => changed(),
                });
            }
        };
        let identity = |g: &GraphPlan| {
            let plan = &g.plan;
            json!([
                plan.name,
                plan.source,
                plan.worktree,
                plan.selected_profiles,
                plan.host
            ])
        };
        if identity(&next) != identity(&self.graph)
            || next.environment().workloads.is_empty()
            || !render::eligible(&next, &self.project.root)
            || config::unsupported_checks(&next.plan).next().is_some()
            || !admitted()
        {
            return Err(changed());
        }
        if let Some(issue) = render::refusal(&next) {
            return Err(Error::Render(issue));
        }
        self.graph = next;
        Ok(())
    }

    pub(crate) fn execute(
        mut self,
        cmd: &Invocation,
        snapshot: &Snapshot,
        signal: &AtomicUsize,
        admitted: impl Fn() -> bool,
    ) -> (io::Result<ExitCode>, Option<&'static str>) {
        let mut wait = readiness::Wait::default();
        let result = (|| {
            if !admitted() {
                return Err(Error::State);
            }
            if cmd.path == "run"
                && cmd
                    .value("@service")
                    .is_some_and(|s| render::custom_network(&self.graph, s))
            {
                return Err(Error::CustomNetwork);
            }
            if cmd.path != "run"
                && let State::Generation(previous) = &snapshot.state
                && !previous.stopped
            {
                let planned =
                    render::selected_bridges(&self.graph, &self.slot.name).ok_or(Error::State)?;
                let policies: BTreeMap<_, _> = planned
                    .into_values()
                    .map(|(key, policy)| (key, policy.unwrap_or_default()))
                    .collect();
                if previous
                    .networks
                    .iter()
                    .any(|(key, policy)| policies.get(key) != Some(policy))
                {
                    return Err(Error::NetworkTransition);
                }
            }
            let mut writer = self.slot.acquire(snapshot, signal).ok_or(Error::State)?;
            let operation = self
                .launch(cmd, &mut writer, signal, &admitted, &mut wait)
                .and_then(|code| {
                    let committed = if cmd.path != "run" && !cmd.flag("json") {
                        Some(writer.inspect().ok_or(Error::State)?)
                    } else {
                        None
                    };
                    Ok((code, committed))
                });
            writer.release().ok_or(Error::State)?;
            operation
        })();
        wait.report(signal);
        if cmd.path == "up"
            && !cmd.flag("detach")
            && let Ok((_, Some(committed))) = &result
        {
            return self.attach(cmd, committed, signal);
        }
        if let Some(code) = interrupted_exit(signal) {
            return (Ok(code), Some("E_COMPOSE_FAILED"));
        }
        match result {
            Ok((code, _)) if cmd.path == "run" => (Ok(ExitCode::from(code)), None),
            Ok((_, committed)) => (self.report(cmd, committed.as_ref(), signal), None),
            Err(error) => (error.show(cmd, signal), Some(error.diagnostics().0)),
        }
    }

    fn launch(
        &mut self,
        cmd: &Invocation,
        writer: &mut Mutation,
        signal: &AtomicUsize,
        admitted: &dyn Fn() -> bool,
        wait: &mut readiness::Wait,
    ) -> Result<u8> {
        if cmd.path == "run"
            && !self
                .graph
                .environment()
                .workloads
                .contains_key(cmd.value("@service").ok_or(Error::Service)?)
        {
            return Err(Error::Service);
        }
        if self
            .graph
            .plan
            .host
            .as_ref()
            .is_some_and(|h| !h.up.before.is_empty())
        {
            self.resolve_values(signal)?;
            self.before(cmd, writer, signal, admitted)?;
        }
        if !admitted() || self.slot.check(signal).is_none() {
            return Err(Error::State);
        }
        let snapshot = writer.inspect().ok_or(Error::State)?;
        let expected = match &snapshot.state {
            State::Generation(g) => g.requires_engine().then_some(g.as_ref()),
            State::Vacant { before: false, .. } => None,
            _ => return Err(Error::State),
        };
        let root = self.slot.root().to_owned();
        let client = Client {
            cwd: &root,
            globals: &BTreeMap::new(),
            signal,
        };
        let mut probe = Engine::probe(&client, writer.owner().ok_or(Error::State)?, expected)?;
        if !admitted() || self.slot.check(signal).is_none() || writer.check().is_none() {
            return Err(Error::State);
        }
        self.resolve_values(signal)?;
        let current = || {
            admitted().then_some(())?;
            self.slot.check(signal)?;
            self.graph.check(signal)
        };
        let mut transition = if cmd.path == "run" {
            None
        } else {
            routes::Transition::acquire(
                &mut probe,
                writer,
                &self.slot.name,
                expected.and_then(|g| g.ingress.as_ref()),
                self.graph
                    .compose_routing
                    .as_deref()
                    .filter(|_| self.graph.plan.routes.is_some()),
                Instant::now() + self.budget,
            )?
        };
        let proposal = writer
            .propose(
                Launch {
                    operation: &cmd.path,
                    service: cmd.value("@service"),
                    revision: self.graph.compose_revision.as_deref().ok_or(Error::State)?,
                    profiles: &self.graph.plan.selected_profiles,
                    reserved: transition.as_ref().map(|t| t.generation.as_str()),
                },
                |owner, generation| {
                    Render {
                        plan: &self.graph,
                        explicit_overlay: match cmd.value("env") {
                            Some(name) => Some(config::overlay(name)?),
                            None => None,
                        },
                        root: self.slot.root(),
                        name: &self.slot.name,
                        owner,
                        generation,
                    }
                    .document(transition.as_ref().map(routes::Transition::metadata))
                },
                current,
            )
            .ok_or(Error::State)?
            .map_err(|_| Error::DifferentInputs)?;
        self.graph.forget_values();
        let g = &proposal.generation;
        inventory::policies(g, false)?;
        let mut engine = probe.attach(g)?;
        let current = |engine: &Engine| {
            admitted().then_some(())?;
            self.slot.check(signal)?;
            self.graph.check(signal)?;
            engine.check().ok()
        };
        let until = || {
            Instant::now()
                + self
                    .budget
                    .clamp(Duration::from_secs(15), Duration::from_secs(60))
        };
        let inspect = |writer: &Mutation,
                       engine: &Engine,
                       end: Instant,
                       retrying: &BTreeSet<String>,
                       read: Option<readiness::Read>|
         -> Result<Inspection> {
            writer.check().ok_or(Error::State)?;
            current(engine).ok_or(Error::State)?;
            let state = inventory::read_pair(engine, Purpose::Strict, end, retrying, read);
            if state.is_ok() || matches!(state, Err(Error::ReadTimeout(_))) {
                current(engine).ok_or(Error::State)?;
                writer.check().ok_or(Error::State)?;
            }
            state.map_err(Error::effect)
        };
        let check = |writer: &Mutation, engine: &Engine, end: Instant| -> Result<Observation> {
            inspect(writer, engine, end, &BTreeSet::new(), None)?
                .settled()
                .map_err(Error::effect)
        };
        let first = check(writer, &engine, until())?;
        let mut routed = if g.projection_id.is_some() {
            let mut saved = routes::Saved::bind(g, &engine, &first)?;
            let service = cmd.value("@service").ok_or(Error::Service)?;
            self.route_ready(&engine, service, &first)?;
            saved.verify(&mut engine, self.budget)?;
            Some(saved)
        } else {
            None
        };
        engine.confirm()?;
        if let Some(transition) = &transition {
            transition.before(&mut engine, until())?;
        }
        writer
            .begin_start(&proposal, engine.binding(), || current(&engine))
            .ok_or(Error::State)?;
        check(writer, &engine, until())?;
        engine.confirm()?;
        if g.has_builds {
            build::prepare(&self.graph, cmd, &mut engine, self.images, |e, end| {
                let probe = until();
                let observed = check(writer, e, end.map_or(probe, |d| d.min(probe)))?;
                if let Some(transition) = &transition {
                    transition.before(e, end.map_or(probe, |d| d.min(probe)))?;
                }
                if let Some(saved) = &mut routed {
                    saved.unchanged(&observed)?;
                    self.route_ready(e, cmd.value("@service").ok_or(Error::Service)?, &observed)?;
                    saved.verify(e, self.budget)?;
                    writer.check().ok_or(Error::State)?;
                    current(e).ok_or(Error::State)?;
                }
                Ok(())
            })
            .map_err(build::failure)?;
        }
        if cmd.path == "run" {
            let nonce = match &g.projection_id {
                Some(id) => format!("{}-run-{id}", g.name),
                None => oneoff::name(&g.name)?,
            };
            let observed = check(writer, &engine, until())?;
            if observed.containers.iter().any(|row| row.oneoff) {
                return Err(Error::Ownership);
            }
            engine.confirm()?;
            let code = self.run_once(
                cmd,
                &mut engine,
                &nonce,
                routed.as_mut(),
                |e| check(writer, e, until()),
                |e| {
                    writer.check().ok_or(Error::State)?;
                    current(e).ok_or(Error::State)
                },
            )?;
            writer
                .started(&proposal, || current(&engine))
                .ok_or_else(|| after_start(Error::State))?;
            return Ok(code);
        }
        let deadline = Instant::now() + self.budget;
        let mut child = compose(&engine, cmd)?;
        check(writer, &engine, deadline)?;
        if let Some(transition) = &mut transition {
            transition.arm(&mut engine, deadline)?;
            check(writer, &engine, deadline)?;
        }
        engine.confirm_until(deadline)?;
        writer.check().ok_or(Error::State)?;
        current(&engine).ok_or(Error::State)?;
        if !stop::child_once(&mut child, cmd.flag("json"), deadline, signal).unwrap_or(false) {
            return Err(Error::Startup);
        }
        let retrying = self.retrying_services(g);
        let mut transient = false;
        loop {
            if Instant::now() >= deadline {
                // Recheck a torn read once for diagnosis only. A container
                // still in restart backoff remains unready.
                if transient
                    && matches!(
                        inspect(writer, &engine, until(), &retrying, None).map_err(after_start)?,
                        Inspection::Transient
                    )
                {
                    return Err(after_start(Error::EffectOwnership));
                }
                return Err(Error::Startup);
            }
            let observed = wait
                .acquire(deadline, |read| {
                    inspect(writer, &engine, deadline, &retrying, Some(read))
                })
                .map_err(after_start)?;
            transient = matches!(observed, Inspection::Transient);
            if let Inspection::Settled(state) = observed
                && self.ready(g, &state)?
                && Instant::now() < deadline
            {
                break;
            }
            std::thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        engine.confirm().map_err(after_start)?;
        if !self.ready(g, &check(writer, &engine, until()).map_err(after_start)?)? {
            return Err(Error::Startup);
        }
        engine.confirm().map_err(after_start)?;
        if let Some(transition) = &transition {
            transition
                .ready(&mut engine, deadline)
                .map_err(after_start)?;
            if !self.ready(g, &check(writer, &engine, deadline).map_err(after_start)?)? {
                return Err(Error::Startup);
            }
        }
        if self
            .graph
            .plan
            .host
            .as_ref()
            .is_some_and(|host| !host.up.after.is_empty())
        {
            // A build can take minutes. Read the selected host values at
            // readiness and compare the revision before recording intent.
            let stale = || after_start(Error::State);
            let mut fresh = Self::compile(cmd, &self.project, &self.slot, signal)
                .and_then(std::result::Result::ok)
                .ok_or_else(stale)?;
            if fresh.compose_revision != self.graph.compose_revision
                || json!(fresh.plan.host) != json!(self.graph.plan.host)
            {
                return Err(stale());
            }
            fresh.open_managed(signal).ok_or_else(stale)?;
            let host = fresh.plan.host.as_ref().ok_or_else(stale)?;
            let commands =
                hooks::prepare(&fresh, self.slot.root(), &host.up.after).ok_or_else(stale)?;
            fresh.forget_values();
            engine.confirm().map_err(after_start)?;
            let verify = || {
                current(&engine)?;
                fresh.check(signal)
            };
            let intent = writer
                .begin_hook(HookPhase::After, verify)
                .ok_or_else(stale)?;
            verify().ok_or_else(stale)?;
            let outcome = hooks::execute(
                commands,
                cmd.flag("json"),
                Instant::now() + self.budget,
                signal,
                || {
                    admitted()
                        && self.slot.check(signal).is_some()
                        && engine.check().is_ok()
                        && writer.check().is_some()
                },
            );
            if matches!(outcome, Err(hooks::Failure::Uncertain)) {
                return Err(Error::Startup);
            }
            writer.finish_hook(&intent).ok_or_else(stale)?;
            if let Err(hooks::Failure::Exited { code, .. }) = outcome {
                return Err(Error::Hook(hooks::Failure::After(code)));
            }
            outcome.map_err(Error::Hook)?;
            verify().ok_or_else(stale)?;
            let observed = check(writer, &engine, until()).map_err(after_start)?;
            if !self.ready(g, &observed)? {
                return Err(Error::StartUncertain("effect-finalization", "unclassified"));
            }
            engine.confirm().map_err(after_start)?;
        }
        if let Some(transition) = &mut transition {
            let end = Instant::now() + self.budget;
            transition
                .complete(&mut engine, end, |e| {
                    check(writer, e, end)
                        .and_then(|obs| self.ready(g, &obs))
                        .unwrap_or(false)
                })
                .map_err(after_start)?;
        }
        writer
            .started(&proposal, || current(&engine))
            .ok_or_else(|| after_start(Error::State))
            .map(|()| 0)
    }

    fn retrying_services(&self, g: &Generation) -> BTreeSet<String> {
        use hack_config_compiler::process::Restart;
        if g.networks.len() != 1 || g.networks.get(&format!("{}_default", g.name)) != Some(&false) {
            return BTreeSet::new();
        }
        self.graph.plan.services.iter().filter(|(name, work)| {
            g.workloads.contains_key(name.as_str())
                && matches!(work.restart, Some(Restart::OnFailure { max_retries }) if max_retries != Some(0))
        }).map(|(name, _)| name.clone()).collect()
    }

    fn ready(&self, g: &Generation, observed: &Observation) -> Result<bool> {
        if observed.containers.iter().any(|c| !c.oneoff && c.previous) {
            return Ok(false);
        }
        let mut ready = true;
        for name in g.workloads.keys() {
            let mut rows = observed
                .containers
                .iter()
                .filter(|c| !c.oneoff && &c.service == name);
            let Some(c) = rows.next() else {
                ready = false;
                continue;
            };
            if rows.next().is_some() || c.name != format!("{}-{name}-1", g.name) {
                return Err(Error::Ownership);
            }
            if let Some(job) = self.graph.plan.jobs.get(name) {
                if c.status == "exited"
                    && c.exit_code != 0
                    && matches!(
                        job.restart,
                        None | Some(hack_config_compiler::process::Restart::No {})
                    )
                {
                    return Err(Error::Startup);
                }
                ready &= c.status == "exited" && c.exit_code == 0;
            } else {
                let work = self.graph.plan.services.get(name).ok_or(Error::State)?;
                ready &= c.status == "running"
                    && (work.readiness.is_none() || c.health.as_deref() == Some("healthy"));
            }
        }
        Ok(ready)
    }
    fn report(
        &self,
        cmd: &Invocation,
        snapshot: Option<&Snapshot>,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        use crate::routes::{Backend, Lookups, Ready, Route};
        if cmd.flag("json") {
            return stream::result(
                json!({"status":"ready","composeProject":self.slot.name}),
                signal,
            );
        }
        let verb = if cmd.path == "restart" {
            "restarted"
        } else {
            "up"
        };
        let elapsed = output::duration(self.started.elapsed().as_secs_f64());
        let Some(State::Generation(g)) = snapshot.map(|s| &s.state) else {
            return Error::State.show(cmd, signal);
        };
        let mut addresses = indexmap::IndexMap::<&str, Vec<&str>>::new();
        if let Some(ingress) = &g.ingress {
            for site in &ingress.sites {
                addresses
                    .entry(&site.service)
                    .or_default()
                    .extend(site.origins.iter().map(String::as_str));
            }
        }
        let mut lookups = Lookups::default();
        let mut routes = Vec::new();
        for (service, urls) in addresses {
            for url in urls {
                if let Some(status) = interrupted_exit(signal) {
                    return Ok(status);
                }
                if let Some(route) = lookups.inspect(
                    Route {
                        url,
                        service: Some(service),
                        serving: Some(true),
                        direct: None,
                        backend: Backend::Compose(None),
                    },
                    signal,
                ) {
                    routes.push(route);
                }
            }
        }
        let address = routes
            .first()
            .map_or("no address", |route| route.url.as_str());
        let warming = match routes.len() {
            0 => String::new(),
            1 => " · 1 route warming".to_owned(),
            n => format!(" · {n} routes warming"),
        };
        let details = Ready::format_lines(&routes);
        stream::line(
            io::stdout(),
            &format!("{address}  {verb} in {elapsed} · compose{warming}{details}"),
            signal,
        )
    }
}

fn after_start(error: Error) -> Error {
    match error {
        Error::State => Error::StartUncertain("effect-finalization", "private-stale"),
        Error::Changed => Error::StartUncertain("compose-readiness", "engine-changed"),
        Error::ProbeTimeout => Error::Startup,
        _ => error,
    }
}
