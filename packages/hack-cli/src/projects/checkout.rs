//! Project files supply names, routing and engine selection. In an offline
//! observation they are never evidence that a service exists or is healthy.
use crate::{
    inputs::{absent, document},
    project::{self, Project},
    settings,
};
use indexmap::IndexMap;
use serde_json::Value;
use serde_yaml_ng::Value as Yaml;
use sha2::{Digest, Sha256};
use std::{os::unix::fs::MetadataExt, path::Path};

pub type Hosts = IndexMap<String, Vec<String>>;

#[derive(PartialEq, serde::Serialize)]
pub(super) struct Worktree {
    pub path: String,
    branch: Option<String>,
    last_seen_at: String,
}

// Authored listings show the registry's last observation, not Git's
// current branch. A missing checkout still has a display row.
fn worktrees(row: &Value, remaining: &mut usize) -> Option<Vec<Worktree>> {
    let mut trees = Vec::new();
    for item in row["worktrees"].as_array().into_iter().flatten() {
        let Some(path) = item["path"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(seen) = item["lastSeenAt"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let root = Path::new(path);
        if !root.is_absolute()
            || root
                .components()
                .any(|p| p == std::path::Component::ParentDir)
            || path.chars().any(char::is_control)
        {
            return None;
        }
        *remaining = remaining.checked_sub(serde_json::to_vec(item).ok()?.len())?;
        trees.push(Worktree {
            path: path.to_owned(),
            branch: item["branch"].as_str().map(str::to_owned),
            last_seen_at: seen.to_owned(),
        });
    }
    Some(trees)
}

#[derive(Default, PartialEq)]
pub(super) enum BranchSelection {
    #[default]
    Main,
    Automatic(String),
    Unresolved,
}

#[derive(Default, PartialEq)]
pub struct Checkout {
    pub(super) worktrees: Vec<Worktree>,
    pub(super) defs: IndexMap<String, super::live::state::Definition>,
    pub copies: Vec<Copy>,
    pub branches: Value,
    pub branch_base: Option<String>,
    pub lifecycle: Option<crate::compose::Definition>,
    pub present: bool,
    pub native: bool,
    pub engine: Option<&'static str>,
    pub services: Option<Vec<String>>,
    pub hosts: Option<Hosts>,
    pub sites: Hosts,
    pub labels: IndexMap<String, Vec<(String, String)>>,
    pub url: Option<String>,
    pub dev_host: Option<String>,
    pub compose: Option<String>,
    pub(super) selection: BranchSelection,
}

pub fn engine(value: &Value) -> Option<Option<&'static str>> {
    Some(match value.get("runtime") {
        None => None,
        Some(runtime) => match runtime.as_object()?.get("engine") {
            None => None,
            Some(v) => Some(match v.as_str()? {
                "compose" => "compose",
                "native" => "native",
                _ => return None,
            }),
        },
    })
}

fn mapping(value: &Value) -> Option<Vec<String>> {
    if value.is_null() {
        return Some(vec![]);
    }
    let mut names: Vec<_> = value.as_object()?.keys().cloned().collect();
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Some(names)
}

// The generated default instance name includes the checkout identity. It
// labels a row only. It does not establish ownership of any containers.
fn generated_name(root: &Path) -> Option<String> {
    instance_name(root, None)
}
pub(super) fn instance_name(root: &Path, instance: Option<&str>) -> Option<String> {
    let stat = root.symlink_metadata().ok()?;
    let identity = (root.to_str()?, stat.dev(), stat.ino(), instance);
    if !stat.is_dir() || stat.dev() > (1 << 53) || stat.ino() > (1 << 53) {
        return None;
    }
    let hash = hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(&identity).ok()?));
    Some(format!("hack-nc-{}", &format!("{hash:x}")[..32]))
}

fn caddy(service: &Yaml) -> Option<&str> {
    let labels = service.get("labels")?;
    if let Some(list) = labels.as_sequence() {
        return list.iter().find_map(|v| {
            let (key, value) = v.as_str()?.split_once('=')?;
            let value = settings::trim(value);
            (settings::trim(key) == "caddy" && !value.is_empty()).then_some(value)
        });
    }
    labels.get("caddy")?.as_str()
}

fn sites(service: &Yaml) -> Vec<String> {
    site_labels(service)
        .iter()
        .flat_map(|v| super::live::sites(v).map(String::from))
        .collect()
}
pub(super) fn site_labels(service: &Yaml) -> Vec<String> {
    let Some(labels) = service.get("labels") else {
        return vec![];
    };
    let mut hosts = Vec::new();
    let mut add = |k: &str, v: &str| {
        if crate::compose::site_label(settings::trim(k)) {
            hosts.push(v.to_string());
        }
    };
    for label in labels.as_sequence().into_iter().flatten() {
        if let Some((key, val)) = label.as_str().and_then(|s| s.split_once('=')) {
            add(key, val)
        }
    }
    for (key, val) in labels.as_mapping().into_iter().flatten() {
        if let (Some(key), Some(val)) = (key.as_str(), val.as_str()) {
            add(key, val)
        }
    }
    hosts
}

fn compose(file: &str, checkout: &mut Checkout) -> Option<()> {
    // YAML extensions and dynamic names belong to the full Compose
    // reader. Do not start Docker to interpolate a registry observation.
    if !crate::inputs::ordinary_yaml(file) {
        return None;
    }
    let yaml = serde_yaml_ng::from_str::<Yaml>(file).ok()?;
    let fields = yaml.as_mapping()?;
    if let Some(raw) = fields.get("name").filter(|v| !v.is_null()) {
        let name = raw.as_str()?;
        if name.contains('$') || !name.is_ascii() {
            return None;
        }
        checkout.branch_base = Some(settings::trim(name).to_owned());
        let name: String = name
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "-_".contains(*c))
            .collect();
        let name = name.trim_start_matches(['-', '_']);
        checkout.compose = (!name.is_empty()).then(|| name.to_owned());
    }
    let mut names = Vec::new();
    let mut hosts = Hosts::new();
    if let Some(services) = fields.get("services").filter(|v| !v.is_null()) {
        checkout.defs = super::live::state::definitions(services.as_mapping()?)?;
        for (key, service) in services.as_mapping()? {
            let name = key.as_str()?;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
            {
                return None;
            }
            let caddy_labels = crate::compose::route_labels(service);
            if !caddy_labels.is_empty() {
                checkout.labels.insert(name.into(), caddy_labels);
            }
            let labels = sites(service);
            if !labels.is_empty() {
                checkout.sites.insert(name.to_owned(), labels);
            }
            names.push(name.to_owned());
            if let Some(labels) = caddy(service) {
                let list: Vec<_> = labels
                    .split(',')
                    .map(settings::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !list.is_empty() {
                    hosts.insert(name.to_owned(), list);
                }
            }
        }
    }
    names.sort_by(|a, b| crate::output::locale_cmp(a, b));
    checkout.services = Some(names);
    checkout.hosts = (!hosts.is_empty()).then_some(hosts);
    Some(())
}

fn ordinary(config: &Value, authored: bool) -> bool {
    let absent = |key: &str| config.get(key).is_none();
    if authored {
        return [
            "open",
            "requires",
            "tools",
            "min_cli_version",
            "localDirectories",
        ]
        .into_iter()
        .all(absent);
    }
    // Listings validate declarations without executing any tool, check
    // or login step. Active OAuth still belongs to the alias resolver.
    absent("remotes")
        && crate::config::legacy::local_integrations(config).is_some()
        && crate::config::legacy::prerequisites::validate(config).is_ok()
        && config.get("open").is_none_or(|open| {
            open.as_object().is_some_and(|o| {
                o.iter().all(|(k, v)| {
                    k == "prefer" && matches!(v.as_str(), Some("auto" | "dev" | "alias"))
                })
            })
        })
}

fn host(root: &Path, cfg: &Value) -> Option<String> {
    let name = match cfg.get("dev_host") {
        Some(v) => v.as_str()?.to_owned(),
        None => {
            let base = root.file_name()?.to_str()?;
            if !base.is_ascii() {
                return None;
            }
            let slug = project::slug(base).unwrap_or_else(|| "project".into());
            format!("{slug}.hack")
        }
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
    {
        return None;
    }
    Some(name)
}

// An offline listing can inspect names without opening the runtime or
// reading a run. Branch instances need their own identity and routes.
pub(super) fn plain_checkout(root: &Path, dir: &Path) -> Option<()> {
    ordinary_inputs(root, dir, false)?;
    unlinked(root)
}

pub(super) fn ordinary_inputs(root: &Path, dir: &Path, offline: bool) -> Option<()> {
    if !absent(&dir.join(".internal/native-authored-runs"))
        && (!offline && !cfg!(direct_authored)
            || !absent(&dir.join(".internal/native-runs"))
            || crate::inputs::Authored::selected_path(&Project::exact(root, dir)?, root).is_none())
    {
        return None;
    }
    for name in ["hack.toml", ".internal/legacy-compose-adoption-v1"] {
        if !absent(&dir.join(name)) {
            return None;
        }
    }
    Some(())
}

pub(super) fn unlinked(root: &Path) -> Option<()> {
    for segment in root.ancestors() {
        let git = segment.join(".git");
        if absent(&git) {
            continue;
        }
        if !git.symlink_metadata().ok()?.is_dir()
            || !absent(&git.join("commondir"))
            || !absent(&git.join("worktrees"))
        {
            return None;
        }
        break;
    }
    Some(())
}

// A registry can point many entries at large files. Charge each read,
// including repeated paths, against the same observation budget.
fn input(path: &Path, remaining: &mut usize) -> Option<Option<String>> {
    let text = document(path)?;
    *remaining = remaining.checked_sub(text.as_ref().map_or(0, String::len))?;
    Some(text)
}

pub fn inspect(
    row: &Value,
    sources: &super::Engines,
    remaining: &mut usize,
    listing: super::Listing,
    signal: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<Checkout> {
    let root = Path::new(row["repoRoot"].as_str()?);
    let dir = Path::new(row["projectDir"].as_str()?);
    if !root.is_absolute() || row["projectDirName"] != ".hack" || dir != root.join(".hack") {
        return None;
    }
    let has_links = row
        .get("worktrees")
        .is_some_and(|a| !a.as_array().is_some_and(Vec::is_empty));
    if has_links && (listing == super::Listing::Metadata || absent(dir)) {
        return None;
    }
    let mut checkout = Checkout {
        worktrees: vec![],
        defs: Default::default(),
        copies: vec![],
        branches: Value::Null,
        branch_base: None,
        lifecycle: None,
        present: !absent(dir),
        native: false,
        engine: None,
        services: None,
        hosts: None,
        sites: Hosts::new(),
        labels: IndexMap::new(),
        dev_host: None,
        url: None,
        compose: Some("hack".into()),
        selection: BranchSelection::Main,
    };
    if !checkout.present {
        return Some(checkout);
    }
    if !absent(&root.join(".dev")) {
        return None;
    }
    let project = Project::exact(root, dir)?;
    ordinary_inputs(root, dir, listing == super::Listing::Offline)?;
    // Snapshots that do not decode the saved records must not publish
    // an incomplete branch list. Plain registration only touches the
    // registry and never grants control of any saved process.
    if listing == super::Listing::Metadata
        && (!absent(&dir.join(".internal/native-runs"))
            || !absent(&dir.join(".internal/native-authored-runs")))
    {
        return None;
    }
    let main = input(&dir.join("hack.config.json"), remaining)?;
    let authored = input(&dir.join("hack.project.json"), remaining)?;
    let config = match authored.as_ref().or(main.as_ref()) {
        Some(text) => hack_config_compiler::read_document(text.as_bytes()).ok()?,
        None => Value::Object(Default::default()),
    };
    config.as_object()?;
    checkout.engine = engine(&config)?;
    checkout.native = authored.is_some() || config.get("schema_version").is_some();
    let legacy_links = !checkout.native && listing != super::Listing::Metadata;
    if (checkout.native && listing.lists_authored_worktrees()) || legacy_links {
        checkout.worktrees = worktrees(row, remaining)?;
    } else {
        if has_links {
            return None;
        }
        unlinked(root)?;
    }
    if !ordinary(&config, checkout.native) {
        return None;
    }
    if checkout.native {
        if authored.is_some() && main.is_some() || !absent(&dir.join("docker-compose.yml")) {
            return None;
        }
        crate::inputs::import_budget(&config)?;
        mapping(&config["jobs"])?;
        checkout.services = Some(mapping(&config["services"])?);
        // The caller can override the setting for every row, otherwise
        // a project-level selection precedes the global engine.
        if sources.select(checkout.engine).0 != "native" {
            checkout.compose = Some(generated_name(root)?);
        } else {
            checkout.compose = None;
        }
    } else {
        let usage = legacy(&project, &config, &mut checkout, remaining)?;
        let mut configured = checkout.branches["branches"]
            .as_array()?
            .iter()
            .map(|row| {
                Some((
                    row["slug"].as_str()?.to_owned(),
                    row["name"].as_str()?.to_owned(),
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        let standalone = legacy_links
            && !has_links
            && root
                .join(".git")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file());
        if standalone {
            let branch = links::standalone(root, &config, signal?)?;
            if let BranchSelection::Automatic(slug) = &branch
                && !configured.iter().any(|(key, _)| key == slug)
            {
                configured.push((slug.clone(), slug.clone()));
            }
            checkout.selection = branch;
        }
        checkout.copies = copies(&checkout, usage, configured)?;
        if legacy_links && !standalone && (has_links || unlinked(root).is_none()) {
            links::append(root, &mut checkout, remaining, signal?)?;
        }
    }
    project.unchanged().then_some(checkout)
}

mod links;
pub(super) use links::Peer;

fn legacy(
    project: &Project,
    config: &Value,
    checkout: &mut Checkout,
    remaining: &mut usize,
) -> Option<IndexMap<String, Option<String>>> {
    let root = &project.root;
    let dir = &project.dir;
    if crate::compose::file_override(dir)?
        || config
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains('$'))
    {
        return None;
    }
    if let Some(file) = input(&dir.join("docker-compose.yml"), remaining)? {
        compose(&file, checkout)?;
    }
    let name = host(root, config)?;
    checkout.url = (config["open"]["prefer"] != "alias").then(|| format!("https://{name}"));
    checkout.dev_host = Some(name);
    let lifecycle = crate::compose::Definition::read(config);
    checkout.lifecycle = (!lifecycle.empty()).then_some(lifecycle);
    let branch = checkout
        .branch_base
        .take()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            config
                .get("name")
                .and_then(Value::as_str)
                .map(settings::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| project::slug(root.file_name()?.to_str()?));
    checkout.branch_base = branch.filter(|v| crate::compose::valid_project(v));
    let meta = crate::compose::branch_metadata(project)?;
    checkout.branches = meta.json;
    Some(meta.names)
}

#[derive(PartialEq)]
pub struct Copy {
    pub(super) peer: Option<std::rc::Rc<Peer>>,
    pub branch: Option<String>,
    pub name: String,
    pub recorded: bool,
    pub reported: Option<String>,
    pub compose: Option<String>,
    pub url: Option<String>,
}

fn copies(
    checkout: &Checkout,
    usage: IndexMap<String, Option<String>>,
    configured: impl IntoIterator<Item = (String, String)>,
) -> Option<Vec<Copy>> {
    let mut names = IndexMap::new();
    for slug in usage.keys() {
        names.insert(slug.clone(), None);
    }
    for (slug, name) in configured {
        names.insert(slug, Some(name));
    }
    let mut budget = 16_usize * 1024 * 1024;
    names
        .into_iter()
        .map(|(branch, configured)| {
            let reported = usage.get(&branch).cloned().flatten();
            let name = configured
                .or_else(|| reported.clone())
                .unwrap_or_else(|| branch.clone());
            let recorded = usage.contains_key(&branch);
            let compose = checkout
                .branch_base
                .as_ref()
                .map(|base| format!("{base}--{branch}"));
            let url = checkout
                .url
                .as_ref()
                .map(|v| v.replacen("https://", &format!("https://{branch}."), 1));
            budget = budget.checked_sub(
                compose.as_ref().map_or(0, String::len) + url.as_ref().map_or(0, String::len),
            )?;
            Some(Copy {
                peer: None,
                branch: Some(branch),
                name,
                reported,
                recorded,
                compose,
                url,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inactive_legacy_settings_do_not_authorize_active_or_unknown_integrations() {
        let defaults = json!({
            "localDirectories": [], "ownership": {"mode": "local"},
            "oauth": {"enabled": false, "tld": "gy"}
        });
        assert!(ordinary(&defaults, false));
        for settings in [
            json!({"localDirectories":["src/node_modules"]}),
            json!({"controlPlane":{}}),
            json!({"controlPlane":{"secrets":{"backend":"encrypted_file","allowEnvAuthRefs":false,"encryptedFile":{"path":"previous.json","keyPath":"previous.key"}}}}),
            json!({"controlPlane":{"tui":{"logs":{"maxEntries":100}},"usage":{"historySize":10},"daemon":{"autoStart":false}}}),
        ] {
            assert!(ordinary(&settings, false));
        }
        assert!(!ordinary(&defaults, true));
        for settings in [
            json!({"localDirectories": ["../shared"]}),
            json!({"localDirectories": {}}),
            json!({"ownership": {"mode": "team"}}),
            json!({"ownership": {"mode": "local", "ownerId": "other"}}),
            json!({"oauth": {"enabled": true}}),
            json!({"oauth": {"enabled": "false"}}),
            json!({"oauth": {"tld": null}}),
            json!({"remotes": []}),
            json!({"controlPlane":{"secrets":{"backend":"keychain"}}}),
            json!({"controlPlane":{"secrets":{"backend":"cloud","encryptedFile":{}}}}),
            json!({"controlPlane":{"secrets":{"backend":"encrypted_file","storePlaintextInBackend":true}}}),
            json!({"controlPlane":{"secrets":{"backend":"encrypted_file","encryptedFile":{"keyPath":7}}}}),
            json!({"controlPlane":{"secrets":{"backend":"encrypted_file","encryptedFile":{"path":""}}}}),
            json!({"controlPlane":{"secrets":{"backend":"encrypted_file","encryptedFile":{"unknown":"value"}}}}),
            json!({"controlPlane":{"extensions":{}}}),
            json!({"controlPlane":{"daemon":{"autoStart":"yes"}}}),
            json!({"controlPlane":{"tui":true}}),
        ] {
            assert!(!ordinary(&settings, false), "{settings}");
        }
    }
}
