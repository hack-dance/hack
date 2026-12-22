//! Lifecycle helpers shared by Compose project instances. The service
//! identity is independent of process ownership: adoption never grants
//! permission to send a signal.
mod census;
mod claim;
mod instance;
mod launch;
mod probe;
mod store;

pub(crate) use instance::{Helpers, Ownership};
pub(crate) use launch::{GATE, worker};

use crate::{
    config::legacy,
    process::{KEY_MATERIAL, interrupted_exit},
    settings,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Failure>;
const STATE: Failure = Failure::State;
const LOCK: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Failure {
    Foreign,
    Upstream,
    Claim,
    State,
    Census,
    Lock,
    Port,
    Spawn,
    Exited,
    Deadline,
    Cancelled,
    Unconfirmed,
}

impl Failure {
    fn reason(self) -> (&'static str, &'static str) {
        match self {
            Self::Foreign => (
                "foreign-listener",
                "The shared helper port is held by a process that is not the expected helper; it was left running.",
            ),
            Self::Upstream => (
                "wrong-upstream",
                "The shared helper on this port serves a different upstream; it was left running.",
            ),
            Self::Claim => (
                "claim-invalid",
                "The persisted shared helper claim is unreadable, uncertain or belongs to another configuration; inspect and release it before retrying.",
            ),
            Self::State => (
                "state-unavailable",
                "The shared helper state directory could not be read or written.",
            ),
            Self::Census => (
                "census-unavailable",
                "The process census is unavailable, so helper ownership cannot be verified.",
            ),
            Self::Lock => (
                "lock-unavailable",
                "Another starter holds the shared helper lock beyond the deadline.",
            ),
            Self::Port => (
                "port-probe-failed",
                "The shared helper port could not be inspected.",
            ),
            Self::Spawn => ("spawn-failed", "The shared helper could not be started."),
            Self::Exited => (
                "child-exited",
                "The shared helper exited before it became ready.",
            ),
            Self::Deadline => (
                "deadline",
                "The shared helper did not become ready before the deadline.",
            ),
            Self::Cancelled => ("cancelled", "Shared helper startup was cancelled."),
            Self::Unconfirmed => (
                "stop-unconfirmed",
                "The helper did not confirm its stop; its claim was kept for inspection.",
            ),
        }
    }
    fn message(self) -> String {
        self.reason().1.into()
    }
    fn start(self, name: &str) -> String {
        let (code, reason) = self.reason();
        format!("Shared helper \"{name}\" failed ({code}): {reason}")
    }
}

fn active(signal: &AtomicUsize, deadline: Instant) -> Result<()> {
    if interrupted_exit(signal).is_some() {
        return Err(Failure::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(Failure::Deadline);
    }
    Ok(())
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct Id {
    name: String,
    port: u16,
}

fn name_valid(s: &str) -> bool {
    s.len() <= 128
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}
impl Id {
    fn valid(&self) -> bool {
        self.port != 0 && name_valid(&self.name)
    }
}

struct Spec {
    id: Id,
    expected: String,
    identity: String,
    timeout: Duration,
    cwd: PathBuf,
    request: launch::Request,
}

struct Helper {
    id: Id,
    config: Value,
    timeout: Duration,
}

pub(crate) fn validate(config: &Value) -> std::result::Result<(), String> {
    let mut errors = Vec::new();
    if let Some(value) = config.pointer("/lifecycle/sharedHelpers") {
        legacy::helpers::validate(value, &mut errors);
        if let Some(list) = value.as_array() {
            for helper in list {
                if helper["identityPath"]
                    .as_str()
                    .is_some_and(|p| !p.bytes().all(|c| c.is_ascii_graphic()) || p.len() > 4096)
                {
                    errors.push("identityPath must be an HTTP request path.".into());
                }
            }
        }
    }
    match errors.first() {
        None => Ok(()),
        Some(error) => Err(format!(
            "Invalid lifecycle.sharedHelpers; nothing was changed: {error}"
        )),
    }
}

impl Helper {
    fn read(config: &Value) -> Option<Self> {
        let id = Id {
            name: config["name"].as_str()?.to_owned(),
            port: u16::try_from(config["port"].as_f64()? as u64).ok()?,
        };
        let timeout =
            Duration::from_millis(config["readyTimeoutMs"].as_f64().unwrap_or(30_000.) as u64);
        id.valid().then(|| Self {
            id,
            timeout,
            config: config.clone(),
        })
    }
    fn enabled(&self) -> bool {
        self.config["enabled"] != false
    }
    fn spec(
        &self,
        root: &Path,
        env: &BTreeMap<String, String>,
    ) -> std::result::Result<Spec, String> {
        let config = &self.config;
        let name = &self.id.name;
        let lookup = |key: &str| env.get(key).cloned().or_else(|| std::env::var(key).ok());
        let mut child = BTreeMap::new();
        if let Ok(path) = std::env::var("PATH") {
            child.insert("PATH".to_owned(), path);
        }
        for key in config["env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let Some(value) = lookup(key) else {
                return Err(format!(
                    "Shared helper \"{name}\" lists env {key}, but it is not set."
                ));
            };
            if !KEY_MATERIAL.contains(&key)
                && !matches!(
                    key,
                    "HACK_AUTOSTART_LOGIN"
                        | "HACK_AUTOSTART_PROJECT_ID"
                        | "HACK_DAEMON_LOGIN_SERVICE"
                )
            {
                child.insert(key.to_owned(), value);
            }
        }
        let source = config["upstreamEnv"].as_str().unwrap_or_default();
        let expected = config["upstream"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| lookup(source))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "Shared helper \"{name}\" reads its upstream from {source}, but it is not set."
                )
            })?;
        let cwd = settings::absolute(
            &root.join(settings::trim(config["cwd"].as_str().unwrap_or_default())),
        )
        .ok_or_else(|| Failure::Spawn.message())?;
        let command = serde_json::from_value(config["command"].clone())
            .map_err(|_| Failure::Spawn.message())?;
        Ok(Spec {
            id: self.id.clone(),
            expected,
            timeout: self.timeout,
            cwd,
            identity: config["identityPath"]
                .as_str()
                .unwrap_or("/__hack/identity")
                .to_owned(),
            request: launch::Request {
                command,
                env: child,
            },
        })
    }
}
fn saved_dir(home: &Path, dir: &str) -> Result<crate::saved::Directory> {
    crate::project::registration::directory(home, true)
        .and_then(|root| root.private_child("shared-helpers"))
        .and_then(|root| root.private_child(dir))
        .ok_or(STATE)
}
