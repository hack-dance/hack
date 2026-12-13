use super::{Candidate, CandidateError, refused};
use crate::provider::{
    host_pin::DeviceRebind,
    identity::{self, ProcessIdentity},
    state,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WireRequest {
    pub version: u8,
    pub run: String,
    pub remove_data: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel_append: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_dependencies: Option<DependencyRefreshRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extend: Option<super::service_start::ExtendRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings: Option<TimingsRequest>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TimingsRequest {
    pub trace: String,
    pub parent: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DependencyRefreshRequest {
    pub plan: String,
    pub generation: String,
    pub boot: String,
}
impl WireRequest {
    fn keeps_write_open(&self) -> bool {
        self.version == 2 && self.extend.is_some()
    }

    pub fn exclusive(&self) -> bool {
        (!self.cancel_append || self.remove_data == Some(false))
            && [
                self.remove_data.is_some(),
                self.restore.is_some(),
                self.job.is_some(),
                self.refresh_dependencies.is_some(),
                self.extend.is_some(),
            ]
            .into_iter()
            .filter(|selected| *selected)
            .count()
                <= 1
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JobRequest {
    pub service: String,
    pub command: Option<JobCommand>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JobCommand {
    pub plan: String,
    pub generation: String,
    pub boot: String,
    pub argv: Vec<String>,
    pub workdir: Option<String>,
    pub timeout_seconds: u64,
    pub environment: PrivateText,
}
const PRIVATE_LIMIT: usize = crate::provider::managed_environment::MAX_INPUT_BYTES;
// JSON string escaping may double the selected input and private environment.
pub(in crate::provider::graph) const REQUEST_LIMIT: usize = 4 * PRIVATE_LIMIT + 32 * 1024;
// Append may also forward the normalized review for the whole graph.
const APPEND_REQUEST_LIMIT: usize = REQUEST_LIMIT + 2 * crate::project::yaml::MAX_BYTES;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RestoreRequest {
    pub plan: String,
    pub generation: String,
    pub environment: PrivateText,
}

pub(in crate::provider::graph) struct PrivateText(String);
impl PrivateText {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CandidateError> {
        if bytes.is_empty() || bytes.len() > PRIVATE_LIMIT {
            return Err(refused());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| refused())?;
        Ok(Self(text.to_owned()))
    }
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}
impl Drop for PrivateText {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
impl Serialize for PrivateText {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}
impl<'de> Deserialize<'de> for PrivateText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = PrivateText;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("bounded private text")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                PrivateText::from_bytes(value.as_bytes())
                    .map_err(|_| E::custom("private text refused"))
            }
            fn visit_string<E: serde::de::Error>(
                self,
                mut value: String,
            ) -> Result<Self::Value, E> {
                if value.is_empty() || value.len() > PRIVATE_LIMIT {
                    value.zeroize();
                    return Err(E::custom("private text refused"));
                }
                Ok(PrivateText(value))
            }
        }
        deserializer.deserialize_string(Visitor)
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    candidate: PathBuf,
    run: String,
    process: ProcessIdentity,
    parent: (u64, u64),
    socket: (u64, u64),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retirement {
    version: u8,
    candidate: PathBuf,
    run: String,
    receipt_sha256: String,
    owner_sha256: String,
    parent: (u64, u64),
    lock: (u64, u64),
    socket: (u64, u64),
    record: (u64, u64),
    owner: Record,
}

fn retirement_refused() -> CandidateError {
    CandidateError::new(
        "graph_publisher_retirement",
        "Recovered graph publisher retirement requires exact dead-owner and retained-data proof; publication evidence was preserved.",
    )
}

fn retirement_path(root: &Path, owner: &str) -> PathBuf {
    root.join(format!("retirement-{owner}.json"))
}

fn retired_path(root: &Path, owner: &str, socket: bool) -> PathBuf {
    // Keep the archived AF_UNIX pathname within macOS sun_path. The complete
    // owner digest and exact inode identities remain in the immutable journal.
    let short = owner.get(..24).unwrap_or(owner);
    if socket {
        root.join(format!("control-{short}.retired.sock"))
    } else {
        root.join(format!("owner-{short}.retired.json"))
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, CandidateError> {
    match fs::symlink_metadata(path) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(retirement_refused()),
    }
}

/// A dead PID alone cannot prove that another process did not inherit the
/// listener. A single nonblocking connect must report a refused socket.
pub(in crate::provider::graph) fn no_listener(path: &Path) -> Result<(), CandidateError> {
    let bytes = path.as_os_str().as_encoded_bytes();
    // SAFETY: sockaddr_un is plain C storage, populated before connect.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(retirement_refused());
    }
    address.sun_family = libc::AF_UNIX as _;
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as _;
    }
    #[cfg(target_os = "macos")]
    {
        address.sun_len =
            (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as u8;
    }
    // SAFETY: socket returns a fresh owned descriptor or -1.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(retirement_refused());
    }
    // SAFETY: successful socket transfers this descriptor exactly once.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: fd remains owned by stream throughout this call.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
        || stream.set_nonblocking(true).is_err()
    {
        return Err(retirement_refused());
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    // SAFETY: the initialized address remains live for the synchronous connect.
    let result = unsafe {
        libc::connect(
            fd,
            (&address as *const libc::sockaddr_un).cast(),
            length as libc::socklen_t,
        )
    };
    if result != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ECONNREFUSED) {
        return Err(retirement_refused());
    }
    Ok(())
}

fn selected_retirement_path(
    root: &Path,
    owner: &str,
    socket: bool,
    expected: (u64, u64),
    device_rebind: Option<DeviceRebind>,
) -> Result<(PathBuf, bool), CandidateError> {
    let original = root.join(if socket { "control.sock" } else { "owner.json" });
    let retired = retired_path(root, owner, socket);
    let (path, current, is_original) = match (metadata(&original)?, metadata(&retired)?) {
        (Some(found), None) => (original, found, true),
        (None, Some(found)) => (retired, found, false),
        _ => return Err(retirement_refused()),
    };
    if !device_rebind.map_or(id(&current) == expected, |v| {
        v.matches(expected, id(&current))
    }) || !private(&current)
        || (socket && !current.file_type().is_socket())
        || (!socket && (!current.is_file() || current.nlink() != 1 || current.len() > 8192))
    {
        return Err(retirement_refused());
    }
    Ok((path, is_original))
}

/// After the run is pruned, only fully retired and identity-matched publication
/// records may be included in a host-root removal plan.
#[cfg(target_os = "macos")]
pub(in crate::provider::graph) fn prunable_root(
    candidate: &Candidate,
    run: &str,
    root: &Path,
) -> Result<(super::super::host_root_retirement::Selection, state::Lock), CandidateError> {
    let guard = Retired::acquire(candidate, run)?.ok_or_else(retirement_refused)?;
    if root != guard.root {
        return Err(retirement_refused());
    }
    let mut files = std::collections::BTreeMap::new();
    for (index, entry) in fs::read_dir(root).map_err(state::io)?.take(130).enumerate() {
        if index >= 129 {
            return Err(retirement_refused());
        }
        let entry = entry.map_err(state::io)?;
        let name = entry.file_name();
        let Some(digest) = name
            .to_str()
            .and_then(|name| name.strip_prefix("retirement-"))
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|digest| super::super::hex(digest, 64))
        else {
            continue;
        };
        let path = entry.path();
        let intent: Retirement = state::read_bounded(&path, 8192)?;
        if verify_retirement(
            candidate,
            run,
            (digest, &intent.receipt_sha256),
            root,
            &guard._lock,
            &intent,
            None,
        )? != (false, false)
        {
            return Err(retirement_refused());
        }
        files.insert(
            name.to_string_lossy().into_owned(),
            id(&fs::symlink_metadata(path).map_err(state::io)?),
        );
        for (socket, identity) in [(true, intent.socket), (false, intent.record)] {
            let path = retired_path(root, digest, socket);
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(retirement_refused)?;
            if files.insert(name.into(), identity).is_some() {
                return Err(retirement_refused());
            }
        }
    }
    Ok((
        super::super::host_root_retirement::Selection {
            directory: guard.identity,
            lock_directory: guard.identity,
            lock: guard.lock_identity,
            files,
            lifecycle: None,
        },
        guard._lock,
    ))
}

fn verify_retirement(
    candidate: &Candidate,
    run: &str,
    expected: (&str, &str),
    root: &Path,
    lock: &state::Lock,
    intent: &Retirement,
    device_rebind: Option<DeviceRebind>,
) -> Result<(bool, bool), CandidateError> {
    let root_id = id(&fs::symlink_metadata(root).map_err(|_| retirement_refused())?);
    let lock_path_id =
        id(&fs::symlink_metadata(root.join("operation.lock")).map_err(|_| retirement_refused())?);
    let parent_matches = device_rebind.map_or(intent.parent == root_id, |v| {
        v.matches(intent.parent, root_id)
    });
    if intent.version != 1
        || intent.candidate != candidate.checkout
        || intent.run != run
        || intent.owner_sha256 != expected.0
        || intent.receipt_sha256 != expected.1
        || !parent_matches
        || intent.lock != lock.identity().map_err(|_| retirement_refused())?
        || lock_path_id != intent.lock
        || intent.owner.parent != intent.parent
        || intent.owner.socket != intent.socket
        || intent.owner.candidate != candidate.checkout
        || intent.owner.run != run
        || identity::alive(intent.owner.process.pid).unwrap_or(true)
    {
        return Err(retirement_refused());
    }
    let (socket_path, socket_original) =
        selected_retirement_path(root, expected.0, true, intent.socket, device_rebind)?;
    let (record_path, record_original) =
        selected_retirement_path(root, expected.0, false, intent.record, None)?;
    // Socket retirement precedes record retirement. The inverse is foreign.
    if socket_original && !record_original {
        return Err(retirement_refused());
    }
    no_listener(&socket_path)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&record_path)
        .map_err(|_| retirement_refused())?;
    if id(&file.metadata().map_err(|_| retirement_refused())?) != intent.record {
        return Err(retirement_refused());
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| retirement_refused())?;
    let record: Record = serde_json::from_slice(&bytes).map_err(|_| retirement_refused())?;
    if record != intent.owner || format!("{:x}", crate::Hex(Sha256::digest(&bytes))) != expected.0 {
        return Err(retirement_refused());
    }
    Ok((socket_original, record_original))
}

/// Retire only the exact publisher proven dead by completed graph cleanup.
/// Immutable journal publication precedes either pathname move. Original and
/// retired inode identities make an interrupted first move resumable.
pub(in crate::provider::graph) fn retire_recovered_publisher(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
    expected_receipt: &str,
) -> Result<(), CandidateError> {
    retire_recovered_publisher_recovery(candidate, run, expected_owner, expected_receipt, None)
}
pub(in crate::provider::graph) fn retire_recovered_publisher_recovery(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
    expected_receipt: &str,
    device_rebind: Option<DeviceRebind>,
) -> Result<(), CandidateError> {
    if !super::super::hex(expected_owner, 64) || !super::super::hex(expected_receipt, 64) {
        return Err(retirement_refused());
    }
    let root = root(candidate, run)?;
    super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
    state::check_private_directory(&root).map_err(|_| retirement_refused())?;
    let lock = state::Lock::acquire_existing(&root).map_err(|_| retirement_refused())?;
    retire_recovered_publisher_locked(
        candidate,
        run,
        expected_owner,
        expected_receipt,
        device_rebind,
        &lock,
    )
}
pub(in crate::provider::graph) fn retire_recovered_publisher_locked(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
    expected_receipt: &str,
    device_rebind: Option<DeviceRebind>,
    lock: &state::Lock,
) -> Result<(), CandidateError> {
    retire_recovered_publisher_locked_fenced(
        candidate,
        run,
        expected_owner,
        expected_receipt,
        device_rebind,
        lock,
        &|| Ok(()),
    )
}

/// Read the exact selected dead process before retirement or after either
/// interrupted rename. The caller holds the publication lock throughout its
/// cleanup fences; a self-consistent external process receipt is insufficient.
pub(in crate::provider::graph) fn selected_retirement_process(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
    expected_receipt: &str,
    lock: &state::Lock,
) -> Result<ProcessIdentity, CandidateError> {
    let root = root(candidate, run)?;
    super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
    super::super::host_pin_recovery::exact_lock_path(&root, lock)?;
    let path = retirement_path(&root, expected_owner);
    if metadata(&path)?.is_some() {
        let intent: Retirement = state::read(&path).map_err(|_| retirement_refused())?;
        verify_retirement(
            candidate,
            run,
            (expected_owner, expected_receipt),
            &root,
            lock,
            &intent,
            None,
        )?;
        return Ok(intent.owner.process);
    }
    let pin = Pin::read(candidate, run)?;
    if format!("{:x}", crate::Hex(Sha256::digest(&pin.bytes))) != expected_owner
        || identity::alive(pin.record.process.pid).unwrap_or(true)
    {
        return Err(retirement_refused());
    }
    no_listener(&root.join("control.sock"))?;
    Ok(pin.record.process)
}

/// The caller's current cleanup proof remains valid at each publication effect.
pub(in crate::provider::graph) fn retire_recovered_publisher_locked_fenced(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
    expected_receipt: &str,
    device_rebind: Option<DeviceRebind>,
    lock: &state::Lock,
    verify_cleanup: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    verify_cleanup()?;
    let root = root(candidate, run)?;
    let path = retirement_path(&root, expected_owner);
    let pending = path.with_extension("pending");
    let name = pending
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(retirement_refused)?;
    verify_cleanup()?;
    super::super::journal::retain_file(&root, name, "publisher-retirement-interrupted", 8192)?;
    let intent: Retirement = if metadata(&path)?.is_some() {
        state::read(&path).map_err(|_| retirement_refused())?
    } else {
        let pin = Pin::read_with_rebind(candidate, run, device_rebind)?;
        if format!("{:x}", crate::Hex(Sha256::digest(&pin.bytes))) != expected_owner
            || identity::alive(pin.record.process.pid).unwrap_or(true)
        {
            return Err(retirement_refused());
        }
        no_listener(&root.join("control.sock"))?;
        let selected = Retirement {
            version: 1,
            candidate: candidate.checkout.clone(),
            run: run.into(),
            receipt_sha256: expected_receipt.into(),
            owner_sha256: expected_owner.into(),
            parent: pin.record.parent,
            lock: lock.identity().map_err(|_| retirement_refused())?,
            socket: pin.record.socket,
            record: pin.record_id,
            owner: pin.record,
        };
        verify_cleanup()?;
        state::write(&path, &selected).map_err(|_| retirement_refused())?;
        selected
    };
    let (socket_original, record_original) = verify_retirement(
        candidate,
        run,
        (expected_owner, expected_receipt),
        &root,
        lock,
        &intent,
        device_rebind,
    )?;
    if socket_original {
        verify_cleanup()?;
        fs::rename(
            root.join("control.sock"),
            retired_path(&root, expected_owner, true),
        )
        .map_err(|_| retirement_refused())?;
        fs::File::open(&root)
            .and_then(|file| file.sync_all())
            .map_err(|_| retirement_refused())?;
        #[cfg(test)]
        super::super::fault_pause(
            &super::super::directory(candidate, run)?,
            run,
            "live-owner-after-socket-retirement",
        )?;
    }
    if record_original {
        verify_cleanup()?;
        let _ = verify_retirement(
            candidate,
            run,
            (expected_owner, expected_receipt),
            &root,
            lock,
            &intent,
            device_rebind,
        )?;
        fs::rename(
            root.join("owner.json"),
            retired_path(&root, expected_owner, false),
        )
        .map_err(|_| retirement_refused())?;
        fs::File::open(&root)
            .and_then(|file| file.sync_all())
            .map_err(|_| retirement_refused())?;
    }
    let (socket_original, record_original) = verify_retirement(
        candidate,
        run,
        (expected_owner, expected_receipt),
        &root,
        lock,
        &intent,
        device_rebind,
    )?;
    if socket_original || record_original {
        return Err(retirement_refused());
    }
    verify_cleanup()?;
    Ok(())
}

/** A later boot may resume frontend recovery only after retirement was fully
 * recorded. This read-only proof never begins or completes a partial move.
 */
#[cfg(test)]
pub(in crate::provider::graph) fn verify_recovered_publisher_retired(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
    expected_receipt: &str,
) -> Result<(), CandidateError> {
    verify_recovered_publisher_retired_recovery(
        candidate,
        run,
        expected_owner,
        expected_receipt,
        None,
    )
}
pub(in crate::provider::graph) fn verify_recovered_publisher_retired_recovery(
    candidate: &Candidate,
    run: &str,
    expected_owner: &str,
    expected_receipt: &str,
    device_rebind: Option<DeviceRebind>,
) -> Result<(), CandidateError> {
    if !super::super::hex(expected_owner, 64) || !super::super::hex(expected_receipt, 64) {
        return Err(retirement_refused());
    }
    let root = root(candidate, run)?;
    super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
    state::check_private_directory(&root).map_err(|_| retirement_refused())?;
    let lock = state::Lock::acquire_existing(&root).map_err(|_| retirement_refused())?;
    let intent: Retirement =
        state::read(&retirement_path(&root, expected_owner)).map_err(|_| retirement_refused())?;
    let (socket_original, record_original) = verify_retirement(
        candidate,
        run,
        (expected_owner, expected_receipt),
        &root,
        &lock,
        &intent,
        device_rebind,
    )?;
    if socket_original || record_original {
        return Err(retirement_refused());
    }
    Ok(())
}
pub(in crate::provider::graph) fn root(
    candidate: &Candidate,
    run: &str,
) -> Result<PathBuf, CandidateError> {
    root_from_state(&candidate.state_root, run)
}
pub(in crate::provider::graph) fn root_from_state(
    state_root: &Path,
    run: &str,
) -> Result<PathBuf, CandidateError> {
    if !super::super::hex(run, 32) {
        return Err(refused());
    }
    let bytes = serde_json::to_vec(&("hack-graph-foreground-v1", state_root, run))
        .map_err(|_| refused())?;
    Ok(PathBuf::from(format!(
        "/private/tmp/hkgf-{}",
        &format!("{:x}", crate::Hex(Sha256::digest(bytes)))[..24]
    )))
}
fn id(m: &fs::Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}
fn private(m: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no arguments or effects.
    m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0
}
pub(in crate::provider::graph) fn peer(
    stream: &UnixStream,
) -> Result<ProcessIdentity, CandidateError> {
    let (mut uid, mut gid, mut pid) = (0, 0, 0i32);
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    // SAFETY: all output pointers reference correctly sized initialized storage;
    // the stream retains its descriptor throughout these synchronous calls.
    let valid = unsafe {
        libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0
            && uid == libc::geteuid()
            && libc::getsockopt(
                stream.as_raw_fd(),
                0,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut i32).cast(),
                &mut len,
            ) == 0
    };
    if !valid || len as usize != std::mem::size_of_val(&pid) {
        return Err(refused());
    }
    let observed = identity::observe(pid).map_err(|_| refused())?;
    identity::verify(&observed, &observed, &observed.executable, uid).map_err(|_| refused())?;
    Ok(observed)
}
pub(in crate::provider::graph) struct Pin {
    root: PathBuf,
    record: Record,
    bytes: Vec<u8>,
    record_id: (u64, u64),
    device_rebind: Option<DeviceRebind>,
}
impl Pin {
    pub fn load(candidate: &Candidate, run: &str) -> Result<Self, CandidateError> {
        let pin = Self::read(candidate, run)?;
        pin.verify()?;
        Ok(pin)
    }
    fn read(candidate: &Candidate, run: &str) -> Result<Self, CandidateError> {
        Self::read_with_rebind(candidate, run, None)
    }
    fn read_with_rebind(
        candidate: &Candidate,
        run: &str,
        device_rebind: Option<DeviceRebind>,
    ) -> Result<Self, CandidateError> {
        let root = root(candidate, run)?;
        state::check_private_directory(&root).map_err(|_| refused())?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join("owner.json"))
            .map_err(|_| refused())?;
        let metadata = file.metadata().map_err(|_| refused())?;
        if !metadata.is_file()
            || !private(&metadata)
            || metadata.nlink() != 1
            || metadata.len() > 8192
        {
            return Err(refused());
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(8193)
            .read_to_end(&mut bytes)
            .map_err(|_| refused())?;
        if bytes.len() > 8192 {
            return Err(refused());
        }
        let record: Record = serde_json::from_slice(&bytes).map_err(|_| refused())?;
        if record.version != 1 || record.candidate != candidate.checkout || record.run != run {
            return Err(refused());
        }
        let pin = Self {
            root,
            record,
            bytes,
            record_id: id(&metadata),
            device_rebind,
        };
        pin.verify_files()?;
        Ok(pin)
    }
    fn verify_files(&self) -> Result<(), CandidateError> {
        state::check_private_directory(&self.root).map_err(|_| refused())?;
        let parent = fs::symlink_metadata(&self.root).map_err(|_| refused())?;
        let socket = fs::symlink_metadata(self.root.join("control.sock")).map_err(|_| refused())?;
        let file = fs::symlink_metadata(self.root.join("owner.json")).map_err(|_| refused())?;
        if !parent.is_dir()
            || !self.matches_pin(self.record.parent, id(&parent))
            || !socket.file_type().is_socket()
            || !private(&socket)
            || !self.matches_pin(self.record.socket, id(&socket))
            || !file.is_file()
            || !private(&file)
            || file.nlink() != 1
            || id(&file) != self.record_id
            || file.len() != self.bytes.len() as u64
        {
            return Err(refused());
        }
        let mut current = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.join("owner.json"))
            .map_err(|_| refused())?;
        if id(&current.metadata().map_err(|_| refused())?) != self.record_id {
            return Err(refused());
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut current)
            .take(8193)
            .read_to_end(&mut bytes)
            .map_err(|_| refused())?;
        if bytes != self.bytes {
            return Err(refused());
        }
        Ok(())
    }
    fn matches_pin(&self, recorded: (u64, u64), observed: (u64, u64)) -> bool {
        self.device_rebind
            .map_or(recorded == observed, |v| v.matches(recorded, observed))
    }
    /// True only when the live pinned owner is proven to be running this exact
    /// executable binary (started strictly after the executable's inode ctime).
    /// Prevents sending additive `WireRequest` fields to an older owner across
    /// an upgrade where `WireRequest` uses `deny_unknown_fields`.
    #[cfg(target_os = "macos")]
    pub(super) fn same_current_executable(&self) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let (Ok(exe_meta), Ok(owner_meta)) = (
            fs::metadata(&exe),
            fs::metadata(&self.record.process.executable),
        ) else {
            return false;
        };
        if id(&exe_meta) != id(&owner_meta) {
            return false;
        }
        let (Ok(sec), Ok(nsec)) = (
            u64::try_from(exe_meta.ctime()),
            u64::try_from(exe_meta.ctime_nsec()),
        ) else {
            return false;
        };
        let Some(ctime_micros) = sec
            .checked_mul(1_000_000)
            .and_then(|us| us.checked_add(nsec / 1_000))
        else {
            return false;
        };
        self.record.process.start_micros > ctime_micros
    }
    #[cfg(not(target_os = "macos"))]
    pub(super) fn same_current_executable(&self) -> bool {
        false
    }
    pub(in crate::provider::graph) fn legacy_summary(
        candidate: &Candidate,
        run: &str,
        device_rebind: DeviceRebind,
        host_boot_micros: u64,
    ) -> Result<LegacyPublisher, CandidateError> {
        let pin = Self::read_with_rebind(candidate, run, Some(device_rebind))?;
        // SAFETY: geteuid has no arguments or side effects.
        identity::verify(
            &pin.record.process,
            &pin.record.process,
            &pin.record.process.executable,
            unsafe { libc::geteuid() },
        )?;
        device_rebind.definitely_dead_before_boot(&pin.record.process, host_boot_micros)?;
        no_listener(&pin.root.join("control.sock"))?;
        Ok(LegacyPublisher {
            owner_sha256: format!("{:x}", crate::Hex(Sha256::digest(&pin.bytes))),
            parent: pin.record.parent,
            socket: pin.record.socket,
            record: pin.record_id,
            process: pin.record.process,
        })
    }
    pub(in crate::provider::graph) fn legacy_recorded_device(
        candidate: &Candidate,
        run: &str,
    ) -> Result<u64, CandidateError> {
        let root = root(candidate, run)?;
        state::check_private_directory(&root)?;
        let record: Record = state::read_bounded(&root.join("owner.json"), 8192)?;
        if record.version != 1 || record.candidate != candidate.checkout || record.run != run {
            return Err(refused());
        }
        Ok(record.parent.0)
    }
    pub fn verify(&self) -> Result<(), CandidateError> {
        self.verify_files()?;
        let expected = &self.record.process;
        identity::verify(
            expected,
            &identity::observe(expected.pid).map_err(|_| refused())?,
            &expected.executable,
            expected.uid,
        )
        .map_err(|_| refused())
    }
    pub fn connect(&self) -> Result<UnixStream, CandidateError> {
        self.verify()?;
        let stream = connect_socket(&self.root.join("control.sock"))?;
        let observed = peer(&stream)?;
        let expected = &self.record.process;
        identity::verify(expected, &observed, &expected.executable, expected.uid)
            .map_err(|_| refused())?;
        self.verify()?;
        Ok(stream)
    }
}

/// Bounded connection only; caller must fence the path and verify the peer identity.
pub(in crate::provider::graph) fn connect_socket(
    path: &Path,
) -> Result<UnixStream, CandidateError> {
    // Nonblocking connect bounds a full or unresponsive listener backlog.
    let path =
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| refused())?;
    // SAFETY: socket returns a fresh owned descriptor or -1.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(refused());
    }
    use std::os::fd::FromRawFd;
    // SAFETY: successful socket transfers this descriptor exactly once.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: fd is owned here; mark it close-on-exec before any further work.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(refused());
    }
    stream.set_nonblocking(true).map_err(|_| refused())?;
    // SAFETY: sockaddr_un is plain C storage, populated before connect.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let bytes = path.as_bytes_with_nul();
    if bytes.len() > address.sun_path.len() {
        return Err(refused());
    }
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as _;
    }
    // SAFETY: initialized address has a fixed valid length and remains live.
    let result = unsafe {
        libc::connect(
            fd,
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of_val(&address) as _,
        )
    };
    if result != 0 {
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(refused());
        }
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: poll receives one writable descriptor entry.
        if unsafe { libc::poll(&mut poll, 1, 5000) } <= 0
            || stream.take_error().map_err(|_| refused())?.is_some()
        {
            return Err(refused());
        }
    }
    stream.set_nonblocking(false).map_err(|_| refused())?;
    Ok(stream)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::provider::graph) struct LegacyPublisher {
    pub owner_sha256: String,
    pub parent: (u64, u64),
    pub socket: (u64, u64),
    pub record: (u64, u64),
    pub process: ProcessIdentity,
}

/// What a remaining foreground publication shows about its recorded process.
/// Presentation only: it names the next step for a refused start and grants no
/// retirement, cleanup or adoption authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::provider::graph) enum PublishedOwner {
    /// Neither the owner record nor its control socket exists.
    Absent,
    /// The recorded owner process is alive with its exact identity.
    Running,
    /// The recorded owner process is gone and nothing listens on its socket.
    Exited,
    /// The publication is partial, foreign or otherwise unclassified.
    Uncertain,
}
impl PublishedOwner {
    pub(in crate::provider::graph) fn word(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Uncertain => "uncertain",
        }
    }
}
pub(in crate::provider::graph) fn published_owner(
    candidate: &Candidate,
    run: &str,
) -> Result<PublishedOwner, CandidateError> {
    let root = root(candidate, run)?;
    let present = |name: &str| match fs::symlink_metadata(root.join(name)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(refused()),
    };
    if !present("owner.json")? && !present("control.sock")? {
        return Ok(PublishedOwner::Absent);
    }
    let Ok(pin) = Pin::read(candidate, run) else {
        return Ok(PublishedOwner::Uncertain);
    };
    Ok(match identity::alive(pin.record.process.pid) {
        Ok(true) if pin.verify().is_ok() => PublishedOwner::Running,
        Ok(false) if no_listener(&pin.root.join("control.sock")).is_ok() => PublishedOwner::Exited,
        _ => PublishedOwner::Uncertain,
    })
}

/// Select an exact dead current-device publisher without requiring its missing
/// operation lock. This observation grants no file or guest effect.
pub(in crate::provider::graph) fn dead_publisher_without_lock(
    candidate: &Candidate,
    run: &str,
) -> Result<LegacyPublisher, CandidateError> {
    let pin = Pin::read(candidate, run)?;
    if identity::alive(pin.record.process.pid).unwrap_or(true) {
        return Err(retirement_refused());
    }
    no_listener(&pin.root.join("control.sock"))?;
    Ok(LegacyPublisher {
        owner_sha256: format!("{:x}", crate::Hex(Sha256::digest(&pin.bytes))),
        parent: pin.record.parent,
        socket: pin.record.socket,
        record: pin.record_id,
        process: pin.record.process,
    })
}
#[cfg(test)]
pub(in crate::provider::graph) fn fixture_dead_publisher_without_lock(
    candidate: &Candidate,
    run: &str,
) {
    let publication = Publication::bind(candidate, run).unwrap();
    let root = root(candidate, run).unwrap();
    drop(publication);
    let mut record: Record = state::read(&root.join("owner.json")).unwrap();
    record.process.pid = 2_000_000;
    fs::write(
        root.join("owner.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    fs::remove_file(root.join("operation.lock")).unwrap();
}
/// Bind a retired run's next publication in this test process. The returned value
/// keeps it alive (its owner is this process) until dropped.
#[cfg(test)]
pub(in crate::provider::graph) fn fixture_live_publication(
    candidate: &Candidate,
    run: &str,
) -> Box<dyn std::any::Any> {
    Box::new(Publication::bind_retired(candidate, run).unwrap())
}
/// Leave a retired run's next publication behind with an exited owner process:
/// the listener is closed and the record names a process that does not exist.
#[cfg(test)]
pub(in crate::provider::graph) fn fixture_exited_publication(candidate: &Candidate, run: &str) {
    drop(Publication::bind_retired(candidate, run).unwrap());
    let root = root(candidate, run).unwrap();
    let mut record: Record = state::read(&root.join("owner.json")).unwrap();
    record.process.pid = 2_000_000;
    fs::write(
        root.join("owner.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}
#[cfg(test)]
pub(in crate::provider::graph) fn fixture_next_publication(candidate: &Candidate, run: &str) {
    let mut publication = Publication::bind(candidate, run).unwrap();
    publication.verify().unwrap();
    super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run).unwrap();
    publication.finish().unwrap();
}
pub(in crate::provider::graph) struct Publication {
    listener: UnixListener,
    pin: Pin,
    _lock: state::Lock,
}
impl Publication {
    pub fn bind(candidate: &Candidate, run: &str) -> Result<Self, CandidateError> {
        Self::bind_mode(candidate, run, false)
    }
    pub(super) fn bind_retired(candidate: &Candidate, run: &str) -> Result<Self, CandidateError> {
        Self::bind_mode(candidate, run, true)
    }
    fn bind_mode(candidate: &Candidate, run: &str, retired: bool) -> Result<Self, CandidateError> {
        // Publication precedes the Engine lease. Recovery must exclude new runs
        // at this boundary, rather than relying on a later provider lock alone.
        let gate = super::super::publication_gate::Guard::acquire(candidate)?;
        super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
        super::super::absent_publication_cleanup::publication_allowed(candidate, run, retired)?;
        let root = root(candidate, run)?;
        let lock = if retired {
            state::check_private_directory(&root).map_err(|_| refused())?;
            state::Lock::acquire_existing(&root).map_err(|_| refused())?
        } else {
            state::private_directory(&root).map_err(|_| refused())?;
            state::Lock::acquire(&root).map_err(|_| refused())?
        };
        // The foreground lock serializes a concurrent absence-intent writer.
        super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
        super::super::absent_publication_cleanup::publication_allowed(candidate, run, retired)?;
        #[cfg(target_os = "macos")]
        if retired {
            super::super::source_device_rebind::require_no_pending(candidate, run)?;
        }
        for name in ["control.sock", "owner.json"] {
            match fs::symlink_metadata(root.join(name)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(refused()),
            }
        }
        gate.verify(candidate)?;
        let listener = UnixListener::bind(root.join("control.sock")).map_err(|_| refused())?;
        fs::set_permissions(root.join("control.sock"), fs::Permissions::from_mode(0o600))
            .map_err(|_| refused())?;
        listener.set_nonblocking(true).map_err(|_| refused())?;
        let record = Record {
            version: 1,
            candidate: candidate.checkout.clone(),
            run: run.into(),
            process: identity::observe(std::process::id() as i32)?,
            parent: id(&fs::symlink_metadata(&root).map_err(|_| refused())?),
            socket: id(&fs::symlink_metadata(root.join("control.sock")).map_err(|_| refused())?),
        };
        let bytes = serde_json::to_vec(&record).map_err(|_| refused())?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join("owner.json"))
            .map_err(|_| refused())?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| refused())?;
        let record_id = id(&file.metadata().map_err(|_| refused())?);
        fs::File::open(&root)
            .and_then(|f| f.sync_all())
            .map_err(|_| refused())?;
        let pin = Pin {
            root,
            record,
            bytes,
            record_id,
            device_rebind: None,
        };
        pin.verify()?;
        gate.verify(candidate)?;
        Ok(Self {
            listener,
            pin,
            _lock: lock,
        })
    }
    pub(in crate::provider::graph) fn descriptor(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
    pub fn verify(&self) -> Result<(), CandidateError> {
        super::super::host_pin_recovery::exact_lock_path(&self.pin.root, &self._lock)?;
        self.pin.verify()
    }
    /// A second handle to this owner's listener, for the requests answered while the
    /// start loop runs (`StartupServer`); it accepts on the same verified socket.
    pub(super) fn startup_listener(&self) -> Result<UnixListener, CandidateError> {
        self.verify()?;
        self.listener.try_clone().map_err(|_| refused())
    }
    pub fn accept(&self) -> Result<Option<UnixStream>, CandidateError> {
        self.verify()?;
        match self.listener.accept() {
            Ok((stream, _)) => {
                self.verify()?;
                if peer(&stream).is_err() {
                    return Ok(None);
                }
                // Normalize macOS's inherited O_NONBLOCK for callers. Framing
                // independently uses poll and per-call nonblocking I/O, so a
                // request need not be prewritten when this connection is accepted.
                if stream.set_nonblocking(false).is_err() {
                    return Ok(None);
                }
                Ok(Some(stream))
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(_) => Err(refused()),
        }
    }
    pub fn finish(&mut self) -> Result<(), CandidateError> {
        self.verify()?;
        fs::remove_file(self.pin.root.join("control.sock")).map_err(|_| refused())?;
        fs::remove_file(self.pin.root.join("owner.json")).map_err(|_| refused())?;
        fs::File::open(&self.pin.root)
            .and_then(|f| f.sync_all())
            .map_err(|_| refused())
    }
}
fn remaining(deadline: Instant) -> Result<Duration, CandidateError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(refused)
}
/// Error returned when an outer RPC client disconnects before the owner replies.
/// Returning this immediately drops the owner socket so the owner's `ClientWatch`
/// observes EOF and cancels the in-flight operation.
pub(super) fn client_disconnected() -> CandidateError {
    CandidateError::new(
        "service_client_disconnected",
        "Service client disconnected before owner response arrived.",
    )
}

/// Nonblocking check for whether an outer RPC client stream has disconnected.
pub(super) fn client_peer_disconnected(stream: &UnixStream) -> bool {
    let fd = stream.as_raw_fd();
    loop {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid initialized `pollfd` for the duration of `poll`.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return true;
        }
        if rc == 0 {
            return false;
        }
        if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return true;
        }
        if pfd.revents & libc::POLLIN != 0 {
            let mut byte = 0u8;
            // SAFETY: `byte` is valid 1-byte storage; `MSG_PEEK | MSG_DONTWAIT` never consumes or blocks.
            let peek = unsafe {
                libc::recv(
                    fd,
                    (&mut byte as *mut u8).cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            if peek == 0 {
                return true;
            }
            if peek < 0 {
                let kind = std::io::Error::last_os_error().kind();
                if kind == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return kind != std::io::ErrorKind::WouldBlock;
            }
        }
        return false;
    }
}

// Poll deadlines remain valid after both peers half-close. On macOS changing
// SO_RCVTIMEO after that point returns EINVAL even with a buffered response.
fn wait_io(fd: RawFd, events: i16, deadline: Instant) -> Result<(), CandidateError> {
    wait_io_checked(fd, events, deadline, None)
}

fn wait_io_checked(
    fd: RawFd,
    events: i16,
    deadline: Instant,
    client: Option<&UnixStream>,
) -> Result<(), CandidateError> {
    loop {
        let budget = remaining(deadline)?;
        let milliseconds = budget
            .as_millis()
            .saturating_add(u128::from(budget.subsec_nanos() % 1_000_000 != 0));
        let Some(client_stream) = client else {
            let mut entry = libc::pollfd {
                fd,
                events,
                revents: 0,
            };
            // SAFETY: poll receives one initialized entry for the caller-owned stream.
            let count =
                unsafe { libc::poll(&mut entry, 1, milliseconds.min(i32::MAX as u128) as i32) };
            if count > 0 {
                if entry.revents & libc::POLLNVAL != 0 {
                    return Err(refused());
                }
                remaining(deadline)?;
                return Ok(());
            }
            if count < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                return Err(refused());
            }
            continue;
        };

        if client_peer_disconnected(client_stream) {
            return Err(client_disconnected());
        }
        let mut entries = [
            libc::pollfd {
                fd,
                events,
                revents: 0,
            },
            libc::pollfd {
                fd: client_stream.as_raw_fd(),
                events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
                revents: 0,
            },
        ];
        // SAFETY: both entries are initialized for caller-owned streams.
        let count = unsafe {
            libc::poll(
                entries.as_mut_ptr(),
                2,
                milliseconds.min(i32::MAX as u128) as i32,
            )
        };
        if count > 0 {
            if entries[1].revents != 0 {
                if entries[1].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
                    || client_peer_disconnected(client_stream)
                {
                    return Err(client_disconnected());
                }
                // If unexpected readable bytes are buffered on the client socket while waiting,
                // keep waiting on the owner fd without spinning on POLLIN.
                if entries[0].revents == 0 {
                    return wait_io(fd, events, deadline);
                }
            }
            if entries[0].revents != 0 {
                if entries[0].revents & libc::POLLNVAL != 0 {
                    return Err(refused());
                }
                remaining(deadline)?;
                return Ok(());
            }
            continue;
        }
        if count < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err(refused());
        }
    }
}
fn receive(
    stream: &UnixStream,
    bytes: &mut [u8],
    deadline: Instant,
) -> Result<usize, CandidateError> {
    receive_checked(stream, bytes, deadline, None)
}
fn receive_checked(
    stream: &UnixStream,
    bytes: &mut [u8],
    deadline: Instant,
    client: Option<&UnixStream>,
) -> Result<usize, CandidateError> {
    loop {
        wait_io_checked(stream.as_raw_fd(), libc::POLLIN, deadline, client)?;
        // SAFETY: bytes is writable for its length, and the stream owns the FD.
        // MSG_DONTWAIT prevents a readiness race from escaping the deadline.
        let count = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if count >= 0 {
            remaining(deadline)?;
            return Ok(count as usize);
        }
        if !matches!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ) {
            return Err(refused());
        }
    }
}
pub(in crate::provider::graph) fn read<T: DeserializeOwned>(
    stream: &mut UnixStream,
    budget: Duration,
    limit: usize,
) -> Result<T, CandidateError> {
    read_checked(stream, budget, limit, None)
}
pub(super) fn read_checked<T: DeserializeOwned>(
    stream: &mut UnixStream,
    budget: Duration,
    limit: usize,
    client: Option<&UnixStream>,
) -> Result<T, CandidateError> {
    let deadline = Instant::now() + budget;
    let value = read_frame_checked(stream, deadline, limit, client)?;
    if receive_checked(stream, &mut [0], deadline, client)? != 0 {
        return Err(refused());
    }
    Ok(value)
}

/// An extension keeps its request stream open after the frame so a peer close
/// unambiguously cancels that attempt. Other requests still end in EOF.
pub(super) fn read_request(
    stream: &UnixStream,
    budget: Duration,
) -> Result<WireRequest, CandidateError> {
    let deadline = Instant::now() + budget;
    let request: WireRequest = read_frame(stream, deadline, APPEND_REQUEST_LIMIT)?;
    if request.keeps_write_open() && request.exclusive() {
        return Ok(request);
    }
    if request.version != 1 || receive(stream, &mut [0], deadline)? != 0 {
        return Err(refused());
    }
    Ok(request)
}

fn read_frame<T: DeserializeOwned>(
    stream: &UnixStream,
    deadline: Instant,
    limit: usize,
) -> Result<T, CandidateError> {
    read_frame_checked(stream, deadline, limit, None)
}
fn read_frame_checked<T: DeserializeOwned>(
    stream: &UnixStream,
    deadline: Instant,
    limit: usize,
    client: Option<&UnixStream>,
) -> Result<T, CandidateError> {
    let mut prefix = [0; 4];
    read_exact_checked(stream, &mut prefix, deadline, client)?;
    let length = u32::from_be_bytes(prefix) as usize;
    if length == 0 || length > limit {
        return Err(refused());
    }
    let mut bytes = Zeroizing::new(vec![0; length]);
    read_exact_checked(stream, &mut bytes, deadline, client)?;
    serde_json::from_slice(&bytes).map_err(|_| refused())
}
fn read_exact_checked(
    stream: &UnixStream,
    mut bytes: &mut [u8],
    deadline: Instant,
    client: Option<&UnixStream>,
) -> Result<(), CandidateError> {
    while !bytes.is_empty() {
        let n = receive_checked(stream, bytes, deadline, client)?;
        if n == 0 {
            return Err(refused());
        }
        bytes = &mut bytes[n..];
    }
    Ok(())
}
pub(in crate::provider::graph) fn write<T: Serialize>(
    stream: &mut UnixStream,
    value: &T,
    budget: Duration,
) -> Result<(), CandidateError> {
    write_bounded(stream, value, budget, REQUEST_LIMIT)?;
    stream.shutdown(Shutdown::Write).map_err(|_| refused())
}

pub(super) fn write_extension(
    stream: &UnixStream,
    request: &WireRequest,
    budget: Duration,
) -> Result<(), CandidateError> {
    if !request.keeps_write_open() || !request.exclusive() {
        return Err(refused());
    }
    write_bounded(stream, request, budget, APPEND_REQUEST_LIMIT)
}
/// [`write`] for a reply frame of up to `limit` bytes. A native authored command
/// reply carries two output streams of up to 1 MiB each in base64, beyond the
/// request bound (HACK-2742 review).
#[cfg(feature = "native-config-plan")]
pub(in crate::provider::graph) fn write_limited<T: Serialize>(
    stream: &mut UnixStream,
    value: &T,
    budget: Duration,
    limit: usize,
) -> Result<(), CandidateError> {
    write_bounded(stream, value, budget, limit)?;
    stream.shutdown(Shutdown::Write).map_err(|_| refused())
}

/// Send one marker byte ahead of any frame. An error means the byte was not
/// queued for the peer; a success means the peer will read it before anything
/// sent after it, even if this side then closes.
#[cfg(feature = "native-config-plan")]
pub(in crate::provider::graph) fn send_marker(
    stream: &UnixStream,
    marker: u8,
    budget: Duration,
) -> Result<(), CandidateError> {
    let deadline = Instant::now() + budget;
    loop {
        wait_io(stream.as_raw_fd(), libc::POLLOUT, deadline)?;
        // SAFETY: one readable byte, and the stream owns the FD. Nonblocking send
        // keeps the deadline; NOSIGNAL keeps a disconnect local.
        let n = unsafe {
            libc::send(
                stream.as_raw_fd(),
                (&marker as *const u8).cast(),
                1,
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if n == 1 {
            return Ok(());
        }
        if n < 0
            && matches!(
                std::io::Error::last_os_error().kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            )
        {
            continue;
        }
        return Err(refused());
    }
}

/// The peer's first byte, consumed, or `None` when the peer closed the stream
/// without sending one (an end of file, or a reset or disconnect with nothing
/// queued: queued bytes are always read before such an error is reported). A
/// timeout or any other failure is an error and proves nothing.
#[cfg(feature = "native-config-plan")]
pub(in crate::provider::graph) fn receive_marker(
    stream: &UnixStream,
    deadline: Instant,
) -> Result<Option<u8>, CandidateError> {
    loop {
        wait_io(stream.as_raw_fd(), libc::POLLIN, deadline)?;
        let mut byte = 0_u8;
        // SAFETY: one writable byte, and the stream owns the FD. MSG_DONTWAIT
        // keeps a readiness race within the deadline.
        let count = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_DONTWAIT,
            )
        };
        match count {
            1 => return Ok(Some(byte)),
            0 => return Ok(None),
            _ => match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ECONNRESET | libc::ENOTCONN | libc::EPIPE) => return Ok(None),
                Some(libc::EAGAIN | libc::EINTR) => continue,
                _ => return Err(refused()),
            },
        }
    }
}

pub(super) fn write_job<T: Serialize>(
    stream: &mut UnixStream,
    value: &T,
    budget: Duration,
) -> Result<(), CandidateError> {
    write_bounded(stream, value, budget, 4 * 1024 * 1024)?;
    stream.shutdown(Shutdown::Write).map_err(|_| refused())
}
fn write_bounded<T: Serialize>(
    stream: &UnixStream,
    value: &T,
    budget: Duration,
    limit: usize,
) -> Result<(), CandidateError> {
    // Serialize directly into a fixed allocation: no intermediate private JSON
    // Vec or reallocating frame. serde parser scratch is not covered by this.
    let mut frame = Zeroizing::new(vec![0; limit + 4]);
    let length = {
        let mut cursor = std::io::Cursor::new(&mut frame[4..]);
        serde_json::to_writer(&mut cursor, value).map_err(|_| refused())?;
        cursor.position() as usize
    };
    if length == 0 {
        return Err(refused());
    }
    frame[..4].copy_from_slice(&(length as u32).to_be_bytes());
    let frame = &frame[..length + 4];
    let deadline = Instant::now() + budget;
    let mut offset = 0;
    while offset < frame.len() {
        wait_io(stream.as_raw_fd(), libc::POLLOUT, deadline)?;
        let bytes = &frame[offset..];
        // SAFETY: the slice is readable for its length and the stream owns the FD.
        // Nonblocking send preserves the deadline; NOSIGNAL keeps disconnect local.
        let n = unsafe {
            libc::send(
                stream.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        if n < 0
            && matches!(
                std::io::Error::last_os_error().kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            )
        {
            continue;
        }
        if n <= 0 {
            return Err(refused());
        }
        remaining(deadline)?;
        offset += n as usize;
    }
    Ok(())
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;

/// Exclusive retirement guard shares the publisher's lock. Absence alone never
/// authorizes cleanup while a foreground owner can still publish or restore.
pub(in crate::provider::graph) struct Retired {
    root: PathBuf,
    identity: (u64, u64),
    lock_identity: (u64, u64),
    _lock: state::Lock,
}
impl Retired {
    /// Obtain the process identity only from the exact completed retirement.
    /// This does not infer ownership from pathname absence or PID death.
    pub fn publisher_process(
        &self,
        candidate: &Candidate,
        run: &str,
        owner_sha256: &str,
        complete_sha256: &str,
    ) -> Result<ProcessIdentity, CandidateError> {
        self.publisher_process_with_rebind(candidate, run, owner_sha256, complete_sha256, None)
    }

    pub fn publisher_process_with_rebind(
        &self,
        candidate: &Candidate,
        run: &str,
        owner_sha256: &str,
        complete_sha256: &str,
        device_rebind: Option<DeviceRebind>,
    ) -> Result<ProcessIdentity, CandidateError> {
        self.verify_recovery_with_rebind(
            candidate,
            run,
            owner_sha256,
            complete_sha256,
            device_rebind,
        )?;
        let intent: Retirement = state::read(&retirement_path(&self.root, owner_sha256))
            .map_err(|_| retirement_refused())?;
        let (socket_original, record_original) = verify_retirement(
            candidate,
            run,
            (owner_sha256, complete_sha256),
            &self.root,
            &self._lock,
            &intent,
            device_rebind,
        )?;
        if socket_original || record_original {
            return Err(retirement_refused());
        }
        self.verify()?;
        Ok(intent.owner.process)
    }

    pub fn acquire(candidate: &Candidate, run: &str) -> Result<Option<Self>, CandidateError> {
        super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
        let root = root(candidate, run)?;
        state::check_private_directory(&root)?;
        for name in ["control.sock", "owner.json"] {
            match fs::symlink_metadata(root.join(name)) {
                Ok(_) => return Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(refused()),
            }
        }
        let identity = id(&fs::symlink_metadata(&root).map_err(|_| refused())?);
        let lock_identity =
            id(&fs::symlink_metadata(root.join("operation.lock")).map_err(|_| refused())?);
        let lock = state::Lock::acquire_existing(&root)?;
        super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
        if lock.identity()? != lock_identity {
            return Err(refused());
        }
        let guard = Self {
            root,
            identity,
            lock_identity,
            _lock: lock,
        };
        guard.verify()?;
        Ok(Some(guard))
    }
    pub fn verify(&self) -> Result<(), CandidateError> {
        super::super::acknowledged_publisher::require_no_pending_missing_lock_root(&self.root)?;
        state::check_private_directory(&self.root)?;
        if id(&fs::symlink_metadata(&self.root).map_err(|_| refused())?) != self.identity
            || id(&fs::symlink_metadata(self.root.join("operation.lock")).map_err(|_| refused())?)
                != self.lock_identity
        {
            return Err(refused());
        }
        for name in ["control.sock", "owner.json"] {
            match fs::symlink_metadata(self.root.join(name)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(refused()),
            }
        }
        Ok(())
    }

    /// Bind completed recovery to the exact retired publisher while retaining
    /// this guard's lock. Current pathname absence alone is not recovery proof.
    pub fn verify_recovery(
        &self,
        candidate: &Candidate,
        run: &str,
        owner_sha256: &str,
        complete_sha256: &str,
    ) -> Result<(), CandidateError> {
        self.verify_recovery_with_rebind(candidate, run, owner_sha256, complete_sha256, None)
    }
    pub fn verify_recovery_with_rebind(
        &self,
        candidate: &Candidate,
        run: &str,
        owner_sha256: &str,
        complete_sha256: &str,
        device_rebind: Option<DeviceRebind>,
    ) -> Result<(), CandidateError> {
        self.verify()?;
        if !super::super::hex(owner_sha256, 64)
            || !super::super::hex(complete_sha256, 64)
            || root(candidate, run)? != self.root
        {
            return Err(retirement_refused());
        }
        let path = retirement_path(&self.root, owner_sha256);
        if metadata(&path.with_extension("pending"))?.is_some() {
            return Err(retirement_refused());
        }
        let intent: Retirement = state::read(&path).map_err(|_| retirement_refused())?;
        let (socket_original, record_original) = verify_retirement(
            candidate,
            run,
            (owner_sha256, complete_sha256),
            &self.root,
            &self._lock,
            &intent,
            device_rebind,
        )?;
        if socket_original || record_original {
            return Err(retirement_refused());
        }
        self.verify()
    }
}

/// A held publication lock and unchanged record prove the old owner cannot return.
pub(in crate::provider::graph) struct DeadOwner {
    pin: Pin,
    _lock: state::Lock,
}
impl DeadOwner {
    pub(in crate::provider::graph) fn acquire(
        candidate: &Candidate,
        run: &str,
    ) -> Result<Self, CandidateError> {
        Self::acquire_recovery(candidate, run, None, None)
    }
    pub(in crate::provider::graph) fn acquire_recovery(
        candidate: &Candidate,
        run: &str,
        device_rebind: Option<DeviceRebind>,
        host_boot_micros: Option<u64>,
    ) -> Result<Self, CandidateError> {
        super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
        let lock = state::Lock::acquire_existing(&root(candidate, run)?)?;
        super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
        let value = Self {
            pin: Pin::read_with_rebind(candidate, run, device_rebind)?,
            _lock: lock,
        };
        if let Some(rebind) = device_rebind {
            rebind.definitely_dead_before_boot(
                &value.pin.record.process,
                host_boot_micros.ok_or_else(refused)?,
            )?;
        }
        value.verify()?;
        Ok(value)
    }
    pub(in crate::provider::graph) fn verify(&self) -> Result<(), CandidateError> {
        super::super::acknowledged_publisher::require_no_pending_missing_lock_root(&self.pin.root)?;
        let pathname =
            fs::symlink_metadata(self.pin.root.join("operation.lock")).map_err(|_| refused())?;
        if !pathname.is_file()
            || pathname.nlink() != 1
            || !private(&pathname)
            || id(&pathname) != self._lock.identity()?
        {
            return Err(refused());
        }
        self.pin.verify_files()?;
        if identity::alive(self.pin.record.process.pid)? {
            return Err(refused());
        }
        Ok(())
    }
    pub(in crate::provider::graph) fn process(&self) -> &identity::ProcessIdentity {
        &self.pin.record.process
    }
    pub(in crate::provider::graph) fn verify_retirement_ready(&self) -> Result<(), CandidateError> {
        self.verify()?;
        let root = &self.pin.root;
        let metadata = fs::symlink_metadata(root.join("operation.lock")).map_err(|_| refused())?;
        if id(&metadata) != self._lock.identity()? {
            return Err(refused());
        }
        no_listener(&root.join("control.sock"))
    }
    pub(in crate::provider::graph) fn fingerprint(&self) -> String {
        format!("{:x}", crate::Hex(Sha256::digest(&self.pin.bytes)))
    }
    /// Retire this exact dead publication under the lock this guard holds. The
    /// immutable journal written first makes an interrupted rename resumable
    /// through [`resume_recovered_publisher`]. `verify_cleanup` is the caller's
    /// own proof, rechecked before each publication effect.
    pub(in crate::provider::graph) fn retire(
        &self,
        candidate: &Candidate,
        run: &str,
        expected_receipt: &str,
        verify_cleanup: &dyn Fn() -> Result<(), CandidateError>,
    ) -> Result<(), CandidateError> {
        self.verify_retirement_ready()?;
        retire_recovered_publisher_locked_fenced(
            candidate,
            run,
            &self.fingerprint(),
            expected_receipt,
            None,
            &self._lock,
            verify_cleanup,
        )
    }
}

/// Finish a publisher retirement that was interrupted between its two renames:
/// the control socket was already moved and the owner record is still in place.
/// Only the immutable journal of that exact record, for the exact expected
/// receipt, selects it; any other partial publication is refused unchanged.
pub(in crate::provider::graph) fn resume_recovered_publisher(
    candidate: &Candidate,
    run: &str,
    expected_receipt: &str,
    verify_cleanup: &dyn Fn() -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if !super::super::hex(expected_receipt, 64) {
        return Err(retirement_refused());
    }
    let root = root(candidate, run)?;
    super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
    state::check_private_directory(&root).map_err(|_| retirement_refused())?;
    let lock = state::Lock::acquire_existing(&root).map_err(|_| retirement_refused())?;
    super::super::acknowledged_publisher::require_no_pending_missing_lock(candidate, run)?;
    if metadata(&root.join("control.sock"))?.is_some() {
        return Err(retirement_refused());
    }
    let record = metadata(&root.join("owner.json"))?.ok_or_else(retirement_refused)?;
    if !record.is_file() || !private(&record) || record.nlink() != 1 || record.len() > 8192 {
        return Err(retirement_refused());
    }
    let bytes = fs::read(root.join("owner.json")).map_err(|_| retirement_refused())?;
    let owner = format!("{:x}", crate::Hex(Sha256::digest(&bytes)));
    if metadata(&retirement_path(&root, &owner))?.is_none() {
        return Err(retirement_refused());
    }
    retire_recovered_publisher_locked_fenced(
        candidate,
        run,
        &owner,
        expected_receipt,
        None,
        &lock,
        verify_cleanup,
    )
}

/// Legacy Compose and authored clients half-close as part of framing. Watch the peer's
/// read side so a request EOF does not cancel an active operation.
pub(in crate::provider::graph) struct ClientWatch {
    queue: OwnedFd,
}
impl ClientWatch {
    pub fn half_closed(stream: &UnixStream) -> Result<Self, CandidateError> {
        // SAFETY: kqueue creates a new owned descriptor or reports failure.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(refused());
        }
        // SAFETY: the successful kqueue call transfers this descriptor to OwnedFd.
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: fd remains owned by queue for this fcntl operation.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(refused());
        }
        let change = libc::kevent {
            ident: stream.as_raw_fd() as usize,
            filter: libc::EVFILT_WRITE,
            flags: libc::EV_ADD | libc::EV_ENABLE,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: changelist is initialized; the kernel copies it before return.
        if unsafe { libc::kevent(fd, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
            return Err(refused());
        }
        Ok(Self { queue })
    }
    pub fn disconnected(&self) -> bool {
        // SAFETY: kevent writes at most one initialized event to this local storage.
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: queue is owned; event and timeout remain live for this call.
        let count = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                std::ptr::null(),
                0,
                &mut event,
                1,
                &timeout,
            )
        };
        count < 0
            || (count == 1
                && (event.filter != libc::EVFILT_WRITE
                    || event.flags & (libc::EV_EOF | libc::EV_ERROR) != 0))
    }
}

/// An open extension stream carries exactly one request. EOF or unexpected
/// additional bytes cancel the effect without touching the rest of the run.
pub(in crate::provider::graph) struct AppendClientWatch {
    stream: UnixStream,
}
impl AppendClientWatch {
    pub fn new(stream: &UnixStream) -> Result<Self, CandidateError> {
        Ok(Self {
            stream: stream.try_clone().map_err(|_| refused())?,
        })
    }
    pub fn disconnected(&self) -> bool {
        let mut byte = 0u8;
        // SAFETY: the descriptor is owned and byte is writable for one byte.
        let count = unsafe {
            libc::recv(
                self.stream.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        count >= 0
            || !matches!(
                std::io::Error::last_os_error().kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            )
    }
}
