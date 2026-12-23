//! Compose interpolates the selected environment. Direct Docker helpers
//! receive only the settings that can select or reach that same engine.
use super::docker;
use crate::{process::Task, settings};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, io,
    os::unix::process::ExitStatusExt,
    path::Path,
    process::Command,
    sync::{LazyLock, atomic::AtomicUsize},
    time::Duration,
};

pub(super) static PROTOCOL: LazyLock<Protocol> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../docker.json")).expect("generated Docker protocol")
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Protocol {
    pub transport: Vec<String>,
    pub selection: Vec<String>,
    pub daemon_timeout_ms: u64,
    pub container_list: String,
    adoption: AdoptionProtocol,
    pub authored: super::authored::Formats,
    pub authored_routes: super::authored::RouteFormats,
    pub authored_image: String,
    pub backup: super::data::Protocol,
    pub ingress_inspect: Vec<String>,
    pub runtime_inspect: String,
    pub files: FileProtocol,
    #[cfg(target_os = "linux")]
    pub linux_dns_unit: String,
    #[cfg(target_os = "linux")]
    pub linux_dns_rule: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FileProtocol {
    pub inspect: String,
    pub volume: String,
    pub read: String,
    pub preview_bytes: usize,
    pub directory_entries: usize,
    pub output_bytes: usize,
    pub container_timeout: u32,
}

pub(super) struct Client<'a> {
    pub cwd: &'a Path,
    pub globals: &'a BTreeMap<String, String>,
    pub signal: &'a AtomicUsize,
}

pub(super) struct Reply {
    pub code: i32,
    pub bytes: Vec<u8>,
}

pub(crate) fn transport_env(cmd: &mut Command) {
    apply_transport(cmd, &BTreeMap::new())
}

fn apply_transport(cmd: &mut Command, globals: &BTreeMap<String, String>) {
    for key in &PROTOCOL.transport {
        if let Some(value) = globals.get(key) {
            cmd.env(key, value);
        } else if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
}

impl Client<'_> {
    pub fn compose(&self, name: Option<&str>) -> Command {
        let mut cmd = docker::command();
        cmd.current_dir(self.cwd).envs(self.globals).arg("compose");
        if let Some(name) = name {
            cmd.arg("-p").arg(name);
        }
        cmd.arg("--project-directory")
            .arg(self.cwd)
            .arg("-f")
            .arg(self.cwd.join("docker-compose.yml"));
        cmd
    }

    pub fn helper(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("docker");
        cmd.current_dir(self.cwd).env_clear().args(args);
        apply_transport(&mut cmd, self.globals);
        cmd
    }

    /// Logs are read by project label. An overlay can select a daemon,
    /// but cannot supply the Docker executable, its plugin path or HOME.
    /// A separate client config requires the launcher's private context
    /// projection, which the compatibility handler still owns.
    pub fn transport(&self) -> Option<Command> {
        if let Some(selected) = self.globals.get("DOCKER_CONFIG")
            && env::var_os("DOCKER_CONFIG").unwrap_or_default() != selected.as_str()
        {
            return None;
        }
        let mut cmd = self.helper(&[]);
        let path = env::var_os("PATH").unwrap_or_default();
        let absolute = env::split_paths(&path).filter(|dir| dir.is_absolute());
        cmd.env("PATH", env::join_paths(absolute).ok()?);
        if let Some(home) = env::var_os("HOME") {
            cmd.env("HOME", home);
        } else {
            cmd.env_remove("HOME");
        }
        Some(cmd)
    }

    /// A name probe receives only a synthetic Compose document. Desktop
    /// selections resolve against the ambient environment before overlays.
    pub fn probe(&self, config: &[u8], ambient: bool) -> Option<serde_json::Value> {
        let mut cmd = docker::command();
        if !ambient {
            cmd.envs(self.globals);
        }
        cmd.current_dir(self.cwd)
            .args(["compose", "--project-directory"])
            .arg(self.cwd)
            .args(["-f", "-", "config", "--format", "json"]);
        let reply = Task::capture_bounded(
            &mut cmd,
            config,
            self.signal,
            Duration::from_millis(1500),
            4096,
            4096,
        )
        .ok()?;
        if !reply.status.success() {
            return None;
        }
        serde_json::from_slice(&reply.stdout).ok()
    }

    /// A failed capture cannot provide usable bytes, even if the process
    /// exited successfully. Keep stderr private for every outcome.
    pub fn read(&self, command: &mut Command) -> io::Result<Reply> {
        match Task::capture_bounded(
            command,
            &[],
            self.signal,
            Duration::from_secs(6),
            PROTOCOL.files.output_bytes,
            16 * 1024,
        ) {
            Ok(output) => Ok(Reply {
                code: output
                    .status
                    .code()
                    .unwrap_or_else(|| 128 + output.status.signal().unwrap_or(0)),
                bytes: output.stdout,
            }),
            Err(e) => {
                let code = match e.kind() {
                    io::ErrorKind::TimedOut => 124,
                    io::ErrorKind::InvalidData => 125,
                    _ => return Err(e),
                };
                Ok(Reply {
                    code,
                    bytes: vec![],
                })
            }
        }
    }
}

/// A normalized absolute POSIX path cannot escape a reported mount when
/// its relative suffix is appended to a local worktree path.
pub(super) fn normalized(path: &str) -> bool {
    path == "/"
        || path.strip_prefix('/').is_some_and(|s| {
            !s.contains('\0')
                && s.strip_suffix('/')
                    .unwrap_or(s)
                    .split('/')
                    .all(|part| !matches!(part, "" | "." | ".."))
        })
}

pub(super) fn local_endpoint(host: &str) -> bool {
    settings::trim(host)
        .strip_prefix("unix://")
        .is_some_and(|path| !path.contains(['%', '?', '#', '\r', '\n']) && normalized(path))
}

#[derive(Deserialize)]
pub(crate) struct Query {
    pub list: String,
    pub inspect: String,
}
#[derive(Deserialize)]
pub(crate) struct AdoptionProtocol {
    pub container: Query,
    pub volume: Query,
    pub network: Query,
    pub networks: String,
}
pub(crate) fn adoption_protocol() -> &'static AdoptionProtocol {
    &PROTOCOL.adoption
}
