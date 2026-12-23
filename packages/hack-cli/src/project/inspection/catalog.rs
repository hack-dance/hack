//! Catalog additions are local Compose edits. Planning does not contact
//! the engine or register a checkout. Saving re-reads under the TS layer lock.
mod patch;
mod plan;
use super::{Request, Selected};
use crate::{
    cli::Invocation,
    inputs::update::{self, Update},
    output,
    process::{QuitSignals, interrupted_exit},
};
use std::{io, path::Path, process::ExitCode};

fn conflict(json: bool) -> io::Result<ExitCode> {
    output::failure(
        json,
        "E_PATH_CONFLICT",
        "Could not confirm the Compose file edit. Inspect the selected file before retrying.",
    )
}
fn apply(
    request: &Request,
    path: &Path,
    file: &str,
    owns: &dyn Fn() -> Option<()>,
) -> io::Result<ExitCode> {
    let cmd = request.cmd;
    let dry = cmd.flag("dry-run");
    let json = cmd.flag("json");
    let signal = request.signal;
    let Some(write) = Update::read(path) else {
        return conflict(json);
    };
    let Some(text) = write.previous() else {
        return output::failure(
            json,
            "E_CONFIG_INVALID",
            "The selected project's Compose file is missing.",
        );
    };
    let mut plan = match plan::prepare(
        text,
        file,
        cmd.value("@catalog-id").unwrap_or_default(),
        cmd.value("name"),
    ) {
        Ok(p) => p,
        Err(plan::Error(code, message)) => return output::failure(json, code, &message),
    };
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    if cmd
        .value("expect-revision")
        .is_some_and(|v| v != plan.revision)
    {
        return output::failure(
            json,
            "E_REQUEST_CONFLICT",
            "The Compose file changed after preview. Preview the edit again.",
        );
    }
    let updated = if dry { text } else { &plan.updated };
    // A dry run validates the original snapshot through the same unchanged
    // path. It creates neither the lock directory nor a temporary file.
    match write.publish(updated, signal, owns) {
        Ok(saved) if saved != dry => plan.saved = saved,
        _ => return interrupted_exit(signal).map_or_else(|| conflict(json), Ok),
    }
    if json {
        output::result(&plan)?;
    } else if dry {
        output::text(&plan.diff)?;
    } else {
        output::text(&format!("Saved locally (not committed): {file}"))?;
        if !plan.credentials.is_empty() {
            output::text(&format!(
                "Set {} under the {} service scope in Hack env before starting.",
                plan.credentials.join(", "),
                plan.service
            ))?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub fn add_service(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "@catalog-id",
        "name",
        "dry-run",
        "expect-revision",
        "json",
        "path",
        "project",
        "no-interactive",
    ]) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    // Catalog edits use the active registry, including a candidate's CLI
    // home. Request validates the launcher before discovery or locking.
    let (request, selected) = match Request::prepare(cmd, signal)
        .and_then(|request| Selected::read(&request).map(|s| (request, s)))
    {
        Ok(pair) => pair,
        Err(failure) => return failure.emit(cmd, exe),
    };
    let path = selected.project.dir.join("docker-compose.yml");
    let file = path.strip_prefix(&selected.project.root).ok()?.to_str()?;
    let validate = || selected.unchanged(&request).then_some(());
    let run = |owns: &dyn Fn() -> Option<()>| apply(&request, &path, file, owns);
    Some(if cmd.flag("dry-run") {
        run(&validate)
    } else {
        update::locked(&path, signal, cmd.flag("json"), validate, run)
    })
}
