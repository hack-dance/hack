//! Resolve the selected service's private values in memory. The normalized
//! document contains only names for managed or expanded values. Reacquire
//! the same inputs immediately before sending the request.
pub(super) mod build;
mod dotenv;
mod public;
mod service;
mod sources;
mod syntax;

use super::status::service_name;
use crate::{config::ExecutionEnv, inputs, project::Project, saved::direct::Run};
use serde_yaml_ng::{Mapping, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

pub(super) type Values = BTreeMap<String, String>;
type Services = BTreeMap<String, Values>;
const LIMIT: usize = 256 * 1024;

#[derive(PartialEq)]
pub(super) struct Input {
    pub source: Source,
    pub name: Option<String>,
    pub unmanaged: bool,
    pub base_only: bool,
    pub services: BTreeSet<String>,
    pub managed: Services,
}

#[derive(PartialEq)]
pub(super) enum Source {
    Compose(Compose),
    #[cfg(direct_authored)]
    Authored(Box<super::authored::Snapshot>),
}

#[derive(PartialEq)]
pub(super) struct Compose {
    pub original: String,
    pub normalized: Vec<u8>,
    pub(super) local: Box<super::directories::Plan>,
    pub builds: build::Builds,
    pub environment: Services,
    files: Vec<PathBuf>,
    versions: sources::Versions,
}

/// Engine selection only needs to know whether the Compose copy has a
/// literal identity. Keep interpolation values out of the inventory client.
/// Resolve them later with the selected engine's own environment rules.
pub(crate) fn inventory_dotenv(project: &Project) -> Option<Option<impl Eq>> {
    let dir = &project.dir;
    if inputs::absent(&dir.join(".env")) || !inputs::absent(&dir.join("hack.env.json")) {
        return Some(None);
    }
    for item in std::fs::read_dir(dir).ok()? {
        if item
            .ok()?
            .file_name()
            .to_str()?
            .to_ascii_lowercase()
            .starts_with(".env.")
        {
            // Retained migration inputs and overlay files have their own reader.
            return Some(None);
        }
    }
    let home = crate::settings::native_home()?;
    let mut files = sources::Sources::new(project, &home);
    let text = files.automatic()??;
    // Match Compose's optional export prefix, including bare names and
    // colon assignments. A transport or project override needs its owner.
    if text.contains('\0')
        || text
            .split(['\r', '\n', '\u{2028}', '\u{2029}'])
            .any(|line| {
                let line = line.trim_start_matches(crate::settings::space);
                let key = line
                    .strip_prefix("export")
                    .filter(|rest| rest.starts_with([' ', '\t']))
                    .map_or(line, |rest| rest.trim_start_matches([' ', '\t']));
                ["COMPOSE_", "DOCKER_", "HACK_"]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
            })
    {
        return None;
    }
    Some(Some(files.finish()?))
}

fn readable(key: &str) -> bool {
    key != "COMPOSE_PROJECT_NAME"
        && !["HACK_", "AWS_", "GOOGLE_", "CLOUDSDK_"]
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

fn lookup(key: &str, global: &Values) -> Option<Option<String>> {
    if key.starts_with("HACK_") {
        return None;
    }
    if let Some(value) = global.get(key) {
        return Some(Some(value.clone()));
    }
    if !readable(key) {
        return Some(None);
    }
    match env::var(key) {
        Ok(s) => Some(Some(s)),
        Err(env::VarError::NotPresent) => Some(None),
        Err(_) => None,
    }
}

fn entries(value: Option<&Value>) -> Option<Mapping> {
    let mut result = Mapping::new();
    match value {
        None | Some(Value::Null) => (),
        Some(Value::Mapping(map)) => result = map.clone(),
        Some(Value::Sequence(list)) => {
            for row in list {
                let raw = row.as_str()?;
                let (k, v) = raw.split_once('=').map_or((raw, Value::Null), |(key, v)| {
                    (key, Value::String(v.into()))
                });
                if !syntax::key(k) || result.insert(Value::String(k.into()), v).is_some() {
                    return None;
                }
            }
        }
        _ => return None,
    }
    Some(result)
}

struct Context<'a> {
    global: &'a Values,
    dotenv: Values,
    private: bool,
}

impl<'a> Context<'a> {
    fn prepare(
        global: &'a Values,
        automatic: Option<&str>,
        doc: &Value,
        only: Option<&str>,
    ) -> Option<Self> {
        let mut dotenv = Values::new();
        if let Some(text) = automatic {
            dotenv::parse(&mut dotenv, text, false, true, |name| lookup(name, global))?;
        }
        let private = automatic.is_some()
            || doc
                .get("services")?
                .as_mapping()?
                .iter()
                .any(|(name, service)| {
                    only.is_none_or(|s| Some(s) == name.as_str())
                        && service.get("env_file").is_some()
                });
        Some(Self {
            global,
            dotenv,
            private,
        })
    }
    fn lookup(&self, key: &str) -> Option<Option<String>> {
        Some(lookup(key, self.global)?.or_else(|| self.dotenv.get(key).cloned()))
    }
}

pub(super) fn active(service: &Mapping, profiles: &[String]) -> Option<bool> {
    let Some(value) = service.get("profiles") else {
        return Some(true);
    };
    let declared = value.as_sequence()?;
    let mut enabled = declared.is_empty();
    for name in declared {
        let name = name.as_str()?;
        enabled |= profiles.iter().any(|p| p == name);
    }
    Some(enabled)
}

// A retained store can have arbitrary names relative to the checkout.
// Before expanding any settings, require literal names backed by local,
// project-owned volumes. The runtime compiler still validates mount
// targets, access modes and service ownership for the launch.
fn guest_volume(doc: &Value, mount: &Value) -> Option<()> {
    let name = if let Some(text) = mount.as_str() {
        let mut fields = text.split(':');
        let name = fields.next()?;
        let target = fields.next()?;
        if !target.starts_with('/')
            || text.contains('$')
            || !matches!(fields.next(), None | Some("rw" | "ro"))
            || fields.next().is_some()
        {
            return None;
        }
        name
    } else {
        let row = mount.as_mapping()?;
        if row
            .keys()
            .any(|k| !matches!(k.as_str(), Some("type" | "source" | "target" | "read_only")))
            || row
                .get("type")
                .is_some_and(|t| t.as_str() != Some("volume"))
            || row.get("read_only").is_some_and(|v| !v.is_bool())
        {
            return None;
        }
        let target = row.get("target")?.as_str()?;
        if !target.starts_with('/') || target.contains('$') {
            return None;
        }
        row.get("source")?.as_str()?
    };
    if !service_name(name) {
        return None;
    }
    let definition = doc.get("volumes")?.as_mapping()?.get(name)?;
    if !definition.is_null()
        && !definition
            .as_mapping()?
            .iter()
            .all(|(k, v)| match k.as_str() {
                Some("driver") => v.as_str() == Some("local"),
                Some("external") => v.as_bool() == Some(false),
                _ => false,
            })
    {
        return None;
    }
    Some(())
}

pub(super) fn guest_inputs(project: &Project, doc: &Value) -> Option<()> {
    if !inputs::absent(&project.dir.join(".env")) {
        return None;
    }
    for service in doc.get("services")?.as_mapping()?.values() {
        if service.get("build").is_some() || service.get("env_file").is_some() {
            return None;
        }
        if let Some(volumes) = service.get("volumes") {
            for mount in volumes.as_sequence()? {
                guest_volume(doc, mount)?;
            }
        }
    }
    Some(())
}

pub(super) fn supported(project: &Project) -> Option<bool> {
    no_builds(&document(project)?.1)
}

pub(super) fn no_builds(doc: &Value) -> Option<bool> {
    // Local image builds have their own admission and ownership checks.
    // Select that path before preparing a home or writing a direct mapping,
    // even when a service also declares an image tag or an inactive profile.
    Some(
        doc.get("services")?
            .as_mapping()?
            .values()
            .all(|service| service.get("build").is_none()),
    )
}

pub(super) fn document(project: &Project) -> Option<(String, Value)> {
    let raw = inputs::document(&project.dir.join("docker-compose.yml"))??;
    if raw.len() > LIMIT || !inputs::ordinary_yaml(&raw) {
        return None;
    }
    let digest = format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(raw.as_bytes()))
    );
    Some((digest, serde_yaml_ng::from_str(&raw).ok()?))
}

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    Project,
    Service(&'a str),
}

impl Input {
    pub fn has_builds(&self) -> bool {
        match &self.source {
            Source::Compose(doc) => !doc.builds.is_empty(),
            #[cfg(direct_authored)]
            Source::Authored(snapshot) => snapshot.build_policy.is_some(),
        }
    }
    pub fn compose_mut(&mut self) -> Option<&mut Compose> {
        match &mut self.source {
            Source::Compose(doc) => Some(doc),
            #[cfg(direct_authored)]
            Source::Authored(_) => None,
        }
    }

    pub fn compose(&self) -> Option<&Compose> {
        match &self.source {
            Source::Compose(doc) => Some(doc),
            #[cfg(direct_authored)]
            Source::Authored(_) => None,
        }
    }

    pub fn read(
        project: &Project,
        home: &Path,
        selection: Option<Option<String>>,
        profiles: &[String],
        target: Target<'_>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let only = match target {
            Target::Service(name) => Some(name),
            Target::Project => None,
        };
        let (original, mut doc) = document(project)?;
        let source = ExecutionEnv::native(project.clone(), home.to_owned(), selection, signal)?;
        if source.retained_file_store() {
            guest_inputs(project, &doc)?;
            if source.managed_files().is_empty() {
                return None;
            }
        }
        let global = source.compose_globals(signal)?;
        let mut managed = Services::new();
        let visit = |service: &str, key: &str, value: &str, _: bool| {
            if only.is_none_or(|s| s == service) {
                managed
                    .entry(service.into())
                    .or_default()
                    .insert(key.into(), value.into());
            }
            Some(())
        };
        source.native_bindings(&global, visit)?;
        // Exec and one-off commands use an existing service image. Only
        // startup and pull select builds and inspect host inputs.
        let builds = if only.is_none() {
            build::select(project, home, &doc, profiles, source.managed_files())?
        } else {
            build::Builds::new()
        };
        let mut sources = sources::Sources::new(project, home);
        let automatic = if source.retained_file_store() {
            None
        } else {
            sources.automatic()?
        };
        let context = Context::prepare(&global, automatic, &doc, only)?;
        public::check_root(&context, doc.as_mapping_mut()?)?;
        let mut environment = Services::new();
        let mut services = BTreeSet::new();
        for (key, config) in doc.get_mut("services")?.as_mapping_mut()? {
            let name = key.as_str()?;
            if only.is_some_and(|s| s != name) {
                continue;
            }
            let service = config.as_mapping_mut()?;
            let selected = active(service, profiles)?;
            if !service_name(name) || (!selected && only.is_some()) {
                return None;
            }
            let mut values = managed.get(name).cloned().unwrap_or_default();
            service::normalize(service, &mut values, &context, &mut sources, selected)?;
            if selected {
                services.insert(name.into());
                if !values.is_empty() {
                    environment.insert(name.into(), values);
                }
            }
        }
        let normalized = serde_json::to_vec(&doc).ok()?;
        if normalized.len() > LIMIT
            || services.is_empty()
            || services.len() > 32
            || document(project)?.0 != original
            || !project.unchanged()
        {
            return None;
        }
        let files = source.managed_files().to_vec();
        let name = source.overlay;
        let unmanaged = name.is_some() && files.is_empty();
        let base_only = name.as_ref().is_some_and(|s| {
            !files.is_empty()
                && !files.iter().any(|p| {
                    p.ends_with(format!("hack.env.{s}.yaml"))
                        || p.ends_with(format!("hack.env.{s}.local.yaml"))
                })
        });
        Some(Self {
            source: Source::Compose(Compose {
                original,
                normalized,
                local: Box::default(),
                builds,
                environment,
                files,
                versions: sources.finish()?,
            }),
            name,
            unmanaged,
            base_only,
            managed,
            services,
        })
    }

    pub fn selected(&self, run: &Run) -> bool {
        self.name == run.effective_env_name
            && if run.base_only_environment {
                self.unmanaged || self.base_only
            } else {
                self.unmanaged == run.unmanaged_environment && !self.base_only
            }
    }
}

pub(super) fn profiles(
    project: &Project,
    home: &Path,
    overlay: Option<Option<String>>,
    requested: Option<&[String]>,
    signal: &AtomicUsize,
) -> Option<Vec<String>> {
    let (_, doc) = document(project)?;
    let mut declared = BTreeSet::new();
    for service in doc.get("services")?.as_mapping()?.values() {
        if let Some(group) = service.get("profiles") {
            for item in group.as_sequence()? {
                declared.insert(item.as_str()?.to_owned());
            }
        }
    }
    let mut names = if let Some(selected) = requested {
        selected.to_vec()
    } else {
        let source = ExecutionEnv::native(project.clone(), home.to_owned(), overlay, signal)?;
        let global = source.compose_globals(signal)?;
        let text = if let Some(s) = global.get("COMPOSE_PROFILES") {
            if source.private_profile_selection()? {
                String::new()
            } else {
                s.clone()
            }
        } else {
            crate::settings::var("COMPOSE_PROFILES")?
        };
        text.split(',')
            .map(crate::settings::trim)
            .filter(|p| *p == "*" || declared.contains(*p))
            .map(str::to_owned)
            .collect()
    };
    if names.iter().any(|name| name == "*") {
        names = declared.into_iter().collect();
    }
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    names.dedup();
    Some(names)
}
