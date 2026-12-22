//! Volume ownership for saved observations and stops retaining all data.
//! Starting a workload also requires active storage verification.
mod witness;
use super::generation::valid;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Default, PartialEq)]
pub(crate) struct Volumes {
    entries: BTreeMap<String, Policy>,
    pub(crate) pending: bool,
    pub(crate) witness_engine: Option<String>,
}

// Keep the reference CLI's JSON field order for each new storage record.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Retained<'a> {
    name: &'a str,
    storage: &'a str,
    created_at: &'a str,
}

#[derive(PartialEq)]
struct Policy {
    storage: String,
    required: bool,
    created: Option<String>,
}

fn created_at(s: &str) -> bool {
    // Keep the spelling for comparison. Two Docker IDs can have the same
    // wall-clock second and differ only in their final nanoseconds.
    let bytes = s.as_bytes();
    let Some(tail) = bytes.get(19..) else {
        return false;
    };
    let offset = match tail.last() {
        Some(b'Z') => 1,
        _ => 6,
    };
    let Some(fraction) = tail.len().checked_sub(offset) else {
        return false;
    };
    bytes[10] == b'T'
        && bytes[17] <= b'5'
        && (offset == 1 || matches!(tail[fraction], b'+' | b'-'))
        && (fraction == 0 || (2..=10).contains(&fraction) && tail[0] == b'.')
        && OffsetDateTime::parse(s, &Rfc3339).is_ok()
}

fn volume_name(project: &str, key: &str) -> String {
    format!("hack-{}-{project}-{}-{key}", project.len(), key.len())
}

impl Volumes {
    /// A dropped mount may still have a retained database. Keep its identity
    /// even when no service in this particular generation declares it.
    pub(super) fn read(receipt: &Value, doc: &Value) -> Option<Self> {
        let id = &receipt["identity"];
        let project = id["composeProject"].as_str()?;
        let mut entries = BTreeMap::new();
        let legacy = receipt["stateVersion"] == 1;
        if !legacy {
            let facts = receipt["storage"].as_array()?;
            if facts.len() > 4096 {
                return None;
            }
            for row in facts {
                let key = row["storage"].as_str()?;
                let name = row["name"].as_str()?;
                let created = row["createdAt"].as_str()?;
                if row.as_object()?.len() != 3
                    || !valid(key)
                    || name != volume_name(project, key)
                    || !created_at(created)
                    || entries
                        .insert(
                            name.into(),
                            Policy {
                                storage: key.into(),
                                required: true,
                                created: Some(created.into()),
                            },
                        )
                        .is_some()
                {
                    return None;
                }
            }
        }
        if let Some(declared) = doc.get("volumes") {
            for (key, value) in declared.as_object()? {
                let name = volume_name(project, key);
                if !valid(key)
                    || value
                        != &json!({
                            "name": name,
                            "labels": {
                                "io.hack.native-config.version":"1",
                                "io.hack.native-config.instance":project,
                                "io.hack.native-config.owner":id["ownerToken"],
                                "io.hack.native-config.storage":key
                            }
                        })
                {
                    return None;
                }
                entries.entry(name).or_insert_with(|| Policy {
                    storage: key.clone(),
                    required: legacy,
                    created: None,
                });
            }
        }
        Some(Self {
            entries,
            pending: false,
            witness_engine: None,
        })
    }

    pub(super) fn check_witnesses(&mut self, path: &std::path::Path, states: &Value) -> Option<()> {
        self.pending = witness::pending(path, states, &self.entries)?;
        self.witness_engine = Some(states[0]["engineId"].as_str()?.to_owned());
        Some(())
    }

    pub(super) fn records<'a>(
        &'a self,
        observed: &'a BTreeMap<String, String>,
    ) -> Option<Vec<Retained<'a>>> {
        if !self.complete(observed) || observed.len() > 4096 {
            return None;
        }
        let mut records = Vec::with_capacity(observed.len());
        for (name, created_at) in observed {
            let policy = self.entries.get(name)?;
            if !self.matches(name, &policy.storage, created_at) {
                return None;
            }
            records.push(Retained {
                name,
                storage: &policy.storage,
                created_at,
            });
        }
        // The old CLI compares serialized rows after localeCompare(name).
        // Storage keys are restricted to lowercase ASCII, digits and _ - .
        let rank = |b| match b {
            b'_' => 0,
            c => c,
        };
        records.sort_by(|a, b| a.name.bytes().map(rank).cmp(b.name.bytes().map(rank)));
        Some(records)
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    pub(crate) fn matches(&self, name: &str, storage: &str, created: &str) -> bool {
        self.entries.get(name).is_some_and(|entry| {
            entry.storage == storage
                && created_at(created)
                && entry
                    .created
                    .as_deref()
                    .is_none_or(|saved| saved == created)
        })
    }

    pub(crate) fn complete(&self, observed: &BTreeMap<String, String>) -> bool {
        self.entries
            .iter()
            .all(|(name, policy)| !policy.required || observed.contains_key(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_observation_preserves_prior_births_and_orders_storage_like_the_reference() {
        let birth = "2026-03-19T10:00:00.000000001Z";
        let mut ledger = Volumes::default();
        let mut actual = BTreeMap::new();
        for key in ["db.1", "db-1", "db01", "db_1"] {
            let name = volume_name("project", key);
            let saved = key == "db-1";
            ledger.entries.insert(
                name.clone(),
                Policy {
                    storage: key.into(),
                    required: saved,
                    created: saved.then(|| birth.to_owned()),
                },
            );
            actual.insert(name, birth.to_owned());
        }
        let rows = ledger.records(&actual).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.storage).collect::<Vec<_>>(),
            ["db_1", "db-1", "db.1", "db01"]
        );
        assert!(
            serde_json::to_string(&rows[0])
                .unwrap()
                .starts_with(r#"{"name":"hack-7-project-4-db_1","storage":"db_1","createdAt":"#)
        );
        let pinned = volume_name("project", "db-1");
        actual.insert(pinned.clone(), "2026-03-19T10:00:00.000000002Z".into());
        assert!(ledger.records(&actual).is_none());
        actual.remove(&pinned);
        assert!(ledger.records(&actual).is_none());
    }

    #[test]
    fn docker_birth_requires_a_bounded_timestamp_and_preserves_precision() {
        for valid in [
            "2026-04-30T00:01:00Z",
            "2026-04-30T10:00:00.1-07:00",
            "2026-04-30T00:00:00.123456789+00:00",
        ] {
            assert!(created_at(valid));
        }
        for bad in [
            "",
            "2026-04-30T00:01:00",
            "2026-04-31T10:00:00.1-07:00",
            "2026-04-30T00:00:00.1234567890Z",
            "2026-04-30T00:00:00z",
            "2026-04-30T00:00:00.123456789z",
            "2026-04-30 00:00:00Z",
            "2026-04-30T00:00:00.Z",
        ] {
            assert!(!created_at(bad), "{bad}");
        }
    }
}
