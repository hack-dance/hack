//! Plan literal checkout binds once for both Compose overrides and Direct VM.
//! Only the Compose writer may create an absent leaf under a verified parent.
use crate::{project::Project, saved::Directory};
use serde_yaml_ng::{Mapping, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

#[derive(Clone, Copy)]
pub(crate) enum Access {
    Existing,
    CreateLeaf,
}

#[derive(Clone)]
enum Destination {
    Existing(Arc<Directory>),
    // Let the invoking user own each mountpoint. Otherwise Docker
    // can leave a root-owned directory in the checkout.
    Missing {
        path: PathBuf,
        parent: Arc<Directory>,
        // The launch checks and the publisher share the captured directory.
        created: Arc<OnceLock<Directory>>,
    },
}

// A review after publication observes the directory as existing. Only a
// descriptor captured by our own successful creation can bridge that change.
impl PartialEq for Destination {
    fn eq(&self, other: &Self) -> bool {
        match (self.held(), other.held()) {
            // Creation pins mode 0700. A later observation of a checkout
            // directory has the normal source policy. Keep checking the
            // creator's stronger policy independently in current().
            (Some(left), Some(right)) => left.same_directory(right),
            (None, None) => match (self, other) {
                (
                    Self::Missing {
                        path: a, parent: p, ..
                    },
                    Self::Missing {
                        path: b, parent: q, ..
                    },
                ) => a == b && p == q,
                _ => false,
            },
            _ => false,
        }
    }
}

impl Destination {
    fn held(&self) -> Option<&Directory> {
        match self {
            Self::Existing(dir) => Some(dir),
            Self::Missing { created, .. } => created.get(),
        }
    }

    fn inspect(path: PathBuf, access: Access) -> Option<Self> {
        if matches!(access, Access::CreateLeaf) && crate::inputs::absent(&path) {
            return Some(Self::Missing {
                parent: Arc::new(Directory::hold(path.parent()?, false)?),
                path,
                created: Default::default(),
            });
        }
        Some(Self::Existing(Arc::new(Directory::hold(&path, false)?)))
    }

    fn current(&self, expected: &Path) -> Option<()> {
        match self {
            Self::Existing(dir) => {
                (dir.path() == expected).then_some(())?;
                dir.check()
            }
            Self::Missing {
                path,
                parent,
                created,
            } => {
                (path == expected).then_some(())?;
                parent.check()?;
                match created.get() {
                    Some(dir) => dir.check(),
                    None => crate::inputs::absent(path).then_some(()),
                }
            }
        }
    }
}

#[derive(Default, Clone, PartialEq)]
pub(crate) struct Directories(BTreeMap<String, Destination>);

impl Directories {
    pub(crate) fn missing(&self) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter_map(|(name, destination)| destination.held().is_none().then_some(name.as_str()))
    }

    pub(crate) fn current(&self, project: &Project) -> Option<()> {
        for (entry, before) in &self.0 {
            before.current(&project.root.join(entry))?;
        }
        Some(())
    }

    pub(crate) fn prepare(&self, check: impl Fn() -> Option<()>) -> Option<()> {
        for entry in self.0.values() {
            let Destination::Missing {
                path,
                parent,
                created,
            } = entry
            else {
                continue;
            };
            check()?;
            entry.current(path)?;
            if created.get().is_none() {
                let dir = parent.claim_child(path.file_name()?.to_str()?)??;
                created.set(dir).ok()?;
                entry.current(path)?;
                check()?;
            }
        }
        Some(())
    }
}

#[derive(Default, PartialEq)]
pub(crate) struct Mounts {
    directories: Directories,
    volumes: BTreeSet<String>,
    services: BTreeMap<String, Vec<Addition>>,
}

#[derive(PartialEq)]
struct Addition {
    volume: String,
    target: String,
    read_only: bool,
    replace: Option<usize>,
}

struct Mount<'a> {
    bind: Option<&'a str>,
    target: &'a str,
    read_only: bool,
}

// Keep the existing TypeScript volume namespace across restarts and upgrades.
fn volume(entry: &str) -> String {
    let slug = entry
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    let label = if slug.is_empty() {
        "dir"
    } else {
        &slug[..slug.len().min(40)]
    };
    let hash = format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(entry.as_bytes()))
    );
    format!("hack-local-{label}-{}", &hash[..8])
}

fn literal(path: &str) -> bool {
    path.split('/').all(|part| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.+@-".contains(&c))
    })
}

fn literal_volume(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn mount<'a>(row: &'a Value, reserved: &BTreeSet<String>) -> Option<Mount<'a>> {
    let (source, target, read_only, kind) = if let Some(short) = row.as_str() {
        let mut parts = short.split(':');
        let source = parts.next()?;
        let target = parts.next()?;
        let ro = match parts.next() {
            None | Some("rw") => false,
            Some("ro") => true,
            _ => return None,
        };
        parts.next().is_none().then_some(())?;
        (source, target, ro, None)
    } else {
        let map = row.as_mapping()?;
        if map
            .keys()
            .any(|k| !matches!(k.as_str(), Some("type" | "source" | "target" | "read_only")))
        {
            return None;
        }
        let ro = match map.get("read_only") {
            None => false,
            Some(v) => v.as_bool()?,
        };
        (
            map.get("source")?.as_str()?,
            map.get("target")?.as_str()?,
            ro,
            Some(map.get("type")?.as_str()?),
        )
    };
    if !literal(target.strip_prefix('/')?) {
        return None;
    }
    let bind = if source == ".." || source.starts_with("../") {
        let relative = source.strip_prefix("../").unwrap_or("");
        if kind.is_some_and(|k| k != "bind") || (!relative.is_empty() && !literal(relative)) {
            return None;
        }
        Some(relative)
    } else {
        if kind.is_some_and(|k| k != "volume")
            || !literal_volume(source)
            || reserved.contains(source)
        {
            return None;
        }
        None
    };
    Some(Mount {
        bind,
        target,
        read_only,
    })
}

impl Addition {
    fn mount(&self) -> serde_json::Value {
        let mut row =
            serde_json::json!({"type":"volume","source":self.volume,"target":self.target});
        if self.read_only {
            row["read_only"] = true.into();
        }
        row
    }
}

impl Mounts {
    pub(crate) fn resolve(
        project: &Project,
        items: &serde_json::Value,
        doc: &Value,
        access: Access,
    ) -> Option<Self> {
        let mut plan = Self::default();
        if !crate::config::legacy::directories(items) {
            return None;
        }
        let entries = items.as_array()?;
        if entries.is_empty() {
            return Some(plan);
        }
        for item in entries {
            let entry = item.as_str()?;
            let first = entry.split('/').next()?;
            if first.eq_ignore_ascii_case(".git")
                || first.eq_ignore_ascii_case(".hack")
                || !plan.volumes.insert(volume(entry))
            {
                return None;
            }
            plan.directories.0.insert(
                entry.into(),
                Destination::inspect(project.root.join(entry), access)?,
            );
        }
        if doc.get("include").is_some() {
            return None;
        }
        if let Some(declared) = doc.get("volumes") {
            let declared = declared.as_mapping()?;
            if plan
                .volumes
                .iter()
                .any(|name| declared.contains_key(name.as_str()))
            {
                return None;
            }
        }
        let mut seen = BTreeSet::new();
        let services = doc.get("services")?.as_mapping()?;
        if services.len() > 32 {
            return None;
        }
        for (name, spec) in services {
            let spec = spec.as_mapping()?;
            if ["extends", "volumes_from", "tmpfs", "configs", "secrets"]
                .iter()
                .any(|k| spec.contains_key(*k))
            {
                return None;
            }
            let Some(list) = spec.get("volumes") else {
                continue;
            };
            let mounts = list
                .as_sequence()?
                .iter()
                .map(|m| mount(m, &plan.volumes))
                .collect::<Option<Vec<_>>>()?;
            if mounts.len() > 32 {
                return None;
            }
            let mut additions = Vec::new();
            for item in entries {
                let entry = item.as_str()?;
                for (index, mount) in mounts.iter().enumerate() {
                    let Some(bind) = mount.bind else { continue };
                    let Ok(relative) = Path::new(entry).strip_prefix(bind) else {
                        continue;
                    };
                    if relative.to_str()?.starts_with("..") {
                        return None;
                    }
                    let target = Path::new(mount.target).join(relative);
                    // Another mount over the source, at the target or below it
                    // needs the full Compose precedence and notice handling.
                    if mounts.iter().enumerate().any(|(i, other)| {
                        i != index
                            && (target.starts_with(other.target)
                                || Path::new(other.target).starts_with(&target))
                    }) {
                        return None;
                    }
                    seen.insert(entry);
                    additions.push(Addition {
                        volume: volume(entry),
                        target: if relative.as_os_str().is_empty() {
                            mount.target.into()
                        } else {
                            target.to_str()?.into()
                        },
                        read_only: mount.read_only,
                        replace: relative.as_os_str().is_empty().then_some(index),
                    });
                    if additions.len() > 32 {
                        return None;
                    }
                }
            }
            if !additions.is_empty() {
                if mounts.len() + additions.iter().filter(|a| a.replace.is_none()).count() > 32 {
                    return None;
                }
                plan.services.insert(name.as_str()?.to_owned(), additions);
            }
        }
        (seen.len() == entries.len()).then_some(plan)
    }

    pub(crate) fn directories(&self) -> &Directories {
        &self.directories
    }

    // Share the first observation and its publication receipt across the
    // lifecycle checks and the locked review.
    pub(crate) fn bind(&mut self, first: &Self) -> Option<()> {
        (self == first).then_some(())?;
        self.directories = first.directories.clone();
        Some(())
    }

    /// Compose merges volumes by container target. The local override
    /// follows other project mounts and precedes runtime metadata.
    pub(crate) fn compose(self) -> Option<(Directories, String)> {
        use serde_json::{Map, json};
        let mut services = Map::new();
        for (name, mounts) in self.services {
            if !crate::compose::service_name(&name) {
                return None;
            }
            let volumes = mounts.iter().map(Addition::mount).collect::<Vec<_>>();
            services.insert(name, json!({"volumes":volumes}));
        }
        if services.is_empty() {
            return None;
        }
        let mut volumes = Map::new();
        for entry in self.directories.0.keys() {
            volumes.insert(
                volume(entry),
                json!({"labels":{
                    "hack.local-directory":entry, "hack.cache.disposable":"true"
                }}),
            );
        }
        let contents =
            serde_json::to_string(&json!({"services":services,"volumes":volumes})).ok()? + "\n";
        Some((self.directories, contents))
    }

    pub(crate) fn apply(&self, doc: &mut Value) -> Option<()> {
        if self.services.is_empty() {
            return Some(());
        }
        for (service, additions) in &self.services {
            let list = doc
                .get_mut("services")?
                .get_mut(service.as_str())?
                .get_mut("volumes")?
                .as_sequence_mut()?;
            let mut index = 0;
            list.retain(|_| {
                let keep = !additions.iter().any(|m| m.replace == Some(index));
                index += 1;
                keep
            });
            for add in additions {
                list.push(serde_yaml_ng::to_value(add.mount()).ok()?);
            }
        }
        let map = doc.as_mapping_mut()?;
        if !map.contains_key("volumes") {
            map.insert("volumes".into(), Value::Mapping(Mapping::new()));
        }
        let declared = map.get_mut("volumes")?.as_mapping_mut()?;
        for name in &self.volumes {
            if declared
                .insert(Value::String(name.clone()), Value::Mapping(Mapping::new()))
                .is_some()
            {
                return None;
            }
        }
        Some(())
    }
    pub(crate) fn signature(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for (service, additions) in &self.services {
            for add in additions {
                let mode = if add.read_only { " ro" } else { "" };
                keys.push(format!("{service} {} {}{mode}", add.target, add.volume));
            }
        }
        keys.sort();
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::tests::fixture;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn a_late_bind_change_cannot_redirect_or_adopt_the_pending_mountpoint() {
        for event in ["redirect", "created", "cancel"] {
            let (_base, project, home) = fixture();
            let source = project.root.join("src");
            fs::create_dir(&source).unwrap();
            let leaf = source.join("node_modules");
            let mut dirs = Directories::default();
            dirs.0.insert(
                "src/node_modules".into(),
                Destination::inspect(leaf.clone(), Access::CreateLeaf).unwrap(),
            );
            let snapshot = dirs.clone();
            assert!(
                dirs.prepare(|| {
                    match event {
                        "redirect" => {
                            fs::rename(&source, project.root.join("old")).unwrap();
                            symlink(&home, &source).unwrap();
                        }
                        "created" => fs::create_dir(&leaf).unwrap(),
                        _ => return None,
                    }
                    Some(())
                })
                .is_none()
            );
            assert_eq!(leaf.exists(), event == "created");
            assert!(!home.join("node_modules").exists());
            assert!(!project.root.join("old/node_modules").exists());
            assert_eq!(snapshot.current(&project).is_some(), event == "cancel");
        }
    }
}
