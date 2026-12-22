//! Attribute only actual mounts. A deeper anonymous, tmpfs or external
//! bind shadows the worktree even when the parent is a local project.
use super::{Client, Error, INVALID, PROTOCOL, Result, digest, lines, request, row};
use crate::compose::client::{local_endpoint, normalized};
use indexmap::IndexSet;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub(super) struct Mount {
    destination: String,
    source: &'static str,
    host: Option<PathBuf>,
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn explicit(raw: &Value, name: &str) -> bool {
    items(&raw["configured"])
        .iter()
        .any(|m| m["Type"] == "volume" && m["Source"] == name)
        || items(&raw["binds"]).iter().any(|b| {
            b.as_str()
                .and_then(|s| s.split_once(':'))
                .is_some_and(|(source, _)| source == name)
        })
}

fn volumes(client: &Client, mounts: &[Value]) -> Result<HashMap<String, bool>> {
    let names = mounts
        .iter()
        .filter(|m| m["Type"] == "volume")
        .filter_map(|m| m["Name"].as_str())
        .filter(|s| !s.is_empty())
        .collect::<IndexSet<_>>();
    let mut result = HashMap::new();
    if names.is_empty() {
        return Ok(result);
    }
    let mut cmd = client.helper(&[
        "volume",
        "inspect",
        "--format",
        &PROTOCOL.files.volume,
        "--",
    ]);
    let reply = request(client, cmd.args(&names))?;
    if reply.code != 0 {
        return Err(Error::compose(
            "Could not determine the service's volume sources. Refresh and try again.",
        ));
    }
    for line in lines(&reply.bytes)? {
        let row = row(line)?;
        let name = row["name"]
            .as_str()
            .filter(|n| names.contains(*n))
            .ok_or(INVALID)?;
        let anonymous = match row["anonymous"].as_str() {
            Some("") => false,
            Some("yes") => true,
            _ => return Err(INVALID),
        };
        if result.insert(name.to_owned(), anonymous).is_some() {
            return Err(INVALID);
        }
    }
    (result.len() == names.len())
        .then_some(result)
        .ok_or(INVALID)
}

fn bind(root: &Path, source: &str) -> Option<PathBuf> {
    let source = ["/run/desktop/mnt/host", "/host_mnt"]
        .iter()
        .find_map(|prefix| source.strip_prefix(prefix).filter(|s| s.starts_with('/')))
        .unwrap_or(source);
    let path = Path::new(source);
    if !path.is_absolute() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    path.starts_with(root).then_some(path)
}

impl Mount {
    fn new(destination: &str) -> Result<Self> {
        if !normalized(destination) {
            return Err(INVALID);
        }
        Ok(Self {
            destination: destination.to_owned(),
            source: "container",
            host: None,
        })
    }
}

pub(super) fn inventory(client: &Client, raw: &Value, root: &Path) -> Result<Vec<Mount>> {
    let entries = match raw.get("mounts") {
        Some(Value::Null) => &[][..],
        Some(Value::Array(items)) => items.as_slice(),
        _ => return Err(INVALID),
    };
    let local = if entries.iter().any(|m| m["Type"] == "bind") {
        let mut context = client.helper(&[
            "context",
            "inspect",
            "--format",
            r#"{{(index .Endpoints "docker").Host}}"#,
        ]);
        let reply = request(client, &mut context)?;
        let endpoint = std::str::from_utf8(&reply.bytes).map_err(|_| INVALID)?;
        reply.code == 0 && local_endpoint(endpoint)
    } else {
        false
    };
    let volumes = volumes(client, entries)?;
    let mut mounts = Vec::new();
    for m in entries {
        let mut mount = Mount::new(m["Destination"].as_str().ok_or(INVALID)?)?;
        if m["Type"] == "volume"
            && let Some(name) = m["Name"].as_str()
            && volumes.get(name) == Some(&false)
            && (!digest(name) || explicit(raw, name))
        {
            mount.source = "volume";
        } else if local
            && m["Type"] == "bind"
            && let Some(path) = m["Source"].as_str().and_then(|s| bind(root, s))
        {
            mount.source = "worktree";
            mount.host = Some(path);
        }
        mounts.push(mount);
    }
    if let Some(tmpfs) = raw["tmpfs"].as_object() {
        for path in tmpfs.keys() {
            mounts.push(Mount::new(path)?);
        }
    }
    mounts.sort_by_key(|m| std::cmp::Reverse(m.destination.len()));
    Ok(mounts)
}

pub(super) fn source(mounts: &[Mount], path: &str) -> (&'static str, Option<PathBuf>) {
    for m in mounts {
        if let Ok(suffix) = Path::new(path).strip_prefix(&m.destination) {
            let local = m.host.as_ref().map(|root| {
                if suffix.as_os_str().is_empty() {
                    root.clone()
                } else {
                    root.join(suffix)
                }
            });
            return (m.source, local);
        }
    }
    ("container", None)
}
