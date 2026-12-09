//! Host-to-guest VirtioFS hot-reload watcher (`CAP_FS_NOTIFY`).
//!
//! Runs inside the detached `hack-vmm` machine worker process for the lifetime of a
//! microVM. Uses OS-native filesystem notifications (`FSEvents` on macOS via
//! `notify 9`, `inotify` on Linux via `notify 8`) with zero pre-boot directory
//! walk on macOS, adapts coalescing latency between interactive edits (`4ms`) and
//! high-rate bulk bursts (`75ms`), suppresses echo feedback loops via bounded
//! generational LRU `(ino, mtime, size)` stamp tracking, coalesces channel
//! overflows cleanly without blocking OS callbacks, and keeps a persistent
//! `agent.sock` session open (guest `hack-vm-agent` blocks in kernel `poll(-1)`
//! with zero idle CPU wakeups, eliminating reconnect + `Hello` RTT on edits).

use hack_vm_protocol::{CAP_FS_NOTIFY, client::Session};
use notify::{Event, EventKind, RecommendedWatcher, Watcher};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    env, fs,
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Environment variable that disables the host hot-reload watcher when set and non-empty.
pub const NO_HOT_RELOAD_ENV: &str = "HACK_VMM_NO_HOT_RELOAD";

/// Legacy environment switch honored for parity with `runtime-core`'s hot-reload policy.
pub const LEGACY_NO_HOT_RELOAD_ENV: &str = "SMOL_NO_HOT_RELOAD";

/// Maximum paths sent in a single `Request::InvalidatePaths` frame (protocol limit is 128).
const MAX_INVALIDATE_PATHS_PER_RPC: usize = 128;

/// Maximum unique paths accumulated per burst before flushing chunks to the guest.
const MAX_BURST_COLLECT_PATHS: usize = MAX_INVALIDATE_PATHS_PER_RPC * 4;

/// Bounded queue depth between the OS watcher callback and the dispatch thread.
const EVENT_CHANNEL_CAPACITY: usize = 4096;

/// Ultra-low coalescing window for normal interactive edits (1–8 paths) so atomic saves
/// (write temp + rename) collapse into one RPC with ~4ms latency.
const INTERACTIVE_COALESCE_WINDOW: Duration = Duration::from_millis(4);

/// Widened coalescing window used during sustained high-rate bursts (`>32` paths/window,
/// e.g. `bun install` or bulk file generation) so bulk writes coalesce instead of firing
/// an RPC onto the single FUSE queue every 4ms.
const BURST_COALESCE_WINDOW: Duration = Duration::from_millis(75);

/// Unique paths collected in a single window that trigger burst coalescing mode.
const BURST_PATH_THRESHOLD: usize = 32;

/// Cooldown after a high-rate burst before snapping back to [`INTERACTIVE_COALESCE_WINDOW`].
const BURST_COOLDOWN: Duration = Duration::from_millis(250);

/// Per-RPC timeout for `InvalidatePaths` delivery (generous enough to survive host CPU bursts).
const AGENT_RPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum connect/negotiate/flush attempts per edit burst before dropping.
const MAX_FLUSH_ATTEMPTS: usize = 3;

/// Bounded host metadata stamp cache capacity to suppress echo loops without full wipes
/// during >4,096-file bursts (e.g. `bun install`, 5000-file benchmarks).
const MAX_STAMP_CACHE_ENTRIES: usize = 8192;

/// Maximum exact overflowed paths tracked per share before collapsing to the share root `"."`.
const MAX_OVERFLOW_PATHS_PER_SHARE: usize = 128;

/// Directory or file path segments ignored under watched shares to avoid flooding
/// watchers with VCS metadata, framework caches, and package dependency trees.
///
/// Intentionally does **not** ignore `dist`, `build`, or `target` so source directories
/// (e.g. `src/build/config.ts`) and host-built outputs watched by guest dev servers
/// (e.g. `apps/web/dist`) continue hot-reloading.
const IGNORED_PATH_SEGMENTS: &[&str] = &[
    ".git",
    "node_modules",
    ".next",
    ".turbo",
    ".vite",
    ".nuxt",
    ".svelte-kit",
    ".parcel-cache",
    ".cache",
    ".bun",
    ".DS_Store",
];

/// A writable host VirtioFS share observed for hot-reload propagation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedShare {
    /// VirtioFS mount tag exposed inside the guest (e.g. `"share-0"`).
    pub tag: String,
    /// Absolute host directory root backing this share.
    pub host_root: PathBuf,
}

/// RAII handle owning the OS watcher and background dispatch thread.
///
/// Dropping this handle stops OS event delivery, closes the channel, and joins
/// the dispatch thread cleanly.
pub struct ShareWatcherHandle {
    watcher: Option<RecommendedWatcher>,
    stop_tx: Option<SyncSender<WatchEvent>>,
    dispatch_thread: Option<JoinHandle<()>>,
}

impl Drop for ShareWatcherHandle {
    fn drop(&mut self) {
        // Drop the OS watcher first so its callback releases its `SyncSender` clone,
        // allowing `rx.recv()` on `dispatch_thread` to observe channel disconnect.
        self.watcher.take();
        self.stop_tx.take();
        if let Some(handle) = self.dispatch_thread.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Debug, Clone)]
struct WatchEvent {
    tag: String,
    rel_path: String,
    host_path: PathBuf,
    share_root: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileStamp {
    Present {
        ino: u64,
        mtime_sec: i64,
        mtime_nsec: i64,
        size: u64,
    },
    Missing,
}

#[derive(Debug, Clone)]
struct RegisteredShare {
    tag: String,
    canonical_root: PathBuf,
    raw_root: PathBuf,
}

/// Returns true when hot reload has been explicitly disabled via environment variables.
pub fn is_hot_reload_disabled() -> bool {
    env_flag_non_empty(NO_HOT_RELOAD_ENV) || env_flag_non_empty(LEGACY_NO_HOT_RELOAD_ENV)
}

fn env_flag_non_empty(key: &str) -> bool {
    env::var_os(key).is_some_and(|val| !val.is_empty())
}

fn is_ignored_editor_temp_name(name: &str) -> bool {
    name.ends_with(".swp") || name.ends_with(".swo") || name.ends_with('~')
}

/// Returns true if a relative path under a watched share should be ignored (bulk
/// metadata/dependency/build/cache trees, editor swap files, or unsafe segments).
///
/// Intentionally does **not** ignore generic `*.tmp` files in source directories so
/// atomic-save hot-reload workflows (write sibling temp file + rename over source)
/// continue propagating immediately.
fn should_ignore_relative(rel: &Path) -> bool {
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                if let Some(s) = seg.to_str()
                    && (IGNORED_PATH_SEGMENTS.contains(&s) || is_ignored_editor_temp_name(s))
                {
                    return true;
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return true,
            Component::CurDir => {}
        }
    }
    false
}

/// Normalize a relative path under a share root into the safe UTF-8 string required by
/// `Request::InvalidatePaths` (`"."` for the share root itself).
fn normalize_relative_path(rel: &Path) -> Option<String> {
    if should_ignore_relative(rel) {
        return None;
    }
    let mut parts = Vec::new();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_str()?;
            if s.is_empty() || s.contains('\0') || s == ".." {
                return None;
            }
            parts.push(s);
        }
    }
    if parts.is_empty() {
        Some(".".to_owned())
    } else {
        Some(parts.join("/"))
    }
}

/// Resolve an OS event path against registered shares, returning `(tag, rel_path, host_path)`.
fn map_event_path(path: &Path, shares: &[RegisteredShare]) -> Option<WatchEvent> {
    for share in shares {
        if let Ok(rel) = path.strip_prefix(&share.canonical_root) {
            let rel_str = normalize_relative_path(rel)?;
            return Some(WatchEvent {
                tag: share.tag.clone(),
                rel_path: rel_str,
                host_path: path.to_path_buf(),
                share_root: share.canonical_root.clone(),
            });
        }
        if share.raw_root != share.canonical_root
            && let Ok(rel) = path.strip_prefix(&share.raw_root)
        {
            let rel_str = normalize_relative_path(rel)?;
            let canonical_host_path = if rel.as_os_str().is_empty() {
                share.canonical_root.clone()
            } else {
                share.canonical_root.join(rel)
            };
            return Some(WatchEvent {
                tag: share.tag.clone(),
                rel_path: rel_str,
                host_path: canonical_host_path,
                share_root: share.canonical_root.clone(),
            });
        }
    }
    None
}

fn read_file_stamp(host_path: &Path) -> FileStamp {
    match fs::symlink_metadata(host_path) {
        Ok(meta) => FileStamp::Present {
            ino: meta.ino(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            size: meta.size(),
        },
        Err(_) => FileStamp::Missing,
    }
}

/// Bounded generational LRU/FIFO stamp cache that evicts only the oldest single entry
/// at capacity instead of clearing the entire table during >4,096-file bursts.
struct StampDeduplicator {
    max_entries: usize,
    next_gen: u64,
    seen: HashMap<PathBuf, (FileStamp, u64)>,
    order: VecDeque<(PathBuf, u64)>,
}

impl StampDeduplicator {
    fn new() -> Self {
        Self::with_capacity(MAX_STAMP_CACHE_ENTRIES)
    }

    fn with_capacity(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            max_entries: cap,
            next_gen: 0,
            seen: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Returns `Some(current_stamp)` if `host_path`'s current `(ino, mtime, size)` (or
    /// missing status) differs from the last successfully delivered stamp, without mutating
    /// the cache until delivery succeeds.
    fn check_changed(&self, host_path: &Path) -> Option<FileStamp> {
        let current = read_file_stamp(host_path);
        if self
            .seen
            .get(host_path)
            .is_some_and(|&(stamp, _)| stamp == current)
        {
            None
        } else {
            Some(current)
        }
    }

    /// Record a stamp after `Request::InvalidatePaths` succeeds so retries on transient
    /// session failures are never suppressed, evicting only the least-recently-committed
    /// entry when the cache reaches capacity.
    fn commit(&mut self, host_path: PathBuf, stamp: FileStamp) {
        let generation = self.next_gen;
        self.next_gen = self.next_gen.wrapping_add(1);
        self.seen.insert(host_path.clone(), (stamp, generation));
        self.order.push_back((host_path, generation));

        while self.seen.len() > self.max_entries {
            let Some((oldest_path, oldest_gen)) = self.order.pop_front() else {
                break;
            };
            if self
                .seen
                .get(&oldest_path)
                .is_some_and(|&(_, current_gen)| current_gen == oldest_gen)
            {
                self.seen.remove(&oldest_path);
            }
        }

        // Compact stale generations if the same hot paths are committed repeatedly.
        if self.order.len() > self.max_entries.saturating_mul(4) {
            let seen = &self.seen;
            self.order.retain(|(path, generation)| {
                seen.get(path)
                    .is_some_and(|&(_, current_gen)| current_gen == *generation)
            });
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.seen.len()
    }

    #[cfg(test)]
    fn should_notify(&mut self, host_path: &Path) -> bool {
        let Some(stamp) = self.check_changed(host_path) else {
            return false;
        };
        self.commit(host_path.to_path_buf(), stamp);
        true
    }
}

/// Adaptive coalescing state balancing 4ms interactive edit latency against 75ms
/// batching during sustained bulk bursts (`>32` paths/window).
#[derive(Debug, Default)]
struct BurstCoalescer {
    burst_until: Option<Instant>,
}

impl BurstCoalescer {
    fn new() -> Self {
        Self { burst_until: None }
    }

    fn is_in_burst(&self, now: Instant) -> bool {
        self.burst_until.is_some_and(|until| now < until)
    }

    fn window_for(&self, now: Instant) -> Duration {
        if self.is_in_burst(now) {
            BURST_COALESCE_WINDOW
        } else {
            INTERACTIVE_COALESCE_WINDOW
        }
    }

    fn record_batch(&mut self, unique_paths: usize, had_overflow: bool, now: Instant) {
        if unique_paths > BURST_PATH_THRESHOLD || had_overflow {
            self.burst_until = Some(now + BURST_COOLDOWN);
        } else if !self.is_in_burst(now) {
            self.burst_until = None;
        }
    }
}

#[derive(Debug)]
struct OverflowShareState {
    share_root: PathBuf,
    root_dirty: bool,
    paths: BTreeMap<String, PathBuf>,
}

/// Lock-free-fast-path overflow tracker for `EVENT_CHANNEL_CAPACITY` saturation.
///
/// Never blocks the OS watcher callback: when `try_send` returns `Full`, the dropped
/// event is coalesced into a bounded per-share map (collapsing to the share root `"."`
/// once `MAX_OVERFLOW_PATHS_PER_SHARE` is reached) so bulk bursts never silently drop
/// invalidations.
#[derive(Debug, Default)]
struct OverflowTracker {
    has_dirty: AtomicBool,
    shares: Mutex<BTreeMap<String, OverflowShareState>>,
}

struct PendingBatch {
    paths_by_tag: BTreeMap<String, BTreeMap<String, PathBuf>>,
    /// Tags whose share root `"."` must be invalidated unconditionally (bypassing stamp
    /// dedup on the root directory itself) because a channel overflow collapsed nested paths.
    force_root_tags: BTreeSet<String>,
}

impl PendingBatch {
    fn new() -> Self {
        Self {
            paths_by_tag: BTreeMap::new(),
            force_root_tags: BTreeSet::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.paths_by_tag.is_empty()
    }

    fn insert(&mut self, tag: String, rel_path: String, host_path: PathBuf) -> bool {
        let entry = self.paths_by_tag.entry(tag).or_default();
        entry.insert(rel_path, host_path).is_none()
    }

    fn insert_event(&mut self, ev: WatchEvent) -> bool {
        self.insert(ev.tag, ev.rel_path, ev.host_path)
    }
}

impl OverflowTracker {
    fn new() -> Self {
        Self::default()
    }

    fn has_dirty(&self) -> bool {
        self.has_dirty.load(Ordering::Acquire)
    }

    fn record_drop(&self, ev: WatchEvent) {
        let mut guard = self
            .shares
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = guard.entry(ev.tag).or_insert_with(|| OverflowShareState {
            share_root: ev.share_root.clone(),
            root_dirty: false,
            paths: BTreeMap::new(),
        });
        if !state.root_dirty {
            if state.paths.len() < MAX_OVERFLOW_PATHS_PER_SHARE {
                state.paths.insert(ev.rel_path, ev.host_path);
            } else {
                state.root_dirty = true;
                state.paths.clear();
            }
        }
        self.has_dirty.store(true, Ordering::Release);
    }

    /// Drain any recorded overflow state into `pending`, returning the number of newly
    /// added paths (and whether any overflow was present).
    fn drain_into(&self, pending: &mut PendingBatch) -> (usize, bool) {
        if !self.has_dirty.swap(false, Ordering::AcqRel) {
            return (0, false);
        }
        let drained = {
            let mut guard = self
                .shares
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        if drained.is_empty() {
            return (0, false);
        }
        let mut added = 0usize;
        for (tag, state) in drained {
            if state.root_dirty {
                if pending.insert(tag.clone(), ".".to_owned(), state.share_root) {
                    added += 1;
                }
                pending.force_root_tags.insert(tag);
            } else {
                for (rel_path, host_path) in state.paths {
                    if pending.insert(tag.clone(), rel_path, host_path) {
                        added += 1;
                    }
                }
            }
        }
        (added, true)
    }
}

#[cfg(target_os = "macos")]
fn register_watched_roots(
    watcher: &mut RecommendedWatcher,
    roots: &[PathBuf],
) -> notify::Result<()> {
    let ops: Vec<notify::PathOp> = roots.iter().map(notify::PathOp::watch_recursive).collect();
    watcher
        .update_paths(ops)
        .map_err(|err| notify::Error::generic(&err.to_string()))
}

#[cfg(not(target_os = "macos"))]
fn register_watched_roots(
    watcher: &mut RecommendedWatcher,
    roots: &[PathBuf],
) -> notify::Result<()> {
    for root in roots {
        watcher.watch(root, notify::RecursiveMode::Recursive)?;
    }
    Ok(())
}

/// Start a background host-to-guest hot-reload watcher for writable VirtioFS shares.
///
/// Returns `None` if `shares` is empty, hot reload is disabled via environment, or the
/// OS watcher cannot be initialized (never blocks or fails microVM boot).
pub fn spawn_share_watcher(
    shares: Vec<WatchedShare>,
    agent_sock: PathBuf,
) -> Option<ShareWatcherHandle> {
    if shares.is_empty() || is_hot_reload_disabled() {
        return None;
    }

    let mut registered = Vec::with_capacity(shares.len());
    let mut watch_roots = Vec::with_capacity(shares.len());
    for share in shares {
        if share.tag.is_empty() || !share.host_root.is_dir() {
            continue;
        }
        let canonical_root =
            fs::canonicalize(&share.host_root).unwrap_or_else(|_| share.host_root.clone());
        watch_roots.push(canonical_root.clone());
        registered.push(RegisteredShare {
            tag: share.tag,
            canonical_root,
            raw_root: share.host_root,
        });
    }
    if registered.is_empty() {
        return None;
    }

    let (tx, rx) = mpsc::sync_channel::<WatchEvent>(EVENT_CHANNEL_CAPACITY);
    let overflow = Arc::new(OverflowTracker::new());
    let callback_tx = tx.clone();
    let callback_shares = registered.clone();
    let callback_overflow = Arc::clone(&overflow);

    let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        let Ok(event) = result else {
            return;
        };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        for path in &event.paths {
            if let Some(mapped) = map_event_path(path, &callback_shares) {
                match callback_tx.try_send(mapped) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => {}
                    Err(TrySendError::Full(dropped)) => {
                        callback_overflow.record_drop(dropped);
                    }
                }
            }
        }
    })
    .ok()?;

    if register_watched_roots(&mut watcher, &watch_roots).is_err() {
        return None;
    }

    let dispatch_thread = thread::Builder::new()
        .name("hack-vmm-fs-watch".to_owned())
        .spawn(move || run_dispatch_loop(rx, &agent_sock, overflow))
        .ok()?;

    Some(ShareWatcherHandle {
        watcher: Some(watcher),
        stop_tx: Some(tx),
        dispatch_thread: Some(dispatch_thread),
    })
}

fn connect_notify_stream(agent_sock: &Path) -> Option<UnixStream> {
    UnixStream::connect(agent_sock).ok()
}

fn run_dispatch_loop(
    rx: mpsc::Receiver<WatchEvent>,
    agent_sock: &Path,
    overflow: Arc<OverflowTracker>,
) {
    let mut deduper = StampDeduplicator::new();
    let mut coalescer = BurstCoalescer::new();
    let mut pending_replay: Option<(PendingBatch, bool)> = None;

    loop {
        let (mut pending, mut disconnected) = match pending_replay.take() {
            Some(replay) => replay,
            None => {
                let mut overflow_only = PendingBatch::new();
                let (added, had_overflow) = overflow.drain_into(&mut overflow_only);
                if had_overflow && !overflow_only.is_empty() {
                    coalescer.record_batch(added, true, Instant::now());
                    (overflow_only, false)
                } else {
                    let Ok(first) = rx.recv() else {
                        return;
                    };
                    collect_burst(&rx, first, &mut coalescer, &overflow)
                }
            }
        };

        // Establish a persistent `agent.sock` session with bounded retries and flush the
        // initial batch. Once connected, keep the session open across idle periods because
        // guest `hack-vm-agent` blocks in kernel `poll(-1)` with zero idle wakeups.
        let mut live_stream: Option<UnixStream> = None;
        let mut flushed_initial = false;
        for attempt in 0..MAX_FLUSH_ATTEMPTS {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(25 * (1u64 << (attempt - 1))));
            }
            let Some(stream) = connect_notify_stream(agent_sock) else {
                continue;
            };
            let Ok(mut session) = Session::negotiate(&stream, AGENT_RPC_TIMEOUT) else {
                continue;
            };
            if !session.has_capability(CAP_FS_NOTIFY) {
                if disconnected {
                    return;
                }
                break;
            }
            if !flush_batches(&mut pending, &mut deduper, &mut session) {
                continue;
            }
            flushed_initial = true;
            if disconnected {
                return;
            }

            // Stay on this negotiated persistent session for all subsequent bursts.
            // Blocking in `rx.recv()` has zero idle timers or CPU wakeups and eliminates
            // per-edit connect + `Hello` RTT.
            loop {
                if overflow.has_dirty() {
                    let mut dirty = PendingBatch::new();
                    let (added, had_overflow) = overflow.drain_into(&mut dirty);
                    if had_overflow && !dirty.is_empty() {
                        coalescer.record_batch(added, true, Instant::now());
                        if !flush_batches(&mut dirty, &mut deduper, &mut session) {
                            pending_replay = Some((dirty, false));
                            break;
                        }
                        continue;
                    }
                }
                let Ok(ev) = rx.recv() else {
                    return;
                };
                let (mut burst, eof) = collect_burst(&rx, ev, &mut coalescer, &overflow);
                disconnected = eof;
                if !flush_batches(&mut burst, &mut deduper, &mut session) {
                    // Preserve the exact pending batch for immediate reconnect + replay.
                    pending_replay = Some((burst, disconnected));
                    break;
                }
                if disconnected {
                    return;
                }
            }

            // Session dropped; exit attempt loop so outer loop immediately reconnects and
            // replays `pending_replay`.
            drop(session);
            live_stream = Some(stream);
            break;
        }
        drop(live_stream);

        if !flushed_initial && disconnected {
            return;
        }
    }
}

fn collect_burst(
    rx: &mpsc::Receiver<WatchEvent>,
    first: WatchEvent,
    coalescer: &mut BurstCoalescer,
    overflow: &OverflowTracker,
) -> (PendingBatch, bool) {
    let mut pending = PendingBatch::new();
    pending.insert_event(first);

    let burst_start = Instant::now();
    let mut window = coalescer.window_for(burst_start);
    let mut deadline = burst_start + window;
    let mut total_collected = 1usize;
    let mut disconnected = false;
    let mut had_overflow = false;

    while total_collected < MAX_BURST_COLLECT_PATHS {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(remaining) {
            Ok(ev) => {
                if pending.insert_event(ev) {
                    total_collected += 1;
                    // Dynamically widen an interactive 4ms window to 75ms the moment a
                    // burst crosses `BURST_PATH_THRESHOLD` so bulk installs coalesce.
                    if total_collected > BURST_PATH_THRESHOLD && window < BURST_COALESCE_WINDOW {
                        window = BURST_COALESCE_WINDOW;
                        deadline = burst_start + window;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                disconnected = true;
                break;
            }
        }
    }

    let (overflow_added, overflowed) = overflow.drain_into(&mut pending);
    if overflowed {
        total_collected = total_collected.saturating_add(overflow_added);
        had_overflow = true;
    }

    coalescer.record_batch(total_collected, had_overflow, Instant::now());
    (pending, disconnected)
}

fn flush_batches(
    pending: &mut PendingBatch,
    deduper: &mut StampDeduplicator,
    session: &mut Session<'_>,
) -> bool {
    let tags: Vec<String> = pending.paths_by_tag.keys().cloned().collect();
    for tag in tags {
        let Some(entries) = pending.paths_by_tag.get(&tag) else {
            continue;
        };
        let force_root = pending.force_root_tags.contains(&tag);
        let mut changed: Vec<(String, PathBuf, FileStamp)> = Vec::new();
        for (rel_path, host_path) in entries {
            if let Some(stamp) = deduper.check_changed(host_path) {
                changed.push((rel_path.clone(), host_path.clone(), stamp));
            } else if force_root && rel_path == "." {
                changed.push((
                    rel_path.clone(),
                    host_path.clone(),
                    read_file_stamp(host_path),
                ));
            }
        }
        if changed.is_empty() {
            pending.paths_by_tag.remove(&tag);
            pending.force_root_tags.remove(&tag);
            continue;
        }
        for chunk in changed.chunks(MAX_INVALIDATE_PATHS_PER_RPC) {
            let paths: Vec<String> = chunk.iter().map(|(rel, _, _)| rel.clone()).collect();
            if session.invalidate_paths(&tag, paths).is_err() {
                return false;
            }
            for (_, host_path, stamp) in chunk {
                deduper.commit(host_path.clone(), *stamp);
            }
        }
        pending.paths_by_tag.remove(&tag);
        pending.force_root_tags.remove(&tag);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vm_protocol::{
        ALL_CAPABILITIES, MAX_FRAME, MAX_JOBS, Request, Response, VERSION, read_frame, write_frame,
    };
    use std::{
        os::unix::net::UnixListener,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering as AtomicOrdering},
        },
    };

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
            % 1_000_000_000;
        let dir = PathBuf::from("/tmp").join(format!("hvf-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn maps_and_filters_event_paths_safely() {
        let dir = unique_temp_dir("filter");
        let canonical = fs::canonicalize(&dir).unwrap();
        let shares = vec![RegisteredShare {
            tag: "share-0".to_owned(),
            canonical_root: canonical.clone(),
            raw_root: dir.clone(),
        }];

        let src_ev = map_event_path(&canonical.join("web/src/token.ts"), &shares).unwrap();
        assert_eq!(src_ev.tag, "share-0");
        assert_eq!(src_ev.rel_path, "web/src/token.ts");

        // Atomic-save temp files in source directories MUST NOT be ignored.
        let atomic_tmp = map_event_path(&canonical.join("web/src/.token.ts.tmp"), &shares).unwrap();
        assert_eq!(atomic_tmp.rel_path, "web/src/.token.ts.tmp");
        let atomic_tmp2 = map_event_path(&canonical.join("src/foo.ts.tmp"), &shares).unwrap();
        assert_eq!(atomic_tmp2.rel_path, "src/foo.ts.tmp");

        // Regular source files and directories named `build`, `dist`, or `target`
        // (both nested and top-level) MUST map so source folders like `src/build/config.ts`
        // and host-built outputs like `apps/web/dist` keep hot-reloading.
        for kept in [
            "src/build.rs",
            "src/target.ts",
            "src/dist.ts",
            "src/build/config.ts",
            "apps/web/dist/index.js",
            "dist/bundle.js",
            "build/output.js",
            "target/debug/hack-vmm",
        ] {
            let ev = map_event_path(&canonical.join(kept), &shares)
                .unwrap_or_else(|| panic!("expected '{kept}' to map for hot reload"));
            assert_eq!(ev.rel_path, kept);
        }

        let root_ev = map_event_path(&canonical, &shares).unwrap();
        assert_eq!(root_ev.rel_path, ".");

        // Ignored VCS/dependency/framework-cache/editor-swap paths.
        for ignored in [
            ".git/index",
            "web/node_modules/react/index.js",
            ".next/cache/webpack/chunk.js",
            ".turbo/runs/1.log",
            ".vite/deps/chunk.js",
            ".nuxt/types.d.ts",
            ".svelte-kit/output/client/app.js",
            ".parcel-cache/abc",
            ".cache/babel/entry.json",
            ".bun/install/cache/pkg.tgz",
            "src/.DS_Store",
            "src/.token.ts.swp",
            "src/.token.ts.swo",
            "src/token.ts~",
        ] {
            assert!(
                map_event_path(&canonical.join(ignored), &shares).is_none(),
                "expected '{ignored}' to be ignored"
            );
        }
        assert!(map_event_path(Path::new("/unrelated/path"), &shares).is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stamp_deduplicator_suppresses_echo_and_detects_real_changes_and_deletes() {
        let dir = unique_temp_dir("dedup");
        let file = dir.join("token.ts");
        fs::write(&file, b"v1").unwrap();

        let mut dedup = StampDeduplicator::new();
        assert!(dedup.should_notify(&file), "first edit must notify");
        assert!(
            !dedup.should_notify(&file),
            "unchanged metadata (e.g. utimensat echo) must be suppressed"
        );

        fs::write(&file, b"v2-longer").unwrap();
        assert!(dedup.should_notify(&file), "modified content must notify");
        assert!(!dedup.should_notify(&file), "second echo suppressed");

        fs::remove_file(&file).unwrap();
        assert!(dedup.should_notify(&file), "deletion must notify");
        assert!(!dedup.should_notify(&file), "repeated delete suppressed");

        fs::write(&file, b"v3").unwrap();
        assert!(dedup.should_notify(&file), "recreation must notify");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stamp_deduplicator_evicts_oldest_single_entry_instead_of_clearing_table() {
        let dir = unique_temp_dir("lru");
        let files: Vec<PathBuf> = (0..5)
            .map(|idx| {
                let p = dir.join(format!("f{idx}.ts"));
                fs::write(&p, format!("content-{idx}")).unwrap();
                p
            })
            .collect();

        let mut dedup = StampDeduplicator::with_capacity(3);
        assert!(dedup.should_notify(&files[0]));
        assert!(dedup.should_notify(&files[1]));
        assert!(dedup.should_notify(&files[2]));
        assert_eq!(dedup.len(), 3);

        // Refresh files[0] (re-commit with modified content) so files[1] becomes oldest.
        fs::write(&files[0], b"content-0-updated").unwrap();
        assert!(dedup.should_notify(&files[0]));
        assert_eq!(dedup.len(), 3);

        // Committing a 4th distinct file must evict ONLY files[1], preserving files[0] and files[2].
        assert!(dedup.should_notify(&files[3]));
        assert_eq!(dedup.len(), 3);
        assert!(
            !dedup.should_notify(&files[0]),
            "refreshed entry must remain suppressed"
        );
        assert!(
            !dedup.should_notify(&files[2]),
            "recent entry must remain suppressed"
        );
        assert!(
            !dedup.should_notify(&files[3]),
            "newest entry must remain suppressed"
        );
        assert!(
            dedup.should_notify(&files[1]),
            "evicted oldest entry must notify again when seen"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adaptive_coalescer_widens_on_burst_and_cools_down_to_interactive_window() {
        let mut coalescer = BurstCoalescer::new();
        let t0 = Instant::now();
        assert_eq!(coalescer.window_for(t0), INTERACTIVE_COALESCE_WINDOW);

        // Small interactive edit stays at 4ms.
        coalescer.record_batch(3, false, t0);
        assert_eq!(coalescer.window_for(t0), INTERACTIVE_COALESCE_WINDOW);

        // Burst > 32 paths widens to 75ms.
        coalescer.record_batch(BURST_PATH_THRESHOLD + 1, false, t0);
        assert_eq!(coalescer.window_for(t0), BURST_COALESCE_WINDOW);
        assert_eq!(
            coalescer.window_for(t0 + Duration::from_millis(100)),
            BURST_COALESCE_WINDOW
        );

        // After cooldown elapses without new bursts, snaps back to 4ms.
        let after_cooldown = t0 + BURST_COOLDOWN + Duration::from_millis(1);
        assert_eq!(
            coalescer.window_for(after_cooldown),
            INTERACTIVE_COALESCE_WINDOW
        );

        // Channel overflow also triggers burst mode even if drained path count is small.
        coalescer.record_batch(1, true, after_cooldown);
        assert_eq!(coalescer.window_for(after_cooldown), BURST_COALESCE_WINDOW);
    }

    #[test]
    fn overflow_tracker_preserves_small_overflows_and_collapses_extreme_overflows_to_root() {
        let tracker = OverflowTracker::new();
        let root = PathBuf::from("/tmp/project");

        // Small overflow preserves exact dropped paths.
        tracker.record_drop(WatchEvent {
            tag: "share-0".to_owned(),
            rel_path: "src/a.ts".to_owned(),
            host_path: root.join("src/a.ts"),
            share_root: root.clone(),
        });
        assert!(tracker.has_dirty());
        let mut pending = PendingBatch::new();
        let (added, had_overflow) = tracker.drain_into(&mut pending);
        assert!(had_overflow);
        assert_eq!(added, 1);
        assert!(pending.paths_by_tag["share-0"].contains_key("src/a.ts"));
        assert!(!pending.force_root_tags.contains("share-0"));
        assert!(!tracker.has_dirty());

        // Extreme overflow (> MAX_OVERFLOW_PATHS_PER_SHARE) collapses cleanly to forced root `"."`.
        for idx in 0..=MAX_OVERFLOW_PATHS_PER_SHARE {
            let rel = format!("pkg/f{idx}.js");
            tracker.record_drop(WatchEvent {
                tag: "share-0".to_owned(),
                rel_path: rel.clone(),
                host_path: root.join(&rel),
                share_root: root.clone(),
            });
        }
        let mut collapsed = PendingBatch::new();
        let (added, had_overflow) = tracker.drain_into(&mut collapsed);
        assert!(had_overflow);
        assert_eq!(added, 1);
        assert_eq!(
            collapsed.paths_by_tag["share-0"]
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            vec![".".to_owned()]
        );
        assert!(collapsed.force_root_tags.contains("share-0"));
    }

    #[test]
    fn live_watcher_delivers_in_place_and_atomic_edits_over_persistent_session() {
        let dir = unique_temp_dir("live");
        let share_dir = dir.join("project");
        fs::create_dir_all(share_dir.join("src")).unwrap();
        let token_file = share_dir.join("src/token.ts");
        fs::write(&token_file, b"initial").unwrap();

        let sock_path = dir.join("agent.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let received = Arc::new(std::sync::Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let received_srv = Arc::clone(&received);
        let hello_count = Arc::new(AtomicUsize::new(0));
        let hello_srv = Arc::clone(&hello_count);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let server = thread::spawn(move || {
            let boot = "12345678-0000-4000-a000-000000000001".to_owned();
            let inc = "12345678-0000-4000-a000-000000000002".to_owned();
            while !stop_srv.load(AtomicOrdering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                        while let Ok(frame) = read_frame::<Request>(&mut stream) {
                            let resp = match frame.message {
                                Request::Hello { .. } => {
                                    hello_srv.fetch_add(1, AtomicOrdering::SeqCst);
                                    Response::Welcome {
                                        version: VERSION,
                                        capabilities: ALL_CAPABILITIES,
                                        max_frame: MAX_FRAME as u32,
                                        max_jobs: MAX_JOBS,
                                        output_retention: 65536,
                                        boot: boot.clone(),
                                        incarnation: inc.clone(),
                                    }
                                }
                                Request::InvalidatePaths { mount_tag, paths } => {
                                    let count = paths.len() as u32;
                                    received_srv.lock().unwrap().push((mount_tag, paths));
                                    Response::Invalidated { count }
                                }
                                _ => Response::Ack {},
                            };
                            if write_frame(&mut stream, frame.channel, true, &resp).is_err() {
                                break;
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let handle = spawn_share_watcher(
            vec![WatchedShare {
                tag: "share-0".to_owned(),
                host_root: share_dir.clone(),
            }],
            sock_path.clone(),
        )
        .expect("share watcher must start");

        // Give OS stream a moment to attach before mutating.
        thread::sleep(Duration::from_millis(50));

        // 1. In-place edit
        fs::write(&token_file, b"export const TOKEN = 'edit1';\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if received
                .lock()
                .unwrap()
                .iter()
                .any(|(tag, paths)| tag == "share-0" && paths.iter().any(|p| p == "src/token.ts"))
            {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            received
                .lock()
                .unwrap()
                .iter()
                .any(|(tag, paths)| tag == "share-0" && paths.iter().any(|p| p == "src/token.ts")),
            "expected src/token.ts invalidation on in-place write; got {:?}",
            received.lock().unwrap()
        );

        // 2. Atomic rename edit (reusing the same persistent agent.sock session without extra Hello)
        received.lock().unwrap().clear();
        let tmp_file = share_dir.join("src/.token.ts.tmp");
        fs::write(&tmp_file, b"export const TOKEN = 'edit2-atomic';\n").unwrap();
        fs::rename(&tmp_file, &token_file).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if received
                .lock()
                .unwrap()
                .iter()
                .any(|(tag, paths)| tag == "share-0" && paths.iter().any(|p| p == "src/token.ts"))
            {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            received
                .lock()
                .unwrap()
                .iter()
                .any(|(tag, paths)| tag == "share-0" && paths.iter().any(|p| p == "src/token.ts")),
            "expected src/token.ts invalidation on atomic rename; got {:?}",
            received.lock().unwrap()
        );
        assert_eq!(
            hello_count.load(AtomicOrdering::SeqCst),
            1,
            "persistent agent.sock session must be reused across edits with a single Hello"
        );

        drop(handle);
        stop.store(true, AtomicOrdering::Release);
        let _ = server.join();
        let _ = fs::remove_dir_all(&dir);
    }
}
