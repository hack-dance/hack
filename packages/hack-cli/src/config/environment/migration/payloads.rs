//! A receipt binds each temporary file to one project and its expected
//! digest. A foreign or modified directory is retained, including on retry.
use super::{
    journal::{FileState, Publication},
    plan::Plan,
    storage::{self, Lock, component},
    *,
};
use crate::{process::uuid, saved::Record};
use std::ffi::CString;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    version: u8,
    kind: String,
    project_root: PathBuf,
    entries: Vec<Entry>,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    sha256: String,
}

pub(super) fn stage(lock: &Lock, plan: &Plan) -> Outcome<Vec<Publication>> {
    if plan.writes.is_empty() {
        return Ok(vec![]);
    }
    let name = format!("payloads-{}", uuid().map_err(|_| refuse())?);
    let directory = lock.slot.claim_child(&name).flatten().ok_or_else(refuse)?;
    let mut receipt = Receipt {
        version: 1,
        kind: "hack-env-migration-payloads".into(),
        project_root: lock.ctx.project.project_root.clone(),
        entries: vec![],
    };
    let mut writes = vec![];
    for (i, w) in plan.writes.iter().enumerate() {
        let name = format!("{i}.payload");
        let after = FileState::from_text(&w.before.path, &w.text, w.mode);
        let payload = directory.path().join(&name);
        receipt.entries.push(Entry {
            name,
            sha256: after.sha256.clone().ok_or_else(refuse)?,
        });
        writes.push(Publication {
            before: w.before.clone(),
            after,
            kind: w.kind,
            keys: w.keys.clone(),
            payload,
            done: false,
        });
    }
    storage::metadata(&directory, c"receipt.json", None, &receipt, storage::LIMIT)?;
    for (w, source) in writes.iter().zip(&plan.writes) {
        lock.check()?;
        storage::write(&directory, &component(&w.payload)?, source.text.as_bytes())?;
    }
    Ok(writes)
}

pub(super) fn read(lock: &Lock, w: &Publication) -> Outcome<Zeroizing<Vec<u8>>> {
    let parent = w.payload.parent().ok_or_else(refuse)?;
    if parent.parent() != Some(lock.slot.path()) || !owned_name(parent) {
        return Err(refuse());
    }
    let dir = Directory::hold(parent, true).ok_or_else(refuse)?;
    storage::blob(
        &dir,
        &component(&w.payload)?,
        w.after.sha256.as_deref().ok_or_else(refuse)?,
        w.after.size,
    )
}

fn owned_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|s| s.strip_prefix("payloads-"))
        .is_some_and(|name| {
            name.len() == 36
                && name
                    .bytes()
                    .all(|b| b == b'-' || b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        })
}

fn purge_one(lock: &Lock, path: &Path) -> Option<()> {
    let dir = Directory::hold(path, true)?;
    let receipt = Record::read(&path.join("receipt.json"), storage::LIMIT)?;
    let data: Receipt = serde_json::from_slice(receipt.contents()).ok()?;
    if data.version != 1
        || data.kind != "hack-env-migration-payloads"
        || data.project_root != lock.ctx.project.project_root
    {
        return None;
    }
    let mut files = vec![];
    for entry in fs::read_dir(path).ok()? {
        let name = entry.ok()?.file_name().into_string().ok()?;
        if name == "receipt.json" {
            continue;
        }
        let index = name.strip_suffix(".payload")?.parse::<usize>().ok()?;
        let item = data.entries.get(index)?;
        if item.name != name {
            return None;
        }
        let file = Record::read(&path.join(&name), storage::LIMIT)?;
        if digest(file.contents()) != item.sha256 {
            return None;
        }
        files.push((CString::new(name).ok()?, file))
    }
    lock.check().ok()?;
    for (name, file) in files {
        dir.check()?;
        receipt.unchanged()?;
        file.unchanged()?;
        dir.unlink(&name)
    }
    receipt.unchanged()?;
    dir.check()?;
    dir.unlink(c"receipt.json");
    lock.slot.retire_child(&dir)
}

pub(super) fn purge(lock: &Lock) -> &'static str {
    let Ok(entries) = fs::read_dir(lock.slot.path()) else {
        return "kept";
    };
    for entry in entries {
        let Ok(item) = entry else { return "kept" };
        let path = item.path();
        if owned_name(&path) && purge_one(lock, &path).is_none() {
            return "kept";
        }
    }
    "complete"
}
