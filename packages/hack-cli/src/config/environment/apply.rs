//! Apply is the existing restart operation with a validated, fixed checkout.
//! Replacing the current process preserves its controlling terminal and lets
//! restart own the only dispatch, including an authored owner re-exec.
use super::*;
use crate::config::legacy::{self, Family};
use crate::project;
use std::{os::unix::process::CommandExt, process::Command};

fn target(cmd: &Invocation) -> Option<Result<Project, io::Result<ExitCode>>> {
    let json = cmd.flag("json");
    let named = cmd.value("project");
    let path = cmd.value("path").filter(|s| !s.is_empty());
    if path.is_some() && named.is_some() {
        return Some(Err(output::usage(
            json,
            &cmd.path,
            "Use either --path or --project (not both).",
        )));
    }
    let start = settings::absolute(Path::new(path.unwrap_or(".")))?;
    let selected = match Project::select(cmd) {
        Ok(project) => project,
        Err(problem) if named.is_some() => {
            let message = project::unknown_selection(problem, named?)?;
            return Some(Err(output::usage(json, &cmd.path, &message)));
        }
        Err(_) if matches!(legacy::discover(&start)?, Family::Absent) => {
            return Some(Err(output::failure(
                json,
                "E_PROJECT_NOT_FOUND",
                "No .hack/ (or legacy .dev/) found. Run: hack init",
            )));
        }
        Err(_) => return None,
    };
    // Apply selects a checkout, not a service graph or environment. The
    // replacement owns local inheritance, validation and all delivery.
    let origin = if named.is_some() {
        &selected.root
    } else {
        &start
    };
    match legacy::discover(origin)? {
        Family::Native => {
            inputs::Authored::select(&selected, origin)?;
        }
        Family::Compose(found) if selected == found => {}
        _ => return None,
    }
    Some(Ok(selected))
}

pub fn apply(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "json",
        "no-interactive",
        "env",
        "branch",
        "project",
        "path",
        "service",
    ]) {
        return None;
    }
    let json = cmd.flag("json");
    let env = match cmd.value("env") {
        None => None,
        Some(raw) => Some(resolve::overlay(raw)?.unwrap_or_else(|| "base".into())),
    };
    let service = cmd.value("service").map(settings::trim);
    if let Some(name) = service {
        if !layers::scope_name(name) {
            return Some(output::usage(json, &cmd.path, mutate::SCOPE));
        }
        if name == "global" {
            return Some(output::usage(
                json,
                &cmd.path,
                "--service must name a compose service, not global; omit --service to apply to all services.",
            ));
        }
    }
    let pin = crate::native::RuntimeFile::open(exe)?;
    let signal = QuitSignals::listen().ok()?;
    let selected = match target(cmd)? {
        Ok(project) => project,
        Err(answer) => return Some(answer),
    };
    let home = settings::home()?;
    if let Err(message) = migration::restart_status(&home, &selected.root)? {
        return Some(output::closed(json, &message));
    }
    let mut restart = Command::new(exe);
    restart.current_dir(&selected.root);
    crate::process::login_context(&mut restart);
    if cmd.flag("no-interactive") {
        restart.arg("--no-interactive");
    }
    restart.arg("restart");
    if let Some(name) = service {
        restart.arg(name);
    }
    restart.arg("--path").arg(&selected.root);
    if let Some(raw) = cmd
        .value("branch")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
    {
        restart.arg("--branch");
        if raw.starts_with('-') {
            restart.arg(slug(&raw.to_lowercase()).unwrap_or_else(|| "branch".into()));
        } else {
            restart.arg(raw);
        }
    }
    if let Some(name) = env {
        restart.arg("--env").arg(name);
    }
    if json {
        restart.arg("--json");
    }
    if let Err(message) = migration::restart_status(&home, &selected.root)? {
        return Some(output::closed(json, &message));
    }
    if !selected.unchanged()
        || Project::select(cmd).ok().as_ref() != Some(&selected)
        || pin.check(exe).is_none()
    {
        return Some(output::failure(
            json,
            "E_LIFECYCLE_FAILED",
            "Hack or the selected project changed. No restart was run.",
        ));
    }
    if let Some(code) = crate::process::interrupted_exit(&signal.status) {
        return Some(Ok(code));
    }
    let _ = restart.exec();
    Some(output::failure(
        json,
        "E_LIFECYCLE_FAILED",
        "Could not start the current Hack executable for restart.",
    ))
}
