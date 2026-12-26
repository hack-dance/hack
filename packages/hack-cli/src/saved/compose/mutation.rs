//! Serialize a saved effect with the same private mutation owner as the
//! TypeScript generation store. Publication is conditional on the original
//! receipt, generation, checkout, lock and selected engine still being valid.
mod projection;
mod slot;
mod start;
use super::{Directory, Generation, Id, Instance, RECORD_LIMIT, Record, Snapshot, State, select};
use crate::{
    process::{interrupted_exit, uuid},
    saved::Lease,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
pub(crate) use slot::Slot;
pub(crate) use start::Launch;
use std::{collections::BTreeMap, io, path::PathBuf, sync::atomic::AtomicUsize};

pub(crate) struct Mutation<'a> {
    root: PathBuf,
    branch: Option<String>,
    signal: &'a AtomicUsize,
    dir: Directory,
    lock: Lease,
    record: Record,
    value: Value,
    projection: Option<Box<projection::Projection>>,
    retain_storage: bool,
}

fn matches(file: &Record, snapshot: &Snapshot) -> bool {
    snapshot.receipt
        == Some((
            Id::from(file.observed()),
            Sha256::digest(file.contents()).into(),
        ))
}

impl<'a> Mutation<'a> {
    pub(crate) fn acquire(
        snapshot: &'a Snapshot,
        branch: Option<&'a str>,
        signal: &'a AtomicUsize,
    ) -> Option<Self> {
        let State::Generation(g) = &snapshot.state else {
            return None;
        };
        let root = &g.root;
        let dir = Directory::hold(g.directory.parent()?.parent()?, true)?;
        let record = Record::read(&dir.path.join("receipt.json"), RECORD_LIMIT)?;
        if !matches(&record, snapshot) || interrupted_exit(signal).is_some() {
            return None;
        }
        let value = serde_json::from_slice(record.contents()).ok()?;
        let lock = Lease::mutation(&dir, signal)?;
        let writer = Self {
            root: root.clone(),
            branch: branch.map(str::to_owned),
            signal,
            dir,
            lock,
            record,
            value,
            projection: None,
            retain_storage: g.volumes.names().next().is_some(),
        };
        if writer.inspect()?.state != snapshot.state {
            return None;
        }
        Some(writer)
    }

    pub(crate) fn inspect(&self) -> Option<Snapshot> {
        interrupted_exit(self.signal).is_none().then_some(())?;
        self.lock.check()?;
        self.dir.check()?;
        self.record.unchanged()?;
        let instance = Some(Instance {
            branch: self.branch.as_deref(),
            signal: self.signal,
            access: super::Access::Writer(&self.lock),
        });
        let selected = if let Some(p) = &self.projection {
            p.check(&self.value["pending"])?;
            select::<projection::Routed>(&self.root, instance)?
        } else if self.retain_storage {
            let snapshot = select::<super::generation::ServiceRead>(&self.root, instance)?;
            let State::Generation(g) = &snapshot.state else {
                return None;
            };
            if g.volumes.pending || g.volumes.names().next().is_none() {
                return None;
            }
            snapshot
        } else {
            select::<Generation>(&self.root, instance)?
        };
        if !matches(&self.record, &selected)
            || matches!(
                selected.state,
                State::Invalid | State::InvalidRouting | State::Absent | State::MissingReceipt
            )
        {
            return None;
        }
        self.record.unchanged()?;
        self.lock.check()?;
        Some(selected)
    }

    pub(crate) fn reserve(&self) -> Option<String> {
        self.check()?;
        slot::token()
    }

    pub(crate) fn owner(&self) -> Option<&str> {
        self.value["identity"]["ownerToken"].as_str()
    }

    pub(crate) fn check(&self) -> Option<()> {
        self.inspect().map(|_| ())
    }

    fn save(&mut self, next: Value, verify: impl FnOnce() -> Option<()>) -> Option<()> {
        let bytes = if self.retain_storage {
            retained_stop_bytes(self.record.contents(), &next)?
        } else {
            receipt_bytes(&next)?
        };
        self.publish_receipt(next, bytes, verify)
    }

    fn publish_receipt(
        &mut self,
        next: Value,
        bytes: Vec<u8>,
        verify: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        if bytes.len() > RECORD_LIMIT {
            return None;
        }
        self.dir
            .publish_secret(c"receipt.json", &bytes, false, || {
                self.check()
                    .and_then(|()| verify())
                    .and_then(|()| self.lock.check())
                    .and_then(|()| self.record.unchanged())
                    .filter(|()| interrupted_exit(self.signal).is_none())
                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
            })
            .ok()?;
        self.dir.sync().ok()?;
        let record = Record::read(&self.dir.path.join("receipt.json"), RECORD_LIMIT)?;
        if record.contents() != bytes {
            return None;
        }
        self.record = record;
        self.value = next;
        self.check()
    }

    /// Publish intent before a hook can escape the process. A later
    /// invocation can observe it but cannot infer that the hook finished.
    pub(crate) fn begin_hook(
        &mut self,
        phase: super::HookPhase,
        verify: impl FnOnce() -> Option<()>,
    ) -> Option<Value> {
        if !self.value["beforeHooks"].is_null()
            || self.value["pending"].get("recoveryToken").is_some()
        {
            return None;
        }
        let token = uuid().ok()?.replace('-', "");
        let intent = phase.intent(&token, &self.value["pending"])?;
        let mut next = self.value.clone();
        next["beforeHooks"] = intent.clone();
        self.save(next, verify)?;
        Some(intent)
    }
    pub(crate) fn finish_hook(&mut self, intent: &Value) -> Option<()> {
        if intent.is_null() || self.value["beforeHooks"] != *intent {
            return None;
        }
        let mut next = self.value.clone();
        next["beforeHooks"] = Value::Null;
        self.save(next, || Some(()))
    }

    /// Compare against the live receipt. The original generation may not
    /// yet have recorded the first observation of a declared volume.
    pub(crate) fn retains(&self, observed: &BTreeMap<String, String>) -> bool {
        let Some(saved) = self.value["storage"].as_array() else {
            return observed.is_empty();
        };
        saved.len() == observed.len()
            && saved.iter().all(|row| {
                row["name"]
                    .as_str()
                    .and_then(|n| observed.get(n))
                    .is_some_and(|time| row["createdAt"] == *time)
            })
    }

    /// A first observation can add a birth time, never forget or rebind
    /// one. Preserve the original anchor and nested witness bytes.
    pub(crate) fn remember(
        &mut self,
        g: &Generation,
        observed: &BTreeMap<String, String>,
        verify: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        use serde_json::value::{RawValue, to_raw_value};
        if !self.retain_storage
            || self.value["version"] != 4
            || self.value["storage"].as_array().map_or(0, Vec::len) >= observed.len()
        {
            return None;
        }
        let records = g.volumes.records(observed)?;
        let mut fields: BTreeMap<String, Box<RawValue>> =
            serde_json::from_slice(self.record.contents()).ok()?;
        if self.value["stateVersion"] == 1 {
            fields.insert("stateVersion".into(), to_raw_value(&2).ok()?);
        }
        fields.insert("storage".into(), to_raw_value(&records).ok()?);
        let bytes = serde_json::to_vec(&fields).ok()?;
        self.publish_receipt(serde_json::from_slice(&bytes).ok()?, bytes, verify)
    }

    pub(crate) fn begin_stop(
        &mut self,
        binding: Value,
        recover: bool,
        verify: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        let token = uuid().ok()?.replace('-', "");
        let mut next = self.value.clone();
        if next["pending"].is_null() {
            let mut pending = next["current"].clone();
            pending.as_object()?;
            pending["operation"] = "down".into();
            pending["token"] = token.into();
            next["pending"] = pending;
        } else if recover {
            next["pending"]["recoveryToken"] = token.into();
        } else {
            return None;
        }
        next["engine"] = binding;
        self.save(next, verify)
    }

    pub(crate) fn stopped(
        &mut self,
        g: &Generation,
        verify: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        let mut next = self.value.clone();
        let pending = &next["pending"];
        if !next["beforeHooks"].is_null()
            || pending["generationId"] != g.generation
            || pending["operation"] != "down" && pending.get("recoveryToken").is_none()
        {
            return None;
        }
        if next["current"].is_null() {
            next["current"] = json!({"generationId":g.generation,"manifest":pending["manifest"],"manifestHash":pending["manifestHash"]});
        }
        next["pending"] = Value::Null;
        next["stopped"] = true.into();
        self.save(next, verify)
    }

    pub(crate) fn forget_empty(&mut self, verify: impl FnOnce() -> Option<()>) -> Option<()> {
        if self.value["stopped"] != true
            || !self.value["pending"].is_null()
            || self.value.get("storage").is_some_and(|v| *v != json!([]))
        {
            return None;
        }
        // A v1 generation never had storage. TypeScript keeps that stopped
        // generation available for inspection. Only the storage ledger
        // transitions to a vacant receipt when its final entry is gone.
        if self.value.get("storage").is_none() {
            self.check()?;
            return verify();
        }
        let next = json!({"version":1,"identity":self.value["identity"],"checkout":self.value["checkout"],
            "current":null,"stopped":true,"pending":null,"beforeHooks":null});
        self.save(next, verify)
    }

    pub(crate) fn release(mut self) -> Option<()> {
        self.lock.release()
    }
}

// Preserve the original field order within storage records, witness
// references and helper pins. The previous CLI compares serialized values.
// Once the ledger is current only stop and hook fields can change.
fn retained_stop_bytes(prior: &[u8], next: &Value) -> Option<Vec<u8>> {
    use serde_json::value::{RawValue, to_raw_value};
    let mut fields: std::collections::BTreeMap<String, Box<RawValue>> =
        serde_json::from_slice(prior).ok()?;
    for name in ["stopped", "pending", "beforeHooks"] {
        *fields.get_mut(name)? = to_raw_value(next.get(name)?).ok()?;
    }
    let bytes = serde_json::to_vec(&fields).ok()?;
    (serde_json::from_slice::<Value>(&bytes).ok()? == *next).then_some(bytes)
}

// The TypeScript reader compares JSON.stringify(current) with a newly
// constructed anchor. Preserve its field order even when changing only a
// stop flag. A Value map sorts manifest before manifestHash.
fn receipt_bytes(value: &Value) -> Option<Vec<u8>> {
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Anchor<'a> {
        generation_id: &'a str,
        manifest_hash: &'a str,
        manifest: &'a Value,
    }
    #[derive(serde::Serialize)]
    struct Receipt<'a> {
        current: Option<Anchor<'a>>,
        #[serde(flatten)]
        fields: std::collections::BTreeMap<&'a str, &'a Value>,
    }
    let v = value.get("current")?;
    let current = if v.is_null() {
        None
    } else {
        if v.as_object()?.len() != 3 {
            return None;
        }
        Some(Anchor {
            generation_id: v["generationId"].as_str()?,
            manifest_hash: v["manifestHash"].as_str()?,
            manifest: v.get("manifest")?,
        })
    };
    let fields = value
        .as_object()?
        .iter()
        .filter(|(k, _)| *k != "current")
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    serde_json::to_vec(&Receipt { current, fields }).ok()
}
