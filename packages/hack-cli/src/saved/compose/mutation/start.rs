//! The proposal owns a manifest anchor, not a template or an editable path.
//! Check it again before publication and keep the operation pending until
//! readiness, final ownership and the last source recheck all succeed.
use super::super::{Decode, generation::LIMIT};
use super::{Directory, Generation, Id, Mutation, RECORD_LIMIT, Record, State};
use super::{
    projection::{Projection, Routed},
    slot::token,
};
use hack_runtime_core::Hex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ffi::CString;

pub(crate) struct Launch<'a> {
    pub operation: &'a str,
    pub service: Option<&'a str>,
    pub revision: &'a str,
    pub profiles: &'a [String],
    /// Route attempts already own the new generation ID. Never reuse an
    /// older publication for a different attempt, even on a repeated up.
    pub reserved: Option<&'a str>,
}
pub(crate) struct DifferentInputs;
pub(crate) struct Proposal {
    pub generation: Box<Generation>,
    record: Value,
}
pub(super) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Hex(Sha256::digest(bytes)))
}

impl Mutation<'_> {
    fn publish(
        &self,
        id: &str,
        revision: &str,
        profiles: &[String],
        document: &[u8],
    ) -> Option<Value> {
        if document.is_empty() || document.len() > LIMIT {
            return None;
        }
        let parent = Directory::hold(&self.dir.path.join("generations"), true)?;
        self.check()?;
        parent.create_child(&CString::new(id).ok()?).ok()?;
        let dir = Directory::hold(&parent.path.join(id), true)?;
        parent.check()?;
        self.check()?;
        let file = Record::create(&dir, c"compose.json", document, LIMIT)?;
        let bytes = serde_json::to_vec(&json!({
        "version":1,"identity":self.value["identity"],"generationId":id,
        "profiles":profiles,"documentHash":hash(document),"inputRevision":revision,
        "document":Id::from(file.observed()),
        }))
        .ok()?;
        let manifest = Record::create(&dir, c"manifest.json", &bytes, RECORD_LIMIT)?;
        parent.sync().ok()?;
        file.unchanged()?;
        manifest.unchanged()?;
        parent.check()?;
        self.check()?;
        Some(
            json!({"generationId":id,"manifestHash":hash(&bytes),"manifest":Id::from(manifest.observed())}),
        )
    }

    fn candidate(path: &std::path::Path, routed: bool, record: &Value) -> Option<Box<Generation>> {
        let leases = Directory::hold(&path.join("leases"), true)?;
        let decode = if routed {
            Routed::select
        } else {
            Generation::select
        };
        let State::Generation(g) = decode(path, &leases, record)? else {
            return None;
        };
        Some(g)
    }

    pub(crate) fn propose(
        &mut self,
        launch: Launch<'_>,
        render: impl Fn(&str, &str) -> Option<Vec<u8>>,
        verify: impl Fn() -> Option<()>,
    ) -> Option<Result<Proposal, DifferentInputs>> {
        let Launch {
            operation,
            service,
            revision,
            profiles,
            reserved,
        } = launch;
        if self.projection.is_some() || (operation == "run" && reserved.is_some()) {
            return None;
        }
        let owner = self.owner()?.to_owned();
        verify()?;
        let saved = self.inspect()?;
        let mut anchor = None;
        if let State::Generation(g) = saved.state
            && reserved.is_none()
            && (operation == "run"
                || (operation == "up"
                    && !g.stopped
                    && g.revision == revision
                    && g.profiles == profiles))
        {
            let projected = operation == "run" && g.ingress.is_some();
            let file = Record::read(&g.directory.join("compose.json"), LIMIT)?;
            let doc = render(&owner, &g.generation)?;
            let mut original = serde_json::from_slice::<Value>(file.contents()).ok()?;
            if projected {
                original.as_object_mut()?.remove("x-hack-native-routing")?;
            }
            if serde_json::from_slice::<Value>(&doc).ok()? == original {
                anchor = Some(self.value["current"].clone());
                if projected {
                    verify()?;
                    self.check()?;
                    file.unchanged()?;
                    self.projection = Some(Box::new(Projection::publish(
                        &g,
                        service?,
                        &self.value,
                        original,
                    )?));
                }
            } else if operation == "run" {
                return Some(Err(DifferentInputs));
            }
            file.unchanged()?;
        }
        let mut pending = if let Some(existing) = anchor {
            existing
        } else {
            let id = match reserved {
                Some(id) if super::super::hexadecimal(&json!(id), 32) => id.to_owned(),
                Some(_) => return None,
                None => token()?,
            };
            let bytes = render(&owner, &id)?;
            verify()?;
            self.publish(&id, revision, profiles, &bytes)?
        };
        if let Some(projected) = &self.projection {
            pending["projection"] = projected.anchor.clone();
        }
        pending["token"] = token()?.into();
        pending["operation"] = operation.into();
        let mut record = self.value.clone();
        record["pending"] = pending;
        if record["version"] != 4 {
            record["stateVersion"] = record["version"].clone();
            record["version"] = 4.into();
            record["beforeHooks"] = Value::Null;
            // This object is only used to read the proposed files. The live client
            // and daemon binding is supplied by begin_start before the first write.
            record["engine"] = json!({"daemon":"","selection":""});
        }
        let generation = Self::candidate(&self.dir.path, self.projection.is_some(), &record)?;
        verify()?;
        self.check()?;
        Some(Ok(Proposal { generation, record }))
    }

    pub(crate) fn begin_start(
        &mut self,
        draft: &Proposal,
        engine: Value,
        verify: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        let mut next = draft.record.clone();
        next["engine"] = engine;
        let dir = self.dir.path.clone();
        let routed = self.projection.is_some();
        self.save(next, || {
            verify()?;
            if Self::candidate(&dir, routed, &draft.record)? != draft.generation {
                return None;
            }
            Some(())
        })
    }

    pub(crate) fn started(
        &mut self,
        draft: &Proposal,
        verify: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        let mut next = self.value.clone();
        if !next["beforeHooks"].is_null() || next["pending"] != draft.record["pending"] {
            return None;
        }
        let mut current = next["pending"].clone();
        current.as_object_mut()?.remove("operation")?;
        current.as_object_mut()?.remove("token")?;
        if self.projection.is_some() {
            current.as_object_mut()?.remove("projection")?;
            if current != self.value["current"] {
                return None;
            }
        }
        next["current"] = current;
        next["pending"] = Value::Null;
        next["stopped"] = false.into();
        self.save(next, verify)
    }
}
