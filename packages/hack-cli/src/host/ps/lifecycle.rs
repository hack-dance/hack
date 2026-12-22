mod tmux;
use crate::host::processes::Snapshot;
use crate::{
    compose::{self, supervisor},
    inputs, output,
    project::registry,
    settings,
};
use indexmap::IndexMap;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(PartialEq)]
pub(super) struct Source {
    dir: PathBuf,
    root: String,
    project: String,
    entries: Option<Vec<Value>>,
}

/// Resolve all selected checkouts before probing their owners.
pub(super) fn plan(path: &Path, filter: Option<&str>) -> Option<Vec<Source>> {
    let data = registry::read(path)?;
    let mut directories = IndexMap::new();
    for (row, _) in registry::entries(&data) {
        let project = row["name"].as_str()?;
        if filter.is_some_and(|name| name != project) {
            continue;
        }
        let root = row["repoRoot"].as_str()?;
        let dir = PathBuf::from(row["projectDir"].as_str()?);
        if !dir.is_absolute() || !Path::new(root).is_absolute() {
            return None;
        }
        directories.insert(dir, (root, project));
        if !row["worktrees"].is_null() {
            for wt in row["worktrees"].as_array()? {
                if wt["lastSeenAt"].as_str().is_none_or(str::is_empty) {
                    continue;
                }
                let Some(path) = wt["path"].as_str().filter(|p| !p.is_empty()) else {
                    continue;
                };
                if !Path::new(path).is_absolute() {
                    return None;
                }
                directories.insert(
                    Path::new(path).join(row["projectDirName"].as_str()?),
                    (path, project),
                );
            }
        }
    }
    if directories.len() > 1024 {
        return None;
    }
    let mut sources = vec![];
    for (dir, (root, project)) in directories {
        if inputs::absent(&dir.join(".internal/lifecycle/state.json")) {
            compose::only_logs(&dir)?;
            continue;
        }
        let entries = compose::lifecycle_records(&dir);
        if let Some(entries) = &entries {
            if entries
                .iter()
                .any(|e| !matches!(e["backend"].as_str(), Some("supervisor" | "tmux")))
            {
                return None;
            }
            if entries.is_empty() {
                continue;
            }
        }
        sources.push(Source {
            dir,
            root: root.into(),
            project: project.into(),
            entries,
        });
    }
    Some(sources)
}

fn entry_row(
    source: &Source,
    entry: &Value,
    snapshot: Option<&Snapshot>,
    signal: &AtomicUsize,
) -> Value {
    let branch = entry["branch"]
        .as_str()
        .map(settings::trim)
        .filter(|s| !s.is_empty());
    let mut row = json!({
        "project":entry["projectName"].as_str().unwrap_or_default().trim(),
        "projectRoot":source.root,"branch":branch,
        "session":entry["sessionName"].as_str().unwrap_or_default().trim(),
        "backend":entry["backend"],"lifetime":"persistent","definitionSource":"persisted",
        "processGroupIds":[],"observedPids":[],"liveCpuTimeMs":null,"liveRssBytes":null,"elapsedMs":null,
        "ownership":"unknown","attention":"ownership_unverified"
    });
    if entry["backend"] == "tmux" {
        tmux::fill(&mut row, source, entry, snapshot, signal);
        return row;
    }
    let Some(receipt) = supervisor::observe(&source.dir, entry, signal)
        .filter(|r| r.unknown_process_names.is_empty())
    else {
        return row;
    };
    let live: std::collections::HashSet<_> = receipt
        .live_process_names
        .iter()
        .map(String::as_str)
        .collect();
    let sessions: Vec<_> = receipt
        .processes
        .iter()
        .filter(|p| live.contains(supervisor::name(p)))
        .map(|p| p.process_group_id)
        .collect();
    row["sessionIds"] = json!(sessions);
    if live.is_empty() {
        row["ownership"] = "absent".into();
        row["attention"] = "session_absent_review_state".into();
    } else {
        row["ownership"] = "owned-healthy".into();
        row["attention"] = Value::Null;
    }
    row
}

pub(super) fn observe(
    sources: &[Source],
    snapshot: Option<&Snapshot>,
    signal: &AtomicUsize,
) -> Vec<Value> {
    let mut rows = vec![];
    for source in sources {
        let Some(entries) = &source.entries else {
            rows.push(json!({"project":source.project,"projectRoot":source.root,
                "session":null,"ownership":"unknown","status":"unknown",
                "reason":"state_unreadable","attention":"state_unreadable"}));
            continue;
        };
        for entry in entries {
            if signal.load(Ordering::Relaxed) != 0 {
                return rows;
            }
            rows.push(entry_row(source, entry, snapshot, signal));
        }
    }
    rows
}

pub(super) fn table(out: &mut dyn io::Write, entries: &[Value], color: bool) -> io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let rows = entries
        .iter()
        .map(|entry| {
            let label = |field: &str| output::label(entry[field].as_str().unwrap_or("null"));
            [
                label("project"),
                label("session"),
                "persistent".into(),
                label("ownership"),
            ]
        })
        .collect::<Vec<_>>();
    let cells = rows
        .iter()
        .map(|r| r.each_ref().map(String::as_str))
        .collect::<Vec<_>>();
    output::display::write_table(
        out,
        ["Project", "Session", "Lifetime", "Ownership"],
        &cells,
        color,
    )
}
