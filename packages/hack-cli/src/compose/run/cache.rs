//! The shared volume is selected by immutable runtime and file inputs,
//! independent of the selected branch. Resolve before publication and
//! revalidate at the same boundaries as the rest of the Compose launch.
mod identity;
mod locked;
mod reuse;
use super::{Generated, Selection, metadata};
use crate::{compose::registry, output::stream, project, settings};
use identity::Inputs;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::PathBuf,
    sync::atomic::AtomicUsize,
};

struct Declaration<'a> {
    service: &'a str,
    volume: &'a str,
    labels: HashMap<&'a str, &'a str>,
    spec: Value,
    install: bool,
}

#[derive(Default)]
pub(in crate::compose) struct Cache {
    pub inputs: Inputs,
    pub installers: Vec<String>,
    // Only locked installers publish the phase protocol. A scoped launch
    // starts the named services after any separate consumer bootstrap.
    pub progress_services: Vec<String>,
    volumes: Vec<String>,
    disabled: bool,
    file: Option<Generated>,
    scripts: Vec<Generated>,
}

fn declarations(sel: &Selection) -> Option<Vec<Declaration<'_>>> {
    let mut declarations = Vec::new();
    for (name, spec) in sel.yaml.get("services")?.as_mapping()? {
        let labels = metadata::labels(spec, false)?
            .into_iter()
            .collect::<HashMap<_, _>>();
        if labels.contains_key(locked::PROTOCOL)
            && labels
                .get("hack.dependencies.cache-volume")
                .is_none_or(|v| settings::trim(v).is_empty())
        {
            return None;
        }
        let Some(raw) = labels.get("hack.dependencies.cache-volume") else {
            continue;
        };
        let volume = settings::trim(raw);
        if volume.is_empty() {
            continue;
        }
        if !crate::compose::service_name(volume) {
            return None;
        }
        declarations.push(Declaration {
            service: name.as_str()?,
            volume,
            labels,
            spec: serde_json::to_value(spec).ok()?,
            install: registry::installer(spec),
        });
    }
    Some(declarations)
}
fn mounts(spec: &serde_yaml_ng::Value, volume: &str) -> bool {
    spec.get("volumes")
        .and_then(serde_yaml_ng::Value::as_sequence)
        .into_iter()
        .flatten()
        .any(|m| {
            if let Some(s) = m.as_str() {
                s.split(':').next() == Some(volume)
            } else {
                m.get("type").and_then(serde_yaml_ng::Value::as_str) == Some("volume")
                    && m.get("source").and_then(serde_yaml_ng::Value::as_str) == Some(volume)
            }
        })
}
fn segment(volume: &str) -> String {
    let mut result = String::new();
    for b in volume.bytes() {
        if b != b'-' || !result.ends_with('-') {
            result.push(b.to_ascii_lowercase() as char)
        }
    }
    result
}
impl Cache {
    pub fn prepare(
        sel: &Selection,
        requested: &[&str],
        access: project::directories::Access,
    ) -> Option<Self> {
        let items = declarations(sel)?;
        if let Some(entries) = sel.compose.settings.get("localDirectories")
            && !entries.as_array()?.is_empty()
        {
            // A separately generated installer can own a child mount. Keep
            // combined plans with its existing conflict and notice handling.
            if !items.is_empty() {
                return None;
            }
            let (directories, contents) =
                project::directories::Mounts::resolve(&sel.project, entries, &sel.yaml, access)?
                    .compose()?;
            let file = Generated::prepare(
                &sel.project.dir,
                c".internal",
                "compose.local-directories.override.yml",
                contents,
            )?;
            let mut cache = Self {
                file: Some(file),
                ..Self::default()
            };
            cache.inputs.directories = directories;
            return Some(cache);
        }
        if items.is_empty() {
            return Some(Self::default());
        }
        locked::validate(sel, &items)?;
        let protocols = items.iter().any(Declaration::locked);
        let Some(runtime) = identity::runtime(&items) else {
            if protocols {
                return None;
            }
            return Some(Self {
                disabled: true,
                ..Self::default()
            });
        };
        let (inputs, key) = Inputs::fingerprint(sel, &items, &runtime)?;
        let Some(key) = key else {
            if protocols {
                return None;
            }
            return Some(Self {
                inputs,
                ..Self::default()
            });
        };
        let name = sel.log_project()?;
        let base = match &sel.instance.branch {
            Some(branch) => name.strip_suffix(&format!("--{branch}"))?,
            None => name.as_str(),
        };
        let base = project::slug(base).unwrap_or_else(|| "project".into());
        let mut resolved = BTreeMap::new();
        let mut installers = Vec::new();
        for item in &items {
            if (item.install || item.locked())
                && requested.iter().any(|&target| {
                    sel.yaml
                        .get("services")
                        .and_then(|services| services.get(target))
                        .is_some_and(|spec| mounts(spec, item.volume))
                        && !items
                            .iter()
                            .any(|other| other.volume == item.volume && other.service == target)
                })
            {
                if !crate::compose::service_name(item.service)
                    || settings::var("HACK_AUTOSTART_LOGIN")? == "1"
                {
                    return None;
                }
                installers.push(item.service.to_owned());
            }
            resolved.insert(
                item.volume,
                format!("hack-cache-{base}-{}-{key}", segment(item.volume)),
            );
        }
        installers.sort();
        installers.dedup();
        let mut doc = json!({"volumes":{}});
        for (logical, name) in &resolved {
            doc["volumes"][logical] = json!({"name":name})
        }
        let mut scripts = Vec::new();
        let mut progress_services = Vec::new();
        for item in items.iter().filter(|d| d.locked()) {
            if requested.is_empty() || requested.contains(&item.service) {
                progress_services.push(item.service.to_owned());
            }
            scripts.push(item.installer_script(&sel.project.dir, &key, &mut doc)?);
        }
        let file = Generated::prepare(
            &sel.project.dir,
            c".internal",
            "compose.dependencies.override.yml",
            serde_json::to_string(&doc).ok()? + "\n",
        )?;
        Some(Self {
            inputs,
            installers,
            progress_services,
            volumes: resolved.into_values().collect(),
            disabled: false,
            file: Some(file),
            scripts,
        })
    }
    pub fn warn(&self, signal: &AtomicUsize) -> io::Result<()> {
        if self.disabled {
            stream::line(
                io::stderr(),
                "WARN: Shared dependency cache disabled: installer image/build inputs and platform must be explicit and resolved. Using the original Compose volume configuration.",
                signal,
            )?;
        }
        Ok(())
    }
    pub fn paths(&self, files: &mut Vec<PathBuf>) -> Option<()> {
        if let Some(file) = &self.file {
            files.insert(files.len().checked_sub(1)?, file.path.clone())
        }
        Some(())
    }
    pub fn publish(&mut self, check: impl Fn() -> Option<()>) -> Option<()> {
        self.inputs.directories.prepare(&check)?;
        for script in &mut self.scripts {
            script.publish_checked(&check).ok()?;
        }
        if let Some(file) = &mut self.file {
            file.publish_checked(check).ok()?
        }
        Some(())
    }
    pub fn current(&self, sel: &Selection) -> Option<()> {
        self.inputs.current(sel)?;
        for script in &self.scripts {
            script.current()?;
        }
        if let Some(file) = &self.file {
            file.current()?
        }
        Some(())
    }
}
