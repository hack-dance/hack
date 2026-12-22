//! Read-only registry parsing shared by listing and named selection.
//! Ignore incomplete entries before resolving names and IDs. Preserve
//! the spelling of legacy names until an owned update migrates them.
use super::REGISTRY_LIMIT;
use crate::settings;
use serde_json::Value;
use std::{io, path::Path};

pub fn read(path: &Path) -> Option<Value> {
    let data = match settings::read_regular(path, REGISTRY_LIMIT) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(Value::Null),
        Err(_) => return None,
    };
    parse(&data)
}
pub(crate) fn parse(data: &[u8]) -> Option<Value> {
    let registry: Value = serde_json::from_slice(data).ok()?;
    match registry["version"].as_f64() {
        Some(1.0) if registry["projects"].is_array() => Some(registry),
        _ => Some(Value::Null),
    }
}

pub fn entries(registry: &Value) -> impl Iterator<Item = (&Value, String)> {
    registry["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            for field in ["id", "name", "repoRoot", "projectDir", "createdAt"] {
                if row[field].as_str()?.is_empty() {
                    return None;
                }
            }
            if !matches!(row["projectDirName"].as_str()?, ".hack" | ".dev") {
                return None;
            }
            Some((row, settings::trim(row["name"].as_str()?).to_lowercase()))
        })
}
