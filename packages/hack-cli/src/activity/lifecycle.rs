//! A direct lifecycle call respects autostart intent. Sweep background
//! results once, outside the repeated project checks.
use super::{CATALOG, Record, append, name};
use crate::{
    cli::Invocation,
    output,
    project::{self, registry},
    settings,
};
use serde_json::Value;
use std::{
    io,
    path::{Component, Path, PathBuf},
    process::ExitCode,
    time::Instant,
};

fn origin() -> String {
    let explicit = settings::var("HACK_ORIGIN").unwrap_or_default();
    if !explicit.is_empty() {
        return if CATALOG.origins.contains(&explicit) {
            explicit
        } else {
            "cli".into()
        };
    }
    if CATALOG.agent_markers.iter().any(|key| {
        settings::var(key)
            .is_some_and(|v| !matches!(v.to_ascii_lowercase().as_str(), "" | "0" | "false"))
    }) {
        "agent".into()
    } else {
        "cli".into()
    }
}

fn roots(row: &Value) -> impl Iterator<Item = &str> {
    let linked = row["worktrees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["lastSeenAt"].as_str().is_some_and(|s| !s.is_empty()))
        .map(|w| &w["path"]);
    [&row["repoRoot"], &row["projectDir"]]
        .into_iter()
        .chain(linked)
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
}

// path.resolve uses lexical normalization before trying the real spelling.
// In particular, do not search an arbitrary or missing directory for a name.
fn resolve(path: &Path) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for part in std::path::absolute(path).ok()?.components() {
        if part == Component::ParentDir {
            result.pop();
        } else {
            result.push(part);
        }
    }
    Some(result)
}

fn matching<'a>(
    registry: &'a Value,
    targets: &[PathBuf],
) -> impl Iterator<Item = (&'a Value, String, usize)> {
    registry::entries(registry).filter_map(move |(row, name)| {
        let depth = roots(row)
            .filter_map(|s| resolve(Path::new(s)))
            .filter(|root| {
                targets
                    .iter()
                    .any(|t| t == root || root.parent().is_some() && t.starts_with(root))
            })
            .filter_map(|p| p.to_str().map(|s| s.encode_utf16().count()))
            .max()?;
        Some((row, name, depth))
    })
}

fn registered(registry: &Value, targets: &[PathBuf], selected: Option<&str>) -> Option<String> {
    let mut best = None;
    let mut depth = 0;
    for (row, candidate, n) in matching(registry, targets) {
        if selected.is_some_and(|id| row["id"] != id) {
            continue;
        }
        if n > depth {
            depth = n;
            best = Some(candidate);
        }
    }
    best.filter(|n| name(n))
}

// Observe only the policy and the registration that owns it. A concurrent
// project listing may refresh lastSeenAt without changing that policy.
#[derive(PartialEq)]
struct Marker {
    id: String,
    root: PathBuf,
    dir: PathBuf,
    value: Value,
}

impl Marker {
    fn read(data: &Value, targets: &[PathBuf], selected: Option<&str>) -> Option<Option<Self>> {
        let mut rows = matching(data, targets).filter(|(row, _, _)| {
            row.get("autostart").is_some() && selected.is_none_or(|id| row["id"] == id)
        });
        let Some((row, _, _)) = rows.next() else {
            return Some(None);
        };
        if rows.next().is_some() {
            return None;
        }
        Some(Some(Self {
            id: row["id"].as_str()?.into(),
            root: row["repoRoot"].as_str()?.into(),
            dir: row["projectDir"].as_str()?.into(),
            value: row.get("autostart")?.clone(),
        }))
    }
}

pub struct Lifecycle {
    selected: Option<String>,
    marker: Option<Marker>,
    home: PathBuf,
    path: PathBuf,
    targets: [PathBuf; 2],
    branch: Option<String>,
    ts: String,
    start: Instant,
    backend: &'static str,
}

impl Lifecycle {
    pub fn select(cmd: &Invocation, project: &project::Project) -> Option<Self> {
        Self::begin(
            cmd,
            false,
            project.origin(cmd),
            project.registered_id(),
            settings::activated_cli_home().ok()?,
        )
    }

    /// A login restart can report a conclusive refusal. It has no up
    /// authorization and must not change a saved opt-in.
    pub fn restart_refusal(cmd: &Invocation, project: &project::Project) -> Option<Self> {
        Self::begin(
            cmd,
            true,
            project.origin(cmd),
            project.registered_id(),
            settings::activated_cli_home().ok()?,
        )
    }

    pub fn compose(cmd: &Invocation) -> Option<Self> {
        // Compose keeps the caller's homes even if a preview launcher is
        // pending. Only Native activates the private receipt directory.
        Self::begin(
            cmd,
            true,
            Path::new(cmd.value("path").unwrap_or(".")),
            None,
            None,
        )
    }

    pub(crate) fn registry_home(&self) -> Option<&Path> {
        self.path.parent()
    }

    fn begin(
        cmd: &Invocation,
        allow_login: bool,
        start: &Path,
        selected: Option<&str>,
        managed: Option<PathBuf>,
    ) -> Option<Self> {
        let login = settings::var("HACK_AUTOSTART_LOGIN")? == "1";
        if login && !allow_login {
            return None;
        }
        let path = if let Some(dir) = &managed {
            dir.join("projects.json")
        } else {
            settings::config_path()?.with_file_name("projects.json")
        };
        let home = managed.or_else(settings::home)?;
        let target = resolve(start)?;
        let real = target.canonicalize().ok()?;
        let targets = [target, real];
        let marker = Marker::read(&registry::read(&path)?, &targets, selected)?;
        let this = Self {
            selected: selected.map(str::to_owned),
            marker,
            home,
            path,
            targets,
            branch: cmd
                .value("branch")
                .and_then(|v| project::slug(&v.to_lowercase()))
                .filter(|b| name(b)),
            ts: output::now(),
            start: Instant::now(),
            backend: "native",
        };
        if !login {
            crate::background::sweep(&this.home);
        }
        Some(this)
    }

    pub fn admitted(&self) -> bool {
        registry::read(&self.path).is_some_and(|data| self.same_intent(&data))
    }

    pub fn same_intent(&self, data: &Value) -> bool {
        Marker::read(data, &self.targets, self.selected.as_deref())
            .is_some_and(|current| current == self.marker)
    }

    // A nested checkout or a different worktree of the same registration
    // must not inherit the right to pause a marker for the primary copy.
    pub fn marker_for(&self, project: &project::Project) -> Option<Option<&Value>> {
        let Some(marker) = &self.marker else {
            return Some(None);
        };
        (marker.root == project.root
            && marker.dir == project.dir
            && project.registered_id().is_none_or(|id| id == marker.id))
        .then_some(Some(&marker.value))
    }

    pub fn expect_marker(&mut self, data: &Value, project: &project::Project) -> Option<()> {
        let next = Marker::read(data, &self.targets, self.selected.as_deref())??;
        if next.root != project.root
            || next.dir != project.dir
            || self.marker.as_ref().is_some_and(|old| old.id != next.id)
        {
            return None;
        }
        self.marker = Some(next);
        Some(())
    }

    pub fn finish_down(self, result: &io::Result<ExitCode>, usage: bool) {
        let error = if usage {
            "E_USAGE"
        } else {
            "E_LIFECYCLE_FAILED"
        };
        self.record(result, "down", Some(error), None, vec![]);
    }

    pub fn finish_up(
        self,
        result: &io::Result<ExitCode>,
        error: Option<&'static str>,
        after_setup: bool,
        restart: bool,
    ) {
        let (action, phase) = if restart {
            ("restart", "native.restart")
        } else {
            ("up", "native.up")
        };
        self.record(result, action, error, after_setup.then_some(phase), vec![]);
    }

    pub fn finish_compose(
        mut self,
        result: &io::Result<ExitCode>,
        action: &str,
        failure: Option<&str>,
        phase: Option<&str>,
        failed_services: Vec<String>,
    ) {
        self.backend = "compose";
        self.record(result, action, failure, phase, failed_services);
    }

    fn record(
        self,
        result: &io::Result<ExitCode>,
        action: &str,
        failure: Option<&str>,
        phase: Option<&str>,
        failed_services: Vec<String>,
    ) {
        let duration_ms = (self.start.elapsed().as_millis() as u64).into();
        let outcome = match result {
            Ok(code) if *code == ExitCode::SUCCESS => "ok",
            Ok(code) if [ExitCode::from(130), ExitCode::from(143)].contains(code) => "interrupted",
            _ => "failed",
        };
        let error_code = match result {
            Ok(code)
                if *code == ExitCode::FAILURE
                    || (self.backend == "compose" && outcome == "failed") =>
            {
                failure.map(str::to_owned)
            }
            _ => None,
        };
        let project = registry::read(&self.path)
            .and_then(|d| registered(&d, &self.targets, self.selected.as_deref()));
        let row = Record {
            v: 1,
            ts: self.ts,
            project,
            branch: self.branch,
            action: action.into(),
            origin: origin(),
            backend: Some(self.backend.into()),
            outcome: outcome.into(),
            error_code,
            phase: phase.filter(|_| outcome != "ok").map(str::to_owned),
            failed_services,
            duration_ms,
        };
        let _ = append::record(&self.home, &row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn explicit_stops_use_the_deepest_registry_match_and_respect_other_owners() {
        let base = std::env::temp_dir().join(format!("hk-intent-{}", getrandom::u64().unwrap()));
        let home = base.join("state");
        let project = base.join("checkout");
        let linked = base.join("linked");
        std::fs::create_dir_all(&home).unwrap();
        let path = home.join("projects.json");
        let target = linked.join("nested");
        let targets = [target.clone(), target];
        let mut row = json!({"id":"first","name":"Mixed_Case","projectDirName":".hack",
            "repoRoot":project,"projectDir":project.join(".hack"),"createdAt":"then",
            "worktrees":[{"path":linked,"lastSeenAt":"now"}]});
        let parent = json!({"id":"second","name":"outer","projectDirName":".hack",
            "repoRoot":base,"projectDir":base.join(".hack"),"createdAt":"then"});
        let save = |row: &Value| {
            let data = json!({"version":1,"projects":[parent,row]});
            std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
        };
        let select = || Lifecycle {
            selected: None,
            marker: None,
            backend: "native",
            home: home.clone(),
            path: path.clone(),
            targets: targets.clone(),
            branch: Some("feature-x".into()),
            ts: output::now(),
            start: Instant::now(),
        };
        save(&row);
        let first = select();
        assert!(first.admitted());
        row["autostart"] = json!({"paused":false});
        save(&row);
        assert!(!first.admitted());
        row.as_object_mut().unwrap().remove("autostart");
        save(&row);
        std::fs::create_dir(home.join("commands")).unwrap();
        assert!(select().admitted());
        std::fs::remove_dir(home.join("commands")).unwrap();
        for (status, usage) in [(0, false), (1, true), (143, false), (1, false)] {
            let stop = select();
            assert!(stop.admitted());
            stop.finish_down(&Ok(ExitCode::from(status)), usage);
        }
        let result = crate::activity::read::recent(&home.join("activity.jsonl"), 10, None)
            .unwrap()
            .unwrap();
        assert_eq!(result.len(), 4);
        assert_eq!(result[0].error_code.as_deref(), Some("E_LIFECYCLE_FAILED"));
        assert_eq!(result[1].outcome, "interrupted");
        assert_eq!(result[2].error_code.as_deref(), Some("E_USAGE"));
        assert_eq!(result[3].outcome, "ok");
        assert!(
            result
                .iter()
                .all(|r| r.project.as_deref() == Some("mixed_case")
                    && r.branch.as_deref() == Some("feature-x")
                    && r.action == "down"
                    && r.backend.as_deref() == Some("native"))
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}
