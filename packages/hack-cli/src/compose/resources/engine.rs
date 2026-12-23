use super::{Client, resource};
use crate::{
    host::Program,
    process::{Task, interrupted_exit},
    settings,
};
use serde_json::Value;
use std::{collections::BTreeMap, env, path::PathBuf, sync::atomic::AtomicUsize, time::Duration};

pub(in crate::compose) struct Engine<'a> {
    cwd: PathBuf,
    transport: BTreeMap<String, String>,
    pub signal: &'a AtomicUsize,
}

impl<'a> Engine<'a> {
    pub fn new(signal: &'a AtomicUsize) -> Option<Self> {
        Some(Self {
            cwd: env::current_dir().ok()?,
            transport: BTreeMap::new(),
            signal,
        })
    }
    pub(in crate::compose) fn client(&self) -> Client<'_> {
        Client {
            cwd: &self.cwd,
            globals: &self.transport,
            signal: self.signal,
        }
    }
    pub fn pin(&mut self) -> Option<()> {
        if settings::var("DOCKER_HOST")?.is_empty() && settings::var("DOCKER_CONTEXT")?.is_empty() {
            let context = self.read(&["context", "show"])?;
            if context.is_empty() || context.contains(['\r', '\n']) {
                return None;
            }
            self.transport.insert("DOCKER_CONTEXT".into(), context);
        }
        Some(())
    }
    pub(in crate::compose) fn apply_transport(&self, command: &mut std::process::Command) {
        command.envs(&self.transport);
    }
    pub fn daemon(&self) -> Option<String> {
        super::super::launch::identity(&self.client()).ok()
    }

    /// Resolve the provider through the selected client without changing
    /// the caller's context. A direct socket overrides the saved context.
    pub fn provider(&self) -> Option<&'static str> {
        let read = |args: &[&str]| {
            let mut command = self.client().transport()?;
            command.args(args);
            let mut program = Program::isolated(&command)?;
            let result = Task::capture_bounded(
                &mut program,
                &[],
                self.signal,
                Duration::from_millis(1500),
                2048,
                2048,
            )
            .ok()?;
            result.status.success().then_some(())?;
            Some(settings::trim(std::str::from_utf8(&result.stdout).ok()?).to_owned())
        };
        let info = read(&["info", "--format", "{{.OperatingSystem}}"]);
        let system = info.as_deref().unwrap_or_default().to_ascii_lowercase();
        if system.contains("orbstack") {
            return Some("OrbStack");
        }
        if system.contains("docker desktop") {
            return Some("Docker Desktop");
        }
        if (settings::var("DOCKER_HOST")?.is_empty()
            || !settings::var("DOCKER_CONTEXT")?.is_empty())
            && let Some(name) = read(&["context", "show"])
        {
            match name.as_str() {
                "orbstack" => return Some("OrbStack"),
                "desktop-linux" => return Some("Docker Desktop"),
                "colima" => return Some("Colima"),
                n if n.starts_with("colima-") => return Some("Colima"),
                _ => (),
            }
        }
        info.map(|_| "Docker Engine")
    }
    pub fn read(&self, args: &[&str]) -> Option<String> {
        self.query(args).ok()
    }

    pub fn query(&self, args: &[&str]) -> Result<String, String> {
        if interrupted_exit(self.signal).is_some() {
            return Err("Interrupted.".into());
        }
        let unavailable = || "docker is not installed or not on PATH".to_owned();
        let mut command = self.client().transport().ok_or_else(unavailable)?;
        command.args(args);
        let mut program = Program::isolated(&command).ok_or_else(unavailable)?;
        let wait = match args.first().copied() {
            Some("system") => 20,
            Some("inspect") if args.get(1) == Some(&"--type") => 3,
            Some("rm") => 90,
            _ => 5,
        };
        let reply = Task::capture_bounded(
            &mut program,
            &[],
            self.signal,
            Duration::from_secs(wait),
            8 * 1024 * 1024,
            1024,
        )
        .map_err(|_| "Docker did not return a complete response.".to_string())?;
        if !reply.status.success() {
            if args.first() == Some(&"stats") {
                let text = String::from_utf8_lossy(&reply.stderr);
                let error = settings::trim(&text);
                return Err(if error.is_empty() {
                    "docker stats failed".into()
                } else {
                    error.to_owned()
                });
            }
            for src in [&reply.stderr, &reply.stdout] {
                let text = String::from_utf8_lossy(src);
                let message = settings::trim(&text);
                if !message.is_empty() {
                    return Err(message.into());
                }
            }
            return Err(format!(
                "docker {} failed (exit {})",
                args.first().unwrap_or(&"ps"),
                reply.status.code().unwrap_or(1)
            ));
        }
        Ok(settings::trim(
            std::str::from_utf8(&reply.stdout)
                .map_err(|_| "Invalid Docker response.".to_string())?,
        )
        .into())
    }
    pub fn inspect(&self, kind: &str, id: &str) -> Option<Value> {
        let format = match kind {
            "container" if resource::container_id(id) => resource::CONTAINER,
            "volume" if resource::name(id) => resource::VOLUME,
            _ => return None,
        };
        let text = self.read(&[kind, "inspect", "--format", format, id])?;
        let row: Value = serde_json::from_str(&text).ok()?;
        (row["id"] == id).then_some(row)
    }
    pub fn volume_size(&self, id: &str) -> Option<u64> {
        let text = self.read(&["system", "df", "-v", "--format", "{{json .Volumes}}"])?;
        let rows: Value = serde_json::from_str(&text).ok()?;
        let row = rows.as_array()?.iter().find(|r| r["Name"] == id)?;
        bytes(row["Size"].as_str()?)
    }
}
pub(super) fn names(raw: &str, valid: fn(&str) -> bool) -> Option<Vec<&str>> {
    let ids = if raw.is_empty() {
        vec![]
    } else {
        raw.split('\n').collect::<Vec<_>>()
    };
    (ids.len() <= 1000 && ids.iter().all(|id| valid(id))).then_some(ids)
}
pub(super) fn bytes(raw: &str) -> Option<u64> {
    let index = raw.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let number = raw.get(..index)?;
    if number.is_empty() || number.starts_with('.') || number.ends_with('.') {
        return None;
    }
    let power = match raw[index..].trim_start() {
        "B" => 0,
        "kB" | "KB" => 1,
        "MB" => 2,
        "GB" => 3,
        "TB" => 4,
        "PB" => 5,
        _ => return None,
    };
    let bytes = (number.parse::<f64>().ok()? * 1000f64.powi(power)).round();
    (bytes <= 9_007_199_254_740_991.).then_some(bytes as u64)
}
