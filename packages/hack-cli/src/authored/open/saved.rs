//! Read the selected generation even when it is stopped. Opening a saved
//! route must never evaluate a changed service definition or fetch its secrets.
use super::*;
use crate::{
    launcher,
    saved::compose::{OpenError, State, inspect_routes as inspect, private_mode_problem},
};
use serde_json::json;

pub(super) fn open(
    cmd: &Invocation,
    exe: &Path,
    project: &Project,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    let start = project.origin(cmd);
    let marker = Authored::selected_path(project, start)?;
    // With an explicit engine, a dedicated project filename already proves
    // the format. Its contents can change after publication or become invalid.
    let (authored, doc) = if settings::var("HACK_RUNTIME_BACKEND")? == "compose"
        && marker.file_name()? != "hack.config.json"
    {
        (None, Value::Null)
    } else {
        let source = Authored::from_root(&project.root)?;
        let doc = serde_json::from_str(&source.text).ok()?;
        (Some(source), doc)
    };
    if config::selected_engine(Some((&doc, &project.root)))? != Engine::Compose {
        return None;
    }
    let branch = cmd.value("branch");
    if branch.is_some_and(|name| {
        name.is_empty() || name.len() > 256 || name.chars().any(char::is_control)
    }) {
        return None;
    }
    let json = cmd.flag("json");
    let Some(snapshot) = inspect(&project.root, branch, signal) else {
        if let Some(exit) = interrupted_exit(signal) {
            return Some(Ok(exit));
        }
        let (directory, mode) = private_mode_problem(&project.root, branch)?;
        let path = directory.to_str()?;
        if path.chars().any(char::is_control) || !project.unchanged() {
            return None;
        }
        return Some(output::failure(
            json,
            "E_CONFIG_INVALID",
            &format!(
                "Hack's private state directory {path} has mode {mode:03o}; it must be 700. Run `chmod 700 {}` and retry.",
                launcher::quote(path)
            ),
        ));
    };
    let current = || {
        project.unchanged()
            && Authored::selected_path(project, start).as_ref() == Some(&marker)
            && authored.as_ref().is_none_or(Authored::unchanged)
            && config::selected_engine(Some((&doc, &project.root))) == Some(Engine::Compose)
            && inspect(&project.root, branch, signal).as_ref() == Some(&snapshot)
    };
    let invalid = || output::failure(json, "E_CONFIG_INVALID", crate::routes::SAVED_INVALID);
    if !current() {
        return Some(interrupted_exit(signal).map_or_else(invalid, Ok));
    }
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let pending = || {
        output::failure(
            json,
            "E_CONFIG_INVALID",
            "Native open cannot select an origin while saved effects are pending. Recover the instance first. Values omitted.",
        )
    };
    Some(match &snapshot.state {
        State::Absent | State::Vacant { before: false, .. } => output::with_detail(
            json,
            "E_CONFIG_INVALID",
            &format!(
                "This Compose instance has no saved start. From the project root, run HACK_RUNTIME_BACKEND=compose {} up -d with the same --branch if you selected one. Then retry open.",
                launcher::display_name(exe)?
            ),
            json!({"reason":"not_started"}),
        ),
        State::Vacant { before: true, .. } => pending(),
        State::Invalid | State::InvalidRouting | State::MissingReceipt => invalid(),
        State::Generation(g) if g.pending => pending(),
        State::Generation(g) => {
            let selected = g.read(current);
            if let Some(exit) = interrupted_exit(signal) {
                return Some(Ok(exit));
            }
            let Some(route) = selected else {
                return Some(invalid());
            };
            if let Some(route) = route {
                let target = settings::trim(cmd.value("@target").unwrap_or_default());
                return Some(match route.select(target, cmd.value("prefer")) {
                    Ok(url) => crate::routes::saved(url, json, signal, current),
                    Err(OpenError::Alias) => output::usage(
                        json,
                        "open",
                        "OAuth alias origin is unavailable in this saved native generation.",
                    ),
                    Err(OpenError::Preference) => {
                        output::usage(json, "open", "--prefer must be 'auto', 'alias', or 'dev'")
                    }
                    Err(OpenError::Unsupported) => output::failure(
                        json,
                        "E_NATIVE_PROJECT_UNSUPPORTED",
                        crate::routes::SAVED_UNSUPPORTED,
                    ),
                });
            }
            output::with_detail(
                json,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "This Compose instance has no saved HTTP route. To open it, add a route under routes.http and start the same instance again.",
                json!({"reason":"no_http_route"}),
            )
        }
    })
}
