//! Scope lifecycle diagnostics to the selected checkout. A pending hook
//! is evidence of a possible effect even if the project file was edited.
use crate::{cli::Invocation, launcher, output};
use std::{io, process::ExitCode};

pub(crate) const PENDING: &str = "Native host hook completion remains uncertain; startup is blocked without replay. Hook recovery is not supported in this slice. Values omitted.";

pub(crate) fn command(cmd: &Invocation, action: &str, flags: &[String]) -> Option<String> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let mut words = vec![launcher::launcher_name(&exe)?, action.to_owned()];
    for key in ["path", "project", "branch"] {
        let Some(s) = cmd.value(key) else {
            continue;
        };
        let assignment = s.trim_start().split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && name.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_alphabetic() || b == b'_' || i > 0 && b.is_ascii_digit()
                })
        });
        if assignment
            || (key != "path"
                && !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-./".contains(&b)))
        {
            return None;
        }
        words.push(format!("--{key}={s}"));
    }
    words.extend_from_slice(flags);
    Some(launcher::single_line(
        &words.iter().map(String::as_str).collect::<Vec<_>>(),
    ))
}

pub(crate) fn blocked(cmd: &Invocation, message: &str) -> io::Result<ExitCode> {
    if cmd.flag("json") || !matches!(cmd.path.as_str(), "up" | "restart") {
        return output::failure(cmd.flag("json"), "E_LIFECYCLE_FAILED", message);
    }
    let mut text = String::from(
        "! lifecycle  native hook may have run (recovery unavailable)\n  startup is blocked without replay · inspect the saved state",
    );
    if let Some(command) = command(cmd, "ps", &[]) {
        text.push_str(&format!(". run:\n  {command}"));
    }
    output::diagnostic(&text);
    Ok(ExitCode::FAILURE)
}
mod child;
#[cfg(direct_authored)]
pub(crate) mod direct;

use super::endpoint::Consumer;
use crate::{config::GraphPlan, process};
use hack_config_compiler::{
    environment::EnvironmentBinding,
    host::HostHook,
    model::{Command as InvocationCommand, EnvironmentValue},
};
use std::{path::Path, process::Command};

use crate::config::environment_name::portable;

pub(super) const UNSUPPORTED: &str = "Native Compose host hooks require finite lifecycle commands and complete selected host bindings; values omitted.";

pub(super) fn supported(graph: &GraphPlan, hooks: &[HostHook]) -> bool {
    supported_for(graph, hooks, Consumer::ComposeHook)
}

fn supported_for(graph: &GraphPlan, hooks: &[HostHook], consumer: Consumer) -> bool {
    let reports = graph.environment().host.as_ref();
    hooks.iter().all(|hook| {
        reports
            .and_then(|m| m.get(&hook.name))
            .is_some_and(|report| {
                hook.environment.keys().all(|s| portable(s.as_bytes()))
                    && report.bindings.iter().all(|(dest, b)| {
                        portable(dest.as_bytes())
                            && (!matches!(b, EnvironmentBinding::Endpoint { .. })
                                || super::endpoint::url(b, consumer).is_ok())
                    })
            })
    })
}

fn prepared(
    graph: &GraphPlan,
    root: &Path,
    hook: &HostHook,
    consumer: Consumer,
) -> Option<Command> {
    let bindings = &graph.environment().host.as_ref()?.get(&hook.name)?.bindings;
    let values = graph.hook_values(hook)?;
    let mut command = match &hook.command {
        InvocationCommand::Exec { exec } => {
            let (bin, args) = exec.split_first()?;
            let mut command = process::tool(bin);
            command.args(args);
            command
        }
        InvocationCommand::Shell { shell } => {
            let mut command = process::tool("/bin/sh");
            command.arg("-c").arg(shell);
            command
        }
    };
    command.current_dir(root.join(&hook.cwd));
    for (key, _) in std::env::vars_os() {
        if !portable(key.as_encoded_bytes()) {
            command.env_remove(key);
        }
    }
    for (key, directive) in &hook.environment {
        if matches!(directive, EnvironmentValue::Unset { .. }) {
            command.env_remove(key);
        }
    }
    for (dest, binding) in bindings {
        let value = match binding {
            EnvironmentBinding::Endpoint { .. } => super::endpoint::url(binding, consumer).ok()?,
            _ => super::start::render::binding(binding, &values)?,
        };
        if value.contains('\0') {
            return None;
        }
        command.env(dest, value);
    }
    for key in process::KEY_MATERIAL {
        command.env_remove(key);
    }
    Some(command)
}

pub(super) fn prepare(graph: &GraphPlan, root: &Path, hooks: &[HostHook]) -> Option<Vec<Command>> {
    prepare_for(graph, root, hooks, Consumer::ComposeHook)
}

fn prepare_for(
    graph: &GraphPlan,
    root: &Path,
    hooks: &[HostHook],
    consumer: Consumer,
) -> Option<Vec<Command>> {
    hooks
        .iter()
        .map(|h| prepared(graph, root, h, consumer))
        .collect()
}

pub(super) use child::execute;

pub(super) enum Failure {
    Exited { code: u8, hint: Option<String> },
    Down(u8),
    After(u8),
    Uncertain,
    Changed,
}

impl Failure {
    pub(super) fn reason(&self) -> (&'static str, &'static str, Option<&'static str>) {
        match self {
            Self::Down(_) => (
                "E_LIFECYCLE_FAILED",
                "Native host down hook failed; stop remains incomplete and saved ownership is retained. Values omitted.",
                None,
            ),
            Self::After(_) => (
                "E_LIFECYCLE_FAILED",
                "Native host after hook failed; startup remains incomplete and saved ownership is retained. Values omitted.",
                None,
            ),
            Self::Uncertain => (
                "E_LIFECYCLE_FAILED",
                "Native host hook completion is uncertain; startup is blocked without replay. Hook recovery is not supported in this slice. Values omitted.",
                None,
            ),
            Self::Changed => (
                "E_CONFIG_INVALID",
                "Native project identity or hook selection changed during before hooks; no engine startup ran. Values omitted.",
                None,
            ),
            Self::Exited { code: 80, .. } => (
                "E_LIFECYCLE_HUMAN_REQUIRED",
                "Native host before hook requires human action; no engine startup ran.",
                None,
            ),
            Self::Exited { .. } => (
                "E_LIFECYCLE_FAILED",
                "Native host before hook failed; no engine startup ran.",
                None,
            ),
        }
    }

    pub(super) fn show(&self, cmd: &Invocation) -> io::Result<ExitCode> {
        let (kind, message, _) = self.reason();
        match self {
            Self::Down(code) => {
                let suffix = if cmd.flag("remove-data") {
                    " --remove-data removed nothing: data is removed only after a confirmed stop."
                } else {
                    ""
                };
                let message = format!("{message}{suffix}");
                if cmd.flag("json") {
                    output::failure(true, kind, &message)?;
                } else {
                    output::diagnostic(&message);
                }
                Ok(ExitCode::from(*code))
            }
            Self::After(code) => {
                if cmd.flag("json") {
                    output::failure(true, kind, message)?;
                } else {
                    let mut text = format!(
                        "! lifecycle  hook failed (after, exit {code})\n  stop the retained services, then fix the failing hook and retry this start"
                    );
                    if let Some(s) = command(cmd, "down", &["--recover".into()]) {
                        text.push_str(&format!(". run:\n  {s}"));
                    }
                    output::diagnostic(&text);
                }
                Ok(ExitCode::from(*code))
            }
            Self::Uncertain => blocked(cmd, message),
            Self::Changed => output::failure(cmd.flag("json"), kind, message),
            Self::Exited { code, hint } => {
                if cmd.flag("json") {
                    let mut detail = serde_json::json!({"exitCode":code,"phase":"before"});
                    if *code == 80 {
                        detail["humanActionRequired"] = true.into();
                        detail["retryable"] = false.into();
                        if let Some(hint) = hint {
                            detail["hint"] = hint.as_str().into();
                        }
                    }
                    let extra = hint.as_deref().unwrap_or("Values omitted.");
                    output::with_detail(true, kind, &format!("{message} {extra}"), detail)?;
                } else if *code == 80 {
                    let next = hint
                        .as_ref()
                        .map(|s| format!("do not retry automatically. {s}"))
                        .unwrap_or_else(|| {
                            "a person must complete the required step before retrying".to_owned()
                        });
                    output::diagnostic(&format!(
                        "! lifecycle  human action required (before, exit 80)\n  {next}"
                    ));
                } else {
                    let mut flags = Vec::new();
                    if cmd.flag("detach") {
                        flags.push("--detach".to_owned());
                    }
                    if let Some(overlay) = cmd.value("env") {
                        flags.push(format!(
                            "--env={}",
                            crate::config::overlay(overlay)
                                .flatten()
                                .as_deref()
                                .unwrap_or("base")
                        ));
                    }
                    if let Some(raw) = cmd.value("profile") {
                        let names: Vec<_> = raw
                            .split(',')
                            .map(crate::settings::trim)
                            .filter(|s| !s.is_empty())
                            .collect();
                        if !names.is_empty() {
                            flags.push(format!("--profile={}", names.join(",")));
                        }
                    }
                    let mut text = format!(
                        "! lifecycle  hook failed (before, exit {code})\n  fix the failing hook and retry this start"
                    );
                    if let Some(s) = command(cmd, "up", &flags) {
                        text.push_str(&format!(". run:\n  {s}"));
                    }
                    output::diagnostic(&text);
                }
                Ok(ExitCode::from(*code))
            }
        }
    }
}
