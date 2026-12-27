//! Pull only the project's current images. Unlike a running service,
//! pull has no saved launch, branch copy, registration or usage update.
use super::{Compose, Error, client::Client, foreground, managed::Bindings, target};
use crate::{
    cli::Invocation,
    config::{self, Engine, ExecutionEnv},
    host::Program,
    output::stream,
    process::{Inherited, QuitSignals, interrupted_exit},
    project::Project,
    settings,
};
use serde_json::json;
use std::{
    io,
    process::{ExitCode, Stdio},
};

pub fn pull(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "no-interactive",
        "project",
        "path",
        "profile",
        "env",
        "json",
    ]) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    super::target::with_environment(cmd, signal, || {
        let project = Project::select(cmd).ok()?;
        let start = target::start(cmd, &project);
        let (compose, yaml) = Compose::parse(&project, start)?;
        if target::engine(cmd, &compose.settings)? != Engine::Compose {
            return None;
        }
        let requested = match cmd.value("env") {
            Some(name) => Some(config::overlay(name)?),
            None => None,
        };
        let env = ExecutionEnv::for_compose(
            cmd,
            Project::exact(&project.root, &project.dir)?,
            settings::home()?,
            requested,
            signal,
        )?;
        let globals = env.compose_globals(signal)?;
        let bindings = Bindings::for_project(&env, &globals, None, |_, _, _| Some(()))?
            .checked()?
            .ok()?;
        let client = Client {
            cwd: &project.dir,
            globals: &bindings,
            signal,
        };
        let mut docker = client.compose(Some(&compose.name));
        for profile in foreground::profile_list(cmd.value("profile").unwrap_or_default()) {
            docker.args(["--profile", &profile]);
        }
        docker.arg("pull");
        let mut command = Program::prepare(&docker)?.into_command();
        let json = cmd.flag("json");
        if json {
            command.stdout(Stdio::from(io::stderr()));
        }
        let events = Inherited::listen().ok()?;
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        if Compose::parse(&project, start)? != (compose, yaml)
            || Project::select(cmd).ok()? != project
            || env.compose_globals(signal)? != globals
        {
            return Some(
                Error::compose("The project changed before pull. Retry the command.")
                    .show(json, "pull", signal),
            );
        }
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        env.warn_permissions();
        let result = command.spawn().and_then(|child| events.wait(child));
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        Some(match result {
            Err(_) => Error::Closed("E_UNEXPECTED", "Unable to run docker compose pull.")
                .show(json, "pull", signal),
            Ok(code) if !json => Ok(ExitCode::from(code)),
            Ok(0) => stream::result(json!({"backend":"compose"}), signal),
            Ok(code) => stream::failure(
                "E_LIFECYCLE_FAILED",
                "Compose pull failed.",
                None::<()>,
                signal,
            )
            .map(|status| {
                if status == ExitCode::FAILURE {
                    ExitCode::from(code)
                } else {
                    status
                }
            }),
        })
    })
}
