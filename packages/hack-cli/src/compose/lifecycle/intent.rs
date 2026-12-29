//! Manual lifecycle commands change only the selected instance's intent.
//! Resolve the checkout, branch and expected Compose name first. Commit
//! before the engine lock so a login pass can observe the pause or resume.
//! Never start a process from a saved marker.
use super::{Error, Lifecycle, Selection, conflict};
use crate::{
    cli::Invocation,
    inputs,
    process::interrupted_exit,
    project::{
        registration::{self, Edit},
        registry,
    },
    projects::autostart::change,
};
use serde_json::json;
use std::{path::Path, sync::atomic::AtomicUsize};

pub(super) fn publish(
    activity: &mut Lifecycle,
    cmd: &Invocation,
    selected: &Selection,
    signal: &AtomicUsize,
) -> Option<Result<bool, Error>> {
    ManualIntent {
        project: &selected.project,
        branch: selected.instance.branch.as_deref(),
        config: &selected.compose.settings,
        signal,
    }
    .publish(activity, cmd, || selected.recheck(cmd, signal))
    .map(|result| {
        result.map_err(|error| match error {
            IntentError::Primary => Error::Usage(PRIMARY.into()),
            IntentError::Changed => conflict(),
        })
    })
}

pub(crate) const PRIMARY: &str = "Autostart currently requires the primary checkout. Run hack up --always there with --branch <name>.";

pub(crate) enum IntentError {
    Primary,
    Changed,
}

/// Manual selection for a Compose-format project, independent of which engine
/// will run it. The caller must own the operation once publication begins.
pub(crate) struct ManualIntent<'a> {
    pub project: &'a crate::project::Project,
    pub branch: Option<&'a str>,
    pub config: &'a serde_json::Value,
    pub signal: &'a AtomicUsize,
}

impl ManualIntent<'_> {
    pub(crate) fn publish(
        self,
        activity: &mut Lifecycle,
        cmd: &Invocation,
        recheck: impl FnOnce() -> Option<()>,
    ) -> Option<Result<bool, IntentError>> {
        let Self {
            project,
            branch,
            config,
            signal,
        } = self;
        let marker = activity.marker_for(project)?;
        let always = cmd.flag("always");
        if marker.is_some_and(|m| !change::valid_marker(m)) {
            return None;
        }
        if !always
            && (cmd.path == "restart"
                || cmd.value("service").is_some()
                || marker.is_none_or(|m| m["branch"].as_str() != branch))
        {
            return Some(Ok(false));
        }
        if always && !change::primary(&project.root, signal)? {
            return Some(Err(IntentError::Primary));
        }
        // Resolve the inputs before taking the registry lock. Never run a
        // provider or Docker request while holding it.
        if interrupted_exit(signal).is_some() || recheck().is_none() {
            return Some(Err(IntentError::Changed));
        }
        let root = activity.registry_home()?.to_owned();
        let path = root.join("projects.json");
        let dir = registration::directory(&root, always)?;
        let mut edit = Edit::begin(&root, &dir)?;
        let checked = if inputs::absent(&path) { &root } else { &path };
        inputs::trusted(checked, signal)?;
        if !activity.same_intent(&edit.data) {
            return Some(Err(IntentError::Changed));
        }

        // Do not repair legacy permissions, promote an unreviewed registration
        // or change another checkout under a reused name.
        if let Some((row, _)) = registry::entries(&edit.data)
            .find(|(row, _)| row["projectDir"].as_str().map(Path::new) == Some(&project.dir))
            && (row["repoRoot"].as_str().map(Path::new) != Some(&project.root)
                || row.get("autostartRequiresReview").is_some())
        {
            return None;
        }
        if always {
            registration::prepare_entry(&mut edit.data, &project.root, &project.dir, config)?;
        }
        // A pause only changes one marker. Leave worktree registrations,
        // user metadata and the display name untouched.

        let index = edit.data["projects"]
            .as_array()?
            .iter()
            .position(|row| row["projectDir"].as_str().map(Path::new) == Some(&project.dir))?;
        let id = edit.data["projects"][index]["id"].as_str()?;
        if edit.data["projects"]
            .as_array()?
            .iter()
            .filter(|row| {
                row["id"] == id || row["projectDir"].as_str().map(Path::new) == Some(&project.dir)
            })
            .count()
            != 1
        {
            return None;
        }
        let row = &mut edit.data["projects"][index];
        if always {
            change::enable(row, branch);
        } else {
            row.get_mut("autostart")?["paused"] = json!(cmd.path == "down");
        }
        activity.expect_marker(&edit.data, project)?;
        let valid = || {
            interrupted_exit(signal).is_none()
                && project.unchanged()
                && inputs::trusted(checked, signal).is_some()
                && (!always || change::primary(&project.root, signal) == Some(true))
        };
        Some(
            edit.publish(valid)
                .map(|()| true)
                .map_err(|_| IntentError::Changed),
        )
    }
}
