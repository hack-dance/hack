//! Experimental in-place restart of a live foreground graph (`graph extend
//! --restart-in-place`).
//!
//! The owner stops every owned container without removing it and starts the
//! same containers again through the targeted-start resume path: same IDs,
//! images, mounts, volumes, staged private environment, probes, bridges and
//! publications. It is an alternative to a full stop and fresh restore only
//! when nothing the fresh restore would apply has changed.
//!
//! Invariants:
//! - Every refusal happens before the first durable write of the request (the
//!   `extending` journal) and is reported as [`REFUSED`]. A caller may then
//!   run the full restart instead. Any failure after that write is never
//!   [`REFUSED`]: the caller must not start a full restart or another owner.
//! - The owner compares private environment values only by a keyed digest
//!   whose key never leaves this process. Neither values nor digests are
//!   persisted, logged or returned.
//! - The request runs on the owner loop, serialized with down, jobs, other
//!   appends and dependency refresh (see `foreground::serve_input`).
use super::{CandidateError, Observation, Receipt, Resource, observation};
use crate::provider::environment::ManagedInput;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha2::Sha256;
use zeroize::Zeroizing;

/// Code of a refusal made before any effect. Only this code permits fallback.
pub(super) const REFUSED: &str = "graph_restart_in_place_refused";

/// The stop's own budget, beyond the start timeout, as a full restart's stop
/// has its own: up to the 30 s grace shutdown admits, plus overhead. The
/// resume then gets the whole start timeout from the end of the stop.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(in crate::provider::graph) const STOP_ALLOWANCE: std::time::Duration =
    std::time::Duration::from_secs(45);

type HmacSha256 = Hmac<Sha256>;
const DOMAIN: &[u8] = b"hack restart-in-place managed input v1\0";

/// Keyed digest of the private input a live owner started its services with.
pub(in crate::provider::graph) struct ManagedDigest {
    key: Zeroizing<[u8; 32]>,
    mac: [u8; 32],
}

impl ManagedDigest {
    pub(in crate::provider::graph) fn new(input: ManagedInput<'_>) -> Result<Self, CandidateError> {
        use std::io::Read;
        let mut key = Zeroizing::new([0u8; 32]);
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(key.as_mut()))
            .map_err(|_| refused())?;
        let mac = digest(&key, input)?;
        Ok(Self { key, mac })
    }

    /// Constant-time equality of `input` with the recorded input.
    pub(in crate::provider::graph) fn matches(&self, input: ManagedInput<'_>) -> bool {
        let Ok(mut mac) = HmacSha256::new_from_slice(self.key.as_ref()) else {
            return false;
        };
        feed(&mut mac, input);
        mac.verify_slice(&self.mac).is_ok()
    }
}

fn digest(key: &[u8; 32], input: ManagedInput<'_>) -> Result<[u8; 32], CandidateError> {
    let mut mac = HmacSha256::new_from_slice(key).map_err(|_| refused())?;
    feed(&mut mac, input);
    Ok(mac.finalize().into_bytes().into())
}

/// Unambiguous length-prefixed encoding in map order; the empty input has a digest too.
fn feed(mac: &mut HmacSha256, input: ManagedInput<'_>) {
    let mut part = |bytes: &[u8]| {
        mac.update(&(bytes.len() as u64).to_be_bytes());
        mac.update(bytes);
    };
    part(DOMAIN);
    part(&(input.values.len() as u64).to_be_bytes());
    for (service, values) in input.values {
        part(service.as_bytes());
        part(&(values.len() as u64).to_be_bytes());
        for (key, value) in values {
            part(key.as_bytes());
            part(value.as_bytes());
        }
    }
    part(&(input.files.len() as u64).to_be_bytes());
    for (service, files) in input.files {
        part(service.as_bytes());
        part(&(files.len() as u64).to_be_bytes());
        for file in files {
            part(file.name().as_bytes());
            part(file.target().as_bytes());
            part(file.content());
        }
    }
}

/// Code of a failure after the stop whose rollback settled: every resumed
/// container is stopped again, data retained, and the journal is cleared.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const ROLLED_BACK: &str = "graph_restart_rolled_back";

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn rolled_back() -> CandidateError {
    CandidateError::new(
        ROLLED_BACK,
        "In-place restart failed after its stop; its rollback settled and the services are stopped with data retained.",
    )
}

pub(super) fn refused() -> CandidateError {
    CandidateError::new(
        REFUSED,
        "In-place restart was refused before any effect; the graph was not changed.",
    )
}

/// The plan the live receipt was admitted or last combined under.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn admitted_plan(receipt: &Receipt) -> &str {
    receipt.input_plan_id.as_deref().unwrap_or(&receipt.plan_id)
}

/// One owned container may restart in place: it runs the admitted image
/// (by immutable ID) and is running, or already exited. Paused, created,
/// restarting or dead containers, or any identity mismatch, refuse.
pub(super) fn container_restartable(
    resource: &Resource,
    inspected: &Value,
) -> Result<bool, CandidateError> {
    let (Some(id), Some(image)) = (resource.id.as_deref(), resource.image.as_deref()) else {
        return Ok(false);
    };
    if inspected["Id"].as_str() != Some(id) || inspected["Image"].as_str() != Some(image) {
        return Ok(false);
    }
    Ok(matches!(
        observation(inspected)?,
        Observation::Running { .. } | Observation::Exited { .. }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::environment::{ManagedFile, ManagedFiles};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn values(pairs: &[(&str, &str, &str)]) -> BTreeMap<String, BTreeMap<String, String>> {
        let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (service, key, value) in pairs {
            out.entry((*service).into())
                .or_default()
                .insert((*key).into(), (*value).into());
        }
        out
    }

    #[test]
    fn managed_digest_matches_only_identical_input() {
        let files = ManagedFiles::new();
        let base = values(&[("web", "DATABASE_URL", "postgres://a")]);
        let digest = ManagedDigest::new(ManagedInput {
            values: &base,
            files: &files,
        })
        .unwrap();
        assert!(digest.matches(ManagedInput {
            values: &base,
            files: &files
        }));
        for changed in [
            values(&[("web", "DATABASE_URL", "postgres://b")]),
            values(&[("web", "DATABASE_URI", "postgres://a")]),
            values(&[("api", "DATABASE_URL", "postgres://a")]),
            values(&[
                ("web", "DATABASE_URL", "postgres://a"),
                ("web", "EXTRA", ""),
            ]),
            BTreeMap::new(),
        ] {
            assert!(!digest.matches(ManagedInput {
                values: &changed,
                files: &files
            }));
        }
        // Concatenation ambiguity: ("ab","c") vs ("a","bc").
        let a = values(&[("web", "ab", "c")]);
        let b = values(&[("web", "a", "bc")]);
        let d = ManagedDigest::new(ManagedInput {
            values: &a,
            files: &files,
        })
        .unwrap();
        assert!(!d.matches(ManagedInput {
            values: &b,
            files: &files
        }));
        // Files are covered as well.
        let mut with_file = ManagedFiles::new();
        with_file.insert(
            "web".into(),
            vec![
                ManagedFile::new("token", "/etc/app/token", Zeroizing::new(b"x".to_vec())).unwrap(),
            ],
        );
        assert!(!digest.matches(ManagedInput {
            values: &base,
            files: &with_file
        }));
    }

    #[test]
    fn the_empty_input_has_its_own_digest_and_keys_differ_per_owner() {
        let files = ManagedFiles::new();
        let empty = BTreeMap::new();
        let input = ManagedInput {
            values: &empty,
            files: &files,
        };
        let first = ManagedDigest::new(input).unwrap();
        let second = ManagedDigest::new(input).unwrap();
        assert!(first.matches(input) && second.matches(input));
        assert_ne!(first.mac, second.mac);
    }

    fn container(id: &str, image: &str) -> Resource {
        serde_json::from_value(json!({
            "kind":"container","key":"web","name":"web-1","id":id,"image":image,"phase":"started"
        }))
        .unwrap()
    }

    #[test]
    fn only_running_or_exited_containers_with_the_admitted_identity_restart() {
        let id = "a".repeat(64);
        let image = format!("sha256:{}", "b".repeat(64));
        let resource = container(&id, &image);
        let running =
            json!({"Id":id,"Image":image,"State":{"Running":true,"Pid":7,"Status":"running"}});
        assert!(container_restartable(&resource, &running).unwrap());
        let exited = json!({"Id":id,"Image":image,"State":{"Running":false,"Pid":0,"Status":"exited","ExitCode":0}});
        assert!(container_restartable(&resource, &exited).unwrap());
        let mut paused = running.clone();
        paused["State"]["Paused"] = json!(true);
        assert!(!container_restartable(&resource, &paused).unwrap());
        let other_image = json!({"Id":id,"Image":format!("sha256:{}", "c".repeat(64)),"State":{"Running":true,"Pid":7}});
        assert!(!container_restartable(&resource, &other_image).unwrap());
        let other_id = json!({"Id":"d".repeat(64),"Image":image,"State":{"Running":true,"Pid":7}});
        assert!(!container_restartable(&resource, &other_id).unwrap());
        let restarting =
            json!({"Id":id,"Image":image,"State":{"Running":true,"Restarting":true,"Pid":0}});
        assert!(!container_restartable(&resource, &restarting).unwrap());
        let mut unpinned = resource.clone();
        unpinned.image = None;
        assert!(!container_restartable(&unpinned, &running).unwrap());
    }
}
