//! Combine the same read-only Docker inventory as pruning with the
//! registry. A project name alone cannot claim another checkout's runtime.
mod metadata;
pub(super) mod recorded;
pub(super) mod state;
use super::{
    Engines,
    checkout::{Checkout, Hosts, Peer},
    view::{Project, Report},
};
use crate::{
    compose::{self, inventory},
    output, project,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{path::Path, rc::Rc, sync::atomic::AtomicUsize};

pub(super) struct Runtime {
    pub project: String,
    pub services: inventory::Services,
}
impl Runtime {
    pub(super) fn dir(&self) -> Option<&Path> {
        self.services.values().flatten().next()?.dir.as_deref()
    }
    fn peer<'a>(&self, p: &'a Project) -> Option<&'a Peer> {
        let dir = self.dir()?;
        p.checkout
            .copies
            .iter()
            .filter_map(|c| c.peer.as_deref())
            .find(|t| t.root == dir || t.root.join(".hack") == dir)
    }
    fn belongs(&self, row: &Value) -> bool {
        let Some(dir) = self.dir() else { return false };
        ["projectDir", "repoRoot"]
            .iter()
            .any(|key| row[*key].as_str().is_some_and(|p| Path::new(p) == dir))
    }
    pub fn running(&self) -> usize {
        self.services
            .values()
            .filter(|members| members.iter().any(|m| m.base["State"] == "running"))
            .count()
    }
}
#[derive(Serialize)]
pub(super) struct Branch {
    pub branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_freshness: Option<Value>,
    #[serde(serialize_with = "shared")]
    pub runtime: Rc<Runtime>,
    backend: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    compose_project: Option<String>,
    checkout_verified: bool,
    #[serde(flatten)]
    identity: Identity,
}

#[derive(Serialize)]
struct CheckoutIdentity {
    root: std::path::PathBuf,
    project_dir: std::path::PathBuf,
    kind: &'static str,
}

#[derive(Serialize)]
struct Identity {
    branch_name: Option<String>,
    branch_name_source: Option<&'static str>,
    checkout: Option<CheckoutIdentity>,
    hosts: Hosts,
    hosts_source: &'static str,
    url: Option<String>,
    url_host: Option<&'static str>,
}

pub(super) fn sites(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(|c: char| c.is_whitespace() || c == ',')
        .filter(move |_| !raw.contains("{{"))
        .filter_map(compose::concrete_host)
}

fn runtime_hosts(runtime: &Runtime) -> Hosts {
    let mut result = Hosts::new();
    for (name, containers) in &runtime.services {
        let mut hosts = Vec::new();
        for member in containers {
            for (key, value) in member.labels.as_object().into_iter().flatten() {
                if compose::site_label(key)
                    && let Some(s) = value.as_str()
                {
                    hosts.extend(sites(s).map(str::to_lowercase));
                }
            }
        }
        if !hosts.is_empty() {
            hosts.sort_by(|a, b| output::locale_cmp(a, b));
            hosts.dedup();
            result.insert(name.clone(), hosts);
        }
    }
    result
}

fn shared<S: serde::Serializer>(runtime: &Runtime, serializer: S) -> Result<S::Ok, S::Error> {
    runtime.serialize(serializer)
}

fn qualify(p: &Project, branch: &str) -> Option<Hosts> {
    let root = Path::new(p.row["repoRoot"].as_str()?);
    qualify_at(
        root,
        &p.checkout.sites,
        p.checkout.dev_host.as_deref(),
        branch,
    )
}
fn qualify_at(root: &Path, hosts: &Hosts, dev_host: Option<&str>, branch: &str) -> Option<Hosts> {
    if hosts.is_empty() {
        return Some(Hosts::new());
    }
    let project = project::Project::exact(root, &root.join(".hack"))?;
    let host = dev_host?;
    let qualify = compose::branch_routes(&project, &json!({"dev_host":host}), branch)?;
    let mut result = Hosts::new();
    for (name, items) in hosts {
        let mut qualified = items.iter().filter_map(|s| qualify(s)).collect::<Vec<_>>();
        qualified.sort_by(|a, b| output::locale_cmp(a, b));
        if !qualified.is_empty() {
            result.insert(name.clone(), qualified);
        }
    }
    Some(result)
}
impl Branch {
    fn new(p: &Project, branch: &str, runtime: Rc<Runtime>) -> Option<Self> {
        let peer = runtime.peer(p);
        let verified = p.checkout.present && (peer.is_some() || runtime.belongs(p.row));
        let base = peer.map_or(p.checkout.branch_base.as_deref(), |t| {
            t.branch_base.as_deref()
        });
        let compose_project = verified.then(|| format!("{}--{branch}", base.unwrap_or(&p.name)));
        let identity = Identity::for_owner(p, branch, verified, runtime_hosts(&runtime), peer)?;
        Some(Self {
            branch: branch.into(),
            env_freshness: None,
            runtime,
            backend: "compose",
            compose_project,
            checkout_verified: verified,
            identity,
        })
    }
}

impl Identity {
    fn for_owner(
        p: &Project,
        branch: &str,
        verified: bool,
        labels: Hosts,
        peer: Option<&Peer>,
    ) -> Option<Self> {
        let checkout = if let Some(t) = peer {
            Some(CheckoutIdentity {
                root: t.root.clone(),
                project_dir: t.root.join(".hack"),
                kind: "worktree",
            })
        } else if verified {
            Some(CheckoutIdentity {
                root: p.row["repoRoot"].as_str()?.into(),
                project_dir: p.row["projectDir"].as_str()?.into(),
                kind: "primary",
            })
        } else {
            None
        };
        if p.checkout.native && verified {
            // The listing has no route proof for a recorded authored branch.
            return Some(Self {
                branch_name: Some(branch.to_owned()),
                branch_name_source: Some("recorded"),
                checkout,
                hosts: Hosts::new(),
                hosts_source: "unavailable",
                url: None,
                url_host: None,
            });
        }
        let from_labels = !labels.is_empty();
        let hosts = if from_labels {
            labels
        } else if let Some(t) = peer {
            qualify_at(&t.root, &t.sites, t.dev_host.as_deref(), branch)?
        } else if verified {
            qualify(p, branch)?
        } else {
            Hosts::new()
        };
        let url = if verified {
            peer.map_or(p.checkout.url.as_ref(), |t| t.url.as_ref())
                .map(|v| v.replacen("https://", &format!("https://{branch}."), 1))
        } else {
            None
        };
        let recorded = verified
            .then(|| {
                p.checkout
                    .copies
                    .iter()
                    .find(|c| {
                        c.peer.as_deref().map(|t| &t.root) == peer.map(|t| &t.root)
                            && c.branch.as_deref() == Some(branch)
                    })
                    .and_then(|c| c.reported.clone())
            })
            .flatten();
        let remembered = peer
            .and_then(|t| t.registration.as_ref())
            .filter(|name| project::slug(name).as_deref() == Some(branch));
        let (branch_name, branch_name_source) = match (recorded, remembered) {
            (Some(name), _) => (Some(name), Some("recorded")),
            (_, Some(name)) => (Some(name.clone()), Some("worktree_registration")),
            _ => (None, None),
        };
        let url_host = url.as_ref().map(|_| "dev");
        Some(Self {
            branch_name_source,
            branch_name,
            checkout,
            hosts,
            hosts_source: if from_labels {
                "runtime_labels"
            } else {
                "config"
            },
            url,
            url_host,
        })
    }
}

#[derive(Default)]
pub(super) struct Listing {
    pub recorded: Vec<recorded::Recorded>,
    pub native_branch: bool,
    pub implicit_direct: bool,
    pub observation: Option<crate::native::direct::listing::Observation>,
    pub meta: Option<Option<super::meta::Meta>>,
    pub caddy: Option<String>,
    pub status: Option<super::status::Status>,
    pub available: bool,
    pub cached_running: Option<bool>,
    pub provider: Option<&'static str>,
    primary: Option<Rc<Runtime>>,
    // A linked checkout may opt out of automatic branch names. Only
    // its exact Compose working directory can own that base runtime.
    pub bases: std::collections::HashMap<std::path::PathBuf, Rc<Runtime>>,
    pub branches: Vec<Branch>,
    pub dev_host: Option<String>,
}
impl Listing {
    pub fn runtime(&self) -> Option<&Runtime> {
        self.primary.as_deref()
    }
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut hosts = 0;
        let mut total = 0;
        let mut running = 0;
        for member in self
            .primary
            .iter()
            .chain(self.branches.iter().map(|b| &b.runtime))
            .chain(self.bases.values())
            .flat_map(|r| r.services.values().flatten())
        {
            if member.labels["hack.lifecycle.process"] == "true" {
                hosts += 1
            } else {
                total += 1;
                running += usize::from(member.base["State"] == "running");
            }
        }
        (hosts, total, running)
    }
}

fn base_name(p: &Project, runtime: &Runtime) -> Option<String> {
    let mut prefix = format!("{}--", p.name);
    let peer = runtime.peer(p);
    if (runtime.belongs(p.row) || peer.is_some())
        && let Some(base) = peer.map_or(p.checkout.branch_base.as_ref(), |t| t.branch_base.as_ref())
    {
        if runtime.project == *base {
            return None;
        }
        let expected = format!("{base}--");
        if (expected.len() > prefix.len() || !runtime.project.starts_with(&prefix))
            && runtime.project.starts_with(&expected)
        {
            prefix = expected
        }
    }
    Some(runtime.project.strip_prefix(&prefix)?.to_string()).filter(|s| !s.is_empty())
}

/// Preserve owners outside a --project filter. A legacy prefix on
/// another registered checkout is not a branch of the selected one.
struct Owners {
    paths: std::collections::HashMap<std::path::PathBuf, String>,
    names: std::collections::HashMap<String, usize>,
}
impl Owners {
    fn read(data: &Value) -> Option<Self> {
        let mut paths = std::collections::HashMap::new();
        let mut names = std::collections::HashMap::new();
        for (row, name) in project::registry::entries(data) {
            *names.entry(name).or_default() += 1;
            let id = row["id"].as_str()?;
            for key in ["repoRoot", "projectDir"] {
                paths.insert(Path::new(row[key].as_str()?).to_owned(), id.to_owned());
            }
        }
        Some(Self { paths, names })
    }
    fn permits(&self, p: &Project, r: &Runtime) -> bool {
        match r.dir().and_then(|dir| self.paths.get(dir)) {
            Some(owner) => p.row["id"] == owner.as_str(),
            None => self.names.get(&p.name) == Some(&1),
        }
    }
}

fn assign(
    owners: &Owners,
    p: &mut Project,
    pool: &mut indexmap::IndexMap<String, Rc<Runtime>>,
) -> Option<()> {
    let base = p.checkout.compose.as_deref();
    let named = base.into_iter().chain([p.name.as_str()]).find(|key| {
        pool.get(*key)
            .is_some_and(|r| owners.permits(p, r) && (r.dir().is_none() || r.belongs(p.row)))
    });
    let key = if let Some(name) = named {
        Some(name.to_string())
    } else {
        let mut legacies = pool
            .values()
            .filter(|r| !r.project.contains("--") && r.belongs(p.row));
        legacies
            .next()
            .filter(|_| legacies.next().is_none())
            .map(|r| r.project.clone())
    };
    p.live.primary = key.and_then(|k| pool.shift_remove(&k));
    for copy in &p.checkout.copies {
        if copy.branch.is_some() {
            continue;
        }
        let (Some(peer), Some(name)) = (&copy.peer, &copy.compose) else {
            continue;
        };
        let Some(runtime) = pool.get(name) else {
            continue;
        };
        if runtime.dir() == Some(peer.root.join(".hack").as_path()) && owners.permits(p, runtime) {
            p.live
                .bases
                .insert(peer.root.clone(), pool.shift_remove(name)?);
        }
    }
    let branches = pool
        .values()
        .filter(|r| owners.permits(p, r))
        .filter_map(|r| Some((base_name(p, r)?, r.project.clone())))
        .collect::<Vec<_>>();
    for (name, key) in branches {
        let branch = Branch::new(p, &name, pool.get(&key)?.clone())?;
        if branch.checkout_verified {
            pool.shift_remove(&key);
        }
        p.live.branches.push(branch);
    }
    Some(())
}

#[derive(Clone)]
pub(super) struct Scan {
    pub available: bool,
    pub provider: Option<&'static str>,
    pub pool: indexmap::IndexMap<String, Rc<Runtime>>,
    pub(super) report: Report,
}

pub(super) fn scan(
    signal: &AtomicUsize,
    cmd: &crate::cli::Invocation,
    timings: &output::Timings,
) -> Option<Scan> {
    let checked = output::now();
    let (provider, result) = inventory::read(
        signal,
        cmd.flag("include-global"),
        cmd.flag("json"),
        timings,
    )?;
    let available = result.is_ok();
    let (inventory, error) = match result {
        Ok(v) => (v, None),
        Err(e) => (Default::default(), Some(e)),
    };
    let mut pool = indexmap::IndexMap::new();
    for (project, services) in inventory {
        let mut runtime = Runtime {
            project: project.clone(),
            services,
        };
        if let Some(dir) = runtime.dir().filter(|d| {
            d.is_absolute()
                && matches!(
                    d.file_name().and_then(|n| n.to_str()),
                    Some(".hack" | ".dev")
                )
        }) {
            let members = timings.measure("lifecycle_ms", || {
                inventory::processes(&project, dir, signal)
            });
            for (name, member) in members {
                runtime.services.entry(name).or_default().push(member);
            }
        }
        pool.insert(project, Rc::new(runtime));
    }
    Some(Scan {
        pool,
        available,
        provider,
        report: Report::observed(checked, error),
    })
}

pub(super) fn project(
    scan: Scan,
    projects: &mut Vec<Project<'_>>,
    engines: &Engines,
    registry: &Value,
    cmd: &crate::cli::Invocation,
    filter: Option<&str>,
) -> Option<Report> {
    let Scan {
        mut pool,
        available,
        provider,
        report,
    } = scan;
    for p in projects.iter() {
        if (p.checkout.native || engines.select(p.checkout.engine).0 == "native")
            && p.live.observation.is_none()
        {
            return None;
        }
        // Check the original inventory before assigning rows. Assignment can
        // consume an ambiguous name or directory for an earlier registration.
        if p.checkout.native
            && pool.values().any(|runtime| {
                runtime.belongs(p.row)
                    || runtime.project == p.name
                    || Some(&runtime.project) == p.checkout.compose.as_ref()
            })
        {
            return None;
        }
    }
    let mut owners = Owners::read(registry)?;
    for p in projects.iter() {
        for t in p.checkout.copies.iter().filter_map(|c| c.peer.as_deref()) {
            let id = p.row["id"].as_str()?;
            for path in [t.root.clone(), t.root.join(".hack")] {
                if owners
                    .paths
                    .insert(path.clone(), id.to_owned())
                    .is_some_and(|seen| seen != id)
                {
                    return None;
                }
                // A remembered path alone never assigns live services.
                if t.branch_base.is_none() && pool.values().any(|r| r.dir() == Some(path.as_path()))
                {
                    return None;
                }
            }
        }
    }
    for p in projects.iter_mut() {
        p.live.available = available;
        p.live.provider = provider;
        if p.checkout.native {
            p.checkout.compose = None;
        } else {
            assign(&owners, p, &mut pool)?;
        }
    }
    if cmd.flag("all") {
        for (name, runtime) in pool {
            if filter.is_some() && project::slug(&name).as_deref() != filter
                || projects.iter().any(|p| p.name == name)
            {
                continue;
            }
            projects.push(Project {
                row: &Value::Null,
                name,
                checkout: Checkout::default(),
                live: Listing {
                    available,
                    provider,
                    primary: Some(runtime),
                    ..Default::default()
                },
            })
        }
        projects.sort_by(|a, b| output::locale_cmp(&a.name, &b.name));
    }
    Some(report)
}

fn instance<'a>(p: &Project, slug: &'a str, raw: &'a str) -> &'a str {
    if p.checkout.native { raw } else { slug }
}

/// Match the same first record as the public projection. The registry
/// supplies candidates only. A linked run must also belong to this Git
/// checkout, and the Direct store checks its scope, home and owner.
pub(super) fn observe_native(
    p: &Project,
    branch: Option<(&str, &str)>,
    exe: &Path,
    signal: &AtomicUsize,
) -> Option<crate::native::direct::listing::Observation> {
    use crate::native::direct::listing;
    let branch = branch.map(|(slug, raw)| instance(p, slug, raw));
    let root = Path::new(p.row["repoRoot"].as_str()?);
    if let Some(name) = branch {
        if name.len() > 256 || name.chars().any(char::is_control) {
            return None;
        }
        if let Some(record) = p.live.recorded.iter().find(|r| r.branch == name) {
            let checkout = record.identity.checkout.as_ref()?;
            if checkout.root != root {
                let project = project::Project::exact(&checkout.root, &checkout.project_dir)?;
                let link = crate::worktree::linked(&project.root, signal)??;
                if link.primary != root {
                    return None;
                }
                if p.checkout.native {
                    crate::inputs::Authored::selected_path(&project, &project.root)?;
                }
                let result = listing::copy(&project, branch, exe, signal, root)?;
                return (project.unchanged() && link.unchanged(&project.root, signal))
                    .then_some(result);
            }
        }
    }
    let project = project::Project::exact(root, Path::new(p.row["projectDir"].as_str()?))?;
    listing::read(&project, branch, exe, signal)
}

/// Pick the checkout before reading any other registration's runtime.
/// The user-visible filter still comes only from an explicit selector.
pub(super) fn branch_filter(registry: &Value) -> Option<Option<String>> {
    let Some(cwd) = project::Project::branch_context()? else {
        return Some(None);
    };
    for (row, name) in project::registry::entries(registry) {
        if Path::new(row["projectDir"].as_str()?) == cwd.dir {
            return project::slug(&name).map(Some);
        }
        if row["worktrees"].as_array().is_some_and(|entries| {
            entries.iter().any(|item| {
                item["path"]
                    .as_str()
                    .is_some_and(|path| Path::new(path) == cwd.root)
            })
        }) {
            // A read-only branch filter scopes the view to this registration.
            // The selected checkout still has to prove its Git membership.
            return project::slug(&name).map(Some);
        }
    }
    let config = compose::Compose::settings(&cwd, &cwd.root)?;
    Some(
        config
            .get("name")
            .and_then(Value::as_str)
            .and_then(project::slug),
    )
}

/// The requested branch filters copies, leaving the public filter tied to
/// the caller's project selector. Discovery is local and never registers
/// or writes a usage sidecar in observation mode.
pub(super) fn project_branch(
    projects: &mut Vec<Project<'_>>,
    branch: &str,
    raw_branch: &str,
    scoped: bool,
    engines: &Engines,
    observing_runtime: bool,
) -> Option<()> {
    for p in projects.iter_mut() {
        if p.row.is_null() {
            return None;
        }
        // The public filter is a slug. Authored runs are keyed by
        // the exact, trimmed instance name, even across worktrees.
        let instance = instance(p, branch, raw_branch);
        p.live.recorded.retain(|r| r.branch == instance);
        p.live.recorded.truncate(1);
        p.checkout
            .copies
            .retain(|c| c.branch.as_deref() == Some(branch));
        p.checkout.copies.truncate(1);
        p.live.bases.clear();
        p.live.branches.retain(|r| r.branch == branch);
        let recorded = p.live.recorded.first();
        p.live.native_branch = engines.select(p.checkout.engine).0 == "native";
        if p.checkout.native {
            p.live.native_branch |= p.live.observation.is_some() || recorded.is_some();
            if !p.live.native_branch {
                return None;
            }
        } else if !p.live.native_branch
            && recorded.is_some()
            && p.live.branches.is_empty()
            && p.checkout.copies.is_empty()
        {
            // Offline projection uses the saved branch without selecting a live
            // engine. A live override must also observe it under that engine.
            if observing_runtime {
                return None;
            }
            p.live.native_branch = true;
        }
        let copy = p.live.branches.first();
        let configured = p.checkout.copies.first();
        p.live.primary = copy
            .filter(|_| !p.live.native_branch)
            .map(|b| b.runtime.clone());
        let linked = configured.and_then(|copy| copy.peer.as_ref());
        let configured_host = configured.and_then(|_| {
            linked.map_or(p.checkout.dev_host.as_deref(), |peer| {
                peer.dev_host.as_deref()
            })
        });
        p.live.dev_host = configured_host
            .or_else(|| p.row["devHost"].as_str())
            .filter(|s| !s.is_empty())
            .map(|s| format!("{branch}.{s}"));
        p.checkout.url = copy
            .and_then(|b| b.identity.url.clone())
            .or_else(|| configured.and_then(|c| c.url.clone()))
            .or_else(|| p.live.dev_host.as_ref().map(|h| format!("https://{h}")));
        p.checkout.compose = Some(
            copy.and_then(|b| b.compose_project.clone())
                .or_else(|| configured.and_then(|c| c.compose.clone()))
                .unwrap_or_else(|| {
                    format!(
                        "{}--{branch}",
                        p.checkout.compose.as_deref().unwrap_or(&p.name)
                    )
                }),
        );
        if let Some(peer) = linked {
            p.checkout.services = Some(peer.services.clone());
            p.checkout.defs = peer.defs.clone();
        }
        p.checkout.hosts = if let Some(copy) = copy {
            Some(copy.identity.hosts.clone())
        } else if let Some(record) = recorded {
            Some(record.identity.hosts.clone())
        } else if let Some(peer) = linked {
            Some(qualify_at(
                &peer.root,
                &peer.sites,
                peer.dev_host.as_deref(),
                branch,
            )?)
        } else if let Some(hosts) = &p.checkout.hosts {
            let mut projected = Hosts::new();
            let root = p.row["repoRoot"].as_str()?;
            if let Some(host) = p.row["devHost"].as_str() {
                let project = project::Project::exact(
                    Path::new(root),
                    Path::new(p.row["projectDir"].as_str()?),
                )?;
                let qualify = compose::branch_routes(&project, &json!({"dev_host":host}), branch)?;
                for (service, labels) in hosts {
                    projected.insert(
                        service.clone(),
                        labels.iter().filter_map(|s| qualify(s)).collect(),
                    );
                }
                Some(projected)
            } else {
                Some(hosts.clone())
            }
        } else if !p.checkout.copies.is_empty() {
            Some(Hosts::new())
        } else {
            None
        };
    }
    if !scoped {
        projects.retain(|p| {
            !p.live.branches.is_empty()
                || !p.checkout.copies.is_empty()
                || !p.live.recorded.is_empty()
        });
    }
    Some(())
}

// Only reconstruct fields consumed by route and freshness checks. The
// response keeps the daemon's exact metadata and service ordering.
fn cached_runtime(data: &Value) -> Option<Rc<Runtime>> {
    let dir = data["working_dir"].as_str().map(std::path::PathBuf::from);
    let mut services = inventory::Services::new();
    for service in data["services"].as_array()? {
        let name = service["service"].as_str()?;
        let mut containers = Vec::new();
        for row in service["containers"].as_array()? {
            containers.push(inventory::Container {
                id: row["id"].as_str().unwrap_or_default().into(),
                dir: row["working_dir"]
                    .as_str()
                    .map(std::path::PathBuf::from)
                    .or_else(|| dir.clone()),
                labels: row["labels"].clone(),
                base: json!({"State":row["state"].as_str()?,"Ports":row["ports"]}),
                detail: Value::Null,
            });
        }
        if services.insert(name.into(), containers).is_some() {
            return None;
        }
    }
    Some(Rc::new(Runtime {
        project: data["project"].as_str()?.into(),
        services,
    }))
}

pub(super) fn cached(p: &mut Project, row: &Value) -> Option<()> {
    p.live.cached_running = Some(row["status"] == "running");
    p.checkout.url = row["open_url"]
        .as_str()
        .or_else(|| row["dev_host"].as_str())
        .map(str::to_owned);
    p.checkout.hosts = if row["service_hosts"].is_null() {
        None
    } else {
        Some(serde_json::from_value(row["service_hosts"].clone()).ok()?)
    };
    p.live.available = row["status"] != "unknown" && row["runtime_status"] != "unknown";
    if !row["runtime"].is_null() {
        p.live.primary = Some(cached_runtime(&row["runtime"])?);
    }
    for item in row["branch_runtime"].as_array().into_iter().flatten() {
        let branch = Branch::new(
            p,
            item["branch"].as_str()?,
            cached_runtime(&item["runtime"])?,
        )?;
        p.live.branches.push(branch);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cli::CLI, native::direct::listing::Observation};
    #[test]
    fn authored_direct_requires_a_live_observation_and_an_unambiguous_inventory() {
        let registry = json!({"version":1,"projects":[
        {"id":"first","name":"other","repoRoot":"/other","projectDir":"/other/.hack","projectDirName":".hack"},
        {"id":"second","name":"lab","repoRoot":"/lab","projectDir":"/lab/.hack","projectDirName":".hack"}
        ]});
        let cmd = CLI
            .parse(&["projects", "--observe", "--runtime", "--json"].map(Into::into))
            .unwrap();
        let engines = Engines {
            environment: None,
            global: None,
            scoped: None,
        };
        let inspect = |name: &str, dir: Option<&str>, observed: bool| {
            let mut projects = vec![
                Project {
                    row: &registry["projects"][0],
                    name: "other".into(),
                    checkout: Checkout {
                        present: true,
                        compose: Some("lab".into()),
                        ..Default::default()
                    },
                    live: Default::default(),
                },
                Project {
                    row: &registry["projects"][1],
                    name: "lab".into(),
                    checkout: Checkout {
                        present: true,
                        native: true,
                        compose: Some("generated".into()),
                        ..Default::default()
                    },
                    live: Default::default(),
                },
            ];
            let row = &mut projects[1];
            if observed {
                row.live.observation = Some(Observation::NotStarted);
                row.live.implicit_direct = true;
            }
            let container = inventory::Container {
                id: "id".into(),
                dir: dir.map(Into::into),
                base: json!({}),
                detail: Value::Null,
                labels: Value::Null,
            };
            let runtime = Runtime {
                project: name.into(),
                services: [("api".into(), vec![container])].into(),
            };
            let scan = Scan {
                available: true,
                provider: Some("Docker Engine"),
                pool: [(name.into(), Rc::new(runtime))].into(),
                report: Default::default(),
            };
            project(scan, &mut projects, &engines, &registry, &cmd, None)?;
            assert!(projects[1].live.runtime().is_none());
            assert!(projects[1].checkout.compose.is_none());
            Some(())
        };
        assert!(inspect("other", Some("/other"), true).is_some());
        assert!(inspect("other", None, false).is_none());
        assert!(inspect("lab", None, true).is_none());
        assert!(inspect("generated", None, true).is_none());
        assert!(inspect("alias", Some("/lab/.hack"), true).is_none());
        assert!(inspect("alias", Some("/lab"), true).is_none());
    }
}
