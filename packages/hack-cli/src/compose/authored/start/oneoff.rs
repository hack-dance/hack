//! A run is complete only after observing and removing exactly the
//! one-off container which produced the child's exit status. Never infer
//! success from an absent container or remove it by a reusable name.
use super::{Engine, Error, Observation, Result, Start, routes, stop};
use crate::{
    cli::Invocation,
    process::{Inherited, interrupted_exit},
    terminal::Restore,
};
use hack_config_compiler::model::{Dependency, ServiceCondition};
use std::time::{Duration, Instant};

pub(super) fn name(project: &str) -> Result<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| Error::State)?;
    Ok(format!("{project}-run-{:x}", hack_runtime_core::Hex(nonce)))
}

fn boundary(stage: &'static str) -> impl Fn(Error) -> Error {
    move |error| match error {
        Error::Ownership | Error::EffectOwnership => {
            Error::StartUncertain(stage, "resource-ownership")
        }
        Error::Probe => Error::StartUncertain(stage, "probe-unclassified"),
        Error::ProbeTimeout => Error::StartUncertain(stage, "probe-timeout"),
        Error::Budget => Error::StartUncertain(stage, "probe-budget"),
        Error::State => Error::StartUncertain(stage, "private-stale"),
        Error::Changed => Error::StartUncertain(stage, "engine-changed"),
        other => other,
    }
}

impl Start {
    pub(super) fn run_once(
        &self,
        cmd: &Invocation,
        engine: &mut Engine,
        nonce: &str,
        mut routed: Option<&mut routes::Saved<'_>>,
        observe: impl Fn(&Engine) -> Result<Observation>,
        check: impl Fn(&Engine) -> Result<()>,
    ) -> Result<u8> {
        let service = cmd.value("@service").ok_or(Error::Service)?;
        let signal = engine.client.signal;
        let mut child = super::super::compose_command(engine, cmd, Some(nonce))?;
        if let Some(saved) = routed.as_mut() {
            saved.verify(engine, self.budget)?;
            let prior = observe(engine)?;
            saved.unchanged(&prior)?;
            self.route_ready(engine, service, &prior)?;
            engine.confirm()?;
        }
        let events = Inherited::listen().map_err(|_| Error::State)?;
        let terminal = Restore::stdin().map_err(|_| Error::State)?;
        check(engine)?;
        let code = events
            .wait(child.spawn().map_err(|_| Error::Startup)?)
            .map_err(|_| Error::Startup)?;
        drop(terminal);
        if interrupted_exit(signal).is_some() {
            return Err(Error::Startup);
        }
        let completed = observe(engine).map_err(boundary("workload-execution"))?;
        engine.confirm()?;
        let mut oneoffs = completed.containers.iter().filter(|c| c.oneoff);
        let row = oneoffs.next().ok_or(Error::Startup)?;
        if oneoffs.next().is_some()
            || row.previous
            || row.name != nonce
            || row.service != service
            || row.status != "exited"
            || row.exit_code != i64::from(code)
        {
            return Err(Error::Startup);
        }
        if let Some(saved) = routed.as_ref() {
            saved.unchanged(&completed)?;
            routes::unexposed(engine, &row.id)?;
        }
        let mut remove = engine.command(&["container", "rm", &row.id])?;
        engine.confirm()?;
        check(engine)?;
        let removed = stop::child_once(
            &mut remove,
            true,
            Instant::now() + Duration::from_secs(15),
            signal,
        )
        .unwrap_or(false);
        // Match runEffect: the post-remove inventory describes the command
        // outcome. Re-establish ownership after checking the saved inputs,
        // then check it once more at the receipt commit boundary.
        let after = observe(engine).map_err(boundary("workload-execution"))?;
        let owned = observe(engine).map_err(boundary("guard-ownership"))?;
        engine.confirm().map_err(boundary("guard-ownership"))?;
        let retained = |inventory: &Observation| {
            inventory
                .containers
                .iter()
                .any(|c| c.oneoff || c.id == row.id)
        };
        if !removed || retained(&after) || retained(&owned) {
            return Err(Error::Startup);
        }
        self.dependencies(engine, service, &after)?;
        if let Some(saved) = routed.as_mut() {
            saved.unchanged(&after)?;
            saved.unchanged(&owned)?;
            self.route_ready(engine, service, &owned)?;
            saved.verify(engine, self.budget)?;
        }
        let final_state = observe(engine).map_err(boundary("effect-finalization"))?;
        engine.confirm().map_err(boundary("effect-finalization"))?;
        if retained(&final_state) {
            return Err(Error::Startup);
        }
        if let Some(saved) = routed {
            saved.unchanged(&final_state)?;
            self.route_ready(engine, service, &final_state)?;
            saved.verify(engine, self.budget)?;
        } else {
            self.dependencies(engine, service, &final_state)?;
        }
        Ok(code)
    }

    pub(super) fn route_ready(
        &self,
        engine: &Engine,
        service: &str,
        state: &Observation,
    ) -> Result<()> {
        if state.containers.iter().any(|c| c.oneoff)
            || !self.ready(engine.generation, state)?
            || self.dependencies(engine, service, state).is_err()
        {
            return Err(Error::RoutedReady);
        }
        Ok(())
    }

    fn dependencies(&self, engine: &Engine, service: &str, after: &Observation) -> Result<()> {
        let plan = &self.graph.plan;
        let workload = plan
            .services
            .get(service)
            .or_else(|| plan.jobs.get(service))
            .ok_or(Error::Service)?;
        for dep in &workload.depends_on {
            let name = dep.name();
            let mut rows = after
                .containers
                .iter()
                .filter(|c| !c.oneoff && c.service == name);
            let row = rows.next().ok_or(Error::Startup)?;
            let satisfied = match dep {
                Dependency::Service {
                    condition: ServiceCondition::Started,
                    ..
                } => row.status == "running",
                Dependency::Service {
                    condition: ServiceCondition::Ready,
                    ..
                } => row.status == "running" && row.health.as_deref() == Some("healthy"),
                Dependency::Job { .. } => row.status == "exited" && row.exit_code == 0,
            };
            if !satisfied
                || row.previous
                || rows.next().is_some()
                || row.name != format!("{}-{name}-1", engine.generation.name)
            {
                return Err(Error::Startup);
            }
        }
        Ok(())
    }
}
