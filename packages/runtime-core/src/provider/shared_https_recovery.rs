//! Explicit no-signal archival of one dead, prior-boot shared HTTPS owner.
//! The endpoint v1 record has no PID/birth; complete executable absence and a
//! refused exact socket are quiescence observations, never process adoption.
use super::{graph::HttpsArchiveGuard, https_recovery, identity, state};
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
};

const HEX32: usize = 32;
const MAX_FILE: u64 = 16_384;
/// The most leases one dead owner's archive accepts (HACK-2813). Each routed
/// instance holds one; a home with more is refused rather than read unbounded.
const MAX_LEASES: usize = 64;
fn refused() -> CandidateError {
    CandidateError::new(
        "shared_https_previous_boot_recovery",
        "Exact previous-boot shared HTTPS ownership or quiescence is unproven; retained evidence was preserved.",
    )
}
fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", crate::Hex(Sha256::digest(bytes)))
}
fn absent(path: &Path) -> Result<bool, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(_) => Err(refused()),
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inode {
    dev: u64,
    ino: u64,
}
fn inode(m: &fs::Metadata) -> Inode {
    Inode {
        dev: m.dev(),
        ino: m.ino(),
    }
}
fn dir(path: &Path) -> Result<Inode, CandidateError> {
    let m = fs::symlink_metadata(path).map_err(|_| refused())?;
    if !m.is_dir()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o777 != 0o700
        || fs::canonicalize(path).map_err(|_| refused())? != path
    {
        return Err(refused());
    }
    Ok(inode(&m))
}
fn exact_entries(path: &Path, expected: &[&str]) -> Result<(), CandidateError> {
    let mut got = fs::read_dir(path)
        .map_err(|_| refused())?
        .map(|e| {
            e.map_err(|_| refused())
                .and_then(|e| e.file_name().into_string().map_err(|_| refused()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    got.sort();
    let mut want = expected.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    want.sort();
    if got != want {
        return Err(refused());
    }
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePin {
    inode: Inode,
    sha256: String,
}
fn read_file(path: &Path, limit: u64, private: bool) -> Result<(Vec<u8>, FilePin), CandidateError> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| refused())?;
    let before = file.metadata().map_err(|_| refused())?;
    if !before.is_file()
        || before.nlink() != 1
        || before.uid() != unsafe { libc::geteuid() }
        || (private && before.mode() & 0o777 != 0o600)
        || (!private && before.mode() & 0o022 != 0)
        || before.len() == 0
        || before.len() > limit
    {
        return Err(refused());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| refused())?;
    let after = file.metadata().map_err(|_| refused())?;
    if bytes.len() as u64 != before.len()
        || inode(&before) != inode(&after)
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
        || fs::canonicalize(path).map_err(|_| refused())? != path
    {
        return Err(refused());
    }
    Ok((
        bytes.clone(),
        FilePin {
            inode: inode(&before),
            sha256: digest(&bytes),
        },
    ))
}
fn pinned_file(path: &Path, expected: &FilePin, private: bool) -> Result<Vec<u8>, CandidateError> {
    let (bytes, actual) = read_file(path, MAX_FILE, private)?;
    if actual != *expected {
        return Err(refused());
    }
    Ok(bytes)
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Runtime {
    binary: PathBuf,
    home: PathBuf,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binary {
    binary: PathBuf,
    sha256: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Pool {
    owner: String,
    boot_id: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Binding {
    runtime: Runtime,
    frontend: Binary,
    runtime_sha256: String,
    pool: Pool,
    caddy_binary: PathBuf,
    caddy_sha256: String,
    https_port: u16,
    certificate_name_limit: u16,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Configuration {
    version: u8,
    owner_generation: String,
    binding: Binding,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Lease {
    version: u8,
    owner_generation: String,
    lease_id: String,
    owner: String,
    run: String,
    attempt: String,
    namespace: String,
    plan_id: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Endpoint {
    version: u8,
    owner_generation: String,
    socket: PathBuf,
    dev: u64,
    ino: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    run: String,
    owner_generation: String,
    lease_id: String,
    old_boot: String,
    current_boot: String,
    recovery_process: identity::ProcessIdentity,
    admission: Inode,
    admission_lock: Inode,
    root: Inode,
    leases: Inode,
    configuration: FilePin,
    endpoint: FilePin,
    lease: FilePin,
    socket: SocketEvidence,
    ca: FilePin,
    /// HACK-2813: the other instances' leases of the same dead owner, by lease
    /// id. The archive moves the whole owner, so each is pinned here; each of
    /// those instances later proves its own run and records its own release
    /// (`member`). Absent (and not written) for a single-lease owner, so a
    /// journal of an earlier release reads and re-serializes unchanged.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    other_leases: BTreeMap<String, FilePin>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
enum SocketEvidence {
    Present {
        path: PathBuf,
        parent: Inode,
        socket: Inode,
    },
    Absent {
        path: PathBuf,
    },
}
impl SocketEvidence {
    fn path(&self) -> &Path {
        match self {
            Self::Present { path, .. } | Self::Absent { path } => path,
        }
    }
}
struct Paths {
    storage: PathBuf,
    source: PathBuf,
    archive: PathBuf,
    intent: PathBuf,
    complete: PathBuf,
    member: PathBuf,
    admission: PathBuf,
}
impl Paths {
    fn new(home: &Path, generation: &str, lease_id: &str) -> Self {
        let storage = home.join("native-https");
        let stem = format!("{generation}-{lease_id}");
        Self {
            source: storage.join("shared-owner"),
            archive: storage.join(format!("archived-previous-boot-shared-owner-{stem}")),
            intent: storage.join(format!("previous-boot-shared-owner-{stem}.intent.json")),
            complete: storage.join(format!("previous-boot-shared-owner-{stem}.complete.json")),
            member: storage.join(format!("previous-boot-shared-owner-{stem}.member.json")),
            admission: storage.join("shared-owner-admission.lock"),
            storage,
        }
    }
}
fn selected<'a>(
    source: &'a Path,
    archive: &'a Path,
    expected: Inode,
    directory: bool,
) -> Result<&'a Path, CandidateError> {
    let path = match (absent(source)?, absent(archive)?) {
        (false, true) => source,
        (true, false) => archive,
        _ => return Err(refused()),
    };
    let m = fs::symlink_metadata(path).map_err(|_| refused())?;
    if inode(&m) != expected
        || m.uid() != unsafe { libc::geteuid() }
        || if directory {
            !m.is_dir() || m.mode() & 0o777 != 0o700
        } else {
            !m.file_type().is_socket() || m.mode() & 0o777 != 0o600
        }
    {
        return Err(refused());
    }
    Ok(path)
}
fn socket_archive(path: &Path, journal: &Journal) -> Result<PathBuf, CandidateError> {
    if path.file_name().and_then(|n| n.to_str()) != Some("control.sock") {
        return Err(refused());
    }
    let archived = path.with_file_name(format!("s{}", &journal.lease_id[..8]));
    if archived.as_os_str().len() >= 100 {
        return Err(refused());
    }
    Ok(archived)
}
fn socket_dead(path: &Path) -> Result<(), CandidateError> {
    match UnixStream::connect(path) {
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => Ok(()),
        _ => Err(refused()),
    }
}
fn socket_parent(path: &Path) -> Result<&Path, CandidateError> {
    let parent = path.parent().ok_or_else(refused)?;
    if path.file_name().and_then(|s| s.to_str()) != Some("control.sock")
        || path.as_os_str().len() >= 100
        || parent.parent() != Some(Path::new("/private/tmp"))
        || parent
            .file_name()
            .and_then(|s| s.to_str())
            .is_none_or(|s| !s.starts_with("hk-https-leases-"))
    {
        return Err(refused());
    }
    Ok(parent)
}
fn sync_dir(path: &Path, expected: Inode) -> Result<(), CandidateError> {
    if dir(path)? != expected {
        return Err(refused());
    }
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| refused())
}
#[cfg(target_os = "macos")]
fn rename_exclusive(from: &Path, to: &Path) -> Result<(), CandidateError> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes()).map_err(|_| refused())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes()).map_err(|_| refused())?;
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(refused());
    }
    Ok(())
}
fn write_new(path: &Path, value: &impl Serialize, parent: Inode) -> Result<(), CandidateError> {
    let bytes = serde_json::to_vec(value).map_err(|_| refused())?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| refused())?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| refused())?;
    sync_dir(path.parent().ok_or_else(refused)?, parent)
}
fn lease_id(config: &Configuration, lease: &Lease) -> Result<String, CandidateError> {
    let parts = serde_json::json!([
        "native-https-lease-v1",
        config.owner_generation,
        config.binding.pool.owner,
        lease.run,
        lease.attempt,
        lease.namespace,
        lease.plan_id,
    ]);
    let bytes = serde_json::to_vec(&parts).map_err(|_| refused())?;
    Ok(digest(&bytes)[..32].into())
}
fn validate_config(
    config: &Configuration,
    lease: &Lease,
    endpoint: &Endpoint,
    home: &Path,
    generation: &str,
    expected_lease: &str,
) -> Result<(), CandidateError> {
    if config.version != 1
        || lease.version != 1
        || endpoint.version != 1
        || config.owner_generation != generation
        || lease.owner_generation != generation
        || endpoint.owner_generation != generation
        || lease.lease_id != expected_lease
        || lease_id(config, lease)? != expected_lease
        || config.binding.runtime.home != home
        || config.binding.pool.owner != lease.owner
        || config.binding.https_port == 0
        || !(1..=4096).contains(&config.binding.certificate_name_limit)
        || !hex(&lease.run, HEX32)
        || !hex(&lease.attempt, HEX32)
        || !hex(&lease.owner, HEX32)
        || !hex(&lease.namespace, 64)
        || !hex(&lease.plan_id, 64)
        || !hex(&config.binding.runtime_sha256, 64)
        || !hex(&config.binding.frontend.sha256, 64)
        || !hex(&config.binding.caddy_sha256, 64)
        || [
            &config.binding.runtime.binary,
            &config.binding.frontend.binary,
            &config.binding.caddy_binary,
        ]
        .iter()
        .any(|p| !p.is_absolute())
    {
        return Err(refused());
    }
    Ok(())
}
/// The lease file names a dead owner's `leases` directory must hold exactly: the
/// requesting lease and every pinned other lease.
fn lease_names(lease_id: &str, others: &BTreeMap<String, FilePin>) -> Vec<String> {
    std::iter::once(lease_id)
        .chain(others.keys().map(String::as_str))
        .map(|id| format!("{id}.json"))
        .collect()
}
/// Another instance's lease of the same dead owner (HACK-2813): it must belong
/// to this owner generation and pool owner, and its id must be the one its own
/// fields derive. Its run is proven only when that instance recovers.
fn validate_other(config: &Configuration, id: &str, lease: &Lease) -> Result<(), CandidateError> {
    if lease.version != 1
        || lease.lease_id != id
        || lease.owner_generation != config.owner_generation
        || lease.owner != config.binding.pool.owner
        || lease_id(config, lease)? != id
        || !hex(&lease.run, HEX32)
        || !hex(&lease.attempt, HEX32)
        || !hex(&lease.owner, HEX32)
        || !hex(&lease.namespace, 64)
        || !hex(&lease.plan_id, 64)
    {
        return Err(refused());
    }
    Ok(())
}
/// Every lease other than `lease_id` in a dead owner's `leases` directory, read
/// and validated once, before the archive's intent is written.
fn read_other_leases(
    leases_path: &Path,
    lease_id: &str,
    config: &Configuration,
) -> Result<BTreeMap<String, FilePin>, CandidateError> {
    let mut others = BTreeMap::new();
    let mut requester = false;
    for entry in fs::read_dir(leases_path).map_err(|_| refused())? {
        let name = entry
            .map_err(|_| refused())?
            .file_name()
            .into_string()
            .map_err(|_| refused())?;
        let id = name.strip_suffix(".json").ok_or_else(refused)?;
        if !hex(id, HEX32) {
            return Err(refused());
        }
        if id == lease_id {
            requester = true;
            continue;
        }
        if others.len() + 1 >= MAX_LEASES {
            return Err(refused());
        }
        let (bytes, pin) = read_file(&leases_path.join(&name), MAX_FILE, true)?;
        let lease: Lease = serde_json::from_slice(&bytes).map_err(|_| refused())?;
        validate_other(config, id, &lease)?;
        others.insert(id.to_owned(), pin);
    }
    if !requester {
        return Err(refused());
    }
    Ok(others)
}
/// The pinned other leases, unchanged in the selected owner directory.
fn verify_other_leases(
    leases_path: &Path,
    config: &Configuration,
    others: &BTreeMap<String, FilePin>,
) -> Result<(), CandidateError> {
    for (id, pin) in others {
        let lease: Lease = serde_json::from_slice(&pinned_file(
            &leases_path.join(format!("{id}.json")),
            pin,
            true,
        )?)
        .map_err(|_| refused())?;
        validate_other(config, id, &lease)?;
    }
    Ok(())
}
fn selected_evidence(
    paths: &Paths,
    journal: &Journal,
) -> Result<(Configuration, Lease, Endpoint, Option<PathBuf>), CandidateError> {
    let root = selected(&paths.source, &paths.archive, journal.root, true)?;
    exact_entries(root, &["configuration.json", "endpoint.json", "leases"])?;
    if dir(&root.join("leases"))? != journal.leases {
        return Err(refused());
    }
    let names = lease_names(&journal.lease_id, &journal.other_leases);
    exact_entries(
        &root.join("leases"),
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let config: Configuration = serde_json::from_slice(&pinned_file(
        &root.join("configuration.json"),
        &journal.configuration,
        true,
    )?)
    .map_err(|_| refused())?;
    verify_other_leases(&root.join("leases"), &config, &journal.other_leases)?;
    let lease: Lease = serde_json::from_slice(&pinned_file(
        &root
            .join("leases")
            .join(format!("{}.json", journal.lease_id)),
        &journal.lease,
        true,
    )?)
    .map_err(|_| refused())?;
    let endpoint: Endpoint = serde_json::from_slice(&pinned_file(
        &root.join("endpoint.json"),
        &journal.endpoint,
        true,
    )?)
    .map_err(|_| refused())?;
    validate_config(
        &config,
        &lease,
        &endpoint,
        &config.binding.runtime.home,
        &journal.owner_generation,
        &journal.lease_id,
    )?;
    if endpoint.socket != journal.socket.path() {
        return Err(refused());
    }
    socket_parent(&endpoint.socket)?;
    let socket_parent = endpoint.socket.parent().ok_or_else(refused)?;
    let selected_socket = match &journal.socket {
        SocketEvidence::Present { parent, socket, .. } => {
            if endpoint.dev != socket.dev
                || endpoint.ino != socket.ino
                || dir(socket_parent)? != *parent
            {
                return Err(refused());
            }
            let retired_socket = socket_archive(&endpoint.socket, journal)?;
            let selected = selected(&endpoint.socket, &retired_socket, *socket, false)?;
            exact_entries(
                socket_parent,
                &[selected
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(refused)?],
            )?;
            Some(selected.to_path_buf())
        }
        SocketEvidence::Absent { .. } => {
            if !absent(socket_parent)? || !absent(&endpoint.socket)? {
                return Err(refused());
            }
            None
        }
    };
    let ca = paths
        .storage
        .join("data/caddy/pki/authorities/local/root.crt");
    pinned_file(&ca, &journal.ca, false)?;
    Ok((config, lease, endpoint, selected_socket))
}
/// The frontend argument that runs the shared owner; the same value as
/// `NATIVE_HTTPS_OWNER_ARGUMENT` in `src/backends/native-https-owner-protocol.ts`.
const OWNER_ARGUMENT: &str = "--internal-native-https-owner";
/// How long an archive waits for an owner that is retiring itself (it checks its pool
/// boot every few seconds; `native-https-owner-server.ts`) before refusing.
const OWNER_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Whether the shared owner of `home` still runs: the frontend executable invoked with
/// exactly the owner argument and this home's configuration path (how
/// `spawnNativeHttpsOwner` starts it). The path is the original one even after the
/// owner directory is archived, because a live owner keeps the argument it started with.
fn owner_running(config: &Configuration, home: &Path) -> Result<bool, CandidateError> {
    let configuration = home.join("native-https/shared-owner/configuration.json");
    identity::invocation_running(
        &config.binding.frontend.binary,
        &[OWNER_ARGUMENT.as_ref(), configuration.as_os_str()],
    )
}

/// Quiescence of the recorded owner, proven without signaling anything:
/// - no process runs this home's exact owner invocation;
/// - the pinned Caddy executable runs nowhere (Caddy runs only under an owner);
/// - the recorded control socket, if it still exists, refuses connections.
///
/// The caller separately proves the HTTPS port has no listener. Processes of the
/// frontend or runtime executable with other arguments are not the owner: the CLI that
/// asks for this archive and this runtime command are such processes, so requiring
/// those executables to be absent could never succeed (HACK-2456, seen on a real VM).
/// An absence proof needs no content hash; it holds after an in-place upgrade too.
///
/// Residual: a legacy CLI that ignores the admission lock could start an owner after
/// this check; current-source starts are excluded by the admission lock held here.
fn prove_quiescence(
    config: &Configuration,
    home: &Path,
    socket: Option<&Path>,
) -> Result<(), CandidateError> {
    if owner_running(config, home)? || identity::executable_running(&config.binding.caddy_binary)? {
        return Err(refused());
    }
    if let Some(socket) = socket {
        socket_dead(socket)?;
    }
    Ok(())
}

/// The recorded control socket's state, read only after the owner has exited. A
/// retiring owner unlinks its socket and removes its directory as it closes
/// (`closeServer`), so evidence read while it still runs would name a socket that
/// is gone a moment later and the archive would refuse once (HACK-2456).
fn capture_socket(
    endpoint: &Endpoint,
    config: &Configuration,
    home: &Path,
) -> Result<SocketEvidence, CandidateError> {
    await_owner_exit(config, home)?;
    let parent = socket_parent(&endpoint.socket)?;
    match (absent(parent)?, absent(&endpoint.socket)?) {
        (true, true) => Ok(SocketEvidence::Absent {
            path: endpoint.socket.clone(),
        }),
        (false, false) => {
            let parent_id = dir(parent)?;
            exact_entries(parent, &["control.sock"])?;
            let socket_m = fs::symlink_metadata(&endpoint.socket).map_err(|_| refused())?;
            if !socket_m.file_type().is_socket()
                || socket_m.mode() & 0o777 != 0o600
                || socket_m.uid() != unsafe { libc::geteuid() }
                || socket_m.dev() != endpoint.dev
                || socket_m.ino() != endpoint.ino
            {
                return Err(refused());
            }
            Ok(SocketEvidence::Present {
                path: endpoint.socket.clone(),
                parent: parent_id,
                socket: inode(&socket_m),
            })
        }
        _ => Err(refused()),
    }
}

/// How long the archive waits for the HTTPS port to become free. A Caddy that just
/// stopped leaves its recent connections in TIME_WAIT (about 30 s on macOS); the
/// port check binds without address reuse, so it fails meanwhile (HACK-2550, seen
/// on a real VM once the earlier start stopped waiting minutes before recovery).
const PORT_FREE_WAIT: std::time::Duration = std::time::Duration::from_secs(35);

/// The HTTPS port claimed as free, retried for a bounded time; a listener that
/// stays refuses as before.
fn port_free_within(port: u16) -> Result<Vec<std::os::fd::OwnedFd>, CandidateError> {
    let deadline = std::time::Instant::now() + PORT_FREE_WAIT;
    loop {
        match https_recovery::port_absent(port) {
            Ok(guards) => return Ok(guards),
            Err(error) if std::time::Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
        }
    }
}

/// Wait, bounded, for an owner that is retiring itself after its pool boot ended. Only
/// a running owner is waited for; every other check refuses at once.
fn await_owner_exit(config: &Configuration, home: &Path) -> Result<(), CandidateError> {
    let deadline = std::time::Instant::now() + OWNER_EXIT_WAIT;
    while owner_running(config, home)? {
        if std::time::Instant::now() >= deadline {
            return Err(refused());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(())
}

pub struct ArchiveSelection<'a> {
    pub run: &'a str,
    pub owner_generation: &'a str,
    pub lease_id: &'a str,
    pub attempt: &'a str,
    pub owner: &'a str,
    pub namespace: &'a str,
    pub plan: &'a str,
}

fn acquire_admission(paths: &Paths) -> Result<(bool, Inode, state::Lock, Inode), CandidateError> {
    let fresh = match fs::DirBuilder::new().mode(0o700).create(&paths.admission) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(_) => return Err(refused()),
    };
    let admission_id = dir(&paths.admission)?;
    // An existing empty admission can belong to a normal ensure. Never create
    // its lock or infer ownership from an older completed archive.
    if !fresh && absent(&paths.intent)? && absent(&paths.complete)? {
        return Err(refused());
    }
    let admission_lock = if fresh {
        state::Lock::acquire(&paths.admission)?
    } else {
        state::Lock::acquire_existing(&paths.admission)?
    };
    let lock_id = fs::symlink_metadata(paths.admission.join("operation.lock"))
        .map(|m| inode(&m))
        .map_err(|_| refused())?;
    Ok((fresh, admission_id, admission_lock, lock_id))
}

fn verify_admission(
    paths: &Paths,
    admission_id: Inode,
    lock_id: Inode,
    lock: &state::Lock,
) -> Result<(), CandidateError> {
    if dir(&paths.admission)? != admission_id || lock.identity()? != (lock_id.dev, lock_id.ino) {
        return Err(refused());
    }
    exact_entries(&paths.admission, &["operation.lock"])?;
    let m = fs::symlink_metadata(paths.admission.join("operation.lock")).map_err(|_| refused())?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o777 != 0o600
        || inode(&m) != lock_id
    {
        return Err(refused());
    }
    Ok(())
}

fn verify_recovery_process(journal: &Journal) -> Result<(), CandidateError> {
    if journal.recovery_process.pid == std::process::id() as i32 {
        if identity::observe(journal.recovery_process.pid)? != journal.recovery_process {
            return Err(refused());
        }
    } else if identity::alive(journal.recovery_process.pid)? {
        return Err(refused());
    }
    Ok(())
}

fn verify_journal_admission(
    journal: &Journal,
    fresh: bool,
    complete: bool,
    admission_id: Inode,
    lock_id: Inode,
) -> Result<(), CandidateError> {
    // An incomplete intent can resume only behind its original retained barrier.
    // A completed exact archive may be replayed behind a newly created barrier.
    if (fresh && !complete)
        || ((!complete || !fresh)
            && (journal.admission != admission_id || journal.admission_lock != lock_id))
    {
        return Err(refused());
    }
    Ok(())
}

/// The completed archive of this generation's dead owner that pinned `lease_id`
/// as another instance's lease, if any (HACK-2813). More than one refuses.
fn member_journal(
    storage: &Path,
    home: &Path,
    generation: &str,
    lease_id: &str,
) -> Result<Option<(Paths, Journal, Vec<u8>)>, CandidateError> {
    let prefix = format!("previous-boot-shared-owner-{generation}-");
    let mut found = None;
    for entry in fs::read_dir(storage).map_err(|_| refused())? {
        let name = entry
            .map_err(|_| refused())?
            .file_name()
            .into_string()
            .map_err(|_| refused())?;
        let Some(owner_lease) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".complete.json"))
        else {
            continue;
        };
        if !hex(owner_lease, HEX32) || owner_lease == lease_id {
            continue;
        }
        let paths = Paths::new(home, generation, owner_lease);
        let (bytes, _) = read_file(&paths.intent, MAX_FILE, true)?;
        let journal: Journal = serde_json::from_slice(&bytes).map_err(|_| refused())?;
        if journal.version != 1
            || journal.owner_generation != generation
            || journal.lease_id != owner_lease
            || !journal.other_leases.contains_key(lease_id)
        {
            continue;
        }
        let (complete, _) = read_file(&paths.complete, MAX_FILE, true)?;
        let value: serde_json::Value = serde_json::from_slice(&complete).map_err(|_| refused())?;
        if value
            != serde_json::json!({"version":1,"intent_sha256":digest(&bytes),"run":journal.run,
            "owner_generation":journal.owner_generation,"lease_id":journal.lease_id,
            "old_boot":journal.old_boot,"current_boot":journal.current_boot})
            || found.is_some()
        {
            return Err(refused());
        }
        found = Some((paths, journal, bytes));
    }
    Ok(found)
}

/// The archived owner directory, unchanged since its archive: the exact files
/// and pins its journal recorded.
fn archived_evidence(paths: &Paths, journal: &Journal) -> Result<Configuration, CandidateError> {
    if dir(&paths.archive)? != journal.root {
        return Err(refused());
    }
    exact_entries(
        &paths.archive,
        &["configuration.json", "endpoint.json", "leases"],
    )?;
    let leases = paths.archive.join("leases");
    if dir(&leases)? != journal.leases {
        return Err(refused());
    }
    let names = lease_names(&journal.lease_id, &journal.other_leases);
    exact_entries(
        &leases,
        &names.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    let config: Configuration = serde_json::from_slice(&pinned_file(
        &paths.archive.join("configuration.json"),
        &journal.configuration,
        true,
    )?)
    .map_err(|_| refused())?;
    pinned_file(
        &paths.archive.join("endpoint.json"),
        &journal.endpoint,
        true,
    )?;
    pinned_file(
        &leases.join(format!("{}.json", journal.lease_id)),
        &journal.lease,
        true,
    )?;
    verify_other_leases(&leases, &config, &journal.other_leases)?;
    Ok(config)
}

/// HACK-2813: an instance whose lease was archived with another instance's dead
/// owner. Once that archive completed (its owner was proven quiescent then; a
/// dead process does not return), this instance proves only its own recovered
/// earlier-boot run and records its release (`member`). Nothing shared changes
/// and no process is signaled, so it needs neither the admission barrier nor an
/// absent new owner: another instance may already have started beside it.
fn archive_member(
    candidate: &Candidate,
    home: &Path,
    selection: &ArchiveSelection<'_>,
) -> Result<Option<serde_json::Value>, CandidateError> {
    let storage = home.join("native-https");
    let storage_id = dir(&storage)?;
    let Some((paths, journal, intent)) = member_journal(
        &storage,
        home,
        selection.owner_generation,
        selection.lease_id,
    )?
    else {
        return Ok(None);
    };
    let config = archived_evidence(&paths, &journal)?;
    let lease: Lease = serde_json::from_slice(&pinned_file(
        &paths
            .archive
            .join("leases")
            .join(format!("{}.json", selection.lease_id)),
        journal
            .other_leases
            .get(selection.lease_id)
            .ok_or_else(refused)?,
        true,
    )?)
    .map_err(|_| refused())?;
    if config.binding.runtime.home != home
        || lease.run != selection.run
        || lease.attempt != selection.attempt
        || lease.owner != selection.owner
        || lease.namespace != selection.namespace
        || lease.plan_id != selection.plan
        || lease.owner != config.binding.pool.owner
        || journal.old_boot != config.binding.pool.boot_id
    {
        return Err(refused());
    }
    let graph = HttpsArchiveGuard::acquire_member(
        candidate,
        selection.run,
        &lease.owner,
        &lease.namespace,
        &lease.plan_id,
        &journal.old_boot,
    )?;
    let record = serde_json::json!({"version":1,"run":selection.run,
        "owner_generation":selection.owner_generation,"lease_id":selection.lease_id,
        "archive_lease_id":journal.lease_id,"intent_sha256":digest(&intent),
        "old_boot":journal.old_boot});
    let member = Paths::new(home, selection.owner_generation, selection.lease_id).member;
    if absent(&member)? {
        archived_evidence(&paths, &journal)?;
        write_new(&member, &record, storage_id)?;
    }
    let (bytes, _) = read_file(&member, MAX_FILE, true)?;
    if serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|_| refused())? != record {
        return Err(refused());
    }
    archived_evidence(&paths, &journal)?;
    drop(graph);
    Ok(Some(
        serde_json::json!({"archived":true,"run":selection.run,
        "owner_generation":selection.owner_generation,"lease_id":selection.lease_id,
        "data_retained":true,"processes_signaled":0}),
    ))
}

/// An explicit current-branch native operation. A stale helper is never signaled,
/// its exact socket is retired by same-filesystem rename, and CA data is not changed.
pub fn archive(
    candidate: &Candidate,
    selection: ArchiveSelection<'_>,
) -> Result<serde_json::Value, CandidateError> {
    let ArchiveSelection {
        run,
        owner_generation: generation,
        lease_id,
        attempt,
        owner,
        namespace,
        plan,
    } = selection;
    if !hex(run, HEX32)
        || !hex(generation, HEX32)
        || !hex(lease_id, HEX32)
        || !hex(attempt, HEX32)
        || !hex(owner, HEX32)
        || !hex(namespace, 64)
        || !hex(plan, 64)
        || !cfg!(target_os = "macos")
    {
        return Err(refused());
    }
    let home = &candidate.checkout;
    let paths = Paths::new(home, generation, lease_id);
    let storage_id = dir(&paths.storage)?;
    // HACK-2813: this lease's owner was archived by another instance's recovery.
    if absent(&paths.intent)? {
        if let Some(value) = archive_member(candidate, home, &selection)? {
            return Ok(value);
        }
    }
    let (fresh, admission_id, admission_lock, lock_id) = acquire_admission(&paths)?;
    verify_admission(&paths, admission_id, lock_id, &admission_lock)?;
    let mut intent_written = !absent(&paths.intent)?;
    let result = (|| {
        let journal: Journal = if intent_written {
            let (bytes, _) = read_file(&paths.intent, MAX_FILE, true)?;
            let journal: Journal = serde_json::from_slice(&bytes).map_err(|_| refused())?;
            if journal.version != 1
                || journal.run != run
                || journal.owner_generation != generation
                || journal.lease_id != lease_id
            {
                return Err(refused());
            }
            verify_journal_admission(
                &journal,
                fresh,
                !absent(&paths.complete)?,
                admission_id,
                lock_id,
            )?;
            // flock excludes a still-running predecessor; matching PID requires
            // matching birth, UID, and executable to exclude a reused process.
            verify_recovery_process(&journal)?;
            journal
        } else {
            if !fresh || !absent(&paths.complete)? || !absent(&paths.archive)? {
                return Err(refused());
            }
            // Another instance may have completed its archive of this lease's
            // owner after the check above and before this admission.
            if let Some(value) = archive_member(candidate, home, &selection)? {
                return Ok(value);
            }
            let root = dir(&paths.source)?;
            exact_entries(
                &paths.source,
                &["configuration.json", "endpoint.json", "leases"],
            )?;
            let (config_bytes, configuration) =
                read_file(&paths.source.join("configuration.json"), MAX_FILE, true)?;
            let config: Configuration =
                serde_json::from_slice(&config_bytes).map_err(|_| refused())?;
            let leases_path = paths.source.join("leases");
            let leases = dir(&leases_path)?;
            // HACK-2813: every routed instance of the dead owner holds a lease
            // here; the others are pinned and moved with the owner.
            let other_leases = read_other_leases(&leases_path, lease_id, &config)?;
            let (lease_bytes, lease_pin) = read_file(
                &leases_path.join(format!("{lease_id}.json")),
                MAX_FILE,
                true,
            )?;
            let lease: Lease = serde_json::from_slice(&lease_bytes).map_err(|_| refused())?;
            let (endpoint_bytes, endpoint_pin) =
                read_file(&paths.source.join("endpoint.json"), MAX_FILE, true)?;
            let endpoint: Endpoint =
                serde_json::from_slice(&endpoint_bytes).map_err(|_| refused())?;
            validate_config(&config, &lease, &endpoint, home, generation, lease_id)?;
            if lease.run != run {
                return Err(refused());
            }
            let socket = capture_socket(&endpoint, &config, home)?;
            let (_, ca) = read_file(
                &paths
                    .storage
                    .join("data/caddy/pki/authorities/local/root.crt"),
                MAX_FILE,
                false,
            )?;
            Journal {
                version: 1,
                run: run.into(),
                owner_generation: generation.into(),
                lease_id: lease_id.into(),
                old_boot: config.binding.pool.boot_id,
                current_boot: String::new(),
                recovery_process: identity::observe(std::process::id() as i32)?,
                admission: admission_id,
                admission_lock: lock_id,
                root,
                leases,
                configuration,
                endpoint: endpoint_pin,
                lease: lease_pin,
                socket,
                ca,
                other_leases,
            }
        };
        let (config, lease, _, socket) = selected_evidence(&paths, &journal)?;
        if config.binding.runtime.home != *home
            || lease.run != run
            || lease.owner != owner
            || lease.attempt != attempt
            || lease.namespace != namespace
            || lease.plan_id != plan
            || lease.owner != config.binding.pool.owner
            || journal.old_boot != config.binding.pool.boot_id
        {
            return Err(refused());
        }
        let graph = HttpsArchiveGuard::acquire(
            candidate,
            run,
            &lease.owner,
            &lease.namespace,
            &lease.plan_id,
            &journal.old_boot,
        )?;
        if !journal.current_boot.is_empty() && journal.current_boot != graph.current_boot() {
            return Err(refused());
        }
        await_owner_exit(&config, home)?;
        prove_quiescence(&config, home, socket.as_deref())?;
        let _ports = port_free_within(config.binding.https_port)?;
        if !intent_written {
            let current = Journal {
                current_boot: graph.current_boot().into(),
                ..journal
            };
            graph.verify(candidate)?;
            selected_evidence(&paths, &current)?;
            verify_admission(&paths, admission_id, lock_id, &admission_lock)?;
            // Create-new/fsync may fail after publication. Keep the admission
            // barrier until a selected resume can prove the exact journal.
            intent_written = true;
            write_new(&paths.intent, &current, storage_id)?;
            run_archive(&paths, home, &current, storage_id, &mut || {
                verify_admission(&paths, admission_id, lock_id, &admission_lock)?;
                graph.verify(candidate)
            })?;
        } else {
            run_archive(&paths, home, &journal, storage_id, &mut || {
                verify_admission(&paths, admission_id, lock_id, &admission_lock)?;
                graph.verify(candidate)
            })?;
        }
        Ok(
            serde_json::json!({"archived":true,"run":run,"owner_generation":generation,"lease_id":lease_id,"data_retained":true,"processes_signaled":0}),
        )
    })();
    if result.is_ok() || !intent_written {
        // A completed archive may unblock normal admission. Before intent,
        // exact owned lock cleanup is safe; after uncertain effect it is not.
        let lock_path = paths.admission.join("operation.lock");
        if result.is_ok() {
            verify_admission(&paths, admission_id, lock_id, &admission_lock)?;
        }
        if verify_admission(&paths, admission_id, lock_id, &admission_lock).is_ok() {
            fs::remove_file(&lock_path).map_err(|_| refused())?;
            fs::remove_dir(&paths.admission).map_err(|_| refused())?;
            sync_dir(&paths.storage, storage_id)?;
        }
    }
    drop(admission_lock);
    result
}
fn run_archive(
    paths: &Paths,
    home: &Path,
    journal: &Journal,
    storage_id: Inode,
    verify_graph: &mut impl FnMut() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    let intent_bytes = pinned_intent(paths, journal)?;
    if absent(&paths.complete)? {
        let (config, _, _, socket) = selected_evidence(paths, journal)?;
        prove_quiescence(&config, home, socket.as_deref())?;
        verify_graph()?;
        if let (SocketEvidence::Present { path, parent, .. }, Some(selected)) =
            (&journal.socket, socket.as_ref())
        {
            if selected == path {
                rename_exclusive(selected, &socket_archive(selected, journal)?)?;
                sync_dir(selected.parent().ok_or_else(refused)?, *parent)?;
            }
        }
        let (config, _, _, socket) = selected_evidence(paths, journal)?;
        prove_quiescence(&config, home, socket.as_deref())?;
        verify_graph()?;
        if !absent(&paths.source)? {
            rename_exclusive(&paths.source, &paths.archive)?;
            sync_dir(&paths.storage, storage_id)?;
        }
        let (config, _, _, socket) = selected_evidence(paths, journal)?;
        prove_quiescence(&config, home, socket.as_deref())?;
        verify_graph()?;
        let complete = serde_json::json!({"version":1,"intent_sha256":digest(&intent_bytes),"run":journal.run,
            "owner_generation":journal.owner_generation,"lease_id":journal.lease_id,
            "old_boot":journal.old_boot,"current_boot":journal.current_boot});
        write_new(&paths.complete, &complete, storage_id)?;
    } else {
        let (bytes, _) = read_file(&paths.complete, MAX_FILE, true)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| refused())?;
        if value
            != serde_json::json!({"version":1,"intent_sha256":digest(&intent_bytes),"run":journal.run,
            "owner_generation":journal.owner_generation,"lease_id":journal.lease_id,
            "old_boot":journal.old_boot,"current_boot":journal.current_boot})
        {
            return Err(refused());
        }
    }
    if !absent(&paths.source)? || !absent(journal.socket.path())? {
        return Err(refused());
    }
    let (config, _, _, socket) = selected_evidence(paths, journal)?;
    prove_quiescence(&config, home, socket.as_deref())?;
    verify_graph()
}
fn pinned_intent(paths: &Paths, journal: &Journal) -> Result<Vec<u8>, CandidateError> {
    let (bytes, _) = read_file(&paths.intent, MAX_FILE, true)?;
    let parsed: Journal = serde_json::from_slice(&bytes).map_err(|_| refused())?;
    if serde_json::to_vec(&parsed).map_err(|_| refused())?
        != serde_json::to_vec(journal).map_err(|_| refused())?
    {
        return Err(refused());
    }
    Ok(bytes)
}

#[cfg(all(test, target_os = "macos"))]
mod tests;

#[cfg(test)]
mod owner_argument_tests {
    #[test]
    fn the_owner_argument_matches_the_frontend_protocol() {
        let protocol = include_str!("../../../../src/backends/native-https-owner-protocol.ts");
        assert!(protocol.contains(&format!(
            "export const NATIVE_HTTPS_OWNER_ARGUMENT = \"{}\";",
            super::OWNER_ARGUMENT
        )));
    }
}
