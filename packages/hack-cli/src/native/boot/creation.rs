//! Machine settings are validated even when overridden for this invocation.
//! A host allowlist requires the pool. A prepared base only affects new pool disks.
use super::variable;
use hack_runtime_core::provider::NetworkIntent;
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

const ALLOW: &str = "HACK_NATIVE_ALLOW_HOSTS";
const BASE: &str = "HACK_NATIVE_PREPARED_BASE";
const STORE: &str = "HACK_NATIVE_PREPARED_BASE_STORE";
const INVALID_HOSTS: &str = "HACK_NATIVE_ALLOW_HOSTS requires at most 32 unique canonical public DNS names; wildcards, IP addresses, local names and empty entries are refused. Values omitted.";

fn hosts(entries: Vec<String>) -> Option<Vec<String>> {
    if entries.is_empty() {
        return Some(entries);
    }
    match NetworkIntent::approved_hosts(entries).ok()? {
        NetworkIntent::ApprovedHosts { hosts, .. } => Some(hosts),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Base {
    mode: String,
    #[serde(default, deserialize_with = "store")]
    store: Option<String>,
}
fn store<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

impl Base {
    fn args(&self) -> Result<Vec<String>, &'static str> {
        let dir = self.store.as_deref().filter(|s| !s.is_empty());
        match self.mode.as_str() {
            "" | "off" if dir.is_none() => Ok(vec![]),
            "" | "off" => Err(
                "HACK_NATIVE_PREPARED_BASE_STORE requires HACK_NATIVE_PREPARED_BASE=prefer or require.",
            ),
            "prefer" | "require" => {
                let mut args = vec!["--prepared-base".into(), self.mode.clone()];
                if let Some(path) = dir {
                    if !Path::new(path).is_absolute() || path.contains('\0') {
                        return Err("HACK_NATIVE_PREPARED_BASE_STORE must be an absolute path.");
                    }
                    args.extend(["--prepared-base-store".into(), path.into()]);
                }
                Ok(args)
            }
            _ => Err("HACK_NATIVE_PREPARED_BASE must be prefer, require or off."),
        }
    }
}

#[derive(Default)]
pub(crate) struct Creation {
    pub(crate) shared: bool,
    pub(crate) approved: Vec<String>,
    pub(crate) base: Vec<String>,
}

impl Creation {
    pub(crate) fn read(machine: &Value) -> Option<Self> {
        Self::resolve(machine, |key| {
            variable(key, "Invalid Native host setting.").ok()
        })
    }

    pub(crate) fn resolve(
        machine: &Value,
        setting: impl Fn(&str) -> Option<Option<String>>,
    ) -> Option<Self> {
        let shared = match machine.get("sharedSource") {
            Some(v) => v.as_bool()?,
            None => false,
        };
        let approved = match machine.get("allowHosts") {
            Some(v) => hosts(serde_json::from_value(v.clone()).ok()?)?,
            None => vec![],
        };
        let base = match machine.get("preparedBase") {
            Some(v) => serde_json::from_value::<Base>(v.clone())
                .ok()?
                .args()
                .ok()?,
            None => vec![],
        };
        let mut choice = Self {
            shared: setting("HACK_NATIVE_SHARED_SOURCE")?.map_or(shared, |s| s == "1"),
            approved,
            base,
        };
        choice
            .overrides(setting(ALLOW)?, setting(BASE)?, setting(STORE)?)
            .ok()?;
        Some(choice)
    }

    fn overrides(
        &mut self,
        list: Option<String>,
        mode: Option<String>,
        store: Option<String>,
    ) -> Result<(), &'static str> {
        if let Some(list) = list {
            if list.len() > 8127 {
                return Err(INVALID_HOSTS);
            }
            self.approved =
                hosts(list.split(',').map(str::to_owned).collect()).ok_or(INVALID_HOSTS)?;
        }
        if mode.is_some() || store.is_some() {
            self.base = Base {
                mode: mode.unwrap_or_default(),
                store,
            }
            .args()?;
        }
        Ok(())
    }
}

pub(super) fn validate_environment() -> Result<(), &'static str> {
    Creation::default().overrides(
        variable(ALLOW, INVALID_HOSTS)?,
        variable(BASE, "Invalid HACK_NATIVE_PREPARED_BASE.")?,
        variable(STORE, "Invalid HACK_NATIVE_PREPARED_BASE_STORE.")?,
    )
}
