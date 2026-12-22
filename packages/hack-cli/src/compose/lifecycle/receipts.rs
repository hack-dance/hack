//! Evidence for later resource cleanup. Never equate a Compose project
//! name with a checkout. Absence of a usable receipt cannot prevent startup.
use super::*;
use crate::compose::resource::{self, filename};
use crate::{
    inputs, registry_lock,
    saved::{Directory, private_bytes},
};
use std::{
    ffi::CString,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const LIMIT: usize = 131_072;
fn read(path: &Path) -> Option<Option<Vec<u8>>> {
    if inputs::absent(path) {
        Some(None)
    } else {
        Some(Some(private_bytes(path, LIMIT)?))
    }
}

pub(super) struct History {
    dir: Directory,
    root: PathBuf,
    rows: Value,
}

fn witness(root: &Path) -> Option<Value> {
    let path = root.canonicalize().ok()?;
    let parent = path.parent()?.symlink_metadata().ok()?;
    let current = path.symlink_metadata().ok()?;
    if !parent.is_dir() || !current.is_dir() || parent.dev() != current.dev() {
        return None;
    }
    Some(json!({"path":path.to_str()?,"parentDevice":parent.dev(),"parentInode":parent.ino()}))
}

fn valid(row: &Value) -> Option<()> {
    if !Path::new(row["path"].as_str()?).is_absolute() {
        return None;
    }
    for key in ["parentDevice", "parentInode"] {
        if row[key].as_u64()? > 9_007_199_254_740_991 {
            return None;
        }
    }
    Some(())
}

impl History {
    pub(super) fn record(scope: &Scope) -> Option<Self> {
        let home = settings::home()?;
        let base = Directory::hold(&home, false)?;
        base.ensure_child(c"resource-receipts").ok()?;
        let root = home.join("resource-receipts");
        let dir = Directory::hold(&root, true)?;
        base.check()?;
        let mut history = Self {
            root,
            dir,
            rows: Value::Null,
        };
        let failed = filename("compose-project-history-failure", "volume", scope.project)?;
        let failed_path = history.root.join(failed.to_str().ok()?);
        if !inputs::absent(&failed_path) {
            return None;
        }
        if history.append(scope, &failed_path).is_none() {
            // Future launches cannot reconstruct a missing checkout.
            let _ = history.dir.replace(&failed, b"incomplete", || {
                inputs::absent(&failed_path)
                    .then_some(())
                    .ok_or_else(changed)
            });
            return None;
        }
        Some(history)
    }

    fn append(&mut self, scope: &Scope, failed: &Path) -> Option<()> {
        let project = &scope.selection.project;
        let row = witness(&project.root)?;
        valid(&row)?;
        let file = filename("compose-project-history", "volume", scope.project)?;
        let path = self.root.join(file.to_str().ok()?);
        let lock_name = CString::new(format!("{}.lock", file.to_str().ok()?)).ok()?;
        let lock = registry_lock::try_claim(&self.dir, &lock_name).ok()?;
        let prior = read(&path)?;
        let mut rows: Vec<Value> = match &prior {
            None => vec![],
            Some(bytes) => {
                let rows: Vec<Value> = serde_json::from_slice(bytes).ok()?;
                if rows.is_empty() {
                    return None;
                }
                rows.iter().try_for_each(valid)?;
                rows
            }
        };
        rows.retain(|existing| existing["path"] != row["path"]);
        rows.push(row.clone());
        rows.sort_by(|a, b| {
            output::locale_cmp(
                a["path"].as_str().unwrap_or_default(),
                b["path"].as_str().unwrap_or_default(),
            )
        });
        self.rows = Value::Array(rows);
        let data = serde_json::to_vec(&self.rows).ok()?;
        if data.len() > LIMIT {
            return None;
        }
        self.dir
            .replace(&file, &data, || {
                if lock.owns().is_none()
                    || !inputs::absent(failed)
                    || read(&path).as_ref() != Some(&prior)
                    || witness(&project.root).as_ref() != Some(&row)
                    || !project.unchanged()
                {
                    return Err(changed());
                }
                Ok(())
            })
            .ok()
    }
}

// A top-level key with 'external' or 'name' can designate existing user
// data even when the observed Docker name has the conventional prefix.
fn declared(yaml: &serde_yaml_ng::Value, logical: &str) -> bool {
    if yaml.get("include").is_some() || yaml.get("<<").is_some() {
        return false;
    }
    let Some(volumes) = yaml.get("volumes") else {
        return false;
    };
    if volumes.get("<<").is_some() {
        return false;
    }
    volumes.get(logical).is_some_and(|v| {
        v.is_null()
            || v.is_mapping()
                && ["external", "name", "<<"]
                    .iter()
                    .all(|k| v.get(*k).is_none())
    })
}

fn read_docker(scope: &Scope, args: &[&str]) -> Option<String> {
    let mut cmd = scope.docker(args, &[]).ok()?;
    let result = Task::capture_bounded(
        &mut cmd,
        &[],
        scope.signal,
        Duration::from_secs(5),
        8 * 1024 * 1024,
        1024,
    )
    .ok()?;
    result.status.success().then_some(())?;
    Some(String::from_utf8(result.stdout).ok()?.trim().to_owned())
}

fn containers(scope: &Scope) -> Option<Vec<String>> {
    let filter = format!("label=com.docker.compose.project={}", scope.project);
    let raw = read_docker(scope, &["ps", "-aq", "--no-trunc", "--filter", &filter])?;
    let ids: Vec<_> = raw.lines().map(str::to_owned).collect();
    (ids.len() <= 1000 && ids.iter().all(|id| resource::container_id(id))).then_some(ids)
}

pub(super) struct Capture {
    history: History,
    prior: Option<Vec<String>>,
}

impl Capture {
    pub(super) fn begin(scope: &Scope) -> Option<Self> {
        if scope.cmd.path != "up" {
            return None;
        }
        let history = History::record(scope)?;
        let prior = containers(scope);
        Some(Self { history, prior })
    }

    pub(super) fn finish(
        &self,
        scope: &Scope,
        engine: &launch::Evidence,
        valid: impl Fn() -> Option<()>,
    ) -> Option<()> {
        valid()?;
        let ids = containers(scope)?;
        if ids.is_empty() || ids.len() > 32 {
            return None;
        }
        let project = &scope.selection.project;
        let cwd = project.dir.to_str()?;
        let mut owned = vec![];
        let mut mounts = std::collections::BTreeSet::new();
        for id in &ids {
            valid()?;
            let raw = read_docker(
                scope,
                &["container", "inspect", "--format", resource::CONTAINER, id],
            )?;
            let row: Value = serde_json::from_str(&raw).ok()?;
            let labels = &row["labels"];
            if row["id"] != *id
                || labels[resource::PROJECT] != scope.project
                || labels[resource::WORKING_DIR] != cwd
                || !crate::compose::service_name(labels[resource::SERVICE].as_str()?)
            {
                return None;
            }
            owned.push((
                "container",
                id.clone(),
                resource::fingerprint("container", &row)?,
            ));
            for mount in row["mounts"].as_array().into_iter().flatten() {
                if mount["Type"] == "volume"
                    && let Some(name) = mount["Name"].as_str()
                {
                    mounts.insert(name.to_owned());
                    if mounts.len() > 32 {
                        return None;
                    }
                }
            }
        }
        for id in mounts {
            let Some(logical) = id
                .strip_prefix(scope.project)
                .and_then(|s| s.strip_prefix('_'))
            else {
                continue;
            };
            if !resource::name(&id) || !declared(&scope.selection.yaml, logical) {
                continue;
            }
            valid()?;
            let Some(row) = read_docker(
                scope,
                &["volume", "inspect", "--format", resource::VOLUME, &id],
            )
            .and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
                continue;
            };
            if row["id"] == id
                && row["labels"][resource::PROJECT] == scope.project
                && row["labels"][resource::LOGICAL] == logical
                && let Some(fingerprint) = resource::fingerprint("volume", &row)
            {
                owned.push(("volume", id, fingerprint));
            }
        }
        let daemon = engine.verified_daemon(&scope.client())?;
        let dir = &self.history.dir;
        valid()?;
        if let Some(previous) = &self.prior {
            for id in previous.iter().filter(|id| !ids.contains(id)) {
                let file = filename(&daemon, "container", id)?;
                let path = self.history.root.join(file.to_str().ok()?);
                if let Some(raw) = private_bytes(&path, LIMIT)
                    && let Ok(old) = serde_json::from_slice::<Value>(&raw)
                    && old["composeProject"] == scope.project
                    && old["checkout"] == json!(project.root)
                    && private_bytes(&path, LIMIT) == Some(raw)
                {
                    dir.check()?;
                    valid()?;
                    dir.unlink(&file);
                }
            }
        }
        for (kind, id, fingerprint) in owned {
            let file = filename(&daemon, kind, &id)?;
            let path = self.history.root.join(file.to_str().ok()?);
            let prior = read(&path)?;
            let receipt = json!({"fingerprint":fingerprint,"composeProject":scope.project,
               "project":crate::project::slug(&scope.selection.compose.name)?,"checkout":project.root,
               "branch":scope.selection.instance.branch,"launch":engine.launch_id(),"checkouts":self.history.rows});
            dir.replace(&file, &serde_json::to_vec(&receipt).ok()?, || {
                if valid().is_none() || read(&path).as_ref() != Some(&prior) {
                    return Err(changed());
                }
                Ok(())
            })
            .ok()?;
        }
        Some(())
    }
}
