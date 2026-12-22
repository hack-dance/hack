//! Progress belongs to a single login run. The boot claim on an individual
//! project survives the run and is committed before inspecting the engine.
//! No registry lock spans a Docker call or a child process.
use super::{Global, Outcome, change, policy};
use crate::{output, process, project::registration::Edit, saved::Directory};
use serde_json::{Value, json};
use std::{path::Path, sync::atomic::AtomicUsize};

pub(super) struct Run<'a> {
    pub root: &'a Path,
    pub directory: &'a Directory,
    pub signal: &'a AtomicUsize,
    pub id: &'a str,
    pub boot: &'a str,
}

pub(super) fn matches_target(row: &Value, expected: &Value) -> bool {
    ["id", "projectDir", "projectDirName", "repoRoot"]
        .iter()
        .all(|k| row[k] == expected[k])
        && row["autostart"]["branch"] == expected["autostart"]["branch"]
        && row.get("autostartRequiresReview").is_none()
}

fn unique(data: &Value, expected: &Value) -> Option<usize> {
    let rows = data["projects"].as_array()?;
    let mut found = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row["id"] == expected["id"]);
    let (i, row) = found.next()?;
    (found.next().is_none() && matches_target(row, expected)).then_some(i)
}
fn open(data: &Value, id: &str) -> bool {
    let record = &data["autostartGlobal"]["loginRun"];
    record["runId"] == id && record["inProgress"] == true
}

impl Run<'_> {
    fn active(&self, data: &Value) -> bool {
        process::interrupted_exit(self.signal).is_none()
            && open(data, self.id)
            && Global::read(data).is_some_and(|g| !g.paused)
    }
    fn current(&self, data: &Value, expected: &Value) -> Option<usize> {
        if !self.active(data) {
            return None;
        }
        let index = unique(data, expected)?;
        let marker = &data["projects"][index]["autostart"];
        (change::valid_marker(marker)
            && marker["paused"] == false
            && data["autostartGlobal"]["loginRun"]["pending"]
                .as_array()?
                .contains(&expected["id"]))
        .then_some(index)
    }
    pub fn active_run(&self) -> Option<bool> {
        if process::interrupted_exit(self.signal).is_some() {
            return Some(false);
        }
        let edit = Edit::wait(self.root, self.directory, self.signal)?;
        Some(self.active(&edit.data))
    }
    pub fn ready(&self) -> Option<bool> {
        let mut edit = Edit::wait(self.root, self.directory, self.signal)?;
        if !self.active(&edit.data) {
            return Some(false);
        }
        edit.data["autostartGlobal"]["loginRun"]["waitingForEngine"] = json!(false);
        edit.publish(|| self.active(&edit.data)).ok()?;
        Some(true)
    }
    pub fn claim(&self, project: &Value) -> Option<bool> {
        let mut edit = Edit::wait(self.root, self.directory, self.signal)?;
        let Some(i) = self.current(&edit.data, project) else {
            return Some(false);
        };
        let attempted = &mut edit.data["projects"][i]["autostart"]["lastAttemptBootId"];
        if *attempted == self.boot || *attempted != project["autostart"]["lastAttemptBootId"] {
            return Some(false);
        }
        *attempted = json!(self.boot);
        edit.publish(|| self.active(&edit.data)).ok()?;
        Some(true)
    }
    pub fn wanted(&self, project: &Value) -> Result<(), &'static str> {
        if process::interrupted_exit(self.signal).is_some() {
            return Err("daemon_stopped");
        }
        let edit = Edit::wait(self.root, self.directory, self.signal).ok_or("target_changed")?;
        // A newer pass retires the old progress display, but it cannot take
        // over this boot's existing claim. Finish it unless intent changed.
        if Global::read(&edit.data).is_none_or(|g| g.paused) {
            return Err("global_paused");
        }
        let i = unique(&edit.data, project).ok_or("target_changed")?;
        let marker = &edit.data["projects"][i]["autostart"];
        if !change::valid_marker(marker) || marker["paused"] != false {
            return Err("paused");
        }
        if marker["lastAttemptBootId"] != self.boot {
            return Err("target_changed");
        }
        Ok(())
    }
    pub fn record(&self, project: &Value, outcome: Outcome) -> Option<()> {
        // Complete an already published claim even after a stop request.
        let mut edit = Edit::wait(self.root, self.directory, &AtomicUsize::new(0))?;
        let data = &mut edit.data;
        let mut changed = false;
        if let Some(i) = unique(data, project) {
            let marker = &mut data["projects"][i]["autostart"];
            if change::valid_marker(marker) && marker["lastAttemptBootId"] == self.boot {
                marker["lastResult"] =
                    json!({"status":outcome.status,"reason":outcome.reason,"at":output::now()});
                if outcome.status == "skipped"
                    && outcome
                        .reason
                        .is_some_and(|r| policy::manual(r) || r == "executable_path_untrusted")
                {
                    marker["lastAttemptBootId"] = Value::Null
                }
                changed = true
            }
        }
        if open(data, self.id) {
            let record = &mut data["autostartGlobal"]["loginRun"];
            let pending = record["pending"].as_array_mut()?;
            let id = &project["id"];
            if pending.contains(id) {
                pending.retain(|item| item != id);
                if matches!(outcome.status, "started" | "already_running") {
                    record["started"].as_array_mut()?.push(id.clone());
                } else if !outcome.cancelled() {
                    record["failed"].as_array_mut()?.push(id.clone());
                }
                changed = true
            }
        }
        if changed {
            edit.publish(|| true).ok()?
        }
        Some(())
    }
    pub fn finish(&self, waiting: bool) -> Option<(Value, bool)> {
        let mut edit = Edit::wait(self.root, self.directory, &AtomicUsize::new(0))?;
        if !open(&edit.data, self.id) {
            return Some((edit.data.clone(), false));
        }
        let waiting = waiting && self.active(&edit.data);
        let run = &mut edit.data["autostartGlobal"]["loginRun"];
        run["inProgress"] = json!(false);
        run["waitingForEngine"] = json!(waiting);
        if !waiting {
            run["pending"] = json!([])
        }
        edit.publish(|| true).ok()?;
        Some((edit.data.clone(), waiting))
    }
}
