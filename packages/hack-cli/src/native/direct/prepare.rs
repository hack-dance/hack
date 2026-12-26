//! Project discovery precedes any runtime mutation. A missing home is a
//! first run only for an unambiguous checkout without retained native state.
use super::{
    Client, Compose, Invocation, Project, RuntimeFile, Task, config, input, interrupted_exit,
    review::Options, runtime_command, submit::Launch,
};
use crate::{
    inputs::absent,
    saved::{Directory, direct::Run},
    settings,
};
use hack_runtime_core::Candidate;
use serde::Deserialize;
use serde_json::Value;
use std::{env, fs, path::Path, time::Duration};

pub(super) fn supported(cmd: &Invocation) -> bool {
    let mut flags = vec![
        "path",
        "project",
        "branch",
        "json",
        "no-interactive",
        "timings",
        "timings-file",
    ];
    match cmd.path.as_str() {
        "down" => flags.push("recover"),
        "restart" => flags.extend(["env", "profile", "wait"]),
        "up" => flags.extend([
            "env",
            "profile",
            "wait",
            "detach",
            "always",
            "offline",
            "refresh-images",
        ]),
        _ => return false,
    }
    cmd.only(&flags)
        && !(cmd.flag("refresh-images") && cmd.flag("offline"))
        && !cmd
            .value("branch")
            .is_some_and(|b| b.is_empty() || b.len() > 256 || b.chars().any(char::is_control))
        && !cmd
            .value("env")
            .is_some_and(|s| settings::trim(s).is_empty())
}

pub(super) fn first(project: &Project) -> Option<()> {
    let root = Directory::hold(&project.root, false)?;
    let dir = Directory::hold(&project.dir, false)?;
    let path = project.dir.join(".internal");
    if project.dir != project.root.join(".hack") {
        return None;
    }
    if !absent(&path) {
        let internal = Directory::hold(&path, false)?;
        for item in fs::read_dir(&path).ok()? {
            if item
                .ok()?
                .file_name()
                .to_str()?
                .to_ascii_lowercase()
                .starts_with("native")
            {
                return None;
            }
        }
        internal.check()?;
    }
    root.check()?;
    dir.check()
}

pub(super) fn helpers(binary: &Path) -> Option<()> {
    let dir = binary.parent()?;
    for name in ["hack-vmm", "hack-image-store", "hack-vm-agent"] {
        RuntimeFile::open(&dir.join(name))?;
    }
    Some(())
}

pub(super) fn home(client: &Client<'_>) -> Option<()> {
    #[derive(Deserialize)]
    struct Prepared {
        prepared: bool,
    }
    (client.validate)()?;
    if absent(client.home) {
        first(client.project)?;
    }
    client.pin.check(client.binary)?;
    helpers(client.binary)?;
    if interrupted_exit(client.signal).is_some() {
        return None;
    }
    let mut command = runtime_command(
        client.binary,
        client.home,
        &["direct-vmm", "prepare-home", "--json"],
    )
    .ok()?;
    command.current_dir(&client.project.root);
    let result = Task::capture_bounded(
        &mut command,
        &[],
        client.signal,
        Duration::from_secs(30),
        4096,
        16384,
    )
    .ok()?;
    if !result.status.success()
        || !serde_json::from_slice::<Prepared>(&result.stdout)
            .ok()?
            .prepared
    {
        return None;
    }
    client.pin.check(client.binary)?;
    Directory::hold(client.home, true)?;
    (client.validate)()
}

const TIMEOUT_ENV: &str = "HACK_NATIVE_START_TIMEOUT_SECONDS";
const TIMEOUT_PROJECT: &str = "native.startTimeoutSeconds in .hack/hack.config.json";
const MAX_SECONDS: u64 = 600;
pub(super) const MAX_START_MS: u64 = MAX_SECONDS * 1000;
pub(super) const MAX_RESTART_MS: u64 = 300_000;

fn read_timeout(config: &Value, raw: &str) -> Result<u64, &'static str> {
    let seconds = if raw.is_empty() {
        match config
            .get("native")
            .and_then(|n| n.get("startTimeoutSeconds"))
        {
            Some(value) => {
                let n = value
                    .as_f64()
                    .filter(|v| v.fract() == 0.0 && (60.0..=MAX_SECONDS as f64).contains(v))
                    .ok_or(TIMEOUT_PROJECT)?;
                n as u64
            }
            None => 300,
        }
    } else {
        if !raw.bytes().all(|c| c.is_ascii_digit()) {
            return Err(TIMEOUT_ENV);
        }
        raw.parse::<u64>()
            .ok()
            .filter(|n| (60..=MAX_SECONDS).contains(n))
            .ok_or(TIMEOUT_ENV)?
    };
    Ok(seconds * 1000)
}

pub(super) fn timeout(config: &Value) -> Result<u64, &'static str> {
    let host = env::var_os(TIMEOUT_ENV).unwrap_or_default();
    read_timeout(config, host.to_str().ok_or(TIMEOUT_ENV)?)
}

fn inactive_settings(config: &Value) -> Option<()> {
    crate::config::legacy::local_integrations(config)?;
    if let Some(internal) = config.get("internal") {
        internal
            .as_object()?
            .iter()
            .all(|(k, v)| matches!(k.as_str(), "dns" | "tls") && v.as_bool() == Some(false))
            .then_some(())?;
    }
    Some(())
}

pub(super) fn ordinary(config: &Value) -> Option<()> {
    crate::compose::ordinary_config(config)?;
    inactive_settings(config)?;
    // The Native path validates the minimum version and declarations. It
    // does not select a Compose remote or run its checks and login steps.
    crate::config::legacy::prerequisites::validate(config).ok()?;
    crate::compose::NativeHooks::supported(config)?;
    if let Some(open) = config.get("open")
        && open.as_object()?.keys().any(|key| key != "prefer")
    {
        return None;
    }
    if let Some(sessions) = config.get("sessions")
        && !sessions.as_object()?.iter().all(|(key, mode)| {
            key == "mux" && matches!(mode.as_str(), Some("auto" | "tmux" | "none"))
        })
    {
        return None;
    }
    // These timeouts belong to Docker Compose. The VM uses native.startTimeoutSeconds.
    if let Some(compose) = config.get("compose")
        && !compose.as_object()?.iter().all(|(key, value)| {
            matches!(
                key.as_str(),
                "startupTimeoutMs" | "startupCeilingMs" | "downTimeoutSeconds"
            ) && value.is_u64()
        })
    {
        return None;
    }
    // Native reads guest buffers. Only Compose runs Loki retention or
    // deletion after down, even when both engines use the same settings.
    if let Some(logs) = config.get("logs")
        && !logs
            .as_object()?
            .iter()
            .all(|(key, value)| match key.as_str() {
                "follow_backend" | "snapshot_backend" => {
                    matches!(value.as_str(), Some("compose" | "loki"))
                }
                "clear_on_down" => value.is_boolean(),
                "retention_period" => value.is_string(),
                _ => false,
            })
    {
        return None;
    }
    if config.as_object()?.keys().any(|k| {
        !matches!(
            k.as_str(),
            "$schema"
                | "name"
                | "dev_host"
                | "alias_host"
                | "ownership"
                | "localDirectories"
                | "controlPlane"
                | "internal"
                | "oauth"
                | "open"
                | "sessions"
                | "compose"
                | "defaultEnvConfig"
                | "default_env_config"
                | "min_cli_version"
                | "requires"
                | "tools"
                | "runtime"
                | "native"
                | "worktree"
                | "logs"
                | "lifecycle"
                | "startup"
                | "env"
        )
    }) {
        return None;
    }
    if let Some(native) = config.get("native") {
        use hack_runtime_core::project::source_budget::MAXIMUM_LIMIT_MIB;
        for (key, value) in native.as_object()? {
            match key.as_str() {
                "startTimeoutSeconds" => {}
                // The normalized plan reads the limit from this same project
                // file. Shared binds do not capture a source archive.
                "sourceLimitMiB" if (1..=MAXIMUM_LIMIT_MIB).contains(&value.as_u64()?) => {}
                _ => return None,
            }
        }
    }
    if let Some(runtime) = config.get("runtime")
        && runtime.as_object()?.keys().any(|k| k != "engine")
    {
        return None;
    }
    Some(())
}

pub(super) fn fresh_inputs(
    project: &Project,
    home: &Path,
    compose: &Compose,
    build: Option<&BuildPlan>,
) -> Option<()> {
    ordinary(&compose.settings)?;
    let (original, doc) = input::document(project)?;
    // A disabled service can still point at the pre-migration store.
    // Check the raw document before prepare-home, then again on acquisition.
    if compose.retained_file_store() {
        input::guest_inputs(project, &doc)?;
    }
    let admissible = match build {
        Some(plan) => original == plan.original,
        None => input::no_builds(&doc)?,
    };
    if !admissible
        || !absent(&project.dir.join("native"))
        || [
            "HACK_NATIVE_ADAPTATION",
            "HACK_NATIVE_DEPENDENCIES",
            "HACK_NATIVE_INTERNAL_HOSTS",
        ]
        .iter()
        .any(|k| env::var_os(k).is_some())
    {
        return None;
    }
    https_port(project, home, compose)?;
    Some(())
}

pub(super) fn https_port(project: &Project, home: &Path, compose: &Compose) -> Option<Option<u16>> {
    https_for(project, home, &compose.name)
}
pub(super) fn https_for(project: &Project, home: &Path, name: &str) -> Option<Option<u16>> {
    use crate::native::https::{self, Https};
    match https::select(&project.root, Some(name), || Some(home.into()))? {
        Https::Absent => Some(None),
        Https::Port(port) => Some(Some(port)),
        Https::Invalid => None,
    }
}

pub(super) struct Selectors {
    pub overlay: Option<Option<String>>,
    pub profiles: Option<Vec<String>>,
}
pub(super) fn selectors(cmd: &Invocation) -> Option<Selectors> {
    let overlay = match cmd.value("env") {
        Some(raw) => Some(config::overlay(raw)?),
        None => None,
    };
    let profiles = cmd
        .value("profile")
        .map(|raw| {
            raw.split(',')
                .map(settings::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());
    Some(Selectors { overlay, profiles })
}

fn retained_selectors(cmd: &Invocation, retained: Option<&Run>) -> Option<Selectors> {
    let Selectors {
        mut overlay,
        mut profiles,
    } = selectors(cmd)?;
    if let Some(run) = retained {
        if overlay
            .as_ref()
            .is_some_and(|choice| choice != &run.effective_env_name)
        {
            return None;
        }
        overlay = Some(run.effective_env_name.clone());
        if profiles.is_none() {
            profiles = Some(run.profiles.clone());
        }
    }
    Some(Selectors { overlay, profiles })
}

/// The profiles this start would use, including a selection from the project's
/// environment, with a wildcard already expanded.
pub(super) fn active_profiles(
    cmd: &Invocation,
    client: &Client<'_>,
    retained: Option<&Run>,
) -> Option<Vec<String>> {
    let selected = retained_selectors(cmd, retained)?;
    input::profiles(
        client.project,
        &crate::native::selected_cli_home()?,
        selected.overlay,
        selected.profiles.as_deref(),
        client.signal,
    )
}

/// Before preparing a home, settle the same profile and managed-file
/// selection used for review. Keep no values from this preliminary read.
pub(super) struct BuildPlan {
    original: String,
    profiles: Vec<String>,
    builds: input::build::Builds,
}

impl BuildPlan {
    pub(super) fn inspect(
        cmd: &Invocation,
        client: &Client<'_>,
        retained: Option<&Run>,
    ) -> Option<Option<Self>> {
        let project = client.project;
        if input::supported(project)? {
            return Some(None);
        }
        let home = crate::native::selected_cli_home()?;
        let selected = retained_selectors(cmd, retained)?;
        let profiles = input::profiles(
            project,
            &home,
            selected.overlay.clone(),
            selected.profiles.as_deref(),
            client.signal,
        )?;
        let mut input = input::Input::read(
            project,
            &home,
            selected.overlay,
            &profiles,
            input::Target::Project,
            client.signal,
        )?;
        let source = input.compose_mut()?;
        Some(Some(Self {
            original: std::mem::take(&mut source.original),
            profiles,
            builds: std::mem::take(&mut source.builds),
        }))
    }

    pub(super) fn check(&self, review: &super::review::Review) -> Option<()> {
        let source = review.input.compose()?;
        (source.original == self.original
            && review.profiles == self.profiles
            && source.builds == self.builds)
            .then_some(())
    }
}

pub(super) fn launch<'a>(
    cmd: &Invocation,
    client: &'a Client<'a>,
    name: &'a str,
    settings: &Value,
    settings_home: &'a Path,
    retained: Option<&Run>,
    candidate: &'a Candidate,
) -> Option<Launch<'a>> {
    let Selectors { overlay, profiles } = retained_selectors(cmd, retained)?;
    let options = Options {
        purpose: super::review::Purpose::Launch,
        project: client.project,
        settings_home,
        name,
        branch: client.branch,
        overlay,
        profiles,
        https: https_for(client.project, client.home, name)?,
        metadata: true,
    };
    Some(Launch {
        candidate,
        options,
        shared_source: true,
        timeout_ms: timeout(settings).ok()?,
        tag_mode: if cmd.flag("offline") {
            Some("offline")
        } else if cmd.flag("refresh-images") {
            Some("refresh")
        } else {
            None
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn direct_start_uses_whole_seconds_and_host_precedence() {
        let config = |n: Value| json!({"native":{"startTimeoutSeconds":n}});
        assert_eq!(read_timeout(&json!({}), ""), Ok(300_000));
        for invalid in [
            json!(59),
            json!(601),
            json!(400.5),
            json!("60"),
            Value::Null,
            json!(true),
        ] {
            let project = config(invalid);
            assert_eq!(read_timeout(&project, ""), Err(TIMEOUT_PROJECT));
            assert_eq!(read_timeout(&project, "0600"), Ok(MAX_START_MS));
        }
        for n in [60, 300, 301, 600] {
            assert_eq!(read_timeout(&config(json!(n)), ""), Ok(n * 1000));
            assert_eq!(read_timeout(&json!({}), &n.to_string()), Ok(n * 1000));
        }
        assert_eq!(read_timeout(&config(json!(600.0)), ""), Ok(MAX_START_MS));
        for raw in [
            "+60",
            " 60",
            "60 ",
            "60.0",
            "60\n",
            "1e2",
            "599999",
            "59",
            "601",
            "18446744073709551616",
        ] {
            assert_eq!(read_timeout(&config(json!(60)), raw), Err(TIMEOUT_ENV));
        }
    }
}
