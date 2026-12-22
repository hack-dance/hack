//! Read the selected Rust runtime without starting it. Graph references
//! are attributed only after a private receipt and namespace agree.
use super::*;
use crate::native::inventory::Runtime;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

mod runs;

fn count(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
}
fn disk(rows: &mut Rows, data: &Value) -> Option<bool> {
    if data["scope"] != "candidate-state-metadata-only" {
        return None;
    }
    let complete = data["complete"].as_bool()?;
    count(&data["total_logical_file_bytes"])?;
    let categories = data["categories"].as_object()?;
    for key in [
        "directory/artifacts",
        "directory/run",
        "directory/setup",
        "shared_hardlinks",
    ] {
        if let Some(row) = categories.get(key) {
            count(&row["allocated_file_bytes"])?;
            count(&row["logical_file_bytes"])?;
        }
    }
    let mut row = Row::new(
        "native",
        "disk",
        "native-home",
        vec![],
        Some("Native home contains shared runtime state."),
    );
    row.name = "Native home".into();
    row.bytes = Some(count(&data["total_allocated_file_bytes"])?);
    row.state = (!complete).then(|| "Partial scan".into());
    rows.add(row);
    Some(complete)
}

#[derive(Default)]
struct Scan {
    owners: BTreeMap<String, Owner>,
    issues: BTreeSet<String>,
}
impl Scan {
    fn volumes(&mut self, rows: &mut Rows, volumes: &[Value]) {
        for v in volumes {
            let Some(id) = v["name"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let r = &v["graph_reference"];
            if !r.is_object() {
                continue;
            }
            let owner = r["run"].as_str().and_then(|run| self.owners.get(run));
            if owner.is_none() {
                self.issues.insert(
                    "One or more native volumes could not be attributed to a checkout.".into(),
                );
            }
            let mut row = Row::new(
                "native",
                "volume",
                id,
                owner.cloned().into_iter().collect(),
                Some("The native runtime retains this volume for a graph or restore."),
            );
            row.bytes = count(&v["bytes"]);
            row.state = r["classification"].as_str().map(str::to_owned);
            rows.add(row);
        }
    }
}

pub(super) fn collect(rows: &mut Rows, exe: &Path, signal: &AtomicUsize) -> Vec<String> {
    let mut scan = Scan::default();
    let (usage, storage) = if let Some(runtime) = Runtime::select(exe, signal) {
        let usage = runtime.read(
            &["runtime", "disk-usage", "--json"],
            None,
            Duration::from_secs(15),
        );
        let storage = runtime.read(
            &["graph", "storage-inventory", "--json"],
            None,
            Duration::from_secs(12),
        );
        runs::projects(&runtime, rows, &mut scan, Instant::now());
        (usage, storage)
    } else {
        scan.issues
            .insert("Native runtime selection is unavailable.".into());
        (None, None)
    };
    if usage.as_ref().and_then(|v| disk(rows, v)) != Some(true) {
        scan.issues
            .insert("Native home disk usage is incomplete or unavailable.".into());
    }
    if let Some(volumes) = storage.as_ref().and_then(|v| v["volumes"].as_array()) {
        scan.volumes(rows, volumes);
    } else {
        scan.issues
            .insert("Native storage inventory is unavailable.".into());
    }
    scan.issues.into_iter().collect()
}
