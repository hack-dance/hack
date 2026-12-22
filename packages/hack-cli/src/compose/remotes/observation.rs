//! A pending checkout preference is never evidence of a running target.
//! Match the checkout and branch first, then verify the full declaration
//! digest without resolving or logging any environment-backed host.
use super::{Choice, Choices, declarations, inspect};
use crate::compose::status::{Row, field};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Address<'a> {
    Service { service: &'a str },
    Hostname { hostname: &'a str },
    EnvRef { name: &'a str },
}
#[derive(Serialize)]
struct Destination<'a> {
    #[serde(flatten)]
    address: Address<'a>,
    port: u16,
}

impl Choice {
    fn endpoint(&self) -> Address<'_> {
        if let Some(service) = self.spec["service"].as_str() {
            Address::Service { service }
        } else if let Some(hostname) = self.spec["hostname"].as_str() {
            Address::Hostname { hostname }
        } else {
            Address::EnvRef {
                name: self.spec["hostname"]["env_ref"]
                    .as_str()
                    .unwrap_or_default(),
            }
        }
    }
    pub(super) fn port(&self) -> u16 {
        self.spec["port"].as_f64().unwrap_or_default() as u16
    }
    pub(super) fn identity(&self) -> String {
        let mut bindings = self.declaration["env"]
            .as_object()
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        bindings.sort_unstable_by_key(|(k, _)| *k);
        let bytes = serde_json::to_vec(&(self.endpoint(), self.port(), bindings))
            .expect("serializable remote fields");
        format!(
            "{}:{:x}",
            self.target,
            hack_runtime_core::Hex(Sha256::digest(bytes))
        )
    }
}

pub(super) fn owner(dir: &Path, branch: Option<&str>) -> Option<String> {
    let root = dir.canonicalize().ok()?;
    Some(format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(
            serde_json::to_vec(&(root.to_str()?, branch)).ok()?
        ))
    ))
}

pub(in crate::compose) struct Observed {
    label: String,
    declarations: Vec<(String, Value)>,
}

impl Observed {
    pub(in crate::compose) fn prepare(
        dir: &Path,
        config: &Value,
        branch: Option<&str>,
    ) -> Option<Self> {
        let declarations = declarations(dir, config)
            .ok()?
            .into_keys()
            .map(|key| {
                let decl = config["remotes"][&key].clone();
                (key, decl)
            })
            .collect::<Vec<_>>();
        let label = if declarations.is_empty() {
            String::new()
        } else {
            format!("dev.hack.remote-instance={}", owner(dir, branch)?)
        };
        Some(Self {
            label,
            declarations,
        })
    }
    pub(in crate::compose) fn read(&self, rows: &[Row], saved: &Choices) -> Vec<Report> {
        self.declarations
            .iter()
            .map(|(key, decl)| {
                let matching = rows.iter().filter(|row| {
                    field(row, "Labels")
                        .is_some_and(|labels| labels.split(',').any(|s| s == self.label))
                });
                let observed = inspect::observed(matching, key);
                let current = match observed {
                    Ok(None) => saved
                        .get(key)
                        .and_then(|s| s.rsplit_once(':'))
                        .map(|(name, _)| name),
                    Ok(id) => id,
                    Err(()) => None,
                };
                let choice = current.and_then(|id| {
                    let (target, _) = id.split_once(':')?;
                    let spec = decl["targets"].get(target)?;
                    let choice = Choice {
                        remote: key.clone(),
                        target: target.into(),
                        source: "observed",
                        spec: spec.clone(),
                        declaration: decl.clone(),
                    };
                    (choice.identity() == id).then_some(choice)
                });
                Report {
                    service: key.clone(),
                    choice,
                }
            })
            .collect()
    }
}

pub(in crate::compose) struct Report {
    pub service: String,
    pub choice: Option<Choice>,
}
impl Report {
    pub fn target(&self) -> &str {
        self.choice.as_ref().map_or("unknown", |c| &c.target)
    }
    pub fn address(&self) -> String {
        self.choice
            .as_ref()
            .map_or_else(|| "unknown".into(), Choice::address)
    }
    pub fn via(&self) -> Option<&'static str> {
        self.choice.as_ref()?.spec.get("via").map(|_| "aws-ssm")
    }
    pub fn state(&self) -> &'static str {
        if self.via().is_some() {
            "tunnel not started by this version"
        } else if self.choice.is_some() {
            "declared"
        } else {
            "unknown"
        }
    }
}
impl Serialize for Report {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut row = serializer.serialize_struct("Remote", 7)?;
        row.serialize_field("service", &self.service)?;
        row.serialize_field("kind", "remote")?;
        row.serialize_field("target", self.target())?;
        row.serialize_field(
            "address",
            &self.choice.as_ref().map(|c| Destination {
                address: c.endpoint(),
                port: c.port(),
            }),
        )?;
        row.serialize_field("via", &self.via())?;
        row.serialize_field("state", self.state())?;
        row.serialize_field("probe", "not checked")?;
        row.end()
    }
}
