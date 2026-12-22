//! Apply a manual pause or resume only after Direct has accepted the
//! project. A negative eligibility check leaves the next engine in charge
//! of registration. A write or an uncertain reply never retries elsewhere.
use super::{Client, Invocation, definition::Definition, interrupted_exit};
use crate::{
    activity::Lifecycle, authored::intent, compose, inputs, output, projects::autostart::change,
};
use std::{cell::RefCell, io, process::ExitCode};

pub(super) struct Intent {
    activity: RefCell<Lifecycle>,
    update: bool,
}

impl Intent {
    pub(super) fn select(
        activity: Lifecycle,
        cmd: &Invocation,
        client: &Client<'_>,
        definition: &Definition,
    ) -> Option<Result<Self, io::Result<ExitCode>>> {
        let marker = activity.marker_for(client.project)?;
        if marker.is_some_and(|m| !change::valid_marker(m)) {
            return None;
        }
        let always = cmd.flag("always");
        if always {
            if client.project.borrowed_registration()? {
                return Some(Err(output::usage(
                    cmd.flag("json"),
                    &cmd.path,
                    "The selected home has no registration for this name. To use --always on Compose, select the checkout with --path.",
                )));
            }
            if definition.legacy().is_none() {
                return Some(Err(if marker.is_some() {
                    intent::Failure::Autostart.show(cmd)
                } else {
                    inputs::legacy_only(cmd.flag("json"))
                }));
            }
            if !change::primary(&client.project.root, client.signal)? {
                return Some(Err(output::usage(
                    cmd.flag("json"),
                    &cmd.path,
                    compose::PRIMARY,
                )));
            }
        }
        let update = always
            || (cmd.path != "restart"
                && marker.is_some_and(|m| m["branch"].as_str() == client.branch));
        Some(Ok(Self {
            activity: RefCell::new(activity),
            update,
        }))
    }

    pub(super) fn admitted(&self) -> bool {
        self.activity.borrow().admitted()
    }

    pub(super) fn publish(
        &self,
        cmd: &Invocation,
        client: &Client<'_>,
        definition: &Definition,
    ) -> Option<bool> {
        if !self.update {
            return Some(false);
        }
        let project = client.project;
        let signal = client.signal;
        if interrupted_exit(signal).is_some() {
            return None;
        }
        // Validate outside the mutable borrow. The client also checks this
        // registration, including the replacement marker after commit.
        (client.validate)()?;
        client.pin.check(client.binary)?;
        let mut activity = self.activity.borrow_mut();
        if let Some(compose) = definition.legacy() {
            return compose::ManualIntent {
                project,
                branch: client.branch,
                config: &compose.settings,
                signal,
            }
            .publish(&mut activity, cmd, || project.unchanged().then_some(()))?
            .ok();
        }
        let file = inputs::Authored::select(project, project.origin(cmd))?;
        if &hack_config_compiler::read_document(file.text.as_bytes()).ok()? != definition.config() {
            return None;
        }
        let effect = intent::apply(&mut activity, cmd, project, &file, signal, true)?.ok()?;
        Some(matches!(effect, intent::Effect::Published))
    }

    pub(super) fn finish(self, result: &io::Result<ExitCode>, cmd: &Invocation) {
        let activity = self.activity.into_inner();
        if cmd.path == "down" {
            activity.finish_down(result, false);
        } else {
            activity.finish_up(
                result,
                Some("E_LIFECYCLE_FAILED"),
                true,
                cmd.path == "restart",
            );
        }
    }
}
