use super::{
    references::{Problem, References},
    resource,
};
use crate::{
    inputs,
    saved::{Directory, Record},
    settings,
};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{ffi::CString, io, os::unix::fs::MetadataExt, path::Path};

// Keep the field order of the TypeScript token input. Witnesses may have
// been serialized by either writer and their key order is significant.
type Witness = IndexMap<String, Value>;
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Receipt {
    pub fingerprint: String,
    pub compose_project: String,
    pub project: String,
    pub checkout: String,
    pub branch: Option<String>,
    launch: String,
    checkouts: Vec<Witness>,
}
#[derive(Serialize, PartialEq)]
pub(super) struct Detachment {
    pub code: &'static str,
    pub detached: bool,
    pub reason: String,
    pub paths: IndexSet<String>,
}

fn path(row: &Witness) -> Option<&str> {
    row.get("path")?
        .as_str()
        .filter(|s| Path::new(s).is_absolute())
}
fn valid(witnesses: &[Witness]) -> bool {
    !witnesses.is_empty()
        && witnesses.iter().all(|row| {
            path(row).is_some()
                && ["parentDevice", "parentInode"].iter().all(|k| {
                    row.get(*k)
                        .and_then(Value::as_u64)
                        .is_some_and(|n| n <= 9_007_199_254_740_991)
                })
        })
}
fn status(row: &Witness) -> Option<Problem> {
    let checkout = Path::new(row["path"].as_str().expect("validated witness"));
    match checkout.symlink_metadata() {
        Ok(_) => {
            return Some(Problem(
                "checkout_present",
                "A launching checkout still exists.".into(),
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = checkout.parent().and_then(|p| p.symlink_metadata().ok())
                && parent.is_dir()
                && row["parentDevice"] == parent.dev()
                && row["parentInode"] == parent.ino()
                && inputs::absent(checkout)
            {
                return None;
            }
        }
        _ => {}
    }
    Some(Problem(
        "checkout_unknown",
        "A launching checkout's parent is missing or changed; its absence cannot be verified."
            .into(),
    ))
}

pub(super) struct Proof {
    home: Directory,
    dir: Directory,
    file: Record,
    leaf: CString,
    pub receipt: Receipt,
}
impl Proof {
    pub fn load(engine: &str, kind: &str, id: &str, row: &Value) -> Option<Self> {
        let root = settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?
            .canonicalize()
            .ok()?;
        let home = Directory::hold(&root, false)?;
        let dir = Directory::hold(&root.join("resource-receipts"), true)?;
        let leaf = resource::filename(engine, kind, id)?;
        let file = Record::read(&dir.path().join(leaf.to_str().ok()?), 8192)?;
        let value: Value = serde_json::from_slice(file.contents()).ok()?;
        value.get("branch")?;
        let receipt: Receipt = serde_json::from_slice(file.contents()).ok()?;
        if row["id"] != id
            || !resource::name(&receipt.compose_project)
            || row["labels"][resource::PROJECT] != receipt.compose_project
            || receipt.fingerprint != resource::fingerprint(kind, row)?
            || receipt.project.is_empty()
            || !Path::new(&receipt.checkout).is_absolute()
            || receipt.launch.is_empty()
            || !valid(&receipt.checkouts)
        {
            return None;
        }
        let proof = Self {
            home,
            dir,
            file,
            leaf,
            receipt,
        };
        proof.current()?;
        Some(proof)
    }
    pub fn current(&self) -> Option<()> {
        self.home.check()?;
        self.dir.check()?;
        self.file.unchanged()
    }
    pub fn retire(&self) {
        if self.current().is_some() {
            self.dir.unlink(&self.leaf);
        }
    }
    fn history(&self) -> Option<Vec<Witness>> {
        let entry = |key| {
            Some(
                self.dir.path().join(
                    resource::filename(key, "volume", &self.receipt.compose_project)?
                        .to_str()
                        .ok()?,
                ),
            )
        };
        let failed = entry("compose-project-history-failure")?;
        let history = entry("compose-project-history")?;
        if !inputs::absent(&failed) {
            return None;
        }
        let file = Record::read(&history, 131072)?;
        let rows = serde_json::from_slice::<Vec<Witness>>(file.contents()).ok()?;
        file.unchanged()?;
        self.current()?;
        (valid(&rows) && inputs::absent(&failed)).then_some(rows)
    }
    pub fn detachment(&self, index: &References) -> Detachment {
        let history = self.history();
        let history_paths = history
            .iter()
            .flatten()
            .filter_map(path)
            .collect::<IndexSet<_>>();
        let recorded = self
            .receipt
            .checkouts
            .iter()
            .filter_map(path)
            .collect::<IndexSet<_>>();
        let paths = recorded
            .union(&history_paths)
            .map(|v| (*v).to_owned())
            .collect();
        let problem = if let Some(items) = &history
            && recorded.is_subset(&history_paths)
        {
            index
                .lookup(&self.receipt.compose_project)
                .or_else(|| items.iter().find_map(status))
        } else {
            Some(Problem(
                "history_unknown",
                "The Compose project's launch history could not be verified.".into(),
            ))
        };
        let detached = problem.is_none();
        let Problem(code,reason)=problem.unwrap_or_else(||Problem("detached","No registered checkout, runtime or lifecycle mapping refers to this Compose project, and each launching checkout is verified missing.".into()));
        Detachment {
            code,
            detached,
            reason,
            paths,
        }
    }
}
