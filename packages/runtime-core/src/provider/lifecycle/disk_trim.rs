//! Returns freed guest storage to the host at known safe points.
//!
//! Hack's own removals (volumes, containers, images) free blocks inside the guest's ext4
//! `/storage`, but the host's `storage.raw` keeps them until the guest discards them.
//! `disk-trim.json`, beside the pool's owner record, keeps the lowest free space seen since
//! the last trim. When free space has grown by [`TRIM_MIN_BYTES`] or more over that mark,
//! one [`trim`](Storage::trim) runs:
//!
//! - as a cleanup connection that removed something closes (`OwnedGuest::drop`), after its
//!   receipts are committed and still under its operation lease. A connection that starts
//!   work only records the mark, so a start never waits for a trim;
//! - in `runtime down`, before the guest's engine is quiesced.
//!
//! The low mark, not the free space right after the last trim, is what growth is measured
//! from: a volume written and removed since then would otherwise show no growth. Space that
//! something else frees between two observations can be missed; the next trim returns it,
//! because `fstrim` covers all free space.
//!
//! This is maintenance only. Every failure is kept in the record and swallowed, so it never
//! changes the outcome of a removal or a stop. A failed trim is not retried by later
//! removals in the same boot, only by the stop, so a guest that cannot trim costs at most
//! one [`TRIM_BUDGET`] per boot and one per stop. Nothing here runs on a timer: periodic
//! trim stays off (`SMOLVM_DISK_TRIM=0`).
use super::{
    super::image_build::{STORAGE_AVAILABLE_SCRIPT, parse_storage_available},
    guest_memory_peak::replace_record,
    state::{self, Owner},
};
use crate::CandidateError;
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Free-space growth that is worth one trim.
pub(in crate::provider) const TRIM_MIN_BYTES: u64 = 256 * 1024 * 1024;
/// Upper bound on one trim, connect and reply included.
const TRIM_BUDGET: Duration = Duration::from_secs(30);
/// Upper bound on one free-space reading, connect and reply included.
const MEASURE_BUDGET: Duration = Duration::from_secs(2);
/// ext4 counts a removed file's blocks as free at once but discards them only after the
/// journal commits, so a trim right after a removal must `sync` first.
const TRIM_SCRIPT: &str = "sync\nfstrim /storage";
const FILE: &str = "disk-trim.json";
const VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 4096;

/// Whether deleting this engine API path can free guest storage.
pub(in crate::provider) fn frees_storage(path: &str) -> bool {
    ["/containers/", "/volumes/", "/images/"]
        .iter()
        .any(|collection| path.contains(collection))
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
    /// own deadline.
    pub(super) fn before_removal(&self, limit: Option<Instant>) {
        let deadline = Instant::now() + MEASURE_BUDGET;
        if let Some(free) = self.free(limit.map_or(deadline, |limit| limit.min(deadline))) {
            self.observe(free);
        }
    }

    /// Trim after a removal if enough space was freed, unless a trim already failed in
    /// this boot.
    pub(super) fn after_removal(&self) {
        self.trim_if_grown(false);
    }

    /// Trim before the pool stops if enough space was freed.
    pub(super) fn before_stop(&self) {
        self.trim_if_grown(true);
    }

    fn trim_if_grown(&self, retry_failed: bool) {
        let Some(free) = self.free(Instant::now() + MEASURE_BUDGET) else {
            return;
        };
        let record = self.observe(free);
        let failed = record
            .last_attempt
            .is_some_and(|last| last.boot_id == self.boot_id && last.error.is_some());
        if free - record.low_free_bytes >= TRIM_MIN_BYTES && (retry_failed || !failed) {
            // The attempt, failed or not, is in the record.
            let _ = self.trim();
        }
    }

    /// Discard all free guest storage once and record the attempt. A success moves the mark
    /// to the free space that was just trimmed; a failure leaves it.
    pub(super) fn trim(&self) -> Result<(), CandidateError> {
        let started = Instant::now();
        let result = (self.exec)(TRIM_SCRIPT, started + TRIM_BUDGET).map(drop);
        let milliseconds = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let free = self.free(Instant::now() + MEASURE_BUDGET);
        let low = match (&result, self.load()) {
            (Err(_), Some(record)) => Some(record.low_free_bytes),
            _ => free,
        };
        if let Some(low_free_bytes) = low {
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
        result
    }

    fn free(&self, deadline: Instant) -> Option<u64> {
        parse_storage_available(&(self.exec)(STORAGE_AVAILABLE_SCRIPT, deadline).ok()?).ok()
    }

    /// The record with its mark no higher than `free`, saved when that changed it. A pool
    /// without a record starts at `free`: there is no growth to show yet.
    fn observe(&self, free: u64) -> Record {
        let known = self.load();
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
        record
    }

    fn load(&self) -> Option<Record> {
        state::read_bounded::<Record>(&self.root.join(FILE), MAX_RECORD_BYTES)
            .ok()
            .filter(|record| record.version == VERSION && record.owner == self.owner)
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

        /// One removal by a cleanup connection that frees `bytes`.
        fn remove(&self, bytes: u64) {
            self.with("pool", |storage| {
                storage.before_removal(None);
                self.free.set(self.free.get() + bytes);
                storage.after_removal();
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
                error = storage.load().unwrap().last_attempt.unwrap().error;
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
        storage.after_removal();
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
            assert!(frees_storage(path));
        }
        assert!(!frees_storage("/v1.53/networks/a"));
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
