//! A manual request can only pause or resume an existing, matching
//! autostart selection. The launch still uses the authored runtime.
use super::*;
use crate::{
    activity::Lifecycle,
    inputs,
    process::interrupted_exit,
    project::{
        self,
        registration::{self, Edit},
    },
    projects::autostart::change,
};
use std::sync::atomic::AtomicUsize;

pub(crate) enum Failure {
    Autostart,
    Branch,
    Changed,
}
impl Failure {
    pub(crate) fn show(self, cmd: &Invocation) -> io::Result<ExitCode> {
        let json = cmd.flag("json");
        match self {
            Self::Autostart => output::with_detail(
                json,
                "E_CONFIG_INVALID",
                "Autostart supports Compose projects only; start native projects manually.",
                serde_json::json!({"reason":"native_unsupported"}),
            ),
            Self::Branch => output::usage(json, &cmd.path, "Invalid branch instance."),
            Self::Changed => output::failure(
                json,
                "E_LIFECYCLE_FAILED",
                "The project or its autostart registration changed. Check hack autostart list and hack ps before trying again.",
            ),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Effect {
    None,
    Published,
}
impl Effect {
    /// Never transfer a request once the registry operation has committed.
    pub(super) fn unavailable(self, cmd: &Invocation) -> Option<io::Result<ExitCode>> {
        match self {
            Self::None => None,
            Self::Published => Some(output::failure(
                cmd.flag("json"),
                "E_LIFECYCLE_FAILED",
                "The autostart setting was saved, but the project operation could not be verified. Check hack ps before trying again.",
            )),
        }
    }
}

fn selected(cmd: &Invocation, marker: &Value) -> Result<Option<bool>, Failure> {
    if cmd.flag("always") {
        return Err(Failure::Autostart);
    }
    if cmd.path == "restart" || cmd.value("service").is_some() {
        return Ok(None);
    }
    let raw = cmd
        .value("branch")
        .map(settings::trim)
        .filter(|s| !s.is_empty());
    let branch = raw
        .map(|s| project::slug(&s.to_lowercase()).ok_or(Failure::Branch))
        .transpose()?;
    let paused = cmd.path == "down";
    Ok(
        (branch.as_deref() == marker["branch"].as_str() && marker["paused"] != paused)
            .then_some(paused),
    )
}

type Prepared = Result<(Lifecycle, Effect), Failure>;

pub(super) fn prepare(
    mut activity: Lifecycle,
    cmd: &Invocation,
    project: &Project,
    file: &Authored,
    signal: &AtomicUsize,
    change_allowed: bool,
) -> Option<Prepared> {
    Some(
        apply(&mut activity, cmd, project, file, signal, change_allowed)?
            .map(|effect| (activity, effect)),
    )
}

pub(crate) fn apply(
    activity: &mut Lifecycle,
    cmd: &Invocation,
    project: &Project,
    file: &Authored,
    signal: &AtomicUsize,
    change_allowed: bool,
) -> Option<Result<Effect, Failure>> {
    let Some(marker) = activity.marker_for(project)? else {
        return Some(Ok(Effect::None));
    };
    if !change::valid_marker(marker) {
        return None;
    }
    if !change_allowed {
        return Some(Ok(Effect::None));
    }
    let paused = match selected(cmd, marker) {
        Ok(Some(p)) => p,
        Ok(None) => return Some(Ok(Effect::None)),
        Err(e) => return Some(Err(e)),
    };
    Some(
        publish(activity, project, file, signal, paused)
            .map(|()| Effect::Published)
            .ok_or(Failure::Changed),
    )
}

fn publish(
    activity: &mut Lifecycle,
    project: &Project,
    file: &Authored,
    signal: &AtomicUsize,
    paused: bool,
) -> Option<()> {
    let root = registration::home()?;
    let path = root.join("projects.json");
    let dir = registration::directory(&root, false)?;
    let mut edit = Edit::wait(&root, &dir, signal)?;
    inputs::trusted(&path, signal)?;
    if !activity.same_intent(&edit.data) {
        return None;
    }
    let rows = edit.data["projects"].as_array_mut()?;
    let row = rows
        .iter()
        .position(|row| row["projectDir"].as_str().map(Path::new) == Some(&project.dir))?;
    let id = rows[row]["id"].as_str()?;
    if rows
        .iter()
        .filter(|entry| entry["id"] == id || entry["projectDir"] == rows[row]["projectDir"])
        .count()
        != 1
        || rows[row].get("autostartRequiresReview").is_some()
        || rows[row]["repoRoot"].as_str().map(Path::new) != Some(project.root.as_path())
        || &rows[row]["autostart"] != activity.marker_for(project)??
    {
        return None;
    }
    rows[row]["autostart"]["paused"] = Value::Bool(paused);
    activity.expect_marker(&edit.data, project)?;
    edit.publish(|| {
        interrupted_exit(signal).is_none()
            && project.unchanged()
            && file.unchanged()
            && inputs::trusted(&path, signal).is_some()
    })
    .ok()?;
    Some(())
}
