//! Inspect the selected project and its local sources without opening a
//! credentials backend or executing any project-defined command.
use super::*;
use crate::{inputs, worktree};
use std::collections::BTreeSet;

fn generated(target: &Target, signal: &AtomicUsize) -> Option<(&'static str, String)> {
    let root = &target.project.root;
    let Some(repo) = worktree::repository(root, signal)? else {
        return Some(("ok", "Skipped (not a git checkout)".into()));
    };
    let super::generated::Generated {
        key,
        open,
        shared,
        files,
    } = super::generated_files(root, ".hack", signal)?;
    if !repo.unchanged(signal) || target.current().is_none() {
        return None;
    }
    if key {
        return Some(("error","The project environment key is tracked by Git. Remove it from the index and review any published history.".into()));
    }
    if open + shared + files == 0 {
        return Some(("ok", "No generated files tracked in git".into()));
    }
    let mut messages = Vec::new();
    if open > 0 {
        messages.push(format!("{open} legacy env overlay(s) are not ignored"));
    }
    if shared > 0 {
        messages.push(format!("{shared} shared legacy overlay(s) are tracked"));
    }
    if files > 0 {
        messages.push(format!(
            "{files} machine-local generated file(s) are tracked"
        ));
    }
    Some(("warn", messages.join(", ")))
}

pub(super) fn env_key(audit: &mut Audit, root: &std::path::Path, signal: &AtomicUsize) {
    let start = Instant::now();
    let (status, detail, report) = crate::upgrade::env_key_report(root, signal);
    audit.record("env key", start, status, detail)["envKey"] = report;
}

pub(super) fn inspect(target: &Target, signal: &AtomicUsize, audit: &mut Audit) {
    let start = Instant::now();
    let (status, message) = generated(target, signal)
        .unwrap_or(("warn", "Could not verify generated files in Git".into()));
    audit.record("generated files", start, status, message);
    let project = &target.project;
    env_key(audit, &project.root, signal);
    super::integrity::observe(audit, project, &target.compose.settings, signal);
    let start = Instant::now();
    let settings = &target.compose.settings;
    let metadata = config::project_env_metadata(project, settings, signal);
    let (status, message) = match metadata
        .as_ref()
        .and_then(|m| m.get("contractExists"))
        .and_then(Value::as_bool)
    {
        Some(true) => ("ok", "Layered environment configuration enabled"),
        Some(false) => (
            "warn",
            "Missing hack.env.json and no .hack/hack.env.default.yaml present",
        ),
        None if !inputs::absent(&project.dir.join("hack.env.json")) => (
            "warn",
            "Legacy environment contract detected. Run hack doctor --migrate-env-config to review migration.",
        ),
        None => (
            "error",
            "Unable to read or verify the selected environment layers. Check file types, permissions and YAML.",
        ),
    };
    audit.record("env mode", start, status, message);
    let Some(variables) = metadata.as_ref().and_then(|m| m["vars"].as_array()) else {
        return;
    };
    let start = Instant::now();
    let names = variables
        .iter()
        .filter_map(|entry| entry["services"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| {
            !matches!(*name, "global" | "host")
                && !target.compose.services.iter().any(|s| s == name)
        })
        .collect::<BTreeSet<_>>();
    if names.is_empty() {
        audit.record(
            "env overlay warnings",
            start,
            "ok",
            "No unknown service scopes detected in env config",
        );
    } else {
        audit.record(
            "env overlay warnings",
            start,
            "warn",
            format!(
                "{} environment scope(s) do not match a Compose service",
                names.len()
            ),
        );
    }
}
