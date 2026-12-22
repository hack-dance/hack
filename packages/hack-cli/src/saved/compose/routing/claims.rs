//! Per-engine hostname reservations shared with the Compose CLI. A saved
//! reference proves which attempt to inspect. Only the caller that acquired
//! it can authorize effects. A subsequent caller can prove a stop.
mod files;
mod journal;
mod retire;
pub(crate) use retire::Retirement;

use crate::saved::{Directory, Record};
use hack_runtime_core::Hex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Hex(Sha256::digest(bytes)))
}
fn token() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:x}", Hex(bytes)))
}
fn hex(value: &str, size: usize) -> bool {
    value.len() == size
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Binding {
    pub engine_id: String,
    pub proxy_id: String,
    pub network_id: String,
}
impl Binding {
    fn valid(&self) -> bool {
        let id = self.engine_id.as_bytes();
        (1..=256).contains(&id.len())
            && id[0].is_ascii_alphanumeric()
            && id
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(b))
            && hex(&self.proxy_id, 64)
            && hex(&self.network_id, 64)
    }
}

// Field order is part of the directory name and the on-disk protocol.
#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Owner {
    pub compose_project: String,
    pub owner_token: String,
}
impl Owner {
    fn valid(&self) -> bool {
        let name = self.compose_project.as_bytes();
        (1..=256).contains(&name.len())
            && name[0].is_ascii_alphanumeric()
            && name
                .iter()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b"_-".contains(b))
            && hex(&self.owner_token, 32)
    }
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct Anchor {
    dev: u64,
    ino: u64,
    hash: String,
}
impl Anchor {
    fn valid(&self) -> bool {
        self.dev < 1 << 53 && self.ino < 1 << 53 && hex(&self.hash, 64)
    }
}
#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Reference {
    attempt_id: String,
    generation_identity: String,
    intent: Anchor,
    reservation: Anchor,
}
impl Reference {
    pub(crate) fn identifies(&self, generation: &str) -> bool {
        self.generation_identity == generation
            && hex(generation, 32)
            && hex(&self.attempt_id, 32)
            && self.intent.valid()
            && self.reservation.valid()
    }
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Claim {
    version: u8,
    hostname: String,
    binding: Binding,
    owner: Owner,
    claim_token: String,
}
impl Claim {
    fn valid(&self) -> bool {
        self.version == 1
            && self.hostname.contains('.')
            && super::hostname(&self.hostname)
            && self.binding.valid()
            && self.owner.valid()
            && hex(&self.claim_token, 32)
    }
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
struct Entry {
    claim: Claim,
    anchor: Anchor,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Intent {
    version: u8,
    attempt_id: String,
    generation_identity: String,
    binding: Binding,
    owner: Owner,
    claims: Vec<Claim>,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Reservation {
    version: u8,
    intent_hash: String,
    entries: Vec<Entry>,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Marker {
    version: u8,
    intent_hash: String,
    reservation_hash: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    version: u8,
    binding: Binding,
    owner: Owner,
    entries: Vec<Entry>,
}

pub(crate) struct Store {
    owner: Owner,
    binding: Binding,
    files: files::Files,
}

/// Deliberately neither cloneable nor deserializable.
pub(crate) struct Attempt {
    pub reference: Reference,
    added: Vec<Entry>,
}
impl Store {
    pub(crate) fn open(home: &Path, binding: Binding, owner: Owner) -> Option<Self> {
        Self::access(home, binding, owner, true)
    }
    pub(crate) fn existing(home: &Path, binding: Binding, owner: Owner) -> Option<Self> {
        Self::access(home, binding, owner, false)
    }
    fn access(home: &Path, binding: Binding, owner: Owner, create: bool) -> Option<Self> {
        if !binding.valid() || !owner.valid() {
            return None;
        }
        let files = files::Files::open(
            home,
            &digest(binding.engine_id.as_bytes()),
            &digest(&serde_json::to_vec(&owner).ok()?),
            create,
        )?;
        Some(Self {
            owner,
            binding,
            files,
        })
    }
    fn owns(&self, claim: &Claim) -> bool {
        claim.valid() && claim.owner == self.owner && claim.binding == self.binding
    }
}
impl Store {
    fn prepare(&mut self, names: &[String]) -> Option<Vec<Claim>> {
        let current = self.inventory()?;
        names
            .iter()
            .map(|name| {
                if let Some(entry) = self.files.lookup(name)? {
                    (current.live.get(name) == Some(&entry)).then_some(entry.claim)
                } else {
                    if current.live.contains_key(name) {
                        return None;
                    }
                    Some(Claim {
                        version: 1,
                        hostname: name.clone(),
                        binding: self.binding.clone(),
                        owner: self.owner.clone(),
                        claim_token: token()?,
                    })
                }
            })
            .collect()
    }
    pub(crate) fn acquire(&mut self, generation: &str, names: &[String]) -> Option<Attempt> {
        if !hex(generation, 32) || !super::names(names) {
            return None;
        }
        let claims = self.prepare(names)?;
        let id = token()?;
        self.files.start(&id)?;
        let intent = Intent {
            version: 1,
            attempt_id: id.clone(),
            generation_identity: generation.to_owned(),
            binding: self.binding.clone(),
            owner: self.owner.clone(),
            claims,
        };
        let anchor = self.files.append(&id, "intent.json", &intent)?;
        let mut added = Vec::new();
        let reserve = || -> Option<Reference> {
            let mut entries = Vec::new();
            for claim in &intent.claims {
                let entry = match self.files.lookup(&claim.hostname)? {
                    Some(existing) if existing.claim == *claim => existing,
                    Some(_) => return None,
                    None => {
                        let entry = self.files.claim(claim)?;
                        added.push(entry.clone());
                        entry
                    }
                };
                entries.push(entry);
            }
            let reservation = self.files.append(
                &id,
                "reserved.json",
                &Reservation {
                    version: 1,
                    intent_hash: anchor.hash.clone(),
                    entries,
                },
            )?;
            let r = Reference {
                attempt_id: id.clone(),
                generation_identity: generation.to_owned(),
                intent: anchor,
                reservation,
            };
            let snapshot = self.inventory()?;
            snapshot.held(snapshot.find(&r)?)?;
            Some(r)
        };
        match reserve() {
            Some(reference) => Some(Attempt { reference, added }),
            None => {
                // A concurrent publisher may have won an individual hostname.
                // Release only entries created by this attempt.
                self.abort(&id, &added)?;
                None
            }
        }
    }

    pub(crate) fn arm(&mut self, attempt: &Attempt) -> Option<()> {
        let snapshot = self.inventory()?;
        let record = snapshot.find(&attempt.reference)?;
        snapshot.held(record)?;
        if record.armed
            || record.complete
            || record.retained
            || record.stopped
            || snapshot.records.values().any(journal::Journal::uncertain)
        {
            return None;
        }
        self.files.append(
            &attempt.reference.attempt_id,
            "armed.json",
            &record.marker(),
        )?;
        Some(())
    }
    pub(crate) fn complete(
        &mut self,
        attempt: &Attempt,
        verify: impl FnOnce() -> bool,
    ) -> Option<()> {
        let snapshot = self.inventory()?;
        let record = snapshot.find(&attempt.reference)?;
        snapshot.held(record)?;
        if !record.armed || record.complete || record.retained || record.stopped || !verify() {
            return None;
        }
        let latest = self.inventory()?;
        if snapshot.records != latest.records {
            return None;
        }
        latest.held(record)?;
        self.files.append(
            &attempt.reference.attempt_id,
            "complete.json",
            &record.marker(),
        )?;
        Some(())
    }
    pub(crate) fn retain(&mut self, attempt: &Attempt) -> Option<()> {
        let snapshot = self.inventory()?;
        let record = snapshot.find(&attempt.reference)?;
        if record.aborted || record.complete || record.retained || record.stopped {
            return None;
        }
        self.files.append(
            &attempt.reference.attempt_id,
            "retained.json",
            &record.marker(),
        )?;
        Some(())
    }
    pub(crate) fn rollback(&mut self, attempt: &Attempt) -> Option<()> {
        self.inventory()?.find(&attempt.reference)?;
        self.abort(&attempt.reference.attempt_id, &attempt.added)
    }
    fn abort(&mut self, id: &str, added: &[Entry]) -> Option<()> {
        let snapshot = self.inventory()?;
        let record = snapshot.records.get(id)?;
        if record.aborted || record.armed || record.complete || record.retained || record.stopped {
            return None;
        }
        if !added.is_empty() {
            self.record_release(id, added)?;
        }
        self.files.append(id, "aborted.json", &record.marker())?;
        self.files.remove(added)
    }
}

#[cfg(test)]
mod tests;
