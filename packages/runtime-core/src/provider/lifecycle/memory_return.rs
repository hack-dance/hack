//! Host-side lease-fenced debounced memory return after a project stops (HACK-2913 / PR #1378).
//!
//! When a cleanup connection (`hack down`) transitions the shared pool from having live
//! graph runs to idle, `OwnedGuest::drop` records a pending `scheduled` reclaim request beside
//! the pool's owner record (`memory-return.json`) with a 15-second deadline and launches a
//! detached `--internal-memory-return-worker` child in a session of its own (HACK-3452).
//!
//! Safety properties:
//! - **Effect-boundary fencing**: after the 15-second debounce expires, the worker acquires
//!   the pool's host mutation lease (`operation.lock`) non-blockingly and rechecks live idle
//!   admission (`pool_users::require_idle` + `image_build::require_no_active_build`) while
//!   holding the lease. If another project started (even an I/O-bound or 0%-CPU service), or a
//!   build/recovery/exec session is active, or the provider lease is busy, reclaim never
//!   touches the guest.
//! - **Boot-bound dispatch fence**: BEFORE sending the guest reclaim RPC, the worker durably
//!   transitions `memory-return.json` to `phase = "dispatched"` (atomic write + file fsync +
//!   parent directory fsync) bound to `(owner_token, guest_boot_id)`. The record is cleared
//!   after the guest returns the affirmative `memory-return-reclaimed-v1` marker proving
//!   `sync` and at least one writable kernel reclaim knob succeeded, after a proven terminal
//!   no-op/failure (`status == "completed"` with a normal non-zero exit code such as exit 2 on
//!   `sync` failure, exit 4 when neither kernel knob is writable, or exit 86 on identity
//!   mismatch), after a proven pre-send socket/connect failure where no bytes were sent, or
//!   after the VM boot ends (`finish_stopped`, `down_observed` on a stopped pool, or a fresh
//!   boot). If the guest request times out, disconnects after send, returns a non-affirmative
//!   reply or signal/non-completed status, or the host worker dies while kernel-blocked reclaim
//!   is still active in the guest, same-boot admission fails closed (`memory_return_uncertain`)
//!   until the boot ends.
//! - **Observation-safe cancellation**: read-only and cleanup connections (`enforce_budget ==
//!   false`, including `hack down`'s final `graph inspect`) leave a `scheduled` request intact;
//!   work-admitting connections (`OwnedGuest::connect`, `running_start::resume`, `start_pool`
//!   reattach) check the dispatch fence and cancel `scheduled` requests under the provider
//!   lease.
//! - **Deadline extension on re-trigger**: a second live-to-idle transition during the grace
//!   window overwrites a `scheduled` `memory-return.json` with a bumped generation and fresh
//!   `now + 15 s` deadline; it never overwrites a `dispatched` fence or corrupt record.
//! - **Zero guest PID signalling**: `guest-memory-return.sh` stays a pure foreground-sleep
//!   passive daemon; immediate post-down reclaim runs directly through the pinned guest agent
//!   and therefore works immediately on already-running guests without requiring a fresh boot.

use super::super::{
    agent, image_build,
    state::{self, Owner},
};
use super::{pool_users, root, socket, verify_live};
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The hidden argument that starts [`run_memory_return_worker`].
#[cfg(not(test))]
const WORKER: &str = "--internal-memory-return-worker";
const REQUEST_FILE: &str = "memory-return.json";
const LAST_OUTCOME_FILE: &str = "last-memory-return.json";
const WORKER_LOCK_FILE: &str = "memory-return-worker.lock";
const REQUEST_VERSION: u32 = 1;
const MAX_REQUEST_BYTES: u64 = 4096;
const MAX_IDENTITY_LEN: usize = 256;
const RECLAIM_CONFIRMED_MARKER: &str = "memory-return-reclaimed-v1";
const UNCERTAIN_CODE: &str = "memory_return_uncertain";

/// Debounce window before post-down guest cache drop and compaction (15 seconds).
const DELAY_MS: u64 = 15_000;

/// Opt-in experiment switch for one-shot single-project post-start page-cache release.
///
/// Default is OFF: without this flag, managed pools reclaim guest caches only at proven
/// zero-live-run boundaries (post-import, post-build, and debounced post-down).
const POST_START_RECLAIM_ENV: &str = "HACK_NATIVE_POST_START_RECLAIM";

/// Quiet settle window before the opt-in single-project post-start page-cache trim (20 seconds).
const POST_START_DELAY_MS: u64 = 20_000;

/// Minimum guest `Cached + Buffers` KiB (128 MiB) required before the opt-in post-start
/// page-cache trim dispatches.
const POST_START_MIN_CACHE_KIB: u64 = 128 * 1024;

/// Hard budget for the guest reclaim exec while holding the host provider lease.
const RECLAIM_EXEC_BUDGET: Duration = Duration::from_secs(3);

/// Bounded budget for synchronous cold-phase clean page-cache release (no `sync(2)`).
const COLD_PHASE_EXEC_BUDGET: Duration = Duration::from_secs(8);

/// Bounded budget for read-only guest `MemoryStats` telemetry before post-start dispatch.
const STATS_PROBE_BUDGET: Duration = Duration::from_secs(1);

/// Wake cadence while waiting out the 15-second grace window so cancellation exits promptly.
const WORKER_POLL_SLICE: Duration = Duration::from_millis(500);

/// Bound the reclaim loop separately from the subsequent idle wait.
const MAX_WORKER_LIFE: Duration = Duration::from_secs(600);
const IDLE_STOP_DELAY: Duration = Duration::from_secs(15 * 60);
const IDLE_STOP_FILE: &str = "idle-stop.pending";

/// Maximum busy-lease deferrals once a request is due before yielding to the passive daemon.
const MAX_BUSY_DEFERRALS: usize = 10;

/// Guest reclaim command executed under the host provider lease once idle admission is re-verified.
///
/// Checks owner token and guest boot identity first (exiting with [`agent::GUEST_IDENTITY_REFUSED`]
/// = 86 on mismatch), requires `sync` to exist and succeed (exit 2), writes `3` (clean page cache
/// plus reclaimable slab/dentry/inode caches) to `/proc/sys/vm/drop_caches` and/or `1` to
/// `/proc/sys/vm/compact_memory`, and emits [`RECLAIM_CONFIRMED_MARKER`] ONLY after at least one
/// kernel reclaim write succeeded (otherwise exits 4).
pub(super) const RECLAIM_SCRIPT: &str = r#"
set -eu
owner_file=/storage/.hack-local-owner
boot_file=/proc/sys/kernel/random/boot_id
drop_caches_file=/proc/sys/vm/drop_caches
compact_file=/proc/sys/vm/compact_memory
test -r "$owner_file" && test "$(cat "$owner_file" 2>/dev/null)" = "${1-}" || exit 86
test -r "$boot_file" && test "$(cat "$boot_file" 2>/dev/null)" = "${2-}" || exit 86
command -v sync >/dev/null 2>&1 || exit 2
sync || exit 2
applied=0
if test -w "$drop_caches_file"; then
  printf '3\n' > "$drop_caches_file"
  applied=1
fi
if test -w "$compact_file"; then
  printf '1\n' > "$compact_file"
  applied=1
fi
test "$applied" -eq 1 || exit 4
printf 'memory-return-reclaimed-v1\n'
"#;

/// Page-cache-only, no-`sync` guest reclaim fallback script (`drop_caches = 1` +
/// `compact_memory = 1`), preserving dentry/inode slabs (`SReclaimable`), mapped
/// executables/libs, `Shmem`, and anonymous heaps while avoiding multi-second `sync(2)`
/// stalls right after cold image/build writes or during a live single-project run.
pub(super) const PAGE_CACHE_RECLAIM_SCRIPT: &str = r#"
set -eu
owner_file=/storage/.hack-local-owner
boot_file=/proc/sys/kernel/random/boot_id
drop_caches_file=/proc/sys/vm/drop_caches
compact_file=/proc/sys/vm/compact_memory
test -r "$owner_file" && test "$(cat "$owner_file" 2>/dev/null)" = "${1-}" || exit 86
test -r "$boot_file" && test "$(cat "$boot_file" 2>/dev/null)" = "${2-}" || exit 86
applied=0
if test -w "$drop_caches_file"; then
  printf '1\n' > "$drop_caches_file"
  applied=1
fi
if test -w "$compact_file"; then
  printf '1\n' > "$compact_file"
  applied=1
fi
test "$applied" -eq 1 || exit 4
printf 'memory-return-reclaimed-v1\n'
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    /// Waiting for `due_unix_ms`. No guest reclaim effect has been dispatched yet.
    Scheduled,
    /// Durable fence written before dispatching [`RECLAIM_SCRIPT`] to the guest.
    /// Remains on disk if the guest effect fails, times out, returns a non-affirmative
    /// reply, or the worker exits early; fences same-boot admission until the boot ends.
    Dispatched,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub(super) version: u32,
    pub(super) phase: Phase,
    pub(super) owner_token: String,
    pub(super) guest_boot_id: String,
    pub(super) generation: u64,
    pub(super) due_unix_ms: u64,
    /// When `Some(run_id)`, binds this scheduled one-shot trim to the opt-in single-project
    /// post-start experiment for that exact `ready-observed` run (`drop_caches = 1` + compact).
    /// When `None`, requires zero live runs (`pool_users::require_idle`, `drop_caches = 3` + compact).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) post_start_run: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordState {
    Absent,
    Valid(Request),
    /// Existing file is corrupt, unreadable, aliased, wrong owner/mode, or oversized.
    /// Admission must fail closed and never silently overwrite it.
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::provider) enum ReclaimOutcome {
    /// No pending request (absent or cancelled before dispatch).
    Cancelled,
    /// Host provider lease is currently held by another operation.
    DeferredBusy,
    /// Current time is before the request's `due_unix_ms` (including extended deadlines).
    WaitUntil(u64),
    /// Pool is no longer running, owner/boot changed, live verification failed, or guest
    /// confirmed identity mismatch (`exit 86`).
    SkippedStaleOwner,
    /// Pool is no longer idle at the effect boundary (live run, build, recovery, or exec session).
    SkippedNotIdle,
    /// Opt-in post-start trim skipped because guest memory telemetry was unavailable, guest PSI
    /// memory pressure was non-zero, or guest cache was already below threshold.
    SkippedPressure,
    /// Request provably failed before any bytes were written to the guest socket (e.g. socket
    /// missing or connect refused); the dispatch fence was cleared.
    SkippedNotSent,
    /// Guest agent confirmed the script terminated with a normal non-zero exit code (e.g.
    /// exit 2 on `sync` failure or exit 4 when neither kernel knob is writable); nothing is in
    /// flight and the dispatch fence was cleared.
    SkippedFailed,
    /// Guest reclaim ran, confirmed an affirmative effect, and cleared the dispatch fence.
    Reclaimed,
    /// A guest reclaim was dispatched (or record was corrupt) and did not confirm settlement;
    /// the boot-bound fence remains on disk until the VM boot ends.
    ReclaimUncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct LastOutcome {
    version: u32,
    kind: &'static str,
    outcome: &'static str,
    owner_token: String,
    guest_boot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    post_start_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancelled_by: Option<String>,
    at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cached_kib_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    buffers_kib_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    psi_some_avg10_x100: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    psi_full_avg10_x100: Option<u32>,
}

fn outcome_label(outcome: ReclaimOutcome) -> &'static str {
    match outcome {
        ReclaimOutcome::Cancelled => "cancelled",
        ReclaimOutcome::DeferredBusy => "deferred_busy",
        ReclaimOutcome::WaitUntil(_) => "wait_until",
        ReclaimOutcome::SkippedStaleOwner => "skipped_stale_owner",
        ReclaimOutcome::SkippedNotIdle => "skipped_not_idle",
        ReclaimOutcome::SkippedPressure => "skipped_pressure",
        ReclaimOutcome::SkippedNotSent => "skipped_not_sent",
        ReclaimOutcome::SkippedFailed => "skipped_failed",
        ReclaimOutcome::Reclaimed => "reclaimed",
        ReclaimOutcome::ReclaimUncertain => "reclaim_uncertain",
    }
}

fn cancellation_caller_from_args<I>(context: &'static str, args: I) -> String
where
    I: IntoIterator<Item = String>,
{
    const KNOWN_ROOTS: &[&str] = &[
        "runtime",
        "graph",
        "project",
        "image",
        "service",
        "direct-vmm",
        "internal",
    ];
    const VALUE_FLAGS: &[&str] = &[
        "--candidate-root",
        "--project",
        "--file",
        "--branch",
        "--run-id",
        "--service",
        "--timings-file",
        "--path",
    ];
    let mut root: Option<String> = None;
    let mut verb: Option<String> = None;
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if VALUE_FLAGS.contains(&arg.as_str()) {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        if root.is_none() {
            if KNOWN_ROOTS.contains(&arg.as_str()) {
                root = Some(arg);
            }
            continue;
        }
        if !arg.is_empty()
            && arg.len() <= 32
            && arg
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            verb = Some(arg);
        }
        break;
    }
    match (root, verb) {
        (Some(root), Some(verb)) => format!("{context}:{root} {verb}"),
        (Some(root), None) => format!("{context}:{root}"),
        (None, _) => context.to_owned(),
    }
}

fn cancellation_caller(context: &'static str) -> String {
    cancellation_caller_from_args(context, std::env::args().skip(1))
}

/// Best-effort diagnostic record of the last memory-return settlement or cancellation.
/// Never read by admission fencing (`load_record` / `require_settled_for_admission`).
/// Uses one fixed temp path under the held provider lease and omits fsyncs so diagnostic
/// recording adds negligible latency on work-admitting paths (e.g. `hack exec`).
fn record_last_outcome(provider_root: &Path, entry: &LastOutcome) {
    if state::check_private_directory(provider_root).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(entry) else {
        return;
    };
    let temporary = provider_root.join(format!("{LAST_OUTCOME_FILE}.tmp"));
    let _ = fs::remove_file(&temporary);
    let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
    else {
        return;
    };
    let written = file
        .write_all(&bytes)
        .and_then(|()| fs::rename(&temporary, provider_root.join(LAST_OUTCOME_FILE)));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
}

fn request_path(provider_root: &Path) -> PathBuf {
    provider_root.join(REQUEST_FILE)
}

fn uncertain_error() -> CandidateError {
    CandidateError::new(
        UNCERTAIN_CODE,
        "A previous guest memory-return request did not confirm completion on this VM boot; stop or restart the native runtime before admitting new work.",
    )
}

pub(super) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

fn valid_identity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDENTITY_LEN
        && value.bytes().all(|byte| !byte.is_ascii_control())
}

fn valid_run_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether the opt-in single-project post-start page-cache trim experiment is enabled.
pub(super) fn post_start_reclaim_enabled() -> bool {
    std::env::var(POST_START_RECLAIM_ENV)
        .ok()
        .is_some_and(|raw| parse_experiment_enabled(&raw))
}

fn parse_experiment_enabled(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
}

fn matches_owner_boot(request: &Request, owner: &Owner) -> bool {
    owner.token == request.owner_token
        && owner.guest_boot_id.as_deref() == Some(request.guest_boot_id.as_str())
}

fn load_record(provider_root: &Path) -> RecordState {
    if state::check_private_directory(provider_root).is_err() {
        return RecordState::Corrupt;
    }
    let path = request_path(provider_root);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return RecordState::Absent,
        Err(_) => return RecordState::Corrupt,
    };
    let Ok(metadata) = file.metadata() else {
        return RecordState::Corrupt;
    };
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_REQUEST_BYTES
    {
        return RecordState::Corrupt;
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_REQUEST_BYTES
    {
        return RecordState::Corrupt;
    }
    let Ok(request) = serde_json::from_slice::<Request>(&bytes) else {
        return RecordState::Corrupt;
    };
    if request.version == REQUEST_VERSION
        && request.generation > 0
        && valid_identity(&request.owner_token)
        && valid_identity(&request.guest_boot_id)
        && request.post_start_run.as_deref().is_none_or(valid_run_id)
    {
        RecordState::Valid(request)
    } else {
        RecordState::Corrupt
    }
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)?;
    handle.sync_all()
}

fn write_request(provider_root: &Path, request: &Request) -> std::io::Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let bytes = serde_json::to_vec(request).map_err(std::io::Error::other)?;
    let temporary = provider_root.join(format!(
        "{REQUEST_FILE}.{}.{}.new",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    let written = file
        .write_all(&bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, request_path(provider_root)))
        .and_then(|()| sync_dir(provider_root));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

fn remove_request_file(provider_root: &Path) {
    if state::check_private_directory(provider_root).is_ok() {
        let _ = fs::remove_file(request_path(provider_root));
        let _ = sync_dir(provider_root);
    }
}

/// Remove a pending `scheduled` memory-return request while preserving any `dispatched` fence
/// or corrupt record.
///
/// Must be called while holding the host provider lease (`operation.lock`).
pub(super) fn cancel_scheduled(provider_root: &Path) {
    if scheduled(provider_root) {
        remove_request_file(provider_root);
    }
}

/// An open, empty file is the cancellation handle for just this worker. Unlinking it
/// invalidates the old timer even if another down immediately creates a new one.
/// A crashed worker leaves no stop authority on disk and no new dispatch-fence format.
struct IdleStop {
    marker: File,
    request: Request,
}

fn cancel_idle_stop(provider_root: &Path) -> bool {
    state::check_private_directory(provider_root).is_ok()
        && fs::remove_file(provider_root.join(IDLE_STOP_FILE)).is_ok()
}

impl IdleStop {
    // Called only under the reclaim lease, before any new work can be admitted.
    fn reserve(provider_root: &Path, request: Request) -> Option<Self> {
        state::check_private_directory(provider_root).ok()?;
        cancel_idle_stop(provider_root);
        let marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(provider_root.join(IDLE_STOP_FILE))
            .ok()?;
        Some(Self { marker, request })
    }

    fn pending(&self, provider_root: &Path) -> bool {
        let Ok(file) = self.marker.metadata() else {
            return false;
        };
        file.nlink() == 1
            && fs::symlink_metadata(provider_root.join(IDLE_STOP_FILE))
                .is_ok_and(|path| file.dev() == path.dev() && file.ino() == path.ino())
    }

    fn check(&self, provider_root: &Path, owner: &Owner) -> Result<(), CandidateError> {
        if self.pending(provider_root)
            && owner.phase == "running"
            && matches_owner_boot(&self.request, owner)
            && load_record(provider_root) == RecordState::Absent
        {
            Ok(())
        } else {
            Err(CandidateError::new(
                "idle_stop_cancelled",
                "The pool changed or the idle stop was cancelled.",
            ))
        }
    }

    fn stop(&self, candidate: &Candidate) -> Result<super::RuntimeStatus, CandidateError> {
        super::stop_idle_pool_if(candidate, || {
            self.check(&root(candidate), &Owner::load(candidate)?)
        })
    }

    fn wait(self, candidate: &Candidate, delay: Duration) {
        let provider_root = root(candidate);
        let deadline = Instant::now() + delay;
        while self.pending(&provider_root) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // A start can cancel between this last poll and lease acquisition.
                if self.stop(candidate).is_err()
                    && let Ok(lock) = state::Lock::acquire_existing(&provider_root)
                    && lock.verify_path(&provider_root).is_ok()
                    && self.pending(&provider_root)
                {
                    cancel_idle_stop(&provider_root);
                }
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_secs(5)));
        }
    }
}

/// What a native start's first step found for a pending reclaim (HACK-3457).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartHold {
    /// A scheduled reclaim or subsequent idle stop was cancelled.
    Cancelled,
    /// Nothing was scheduled: no record, or a `dispatched` fence that admission handles.
    NonePending,
    /// The host provider lease was held by another operation. If that operation is the
    /// worker, its reclaim began before this start; if it is a stop that schedules a
    /// reclaim when it releases the lease, the start's owner cancels that one when it
    /// connects, well inside the 15-second debounce.
    Busy,
}

/// A native start's first status read (HACK-3457, `runtime status --json --start-hold`):
/// cancel a pending `scheduled` reclaim under the host provider lease before the start
/// sends any request that can touch the VM.
///
/// The worker's idle recheck (`pool_users::require_idle`) sees a start only once its graph
/// owner has connected and journaled the run, seconds after the frontend began. A reclaim
/// that came due in that window dropped the guest's caches and compacted its memory under
/// the start, and the start's owner waited for the lease the reclaim held. A start that
/// begins while a reclaim is scheduled now cancels it first; a reclaim already
/// `dispatched` began before this start and keeps its same-boot admission fence. Read-only
/// observation (plain `runtime status`, `hack ps`, `hack down`'s inspect) still never cancels.
///
/// Best effort: it never waits for the lease and never fails the start.
pub fn cancel_for_start(candidate: &Candidate) -> StartHold {
    let provider_root = root(candidate);
    if !scheduled(&provider_root)
        && super::disk_trim::scheduled(&provider_root).is_none()
        && fs::symlink_metadata(provider_root.join(IDLE_STOP_FILE)).is_err()
    {
        return StartHold::NonePending;
    }
    let lock = match state::Lock::acquire_existing(&provider_root) {
        Ok(lock) => lock,
        // Reclaim holds the lease through its RPC. Unlink only the advisory stop
        // handle here. Never touch the dispatch fence without the lease.
        Err(error) if error.code == "provider_busy" && cancel_idle_stop(&provider_root) => {
            return StartHold::Cancelled;
        }
        Err(_) => return StartHold::Busy,
    };
    if lock.verify_path(&provider_root).is_err() {
        return StartHold::Busy;
    }
    // A scheduled disk trim would hold the lease this start is about to need.
    super::disk_trim::cancel(&provider_root);
    let stopped_timer = cancel_idle_stop(&provider_root);
    if !scheduled(&provider_root) && !stopped_timer {
        return StartHold::NonePending;
    }
    cancel_scheduled(&provider_root);
    StartHold::Cancelled
}

fn scheduled(provider_root: &Path) -> bool {
    scheduled_due(provider_root).is_some()
}

/// When a `scheduled` reclaim is due. Its worker may have given up on a busy lease and left
/// the record behind, so a past time does not mean that it will still run.
pub(super) fn scheduled_due(provider_root: &Path) -> Option<u64> {
    match load_record(provider_root) {
        RecordState::Valid(request) if request.phase == Phase::Scheduled => {
            Some(request.due_unix_ms)
        }
        _ => None,
    }
}

/// Clear any memory-return record after the guest VM boot has provably ended (clean stop,
/// silent stop, crash recovery, or before starting a fresh boot).
///
/// Must be called while holding the host provider lease (`operation.lock`).
pub(super) fn clear_after_boot_ended(provider_root: &Path) {
    cancel_idle_stop(provider_root);
    remove_request_file(provider_root);
}

/// Gate work admission on a running VM boot under the held host provider lease.
///
/// - Refuses with `memory_return_uncertain` if a `dispatched` reclaim on the SAME
///   `(owner.token, owner.guest_boot_id)` never confirmed completion, or if the record is
///   corrupt/unreadable (fail closed).
/// - When `allow_writes` is true, clears a stale `dispatched` record from a previous boot and
///   cancels any pending `scheduled` debounce so newly admitted work never races with reclaim.
pub(super) fn require_settled_for_admission(
    provider_root: &Path,
    owner: &Owner,
    allow_writes: bool,
) -> Result<(), CandidateError> {
    let record = load_record(provider_root);
    if allow_writes {
        cancel_idle_stop(provider_root);
    }
    match record {
        RecordState::Corrupt => Err(uncertain_error()),
        RecordState::Valid(ref request)
            if request.phase == Phase::Dispatched && matches_owner_boot(request, owner) =>
        {
            Err(uncertain_error())
        }
        // A warm start must fall back to full up for cancellation before pre-start hooks.
        _ if !allow_writes
            && (matches!(&record, RecordState::Valid(r) if r.phase == Phase::Scheduled)
                || fs::symlink_metadata(provider_root.join(IDLE_STOP_FILE)).is_ok()) =>
        {
            Err(CandidateError::new(
                "memory_return_pending",
                "A full runtime start is needed to cancel pending idle maintenance.",
            ))
        }
        RecordState::Absent => Ok(()),
        RecordState::Valid(request) => match request.phase {
            Phase::Scheduled => {
                if allow_writes {
                    let kind = if request.post_start_run.is_some() {
                        "post_start"
                    } else {
                        "post_down"
                    };
                    remove_request_file(provider_root);
                    record_last_outcome(
                        provider_root,
                        &LastOutcome {
                            version: REQUEST_VERSION,
                            kind,
                            outcome: "cancelled",
                            owner_token: request.owner_token,
                            guest_boot_id: request.guest_boot_id,
                            post_start_run: request.post_start_run,
                            cancelled_by: Some(cancellation_caller("work_admission")),
                            at_unix_ms: now_unix_ms(),
                            cached_kib_before: None,
                            buffers_kib_before: None,
                            psi_some_avg10_x100: None,
                            psi_full_avg10_x100: None,
                        },
                    );
                }
                Ok(())
            }
            Phase::Dispatched => {
                if allow_writes {
                    remove_request_file(provider_root);
                }
                Ok(())
            }
        },
    }
}

/// Hook called under the held host provider lease by `OwnedGuest::connect_mode`.
///
/// Work-admitting connections (`enforce_budget == true`) enforce the boot-bound dispatch
/// fence and cancel any pending `scheduled` timer; read-only/cleanup connections
/// (`enforce_budget == false`, including `hack down`'s post-stop `graph inspect`) preserve a
/// `scheduled` timer so delayed reclaim still runs after the grace window.
pub(super) fn on_connect(
    provider_root: &Path,
    owner: &Owner,
    enforce_budget: bool,
) -> Result<(), CandidateError> {
    if enforce_budget {
        require_settled_for_admission(provider_root, owner, true)
    } else {
        Ok(())
    }
}

/// Hook called under the held host provider lease by opportunistic post-start maintenance
/// (`runtime retain-build-bases` and `runtime reclaim-build-images --best-effort` via
/// `OwnedGuest::connect_maintenance`).
///
/// Enforces the exact same boot-bound `dispatched` / corrupt admission fence as
/// [`on_connect`] and still cancels post-down idle reclaim (`post_start_run == None`),
/// while preserving a same-boot scheduled `post_start_run` timer so Dockerfile-built
/// projects do not cancel their own opt-in post-start trim after readiness.
pub(super) fn on_connect_maintenance(
    provider_root: &Path,
    owner: &Owner,
) -> Result<(), CandidateError> {
    cancel_idle_stop(provider_root);
    match load_record(provider_root) {
        RecordState::Absent => Ok(()),
        RecordState::Corrupt => Err(uncertain_error()),
        RecordState::Valid(request) => match request.phase {
            Phase::Scheduled => {
                if request.post_start_run.is_some() && matches_owner_boot(&request, owner) {
                    Ok(())
                } else {
                    let kind = if request.post_start_run.is_some() {
                        "post_start"
                    } else {
                        "post_down"
                    };
                    remove_request_file(provider_root);
                    record_last_outcome(
                        provider_root,
                        &LastOutcome {
                            version: REQUEST_VERSION,
                            kind,
                            outcome: "cancelled",
                            owner_token: request.owner_token,
                            guest_boot_id: request.guest_boot_id,
                            post_start_run: request.post_start_run,
                            cancelled_by: Some(cancellation_caller("maintenance")),
                            at_unix_ms: now_unix_ms(),
                            cached_kib_before: None,
                            buffers_kib_before: None,
                            psi_some_avg10_x100: None,
                            psi_full_avg10_x100: None,
                        },
                    );
                    Ok(())
                }
            }
            Phase::Dispatched => {
                if matches_owner_boot(&request, owner) {
                    Err(uncertain_error())
                } else {
                    remove_request_file(provider_root);
                    Ok(())
                }
            }
        },
    }
}

/// Persist a debounced `scheduled` memory-return request when a cleanup connection transitions
/// the pool from having live runs to idle. Caller holds the host provider lease
/// (`operation.lock`).
///
/// Returns `Some(request)` when a request was written (meaning the caller should ensure a
/// background worker is running). Calling this again during an existing grace window bumps
/// `generation` and resets `due_unix_ms` to `now_ms + DELAY_MS`. Never overwrites an active
/// same-boot `dispatched` fence or a corrupt record.
pub(super) fn schedule_request(
    provider_root: &Path,
    had_live_runs: bool,
    now_idle: bool,
    owner: &Owner,
    now_ms: u64,
) -> Option<Request> {
    if !had_live_runs || !now_idle || owner.phase != "running" {
        return None;
    }
    let boot_id = owner.guest_boot_id.as_deref()?;
    if !valid_identity(&owner.token) || !valid_identity(boot_id) {
        return None;
    }
    state::check_private_directory(provider_root).ok()?;
    let generation = match load_record(provider_root) {
        RecordState::Absent => 1,
        RecordState::Corrupt => return None,
        RecordState::Valid(existing) => match existing.phase {
            Phase::Dispatched if matches_owner_boot(&existing, owner) => return None,
            Phase::Scheduled | Phase::Dispatched => existing.generation.saturating_add(1).max(1),
        },
    };
    let request = Request {
        version: REQUEST_VERSION,
        phase: Phase::Scheduled,
        owner_token: owner.token.clone(),
        guest_boot_id: boot_id.to_owned(),
        generation,
        due_unix_ms: now_ms.saturating_add(DELAY_MS),
        post_start_run: None,
    };
    cancel_idle_stop(provider_root);
    write_request(provider_root, &request).ok()?;
    Some(request)
}

/// Persist a one-shot, run-bound `scheduled` request for the opt-in single-project post-start
/// page-cache trim experiment (`HACK_NATIVE_POST_START_RECLAIM=1`). Caller holds the host
/// provider lease (`operation.lock`).
///
/// Never overwrites an active same-boot `dispatched` fence or a corrupt record.
pub(super) fn schedule_post_start_request(
    provider_root: &Path,
    had_zero_live_runs_at_connect: bool,
    sole_ready_run: Option<&str>,
    owner: &Owner,
    now_ms: u64,
) -> Option<Request> {
    if !had_zero_live_runs_at_connect || owner.phase != "running" {
        return None;
    }
    let run_id = sole_ready_run?;
    let boot_id = owner.guest_boot_id.as_deref()?;
    if !valid_identity(&owner.token) || !valid_identity(boot_id) || !valid_run_id(run_id) {
        return None;
    }
    state::check_private_directory(provider_root).ok()?;
    let generation = match load_record(provider_root) {
        RecordState::Absent => 1,
        RecordState::Corrupt => return None,
        RecordState::Valid(existing) => match existing.phase {
            Phase::Dispatched if matches_owner_boot(&existing, owner) => return None,
            Phase::Scheduled | Phase::Dispatched => existing.generation.saturating_add(1).max(1),
        },
    };
    let request = Request {
        version: REQUEST_VERSION,
        phase: Phase::Scheduled,
        owner_token: owner.token.clone(),
        guest_boot_id: boot_id.to_owned(),
        generation,
        due_unix_ms: now_ms.saturating_add(POST_START_DELAY_MS),
        post_start_run: Some(run_id.to_owned()),
    };
    write_request(provider_root, &request).ok()?;
    Some(request)
}

/// Schedule a one-shot post-start page-cache trim for `candidate` when the opt-in experiment
/// (`HACK_NATIVE_POST_START_RECLAIM=1`) is explicitly enabled and this connection transitioned
/// the pool from zero live runs to one sole `ready-observed` run.
///
/// Caller holds the host provider lease (`operation.lock`). Best-effort and fail-open on skip.
pub(super) fn schedule_if_sole_ready_experiment(
    candidate: &Candidate,
    had_zero_live_runs_at_connect: bool,
    sole_ready_run: Option<&str>,
    owner: &Owner,
) {
    if !post_start_reclaim_enabled() {
        return;
    }
    let provider_root = root(candidate);
    if schedule_post_start_request(
        &provider_root,
        had_zero_live_runs_at_connect,
        sole_ready_run,
        owner,
        now_unix_ms(),
    )
    .is_some()
    {
        #[cfg(not(test))]
        spawn_worker(candidate, WORKER);
    }
}

/// Schedule a debounced reclaim for `candidate` and spawn a detached worker child.
///
/// Caller holds the host provider lease (`operation.lock`). Best-effort and fail-open:
/// errors are ignored so `hack down` never blocks or fails on memory return.
pub(super) fn schedule_if_idle(
    candidate: &Candidate,
    had_live_runs: bool,
    now_idle: bool,
    owner: &Owner,
) {
    let provider_root = root(candidate);
    if schedule_request(
        &provider_root,
        had_live_runs,
        now_idle,
        owner,
        now_unix_ms(),
    )
    .is_some()
    {
        #[cfg(not(test))]
        spawn_worker(candidate, WORKER);
    }
}

/// The detached worker's command, in a session of its own (HACK-3452).
///
/// The worker outlives the command that schedules it by the 15-second debounce. When that
/// command is a graph owner stopping its project after its foreground `hack up` was lost, the
/// `hack down` that waits for the owner then proves that no process of the owner's session or
/// group is left before it settles the run. A worker that only had its own group stayed in the
/// owner's session, so that census refused and the project stayed selected until the worker
/// exited. A new session also makes the worker its own group leader, so a signal to the
/// scheduling command's group still does not reach it.
fn worker_command(executable: &Path) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut command = Command::new(executable);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: runs in the forked child before exec; setsid is async-signal-safe and the
    // closure allocates nothing on its success path.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

#[cfg(not(test))]
pub(super) fn spawn_worker(candidate: &Candidate, worker: &str) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut command = worker_command(&exe);
    command.arg(worker).arg(&candidate.checkout);
    if let Ok(mut child) = command.spawn() {
        // Reap the child asynchronously so long-lived callers (`hack-runtime-service`) never
        // accumulate zombies, while short-lived CLI commands (`hack down`) exit immediately.
        let _ = std::thread::Builder::new()
            .name("pool-worker-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

/// Try to acquire the single-worker advisory lock non-blockingly so at most one detached
/// worker runs per candidate home.
pub(super) fn try_acquire_worker_lock(provider_root: &Path, lock: &str) -> Option<File> {
    state::check_private_directory(provider_root).ok()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(provider_root.join(lock))
        .ok()?;
    let metadata = file.metadata().ok()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
    {
        return None;
    }
    // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return None;
    }
    Some(file)
}

fn post_start_stats_eligible(stats: &hack_vm_protocol::client::MemoryStats) -> bool {
    stats.psi_some_avg10_x100 == 0
        && stats.psi_full_avg10_x100 == 0
        && stats.cached_kib.saturating_add(stats.buffers_kib) >= POST_START_MIN_CACHE_KIB
}

fn settle_guest_reclaim(provider_root: &Path, result: agent::SettledExec) -> ReclaimOutcome {
    match result {
        agent::SettledExec::CompletedOk(stdout) if stdout.trim() == RECLAIM_CONFIRMED_MARKER => {
            remove_request_file(provider_root);
            ReclaimOutcome::Reclaimed
        }
        agent::SettledExec::NotSent => {
            remove_request_file(provider_root);
            ReclaimOutcome::SkippedNotSent
        }
        agent::SettledExec::IdentityMismatch => {
            remove_request_file(provider_root);
            ReclaimOutcome::SkippedStaleOwner
        }
        agent::SettledExec::CompletedFailed(1 | 2 | 4) => {
            remove_request_file(provider_root);
            ReclaimOutcome::SkippedFailed
        }
        agent::SettledExec::CompletedFailed(_)
        | agent::SettledExec::CompletedOk(_)
        | agent::SettledExec::Uncertain => ReclaimOutcome::ReclaimUncertain,
    }
}

/// Immediately reclaim cold guest page cache and slab memory after a bounded, quiescent
/// heavy-write phase (actual image import or non-reused image build).
///
/// Safety properties match [`execute_reclaim_if_idle`]:
/// - Acquires `operation.lock` non-blockingly so it never stalls concurrent commands.
/// - Never overwrites a corrupt record or an unsettled same-boot `dispatched` fence.
/// - Re-verifies `owner.phase == "running"`, `verify_owner`, `pool_users::require_idle`, and
///   `image_build::require_no_active_build` under the held lease so it never operates across
///   projects or over active builds/runs/exec sessions.
/// - Persists a durable boot-bound `phase = "dispatched"` fence BEFORE sending the guest RPC,
///   and clears it only on affirmative settlement or proven pre-send/terminal failure.
pub(super) fn execute_cold_phase_reclaim_if_idle(
    candidate: &Candidate,
    now_ms: u64,
    load_owner: impl FnOnce(&Candidate) -> Result<Owner, CandidateError>,
    verify_owner: impl FnOnce(&Candidate, &Owner) -> Result<(), CandidateError>,
    run_guest: impl FnOnce(&Candidate, &Owner, &str, &[&str], Instant) -> agent::SettledExec,
) -> ReclaimOutcome {
    let provider_root = root(candidate);
    let lock = match state::Lock::acquire_existing(&provider_root) {
        Ok(lock) => lock,
        Err(error) if error.code == "provider_busy" => return ReclaimOutcome::DeferredBusy,
        Err(_) => return ReclaimOutcome::SkippedStaleOwner,
    };
    if lock.verify_path(&provider_root).is_err() {
        return ReclaimOutcome::SkippedStaleOwner;
    }
    let existing = load_record(&provider_root);
    if matches!(existing, RecordState::Corrupt) {
        return ReclaimOutcome::ReclaimUncertain;
    }
    let Ok(owner) = load_owner(candidate) else {
        return ReclaimOutcome::SkippedStaleOwner;
    };
    let generation = match existing {
        RecordState::Absent => 1,
        RecordState::Corrupt => unreachable!("checked above"),
        RecordState::Valid(record) => match record.phase {
            Phase::Dispatched => {
                if owner.phase == "running" && matches_owner_boot(&record, &owner) {
                    return ReclaimOutcome::ReclaimUncertain;
                }
                if owner.phase != "running" || !matches_owner_boot(&record, &owner) {
                    remove_request_file(&provider_root);
                }
                record.generation.saturating_add(1).max(1)
            }
            Phase::Scheduled => record.generation.saturating_add(1).max(1),
        },
    };
    let Some(boot_id) = owner.guest_boot_id.as_deref() else {
        return ReclaimOutcome::SkippedStaleOwner;
    };
    if owner.phase != "running"
        || !valid_identity(&owner.token)
        || !valid_identity(boot_id)
        || verify_owner(candidate, &owner).is_err()
    {
        return ReclaimOutcome::SkippedStaleOwner;
    }
    let idle = pool_users::require_idle(&candidate.state_root).is_ok()
        && image_build::require_no_active_build(candidate).is_ok();
    if !idle {
        return ReclaimOutcome::SkippedNotIdle;
    }
    let dispatched = Request {
        version: REQUEST_VERSION,
        phase: Phase::Dispatched,
        owner_token: owner.token.clone(),
        guest_boot_id: boot_id.to_owned(),
        generation,
        due_unix_ms: now_ms,
        post_start_run: None,
    };
    if write_request(&provider_root, &dispatched).is_err() {
        return ReclaimOutcome::ReclaimUncertain;
    }
    let deadline = Instant::now() + COLD_PHASE_EXEC_BUDGET;
    let result = run_guest(
        candidate,
        &owner,
        PAGE_CACHE_RECLAIM_SCRIPT,
        &[&owner.token, &dispatched.guest_boot_id],
        deadline,
    );
    let outcome = settle_guest_reclaim(&provider_root, result);
    record_last_outcome(
        &provider_root,
        &LastOutcome {
            version: REQUEST_VERSION,
            kind: "cold_phase",
            outcome: outcome_label(outcome),
            owner_token: dispatched.owner_token,
            guest_boot_id: dispatched.guest_boot_id,
            post_start_run: None,
            cancelled_by: None,
            at_unix_ms: now_ms,
            cached_kib_before: None,
            buffers_kib_before: None,
            psi_some_avg10_x100: None,
            psi_full_avg10_x100: None,
        },
    );
    outcome
}

/// Production entry point for bounded, quiescent post-import and post-build cold-page release.
///
/// Uses `sync_first = false` and `drop_caches = 1` + `compact = true` so already-clean cold
/// import/build page cache is released in-memory without blocking on a multi-second `sync(2)`
/// flush or evicting dentry/inode slab caches needed by the imminent container start.
///
/// Best-effort on skips/busy leases; leaves a durable `dispatched` fence on uncertain outcomes
/// so subsequent admission on the same boot fails closed (`memory_return_uncertain`).
pub(in crate::provider) fn reclaim_after_cold_phase_if_idle(
    candidate: &Candidate,
) -> ReclaimOutcome {
    #[cfg(all(test, target_os = "macos"))]
    if super::super::engine::fixture::active(candidate) {
        return ReclaimOutcome::SkippedStaleOwner;
    }
    execute_cold_phase_reclaim_if_idle(
        candidate,
        now_unix_ms(),
        Owner::load,
        verify_live,
        |candidate, owner, script, args, deadline| {
            let Ok(path) = socket(candidate, owner, "agent.sock") else {
                return agent::SettledExec::NotSent;
            };
            let (Some(token), Some(boot)) = (args.first().copied(), args.get(1).copied()) else {
                return agent::SettledExec::NotSent;
            };
            agent::reclaim_settled_until(
                &path,
                token,
                boot,
                agent::ReclaimMode::PAGE_CACHE_NO_SYNC,
                script,
                deadline,
            )
        },
    )
}

/// Attempt to execute one pending debounced reclaim at the effect boundary.
///
/// Acquires the host provider mutation lease (`operation.lock`) non-blockingly so it never
/// stalls a concurrent `hack up`, `hack build`, or `hack down`. While holding that lease,
/// it re-reads `memory-return.json`, checks the deadline, verifies owner/boot identity and
/// live provider liveness, rechecks `pool_users::require_idle` (or `sole_ready_run` + guest PSI
/// headroom for an opt-in post-start request) and `image_build::require_no_active_build`,
/// persists a durable `phase = "dispatched"` fence BEFORE dispatching to the guest, and clears
/// that fence on an affirmative [`RECLAIM_CONFIRMED_MARKER`] reply, a proven terminal failure
/// (`status == "completed"` with a normal non-zero exit code), or a proven pre-send failure.
/// Unproven outcomes keep `phase = "dispatched"` until the VM boot ends.
#[cfg(test)]
pub(super) fn execute_reclaim_if_idle(
    candidate: &Candidate,
    now_ms: u64,
    load_owner: impl FnOnce(&Candidate) -> Result<Owner, CandidateError>,
    verify_owner: impl FnOnce(&Candidate, &Owner) -> Result<(), CandidateError>,
    run_guest: impl FnOnce(&Candidate, &Owner, &str, &[&str], Instant) -> agent::SettledExec,
) -> ReclaimOutcome {
    execute_scheduled_reclaim_with_stats(
        candidate,
        &mut None,
        now_ms,
        load_owner,
        verify_owner,
        |_, _, _| None,
        run_guest,
    )
}

fn execute_scheduled_reclaim_with_stats(
    candidate: &Candidate,
    idle_stop: &mut Option<IdleStop>,
    now_ms: u64,
    load_owner: impl FnOnce(&Candidate) -> Result<Owner, CandidateError>,
    verify_owner: impl FnOnce(&Candidate, &Owner) -> Result<(), CandidateError>,
    read_stats: impl FnOnce(
        &Candidate,
        &Owner,
        Instant,
    ) -> Option<hack_vm_protocol::client::MemoryStats>,
    run_guest: impl FnOnce(&Candidate, &Owner, &str, &[&str], Instant) -> agent::SettledExec,
) -> ReclaimOutcome {
    let provider_root = root(candidate);
    let lock = match state::Lock::acquire_existing(&provider_root) {
        Ok(lock) => lock,
        Err(error) if error.code == "provider_busy" => return ReclaimOutcome::DeferredBusy,
        Err(_) => return ReclaimOutcome::SkippedStaleOwner,
    };
    if lock.verify_path(&provider_root).is_err() {
        return ReclaimOutcome::SkippedStaleOwner;
    }
    let request = match load_record(&provider_root) {
        RecordState::Absent => return ReclaimOutcome::Cancelled,
        RecordState::Corrupt => return ReclaimOutcome::ReclaimUncertain,
        RecordState::Valid(request) => request,
    };
    if request.phase == Phase::Dispatched {
        // Never replay or clear an unsettled same-boot dispatch fence. Only clear if the
        // owner/boot has already provably changed or stopped.
        if let Ok(owner) = load_owner(candidate)
            && (owner.phase != "running" || !matches_owner_boot(&request, &owner))
        {
            remove_request_file(&provider_root);
            return ReclaimOutcome::SkippedStaleOwner;
        }
        return ReclaimOutcome::ReclaimUncertain;
    }
    let max_delay = if request.post_start_run.is_some() {
        POST_START_DELAY_MS
    } else {
        DELAY_MS
    };
    if now_ms < request.due_unix_ms {
        // Clamp against backward wall-clock jumps: if `due_unix_ms` is impossibly far ahead,
        // wait at most one full debounce window from now.
        let clamped_due = request.due_unix_ms.min(now_ms.saturating_add(max_delay));
        return ReclaimOutcome::WaitUntil(clamped_due);
    }
    let kind = if request.post_start_run.is_some() {
        "post_start"
    } else {
        "post_down"
    };
    let record_terminal =
        |outcome: ReclaimOutcome, stats: Option<&hack_vm_protocol::client::MemoryStats>| {
            record_last_outcome(
                &provider_root,
                &LastOutcome {
                    version: REQUEST_VERSION,
                    kind,
                    outcome: outcome_label(outcome),
                    owner_token: request.owner_token.clone(),
                    guest_boot_id: request.guest_boot_id.clone(),
                    post_start_run: request.post_start_run.clone(),
                    cancelled_by: None,
                    at_unix_ms: now_ms,
                    cached_kib_before: stats.map(|s| s.cached_kib),
                    buffers_kib_before: stats.map(|s| s.buffers_kib),
                    psi_some_avg10_x100: stats.map(|s| s.psi_some_avg10_x100),
                    psi_full_avg10_x100: stats.map(|s| s.psi_full_avg10_x100),
                },
            );
        };
    let Ok(owner) = load_owner(candidate) else {
        cancel_scheduled(&provider_root);
        record_terminal(ReclaimOutcome::SkippedStaleOwner, None);
        return ReclaimOutcome::SkippedStaleOwner;
    };
    if owner.phase != "running"
        || !matches_owner_boot(&request, &owner)
        || verify_owner(candidate, &owner).is_err()
    {
        cancel_scheduled(&provider_root);
        record_terminal(ReclaimOutcome::SkippedStaleOwner, None);
        return ReclaimOutcome::SkippedStaleOwner;
    }
    // Effect-boundary admission fence under the held host provider lease.
    let no_active_build = image_build::require_no_active_build(candidate).is_ok();
    let mut probed_stats: Option<hack_vm_protocol::client::MemoryStats> = None;
    let script = match request.post_start_run.as_deref() {
        None => {
            let idle = pool_users::require_idle(&candidate.state_root).is_ok() && no_active_build;
            if !idle {
                cancel_scheduled(&provider_root);
                record_terminal(ReclaimOutcome::SkippedNotIdle, None);
                return ReclaimOutcome::SkippedNotIdle;
            }
            RECLAIM_SCRIPT
        }
        Some(expected_run) => {
            let sole_match = no_active_build
                && pool_users::sole_ready_run(&candidate.state_root).as_deref()
                    == Some(expected_run);
            if !sole_match {
                cancel_scheduled(&provider_root);
                record_terminal(ReclaimOutcome::SkippedNotIdle, None);
                return ReclaimOutcome::SkippedNotIdle;
            }
            let stats_deadline = Instant::now() + STATS_PROBE_BUDGET;
            let Some(stats) = read_stats(candidate, &owner, stats_deadline) else {
                cancel_scheduled(&provider_root);
                record_terminal(ReclaimOutcome::SkippedPressure, None);
                return ReclaimOutcome::SkippedPressure;
            };
            if !post_start_stats_eligible(&stats) {
                cancel_scheduled(&provider_root);
                record_terminal(ReclaimOutcome::SkippedPressure, Some(&stats));
                return ReclaimOutcome::SkippedPressure;
            }
            probed_stats = Some(stats);
            PAGE_CACHE_RECLAIM_SCRIPT
        }
    };
    // Reserve before dispatch so a start during the RPC can veto the later stop.
    // Only an affirmative post-down reply transfers the handle to the waiter.
    let reserved = if request.post_start_run.is_none() {
        IdleStop::reserve(&provider_root, request.clone())
    } else {
        None
    };
    // Persist the boot-bound dispatch fence BEFORE any guest RPC is sent so that a worker
    // timeout, crash, disconnect, or kernel-blocked guest reclaim fences same-boot admission
    // until the VM boot ends.
    let dispatched = Request {
        phase: Phase::Dispatched,
        ..request.clone()
    };
    if write_request(&provider_root, &dispatched).is_err() {
        cancel_idle_stop(&provider_root);
        record_terminal(ReclaimOutcome::ReclaimUncertain, probed_stats.as_ref());
        return ReclaimOutcome::ReclaimUncertain;
    }
    let deadline = Instant::now() + RECLAIM_EXEC_BUDGET;
    let result = run_guest(
        candidate,
        &owner,
        script,
        &[&owner.token, &dispatched.guest_boot_id],
        deadline,
    );
    let outcome = settle_guest_reclaim(&provider_root, result);
    record_terminal(outcome, probed_stats.as_ref());
    if outcome == ReclaimOutcome::Reclaimed {
        *idle_stop = reserved.filter(|stop| stop.pending(&provider_root));
    } else if reserved.is_some() {
        cancel_idle_stop(&provider_root);
    }
    outcome
}

/// Entry point for `--internal-memory-return-worker <candidate-root>`.
///
/// The reclaim loop is bounded by `MAX_WORKER_LIFE`. After a confirmed post-down release
/// the worker waits separately for `IDLE_STOP_DELAY`. Uses a single-worker advisory lock with a
/// post-unlock Dekker double-check so concurrent re-triggers never strand a pending request.
pub fn run_memory_return_worker(candidate: &Candidate) {
    let provider_root = root(candidate);
    let started = Instant::now();
    loop {
        if started.elapsed() >= MAX_WORKER_LIFE {
            return;
        }
        let Some(worker_lock) = try_acquire_worker_lock(&provider_root, WORKER_LOCK_FILE) else {
            return;
        };
        let mut idle_stop = None;
        let mut busy_deferrals = 0usize;
        let mut stop_rechecking = false;
        loop {
            if started.elapsed() >= MAX_WORKER_LIFE {
                drop(worker_lock);
                return;
            }
            let request = match load_record(&provider_root) {
                RecordState::Valid(request) if request.phase == Phase::Scheduled => request,
                RecordState::Absent => break,
                RecordState::Valid(_) | RecordState::Corrupt => {
                    stop_rechecking = true;
                    break;
                }
            };
            let max_delay = if request.post_start_run.is_some() {
                POST_START_DELAY_MS
            } else {
                DELAY_MS
            };
            let now = now_unix_ms();
            if now < request.due_unix_ms {
                let remaining_ms = request.due_unix_ms.saturating_sub(now).min(max_delay);
                std::thread::sleep(Duration::from_millis(remaining_ms).min(WORKER_POLL_SLICE));
                continue;
            }
            match execute_scheduled_reclaim_with_stats(
                candidate,
                &mut idle_stop,
                now,
                Owner::load,
                verify_live,
                |candidate, owner, deadline| {
                    let path = socket(candidate, owner, "agent.sock").ok()?;
                    let boot = owner.guest_boot_id.as_deref()?;
                    agent::verified_memory_stats_until(&path, &owner.token, boot, deadline)
                },
                |candidate, owner, script, args, deadline| {
                    let Ok(path) = socket(candidate, owner, "agent.sock") else {
                        return agent::SettledExec::NotSent;
                    };
                    let (Some(token), Some(boot)) = (args.first().copied(), args.get(1).copied())
                    else {
                        return agent::SettledExec::NotSent;
                    };
                    let mode = if script == PAGE_CACHE_RECLAIM_SCRIPT {
                        agent::ReclaimMode::PAGE_CACHE_NO_SYNC
                    } else {
                        agent::ReclaimMode::FULL_SYNC
                    };
                    agent::reclaim_settled_until(&path, token, boot, mode, script, deadline)
                },
            ) {
                ReclaimOutcome::WaitUntil(due_ms) => {
                    busy_deferrals = 0;
                    let remaining_ms = due_ms.saturating_sub(now_unix_ms()).min(max_delay);
                    std::thread::sleep(Duration::from_millis(remaining_ms).min(WORKER_POLL_SLICE));
                }
                ReclaimOutcome::DeferredBusy => {
                    busy_deferrals += 1;
                    if busy_deferrals >= MAX_BUSY_DEFERRALS {
                        stop_rechecking = true;
                        break;
                    }
                    std::thread::sleep(WORKER_POLL_SLICE);
                }
                ReclaimOutcome::ReclaimUncertain => {
                    stop_rechecking = true;
                    break;
                }
                ReclaimOutcome::Cancelled
                | ReclaimOutcome::SkippedStaleOwner
                | ReclaimOutcome::SkippedNotIdle
                | ReclaimOutcome::SkippedPressure
                | ReclaimOutcome::SkippedNotSent
                | ReclaimOutcome::SkippedFailed
                | ReclaimOutcome::Reclaimed => break,
            }
        }
        // Release the worker lock, then double-check whether a producer wrote a fresh scheduled
        // request just before we dropped it (Dekker handoff against a concurrent worker that saw
        // EBUSY).
        drop(worker_lock);
        if stop_rechecking
            || !matches!(
                load_record(&provider_root),
                RecordState::Valid(Request {
                    phase: Phase::Scheduled,
                    ..
                })
            )
        {
            // No lease or worker lock while waiting. A later down gets its own worker.
            if let Some(stop) = idle_stop {
                stop.wait(candidate, IDLE_STOP_DELAY);
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_detached_worker_leaves_its_schedulers_session_and_group() {
        // SAFETY: getsid(0) and getpgid(0) read this process's own session and group.
        let (own_session, own_group) = unsafe { (libc::getsid(0), libc::getpgid(0)) };
        let mut command = worker_command(Path::new("/bin/sleep"));
        let mut child = command.arg("30").spawn().unwrap();
        let pid = child.id() as i32;
        // SAFETY: observes this direct, unreaped child only.
        let (session, group) = unsafe { (libc::getsid(pid), libc::getpgid(pid)) };
        let _ = child.kill();
        let _ = child.wait();
        // HACK-3452: a worker in the scheduling owner's session made the lost-frontend
        // recovery's session census refuse until the worker exited.
        assert_eq!((session, group), (pid, pid));
        assert_ne!(session, own_session);
        assert_ne!(group, own_group);
    }

    #[test]
    fn the_spawned_worker_is_built_from_the_session_command() {
        // `spawn_worker` is compiled out of tests; keep it on the session command.
        let source = include_str!("memory_return.rs");
        let start = source.find("fn spawn_worker(").unwrap();
        let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
        assert!(body.contains("worker_command(&exe)"));
        assert!(!body.contains("process_group("));
    }

    struct TempHome(PathBuf);
    impl TempHome {
        fn new(name: &str) -> Self {
            let parent = std::env::temp_dir().canonicalize().unwrap();
            let root = crate::private_test_root(&parent, &format!("mem-return-{name}"));
            Self(root)
        }
        fn candidate(&self) -> Candidate {
            Candidate::discover(&self.0).unwrap()
        }
    }
    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn owner_with(candidate: &Candidate, phase: &str, token: &str, boot: Option<&str>) -> Owner {
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "checkout": candidate.checkout,
            "token": token,
            "machine": "fixture",
            "short_home": candidate.checkout,
            "created": true,
            "phase": phase,
            "process": null,
            "storage": null,
            "overlay": null,
            "guest_boot_id": boot,
            "daemon_pid": null,
            "daemon_start": null,
            "rootfs_digest": null
        }))
        .unwrap()
    }

    fn init_provider_lock(candidate: &Candidate) -> PathBuf {
        let provider_root = root(candidate);
        state::private_directory(&provider_root).unwrap();
        let lock = state::Lock::acquire(&provider_root).unwrap();
        drop(lock);
        provider_root
    }

    fn write_compose_run(candidate: &Candidate, run_hex: &str, phase: &str) {
        let dir = candidate
            .state_root
            .join("run/graphs")
            .join(run_hex.repeat(32));
        state::private_directory(&dir).unwrap();
        state::write(
            &dir.join("state.json"),
            &serde_json::json!({ "phase": phase }),
        )
        .unwrap();
    }

    #[test]
    fn schedule_gates_on_live_to_idle_and_extends_deadline_on_retrigger() {
        let home = TempHome::new("schedule");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-1", Some("boot-1"));
        let provider_root = init_provider_lock(&candidate);

        for (had_live, now_idle, owner) in [
            (
                false,
                true,
                owner_with(&candidate, "running", "tok-1", Some("boot-1")),
            ),
            (
                true,
                false,
                owner_with(&candidate, "running", "tok-1", Some("boot-1")),
            ),
            (
                false,
                false,
                owner_with(&candidate, "running", "tok-1", Some("boot-1")),
            ),
            (
                true,
                true,
                owner_with(&candidate, "stopping", "tok-1", Some("boot-1")),
            ),
            (true, true, owner_with(&candidate, "running", "tok-1", None)),
        ] {
            assert!(
                schedule_request(&provider_root, had_live, now_idle, &owner, 1_000).is_none(),
                "must not schedule for ({had_live}, {now_idle})"
            );
        }
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // First live -> idle transition schedules due = 1_000 + 15_000 = 16_000.
        let first = schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        assert_eq!(first.phase, Phase::Scheduled);
        assert_eq!(first.generation, 1);
        assert_eq!(first.due_unix_ms, 16_000);

        // Second trigger just before expiry (t = 15_500) resets deadline to 30_500.
        let second = schedule_request(&provider_root, true, true, &running, 15_500).unwrap();
        assert_eq!(second.phase, Phase::Scheduled);
        assert_eq!(second.generation, 2);
        assert_eq!(second.due_unix_ms, 30_500);

        // At first expiry (t = 16_000), reclaim waits for the extended deadline without touching guest.
        let calls = RefCell::new(0usize);
        let outcome = execute_reclaim_if_idle(
            &candidate,
            16_000,
            |c| Ok(owner_with(c, "running", "tok-1", Some("boot-1"))),
            |_, _| Ok(()),
            |_, _, _, _, _| {
                *calls.borrow_mut() += 1;
                agent::SettledExec::CompletedOk(format!("{RECLAIM_CONFIRMED_MARKER}\n"))
            },
        );
        assert_eq!(outcome, ReclaimOutcome::WaitUntil(30_500));
        assert_eq!(*calls.borrow(), 0);
        assert_eq!(load_record(&provider_root), RecordState::Valid(second));

        // At second expiry (t = 30_500), reclaim writes Dispatched BEFORE calling guest, then clears.
        let observed_phase_during_guest = RefCell::new(None);
        let before = Instant::now();
        let outcome = execute_reclaim_if_idle(
            &candidate,
            30_500,
            |c| Ok(owner_with(c, "running", "tok-1", Some("boot-1"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                assert_eq!(script, RECLAIM_SCRIPT);
                assert_eq!(args, ["tok-1", "boot-1"]);
                assert!(deadline >= before + RECLAIM_EXEC_BUDGET);
                *observed_phase_during_guest.borrow_mut() = Some(load_record(&provider_root));
                agent::SettledExec::CompletedOk(format!("{RECLAIM_CONFIRMED_MARKER}\n"))
            },
        );
        assert_eq!(outcome, ReclaimOutcome::Reclaimed);
        assert!(matches!(
            observed_phase_during_guest.into_inner(),
            Some(RecordState::Valid(Request {
                phase: Phase::Dispatched,
                generation: 2,
                ..
            }))
        ));
        assert_eq!(load_record(&provider_root), RecordState::Absent);
    }

    #[test]
    fn dispatched_timeout_or_no_effect_reply_fences_same_boot_until_boot_ends() {
        let home = TempHome::new("dispatch-fence");
        let candidate = home.candidate();
        let boot1 = owner_with(&candidate, "running", "tok-1", Some("boot-1"));
        let boot2 = owner_with(&candidate, "running", "tok-1", Some("boot-2"));
        let provider_root = init_provider_lock(&candidate);

        // 1. Delivered guest request times out (simulating kernel-blocked reclaim outliving
        //    the host response budget or worker exit).
        schedule_request(&provider_root, true, true, &boot1, 1_000).unwrap();
        let outcome = execute_reclaim_if_idle(
            &candidate,
            20_000,
            |c| Ok(owner_with(c, "running", "tok-1", Some("boot-1"))),
            |_, _| Ok(()),
            |_, _, _, _, _| agent::SettledExec::Uncertain,
        );
        assert_eq!(outcome, ReclaimOutcome::ReclaimUncertain);
        assert!(!provider_root.join(IDLE_STOP_FILE).exists());
        assert!(matches!(
            load_record(&provider_root),
            RecordState::Valid(Request {
                phase: Phase::Dispatched,
                ..
            })
        ));

        // Same-boot admission (both writable and read-only) is refused while fenced.
        let err = require_settled_for_admission(&provider_root, &boot1, true).unwrap_err();
        assert_eq!(err.code, UNCERTAIN_CODE);
        let err_ro = require_settled_for_admission(&provider_root, &boot1, false).unwrap_err();
        assert_eq!(err_ro.code, UNCERTAIN_CODE);

        // cancel_scheduled and schedule_request NEVER wipe or overwrite the dispatched fence.
        cancel_scheduled(&provider_root);
        assert!(schedule_request(&provider_root, true, true, &boot1, 25_000).is_none());
        assert!(matches!(
            load_record(&provider_root),
            RecordState::Valid(Request {
                phase: Phase::Dispatched,
                ..
            })
        ));

        // Worker retry on the same boot refuses to replay and keeps the fence.
        let retry = execute_reclaim_if_idle(
            &candidate,
            30_000,
            |c| Ok(owner_with(c, "running", "tok-1", Some("boot-1"))),
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("must not replay an unsettled dispatched reclaim"),
        );
        assert_eq!(retry, ReclaimOutcome::ReclaimUncertain);

        // Once the boot ends (stop/restart onto boot-2), admission clears the stale fence.
        require_settled_for_admission(&provider_root, &boot2, true).unwrap();
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // 2. Affirmative marker required: an empty/no-effect Ok reply does NOT count as Reclaimed
        //    and leaves the same-boot fence armed until boot ends.
        schedule_request(&provider_root, true, true, &boot2, 40_000).unwrap();
        let no_effect = execute_reclaim_if_idle(
            &candidate,
            60_000,
            |c| Ok(owner_with(c, "running", "tok-1", Some("boot-2"))),
            |_, _| Ok(()),
            |_, _, _, _, _| agent::SettledExec::CompletedOk(String::new()),
        );
        assert_eq!(no_effect, ReclaimOutcome::ReclaimUncertain);
        assert_eq!(
            require_settled_for_admission(&provider_root, &boot2, true)
                .unwrap_err()
                .code,
            UNCERTAIN_CODE
        );

        // Ending the boot clears the fence cleanly.
        clear_after_boot_ended(&provider_root);
        require_settled_for_admission(&provider_root, &boot2, true).unwrap();

        // 3. Corrupt record fails closed on admission and is never overwritten by schedule/cancel.
        fs::write(request_path(&provider_root), b"{not-json").unwrap();
        fs::set_permissions(
            request_path(&provider_root),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(
            require_settled_for_admission(&provider_root, &boot2, true)
                .unwrap_err()
                .code,
            UNCERTAIN_CODE
        );
        cancel_scheduled(&provider_root);
        assert!(schedule_request(&provider_root, true, true, &boot2, 70_000).is_none());
        assert_eq!(load_record(&provider_root), RecordState::Corrupt);
    }

    #[test]
    fn post_down_read_only_inspection_preserves_scheduled_reclaim_while_admission_cancels_it() {
        let home = TempHome::new("down-inspect");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-down", Some("boot-down"));
        let provider_root = init_provider_lock(&candidate);

        // Simulate `hack down` cleanup transitioning live -> idle and scheduling reclaim.
        let scheduled = schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        assert_eq!(scheduled.phase, Phase::Scheduled);
        assert_eq!(
            require_settled_for_admission(&provider_root, &running, false)
                .unwrap_err()
                .code,
            "memory_return_pending"
        );

        // Simulate `hack down`'s final read-only `graph inspect` (`OwnedGuest::connect_cleanup`,
        // `enforce_budget == false`): it acquires the provider lease, calls `on_connect(..., false)`,
        // and drops with `had_live_runs_at_connect == false`.
        {
            let _inspect_lock = state::Lock::acquire_existing(&provider_root).unwrap();
            on_connect(&provider_root, &running, false).unwrap();
            assert!(schedule_request(&provider_root, false, true, &running, 1_200).is_none());
        }
        // Scheduled reclaim MUST still be intact after plain `hack down`'s final inspection!
        assert_eq!(load_record(&provider_root), RecordState::Valid(scheduled));

        // After the 15-second grace period on the idle boot, reclaim runs and succeeds.
        let outcome = execute_reclaim_if_idle(
            &candidate,
            16_000,
            |c| Ok(owner_with(c, "running", "tok-down", Some("boot-down"))),
            |_, _| Ok(()),
            |_, _, _, _, _| {
                agent::SettledExec::CompletedOk(format!("{RECLAIM_CONFIRMED_MARKER}\n"))
            },
        );
        assert_eq!(outcome, ReclaimOutcome::Reclaimed);

        // Contrast: admitting new work (`OwnedGuest::connect`, `enforce_budget == true`)
        // immediately cancels a pending `Scheduled` reclaim so the new project starts unimpeded.
        schedule_request(&provider_root, true, true, &running, 20_000).unwrap();
        on_connect(&provider_root, &running, true).unwrap();
        assert_eq!(load_record(&provider_root), RecordState::Absent);
    }

    #[test]
    fn post_down_stop_is_bound_to_the_reclaim_and_cancelled_by_new_work() {
        let home = TempHome::new("stop");
        let candidate = home.candidate();
        let root = init_provider_lock(&candidate);
        let owner = owner_with(&candidate, "running", "owner", Some("boot"));
        let reclaim = || {
            schedule_request(&root, true, true, &owner, 0).unwrap();
            let mut stop = None;
            let outcome = execute_scheduled_reclaim_with_stats(
                &candidate,
                &mut stop,
                DELAY_MS,
                |_| Ok(owner.clone()),
                |_, _| Ok(()),
                |_, _, _| None,
                |_, _, _, _, _| agent::SettledExec::CompletedOk(RECLAIM_CONFIRMED_MARKER.into()),
            );
            assert_eq!(outcome, ReclaimOutcome::Reclaimed);
            stop.unwrap()
        };
        let first = reclaim();
        // Inspection leaves the timer alone. A start can take the lease during the wait
        // and cancel even before writing a receipt, including just after the last poll.
        on_connect(&root, &owner, false).unwrap();
        first.check(&root, &owner).unwrap();
        assert_eq!(cancel_for_start(&candidate), StartHold::Cancelled);
        assert!(!first.pending(&root));
        let second = reclaim();
        assert!(first.check(&root, &owner).is_err());
        second.check(&root, &owner).unwrap();
        for changed in [
            owner_with(&candidate, "running", "other", Some("boot")),
            owner_with(&candidate, "running", "owner", Some("later")),
            owner_with(&candidate, "stopped", "owner", Some("boot")),
        ] {
            assert!(second.check(&root, &changed).is_err());
        }
        assert_eq!(
            require_settled_for_admission(&root, &owner, false)
                .unwrap_err()
                .code,
            "memory_return_pending"
        );
        assert!(second.pending(&root));
        on_connect(&root, &owner, true).unwrap();
        assert!(!second.pending(&root));
        second.wait(&candidate, IDLE_STOP_DELAY);
        let third = reclaim();
        let mut fence = third.request.clone();
        fence.phase = Phase::Dispatched;
        write_request(&root, &fence).unwrap();
        assert!(third.check(&root, &owner).is_err());
        assert_eq!(load_record(&root), RecordState::Valid(fence));
        fs::write(request_path(&root), "corrupt").unwrap();
        assert!(third.check(&root, &owner).is_err());
        assert_eq!(
            require_settled_for_admission(&root, &owner, false)
                .unwrap_err()
                .code,
            UNCERTAIN_CODE
        );
    }

    #[test]
    fn start_during_reclaim_vetoes_stop_without_removing_dispatch_fence() {
        let home = TempHome::new("stop-dispatch");
        let candidate = home.candidate();
        let root = init_provider_lock(&candidate);
        let owner = owner_with(&candidate, "running", "owner", Some("boot"));
        schedule_request(&root, true, true, &owner, 0).unwrap();
        let mut stop = None;
        let outcome = execute_scheduled_reclaim_with_stats(
            &candidate,
            &mut stop,
            DELAY_MS,
            |_| Ok(owner.clone()),
            |_, _| Ok(()),
            |_, _, _| None,
            |_, _, _, _, _| {
                assert_eq!(cancel_for_start(&candidate), StartHold::Cancelled);
                assert!(matches!(
                    load_record(&root),
                    RecordState::Valid(Request {
                        phase: Phase::Dispatched,
                        ..
                    })
                ));
                agent::SettledExec::CompletedOk(RECLAIM_CONFIRMED_MARKER.into())
            },
        );
        assert_eq!(outcome, ReclaimOutcome::Reclaimed);
        assert!(stop.is_none());
        assert_eq!(load_record(&root), RecordState::Absent);
    }

    #[test]
    fn idle_stop_rechecks_sleeping_projects_under_the_stop_lease() {
        let home = TempHome::new("stop-sleep");
        let candidate = home.candidate();
        let root = init_provider_lock(&candidate);
        use crate::provider::Profile;
        #[cfg(not(target_os = "macos"))]
        let alias_dir = state::LinuxTestAliasDir::new();
        #[cfg(not(target_os = "macos"))]
        let mut owner = Owner::create_in_alias_dir_for_test(
            &candidate,
            Profile::Development,
            None,
            Default::default(),
            None,
            None,
            &alias_dir,
        )
        .unwrap();
        #[cfg(target_os = "macos")]
        let mut owner =
            Owner::create(&candidate, Profile::Development, None, Default::default()).unwrap();
        owner.phase = "running".into();
        owner.guest_boot_id = Some("boot".into());
        owner.save(&candidate).unwrap();
        let request = schedule_request(&root, true, true, &owner, 0).unwrap();
        cancel_scheduled(&root);
        let stop = IdleStop::reserve(&root, request.clone()).unwrap();
        let build = hold_build_lock(&candidate);
        assert_eq!(stop.stop(&candidate).err().unwrap().code, "provider_busy");
        stop.wait(&candidate, Duration::ZERO);
        assert!(!root.join(IDLE_STOP_FILE).exists());
        drop(build);
        let stop = IdleStop::reserve(&root, request).unwrap();
        for phase in [
            "sleep-intent",
            "sleeping",
            "wake-intent",
            "reconciled-cleanup-only",
            "ready-observed",
        ] {
            write_compose_run(&candidate, "a", phase);
            assert_eq!(
                stop.stop(&candidate).err().unwrap().code,
                pool_users::POOL_IN_USE,
                "{phase}"
            );
        }
        cancel_for_start(&candidate);
        assert_eq!(
            stop.stop(&candidate).err().unwrap().code,
            "idle_stop_cancelled"
        );
        fs::remove_file(owner.short_home).unwrap();
    }

    #[test]
    fn start_cancels_memory_return_without_leaving_a_vmm_idle_monitor() {
        let home = TempHome::new("start-no-monitor");
        let candidate = home.candidate();
        let provider_root = init_provider_lock(&candidate);
        let mut running = owner_with(&candidate, "running", "tok-s", Some("boot-s"));
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        assert_eq!(cancel_for_start(&candidate), StartHold::Cancelled);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        for policy in [
            None,
            Some(state::ReclamationPolicy::default()),
            Some(state::ReclamationPolicy {
                enabled: true,
                idle_minutes: Some(2),
            }),
        ] {
            running.reclamation = policy;
            let command = super::super::backend::hack_vmm_cli::build_command(
                &candidate,
                &running,
                Path::new("/fixture/hack-vmm"),
                None,
            );
            let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
            assert_eq!(
                env[std::ffi::OsStr::new("SMOLVM_IDLE_RECLAIM")],
                Some(std::ffi::OsStr::new("0"))
            );
        }
    }

    #[test]
    fn effect_boundary_skips_when_second_project_exec_session_or_build_is_active_with_free_lease() {
        let home = TempHome::new("active-work");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-a", Some("boot-a"));
        let provider_root = init_provider_lock(&candidate);

        // 1. Live second project (e.g., an I/O-bound service sitting at 0% CPU).
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        write_compose_run(&candidate, "b", "ready-observed");
        let outcome = execute_reclaim_if_idle(
            &candidate,
            16_000,
            |c| Ok(owner_with(c, "running", "tok-a", Some("boot-a"))),
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("must not reclaim while Project B is live"),
        );
        assert_eq!(outcome, ReclaimOutcome::SkippedNotIdle);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        fs::remove_dir_all(candidate.state_root.join("run/graphs")).unwrap();

        // 2. Open interactive exec session receipt while the provider lease itself is free.
        schedule_request(&provider_root, true, true, &running, 20_000).unwrap();
        let sessions_dir = candidate.state_root.join("run/exec-sessions");
        state::private_directory(&sessions_dir).unwrap();
        let session_receipt = sessions_dir.join("session-1.json");
        state::write(&session_receipt, &serde_json::json!({ "session": "1" })).unwrap();
        let outcome = execute_reclaim_if_idle(
            &candidate,
            36_000,
            |c| Ok(owner_with(c, "running", "tok-a", Some("boot-a"))),
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("must not reclaim while an exec session is open"),
        );
        assert_eq!(outcome, ReclaimOutcome::SkippedNotIdle);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        fs::remove_file(&session_receipt).unwrap();

        // 3. Held image build fence (`run/image-builds/active.lock`) while provider lease is free.
        schedule_request(&provider_root, true, true, &running, 40_000).unwrap();
        let build_lock_file = hold_build_lock(&candidate);
        let outcome = execute_reclaim_if_idle(
            &candidate,
            56_000,
            |c| Ok(owner_with(c, "running", "tok-a", Some("boot-a"))),
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("must not reclaim while an image build fence is held"),
        );
        assert_eq!(outcome, ReclaimOutcome::SkippedNotIdle);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        drop(build_lock_file);
    }

    fn hold_build_lock(candidate: &Candidate) -> File {
        let builds_dir = candidate.state_root.join("run/image-builds");
        state::private_directory(&builds_dir).unwrap();
        let build_lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(builds_dir.join("active.lock"))
            .unwrap();
        // SAFETY: `build_lock_file` is an open file descriptor owned by this scope.
        assert_eq!(
            unsafe { libc::flock(build_lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        build_lock_file
    }

    #[test]
    fn effect_boundary_defers_when_provider_lease_is_busy_and_honors_cancellation() {
        let home = TempHome::new("busy-cancel");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-b", Some("boot-b"));
        let provider_root = init_provider_lock(&candidate);
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();

        // Hold provider lease (simulating concurrent `hack up` or `hack build`).
        let held_lock = state::Lock::acquire_existing(&provider_root).unwrap();
        let outcome = execute_reclaim_if_idle(
            &candidate,
            20_000,
            |c| Ok(owner_with(c, "running", "tok-b", Some("boot-b"))),
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("must not touch guest while provider lease is held"),
        );
        assert_eq!(outcome, ReclaimOutcome::DeferredBusy);
        assert!(matches!(
            load_record(&provider_root),
            RecordState::Valid(Request {
                phase: Phase::Scheduled,
                ..
            })
        ));

        // Lease holder cancels pending scheduled reclaim (as admission does).
        cancel_scheduled(&provider_root);
        drop(held_lock);

        let outcome = execute_reclaim_if_idle(
            &candidate,
            20_000,
            |c| Ok(owner_with(c, "running", "tok-b", Some("boot-b"))),
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("cancelled request must not touch guest"),
        );
        assert_eq!(outcome, ReclaimOutcome::Cancelled);
    }

    // HACK-3457: a start whose owner has not yet journaled its run is invisible to the
    // worker's idle recheck, so the start cancels a scheduled reclaim as its first step.
    #[test]
    fn a_start_cancels_a_scheduled_reclaim_the_worker_cannot_see_yet() {
        let home = TempHome::new("start-hold");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-s", Some("boot-s"));
        let load = |c: &Candidate| Ok(owner_with(c, "running", "tok-s", Some("boot-s")));

        // No pool state yet: nothing to cancel, nothing created.
        assert_eq!(cancel_for_start(&candidate), StartHold::NonePending);
        let provider_root = init_provider_lock(&candidate);
        assert_eq!(cancel_for_start(&candidate), StartHold::NonePending);

        // The gap: with a start in its frontend (no journal yet), the due worker sees an
        // idle pool and dispatches the reclaim under it.
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        let dispatched = std::cell::Cell::new(false);
        let outcome = execute_reclaim_if_idle(
            &candidate,
            20_000,
            load,
            |_, _| Ok(()),
            |_, _, _, _, _| {
                dispatched.set(true);
                agent::SettledExec::CompletedOk(RECLAIM_CONFIRMED_MARKER.to_owned())
            },
        );
        assert_eq!(outcome, ReclaimOutcome::Reclaimed);
        assert!(dispatched.get());

        // The start's first step cancels it under the lease; the worker then has nothing.
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        assert_eq!(cancel_for_start(&candidate), StartHold::Cancelled);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        let outcome = execute_reclaim_if_idle(
            &candidate,
            20_000,
            load,
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("a cancelled reclaim must not touch the guest"),
        );
        assert_eq!(outcome, ReclaimOutcome::Cancelled);

        // A held lease is never waited for, and the scheduled request stays for the
        // holder (or the start's own owner connection) to settle.
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        let held = state::Lock::acquire_existing(&provider_root).unwrap();
        assert_eq!(cancel_for_start(&candidate), StartHold::Busy);
        assert!(scheduled(&provider_root));
        drop(held);

        // A dispatched reclaim began before this start: its fence is kept for admission.
        let fence = Request {
            phase: Phase::Dispatched,
            ..schedule_request(&provider_root, true, true, &running, 1_000).unwrap()
        };
        write_request(&provider_root, &fence).unwrap();
        assert_eq!(cancel_for_start(&candidate), StartHold::NonePending);
        assert_eq!(load_record(&provider_root), RecordState::Valid(fence));
    }

    #[test]
    fn effect_boundary_skips_mismatched_owner_or_boot_and_dead_provider() {
        let home = TempHome::new("stale-owner");
        let candidate = home.candidate();
        let boot1 = owner_with(&candidate, "running", "tok-1", Some("boot-1"));
        let provider_root = init_provider_lock(&candidate);

        // Pool rebooted to boot-2 before reclaim fired.
        schedule_request(&provider_root, true, true, &boot1, 1_000).unwrap();
        assert_eq!(
            execute_reclaim_if_idle(
                &candidate,
                20_000,
                |c| Ok(owner_with(c, "running", "tok-1", Some("boot-2"))),
                |_, _| Ok(()),
                |_, _, _, _, _| panic!("stale boot must not reclaim"),
            ),
            ReclaimOutcome::SkippedStaleOwner
        );

        // Same boot, but live provider verification fails.
        let boot2 = owner_with(&candidate, "running", "tok-1", Some("boot-2"));
        schedule_request(&provider_root, true, true, &boot2, 20_000).unwrap();
        assert_eq!(
            execute_reclaim_if_idle(
                &candidate,
                40_000,
                |c| Ok(owner_with(c, "running", "tok-1", Some("boot-2"))),
                |_, _| Err(CandidateError::new("runtime_not_running", "gone")),
                |_, _, _, _, _| panic!("unverified provider must not reclaim"),
            ),
            ReclaimOutcome::SkippedStaleOwner
        );
    }

    #[test]
    fn reclaim_script_requires_sync_identity_and_writable_knob_for_affirmative_marker() {
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let root = crate::private_test_root(&parent, "reclaim-script");
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());

        let owner = root.join("owner");
        let boot = root.join("boot");
        let drop_caches = root.join("drop_caches");
        let compact = root.join("compact");
        fs::write(&owner, "owner-tok\n").unwrap();
        fs::write(&boot, "boot-xyz\n").unwrap();
        fs::write(&drop_caches, "").unwrap();
        fs::write(&compact, "").unwrap();

        let script = RECLAIM_SCRIPT
            .replace(
                "owner_file=/storage/.hack-local-owner",
                &format!("owner_file={}", owner.display()),
            )
            .replace(
                "boot_file=/proc/sys/kernel/random/boot_id",
                &format!("boot_file={}", boot.display()),
            )
            .replace(
                "drop_caches_file=/proc/sys/vm/drop_caches",
                &format!("drop_caches_file={}", drop_caches.display()),
            )
            .replace(
                "compact_file=/proc/sys/vm/compact_memory",
                &format!("compact_file={}", compact.display()),
            );

        // 1. Mismatched owner or boot exits with GUEST_IDENTITY_REFUSED (86), emits no marker,
        //    and touches nothing.
        let wrong = std::process::Command::new("/bin/sh")
            .args(["-c", &script, "reclaim", "wrong-owner", "boot-xyz"])
            .output()
            .unwrap();
        assert_eq!(
            wrong.status.code(),
            Some(agent::GUEST_IDENTITY_REFUSED as i32),
            "mismatched identity must exit with GUEST_IDENTITY_REFUSED (86)"
        );
        assert!(wrong.stdout.is_empty());
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "");

        // 2. Failing `sync` exits 2 before writing drop_caches or compact_memory.
        let fail_bin = root.join("fail-bin");
        fs::create_dir_all(&fail_bin).unwrap();
        let fail_sync = fail_bin.join("sync");
        fs::write(&fail_sync, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&fail_sync, fs::Permissions::from_mode(0o755)).unwrap();
        let failed = std::process::Command::new("/bin/sh")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    fail_bin.display(),
                    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
                ),
            )
            .args(["-c", &script, "reclaim", "owner-tok", "boot-xyz"])
            .output()
            .unwrap();
        assert_eq!(
            failed.status.code(),
            Some(2),
            "failing sync must exit 2 before touching knobs"
        );
        assert!(failed.stdout.is_empty());
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "");

        // 3. Missing `sync` in PATH exits 2 before writing drop_caches or compact_memory.
        let empty_bin = root.join("empty-bin");
        fs::create_dir_all(&empty_bin).unwrap();
        let cat_path = if Path::new("/bin/cat").exists() {
            "/bin/cat"
        } else {
            "/usr/bin/cat"
        };
        std::os::unix::fs::symlink(cat_path, empty_bin.join("cat")).unwrap();
        let missing = std::process::Command::new("/bin/sh")
            .env("PATH", &empty_bin)
            .args(["-c", &script, "reclaim", "owner-tok", "boot-xyz"])
            .output()
            .unwrap();
        assert_eq!(
            missing.status.code(),
            Some(2),
            "missing sync must exit 2 before touching knobs"
        );
        assert!(missing.stdout.is_empty());
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "");

        // 4. Neither kernel knob writable exits 4 and never emits the success marker.
        let ok_bin = root.join("ok-bin");
        fs::create_dir_all(&ok_bin).unwrap();
        let sync_log = root.join("sync.log");
        let ok_sync = ok_bin.join("sync");
        fs::write(
            &ok_sync,
            format!("#!/bin/sh\nprintf 'sync\\n' >> '{}'\n", sync_log.display()),
        )
        .unwrap();
        fs::set_permissions(&ok_sync, fs::Permissions::from_mode(0o755)).unwrap();
        let ok_path = format!(
            "{}:{}",
            ok_bin.display(),
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
        );
        let ro_script = script
            .replace(
                &format!("drop_caches_file={}", drop_caches.display()),
                &format!("drop_caches_file={}", root.join("absent-drop").display()),
            )
            .replace(
                &format!("compact_file={}", compact.display()),
                &format!("compact_file={}", root.join("absent-compact").display()),
            );
        let no_knobs = std::process::Command::new("/bin/sh")
            .env("PATH", &ok_path)
            .args(["-c", &ro_script, "reclaim", "owner-tok", "boot-xyz"])
            .output()
            .unwrap();
        assert_eq!(
            no_knobs.status.code(),
            Some(4),
            "unwritable knobs must exit 4 and never claim success"
        );
        assert!(no_knobs.stdout.is_empty());

        // 5. Working `sync` + writable knobs writes drop_caches=3 and compact_memory=1 and prints
        //    the affirmative marker without needing any guest-memory-return.sh marker file.
        fs::write(&sync_log, "").unwrap();
        let ok = std::process::Command::new("/bin/sh")
            .env("PATH", &ok_path)
            .args(["-c", &script, "reclaim", "owner-tok", "boot-xyz"])
            .output()
            .unwrap();
        assert!(ok.status.success());
        assert_eq!(
            String::from_utf8(ok.stdout).unwrap(),
            format!("{RECLAIM_CONFIRMED_MARKER}\n")
        );
        assert_eq!(fs::read_to_string(&sync_log).unwrap(), "sync\n");
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "3\n");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "1\n");
    }

    #[test]
    fn real_agent_socket_clears_fence_on_proven_terminal_or_unsent_failures_and_keeps_fence_on_uncertain()
     {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use std::os::unix::net::UnixListener;

        enum ServerAction {
            Reply(serde_json::Value),
            DisconnectAfterRead,
            HangPastDeadline,
        }

        fn run_mock_agent(socket_path: &Path, action: ServerAction) -> std::thread::JoinHandle<()> {
            let _ = fs::remove_file(socket_path);
            let listener = UnixListener::bind(socket_path).unwrap();
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut len_buf = [0u8; 4];
                if stream.read_exact(&mut len_buf).is_err() {
                    return;
                }
                let len = u32::from_be_bytes(len_buf) as usize;
                let mut req = vec![0u8; len];
                if stream.read_exact(&mut req).is_err() {
                    return;
                }
                match action {
                    ServerAction::Reply(value) => {
                        let body = serde_json::to_vec(&value).unwrap();
                        let _ = stream.write_all(&(body.len() as u32).to_be_bytes());
                        let _ = stream.write_all(&body);
                    }
                    ServerAction::DisconnectAfterRead => {
                        drop(stream);
                    }
                    ServerAction::HangPastDeadline => {
                        std::thread::sleep(Duration::from_millis(350));
                    }
                }
            })
        }

        let home = TempHome::new("real-agent-decoder");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-real", Some("boot-real"));
        let provider_root = init_provider_lock(&candidate);
        struct SockDir(PathBuf);
        impl Drop for SockDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let sock_dir = SockDir(crate::private_test_root(Path::new("/tmp"), "mr"));
        let sock_path = sock_dir.0.join("a.sock");

        // 1. Completed exit-4 (neither reclaim knob writable) clears the fence and keeps same-boot
        //    admission open.
        let server = run_mock_agent(
            &sock_path,
            ServerAction::Reply(serde_json::json!({"status": "completed", "exit_code": 4})),
        );
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        let exit4 = execute_reclaim_if_idle(
            &candidate,
            20_000,
            |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                agent::exec_settled_until(&sock_path, script, args, deadline)
            },
        );
        server.join().unwrap();
        assert_eq!(exit4, ReclaimOutcome::SkippedFailed);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        require_settled_for_admission(&provider_root, &running, true).unwrap();

        // 2. Completed exit-2 (pre-effect `sync` failure) clears the fence and allows admission.
        let server = run_mock_agent(
            &sock_path,
            ServerAction::Reply(serde_json::json!({"status": "completed", "exit_code": 2})),
        );
        schedule_request(&provider_root, true, true, &running, 21_000).unwrap();
        let exit2 = execute_reclaim_if_idle(
            &candidate,
            40_000,
            |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                agent::exec_settled_until(&sock_path, script, args, deadline)
            },
        );
        server.join().unwrap();
        assert_eq!(exit2, ReclaimOutcome::SkippedFailed);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        require_settled_for_admission(&provider_root, &running, true).unwrap();

        // 3. Completed exit-86 (identity mismatch) clears the fence and returns SkippedStaleOwner.
        let server = run_mock_agent(
            &sock_path,
            ServerAction::Reply(serde_json::json!({
                "status": "completed",
                "exit_code": agent::GUEST_IDENTITY_REFUSED
            })),
        );
        schedule_request(&provider_root, true, true, &running, 41_000).unwrap();
        let exit86 = execute_reclaim_if_idle(
            &candidate,
            60_000,
            |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                agent::exec_settled_until(&sock_path, script, args, deadline)
            },
        );
        server.join().unwrap();
        assert_eq!(exit86, ReclaimOutcome::SkippedStaleOwner);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        require_settled_for_admission(&provider_root, &running, true).unwrap();

        // 4. Known pre-send socket failure (socket absent) clears the fence and allows admission.
        let missing_sock = sock_dir.0.join("missing.sock");
        schedule_request(&provider_root, true, true, &running, 61_000).unwrap();
        let unsent = execute_reclaim_if_idle(
            &candidate,
            80_000,
            |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                agent::exec_settled_until(&missing_sock, script, args, deadline)
            },
        );
        assert_eq!(unsent, ReclaimOutcome::SkippedNotSent);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        require_settled_for_admission(&provider_root, &running, true).unwrap();

        // 5. Affirmative completed exit-0 with marker succeeds and clears the fence.
        let server = run_mock_agent(
            &sock_path,
            ServerAction::Reply(serde_json::json!({
                "status": "completed",
                "exit_code": 0,
                "stdout": STANDARD.encode(format!("{RECLAIM_CONFIRMED_MARKER}\n"))
            })),
        );
        schedule_request(&provider_root, true, true, &running, 81_000).unwrap();
        let reclaimed = execute_reclaim_if_idle(
            &candidate,
            100_000,
            |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                agent::exec_settled_until(&sock_path, script, args, deadline)
            },
        );
        server.join().unwrap();
        assert_eq!(reclaimed, ReclaimOutcome::Reclaimed);
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // 6. Post-send disconnect keeps `phase = "dispatched"` and refuses same-boot admission.
        let server = run_mock_agent(&sock_path, ServerAction::DisconnectAfterRead);
        schedule_request(&provider_root, true, true, &running, 101_000).unwrap();
        let disconnected = execute_reclaim_if_idle(
            &candidate,
            120_000,
            |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                agent::exec_settled_until(&sock_path, script, args, deadline)
            },
        );
        server.join().unwrap();
        assert_eq!(disconnected, ReclaimOutcome::ReclaimUncertain);
        assert_eq!(
            require_settled_for_admission(&provider_root, &running, true)
                .unwrap_err()
                .code,
            UNCERTAIN_CODE
        );
        clear_after_boot_ended(&provider_root);

        // 7. Post-send timeout keeps `phase = "dispatched"` and refuses same-boot admission.
        let server = run_mock_agent(&sock_path, ServerAction::HangPastDeadline);
        schedule_request(&provider_root, true, true, &running, 121_000).unwrap();
        let timed_out = execute_reclaim_if_idle(
            &candidate,
            140_000,
            |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
            |_, _| Ok(()),
            |_, _, script, args, _| {
                agent::exec_settled_until(
                    &sock_path,
                    script,
                    args,
                    Instant::now() + Duration::from_millis(120),
                )
            },
        );
        server.join().unwrap();
        assert_eq!(timed_out, ReclaimOutcome::ReclaimUncertain);
        assert_eq!(
            require_settled_for_admission(&provider_root, &running, true)
                .unwrap_err()
                .code,
            UNCERTAIN_CODE
        );
        clear_after_boot_ended(&provider_root);

        // 8. Non-`"completed"` agent status, SmolVM guest-agent timeout (`exit_code: 124`), and
        //    signal exit (>= 128, e.g. 137 after SIGKILL) keep `phase = "dispatched"` and refuse
        //    same-boot admission.
        for reply in [
            serde_json::json!({"status": "error", "exit_code": 1}),
            serde_json::json!({"status": "completed", "exit_code": agent::GUEST_EXEC_TIMED_OUT}),
            serde_json::json!({"status": "completed", "exit_code": 137}),
        ] {
            let server = run_mock_agent(&sock_path, ServerAction::Reply(reply));
            schedule_request(&provider_root, true, true, &running, 141_000).unwrap();
            let uncertain = execute_reclaim_if_idle(
                &candidate,
                160_000,
                |c| Ok(owner_with(c, "running", "tok-real", Some("boot-real"))),
                |_, _| Ok(()),
                |_, _, script, args, deadline| {
                    agent::exec_settled_until(&sock_path, script, args, deadline)
                },
            );
            server.join().unwrap();
            assert_eq!(uncertain, ReclaimOutcome::ReclaimUncertain);
            assert_eq!(
                require_settled_for_admission(&provider_root, &running, true)
                    .unwrap_err()
                    .code,
                UNCERTAIN_CODE
            );
            clear_after_boot_ended(&provider_root);
        }
    }

    #[test]
    fn runtime_down_clears_dispatched_memory_return_fence_so_admission_recovers() {
        let home = TempHome::new("down-clears-fence");
        let candidate = home.candidate();
        let provider_root = init_provider_lock(&candidate);
        let provider_home = provider_root.join("home");
        state::private_directory(&provider_home).unwrap();

        let suffix = format!("{:08x}1378", std::process::id());
        let token = format!("{suffix}abcdef0123456789abcd");
        #[cfg(not(target_os = "macos"))]
        let _alias_dir = state::LinuxTestAliasDir::new();
        #[cfg(not(target_os = "macos"))]
        let short_home = _alias_dir.path().join(format!("hkl-{suffix}"));
        #[cfg(target_os = "macos")]
        let short_home = PathBuf::from(format!("/private/tmp/hkl-{suffix}"));
        struct AliasGuard(PathBuf);
        impl Drop for AliasGuard {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }
        let _ = fs::remove_file(&short_home);
        std::os::unix::fs::symlink(&provider_home, &short_home).unwrap();
        let _alias_guard = AliasGuard(short_home.clone());

        let stopped_owner: Owner = serde_json::from_value(serde_json::json!({
            "version": 1,
            "checkout": candidate.checkout,
            "token": token,
            "machine": format!("hack-{suffix}"),
            "short_home": short_home,
            "created": true,
            "phase": "stopped",
            "process": null,
            "storage": null,
            "overlay": null,
            "guest_boot_id": "boot-rec",
            "daemon_pid": null,
            "daemon_start": null,
            "rootfs_digest": null
        }))
        .unwrap();
        stopped_owner.save(&candidate).unwrap();
        let dispatched = Request {
            version: REQUEST_VERSION,
            phase: Phase::Dispatched,
            owner_token: token,
            guest_boot_id: "boot-rec".into(),
            generation: 1,
            due_unix_ms: 16_000,
            post_start_run: None,
        };
        write_request(&provider_root, &dispatched).unwrap();
        assert_eq!(
            require_settled_for_admission(&provider_root, &stopped_owner, true)
                .unwrap_err()
                .code,
            UNCERTAIN_CODE
        );

        // `runtime down --json` (`lifecycle::down(..., LiveRuns::Refuse)`) is the exact command
        // reported by `nativeMemoryReturnUncertainMessage`; verify it clears the fence cleanly.
        let status = super::super::down(&candidate, super::super::LiveRuns::Refuse).unwrap();
        assert_eq!(status.phase, "stopped");
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        require_settled_for_admission(&provider_root, &stopped_owner, true).unwrap();
    }

    #[test]
    fn guest_memory_return_daemon_keeps_pure_foreground_sleep_without_pid_signals() {
        let daemon = include_str!("../guest-memory-return.sh");
        assert!(
            !daemon.contains("kill "),
            "passive guest daemon must never signal numeric PIDs"
        );
        assert!(
            !daemon.contains("trap "),
            "passive guest daemon must not rely on USR1 signal traps"
        );
        assert!(
            daemon.contains("sleep \"$window_seconds\""),
            "passive guest daemon must keep simple foreground sleep"
        );
        assert!(
            daemon.contains("window_seconds=10\n") && daemon.contains("quiet_windows=3\n"),
            "passive guest daemon must compact after 30 s (3 x 10 s) of sustained quiet"
        );
    }

    #[test]
    fn cold_phase_reclaim_fences_dispatch_skips_busy_or_active_and_preserves_uncertainty() {
        let home = TempHome::new("cold-phase");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-c", Some("boot-c"));
        let provider_root = init_provider_lock(&candidate);

        // 1. Busy lease defers cleanly without touching disk or guest.
        let held = state::Lock::acquire_existing(&provider_root).unwrap();
        assert_eq!(
            execute_cold_phase_reclaim_if_idle(
                &candidate,
                10_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _, _, _| panic!("must not call guest when lease is busy"),
            ),
            ReclaimOutcome::DeferredBusy
        );
        drop(held);

        // 2. Active project run skips cleanly (never operates across projects).
        write_compose_run(&candidate, "a", "ready-observed");
        assert_eq!(
            execute_cold_phase_reclaim_if_idle(
                &candidate,
                10_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _, _, _| panic!("must not reclaim cold phase while a project is live"),
            ),
            ReclaimOutcome::SkippedNotIdle
        );
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        fs::remove_dir_all(candidate.state_root.join("run/graphs")).unwrap();

        // 3. Active build fence skips cleanly.
        let build_fence = super::super::super::image_build::image_fence(&candidate, libc::LOCK_SH)
            .expect("shared build fence");
        assert_eq!(
            execute_cold_phase_reclaim_if_idle(
                &candidate,
                10_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _, _, _| panic!("must not reclaim cold phase while a build is active"),
            ),
            ReclaimOutcome::SkippedNotIdle
        );
        drop(build_fence);

        // 4. Quiescent pool writes durable Dispatched fence BEFORE RPC and clears on confirmation.
        let saw_dispatched_before_rpc = RefCell::new(false);
        let outcome = execute_cold_phase_reclaim_if_idle(
            &candidate,
            12_000,
            |_| Ok(running.clone()),
            |_, _| Ok(()),
            |_, _, script, args, _| {
                assert_eq!(script, PAGE_CACHE_RECLAIM_SCRIPT);
                assert_eq!(args, ["tok-c", "boot-c"]);
                if let RecordState::Valid(rec) = load_record(&provider_root) {
                    *saw_dispatched_before_rpc.borrow_mut() =
                        rec.phase == Phase::Dispatched && rec.post_start_run.is_none();
                }
                agent::SettledExec::CompletedOk(format!("{RECLAIM_CONFIRMED_MARKER}\n"))
            },
        );
        assert_eq!(outcome, ReclaimOutcome::Reclaimed);
        assert!(*saw_dispatched_before_rpc.borrow());
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // 5. Uncertain guest outcome retains same-boot Dispatched fence and blocks admission.
        let uncertain = execute_cold_phase_reclaim_if_idle(
            &candidate,
            20_000,
            |_| Ok(running.clone()),
            |_, _| Ok(()),
            |_, _, _, _, _| agent::SettledExec::Uncertain,
        );
        assert_eq!(uncertain, ReclaimOutcome::ReclaimUncertain);
        assert_eq!(
            require_settled_for_admission(&provider_root, &running, true)
                .unwrap_err()
                .code,
            UNCERTAIN_CODE
        );
        // A second cold-phase reclaim on the same boot must never overwrite the unsettled fence.
        assert_eq!(
            execute_cold_phase_reclaim_if_idle(
                &candidate,
                25_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _, _, _| panic!("must not replay over an unsettled dispatch fence"),
            ),
            ReclaimOutcome::ReclaimUncertain
        );
        clear_after_boot_ended(&provider_root);
        assert_eq!(load_record(&provider_root), RecordState::Absent);
    }

    #[test]
    fn post_start_experiment_is_opt_in_single_project_psi_gated_and_one_shot() {
        assert!(!parse_experiment_enabled(""));
        assert!(!parse_experiment_enabled("0"));
        assert!(!parse_experiment_enabled("false"));
        assert!(!parse_experiment_enabled("no"));
        assert!(parse_experiment_enabled("1"));
        assert!(parse_experiment_enabled("true"));

        let home = TempHome::new("post-start");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-p", Some("boot-p"));
        let provider_root = init_provider_lock(&candidate);
        let run_a = "a".repeat(32);

        // Invalid run ID is rejected.
        assert!(
            schedule_post_start_request(&provider_root, true, Some("not-hex"), &running, 1_000)
                .is_none()
        );

        // Schedule binds run_a with 20s settle delay.
        write_compose_run(&candidate, "a", "ready-observed");
        let scheduled =
            schedule_post_start_request(&provider_root, true, Some(&run_a), &running, 1_000)
                .expect("post-start request scheduled");
        assert_eq!(scheduled.post_start_run.as_deref(), Some(run_a.as_str()));
        assert_eq!(scheduled.due_unix_ms, 1_000 + POST_START_DELAY_MS);

        // Before deadline -> WaitUntil.
        assert_eq!(
            execute_scheduled_reclaim_with_stats(
                &candidate,
                &mut None,
                10_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _| panic!("must not probe stats before deadline"),
                |_, _, _, _, _| panic!("must not reclaim before deadline"),
            ),
            ReclaimOutcome::WaitUntil(1_000 + POST_START_DELAY_MS)
        );

        let healthy_stats = hack_vm_protocol::client::MemoryStats {
            total_kib: 6_000_000,
            available_kib: 5_500_000,
            free_kib: 5_100_000,
            buffers_kib: 12_000,
            cached_kib: 300_000,
            reclaimable_kib: 6_000,
            psi_some_avg10_x100: 0,
            psi_full_avg10_x100: 0,
        };

        // Non-zero guest PSI skips without writing Dispatched or calling guest.
        let psi_stats = hack_vm_protocol::client::MemoryStats {
            psi_some_avg10_x100: 25,
            ..healthy_stats
        };
        assert_eq!(
            execute_scheduled_reclaim_with_stats(
                &candidate,
                &mut None,
                25_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _| Some(psi_stats),
                |_, _, _, _, _| panic!("must not reclaim under guest memory pressure"),
            ),
            ReclaimOutcome::SkippedPressure
        );
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // Low cache (< 128 MiB) skips cleanly without mutating guest.
        schedule_post_start_request(&provider_root, true, Some(&run_a), &running, 30_000).unwrap();
        let lean_stats = hack_vm_protocol::client::MemoryStats {
            cached_kib: 64 * 1024,
            buffers_kib: 4 * 1024,
            ..healthy_stats
        };
        assert_eq!(
            execute_scheduled_reclaim_with_stats(
                &candidate,
                &mut None,
                55_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _| Some(lean_stats),
                |_, _, _, _, _| panic!("must not reclaim when cache is already lean"),
            ),
            ReclaimOutcome::SkippedPressure
        );
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // Second project starting disqualifies cross-project post-start reclaim.
        schedule_post_start_request(&provider_root, true, Some(&run_a), &running, 60_000).unwrap();
        write_compose_run(&candidate, "b", "ready-observed");
        assert_eq!(
            execute_scheduled_reclaim_with_stats(
                &candidate,
                &mut None,
                85_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _| panic!("must not probe guest when second project is active"),
                |_, _, _, _, _| panic!("must not reclaim across projects"),
            ),
            ReclaimOutcome::SkippedNotIdle
        );
        assert_eq!(load_record(&provider_root), RecordState::Absent);
        fs::remove_dir_all(candidate.state_root.join("run/graphs").join("b".repeat(32))).unwrap();

        // Sleeping run disqualifies post-start reclaim (preserves wake path).
        schedule_post_start_request(&provider_root, true, Some(&run_a), &running, 90_000).unwrap();
        write_compose_run(&candidate, "a", "sleeping");
        assert_eq!(
            execute_scheduled_reclaim_with_stats(
                &candidate,
                &mut None,
                115_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _| panic!("must not probe guest for a sleeping run"),
                |_, _, _, _, _| panic!("must not reclaim a sleeping run"),
            ),
            ReclaimOutcome::SkippedNotIdle
        );
        write_compose_run(&candidate, "a", "ready-observed");

        // Start hold cancels scheduled post-start reclaim before a new start touches the VM.
        schedule_post_start_request(&provider_root, true, Some(&run_a), &running, 120_000).unwrap();
        assert_eq!(cancel_for_start(&candidate), StartHold::Cancelled);
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // Sole ready run with zero PSI and >= 128 MiB cache runs PAGE_CACHE_RECLAIM_SCRIPT once.
        schedule_post_start_request(&provider_root, true, Some(&run_a), &running, 130_000).unwrap();
        let saw_dispatched = RefCell::new(false);
        assert_eq!(
            execute_scheduled_reclaim_with_stats(
                &candidate,
                &mut None,
                155_000,
                |_| Ok(running.clone()),
                |_, _| Ok(()),
                |_, _, _| Some(healthy_stats),
                |_, _, script, args, _| {
                    assert_eq!(script, PAGE_CACHE_RECLAIM_SCRIPT);
                    assert_eq!(args, ["tok-p", "boot-p"]);
                    if let RecordState::Valid(rec) = load_record(&provider_root) {
                        *saw_dispatched.borrow_mut() = rec.phase == Phase::Dispatched;
                    }
                    agent::SettledExec::CompletedOk(format!("{RECLAIM_CONFIRMED_MARKER}\n"))
                },
            ),
            ReclaimOutcome::Reclaimed
        );
        assert!(*saw_dispatched.borrow());
        assert!(!provider_root.join(IDLE_STOP_FILE).exists());
        // Strictly one-shot: record is gone and never re-arms on its own.
        assert_eq!(load_record(&provider_root), RecordState::Absent);
    }

    #[test]
    fn page_cache_reclaim_script_writes_drop_caches_1_and_compact_1() {
        let root = std::env::temp_dir().join(format!(
            "hack-page-cache-script-{}-{}",
            std::process::id(),
            crate::next_test_scratch()
        ));
        fs::create_dir_all(&root).unwrap();
        let owner_file = root.join("owner");
        let boot_file = root.join("boot_id");
        let drop_caches = root.join("drop_caches");
        let compact_memory = root.join("compact_memory");
        fs::write(&owner_file, "tok-1\n").unwrap();
        fs::write(&boot_file, "boot-1\n").unwrap();
        fs::write(&drop_caches, "").unwrap();
        fs::write(&compact_memory, "").unwrap();
        let script = PAGE_CACHE_RECLAIM_SCRIPT
            .replace(
                "owner_file=/storage/.hack-local-owner",
                &format!("owner_file={}", owner_file.display()),
            )
            .replace(
                "boot_file=/proc/sys/kernel/random/boot_id",
                &format!("boot_file={}", boot_file.display()),
            )
            .replace(
                "drop_caches_file=/proc/sys/vm/drop_caches",
                &format!("drop_caches_file={}", drop_caches.display()),
            )
            .replace(
                "compact_file=/proc/sys/vm/compact_memory",
                &format!("compact_file={}", compact_memory.display()),
            );
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &script, "hack-local", "tok-1", "boot-1"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            RECLAIM_CONFIRMED_MARKER
        );
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "1\n");
        assert_eq!(fs::read_to_string(&compact_memory).unwrap(), "1\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn on_connect_maintenance_preserves_same_boot_post_start_but_enforces_dispatch_fence() {
        let home = TempHome::new("maint-post-start");
        let candidate = home.candidate();
        let owner = owner_with(&candidate, "running", "tok-m", Some("boot-m"));
        let provider_root = init_provider_lock(&candidate);
        let run_id = "0123456789abcdef0123456789abcdef";

        // 1. Same-boot scheduled post_start_run is preserved across maintenance connect
        //    (e.g. `runtime retain-build-bases` running 2 s after `onReady`).
        let scheduled =
            schedule_post_start_request(&provider_root, true, Some(run_id), &owner, 1_000)
                .expect("post-start scheduled");
        on_connect_maintenance(&provider_root, &owner).expect("maintenance preserves post-start");
        assert_eq!(load_record(&provider_root), RecordState::Valid(scheduled));

        // 2. Post-down idle scheduled request (`post_start_run: None`) IS cancelled by maintenance.
        remove_request_file(&provider_root);
        schedule_request(&provider_root, true, true, &owner, 2_000).expect("post-down scheduled");
        on_connect_maintenance(&provider_root, &owner).expect("maintenance cancels post-down");
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // 3. Same-boot `Dispatched` fence MUST still fail closed (`memory_return_uncertain`).
        let dispatched = Request {
            version: REQUEST_VERSION,
            phase: Phase::Dispatched,
            owner_token: owner.token.clone(),
            guest_boot_id: "boot-m".to_owned(),
            generation: 2,
            due_unix_ms: 2_000,
            post_start_run: Some(run_id.to_owned()),
        };
        write_request(&provider_root, &dispatched).unwrap();
        let err = on_connect_maintenance(&provider_root, &owner)
            .expect_err("maintenance must fail closed on same-boot dispatched fence");
        assert_eq!(err.code, UNCERTAIN_CODE);

        // 4. Corrupt record MUST also fail closed.
        fs::write(request_path(&provider_root), b"{not-json").unwrap();
        let corrupt_err = on_connect_maintenance(&provider_root, &owner)
            .expect_err("maintenance must fail closed on corrupt record");
        assert_eq!(corrupt_err.code, UNCERTAIN_CODE);
    }

    #[test]
    fn durable_last_memory_return_records_skipped_pressure_reclaimed_and_cancelled() {
        let home = TempHome::new("last-outcome");
        let candidate = home.candidate();
        let owner = owner_with(&candidate, "running", "tok-o", Some("boot-o"));
        let provider_root = init_provider_lock(&candidate);
        let run_id = "b".repeat(32);
        let run_id = run_id.as_str();
        write_compose_run(&candidate, "b", "ready-observed");

        // 1. SkippedPressure writes durable last-memory-return.json with probed MemoryStats.
        schedule_post_start_request(&provider_root, true, Some(run_id), &owner, 1_000)
            .expect("scheduled");
        let outcome = execute_scheduled_reclaim_with_stats(
            &candidate,
            &mut None,
            1_000 + POST_START_DELAY_MS,
            |_| Ok(owner.clone()),
            |_, _| Ok(()),
            |_, _, _| {
                Some(hack_vm_protocol::client::MemoryStats {
                    total_kib: 6_000_000,
                    available_kib: 5_000_000,
                    free_kib: 4_500_000,
                    buffers_kib: 4_096,
                    cached_kib: 65_536,
                    reclaimable_kib: 4_096,
                    psi_some_avg10_x100: 12,
                    psi_full_avg10_x100: 0,
                })
            },
            |_, _, _, _, _| panic!("must not dispatch under PSI pressure"),
        );
        assert_eq!(outcome, ReclaimOutcome::SkippedPressure);
        let receipt_path = provider_root.join(LAST_OUTCOME_FILE);
        let meta = fs::metadata(&receipt_path).expect("last-memory-return.json exists");
        assert_eq!(meta.mode() & 0o777, 0o600);
        let val: serde_json::Value =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        assert_eq!(val["kind"], "post_start");
        assert_eq!(val["outcome"], "skipped_pressure");
        assert_eq!(val["post_start_run"], run_id);
        assert_eq!(val["cached_kib_before"], 65_536);
        assert_eq!(val["psi_some_avg10_x100"], 12);

        // 2. Reclaimed updates last-memory-return.json with `reclaimed` + stats.
        schedule_post_start_request(&provider_root, true, Some(run_id), &owner, 5_000)
            .expect("scheduled");
        let ok = execute_scheduled_reclaim_with_stats(
            &candidate,
            &mut None,
            5_000 + POST_START_DELAY_MS,
            |_| Ok(owner.clone()),
            |_, _| Ok(()),
            |_, _, _| {
                Some(hack_vm_protocol::client::MemoryStats {
                    total_kib: 6_000_000,
                    available_kib: 5_000_000,
                    free_kib: 4_500_000,
                    buffers_kib: 8_192,
                    cached_kib: 262_144,
                    reclaimable_kib: 8_192,
                    psi_some_avg10_x100: 0,
                    psi_full_avg10_x100: 0,
                })
            },
            |_, _, _, _, _| {
                agent::SettledExec::CompletedOk(format!("{RECLAIM_CONFIRMED_MARKER}\n"))
            },
        );
        assert_eq!(ok, ReclaimOutcome::Reclaimed);
        let val: serde_json::Value =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        assert_eq!(val["outcome"], "reclaimed");
        assert!(val.get("cancelled_by").is_none());
        assert_eq!(val["cached_kib_before"], 262_144);
        assert_eq!(val["psi_some_avg10_x100"], 0);

        // 3. Regular work-admitting `on_connect` records `cancelled` + `cancelled_by` without blocking admission.
        schedule_post_start_request(&provider_root, true, Some(run_id), &owner, 9_000)
            .expect("scheduled");
        on_connect(&provider_root, &owner, true).expect("admits work");
        let val: serde_json::Value =
            serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
        assert_eq!(val["kind"], "post_start");
        assert_eq!(val["outcome"], "cancelled");
        assert!(
            val["cancelled_by"]
                .as_str()
                .is_some_and(|s| s.starts_with("work_admission")),
            "expected cancelled_by starting with work_admission, got {:?}",
            val["cancelled_by"]
        );
        assert_eq!(load_record(&provider_root), RecordState::Absent);

        // 4. `cancellation_caller_from_args` keeps only bounded subcommand tokens and never paths/flags.
        assert_eq!(
            cancellation_caller_from_args(
                "work_admission",
                [
                    "--candidate-root",
                    "/private/tmp/secret-path",
                    "--json",
                    "runtime",
                    "reclaim-build-images",
                    "--best-effort",
                ]
                .into_iter()
                .map(str::to_owned),
            ),
            "work_admission:runtime reclaim-build-images"
        );
        assert_eq!(
            cancellation_caller_from_args(
                "maintenance",
                ["--json", "/abs/path/ignored"]
                    .into_iter()
                    .map(str::to_owned),
            ),
            "maintenance"
        );
    }
}
