//! Read the enrolled witness describing an existing named volume. Status
//! can report pending carrier work, but cannot finish it or open a volume.
use super::Policy;
use crate::saved::{Directory, Id, Record, compose::hexadecimal};
use hack_runtime_core::Hex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

fn anchor(value: &Value) -> Option<Id> {
    let dev = value["dev"].as_u64()?;
    let ino = value["ino"].as_u64()?;
    (dev < 1 << 53 && (1..1 << 53).contains(&ino)).then_some(Id { dev, ino })
}

fn artifact(value: &Value) -> bool {
    value.as_object().is_some_and(|m| m.len() == 8)
        && value["version"] == 1
        && value["kernelAbi"] == 1
        && matches!(
            value["platform"].as_str(),
            Some("linux/amd64" | "linux/arm64")
        )
        && matches!(value["bunVersion"].as_str(), Some("1.4.2" | "1.4.4"))
        && value["imageId"]
            .as_str()
            .and_then(|s| s.strip_prefix("sha256:"))
            .is_some_and(|digest| hexadecimal(&Value::from(digest), 64))
        && ["bunHash", "libcHash", "helperHash"]
            .iter()
            .all(|key| hexadecimal(&value[*key], 64))
}

fn carrier_complete(path: &Path, name: &str, reference: &Value) -> Option<()> {
    let root = Directory::hold(&path.join("storage-witnesses"), true)?;
    let key = format!("{:x}", Hex(Sha256::digest(name.as_bytes())));
    let directory = Directory::hold(&root.path.join(key), true)?;
    if root.id != anchor(&reference["root"])? || directory.id != anchor(&reference["directory"])? {
        return None;
    }
    let file = Record::read(&directory.path.join("carrier.json"), 16 * 1024)?;
    let state: Value = serde_json::from_slice(file.contents()).ok()?;
    if state.as_object()?.len() != 4
        || state["version"] != 1
        || state["token"] != reference["carrierJournalToken"]
        || state["revision"].as_u64()? >= 1 << 53
        || !state.get("intent")?.is_null()
    {
        return None;
    }
    file.unchanged()?;
    directory.check()?;
    root.check()
}

fn enrolled(entry: &Value, policy: &Policy) -> Option<()> {
    let reference = &entry["reference"];
    let volume = &reference["volume"];
    let created = policy.created.as_deref()?;
    if entry["state"] != "enrolled"
        || entry["storage"] != policy.storage
        || !hexadecimal(&entry["generationId"], 32)
        || !hexadecimal(&entry["pendingToken"], 32)
        || volume.as_object()?.len() != 3
        || volume["name"] != entry["name"]
        || volume["storage"] != entry["storage"]
        || volume["createdAt"] != created
    {
        return None;
    }
    let original = entry.get("originalVolume")?;
    match entry["admission"].as_str()? {
        "initial-create" if original.is_null() => (),
        "explicit-adoption" if original == volume => (),
        _ => return None,
    }
    for key in ["root", "directory", "expectation", "completion"] {
        let value = &reference[key];
        anchor(value)?;
        let file = matches!(key, "expectation" | "completion");
        if value.as_object()?.len() != 2 + usize::from(file)
            || file && !hexadecimal(&value["hash"], 64)
        {
            return None;
        }
    }
    let fields = (entry.as_object()?.len(), reference.as_object()?.len());
    match reference["version"].as_u64()? {
        1 if fields == (9, 6) => Some(()),
        3 if fields == (12, 9)
            && entry["carrier"] == "directory-xattr"
            && reference["kind"] == entry["carrier"]
            && hexadecimal(&entry["carrierJournalToken"], 32)
            && reference["carrierJournalToken"] == entry["carrierJournalToken"]
            && artifact(&entry["artifact"])
            && reference["artifact"] == entry["artifact"] =>
        {
            Some(())
        }
        _ => None,
    }
}

// Storage names use the lower-case ASCII subset. The producer's locale
// order places underscore before hyphen, then period, digits and letters.
fn sort_key(name: &str) -> impl Iterator<Item = u8> + '_ {
    name.bytes().map(|c| if c == b'_' { 0 } else { c })
}

pub(super) fn pending(
    path: &Path,
    states: &Value,
    entries: &BTreeMap<String, Policy>,
) -> Option<bool> {
    let states = states.as_array()?;
    if !(1..=64).contains(&states.len()) {
        return None;
    }
    let engine = states[0]["engineId"].as_str()?;
    if engine.len() > 128
        || !engine.as_bytes().first()?.is_ascii_alphanumeric()
        || !engine
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":-".contains(&c))
    {
        return None;
    }
    let mut previous = "";
    for entry in states {
        let name = entry["name"].as_str()?;
        if !sort_key(name).gt(sort_key(previous)) || entry["engineId"] != engine {
            return None;
        }
        enrolled(entry, entries.get(name)?)?;
        previous = name;
    }
    // Validate all entries before using any name to locate a journal.
    for entry in states {
        let reference = &entry["reference"];
        if reference["version"] == 3
            && carrier_complete(path, entry["name"].as_str()?, reference).is_none()
        {
            return Some(true);
        }
    }
    Some(false)
}
