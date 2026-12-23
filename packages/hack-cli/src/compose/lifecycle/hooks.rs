//! Compose lifecycle hooks. Release project claims for finite commands.
//! The controller serializes persistent launch and adoption. Recheck the
//! engine and launch after each hook. A lost claim cannot transfer.
mod child;
mod native;
pub(crate) use native::{HookFailure, NativeHooks};
pub(in crate::compose) mod failure;
pub(super) mod journal;
pub(crate) mod worker;
use super::*;
use crate::{
    background::mask::Matcher, compose::managed::Values, inputs, process, saved::Directory,
};
use std::path::Path;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Phase {
    UpBefore,
    UpAfter,
    DownBefore,
    DownAfter,
}

impl Phase {
    fn before(self) -> bool {
        matches!(self, Self::UpBefore | Self::DownBefore)
    }
    fn direction(self) -> &'static str {
        if matches!(self, Self::UpBefore | Self::UpAfter) {
            "up"
        } else {
            "down"
        }
    }
    fn timing(self) -> &'static str {
        if self.before() { "before" } else { "after" }
    }
    fn title(self, restart: bool) -> String {
        let prefix = if restart { "restart " } else { "" };
        format!("Lifecycle ({prefix}{} {})", self.direction(), self.timing())
    }
}

use super::definition::{CommandSpec, Definition};

#[derive(Default)]
pub(in crate::compose) struct Hooks {
    pub(super) helpers: crate::shared_host::Helpers,
    pub(super) controller: controller::Controller,
    pub(super) up: Vec<CommandSpec>,
    pub(super) processes: Vec<CommandSpec>,
    after: Vec<CommandSpec>,
    down: Vec<CommandSpec>,
    stopped: Vec<CommandSpec>,
}
impl Hooks {
    pub(in crate::compose) fn read(config: &Value, down: bool) -> Option<Self> {
        if let Some(item) = config.get("lifecycle") {
            item.as_object()?;
            if item
                .get("runner")
                .is_some_and(|s| s != "mux" && s != "supervisor")
                || item.get("processes").is_some_and(|p| !p.is_array())
            {
                return None;
            }
        }
        for field in [
            "/lifecycle/up/before",
            "/lifecycle/up/after",
            "/lifecycle/down/before",
            "/lifecycle/down/after",
            "/startup",
        ] {
            if config.pointer(field).is_some_and(|v| !v.is_array()) {
                return None;
            }
        }
        let mut definition = Definition::read(config);
        if down {
            definition.up_before.clear();
            definition.up_after.clear();
            definition.processes.clear();
        }
        definition.supported().then_some(Self {
            helpers: crate::shared_host::Helpers::default(),
            processes: definition.processes,
            controller: controller::Controller::default(),
            up: definition.up_before,
            after: definition.up_after,
            down: definition.down_before,
            stopped: definition.down_after,
        })
    }

    pub(super) fn persistent(&self) -> bool {
        !self.processes.is_empty() || self.up.iter().any(|step| step.persistent)
    }
    pub(super) fn any(&self) -> bool {
        self.helpers.enabled()
            || !self.processes.is_empty()
            || !self.up.is_empty()
            || !self.down.is_empty()
            || !self.after.is_empty()
            || !self.stopped.is_empty()
    }
    pub(super) fn has_down_before(&self) -> bool {
        !self.down.is_empty()
    }

    fn phase(&self, phase: Phase) -> &[CommandSpec] {
        match phase {
            Phase::UpBefore => &self.up,
            Phase::UpAfter => &self.after,
            Phase::DownBefore => &self.down,
            Phase::DownAfter => &self.stopped,
        }
    }

    pub(super) fn prepare(
        cmd: &Invocation,
        selection: &Selection,
        service: Option<&str>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        if service.is_some() {
            return Some(Self::default());
        }
        let mut hooks = Self::read(&selection.compose.settings, cmd.path == "down")?;
        if cmd.path != "down"
            && !controller::runner(&selection.compose.settings)?
            && hooks.persistent()
            && !matches!(
                crate::session::config::select(&selection.project.root, &settings::config_path()?)?,
                crate::session::config::Mode::Tmux
            )
        {
            return None;
        }
        hooks.controller = controller::Controller::prepare(selection, cmd, hooks.persistent())?;
        match cmd.path.as_str() {
            "up" => {
                hooks.down.clear();
                hooks.stopped.clear();
            }
            "down" => {
                hooks.up.clear();
                hooks.after.clear();
            }
            _ => (),
        }
        if hooks.any() {
            if !settings::var("HACK_AUTOSTART_LOGIN")?.is_empty() {
                return None;
            }
            selection.environment.lifecycle_values(signal)?;
        }
        Some(hooks)
    }
}

/// A finite command records output without a process owner. The persistent
/// controller's state, supervisor markers and unknown entries stay with it.
pub(crate) fn only_logs(dir: &Path) -> Option<()> {
    let dir = dir.join(".internal/lifecycle");
    if inputs::absent(&dir) {
        return Some(());
    }
    let held = Directory::hold(&dir, true)?;
    // An empty directory may belong to a controller starting up.
    let mut has_log = false;
    for entry in std::fs::read_dir(&dir).ok()? {
        let entry = entry.ok()?;
        if !entry.file_type().ok()?.is_file() || !entry.file_name().to_str()?.ends_with(".log") {
            return None;
        }
        has_log = true;
    }
    has_log.then_some(())?;
    held.check()
}

impl Scope<'_> {
    pub(super) fn hooks(
        &self,
        phase: Phase,
        reference: Option<&dyn locks::Held>,
        verify: impl Fn() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let steps = self.hooks.phase(phase);
        let processes = if phase == Phase::UpBefore {
            self.hooks.processes.as_slice()
        } else {
            &[]
        };
        if steps.is_empty() && processes.is_empty() {
            return Ok(());
        }
        let selected = self.selection;
        let original = selected
            .environment
            .lifecycle_values(self.signal)
            .ok_or_else(conflict)?;
        let mut protected = selected
            .environment
            .hook_values(&original)
            .ok_or_else(conflict)?;
        let mut env = original.clone();
        for (key, value) in self.remotes.hooks(&original, self.signal)? {
            if protected.iter().any(|v| !v.is_empty() && value.contains(v)) {
                protected.push(value.clone());
            }
            env.insert(key, value);
        }
        let mask = Matcher::for_hooks(&protected);
        let held = self.held.ok_or_else(conflict)?;
        let check = || {
            if selected.environment.lifecycle_values(self.signal).as_ref() != Some(&original) {
                return Err(conflict());
            }
            verify()
        };
        for (index, step) in steps.iter().chain(processes).enumerate() {
            if step.persistent || index >= steps.len() {
                self.initial().ok_or_else(conflict)?;
                self.hooks.controller.start_process(
                    &self.processes(&check),
                    step,
                    &env,
                    &protected,
                )?;
                continue;
            }
            verify()?;
            let run = || held.outside(&|| child::run(self, phase, index, step, &env, &mask));
            match reference {
                Some(lock) => lock.outside(&run)?,
                None => run()?,
            }
            check()?;
        }
        Ok(())
    }
}
