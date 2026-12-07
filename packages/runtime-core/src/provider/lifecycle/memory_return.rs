//! Host-side lease-fenced debounced memory return after a project stops (HACK-2913 / PR #1378).
//!
//! When a cleanup connection (`hack down`) transitions the shared pool from having live
//! graph runs to idle, `OwnedGuest::drop` records a pending reclaim request beside the pool's
//! owner record (`memory-return.json`) with a 15-second deadline and launches a detached
//! `--internal-memory-return-worker` child.
//!
//! Safety properties:
//! - **Effect-boundary fencing**: after the 15-second debounce expires, the worker acquires
//!   the pool's host mutation lease (`operation.lock`) non-blockingly and rechecks live idle
//!   admission (`pool_users::require_idle` + `image_build::require_no_active_build`) while
//!   holding the lease, then runs the guest reclaim command under that same lease. If another
//!   project started (even an I/O-bound or 0%-CPU service), or a build/recovery/exec session
//!   is active, or the provider lease is busy, reclaim never touches the guest.
//! - **Deadline extension on re-trigger**: a second live-to-idle transition during the grace
//!   window overwrites `memory-return.json` with a bumped generation and fresh `now + 15 s`
//!   deadline; the worker observes the later deadline and waits instead of reclaiming early.
//! - **Immediate cancellation on activity**: `OwnedGuest::connect_mode` and `down_observed`
//!   remove `memory-return.json` while holding the provider lease.
//! - **Zero guest PID signalling**: `guest-memory-return.sh` stays a pure foreground-sleep
//!   passive daemon; immediate post-down reclaim runs directly through the pinned guest agent
//!   and therefore works immediately on already-running guests without requiring a fresh boot.
//! - **Strict `sync` gate**: the guest reclaim command requires `sync` to exist and succeed
//!   before writing `1` (clean page cache only) to `/proc/sys/vm/drop_caches` and `1` to
//!   `/proc/sys/vm/compact_memory`.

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

const REQUEST_FILE: &str = "memory-return.json";
const WORKER_LOCK_FILE: &str = "memory-return-worker.lock";
const REQUEST_VERSION: u32 = 1;
const MAX_REQUEST_BYTES: u64 = 4096;
const MAX_IDENTITY_LEN: usize = 256;

/// Debounce window before post-down guest cache drop and compaction (15 seconds).
const DELAY_MS: u64 = 15_000;

/// Hard budget for the guest reclaim exec while holding the host provider lease.
const RECLAIM_EXEC_BUDGET: Duration = Duration::from_secs(3);

/// Wake cadence while waiting out the 15-second grace window so cancellation exits promptly.
const WORKER_POLL_SLICE: Duration = Duration::from_millis(500);

/// Hard cap on a single detached worker's wall lifetime.
const MAX_WORKER_LIFE: Duration = Duration::from_secs(600);

/// Maximum busy-lease deferrals once a request is due before yielding to the passive daemon.
const MAX_BUSY_DEFERRALS: usize = 10;

/// Guest reclaim command executed under the host provider lease once idle admission is re-verified.
///
/// Checks owner token and guest boot identity first, requires `sync` to exist and succeed,
/// then writes `1` (clean page cache only) to `/proc/sys/vm/drop_caches` and `1` to
/// `/proc/sys/vm/compact_memory`.
pub(super) const RECLAIM_SCRIPT: &str = r#"
set -eu
owner_file=/storage/.hack-local-owner
boot_file=/proc/sys/kernel/random/boot_id
drop_caches_file=/proc/sys/vm/drop_caches
compact_file=/proc/sys/vm/compact_memory
test -r "$owner_file" && test "$(cat "$owner_file" 2>/dev/null)" = "${1-}" || exit 0
test -r "$boot_file" && test "$(cat "$boot_file" 2>/dev/null)" = "${2-}" || exit 0
command -v sync >/dev/null 2>&1 || exit 1
sync || exit 1
if test -w "$drop_caches_file"; then
  printf '1\n' > "$drop_caches_file"
fi
if test -w "$compact_file"; then
  printf '1\n' > "$compact_file"
fi
printf 'memory-return-reclaimed-v1\n'
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub(super) version: u32,
    pub(super) owner_token: String,
    pub(super) guest_boot_id: String,
    pub(super) generation: u64,
    pub(super) due_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReclaimOutcome {
    /// No pending request (absent, invalid, or already cancelled).
    Cancelled,
    /// Host provider lease is currently held by another operation.
    DeferredBusy,
    /// Current time is before the request's `due_unix_ms` (including extended deadlines).
    WaitUntil(u64),
    /// Pool is no longer running, owner/boot changed, or live verification failed.
    SkippedStaleOwner,
    /// Pool is no longer idle at the effect boundary (live run, build, recovery, or exec session).
    SkippedNotIdle,
    /// Guest reclaim ran and succeeded under the host provider lease.
    Reclaimed,
    /// Guest reclaim failed or timed out; request cleared and passive daemon remains active.
    ReclaimFailed,
}

fn request_path(provider_root: &Path) -> PathBuf {
    provider_root.join(REQUEST_FILE)
}

fn worker_lock_path(provider_root: &Path) -> PathBuf {
    provider_root.join(WORKER_LOCK_FILE)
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

fn load_request(provider_root: &Path) -> Option<Request> {
    state::check_private_directory(provider_root).ok()?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(request_path(provider_root))
        .ok()?;
    let metadata = file.metadata().ok()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_REQUEST_BYTES
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return None;
    }
    let request: Request = serde_json::from_slice(&bytes).ok()?;
    (request.version == REQUEST_VERSION
        && request.generation > 0
        && valid_identity(&request.owner_token)
        && valid_identity(&request.guest_boot_id))
    .then_some(request)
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
        .and_then(|()| fs::rename(&temporary, request_path(provider_root)));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// Remove any pending delayed memory-return request.
///
/// Must be called while holding the host provider lease (`operation.lock`) so no concurrent
/// scheduler or worker can observe a torn state. Best-effort and never fails caller flows.
pub(super) fn cancel(provider_root: &Path) {
    if state::check_private_directory(provider_root).is_ok() {
        let _ = fs::remove_file(request_path(provider_root));
    }
}

/// Persist a debounced memory-return request when a cleanup connection transitions the pool
/// from having live runs to idle. Caller holds the host provider lease (`operation.lock`).
///
/// Returns `Some(request)` when a request was written (meaning the caller should ensure a
/// background worker is running). Calling this again during an existing grace window bumps
/// `generation` and resets `due_unix_ms` to `now_ms + DELAY_MS`.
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
    let generation = load_request(provider_root)
        .map_or(1, |existing| existing.generation.saturating_add(1).max(1));
    let request = Request {
        version: REQUEST_VERSION,
        owner_token: owner.token.clone(),
        guest_boot_id: boot_id.to_owned(),
        generation,
        due_unix_ms: now_ms.saturating_add(DELAY_MS),
    };
    write_request(provider_root, &request).ok()?;
    Some(request)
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
        spawn_worker(candidate);
    }
}

#[cfg(not(test))]
fn spawn_worker(candidate: &Candidate) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut command = Command::new(exe);
    command
        .arg("--internal-memory-return-worker")
        .arg(&candidate.checkout)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Ok(mut child) = command.spawn() {
        // Reap the child asynchronously so long-lived callers (`hack-runtime-service`) never
        // accumulate zombies, while short-lived CLI commands (`hack down`) exit immediately.
        let _ = std::thread::Builder::new()
            .name("memory-return-reaper".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

/// Try to acquire the single-worker advisory lock non-blockingly so at most one detached
/// worker runs per candidate home.
fn try_acquire_worker_lock(provider_root: &Path) -> Option<File> {
    state::check_private_directory(provider_root).ok()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(worker_lock_path(provider_root))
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

/// Attempt to execute one pending debounced reclaim at the effect boundary.
///
/// Acquires the host provider mutation lease (`operation.lock`) non-blockingly so it never
/// stalls a concurrent `hack up`, `hack build`, or `hack down`. While holding that lease,
/// it re-reads `memory-return.json`, checks the deadline, verifies owner/boot identity and
/// live provider liveness, rechecks `pool_users::require_idle` and
/// `image_build::require_no_active_build`, and only then invokes the guest reclaim script
/// while still holding the lease.
pub(super) fn execute_reclaim_if_idle(
    candidate: &Candidate,
    now_ms: u64,
    load_owner: impl FnOnce(&Candidate) -> Result<Owner, CandidateError>,
    verify_owner: impl FnOnce(&Candidate, &Owner) -> Result<(), CandidateError>,
    run_guest: impl FnOnce(&Candidate, &Owner, &str, &[&str], Instant) -> Result<String, CandidateError>,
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
    let Some(request) = load_request(&provider_root) else {
        return ReclaimOutcome::Cancelled;
    };
    if now_ms < request.due_unix_ms {
        // Clamp against backward wall-clock jumps: if `due_unix_ms` is impossibly far ahead,
        // wait at most one full debounce window from now.
        let clamped_due = request.due_unix_ms.min(now_ms.saturating_add(DELAY_MS));
        return ReclaimOutcome::WaitUntil(clamped_due);
    }
    let Ok(owner) = load_owner(candidate) else {
        cancel(&provider_root);
        return ReclaimOutcome::SkippedStaleOwner;
    };
    if owner.phase != "running"
        || owner.token != request.owner_token
        || owner.guest_boot_id.as_deref() != Some(request.guest_boot_id.as_str())
        || verify_owner(candidate, &owner).is_err()
    {
        cancel(&provider_root);
        return ReclaimOutcome::SkippedStaleOwner;
    }
    // Effect-boundary idle fence under the held host provider lease.
    let idle = pool_users::require_idle(&candidate.state_root).is_ok()
        && image_build::require_no_active_build(candidate).is_ok();
    if !idle {
        cancel(&provider_root);
        return ReclaimOutcome::SkippedNotIdle;
    }
    let deadline = Instant::now() + RECLAIM_EXEC_BUDGET;
    let result = run_guest(
        candidate,
        &owner,
        RECLAIM_SCRIPT,
        &[&owner.token, &request.guest_boot_id],
        deadline,
    );
    cancel(&provider_root);
    if result.is_ok() {
        ReclaimOutcome::Reclaimed
    } else {
        ReclaimOutcome::ReclaimFailed
    }
}

/// Entry point for `--internal-memory-return-worker <candidate-root>`.
///
/// Runs until the pending request is cancelled, superseded, skipped, or reclaimed, bounded
/// by `MAX_WORKER_LIFE`. Uses a single-worker advisory lock with a post-unlock Dekker
/// double-check so concurrent re-triggers never strand a pending request.
pub fn run_memory_return_worker(candidate: &Candidate) {
    let provider_root = root(candidate);
    let started = Instant::now();
    loop {
        if started.elapsed() >= MAX_WORKER_LIFE {
            return;
        }
        let Some(worker_lock) = try_acquire_worker_lock(&provider_root) else {
            return;
        };
        let mut busy_deferrals = 0usize;
        loop {
            if started.elapsed() >= MAX_WORKER_LIFE {
                drop(worker_lock);
                return;
            }
            let Some(request) = load_request(&provider_root) else {
                break;
            };
            let now = now_unix_ms();
            if now < request.due_unix_ms {
                let remaining_ms = request.due_unix_ms.saturating_sub(now).min(DELAY_MS);
                std::thread::sleep(Duration::from_millis(remaining_ms).min(WORKER_POLL_SLICE));
                continue;
            }
            match execute_reclaim_if_idle(
                candidate,
                now,
                Owner::load,
                verify_live,
                |candidate, owner, script, args, deadline| {
                    let path = socket(candidate, owner, "agent.sock")?;
                    agent::exec_until(&path, script, args, deadline)
                },
            ) {
                ReclaimOutcome::WaitUntil(due_ms) => {
                    busy_deferrals = 0;
                    let remaining_ms = due_ms.saturating_sub(now_unix_ms()).min(DELAY_MS);
                    std::thread::sleep(Duration::from_millis(remaining_ms).min(WORKER_POLL_SLICE));
                }
                ReclaimOutcome::DeferredBusy => {
                    busy_deferrals += 1;
                    if busy_deferrals >= MAX_BUSY_DEFERRALS {
                        break;
                    }
                    std::thread::sleep(WORKER_POLL_SLICE);
                }
                ReclaimOutcome::Cancelled
                | ReclaimOutcome::SkippedStaleOwner
                | ReclaimOutcome::SkippedNotIdle
                | ReclaimOutcome::Reclaimed
                | ReclaimOutcome::ReclaimFailed => break,
            }
        }
        // Release the worker lock, then double-check whether a producer wrote a fresh request
        // just before we dropped it (Dekker handoff against a concurrent worker that saw EBUSY).
        drop(worker_lock);
        if busy_deferrals >= MAX_BUSY_DEFERRALS || load_request(&provider_root).is_none() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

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

        // No request if not transitioning live -> idle, not running, or missing boot ID.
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
        assert!(load_request(&provider_root).is_none());

        // First live -> idle transition schedules due = 1_000 + 15_000 = 16_000.
        let first = schedule_request(&provider_root, true, true, &running, 1_000).unwrap();
        assert_eq!(first.generation, 1);
        assert_eq!(first.due_unix_ms, 16_000);

        // Second trigger just before expiry (t = 15_500) resets deadline to 30_500.
        let second = schedule_request(&provider_root, true, true, &running, 15_500).unwrap();
        assert_eq!(second.generation, 2);
        assert_eq!(second.due_unix_ms, 30_500);

        // At first expiry (t = 16_000), reclaim waits for the extended deadline and does not touch guest.
        let calls = RefCell::new(0usize);
        let outcome = execute_reclaim_if_idle(
            &candidate,
            16_000,
            |c| Ok(owner_with(c, "running", "tok-1", Some("boot-1"))),
            |_, _| Ok(()),
            |_, _, _, _, _| {
                *calls.borrow_mut() += 1;
                Ok("ok".into())
            },
        );
        assert_eq!(outcome, ReclaimOutcome::WaitUntil(30_500));
        assert_eq!(*calls.borrow(), 0);
        // Request remains pending for the second deadline.
        assert_eq!(load_request(&provider_root), Some(second));

        // At second expiry (t = 30_500), reclaim fires once and clears the request.
        let recorded = RefCell::new(Vec::new());
        let before = Instant::now();
        let outcome = execute_reclaim_if_idle(
            &candidate,
            30_500,
            |c| Ok(owner_with(c, "running", "tok-1", Some("boot-1"))),
            |_, _| Ok(()),
            |_, _, script, args, deadline| {
                recorded.borrow_mut().push((
                    script == RECLAIM_SCRIPT,
                    args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>(),
                    deadline,
                ));
                Ok("memory-return-reclaimed-v1\n".into())
            },
        );
        assert_eq!(outcome, ReclaimOutcome::Reclaimed);
        let recorded = recorded.into_inner();
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0].0);
        assert_eq!(recorded[0].1, ["tok-1", "boot-1"]);
        assert!(recorded[0].2 >= before + RECLAIM_EXEC_BUDGET);
        assert!(load_request(&provider_root).is_none());
    }

    #[test]
    fn effect_boundary_skips_when_second_project_starts_even_at_zero_cpu() {
        let home = TempHome::new("second-project");
        let candidate = home.candidate();
        let running = owner_with(&candidate, "running", "tok-a", Some("boot-a"));
        let provider_root = init_provider_lock(&candidate);

        // Project A stopped and scheduled reclaim at t = 1_000 (due at 16_000).
        schedule_request(&provider_root, true, true, &running, 1_000).unwrap();

        // Project B starts (e.g., an I/O-bound service sitting at 0% CPU) -> live receipt recorded.
        write_compose_run(&candidate, "b", "ready-observed");

        // At t = 16_000, effect-boundary idle recheck under provider lease refuses without touching guest.
        let outcome = execute_reclaim_if_idle(
            &candidate,
            16_000,
            |c| Ok(owner_with(c, "running", "tok-a", Some("boot-a"))),
            |_, _| Ok(()),
            |_, _, _, _, _| panic!("must not reclaim while Project B is live"),
        );
        assert_eq!(outcome, ReclaimOutcome::SkippedNotIdle);
        assert!(load_request(&provider_root).is_none());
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
        // Request stays until the lease holder either cancels it or releases the lease.
        assert!(load_request(&provider_root).is_some());

        // Lease holder cancels pending reclaim (as OwnedGuest::connect_mode does).
        cancel(&provider_root);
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
    fn reclaim_script_requires_sync_and_identity_without_needing_daemon_marker() {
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

        // 1. Mismatched owner or boot exits 0 and touches nothing.
        let wrong = std::process::Command::new("/bin/sh")
            .args(["-c", &script, "reclaim", "wrong-owner", "boot-xyz"])
            .output()
            .unwrap();
        assert!(wrong.status.success());
        assert!(wrong.stdout.is_empty());
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "");

        // 2. Failing `sync` aborts before writing drop_caches or compact_memory.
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
        assert!(!failed.status.success(), "failing sync must refuse reclaim");
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "");

        // 3. Missing `sync` in PATH aborts before writing drop_caches or compact_memory.
        let empty_bin = root.join("empty-bin");
        fs::create_dir_all(&empty_bin).unwrap();
        // Provide `cat` only (via symlink) so identity checks pass while `sync` is absent.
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
        assert!(
            !missing.status.success(),
            "missing sync must refuse reclaim"
        );
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "");

        // 4. Working `sync` writes drop_caches=1 and compact_memory=1 without needing any
        //    guest-memory-return.sh marker file (works immediately on already-running guests).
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
        let ok = std::process::Command::new("/bin/sh")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    ok_bin.display(),
                    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
                ),
            )
            .args(["-c", &script, "reclaim", "owner-tok", "boot-xyz"])
            .output()
            .unwrap();
        assert!(ok.status.success());
        assert_eq!(
            String::from_utf8(ok.stdout).unwrap(),
            "memory-return-reclaimed-v1\n"
        );
        assert_eq!(fs::read_to_string(&sync_log).unwrap(), "sync\n");
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "1\n");
        assert_eq!(fs::read_to_string(&compact).unwrap(), "1\n");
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
    }
}
