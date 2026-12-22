//! Keep process state out of the runtime and the hook environment frame.
//! The controller journal owns process identity and conditional retirement.
use super::*;
use crate::compose::lifecycle::controller::{Controller, ProcessContext};

pub(super) struct Processes {
    pub controller: Controller,
    pub base: String,
    pub branch: Option<String>,
    pub config: Value,
}

pub(super) fn selected(definition: &Definition) -> bool {
    !definition.processes.is_empty() || definition.up_before.iter().any(|s| s.persistent)
}

pub(super) fn preflight(project: &Project, config: &Value, signal: &AtomicUsize) -> Option<()> {
    if controller::runner(config)? {
        crate::compose::supervisor::preflight(signal)
    } else {
        matches!(
            crate::session::config::select(
                &project.root,
                &match settings::activated_cli_home().ok()? {
                    Some(home) => home.join("hack.config.json"),
                    None => settings::config_path()?,
                }
            )?,
            crate::session::config::Mode::Tmux
        )
        .then_some(())
    }
}

impl Session {
    pub(super) fn launch_process(
        &self,
        step: &CommandSpec,
        signal: &AtomicUsize,
        current: &dyn Fn() -> Result<(), HookFailure>,
    ) -> Result<(), HookFailure> {
        current()?;
        let processes = &self.processes;
        let source = self.source.as_ref().ok_or(HookFailure::Changed)?;
        let protected = source.hook_values(&self.env).ok_or(HookFailure::Changed)?;
        let context = ProcessContext {
            checkout: &self.project,
            engine: crate::config::Engine::Native,
            base: &processes.base,
            project: &self.name,
            config: &processes.config,
            up: &self.definition.up_before,
            processes: &self.definition.processes,
            branch: processes.branch.as_deref(),
            overlay: source.overlay.as_deref(),
            signal,
            quiet: !matches!(self.output, Output::Separate),
            verify: &|| current().map_err(|_| conflict()),
        };
        processes
            .controller
            .start_process(&context, step, &self.env, &protected)
            .map_err(|_| HookFailure::Process)?;
        current()
    }
}

impl NativeHooks {
    pub(crate) fn has_owner_work(&self) -> bool {
        #[cfg(direct_authored)]
        if self.1.is_some() {
            return true;
        }
        self.has_stop()
            || self
                .legacy()
                .is_some_and(|s| s.shared.active() || s.processes.controller.active())
    }
    pub(crate) fn receipt(&self, signal: &AtomicUsize) -> Option<Option<String>> {
        #[cfg(direct_authored)]
        if let Binding::Authored(hooks) = &self.0 {
            let plan = hooks.receipt(signal)?;
            return match &self.1 {
                Some(assets) => assets.handoff(&plan, signal).map(Some),
                None => Some(Some(plan)),
            };
        }
        let Some(s) = self.legacy() else {
            return Some(None);
        };
        s.shared.receipt(
            s.processes.controller.receipt(&s.project.dir, &s.name)?,
            signal,
        )
    }
    pub(crate) fn released_by_owner(&self) -> Option<()> {
        let s = self.legacy()?;
        s.processes.controller.released(&s.project.dir, &s.name)
    }
    pub(crate) fn retire_processes(
        &self,
        signal: &AtomicUsize,
        current: impl Fn() -> Option<()>,
    ) -> Option<()> {
        #[cfg(direct_authored)]
        if let Some(assets) = &self.1 {
            return assets.retire(signal, current);
        }
        let Some(s) = self.legacy() else {
            return Some(());
        };
        s.processes
            .controller
            .retire(&s.project.dir, &s.name, signal, current)
    }
}
