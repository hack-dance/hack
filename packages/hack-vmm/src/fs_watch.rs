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
    env,
    ffi::CStr,
    fs,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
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

/// Environment variable supplying comma-separated hot-reload skip/include rules.
///
/// Forwarded by `runtime-core` from `HACK_NATIVE_HOT_RELOAD_SKIP`.
pub const HOT_RELOAD_SKIP_ENV: &str = "HACK_VMM_HOT_RELOAD_SKIP";

/// Fallback environment variable honored when `hack-vmm` is invoked directly outside `runtime-core`.
pub const NATIVE_HOT_RELOAD_SKIP_ENV: &str = "HACK_NATIVE_HOT_RELOAD_SKIP";

/// Project-relative ignore file read per share root (without following symlinks).
pub const PROJECT_HOT_RELOAD_IGNORE_REL: &str = ".hack/hot-reload-ignore";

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

/// Proactive host-side idle timeout for a persistent `agent.sock` watch session.
///
/// Strictly shorter than the guest `hack-vm-agent` 5-minute safety cap so the host closes
/// idle sessions cleanly before the guest timer fires — avoiding a 2 s `AGENT_RPC_TIMEOUT`
/// wait on the next edit even if a vsock-to-Unix proxy delays propagating guest close.
/// After closing, the dispatch loop blocks in `rx.recv()` with zero idle wakeups.
const HOST_PERSISTENT_IDLE_TIMEOUT: Duration = Duration::from_secs(4 * 60);

/// Maximum connect/negotiate/flush attempts per edit burst before dropping.
const MAX_FLUSH_ATTEMPTS: usize = 3;

/// Bounded host metadata stamp cache capacity to suppress echo loops without full wipes
/// during >4,096-file bursts (e.g. `bun install`, 5000-file benchmarks).
const MAX_STAMP_CACHE_ENTRIES: usize = 8192;

/// Maximum exact overflowed paths tracked per share before collapsing to the share root `"."`.
const MAX_OVERFLOW_PATHS_PER_SHARE: usize = 128;

/// Maximum bytes read from a share's `.hack/hot-reload-ignore` file.
const MAX_SKIP_FILE_BYTES: usize = 64 * 1024;

/// Maximum number of custom skip/include rules accepted per source (project file or env).
const MAX_SKIP_RULES: usize = 64;

/// Maximum byte length of a single skip/include rule.
const MAX_SKIP_RULE_BYTES: usize = 256;

/// Default directory or file path segments ignored under watched shares to avoid flooding
/// watchers with VCS metadata, framework caches, and package dependency trees.
///
/// Intentionally does **not** ignore `dist`, `build`, or `target` so source directories
/// (e.g. `src/build/config.ts`) and host-built outputs watched by guest dev servers
/// (e.g. `apps/web/dist`) continue hot-reloading. Projects can add or negate entries via
/// `.hack/hot-reload-ignore` or `HACK_NATIVE_HOT_RELOAD_SKIP`.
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

/// A single parsed skip or negate (`!`) rule.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SkipMatcher {
    /// Matches a single path segment at any depth (e.g. `dist`, `.venv`).
    Segment(String),
    /// Matches a share-relative path prefix (e.g. `/build`, `apps/web/dist`).
    Prefix(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkipRule {
    negated: bool,
    matcher: SkipMatcher,
}

impl SkipRule {
    /// Matches a path prefix `prefix` at its exact leaf depth (gitignore semantics).
    fn matches_exact(&self, prefix: &[&str]) -> bool {
        let Some(&leaf) = prefix.last() else {
            return false;
        };
        match &self.matcher {
            SkipMatcher::Segment(seg) => leaf == seg,
            SkipMatcher::Prefix(expected) => {
                prefix.len() == expected.len()
                    && expected
                        .iter()
                        .zip(prefix.iter())
                        .all(|(exp, actual)| exp == actual)
            }
        }
    }
}

/// Ordered per-share skip policy evaluated on top of [`IGNORED_PATH_SEGMENTS`].
///
/// Rules are evaluated ancestor-by-ancestor from root to leaf (gitignore semantics) in
/// order (defaults -> per-share `.hack/hot-reload-ignore` -> global
/// `HACK_VMM_HOT_RELOAD_SKIP` env override); the last matching rule at each depth wins.
/// Once any ancestor directory is ignored, descendants under it stay ignored and cannot be
/// re-included by a negated rule unless that ancestor itself is un-ignored first.
/// Editor swap suffixes (`.swp`, `.swo`, `~`) and unsafe path components are always
/// ignored regardless of custom rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct HotReloadSkipPolicy {
    rules: Vec<SkipRule>,
}

impl HotReloadSkipPolicy {
    #[cfg(test)]
    fn from_rules(rules: Vec<SkipRule>) -> Self {
        Self { rules }
    }

    fn load_for_share(share_root: &Path, env_rules: &[SkipRule]) -> Self {
        let mut rules = load_project_skip_rules(share_root);
        rules.extend(env_rules.iter().cloned());
        Self { rules }
    }

    fn is_ignored(&self, parts: &[&str]) -> bool {
        if parts.iter().any(|seg| is_ignored_editor_temp_name(seg)) {
            return true;
        }
        for depth in 1..=parts.len() {
            let prefix = &parts[..depth];
            let leaf = prefix[depth - 1];
            let mut ignored = IGNORED_PATH_SEGMENTS.contains(&leaf);
            for rule in &self.rules {
                if rule.matches_exact(prefix) {
                    ignored = !rule.negated;
                }
            }
            if ignored {
                return true;
            }
        }
        false
    }

    /// Normalize a relative path under a share root into the safe UTF-8 string required by
    /// `Request::InvalidatePaths` (`"."` for the share root itself), or `None` if ignored
    /// or unsafe.
    #[cfg(test)]
    fn normalize_relative_path(&self, rel: &Path) -> Option<String> {
        self.normalize_under(Path::new(""), rel)
    }

    /// Like [`Self::normalize_relative_path`], for a share located at `prefix` below the
    /// directory that owns the rules. Rules see the prefixed path; the result does not.
    fn normalize_under(&self, prefix: &Path, rel: &Path) -> Option<String> {
        let mut parts = Self::safe_parts(prefix)?;
        let share_depth = parts.len();
        parts.extend(Self::safe_parts(rel)?);
        if self.is_ignored(&parts) {
            return None;
        }
        let share_parts = &parts[share_depth..];
        if share_parts.is_empty() {
            Some(".".to_owned())
        } else {
            Some(share_parts.join("/"))
        }
    }

    fn safe_parts(rel: &Path) -> Option<Vec<&str>> {
        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => {
                    let s = seg.to_str()?;
                    if s.is_empty() || s.contains('\0') || s == ".." {
                        return None;
                    }
                    parts.push(s);
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
                Component::CurDir => {}
            }
        }
        Some(parts)
    }
}

/// Parse one literal skip/include rule.
///
/// Syntax:
/// - Optional leading `!` negates (re-enables hot reload for matching paths).
/// - Leading `/` or `./`, or any internal `/`, creates a share-relative prefix rule
///   (e.g. `/build` skips `build/...` while keeping `src/build/config.ts`).
/// - A single bare segment (with optional trailing `/`, e.g. `target` or `target/`)
///   matches that segment at any depth.
/// - Rejects empty rules, `.` / `..` segments, `//`, `\`, NUL, ASCII control characters,
///   and glob metacharacters (`*`, `?`).
fn parse_skip_rule(raw: &str) -> Option<SkipRule> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SKIP_RULE_BYTES {
        return None;
    }
    let (negated, rest) = match trimmed.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    if rest.is_empty() {
        return None;
    }
    if rest.bytes().any(|b| {
        b == 0 || b == b'\\' || b == b'*' || b == b'?' || b == b',' || b < 0x20 || b == 0x7f
    }) {
        return None;
    }

    let (anchored, after_lead) = if let Some(stripped) = rest.strip_prefix('/') {
        (true, stripped)
    } else if let Some(stripped) = rest.strip_prefix("./") {
        (true, stripped)
    } else {
        (false, rest)
    };

    let cleaned = after_lead.strip_suffix('/').unwrap_or(after_lead);
    if cleaned.is_empty() {
        return None;
    }

    let segments: Vec<&str> = cleaned.split('/').collect();
    if segments
        .iter()
        .any(|seg| seg.is_empty() || *seg == "." || *seg == ".." || seg.trim() != *seg)
    {
        return None;
    }

    let matcher = if anchored || segments.len() > 1 {
        SkipMatcher::Prefix(segments.into_iter().map(str::to_owned).collect())
    } else {
        SkipMatcher::Segment(segments[0].to_owned())
    };
    Some(SkipRule { negated, matcher })
}

fn parse_skip_rules_csv(raw: &str) -> Vec<SkipRule> {
    let mut rules = Vec::new();
    for part in raw.split(',') {
        if rules.len() >= MAX_SKIP_RULES {
            break;
        }
        if let Some(rule) = parse_skip_rule(part) {
            rules.push(rule);
        }
    }
    rules
}

fn contains_inline_hash_comment(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    bytes
        .windows(2)
        .any(|pair| pair[0].is_ascii_whitespace() && pair[1] == b'#')
}

fn format_line_preview(lines: &[usize]) -> String {
    if lines.len() <= 5 {
        lines
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        let head = lines[..5]
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!("{head}, ...")
    }
}

/// Returns the first strict ancestor path that is ignored under `policy` for a negated
/// multi-segment prefix rule (e.g. `.cache` for `!.cache/generated`), meaning the negation
/// can never match under gitignore semantics.
fn blocked_ancestor_for_negation(policy: &HotReloadSkipPolicy, rule: &SkipRule) -> Option<String> {
    if !rule.negated {
        return None;
    }
    let SkipMatcher::Prefix(prefix) = &rule.matcher else {
        return None;
    };
    if prefix.len() < 2 {
        return None;
    }
    let parts: Vec<&str> = prefix.iter().map(String::as_str).collect();
    for depth in 1..parts.len() {
        let ancestor = &parts[..depth];
        let leaf = ancestor[depth - 1];
        let mut ignored = IGNORED_PATH_SEGMENTS.contains(&leaf);
        for candidate in &policy.rules {
            if candidate.matches_exact(ancestor) {
                ignored = !candidate.negated;
            }
        }
        if ignored {
            return Some(ancestor.join("/"));
        }
    }
    None
}

fn parse_skip_rules_lines_with_warnings(content: &str) -> (Vec<SkipRule>, Vec<String>) {
    let mut rules = Vec::new();
    let mut accepted_meta: Vec<(usize, String, SkipRule)> = Vec::new();
    let mut warnings = Vec::new();
    let mut invalid_lines: Vec<usize> = Vec::new();
    let mut inline_comment_lines: Vec<usize> = Vec::new();
    let mut dropped_extra = 0usize;
    let body = content.strip_prefix('\u{feff}').unwrap_or(content);

    for (idx, raw_line) in body.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if contains_inline_hash_comment(trimmed) {
            inline_comment_lines.push(line_no);
            continue;
        }
        match parse_skip_rule(trimmed) {
            Some(rule) => {
                if rules.len() < MAX_SKIP_RULES {
                    accepted_meta.push((line_no, trimmed.to_owned(), rule.clone()));
                    rules.push(rule);
                } else {
                    dropped_extra += 1;
                }
            }
            None => {
                invalid_lines.push(line_no);
            }
        }
    }

    if !inline_comment_lines.is_empty() {
        let preview = format_line_preview(&inline_comment_lines);
        warnings.push(format!(
            "{PROJECT_HOT_RELOAD_IGNORE_REL} skipped {} line(s) with inline # comments \
             (line(s) {preview}; put # comments on their own line).",
            inline_comment_lines.len()
        ));
    }
    if !invalid_lines.is_empty() {
        let preview = format_line_preview(&invalid_lines);
        warnings.push(format!(
            "{PROJECT_HOT_RELOAD_IGNORE_REL} skipped {} invalid rule(s) (line(s) {preview}; \
             use literal folder names or share-relative paths with optional leading ! and no \
             wildcards or ..).",
            invalid_lines.len()
        ));
    }
    if dropped_extra > 0 {
        warnings.push(format!(
            "{PROJECT_HOT_RELOAD_IGNORE_REL} has more than {MAX_SKIP_RULES} rules; \
             {dropped_extra} extra rule(s) after the first {MAX_SKIP_RULES} were ignored."
        ));
    }

    let policy = HotReloadSkipPolicy {
        rules: rules.clone(),
    };
    for (line_no, raw, rule) in &accepted_meta {
        if let Some(ancestor) = blocked_ancestor_for_negation(&policy, rule) {
            let negate_example =
                if ancestor.contains('/') || IGNORED_PATH_SEGMENTS.contains(&ancestor.as_str()) {
                    format!("!{ancestor}")
                } else {
                    format!("!/{ancestor}")
                };
            warnings.push(format!(
                "{PROJECT_HOT_RELOAD_IGNORE_REL} line {line_no} (\"{raw}\") has no effect \
                 because parent directory \"{ancestor}\" is ignored; negate the parent first \
                 (for example \"{negate_example}\")."
            ));
        }
    }

    (rules, warnings)
}

fn load_env_skip_rules() -> Vec<SkipRule> {
    let raw = env::var(HOT_RELOAD_SKIP_ENV)
        .ok()
        .filter(|val| !val.is_empty())
        .or_else(|| {
            env::var(NATIVE_HOT_RELOAD_SKIP_ENV)
                .ok()
                .filter(|val| !val.is_empty())
        });
    raw.map(|val| parse_skip_rules_csv(&val))
        .unwrap_or_default()
}

fn open_dir_nofollow(parent_fd: RawFd, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: `name` is a valid NUL-terminated C string and `parent_fd` is an open directory fd.
    let fd = unsafe {
        libc::openat(
            parent_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh owned file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_regular_file_nofollow(parent_fd: RawFd, name: &CStr) -> io::Result<fs::File> {
    // SAFETY: `name` is a valid NUL-terminated C string and `parent_fd` is an open directory fd.
    // `O_NONBLOCK` prevents hanging if the target is a FIFO before `is_file()` rejects it.
    let fd = unsafe {
        libc::openat(
            parent_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a fresh owned file descriptor.
    let file = unsafe { fs::File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "hot-reload ignore entry is not a regular file",
        ));
    }
    Ok(file)
}

/// Safely load `<share_root>/.hack/hot-reload-ignore` without following symlinks and with
/// a strict 64 KiB read bound, returning parsed rules plus any user-visible warnings for
/// symlinked/non-regular, oversized, non-UTF-8, unreadable, invalid, or truncated files.
/// Missing files produce no warning so watcher startup stays quiet by default.
fn load_project_skip_rules_with_warnings(share_root: &Path) -> (Vec<SkipRule>, Vec<String>) {
    let Ok(root_dir) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(share_root)
    else {
        return (Vec::new(), Vec::new());
    };
    let hack_dir = match open_dir_nofollow(root_dir.as_raw_fd(), c".hack") {
        Ok(fd) => fd,
        Err(err) => {
            if err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ENOTDIR) {
                return (Vec::new(), Vec::new());
            }
            if err.raw_os_error() == Some(libc::ELOOP) {
                return (
                    Vec::new(),
                    vec![format!(
                        "{PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because .hack is a symlink."
                    )],
                );
            }
            return (Vec::new(), Vec::new());
        }
    };
    let file = match open_regular_file_nofollow(hack_dir.as_raw_fd(), c"hot-reload-ignore") {
        Ok(file) => file,
        Err(err) => {
            if err.kind() == io::ErrorKind::NotFound {
                return (Vec::new(), Vec::new());
            }
            let message = if err.raw_os_error() == Some(libc::ELOOP)
                || err.kind() == io::ErrorKind::InvalidInput
            {
                format!(
                    "{PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because it is a symlink or not a regular file."
                )
            } else {
                format!("{PROJECT_HOT_RELOAD_IGNORE_REL} could not be read and was ignored.")
            };
            return (Vec::new(), vec![message]);
        }
    };
    let mut bytes = Vec::new();
    if file
        .take((MAX_SKIP_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return (
            Vec::new(),
            vec![format!(
                "{PROJECT_HOT_RELOAD_IGNORE_REL} could not be read and was ignored."
            )],
        );
    }
    if bytes.len() > MAX_SKIP_FILE_BYTES {
        return (
            Vec::new(),
            vec![format!(
                "{PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because it exceeds the 64 KiB size limit."
            )],
        );
    }
    let Ok(content) = String::from_utf8(bytes) else {
        return (
            Vec::new(),
            vec![format!(
                "{PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because it is not valid UTF-8."
            )],
        );
    };
    parse_skip_rules_lines_with_warnings(&content)
}

fn load_project_skip_rules(share_root: &Path) -> Vec<SkipRule> {
    let (rules, warnings) = load_project_skip_rules_with_warnings(share_root);
    for warning in warnings {
        eprintln!("hack-vmm: warning: {}: {warning}", share_root.display());
    }
    rules
}

/// A host VirtioFS share observed for hot-reload propagation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedShare {
    /// VirtioFS mount tag exposed inside the guest (e.g. `"share-0"`).
    pub tag: String,
    /// Absolute host directory root backing this share.
    pub host_root: PathBuf,
    /// Directory whose `.hack/hot-reload-ignore` applies and that skip rules are relative
    /// to. `None`, or a directory that does not contain `host_root`, selects `host_root`.
    pub rules_root: Option<PathBuf>,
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
    /// Location of this share below the directory that owns `skip_policy`.
    rules_prefix: PathBuf,
    skip_policy: HotReloadSkipPolicy,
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

/// Resolve an OS event path against every registered share that contains it.
///
/// Shares can overlap (a project root and one of its subdirectories). Each is a separate
/// guest filesystem with its own caches and watchers, so each needs its own invalidation.
fn map_event_paths<'a>(
    path: &'a Path,
    shares: &'a [RegisteredShare],
) -> impl Iterator<Item = WatchEvent> + 'a {
    shares
        .iter()
        .filter_map(move |share| map_share_event(path, share))
}

fn map_share_event(path: &Path, share: &RegisteredShare) -> Option<WatchEvent> {
    let (rel, host_path) = if let Ok(rel) = path.strip_prefix(&share.canonical_root) {
        (rel, path.to_path_buf())
    } else {
        let rel = path.strip_prefix(&share.raw_root).ok()?;
        let host_path = if rel.as_os_str().is_empty() {
            share.canonical_root.clone()
        } else {
            share.canonical_root.join(rel)
        };
        (rel, host_path)
    };
    Some(WatchEvent {
        tag: share.tag.clone(),
        rel_path: share
            .skip_policy
            .normalize_under(&share.rules_prefix, rel)?,
        host_path,
        share_root: share.canonical_root.clone(),
    })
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

/// Delivered stamps by share tag. Overlapping shares receive the same host path, and a
/// delivery to one must not suppress the other's.
type ShareDeduplicators = HashMap<String, StampDeduplicator>;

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

/// Start a background host-to-guest hot-reload watcher for VirtioFS shares.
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

    let env_rules = load_env_skip_rules();
    let mut registered = Vec::with_capacity(shares.len());
    let mut watch_roots = Vec::with_capacity(shares.len());
    for share in shares {
        if share.tag.is_empty() || !share.host_root.is_dir() {
            continue;
        }
        let canonical_root =
            fs::canonicalize(&share.host_root).unwrap_or_else(|_| share.host_root.clone());
        let (rules_root, rules_prefix) = share
            .rules_root
            .and_then(|root| fs::canonicalize(root).ok())
            .and_then(|root| {
                let prefix = canonical_root.strip_prefix(&root).ok()?.to_path_buf();
                Some((root, prefix))
            })
            .unwrap_or_else(|| (canonical_root.clone(), PathBuf::new()));
        let skip_policy = HotReloadSkipPolicy::load_for_share(&rules_root, &env_rules);
        watch_roots.push(canonical_root.clone());
        registered.push(RegisteredShare {
            tag: share.tag,
            canonical_root,
            raw_root: share.host_root,
            rules_prefix,
            skip_policy,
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
            for mapped in map_event_paths(path, &callback_shares) {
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

fn is_stream_peer_closed(stream: &UnixStream) -> bool {
    let mut pfd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
        revents: 0,
    };
    // SAFETY: `pfd` points to a valid single-element pollfd for the live stream fd.
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    if rc <= 0 {
        return false;
    }
    if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
        return true;
    }
    if (pfd.revents & libc::POLLIN) != 0 {
        let mut byte = 0u8;
        // SAFETY: `byte` is a valid 1-byte buffer; non-blocking peek leaves bytes unread.
        let n = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        if n == 0 {
            return true;
        }
    }
    false
}

fn run_dispatch_loop(
    rx: mpsc::Receiver<WatchEvent>,
    agent_sock: &Path,
    overflow: Arc<OverflowTracker>,
) {
    run_dispatch_loop_with_idle_timeout(rx, agent_sock, overflow, HOST_PERSISTENT_IDLE_TIMEOUT);
}

fn run_dispatch_loop_with_idle_timeout(
    rx: mpsc::Receiver<WatchEvent>,
    agent_sock: &Path,
    overflow: Arc<OverflowTracker>,
    host_idle_timeout: Duration,
) {
    let mut dedupers = ShareDeduplicators::new();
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
        // initial batch. Keep the session open for active edits, then proactively close it
        // after `host_idle_timeout` (before the guest's 5-minute safety cap) so idle periods
        // drop back to zero-wakeup `rx.recv()` and the next edit never stalls on a stale
        // half-open vsock proxy stream.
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
            if !flush_batches(&mut pending, &mut dedupers, &mut session) {
                continue;
            }
            flushed_initial = true;
            if disconnected {
                return;
            }

            loop {
                if overflow.has_dirty() {
                    let mut dirty = PendingBatch::new();
                    let (added, had_overflow) = overflow.drain_into(&mut dirty);
                    if had_overflow && !dirty.is_empty() {
                        coalescer.record_batch(added, true, Instant::now());
                        if is_stream_peer_closed(&stream)
                            || !flush_batches(&mut dirty, &mut dedupers, &mut session)
                        {
                            pending_replay = Some((dirty, false));
                            break;
                        }
                        continue;
                    }
                }
                let ev = match rx.recv_timeout(host_idle_timeout) {
                    Ok(ev) => ev,
                    Err(RecvTimeoutError::Timeout) => {
                        // Proactively close the idle persistent session before the guest's
                        // safety cap fires, then wait with zero wakeups in outer `rx.recv()`.
                        break;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                let (mut burst, eof) = collect_burst(&rx, ev, &mut coalescer, &overflow);
                disconnected = eof;
                if is_stream_peer_closed(&stream)
                    || !flush_batches(&mut burst, &mut dedupers, &mut session)
                {
                    // Preserve the exact pending batch for immediate reconnect + replay.
                    pending_replay = Some((burst, disconnected));
                    break;
                }
                if disconnected {
                    return;
                }
            }

            // Session closed or dropped; exit attempt loop so outer loop either waits in
            // zero-wakeup `rx.recv()` or immediately reconnects and replays `pending_replay`.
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
    dedupers: &mut ShareDeduplicators,
    session: &mut Session<'_>,
) -> bool {
    let tags: Vec<String> = pending.paths_by_tag.keys().cloned().collect();
    for tag in tags {
        let Some(entries) = pending.paths_by_tag.get(&tag) else {
            continue;
        };
        let deduper = dedupers
            .entry(tag.clone())
            .or_insert_with(StampDeduplicator::new);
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
            rules_prefix: PathBuf::new(),
            skip_policy: HotReloadSkipPolicy::default(),
        }];

        let src_ev = map_event_paths(&canonical.join("web/src/token.ts"), &shares)
            .next()
            .unwrap();
        assert_eq!(src_ev.tag, "share-0");
        assert_eq!(src_ev.rel_path, "web/src/token.ts");

        // Atomic-save temp files in source directories MUST NOT be ignored.
        let atomic_tmp = map_event_paths(&canonical.join("web/src/.token.ts.tmp"), &shares)
            .next()
            .unwrap();
        assert_eq!(atomic_tmp.rel_path, "web/src/.token.ts.tmp");
        let atomic_tmp2 = map_event_paths(&canonical.join("src/foo.ts.tmp"), &shares)
            .next()
            .unwrap();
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
            let ev = map_event_paths(&canonical.join(kept), &shares)
                .next()
                .unwrap_or_else(|| panic!("expected '{kept}' to map for hot reload"));
            assert_eq!(ev.rel_path, kept);
        }

        let root_ev = map_event_paths(&canonical, &shares).next().unwrap();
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
                map_event_paths(&canonical.join(ignored), &shares)
                    .next()
                    .is_none(),
                "expected '{ignored}' to be ignored"
            );
        }
        assert!(
            map_event_paths(Path::new("/unrelated/path"), &shares)
                .next()
                .is_none()
        );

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
                rules_root: None,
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

    #[test]
    fn custom_skip_policy_supports_segment_prefix_and_negation_rules() {
        let rules = parse_skip_rules_csv(
            "/build, dist, !apps/web/dist, target/, !.cache, .cache/babel, ./generated/",
        );
        let policy = HotReloadSkipPolicy::from_rules(rules);

        // Root-anchored `/build` skips top-level `build/...` while preserving `src/build/config.ts`.
        assert_eq!(
            policy.normalize_relative_path(Path::new("build/out.js")),
            None
        );
        assert_eq!(
            policy.normalize_relative_path(Path::new("src/build/config.ts")),
            Some("src/build/config.ts".to_owned())
        );

        // Segment `dist` skips everywhere except negated `apps/web/dist`.
        assert_eq!(
            policy.normalize_relative_path(Path::new("dist/index.js")),
            None
        );
        assert_eq!(
            policy.normalize_relative_path(Path::new("packages/api/dist/index.js")),
            None
        );
        assert_eq!(
            policy.normalize_relative_path(Path::new("apps/web/dist/index.js")),
            Some("apps/web/dist/index.js".to_owned())
        );

        // Trailing-slash bare segment `target/` matches at any depth.
        assert_eq!(
            policy.normalize_relative_path(Path::new("target/debug/app")),
            None
        );
        assert_eq!(
            policy.normalize_relative_path(Path::new("crates/foo/target/release/lib")),
            None
        );

        // Un-ignoring `.cache` first allows watching `.cache/generated` while re-ignoring
        // `.cache/babel`, and editor swap files stay ignored everywhere.
        assert_eq!(
            policy.normalize_relative_path(Path::new(".cache/generated/schema.ts")),
            Some(".cache/generated/schema.ts".to_owned())
        );
        assert_eq!(
            policy.normalize_relative_path(Path::new(".cache/generated/.schema.ts.swp")),
            None
        );
        assert_eq!(
            policy.normalize_relative_path(Path::new(".cache/babel/entry.json")),
            None
        );

        // `./generated/` is root-anchored.
        assert_eq!(
            policy.normalize_relative_path(Path::new("generated/types.ts")),
            None
        );
        assert_eq!(
            policy.normalize_relative_path(Path::new("src/generated/types.ts")),
            Some("src/generated/types.ts".to_owned())
        );
    }

    #[test]
    fn negation_follows_gitignore_semantics_and_cannot_reinclude_under_ignored_parent() {
        // Bare `!generated` must NOT turn watching back on inside `node_modules/**/generated`
        // or `.git/**/generated` or `.cache/**/generated`.
        let bare_negation =
            HotReloadSkipPolicy::from_rules(parse_skip_rules_csv("generated, !generated"));
        assert_eq!(
            bare_negation.normalize_relative_path(Path::new("src/generated/schema.ts")),
            Some("src/generated/schema.ts".to_owned())
        );
        for blocked in [
            "node_modules/pkg/generated/index.js",
            "web/node_modules/@scope/pkg/generated/types.d.ts",
            ".git/generated/info",
            ".cache/generated/schema.ts",
        ] {
            assert_eq!(
                bare_negation.normalize_relative_path(Path::new(blocked)),
                None,
                "negation must not re-include '{blocked}' under a default-ignored parent"
            );
        }

        // Prefix negation `!.cache/generated` without `!.cache` must NOT bypass default-ignored `.cache`.
        let child_only = HotReloadSkipPolicy::from_rules(parse_skip_rules_csv("!.cache/generated"));
        assert_eq!(
            child_only.normalize_relative_path(Path::new(".cache/generated/schema.ts")),
            None
        );

        // Custom parent ignore `dist` blocks `!generated` under `dist/generated/a.ts`.
        let custom_parent =
            HotReloadSkipPolicy::from_rules(parse_skip_rules_csv("dist, !generated"));
        assert_eq!(
            custom_parent.normalize_relative_path(Path::new("dist/generated/a.ts")),
            None
        );
        assert_eq!(
            custom_parent.normalize_relative_path(Path::new("src/generated/a.ts")),
            Some("src/generated/a.ts".to_owned())
        );
    }

    #[test]
    fn skip_rule_parser_rejects_malformed_and_glob_entries_and_allows_hash_in_names() {
        for invalid in [
            "", "   ", "!", "/", "./", "!./", "..", "a/../b", "a/./b", "a//b", "*.log", "foo?.ts",
            "a\\b", "a\0b", "a\nb", "a,b", "a/ b",
        ] {
            assert!(
                parse_skip_rule(invalid).is_none(),
                "expected skip rule {invalid:?} to be rejected"
            );
        }
        // Gitignore only treats `#` as a comment at the start of a line; folder names with `#`
        // (e.g. `c#`, `foo#1`, `/#cache`) remain valid literal rules.
        assert_eq!(
            parse_skip_rule("c#"),
            Some(SkipRule {
                negated: false,
                matcher: SkipMatcher::Segment("c#".to_owned()),
            })
        );
        assert_eq!(
            parse_skip_rule("/#cache"),
            Some(SkipRule {
                negated: false,
                matcher: SkipMatcher::Prefix(vec!["#cache".to_owned()]),
            })
        );
    }

    #[test]
    fn project_hot_reload_ignore_is_per_share_env_overrides_and_symlinks_are_refused() {
        let dir = unique_temp_dir("ignore-file");
        let share_a = dir.join("project-a");
        let share_b = dir.join("project-b");
        let outside = dir.join("outside-ignore");
        fs::create_dir_all(share_a.join(".hack")).unwrap();
        fs::create_dir_all(share_b.join(".hack")).unwrap();
        fs::write(&outside, b"src\n").unwrap();

        // Share A ignores `dist` everywhere except `apps/web/dist`, ignores folder `c#`, and
        // un-ignores `.cache` while keeping `.cache/babel` skipped; includes UTF-8 BOM and
        // full-line `#` comments.
        fs::write(
            share_a.join(PROJECT_HOT_RELOAD_IGNORE_REL),
            "\u{feff}# project-specific skip list\n\ndist\n!apps/web/dist\nc#\n!.cache\n.cache/babel\n",
        )
        .unwrap();
        // Share B uses a symlink for `.hack/hot-reload-ignore` -> must be ignored safely with warning.
        std::os::unix::fs::symlink(&outside, share_b.join(PROJECT_HOT_RELOAD_IGNORE_REL)).unwrap();

        let env_rules = parse_skip_rules_csv("target");
        let (rules_a, warnings_a) = load_project_skip_rules_with_warnings(&share_a);
        assert!(
            warnings_a.is_empty(),
            "valid file with BOM, full-line comments, and `#` folder names must not warn: {warnings_a:?}"
        );
        let mut combined_a = rules_a;
        combined_a.extend(env_rules.iter().cloned());
        let policy_a = HotReloadSkipPolicy::from_rules(combined_a);

        let (rules_b, warnings_b) = load_project_skip_rules_with_warnings(&share_b);
        assert!(rules_b.is_empty());
        assert_eq!(warnings_b.len(), 1);
        assert!(warnings_b[0].contains("symlink"));
        let policy_b = HotReloadSkipPolicy::from_rules(env_rules.clone());

        let shares = vec![
            RegisteredShare {
                tag: "share-a".to_owned(),
                canonical_root: fs::canonicalize(&share_a).unwrap(),
                raw_root: share_a.clone(),
                rules_prefix: PathBuf::new(),
                skip_policy: policy_a,
            },
            RegisteredShare {
                tag: "share-b".to_owned(),
                canonical_root: fs::canonicalize(&share_b).unwrap(),
                raw_root: share_b.clone(),
                rules_prefix: PathBuf::new(),
                skip_policy: policy_b,
            },
        ];

        // Share A: `dist/out.js` and `c#/obj.cs` skipped by project file, `apps/web/dist/app.js`
        // re-enabled, `src/build/config.ts` kept, `.cache/codegen/a.ts` kept, `.cache/babel/x.json`
        // skipped, `target` skipped by env.
        assert!(
            map_event_paths(&share_a.join("dist/out.js"), &shares)
                .next()
                .is_none()
        );
        assert!(
            map_event_paths(&share_a.join("c#/obj.cs"), &shares)
                .next()
                .is_none()
        );
        assert_eq!(
            map_event_paths(&share_a.join("apps/web/dist/app.js"), &shares)
                .next()
                .unwrap()
                .rel_path,
            "apps/web/dist/app.js"
        );
        assert_eq!(
            map_event_paths(&share_a.join("src/build/config.ts"), &shares)
                .next()
                .unwrap()
                .rel_path,
            "src/build/config.ts"
        );
        assert_eq!(
            map_event_paths(&share_a.join(".cache/codegen/a.ts"), &shares)
                .next()
                .unwrap()
                .rel_path,
            ".cache/codegen/a.ts"
        );
        assert!(
            map_event_paths(&share_a.join(".cache/babel/x.json"), &shares)
                .next()
                .is_none()
        );
        assert!(
            map_event_paths(&share_a.join("target/debug/bin"), &shares)
                .next()
                .is_none()
        );

        // Share B: symlinked `.hack/hot-reload-ignore` (containing `src`) was refused, so `src/index.ts`
        // still maps, `dist/out.js` still maps (isolated from Share A), while env rule `target` applies.
        assert_eq!(
            map_event_paths(&share_b.join("src/index.ts"), &shares)
                .next()
                .unwrap()
                .rel_path,
            "src/index.ts"
        );
        assert_eq!(
            map_event_paths(&share_b.join("dist/out.js"), &shares)
                .next()
                .unwrap()
                .rel_path,
            "dist/out.js"
        );
        assert!(
            map_event_paths(&share_b.join("target/debug/bin"), &shares)
                .next()
                .is_none()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_hot_reload_ignore_reports_warnings_for_every_bad_file_case() {
        let dir = unique_temp_dir("ignore-warnings");

        // 1. Missing file -> silent, no warnings.
        let missing = dir.join("missing");
        fs::create_dir_all(&missing).unwrap();
        let (rules, warnings) = load_project_skip_rules_with_warnings(&missing);
        assert!(rules.is_empty());
        assert!(warnings.is_empty());

        // 2. Oversized (> 64 KiB) -> drops rules with size-limit warning.
        let oversized = dir.join("oversized");
        fs::create_dir_all(oversized.join(".hack")).unwrap();
        fs::write(
            oversized.join(PROJECT_HOT_RELOAD_IGNORE_REL),
            format!("{}\n", "a".repeat(MAX_SKIP_FILE_BYTES + 16)),
        )
        .unwrap();
        let (rules, warnings) = load_project_skip_rules_with_warnings(&oversized);
        assert!(rules.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("64 KiB"), "got: {:?}", warnings);

        // 3. Invalid UTF-8 -> drops rules with UTF-8 warning.
        let bad_utf8 = dir.join("bad-utf8");
        fs::create_dir_all(bad_utf8.join(".hack")).unwrap();
        fs::write(
            bad_utf8.join(PROJECT_HOT_RELOAD_IGNORE_REL),
            [0xff, 0xfe, b'd', b'i', b's', b't', b'\n'],
        )
        .unwrap();
        let (rules, warnings) = load_project_skip_rules_with_warnings(&bad_utf8);
        assert!(rules.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("UTF-8"), "got: {:?}", warnings);

        // 4. Non-regular file (directory) -> drops rules with regular-file warning.
        let dir_entry = dir.join("dir-entry");
        fs::create_dir_all(dir_entry.join(PROJECT_HOT_RELOAD_IGNORE_REL)).unwrap();
        let (rules, warnings) = load_project_skip_rules_with_warnings(&dir_entry);
        assert!(rules.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("not a regular file"),
            "got: {:?}",
            warnings
        );

        // 5. Inline `#` comments + invalid lines -> clear dedicated warnings, valid rules
        //    (including folder names containing `#`) kept.
        let bad_lines = dir.join("bad-lines");
        fs::create_dir_all(bad_lines.join(".hack")).unwrap();
        fs::write(
            bad_lines.join(PROJECT_HOT_RELOAD_IGNORE_REL),
            "\u{feff}c#\ndist # inline comment\n*.log\n../escape\ntarget\n",
        )
        .unwrap();
        let (rules, warnings) = load_project_skip_rules_with_warnings(&bad_lines);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].matcher, SkipMatcher::Segment("c#".to_owned()));
        assert_eq!(rules[1].matcher, SkipMatcher::Segment("target".to_owned()));
        assert_eq!(warnings.len(), 2, "got: {:?}", warnings);
        assert!(
            warnings[0].contains("inline # comments") && warnings[0].contains("line(s) 2"),
            "got: {:?}",
            warnings
        );
        assert!(
            warnings[1].contains("2 invalid rule(s)") && warnings[1].contains("3, 4"),
            "got: {:?}",
            warnings
        );

        // 6. More than 64 rules -> first 64 kept, warning reports dropped count.
        let too_many = dir.join("too-many");
        fs::create_dir_all(too_many.join(".hack")).unwrap();
        let many_rules: String = (0..(MAX_SKIP_RULES + 3))
            .map(|i| format!("dir-{i}\n"))
            .collect();
        fs::write(too_many.join(PROJECT_HOT_RELOAD_IGNORE_REL), many_rules).unwrap();
        let (rules, warnings) = load_project_skip_rules_with_warnings(&too_many);
        assert_eq!(rules.len(), MAX_SKIP_RULES);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("3 extra rule(s)"),
            "got: {:?}",
            warnings
        );

        // 7. Unreachable negation rules (like the old `!.cache/generated` example without
        //    `!.cache`, or `!/build/watched` after `/build`) warn clearly, while valid
        //    negations (`!.cache` + `!.cache/generated`, or `dist` + `!apps/web/dist`) do not.
        let dead_negation = dir.join("dead-negation");
        fs::create_dir_all(dead_negation.join(".hack")).unwrap();
        fs::write(
            dead_negation.join(PROJECT_HOT_RELOAD_IGNORE_REL),
            "!.cache/generated\n/build\n!/build/watched\ndist\n!apps/web/dist\n",
        )
        .unwrap();
        let (_, warnings) = load_project_skip_rules_with_warnings(&dead_negation);
        assert_eq!(warnings.len(), 2, "got: {:?}", warnings);
        assert!(
            warnings[0].contains("line 1")
                && warnings[0].contains("!.cache/generated")
                && warnings[0].contains("\".cache\""),
            "got: {:?}",
            warnings
        );
        assert!(
            warnings[1].contains("line 3")
                && warnings[1].contains("!/build/watched")
                && warnings[1].contains("\"build\""),
            "got: {:?}",
            warnings
        );

        let live_negation = dir.join("live-negation");
        fs::create_dir_all(live_negation.join(".hack")).unwrap();
        fs::write(
            live_negation.join(PROJECT_HOT_RELOAD_IGNORE_REL),
            "!.cache\n!.cache/generated\ndist\n!apps/web/dist\n",
        )
        .unwrap();
        let (_, warnings) = load_project_skip_rules_with_warnings(&live_negation);
        assert!(warnings.is_empty(), "got: {:?}", warnings);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatch_loop_closes_idle_session_proactively_and_reconnects_without_rpc_timeout() {
        const IDLE: Duration = Duration::from_millis(80);
        let dir = unique_temp_dir("idle-reconnect");
        let share_dir = dir.join("project");
        fs::create_dir_all(share_dir.join("src")).unwrap();
        let file = share_dir.join("src/app.ts");
        let sock_path = dir.join("agent.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        // Serve the exact exchange on the test thread. Each edit must arrive
        // on its own accepted stream with a new Hello and the expected path.
        let receive_edit = || {
            let deadline = Instant::now() + AGENT_RPC_TIMEOUT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "no new watch session");
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(err) => panic!("accept failed: {err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(AGENT_RPC_TIMEOUT)).unwrap();
            stream.set_write_timeout(Some(AGENT_RPC_TIMEOUT)).unwrap();
            let hello = read_frame::<Request>(&mut stream).unwrap();
            assert!(matches!(hello.message, Request::Hello { .. }));
            write_frame(
                &mut stream,
                hello.channel,
                true,
                &Response::Welcome {
                    version: VERSION,
                    capabilities: ALL_CAPABILITIES,
                    max_frame: MAX_FRAME as u32,
                    max_jobs: MAX_JOBS,
                    output_retention: 65536,
                    boot: "12345678-0000-4000-a000-000000000001".to_owned(),
                    incarnation: "12345678-0000-4000-a000-000000000002".to_owned(),
                },
            )
            .unwrap();
            let edit = read_frame::<Request>(&mut stream).unwrap();
            let Request::InvalidatePaths { mount_tag, paths } = edit.message else {
                panic!("expected an invalidation");
            };
            assert_eq!(mount_tag, "share-0");
            assert_eq!(paths, ["src/app.ts"]);
            let ack_started = Instant::now();
            write_frame(
                &mut stream,
                edit.channel,
                true,
                &Response::Invalidated { count: 1 },
            )
            .unwrap();
            (stream, ack_started)
        };

        let (tx, rx) = mpsc::sync_channel::<WatchEvent>(32);
        let dispatch = thread::spawn(move || {
            run_dispatch_loop_with_idle_timeout(
                rx,
                &sock_path,
                Arc::new(OverflowTracker::new()),
                IDLE,
            );
        });
        let send_edit = |contents: &[u8]| {
            fs::write(&file, contents).unwrap();
            let queued = Instant::now();
            tx.send(WatchEvent {
                tag: "share-0".to_owned(),
                rel_path: "src/app.ts".to_owned(),
                host_path: file.clone(),
                share_root: share_dir.clone(),
            })
            .unwrap();
            queued
        };

        send_edit(b"v1");
        let (mut first, ack_started) = receive_edit();
        // Idle time begins only once the dispatcher has read the reply. A
        // sleep after seeing the request can race that read. Keep the peer
        // open and require clean EOF, never a timeout or a second frame.
        assert!(matches!(
            read_frame::<Request>(&mut first),
            Err(hack_vm_protocol::Error::Closed)
        ));
        assert!(ack_started.elapsed() >= IDLE, "watch session closed early");

        let edit2_start = send_edit(b"v2-after-idle");
        let (second, _) = receive_edit();
        let elapsed = edit2_start.elapsed();
        drop(tx);
        dispatch.join().unwrap();
        drop(second);
        drop(listener);
        fs::remove_dir_all(&dir).unwrap();
        assert!(
            elapsed < Duration::from_millis(1000),
            "post-idle edit must reconnect immediately without hitting 2 s AGENT_RPC_TIMEOUT (took {elapsed:?})"
        );
    }
}
