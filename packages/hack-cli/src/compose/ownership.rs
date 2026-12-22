//! A pinned request must account for every matching, non-one-off container
//! in the captured listing. Never infer ownership from a project label alone.
use super::{
    Error,
    client::{Client, PROTOCOL},
    docker,
    target::{self, Selection},
};
use crate::{host::Program, process::interrupted_exit, settings};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io,
    path::Path,
    process::Command,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const WORKING_DIR: &str = "com.docker.compose.project.working_dir";
const ONE_OFF: &str = "com.docker.compose.oneoff";

pub(super) fn label(labels: &Value, key: &str) -> Option<String> {
    if labels.is_object() {
        return labels.get(key)?.as_str().map(str::to_owned);
    }
    // A comma inside a value is not a separator unless followed by
    // another label assignment. Keep the last assignment to each name.
    let mut selected = false;
    let mut result = None;
    for piece in labels.as_str()?.split(',') {
        if let Some((name, value)) = piece.split_once('=')
            && !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-/".contains(&c))
        {
            selected = name == key;
            if selected {
                result = Some(value.to_owned());
            }
        } else if selected && let Some(value) = &mut result {
            value.push(',');
            value.push_str(piece);
        }
    }
    result
}

pub(super) fn rows(stdout: &str) -> Result<Vec<Value>, Error> {
    let text = settings::trim(stdout);
    if text.starts_with('[') {
        return serde_json::from_str(text)
            .map_err(|_| Error::compose("docker compose ps printed unreadable output"));
    }
    text.split('\n')
        .filter(|s| !settings::trim(s).is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|_| Error::compose("docker compose ps printed an unreadable line"))
        })
        .collect()
}

pub(super) fn require(
    stdout: &str,
    dir: &Path,
    services: &[&str],
    action: &str,
) -> Result<(), Error> {
    let mut foreign = false;
    for row in rows(stdout)? {
        if !row["ID"].is_string() || !row["State"].is_string() {
            return Err(Error::compose(
                "docker compose ps printed an unexpected entry",
            ));
        }
        let service = row["Service"].as_str().unwrap_or_default();
        let labels = &row["Labels"];
        if (!services.is_empty() && !services.contains(&service))
            || label(labels, ONE_OFF).is_some_and(|s| s.eq_ignore_ascii_case("true"))
        {
            continue;
        }
        let owned = label(labels, WORKING_DIR)
            .filter(|value| !value.is_empty())
            .and_then(|value| settings::absolute(Path::new(&value)))
            .and_then(|path| path.canonicalize().ok());
        if owned.as_deref() != Some(dir) {
            foreign = true;
        }
    }
    if foreign {
        let target = if services.is_empty() {
            "this copy".into()
        } else {
            services.join(", ")
        };
        return Err(Error::Compose(format!(
            "Cannot {action} {target}: its containers do not all belong to this checkout."
        )));
    }
    Ok(())
}

pub(super) fn listing(
    cmd: &mut Command,
    signal: &AtomicUsize,
    compose: bool,
) -> Result<String, Error> {
    let name = if compose {
        "docker compose ps"
    } else {
        "docker ps"
    };
    let result = docker::read(cmd, signal, Instant::now() + Duration::from_secs(15));
    let code = match result {
        Ok(r) if r.code == 0 => return Ok(r.stdout),
        Ok(r) => r.code,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => 124,
        Err(_) => {
            return Err(Error::Compose(format!(
                "Could not read the complete {name} listing."
            )));
        }
    };
    if compose && code == 124 {
        return Err(Error::compose("docker compose ps timed out"));
    }
    Err(Error::Compose(format!("{name} failed (exit {code})")))
}

/// Log probes use the same launcher executable and transport environment
/// as the log stream, even if the overlay contains its own PATH or HOME.
pub(super) struct LogCheck {
    command: Command,
    env: BTreeMap<String, String>,
}

impl LogCheck {
    pub fn prepare(selection: &Selection, name: &str, signal: &AtomicUsize) -> Option<Self> {
        let mut cmd = selection.client(signal).transport()?;
        cmd.args([
            "ps",
            "--all",
            "--no-trunc",
            "--filter",
            &format!("label=com.docker.compose.project={name}"),
            "--format",
            &PROTOCOL.container_list,
        ]);
        let env = cmd
            .get_envs()
            .filter_map(|(k, v)| v.map(|v| (k, v)))
            .map(|(k, v)| Some((k.to_str()?.to_owned(), v.to_str()?.to_owned())))
            .collect::<Option<BTreeMap<_, _>>>()?;
        Client {
            cwd: &selection.project.dir,
            globals: &env,
            signal,
        }
        .selection_dir()?;
        Some(Self {
            command: Program::isolated(&cmd)?,
            env,
        })
    }

    pub fn verify(
        &mut self,
        selection: &Selection,
        services: &[&str],
        signal: &AtomicUsize,
    ) -> Result<(), Error> {
        let client = Client {
            cwd: &selection.project.dir,
            globals: &self.env,
            signal,
        };
        let verify = || selection.launch.verify(&client).map_err(Error::Usage);
        verify()?;
        selection
            .launch
            .recheck(client.cwd)
            .ok_or(Error::compose(target::CHANGED))?;
        let result = listing(&mut self.command, signal, false);
        // Even a failed listing cannot explain a different daemon.
        if interrupted_exit(signal).is_none() {
            verify()?;
        }
        require(&result?, client.cwd, services, "read logs for")
    }
}

pub(super) fn exec(mut cmd: Command, client: &Client, service: &str) -> Result<(), Error> {
    cmd.args(["ps", "--all", "--no-trunc", "--format", "json"]);
    let mut command = Program::prepare(&cmd)
        .ok_or(Error::compose(
            "Could not read the complete docker compose ps listing.",
        ))?
        .into_command();
    let output = listing(&mut command, client.signal, true)?;
    require(&output, client.cwd, &[service], "run a command in")
}
