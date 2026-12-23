//! Build form checks precede any context read, image lookup or build.
use super::word;
use crate::settings;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

fn key(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.as_bytes()[0].is_ascii_digit()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
fn args(value: &Value) -> bool {
    let mut used = BTreeSet::new();
    if let Some(map) = value.as_object() {
        return map.len() <= 64
            && map.iter().all(|(k, v)| {
                key(k) && (v.is_number() || v.as_str().is_some_and(|s| !s.contains('$')))
            });
    }
    value.as_array().is_some_and(|items| {
        items.len() <= 64
            && items.iter().all(|v| {
                v.as_str()
                    .and_then(|s| s.split_once('='))
                    .is_some_and(|(k, v)| key(k) && used.insert(k) && !v.contains('$'))
            })
    })
}
fn literal<'a>(value: Option<&'a Value>, default: &'a str) -> Option<&'a str> {
    let Some(raw) = value else {
        return Some(default);
    };
    raw.as_str().filter(|s| !s.is_empty() && !s.contains('$'))
}

fn recognized(build: &Value) -> bool {
    build.as_object().is_none_or(|map| {
        map.keys()
            .all(|k| matches!(k.as_str(), "context" | "dockerfile" | "target" | "args"))
    })
}
fn context(build: &Value) -> Option<&str> {
    if build.is_string() {
        literal(Some(build), "")
    } else if build.is_object() {
        literal(build.get("context"), ".")
    } else {
        None
    }
}

pub(in crate::native) struct Definition<'a> {
    pub context: std::path::PathBuf,
    pub dockerfile: &'a str,
    pub target: Option<&'a str>,
}

pub(in crate::native) fn admit<'a>(
    root: &Path,
    dir: &Path,
    build: &'a Value,
) -> Option<Definition<'a>> {
    let path = context(build)?;
    let dockerfile = literal(build.get("dockerfile"), "Dockerfile")?;
    if !recognized(build)
        || path.contains("://")
        || path.starts_with("git@")
        || Path::new(dockerfile).is_absolute()
        || !build.get("args").is_none_or(args)
    {
        return None;
    }
    let target = match build.get("target") {
        Some(value) => Some(value.as_str().filter(|s| word(s))?),
        None => None,
    };
    let context = settings::absolute(&dir.join(path))?;
    context.starts_with(root).then_some(Definition {
        context,
        dockerfile,
        target,
    })
}

fn basic(build: &Value) -> bool {
    let relative =
        |s: &str| !s.starts_with(['~', '/']) && !s.contains(['\\', '\0', '\r', '\n', ':']);
    let Some(path) = context(build) else {
        return false;
    };
    let Some(file) = literal(build.get("dockerfile"), "Dockerfile") else {
        return false;
    };
    let root = Path::new("/project");
    recognized(build)
        && build.get("args").is_none()
        && relative(path)
        && relative(file)
        && !file.ends_with('/')
        && settings::absolute(&root.join(".hack").join(path)).is_some_and(|p| p.starts_with(root))
        && settings::absolute(&root.join(file)).is_some_and(|p| p != root && p.starts_with(root))
        && build.get("target").is_none_or(|v| {
            v.as_str().is_some_and(|s| {
                s.len() <= 63 && word(s) && !s.bytes().any(|b| b.is_ascii_uppercase())
            })
        })
}

/// Classifying the backend never opens a Dockerfile or a build context.
pub(super) fn feature(service: &Value, enabled: bool) -> bool {
    service.get("build").is_some_and(|build| {
        service.get("image").is_some()
            || if enabled {
                !recognized(build)
            } else {
                !basic(build)
            }
    })
}

pub(super) fn inspect(root: &Path, dir: &Path, service: &Value, enabled: bool) -> (bool, bool) {
    let Some(build) = service.get("build") else {
        return (false, false);
    };
    (
        feature(service, enabled),
        service.get("image").is_some() || !enabled || admit(root, dir, build).is_none(),
    )
}
