//! The companion compares serialized candidates and resource bindings
//! byte for byte. Use field order from the saved format, including the
//! position of optional keys. Never reserialize them via a sorted object.
use super::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs::Metadata, os::unix::fs::MetadataExt};

pub(super) const KIND: &str = "legacy-compose-adopted";
const SAFE: u64 = (1 << 53) - 1;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Id {
    dev: u64,
    ino: u64,
}
impl Id {
    pub fn of(m: &Metadata) -> Option<Self> {
        (m.dev() <= SAFE && (1..=SAFE).contains(&m.ino())).then(|| Self {
            dev: m.dev(),
            ino: m.ino(),
        })
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Artifact {
    dev: u64,
    ino: u64,
    hash: String,
}
impl Artifact {
    pub fn new(record: &Record) -> Option<Self> {
        let Id { dev, ino } = Id::of(record.observed())?;
        Some(Self {
            dev,
            ino,
            hash: format!(
                "{:x}",
                hack_runtime_core::Hex(Sha256::digest(record.contents()))
            ),
        })
    }
    pub fn same_content(&self, other: &Self) -> bool {
        self.hash == other.hash
    }
    pub fn matches(&self, record: &Record) -> bool {
        Self::new(record).as_ref() == Some(self)
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkout {
    pub root: Id,
    pub project: Id,
    pub git: Id,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Anchor {
    pub id: String,
    pub manifest: Artifact,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Phase {
    Switching,
    Active,
    RollingBack,
    RolledBack,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publication {
    pub generation: Anchor,
    pub phase: Phase,
    pub native: Option<Artifact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited: Option<Edited>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub adoption_receipt_version: u8,
    pub kind: String,
    pub checkout: Checkout,
    pub prepared: Option<Anchor>,
    pub publication: Option<Publication>,
    #[serde(rename = "pendingOperation")]
    pub pending: Option<Pending>,
}
impl Receipt {
    pub fn initial(checkout: Checkout) -> Self {
        Self {
            adoption_receipt_version: 1,
            kind: KIND.into(),
            checkout,
            prepared: None,
            publication: None,
            pending: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Source {
    dev: u64,
    ino: u64,
    mode: u32,
    nlink: u64,
    size: u64,
    #[serde(deserialize_with = "milliseconds")]
    mtime_ms: f64,
    #[serde(deserialize_with = "milliseconds")]
    ctime_ms: f64,
    uid: u32,
}
impl Source {
    pub fn new(record: &Record) -> Option<Self> {
        let m = record.observed();
        let Id { dev, ino } = Id::of(m)?;
        let ms = |s: i64, n: i64| s as f64 * 1000. + n as f64 / 1e6;
        Some(Self {
            dev,
            ino,
            mode: m.mode(),
            nlink: m.nlink(),
            size: m.len(),
            mtime_ms: ms(m.mtime(), m.mtime_nsec()),
            ctime_ms: ms(m.ctime(), m.ctime_nsec()),
            uid: m.uid(),
        })
    }
    pub fn matches(&self, r: &Record, strict: bool) -> Option<()> {
        let o = Self::new(r)?;
        (o.dev == self.dev
            && o.ino == self.ino
            && o.mode == self.mode
            && self.nlink == 1
            && o.size == self.size
            && o.uid == self.uid
            && o.mtime_ms == self.mtime_ms
            && (!strict || o.ctime_ms == self.ctime_ms))
            .then_some(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pair<T> {
    pub config: T,
    pub compose: T,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Files {
    pub config: Artifact,
    pub compose: Artifact,
    pub candidate: Artifact,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub adoption_generation_version: u8,
    pub kind: String,
    #[serde(rename = "projectRoot")]
    pub root: PathBuf,
    pub id: String,
    pub binding: Box<serde_json::value::RawValue>,
    #[serde(rename = "runtimeConfig")]
    pub runtime: Box<serde_json::value::RawValue>,
    #[serde(rename = "sourceFiles")]
    pub sources: Pair<Source>,
    pub files: Files,
}

#[derive(Serialize)]
struct Network<'a> {
    id: &'a str,
    name: &'a str,
    #[serde(rename = "createdAt")]
    created_at: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    logical: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    internal: Option<bool>,
}
#[derive(Serialize)]
struct Binding<'a> {
    binding_version: u8,
    #[serde(rename = "projectRoot")]
    root: &'a Path,
    #[serde(rename = "composeFile")]
    compose: PathBuf,
    #[serde(rename = "composeProject")]
    project: &'a str,
    #[serde(rename = "engineId")]
    engine: &'a str,
    containers: Vec<&'a proof::Container>,
    volumes: Vec<&'a proof::Volume>,
    mounts: Vec<&'a storage::Mount>,
    network: Network<'a>,
}
type Raw = Box<serde_json::value::RawValue>;
pub(super) fn binding(plan: &Plan, p: &proof::Proof) -> Option<Raw> {
    let network = p.networks.values().next()?;
    let custom = plan.custom();
    let mut mounts: Vec<_> = plan.layout.services.values().flatten().collect();
    mounts.sort_by_key(|m| (&m.service, &m.target));
    let data = Binding {
        binding_version: if custom { 3 } else { 1 },
        root: &plan.root,
        compose: plan.root.join(".hack/docker-compose.yml"),
        project: &plan.layout.project,
        engine: &p.engine,
        containers: p.containers.values().collect(),
        volumes: p.volumes.values().collect(),
        mounts,
        network: Network {
            id: &network.id,
            name: &network.name,
            created_at: &network.created_at,
            logical: custom.then_some(&network.logical),
            internal: custom.then_some(network.internal),
        },
    };
    serde_json::value::to_raw_value(&data).ok()
}

#[derive(Serialize)]
struct Runtime<'a> {
    id: &'a str,
    service: &'a str,
    hash: &'a str,
}
pub(super) fn runtime(p: &proof::Proof, hashes: &BTreeMap<String, String>) -> Option<Raw> {
    let rows = p
        .containers
        .values()
        .map(|c| {
            Some(Runtime {
                id: &c.id,
                service: &c.service,
                hash: hashes.get(&c.service)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    serde_json::value::to_raw_value(&rows).ok()
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edited {
    dev: u64,
    ino: u64,
    hash: String,
    mode: u32,
    nlink: u64,
}
impl Edited {
    pub fn read(record: &Record, original: &Artifact) -> Option<Self> {
        let Artifact { dev, ino, hash } = Artifact::new(record)?;
        let m = record.observed();
        (hash != original.hash && m.nlink() == 1).then_some(Self {
            dev,
            ino,
            hash,
            mode: m.mode(),
            nlink: 1,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pending {
    pub generation: Anchor,
    pub operation: String,
    pub services: Vec<String>,
}

// Decimal milliseconds are part of the shared stat proof. Parsing
// through an approximate JSON float can round a valid timestamp by one
// representable value. Preserve the decimal token until the final parse.
fn milliseconds<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let raw = <&serde_json::value::RawValue>::deserialize(d)?;
    let value = raw.get().parse::<f64>().map_err(serde::de::Error::custom)?;
    if !value.is_finite() {
        return Err(serde::de::Error::custom("invalid timestamp"));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_timestamps_round_trip_across_fractional_milliseconds() {
        for ns in (0..1_000_000).step_by(251) {
            let t = 1_790_000_000_000.0 + f64::from(ns) / 1e6;
            let stamp = Source {
                dev: 8,
                ino: 19,
                mode: 0o100600,
                nlink: 1,
                size: 12,
                mtime_ms: t,
                ctime_ms: t,
                uid: 1,
            };
            let text = serde_json::to_vec(&stamp).unwrap();
            let decoded = serde_json::from_slice::<Source>(&text).unwrap();
            assert_eq!((decoded.mtime_ms, decoded.ctime_ms), (t, t));
        }
    }
}
