//! Read only the recorded instance. Direct and legacy records share a
//! filename. A failed Direct observation must never become a pool read.
use super::*;
use crate::{
    authored, launcher,
    native::{direct::listing, inventory::Runtime as Client},
};
use hack_runtime_core::Candidate;
use std::{
    os::unix::fs::PermissionsExt,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

fn store(dir: &Path, authored: bool) -> PathBuf {
    dir.join(".internal").join(if authored {
        "native-authored-runs"
    } else {
        "native-runs"
    })
}
fn record(path: &Path) -> Option<(saved::Record, Value)> {
    let file = saved::Record::read(path, 1024 * 1024)?;
    let value = serde_json::from_slice(file.contents()).ok()?;
    Some((file, value))
}
pub(super) fn saved(checkout: &Checkout, authored: bool) -> Vec<Option<String>> {
    let root = store(&checkout.dir, authored);
    let mut files = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|item| {
            let name = item.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".json")?;
            let key = if authored {
                stem.strip_suffix(".start").unwrap_or(stem)
            } else {
                stem
            };
            (digest(key) && item.file_type().ok()?.is_file()).then(|| item.path())
        })
        .collect::<Vec<_>>();
    files.sort();
    files
        .into_iter()
        .filter_map(|path| {
            let (_, doc) = record(&path)?;
            let branch: Option<String> =
                serde_json::from_value(doc["scope"].get("branch")?.clone()).ok()?;
            branch
                .as_ref()
                .is_none_or(|s| !s.is_empty())
                .then_some(branch)
        })
        .collect()
}

pub(super) struct Runtime<'a> {
    client: Client<'a>,
    exe: &'a Path,
    root: &'a Path,
}
impl<'a> Runtime<'a> {
    pub fn selected(exe: &'a Path, root: &'a Path, signal: &'a AtomicUsize) -> Option<Self> {
        let client = Client::select(exe, signal)?;
        let m = client.binary.metadata().ok()?;
        (m.is_file() && m.permissions().mode() & 0o111 != 0).then_some(Self { client, exe, root })
    }
    /// Reassemble by row index. Slow or failed owners do not reorder or
    /// suppress the remaining copies. Never exceed four in-flight reads.
    pub fn observe(
        &self,
        requests: &[(usize, usize)],
        configs: &[Inputs],
        rows: &mut [CopyRow<'_>],
    ) -> bool {
        let until = Instant::now() + Duration::from_secs(45);
        let next = AtomicUsize::new(0);
        let results = std::thread::scope(|scope| {
            let mut jobs = Vec::new();
            for _ in 0..requests.len().min(4) {
                jobs.push(scope.spawn(|| {
                    let mut out = vec![];
                    while Instant::now() < until && interrupted_exit(self.client.signal).is_none() {
                        let Some(&(i, c)) = requests.get(next.fetch_add(1, Ordering::Relaxed))
                        else {
                            break;
                        };
                        let row = &rows[i];
                        let data = &configs[c];
                        if let Some(obs) = self.read(row, data, until) {
                            out.push((i, c, obs));
                        }
                    }
                    out
                }));
            }
            jobs.into_iter()
                .flat_map(|job| job.join().unwrap_or_default())
                .collect::<Vec<_>>()
        });
        for (i, c, obs) in results {
            let row = &mut rows[i];
            row.state = obs.state().to_owned();
            row.address = configs[c].address(row.instance.as_deref(), &obs, true);
            row.recovery = obs.recovery;
        }
        Instant::now() < until
    }
    fn read(&self, row: &CopyRow<'_>, data: &Inputs, until: Instant) -> Option<Observation> {
        let project = data.project.as_ref()?;
        let branch = row.instance.as_deref();
        let key = saved::instance_key(branch)?;
        let dir = store(&project.dir, row.authored);
        let path = dir.join(format!("{key}.json"));
        let home = &self.client.home;
        let budget = || {
            until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(15))
        };
        if !project.unchanged() {
            return None;
        }
        let mut first = None;
        if !inputs::absent(&path) {
            let (file, doc) = record(&path)?;
            let scope = &doc["scope"];
            if scope["projectRoot"] != project.root.to_str()?
                || scope["projectDir"] != project.dir.to_str()?
                || scope.get("branch")? != &serde_json::to_value(branch).ok()?
            {
                return None;
            }
            if Path::new(scope["nativeHome"].as_str()?) != home {
                return Some(Observation {
                    recovery: hint(self.exe, row, data),
                    ..Default::default()
                });
            }
            if doc["run"].get("direct").is_some() {
                let status =
                    listing::copy(project, branch, self.exe, self.client.signal, self.root)?;
                let mut out = Observation::default();
                match status {
                    listing::Observation::Observed(items) => {
                        for item in items {
                            out.add(
                                &item.service,
                                service(&item.state, item.exit_code.map(i64::from), None),
                            )
                        }
                    }
                    listing::Observation::Pending => out.add("", "starting".into()),
                    _ => return None,
                }
                file.unchanged()?;
                return Some(out);
            }
            first = Some(file);
        }
        if !row.authored {
            first?.unchanged()?;
            return self.legacy(project, branch, until);
        }
        if first.is_none() && inputs::absent(&dir.join(format!("{key}.start.json"))) {
            return None;
        }
        let mut candidate = Candidate::discover_installed(home).ok()?;
        candidate.executable = self.client.binary.clone();
        let selected = saved::Selection::inspect(project, home, branch, &candidate)?;
        let mut out = Observation::default();
        if selected.pending() {
            out.add("", "starting".into());
            return Some(out);
        }
        let run = selected.run.as_deref()?;
        let value = self.client.read(
            &[
                "graph", "native", "control", "--run-id", run, "--action", "observe", "--json",
            ],
            Some(&project.root),
            budget(),
        )?;
        for (name, _, state) in authored::inventory(&selected, run, value)? {
            out.add(&name, state.to_owned())
        }
        first?.unchanged()?;
        Some(out)
    }
    fn legacy(
        &self,
        project: &Project,
        branch: Option<&str>,
        until: Instant,
    ) -> Option<Observation> {
        let (file, run) = saved::legacy::read(project, &self.client.home, branch)?;
        let id = run["run"].as_str()?;
        let read = |action: &str| {
            file.unchanged()?;
            let timeout = until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(15));
            self.client.read(
                &["graph", action, "--run-id", id, "--json"],
                Some(&project.root),
                timeout,
            )
        };
        let doc = read("status")?;
        let receipt = &doc["receipt"];
        if doc["journal_incomplete"] != false
            || receipt["run"] != id
            || receipt["owner"] != run["owner"]
            || receipt["namespace"] != run["namespace"]
            || receipt["plan_id"] != run["planId"]
        {
            return None;
        }
        let phase = receipt["phase"].as_str()?;
        let mut down = IndexSet::new();
        if !receipt["relay_startup"].is_null()
            && matches!(phase, "ready-observed" | "sleeping" | "idle-sleeping")
        {
            let owner = read("owner-status")?;
            if owner["ok"] != true
                || owner["foreground_alive"] != true
                || owner["run"] != id
                || owner["plan"] != run["planId"]
                || owner["phase"] != phase
            {
                return None;
            }
            for port in owner["publisher_ports"].as_array().into_iter().flatten() {
                if port["state"] == "down" {
                    down.insert(port["port"].as_u64()?);
                }
            }
            if !owner["runtime_verified"].as_bool()? && down.is_empty() {
                return None;
            }
        }
        let mut out = Observation::default();
        for (key, item) in receipt["resources"].as_object()? {
            if item["kind"] != "container" {
                continue;
            }
            let name = item["key"].as_str()?;
            if key != &format!("container:{name}") || !digest(item["id"].as_str()?) {
                return None;
            }
            let data = &doc["observations"][key];
            let failed = item["loopback_ports"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v["host_port"].as_u64().is_some_and(|p| down.contains(&p)));
            out.add(
                name,
                if failed {
                    "port-down".into()
                } else {
                    service(
                        data["state"].as_str()?,
                        data["exit_code"].as_i64(),
                        data["health"].as_str(),
                    )
                },
            );
        }
        file.unchanged()?;
        project.unchanged().then_some(out)
    }
}
fn service(state: &str, exit: Option<i64>, health: Option<&str>) -> String {
    match (state, exit, health) {
        ("exited", Some(n), _) => format!("exited ({n})"),
        ("running", _, Some(s @ ("healthy" | "unhealthy" | "starting"))) => s.into(),
        ("", _, _) => "unknown".into(),
        _ => state.to_lowercase(),
    }
}
fn hint(exe: &Path, row: &CopyRow<'_>, inputs: &Inputs) -> Option<String> {
    if row.instance.is_none()
        && !row.checkout.primary()
        && inputs.config["worktree"]["autoBranch"] != false
    {
        return None;
    }
    let launcher = launcher::display_name(exe)?;
    let root = &row.checkout.root;
    let cwd = std::env::current_dir().ok()?;
    let local = root.strip_prefix(cwd).ok();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let relative = home
        .as_ref()
        .and_then(|h| root.strip_prefix(h).ok())
        .and_then(Path::to_str)
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        });
    let (scope, path) = if let Some(path) = local {
        let name = if path.as_os_str().is_empty() {
            ".".into()
        } else {
            format!("./{}", path.to_str()?)
        };
        ("for", launcher::quote(&format!("--path={name}")))
    } else if let Some(path) = relative {
        ("for", format!("--path ~/{path}"))
    } else {
        ("from", "--path=.".to_owned())
    };
    let name = &row.checkout.name;
    let instance = row.instance.as_deref().unwrap_or("base");
    let branch = row
        .instance
        .as_ref()
        .map(|v| format!(" {}", launcher::quote(&format!("--branch={v}"))))
        .unwrap_or_default();
    Some(format!(
        "{scope} {name} ({instance}), run: {launcher} doctor {path} --native-run-mapping inspect{branch}"
    ))
}
