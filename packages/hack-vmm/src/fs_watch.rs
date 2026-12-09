//! Host-to-guest VirtioFS hot-reload watcher (`CAP_FS_NOTIFY`).
//!
//! Runs inside the detached `hack-vmm` machine worker process for the lifetime of a
//! microVM. Uses OS-native filesystem notifications (`FSEvents` on macOS via
//! `notify 9`, `inotify` on Linux via `notify 8`) with zero pre-boot directory
//! walk on macOS, coalesces bursts within a short window, suppresses `utimensat`
//! feedback loops via bounded host `(ino, mtime, size)` stamp tracking, and
//! delivers `Request::InvalidatePaths` over `agent.sock`.
//!
//! While idle (no active edit bursts for 2 seconds), the vsock session is closed
//! and the dispatch thread blocks in the kernel with zero periodic wakeups.

use hack_vm_protocol::{CAP_FS_NOTIFY, client::Session};
use notify::{Event, EventKind, RecommendedWatcher, Watcher};
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::{Component, Path, PathBuf},
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Environment variable that disables the host hot-reload watcher when set and non-empty.
pub const NO_HOT_RELOAD_ENV: &str = "HACK_VMM_NO_HOT_RELOAD";

/// Legacy environment switch honored for parity with `runtime-core`'s hot-reload policy.
pub const LEGACY_NO_HOT_RELOAD_ENV: &str = "SMOL_NO_HOT_RELOAD";

/// Maximum paths sent in a single `Request::InvalidatePaths` frame (protocol limit is 128).
const MAX_INVALIDATE_PATHS_PER_RPC: usize = 128;

/// Bounded queue depth between the OS watcher callback and the dispatch thread.
const EVENT_CHANNEL_CAPACITY: usize = 4096;

/// Short coalescing window so atomic save (write temp + rename) collapses into one RPC.
const COALESCE_WINDOW: Duration = Duration::from_millis(4);

/// Close the cached `agent.sock` session after this much silence so idle VMs keep
/// zero open peer slots and zero periodic timer wakeups.
const IDLE_SESSION_CLOSE: Duration = Duration::from_secs(2);

/// Per-RPC timeout for `InvalidatePaths` delivery (generous enough to survive host CPU bursts).
const AGENT_RPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum connect/negotiate/flush attempts per edit burst before dropping.
const MAX_FLUSH_ATTEMPTS: usize = 3;

/// Bounded host metadata stamp cache to suppress guest `utimensat` echo loops.
const MAX_STAMP_CACHE_ENTRIES: usize = 4096;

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

/// Returns true if a relative path under a watched share should be ignored (bulk
/// metadata/dependency trees or unsafe segments).
fn should_ignore_relative(rel: &Path) -> bool {
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                if seg == ".git" || seg == "node_modules" {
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

struct StampDeduplicator {
    seen: HashMap<PathBuf, FileStamp>,
}

impl StampDeduplicator {
    fn new() -> Self {
        Self {
            seen: HashMap::new(),
        }
    }

    /// Returns `Some(current_stamp)` if `host_path`'s current `(ino, mtime, size)` (or
    /// missing status) differs from the last successfully delivered stamp, without mutating
    /// the cache until delivery succeeds.
    fn check_changed(&self, host_path: &Path) -> Option<FileStamp> {
        let current = read_file_stamp(host_path);
        if self.seen.get(host_path) == Some(&current) {
            None
        } else {
            Some(current)
        }
    }

    /// Record a stamp after `Request::InvalidatePaths` succeeds so retries on transient
    /// session failures are never suppressed.
    fn commit(&mut self, host_path: PathBuf, stamp: FileStamp) {
        if self.seen.len() >= MAX_STAMP_CACHE_ENTRIES {
            self.seen.clear();
        }
        self.seen.insert(host_path, stamp);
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
    let callback_tx = tx.clone();
    let callback_shares = registered.clone();

    let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        let Ok(event) = result else {
            return;
        };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        for path in &event.paths {
            if let Some(mapped) = map_event_path(path, &callback_shares) {
                let _ = callback_tx.try_send(mapped);
            }
        }
    })
    .ok()?;

    if register_watched_roots(&mut watcher, &watch_roots).is_err() {
        return None;
    }

    let dispatch_thread = thread::Builder::new()
        .name("hack-vmm-fs-watch".to_owned())
        .spawn(move || run_dispatch_loop(rx, &agent_sock))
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

fn connect_and_flush_once(
    agent_sock: &Path,
    pending: &mut BTreeMap<String, BTreeMap<String, PathBuf>>,
    deduper: &mut StampDeduplicator,
) -> bool {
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
            return false;
        }
        if flush_batches(pending, deduper, &mut session) {
            return true;
        }
    }
    false
}

fn run_dispatch_loop(rx: mpsc::Receiver<WatchEvent>, agent_sock: &Path) {
    let mut deduper = StampDeduplicator::new();

    // Block in kernel with zero periodic wakeups while no active burst session is open.
    while let Ok(first) = rx.recv() {
        let (mut pending, mut disconnected) = collect_burst(&rx, first);

        let mut connected_stream: Option<UnixStream> = None;
        for attempt in 0..MAX_FLUSH_ATTEMPTS {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(25 * (1u64 << (attempt - 1))));
            }
            let Some(stream) = connect_notify_stream(agent_sock) else {
                continue;
            };
            connected_stream = Some(stream);
            break;
        }
        let Some(stream) = connected_stream else {
            if disconnected {
                break;
            }
            continue;
        };

        let mut session = match Session::negotiate(&stream, AGENT_RPC_TIMEOUT) {
            Ok(session) if session.has_capability(CAP_FS_NOTIFY) => session,
            _ => {
                drop(stream);
                let _ = connect_and_flush_once(agent_sock, &mut pending, &mut deduper);
                if disconnected {
                    break;
                }
                continue;
            }
        };

        if !flush_batches(&mut pending, &mut deduper, &mut session) {
            drop(session);
            drop(stream);
            let _ = connect_and_flush_once(agent_sock, &mut pending, &mut deduper);
            if disconnected {
                break;
            }
            continue;
        }
        if disconnected {
            break;
        }

        // Reuse the negotiated session for rapid subsequent edits, closing after idle grace.
        // If a reused session has gone stale, reconnect with bounded retries and replay the
        // exact pending batch instead of dropping the edit.
        loop {
            match rx.recv_timeout(IDLE_SESSION_CLOSE) {
                Ok(ev) => {
                    let (mut burst, eof) = collect_burst(&rx, ev);
                    disconnected = eof;
                    if !flush_batches(&mut burst, &mut deduper, &mut session) {
                        drop(session);
                        drop(stream);
                        let _ = connect_and_flush_once(agent_sock, &mut burst, &mut deduper);
                        if disconnected {
                            return;
                        }
                        break;
                    }
                    if disconnected {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn collect_burst(
    rx: &mpsc::Receiver<WatchEvent>,
    first: WatchEvent,
) -> (BTreeMap<String, BTreeMap<String, PathBuf>>, bool) {
    let mut pending: BTreeMap<String, BTreeMap<String, PathBuf>> = BTreeMap::new();
    insert_pending(&mut pending, first);

    let deadline = Instant::now() + COALESCE_WINDOW;
    let mut total_collected = 1usize;
    let mut disconnected = false;
    while total_collected < MAX_INVALIDATE_PATHS_PER_RPC * 2 {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(remaining) {
            Ok(ev) => {
                if insert_pending(&mut pending, ev) {
                    total_collected += 1;
                }
            }
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                disconnected = true;
                break;
            }
        }
    }
    (pending, disconnected)
}

fn insert_pending(
    pending: &mut BTreeMap<String, BTreeMap<String, PathBuf>>,
    ev: WatchEvent,
) -> bool {
    let entry = pending.entry(ev.tag).or_default();
    entry.insert(ev.rel_path, ev.host_path).is_none()
}

fn flush_batches(
    pending: &mut BTreeMap<String, BTreeMap<String, PathBuf>>,
    deduper: &mut StampDeduplicator,
    session: &mut Session<'_>,
) -> bool {
    let tags: Vec<String> = pending.keys().cloned().collect();
    for tag in tags {
        let Some(entries) = pending.get(&tag) else {
            continue;
        };
        let mut changed: Vec<(String, PathBuf, FileStamp)> = Vec::new();
        for (rel_path, host_path) in entries {
            if let Some(stamp) = deduper.check_changed(host_path) {
                changed.push((rel_path.clone(), host_path.clone(), stamp));
            }
        }
        if changed.is_empty() {
            pending.remove(&tag);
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
        pending.remove(&tag);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vm_protocol::{
        ALL_CAPABILITIES, MAX_FRAME, MAX_JOBS, Request, Response, VERSION, read_frame, write_frame,
    };
    use std::{os::unix::net::UnixListener, sync::Arc};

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

        let root_ev = map_event_path(&canonical, &shares).unwrap();
        assert_eq!(root_ev.rel_path, ".");

        assert!(map_event_path(&canonical.join(".git/index"), &shares).is_none());
        assert!(
            map_event_path(&canonical.join("web/node_modules/react/index.js"), &shares).is_none()
        );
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
    fn live_watcher_delivers_in_place_and_atomic_edits_to_agent_socket() {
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
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let server = thread::spawn(move || {
            let boot = "12345678-0000-4000-a000-000000000001".to_owned();
            let inc = "12345678-0000-4000-a000-000000000002".to_owned();
            while !stop_srv.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                        while let Ok(frame) = read_frame::<Request>(&mut stream) {
                            let resp = match frame.message {
                                Request::Hello { .. } => Response::Welcome {
                                    version: VERSION,
                                    capabilities: ALL_CAPABILITIES,
                                    max_frame: MAX_FRAME as u32,
                                    max_jobs: MAX_JOBS,
                                    output_retention: 65536,
                                    boot: boot.clone(),
                                    incarnation: inc.clone(),
                                },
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

        // 2. Atomic rename edit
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

        drop(handle);
        stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = server.join();
        let _ = fs::remove_dir_all(&dir);
    }
}
