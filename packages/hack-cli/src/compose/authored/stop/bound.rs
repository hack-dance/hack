//! Commands are always recompiled from the selected checkout. Only the
//! generation's revision, profiles and exact overlay choice are persisted.
use super::super::start::render::down_binding;
use super::{Engine, Error, Result, Stop, hooks};
use crate::{
    config::GraphPlan,
    saved::compose::{HookPhase, Mutation},
};
use std::{process::Command, time::Instant};

pub(super) struct Bound {
    pub(super) graph: GraphPlan,
    pub(super) before: Vec<Command>,
    pub(super) after: Vec<Command>,
}

impl Stop<'_> {
    pub(super) fn hooks(&self) -> Result<Option<Bound>> {
        let Some(binding) = &self.g.down_hooks else {
            return Ok(None);
        };
        if self.cmd.flag("recover") || self.unchanged() {
            return Ok(None);
        }
        if self.g.hook.is_some() {
            return Err(Error::HookPending);
        }
        let choice = binding
            .get("explicitOverlay")
            .map(|s| serde_json::from_value::<Option<String>>(s.clone()))
            .transpose()
            .map_err(|_| Error::HookInputs)?;
        let runtime =
            crate::compose::run::metadata::authored(self.cmd.value("branch"), &self.g.name);
        let mut graph = GraphPlan::for_compose(
            self.project,
            &self.g.profiles,
            choice.clone(),
            self.signal,
            &runtime,
        )
        .and_then(std::result::Result::ok)
        .ok_or(Error::HookInputs)?;
        if graph.compose_revision.as_deref() != Some(self.g.revision.as_str())
            || graph.plan.selected_profiles != self.g.profiles
            || down_binding(&graph, choice.as_ref()).as_ref() != Some(binding)
        {
            return Err(Error::HookInputs);
        }
        graph.open_down_hooks(self.signal).ok_or(Error::State)?;
        let down = &graph.plan.host.as_ref().ok_or(Error::HookInputs)?.down;
        let prepare = |hooks: &[hack_config_compiler::host::HostHook]| {
            if !hooks::supported(&graph, hooks) {
                return Err(Error::HookInputs);
            }
            hooks::prepare(&graph, &self.g.root, hooks).ok_or(Error::State)
        };
        let before = prepare(&down.before)?;
        let after = prepare(&down.after)?;
        graph.forget_values();
        Ok(Some(Bound {
            graph,
            before,
            after,
        }))
    }

    pub(super) fn phase(
        &self,
        commands: Vec<Command>,
        phase: HookPhase,
        graph: &GraphPlan,
        writer: &mut Mutation<'_>,
        engine: &mut Engine,
    ) -> Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        engine.confirm()?;
        let verify = || {
            self.verify(engine)?;
            graph.check(self.signal)
        };
        let intent = writer.begin_hook(phase, verify).ok_or(Error::State)?;
        verify().ok_or(Error::State)?;
        let outcome = hooks::execute(
            commands,
            self.cmd.flag("json"),
            Instant::now() + self.budget,
            self.signal,
            || self.project.unchanged() && engine.check().is_ok() && writer.check().is_some(),
        );
        if matches!(outcome, Err(hooks::Failure::Uncertain)) {
            return Err(Error::Incomplete);
        }
        writer.finish_hook(&intent).ok_or(Error::State)?;
        if let Err(hooks::Failure::Exited { code, .. }) = outcome {
            return Err(Error::Hook(hooks::Failure::Down(code)));
        }
        outcome.map_err(Error::Hook)?;
        let stage = if phase == HookPhase::DownBefore {
            "effect-freshness"
        } else {
            "effect-finalization"
        };
        verify().ok_or(Error::StartUncertain(stage, "private-stale"))?;
        engine.confirm()
    }
}
