//! Bounded, confirmation-only history for retired native graph attempts.
use super::*;
use crate::provider::native_environment;
use std::path::Path;

const LIMIT: usize = 256;

fn parent(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("run/native-graph-archive")
}

pub(super) fn directory(candidate: &Candidate, run: &str) -> Result<PathBuf, CandidateError> {
    if !hex(run, 32) {
        return Err(refused());
    }
    Ok(parent(candidate).join(run))
}

pub(super) fn inspection_directory(
    candidate: &Candidate,
    run: &str,
) -> Result<Option<(PathBuf, bool)>, CandidateError> {
    if !journal::absent(candidate, run)? {
        return Ok(Some((journal::directory(candidate, run)?, false)));
    }
    let archived = directory(candidate, run)?;
    Ok((!journal::directory_absent(candidate, &archived)?).then_some((archived, true)))
}

pub(super) fn load_inspection(
    candidate: &Candidate,
    run: &str,
    owner: &str,
    boot: &str,
) -> Result<(Receipt, PathBuf), CandidateError> {
    let (root, archived) = inspection_directory(candidate, run)?.ok_or_else(refused)?;
    let (receipt, root) = journal::load_at(candidate, run, Some(owner), root)?;
    // A removed run of an ended boot (recovered after `runtime down --force`, a crash or
    // a host reboot, HACK-2715) holds nothing; its inspection observes in this boot that
    // every resource it named is absent. Any other run of another boot is refused.
    if (receipt.boot != boot && receipt.phase != Phase::Removed)
        || (archived && !eligible(&receipt))
    {
        return Err(refused());
    }
    if archived {
        persistent_data::tool::require_idle(&root)?;
    }
    Ok((receipt, root))
}

/// A checkout can lose its run mapping without releasing the pool's data.
/// Use the same bounded, private inventory and journal validation as recovery.
pub(in crate::provider::graph) fn has_history(
    candidate: &Candidate,
    namespace: &str,
) -> Result<bool, CandidateError> {
    for (root, limit) in [
        (
            candidate.state_root.join("run/native-graphs"),
            storage_inventory::RUN_LIMIT,
        ),
        (parent(candidate), LIMIT),
    ] {
        if journal::directory_absent(candidate, &root)? {
            continue;
        }
        state::check_private_directory(&root)?;
        for run in storage_inventory::bounded_runs(&root, limit)? {
            let (receipt, _) = journal::load_at(candidate, &run, None, root.join(&run))?;
            if receipt.review.scope().namespace == namespace {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn eligible(receipt: &Receipt) -> bool {
    // Persistent confirmation reopens a verifier pinned to the active path.
    // Its journal also fences later data enrollment.
    receipt.phase == Phase::Removed && !receipt.persistent()
}

fn oldest(
    paths: impl IntoIterator<Item = PathBuf>,
    mut eligible: impl FnMut(&Path) -> Result<bool, CandidateError>,
) -> Result<Option<PathBuf>, CandidateError> {
    let mut first = None;
    for path in paths {
        if eligible(&path)? {
            let key = (
                fs::metadata(path.join("state.json"))
                    .and_then(|m| m.modified())
                    .map_err(state::io)?,
                path,
            );
            if first.as_ref().is_none_or(|prior| &key < prior) {
                first = Some(key);
            }
        }
    }
    Ok(first.map(|(_, path)| path))
}

fn sync(path: &Path) -> Result<(), CandidateError> {
    fs::File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(state::io)
}

/// Select before evaluating guest capacity so the full inventory gets its own
/// diagnostic. The caller retains the provider mutation lease through the move.
pub(super) fn select(
    candidate: &Candidate,
    owner: &str,
    runs: &[String],
) -> Result<PathBuf, CandidateError> {
    let active = candidate.state_root.join("run/native-graphs");
    let environment_runs = native_environment::retained_runs(candidate)?;
    oldest(runs.iter().map(|run| active.join(run)), |path| {
        let run = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(refused)?;
        let (receipt, root) = journal::load_owned(candidate, run, owner)?;
        persistent_data::tool::require_idle(&root)?;
        #[cfg(target_os = "macos")]
        if super::foreground::require_unpublished(candidate, run).is_err()
            || super::foreground::recovery::requires_active(&root)?
        {
            return Ok(false);
        }
        Ok(eligible(&receipt) && !environment_runs.contains(run))
    })?
    .ok_or_else(|| error(
        "native_graph_attempt_limit",
        "The native authored graph limit is 64 attempts. Active workloads, persistent storage, private environment records, or unfinished cleanup and recovery can keep attempts in the active inventory. Run hack doctor --native-cleanup inspect for cleanup guidance.",
    ))
}

/// How strongly a shared HTTPS lease still needs this run's journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum LeaseHold {
    /// No lease file names the run.
    None,
    /// Only leases of an archived or exited owner name it, and each has its
    /// own record: `complete` or `member` from an earlier boot's archive, or
    /// the release record of a retired owner's verified release. The runtime wrote that record
    /// after it proved the run from this journal; a native-format caller
    /// whose reply was lost takes the record as final and does not ask for
    /// the proof again, so the journal is no longer needed.
    Settled,
    /// The live owner keeps the lease, or the lease of an archived or exited
    /// owner has no record of its own yet. A release or an archive still has
    /// to prove the run from this journal: never evicted.
    Unsettled,
}

/// The hold shared HTTPS leases place on `run`'s journal in this home
/// (HACK-2908). A routed native-format run's lease is settled only against
/// this journal: the owner, and the archive of an earlier boot's owner, prove
/// the run `removed` from it. A release that was refused is retried later, so
/// the journal must outlive the lease; history pressure evicts another run.
///
/// The owner's files are read without its locks: an entry that cannot be read
/// as a lease names no run here. A lease file is written at acquire, for a run
/// the owner just saw ready; eviction needs the run removed, moved to the
/// history and then outlived by a full history of other runs, so a lease file
/// cannot appear for a journal chosen here.
fn https_lease_hold(candidate: &Candidate, run: &str) -> Result<LeaseHold, CandidateError> {
    let storage = candidate.checkout.join("native-https");
    let entries = |path: &Path| match fs::read_dir(path) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.path()).map_err(state::io))
            .collect::<Result<Vec<_>, _>>(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(state::io(error)),
    };
    let settled = |lease: &Value| {
        let (Some(generation), Some(id)) =
            (lease["ownerGeneration"].as_str(), lease["leaseId"].as_str())
        else {
            return false;
        };
        let record = |kind: &str| {
            storage
                .join(format!(
                    "previous-boot-shared-owner-{generation}-{id}.{kind}.json"
                ))
                .is_file()
        };
        // The archive that selected a lease writes `complete` and only then
        // retires its admission barrier; until then it may still be resumed,
        // and a resume proves the run from this journal again.
        // A retired owner's lease is settled by the release record a
        // native-format recovery writes after it verified the run.
        storage
            .join(format!("released-leases/{generation}/{id}.json"))
            .is_file()
            || record("member")
            || (record("complete")
                && fs::symlink_metadata(storage.join("shared-owner-admission.lock"))
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
    };
    // The strongest hold among the leases naming this run in one owner directory.
    let hold = |owner: &Path, archived: bool| -> Result<LeaseHold, CandidateError> {
        let mut strongest = LeaseHold::None;
        for path in entries(&owner.join("leases"))? {
            let lease = fs::metadata(&path)
                .ok()
                .filter(|metadata| metadata.is_file() && metadata.len() <= 65_536)
                .and_then(|_| fs::read(&path).ok())
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|lease| lease["run"] == run);
            if let Some(lease) = lease {
                strongest = strongest.max(if archived && settled(&lease) {
                    LeaseHold::Settled
                } else {
                    LeaseHold::Unsettled
                });
            }
        }
        Ok(strongest)
    };
    let mut strongest = hold(&storage.join("shared-owner"), false)?;
    // An owner that exited while serving is retired with its whole root kept
    // as evidence, lease files included; each lease is still verified per run.
    for generation in entries(&storage.join("released-leases"))? {
        strongest = strongest.max(hold(&generation.join("exited-owner"), true)?);
    }
    for owner in entries(&storage)? {
        let archived = owner
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("archived-previous-boot-shared-owner-"));
        if archived {
            strongest = strongest.max(hold(&owner, true)?);
        }
    }
    Ok(strongest)
}

/// Renames publish whole directories. An interrupted eviction can be finished
/// without touching another receipt.
pub(super) fn make_room(candidate: &Candidate, source: PathBuf) -> Result<(), CandidateError> {
    let active = candidate.state_root.join("run/native-graphs");

    let run = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(refused)?;
    let archived = parent(candidate);
    let target = directory(candidate, run)?;
    if !journal::directory_absent(candidate, &target)? {
        return Err(refused());
    }

    state::private_directory(&archived)?;
    let run_root = archived.parent().ok_or_else(refused)?;
    let expired = run_root.join(".native-graph-archive-expired");
    if !journal::directory_absent(candidate, &expired)? {
        state::check_private_directory(&expired)?;
        fs::remove_dir_all(&expired).map_err(state::io)?;
        sync(run_root)?;
    }
    let history = storage_inventory::bounded_runs(&archived, LIMIT)?;
    if history.len() == LIMIT {
        let victims = history.iter().map(|run| archived.join(run));
        let victim = oldest(victims, |path| {
            let run = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(refused)?;
            let (receipt, root) = journal::load_at(candidate, run, None, path.to_path_buf())?;
            persistent_data::tool::require_idle(&root)?;
            Ok(eligible(&receipt) && https_lease_hold(candidate, run)? != LeaseHold::Unsettled)
        })?
        .ok_or_else(refused)?;
        fs::rename(victim, &expired).map_err(state::io)?;
        sync(run_root)?;
        sync(&archived)?;
        fs::remove_dir_all(&expired).map_err(state::io)?;
    }
    fs::rename(&source, target).map_err(state::io)?;
    sync(&archived)?;
    sync(&active)?;
    sync(run_root)?;
    Ok(())
}

#[cfg(test)]
mod lease_tests {
    use super::*;

    fn held(candidate: &Candidate, run: &str) -> bool {
        https_lease_hold(candidate, run).unwrap() == LeaseHold::Unsettled
    }

    #[test]
    fn a_removed_run_is_kept_in_history_while_the_shared_https_owner_names_it_in_a_lease() {
        let checkout = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-native-history-lease-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&checkout).unwrap();
        let candidate = Candidate::discover(&checkout).unwrap();
        let run = "a".repeat(32);
        let other = "b".repeat(32);
        // No shared owner yet: nothing is outstanding.
        assert!(!held(&candidate, &run));
        let leases = checkout.join("native-https/shared-owner/leases");
        fs::create_dir_all(&leases).unwrap();
        assert!(!held(&candidate, &run));
        // A lease of another run, and an entry that is not a lease, name no run here.
        fs::write(
            leases.join("other.json"),
            serde_json::json!({"version":1,"run":other}).to_string(),
        )
        .unwrap();
        fs::write(leases.join("partial.json"), "{").unwrap();
        assert!(!held(&candidate, &run));
        // The run's own lease keeps its journal; releasing it frees the journal.
        let own = leases.join("own.json");
        fs::write(&own, serde_json::json!({"version":1,"run":run}).to_string()).unwrap();
        assert!(held(&candidate, &run));
        assert!(held(&candidate, &other));
        fs::remove_file(own).unwrap();
        assert!(!held(&candidate, &run));

        // An earlier boot's owner archived with this run's lease still keeps
        // the journal, until that lease has its own member or complete record.
        let generation = "c".repeat(32);
        let id = "d".repeat(32);
        let storage = checkout.join("native-https");
        let archived = storage
            .join(format!(
                "archived-previous-boot-shared-owner-{generation}-{}",
                "e".repeat(32)
            ))
            .join("leases");
        fs::create_dir_all(&archived).unwrap();
        fs::write(
            archived.join(format!("{id}.json")),
            serde_json::json!({"version":1,"ownerGeneration":generation,"leaseId":id,"run":run})
                .to_string(),
        )
        .unwrap();
        assert!(held(&candidate, &run));
        // The lease's own complete record settles it only once the archive's
        // admission barrier is gone.
        let complete = storage.join(format!(
            "previous-boot-shared-owner-{generation}-{id}.complete.json"
        ));
        let barrier = storage.join("shared-owner-admission.lock");
        fs::write(&complete, "{}").unwrap();
        fs::create_dir(&barrier).unwrap();
        assert!(held(&candidate, &run));
        fs::remove_dir(&barrier).unwrap();
        assert!(!held(&candidate, &run));
        fs::remove_file(&complete).unwrap();
        // An owner that exited while serving keeps its lease files as
        // evidence; the lease holds the journal until its release is recorded.
        let exited_run = "9".repeat(32);
        let exited_id = "8".repeat(32);
        let exited = storage.join(format!("released-leases/{generation}/exited-owner/leases"));
        fs::create_dir_all(&exited).unwrap();
        fs::write(
            exited.join(format!("{exited_id}.json")),
            serde_json::json!({"version":1,"ownerGeneration":generation,"leaseId":exited_id,"run":exited_run})
                .to_string(),
        )
        .unwrap();
        assert!(held(&candidate, &exited_run));
        fs::write(
            storage.join(format!("released-leases/{generation}/{exited_id}.json")),
            "{}",
        )
        .unwrap();
        assert!(!held(&candidate, &exited_run));
        // Another lease's record does not settle this one.
        fs::write(
            storage.join(format!(
                "previous-boot-shared-owner-{generation}-{}.complete.json",
                "e".repeat(32)
            )),
            "{}",
        )
        .unwrap();
        assert!(held(&candidate, &run));
        let member = storage.join(format!(
            "previous-boot-shared-owner-{generation}-{id}.member.json"
        ));
        // Its own record settles it: the journal is then kept only while an
        // unheld journal can go instead.
        assert_eq!(
            https_lease_hold(&candidate, &run).unwrap(),
            LeaseHold::Unsettled
        );
        fs::write(&member, "{}").unwrap();
        assert_eq!(
            https_lease_hold(&candidate, &run).unwrap(),
            LeaseHold::Settled
        );
        assert_eq!(
            https_lease_hold(&candidate, &"f".repeat(32)).unwrap(),
            LeaseHold::None
        );
        fs::remove_dir_all(&checkout).unwrap();
    }
}
