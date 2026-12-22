//! One anonymous socket. Resolve credentials in the caller, send a bounded
//! private frame, and require an explicit grant after the worker validates
//! the journal. Neither stdin from the user nor a launch record can grant it.
use super::{
    Journal,
    format::{Meta, command_id},
    request::Failure,
    route::Launch,
    supervisor,
    writer::Writer,
};
use crate::process::{self, interrupted_exit};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    io::{self, Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Command, Stdio},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

pub(crate) const ARG: &str = "--hack-background-supervisor-v1";
const LIMIT: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
pub(super) struct Input {
    generation: String,
    command_id: String,
    fingerprint: String,
    launch_hash: [u8; 32],
    pub env: BTreeMap<String, String>,
    pub redact: Vec<String>,
}
impl Drop for Input {
    fn drop(&mut self) {
        self.redact.zeroize();
        for value in self.env.values_mut() {
            value.zeroize()
        }
    }
}

pub(super) fn prepare(
    meta: &Meta,
    launch: &[u8],
    env: BTreeMap<String, String>,
    redact: Vec<String>,
) -> Result<Zeroizing<Vec<u8>>, Failure> {
    let data = Input {
        generation: meta.generation.clone(),
        command_id: meta.command_id.clone(),
        fingerprint: meta.fingerprint.clone(),
        launch_hash: Sha256::digest(launch).into(),
        env,
        redact,
    };
    let bytes = Zeroizing::new(serde_json::to_vec(&data).map_err(|_| Failure::private())?);
    if bytes.len() > LIMIT {
        return Err(Failure::new(
            "E_USAGE",
            "The selected environment is too large to deliver to the background command.",
        ));
    }
    Ok(bytes)
}

fn start(
    pid: &mut Option<u32>,
    journal: &Journal,
    input: &[u8],
    signal: &AtomicUsize,
    verify: &impl Fn() -> bool,
) -> io::Result<bool> {
    let (mut parent, worker) = UnixStream::pair()?;
    parent.set_write_timeout(Some(TIMEOUT))?;
    parent.set_read_timeout(Some(TIMEOUT))?;
    let exe = env::current_exe()?;
    let mut command = Command::new(exe);
    command
        .env_clear()
        .current_dir(&journal.path)
        .args([ARG, &journal.meta.command_id])
        .stdin(Stdio::from(OwnedFd::from(worker)))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    process::session(&mut command);
    let mut child = command.spawn()?;
    *pid = Some(child.id());
    drop(command);
    let grant = (|| -> io::Result<()> {
        parent.write_all(&(input.len() as u32).to_be_bytes())?;
        parent.write_all(input)?;
        let mut ready = [0; 1];
        parent.read_exact(&mut ready)?;
        journal.current()?;
        if ready != [1] || !verify() || interrupted_exit(signal).is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        parent.write_all(&[2])
    })();
    drop(parent);
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(10) {
        if let Some(Some(owner)) = journal.owner() {
            if owner.identity.pid != child.id() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if interrupted_exit(signal).is_some() {
                journal.mark_cancel()?;
            }
            return Ok(true);
        }
        if child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25))
    }
    grant?;
    Ok(false)
}

pub(super) fn launch(
    journal: &Journal,
    input: &[u8],
    signal: &AtomicUsize,
    verify: &impl Fn() -> bool,
) -> io::Result<bool> {
    let mut pid = None;
    if matches!(start(&mut pid, journal, input, signal, verify), Ok(true)) {
        return Ok(true);
    }
    // If the worker is late it must see this terminal record when it
    // acquires the lock. A worker that won the lock owns the result.
    let _lock = journal.recovery_lock(&AtomicUsize::new(0))?;
    if let Some(owner) = journal.owner().ok_or(io::ErrorKind::InvalidData)? {
        if Some(owner.identity.pid) != pid {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if interrupted_exit(signal).is_some() {
            journal.mark_cancel()?;
        }
        return Ok(true);
    }
    let events = journal.reconcile()?;
    if !events.iter().any(|e| e.ended()) {
        let mut writer = Writer::new(journal, &events)?;
        supervisor::early(
            journal,
            &mut writer,
            "unknown",
            "supervisor_failed_to_start",
        )?;
    }
    Ok(false)
}

fn incoming() -> Option<UnixStream> {
    // SAFETY: duplicate stdin without taking ownership of the original.
    // Check AF_UNIX on the duplicate before transferring any private data.
    let fd = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return None;
    }
    // SAFETY: fcntl returned a new descriptor, now exclusively owned.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    if !stream.peer_addr().ok()?.is_unnamed() || !stream.local_addr().ok()?.is_unnamed() {
        return None;
    }
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    Some(stream)
}

pub(crate) fn worker(id: &str) -> Option<()> {
    if !command_id(id) {
        return None;
    }
    let signal = supervisor::Signals::new().ok()?;
    let mut stream = incoming()?;
    let mut size = [0u8; 4];
    stream.read_exact(&mut size).ok()?;
    let len = u32::from_be_bytes(size) as usize;
    if !(1..=LIMIT).contains(&len) {
        return None;
    }
    let mut bytes = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut bytes).ok()?;
    let input: Input = serde_json::from_slice(&bytes).ok()?;
    drop(bytes);
    let cwd = env::current_dir().ok()?;
    let journal = Journal::load(cwd.parent()?, id).ok()?;
    if cwd != journal.path
        || input.command_id != id
        || input.generation != journal.meta.generation
        || input.fingerprint != journal.meta.fingerprint
        || input.redact.len() as u64 != journal.meta.redaction.values
    {
        return None;
    }
    let record = super::files::entry(&cwd.join("launch.json"), &journal.dir)??;
    if input.launch_hash != <[u8; 32]>::from(Sha256::digest(record.contents())) {
        return None;
    }
    let launch: Launch = serde_json::from_slice(record.contents()).ok()?;
    if launch.cwd.parent()?.to_str()? != journal.meta.project_root
        || !matches!(launch.cwd.file_name()?.to_str()?, ".hack" | ".dev")
    {
        return None;
    }
    journal.current().ok()?;
    stream.write_all(&[1]).ok()?;
    let mut consent = [0; 1];
    stream.read_exact(&mut consent).ok()?;
    if consent != [2] {
        return None;
    }
    drop(stream);
    record.unchanged()?;
    supervisor::run(&journal, &launch, &input, &signal).ok()
}
