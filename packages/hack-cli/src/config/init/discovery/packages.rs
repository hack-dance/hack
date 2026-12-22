//! Discover workspace manifests without executing scripts, invoking a package
//! manager, traversing dependency trees or following directory links.
use super::{Candidate, inputs};
use globset::{GlobBuilder, GlobSetBuilder};
use indexmap::IndexMap;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

pub(crate) struct Package {
    pub dir: PathBuf,
    pub name: Option<String>,
    pub scripts: IndexMap<String, Value>,
    pub dependencies: Vec<String>,
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|s| s.as_str().map(str::to_owned))
        .collect()
}

fn package(path: &Path) -> Option<(Package, Vec<String>)> {
    let data = inputs::document(path)?.unwrap_or_default();
    // Parsing as ordered maps preserves script ties and the first occurrence
    // of a backing dependency. The package may have unrelated, untyped fields.
    let fields = serde_json::from_str::<IndexMap<String, &serde_json::value::RawValue>>(&data).ok();
    let value = |field: &str| -> Option<Value> {
        serde_json::from_str(fields.as_ref()?.get(field)?.get()).ok()
    };
    let map = |field: &str| -> Option<IndexMap<String, Value>> {
        serde_json::from_str(fields.as_ref()?.get(field)?.get()).ok()
    };
    let name = value("name").and_then(|v| v.as_str().map(str::to_owned));
    let scripts = map("scripts").unwrap_or_default();
    let deps = map("dependencies")
        .into_iter()
        .chain(map("devDependencies"))
        .flat_map(IndexMap::into_keys)
        .collect();
    let patterns = value("workspaces")
        .and_then(|v| strings(&v).or_else(|| strings(&v["packages"])))
        .unwrap_or_default();
    Some((
        Package {
            dir: PathBuf::new(),
            name,
            scripts,
            dependencies: deps,
        },
        patterns,
    ))
}

fn files(root: &Path, patterns: Vec<String>) -> Option<Vec<PathBuf>> {
    let mut all = BTreeSet::from([PathBuf::from("package.json")]);
    let mut matchers = GlobSetBuilder::new();
    let mut bases = BTreeSet::new();
    let mut limit = 1;
    for pattern in patterns {
        let item = pattern.trim().trim_end_matches('/');
        if item.is_empty() {
            continue;
        }
        if item.starts_with(['!', '/']) || item.split('/').any(|s| s == "..") {
            return None;
        }
        let item = item.trim_start_matches("./");
        let expression = if item.ends_with("package.json") {
            item.to_owned()
        } else {
            format!("{item}/package.json")
        };
        let first = item.split('/').next()?;
        let base = if first.contains(['*', '[', '{', '?'])
            || !item.contains('/') && item.ends_with("package.json")
        {
            ""
        } else {
            first
        };
        bases.insert(base.to_owned());
        let depth = if expression.contains("**") {
            usize::MAX
        } else {
            expression.split('/').count()
        };
        limit = limit.max(depth);
        matchers.add(
            GlobBuilder::new(&expression)
                .literal_separator(true)
                .build()
                .ok()?,
        );
    }
    let matcher = matchers.build().ok()?;
    if bases.contains("") {
        bases = BTreeSet::from([String::new()]);
    }
    for base in bases {
        let start = root.join(&base);
        if inputs::absent(&start) {
            continue;
        }
        if !start.symlink_metadata().ok()?.is_dir() {
            continue;
        }
        let depth = limit.saturating_sub(usize::from(!base.is_empty()));
        let children = WalkDir::new(start)
            .min_depth(1)
            .max_depth(depth)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                !e.file_name().as_encoded_bytes().starts_with(b".")
                    && e.file_name() != "node_modules"
            });
        for child in children {
            let file = child.ok()?;
            if file.file_name() != "package.json" || !file.file_type().is_file() {
                continue;
            }
            let relative = file.path().strip_prefix(root).ok()?;
            if matcher.is_match(relative) {
                all.insert(relative.to_owned());
            }
        }
    }
    let mut files = all.into_iter().collect::<Vec<_>>();
    files.sort_by(|a, b| {
        a.to_string_lossy()
            .encode_utf16()
            .cmp(b.to_string_lossy().encode_utf16())
    });
    Some(files)
}

pub(crate) fn workspace(root: &Path) -> Option<(Vec<Package>, Vec<String>)> {
    let (root_pkg, mut patterns) = package(&root.join("package.json"))?;
    let mut primary = Some(root_pkg);
    if let Some(text) = inputs::document(&root.join("pnpm-workspace.yaml"))?
        && let Ok(data) = serde_yaml_ng::from_str::<Value>(&text)
        && let Some(other) = strings(&data["packages"])
    {
        patterns.extend(other);
    }
    let mut seen = BTreeSet::new();
    patterns.retain(|s| seen.insert(s.clone()));
    let guessed = patterns.is_empty();
    if guessed {
        patterns.extend(
            [
                "apps",
                "packages",
                "services",
                "workers",
                "pipelines",
                "api",
            ]
            .map(|name| format!("{name}/*")),
        );
    }
    let mut packages = vec![];
    for file in files(root, patterns.clone())? {
        let dir = file.parent()?;
        let mut pkg = if dir.as_os_str().is_empty() {
            primary.take()?
        } else {
            package(&root.join(&file))?.0
        };
        let key = if dir.as_os_str().is_empty() {
            "."
        } else {
            dir.to_str()?
        };
        if key.chars().any(char::is_control) {
            return None;
        }
        pkg.dir = key.into();
        packages.push(pkg);
    }
    if guessed {
        patterns.retain(|pattern| {
            let directory = pattern.trim_end_matches("/*");
            packages.iter().any(|p| p.dir.starts_with(directory))
        });
    }
    Some((packages, patterns))
}

fn score(name: &str) -> u8 {
    match name.to_ascii_lowercase().as_str() {
        "dev" => 100,
        s if s.starts_with("dev:") => 80,
        "start" => 40,
        "serve" => 30,
        "watch" => 20,
        _ => 0,
    }
}

pub(crate) fn candidates(packages: &[Package]) -> Option<Vec<Candidate<'_>>> {
    let mut entries = vec![];
    for pkg in packages {
        for (script, value) in &pkg.scripts {
            let Some(command) = value.as_str() else {
                continue;
            };
            let rank = score(script);
            if rank == 0 {
                continue;
            }
            if script.chars().any(char::is_control) {
                return None;
            }
            entries.push(Candidate {
                pkg,
                script,
                command,
                rank,
            });
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.rank));
    Some(entries)
}
