//! Compare a saved service environment with the selected plaintext
//! bindings. Unknown or malformed fingerprints are never proof of drift.
use hack_runtime_core::Hex;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::collections::BTreeMap;

pub(crate) fn service_name(service: &str) -> bool {
    service.len() <= 128
        && service
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

pub(crate) struct Record {
    salt: [u8; 16],
    services: BTreeMap<String, String>,
}

fn hexadecimal(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Record {
    pub fn read(doc: &Value) -> Option<Self> {
        if doc["version"].as_f64()? != 1. {
            return None;
        }
        let raw = doc["salt"].as_str().filter(|s| hexadecimal(s, 32))?;
        let salt = u128::from_str_radix(raw, 16).ok()?.to_be_bytes();
        let mut services = BTreeMap::new();
        for (service, digest) in doc["services"].as_object()? {
            if !service_name(service) {
                return None;
            }
            let digest = digest.as_str().filter(|s| hexadecimal(s, 64))?;
            services.insert(service.clone(), digest.to_owned());
        }
        Some(Self { salt, services })
    }

    /// A missing service has no evidence. Keep that distinct from a
    /// successful comparison even when the selected values are empty.
    ///
    /// An orphaned container can have a saved digest but no longer have
    /// a definition in the Compose file. Its only current bindings are
    /// global. Compute that digest once, even for many old services.
    pub(super) fn comparisons(
        &self,
        bindings: &BTreeMap<String, BTreeMap<String, String>>,
        globals: &BTreeMap<String, String>,
        environment: &crate::config::ExecutionEnv,
    ) -> Option<BTreeMap<String, bool>> {
        let shared = service_env_digest(&self.salt, globals, environment.references("global"))?;
        let mut changes = BTreeMap::new();
        for (service, expected) in &self.services {
            let changed = match bindings.get(service) {
                Some(values) => {
                    service_env_digest(&self.salt, values, environment.references(service))?
                        != *expected
                }
                None => shared != *expected,
            };
            changes.insert(service.clone(), changed);
        }
        Some(changes)
    }

    /// Each service participates, including one without managed values.
    pub(super) fn launch(selection: &super::target::Selection) -> Option<Value> {
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).ok()?;
        let mut values: BTreeMap<_, super::managed::Values> = selection
            .compose
            .services
            .iter()
            .map(|s| (s.as_str(), BTreeMap::new()))
            .collect();
        selection.environment.compose_delivery(
            &selection.globals,
            |_, _, _| Some(()),
            |service, key, value, _| {
                values
                    .get_mut(service)?
                    .insert(key.to_owned(), value.to_owned());
                Some(())
            },
        )?;
        let mut services = BTreeMap::new();
        for (service, bindings) in values {
            services.insert(
                service,
                service_env_digest(&salt, &bindings, selection.environment.references(service))?,
            );
        }
        Some(serde_json::json!({"version":1,"salt":format!("{:x}",Hex(salt)),"services":services}))
    }

    /// Update only the selected service. A dispatched create with no
    /// confirmed result invalidates the comparison for that service.
    pub(super) fn updated(
        doc: &Value,
        services: &[&str],
        env: Option<(&super::managed::ServiceValues, &crate::config::ExecutionEnv)>,
    ) -> Option<Option<Value>> {
        if services.is_empty() || services.iter().any(|name| !service_name(name)) {
            return None;
        }
        let mut record = if doc.is_null() {
            if env.is_none() {
                return Some(None);
            }
            let mut salt = [0u8; 16];
            getrandom::fill(&mut salt).ok()?;
            Self {
                salt,
                services: BTreeMap::new(),
            }
        } else {
            Self::read(doc)?
        };
        for &service in services {
            match env {
                Some((by_service, environment)) => {
                    let values = by_service.get(service)?;
                    record.services.insert(
                        service.to_owned(),
                        service_env_digest(&record.salt, values, environment.references(service))?,
                    );
                }
                None => {
                    record.services.remove(service);
                }
            }
        }
        Some((!record.services.is_empty()).then(|| {
            serde_json::json!({
                "version":1,"salt":format!("{:x}",Hex(record.salt)),"services":record.services
            })
        }))
    }

    pub(crate) fn changed(&self, service: &str, values: &BTreeMap<String, String>) -> Option<bool> {
        Some(service_digest(&self.salt, values)? != *self.services.get(service)?)
    }
    pub(super) fn warning(
        &self,
        service: &str,
        bindings: &BTreeMap<String, String>,
        references: Option<&super::managed::Values>,
    ) -> Option<String> {
        let expected = self.services.get(service)?;
        (service_env_digest(&self.salt, bindings,references)? != *expected).then(|| format!(
            "WARNING: Env for service \"{service}\" changed since it started; this exec uses the env it started with. Run `hack restart {service}` to apply the current env."
        ))
    }
}

fn service_env_digest(
    salt: &[u8; 16],
    bindings: &super::managed::Values,
    refs: Option<&super::managed::Values>,
) -> Option<String> {
    let Some(references) = refs else {
        return service_digest(salt, bindings);
    };
    // Match the tagged format only for a service with external winners.
    // A provider rotation is invisible here. A change of reference is not.
    let mut entries = bindings
        .iter()
        .filter(|(name, _)| !references.contains_key(*name))
        .map(|(key, value)| (key, "value", value))
        .chain(
            references
                .iter()
                .map(|(key, value)| (key, "reference", value)),
        )
        .collect::<Vec<_>>();
    entries.sort_by_key(|(name, _, _)| *name);
    let mut digest = Hmac::<Sha256>::new_from_slice(salt).ok()?;
    digest.update(b"hack.compose-service-env.v2-tagged\0");
    digest.update(&serde_json::to_vec(&entries).ok()?);
    Some(format!("{:x}", Hex(digest.finalize().into_bytes())))
}

pub(crate) fn service_digest(
    salt: &[u8; 16],
    bindings: &BTreeMap<String, String>,
) -> Option<String> {
    // The env grammar permits only ASCII keys. BTreeMap order is
    // therefore the same as the launcher's UTF-16 code unit order.
    let mut digest = Hmac::<Sha256>::new_from_slice(salt).ok()?;
    digest.update(b"hack.compose-service-env.v1\0");
    digest.update(&serde_json::to_vec(&bindings.iter().collect::<Vec<_>>()).ok()?);
    Some(format!("{:x}", Hex(digest.finalize().into_bytes())))
}
