//! Load an engine-bound generation. Inputs in the project file
//! may have changed since startup. The running service membership, profiles
//! and Docker ownership labels come from the saved generation.
use super::{Directory, Id, RECORD_LIMIT, Record, State, hexadecimal};
use hack_runtime_core::Hex;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(super) const LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum HookPhase {
    Before,
    After,
    #[serde(rename = "down.before")]
    DownBefore,
    #[serde(rename = "down.after")]
    DownAfter,
}
impl HookPhase {
    /// Bind each phase to exactly the effect that authorized it. The
    /// pre-start phase precedes the pending generation and has no anchor.
    pub(super) fn intent(self, token: &str, pending: &Value) -> Option<Value> {
        let mut value = serde_json::json!({"phase":self,"token":token});
        match (self, pending["operation"].as_str()) {
            (Self::Before, None) if pending.is_null() => return Some(value),
            (Self::After, Some("up" | "restart"))
            | (Self::DownBefore | Self::DownAfter, Some("down")) => {}
            _ => return None,
        }
        value["operation"] = pending["operation"].clone();
        value["pendingToken"] = pending["token"].clone();
        value["generationId"] = pending["generationId"].clone();
        Some(value)
    }
    fn read(intent: &Value, pending: &Value) -> Option<Self> {
        let token = &intent["token"];
        if !hexadecimal(token, 32) {
            return None;
        }
        // Legacy receipts omit phase. An explicit owned stop can add
        // a pending down record but must leave this marker intact.
        if (pending.is_null() || pending["operation"] == "down")
            && (intent == &serde_json::json!({"token":token})
                || intent == &serde_json::json!({"phase":"before","token":token}))
        {
            return Some(Self::Before);
        }
        let phase: Self = serde_json::from_value(intent["phase"].clone()).ok()?;
        (phase.intent(token.as_str()?, pending)? == *intent).then_some(phase)
    }
}

#[derive(PartialEq)]
pub(crate) struct Generation {
    pub root: PathBuf,
    pub revision: String,
    pub previous: Option<Box<Generation>>,
    pub name: String,
    pub owner: String,
    pub generation: String,
    pub directory: PathBuf,
    pub profiles: Vec<String>,
    pub networks: BTreeMap<String, bool>,
    pub volumes: super::volumes::Volumes,
    pub ingress: Option<super::routing::Ingress>,
    pub workloads: BTreeMap<String, super::network::Attachments>,
    pub has_builds: bool,
    pub down_hooks: Option<Value>,
    pub stopped: bool,
    pub pending: Option<String>,
    pub projection_id: Option<String>,
    pub hook: Option<HookPhase>,
    pub current: bool,
    pub selection: String,
    pub daemon: String,
    identity: Value,
    folder: Id,
    manifest: Id,
    document: Id,
    leases: Id,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    version: u32,
    identity: Value,
    generation_id: String,
    profiles: Vec<String>,
    document_hash: String,
    input_revision: String,
    document: Id,
}

pub(super) fn valid(name: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    name.len() <= 63
        && name.bytes().next().is_some_and(alnum)
        && name.bytes().all(|b| alnum(b) || b"._-".contains(&b))
}

fn simple(doc: &Value, root: &Path, read_volumes: bool) -> bool {
    doc.as_object().is_some_and(|o| {
        o.keys().all(|key| {
            matches!(
                key.as_str(),
                "services"
                    | "name"
                    | "networks"
                    | "volumes"
                    | "x-hack-native-build"
                    | "x-hack-native-down-hooks"
            )
        })
    }) && (read_volumes
        || doc
            .get("volumes")
            .is_none_or(|v| v.as_object().is_some_and(|o| o.is_empty())))
        && doc
            .get("networks")
            .is_none_or(|v| v.get("ingress").is_none())
        && doc["services"].as_object().is_some_and(|services| {
            !services.is_empty()
                && services.values().all(|s| {
                    s["labels"].as_object().is_some_and(|labels| {
                        labels.keys().all(|k| {
                            matches!(
                                k.as_str(),
                                "io.hack.native-config.version"
                                    | "io.hack.native-config.instance"
                                    | "io.hack.native-config.owner"
                                    | "io.hack.native-config.workload"
                                    | "io.hack.native-config.generation"
                            )
                        })
                    }) && s["image"].is_string()
                        && s.get("build").is_none()
                        && super::source::compatible(root, s.get("volumes"), doc.get("volumes"))
                            .is_some()
                        && s.get("secrets").is_none()
                        && s.get("configs").is_none()
                        && s.get("env_file").is_none()
                        && s.get("network_mode").is_none()
                })
        })
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Hex(Sha256::digest(bytes)))
}

pub(super) struct ServiceRead;

impl ServiceRead {
    pub(super) fn supported(row: &Value) -> bool {
        let pending = &row["pending"];
        row["version"] == 4
            && row["current"].is_object()
            && ((pending.is_null() && row["beforeHooks"].is_null())
                || (pending["operation"] == "down"
                    && pending["generationId"] == row["current"]["generationId"]))
    }
}

impl super::Decode for ServiceRead {
    const READ_VOLUMES: bool = true;
    type Record = Generation;

    fn select(path: &Path, leases: &Directory, row: &Value) -> Option<State> {
        if Self::supported(row) {
            return Generation::decode(path, leases, row, true);
        }
        Generation::select(path, leases, row)
    }
}

impl super::Decode for Generation {
    type Record = Generation;
    fn select(path: &Path, leases: &Directory, row: &Value) -> Option<State> {
        let Some(anchor) = row["pending"].get("projection") else {
            return Self::decode(path, leases, row, false);
        };
        // A stopped, failed or tampered one-off may no longer have its
        // original compose file. Only the current generation can authorize
        // observation or cleanup. Never use a projection path from disk.
        if row["pending"]["operation"] != "run"
            || row["stopped"] != false
            || row["current"]["generationId"] != row["pending"]["generationId"]
            || !row["beforeHooks"].is_null()
            || anchor.as_object()?.len() != 3
            || !hexadecimal(&anchor["projectionId"], 32)
            || !hexadecimal(&anchor["manifestHash"], 64)
        {
            return Some(State::Invalid);
        }
        let file = serde_json::from_value::<Id>(anchor["manifest"].clone()).ok()?;
        if file.dev >= 1 << 53 || file.ino >= 1 << 53 {
            return Some(State::Invalid);
        }
        let mut generation = row.clone();
        generation["pending"]
            .as_object_mut()?
            .remove("projection")?;
        match Self::decode(path, leases, &generation, false)? {
            State::Generation(g) if g.current && g.ingress.is_some() && g.previous.is_none() => {
                Some(State::Generation(g))
            }
            _ => Some(State::Invalid),
        }
    }
}
impl Generation {
    // A clean stop only releases the Docker binding if no resources or
    // pending work still depend on the original daemon.
    pub(crate) fn requires_engine(&self) -> bool {
        !self.stopped
            || self.pending.is_some()
            || self.hook.is_some()
            || self.ingress.is_some()
            || self.volumes.names().next().is_some()
    }

    fn decode(
        path: &Path,
        lease_dir: &Directory,
        row: &Value,
        read_volumes: bool,
    ) -> Option<State> {
        let pending = !row["pending"].is_null();
        let intent = &row["beforeHooks"];
        if !intent.is_null() {
            HookPhase::read(intent, &row["pending"])?;
        }
        if row["version"] != 4 {
            return None;
        }
        let anchor = if pending {
            &row["pending"]
        } else {
            &row["current"]
        };
        if pending && anchor.get("projection").is_some() {
            return None;
        }
        let mut selected = Self::load(path, lease_dir, row, anchor, pending, read_volumes)
            .unwrap_or(Some(State::Invalid))?;
        if pending && !row["current"].is_null() {
            let current = &row["current"];
            if current["generationId"] == anchor["generationId"] {
                if current
                    != &serde_json::json!({"generationId":anchor["generationId"],"manifestHash":anchor["manifestHash"],"manifest":anchor["manifest"]})
                {
                    return Some(State::Invalid);
                }
            } else {
                if !matches!(anchor["operation"].as_str(), Some("up" | "restart")) {
                    return None;
                }
                let State::Generation(g) = &mut selected else {
                    return Some(State::Invalid);
                };
                match Self::load(path, lease_dir, row, current, false, false)
                    .unwrap_or(Some(State::Invalid))?
                {
                    State::Generation(previous) => g.previous = Some(previous),
                    _ => return Some(State::Invalid),
                }
            }
        }
        Some(selected)
    }

    // Outer None indicates a broken binding. Inner None keeps unsupported
    // ownership domains on their original implementation.
}

impl Generation {
    fn load(
        path: &Path,
        lease_dir: &Directory,
        row: &Value,
        anchor: &Value,
        pending: bool,
        read_volumes: bool,
    ) -> Option<Option<State>> {
        authenticated(path, row, anchor, pending, |publication| {
            let Publication {
                metadata,
                operation,
                directory,
                mut doc,
                folder,
                manifest,
            } = publication;
            let generation = &metadata.generation_id;
            let root = PathBuf::from(metadata.identity["checkoutRoot"].as_str()?);
            let ingress = if doc.get("x-hack-native-routing").is_some() {
                let Some((_, validated)) =
                    super::routing::extract(&mut doc, &metadata.identity, generation)
                else {
                    return Some(Some(State::InvalidRouting));
                };
                validated
            } else {
                None
            };
            if !simple(&doc, &root, read_volumes) {
                return Some(None);
            }
            let volumes = if read_volumes {
                let Some(mut ledger) = super::volumes::Volumes::read(row, &doc) else {
                    return Some(None);
                };
                if row["stateVersion"] == 3
                    && ledger
                        .check_witnesses(path, &row["storageWitnesses"])
                        .is_none()
                {
                    return Some(Some(State::Invalid));
                }
                ledger
            } else {
                Default::default()
            };
            let identity = &metadata.identity;
            let name = identity["composeProject"].as_str()?;
            let owner = identity["ownerToken"].as_str()?;
            if !super::build::compatible(&doc, name, &root) {
                return Some(None);
            }
            let super::network::Topology {
                networks,
                workloads,
            } = super::network::read(&doc, name, owner, generation)?;
            Some(Some(State::Generation(Box::new(Self {
                root,
                name: name.into(),
                owner: owner.into(),
                generation: generation.clone(),
                directory,
                profiles: metadata.profiles,
                has_builds: doc.get("x-hack-native-build").is_some(),
                down_hooks: doc.get("x-hack-native-down-hooks").cloned(),
                revision: metadata.input_revision,
                previous: None,
                ingress,
                networks,
                volumes,
                workloads,
                stopped: row["stopped"].as_bool()?,
                hook: HookPhase::read(&row["beforeHooks"], &row["pending"]),
                pending: operation,
                projection_id: None,
                current: !row["current"].is_null(),
                daemon: row["engine"]["daemon"].as_str()?.into(),
                selection: row["engine"]["selection"].as_str()?.into(),
                identity: metadata.identity,
                folder,
                manifest,
                document: metadata.document,
                leases: lease_dir.id.clone(),
            }))))
        })
    }
}

struct Publication {
    metadata: Manifest,
    operation: Option<String>,
    directory: PathBuf,
    doc: Value,
    folder: Id,
    manifest: Id,
}

// Both readers authenticate the same immutable bytes against the receipt.
// The decoder sees the document only while the directory and files are pinned.
fn authenticated<T>(
    path: &Path,
    row: &Value,
    anchor: &Value,
    pending: bool,
    decode: impl FnOnce(Publication) -> Option<T>,
) -> Option<T> {
    let recovery = pending && anchor.get("recoveryToken").is_some();
    if recovery && !hexadecimal(&anchor["recoveryToken"], 32) {
        return None;
    }
    if anchor.as_object()?.len()
        != if pending {
            5 + usize::from(recovery)
        } else {
            3
        }
        || !hexadecimal(&anchor["generationId"], 32)
    {
        return None;
    }
    let operation = if pending {
        if !hexadecimal(&anchor["token"], 32) {
            return None;
        }
        Some(anchor["operation"].as_str()?.to_owned())
    } else {
        None
    };
    if operation
        .as_deref()
        .is_some_and(|op| !matches!(op, "up" | "down" | "restart" | "run" | "seed"))
    {
        return None;
    }
    let generation = anchor["generationId"].as_str()?;
    let directory = path.join("generations").join(generation);
    let held = Directory::hold(&directory, true)?;
    let file = Record::read(&directory.join("manifest.json"), RECORD_LIMIT)?;
    let manifest = Id::from(file.observed());
    if anchor["manifestHash"] != hash(file.contents())
        || anchor["manifest"] != serde_json::to_value(&manifest).ok()?
    {
        return None;
    }
    let metadata: Manifest = serde_json::from_slice(file.contents()).ok()?;
    if metadata.version != 1
        || metadata.identity != row["identity"]
        || metadata.generation_id != generation
        || !metadata.profiles.iter().all(|s| valid(s))
        || metadata.profiles.iter().collect::<BTreeSet<_>>().len() != metadata.profiles.len()
        || metadata.input_revision.len() != 64
        || !metadata
            .input_revision
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return None;
    }
    let document = Record::read(&directory.join("compose.json"), LIMIT)?;
    if Id::from(document.observed()) != metadata.document
        || hash(document.contents()) != metadata.document_hash
    {
        return None;
    }
    let doc: Value = serde_json::from_slice(document.contents()).ok()?;

    let result = decode(Publication {
        metadata,
        operation,
        directory,
        doc,
        folder: held.id.clone(),
        manifest,
    })?;
    file.unchanged()?;
    document.unchanged()?;
    held.check()?;
    Some(result)
}

impl Generation {
    // Preserve the shared TypeScript lease format. The writer will leave
    // this generation in place while logs or exec are using its document.
    pub(crate) fn leased<T>(&self, run: impl FnOnce(&Record) -> T) -> Option<T> {
        leased(
            self.directory.parent()?.parent()?,
            &self.leases,
            &self.identity,
            &self.generation,
            run,
        )
    }
}

fn leased<T>(
    directory: &Path,
    expected: &Id,
    identity: &Value,
    generation: &str,
    run: impl FnOnce(&Record) -> T,
) -> Option<T> {
    let leases = Directory::hold(&directory.join("leases"), true)?;
    if &leases.id != expected {
        return None;
    }
    let mut token = [0u8; 16];
    getrandom::fill(&mut token).ok()?;
    let name = std::ffi::CString::new(format!("{:x}.json", Hex(token))).ok()?;
    let bytes = serde_json::to_vec(&serde_json::json!({
        "version":1,"identity":identity,"generationId":generation,
    }))
    .ok()?;
    let file = Record::create(&leases, &name, &bytes, RECORD_LIMIT)?;
    let result = run(&file);
    file.retire(&leases)?;
    Some(result)
}

#[derive(PartialEq)]
pub(crate) struct SavedRoutes {
    directory: PathBuf,
    leases: Id,
    row: Value,
    pub pending: bool,
}

impl super::Decode for SavedRoutes {
    type Record = Self;
    fn select(path: &Path, leases: &Directory, row: &Value) -> Option<State<Self>> {
        let hook = &row["beforeHooks"];
        let pending = &row["pending"];
        if !hook.is_null() && HookPhase::read(hook, pending).is_none() {
            return Some(State::Invalid);
        }
        if (!pending.is_null()
            && (!hexadecimal(&pending["generationId"], 32) || !hexadecimal(&pending["token"], 32)))
            || (!row["current"].is_null() && !hexadecimal(&row["current"]["generationId"], 32))
        {
            return Some(State::Invalid);
        }
        Some(State::Generation(Box::new(Self {
            directory: path.into(),
            leases: leases.id.clone(),
            row: row.clone(),
            pending: !pending.is_null() || !hook.is_null(),
        })))
    }
}

impl SavedRoutes {
    /// Invalid and unrouted are different results. Check the receipt on both
    /// sides of the read, then retire the lease before invoking any opener.
    pub(crate) fn read(
        &self,
        current: impl Fn() -> bool,
    ) -> Option<Option<super::routing::Resolution>> {
        if self.pending {
            return None;
        }
        let anchor = &self.row["current"];
        let generation = anchor["generationId"].as_str()?;
        let identity = &self.row["identity"];
        leased(
            &self.directory,
            &self.leases,
            identity,
            generation,
            |record| {
                let valid = || current() && record.unchanged().is_some();
                valid().then_some(())?;
                let selected =
                    authenticated(&self.directory, &self.row, anchor, false, |publication| {
                        super::routing::read(publication.doc, identity, generation)
                    })?;
                valid().then_some(selected)
            },
        )?
    }
}
