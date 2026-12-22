//! The saved generation describes public services. A routed one-off consumes
//! a separate private file, with only its own advertising labels removed.
//! Hold both files and all parent directories across the entire mutation.
use super::super::{Decode, generation::LIMIT};
use super::{Directory, Generation, Id, RECORD_LIMIT, Record, State, slot::token, start::hash};
use serde_json::{Value, json};
use std::path::Path;

pub(super) struct Routed;

impl Decode for Routed {
    type Record = Generation;
    fn select(path: &Path, leases: &Directory, receipt: &Value) -> Option<State> {
        if receipt["stopped"] != false || !receipt["beforeHooks"].is_null() {
            return None;
        }
        let pending = &receipt["pending"];
        let projection_id = if pending.is_null() {
            None
        } else {
            if pending.get("recoveryToken").is_some() {
                return None;
            }
            Some(pending["projection"]["projectionId"].as_str()?.to_owned())
        };
        // The caller holds the writer and compares the complete pending
        // receipt and projection against its own open records. Observers
        // cannot acquire this authority from an interrupted run on disk.
        let State::Generation(mut g) = Generation::select(path, leases, receipt)? else {
            return None;
        };
        if !g.current || g.ingress.is_none() || g.previous.is_some() {
            return None;
        }
        g.projection_id = projection_id;
        Some(State::Generation(g))
    }
}

pub(super) struct Projection {
    generation: Directory,
    root: Directory,
    dir: Directory,
    document: Record,
    manifest: Record,
    pub(super) anchor: Value,
}

fn strip(labels: &mut Value) -> Option<()> {
    labels.as_object_mut()?.retain(|key, _| {
        !(key == "caddy" || key.starts_with("caddy.") || key.starts_with("caddy_"))
    });
    Some(())
}
impl Projection {
    pub(super) fn publish(
        g: &Generation,
        service: &str,
        receipt: &Value,
        mut doc: Value,
    ) -> Option<Self> {
        if g.ingress.is_none()
            || g.stopped
            || g.pending.is_some()
            || !g.workloads.contains_key(service)
            || receipt["current"]["generationId"] != g.generation
            || !receipt["pending"].is_null()
        {
            return None;
        }
        strip(
            doc.get_mut("services")?
                .get_mut(service)?
                .get_mut("labels")?,
        )?;
        let bytes = serde_json::to_vec(&doc).ok()?;
        if bytes.len() > LIMIT {
            return None;
        }
        let generation = Directory::hold(&g.directory, true)?;
        let root = generation.private_child("oneoffs")?;
        let id = token()?;
        let dir = root.claim_child(&id)??;
        let document = Record::create(&dir, c"compose.json", &bytes, LIMIT)?;
        let manifest_bytes = serde_json::to_vec(&json!({
            "version":1,"identity":receipt["identity"],"generationId":g.generation,
            "projectionId":id,"service":service,"source":receipt["current"],
            "documentHash":hash(&bytes),"document":Id::from(document.observed())
        }))
        .ok()?;
        let manifest = Record::create(&dir, c"manifest.json", &manifest_bytes, RECORD_LIMIT)?;
        let anchor = json!({"projectionId":id,"manifestHash":hash(&manifest_bytes),"manifest":Id::from(manifest.observed())});
        dir.sync().ok()?;
        root.sync().ok()?;
        generation.sync().ok()?;
        let output = Self {
            generation,
            root,
            dir,
            document,
            manifest,
            anchor,
        };
        output.check(&Value::Null)?;
        Some(output)
    }

    pub(super) fn check(&self, pending: &Value) -> Option<()> {
        if !pending.is_null() && pending["projection"] != self.anchor {
            return None;
        }
        self.generation.check()?;
        self.root.check()?;
        self.dir.check()?;
        self.manifest.unchanged()?;
        self.document.unchanged()?;
        self.dir.check()?;
        self.root.check()?;
        self.generation.check()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remove_only_route_keys_on_the_projected_workload() {
        let mut labels = json!({"caddy":"site.test","caddy_1":"site.test","caddy_1.tls":"internal","caddy.reverse_proxy":"app","caddy_ingress_network":"hack-dev","caddyworker":"keep","io.hack.native-config.workload":"service"});
        assert!(strip(&mut labels).is_some());
        assert_eq!(
            labels,
            json!({"caddyworker":"keep","io.hack.native-config.workload":"service"})
        );
        assert!(strip(&mut json!([])).is_none());
    }
}
