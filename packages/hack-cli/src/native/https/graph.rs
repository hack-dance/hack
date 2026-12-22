//! Fresh graph proof for the shared owner. A closed connection alone
//! cannot return a slot. Only a busy *read* waits for another lease holder.
use crate::{
    process::{bounded_read, interrupted_exit},
    saved::private_bytes,
};
use hack_runtime_core::{
    Candidate, CandidateError,
    provider::{
        self,
        graph::{
            self,
            native::{self, Phase},
        },
        native_input::Scope,
        shared_https::{Binding, Lease, Pool},
    },
};
use serde_json::Value;
use std::{
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub(super) fn candidate(binding: &Binding) -> Option<Candidate> {
    let mut selected = Candidate::discover_installed(&binding.runtime.home).ok()?;
    selected.executable = binding.runtime.binary.clone();
    Some(selected)
}

#[cfg(direct_project)]
fn direct(candidate: &Candidate, args: &[&str]) -> Result<Value, CandidateError> {
    provider::direct_project::https(candidate, args)
}

#[cfg(not(direct_project))]
fn direct(_: &Candidate, _: &[&str]) -> Result<Value, CandidateError> {
    Err(CandidateError::new(
        "direct_project_unavailable",
        "Direct HTTPS is unavailable.",
    ))
}

pub(super) fn group(candidate: &Candidate) -> Option<Pool> {
    let result = direct(candidate, &["binding", "--json"]).ok()?;
    Some(Pool {
        kind: provider::shared_https::PoolKind::Direct,
        owner: result["owner"].as_str()?.into(),
        boot_id: result["bootId"].as_str()?.into(),
    })
}

pub(super) fn authority(candidate: &Candidate, pool: &Pool) -> Option<Value> {
    if pool.direct() {
        if &group(candidate)? != pool {
            return None;
        }
        direct(candidate, &["inspect", "--json"]).ok()
    } else {
        provider::hostname_authority::managed::inspect(candidate).ok()
    }
}

fn direct_verification<'a>(
    pool: &'a Pool,
    lease: Option<(&'a Lease, bool)>,
) -> Option<Vec<&'a str>> {
    if !pool.direct() {
        return None;
    }
    let Some((lease, acquiring)) = lease else {
        return Some(vec!["claims", &pool.owner, &pool.boot_id, "--json"]);
    };
    if !lease.valid() || lease.owner != pool.owner {
        return None;
    }
    Some(vec![
        "verify",
        if acquiring { "acquire" } else { "release" },
        &pool.owner,
        &pool.boot_id,
        &lease.namespace,
        &lease.attempt,
        &lease.run,
        &lease.plan_id,
        "--json",
    ])
}

/// Verify the original lease's live hostname and socket claims. This is
/// the read-only acquire-phase proof, without a request to the owner.
pub(super) fn direct_claims(candidate: &Candidate, pool: &Pool, lease: &Lease) -> Option<()> {
    let args = direct_verification(pool, Some((lease, true)))?;
    (direct(candidate, &args).ok()?["verified"] == true).then_some(())
}

pub(super) fn ended(binding: &Binding) -> bool {
    if binding.pool.direct() {
        return candidate(binding)
            .and_then(|c| group(&c))
            .is_some_and(|now| now != binding.pool);
    }
    let path = binding
        .runtime
        .home
        .join(".hack-local/run/smolvm/owner.json");
    let Some(record) =
        private_bytes(&path, 1024 * 1024).and_then(|data| serde_json::from_slice(&data).ok())
    else {
        return false;
    };
    ended_record(&record, &binding.pool)
}

fn ended_record(record: &Value, pool: &Pool) -> bool {
    let Some(token) = record["token"].as_str() else {
        return false;
    };
    token != pool.owner
        || record["guest_boot_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id != pool.boot_id)
        || matches!(
            record["phase"].as_str(),
            Some(
                "stopped"
                    | "stopped-before-engine"
                    | "stopped-after-engine-failure"
                    | "recovered-unclean"
                    | "failed-boot-stopped"
            )
        )
}

fn claims_empty(value: &Value, run: Option<&str>) -> bool {
    value["scope"] == "durable-ownership-only"
        && value["claims"].as_array().is_some_and(|claims| {
            claims.iter().all(|entry| {
                entry["run"]
                    .as_str()
                    .is_some_and(|claimed| run.is_some_and(|run| claimed != run))
            })
        })
}

struct Inspect<'a> {
    signal: &'a AtomicUsize,
    until: Instant,
}
impl Inspect<'_> {
    fn read<T>(&self, mut inspect: impl FnMut() -> Result<T, CandidateError>) -> Option<T> {
        while interrupted_exit(self.signal).is_none() {
            match inspect() {
                Ok(value) => return Some(value),
                Err(e) if e.code == "provider_busy" && Instant::now() < self.until => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                Err(_) => return None,
            }
        }
        None
    }

    fn verify(&self, binding: &Binding, lease: Option<(&Lease, bool)>) -> Option<()> {
        let selected = candidate(binding)?;
        if binding.pool.direct() {
            let args = direct_verification(&binding.pool, lease)?;
            let proof = self.read(|| direct(&selected, &args))?;
            return if lease.is_some() {
                (proof["verified"] == true).then_some(())
            } else {
                claims_empty(&proof, None).then_some(())
            };
        }
        let Some((lease, acquiring)) = lease else {
            let claims = self.read(|| provider::publication::inspect_claims(&selected))?;
            return claims_empty(&claims, None).then_some(());
        };
        let status = self.read(|| provider::status(&selected))?;
        (status.phase == "running"
            && status.process_alive == Some(true)
            && status.guest_boot_id.as_deref() == Some(binding.pool.boot_id.as_str()))
        .then_some(())?;
        let graph = || {
            let snapshot = self.read(|| native::inspect(&selected, &lease.run))?;
            let receipt = &snapshot.receipt;
            receipt
                .review()
                .validate(Scope {
                    namespace: &lease.namespace,
                    run: &lease.run,
                })
                .ok()?;
            if receipt.owner() != binding.pool.owner
                || receipt.boot() != binding.pool.boot_id
                || receipt.review().review_id() != lease.plan_id
            {
                return None;
            }
            if acquiring {
                return (*receipt.phase() == Phase::ReadyObserved
                    && receipt.resources().values().any(|r| r.routing.is_some()))
                .then_some(());
            }
            (*receipt.phase() == Phase::Removed
                && receipt.resources().values().all(|r| r.phase == "removed")
                && snapshot.observations.values().all(Option::is_none))
            .then_some(())
        };
        graph()?;
        if !acquiring {
            let slots = self.read(|| graph::inspect_bridges(&selected, &lease.run))?;
            (slots["run"] == lease.run && slots["slots"].as_object()?.is_empty()).then_some(())?;
            let claims = self.read(|| provider::publication::inspect_claims(&selected))?;
            claims_empty(&claims, Some(&lease.run)).then_some(())?;
            graph()?;
        }
        Some(())
    }
}

pub(super) fn verify(
    binding: &Binding,
    lease: Option<(&Lease, bool)>,
    signal: &std::sync::Arc<AtomicUsize>,
) -> Option<()> {
    let binding = binding.clone();
    let record = lease.map(|(lease, acquire)| (lease.clone(), acquire));
    let stop = signal.clone();
    bounded_read(signal, Duration::from_secs(55), move || {
        let inspect = Inspect {
            signal: &stop,
            until: Instant::now() + Duration::from_secs(15),
        };
        inspect.verify(
            &binding,
            record.as_ref().map(|(id, acquire)| (id, *acquire)),
        )
    })?
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn final_release_requires_no_claims_even_of_another_run() {
        let mut proof = json!({"scope":"durable-ownership-only","claims":[{"run":"other"}]});
        assert!(claims_empty(&proof, Some("done")));
        assert!(!claims_empty(&proof, Some("other")));
        assert!(!claims_empty(&proof, None));
        proof["claims"] = json!([{}]);
        assert!(!claims_empty(&proof, Some("done")));
        proof["claims"] = json!([]);
        assert!(claims_empty(&proof, None));
        proof["scope"] = json!("stale");
        assert!(!claims_empty(&proof, None));
    }
    #[test]
    fn unknown_or_transitional_boot_cannot_trigger_retirement() {
        let pool = Pool {
            kind: Default::default(),
            owner: "owner".into(),
            boot_id: "boot".into(),
        };
        for record in [
            json!({}),
            json!({"phase":"stopped"}),
            json!({"token":"owner","guest_boot_id":null,"phase":"stopping"}),
            json!({"token":"owner","guest_boot_id":"boot","phase":"running"}),
        ] {
            assert!(!ended_record(&record, &pool));
        }
        for record in [
            json!({"token":"next"}),
            json!({"token":"owner","guest_boot_id":"next"}),
            json!({"token":"owner","phase":"stopped"}),
        ] {
            assert!(ended_record(&record, &pool));
        }
    }

    #[test]
    fn direct_proof_names_the_host_group_and_exact_project_attempt() {
        let mut pool = Pool {
            kind: provider::shared_https::PoolKind::Direct,
            owner: "1".repeat(32),
            boot_id: "10000000-0000-4000-8000-000000000001".into(),
        };
        let mut lease = Lease {
            version: 1,
            owner_generation: "a".repeat(32),
            lease_id: "c".repeat(32),
            owner: pool.owner.clone(),
            namespace: "3".repeat(64),
            attempt: "4".repeat(32),
            run: "5".repeat(32),
            plan_id: "6".repeat(64),
        };
        for (action, phase) in [(true, "acquire"), (false, "release")] {
            assert_eq!(
                direct_verification(&pool, Some((&lease, action))).unwrap(),
                vec![
                    "verify",
                    phase,
                    &pool.owner,
                    &pool.boot_id,
                    &lease.namespace,
                    &lease.attempt,
                    &lease.run,
                    &lease.plan_id,
                    "--json"
                ]
            );
        }
        assert_eq!(
            direct_verification(&pool, None).unwrap(),
            vec!["claims", &pool.owner, &pool.boot_id, "--json"]
        );
        lease.owner = "0".repeat(32);
        assert!(direct_verification(&pool, Some((&lease, true))).is_none());
        pool.kind = Default::default();
        assert!(direct_verification(&pool, None).is_none());
    }
}
