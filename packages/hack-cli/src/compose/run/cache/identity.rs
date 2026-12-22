//! Match the published v2 cache key. Files are sorted as the CLI sorts
//! names, while the runtime declaration uses canonical JSON object order.
use super::*;
use crate::{inputs, output};
use hack_runtime_core::{Hex, canonical_digest::canonical_json};
use sha2::{Digest, Sha256};
use std::path::{Component, Path};
const LOCKS: &[&str] = &[
    "bun.lock",
    "bun.lockb",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "uv.lock",
    "poetry.lock",
    "Cargo.lock",
    "go.sum",
];
const RUNTIME: &[&str] = &[
    "package.json",
    ".mise.toml",
    "mise.toml",
    ".tool-versions",
    ".node-version",
    ".nvmrc",
];

fn candidates<'a>(
    declarations: &'a [Declaration<'a>],
    label: &str,
    defaults: &'static [&'static str],
) -> Vec<&'a str> {
    let custom = declarations
        .iter()
        .filter_map(|item| item.labels.get(label))
        .flat_map(|s| s.split(','))
        .map(settings::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if custom.is_empty() {
        defaults.to_vec()
    } else {
        custom
    }
}

#[derive(Clone, Default)]
pub(in crate::compose) struct Inputs {
    files: Vec<(String, Option<Identity>)>,
    pub(super) directories: crate::project::directories::Directories,
}
type Identity = (u64, u64, i64, i64, u64);
// Bind the identity used for reading to each path. Startup polls these
// receipts without repeatedly hashing large lockfiles.
fn stamp(root: &Path, file: &str) -> Option<Option<Identity>> {
    let path = root.join(file);
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && path.canonicalize().ok()? == path => {
            Some(Some(inputs::identity(&m)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(None),
        _ => None,
    }
}

fn valid_path(file: &str) -> Option<()> {
    let name = Path::new(file);
    if file.is_empty()
        || file == "."
        || file.starts_with("./")
        || name
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || file.contains("//")
        || file.contains("/./")
        || file.ends_with('/')
        || file.ends_with("/.")
    {
        return None;
    }
    Some(())
}
impl Inputs {
    pub(super) fn fingerprint(
        sel: &Selection,
        items: &[Declaration],
        runtime: &[u8],
    ) -> Option<(Self, Option<String>)> {
        let mut candidates = candidates(items, "hack.dependencies.lockfiles", LOCKS)
            .into_iter()
            .chain(candidates(
                items,
                "hack.dependencies.runtime-files",
                RUNTIME,
            ))
            .collect::<Vec<_>>();
        if candidates.len() > 4096 {
            return None;
        }
        let mut names = std::collections::HashSet::new();
        candidates.retain(|path| names.insert(*path));
        for f in &mut candidates {
            *f = f.strip_prefix("./").unwrap_or(f)
        }
        candidates.sort_by(|a, b| output::locale_cmp(a, b));
        let mut hasher = Sha256::new();
        hasher.update(b"hack-dependency-cache-v2\0");
        hasher.update(runtime);
        hasher.update([0]);
        let mut found = false;
        let mut out = Self::default();
        let mut remaining = hack_config_compiler::MAX_INPUT_BYTES * 16;
        for file in candidates {
            valid_path(file)?;
            let root = &sel.project.root;
            let before = stamp(root, file)?;
            if before.is_some() {
                let text = inputs::document(&root.join(file))??;
                if stamp(root, file)? != before {
                    return None;
                }
                remaining = remaining.checked_sub(text.len())?;
                found = true;
                hasher.update(b"/");
                hasher.update(file);
                hasher.update([0]);
                hasher.update(&text);
                hasher.update([0]);
            }
            out.files.push((file.to_owned(), before));
        }
        let key = found.then(|| format!("{:x}", Hex(hasher.finalize()))[..16].to_owned());
        Some((out, key))
    }

    pub(in crate::compose) fn current(&self, sel: &Selection) -> Option<()> {
        self.directories.current(&sel.project)?;
        for (file, prior) in &self.files {
            if &stamp(&sel.project.root, file)? != prior {
                return None;
            }
        }
        Some(())
    }
}

fn platform(value: &str) -> bool {
    let parts = value.split('/').collect::<Vec<_>>();
    (2..=3).contains(&parts.len())
        && parts.iter().enumerate().all(|(i, p)| {
            !p.is_empty()
                && p.bytes().all(|b| {
                    b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || (i >= 1 && b == b'_')
                        || (i == 2 && b".-".contains(&b))
                })
        })
}

fn constant(v: &Value) -> bool {
    match v {
        Value::String(s) => !s.contains('$'),
        Value::Number(n) => n
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0),
        Value::Array(a) => a.iter().all(constant),
        Value::Object(o) => o
            .iter()
            .all(|(k, v)| !k.contains('$') && k.chars().all(|c| c.len_utf16() == 1) && constant(v)),
        _ => true,
    }
}

pub(super) fn runtime(items: &[Declaration]) -> Option<Vec<u8>> {
    let mut sorted = items.iter().collect::<Vec<_>>();
    sorted.sort_by(|a, b| output::locale_cmp(a.service, b.service));
    let mut identities = Vec::new();
    for item in sorted {
        let spec = &item.spec;
        let env = std::env::var_os("DOCKER_DEFAULT_PLATFORM").unwrap_or_default();
        let p = match spec.get("platform") {
            None | Some(Value::Null) => env.to_str()?,
            Some(value) => value.as_str()?,
        };
        if !platform(p) || (!spec["image"].is_string() && spec.get("build").is_none()) {
            return None;
        }
        match &spec["build"]["args"] {
            Value::Array(args)
                if args
                    .iter()
                    .any(|s| s.as_str().is_none_or(|v| !v.contains('='))) =>
            {
                return None;
            }
            Value::Object(map) if map.values().any(Value::is_null) => return None,
            _ => (),
        }
        let mut identity = json!({"service":item.service,"volume":item.volume,"image":spec["image"],"platform":p,"build":spec["build"]});
        item.protocol_identity(&mut identity)?;
        if !constant(&identity) {
            return None;
        }
        identities.push(identity);
    }
    canonical_json(&Value::Array(identities)).ok()
}
