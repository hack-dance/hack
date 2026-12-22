//! The Docker read must not be attributed to a different engine or
//! generation. Recheck both and the exact old record before publication.
use super::Addresses;
use crate::{inputs, output, saved::Directory, settings};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io,
    net::Ipv4Addr,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Output,
};

const RECORD: &str = "ingress-addresses.json";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    id: String,
    started_at: String,
}

#[derive(Deserialize, Serialize)]
struct Containers {
    coredns: Identity,
    caddy: Identity,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    schema: u8,
    generation: String,
    engine: String,
    core_dns: String,
    caddy: String,
    containers: Containers,
    recorded_at: String,
}

#[derive(Deserialize)]
struct Generation {
    token: String,
    settled: bool,
}

fn generation(text: Option<&str>) -> Generation {
    match text {
        None | Some("") => Generation {
            token: String::new(),
            settled: true,
        },
        Some(raw) => serde_json::from_str(raw).unwrap_or_else(|_| Generation {
            token: "unreadable".into(),
            settled: false,
        }),
    }
}

/// Select without an engine call. No other Docker config fields are
/// copied into the record or exposed to the project.
fn engine() -> Option<String> {
    let host = settings::var("DOCKER_HOST")?;
    if !host.is_empty() {
        // Leave unusual endpoints, including userinfo, with the resolver.
        if host.contains(['@', '?', '#']) || host.chars().any(char::is_control) {
            return None;
        }
        return Some(format!("host:{host}"));
    }
    let mut context = settings::var("DOCKER_CONTEXT")?;
    if context.is_empty() {
        let configured = settings::var("DOCKER_CONFIG")?;
        let root = if configured.is_empty() {
            PathBuf::from(std::env::var_os("HOME")?).join(".docker")
        } else {
            std::env::current_dir().ok()?.join(configured)
        };
        let path = root.join("config.json");
        if !inputs::absent(&path) {
            #[derive(Deserialize)]
            struct Config {
                #[serde(rename = "currentContext")]
                current: Option<String>,
            }
            context = serde_json::from_str::<Config>(&inputs::document(&path)??)
                .ok()
                .and_then(|c| c.current)
                .unwrap_or_default();
        }
        if context.is_empty() {
            context = "default".into();
        }
    }
    Some(format!("context:{context}"))
}

#[derive(PartialEq)]
struct Prior {
    text: String,
    mode: u32,
    group: u32,
    stamp: (u64, u64, i64, i64),
}

impl Prior {
    fn read(root: &Path) -> Option<Option<Self>> {
        let path = root.join(RECORD);
        let Some(text) = inputs::document(&path)? else {
            return Some(None);
        };
        let m = path.symlink_metadata().ok()?;
        let mode = m.mode() & 0o7777;
        // SAFETY: getuid takes no arguments.
        if !m.is_file()
            || m.uid() != unsafe { libc::getuid() }
            || m.nlink() != 1
            || !matches!(mode, 0o600 | 0o640 | 0o644)
        {
            return None;
        }
        Some(Some(Self {
            text,
            mode,
            group: m.gid(),
            stamp: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
        }))
    }
}

#[derive(PartialEq)]
pub(super) struct Snapshot {
    root: PathBuf,
    marker: (u64, u64, i64, i64),
    generation: Option<String>,
    engine: String,
    prior: Option<Prior>,
}

impl Snapshot {
    pub fn read(root: &Path) -> Option<Self> {
        let m = root.join("docker-compose.yml").symlink_metadata().ok()?;
        if !m.is_file() {
            return None;
        }
        Some(Self {
            root: root.into(),
            marker: (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()),
            generation: inputs::document(&root.join("ingress-generation.json"))?,
            engine: engine()?,
            prior: Prior::read(root)?,
        })
    }

    pub fn current(&self) -> bool {
        Self::read(&self.root).as_ref() == Some(self)
    }

    pub fn cached(&self) -> Option<Option<Addresses>> {
        let generation = generation(self.generation.as_deref());
        let Some(record) = self
            .prior
            .as_ref()
            .and_then(|p| serde_json::from_str::<Record>(&p.text).ok())
        else {
            return Some(None);
        };
        let valid =
            |identity: &Identity| !identity.id.is_empty() && !identity.started_at.is_empty();
        if record.schema != 1
            || !generation.settled
            || generation.token != record.generation
            || self.engine != record.engine
            || record.recorded_at.is_empty()
            || record.core_dns.is_empty()
            || record.caddy.is_empty()
            || !valid(&record.containers.coredns)
            || !valid(&record.containers.caddy)
        {
            return Some(None);
        }
        Some(Some(Addresses {
            dns: Some(record.core_dns.parse().ok()?),
            caddy: Some(record.caddy.parse().ok()?),
        }))
    }

    pub fn update(
        &mut self,
        directory: &Directory,
        found: Observation,
        valid: impl Fn() -> Option<()>,
    ) -> Option<()> {
        let check = || {
            valid()?;
            directory.check()?;
            self.current().then_some(())
        };
        check()?;
        let text = match (found.dns, found.caddy) {
            (Some((dns, coredns)), Some((ip, caddy))) => {
                let record = Record {
                    schema: 1,
                    generation: generation(self.generation.as_deref()).token,
                    engine: self.engine.clone(),
                    core_dns: dns.to_string(),
                    caddy: ip.to_string(),
                    containers: Containers { coredns, caddy },
                    recorded_at: output::now(),
                };
                let mut text = serde_json::to_string_pretty(&record).ok()?;
                text.push('\n');
                if text.len() > hack_config_compiler::MAX_INPUT_BYTES {
                    return None;
                }
                let mode = self.prior.as_ref().map(|p| (p.mode, p.group));
                directory
                    .replace_ingress(text.as_bytes(), mode, || {
                        check().ok_or_else(|| io::ErrorKind::InvalidData.into())
                    })
                    .ok()?;
                Some(text)
            }
            _ if found.reached && self.prior.is_some() => {
                check()?;
                directory.unlink(c"ingress-addresses.json");
                None
            }
            // An engine failure is not evidence that the stack is gone.
            _ => return Some(()),
        };
        self.prior = Prior::read(&self.root)?;
        (self.prior.as_ref().map(|p| &p.text) == text.as_ref()).then_some(())
    }
}

type Container = (Ipv4Addr, Identity);

#[derive(Default)]
pub(super) struct Observation {
    dns: Option<Container>,
    caddy: Option<Container>,
    reached: bool,
}

impl Observation {
    pub fn parse(reply: &Output) -> Option<Self> {
        let stdout = String::from_utf8_lossy(&reply.stdout);
        let stderr = String::from_utf8_lossy(&reply.stderr);
        let mut errors = stderr
            .lines()
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .peekable();
        let reached = reply.status.success()
            || !settings::trim(&stdout).is_empty()
            || (errors.peek().is_some()
                && errors.all(|s| {
                    let s = s.to_ascii_lowercase();
                    s.contains("no such container") || s.contains("no such object")
                }));
        let mut result = Self {
            reached,
            ..Self::default()
        };
        for line in stdout.split('\n') {
            let mut fields = line.split('\t');
            let (
                Some("hack-dev-proxy"),
                Some(service),
                Some("true"),
                Some(id),
                Some(start),
                Some(json),
            ) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            )
            else {
                continue;
            };
            let slot = match service {
                "coredns" => &mut result.dns,
                "caddy" => &mut result.caddy,
                _ => continue,
            };
            if slot.is_some() {
                continue;
            }
            let Ok(networks) = serde_json::from_str::<Value>(json) else {
                continue;
            };
            let Some(ip) = networks["hack-dev"]["IPAddress"]
                .as_str()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            *slot = Some((
                ip.parse().ok()?,
                Identity {
                    id: id.into(),
                    started_at: start.into(),
                },
            ));
        }
        Some(result)
    }

    pub fn addresses(&self) -> Addresses {
        Addresses {
            dns: self.dns.as_ref().map(|r| r.0),
            caddy: self.caddy.as_ref().map(|r| r.0),
        }
    }
}
