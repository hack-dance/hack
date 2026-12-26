//! File-only Native checks for the upgrade audit. The report counts
//! configuration issues and grants separately. It never selects a VM or
//! claims that setup or the runtime review has completed.
pub(super) mod build;
mod environment;
mod hosts;
pub(crate) mod overview;
pub(crate) mod runtime;
mod services;

use super::machine;
use crate::{inputs, project::Project, settings};
use hack_runtime_core::provider::image_platform::ImagePlatform;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, env, path::Path};

const LIMIT: usize = 256 * 1024;
#[derive(Default)]
struct Policy {
    shared: bool,
    machine_present: bool,
    machine_share: bool,
    machine_hosts: bool,
    machine_base: bool,
    machine_https: bool,
    project_adaptation: bool,
    unread_files: bool,
    prefer_native: usize,
    dependencies: bool,
    builds: bool,
    invalid_settings: bool,
    invalid_networks: bool,
    invalid_platforms: bool,
    isolated: BTreeSet<String>,
    emulated: BTreeSet<String>,
    guest: Guest,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub blockers: usize,
    pub warnings: usize,
    pub notices: Vec<Notice>,
    pub consent: usize,
    pub issues: Vec<Issue>,
    pub compose_digest: Option<String>,
}
/// Findings that can be explained without reading service values. Other
/// checks contribute to the upgrade count but require the detailed reviewer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Issue {
    ComposeFile,
    ProjectConfig,
    NativeSettings,
    ExternalNetwork,
    ExternalVolume,
    UnsupportedBuild,
    ForeignPlatform(String, Guest),
    MissingImage(String),
    BuildForm(String),
    Logging(String),
    Restart(String),
    HttpProbe(String),
    MissingFile {
        service: String,
        path: String,
    },
    FileSyntax(String),
    NonScalar(String),
    Duplicate(String),
    ExtraHosts {
        service: String,
        aliases: HostAliases,
    },
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    Root,
    Unresolved {
        service: String,
        key: String,
        unset: bool,
    },
}
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct HostAliases {
    pub docker: bool,
    pub routes: usize,
    pub others: usize,
}
pub(crate) enum Assessment {
    Compose(Counts),
    OtherInput,
}

fn word(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(crate) fn probe(p: &Value) -> bool {
    let ranges = [
        ("port", 1, 65535),
        ("interval_ms", 10, 3_600_000),
        ("timeout_ms", 1, 60_000),
        ("retries", 1, 100),
        ("start_period_ms", 0, 3_600_000),
    ];
    let interval = p.get("start_interval_ms");
    p.as_object()
        .is_some_and(|m| m.len() == 6 + usize::from(interval.is_some()))
        && ranges
            .iter()
            .all(|&(key, min, max)| p[key].as_u64().is_some_and(|n| (min..=max).contains(&n)))
        && p["path"].as_str().is_some_and(|s| {
            s.starts_with('/')
                && s.len() <= 512
                && s.bytes().all(|b| b.is_ascii_graphic() && b != b'#')
        })
        && interval.is_none_or(|v| {
            v.as_u64()
                .is_some_and(|n| (10..=p["interval_ms"].as_u64().unwrap_or_default()).contains(&n))
        })
}

fn machine_policy(root: &Path, name: &str) -> Option<Policy> {
    if !super::default_vmm() {
        return None;
    }
    super::boot::PoolBoot::read().ok()?;
    if ["HACK_NATIVE_AWS_PROFILE", "HACK_NATIVE_GCLOUD_ADC"]
        .iter()
        .any(|key| env::var_os(key).is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    let Some(doc) = machine::record(root, name)
        .filter(|doc| super::https::valid_settings(doc.as_ref().unwrap_or(&Value::Null)))
    else {
        return Some(Policy {
            invalid_settings: true,
            shared: true,
            builds: env::var_os("HACK_NATIVE_BUILDS").is_none_or(|v| v != "0"),
            guest: Guest::current(),
            ..Policy::default()
        });
    };
    let machine_present = doc.is_some();
    let doc = doc.unwrap_or_else(|| serde_json::json!({}));
    if doc.as_object()?.keys().any(|k| {
        !matches!(
            k.as_str(),
            "version"
                | "projectRoots"
                | "sharedSource"
                | "dependencies"
                | "https"
                | "allowHosts"
                | "preparedBase"
        )
    }) {
        return None;
    }
    let choice = super::boot::Creation::read(&doc)?;
    if let Some(v) = doc.get("dependencies") {
        let file = v.as_str()?;
        if file == "settings.json"
            || file.is_empty()
            || file.len() > 128
            || file.starts_with('.')
            || !file
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return None;
        }
    }
    Some(Policy {
        machine_present,
        machine_share: doc.get("sharedSource").is_some(),
        machine_https: doc.get("https").is_some(),
        machine_hosts: doc.get("allowHosts").is_some(),
        machine_base: doc.get("preparedBase").is_some(),
        shared: choice.shared,
        dependencies: env::var_os("HACK_NATIVE_DEPENDENCIES").is_some()
            || doc.get("dependencies").is_some(),
        builds: env::var_os("HACK_NATIVE_BUILDS").is_none_or(|v| v != "0"),
        guest: Guest::current(),
        ..Policy::default()
    })
}

/// The guest that Native would run for this command. A Direct host has no pool,
/// so it can never translate amd64 images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Guest {
    pub platform: ImagePlatform,
    pub direct: bool,
}

impl Guest {
    /// Without a bundle for this host, Native means the pool on Apple Silicon.
    /// A project check on an ordinary Linux install keeps that advice.
    fn current() -> Self {
        let direct = env::current_exe().is_ok_and(|exe| super::direct::host::without_pool(&exe));
        let platform = if direct {
            hack_runtime_core::provider::direct_vmm::host::guest_platform().unwrap_or_default()
        } else {
            ImagePlatform::default()
        };
        Self { platform, direct }
    }

    fn admits(self, declared: &str, emulated: bool) -> bool {
        self.platform
            .admits_declared(declared, emulated && !self.direct)
    }

    /// The finding and fix for a service whose platform this guest cannot run.
    /// The preflight and a refused start give the same answer.
    pub(crate) fn platform_advice(self) -> (&'static str, &'static str) {
        match (self.direct, self.platform) {
            (false, _) => (
                "A service asks for a platform other than linux/arm64.",
                "Remove platform, use an arm64 image, or opt the service in to amd64 emulation in .hack/native/adaptation.json.",
            ),
            (true, ImagePlatform::LinuxArm64) => (
                "A service asks for a platform other than linux/arm64, which this host's Direct VM runs.",
                "Remove platform, or set it to linux/arm64 and use an image that publishes that platform.",
            ),
            (true, ImagePlatform::LinuxAmd64) => (
                "A service asks for a platform other than linux/amd64, which this host's Direct VM runs.",
                "Remove platform, or set it to linux/amd64 and use an image that publishes that platform.",
            ),
        }
    }
}

fn emulation(value: &Value, services: &Value) -> Option<(BTreeSet<String>, usize)> {
    if !value
        .as_object()?
        .keys()
        .all(|k| matches!(k.as_str(), "default" | "services"))
    {
        return None;
    }
    let mode = |v: &Value| {
        v.as_str()
            .filter(|s| matches!(*s, "native" | "prefer-native" | "amd64"))
            .map(|s| (s != "native", s == "prefer-native"))
    };
    let default = match value.get("default") {
        Some(v) => mode(v)?,
        None => (false, false),
    };
    if let Some(named) = value.get("services").filter(|v| !v.is_null()) {
        let map = named.as_object()?;
        if map.len() > 64 || map.keys().any(|name| services.get(name).is_none()) {
            return None;
        }
    }
    let mut result = BTreeSet::new();
    let mut preferred = 0;
    for (name, svc) in services.as_object()? {
        let (selected, prefer) = match value["services"].get(name) {
            Some(v) => mode(v)?,
            None => default,
        };
        if selected {
            if !svc.is_object()
                || matches!(
                    svc["platform"].as_str(),
                    Some("linux/arm64" | "linux/arm64/v8")
                )
            {
                return None;
            }
            preferred += usize::from(prefer);
            result.insert(name.clone());
        }
    }
    Some((result, preferred))
}

fn adaptation_probe(raw: &Value, service: &Value) -> bool {
    if !service.is_object() || service.get("healthcheck").is_some() {
        return false;
    }
    let Some(fields) = raw.as_object() else {
        return false;
    };
    if fields.contains_key("start_interval_ms")
        || raw["path"].as_str().is_some_and(|path| path.contains('?'))
    {
        return false;
    }
    let mut normalized = serde_json::json!({
        "interval_ms":1000,
        "timeout_ms":2000,
        "retries":60,
        "start_period_ms":120_000
    });
    for (key, value) in fields {
        normalized[key] = value.clone();
    }
    probe(&normalized)
}

fn adapt(dir: &Path, doc: &Value, policy: &mut Policy) -> Option<bool> {
    let path = dir.join("native");
    if env::var_os("HACK_NATIVE_ADAPTATION").is_some() {
        return None;
    }
    if inputs::absent(&path) {
        return Some(true);
    }
    if !path.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    for (i, entry) in path.read_dir().ok()?.enumerate() {
        let file = entry.ok()?.file_name();
        let name = file.to_str()?;
        policy.unread_files |= name != "adaptation.json";
        if i >= 64
            || (name.starts_with("adaptation.")
                && name.ends_with(".json")
                && name != "adaptation.json")
        {
            return None;
        }
    }
    let Some(text) = inputs::document(&path.join("adaptation.json"))? else {
        return Some(true);
    };
    policy.project_adaptation = true;
    let Ok(config) = serde_json::from_str::<Value>(&text) else {
        policy.invalid_networks = true;
        policy.invalid_platforms = true;
        return Some(false);
    };
    if config["version"] != 1 {
        policy.invalid_networks = true;
        policy.invalid_platforms = true;
        return Some(false);
    }
    let mut valid = true;
    for key in config.as_object()?.keys() {
        match key.as_str() {
            "version" | "isolatedNetworks" | "amd64Emulation" | "httpProbes" => (),
            "additionalHostnames" | "additionalHostAliases" | "workspaceCache" => return None,
            _ => valid = false,
        }
    }
    if let Some(value) = config.get("isolatedNetworks") {
        match value.as_array().and_then(|list| {
            let names = list
                .iter()
                .map(|s| s.as_str().map(str::to_owned))
                .collect::<Option<BTreeSet<_>>>()?;
            (names.len() == list.len() && names.len() <= 32).then_some(names)
        }) {
            Some(names) => {
                valid &= names
                    .iter()
                    .all(|name| doc["networks"][name]["external"] == true);
                policy.isolated = names;
            }
            None => policy.invalid_networks = true,
        }
    }
    if let Some(value) = config.get("amd64Emulation") {
        match emulation(value, &doc["services"]) {
            Some((names, preferred)) => {
                policy.emulated = names;
                policy.prefer_native = preferred;
            }
            None => policy.invalid_platforms = true,
        }
    }
    if let Some(values) = config.get("httpProbes") {
        valid &= values.as_object().is_some_and(|probes| {
            probes.len() <= 32
                && probes
                    .iter()
                    .all(|(name, raw)| adaptation_probe(raw, &doc["services"][name]))
        });
    }
    Some(valid && !policy.invalid_networks && !policy.invalid_platforms)
}

/// Native validates every build declaration, even on a service whose profile
/// is inactive, and needs its Dockerfile. HACK_NATIVE_BUILDS does not change
/// this answer.
pub(crate) fn admits_build(project: &Project, service: &Value) -> bool {
    service.get("image").is_none()
        && build::admit(&project.root, &project.dir, &service["build"])
            // The runtime also resolves `..` before it opens the file.
            .and_then(|found| settings::absolute(&found.context.join(found.dockerfile)))
            .is_some_and(|file| file.starts_with(&project.root) && file.is_file())
}

/// Unsupported dynamic inputs keep the existing reader before any
/// machine probe runs. A missing Compose selection is a diagnostic,
/// distinct from a present file with an invalid services mapping.
pub(crate) fn inspect(root: &Path, dir: &Path) -> Option<Assessment> {
    inspect_selected(root, dir, None)
}
pub(crate) fn inspect_selected(
    root: &Path,
    dir: &Path,
    profile: Option<&str>,
) -> Option<Assessment> {
    let checkout = Project::exact(root, dir)?;
    let compose = dir.join("docker-compose.yml");
    if !inputs::absent(&dir.join("hack.project.json")) || inputs::absent(&compose) {
        return Some(Assessment::OtherInput);
    }
    let mut result = Counts::default();
    let mut bad_config = false;
    let cfg = match inputs::document(&dir.join("hack.config.json"))? {
        None => Value::Null,
        Some(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(_) => {
                bad_config = true;
                result.issues.push(Issue::ProjectConfig);
                Value::Null
            }
        },
    };
    let bytes = settings::read_regular(&compose, LIMIT).ok();
    result.compose_digest = bytes
        .as_deref()
        .map(|b| format!("{:x}", hack_runtime_core::Hex(Sha256::digest(b))));
    let doc = match bytes.as_deref().and_then(|b| std::str::from_utf8(b).ok()) {
        Some(text) if inputs::ordinary_yaml(text) => {
            if text.contains("application_default_credentials.json") {
                return None;
            }
            serde_yaml_ng::from_str::<Value>(text).ok()
        }
        Some(_) => return None,
        _ => None,
    };
    if let Some(doc) = doc.filter(|v| v["services"].is_object()) {
        let name = doc["name"]
            .as_str()
            .or_else(|| cfg["name"].as_str())
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(root.file_name()?.to_str()?);
        let mut policy = machine_policy(root, name)?;
        if policy.invalid_settings {
            result.issues.push(Issue::NativeSettings);
        }
        if !adapt(dir, &doc, &mut policy)? {
            result.blockers += 1
        }
        let primary = crate::config::compose_primary(
            &checkout,
            &cfg,
            &std::sync::atomic::AtomicUsize::new(0),
        )?;
        match environment::inspect(
            &checkout,
            primary.as_deref(),
            &cfg,
            &doc["services"],
            profile,
        )? {
            Ok(notices) => result.notices = notices,
            Err(issue) => result.issues.push(issue),
        }
        if !bad_config {
            result.blockers +=
                hosts::count(&cfg, dir, primary.as_deref(), &doc["services"], &policy)?;
        }
        result
            .issues
            .extend(services::blockers(&doc, root, dir, &policy));
        result.warnings = result.notices.len();
        result.consent = usize::from(!policy.shared);
    } else {
        result.issues.push(Issue::ComposeFile);
    }
    result.blockers += result.issues.len();
    checkout.unchanged().then_some(Assessment::Compose(result))
}

#[cfg(test)]
mod tests;
