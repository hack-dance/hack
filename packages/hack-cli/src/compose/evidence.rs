//! Read the same Docker evidence used by standard release selection. An
//! incomplete inventory is never evidence that a checkout has no data.
use super::{
    client::{Client, PROTOCOL},
    foreground::internal_store,
    ownership,
    target::Selection,
};
use crate::{
    cli::Invocation, host::Program, inputs::absent, process::Task, project::Project, settings,
    standard::Refusal,
};
use serde_yaml_ng::Value;
use std::{
    env, fs,
    path::Path,
    time::{Duration, Instant},
};

fn capture(client: &Client, args: &[&str], end: Instant, limit: usize) -> Option<String> {
    let mut command = client.transport()?;
    command.args(args);
    let mut command = Program::isolated(&command)?;
    let remaining = end.checked_duration_since(Instant::now())?;
    let result = Task::capture_bounded(
        &mut command,
        &[],
        client.signal,
        remaining.min(Duration::from_millis(1500)),
        limit,
        4096,
    )
    .ok()?;
    if !result.status.success() || !result.stderr.is_empty() {
        return None;
    }
    Some(settings::trim(std::str::from_utf8(&result.stdout).ok()?).to_owned())
}

fn daemon(client: &Client, end: Instant) -> Option<String> {
    let id = capture(client, &["info", "--format", "{{.ID}}"], end, 1024)?;
    (id != "null"
        && (4..=160).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":-".contains(&b)))
    .then_some(id)
}

fn version(raw: &str) -> bool {
    let raw = raw.strip_prefix('v').unwrap_or(raw);
    let version = match raw.split_once(['-', '+']) {
        None => raw,
        Some((version, suffix))
            if !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b)) =>
        {
            version
        }
        _ => return false,
    };
    let mut parts = version.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    number(major)
        && !major.starts_with('0')
        && major != "1"
        && parts.next().is_some_and(number)
        && parts.next().is_some_and(number)
        && parts.next().is_none()
}

fn plain_name(name: &str) -> bool {
    name.len() <= 255
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}
fn declared(model: &Value, name: &str) -> Option<Vec<String>> {
    if !plain_name(name) || model.get("include").is_some() {
        return None;
    }
    for service in model.get("services")?.as_mapping()?.values() {
        if service.as_mapping()?.contains_key("extends") {
            return None;
        }
    }
    let mut volumes = Vec::new();
    let Some(defs) = model.get("volumes").filter(|v| !v.is_null()) else {
        return Some(volumes);
    };
    for (key, definition) in defs.as_mapping()? {
        let key = key.as_str()?;
        if !(1..=251).contains(&key.len())
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return None;
        }
        if !definition.is_null() {
            let config = definition.as_mapping()?;
            if config
                .get("external")
                .is_some_and(|v| v.as_bool() != Some(false))
                || config
                    .get("driver")
                    .is_some_and(|v| v.as_str() != Some("local"))
                || config
                    .get("driver_opts")
                    .is_some_and(|v| v.as_mapping().is_none_or(|m| !m.is_empty()))
            {
                return None;
            }
        }
        let resolved = match definition.get("name").filter(|v| !v.is_null()) {
            Some(value) => value.as_str()?.to_owned(),
            None => format!("{name}_{key}"),
        };
        if !plain_name(&resolved) {
            return None;
        }
        volumes.push(resolved);
    }
    volumes.sort();
    Some(volumes)
}

fn no_additions(s: &Selection) -> Option<()> {
    let dir = &s.project.dir;
    let branch = s.instance.branch.as_deref();
    if !absent(&internal_store(dir, branch)?) {
        return None;
    }
    for key in ["COMPOSE_FILE", "COMPOSE_ENV_FILES"] {
        if env::var_os(key).is_some_and(|v| !v.is_empty())
            || s.globals.get(key).is_some_and(|v| !v.is_empty())
        {
            return None;
        }
    }
    for path in [dir.to_owned(), dir.join(".internal")] {
        if absent(&path) {
            continue;
        }
        if !path.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        for entry in fs::read_dir(path).ok()? {
            let file = entry
                .ok()?
                .file_name()
                .into_string()
                .ok()?
                .to_ascii_lowercase();
            if (file.starts_with("compose.") || file.starts_with("docker-compose."))
                && (file.ends_with(".override.yml") || file.ends_with(".override.yaml"))
            {
                return None;
            }
        }
    }
    if let Some(branch) = branch {
        let folder = dir.join(".branch");
        if !absent(&folder)
            && (!folder.symlink_metadata().ok()?.is_dir()
                || !absent(&folder.join(format!("compose.{branch}.override.yml")))
                || !absent(&folder.join(format!("compose.{branch}.runtime.override.yml"))))
        {
            return None;
        }
    }
    Some(())
}

fn volumes(s: &Selection, client: &Client, name: &str, end: Instant) -> Option<bool> {
    let list = |filter: &str, format: &str| {
        capture(
            client,
            &["volume", "ls", "--filter", filter, "--format", format],
            end,
            65536,
        )
    };
    let labels = list(
        &format!("label=com.docker.compose.project={name}"),
        r#"{{json (.Label "com.docker.compose.project")}}"#,
    )?;
    if !labels.is_empty() {
        for line in labels.lines() {
            if serde_json::from_str::<String>(line).ok()? != name {
                return None;
            }
        }
        return Some(true);
    }
    no_additions(s)?;
    for volume in declared(&s.yaml, name)? {
        let found = list(&format!("name={volume}"), "{{.Name}}")?;
        if found.lines().any(|row| !plain_name(row) || row == volume) {
            return None;
        }
    }
    Some(false)
}

fn reachable(client: &Client, end: Instant) -> Option<()> {
    daemon(client, end)?;
    version(&capture(
        client,
        &["compose", "version", "--short"],
        end,
        256,
    )?)
    .then_some(())
}

/// Engine selection for an authored checkout never renders services,
/// opens managed values, acquires a writer or selects the legacy env.
pub(super) fn check_global_start() -> Option<Result<(), Refusal>> {
    let cwd = env::current_dir().ok()?;
    let signals = crate::process::QuitSignals::listen().ok()?;
    let client = Client {
        cwd: &cwd,
        globals: &Default::default(),
        signal: &signals.status,
    };
    let result = reachable(&client, Instant::now() + Duration::from_secs(5));
    if let Some(code) = crate::process::interrupted_exit(&signals.status) {
        return Some(Err(Refusal::Cancelled(code)));
    }
    Some(result.ok_or(Refusal::ComposeUnavailable))
}

pub(crate) fn authored_evidence(
    cmd: &Invocation,
    project: &Project,
    eligible: bool,
    starting: bool,
) -> Option<Result<bool, Refusal>> {
    use crate::config::import::adoption::{Presence, presence};
    use crate::saved::compose::State;
    let root = &project.root;
    let fail = || Refusal::Inventory { eligible };
    let adoption = presence(root)?;
    if adoption == Presence::Pending {
        return Some(Err(fail()));
    }
    let signals = crate::process::QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let cancelled =
        || crate::process::interrupted_exit(signal).map(|code| Err(Refusal::Cancelled(code)));
    // A routed receipt pins the same Compose backend for readers, writers
    // and recovery. Never let the presence of routes trigger a new choice.
    let read = || super::authored::inspect(project, cmd, signal);
    // Decide whether this reader understands the store before probing.
    // Never retry a failed daemon probe through a different executable.
    let snapshot = if adoption == Presence::Absent {
        let value = read();
        if let Some(outcome) = cancelled() {
            return Some(outcome);
        }
        Some(value?)
    } else {
        None
    };
    if starting && !eligible {
        let client = Client {
            cwd: root,
            globals: &std::collections::BTreeMap::new(),
            signal,
        };
        let ok = reachable(&client, Instant::now() + Duration::from_secs(5)).is_some()
            && presence(root).as_ref() == Some(&adoption)
            && snapshot
                .as_ref()
                .is_none_or(|prior| read().as_ref() == Some(prior));
        if let Some(outcome) = cancelled() {
            return Some(outcome);
        }
        if !ok {
            return Some(Err(fail()));
        }
    }
    Some(match snapshot.map(|s| s.state) {
        Some(State::Absent | State::MissingReceipt) => Ok(false),
        Some(State::Invalid) => Err(fail()),
        None | Some(State::InvalidRouting) | Some(State::Vacant { .. } | State::Generation(_)) => {
            Ok(true)
        }
    })
}

fn observe(
    s: &Selection,
    client: &Client,
    eligible: bool,
    starting: bool,
    name: &str,
) -> Option<bool> {
    let end = Instant::now() + Duration::from_secs(5);
    if starting && !eligible {
        reachable(client, end)?;
    }
    if s.launch.selected.is_some() {
        return Some(true);
    }
    let before = daemon(client, end)?;
    let listing = capture(
        client,
        &[
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            &format!("label=com.docker.compose.project={name}"),
            "--format",
            &PROTOCOL.container_list,
        ],
        end,
        262144,
    )?;
    let mut owned = None;
    for row in ownership::rows(&listing).ok()? {
        row["ID"].as_str()?;
        row["State"].as_str()?;
        let raw = ownership::label(&row["Labels"], "com.docker.compose.project.working_dir")?;
        if !Path::new(&raw).is_absolute() {
            return None;
        }
        let path = settings::absolute(Path::new(&raw))?;
        let here = path.canonicalize().unwrap_or(path) == s.project.dir;
        if (!eligible && !here) || owned.is_some_and(|prior| here != prior) {
            return None;
        }
        owned = Some(here);
    }
    if owned == Some(true) {
        return Some(true);
    }
    if volumes(s, client, name, end)? {
        return owned.is_none().then_some(true);
    }
    (daemon(client, end)? == before).then_some(false)
}

fn malformed_services(project: &Project) -> bool {
    let Some(Some(raw)) = crate::inputs::document(&project.dir.join("docker-compose.yml")) else {
        return false;
    };
    if !crate::inputs::ordinary_yaml(&raw) {
        return false;
    }
    match serde_yaml_ng::from_str::<Value>(&raw) {
        Err(_) => true,
        Ok(doc) => doc
            .get("services")
            .is_some_and(|services| !services.is_null() && !services.is_mapping()),
    }
}

pub(crate) fn evidence(
    cmd: &Invocation,
    project: &Project,
    eligible: bool,
    starting: bool,
) -> Option<Result<bool, Refusal>> {
    // No explicit selector here. A mismatch can emit a notice and touch
    // registration, which must remain outside this read-only observation.
    if cmd.value("expect-compose-project").is_some()
        || !absent(
            &project
                .root
                .join(".hack/.internal/legacy-compose-adoption-v1"),
        )
    {
        return None;
    }
    let current = Project::exact(&project.root, &project.dir)?;
    let signals = crate::process::QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let cancelled =
        || crate::process::interrupted_exit(signal).map(|code| Err(Refusal::Cancelled(code)));
    let read = || crate::native::direct::inventory_dotenv(project);
    let Some(dotenv) = read() else {
        return Some(Err(Refusal::Inventory { eligible }));
    };
    let prepared = Selection::prepare_with(
        cmd,
        current,
        signal,
        super::target::Purpose::Inventory,
        |exact, overlay| {
            crate::config::ExecutionEnv::for_inventory(
                cmd,
                exact,
                settings::home()?,
                overlay,
                signal,
                dotenv.is_some(),
            )
        },
    );
    if let Some(outcome) = cancelled() {
        return Some(outcome);
    }
    // A malformed service map cannot identify an existing Compose owner.
    // Preserve the compatibility reader for YAML extensions and selectors
    // outside the ordinary parser.
    if prepared.is_none() && cmd.path == "pull" && malformed_services(project) {
        return Some(Err(Refusal::Inventory { eligible }));
    }
    let selected = match prepared? {
        Ok(selected) => selected,
        Err(_) => return Some(Err(Refusal::Inventory { eligible })),
    };
    // Like boundedInventory in the TypeScript selector, never send project
    // values to a Compose plugin to expand a name. A saved launch can still
    // supply its own base. Unknown ownership must not select a fresh VM.
    let Some(name) = selected
        .log_project()
        .filter(|name| super::valid_project(name))
    else {
        return Some(Err(Refusal::Inventory { eligible }));
    };
    let client = selected.client(signal);
    let present = observe(&selected, &client, eligible, starting, &name).and_then(|found| {
        selected.recheck(cmd, signal)?;
        (read()? == dotenv).then_some(found)
    });
    Some(cancelled().unwrap_or_else(|| present.ok_or(Refusal::Inventory { eligible })))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modern_compose_version_is_required_for_startup() {
        for v in ["v2.31.1", "3.0.0-dev", "10.10.2+one.2"] {
            assert!(version(v));
        }
        for v in [
            "v1.19.1",
            "01.4.2",
            "02.1.2",
            "2",
            "2.4.6-",
            "2.10.0.1",
            "3.2.1 old",
        ] {
            assert!(!version(v));
        }
    }
    #[test]
    fn only_local_declared_volumes_can_establish_absence() {
        let model = |volumes: &str| {
            serde_yaml_ng::from_str::<Value>(&format!(
                "services: {{app: {{image: scratch}}}}\nvolumes: {volumes}"
            ))
            .unwrap()
        };
        assert_eq!(
            declared(&model("{db: null, log: {name: my-log}}"), "app").unwrap(),
            ["app_db", "my-log"]
        );
        for input in [
            "{a: {driver: other}}",
            "{a: {external: true}}",
            "{a: {driver_opts: {foo: bar}}}",
            "{a: {name: '$V'}}",
            "{a: {name: '../data'}}",
        ] {
            assert_eq!(declared(&model(input), "app"), None);
        }
    }
}
