//! Shared literal foreground selection. Finish resolving the command,
//! including all child arguments, before emitting output or writing state.
use super::{Error, freshness, target::Selection, usage::Update};
use crate::{cli::Invocation, project::Project, settings};
use hack_runtime_core::Hex;
use indexmap::IndexSet;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
};

/// Stored internal overrides are scoped to both checkout and instance.
pub(crate) fn internal_store(dir: &Path, branch: Option<&str>) -> Option<PathBuf> {
    let name: String = dir
        .parent()?
        .file_name()?
        .to_str()?
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(c) if c.is_ascii_alphanumeric() || b"._-".contains(&c) => c as char,
            _ => '_',
        })
        .collect();
    let digest = format!("{:x}", Hex(Sha256::digest(dir.to_str()?.as_bytes())));
    Some(
        settings::home()?
            .join("compose-overrides")
            .join(format!("{name}-{}", &digest[..16]))
            .join(format!("{}.yml", branch.unwrap_or("@base"))),
    )
}

pub(super) fn profile_list(raw: &str) -> IndexSet<String> {
    raw.split(',')
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Selection {
    /// A managed override, including an empty value, wins over the shell.
    pub(super) fn current_profiles(&self) -> Option<IndexSet<String>> {
        if let Some(value) = self.globals.get("COMPOSE_PROFILES") {
            return Some(profile_list(value));
        }
        Some(profile_list(&settings::var("COMPOSE_PROFILES")?))
    }

    pub(super) fn active_profiles(&self, cmd: &Invocation) -> Option<IndexSet<String>> {
        let requested = profile_list(cmd.value("profile").unwrap_or_default());
        if requested.is_empty() {
            self.current_profiles()
        } else {
            Some(requested)
        }
    }

    /// A new start does not retire containers outside its active profiles.
    /// Include those profiles in the next launch record and in a full stop.
    pub(super) fn prior_profiles(&self) -> IndexSet<String> {
        self.launch
            .selected
            .iter()
            .flat_map(|s| s.profiles.iter().cloned())
            .collect()
    }

    pub(super) fn usage(&self) -> Option<Option<Update>> {
        match self.instance.branch.as_deref() {
            Some(slug) => Some(Some(Update::prepare(&self.project, slug)?)),
            None => Some(None),
        }
    }

    /// The worktree notice precedes the usage attempt. Neither operation
    /// may be replayed by transferring the request to another handler.
    pub(super) fn record_usage(&self, update: Update, signal: &AtomicUsize) -> std::io::Result<()> {
        use crate::{output::stream, process::interrupted_exit};
        if let Some(message) = self.instance.notice_text() {
            stream::line(std::io::stderr(), &message, signal)?;
        }
        if interrupted_exit(signal).is_none()
            && let Some(message) = update.record()
        {
            stream::line(std::io::stderr(), &message, signal)?;
        }
        Ok(())
    }

    pub(super) fn foreground<'a>(
        cmd: &'a Invocation,
        signal: &AtomicUsize,
    ) -> Option<Result<(Self, &'a str), Error>> {
        if !cmd.only(&[
            "path",
            "project",
            "branch",
            "expect-compose-project",
            "profile",
            "workdir",
            "env",
            "no-interactive",
            "detach",
            "json",
            "request-key",
            "timeout-ms",
            "stall-after-ms",
            "capture",
            "@service",
            "@cmd",
        ]) || settings::var("HACK_AUTOSTART_LOGIN")? == "1"
            || (cmd.value("project").is_some() && settings::pending_candidate())
        {
            return None;
        }
        let service = settings::trim(cmd.value("@service")?);
        if !freshness::service_name(service)
            || (cmd.path == "exec" && cmd.values("@cmd").next()?.is_empty())
        {
            return None;
        }
        if cmd.path == "run" && cmd.value("expect-compose-project").is_some() {
            return None;
        }
        let project = Project::select(cmd).ok()?;
        let mut selection = match Selection::prepare(cmd, project, signal)? {
            Ok(value) => value,
            Err(error) => return Some(Err(error)),
        };
        if let Err(error) = selection.plan_delivery(cmd, signal) {
            return Some(Err(error));
        }
        // Dynamic names can require a separate engine probe before
        // the saved launch can be selected.
        if selection.compose.name.contains('$')
            || std::env::var_os("COMPOSE_PROJECT_NAME").is_some_and(|s| !s.is_empty())
            || selection
                .globals
                .get("COMPOSE_PROJECT_NAME")
                .is_some_and(|s| !s.is_empty())
            || !selection.compose.services.iter().any(|s| s == service)
        {
            return None;
        }
        Some(Ok((selection, service)))
    }

    pub(super) fn detached(
        &self,
        cmd: &Invocation,
        compose: &Command,
        env: &super::managed::Values,
    ) -> Option<Option<Box<crate::background::Plan>>> {
        if !cmd.flag("detach") {
            return Some(None);
        }
        let plan = crate::background::Plan::prepare(
            cmd,
            &self.project,
            self.instance.branch.as_deref(),
            &self.compose.name,
            compose,
            env,
        )?;
        Some(Some(Box::new(plan)))
    }

    pub(super) fn compose_command(
        &self,
        cmd: &Invocation,
        signal: &AtomicUsize,
        name: Option<&str>,
        extra: &[PathBuf],
    ) -> Command {
        let mut docker = self.client(signal).compose(name);
        for file in extra {
            docker.arg("-f").arg(file);
        }
        for profile in profile_list(cmd.value("profile").unwrap_or_default()) {
            docker.args(["--profile", &profile]);
        }
        docker
    }
}

pub(super) fn arguments(docker: &mut Command, cmd: &Invocation, service: &str) {
    if let Some(dir) = cmd
        .value("workdir")
        .map(settings::trim)
        .filter(|s| !s.is_empty())
    {
        docker.args(["-w", dir]);
    }
    docker.arg(service).args(cmd.values("@cmd"));
}
