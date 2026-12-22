//! Doctor shares project selection, validation and image rules with config validate.
use super::*;
use crate::{inputs::Authored, project::Project};
use std::{path::PathBuf, sync::atomic::AtomicUsize};

pub(crate) struct NativeCheck {
    pub root: PathBuf,
    pub source: &'static str,
    pub status: &'static str,
    pub detail: String,
}

pub(crate) fn native_check(
    cmd: &Invocation,
    exe: &Path,
    signal: &AtomicUsize,
) -> Option<NativeCheck> {
    if env::var_os("HACK_CONFIG_COMPILER_BINARY").is_some() {
        return None;
    }
    let project = Project::select(cmd).ok()?;
    let file = Authored::selected_path(&project, Project::input_start(cmd)?)?;
    let selection = resolve::prepare(cmd, &[], signal, None)?;
    if project.root != selection.root
        || !project.unchanged()
        || selected_engine(Some((&selection.input, &selection.root)))? != Engine::Native
    {
        return None;
    }
    let source = if crate::settings::var("HACK_RUNTIME_BACKEND")? == "native" {
        "environment"
    } else if selection.input.pointer("/runtime/engine").is_some() {
        "project"
    } else if configured_engine(None)?.is_some() {
        "global"
    } else {
        "default"
    };
    let mut problem = None;
    let result = bundle::check_with(exe, signal, |code, _| {
        problem = Some(code);
        Ok(ExitCode::FAILURE)
    });
    let (status, detail) = if result.is_some() {
        (
            "warn",
            format!(
                "Could not validate the native file ({}). Run hack config validate for details.",
                problem.unwrap_or("E_COMPILER_RESPONSE")
            ),
        )
    } else {
        match selection.result {
            ResolveResult::Failure { diagnostics, .. } => (
                "warn",
                format!(
                    "{} does not validate ({} problem(s)). Run hack config validate for details.",
                    file.display(),
                    diagnostics.len()
                ),
            ),
            ResolveResult::Success { plan, .. } => {
                let images =
                    images::inspect(&plan, admission(Engine::Native, exe).unwrap_or(false));
                if let Some(first) = images.first() {
                    (
                        "warn",
                        format!(
                            "{}: {} Run hack config validate for details.",
                            first.code,
                            images::sentences(&images).join(" ")
                        ),
                    )
                } else {
                    ("ok", format!("{} is valid.", file.display()))
                }
            }
        }
    };
    Some(NativeCheck {
        root: selection.root,
        source,
        status,
        detail,
    })
}
