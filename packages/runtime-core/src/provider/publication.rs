//! Foreground host publications. Intent precedes staging/exec; cleanup never adopts unknown files.
#[cfg(test)]
mod lookup_tests;
#[cfg(test)]
mod reach_tests;
pub mod recovery;
#[cfg(test)]
mod retirement_tests;
use super::{identity, publisher, state};
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The relay does not consume interactive stdin: fd 0 is its one-shot control pipe.
/// Both ends are owned here, and the writer closes before exec so the reader sees EOF.
fn control_command(executable: &Path, token: &str) -> Result<Command, CandidateError> {
    if !hex(token, 32) {
        return Err(error());
    }
    let mut fds = [-1; 2];
    // SAFETY: fds holds two writable descriptors; successful pipe transfers ownership.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(state::io(std::io::Error::last_os_error()));
    }
    // SAFETY: these are distinct, newly opened pipe ends, each adopted exactly once.
    let (reader, mut writer) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    for fd in [reader.as_raw_fd(), writer.as_raw_fd()] {
        // SAFETY: both owned pipe ends are live; only the child stdin mapping survives exec.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(state::io(std::io::Error::last_os_error()));
        }
    }
    writer.write_all(token.as_bytes()).map_err(state::io)?;
    drop(writer);
    let mut command = Command::new(executable);
    command.env_clear().stdin(Stdio::from(reader));
    Ok(command)
}

fn publication_command(e: &Entry, upstream: &Path) -> Result<Command, CandidateError> {
    let dir = directory(e);
    let endpoint = if e.unix {
        dir.join("frontend").into_os_string()
    } else {
        e.port.to_string().into()
    };
    let mut command = control_command(&e.process.executable, &e.token)?;
    command
        .arg(if e.unix {
            "--publish-unix"
        } else {
            "--publish"
        })
        .arg(endpoint)
        .arg(upstream)
        .args([&e.reservation, "60000", "--control"])
        .arg(dir.join("control"))
        .args(["--control-fd", "0"]);
    Ok(command)
}

#[cfg(target_os = "macos")]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ChildLaunch {
    entry: Entry,
    upstream: PathBuf,
}

/// Under the provider lease, stage the exact child before sending authorization.
/// An empty or incomplete message never grants the child authority to exec.
#[cfg(target_os = "macos")]
#[allow(
    dead_code,
    reason = "The staged launcher is enabled by the per-service publisher."
)]
pub(super) fn launch_child(
    candidate: &Candidate,
    options: &Launch<'_>,
    check: impl FnOnce() -> Result<(), CandidateError>,
) -> Result<std::process::Child, CandidateError> {
    let executable = std::env::current_exe().map_err(state::io)?;
    let mut command = super::process::publisher_command(&executable);
    command.arg("--internal-publication-child");
    launch_child_with(candidate, options, check, command)
}

#[cfg(target_os = "macos")]
fn launch_child_with(
    candidate: &Candidate,
    options: &Launch<'_>,
    check: impl FnOnce() -> Result<(), CandidateError>,
    mut command: Command,
) -> Result<std::process::Child, CandidateError> {
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = super::process::spawn_child(&mut command).map_err(state::io)?;
    let mut committed = false;
    let result = (|| {
        let mut gate = child.stdin.take().ok_or_else(error)?;
        #[cfg(debug_assertions)]
        super::graph::publisher_recovery_fault(candidate, options.run, "publisher-gated")?;
        let process = identity::observe(child.id() as i32)?;
        let entry = stage_launch(candidate, options, process)?;
        committed = true;
        #[cfg(debug_assertions)]
        super::graph::publisher_recovery_fault(candidate, options.run, "publisher-committed")?;
        let request = ChildLaunch {
            entry,
            upstream: options.upstream.into(),
        };
        let bytes = serde_json::to_vec(&request).map_err(|_| error())?;
        if bytes.len() >= CHILD_LAUNCH_LIMIT {
            return Err(error());
        }
        check()?;
        // Encode authorization after the complete payload. EOF alone is a refusal.
        gate.write_all(&bytes).map_err(state::io)?;
        gate.write_all(b"\n").map_err(state::io)?;
        #[cfg(debug_assertions)]
        let _ =
            super::graph::publisher_recovery_fault(candidate, options.run, "publisher-authorized");
        Ok(())
    })();
    if let Err(error) = result {
        child.wait().map_err(state::io)?;
        // EOF has settled this incarnation. Retire only its exact committed
        // entry while the caller still holds the publication lease.
        if committed {
            release(
                candidate,
                options.owner,
                Some((options.run, options.reservation)),
            )?;
        }
        return Err(error);
    }
    Ok(child)
}

#[cfg(any(test, target_os = "macos"))]
const CHILD_LAUNCH_LIMIT: usize = 16 * 1024;

#[cfg(any(test, target_os = "macos"))]
fn read_launch_gate(input: impl Read) -> Result<Vec<u8>, CandidateError> {
    let mut bytes = Vec::new();
    input
        .take(CHILD_LAUNCH_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(state::io)?;
    if bytes.len() > CHILD_LAUNCH_LIMIT || bytes.pop() != Some(b'\n') {
        return Err(error());
    }
    Ok(bytes)
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub fn run_publication_child() -> Result<(), CandidateError> {
    let bytes = read_launch_gate(std::io::stdin().lock())?;
    let ChildLaunch { entry, upstream } = serde_json::from_slice(&bytes).map_err(|_| error())?;
    validate(
        &BTreeMap::from([(entry.reservation.clone(), entry.clone())]),
        &entry.owner,
    )?;
    let (start, uid) = identity::birth(std::process::id() as i32)?;
    if entry.process.pid != std::process::id() as i32
        || entry.process.start_micros != start
        || entry.process.uid != uid
    {
        return Err(error());
    }
    verify_staged_binary(&entry)?;
    Err(state::io(publication_command(&entry, &upstream)?.exec()))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    owner: String,
    run: String,
    reservation: String,
    slot: u8,
    port: u16,
    #[serde(default)]
    unix: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hostnames: Vec<String>,
    token: String,
    process: identity::ProcessIdentity,
    digest: String,
    directory: Option<(u64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binary: Option<BinaryStage>,
    /// Written only after this owner reaps its exact native child incarnation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reaped: Option<identity::ProcessIdentity>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BinaryStage {
    device: u64,
    inode: u64,
    ready: bool,
}
fn error() -> CandidateError {
    CandidateError::new(
        "publisher_intent",
        "Publication ownership or cleanup is uncertain; retain intent and files.",
    )
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// Normalize a DNS name, never a URL, authority-with-port, wildcard or IP address.
pub fn normalize_hostname(value: &str) -> Result<String, CandidateError> {
    let name = value
        .strip_suffix('.')
        .unwrap_or(value)
        .to_ascii_lowercase();
    if name.is_empty()
        || name.len() > 253
        || !name.is_ascii()
        || name.parse::<std::net::IpAddr>().is_ok()
        || name.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(error());
    }
    Ok(name)
}
fn names(values: &[String]) -> Result<Vec<String>, CandidateError> {
    if values.len() > 8 {
        return Err(error());
    }
    let mut result = std::collections::BTreeSet::new();
    for value in values {
        if !result.insert(normalize_hostname(value)?) {
            return Err(error());
        }
    }
    Ok(result.into_iter().collect())
}
fn directory(e: &Entry) -> PathBuf {
    PathBuf::from(format!(
        "/private/tmp/hkp-{}-{}-{}",
        e.process.uid,
        &e.owner[..12],
        e.reservation
    ))
}
fn root(c: &Candidate) -> PathBuf {
    c.state_root.join("run/publications")
}
fn cached_binary_dir(c: &Candidate) -> Option<PathBuf> {
    let dir = root(c).join("bin");
    state::check_private_directory(&dir).ok()?;
    let real = fs::canonicalize(&dir).ok()?;
    state::check_private_directory(&real).ok()?;
    Some(real)
}
fn is_cached_executable_shape(path: &Path, digest: &str) -> bool {
    path.is_absolute()
        && path.file_name() == Some(std::ffi::OsStr::new(digest))
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "bin")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|name| name == "publications")
}
fn is_cached_executable_for(c: &Candidate, e: &Entry) -> bool {
    cached_binary_dir(c).is_some_and(|dir| e.process.executable == dir.join(&e.digest))
}
fn verify_cached_file(path: &Path, digest: &str, uid: u32) -> Result<BinaryStage, CandidateError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(state::io)?;
    let m = file.metadata().map_err(state::io)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != uid
        || (m.mode() & 0o777) != 0o500
        || m.len() > 512 * 1024
    {
        return Err(error());
    }
    let mut bytes = Vec::new();
    file.take(512 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(state::io)?;
    if bytes.len() > 512 * 1024 || format!("{:x}", crate::Hex(Sha256::digest(&bytes))) != digest {
        return Err(error());
    }
    Ok(BinaryStage {
        device: m.dev(),
        inode: m.ino(),
        ready: true,
    })
}
/// Stage the host publisher binary once per content digest under the candidate
/// state root so macOS reuses the already-evaluated executable inode instead of
/// triggering a fresh Gatekeeper/AMFI scan on every per-service launch.
fn ensure_cached_binary(
    c: &Candidate,
    digest: &str,
    bytes: &[u8],
    uid: u32,
) -> Result<(PathBuf, BinaryStage), CandidateError> {
    use std::os::unix::fs::PermissionsExt;
    state::private_directory(&root(c))?;
    let bin_dir = root(c).join("bin");
    state::private_directory(&bin_dir)?;
    let real_bin = fs::canonicalize(&bin_dir).map_err(state::io)?;
    state::check_private_directory(&real_bin)?;
    let path = real_bin.join(digest);
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let stage = verify_cached_file(&path, digest, uid)?;
            return Ok((path, stage));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(state::io(err)),
    }
    let pending = real_bin.join(format!("{digest}.pending.{}", std::process::id()));
    let _ = fs::remove_file(&pending);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&pending)
        .map_err(state::io)?;
    let write_result = (|| {
        file.write_all(bytes).map_err(state::io)?;
        file.set_permissions(fs::Permissions::from_mode(0o500))
            .map_err(state::io)?;
        file.sync_all().map_err(state::io)?;
        Ok::<(), CandidateError>(())
    })();
    drop(file);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&pending);
        return Err(err);
    }
    if let Err(err) = fs::rename(&pending, &path) {
        let _ = fs::remove_file(&pending);
        return Err(state::io(err));
    }
    File::open(&real_bin)
        .map_err(state::io)?
        .sync_all()
        .map_err(state::io)?;
    let stage = verify_cached_file(&path, digest, uid)?;
    Ok((path, stage))
}

enum RegistryRead {
    Settled,
    Committed,
}

fn load(c: &Candidate, owner: &str) -> Result<BTreeMap<String, Entry>, CandidateError> {
    load_registry(c, owner, RegistryRead::Settled)
}

fn load_registry(
    c: &Candidate,
    owner: &str,
    purpose: RegistryRead,
) -> Result<BTreeMap<String, Entry>, CandidateError> {
    let root = root(c);
    match fs::symlink_metadata(&root) {
        Ok(_) => state::check_private_directory(&root)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeMap::new());
        }
        Err(error) => return Err(state::io(error)),
    }
    let path = root.join("state.json");
    let entries = match purpose {
        RegistryRead::Committed => {
            // The pending journal changes one reservation and is invisible
            // until rename. A sibling must be able to serve from state.json
            // even if the writer stops with a pending journal left behind.
            state::read_committed(&path, 65536)?.unwrap_or_default()
        }
        RegistryRead::Settled => {
            match fs::symlink_metadata(root.join("state.pending")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => return Err(error()),
                Err(error) => return Err(state::io(error)),
            }
            if path.exists() || path.is_symlink() {
                state::read_bounded(&path, 65536)?
            } else {
                BTreeMap::new()
            }
        }
    };
    validate_for(Some(c), &entries, owner)?;
    Ok(entries)
}
fn validate(entries: &BTreeMap<String, Entry>, owner: &str) -> Result<(), CandidateError> {
    validate_for(None, entries, owner)
}
fn validate_for(
    c: Option<&Candidate>,
    entries: &BTreeMap<String, Entry>,
    owner: &str,
) -> Result<(), CandidateError> {
    if !hex(owner, 32) || entries.len() > 32 {
        return Err(error());
    }
    let cached_dir = c.and_then(cached_binary_dir);
    let mut ports = std::collections::BTreeSet::new();
    let mut slots = std::collections::BTreeSet::new();
    let mut hosts = std::collections::BTreeSet::new();
    let mut host_bytes = 0usize;
    for (key, e) in entries {
        if (!e.unix && !e.hostnames.is_empty()) || names(&e.hostnames)? != e.hostnames {
            return Err(error());
        }
        for hostname in &e.hostnames {
            host_bytes += hostname.len();
            if !hosts.insert(hostname) || hosts.len() > 128 || host_bytes > 16384 {
                return Err(error());
            }
        }
        let executable_valid = e.process.executable == directory(e).join("publisher")
            || match &cached_dir {
                Some(dir) => e.process.executable == dir.join(&e.digest),
                None if c.is_none() => is_cached_executable_shape(&e.process.executable, &e.digest),
                None => false,
            };
        if !hex(owner, 32)
            || e.owner != owner
            || key != &e.reservation
            || !hex(&e.reservation, 32)
            || !hex(&e.run, 32)
            || !hex(&e.token, 32)
            || !hex(&e.digest, 64)
            || e.slot >= 32
            || (e.unix != (e.port == 0))
            || (!e.unix && !ports.insert(e.port))
            || !slots.insert(e.slot)
            || e.process.pid <= 1
            || e.process.start_micros == 0
            || e.reaped.as_ref().is_some_and(|proof| proof != &e.process)
            || e.process.uid != unsafe { libc::geteuid() }
            || e.directory.is_some_and(|(_, inode)| inode == 0)
            || e.binary
                .as_ref()
                .is_some_and(|b| b.inode == 0 || e.directory.is_none())
            || !executable_valid
        {
            return Err(error());
        }
    }
    Ok(())
}
/// Recover only complete, single-step publications while holding the provider lock.
/// This runs on cleanup paths; startup never replays a pending journal.
fn recover_pending(c: &Candidate, owner: &str) -> Result<(), CandidateError> {
    recover_pending_fenced(c, owner, &|| Ok(()), None)
}
fn recover_pending_fenced(
    c: &Candidate,
    owner: &str,
    fence: &dyn Fn() -> Result<(), CandidateError>,
    child_exit: Option<&identity::ProcessIdentity>,
) -> Result<(), CandidateError> {
    let root = root(c);
    let pending = root.join("state.pending");
    if !pending.exists() && !pending.is_symlink() {
        return Ok(());
    }
    state::check_private_directory(&root)?;
    let path = root.join("state.json");
    let before: BTreeMap<String, Entry> = if path.exists() || path.is_symlink() {
        state::read_bounded(&path, 65536)?
    } else {
        BTreeMap::new()
    };
    let after: BTreeMap<String, Entry> = state::read_bounded(&pending, 65536)?;
    validate_for(Some(c), &before, owner)?;
    validate_for(Some(c), &after, owner)?;
    let keys = before
        .keys()
        .chain(after.keys())
        .collect::<std::collections::BTreeSet<_>>();
    let changed = keys
        .into_iter()
        .filter(|key| before.get(*key) != after.get(*key))
        .collect::<Vec<_>>();
    if changed.len() > 1 {
        return Err(error());
    }
    if let Some(key) = changed.first() {
        let old = before.get(*key);
        let new = after.get(*key);
        let entry = new.or(old).expect("changed entry");
        if child_exit != Some(&entry.process)
            && new.and_then(|entry| entry.reaped.as_ref()).is_none()
            && !entry_gone(entry)?
        {
            return Err(error());
        }
        match (old, new) {
            (None, Some(e)) => {
                if e.reaped.is_some()
                    || e.directory.is_some()
                    || e.binary.is_some()
                    || directory(e).exists()
                    || directory(e).is_symlink()
                {
                    return Err(error());
                }
            }
            (Some(e), None) => {
                if directory(e).exists() || directory(e).is_symlink() {
                    return Err(error());
                }
            }
            (Some(old), Some(new)) => {
                let mut expected = old.clone();
                let mut verify_cached = false;
                let allowed = match (&old.directory, &new.directory, &old.binary, &new.binary) {
                    _ if old.reaped.is_none() && new.reaped.as_ref() == Some(&old.process) => {
                        expected.reaped = new.reaped.clone();
                        true
                    }
                    (None, Some(_), None, None) => {
                        expected.directory = new.directory;
                        true
                    }
                    (None, Some(_), None, Some(stage))
                        if stage.ready && is_cached_executable_for(c, new) =>
                    {
                        expected.directory = new.directory;
                        expected.binary = new.binary.clone();
                        verify_cached = true;
                        true
                    }
                    (Some(a), Some(b), None, Some(stage)) if a == b && !stage.ready => {
                        expected.binary = new.binary.clone();
                        true
                    }
                    (Some(a), Some(b), Some(x), Some(y))
                        if a == b
                            && !x.ready
                            && y.ready
                            && x.device == y.device
                            && x.inode == y.inode =>
                    {
                        expected.binary = new.binary.clone();
                        true
                    }
                    _ => false,
                };
                if !allowed || expected != *new {
                    return Err(error());
                }
                verify_directory(new)?;
                if verify_cached {
                    verify_staged_binary(new)?;
                }
            }
            _ => return Err(error()),
        }
    }
    // read_bounded checked the private regular file; open again without following aliases
    // and sync before completing the same rename used by the original writer.
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&pending)
        .map_err(state::io)?
        .sync_all()
        .map_err(state::io)?;
    fence()?;
    fs::rename(&pending, &path).map_err(state::io)?;
    File::open(root)
        .map_err(state::io)?
        .sync_all()
        .map_err(state::io)
}
fn save(c: &Candidate, entries: &BTreeMap<String, Entry>) -> Result<(), CandidateError> {
    save_before_rename(c, entries, &|| Ok(()))
}
fn entry_gone(entry: &Entry) -> Result<bool, CandidateError> {
    if entry.reaped.as_ref() == Some(&entry.process) {
        return Ok(true);
    }
    publisher::incarnation_gone(&entry.process)
}

/// Observe only this retained direct child, without reaping or taking a provider
/// lease. A live publisher must never compete with its launcher's guest lease.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn child_exit_pending(child: &std::process::Child) -> Result<bool, CandidateError> {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    // SAFETY: valid writable output and our retained direct Child. WNOWAIT
    // keeps its PID unreusable until identity is bound under the provider lease.
    if unsafe {
        libc::waitid(
            libc::P_PID,
            child.id(),
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    } != 0
    {
        return Err(state::io(std::io::Error::last_os_error()));
    }
    // SAFETY: waitid returned successfully into zero-initialized storage.
    let info = unsafe { info.assume_init() };
    #[cfg(target_os = "macos")]
    let pid = info.si_pid;
    #[cfg(not(target_os = "macos"))]
    // SAFETY: the kernel initialized this siginfo union for waitid.
    let pid = unsafe { info.si_pid() };
    Ok(pid != 0)
}

/// Reap only the caller's retained direct child. Bind its native birth to the
/// exact journal before try_wait, then persist that exit before guest cleanup.
#[cfg(target_os = "macos")]
pub(crate) fn reap_child(
    c: &Candidate,
    owner: &str,
    run: &str,
    reservation: &str,
    child: &mut std::process::Child,
    exit: &mut Option<ChildExit>,
) -> Result<Option<std::process::ExitStatus>, CandidateError> {
    reap_child_with_lease(c, owner, run, reservation, child, exit, true)
}

/// Event-loop counterpart: provider lease contention never delays signal/control
/// handling. WNOWAIT retains the zombie until its identity is bound to the journal.
#[cfg(target_os = "macos")]
pub(crate) fn try_reap_child(
    c: &Candidate,
    owner: &str,
    run: &str,
    reservation: &str,
    child: &mut std::process::Child,
    exit: &mut Option<ChildExit>,
) -> Result<Option<std::process::ExitStatus>, CandidateError> {
    reap_child_with_lease(c, owner, run, reservation, child, exit, false)
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn reap_child_with_lease(
    c: &Candidate,
    owner: &str,
    run: &str,
    reservation: &str,
    child: &mut std::process::Child,
    exit: &mut Option<ChildExit>,
    wait: bool,
) -> Result<Option<std::process::ExitStatus>, CandidateError> {
    if exit.is_none() && !child_exit_pending(child)? {
        return Ok(None);
    }
    let lease_root = c.state_root.join("run/smolvm");
    let _lease = if wait {
        state::Lock::acquire_existing_waiting(&lease_root, std::time::Duration::from_secs(120))?
    } else {
        state::Lock::acquire_existing(&lease_root)?
    };
    if exit.is_none() {
        // Read both generations without replaying either. A publisher can exit
        // while its own launch write is pending; reaping must precede recovery.
        let mut recorded = None;
        for name in ["state.json", "state.pending"] {
            let path = root(c).join(name);
            if !path.exists() && !path.is_symlink() {
                continue;
            }
            let entries: BTreeMap<String, Entry> = state::read_bounded(&path, 65536)?;
            validate_for(Some(c), &entries, owner)?;
            if let Some(entry) = entries.get(reservation) {
                if entry.run != run
                    || entry.process.pid != child.id() as i32
                    || recorded
                        .as_ref()
                        .is_some_and(|before| before != &entry.process)
                {
                    return Err(error());
                }
                recorded = Some(entry.process.clone());
            }
        }
        let Some(recorded) = recorded else {
            return child.try_wait().map_err(state::io);
        };
        let (start, uid) = identity::birth(child.id() as i32)?;
        if start != recorded.start_micros || uid != recorded.uid {
            return Err(error());
        }
        if let Some(status) = child.try_wait().map_err(state::io)? {
            // Retain proof even when the following write refuses or is pending.
            *exit = Some(ChildExit {
                process: recorded,
                status,
            });
        }
    }
    let Some(proof) = exit else {
        return Ok(None);
    };
    recover_pending_fenced(c, owner, &|| Ok(()), Some(&proof.process))?;
    let mut entries = load(c, owner)?;
    if let Some(entry) = entries.get_mut(reservation) {
        if entry.run != run || entry.process != proof.process {
            return Err(error());
        }
        if entry.reaped.is_none() {
            entry.reaped = Some(proof.process.clone());
            save(c, &entries)?;
        }
    }
    Ok(Some(proof.status))
}
#[cfg(target_os = "macos")]
pub(crate) struct ChildExit {
    process: identity::ProcessIdentity,
    status: std::process::ExitStatus,
}
fn save_before_rename(
    c: &Candidate,
    entries: &BTreeMap<String, Entry>,
    before_rename: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if serde_json::to_vec_pretty(entries)
        .map_err(|_| error())?
        .len()
        > 65536
    {
        return Err(error());
    }
    state::private_directory(&root(c))?;
    state::write_before_rename(&root(c).join("state.json"), entries, before_rename)
}

/// Caller holds the provider lease. Finish only a validated single-step journal
/// under the same recovery fence before selecting entries for retirement.
#[cfg(any(test, target_os = "macos"))]
fn retirement_entries(
    c: &Candidate,
    owner: &str,
    fence: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<BTreeMap<String, Entry>, CandidateError> {
    fence()?;
    recover_pending_fenced(c, owner, fence, None)?;
    fence()?;
    load(c, owner)
}
fn verify_directory(e: &Entry) -> Result<bool, CandidateError> {
    let dir = directory(e);
    if !dir.exists() && !dir.is_symlink() {
        return Ok(false);
    }
    state::check_private_directory(&dir)?;
    let m = fs::symlink_metadata(&dir).map_err(state::io)?;
    if !m.is_dir() || Some((m.dev(), m.ino())) != e.directory {
        return Err(error());
    }
    Ok(true)
}
fn parse_socket_receipt(
    bytes: &[u8],
    pid: i32,
    kind: &str,
    token: &str,
) -> Result<(u64, u64), CandidateError> {
    let text = std::str::from_utf8(bytes).map_err(|_| error())?;
    let fields = text.split_ascii_whitespace().collect::<Vec<_>>();
    if fields.len() != 5 {
        return Err(error());
    }
    let device = fields[2].parse::<u64>().map_err(|_| error())?;
    let inode = fields[3].parse::<u64>().map_err(|_| error())?;
    if inode == 0 || text != format!("{kind} {pid} {device} {inode} {token}\n") {
        return Err(error());
    }
    Ok((device, inode))
}
fn verify_socket_metadata(
    socket: &fs::Metadata,
    uid: u32,
    device: u64,
    inode: u64,
) -> Result<(), CandidateError> {
    if !socket.file_type().is_socket()
        || socket.uid() != uid
        || socket.mode() & 0o077 != 0
        || socket.nlink() != 1
        || socket.dev() != device
        || socket.ino() != inode
    {
        return Err(error());
    }
    Ok(())
}
fn read_socket_receipt(
    receipt: &Path,
    e: &Entry,
    kind: &str,
    token: &str,
) -> Result<(fs::Metadata, (u64, u64)), CandidateError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(receipt)
        .map_err(state::io)?;
    let m = file.metadata().map_err(state::io)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != e.process.uid
        || m.mode() & 0o077 != 0
        || m.len() > 256
    {
        return Err(error());
    }
    let mut bytes = Vec::new();
    (&file)
        .take(257)
        .read_to_end(&mut bytes)
        .map_err(state::io)?;
    let after = file.metadata().map_err(state::io)?;
    if bytes.len() as u64 != m.len()
        || FileFingerprint::from_metadata(&after) != FileFingerprint::from_metadata(&m)
    {
        return Err(error());
    }
    let identity = parse_socket_receipt(&bytes, e.process.pid, kind, token)?;
    Ok((m, identity))
}
fn check_socket(
    e: &Entry,
    name: &str,
    kind: &str,
    token: &str,
    retire: bool,
) -> Result<(), CandidateError> {
    let dir = directory(e);
    let control = dir.join(name);
    let receipt = dir.join(format!("{name}.identity"));
    let present = |p: &Path| p.exists() || p.is_symlink();
    if !present(&receipt) {
        return if !retire || present(&control) {
            Err(error())
        } else {
            Ok(())
        };
    }
    let (m, (device, inode)) = read_socket_receipt(&receipt, e, kind, token)?;
    if present(&control) {
        let socket = fs::symlink_metadata(&control).map_err(state::io)?;
        verify_socket_metadata(&socket, e.process.uid, device, inode)?;
        if retire {
            fs::remove_file(control).map_err(state::io)?;
        }
    } else if !retire {
        return Err(error());
    }
    let current = fs::symlink_metadata(&receipt).map_err(state::io)?;
    if current.dev() != m.dev() || current.ino() != m.ino() {
        return Err(error());
    }
    if !retire {
        return Ok(());
    }
    fs::remove_file(receipt).map_err(state::io)?;
    File::open(dir)
        .map_err(state::io)?
        .sync_all()
        .map_err(state::io)
}
fn cleanup(e: &Entry) -> Result<(), CandidateError> {
    let control = directory(e).join("control");
    #[cfg(target_os = "macos")]
    wait_for_authorized_child(e, &control)?;
    let options = publisher::StopOptions {
        process: &e.process,
        binary: &e.process.executable,
        control: &control,
        token: &e.token,
    };
    #[cfg(target_os = "macos")]
    publisher::stop_with_exit(options, e.reaped.as_ref())?;
    #[cfg(not(target_os = "macos"))]
    publisher::stop(options)?;
    if !verify_directory(e)? {
        return Ok(());
    }
    let dir = directory(e);
    let legacy_binary = e.process.executable == dir.join("publisher");
    let staging = e.binary.as_ref().is_some_and(|b| !b.ready);
    if staging
        && [
            "control",
            "control.identity",
            "frontend",
            "frontend.identity",
        ]
        .iter()
        .any(|name| {
            let path = dir.join(name);
            path.exists() || path.is_symlink()
        })
    {
        return Err(error());
    }
    // Validate the complete directory before deleting any staged resource.
    for entry in fs::read_dir(&dir).map_err(state::io)? {
        let entry = entry.map_err(state::io)?;
        if entry.file_name() == "control"
            || entry.file_name() == "control.identity"
            || (e.unix
                && (entry.file_name() == "frontend" || entry.file_name() == "frontend.identity"))
        {
            continue;
        }
        if !legacy_binary || entry.file_name() != "publisher" {
            return Err(error());
        }
        let path = entry.path();
        let m = fs::symlink_metadata(&path).map_err(state::io)?;
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != e.process.uid
            || m.mode() & 0o077 != 0
            || m.len() > 512 * 1024
        {
            return Err(error());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(state::io)?;
        let opened = file.metadata().map_err(state::io)?;
        if opened.dev() != m.dev() || opened.ino() != m.ino() {
            return Err(error());
        }
        let mut bytes = Vec::new();
        file.take(512 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(state::io)?;
        if e.binary
            .as_ref()
            .is_some_and(|b| b.device != m.dev() || b.inode != m.ino())
        {
            return Err(error());
        }
        if bytes.len() > 512 * 1024
            || (!staging && format!("{:x}", crate::Hex(Sha256::digest(bytes))) != e.digest)
        {
            return Err(error());
        }
    }
    if e.unix {
        check_socket(e, "frontend", "HKPF1", &e.reservation, true)?;
    }
    check_socket(e, "control", "HKPC1", &e.token, true)?;
    if legacy_binary {
        let binary = dir.join("publisher");
        if binary.exists() {
            fs::remove_file(binary).map_err(state::io)?;
        }
    }
    fs::remove_dir(&dir).map_err(state::io)?;
    File::open("/private/tmp")
        .map_err(state::io)?
        .sync_all()
        .map_err(state::io)
}

/// A committed child may still be between authorization and the control bind.
/// Wait only for that exact incarnation to exit or reach the normal stop path.
#[cfg(target_os = "macos")]
fn wait_for_authorized_child(e: &Entry, control: &Path) -> Result<(), CandidateError> {
    use std::time::{Duration, Instant};
    if !e.binary.as_ref().is_some_and(|binary| binary.ready) {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match fs::symlink_metadata(control) {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(state::io(error)),
        }
        if entry_gone(e)? || Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The caller holds the provider lease; require every selected recorded process to be absent before
/// any guest cleanup. A reused, live or inaccessible PID conservatively refuses.
#[cfg(target_os = "macos")]
pub(crate) fn require_run_absent(
    c: &Candidate,
    owner: &str,
    run: &str,
) -> Result<(), CandidateError> {
    for entry in load(c, owner)?.values().filter(|entry| entry.run == run) {
        if !entry_gone(entry)? {
            return Err(CandidateError::new(
                "graph_publisher_running",
                "Recovery cannot prove this run's port publisher exited. Run hack ps --json to inspect retained state.",
            ));
        }
    }
    Ok(())
}

/// A dead graph owner's recovery may use the publisher's original authenticated
/// shutdown protocol. Each entry is retired only after exact native process exit
/// and inode proofs succeed; no signal or PID adoption is introduced here.
#[cfg(target_os = "macos")]
pub(crate) fn retire_run(
    c: &Candidate,
    owner: &str,
    run: &str,
    fence: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let mut entries = retirement_entries(c, owner, fence)?;
    let selected = entries
        .iter()
        .filter(|(_, entry)| entry.run == run)
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    for key in selected {
        fence()?;
        cleanup(&entries[&key])?;
        fence()?;
        #[cfg(test)]
        super::graph::publisher_recovery_fault(c, run, "publisher-recovery-after-stop")?;
        entries.remove(&key);
        save_before_rename(c, &entries, &|| {
            fence()?;
            #[cfg(test)]
            super::graph::publisher_recovery_fault(c, run, "publisher-recovery-registry-pending")?;
            Ok(())
        })?;
    }
    require_run_absent(c, owner, run)
}
/// Caller holds the provider operation lock. Stop host listeners before guest resources.
pub(super) fn release(
    c: &Candidate,
    owner: &str,
    selected: Option<(&str, &str)>,
) -> Result<(), CandidateError> {
    recover_pending(c, owner)?;
    let mut entries = load(c, owner)?;
    if selected.is_some_and(|(run, res)| entries.get(res).is_some_and(|e| e.run != run)) {
        return Err(error());
    }
    let keys = entries
        .iter()
        .filter(|(_, e)| selected.is_none_or(|(run, res)| e.run == run && e.reservation == res))
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    release_entries(c, &mut entries, &keys, cleanup)
}

/// Caller holds the provider operation lock. Stops every publisher of `run`
/// whose reservation is selected, before any guest resource of theirs.
pub(super) fn release_reservations(
    c: &Candidate,
    owner: &str,
    run: &str,
    reservations: &std::collections::BTreeSet<&str>,
) -> Result<(), CandidateError> {
    recover_pending(c, owner)?;
    let mut entries = load(c, owner)?;
    if reservations
        .iter()
        .any(|res| entries.get(*res).is_some_and(|e| e.run != run))
    {
        return Err(error());
    }
    let keys = reservations
        .iter()
        .filter(|res| entries.contains_key(**res))
        .map(|res| (*res).to_owned())
        .collect::<Vec<_>>();
    release_entries(c, &mut entries, &keys, cleanup)
}

/// Retires the selected entries' publishers concurrently (each touches only its
/// own process, directory and sockets), then drops each retired entry with its
/// own journal save. One removal per save keeps every interrupted save a single
/// step that `recover_pending` accepts; a multi-entry pending journal would be
/// refused. A failed entry stays recorded with its files.
fn release_entries(
    c: &Candidate,
    entries: &mut BTreeMap<String, Entry>,
    keys: &[String],
    retire: impl Fn(&Entry) -> Result<(), CandidateError> + Sync,
) -> Result<(), CandidateError> {
    release_entries_with(c, entries, keys, retire, save)
}

fn release_entries_with(
    c: &Candidate,
    entries: &mut BTreeMap<String, Entry>,
    keys: &[String],
    retire: impl Fn(&Entry) -> Result<(), CandidateError> + Sync,
    mut commit: impl FnMut(&Candidate, &BTreeMap<String, Entry>) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let outcomes = std::thread::scope(|scope| {
        let retire = &retire;
        let workers = keys
            .iter()
            .map(|key| {
                let entry = &entries[key];
                scope.spawn(move || retire(entry))
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or_else(|_| Err(error())))
            .collect::<Vec<_>>()
    });
    let mut first = None;
    for (key, outcome) in keys.iter().zip(outcomes) {
        match outcome {
            Ok(()) => {
                if entries.remove(key).is_some() {
                    commit(c, entries)?;
                }
            }
            Err(failure) => {
                first.get_or_insert(failure);
            }
        }
    }
    first.map_or(Ok(()), Err)
}
pub fn unpublish(c: &Candidate, run: &str, reservation: &str) -> Result<(), CandidateError> {
    if !hex(run, 32) || !hex(reservation, 32) {
        return Err(error());
    }
    let _lock = state::Lock::acquire(&c.state_root.join("run/smolvm"))?;
    let owner = state::Owner::load(c)?;
    release(c, &owner.token, Some((run, reservation)))
}

/// Caller holds the provider lease. This is preflight only; launch rechecks all
/// claims atomically, including a collision appearing after retained cleanup.
pub(super) fn check_hostname_change(
    candidate: &Candidate,
    owner: &str,
    run: &str,
    hostnames: &std::collections::BTreeSet<String>,
) -> Result<(), CandidateError> {
    if load(candidate, owner)?.values().any(|entry| {
        entry.run != run && entry.hostnames.iter().any(|name| hostnames.contains(name))
    }) {
        return Err(CandidateError::new(
            "hostname_claim_conflict",
            "A reviewed hostname is already owned by another graph; no claim was changed.",
        ));
    }
    Ok(())
}

/// Snapshot for discovery only. Each name still needs a live lookup.
pub(super) fn local_routes(
    c: &Candidate,
) -> Result<super::hostname_authority::aliases::Aliases, CandidateError> {
    let owner = state::Owner::load(c)?;
    let mut names = super::hostname_authority::aliases::Aliases::default();
    for entry in load_registry(c, &owner.token, RegistryRead::Committed)?
        .into_values()
        .filter(|entry| entry.unix)
    {
        #[cfg(feature = "native-config-plan")]
        let service = owner.guest_boot_id.as_deref().and_then(|boot| {
            super::graph::native::published_service(
                c,
                &owner.token,
                boot,
                &entry.run,
                &entry.hostnames,
            )
        });
        #[cfg(not(feature = "native-config-plan"))]
        let service = None::<String>;
        for name in entry.hostnames {
            names.add(name, service.as_deref(), &entry.run);
        }
    }
    Ok(names)
}

/// Durable claims only: consumers must independently verify live publication readiness.
pub fn inspect_claims(c: &Candidate) -> Result<serde_json::Value, CandidateError> {
    let _lock = state::Lock::acquire(&c.state_root.join("run/smolvm"))?;
    let owner = state::Owner::load(c)?;
    let entries = load(c, &owner.token)?;
    let claims = entries
        .values()
        .flat_map(|e| {
            e.hostnames.iter().map(|name| {
                serde_json::json!({"hostname":name,"run":e.run,"reservation":e.reservation,
            "endpoint":directory(e).join("frontend"),"state":"claimed"})
            })
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({"scope":"durable-ownership-only","claims":claims}))
}

/// Caller holds the provider operation lease. No publication of `run` remains
/// under `owner`. A prior-boot HTTPS archive required this for every graph of
/// the owner, siblings included; with a `--branch` instance beside main, the
/// first instance's archive then refused until the other one recovered
/// (HACK-2813). A sibling's publications are its own host relays, which the
/// archive does not move or use, and the sibling's recovery retires them.
#[cfg(target_os = "macos")]
pub(crate) fn require_no_run_claims_locked(
    c: &Candidate,
    owner: &str,
    run: &str,
) -> Result<(), CandidateError> {
    if load(c, owner)?.values().any(|entry| entry.run == run) {
        return Err(error());
    }
    Ok(())
}

const MAX_CACHED_BINARIES: usize = 64;
const MAX_CACHED_RECEIPTS: usize = 128;
/// Two-second racy filesystem margin, matching `image_build::context` and
/// `executable-digest-cache`: a file whose mtime or ctime is not strictly older
/// than `read_started - RACY_WINDOW_NANOS` is never cached or trusted to skip
/// a post-observation committed snapshot re-read.
const RACY_WINDOW_NANOS: i128 = 2_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FileFingerprint {
    dev: u64,
    ino: u64,
    size: u64,
    mode: u32,
    uid: u32,
    nlink: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl FileFingerprint {
    fn from_metadata(m: &fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mode: m.mode(),
            uid: m.uid(),
            nlink: m.nlink(),
            mtime_sec: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            ctime_sec: m.ctime(),
            ctime_nsec: m.ctime_nsec(),
        }
    }

    fn timestamp_nanos(sec: i64, nsec: i64) -> Option<i128> {
        if !(0..1_000_000_000).contains(&nsec) {
            return None;
        }
        i128::from(sec)
            .checked_mul(1_000_000_000)?
            .checked_add(i128::from(nsec))
    }

    /// Strictly older than [`RACY_WINDOW_NANOS`] before `read_started_nanos`,
    /// by both mtime and ctime.
    fn settled_before(&self, read_started_nanos: i128) -> bool {
        let Some(limit) = read_started_nanos.checked_sub(RACY_WINDOW_NANOS) else {
            return false;
        };
        let (Some(mtime), Some(ctime)) = (
            Self::timestamp_nanos(self.mtime_sec, self.mtime_nsec),
            Self::timestamp_nanos(self.ctime_sec, self.ctime_nsec),
        ) else {
            return false;
        };
        mtime < limit && ctime < limit
    }
}

fn system_now_nanos() -> Option<i128> {
    let duration = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    i128::from(duration.as_secs())
        .checked_mul(1_000_000_000)?
        .checked_add(i128::from(duration.subsec_nanos()))
}

fn stat_dir_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let m = fs::symlink_metadata(path).ok()?;
    m.is_dir().then(|| FileFingerprint::from_metadata(&m))
}

fn stat_private_dir_fingerprint(path: &Path, uid: u32) -> Option<FileFingerprint> {
    let m = fs::symlink_metadata(path).ok()?;
    (m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0)
        .then(|| FileFingerprint::from_metadata(&m))
}

fn stat_private_regular_fingerprint(path: &Path, uid: u32) -> Option<FileFingerprint> {
    let m = fs::symlink_metadata(path).ok()?;
    (m.is_file() && m.nlink() == 1 && m.uid() == uid && m.mode() & 0o077 == 0)
        .then(|| FileFingerprint::from_metadata(&m))
}

fn stat_symlink_fingerprint(path: &Path, uid: u32) -> Option<FileFingerprint> {
    let m = fs::symlink_metadata(path).ok()?;
    (m.file_type().is_symlink() && m.uid() == uid).then(|| FileFingerprint::from_metadata(&m))
}

struct CachedOwner {
    checkout: PathBuf,
    state_root: PathBuf,
    state_root_fp: FileFingerprint,
    run_dir_fp: FileFingerprint,
    smolvm_dir_fp: FileFingerprint,
    owner_fp: FileFingerprint,
    home_dir_fp: FileFingerprint,
    short_home: PathBuf,
    short_home_fp: FileFingerprint,
    token: String,
}

struct CachedRegistry {
    state_root: PathBuf,
    state_root_fp: FileFingerprint,
    run_dir_fp: FileFingerprint,
    pub_root_fp: FileFingerprint,
    state_fp: FileFingerprint,
    owner: String,
    entries: BTreeMap<String, Entry>,
    by_hostname: HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct VerifiedBinaryKey {
    path: PathBuf,
    fingerprint: FileFingerprint,
    expected_sha256: String,
    expected_uid: u32,
    legacy_binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct VerifiedReceiptKey {
    path: PathBuf,
    fingerprint: FileFingerprint,
    pid: i32,
    kind: &'static str,
    token: String,
    uid: u32,
}

/// Bounded in-memory verification cache for repeated hostname publication lookups.
///
/// Every cached record is keyed by exact file metadata fingerprints (device, inode,
/// size, mode, uid, link count, mtime, ctime) and admitted only when both mtime
/// and ctime are strictly older than `read_started - 2s` (git's racy-file rule).
/// Ancestor symlink checks, private directory permissions, live sockets, and the
/// publisher process incarnation are always verified fresh on every lookup.
#[derive(Default)]
pub struct PublicationLookupCache {
    owner: Option<CachedOwner>,
    registry: Option<CachedRegistry>,
    verified_binaries: HashSet<VerifiedBinaryKey>,
    verified_receipts: HashMap<VerifiedReceiptKey, (u64, u64)>,
    #[cfg(test)]
    clock_override_nanos: Option<i128>,
    #[cfg(test)]
    owner_hits: u64,
    #[cfg(test)]
    owner_misses: u64,
    #[cfg(test)]
    registry_hits: u64,
    #[cfg(test)]
    registry_misses: u64,
    #[cfg(test)]
    binary_hash_hits: u64,
    #[cfg(test)]
    binary_hash_misses: u64,
    #[cfg(test)]
    receipt_hits: u64,
    #[cfg(test)]
    receipt_misses: u64,
    #[cfg(test)]
    post_observation_rechecks: u64,
}

impl PublicationLookupCache {
    /// Construct an empty lookup verification cache.
    pub fn new() -> Self {
        Self::default()
    }

    fn now_nanos(&self) -> Option<i128> {
        #[cfg(test)]
        if let Some(overridden) = self.clock_override_nanos {
            return Some(overridden);
        }
        system_now_nanos()
    }

    #[cfg(test)]
    fn set_now_nanos_for_test(&mut self, now_nanos: Option<i128>) {
        self.clock_override_nanos = now_nanos;
    }

    #[cfg(test)]
    fn advance_clock_past_racy_window(&mut self) {
        let base = system_now_nanos().unwrap_or(0);
        self.clock_override_nanos = Some(base + RACY_WINDOW_NANOS + 3_000_000_000);
    }
}

fn verify_staged_binary(e: &Entry) -> Result<(), CandidateError> {
    verify_staged_binary_with_cache(e, None)
}

fn verify_staged_binary_with_cache(
    e: &Entry,
    mut cache: Option<&mut PublicationLookupCache>,
) -> Result<(), CandidateError> {
    // Always revalidate the publication directory and every ancestor on every lookup.
    if !verify_directory(e)? || !e.binary.as_ref().is_some_and(|b| b.ready) {
        return Err(error());
    }
    let legacy_binary = e.process.executable == directory(e).join("publisher");
    if !legacy_binary {
        if !is_cached_executable_shape(&e.process.executable, &e.digest) {
            return Err(error());
        }
        let bin_dir = e.process.executable.parent().ok_or_else(error)?;
        state::check_private_directory(bin_dir)?;
        let pub_root = bin_dir.parent().ok_or_else(error)?;
        state::check_private_directory(pub_root)?;
    }
    let staged = e.binary.as_ref().ok_or_else(error)?;
    let check_meta = |m: &fs::Metadata| -> Result<(), CandidateError> {
        let mode_ok = if legacy_binary {
            m.mode() & 0o077 == 0
        } else {
            (m.mode() & 0o777) == 0o500
        };
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != e.process.uid
            || !mode_ok
            || m.len() > 512 * 1024
            || m.dev() != staged.device
            || m.ino() != staged.inode
        {
            return Err(error());
        }
        Ok(())
    };
    if let Some(cache) = cache.as_deref_mut() {
        let now = cache.now_nanos();
        let stat_meta = fs::symlink_metadata(&e.process.executable).map_err(state::io)?;
        check_meta(&stat_meta)?;
        let fp = FileFingerprint::from_metadata(&stat_meta);
        let key = VerifiedBinaryKey {
            path: e.process.executable.clone(),
            fingerprint: fp,
            expected_sha256: e.digest.clone(),
            expected_uid: e.process.uid,
            legacy_binary,
        };
        if now.is_some_and(|t| fp.settled_before(t)) && cache.verified_binaries.contains(&key) {
            #[cfg(test)]
            {
                cache.binary_hash_hits += 1;
            }
            return Ok(());
        }
        #[cfg(test)]
        {
            cache.binary_hash_misses += 1;
        }
    }
    let read_started = cache.as_ref().and_then(|c| c.now_nanos());
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&e.process.executable)
        .map_err(state::io)?;
    let m = file.metadata().map_err(state::io)?;
    check_meta(&m)?;
    let mut bytes = Vec::new();
    (&file)
        .take(512 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(state::io)?;
    let after_fd = file.metadata().map_err(state::io)?;
    let opened_fp = FileFingerprint::from_metadata(&m);
    if bytes.len() > 512 * 1024
        || bytes.len() as u64 != m.len()
        || FileFingerprint::from_metadata(&after_fd) != opened_fp
        || format!("{:x}", crate::Hex(Sha256::digest(&bytes))) != e.digest
    {
        if let Some(cache) = cache {
            cache
                .verified_binaries
                .retain(|k| k.path != e.process.executable);
        }
        return Err(error());
    }
    if let Some(cache) = cache {
        let current_fp = fs::symlink_metadata(&e.process.executable)
            .ok()
            .map(|current| FileFingerprint::from_metadata(&current));
        if current_fp == Some(opened_fp)
            && read_started.is_some_and(|t| opened_fp.settled_before(t))
        {
            if cache.verified_binaries.len() >= MAX_CACHED_BINARIES {
                cache.verified_binaries.clear();
            }
            cache.verified_binaries.insert(VerifiedBinaryKey {
                path: e.process.executable.clone(),
                fingerprint: opened_fp,
                expected_sha256: e.digest.clone(),
                expected_uid: e.process.uid,
                legacy_binary,
            });
        }
    }
    Ok(())
}

fn check_socket_cached(
    e: &Entry,
    name: &str,
    kind: &'static str,
    token: &str,
    cache: &mut PublicationLookupCache,
) -> Result<(), CandidateError> {
    let dir = directory(e);
    let control = dir.join(name);
    let receipt = dir.join(format!("{name}.identity"));
    let receipt_meta = match fs::symlink_metadata(&receipt) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(error()),
        Err(err) => return Err(state::io(err)),
    };
    if !receipt_meta.is_file()
        || receipt_meta.nlink() != 1
        || receipt_meta.uid() != e.process.uid
        || receipt_meta.mode() & 0o077 != 0
        || receipt_meta.len() > 256
    {
        return Err(error());
    }
    let now = cache.now_nanos();
    let fp = FileFingerprint::from_metadata(&receipt_meta);
    let key = VerifiedReceiptKey {
        path: receipt.clone(),
        fingerprint: fp,
        pid: e.process.pid,
        kind,
        token: token.to_owned(),
        uid: e.process.uid,
    };
    if now.is_some_and(|t| fp.settled_before(t))
        && let Some(&(device, inode)) = cache.verified_receipts.get(&key)
    {
        #[cfg(test)]
        {
            cache.receipt_hits += 1;
        }
        let socket = match fs::symlink_metadata(&control) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(error()),
            Err(err) => return Err(state::io(err)),
        };
        return verify_socket_metadata(&socket, e.process.uid, device, inode);
    }
    #[cfg(test)]
    {
        cache.receipt_misses += 1;
    }
    let read_started = cache.now_nanos();
    let (opened, (device, inode)) = match read_socket_receipt(&receipt, e, kind, token) {
        Ok(value) => value,
        Err(err) => {
            cache.verified_receipts.retain(|k, _| k.path != receipt);
            return Err(err);
        }
    };
    let socket = match fs::symlink_metadata(&control) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(error()),
        Err(err) => return Err(state::io(err)),
    };
    verify_socket_metadata(&socket, e.process.uid, device, inode)?;
    let current = fs::symlink_metadata(&receipt).map_err(state::io)?;
    if current.dev() != opened.dev() || current.ino() != opened.ino() {
        return Err(error());
    }
    let opened_fp = FileFingerprint::from_metadata(&opened);
    if FileFingerprint::from_metadata(&current) == opened_fp
        && read_started.is_some_and(|t| opened_fp.settled_before(t))
    {
        if cache.verified_receipts.len() >= MAX_CACHED_RECEIPTS {
            cache.verified_receipts.clear();
        }
        cache.verified_receipts.insert(
            VerifiedReceiptKey {
                path: receipt,
                fingerprint: opened_fp,
                pid: e.process.pid,
                kind,
                token: token.to_owned(),
                uid: e.process.uid,
            },
            (device, inode),
        );
    }
    Ok(())
}

fn verify_cached_owner(
    c: &Candidate,
    cached: &CachedOwner,
    now: Option<i128>,
    uid: u32,
) -> Result<bool, CandidateError> {
    if cached.checkout != c.checkout || cached.state_root != c.state_root {
        return Ok(false);
    }
    let run_dir = c.state_root.join("run");
    let smolvm_dir = run_dir.join("smolvm");
    let owner_path = smolvm_dir.join("owner.json");
    let home_dir = smolvm_dir.join("home");
    // Always revalidate the entire ancestor chain and private home directory on
    // warm hits so a symlinked ancestor above state_root is refused immediately.
    state::check_private_directory(&home_dir)?;
    if let Some(parent) = cached.short_home.parent() {
        crate::reject_aliased_state(parent)?;
    }
    Ok(now.is_some_and(|t| cached.owner_fp.settled_before(t))
        && stat_dir_fingerprint(&c.state_root) == Some(cached.state_root_fp)
        && stat_dir_fingerprint(&run_dir) == Some(cached.run_dir_fp)
        && stat_private_dir_fingerprint(&smolvm_dir, uid) == Some(cached.smolvm_dir_fp)
        && stat_private_regular_fingerprint(&owner_path, uid) == Some(cached.owner_fp)
        && stat_private_dir_fingerprint(&home_dir, uid) == Some(cached.home_dir_fp)
        && stat_symlink_fingerprint(&cached.short_home, uid) == Some(cached.short_home_fp)
        && fs::read_link(&cached.short_home).ok().as_deref() == Some(home_dir.as_path()))
}

fn load_owner_token_cached(
    c: &Candidate,
    cache: &mut PublicationLookupCache,
) -> Result<(String, Option<FileFingerprint>), CandidateError> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let run_dir = c.state_root.join("run");
    let smolvm_dir = run_dir.join("smolvm");
    let owner_path = smolvm_dir.join("owner.json");
    let home_dir = smolvm_dir.join("home");
    let now = cache.now_nanos();
    if let Some(cached) = &cache.owner {
        match verify_cached_owner(c, cached, now, uid) {
            Ok(true) => {
                let token = cached.token.clone();
                let owner_fp = cached.owner_fp;
                #[cfg(test)]
                {
                    cache.owner_hits += 1;
                }
                return Ok((token, Some(owner_fp)));
            }
            Ok(false) => {}
            Err(err) => {
                cache.owner = None;
                return Err(err);
            }
        }
    }
    cache.owner = None;
    #[cfg(test)]
    {
        cache.owner_misses += 1;
    }
    let read_started = cache.now_nanos();
    let before_owner_fp = stat_private_regular_fingerprint(&owner_path, uid);
    let owner = state::Owner::load_for_hostname_lookup(c)?;
    let after_owner_fp = stat_private_regular_fingerprint(&owner_path, uid);
    // Only cache and allow a post-observation fast path when the live HOME alias
    // symlink itself is present and verified. Clean-stopped owners with an absent
    // alias always reload via `Owner::load_for_hostname_lookup` so a newly created
    // `owner.pending` file is never missed.
    if let Some(owner_fp) = after_owner_fp
        && before_owner_fp == Some(owner_fp)
        && read_started.is_some_and(|t| owner_fp.settled_before(t))
        && let (
            Some(state_root_fp),
            Some(run_dir_fp),
            Some(smolvm_dir_fp),
            Some(home_dir_fp),
            Some(short_home_fp),
        ) = (
            stat_dir_fingerprint(&c.state_root),
            stat_dir_fingerprint(&run_dir),
            stat_private_dir_fingerprint(&smolvm_dir, uid),
            stat_private_dir_fingerprint(&home_dir, uid),
            stat_symlink_fingerprint(&owner.short_home, uid),
        )
        && fs::read_link(&owner.short_home).ok().as_deref() == Some(home_dir.as_path())
    {
        cache.owner = Some(CachedOwner {
            checkout: c.checkout.clone(),
            state_root: c.state_root.clone(),
            state_root_fp,
            run_dir_fp,
            smolvm_dir_fp,
            owner_fp,
            home_dir_fp,
            short_home: owner.short_home,
            short_home_fp,
            token: owner.token.clone(),
        });
        return Ok((owner.token, Some(owner_fp)));
    }
    Ok((owner.token, None))
}

enum RegistrySnapshot<'a> {
    Cached(&'a CachedRegistry),
    Uncached(BTreeMap<String, Entry>),
}

impl RegistrySnapshot<'_> {
    fn find_hostname(&self, name: &str) -> Option<&Entry> {
        match self {
            Self::Cached(reg) => reg
                .by_hostname
                .get(name)
                .and_then(|reservation| reg.entries.get(reservation)),
            Self::Uncached(entries) => entries
                .values()
                .find(|e| e.hostnames.iter().any(|hostname| hostname == name)),
        }
    }

    fn entries(&self) -> &BTreeMap<String, Entry> {
        match self {
            Self::Cached(reg) => &reg.entries,
            Self::Uncached(entries) => entries,
        }
    }
}

fn load_registry_cached<'a>(
    c: &Candidate,
    owner: &str,
    cache: &'a mut PublicationLookupCache,
) -> Result<(RegistrySnapshot<'a>, Option<FileFingerprint>), CandidateError> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let run_dir = c.state_root.join("run");
    let pub_root = root(c);
    let state_path = pub_root.join("state.json");
    let now = cache.now_nanos();
    let candidate_cached = cache
        .registry
        .as_ref()
        .is_some_and(|cached| cached.state_root == c.state_root && cached.owner == owner);
    let hit = if candidate_cached {
        // Always revalidate the entire ancestor chain and private publication root
        // before trusting any cached registry entries.
        if let Err(err) = state::check_private_directory(&pub_root) {
            cache.registry = None;
            return Err(err);
        }
        cache.registry.as_ref().is_some_and(|cached| {
            now.is_some_and(|t| cached.state_fp.settled_before(t))
                && stat_dir_fingerprint(&c.state_root) == Some(cached.state_root_fp)
                && stat_dir_fingerprint(&run_dir) == Some(cached.run_dir_fp)
                && stat_private_dir_fingerprint(&pub_root, uid) == Some(cached.pub_root_fp)
                && stat_private_regular_fingerprint(&state_path, uid) == Some(cached.state_fp)
        })
    } else {
        false
    };
    if hit {
        #[cfg(test)]
        {
            cache.registry_hits += 1;
        }
        let cached = cache.registry.as_ref().ok_or_else(error)?;
        let state_fp = cached.state_fp;
        Ok((RegistrySnapshot::Cached(cached), Some(state_fp)))
    } else {
        cache.registry = None;
        #[cfg(test)]
        {
            cache.registry_misses += 1;
        }
        let read_started = cache.now_nanos();
        let before_root_fp = stat_private_dir_fingerprint(&pub_root, uid);
        let before_state_fp = stat_private_regular_fingerprint(&state_path, uid);
        let entries = load_registry(c, owner, RegistryRead::Committed)?;
        let after_root_fp = stat_private_dir_fingerprint(&pub_root, uid);
        let after_state_fp = stat_private_regular_fingerprint(&state_path, uid);
        if let (Some(pub_root_fp), Some(state_fp), Some(state_root_fp), Some(run_dir_fp)) = (
            after_root_fp.filter(|fp| before_root_fp == Some(*fp)),
            after_state_fp.filter(|fp| {
                before_state_fp == Some(*fp) && read_started.is_some_and(|t| fp.settled_before(t))
            }),
            stat_dir_fingerprint(&c.state_root),
            stat_dir_fingerprint(&run_dir),
        ) {
            let mut by_hostname = HashMap::new();
            for (reservation, entry) in &entries {
                for hostname in &entry.hostnames {
                    by_hostname.insert(hostname.clone(), reservation.clone());
                }
            }
            let cached = cache.registry.insert(CachedRegistry {
                state_root: c.state_root.clone(),
                state_root_fp,
                run_dir_fp,
                pub_root_fp,
                state_fp,
                owner: owner.to_owned(),
                entries,
                by_hostname,
            });
            return Ok((RegistrySnapshot::Cached(cached), Some(state_fp)));
        }
        Ok((RegistrySnapshot::Uncached(entries), None))
    }
}

fn observe_publication(e: &Entry) -> Result<(), CandidateError> {
    verify_publication_process(e)?;
    verify_staged_binary(e)?;
    // A TCP frontend has no filesystem identity. The publisher binds its
    // control socket only after the frontend listener is bound and listening,
    // so an owned control socket also proves the TCP listener exists.
    if e.unix {
        check_socket(e, "frontend", "HKPF1", &e.reservation, false)?;
    }
    check_socket(e, "control", "HKPC1", &e.token, false)?;
    // A second observation refuses death or identity change during filesystem checks.
    verify_publication_process(e)
}

fn observe_publication_files_cached(
    entry: &Entry,
    cache: &mut PublicationLookupCache,
) -> Result<(), CandidateError> {
    verify_staged_binary_with_cache(entry, Some(cache))?;
    if entry.unix {
        check_socket_cached(entry, "frontend", "HKPF1", &entry.reservation, cache)?;
    }
    check_socket_cached(entry, "control", "HKPC1", &entry.token, cache)
}

fn verify_publication_process(e: &Entry) -> Result<(), CandidateError> {
    let observed = identity::observe(e.process.pid)?;
    identity::verify(&e.process, &observed, &e.process.executable, unsafe {
        libc::geteuid()
    })
}
fn verify_claim_snapshot(
    entry: &Entry,
    after: &BTreeMap<String, Entry>,
    owner: &str,
) -> Result<(), CandidateError> {
    if entry.owner != owner || after.get(&entry.reservation) != Some(entry) {
        return Err(CandidateError::new(
            "publication_changed",
            "Publication ownership changed during lookup; retry a fresh observation.",
        ));
    }
    Ok(())
}

/// Lease-free presentation of the verified TCP listeners of one receipt.
#[cfg(target_os = "macos")]
pub(super) fn observed_run_ports(
    candidate: &Candidate,
    owner: &str,
    run: &str,
) -> Result<Vec<u16>, CandidateError> {
    let entries = load(candidate, owner)?;
    let observed = entries
        .values()
        .filter(|entry| entry.run == run && !entry.unix)
        .filter(|entry| observe_publication(entry).is_ok())
        .collect::<Vec<_>>();
    let after_owner = state::Owner::load(candidate)?;
    let after = load(candidate, &after_owner.token)?;
    observed
        .into_iter()
        .map(|entry| {
            verify_claim_snapshot(entry, &after, &after_owner.token)?;
            Ok(entry.port)
        })
        .collect()
}

/// A point-in-time observation, not a persistent capability or guest health claim.
pub fn lookup_hostname(c: &Candidate, value: &str) -> Result<serde_json::Value, CandidateError> {
    let mut cache = PublicationLookupCache::new();
    lookup_hostname_cached(c, value, &mut cache)
}

/// Point-in-time hostname observation reusing settled file metadata across requests.
///
/// Ancestor symlink checks, private directory permissions, live sockets, and the
/// publisher process incarnation are always checked fresh on every lookup. Files
/// written within [`RACY_WINDOW_NANOS`] of the read start are never cached and
/// always trigger a fresh committed snapshot re-read after observation.
pub fn lookup_hostname_cached(
    c: &Candidate,
    value: &str,
    cache: &mut PublicationLookupCache,
) -> Result<serde_json::Value, CandidateError> {
    lookup_hostname_cached_inner(
        c,
        value,
        cache,
        observe_publication_files_cached,
        verify_publication_process,
    )
}

#[cfg(all(test, target_os = "macos"))]
fn lookup_hostname_cached_with(
    c: &Candidate,
    value: &str,
    cache: &mut PublicationLookupCache,
    verify_process: impl FnOnce(&Entry) -> Result<(), CandidateError>,
) -> Result<serde_json::Value, CandidateError> {
    lookup_hostname_cached_inner(
        c,
        value,
        cache,
        observe_publication_files_cached,
        verify_process,
    )
}

fn lookup_hostname_cached_inner(
    c: &Candidate,
    value: &str,
    cache: &mut PublicationLookupCache,
    observe_files: impl FnOnce(&Entry, &mut PublicationLookupCache) -> Result<(), CandidateError>,
    verify_process: impl FnOnce(&Entry) -> Result<(), CandidateError>,
) -> Result<serde_json::Value, CandidateError> {
    let name = normalize_hostname(value)?;
    let (owner, owner_fp_before) = load_owner_token_cached(c, cache)?;
    let (entry, state_fp_before) = {
        let (snapshot, state_fp) = load_registry_cached(c, &owner, cache)?;
        let entry = snapshot.find_hostname(&name).ok_or_else(error)?.clone();
        (entry, state_fp)
    };
    observe_files(&entry, cache)?;
    // Recheck committed snapshots after filesystem observation. Only settled
    // fingerprints (strictly older than `read_started - 2s`) with intact ancestor
    // chains may skip re-reading the committed files; any racy or changed file
    // forces a fresh committed read and selected-claim comparison.
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let now = cache.now_nanos();
    let owner_unchanged = owner_fp_before.is_some_and(|before| {
        cache.owner.as_ref().is_some_and(|cached| {
            cached.owner_fp == before && verify_cached_owner(c, cached, now, uid).ok() == Some(true)
        })
    });
    let state_unchanged = state_fp_before.is_some_and(|before| {
        cache.registry.as_ref().is_some_and(|cached| {
            let run_dir = c.state_root.join("run");
            let pub_root = root(c);
            cached.state_root == c.state_root
                && cached.owner == owner
                && cached.state_fp == before
                && now.is_some_and(|t| before.settled_before(t))
                && state::check_private_directory(&pub_root).is_ok()
                && stat_dir_fingerprint(&c.state_root) == Some(cached.state_root_fp)
                && stat_dir_fingerprint(&run_dir) == Some(cached.run_dir_fp)
                && stat_private_dir_fingerprint(&pub_root, uid) == Some(cached.pub_root_fp)
                && stat_private_regular_fingerprint(&pub_root.join("state.json"), uid)
                    == Some(before)
        })
    });
    if !(owner_unchanged && state_unchanged) {
        if !owner_unchanged {
            cache.owner = None;
        }
        if !state_unchanged {
            cache.registry = None;
        }
        #[cfg(test)]
        {
            cache.post_observation_rechecks += 1;
        }
        let (after_owner, _) = load_owner_token_cached(c, cache)?;
        let (after, _) = load_registry_cached(c, &after_owner, cache)?;
        verify_claim_snapshot(&entry, after.entries(), &after_owner)?;
    }
    // Single live process observation after filesystem and snapshot checks:
    // a process incarnation (pid, start_micros) cannot resurrect after exit,
    // so observing it live here proves it was live across the entire lookup.
    verify_process(&entry)?;
    Ok(serde_json::json!({
        "hostname": name,
        "run": entry.run,
        "reservation": entry.reservation,
        "endpoint": directory(&entry).join("frontend"),
        "state": "publication-observed",
        "scope": "point-in-time-host-publication"
    }))
}

/// Point-in-time observation of one owned loopback TCP publication, selected by
/// its exact run and reservation. Not proof of guest reachability.
pub fn lookup_port(
    c: &Candidate,
    run: &str,
    reservation: &str,
    port: u16,
) -> Result<serde_json::Value, CandidateError> {
    if !hex(run, 32) || !hex(reservation, 32) || port == 0 {
        return Err(error());
    }
    let owner = state::Owner::load(c)?;
    let entries = load(c, &owner.token)?;
    let entry = entries
        .get(reservation)
        .filter(|e| !e.unix && e.port == port && e.run == run)
        .ok_or_else(error)?;
    observe_publication(entry)?;
    let after_owner = state::Owner::load(c)?;
    let after = load(c, &after_owner.token)?;
    verify_claim_snapshot(entry, &after, &after_owner.token)?;
    Ok(
        serde_json::json!({"host":"127.0.0.1","port":port,"run":entry.run,
        "reservation":entry.reservation,"state":"publication-observed",
        "scope":"point-in-time-host-publication"}),
    )
}

/// What one reservation handshake through a published port's guest relay proved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServiceReach {
    /// The guest relay acknowledged: its connect to the service succeeded.
    Reached,
    /// The bridge or relay closed or refused before acknowledging: no listener.
    Refused,
    /// No acknowledgement within the wait, or an unexpected reply. Not proof.
    Unconfirmed,
}

/// How long one probe waits for the guest relay's acknowledgement. Longer than
/// the relay's own 5 s handshake budget, so the relay's verdict decides and this
/// wait only ends a stalled exchange as `Unconfirmed`; it never counts as reached.
const SERVICE_REACH_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

/// Run the same reservation handshake the host publisher runs for each client
/// connection, against the slot's host-side bridge socket. A guarded guest relay
/// queues its one-byte acknowledgement when the header matches and sends it only
/// once its connect to the service inside the container's network namespace has
/// succeeded; a refused connect closes the flow without it. So the byte is a
/// positive signal that the service accepted a connection; nothing else is.
/// Writes no byte to the service and closes the connection at once.
pub(crate) fn reach_upstream(
    upstream: &Path,
    reservation: &str,
    wait: std::time::Duration,
) -> ServiceReach {
    use std::io::ErrorKind;
    let deadline = std::time::Instant::now() + wait;
    let mut stream = match connect_bounded(upstream, deadline) {
        Ok(stream) => stream,
        Err(reach) => return reach,
    };
    let remaining = || {
        deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|left| !left.is_zero())
    };
    // The whole exchange shares one deadline: connect, header and acknowledgement.
    let Some(left) = remaining() else {
        return ServiceReach::Unconfirmed;
    };
    if stream.set_write_timeout(Some(left)).is_err() {
        return ServiceReach::Unconfirmed;
    }
    let mut header = Vec::with_capacity(36);
    header.extend_from_slice(b"HKR1");
    header.extend_from_slice(reservation.as_bytes());
    match stream.write_all(&header) {
        Ok(()) => {}
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            return ServiceReach::Unconfirmed;
        }
        Err(_) => return ServiceReach::Refused,
    }
    let Some(left) = remaining() else {
        return ServiceReach::Unconfirmed;
    };
    if stream.set_read_timeout(Some(left)).is_err() {
        return ServiceReach::Unconfirmed;
    }
    let mut ack = [0u8; 1];
    let reach = match stream.read(&mut ack) {
        Ok(1) if ack[0] == 1 => ServiceReach::Reached,
        Ok(0) => ServiceReach::Refused,
        Ok(_) => ServiceReach::Unconfirmed,
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            ServiceReach::Unconfirmed
        }
        Err(_) => ServiceReach::Refused,
    };
    let _ = stream.shutdown(std::net::Shutdown::Both);
    reach
}

/// Connect to a Unix socket without blocking past `deadline`: a full listen
/// backlog must not hang the probe. Refused when nothing listens there.
fn connect_bounded(
    path: &Path,
    deadline: std::time::Instant,
) -> Result<std::os::unix::net::UnixStream, ServiceReach> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: zeroed sockaddr_un is a valid empty address.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(ServiceReach::Refused);
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    // SAFETY: plain socket creation; the descriptor is owned below.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(ServiceReach::Unconfirmed);
    }
    // SAFETY: fd is a fresh descriptor this function owns.
    let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    // As UnixStream::connect does: a concurrently spawned child must not keep the
    // probe's connection open. Set before connecting (macOS has no SOCK_CLOEXEC).
    // SAFETY: fcntl on a descriptor this function owns.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(ServiceReach::Unconfirmed);
    }
    if stream.set_nonblocking(true).is_err() {
        return Err(ServiceReach::Unconfirmed);
    }
    // SAFETY: address is a valid sockaddr_un for the given length.
    let connected = unsafe {
        libc::connect(
            fd,
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if connected != 0 {
        match std::io::Error::last_os_error().raw_os_error() {
            // Linux reports a full backlog as EAGAIN without queueing: retry later.
            Some(libc::EAGAIN) => return Err(ServiceReach::Unconfirmed),
            Some(libc::EINPROGRESS) | Some(libc::EINTR) => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let millis = left.as_millis().min(i32::MAX as u128) as libc::c_int;
                // SAFETY: one valid pollfd.
                if unsafe { libc::poll(&mut poll, 1, millis) } != 1 {
                    return Err(ServiceReach::Unconfirmed);
                }
                let mut error: libc::c_int = 0;
                let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                // SAFETY: valid out pointers sized for SO_ERROR.
                let read = unsafe {
                    libc::getsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        libc::SO_ERROR,
                        (&mut error as *mut libc::c_int).cast(),
                        &mut length,
                    )
                };
                if read != 0 || error != 0 {
                    return Err(ServiceReach::Refused);
                }
            }
            _ => return Err(ServiceReach::Refused),
        }
    }
    if stream.set_nonblocking(false).is_err() {
        return Err(ServiceReach::Unconfirmed);
    }
    Ok(stream)
}

/// The host-side end of a bridge slot: the VM maps it to the guest relay's socket.
fn bridge_upstream(
    c: &Candidate,
    owner: &state::Owner,
    slot: u8,
) -> Result<PathBuf, CandidateError> {
    let layout = owner.socket_layout.bridge(slot);
    let name = Path::new(&layout).file_name().ok_or_else(error)?.to_owned();
    let real = owner.real_data_dir(c)?.join(&name);
    let m = fs::symlink_metadata(&real).map_err(state::io)?;
    if !m.file_type().is_socket() || m.uid() != unsafe { libc::geteuid() } {
        return Err(error());
    }
    // The short alias avoids sockaddr_un's limit; Owner::load verified its target.
    Ok(owner.data_dir().join(name))
}

/// The host publisher must be live before the handshake and still live after it:
/// an acknowledgement proves the relay-to-service hop only, so a publisher that
/// died meanwhile fails the observation instead of reporting the port reached.
fn observed_reach(
    entry: &Entry,
    observe: impl Fn(&Entry) -> Result<(), CandidateError>,
    handshake: impl FnOnce() -> ServiceReach,
) -> Result<ServiceReach, CandidateError> {
    observe(entry)?;
    let reach = handshake();
    observe(entry)?;
    Ok(reach)
}

/// Whether a connection through the live publication of `run` on loopback `port`
/// reaches its service now (HACK-2860). Lease-free like [`lookup_port`]: the entry
/// must be live before the handshake and unchanged after it. `service-reached` is
/// the only state that is proof; every other state means try again.
pub fn reach_port(
    c: &Candidate,
    run: &str,
    port: u16,
) -> Result<serde_json::Value, CandidateError> {
    if !hex(run, 32) || port == 0 {
        return Err(error());
    }
    let owner = state::Owner::load(c)?;
    let entries = load(c, &owner.token)?;
    let entry = entries
        .values()
        .find(|e| !e.unix && e.port == port && e.run == run)
        .ok_or_else(error)?;
    let upstream = bridge_upstream(c, &owner, entry.slot)?;
    let reach = observed_reach(entry, observe_publication, || {
        reach_upstream(&upstream, &entry.reservation, SERVICE_REACH_WAIT)
    })?;
    let after_owner = state::Owner::load(c)?;
    let after = load(c, &after_owner.token)?;
    verify_claim_snapshot(entry, &after, &after_owner.token)?;
    let state = match reach {
        ServiceReach::Reached => "service-reached",
        ServiceReach::Refused => "service-refused",
        ServiceReach::Unconfirmed => "service-unconfirmed",
    };
    Ok(
        serde_json::json!({"host":"127.0.0.1","port":port,"run":entry.run,
        "reservation":entry.reservation,"state":state,
        "scope":"point-in-time-service-connection"}),
    )
}

fn port_in_use() -> CandidateError {
    CandidateError::new(
        "published_port_in_use",
        "A published host port is already accepting connections on loopback; stop the other listener or change the published port. Nothing was published.",
    )
}

/// Refuse a loopback publication whose host port already accepts loopback
/// connections. The publisher binds 127.0.0.1 with `SO_REUSEADDR`, which BSD
/// lets coexist with another process's wildcard listener on the same port;
/// that would silently take loopback traffic from it. A connect probe sees
/// exactly that case (and an exact 127.0.0.1 or dual-stack listener).
/// Point-in-time only: the publisher's own exclusive bind is the final check.
pub fn require_loopback_port_free(port: u16) -> Result<(), CandidateError> {
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    if port == 0 {
        return Err(error());
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpStream::connect_timeout(&address, std::time::Duration::from_millis(250)) {
        Ok(_) => Err(port_in_use()),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => Ok(()),
        // A loopback connect that neither connects nor is refused is not
        // evidence that the port is free.
        Err(_) => Err(port_in_use()),
    }
}

pub(super) struct Launch<'a> {
    pub owner: &'a str,
    pub run: &'a str,
    pub reservation: &'a str,
    pub slot: u8,
    pub port: Option<u16>,
    pub hostnames: &'a [String],
    pub upstream: &'a Path,
}
#[cfg(feature = "native-stream-relay")]
fn payload() -> Result<&'static [u8], CandidateError> {
    Ok(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/stream-relay-host"
    )))
}
#[cfg(not(feature = "native-stream-relay"))]
fn payload() -> Result<&'static [u8], CandidateError> {
    Err(CandidateError::new(
        "bridge_unavailable",
        "Publication requires a native-stream-relay build.",
    ))
}
/// The caller must retain its operation lock until exec closes inherited descriptors.
pub(super) fn launch(c: &Candidate, options: Launch<'_>) -> Result<(), CandidateError> {
    let process = identity::observe(std::process::id() as i32)?;
    let entry = stage_launch(c, &options, process)?;
    if entry.unix {
        eprintln!(
            "Unix publication endpoint (await ready): {}",
            directory(&entry).join("frontend").display()
        );
    }
    let failure = publication_command(&entry, options.upstream)?.exec();
    Err(state::io(failure))
}

/// Record the process birth and stage the relay under the caller's provider lease.
/// Completing staging does not grant the process permission to bind a listener.
fn stage_launch(
    c: &Candidate,
    options: &Launch<'_>,
    process: identity::ProcessIdentity,
) -> Result<Entry, CandidateError> {
    if let Some(port) = options.port {
        require_loopback_port_free(port)?;
    }
    let bytes = payload()?;
    let hostnames = names(options.hostnames)?;
    if !hex(options.owner, 32)
        || !hex(options.run, 32)
        || !hex(options.reservation, 32)
        || options.slot >= 32
        || options.port == Some(0)
        || (options.port.is_some() && !hostnames.is_empty())
        || bytes.len() > 512 * 1024
    {
        return Err(error());
    }
    let mut entries = load(c, options.owner)?;
    if entries.len() >= 32
        || entries.contains_key(options.reservation)
        || entries.values().any(|e| {
            options.port.is_some_and(|port| !e.unix && e.port == port) || e.slot == options.slot
        })
    {
        return Err(error());
    }
    let mut random = [0u8; 16];
    File::open("/dev/urandom")
        .map_err(state::io)?
        .read_exact(&mut random)
        .map_err(state::io)?;
    let token = random.iter().map(|b| format!("{b:02x}")).collect();
    let digest = {
        static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        DIGEST
            .get_or_init(|| format!("{:x}", crate::Hex(Sha256::digest(bytes))))
            .clone()
    };
    let (cached_path, cached_stage) = ensure_cached_binary(c, &digest, bytes, process.uid)?;
    let mut e = Entry {
        owner: options.owner.into(),
        run: options.run.into(),
        reservation: options.reservation.into(),
        slot: options.slot,
        port: options.port.unwrap_or(0),
        unix: options.port.is_none(),
        hostnames,
        token,
        process,
        digest,
        directory: None,
        binary: None,
        reaped: None,
    };
    let dir = directory(&e);
    e.process.executable = cached_path;
    if dir.exists() || dir.is_symlink() {
        return Err(error());
    }
    entries.insert(e.reservation.clone(), e.clone());
    validate_for(Some(c), &entries, options.owner)?;
    save(c, &entries)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(state::io)?;
    File::open("/private/tmp")
        .map_err(state::io)?
        .sync_all()
        .map_err(state::io)?;
    let m = fs::symlink_metadata(&dir).map_err(state::io)?;
    e.directory = Some((m.dev(), m.ino()));
    e.binary = Some(cached_stage);
    entries.insert(e.reservation.clone(), e.clone());
    save(c, &entries)?;
    Ok(e)
}

#[cfg(test)]
mod port_probe_tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn launch_gate_refuses_eof_without_authorization() {
        assert!(read_launch_gate(b"".as_slice()).is_err());
        assert!(read_launch_gate(b"{}".as_slice()).is_err());
        assert_eq!(read_launch_gate(b"{}\n".as_slice()).unwrap(), b"{}");
        assert!(read_launch_gate(vec![b'\n'; CHILD_LAUNCH_LIMIT + 1].as_slice()).is_err());
    }

    #[test]
    fn loopback_probe_refuses_exact_and_wildcard_listeners_and_accepts_a_free_port() {
        let exact = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = exact.local_addr().unwrap().port();
        assert_eq!(
            require_loopback_port_free(port).unwrap_err().code,
            "published_port_in_use"
        );
        drop(exact);
        // Parallel tests can take a just-released ephemeral port, and a loaded
        // runner can time out the probe's connect. Either reads as in use, so
        // accept the first of several freshly released ports the probe clears.
        let freed = (0..20).any(|_| {
            let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = probe.local_addr().unwrap().port();
            drop(probe);
            require_loopback_port_free(port).is_ok()
        });
        assert!(freed, "the probe never accepted a released loopback port");
        // A wildcard listener would share loopback traffic under SO_REUSEADDR.
        let wildcard = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = wildcard.local_addr().unwrap().port();
        assert_eq!(
            require_loopback_port_free(port).unwrap_err().code,
            "published_port_in_use"
        );
        assert!(require_loopback_port_free(0).is_err());
    }

    #[test]
    fn busy_port_refusal_contains_no_endpoint_value() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = occupied.local_addr().unwrap().port();
        let refusal = require_loopback_port_free(port).unwrap_err();
        assert_eq!(refusal.code, "published_port_in_use");
        assert_eq!(refusal.message, port_in_use().message);
        assert!(!refusal.message.contains(&port.to_string()));
        assert!(!refusal.message.contains("127.0.0.1"));
    }
}

#[cfg(test)]
mod release_tests {
    use super::*;
    use std::sync::{Barrier, Mutex};

    fn entry(reservation: char) -> Entry {
        let mut e = Entry {
            owner: "a".repeat(32),
            run: "b".repeat(32),
            reservation: reservation.to_string().repeat(32),
            slot: reservation.to_digit(16).unwrap() as u8,
            port: 0,
            unix: true,
            hostnames: vec![format!("r{reservation}.example.test")],
            token: "c".repeat(32),
            process: identity::ProcessIdentity {
                linux_boot_id: None,
                linux_pid_ns_ino: None,
                linux_pidfs_ino: None,
                pid: 4242,
                start_micros: 1,
                uid: unsafe { libc::geteuid() },
                executable: PathBuf::new(),
            },
            digest: "d".repeat(64),
            directory: None,
            binary: None,
            reaped: None,
        };
        e.process.executable = directory(&e).join("publisher");
        e
    }

    /// Every selected publisher is retired at once; exactly the retired entries
    /// leave the journal, one per save, and a failed one stays recorded.
    #[test]
    fn release_retires_selected_entries_concurrently_and_keeps_failures() {
        let fixture = crate::unique_test_root(&std::env::temp_dir(), "hack-publication-release");
        std::fs::create_dir_all(&fixture).unwrap();
        let candidate = Candidate::discover(&fixture).unwrap();
        let mut entries = ['1', '2', '3', '4']
            .into_iter()
            .map(|r| {
                let e = entry(r);
                (e.reservation.clone(), e)
            })
            .collect::<BTreeMap<_, _>>();
        save(&candidate, &entries).unwrap();
        let keys = ['1', '2', '3'].map(|r| r.to_string().repeat(32)).to_vec();
        // All three retirements must be in flight together to pass the barrier.
        let barrier = Barrier::new(3);
        let retired = Mutex::new(Vec::new());
        let mut commits = Vec::new();
        let failure = release_entries_with(
            &candidate,
            &mut entries,
            &keys,
            |e| {
                barrier.wait();
                retired.lock().unwrap().push(e.reservation.clone());
                if e.reservation.starts_with('2') {
                    Err(error())
                } else {
                    Ok(())
                }
            },
            |c, journal| {
                commits.push(
                    journal
                        .keys()
                        .map(|k| k[..1].to_owned())
                        .collect::<Vec<_>>(),
                );
                save(c, journal)
            },
        )
        .unwrap_err();
        // One removal per save: an interrupted save is always the single-step
        // change that pending-journal recovery accepts.
        assert_eq!(commits, [vec!["2", "3", "4"], vec!["2", "4"]]);
        assert_eq!(failure.code, "publisher_intent");
        assert_eq!(retired.lock().unwrap().len(), 3);
        let kept = state::read_bounded::<BTreeMap<String, Entry>>(
            &root(&candidate).join("state.json"),
            65536,
        )
        .unwrap();
        assert_eq!(kept.keys().map(|k| &k[..1]).collect::<Vec<_>>(), ["2", "4"]);
        assert!(kept == entries);
        std::fs::remove_dir_all(&fixture).unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    #[test]
    fn control_token_is_only_delivered_on_the_pipe() {
        let token = "a1".repeat(16);
        let mut command = control_command(Path::new("/bin/cat"), &token).unwrap();
        assert!(
            command
                .get_args()
                .all(|arg| !arg.to_string_lossy().contains(&token))
        );
        let output = command.output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, token.as_bytes());
        for invalid in ["", "short", &"g".repeat(32), &"a".repeat(33)] {
            assert!(control_command(Path::new("/bin/cat"), invalid).is_err());
        }
    }
    fn fixture() -> (Candidate, Entry) {
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = PathBuf::from(format!(
            "/private/tmp/hkpub-test-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&base).unwrap();
        let candidate = Candidate::discover(&base).unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let process = identity::observe(child.id() as i32).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let mut e = Entry {
            owner: "a".repeat(32),
            run: "b".repeat(32),
            reservation: format!("{:016x}{serial:016x}", std::process::id()),
            slot: 0,
            port: 3000,
            unix: false,
            hostnames: vec![],
            token: "c".repeat(32),
            process,
            digest: format!("{:x}", crate::Hex(Sha256::digest(b"fixture"))),
            directory: None,
            binary: None,
            reaped: None,
        };
        e.process.executable = directory(&e).join("publisher");
        (candidate, e)
    }
    #[test]
    fn publication_argv_never_contains_control_token() {
        let (candidate, mut entry) = fixture();
        for unix in [false, true] {
            entry.unix = unix;
            let command = publication_command(&entry, Path::new("/upstream")).unwrap();
            let args: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_string_lossy())
                .collect();
            assert!(!args.iter().any(|arg| arg.contains(&entry.token)));
            assert_eq!(&args[args.len() - 2..], &["--control-fd", "0"]);
        }
        fs::remove_dir_all(&candidate.checkout).unwrap();
    }
    #[test]
    fn exact_child_exit_is_reaped_and_committed_even_with_pending_launch() {
        for pending in [false, true] {
            let (c, mut entry) = fixture();
            let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
            entry.process = identity::observe(child.id() as i32).unwrap();
            entry.process.executable = directory(&entry).join("publisher");
            let entries = BTreeMap::from([(entry.reservation.clone(), entry.clone())]);
            drop(state::Lock::acquire(&c.state_root.join("run/smolvm")).unwrap());
            if pending {
                save(&c, &BTreeMap::new()).unwrap();
                assert!(save_before_rename(&c, &entries, &|| Err(error())).is_err());
            } else {
                save(&c, &entries).unwrap();
            }
            child.kill().unwrap();
            let mut proof = None;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if reap_child(
                    &c,
                    &entry.owner,
                    &entry.run,
                    &entry.reservation,
                    &mut child,
                    &mut proof,
                )
                .unwrap()
                .is_some()
                {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
            }
            let recorded = load(&c, &entry.owner).unwrap();
            assert_eq!(
                recorded[&entry.reservation].reaped.as_ref(),
                Some(&entry.process)
            );
            assert!(entry_gone(&recorded[&entry.reservation]).unwrap());
            assert!(!root(&c).join("state.pending").exists());
            fs::remove_dir_all(&c.checkout).unwrap();
        }
    }
    #[test]
    fn hostname_transition_preflight_keeps_foreign_and_pending_claims_intact() {
        let (candidate, mut entry) = fixture();
        entry.unix = true;
        entry.port = 0;
        entry.hostnames = vec!["taken.v5.hack.gy".into()];
        let claims = BTreeMap::from([(entry.reservation.clone(), entry.clone())]);
        save(&candidate, &claims).unwrap();
        let selected = std::collections::BTreeSet::from(["taken.v5.hack.gy".to_owned()]);
        check_hostname_change(&candidate, &entry.owner, &entry.run, &selected).unwrap();
        assert!(
            check_hostname_change(&candidate, &entry.owner, &"f".repeat(32), &selected).is_err()
        );
        assert!(load(&candidate, &entry.owner).unwrap() == claims);
        state::write(&root(&candidate).join("state.pending"), &claims).unwrap();
        assert!(check_hostname_change(&candidate, &entry.owner, &entry.run, &selected).is_err());
        assert!(root(&candidate).join("state.pending").exists());
        fs::remove_dir_all(&candidate.checkout).unwrap();
    }

    #[test]
    fn absent_prelaunch_process_retires_intent_but_unknown_directory_does_not() {
        let (c, mut e) = fixture();
        let mut entries = BTreeMap::from([(e.reservation.clone(), e.clone())]);
        save(&c, &entries).unwrap();
        fs::create_dir(directory(&e)).unwrap();
        fs::set_permissions(directory(&e), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(release(&c, &e.owner, None).is_err());
        assert!(load(&c, &e.owner).unwrap().contains_key(&e.reservation));
        let m = fs::metadata(directory(&e)).unwrap();
        e.directory = Some((m.dev(), m.ino()));
        entries.insert(e.reservation.clone(), e.clone());
        save(&c, &entries).unwrap();
        fs::write(directory(&e).join("foreign"), b"preserve").unwrap();
        assert!(release(&c, &e.owner, None).is_err());
        assert_eq!(
            fs::read(directory(&e).join("foreign")).unwrap(),
            b"preserve"
        );
        fs::remove_file(directory(&e).join("foreign")).unwrap();
        fs::write(&e.process.executable, b"fixture").unwrap();
        fs::set_permissions(&e.process.executable, fs::Permissions::from_mode(0o700)).unwrap();
        release(&c, &e.owner, None).unwrap();
        assert!(!directory(&e).exists());
        assert!(load(&c, &e.owner).unwrap().is_empty());
        fs::remove_dir_all(c.checkout).unwrap();
    }
    #[test]
    fn read_snapshot_refuses_changed_owner_or_claim_but_allows_unrelated_publication_changes() {
        let (c, mut e) = fixture();
        e.unix = true;
        e.port = 0;
        e.hostnames = vec!["demo.hack".into()];
        let mut after = BTreeMap::from([(e.reservation.clone(), e.clone())]);
        verify_claim_snapshot(&e, &after, &e.owner).unwrap();
        let mut unrelated = e.clone();
        unrelated.reservation = "f".repeat(32);
        unrelated.hostnames = vec!["other.hack".into()];
        after.insert(unrelated.reservation.clone(), unrelated);
        verify_claim_snapshot(&e, &after, &e.owner).unwrap();
        assert!(verify_claim_snapshot(&e, &after, &"d".repeat(32)).is_err());
        for mutation in 0..4 {
            let mut changed = after.clone();
            let selected = changed.get_mut(&e.reservation).unwrap();
            match mutation {
                0 => selected.process.start_micros += 1,
                1 => selected.hostnames = vec!["changed.hack".into()],
                2 => selected.directory = Some((1, 2)),
                _ => {
                    changed.remove(&e.reservation);
                }
            }
            assert!(verify_claim_snapshot(&e, &changed, &e.owner).is_err());
        }
        fs::remove_dir_all(c.checkout).unwrap();
    }
    #[test]
    fn hostname_claims_normalize_conflict_bound_and_preserve_pending_changes() {
        assert_eq!(
            normalize_hostname("API.Feature-X.Demo.Hack.").unwrap(),
            "api.feature-x.demo.hack"
        );
        for value in [
            "",
            ".",
            "a..b",
            "a/b",
            "https://a.hack",
            "a:443",
            "*.hack",
            "-a.hack",
            "a-.hack",
            "127.0.0.1",
            "[::1]",
            "a.hack..",
            "é.hack",
        ] {
            assert!(normalize_hostname(value).is_err(), "{value}");
        }
        assert!(names(&["a.hack".into(), "A.HACK.".into()]).is_err());
        assert!(names(&(0..9).map(|n| format!("a{n}.hack")).collect::<Vec<_>>()).is_err());
        let (c, mut e) = fixture();
        e.unix = true;
        e.port = 0;
        e.hostnames = vec!["api.feature-x.demo.hack".into()];
        let mut entries = BTreeMap::from([(e.reservation.clone(), e.clone())]);
        validate(&entries, &e.owner).unwrap();
        save(&c, &entries).unwrap();
        assert_eq!(
            load(&c, &e.owner).unwrap()[&e.reservation].hostnames,
            e.hostnames
        );
        let mut other = e.clone();
        other.slot = 1;
        other.reservation = "e".repeat(32);
        other.process.executable = directory(&other).join("publisher");
        entries.insert(other.reservation.clone(), other.clone());
        assert!(validate(&entries, &e.owner).is_err());
        entries.get_mut(&other.reservation).unwrap().hostnames = vec!["custom.example.test".into()];
        validate(&entries, &e.owner).unwrap();
        let mut pending = BTreeMap::from([(e.reservation.clone(), e.clone())]);
        pending.get_mut(&e.reservation).unwrap().hostnames = vec!["changed.hack".into()];
        state::write(&root(&c).join("state.pending"), &pending).unwrap();
        assert!(recover_pending(&c, &e.owner).is_err());
        assert!(root(&c).join("state.pending").exists());
        let mut bounded = BTreeMap::new();
        for index in 0..17u8 {
            let mut entry = e.clone();
            entry.slot = index;
            entry.reservation = format!("{index:032x}");
            entry.process.executable = directory(&entry).join("publisher");
            entry.hostnames = (0..8).map(|n| format!("h{n}.p{index}.hack")).collect();
            bounded.insert(entry.reservation.clone(), entry);
            assert_eq!(validate(&bounded, &e.owner).is_ok(), index < 16);
        }
        fs::remove_dir_all(c.checkout).unwrap();
    }
    #[test]
    fn legacy_tcp_records_remain_valid_and_endpoint_modes_cannot_be_reinterpreted() {
        let (c, e) = fixture();
        let mut legacy = serde_json::to_value(&e).unwrap();
        legacy.as_object_mut().unwrap().remove("unix");
        let decoded: Entry = serde_json::from_value(legacy).unwrap();
        assert!(!decoded.unix);
        let mut entries = BTreeMap::from([(decoded.reservation.clone(), decoded)]);
        validate(&entries, &e.owner).unwrap();
        entries.get_mut(&e.reservation).unwrap().unix = true;
        assert!(validate(&entries, &e.owner).is_err());
        entries.get_mut(&e.reservation).unwrap().port = 0;
        validate(&entries, &e.owner).unwrap();
        entries.get_mut(&e.reservation).unwrap().unix = false;
        assert!(validate(&entries, &e.owner).is_err());
        fs::remove_dir_all(c.checkout).unwrap();
    }
    #[test]
    fn stale_control_requires_matching_native_receipt_and_preserves_replacements() {
        use std::os::unix::net::UnixDatagram;
        for unix in [false, true] {
            for mismatch in ["none", "token", "replacement", "missing", "partial"] {
                let (c, mut e) = fixture();
                e.unix = unix;
                e.port = if unix { 0 } else { 3000 };
                let name = if unix { "frontend" } else { "control" };
                let kind = if unix { "HKPF1" } else { "HKPC1" };
                let dir = directory(&e);
                fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
                let m = fs::metadata(&dir).unwrap();
                e.directory = Some((m.dev(), m.ino()));
                let control = dir.join(name);
                let socket = UnixDatagram::bind(&control).unwrap();
                fs::set_permissions(&control, fs::Permissions::from_mode(0o700)).unwrap();
                let original = fs::symlink_metadata(&control).unwrap();
                let receipt = dir.join(format!("{name}.identity"));
                let token = if mismatch == "token" {
                    "f".repeat(32)
                } else {
                    if unix {
                        e.reservation.clone()
                    } else {
                        e.token.clone()
                    }
                };
                if mismatch != "missing" {
                    fs::write(
                        &receipt,
                        format!(
                            "{kind} {} {} {} {token}\n",
                            e.process.pid,
                            original.dev(),
                            original.ino()
                        ),
                    )
                    .unwrap();
                    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o600)).unwrap();
                }
                if mismatch == "partial" {
                    fs::write(&receipt, b"HK").unwrap();
                }
                let replacement = if mismatch == "replacement" {
                    fs::remove_file(&control).unwrap();
                    let other = UnixDatagram::bind(&control).unwrap();
                    fs::set_permissions(&control, fs::Permissions::from_mode(0o700)).unwrap();
                    assert_ne!(
                        original.ino(),
                        fs::symlink_metadata(&control).unwrap().ino()
                    );
                    Some(other)
                } else {
                    None
                };
                let expected_token = if unix { &e.reservation } else { &e.token };
                assert_eq!(
                    check_socket(&e, name, kind, expected_token, false).is_ok(),
                    mismatch == "none"
                );
                assert!(control.exists());
                if mismatch == "none" {
                    assert!(receipt.exists());
                    cleanup(&e).unwrap();
                    assert!(!dir.exists());
                } else {
                    assert!(cleanup(&e).is_err());
                    assert!(control.exists());
                    fs::remove_dir_all(&dir).unwrap();
                }
                drop(replacement);
                drop(socket);
                fs::remove_dir_all(c.checkout).unwrap();
            }
        }
    }
    #[test]
    fn incomplete_helper_cleanup_requires_recorded_inode_and_pre_exec_phase() {
        for variant in ["staging", "ready", "replaced", "legacy", "control"] {
            let (c, mut e) = fixture();
            let dir = directory(&e);
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let m = fs::metadata(&dir).unwrap();
            e.directory = Some((m.dev(), m.ino()));
            fs::write(&e.process.executable, b"partial helper bytes").unwrap();
            fs::set_permissions(&e.process.executable, fs::Permissions::from_mode(0o700)).unwrap();
            let m = fs::metadata(&e.process.executable).unwrap();
            if variant != "legacy" {
                e.binary = Some(BinaryStage {
                    device: m.dev(),
                    inode: m.ino() + u64::from(variant == "replaced"),
                    ready: variant == "ready",
                });
            }
            if variant == "control" {
                fs::write(dir.join("control.identity"), b"unexpected").unwrap();
            }
            let entries = BTreeMap::from([(e.reservation.clone(), e.clone())]);
            save(&c, &entries).unwrap();
            if variant == "staging" {
                release(&c, &e.owner, None).unwrap();
                assert!(!dir.exists());
                assert!(load(&c, &e.owner).unwrap().is_empty());
            } else {
                assert!(release(&c, &e.owner, None).is_err());
                assert_eq!(
                    fs::read(&e.process.executable).unwrap(),
                    b"partial helper bytes"
                );
                assert!(load(&c, &e.owner).unwrap().contains_key(&e.reservation));
                fs::remove_dir_all(dir).unwrap();
            }
            fs::remove_dir_all(c.checkout).unwrap();
        }
    }
    fn pending(c: &Candidate, entries: &BTreeMap<String, Entry>) {
        let path = root(c).join("state.pending");
        fs::write(&path, serde_json::to_vec(entries).unwrap()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(feature = "native-stream-relay")]
    #[test]
    fn launch_refused_after_commit_reaps_and_retires_the_exact_entry() {
        let (candidate, entry) = fixture();
        let lease = state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap();
        let options = Launch {
            owner: &entry.owner,
            run: &entry.run,
            reservation: &entry.reservation,
            slot: entry.slot,
            port: None,
            hostnames: &[],
            upstream: Path::new("/unused"),
        };
        let refused = launch_child_with(
            &candidate,
            &options,
            || {
                let current = load(&candidate, options.owner).unwrap();
                assert!(current[options.reservation].binary.as_ref().unwrap().ready);
                Err(CandidateError::new("cancelled", "fixture"))
            },
            Command::new("/bin/cat"),
        );
        assert!(matches!(refused, Err(error) if error.code == "cancelled"));
        assert!(load(&candidate, options.owner).unwrap().is_empty());
        assert!(!directory(&entry).exists());
        drop(lease);
        fs::remove_dir_all(candidate.checkout).unwrap();
    }

    #[test]
    fn cleanup_recovers_complete_single_step_journals_without_launching() {
        for phase in [
            "initial",
            "directory",
            "binary",
            "ready",
            "removed",
            "identical",
        ] {
            let (c, mut e) = fixture();
            let dir = directory(&e);
            let mut before = BTreeMap::new();
            let mut after = BTreeMap::new();
            if phase != "initial" {
                if ["binary", "ready", "removed"].contains(&phase) {
                    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
                    let m = fs::metadata(&dir).unwrap();
                    e.directory = Some((m.dev(), m.ino()));
                }
                if ["ready", "removed"].contains(&phase) {
                    fs::write(&e.process.executable, b"fixture").unwrap();
                    fs::set_permissions(&e.process.executable, fs::Permissions::from_mode(0o700))
                        .unwrap();
                    let m = fs::metadata(&e.process.executable).unwrap();
                    e.binary = Some(BinaryStage {
                        device: m.dev(),
                        inode: m.ino(),
                        ready: false,
                    });
                }
                before.insert(e.reservation.clone(), e.clone());
            }
            match phase {
                "directory" => {
                    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
                    let m = fs::metadata(&dir).unwrap();
                    e.directory = Some((m.dev(), m.ino()));
                }
                "binary" => {
                    fs::write(&e.process.executable, b"partial").unwrap();
                    fs::set_permissions(&e.process.executable, fs::Permissions::from_mode(0o700))
                        .unwrap();
                    let m = fs::metadata(&e.process.executable).unwrap();
                    e.binary = Some(BinaryStage {
                        device: m.dev(),
                        inode: m.ino(),
                        ready: false,
                    });
                }
                "ready" => {
                    e.binary.as_mut().unwrap().ready = true;
                }
                "removed" => {
                    fs::remove_dir_all(&dir).unwrap();
                }
                _ => {}
            }
            if phase != "removed" {
                after.insert(e.reservation.clone(), e.clone());
            }
            save(&c, &before).unwrap();
            pending(&c, &after);
            assert!(load(&c, &e.owner).is_err()); // Startup remains fail-closed.
            release(&c, &e.owner, None).unwrap();
            assert!(!dir.exists());
            assert!(!root(&c).join("state.pending").exists());
            assert!(load(&c, &e.owner).unwrap().is_empty());
            fs::remove_dir_all(c.checkout).unwrap();
        }
    }
    #[test]
    fn journal_recovery_refuses_immutable_changes_live_launchers_and_early_retirement() {
        for variant in [
            "token",
            "pid",
            "live",
            "remove-owned",
            "regress",
            "multiple",
        ] {
            let (c, mut e) = fixture();
            let dir = directory(&e);
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let m = fs::metadata(&dir).unwrap();
            e.directory = Some((m.dev(), m.ino()));
            if variant == "live" {
                e.process = identity::observe(std::process::id() as i32).unwrap();
                e.process.executable = dir.join("publisher");
            }
            if variant == "regress" {
                e.binary = Some(BinaryStage {
                    device: m.dev(),
                    inode: m.ino(),
                    ready: true,
                });
            }
            let before = BTreeMap::from([(e.reservation.clone(), e.clone())]);
            let mut after = before.clone();
            let entry = after.get_mut(&e.reservation).unwrap();
            match variant {
                "token" => entry.token = "f".repeat(32),
                "pid" => entry.process.start_micros += 1,
                "live" => {
                    entry.binary = Some(BinaryStage {
                        device: m.dev(),
                        inode: m.ino(),
                        ready: false,
                    })
                }
                "remove-owned" => {
                    after.clear();
                }
                "regress" => entry.binary.as_mut().unwrap().ready = false,
                "multiple" => {
                    after.clear();
                    let mut other = e.clone();
                    other.reservation = "f".repeat(32);
                    other.process.executable = directory(&other).join("publisher");
                    other.directory = None;
                    after.insert(other.reservation.clone(), other);
                }
                _ => unreachable!(),
            }
            save(&c, &before).unwrap();
            pending(&c, &after);
            let original = fs::read(root(&c).join("state.json")).unwrap();
            let pending_bytes = fs::read(root(&c).join("state.pending")).unwrap();
            assert!(release(&c, &e.owner, None).is_err());
            assert_eq!(fs::read(root(&c).join("state.json")).unwrap(), original);
            assert_eq!(
                fs::read(root(&c).join("state.pending")).unwrap(),
                pending_bytes
            );
            assert!(dir.exists());
            fs::remove_dir_all(dir).unwrap();
            fs::remove_dir_all(c.checkout).unwrap();
        }
    }
    #[test]
    fn store_rejects_foreign_owner_rebound_path_and_pending_journal() {
        let (c, e) = fixture();
        let mut entries = BTreeMap::from([(e.reservation.clone(), e.clone())]);
        save(&c, &entries).unwrap();
        assert!(load(&c, &"d".repeat(32)).is_err());
        for duplicate_port in [true, false] {
            let mut second = e.clone();
            second.reservation = "f".repeat(32);
            second.process.executable = directory(&second).join("publisher");
            if duplicate_port {
                second.slot = 1;
            } else {
                second.port += 1;
            }
            entries.insert(second.reservation.clone(), second.clone());
            save(&c, &entries).unwrap();
            assert!(load(&c, &e.owner).is_err());
            entries.remove(&second.reservation);
        }

        entries.get_mut(&e.reservation).unwrap().process.executable = PathBuf::from("/bin/sleep");
        save(&c, &entries).unwrap();
        assert!(load(&c, &e.owner).is_err());
        entries.insert(e.reservation.clone(), e.clone());
        save(&c, &entries).unwrap();
        fs::write(root(&c).join("state.pending"), b"partial").unwrap();
        fs::set_permissions(
            root(&c).join("state.pending"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert!(release(&c, &e.owner, None).is_err());
        assert!(root(&c).join("state.json").exists());
        fs::remove_dir_all(c.checkout).unwrap();
    }

    #[test]
    fn cached_binary_reuses_same_inode_recovers_pending_and_survives_retirement() {
        let (c, mut e) = fixture();
        let payload = b"fixture-cached-host-publisher";
        e.digest = format!("{:x}", crate::Hex(Sha256::digest(payload)));
        let (path1, stage1) = ensure_cached_binary(&c, &e.digest, payload, e.process.uid).unwrap();
        let (path2, stage2) = ensure_cached_binary(&c, &e.digest, payload, e.process.uid).unwrap();
        assert_eq!(path1, path2);
        assert!(stage1 == stage2);
        assert!(stage1.ready);
        let meta = fs::symlink_metadata(&path1).unwrap();
        assert_eq!(meta.mode() & 0o777, 0o500);
        assert_eq!(meta.nlink(), 1);

        e.process.executable = path1.clone();
        e.directory = None;
        e.binary = None;
        let before = BTreeMap::from([(e.reservation.clone(), e.clone())]);
        save(&c, &before).unwrap();

        let dir = directory(&e);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let dir_meta = fs::metadata(&dir).unwrap();
        let mut committed = e.clone();
        committed.directory = Some((dir_meta.dev(), dir_meta.ino()));
        committed.binary = Some(stage1.clone());
        verify_staged_binary(&committed).unwrap();

        let after = BTreeMap::from([(committed.reservation.clone(), committed.clone())]);
        pending(&c, &after);
        assert!(load(&c, &e.owner).is_err());
        release(&c, &e.owner, None).unwrap();
        assert!(!dir.exists());
        assert!(!root(&c).join("state.pending").exists());
        assert!(load(&c, &e.owner).unwrap().is_empty());

        // Shared cached binary survives retirement with the exact same inode.
        let after_meta = fs::symlink_metadata(&path1).unwrap();
        assert_eq!(after_meta.dev(), stage1.device);
        assert_eq!(after_meta.ino(), stage1.inode);
        fs::remove_dir_all(c.checkout).unwrap();
    }

    #[test]
    fn cached_binary_rejects_tampering_mode_and_rogue_dir_publisher() {
        let (c, mut e) = fixture();
        let payload = b"fixture-cached-tamper";
        e.digest = format!("{:x}", crate::Hex(Sha256::digest(payload)));
        let (path, stage) = ensure_cached_binary(&c, &e.digest, payload, e.process.uid).unwrap();
        let dir = directory(&e);
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let dir_meta = fs::metadata(&dir).unwrap();
        e.process.executable = path.clone();
        e.directory = Some((dir_meta.dev(), dir_meta.ino()));
        e.binary = Some(stage);
        verify_staged_binary(&e).unwrap();

        // Writable mode on the cached executable must fail closed.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(ensure_cached_binary(&c, &e.digest, payload, e.process.uid).is_err());
        assert!(verify_staged_binary(&e).is_err());

        // Content mismatch even with 0500 mode must fail closed.
        fs::write(&path, b"tampered-cached-bytes").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(ensure_cached_binary(&c, &e.digest, payload, e.process.uid).is_err());
        assert!(verify_staged_binary(&e).is_err());

        // Restore valid cached file; a rogue per-directory "publisher" must cause cleanup to refuse.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&path, payload).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
        verify_staged_binary(&e).unwrap();
        fs::write(dir.join("publisher"), payload).unwrap();
        let entries = BTreeMap::from([(e.reservation.clone(), e.clone())]);
        save(&c, &entries).unwrap();
        assert!(release(&c, &e.owner, None).is_err());
        assert!(dir.join("publisher").exists());
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(c.checkout).unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod cache_tests {
    use super::*;
    use std::{
        os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixDatagram,
        },
        process::Child,
        sync::atomic::{AtomicU64, Ordering},
        time::Instant,
    };

    static CACHE_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    struct FixtureDir(PathBuf);

    impl Drop for FixtureDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct FixtureAlias(PathBuf);

    impl Drop for FixtureAlias {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    struct FixtureChild(Child);

    impl FixtureChild {
        fn spawn() -> Self {
            Self(Command::new("/bin/sleep").arg("60").spawn().unwrap())
        }
    }

    impl Drop for FixtureChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct LiveLookupFixture {
        candidate: Candidate,
        binary_path: PathBuf,
        binary_payload: Vec<u8>,
        entry: Entry,
        child_executable: PathBuf,
        child: FixtureChild,
        _frontend: UnixDatagram,
        _control: UnixDatagram,
        short_home: FixtureAlias,
        pub_dir: FixtureDir,
        _checkout: FixtureDir,
    }

    impl LiveLookupFixture {
        fn new(binary_size: usize) -> Self {
            let base = crate::private_test_root(&std::env::temp_dir(), "hack-pub-cache");
            Self::new_in_checkout(base, binary_size)
        }

        fn new_in_checkout(base: PathBuf, binary_size: usize) -> Self {
            let checkout = FixtureDir(base);
            let candidate = Candidate::discover(&checkout.0).unwrap();
            let seq = CACHE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            // Nextest starts each test in a separate process. The reservation carries
            // the PID and sequence, and the random owner prefix distinguishes PID reuse.
            let reservation = format!("{:016x}{seq:016x}", std::process::id());
            let mut owner_bytes = [0u8; 16];
            File::open("/dev/urandom")
                .unwrap()
                .read_exact(&mut owner_bytes)
                .unwrap();
            let owner_token = format!("{:x}", crate::Hex(owner_bytes));
            let short_home =
                Path::new(state::SHORT_HOME_PARENT).join(format!("hkl-{}", &owner_token[..12]));
            let smolvm_dir = candidate.state_root.join("run/smolvm");
            let home_dir = smolvm_dir.join("home");
            state::private_directory(&smolvm_dir).unwrap();
            state::private_directory(&home_dir).unwrap();
            symlink(&home_dir, &short_home).unwrap();
            let short_home = FixtureAlias(short_home);
            let owner_json = serde_json::json!({
                "version": 1,
                "checkout": candidate.checkout,
                "token": owner_token,
                "machine": format!("hack-{}", &owner_token[..12]),
                "short_home": short_home.0,
                "created": false,
                "phase": "running",
                "process": null,
                "storage": null,
                "overlay": null,
                "guest_boot_id": null,
                "daemon_pid": null,
                "daemon_start": null,
                "rootfs_digest": null,
            });
            state::write(&smolvm_dir.join("owner.json"), &owner_json).unwrap();
            assert_eq!(
                state::Owner::load_for_hostname_lookup(&candidate)
                    .unwrap()
                    .token,
                owner_token
            );

            let child = FixtureChild::spawn();
            let observed_child = identity::observe(child.0.id() as i32).unwrap();
            let child_executable = observed_child.executable.clone();

            let mut binary_payload = vec![0x5au8; binary_size];
            for (index, byte) in binary_payload.iter_mut().enumerate().take(64) {
                *byte = (index as u8).wrapping_mul(31).wrapping_add(seq as u8);
            }
            let digest = format!("{:x}", crate::Hex(Sha256::digest(&binary_payload)));
            let (binary_path, binary_stage) =
                ensure_cached_binary(&candidate, &digest, &binary_payload, observed_child.uid)
                    .unwrap();

            let mut process = observed_child;
            process.executable = binary_path.clone();
            let mut entry = Entry {
                owner: owner_token.clone(),
                run: "b".repeat(32),
                reservation: reservation.clone(),
                slot: 0,
                port: 0,
                unix: true,
                hostnames: vec!["api.demo.hack".into()],
                token: "c".repeat(32),
                process,
                digest,
                directory: None,
                binary: Some(binary_stage),
                reaped: None,
            };

            let pub_dir = directory(&entry);
            fs::DirBuilder::new().mode(0o700).create(&pub_dir).unwrap();
            // Arm cleanup only after exclusive creation succeeds.
            let pub_dir = FixtureDir(pub_dir);
            let dir_meta = fs::symlink_metadata(&pub_dir.0).unwrap();
            entry.directory = Some((dir_meta.dev(), dir_meta.ino()));

            let frontend_path = pub_dir.0.join("frontend");
            let frontend = UnixDatagram::bind(&frontend_path).unwrap();
            fs::set_permissions(&frontend_path, fs::Permissions::from_mode(0o700)).unwrap();
            let frontend_meta = fs::symlink_metadata(&frontend_path).unwrap();
            let frontend_receipt = pub_dir.0.join("frontend.identity");
            fs::write(
                &frontend_receipt,
                format!(
                    "HKPF1 {} {} {} {}\n",
                    entry.process.pid,
                    frontend_meta.dev(),
                    frontend_meta.ino(),
                    entry.reservation
                ),
            )
            .unwrap();
            fs::set_permissions(&frontend_receipt, fs::Permissions::from_mode(0o600)).unwrap();

            let control_path = pub_dir.0.join("control");
            let control = UnixDatagram::bind(&control_path).unwrap();
            fs::set_permissions(&control_path, fs::Permissions::from_mode(0o700)).unwrap();
            let control_meta = fs::symlink_metadata(&control_path).unwrap();
            let control_receipt = pub_dir.0.join("control.identity");
            fs::write(
                &control_receipt,
                format!(
                    "HKPC1 {} {} {} {}\n",
                    entry.process.pid,
                    control_meta.dev(),
                    control_meta.ino(),
                    entry.token
                ),
            )
            .unwrap();
            fs::set_permissions(&control_receipt, fs::Permissions::from_mode(0o600)).unwrap();

            let entries = BTreeMap::from([(entry.reservation.clone(), entry.clone())]);
            save(&candidate, &entries).unwrap();

            Self {
                candidate,
                short_home,
                pub_dir,
                binary_path,
                binary_payload,
                entry,
                child,
                child_executable,
                _frontend: frontend,
                _control: control,
                _checkout: checkout,
            }
        }

        /// Real Darwin libproc check (`proc_pidinfo` + `proc_pidpath`) against the
        /// fixture's real child executable (`/bin/sleep`).
        fn verify_live_child(&self, e: &Entry) -> Result<(), CandidateError> {
            let observed = identity::observe(e.process.pid)?;
            let mut expected = e.process.clone();
            expected.executable = self.child_executable.clone();
            // SAFETY: geteuid has no preconditions.
            identity::verify(&expected, &observed, &self.child_executable, unsafe {
                libc::geteuid()
            })
        }

        fn lookup(
            &self,
            hostname: &str,
            cache: &mut PublicationLookupCache,
        ) -> Result<serde_json::Value, CandidateError> {
            lookup_hostname_cached_with(&self.candidate, hostname, cache, |e| {
                self.verify_live_child(e)
            })
        }

        /// Mirrors the pre-cache uncached lookup path (2x owner.json, 2x state.json,
        /// full binary SHA-256, 2x receipt reads, 3x libproc observe).
        fn legacy_uncached_lookup(
            &self,
            hostname: &str,
        ) -> Result<serde_json::Value, CandidateError> {
            let name = normalize_hostname(hostname)?;
            let owner = state::Owner::load_for_hostname_lookup(&self.candidate)?.token;
            let entries = load_registry(&self.candidate, &owner, RegistryRead::Committed)?;
            let entry = entries
                .into_values()
                .find(|e| e.hostnames.iter().any(|h| h == &name))
                .ok_or_else(error)?;
            self.verify_live_child(&entry)?;
            verify_staged_binary(&entry)?;
            if entry.unix {
                check_socket(&entry, "frontend", "HKPF1", &entry.reservation, false)?;
            }
            check_socket(&entry, "control", "HKPC1", &entry.token, false)?;
            self.verify_live_child(&entry)?;
            let after_owner = state::Owner::load_for_hostname_lookup(&self.candidate)?.token;
            let after = load_registry(&self.candidate, &after_owner, RegistryRead::Committed)?;
            verify_claim_snapshot(&entry, &after, &after_owner)?;
            self.verify_live_child(&entry)?;
            Ok(serde_json::json!({
                "hostname": name,
                "run": entry.run,
                "reservation": entry.reservation,
                "endpoint": directory(&entry).join("frontend"),
                "state": "publication-observed",
                "scope": "point-in-time-host-publication"
            }))
        }
    }

    #[test]
    fn repeated_lookups_hit_cache_and_return_identical_route_results() {
        let fixture = LiveLookupFixture::new(64 * 1024);
        let expected = fixture.legacy_uncached_lookup("API.Demo.Hack.").unwrap();
        let mut cache = PublicationLookupCache::new();
        cache.advance_clock_past_racy_window();

        // First lookup populates cache with exactly one read of each settled file.
        let first = fixture.lookup("api.demo.hack", &mut cache).unwrap();
        assert_eq!(first, expected);
        assert_eq!(cache.owner_misses, 1);
        assert_eq!(cache.owner_hits, 0);
        assert_eq!(cache.registry_misses, 1);
        assert_eq!(cache.registry_hits, 0);
        assert_eq!(cache.binary_hash_misses, 1);
        assert_eq!(cache.binary_hash_hits, 0);
        assert_eq!(cache.receipt_misses, 2);
        assert_eq!(cache.receipt_hits, 0);

        // Subsequent lookups hit every cache layer and return identical JSON.
        for iteration in 1..=10u64 {
            let found = fixture.lookup("API.DEMO.HACK.", &mut cache).unwrap();
            assert_eq!(found, expected);
            assert_eq!(cache.owner_misses, 1);
            assert_eq!(cache.owner_hits, iteration);
            assert_eq!(cache.registry_misses, 1);
            assert_eq!(cache.registry_hits, iteration);
            assert_eq!(cache.binary_hash_misses, 1);
            assert_eq!(cache.binary_hash_hits, iteration);
            assert_eq!(cache.receipt_misses, 2);
            assert_eq!(cache.receipt_hits, iteration * 2);
        }
    }

    #[test]
    fn warm_authority_lookup_refuses_aliased_ancestor_with_live_publisher_and_socket() {
        let outer = FixtureDir(crate::private_test_root(
            &std::env::temp_dir(),
            "hack-pub-live-ancestor",
        ));
        let inner = outer.0.join("inner");
        let checkout = inner.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        let fixture = LiveLookupFixture::new_in_checkout(checkout, 16 * 1024);
        let mut cache = PublicationLookupCache::new();
        cache.advance_clock_past_racy_window();

        // Warm all cache layers while publisher and sockets are live.
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        assert_eq!(cache.owner_hits, 1);
        assert_eq!(cache.registry_hits, 1);
        assert_eq!(cache.binary_hash_hits, 1);
        assert_eq!(cache.receipt_hits, 2);

        // Rename an ancestor above state_root and replace it with a symlink while
        // the publisher process and Unix sockets remain alive and untouched.
        let moved = outer.0.join("moved");
        fs::rename(&inner, &moved).unwrap();
        symlink(&moved, &inner).unwrap();
        let err = fixture.lookup("api.demo.hack", &mut cache).unwrap_err();
        assert_eq!(err.code, "aliased_state");

        // Restore real path before fixture drop cleans up sockets/checkout.
        fs::remove_file(&inner).unwrap();
        fs::rename(&moved, &inner).unwrap();
        drop(fixture);
    }

    #[test]
    fn staged_binary_modification_or_replacement_invalidates_cache_and_fails_closed() {
        let fixture = LiveLookupFixture::new(64 * 1024);
        let mut cache = PublicationLookupCache::new();
        cache.advance_clock_past_racy_window();

        // Warm the cache.
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        assert_eq!(cache.binary_hash_hits, 1);

        // 1. In-place modification (same inode, same length, restored mtime) still
        // updates ctime, invalidates cache, and fails closed.
        let original_mtime = fs::symlink_metadata(&fixture.binary_path)
            .unwrap()
            .modified()
            .unwrap();
        let mut tampered = fixture.binary_payload.clone();
        tampered[0] ^= 0xff;
        assert_eq!(tampered.len(), fixture.binary_payload.len());
        fs::set_permissions(&fixture.binary_path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&fixture.binary_path, &tampered).unwrap();
        fs::File::options()
            .write(true)
            .open(&fixture.binary_path)
            .unwrap()
            .set_modified(original_mtime)
            .unwrap();
        fs::set_permissions(&fixture.binary_path, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(fixture.lookup("api.demo.hack", &mut cache).is_err());
        assert_eq!(cache.binary_hash_hits, 1);
        assert_eq!(cache.binary_hash_misses, 2);

        // Restore valid bytes -> succeeds and re-caches once settled past racy window.
        fs::set_permissions(&fixture.binary_path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&fixture.binary_path, &fixture.binary_payload).unwrap();
        fs::set_permissions(&fixture.binary_path, fs::Permissions::from_mode(0o500)).unwrap();
        cache.advance_clock_past_racy_window();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        assert_eq!(cache.binary_hash_hits, 2);

        // 2. Permission weakening must immediately fail closed.
        fs::set_permissions(&fixture.binary_path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(fixture.lookup("api.demo.hack", &mut cache).is_err());
        fs::set_permissions(&fixture.binary_path, fs::Permissions::from_mode(0o500)).unwrap();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();

        // 3. Replacing with a fresh inode (even containing identical valid bytes) must fail closed.
        let replacement = fixture.binary_path.with_extension("replacement");
        fs::write(&replacement, &fixture.binary_payload).unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o500)).unwrap();
        fs::rename(&replacement, &fixture.binary_path).unwrap();
        assert!(fixture.lookup("api.demo.hack", &mut cache).is_err());
    }

    #[test]
    fn state_json_and_owner_json_updates_invalidate_cache_immediately() {
        let mut fixture = LiveLookupFixture::new(16 * 1024);
        let mut cache = PublicationLookupCache::new();
        cache.advance_clock_past_racy_window();

        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        assert_eq!(cache.registry_hits, 1);
        assert_eq!(cache.owner_hits, 1);

        // Updating state.json to add a second hostname is visible immediately.
        fixture.entry.hostnames = vec!["api.demo.hack".into(), "web.demo.hack".into()];
        let updated = BTreeMap::from([(fixture.entry.reservation.clone(), fixture.entry.clone())]);
        save(&fixture.candidate, &updated).unwrap();
        let web = fixture.lookup("web.demo.hack", &mut cache).unwrap();
        assert_eq!(web["hostname"], "web.demo.hack");
        assert_eq!(cache.registry_misses, 2);

        // Removing the route from state.json immediately fails closed.
        save(&fixture.candidate, &BTreeMap::new()).unwrap();
        assert!(fixture.lookup("api.demo.hack", &mut cache).is_err());
        assert!(fixture.lookup("web.demo.hack", &mut cache).is_err());

        // Restore state.json -> lookup succeeds again.
        save(&fixture.candidate, &updated).unwrap();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();

        // Changing owner.json token immediately invalidates owner cache and fails closed.
        let other_token = "f".repeat(32);
        let smolvm_dir = fixture.candidate.state_root.join("run/smolvm");
        let changed_owner = serde_json::json!({
            "version": 1,
            "checkout": fixture.candidate.checkout,
            "token": other_token,
            "machine": format!("hack-{}", &other_token[..12]),
            "short_home": fixture.short_home.0,
            "created": false,
            "phase": "running",
            "process": null,
            "storage": null,
            "overlay": null,
            "guest_boot_id": null,
            "daemon_pid": null,
            "daemon_start": null,
            "rootfs_digest": null,
        });
        state::write(&smolvm_dir.join("owner.json"), &changed_owner).unwrap();
        let owner_misses_before = cache.owner_misses;
        assert!(fixture.lookup("api.demo.hack", &mut cache).is_err());
        assert_eq!(cache.owner_misses, owner_misses_before + 1);
    }

    #[test]
    fn dead_zombie_reused_pid_and_replaced_socket_fail_closed_even_when_cached() {
        let mut fixture = LiveLookupFixture::new(16 * 1024);
        let mut cache = PublicationLookupCache::new();
        cache.advance_clock_past_racy_window();

        // Warm the cache.
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        assert_eq!(cache.binary_hash_hits, 1);

        // 1. Replacing the frontend socket while cache is warm must fail closed immediately.
        let frontend_path = fixture.pub_dir.0.join("frontend");
        fs::remove_file(&frontend_path).unwrap();
        let replacement_sock = UnixDatagram::bind(&frontend_path).unwrap();
        fs::set_permissions(&frontend_path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(fixture.lookup("api.demo.hack", &mut cache).is_err());
        drop(replacement_sock);
        fs::remove_file(&frontend_path).unwrap();

        // Restore matching frontend receipt for the new socket inode so we can test PID failure.
        let restored = UnixDatagram::bind(&frontend_path).unwrap();
        fs::set_permissions(&frontend_path, fs::Permissions::from_mode(0o700)).unwrap();
        let fm = fs::symlink_metadata(&frontend_path).unwrap();
        fs::write(
            fixture.pub_dir.0.join("frontend.identity"),
            format!(
                "HKPF1 {} {} {} {}\n",
                fixture.entry.process.pid,
                fm.dev(),
                fm.ino(),
                fixture.entry.reservation
            ),
        )
        .unwrap();
        fs::set_permissions(
            fixture.pub_dir.0.join("frontend.identity"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        fixture._frontend = restored;
        fixture.lookup("api.demo.hack", &mut cache).unwrap();

        // 2. Kill the publisher child without reaping (zombie) -> must fail closed immediately.
        // SAFETY: signalling our own test child process.
        assert_eq!(
            unsafe { libc::kill(fixture.entry.process.pid, libc::SIGKILL) },
            0
        );
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while fixture.lookup("api.demo.hack", &mut cache).is_ok() {
            assert!(
                Instant::now() < deadline,
                "zombie publisher was not rejected"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // 3. Reap the dead child -> still fails closed.
        let _ = fixture.child.0.wait();
        assert!(fixture.lookup("api.demo.hack", &mut cache).is_err());

        // 4. Simulate PID reuse: a new live child with the old recorded start_micros fails closed.
        let reused_child = FixtureChild::spawn();
        let reused_pid = reused_child.0.id() as i32;
        fixture.entry.process.pid = reused_pid;
        fixture.entry.process.start_micros =
            fixture.entry.process.start_micros.saturating_sub(1).max(1);
        for (name, kind, token) in [
            ("frontend", "HKPF1", fixture.entry.reservation.as_str()),
            ("control", "HKPC1", fixture.entry.token.as_str()),
        ] {
            let sm = fs::symlink_metadata(fixture.pub_dir.0.join(name)).unwrap();
            let rp = fixture.pub_dir.0.join(format!("{name}.identity"));
            fs::write(
                &rp,
                format!("{kind} {reused_pid} {} {} {token}\n", sm.dev(), sm.ino()),
            )
            .unwrap();
            fs::set_permissions(&rp, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let entries = BTreeMap::from([(fixture.entry.reservation.clone(), fixture.entry.clone())]);
        save(&fixture.candidate, &entries).unwrap();
        let err = fixture.lookup("api.demo.hack", &mut cache).unwrap_err();
        assert_eq!(err.code, "process_identity_mismatch");
    }

    #[test]
    fn cached_lookup_microbenchmark_500_iterations() {
        const ITERATIONS: usize = 500;
        // 480 KiB staged binary matching real stream-relay-host size (~512 KiB max).
        let fixture = LiveLookupFixture::new(480 * 1024);

        // Uncached baseline (legacy path: 2x owner.json, 2x state.json, 480 KiB SHA-256, 3x libproc).
        let uncached_start = Instant::now();
        for _ in 0..ITERATIONS {
            let v = fixture.legacy_uncached_lookup("api.demo.hack").unwrap();
            assert_eq!(v["hostname"], "api.demo.hack");
        }
        let uncached_elapsed = uncached_start.elapsed();

        // Cached path (1 warm-up + 500 cached lookups reusing PublicationLookupCache).
        let mut cache = PublicationLookupCache::new();
        cache.advance_clock_past_racy_window();
        fixture.lookup("api.demo.hack", &mut cache).unwrap();
        let cached_start = Instant::now();
        for _ in 0..ITERATIONS {
            let v = fixture.lookup("api.demo.hack", &mut cache).unwrap();
            assert_eq!(v["hostname"], "api.demo.hack");
        }
        let cached_elapsed = cached_start.elapsed();

        let uncached_us = uncached_elapsed.as_secs_f64() * 1_000_000.0 / ITERATIONS as f64;
        let cached_us = cached_elapsed.as_secs_f64() * 1_000_000.0 / ITERATIONS as f64;
        let speedup = uncached_elapsed.as_secs_f64() / cached_elapsed.as_secs_f64().max(1e-9);
        eprintln!(
            "publication lookup microbenchmark ({ITERATIONS} iters, 480 KiB binary): \
             uncached={uncached_elapsed:?} ({uncached_us:.1} us/req), \
             cached={cached_elapsed:?} ({cached_us:.1} us/req), \
             speedup={speedup:.1}x"
        );
        assert_eq!(cache.binary_hash_misses, 1);
        assert_eq!(cache.binary_hash_hits, ITERATIONS as u64);
        assert_eq!(cache.owner_misses, 1);
        assert_eq!(cache.owner_hits, ITERATIONS as u64);
        assert_eq!(cache.registry_misses, 1);
        assert_eq!(cache.registry_hits, ITERATIONS as u64);
        assert!(
            speedup >= 3.0,
            "expected >= 3x speedup, got {speedup:.2}x (uncached={uncached_elapsed:?}, cached={cached_elapsed:?})"
        );
    }
}
