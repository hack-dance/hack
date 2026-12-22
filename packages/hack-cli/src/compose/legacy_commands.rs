//! File browsing, remote choices and volume operations use legacy Compose
//! inputs. Resolve the engine before these commands inspect a running copy,
//! read a backup, acquire a helper or write a choice.
use super::{Compose, data, files, remotes};
use crate::{
    cli::Invocation,
    config::{self, Engine},
    inputs::{self, Authored},
    output,
    project::Project,
    settings, standard,
};
use std::{io, path::Path, process::ExitCode};

pub(crate) fn requires_compose(path: &str) -> bool {
    matches!(
        path,
        "files ls" | "files cat" | "use" | "data export" | "data import" | "data cleanup"
    )
}

enum Target {
    Native,
    Authored,
    Missing,
    Legacy(Project),
}

fn select(cmd: &Invocation, exe: &Path) -> Option<Target> {
    if standard::native_project().is_some() || settings::var("HACK_RUNTIME_BACKEND")? == "native" {
        return Some(Target::Native);
    }
    if settings::pending_candidate() && cmd.value("project").is_some() {
        return None;
    }
    let Ok(project) = Project::select(cmd) else {
        if !standard::outside_project(cmd)? {
            return None;
        }
        return Some(
            if standard::machine_runtime(cmd, exe)?.is_some()
                || config::selected_engine(None)? == Engine::Native
            {
                Target::Native
            } else {
                Target::Missing
            },
        );
    };
    let start = project.origin(cmd);
    let (settings, authored) = if let Some(input) = Authored::select(&project, start) {
        let doc = hack_config_compiler::read_document(input.text.as_bytes()).ok()?;
        doc.as_object()?;
        input.unchanged().then_some(())?;
        (doc, true)
    } else {
        (Compose::settings(&project, start)?, false)
    };
    let engine = if cmd.value("expect-compose-project").is_some() {
        config::configured_engine(Some(&settings))?.unwrap_or(Engine::Compose)
    } else {
        config::selected_engine(Some((&settings, &project.root)))?
    };
    project.unchanged().then_some(())?;
    Some(if engine == Engine::Native {
        Target::Native
    } else if authored {
        Target::Authored
    } else {
        Target::Legacy(project)
    })
}

pub(crate) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let target = select(cmd, exe)?;
    let native = matches!(target, Target::Native);
    let json = cmd.flag("json");
    if native && let Err(message) = settings::activated_cli_home() {
        return Some(output::failure(json, "E_CONFIG_INVALID", message));
    }
    // The TypeScript handlers validate the file target before refusing
    // Native. Data cleanup checks its nonce only after refusing Native.
    if matches!(cmd.path.as_str(), "files ls" | "files cat") && !files::valid_target(cmd)? {
        return Some(output::failure(
            json,
            "E_USAGE",
            "Provide a Compose service name and a container path.",
        ));
    }
    match target {
        Target::Native => Some(match cmd.path.as_str() {
            "files ls" | "files cat" => output::failure(
                json,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "Files are available for running Compose services.",
            ),
            "use" => output::failure(
                false,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "Remote selection currently requires the Compose backend.",
            ),
            _ => data::unsupported(cmd)?,
        }),
        _ if cmd.path == "data cleanup" && data::nonce(cmd).is_none() => {
            Some(data::invalid_nonce(json))
        }
        Target::Missing => Some(output::failure(
            json,
            "E_PROJECT_NOT_FOUND",
            "No .hack/ (or legacy .dev/) found. Run: hack init",
        )),
        Target::Authored => Some(inputs::legacy_only(json)),
        Target::Legacy(project) => match cmd.path.as_str() {
            "files ls" | "files cat" => files::browse(cmd, project),
            "use" => remotes::select(cmd, project),
            _ => data::run(cmd, project),
        },
    }
}
