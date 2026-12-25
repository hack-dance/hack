//! Lease-free presentation. A stable journal fences a point-in-time observation;
//! it never authorizes an effect or substitutes for locked recovery inspection.
use super::*;
use std::os::unix::fs::MetadataExt;

#[derive(PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

fn stamp(path: &std::path::Path) -> Result<Option<Stamp>, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(value) => Ok(Some(Stamp {
            dev: value.dev(),
            ino: value.ino(),
            len: value.len(),
            modified: (value.mtime(), value.mtime_nsec()),
            changed: (value.ctime(), value.ctime_nsec()),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(state::io(error)),
    }
}

fn changed() -> CandidateError {
    error(
        "graph_status_changed",
        "The graph changed during status observation; no consistent snapshot was observed.",
    )
}

/// Compare member stamps to catch atomic replacement, retained pending files
/// and observable in-place writes. A pending file created and removed without
/// publication leaves evidence only when the directory stamp changes. This
/// read takes no lock, creates no journal and never repairs or retries an effect.
pub(in crate::provider::graph) fn stable<T>(
    root: &std::path::Path,
    read: impl FnOnce() -> Result<T, CandidateError>,
) -> Result<T, CandidateError> {
    let capture = || -> Result<_, CandidateError> {
        let directory = stamp(root)?;
        let mut members = BTreeMap::new();
        if directory.is_some() {
            for entry in fs::read_dir(root).map_err(state::io)? {
                let entry = entry.map_err(state::io)?;
                if members.len() >= 1024 {
                    return Err(changed());
                }
                members.insert(entry.file_name(), stamp(&entry.path())?);
            }
        }
        Ok((directory, members))
    };
    let before = capture()?;
    let result = read();
    if capture()? != before {
        return Err(changed());
    }
    result
}

/// Phases whose status lists the ports this run's publishers already verified
/// (`startup_observed_ports`): a start in progress, and a warming one
/// (`started-observed`), whose services publish one by one as each becomes ready.
#[cfg(any(target_os = "macos", test))]
fn reports_startup_ports(phase: &str) -> bool {
    matches!(phase, "preparing" | "restoring" | STARTED_OBSERVED)
}

/// Receipt phases whose presentation cross-checks the live foreground owner.
/// A warming run (`started-observed`) is never contacted while its owner is
/// still in its start loop.
#[cfg(any(target_os = "macos", test))]
fn cross_checks_owner(phase: &str) -> bool {
    matches!(
        phase,
        "ready-observed" | SLEEPING | SLEEP_INTENT | WAKE_INTENT
    )
}

#[cfg(target_os = "macos")]
const OWNER_STATUS_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OwnerStatusOutcome {
    Value { value: Value },
    Error,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Serialize)]
pub struct StatusWithOwner {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_status: Option<OwnerStatusOutcome>,
}

#[cfg(any(target_os = "macos", test))]
fn precheck_should_probe_owner(candidate: &Candidate, run: &str) -> bool {
    let Ok(root) = directory(candidate, run) else {
        return false;
    };
    if state::check_private_directory(&root).is_err() {
        return false;
    }
    state::read::<Receipt>(&root.join("state.json"))
        .is_ok_and(|receipt| receipt.relay_startup.is_some() && cross_checks_owner(&receipt.phase))
}

#[cfg(target_os = "macos")]
pub fn inspect(candidate: &Candidate, run: &str) -> Result<Snapshot, CandidateError> {
    let observer = super::super::engine::Observer::connect(candidate)?;
    inspect_with(candidate, run, &observer)
}

/// Combined lease-free status and foreground owner check for `hack ps` and
/// `hack exec` readiness/identity checks. Runs the owner socket query
/// concurrently with container observation only when the committed receipt is
/// already ready or sleeping (never touching a warming owner), and preserves
/// `inspect`'s exact error precedence.
#[cfg(target_os = "macos")]
pub fn inspect_with_owner(
    candidate: &Candidate,
    run: &str,
) -> Result<StatusWithOwner, CandidateError> {
    inspect_with_owner_inner(
        candidate,
        run,
        || inspect(candidate, run),
        || foreground::request_status_bounded(candidate, run, OWNER_STATUS_TIMEOUT),
    )
}

#[cfg(any(target_os = "macos", test))]
fn inspect_with_owner_inner(
    candidate: &Candidate,
    run: &str,
    inspect_snapshot: impl FnOnce() -> Result<Snapshot, CandidateError>,
    owner_probe: impl Fn() -> Result<Value, CandidateError> + Sync,
) -> Result<StatusWithOwner, CandidateError> {
    let should_probe = precheck_should_probe_owner(candidate, run);
    let (snapshot_result, probed_owner) = if should_probe {
        std::thread::scope(|scope| {
            let owner_handle = scope.spawn(&owner_probe);
            // Keep container inspection on the calling thread so thread-local
            // engine fixtures and caller-thread assumptions hold unchanged.
            let snapshot_result = inspect_snapshot();
            let owner_outcome = match owner_handle.join() {
                Ok(Ok(value)) => OwnerStatusOutcome::Value { value },
                Ok(Err(_)) | Err(_) => OwnerStatusOutcome::Error,
            };
            (snapshot_result, Some(owner_outcome))
        })
    } else {
        (inspect_snapshot(), None)
    };
    let snapshot = snapshot_result?;
    let needs_owner =
        snapshot.receipt.relay_startup.is_some() && cross_checks_owner(&snapshot.receipt.phase);
    // Only return an owner probe that ran concurrently with `inspect_snapshot`.
    // If the graph transitioned into ready/sleeping after the pre-check, omit
    // `owner_status` so the CLI falls back to its own bounded `graph owner-status`
    // request rather than stacking another 15 s read inside `graph status`.
    let owner_status = if needs_owner { probed_owner } else { None };
    Ok(StatusWithOwner {
        snapshot,
        owner_status,
    })
}

fn inspect_with(
    candidate: &Candidate,
    run: &str,
    observer: &(impl Inspection + Sync),
) -> Result<Snapshot, CandidateError> {
    stable(&directory(candidate, run)?, || {
        observer.verify()?;
        let snapshot = inspect_using(candidate, observer, run)?;
        #[cfg(target_os = "macos")]
        let snapshot = {
            let mut snapshot = snapshot;
            if reports_startup_ports(&snapshot.receipt.phase) {
                snapshot.startup_observed_ports = super::super::publication::observed_run_ports(
                    candidate,
                    &snapshot.receipt.owner,
                    run,
                )
                .unwrap_or_default();
            }
            snapshot
        };
        observer.verify()?;
        if snapshot.journal_incomplete {
            return Err(changed());
        }
        Ok(snapshot)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_warming_graph_lists_the_ports_already_published() {
        for phase in ["preparing", "restoring", "started-observed"] {
            assert!(reports_startup_ports(phase), "{phase}");
        }
        for phase in ["ready-observed", "failed-retained", "stopped-data-retained"] {
            assert!(!reports_startup_ports(phase), "{phase}");
        }
    }

    struct Read<'a> {
        receipt: &'a Receipt,
        during: &'a (dyn Fn() + Sync),
    }
    impl Inspection for Read<'_> {
        fn incarnation(&self) -> &str {
            &self.receipt.owner
        }
        fn boot_id(&self) -> Result<&str, CandidateError> {
            Ok("fixture-boot")
        }
        fn verify(&self) -> Result<(), CandidateError> {
            Ok(())
        }
        fn get(&self, _: &str) -> Result<Value, CandidateError> {
            (self.during)();
            let resource = &self.receipt.resources["container:web"];
            Ok(
                json!({"Id":resource.id,"Name":resource.name,"Image":resource.image,
                "Config":{"Labels":expected_labels(self.receipt, resource)},
                "State":{"Status":"running","Running":true}}),
            )
        }
        fn probe_status(&self, _: &str) -> Result<Option<String>, CandidateError> {
            panic!("fixture has no probe")
        }
    }

    fn fixture() -> (super::super::tests::Fixture, Candidate, Receipt, PathBuf) {
        let fixture = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&fixture.0).unwrap();
        let receipt: Receipt = serde_json::from_value(json!({"version":1,"run":"a".repeat(32),"owner":"b".repeat(32),"namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"ready-observed","readiness":{"web":"started"},"resources":{"container:web":{"key":"web","kind":"container","name":format!("hkg-{}-container-0", "a".repeat(32)),"id":"e".repeat(64),"phase":"started","image":format!("sha256:{}", "f".repeat(64))}}})).unwrap();
        let root = directory(&candidate, &receipt.run).unwrap();
        state::private_directory(&root).unwrap();
        state::write(&root.join("state.json"), &receipt).unwrap();
        (fixture, candidate, receipt, root)
    }

    #[test]
    fn status_and_mutation_overlap_without_taking_each_others_lease() {
        let (_fixture, candidate, receipt, root) = fixture();
        let pool = candidate.state_root.join("run/smolvm");
        let before = fs::read(root.join("state.json")).unwrap();
        {
            let held = state::Lock::acquire(&pool).unwrap();
            let calls = AtomicUsize::new(0);
            let read = Read {
                receipt: &receipt,
                during: &|| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    // A second mutation still refuses while the first holds the lease.
                    assert!(
                        matches!(state::Lock::acquire(&pool), Err(e) if e.code == "provider_busy")
                    );
                },
            };
            let snapshot = inspect_with(&candidate, &receipt.run, &read).unwrap();
            assert_eq!(snapshot.observations["container:web"]["state"], "running");
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            drop(held);
            // A mutation arriving in the middle of a status GET can acquire immediately.
            let read = Read {
                receipt: &receipt,
                during: &|| {
                    let _start = state::Lock::acquire(&pool).unwrap();
                },
            };
            inspect_with(&candidate, &receipt.run, &read).unwrap();
        }
        assert_eq!(fs::read(root.join("state.json")).unwrap(), before);
    }

    #[test]
    fn status_reports_a_failure_after_started_without_the_lease() {
        let (_fixture, candidate, mut receipt, root) = fixture();
        let read = Read {
            receipt: &receipt,
            during: &|| {},
        };
        let json =
            serde_json::to_value(inspect_with(&candidate, &receipt.run, &read).unwrap()).unwrap();
        assert!(json.get("failed_after_started").is_none());
        receipt.set_phase("stopped-data-retained");
        state::write(&root.join("state.json"), &receipt).unwrap();
        state::write(
            &root.join(startup_failure::AFTER_STARTED),
            &startup_failure::AfterStarted {
                code: "graph_timeout".into(),
                service: Some("web".into()),
                services: vec!["web".into()],
                at: 1,
                reason: Some("not_ready".into()),
                exit_code: None,
                generation: startup_failure::attempt_generation(&receipt),
            },
        )
        .unwrap();
        let _held = state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap();
        let read = Read {
            receipt: &receipt,
            during: &|| {},
        };
        let json =
            serde_json::to_value(inspect_with(&candidate, &receipt.run, &read).unwrap()).unwrap();
        assert_eq!(
            json["failed_after_started"],
            json!({"code":"graph_timeout","service":"web","services":["web"],"at":1,
                "reason":"not_ready","generation":startup_failure::attempt_generation(&receipt)})
        );
        assert!(json["receipt"].get("failed_after_started").is_none());
        // Invalid content is not reported and never fails the read.
        fs::write(root.join(startup_failure::AFTER_STARTED), b"{").unwrap();
        let json =
            serde_json::to_value(inspect_with(&candidate, &receipt.run, &read).unwrap()).unwrap();
        assert!(json.get("failed_after_started").is_none());
        // Nor is a record another attempt left.
        fs::remove_file(root.join(startup_failure::AFTER_STARTED)).unwrap();
        let mut other = receipt.clone();
        for resource in other.resources.values_mut() {
            resource.id = None;
        }
        state::write(
            &root.join(startup_failure::AFTER_STARTED),
            &startup_failure::AfterStarted {
                code: "graph_timeout".into(),
                service: None,
                services: Vec::new(),
                at: 1,
                reason: Some("not_ready".into()),
                exit_code: None,
                generation: startup_failure::attempt_generation(&other),
            },
        )
        .unwrap();
        let json =
            serde_json::to_value(inspect_with(&candidate, &receipt.run, &read).unwrap()).unwrap();
        assert!(json.get("failed_after_started").is_none());
        // A record written during the observation is fenced like the journal.
        let read = Read {
            receipt: &receipt,
            during: &|| {
                state::write(
                    &root.join(startup_failure::AFTER_STARTED),
                    &startup_failure::AfterStarted {
                        code: "graph_timeout".into(),
                        service: None,
                        services: Vec::new(),
                        at: 2,
                        reason: Some("not_ready".into()),
                        exit_code: None,
                        generation: startup_failure::attempt_generation(&receipt),
                    },
                )
                .unwrap();
            },
        };
        assert_eq!(
            inspect_with(&candidate, &receipt.run, &read)
                .err()
                .unwrap()
                .code,
            "graph_status_changed"
        );
    }

    #[test]
    fn journal_change_during_status_never_returns_a_mixed_snapshot() {
        for mode in ["replace", "pending", "retained", "rewrite"] {
            let (_fixture, candidate, receipt, root) = fixture();
            if mode == "pending" {
                // A transient file leaves only a directory stamp. Make that
                // change visible even within one filesystem clock tick.
                fs::File::open(&root)
                    .unwrap()
                    .set_modified(std::time::UNIX_EPOCH)
                    .unwrap();
            }
            let read = Read {
                receipt: &receipt,
                during: &|| match mode {
                    "replace" => {
                        let mut changed = receipt.clone();
                        changed.phase = "cleanup-intent".into();
                        state::write(&root.join("state.json"), &changed).unwrap();
                    }
                    "pending" | "retained" => {
                        fs::write(root.join("state.pending"), b"intent").unwrap();
                        if mode == "pending" {
                            fs::remove_file(root.join("state.pending")).unwrap();
                        }
                    }
                    _ => {
                        fs::write(root.join("state.json"), b"interrupted").unwrap();
                    }
                },
            };
            assert_eq!(
                inspect_with(&candidate, &receipt.run, &read)
                    .err()
                    .unwrap_or_else(|| panic!("journal change went undetected for {mode}"))
                    .code,
                "graph_status_changed",
                "{mode}"
            );
        }
    }

    #[test]
    fn cross_checks_owner_only_on_ready_or_sleeping_phases() {
        for phase in ["ready-observed", "sleeping", "sleep-intent", "wake-intent"] {
            assert!(cross_checks_owner(phase), "{phase}");
        }
        for phase in [
            "preparing",
            "restoring",
            "started-observed",
            "failed-retained",
            "stopped-data-retained",
            "cleanup-intent",
        ] {
            assert!(!cross_checks_owner(phase), "{phase}");
        }
    }

    #[test]
    fn inspect_with_owner_never_contacts_warming_or_non_foreground_owner() {
        let (_fixture, candidate, mut receipt, root) = fixture();
        let read = Read {
            receipt: &receipt,
            during: &|| {},
        };
        let calls = AtomicUsize::new(0);
        // Non-foreground receipt (relay_startup == None) never contacts owner.
        let non_fg = inspect_with_owner_inner(
            &candidate,
            &receipt.run,
            || inspect_with(&candidate, &receipt.run, &read),
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(json!({"ok": true}))
            },
        )
        .unwrap();
        assert!(non_fg.owner_status.is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        // Foreground warming receipt (`started-observed`) must never contact owner.
        receipt.relay_startup = Some(startup::Startup {
            control_only: true,
            guest_root: None,
            control_root: PathBuf::from("/tmp/ctrl"),
            control_generation: None,
            artifact: "0".repeat(64),
            services: BTreeMap::new(),
        });
        receipt.set_phase(STARTED_OBSERVED);
        receipt.started_from = Some("preparing".into());
        state::write(&root.join("state.json"), &receipt).unwrap();
        let read = Read {
            receipt: &receipt,
            during: &|| {},
        };
        let warming = inspect_with_owner_inner(
            &candidate,
            &receipt.run,
            || inspect_with(&candidate, &receipt.run, &read),
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(json!({"ok": true}))
            },
        )
        .unwrap();
        assert!(warming.owner_status.is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn inspect_with_owner_returns_value_or_error_and_preserves_inspect_error_precedence() {
        let (_fixture, candidate, mut receipt, root) = fixture();
        receipt.relay_startup = Some(startup::Startup {
            control_only: true,
            guest_root: None,
            control_root: PathBuf::from("/tmp/ctrl"),
            control_generation: None,
            artifact: "0".repeat(64),
            services: BTreeMap::new(),
        });
        receipt.set_phase("ready-observed");
        state::write(&root.join("state.json"), &receipt).unwrap();

        let read = Read {
            receipt: &receipt,
            during: &|| {},
        };
        let calls = AtomicUsize::new(0);
        let ok = inspect_with_owner_inner(
            &candidate,
            &receipt.run,
            || inspect_with(&candidate, &receipt.run, &read),
            || {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(json!({"ok": true, "run": receipt.run, "foreground_alive": true}))
            },
        )
        .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let encoded = serde_json::to_value(&ok).unwrap();
        assert_eq!(encoded["receipt"]["phase"], "ready-observed");
        assert_eq!(encoded["owner_status"]["kind"], "value");
        assert_eq!(encoded["owner_status"]["value"]["foreground_alive"], true);

        // Owner failure encodes as Error without failing snapshot observation.
        let owner_err = inspect_with_owner_inner(
            &candidate,
            &receipt.run,
            || inspect_with(&candidate, &receipt.run, &read),
            || Err(error("owner_unavailable", "missing")),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&owner_err).unwrap()["owner_status"],
            json!({"kind": "error"})
        );

        // Snapshot error takes precedence even when owner probe succeeded.
        let changed_err = inspect_with_owner_inner(
            &candidate,
            &receipt.run,
            || Err(changed()),
            || Ok(json!({"ok": true})),
        )
        .err()
        .unwrap();
        assert_eq!(changed_err.code, "graph_status_changed");
    }
}
