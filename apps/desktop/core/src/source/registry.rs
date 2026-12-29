//! Recover saved names when this user's compatible hackd explicitly
//! declines its inventory. A registry read cannot supply runtime targets.
use super::{
    CliRunner, DaemonApiStatus, DaemonClient, LiveSource, ProjectsPayload, checked_daemon_runner,
    read_daemon_status,
};
use crate::{daemon::DaemonError, models::ProjectRow};
use serde::Deserialize;

#[derive(Deserialize)]
struct Registry {
    observe: bool,
    runtime_requested: bool,
    include_global: bool,
    include_unregistered: bool,
    filter: Option<String>,
    projects: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    name: String,
    status: String,
    backend: String,
}

impl Registry {
    fn saved(self) -> Option<ProjectsPayload> {
        if !self.observe
            || self.runtime_requested
            || self.include_global
            || self.include_unregistered
            || self.filter.is_some()
        {
            return None;
        }
        let mut projects = Vec::new();
        for entry in self.projects {
            if entry.status == "missing" {
                continue;
            }
            if entry.name.trim().is_empty()
                || entry.name.chars().any(|c| {
                    c.is_control() || matches!(c,'\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
                || !matches!(entry.backend.as_str(), "native" | "compose" | "unknown")
                || entry.status == "unregistered"
            {
                return None;
            }
            // Do not import paths, service commands, timestamps, branch
            // targets or runtime health from an offline observation.
            projects.push(ProjectRow {
                name: entry.name,
                status: "unknown".into(),
                runtime_status: Some("unknown".into()),
                backend: Some(entry.backend),
                checkout_verified: Some(false),
                ..ProjectRow::default()
            });
        }
        // A declined snapshot and an empty registry can't prove a live empty list.
        (!projects.is_empty()).then_some(ProjectsPayload {
            registry_only: true,
            projects,
            ..ProjectsPayload::default()
        })
    }
}

pub(super) fn recover(
    error: &DaemonError,
    runner: &CliRunner,
    client: &DaemonClient,
    daemon: &DaemonApiStatus,
    version: &str,
) -> Option<ProjectsPayload> {
    let DaemonError::Http { status: 503, body } = error else {
        return None;
    };
    if body != r#"{"error":"inventory_unavailable"}"#
        || daemon.status != "ok"
        || daemon.version != version
    {
        return None;
    }
    let pid = daemon.pid.filter(|p| *p > 0)?;
    let checked = checked_daemon_runner(&runner.fixed())
        .ok()?
        .with_cwd(crate::doctor::neutral_dir(&["/".into()])?);
    // With no explicit backend the preview launcher can use the shared
    // Compose registry for "projects" but the private socket for "daemon".
    // Use the private selection for both reads and verify it against the
    // responding daemon. Respect an explicit selection from the caller.
    let checked = if checked.env_value("HACK_RUNTIME_BACKEND").is_none()
        && !semver::Version::parse(version).ok()?.pre.is_empty()
    {
        LiveSource::native_runner(&checked)
    } else {
        checked
    };
    let same_owner = || {
        let status = read_daemon_status(&checked, LiveSource::DAEMON_STATUS).ok()?;
        (status["running"] == true
            && status["api_compatible"] == true
            && status["stale"] != true
            && status["pid"] == pid
            && status["version"] == version
            && status["cli_version"] == version
            && status["socket_path"].as_str()? == client.socket().to_str()?)
        .then_some(())
    };
    same_owner()?;
    let listing = checked
        .run_schema_json::<Registry>(
            &["projects", "--observe", "--json"],
            None,
            LiveSource::READ,
            "hack.projects.observe.v1",
        )
        .ok()?
        .saved()?;
    same_owner()?;
    Some(listing)
}
