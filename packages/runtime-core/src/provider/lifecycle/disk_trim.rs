//! Returns freed guest storage to the host at known safe points.
//!
//! Hack's own removals (volumes, containers, images) free blocks inside the guest's ext4
//! `/storage`, but the host's `storage.raw` keeps them until the guest discards them.
//! `disk-trim.json`, beside the pool's owner record, keeps the lowest free space seen since
//! the last trim. When free space has grown by [`TRIM_MIN_BYTES`] or more over that mark,
//! one trim runs:
//!
//! - after a cleanup connection that removed something. The connection only schedules it
//!   (`OwnedGuest::drop`): its caller may still owe a client a reply, and other projects may
//!   be waiting for its lease. A detached worker trims [`SETTLE`] later under a lease of its
//!   own, which it takes only when free. A connection that starts work never schedules one;
//! - in `runtime down`, right before the guest stops, under the stop's own lease.
//!
//! The low mark, not the free space right after the last trim, is what growth is measured
//! from: a volume written and removed since then would otherwise show no growth. Space that
//! something else frees between two observations can be missed; the next trim returns it,
//! because `fstrim` covers all free space.
//!
//! This is maintenance only. Every failure is kept in the record and swallowed, so it never
//! changes the outcome of a removal or a stop. A failed trim is not scheduled again in the
//! same boot; only the stop retries it. Nothing here runs periodically: automatic disk trim
//! stays off (`SMOLVM_DISK_TRIM=0`).
use super::{
    super::{
        engine::Engine,
        image_build::{STORAGE_AVAILABLE_SCRIPT, parse_storage_available},
    },
    guest_memory_peak::replace_record,
    memory_return::try_acquire_worker_lock,
    root,
    state::{self, Owner},
};
use crate::{Candidate, CandidateError};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Free-space growth that is worth one trim.
pub(in crate::provider) const TRIM_MIN_BYTES: u64 = 256 * 1024 * 1024;
/// Upper bound on one trim, with the free-space reading before it, connect and reply
/// included. The worker's whole lease hold stays within what lease waits already allow for
/// another project's stop.
const TRIM_BUDGET: Duration = Duration::from_secs(30);
/// Upper bound on one free-space reading, connect and reply included.
const MEASURE_BUDGET: Duration = Duration::from_secs(2);
/// ext4 counts a removed file's blocks as free at once but discards them only after the
/// journal commits, so a trim right after a removal must `sync` first.
const TRIM_SCRIPT: &str = "sync\nfstrim /storage";
/// How long the worker waits before it trims: past the rest of the command that removed
/// something, and past the 15-second memory return that a last project's stop schedules.
const SETTLE: Duration = Duration::from_secs(20);
/// Tries, one second apart, for a lease that another operation holds. After that the next
/// cleanup or the stop trims.
const LEASE_TRIES: u32 = 10;
/// The hidden argument that starts [`run_disk_trim_worker`].
#[cfg(not(test))]
const WORKER: &str = "--internal-disk-trim-worker";
const WORKER_LOCK_FILE: &str = "disk-trim-worker.lock";
const FILE: &str = "disk-trim.json";
const VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 4096;

/// Whether this engine request can free guest storage.
pub(in crate::provider) fn frees_storage(method: &Method, path: &str) -> bool {
    match *method {
        Method::DELETE => ["/containers/", "/volumes/", "/images/"]
            .iter()
            .any(|collection| path.contains(collection)),
        Method::POST => path.contains("/build/prune"),
        _ => false,
    }
}

/// Start the detached worker that trims once the caller's lease is long released.
pub(super) fn schedule(candidate: &Candidate) {
    #[cfg(not(test))]
    super::memory_return::spawn_worker(candidate, WORKER);
    #[cfg(test)]
    super::super::engine::fixture::trim_scheduled(candidate);
}

/// Entry point for `--internal-disk-trim-worker <candidate-root>`. One worker runs per
/// home; a pool that stopped meanwhile has already been trimmed by its stop.
pub fn run_disk_trim_worker(candidate: &Candidate) {
    let Some(_worker) = try_acquire_worker_lock(&root(candidate), WORKER_LOCK_FILE) else {
        return;
    };
    std::thread::sleep(SETTLE);
    for _ in 0..LEASE_TRIES {
        match trim_scheduled(candidate) {
            Err(error) if error.code == "provider_busy" => {
                std::thread::sleep(Duration::from_secs(1));
            }
            _ => return,
        }
    }
}

/// Trim once if it is still due, under a lease taken without waiting.
pub(in crate::provider) fn trim_scheduled(candidate: &Candidate) -> Result<(), CandidateError> {
    let engine = Engine::connect_cleanup(candidate)?;
    engine
        .guest()
        .with_storage(|storage| storage.trim_if_due(false));
    Ok(())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    /// The pool incarnation the mark belongs to; another pool's record is ignored.
    owner: String,
    low_free_bytes: u64,
    last_attempt: Option<Attempt>,
}

/// The latest trim, kept as its log.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    boot_id: String,
    milliseconds: u64,
    /// The error code of a failed or timed-out trim.
    error: Option<String>,
}

/// One pool's guest storage. The caller holds the pool's operation lease for its lifetime;
/// `exec` runs a script in the owned guest until a deadline.
pub(super) struct Storage<'a> {
    root: &'a Path,
    owner: &'a str,
    boot_id: &'a str,
    exec: &'a dyn Fn(&str, Instant) -> Result<String, CandidateError>,
}

impl<'a> Storage<'a> {
    /// `None` unless the pool is running with a known guest boot.
    pub(super) fn of(
        root: &'a Path,
        owner: &'a Owner,
        exec: &'a dyn Fn(&str, Instant) -> Result<String, CandidateError>,
    ) -> Option<Self> {
        (owner.phase == "running").then_some(())?;
        Some(Self {
            root,
            owner: &owner.token,
            boot_id: owner.guest_boot_id.as_deref()?,
            exec,
        })
    }

    /// Lower the mark to the current free space, before a removal. `limit` is the caller's
    /// own deadline; one too near to spare a reading skips it.
    pub(super) fn before_removal(&self, limit: Option<Instant>) {
        let now = Instant::now();
        if limit.is_some_and(|limit| limit < now + 2 * MEASURE_BUDGET) {
            return;
        }
        if let Some(free) = self.free(now + MEASURE_BUDGET) {
            self.observe(free);
        }
    }

    /// Whether a removal should schedule a trim: enough space was freed, and no trim has
    /// failed in this boot.
    pub(super) fn trim_is_due(&self) -> bool {
        self.due(false, Instant::now() + MEASURE_BUDGET).is_some()
    }

    /// Trim before the pool stops if enough space was freed.
    pub(super) fn before_stop(&self) {
        self.trim_if_due(true);
    }

    /// Trim once if enough space was freed. The attempt, failed or not, is in the record.
    pub(super) fn trim_if_due(&self, retry_failed: bool) {
        let deadline = Instant::now() + TRIM_BUDGET;
        if let Some(free) = self.due(retry_failed, Instant::now() + MEASURE_BUDGET) {
            let _ = self.trim(Some(free), deadline);
        }
    }

    /// Trim once whatever was freed: the caller has measured that itself.
    pub(super) fn trim_now(&self) -> Result<(), CandidateError> {
        let deadline = Instant::now() + TRIM_BUDGET;
        self.trim(self.free(Instant::now() + MEASURE_BUDGET), deadline)
    }

    /// The current free space, when it has grown enough for a trim.
    fn due(&self, retry_failed: bool, deadline: Instant) -> Option<u64> {
        let free = self.free(deadline)?;
        let record = self.observe(free)?;
        let failed = record
            .last_attempt
            .is_some_and(|last| last.boot_id == self.boot_id && last.error.is_some());
        let grown = free.saturating_sub(record.low_free_bytes) >= TRIM_MIN_BYTES;
        (grown && (retry_failed || !failed)).then_some(free)
    }

    /// Discard all free guest storage once and record the attempt. A success moves the mark
    /// to `free`, the space just trimmed; a failure leaves it.
    fn trim(&self, free: Option<u64>, deadline: Instant) -> Result<(), CandidateError> {
        let started = Instant::now();
        let result = (self.exec)(TRIM_SCRIPT, deadline).map(drop);
        let milliseconds = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Ok(known) = self.load() {
            let low = known.map(|record| record.low_free_bytes);
            let mark = if result.is_ok() {
                free.or(low)
            } else {
                low.or(free)
            };
            if let Some(low_free_bytes) = mark {
                self.save(&Record {
                    version: VERSION,
                    owner: self.owner.to_owned(),
                    low_free_bytes,
                    last_attempt: Some(Attempt {
                        boot_id: self.boot_id.to_owned(),
                        milliseconds,
                        error: result.as_ref().err().map(|error| error.code.to_owned()),
                    }),
                });
            }
        }
        result
    }

    fn free(&self, deadline: Instant) -> Option<u64> {
        parse_storage_available(&(self.exec)(STORAGE_AVAILABLE_SCRIPT, deadline).ok()?).ok()
    }

    /// The record with its mark no higher than `free`, saved when that changed it. A pool
    /// without a record starts at `free`: there is no growth to show yet. `None` when the
    /// record is unsafe to use.
    fn observe(&self, free: u64) -> Option<Record> {
        let known = self.load().ok()?;
        let mut record = known.clone().unwrap_or_else(|| Record {
            version: VERSION,
            owner: self.owner.to_owned(),
            low_free_bytes: free,
            last_attempt: None,
        });
        record.low_free_bytes = record.low_free_bytes.min(free);
        if known.as_ref() != Some(&record) {
            self.save(&record);
        }
        Some(record)
    }

    /// This pool's record. An absent, undecodable or other pool's record is `None` and may
    /// be replaced. A symlink, a file with another link or one that is not private to this
    /// user is an error, and is left in place.
    fn load(&self) -> Result<Option<Record>, CandidateError> {
        let path = self.root.join(FILE);
        if let Err(error) = std::fs::symlink_metadata(&path) {
            return if error.kind() == std::io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(state::io(error))
            };
        }
        match state::read_bounded::<Record>(&path, MAX_RECORD_BYTES) {
            Ok(record) => {
                Ok((record.version == VERSION && record.owner == self.owner).then_some(record))
            }
            Err(error) if error.code == "invalid_receipt" => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn save(&self, record: &Record) {
        let _ = replace_record(self.root, FILE, record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const MIB: u64 = 1024 * 1024;

    /// A guest whose free space the test sets, with the budget each trim was given.
    struct Guest {
        root: std::path::PathBuf,
        free: Cell<u64>,
        trims: RefCell<Vec<Duration>>,
        trim_error: Cell<Option<&'static str>>,
        boot: Cell<&'static str>,
    }

    impl Guest {
        fn new(free: u64) -> Self {
            let tmp = std::env::temp_dir().canonicalize().unwrap();
            let root = crate::test_root::private_test_root(&tmp, "hack-disk-trim");
            Self {
                root,
                free: Cell::new(free),
                trims: RefCell::default(),
                trim_error: Cell::new(None),
                boot: Cell::new("boot-1"),
            }
        }

        fn with(&self, owner: &str, act: impl FnOnce(&Storage<'_>)) {
            let exec = |script: &str, deadline: Instant| {
                if script == STORAGE_AVAILABLE_SCRIPT {
                    return Ok(format!("{}\n", self.free.get() / 1024));
                }
                assert_eq!(script, TRIM_SCRIPT);
                self.trims
                    .borrow_mut()
                    .push(deadline.saturating_duration_since(Instant::now()));
                self.trim_error.get().map_or(Ok(String::new()), |code| {
                    Err(CandidateError::new(code, "Trim did not finish."))
                })
            };
            act(&Storage {
                root: &self.root,
                owner,
                boot_id: self.boot.get(),
                exec: &exec,
            });
        }

        /// One removal by a cleanup connection that frees `bytes`, and its worker if due.
        fn remove(&self, bytes: u64) {
            self.with("pool", |storage| {
                storage.before_removal(None);
                self.free.set(self.free.get() + bytes);
                if storage.trim_is_due() {
                    storage.trim_if_due(false);
                }
            });
        }

        fn stop(&self) {
            self.with("pool", |storage| storage.before_stop());
        }

        fn trims(&self) -> usize {
            self.trims.borrow().len()
        }

        fn last_error(&self) -> Option<String> {
            let mut error = None;
            self.with("pool", |storage| {
                error = storage.load().unwrap().unwrap().last_attempt.unwrap().error;
            });
            error
        }
    }

    impl Drop for Guest {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_removal_trims_once_when_it_frees_the_threshold() {
        let guest = Guest::new(1024 * MIB);
        guest.remove(256 * MIB);
        assert_eq!(guest.trims(), 1);
        let budget = guest.trims.borrow()[0];
        assert!(budget <= TRIM_BUDGET && budget > TRIM_BUDGET - Duration::from_secs(5));
        assert_eq!(TRIM_BUDGET, Duration::from_secs(30));
        // The space is trimmed: neither the stop nor a small removal trims it again.
        guest.stop();
        guest.remove(MIB);
        assert_eq!(guest.trims(), 1);
    }

    #[test]
    fn smaller_removals_trim_only_once_they_add_up() {
        let guest = Guest::new(1024 * MIB);
        guest.remove(256 * MIB - 1024);
        guest.stop();
        assert_eq!(guest.trims(), 0);
        guest.remove(1024);
        assert_eq!(guest.trims(), 1);
    }

    #[test]
    fn space_written_and_removed_since_the_last_trim_counts_as_growth() {
        let guest = Guest::new(4096 * MIB);
        guest.remove(512 * MIB);
        // Back to exactly the free space of the last trim, by way of a 1 GiB volume.
        guest.free.set(guest.free.get() - 1024 * MIB);
        guest.remove(1024 * MIB);
        assert_eq!(guest.trims(), 2);
    }

    #[test]
    fn a_stop_trims_growth_that_a_start_only_recorded() {
        let guest = Guest::new(1024 * MIB);
        guest.with("pool", |storage| storage.before_removal(None));
        guest.free.set(1280 * MIB);
        assert_eq!(guest.trims(), 0);
        guest.stop();
        assert_eq!(guest.trims(), 1);
    }

    #[test]
    fn a_failed_trim_is_recorded_and_retried_only_by_the_stop_or_a_new_boot() {
        let guest = Guest::new(1024 * MIB);
        guest.trim_error.set(Some("agent_protocol_uncertain"));
        guest.remove(256 * MIB);
        guest.remove(256 * MIB);
        assert_eq!(guest.trims(), 1);
        assert_eq!(
            guest.last_error().as_deref(),
            Some("agent_protocol_uncertain")
        );
        guest.stop();
        assert_eq!(guest.trims(), 2);
        guest.boot.set("boot-2");
        guest.trim_error.set(None);
        guest.remove(MIB);
        assert_eq!(guest.trims(), 3);
        assert_eq!(guest.last_error(), None);
    }

    #[test]
    fn a_missing_foreign_or_malformed_record_shows_no_growth() {
        let guest = Guest::new(1024 * MIB);
        guest.stop();
        assert_eq!(guest.trims(), 0);
        guest.free.set(4096 * MIB);
        guest.with("other-pool", |storage| storage.before_stop());
        assert_eq!(guest.trims(), 0);
        std::fs::write(guest.root.join(FILE), "{").unwrap();
        guest.stop();
        assert_eq!(guest.trims(), 0);
    }

    #[test]
    fn an_unreadable_guest_is_never_trimmed() {
        let guest = Guest::new(1024 * MIB);
        let exec = |_: &str, _: Instant| Err(CandidateError::new("agent_protocol_uncertain", "x"));
        let storage = Storage {
            root: &guest.root,
            owner: "pool",
            boot_id: "boot-1",
            exec: &exec,
        };
        storage.before_removal(None);
        assert!(!storage.trim_is_due());
        storage.before_stop();
        assert!(!guest.root.join(FILE).exists());
    }

    #[test]
    fn only_storage_bearing_deletions_count() {
        for path in [
            "/v1.53/containers/a?v=true",
            "/v1.53/volumes/a",
            "/v1.53/images/a?force=false&noprune=true",
        ] {
            assert!(frees_storage(&Method::DELETE, path));
            assert!(!frees_storage(&Method::GET, path));
        }
        assert!(!frees_storage(&Method::DELETE, "/v1.53/networks/a"));
        assert!(frees_storage(
            &Method::POST,
            "/v1.53/build/prune?max-used-space=1"
        ));
    }

    #[test]
    fn a_record_that_is_not_ours_is_left_in_place_and_nothing_is_trimmed() {
        let guest = Guest::new(1024 * MIB);
        let target = guest.root.join("target");
        std::fs::write(&target, "{").unwrap();
        let record = guest.root.join(FILE);
        for hard in [false, true] {
            if hard {
                std::fs::hard_link(&target, &record).unwrap();
            } else {
                std::os::unix::fs::symlink(&target, &record).unwrap();
            }
            guest.remove(512 * MIB);
            guest.stop();
            assert_eq!(guest.trims(), 0);
            assert_eq!(std::fs::read(&record).unwrap(), b"{");
            assert_eq!(
                std::fs::symlink_metadata(&record).unwrap().is_symlink(),
                !hard
            );
            std::fs::remove_file(&record).unwrap();
        }
    }

    #[test]
    fn a_reading_is_skipped_when_the_removal_has_no_time_to_spare() {
        let guest = Guest::new(1024 * MIB);
        guest.with("pool", |storage| {
            storage.before_removal(Some(Instant::now() + MEASURE_BUDGET));
            assert_eq!(storage.load().unwrap(), None);
            storage.before_removal(Some(Instant::now() + 10 * MEASURE_BUDGET));
            assert!(storage.load().unwrap().is_some());
        });
    }

    /// `down` cannot run here without a provider, so this holds its order: a refused idle
    /// stop has changed nothing, and the trim runs while the guest is still up.
    #[test]
    fn down_trims_after_the_last_idle_check_and_before_the_guest_stops() {
        let source = include_str!("../lifecycle.rs");
        let body = &source[source.find("\nfn down_observed(").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let trim = body.find("storage.before_stop()").unwrap();
        assert!(body.rfind("idle()?").unwrap() < trim);
        assert!(trim < body.find("guest_stop(candidate").unwrap());
    }

    /// The provider answers a guest discard by punching holes and keeping the file length
    /// (pinned libkrun `vendor/imago/src/file.rs`, `discard_to_zero`). The disk identity a
    /// stop and every lease check then still matches, while the host gets the blocks back.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_punched_disk_keeps_its_length_and_identity() {
        use std::os::{
            fd::AsRawFd,
            unix::fs::{FileExt, MetadataExt},
        };
        let guest = Guest::new(0);
        let path = guest.root.join("storage.raw");
        let disk = std::fs::File::create(&path).unwrap();
        disk.write_all_at(&vec![7; 8 * MIB as usize], 0).unwrap();
        disk.write_all_at(&[0x53, 0xef], 1024 + 56).unwrap();
        disk.sync_all().unwrap();
        let identity = super::super::identity::disk(&path).unwrap();
        let before = disk.metadata().unwrap();
        // The tail is included: a discard that shortened the file would show here.
        // SAFETY: the descriptor stays open for the call and the range is in the file.
        let punched = unsafe {
            libc::fallocate(
                disk.as_raw_fd(),
                libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                4 * MIB as libc::off_t,
                4 * MIB as libc::off_t,
            )
        };
        if punched != 0 {
            let error = std::io::Error::last_os_error();
            assert_eq!(error.raw_os_error(), Some(libc::EOPNOTSUPP), "{error}");
            return;
        }
        disk.sync_all().unwrap();
        let after = disk.metadata().unwrap();
        assert_eq!(after.len(), before.len());
        assert!(after.blocks() < before.blocks());
        assert_eq!(super::super::identity::disk(&path).unwrap(), identity);
    }
}
