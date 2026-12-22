//! Snapshot what the migration can replace, including currently absent
//! paths, registered worktrees, local key candidates, and store-only layers.
use super::registry::{self, Checkout, State};
use crate::{config, output, secrets::store, settings};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

pub(super) struct Target {
    pub path: PathBuf,
    pub label: String,
}

#[derive(Serialize, serde::Deserialize)]
pub(super) struct Gap {
    pub name: String,
    pub reason: String,
}

#[derive(Serialize)]
pub(super) struct Skipped {
    path: PathBuf,
    label: String,
    reason: &'static str,
}

#[derive(Default)]
pub(super) struct Coverage {
    pub targets: Vec<Target>,
    pub gaps: Vec<Gap>,
    pub skipped: Vec<Skipped>,
    seen: HashSet<PathBuf>,
}

fn skip(path: &Path) -> Option<&'static str> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => None,
        Ok(m) if m.is_symlink() => Some("symlink"),
        Ok(_) => Some("not-a-file"),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            None
        }
        Err(_) => Some("unreadable"),
    }
}

impl Coverage {
    fn gap(&mut self, name: &str, reason: impl Into<String>) {
        self.gaps.push(Gap {
            name: name.into(),
            reason: reason.into(),
        });
    }

    pub(super) fn add(&mut self, path: PathBuf, label: impl Into<String>) {
        let path = settings::absolute(&path).unwrap_or(path);
        if !self.seen.insert(path.clone()) {
            return;
        }
        let label = label.into();
        if let Some(reason) = skip(&path) {
            self.skipped.push(Skipped {
                path,
                label,
                reason,
            });
        } else {
            self.targets.push(Target { path, label })
        }
    }

    fn backend(
        &mut self,
        global: &Path,
        dir: Option<&Path>,
        title: &str,
    ) -> Option<(PathBuf, PathBuf)> {
        let (store, key) =
            store::configured_paths(global, dir, config::BackendPurpose::FindOpener)??;
        self.add(store.clone(), format!("{title}: secret store"));
        self.add(key.clone(), format!("{title}: secret store key"));
        Some((store, key))
    }

    fn project(&mut self, global: &Path, project: &Checkout, doc: &Value, signal: &AtomicUsize) {
        let Checkout {
            name, dir, root, ..
        } = project;
        let folder = dir.file_name().unwrap_or_default().to_string_lossy();
        let title = format!("project {name}");
        let mut gaps = Vec::new();
        let mut names=listing(dir).unwrap_or_else(||{
            gaps.push(format!("its {folder}/ directory could not be listed, so its env files and layers may be missing from this snapshot"));
            vec![]
        });
        let mut overlays = overlays(dir, &names, doc);
        if let Some((store, key)) = self.backend(global, Some(dir), &title) {
            let scope = dir
                .join("docker-compose.yml")
                .is_file()
                .then(|| doc["name"].as_str())
                .flatten()
                .map(settings::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| root.file_name()?.to_str())
                .unwrap_or_default();
            match store::snapshot_fields(&store, &key, scope) {
                Some(fields) => {
                    let extra = config::snapshot_overlays(dir, global, fields);
                    let linked = dir.join(".env").is_symlink()
                        || overlays
                            .iter()
                            .chain(&extra)
                            .any(|name| dir.join(format!(".env.{name}")).is_symlink());
                    if !linked {
                        overlays.extend(extra)
                    }
                }
                None => {
                    const GAP: &str = "its secret store's key is not in a key file or HACK_SECRETS_FILE_KEY, so overlays held only in the store could not be listed without asking the OS keychain";
                    gaps.push(GAP.into());
                }
            }
        }
        if !gaps.is_empty() {
            self.gap(name, gaps.join("; "))
        }
        let mut add = |file: &str| {
            self.add(dir.join(file), format!("{title}: {folder}/{file}"));
        };
        for file in [
            "hack.config.json",
            "hack.env.json",
            "docker-compose.yml",
            ".gitignore",
        ] {
            add(file)
        }
        names.retain(|n| {
            n == ".env"
                || n.starts_with(".env.")
                || (n.starts_with("hack.env.") && n.ends_with(".yaml"))
        });
        for file in names {
            add(&file)
        }
        for file in [
            "hack.env.default.yaml",
            "hack.env.local.yaml",
            "hack.env.default.local.yaml",
        ] {
            add(file)
        }
        for overlay in overlays {
            add(&format!("hack.env.{overlay}.yaml"));
            add(&format!("hack.env.{overlay}.local.yaml"));
        }
        for (_, path) in super::check::project::key::candidates(root, signal) {
            if let Ok(rel) = path.strip_prefix(root) {
                let label = format!("{title}: {} (env key)", rel.display());
                self.add(path, label);
            }
        }
    }
}

fn listing(dir: &Path) -> Option<Vec<String>> {
    // Keep filesystem discovery order for the public manifest and rollback list.
    fs::read_dir(dir)
        .ok()?
        .map(|item| item.ok()?.file_name().into_string().ok())
        .collect()
}

fn overlays(dir: &Path, names: &[String], doc: &Value) -> Vec<String> {
    let mut layers = Vec::new();
    let mut discovered = Vec::new();
    for name in names {
        let Some(layer) = name.strip_prefix(".env.") else {
            continue;
        };
        if !layer.is_empty()
            && layer != "state"
            && layer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            layers.push(layer.to_owned());
        }
        let layer = settings::trim(layer);
        if !layer.is_empty() && dir.join(name).symlink_metadata().is_ok_and(|m| m.is_file()) {
            discovered.push(layer.to_owned())
        }
    }
    if let Some(default) = config::legacy_default(doc) {
        discovered.push(default)
    }
    discovered.sort_by(|a, b| output::locale_cmp(a, b));
    layers.extend(discovered);
    layers
}

pub(super) fn collect(signal: &AtomicUsize) -> Option<Coverage> {
    let global = settings::absolute(&settings::config_path()?)?;
    let path = global.with_file_name("projects.json");
    let mut coverage = Coverage::default();
    coverage.add(global.clone(), "global: hack.config.json");
    coverage.add(path.clone(), "global: projects.json");
    coverage.backend(&global, None, "global");
    if let Some(list) = registry::read(&path) {
        if list.rejected > 0 {
            let count = list.rejected;
            let reason = format!(
                "{count} record(s) are not valid project entries, so those projects are not in this snapshot"
            );
            coverage.gap("projects registry", reason);
        }
        for project in list.registered {
            match project.classify() {
                State::Unreadable(reason) => {
                    let message = format!(
                        "the checkout cannot be read ({reason}), so its files are not in this snapshot"
                    );
                    coverage.gap(&project.name, message);
                }
                State::Live(doc) => coverage.project(&global, &project, &doc, signal),
                State::Missing(_reason) => (),
            }
        }
    } else {
        coverage.gap(
            "projects registry",
            "it could not be read or is not valid, so no project's files are in this snapshot",
        );
    }
    for skip in &coverage.skipped {
        coverage.gaps.push(Gap {
            name: skip.label.clone(),
            reason: format!("{} was not kept ({})", skip.path.display(), skip.reason),
        });
    }
    Some(coverage)
}
