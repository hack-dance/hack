//! Read one running replica in the selected checkout. All selection that
//! can defer happens before Docker. Never rerun a failed or interrupted read.
mod content;
mod mounts;
mod replica;

use super::{
    Error,
    client::{Client, PROTOCOL, Reply},
    target::{self, Selection},
};
use crate::{
    cli::Invocation,
    process::{QuitSignals, interrupted_exit},
    project::Project,
    settings,
};
use content::Report;
use serde_json::Value;
use std::{
    io,
    process::{Command, ExitCode},
    sync::atomic::AtomicUsize,
};

type Result<T> = std::result::Result<T, Error>;

const INVALID: Error = Error::Closed(
    "E_COMPOSE_OUTPUT_INVALID",
    "The service returned invalid or non-UTF-8 file metadata.",
);
const CHANGED: Error = Error::Closed("E_COMPOSE_FAILED", target::CHANGED);
fn request(client: &Client, cmd: &mut Command) -> Result<Reply> {
    client
        .read(cmd)
        .map_err(|_| Error::Closed("E_DOCKER_UNAVAILABLE", "Could not connect to Docker."))
}

fn lines(bytes: &[u8]) -> Result<impl Iterator<Item = &str>> {
    Ok(
        settings::trim(std::str::from_utf8(bytes).map_err(|_| INVALID)?)
            .split('\n')
            .filter(|s| !s.is_empty()),
    )
}

fn row(line: &str) -> Result<Value> {
    let value: Value = serde_json::from_str(line).map_err(|_| INVALID)?;
    value.is_object().then_some(value).ok_or(INVALID)
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn read_success(code: i32) -> Result<()> {
    Err(match code {
        0 => return Ok(()),
        65 => Error::Closed("E_USAGE", "Only regular files can be read."),
        66 => Error::compose("The container path could not be found or read."),
        77 => Error::Closed("E_PERMISSION", "The service cannot read this directory."),
        75 | 125 => Error::compose("The directory listing exceeds the file browser's limits."),
        _ => Error::compose(
            "Could not read the service files. Check that the container is running and has sh, readlink, stat, timeout and head.",
        ),
    })
}

struct Browse<'a> {
    cmd: &'a Invocation,
    service: &'a str,
    path: &'a str,
    operation: &'static str,
    signal: &'a AtomicUsize,
}

pub(super) fn valid_target(cmd: &Invocation) -> Option<bool> {
    let service = cmd.value("@service")?;
    Some(
        service
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && service
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            && !cmd.value("@container-path")?.is_empty(),
    )
}

impl Browse<'_> {
    fn read(&self, mut selection: Selection) -> Result<Report> {
        selection.instance.notice();
        let explicit = self.cmd.value("expect-compose-project");
        let target = selection
            .target(&selection.client(self.signal), explicit)
            .map_err(Error::compose)?;
        // Compose can supply a dynamic name. Check it after rendering and
        // before looking up a container or reading any file metadata.
        if explicit.is_none() {
            let label = target
                .name
                .clone()
                .or_else(|| selection.log_project())
                .ok_or(CHANGED)?;
            selection.launch.bind_label(label)?;
        }
        let client = selection.client(self.signal);
        let recheck = || selection.recheck(self.cmd, self.signal).ok_or(CHANGED);
        recheck()?;
        if selection.launch.verify(&client).map_err(Error::Usage)? {
            recheck()?;
        }
        let (id, raw) = replica::running(&client, &target, self.service)?;
        let mounts = mounts::inventory(&client, &raw, &selection.project.root)?;
        recheck()?;
        let wire = &PROTOCOL.files;
        let mut command = client.helper(&[
            "exec",
            &id,
            "timeout",
            "-k",
            "1",
            &wire.container_timeout.to_string(),
            "sh",
            "-c",
            &wire.read,
            "hack-files",
            self.path,
            self.operation,
        ]);
        let response = request(&client, &mut command)?;
        read_success(response.code)?;
        recheck()?;
        content::decode(&response.bytes, &mounts, self.operation)
    }
}

pub(super) fn browse(cmd: &Invocation, project: Project) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "path",
        "project",
        "branch",
        "expect-compose-project",
        "json",
        "no-interactive",
        "@service",
        "@container-path",
    ]) || settings::var("HACK_AUTOSTART_LOGIN")? == "1"
    {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let request = Browse {
        cmd,
        service: cmd.value("@service")?,
        path: cmd.value("@container-path")?,
        operation: if cmd.path == "files cat" { "cat" } else { "ls" },
        signal,
    };
    let selected = Selection::prepare(cmd, project, signal)?;
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let result = selected.and_then(|s| request.read(s));
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let json = cmd.flag("json");
    Some(match result {
        Ok(report) => report.show(request.service, json, signal),
        Err(error) => error.show(json, &cmd.path, signal),
    })
}
