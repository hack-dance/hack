//! Native `hack-vm-protocol` v2 guest-agent transport for `hack-vmm`.
//!
//! Replaces SmolVM's legacy length-prefixed JSON protocol (`vm_exec` / `Ping`)
//! with Hack's typed binary framed RPC over `AF_VSOCK` (`agent.sock`).
//! Every operation enforces a strict caller deadline and bounded output reads,
//! never auto-starting a VM on connect failure.

use super::agent::{
    ExecFailure, GUEST_EXEC_TIMED_OUT, GUEST_IDENTITY_REFUSED, GUEST_PATH, ReclaimMode,
    SettledExec, connect_until,
};
use crate::CandidateError;
use hack_vm_protocol::client::{GuestClient, MemoryStats, Session};
use hack_vm_protocol::{
    CAP_BOOTSTRAP, CAP_MEMORY, CAP_POWER, Error, Handle, Message, Request, Response, Stream,
};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CAPTURED_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_ARGV_ELEMENT_BYTES: usize = 4096;
/// `hack-vm-protocol` caps `Request::Start.argv` at `List<Text<4096>, 128>`.
/// Reserve 4 slots for the launcher argv (`/bin/sh -c <SCRIPT_LAUNCHER> hack-local`).
const MAX_DIRECT_ARGS: usize = 128 - 4;
const POLL_INITIAL: Duration = Duration::from_millis(1);
const POLL_MAX: Duration = Duration::from_millis(10);
const ADMIT_LOCK_FILE: &str = ".agent-v2-admit.lock";
const INITIAL_HANDLE_ID: u128 = 0x100;
const FULL_RETRY_INITIAL: Duration = Duration::from_millis(10);
const FULL_RETRY_MAX: Duration = Duration::from_millis(50);

// Read exactly the script bytes from the pipe without over-reading caller stdin
// or falling back to byte-at-a-time syscalls (`dd bs=1`). Requesting `bs="$rem" count=1`
// performs a single raw read(2) capped at the remaining script bytes, looping only on
// short pipe reads so caller stdin immediately following the script stays intact.
const SCRIPT_LAUNCHER: &str = r#"IFS= read -r size || exit 1
LC_ALL=C
script=''
rem=$size
while [ "$rem" -gt 0 ]; do
  chunk=$(dd bs="$rem" count=1 2>/dev/null && printf .) || exit 1
  chunk=${chunk%.}
  [ -n "$chunk" ] || exit 1
  script="$script$chunk"
  rem=$((rem - ${#chunk}))
done
[ "${#script}" -eq "$size" ] || exit 1
unset LC_ALL
exec /bin/sh -c "$script" "$0" "$@"
"#;

static FALLBACK_COUNTERS: OnceLock<Mutex<HashMap<String, u128>>> = OnceLock::new();

fn protocol_uncertain(message: impl Into<crate::ErrorMessage>) -> CandidateError {
    CandidateError::new("agent_protocol_uncertain", message)
}

fn shell_quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn embed_args_in_script(script: &str, arguments: &[&str]) -> String {
    let extra: usize = arguments.iter().map(|a| a.len() + 4).sum();
    let mut out = String::with_capacity(8 + extra + script.len());
    out.push_str("set --");
    for arg in arguments {
        out.push(' ');
        out.push_str(&shell_quote(arg));
    }
    out.push('\n');
    out.push_str(script);
    out
}

fn acquire_admit_file(
    socket_path: &Path,
    deadline: Instant,
) -> Result<Option<File>, CandidateError> {
    let Some(dir) = socket_path.parent() else {
        return Ok(None);
    };
    let lock_path = dir.join(ADMIT_LOCK_FILE);
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            return Ok(None);
        }
        Err(_) => {
            return Err(protocol_uncertain(
                "Cannot open guest agent admission lock.",
            ));
        }
    };
    let meta = file
        .metadata()
        .map_err(|_| protocol_uncertain("Cannot stat guest agent admission lock."))?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != uid {
        return Err(protocol_uncertain(
            "Guest agent admission lock failed ownership verification.",
        ));
    }
    loop {
        // SAFETY: `file.as_raw_fd()` is a live descriptor owned by `file`.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(file));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if err.kind() == std::io::ErrorKind::WouldBlock {
            let _ = remaining_until(deadline, "Guest command admission lock deadline exceeded.")?;
            thread::sleep(Duration::from_millis(1));
            continue;
        }
        return Err(protocol_uncertain(
            "Cannot acquire guest agent admission lock.",
        ));
    }
}

fn bump_handle_in_file(
    file: &mut File,
    boot: &str,
    incarnation: &str,
) -> Result<Handle, CandidateError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|_| protocol_uncertain("Cannot read guest agent handle state."))?;
    let mut raw = String::new();
    Read::by_ref(file)
        .take(128)
        .read_to_string(&mut raw)
        .map_err(|_| protocol_uncertain("Cannot read guest agent handle state."))?;
    let previous = raw
        .trim()
        .split_once(' ')
        .filter(|(stored_inc, _)| *stored_inc == incarnation)
        .and_then(|(_, hex)| u128::from_str_radix(hex, 16).ok());
    let next = match previous {
        Some(last) => last
            .checked_add(1)
            .ok_or_else(|| protocol_uncertain("Guest agent handle counter exhausted."))?,
        None => INITIAL_HANDLE_ID,
    };
    let line = format!("{incarnation} {next:032x}\n");
    file.seek(SeekFrom::Start(0))
        .map_err(|_| protocol_uncertain("Cannot persist guest agent handle state."))?;
    file.write_all(line.as_bytes())
        .map_err(|_| protocol_uncertain("Cannot persist guest agent handle state."))?;
    file.set_len(line.len() as u64)
        .map_err(|_| protocol_uncertain("Cannot persist guest agent handle state."))?;
    Ok(Handle {
        boot: boot.to_owned(),
        incarnation: incarnation.to_owned(),
        id: format!("{next:032x}"),
    })
}

fn bump_handle_fallback(boot: &str, incarnation: &str) -> Result<Handle, CandidateError> {
    let map = FALLBACK_COUNTERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = guard
        .entry(incarnation.to_owned())
        .or_insert(INITIAL_HANDLE_ID - 1);
    *entry = entry
        .checked_add(1)
        .ok_or_else(|| protocol_uncertain("Guest agent handle counter exhausted."))?;
    let next = *entry;
    Ok(Handle {
        boot: boot.to_owned(),
        incarnation: incarnation.to_owned(),
        id: format!("{next:032x}"),
    })
}

/// Build the `Request::Start` `argv` and `stdin` payload and validate that the complete encoded
/// `Request::Start` frame fits within `session.max_frame`.
///
/// Fast path: when `script` fits within one protocol argv element (`<= 4096` bytes) and all
/// `arguments` fit directly (`<= 124` args, each `<= 4096` bytes), invoke
/// `["/bin/sh", "-c", script, "hack-local", ...arguments]` directly with raw `input` on `stdin`.
/// This avoids spawning the 3-process `SCRIPT_LAUNCHER` (`sh -> dd -> exec sh`) trampoline for
/// normal guest commands.
///
/// Fallback path: oversized scripts (`> 4096` B) or oversized/high-count arguments (such as
/// `relay-batch.sh` passing `relay.sh` as `$1`) use `SCRIPT_LAUNCHER` with
/// `<script_len>\n<script><input>` on `stdin` (and a POSIX-quoted `set -- ...` preamble when
/// arguments exceed protocol limits) so every wire `argv` element stays strictly within
/// `List<Text<4096>, 128>` in one `Start` RPC.
fn prepare_launcher_payload(
    session: &Session<'_>,
    script: &str,
    arguments: &[&str],
    input: Option<&str>,
) -> Result<(Vec<String>, Vec<u8>), CandidateError> {
    if script.contains('\0') || arguments.iter().any(|a| a.contains('\0')) {
        return Err(CandidateError::new(
            "guest_command_invalid",
            "Guest script or argument contains a NUL byte.",
        ));
    }

    let embed_args = arguments.len() > MAX_DIRECT_ARGS
        || arguments.iter().any(|a| a.len() > MAX_ARGV_ELEMENT_BYTES);
    let use_direct_argv = !embed_args && script.len() <= MAX_ARGV_ELEMENT_BYTES;
    let embedded_storage;
    let (script, arguments): (&str, &[&str]) = if embed_args {
        embedded_storage = embed_args_in_script(script, arguments);
        (&embedded_storage, &[])
    } else {
        (script, arguments)
    };

    let mut argv = Vec::with_capacity(4 + arguments.len());
    argv.push("/bin/sh".to_owned());
    argv.push("-c".to_owned());
    argv.push(if use_direct_argv {
        script.to_owned()
    } else {
        SCRIPT_LAUNCHER.to_owned()
    });
    argv.push("hack-local".to_owned());
    for arg in arguments {
        argv.push((*arg).to_owned());
    }

    // Encode a probe Start request with empty stdin and a fixed-width handle ID to count all
    // wire frame overhead and validate argv separately before allocating or sending stdin.
    let probe_req = Request::Start {
        handle: Handle {
            boot: session.boot.clone(),
            incarnation: session.incarnation.clone(),
            id: format!("{INITIAL_HANDLE_ID:032x}"),
        },
        argv: argv.clone(),
        env: vec![("PATH".to_owned(), GUEST_PATH.to_owned())],
        cwd: "/".to_owned(),
        stdin: Vec::new(),
    };
    let mut metadata = Vec::new();
    probe_req.encode(&mut metadata, 1, true).map_err(|err| {
        if err == Error::Size {
            CandidateError::new(
                "guest_command_too_large",
                "Guest command metadata exceeds protocol argument or frame limits.",
            )
        } else {
            protocol_uncertain(format!("Invalid hack-vm-agent Start metadata: {err:?}"))
        }
    })?;

    let input = input.unwrap_or_default();
    if use_direct_argv {
        if metadata.len().saturating_add(input.len()) > session.max_frame as usize {
            return Err(CandidateError::new(
                "guest_command_too_large",
                "Guest script and stdin exceed the negotiated Start frame limit (64 KiB maximum, including command metadata).",
            ));
        }
        return Ok((argv, input.as_bytes().to_vec()));
    }

    let script_len = format!("{}\n", script.len());
    let stdin_len = script_len
        .len()
        .saturating_add(script.len())
        .saturating_add(input.len());
    if metadata.len().saturating_add(stdin_len) > session.max_frame as usize {
        return Err(CandidateError::new(
            "guest_command_too_large",
            "Guest script and stdin exceed the negotiated Start frame limit (64 KiB maximum, including command metadata).",
        ));
    }

    let mut stdin = Vec::with_capacity(stdin_len);
    stdin.extend_from_slice(script_len.as_bytes());
    stdin.extend_from_slice(script.as_bytes());
    stdin.extend_from_slice(input.as_bytes());
    Ok((argv, stdin))
}

enum AdmitStartOutcome {
    Reply(Handle, Response),
    PreSendErr(CandidateError),
    SendErr(CandidateError),
}

/// Serialize `Request::Start` handle allocation and submission across threads and host
/// processes talking to `socket_path` so handles arrive at `hack-vm-agent` in strictly
/// increasing `u128` order per incarnation, while allowing command execution to proceed in
/// parallel once `Start` returns.
fn admit_start(
    socket_path: &Path,
    session: &mut Session<'_>,
    argv: Vec<String>,
    stdin_bytes: Vec<u8>,
    deadline: Instant,
) -> AdmitStartOutcome {
    let mut full_delay = FULL_RETRY_INITIAL;
    loop {
        if remaining_until(deadline, "Guest command execution deadline exceeded.").is_err() {
            return AdmitStartOutcome::PreSendErr(protocol_uncertain(
                "Guest command execution deadline exceeded.",
            ));
        }
        let mut lock_file = match acquire_admit_file(socket_path, deadline) {
            Ok(file) => file,
            Err(err) => return AdmitStartOutcome::PreSendErr(err),
        };
        let handle = match lock_file.as_mut() {
            Some(file) => match bump_handle_in_file(file, &session.boot, &session.incarnation) {
                Ok(handle) => handle,
                Err(err) => return AdmitStartOutcome::PreSendErr(err),
            },
            None => match bump_handle_fallback(&session.boot, &session.incarnation) {
                Ok(handle) => handle,
                Err(err) => return AdmitStartOutcome::PreSendErr(err),
            },
        };
        let start_req = Request::Start {
            handle: handle.clone(),
            argv: argv.clone(),
            env: vec![("PATH".to_owned(), GUEST_PATH.to_owned())],
            cwd: "/".to_owned(),
            stdin: stdin_bytes.clone(),
        };
        let reply = session.execute(&start_req);
        // Release the admission lock immediately after Start returns so all commands run concurrently.
        drop(lock_file);
        match reply {
            Ok(Response::Full {}) => {
                let Ok(rem) = remaining_until(deadline, "Guest agent job table full.") else {
                    return AdmitStartOutcome::PreSendErr(protocol_uncertain(
                        "Guest agent job table remained full past deadline.",
                    ));
                };
                thread::sleep(full_delay.min(rem));
                full_delay = (full_delay * 2).min(FULL_RETRY_MAX);
            }
            Ok(resp) => return AdmitStartOutcome::Reply(handle, resp),
            Err(err) => {
                return AdmitStartOutcome::SendErr(protocol_uncertain(format!(
                    "hack-vm-agent failed to start command: {err:?}"
                )));
            }
        }
    }
}

fn remaining_until(deadline: Instant, msg: &'static str) -> Result<Duration, CandidateError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| protocol_uncertain(msg))
}

/// Probe guest agent readiness using `hack-vm-protocol` `Hello` + `Facts`.
pub(super) fn ping(path: &Path, timeout: Duration) -> Result<(), CandidateError> {
    let deadline = Instant::now() + timeout;
    let stream = connect_until(path, deadline)?;
    let rem = remaining_until(deadline, "Guest ping deadline exceeded.")?;
    Session::ready(&stream, rem).map_err(|err| {
        protocol_uncertain(format!(
            "hack-vm-agent handshake failed over guest socket: {err:?}"
        ))
    })?;
    Ok(())
}

/// Execute a shell command inside the `hack-vmm` guest via `hack-vm-protocol` `Start`/`Inspect`/`Output`/`Release`.
pub(super) fn exec_input_until(
    path: &Path,
    script: &str,
    arguments: &[&str],
    background: bool,
    input: Option<&str>,
    deadline: Instant,
) -> Result<String, CandidateError> {
    exec_input_tracked_until(path, script, arguments, background, input, deadline)
        .map_err(ExecFailure::cause)
}

/// Hello and Facts cannot launch work. A Full reply rejects admission before
/// the job table changes. Any loss of a Start reply is unconfirmed.
pub(super) fn exec_input_tracked_until(
    path: &Path,
    script: &str,
    arguments: &[&str],
    background: bool,
    input: Option<&str>,
    deadline: Instant,
) -> Result<String, ExecFailure> {
    if script.contains('\0') || arguments.iter().any(|a| a.contains('\0')) {
        return Err(ExecFailure::BeforeStart(CandidateError::new(
            "guest_command_invalid",
            "Guest script or argument contains a NUL byte.",
        )));
    }

    let stream = connect_until(path, deadline).map_err(ExecFailure::BeforeStart)?;
    let rem = remaining_until(deadline, "Guest exec handshake deadline exceeded.")
        .map_err(ExecFailure::BeforeStart)?;
    let mut session = Session::ready(&stream, rem).map_err(|err| {
        ExecFailure::BeforeStart(protocol_uncertain(format!(
            "hack-vm-agent session handshake failed: {err:?}"
        )))
    })?;

    let (argv, stdin_bytes) = prepare_launcher_payload(&session, script, arguments, input)
        .map_err(ExecFailure::BeforeStart)?;
    let (handle, start_reply) = match admit_start(path, &mut session, argv, stdin_bytes, deadline) {
        AdmitStartOutcome::Reply(handle, reply) => (handle, reply),
        AdmitStartOutcome::PreSendErr(err) => return Err(ExecFailure::BeforeStart(err)),
        AdmitStartOutcome::SendErr(err) => return Err(ExecFailure::Unconfirmed(err)),
    };

    finish_exec(session, handle, start_reply, background, deadline)
        .map_err(ExecFailure::Unconfirmed)
}

fn finish_exec(
    mut session: Session<'_>,
    handle: Handle,
    start_reply: Response,
    background: bool,
    deadline: Instant,
) -> Result<String, CandidateError> {
    if background {
        return match start_reply {
            Response::Running {} => Ok(String::new()),
            Response::Exited { code: 0 } => {
                let _ = session.execute(&Request::Release { handle });
                Ok(String::new())
            }
            Response::SpawnFailed {} => {
                let _ = session.execute(&Request::Release { handle });
                Err(CandidateError::new(
                    "guest_command_failed",
                    "Guest background command failed to spawn.",
                ))
            }
            other => {
                let _ = session.execute(&Request::Release { handle });
                Err(protocol_uncertain(format!(
                    "Unexpected hack-vm-agent response for background command: {other:?}"
                )))
            }
        };
    }

    let mut poll_delay = POLL_INITIAL;
    let terminal = match start_reply {
        Response::Exited { code } => Some(Ok(code)),
        Response::Signaled { signal } => Some(Err(signal)),
        Response::Running {} => None,
        Response::SpawnFailed {} => {
            let _ = session.execute(&Request::Release { handle });
            return Err(CandidateError::new(
                "guest_command_failed",
                "Guest command failed to spawn.",
            ));
        }
        other => {
            let _ = session.execute(&Request::Release { handle });
            return Err(protocol_uncertain(format!(
                "Unexpected hack-vm-agent Start response: {other:?}"
            )));
        }
    };

    let outcome = match terminal {
        Some(result) => result,
        None => loop {
            let _ = remaining_until(deadline, "Guest command execution deadline exceeded.")?;
            thread::sleep(poll_delay);
            poll_delay = (poll_delay * 2).min(POLL_MAX);
            match session.execute(&Request::Inspect {
                handle: handle.clone(),
            }) {
                Ok(Response::Running {}) => continue,
                Ok(Response::Exited { code }) => break Ok(code),
                Ok(Response::Signaled { signal }) => break Err(signal),
                Ok(Response::SpawnFailed {}) => {
                    let _ = session.execute(&Request::Release { handle });
                    return Err(CandidateError::new(
                        "guest_command_failed",
                        "Guest command failed to spawn.",
                    ));
                }
                Ok(other) => {
                    let _ = session.execute(&Request::Release { handle });
                    return Err(protocol_uncertain(format!(
                        "Unexpected hack-vm-agent Inspect response: {other:?}"
                    )));
                }
                Err(err) => {
                    return Err(protocol_uncertain(format!(
                        "hack-vm-agent Inspect failed: {err:?}"
                    )));
                }
            }
        },
    };

    // An acknowledged identity refusal must survive even if output is unavailable.
    // A resumed stop can treat an uncertain or generic command failure as a quiesce stall.
    if outcome.map(i64::from) == Ok(GUEST_IDENTITY_REFUSED) {
        let _ = session.execute(&Request::Release { handle });
        return Err(CandidateError::new(
            "guest_identity_mismatch",
            "Guest owner, boot or engine identity does not match the receipt; phase retained. Guest output omitted.",
        ));
    }

    let stdout_bytes = read_stream_bounded(&mut session, &handle, Stream::Stdout, deadline)?;
    let _ = session.execute(&Request::Release { handle });

    match outcome {
        Ok(0) => String::from_utf8(stdout_bytes)
            .map_err(|_| protocol_uncertain("Guest command returned non-UTF-8 stdout.")),
        Ok(code) => Err(CandidateError::new(
            "guest_command_failed",
            format!("Guest command exited with status {code}."),
        )),
        Err(signal) => Err(protocol_uncertain(format!(
            "Guest command terminated by signal {signal}."
        ))),
    }
}

/// Execute a synchronous guest script over `hack-vm-protocol` v2 while preserving the
/// [`SettledExec`] distinction between proven pre-send failure (`NotSent`), confirmed normal
/// exit (`CompletedOk` / `CompletedFailed` / `IdentityMismatch`), and uncertain outcomes
/// (`Uncertain`) such as timeouts, disconnects, signals, or exit 124.
pub(super) fn exec_settled_until(
    path: &Path,
    script: &str,
    arguments: &[&str],
    deadline: Instant,
) -> SettledExec {
    if script.contains('\0') || arguments.iter().any(|a| a.contains('\0')) {
        return SettledExec::NotSent;
    }
    let Ok(stream) = connect_until(path, deadline) else {
        return SettledExec::NotSent;
    };
    let Ok(rem) = remaining_until(deadline, "Guest settled exec handshake deadline exceeded.")
    else {
        return SettledExec::NotSent;
    };
    let Ok(mut session) = Session::ready(&stream, rem) else {
        return SettledExec::NotSent;
    };
    let Ok((argv, stdin_bytes)) = prepare_launcher_payload(&session, script, arguments, None)
    else {
        return SettledExec::NotSent;
    };

    let (handle, start_reply) = match admit_start(path, &mut session, argv, stdin_bytes, deadline) {
        AdmitStartOutcome::Reply(handle, reply) => (handle, reply),
        AdmitStartOutcome::PreSendErr(_) => return SettledExec::NotSent,
        AdmitStartOutcome::SendErr(_) => return SettledExec::Uncertain,
    };

    let mut poll_delay = POLL_INITIAL;
    let code = match start_reply {
        Response::Exited { code } => code,
        Response::SpawnFailed {} => {
            let _ = session.execute(&Request::Release { handle });
            return SettledExec::NotSent;
        }
        Response::Running {} => loop {
            if remaining_until(deadline, "Guest settled exec deadline exceeded.").is_err() {
                return SettledExec::Uncertain;
            }
            thread::sleep(poll_delay);
            poll_delay = (poll_delay * 2).min(POLL_MAX);
            match session.execute(&Request::Inspect {
                handle: handle.clone(),
            }) {
                Ok(Response::Running {}) => continue,
                Ok(Response::Exited { code }) => break code,
                Ok(Response::SpawnFailed {}) => {
                    let _ = session.execute(&Request::Release { handle });
                    return SettledExec::NotSent;
                }
                Ok(Response::Signaled { .. }) => {
                    let _ = session.execute(&Request::Release { handle });
                    return SettledExec::Uncertain;
                }
                Ok(_) | Err(_) => return SettledExec::Uncertain,
            }
        },
        Response::Signaled { .. } => {
            let _ = session.execute(&Request::Release { handle });
            return SettledExec::Uncertain;
        }
        _ => return SettledExec::Uncertain,
    };

    let exit_code = i64::from(code);
    if exit_code == GUEST_IDENTITY_REFUSED {
        let _ = session.execute(&Request::Release { handle });
        return SettledExec::IdentityMismatch;
    }

    let stdout_result = read_stream_bounded(&mut session, &handle, Stream::Stdout, deadline);
    let _ = session.execute(&Request::Release { handle });
    if Instant::now() >= deadline {
        return SettledExec::Uncertain;
    }
    if exit_code == 0 {
        let Ok(stdout_bytes) = stdout_result else {
            return SettledExec::Uncertain;
        };
        return match String::from_utf8(stdout_bytes) {
            Ok(stdout) => SettledExec::CompletedOk(stdout),
            Err(_) => SettledExec::Uncertain,
        };
    }
    if (1..=127).contains(&exit_code) && exit_code != GUEST_EXEC_TIMED_OUT {
        SettledExec::CompletedFailed(exit_code)
    } else {
        SettledExec::Uncertain
    }
}

fn read_stream_bounded(
    session: &mut Session<'_>,
    handle: &Handle,
    stream: Stream,
    deadline: Instant,
) -> Result<Vec<u8>, CandidateError> {
    let mut offset = 0u64;
    let mut out = Vec::new();
    loop {
        let _ = remaining_until(deadline, "Guest command output read deadline exceeded.")?;
        match session.execute(&Request::Output {
            handle: handle.clone(),
            stream,
            offset,
        }) {
            Ok(Response::Output {
                start_offset,
                bytes,
                eof,
                ..
            }) => {
                if start_offset < offset {
                    return Err(protocol_uncertain(
                        "Guest agent returned out-of-order output offset.",
                    ));
                }
                let remaining_cap = MAX_CAPTURED_OUTPUT_BYTES.saturating_sub(out.len());
                let take = bytes.len().min(remaining_cap);
                out.extend_from_slice(&bytes[..take]);
                offset = start_offset.saturating_add(bytes.len() as u64);
                if eof || bytes.is_empty() || out.len() >= MAX_CAPTURED_OUTPUT_BYTES {
                    return Ok(out);
                }
            }
            Ok(other) => {
                return Err(protocol_uncertain(format!(
                    "Unexpected hack-vm-agent Output response: {other:?}"
                )));
            }
            Err(err) => {
                return Err(protocol_uncertain(format!(
                    "hack-vm-agent Output read failed: {err:?}"
                )));
            }
        }
    }
}

/// Reclaim guest page cache and compact memory directly over `hack-vm-protocol` v2
/// (`CAP_MEMORY` + `CAP_BOOTSTRAP` owner verification), preserving the [`SettledExec`]
/// distinction between pre-send failures (`NotSent`), owner/boot mismatch (`IdentityMismatch`),
/// confirmed completion (`CompletedOk` / `CompletedFailed`), and post-send uncertainty
/// (`Uncertain`). Falls back to `exec_settled_until` with `fallback_script` if the v2 peer
/// does not advertise `CAP_BOOTSTRAP | CAP_MEMORY`.
pub(super) fn reclaim_settled_until(
    path: &Path,
    owner: &str,
    boot: &str,
    mode: ReclaimMode,
    fallback_script: &str,
    deadline: Instant,
) -> SettledExec {
    if mode.drop_caches > 3 || owner.is_empty() || boot.is_empty() {
        return SettledExec::NotSent;
    }
    let Ok(stream) = connect_until(path, deadline) else {
        return SettledExec::NotSent;
    };
    let Ok(rem) = remaining_until(deadline, "Guest reclaim handshake deadline exceeded.") else {
        return SettledExec::NotSent;
    };
    let Ok(mut session) = Session::ready(&stream, rem) else {
        return SettledExec::NotSent;
    };
    if session.boot != boot {
        return SettledExec::IdentityMismatch;
    }
    if !session.has_capability(CAP_BOOTSTRAP) || !session.has_capability(CAP_MEMORY) {
        drop(session);
        drop(stream);
        return exec_settled_until(path, fallback_script, &[owner, boot], deadline);
    }
    let Ok(rem) = remaining_until(deadline, "Guest reclaim owner-verify deadline exceeded.") else {
        return SettledExec::NotSent;
    };
    session.set_timeout(rem);
    match session.execute(&Request::VerifyOwner {
        expected_token: owner.to_owned(),
    }) {
        Ok(Response::BootstrapOk { .. }) => {}
        Ok(Response::Conflict {} | Response::Unknown {} | Response::Invalid {}) => {
            return SettledExec::IdentityMismatch;
        }
        Ok(_) | Err(_) => return SettledExec::NotSent,
    }
    let Ok(rem) = remaining_until(deadline, "Guest reclaim dispatch deadline exceeded.") else {
        return SettledExec::NotSent;
    };
    session.set_timeout(rem);
    match session.execute(&Request::MemoryReclaim {
        sync_first: mode.sync_first,
        drop_caches: mode.drop_caches,
        compact: mode.compact,
    }) {
        Ok(Response::MemoryReclaimed { .. }) => {
            SettledExec::CompletedOk("memory-return-reclaimed-v1\n".to_owned())
        }
        Ok(Response::Invalid {}) => SettledExec::NotSent,
        Ok(Response::Unknown {}) => SettledExec::CompletedFailed(4),
        Ok(_) | Err(_) => SettledExec::Uncertain,
    }
}

/// Read-only verified guest memory telemetry over `hack-vm-protocol` v2 (`CAP_MEMORY` +
/// `CAP_BOOTSTRAP`), returning `None` if the peer cannot be verified or reached within `deadline`.
pub(super) fn verified_memory_stats_until(
    path: &Path,
    owner: &str,
    boot: &str,
    deadline: Instant,
) -> Option<MemoryStats> {
    if owner.is_empty() || boot.is_empty() {
        return None;
    }
    let stream = connect_until(path, deadline).ok()?;
    let rem = remaining_until(deadline, "Guest memory stats handshake deadline exceeded.").ok()?;
    let mut session = Session::ready(&stream, rem).ok()?;
    if session.boot != boot
        || !session.has_capability(CAP_BOOTSTRAP)
        || !session.has_capability(CAP_MEMORY)
    {
        return None;
    }
    let rem = remaining_until(deadline, "Guest memory stats verify deadline exceeded.").ok()?;
    session.set_timeout(rem);
    match session.execute(&Request::VerifyOwner {
        expected_token: owner.to_owned(),
    }) {
        Ok(Response::BootstrapOk { .. }) => {}
        _ => return None,
    }
    let rem = remaining_until(deadline, "Guest memory stats read deadline exceeded.").ok()?;
    session.set_timeout(rem);
    let stats = session.memory_stats().ok()?;
    (Instant::now() < deadline).then_some(stats)
}

/// Reclaim guest page cache and compact memory directly over `hack-vm-protocol` v2
/// (`CAP_MEMORY` + `CAP_BOOTSTRAP` owner verification), avoiding shell spawn overhead.
pub(super) fn release_guest_cache(
    path: &Path,
    owner: &str,
    boot: &str,
) -> Result<(), CandidateError> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let stream = connect_until(path, deadline)?;
    let rem = remaining_until(deadline, "Cache release handshake deadline expired.")?;
    let mut session = Session::ready(&stream, rem)
        .map_err(|err| protocol_uncertain(format!("hack-vm-agent handshake failed: {err:?}")))?;
    if session.boot != boot {
        return Err(protocol_uncertain(
            "Guest boot identity differs from expected pool boot during cache release.",
        ));
    }
    if session.has_capability(CAP_BOOTSTRAP) {
        session.verify_owner(owner).map_err(|err| {
            protocol_uncertain(format!(
                "Guest owner verification failed during cache release: {err:?}"
            ))
        })?;
    }
    if session.has_capability(CAP_MEMORY) {
        session.memory_reclaim(true, 3, true).map_err(|err| {
            protocol_uncertain(format!("Guest memory reclaim RPC failed: {err:?}"))
        })?;
        return Ok(());
    }
    drop(stream);
    let script = r#"set -eu; test "$(cat /storage/.hack-local-owner)" = "$1"; test "$(cat /proc/sys/kernel/random/boot_id)" = "$2"; sync; printf 3 > /proc/sys/vm/drop_caches; printf 'cache-release-v1\n'"#;
    let out = exec_input_until(path, script, &[owner, boot], false, None, deadline)?;
    if out != "cache-release-v1\n" {
        return Err(protocol_uncertain("Cache release acknowledgement differs."));
    }
    Ok(())
}

/// Query guest memory & PSI telemetry directly over `hack-vm-protocol` v2 (`CAP_MEMORY`).
#[allow(dead_code)]
pub(super) fn memory_stats(path: &Path, timeout: Duration) -> Result<MemoryStats, CandidateError> {
    let deadline = Instant::now() + timeout;
    let stream = connect_until(path, deadline)?;
    let rem = remaining_until(deadline, "Guest memory stats deadline exceeded.")?;
    let mut session = Session::ready(&stream, rem)
        .map_err(|err| protocol_uncertain(format!("hack-vm-agent handshake failed: {err:?}")))?;
    session
        .memory_stats()
        .map_err(|err| protocol_uncertain(format!("Guest memory stats RPC failed: {err:?}")))
}

/// Request graceful guest shutdown over `hack-vm-protocol` v2 (`CAP_POWER`).
#[allow(dead_code)]
pub(super) fn shutdown(
    path: &Path,
    sync_first: bool,
    timeout: Duration,
) -> Result<(), CandidateError> {
    let deadline = Instant::now() + timeout;
    let stream = connect_until(path, deadline)?;
    let rem = remaining_until(deadline, "Guest shutdown deadline exceeded.")?;
    let mut session = Session::ready(&stream, rem)
        .map_err(|err| protocol_uncertain(format!("hack-vm-agent handshake failed: {err:?}")))?;
    if !session.has_capability(CAP_POWER) {
        return Err(protocol_uncertain(
            "hack-vm-agent did not negotiate CAP_POWER for shutdown.",
        ));
    }
    match session.execute(&Request::Shutdown { sync_first }) {
        Ok(Response::ShuttingDown {}) => Ok(()),
        Ok(other) => Err(protocol_uncertain(format!(
            "Unexpected hack-vm-agent Shutdown response: {other:?}"
        ))),
        Err(err) => Err(protocol_uncertain(format!(
            "hack-vm-agent Shutdown RPC failed: {err:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vm_protocol::client::Exchange;
    use hack_vm_protocol::{ALL_CAPABILITIES, Frame, MAX_FRAME, VERSION, read_frame, write_frame};
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    const TEST_BOOT: &str = "11111111-2222-3333-4444-555555555555";
    const TEST_INCARNATION: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    fn spawn_v2_mock<F>(
        max_frame: usize,
        handler: F,
    ) -> (std::path::PathBuf, thread::JoinHandle<()>)
    where
        F: Fn(Request) -> Option<Response> + Send + 'static,
    {
        let dir = std::env::temp_dir().join(format!(
            "hack-av2-{}-{}",
            std::process::id(),
            TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("agent.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut io = Exchange {
                stream: &stream,
                deadline: Instant::now() + Duration::from_secs(5),
            };
            while let Ok(Frame {
                channel, message, ..
            }) = read_frame::<Request>(&mut io)
            {
                let reply = match message {
                    Request::Hello { .. } => Response::Welcome {
                        version: VERSION,
                        capabilities: ALL_CAPABILITIES,
                        max_frame: max_frame as u32,
                        max_jobs: 16,
                        output_retention: 65536,
                        boot: TEST_BOOT.to_owned(),
                        incarnation: TEST_INCARNATION.to_owned(),
                    },
                    Request::Facts {} => Response::Facts {
                        arch: "aarch64".to_owned(),
                        kernel: "6.18.0".to_owned(),
                        agent_version: "0.1.0".to_owned(),
                        unix_ms: 1_700_000_000_000,
                        boot: TEST_BOOT.to_owned(),
                        incarnation: TEST_INCARNATION.to_owned(),
                    },
                    other => match handler(other) {
                        Some(resp) => resp,
                        None => break,
                    },
                };
                if write_frame(&mut io, channel, true, &reply).is_err() {
                    break;
                }
            }
        });
        (sock, handle)
    }

    fn run_launcher(argv: &[String], stdin: &[u8]) -> Vec<u8> {
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .env("PATH", GUEST_PATH)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        output.stdout
    }

    fn spawn_v2_shell_server() -> (std::path::PathBuf, thread::JoinHandle<()>) {
        let outputs: std::sync::Arc<Mutex<HashMap<String, Vec<u8>>>> =
            std::sync::Arc::new(Mutex::new(HashMap::new()));
        let outputs_clone = std::sync::Arc::clone(&outputs);

        spawn_v2_mock(MAX_FRAME, move |req| match req {
            Request::Start {
                handle,
                argv,
                stdin,
                ..
            } => {
                let mut child = Command::new(&argv[0])
                    .args(&argv[1..])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn shell in v2 test server");
                if let Some(mut pipe) = child.stdin.take() {
                    let _ = pipe.write_all(&stdin);
                }
                let out = child.wait_with_output().expect("wait shell");
                let code = out.status.code().unwrap_or(1);
                outputs_clone
                    .lock()
                    .unwrap()
                    .insert(handle.id.clone(), out.stdout);
                Some(Response::Exited { code })
            }
            Request::Output {
                handle,
                stream: Stream::Stdout,
                offset,
            } => {
                let map = outputs_clone.lock().unwrap();
                let data = map.get(&handle.id).map(Vec::as_slice).unwrap_or(&[]);
                let start = (offset as usize).min(data.len());
                let end = (start + 32_768).min(data.len());
                Some(Response::Output {
                    start_offset: start as u64,
                    bytes: data[start..end].to_vec(),
                    eof: end == data.len(),
                    truncated: false,
                })
            }
            Request::Release { handle } => {
                outputs_clone.lock().unwrap().remove(&handle.id);
                Some(Response::Released {})
            }
            _ => Some(Response::Invalid {}),
        })
    }

    #[test]
    fn v2_ping_and_exec_roundtrip_with_stdin() {
        // NUL, leading whitespace and a missing final newline must survive.
        let input = " value\0\n  tail";
        let (sock, server) = spawn_v2_mock(MAX_FRAME, move |req| match req {
            Request::Start { argv, stdin, .. } => {
                assert!(!argv.iter().any(|arg| arg.contains(input)));
                assert_eq!(argv, vec!["/bin/sh", "-c", "cat", "hack-local"]);
                assert_eq!(stdin, input.as_bytes());
                assert_eq!(run_launcher(&argv, &stdin), input.as_bytes());
                Some(Response::Exited { code: 0 })
            }
            Request::Output { .. } => Some(Response::Output {
                start_offset: 0,
                bytes: b"hello-from-v2\n".to_vec(),
                eof: true,
                truncated: false,
            }),
            Request::Release { .. } => Some(Response::Released {}),
            _ => Some(Response::Invalid {}),
        });
        let out = exec_input_until(
            &sock,
            "cat",
            &[],
            false,
            Some(input),
            Instant::now() + Duration::from_secs(5),
        )
        .expect("v2 exec should succeed");
        assert_eq!(out, "hello-from-v2\n");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn v2_exec_switches_between_direct_argv_and_launcher_at_limit() {
        let body = "\nprintf '%s:%s:' \"$0\" \"$1\"; cat";
        let exact_pad = MAX_ARGV_ELEMENT_BYTES - body.len() - 1;
        let exact_script = format!("#{}{body}", "a".repeat(exact_pad));
        assert_eq!(exact_script.len(), MAX_ARGV_ELEMENT_BYTES);
        let over_script = format!("#{}{body}", "a".repeat(exact_pad + 1));
        assert_eq!(over_script.len(), MAX_ARGV_ELEMENT_BYTES + 1);

        // At exactly 4096 bytes, execute directly without SCRIPT_LAUNCHER or stdin framing.
        let exact_expected = exact_script.clone();
        let (sock_direct, srv_direct) = spawn_v2_mock(MAX_FRAME, move |req| match req {
            Request::Start { argv, stdin, .. } => {
                assert_eq!(argv[2], exact_expected);
                assert_eq!(argv[3], "hack-local");
                assert_eq!(argv[4], "arg-1");
                assert_eq!(stdin, b"raw-in");
                assert_eq!(run_launcher(&argv, &stdin), b"hack-local:arg-1:raw-in");
                Some(Response::Exited { code: 0 })
            }
            Request::Output { .. } => Some(Response::Output {
                start_offset: 0,
                bytes: b"ok".to_vec(),
                eof: true,
                truncated: false,
            }),
            Request::Release { .. } => Some(Response::Released {}),
            other => panic!("Unexpected request: {other:?}"),
        });
        assert_eq!(
            exec_input_until(
                &sock_direct,
                &exact_script,
                &["arg-1"],
                false,
                Some("raw-in"),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap(),
            "ok"
        );
        srv_direct.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_direct.parent().unwrap());

        // At 4097 bytes, fall back to SCRIPT_LAUNCHER with length-prefixed stdin framing.
        let over_expected = over_script.clone();
        let (sock_fallback, srv_fallback) = spawn_v2_mock(MAX_FRAME, move |req| match req {
            Request::Start { argv, stdin, .. } => {
                assert_eq!(argv[2], SCRIPT_LAUNCHER);
                let prefix = format!("{}\n", over_expected.len());
                let rest = stdin.strip_prefix(prefix.as_bytes()).unwrap();
                assert_eq!(
                    rest.strip_prefix(over_expected.as_bytes()),
                    Some(&b"raw-in"[..])
                );
                assert_eq!(run_launcher(&argv, &stdin), b"hack-local:arg-1:raw-in");
                Some(Response::Exited { code: 0 })
            }
            Request::Output { .. } => Some(Response::Output {
                start_offset: 0,
                bytes: b"ok".to_vec(),
                eof: true,
                truncated: false,
            }),
            Request::Release { .. } => Some(Response::Released {}),
            other => panic!("Unexpected request: {other:?}"),
        });
        assert_eq!(
            exec_input_until(
                &sock_fallback,
                &over_script,
                &["arg-1"],
                false,
                Some("raw-in"),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap(),
            "ok"
        );
        srv_fallback.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_fallback.parent().unwrap());
    }

    #[test]
    fn v2_exec_keeps_long_script_out_of_argv() {
        let script = format!(
            "#{}\nprintf '%s\\n' \"$0\" \"$1\" \"$2\"\n",
            "é".repeat(20_000)
        );
        let expected = script.clone();
        let (sock, server) = spawn_v2_mock(MAX_FRAME, move |req| match req {
            Request::Start { argv, stdin, .. } => {
                assert!(argv.iter().all(|arg| arg.len() <= 4096));
                let prefix = format!("{}\n", expected.len());
                let body = stdin.strip_prefix(prefix.as_bytes()).unwrap();
                assert_eq!(body, expected.as_bytes());
                assert_eq!(run_launcher(&argv, &stdin), b"hack-local\na b\n\n");
                Some(Response::Exited { code: 0 })
            }
            Request::Output { .. } => Some(Response::Output {
                start_offset: 0,
                bytes: Vec::new(),
                eof: true,
                truncated: false,
            }),
            Request::Release { .. } => Some(Response::Released {}),
            other => panic!("Unexpected request: {other:?}"),
        });
        exec_input_until(
            &sock,
            &script,
            &["a b", ""],
            false,
            None,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("long script should reach and run in the launcher");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn v2_exec_rejects_script_and_input_over_negotiated_frame() {
        for max_frame in [48 * 1024, MAX_FRAME] {
            let script = "#".repeat(max_frame - 256);
            let input = "x".repeat(256);
            let (sock, server) = spawn_v2_mock(max_frame, |req| {
                panic!("Oversized request was sent: {req:?}");
            });
            let err = exec_input_until(
                &sock,
                &script,
                &[],
                false,
                Some(&input),
                Instant::now() + Duration::from_secs(5),
            )
            .expect_err("frame must leave room for overhead");
            assert_eq!(err.code, "guest_command_too_large");
            assert!(err.message.contains("negotiated Start frame limit"));
            assert!(err.message_fixed);
            server.join().unwrap();
            let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        }
    }

    #[test]
    fn v2_exec_preserves_guest_identity_refusal_without_reading_output() {
        let code = GUEST_IDENTITY_REFUSED as i32;
        for exits_at_start in [true, false] {
            let (sock, server) = spawn_v2_mock(MAX_FRAME, move |req| match req {
                Request::Start { .. } if exits_at_start => Some(Response::Exited { code }),
                Request::Start { .. } => Some(Response::Running {}),
                Request::Inspect { .. } => Some(Response::Exited { code }),
                Request::Release { .. } => Some(Response::Released {}),
                other => panic!("Unexpected request after identity refusal: {other:?}"),
            });
            let error = exec_input_until(
                &sock,
                "exit 86",
                &[],
                false,
                None,
                Instant::now() + Duration::from_secs(5),
            )
            .expect_err("reserved status must retain the identity refusal");
            assert_eq!(error.code, "guest_identity_mismatch");
            server.join().unwrap();
            let _ = std::fs::remove_dir_all(sock.parent().unwrap());
        }
    }

    #[test]
    fn v2_release_guest_cache_uses_native_memory_reclaim() {
        let (sock, server) = spawn_v2_mock(MAX_FRAME, |req| match req {
            Request::VerifyOwner { expected_token } => {
                assert_eq!(expected_token, "owner-tok");
                Some(Response::BootstrapOk {
                    detail: "verified".to_owned(),
                })
            }
            Request::MemoryReclaim {
                sync_first: true,
                drop_caches: 3,
                compact: true,
            } => Some(Response::MemoryReclaimed {
                reclaimed_kib: 4096,
                available_after_kib: 1_000_000,
            }),
            _ => Some(Response::Invalid {}),
        });
        release_guest_cache(&sock, "owner-tok", TEST_BOOT).expect("cache release should succeed");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn v2_release_guest_cache_rejects_mismatched_boot_id() {
        let (sock, server) = spawn_v2_mock(MAX_FRAME, |_| Some(Response::Invalid {}));
        let err = release_guest_cache(&sock, "owner-tok", "99999999-9999-9999-9999-999999999999")
            .expect_err("mismatched boot id must fail");
        assert_eq!(err.code, "agent_protocol_uncertain");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn v2_exec_handles_oversized_arguments_and_over_128_arg_count() {
        // Mirrors relay-batch.sh passing the ~8.5 KiB relay.sh script as $1.
        let big_arg = format!(
            "echo 'hello world'\n# {}\nprintf 'inner=%s:%s\\n' \"$1\" \"$2\"\n",
            "z".repeat(8_500)
        );
        assert!(big_arg.len() > MAX_ARGV_ELEMENT_BYTES);

        let (sock, server) = spawn_v2_shell_server();
        let out = exec_input_until(
            &sock,
            r#"s=$1; shift; sh -c "$s" relay "$@""#,
            &[&big_arg, "-flag", "o'connor"],
            false,
            None,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("oversized >4096-byte arg without stdin should succeed in one RPC");
        assert_eq!(out, "hello world\ninner=-flag:o'connor\n");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());

        let (sock2, server2) = spawn_v2_shell_server();
        let out2 = exec_input_until(
            &sock2,
            r#"printf 'len=%s;a2=%s;stdin=' "${#1}" "$2"; cat"#,
            &[&big_arg, ""],
            false,
            Some("payload-data"),
            Instant::now() + Duration::from_secs(10),
        )
        .expect("oversized >4096-byte arg with stdin should succeed in one RPC");
        assert_eq!(
            out2,
            format!("len={};a2=;stdin=payload-data", big_arg.len())
        );
        server2.join().unwrap();
        let _ = std::fs::remove_dir_all(sock2.parent().unwrap());

        let many: Vec<String> = (1..=150).map(|i| format!("arg-{i}")).collect();
        let many_refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let (sock3, server3) = spawn_v2_shell_server();
        let out3 = exec_input_until(
            &sock3,
            r#"printf 'count=%s;first=%s;last=%s\n' "$#" "$1" "${150}""#,
            &many_refs,
            false,
            None,
            Instant::now() + Duration::from_secs(10),
        )
        .expect(">128 arguments should succeed via embedded set -- preamble");
        assert_eq!(out3, "count=150;first=arg-1;last=arg-150\n");
        server3.join().unwrap();
        let _ = std::fs::remove_dir_all(sock3.parent().unwrap());
    }

    #[test]
    fn v2_exec_concurrent_threads_preserve_strict_handle_monotonicity() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let dir = std::env::temp_dir().join(format!(
            "hack-av2-conc-{}-{}",
            std::process::id(),
            TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("agent.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let workers = 8usize;
        let last_admitted = Arc::new(Mutex::new(None::<u128>));
        let outputs: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let conflicts = Arc::new(AtomicUsize::new(0));

        let last_clone = Arc::clone(&last_admitted);
        let outputs_clone = Arc::clone(&outputs);
        let conflicts_clone = Arc::clone(&conflicts);

        let server = thread::spawn(move || {
            let mut handlers = Vec::with_capacity(workers);
            for _ in 0..workers {
                let (stream, _) = listener.accept().unwrap();
                let last = Arc::clone(&last_clone);
                let out_map = Arc::clone(&outputs_clone);
                let conf = Arc::clone(&conflicts_clone);
                handlers.push(thread::spawn(move || {
                    let mut io = Exchange {
                        stream: &stream,
                        deadline: Instant::now() + Duration::from_secs(10),
                    };
                    while let Ok(Frame {
                        channel, message, ..
                    }) = read_frame::<Request>(&mut io)
                    {
                        let reply = match message {
                            Request::Hello { .. } => Response::Welcome {
                                version: VERSION,
                                capabilities: ALL_CAPABILITIES,
                                max_frame: MAX_FRAME as u32,
                                max_jobs: 16,
                                output_retention: 65536,
                                boot: TEST_BOOT.to_owned(),
                                incarnation: TEST_INCARNATION.to_owned(),
                            },
                            Request::Facts {} => Response::Facts {
                                arch: "aarch64".to_owned(),
                                kernel: "6.18.0".to_owned(),
                                agent_version: "0.1.0".to_owned(),
                                unix_ms: 1_700_000_000_000,
                                boot: TEST_BOOT.to_owned(),
                                incarnation: TEST_INCARNATION.to_owned(),
                            },
                            Request::Start { handle, argv, .. } => {
                                let counter = u128::from_str_radix(&handle.id, 16).unwrap();
                                let mut guard = last.lock().unwrap();
                                if guard.is_some_and(|prev| counter <= prev) {
                                    conf.fetch_add(1, Ordering::SeqCst);
                                    Response::Conflict {}
                                } else {
                                    *guard = Some(counter);
                                    drop(guard);
                                    thread::sleep(Duration::from_millis(5));
                                    let tag = argv.last().cloned().unwrap_or_default();
                                    out_map.lock().unwrap().insert(
                                        handle.id.clone(),
                                        format!("ok-{tag}\n").into_bytes(),
                                    );
                                    Response::Exited { code: 0 }
                                }
                            }
                            Request::Output { handle, .. } => {
                                let bytes = out_map
                                    .lock()
                                    .unwrap()
                                    .get(&handle.id)
                                    .cloned()
                                    .unwrap_or_default();
                                Response::Output {
                                    start_offset: 0,
                                    bytes,
                                    eof: true,
                                    truncated: false,
                                }
                            }
                            Request::Release { handle } => {
                                out_map.lock().unwrap().remove(&handle.id);
                                Response::Released {}
                            }
                            _ => Response::Invalid {},
                        };
                        if write_frame(&mut io, channel, true, &reply).is_err() {
                            break;
                        }
                    }
                }));
            }
            for h in handlers {
                h.join().unwrap();
            }
        });

        let results: Vec<Result<String, CandidateError>> = thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|idx| {
                    let sock_ref = &sock;
                    scope.spawn(move || {
                        let tag = idx.to_string();
                        exec_input_until(
                            sock_ref,
                            "echo $1",
                            &[&tag],
                            false,
                            None,
                            Instant::now() + Duration::from_secs(10),
                        )
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        server.join().unwrap();
        assert_eq!(conflicts.load(Ordering::SeqCst), 0);
        for (idx, res) in results.into_iter().enumerate() {
            assert_eq!(
                res.expect("concurrent v2 exec must not conflict"),
                format!("ok-{idx}\n")
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v2_exec_retries_transient_full_response() {
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_clone = std::sync::Arc::clone(&attempts);
        let (sock, server) = spawn_v2_mock(MAX_FRAME, move |req| match req {
            Request::Start { .. } => {
                let n = attempts_clone.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    Some(Response::Full {})
                } else {
                    Some(Response::Exited { code: 0 })
                }
            }
            Request::Output { .. } => Some(Response::Output {
                start_offset: 0,
                bytes: b"after-full\n".to_vec(),
                eof: true,
                truncated: false,
            }),
            Request::Release { .. } => Some(Response::Released {}),
            _ => Some(Response::Invalid {}),
        });
        let out = exec_input_until(
            &sock,
            "true",
            &[],
            false,
            None,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("transient Response::Full should be retried until a slot frees");
        assert_eq!(out, "after-full\n");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn tracked_exec_distinguishes_prestart_rejection_from_a_lost_reply() {
        // Prove metadata validation happens before any Start frame.
        let (invalid, server) = spawn_v2_mock(MAX_FRAME, |_| panic!("unexpected command"));
        let input = "x".repeat(MAX_FRAME);
        let result = exec_input_tracked_until(
            &invalid,
            "cat",
            &[],
            false,
            Some(&input),
            Instant::now() + Duration::from_secs(5),
        );
        assert!(
            matches!(result, Err(ExecFailure::BeforeStart(error)) if error.code == "guest_command_too_large")
        );
        server.join().unwrap();
        std::fs::remove_dir_all(invalid.parent().unwrap()).unwrap();

        let (lost, server) = spawn_v2_mock(MAX_FRAME, |req| {
            assert!(matches!(req, Request::Start { .. }));
            None
        });
        std::fs::write(lost.parent().unwrap().join("agent.protocol"), "v2\n").unwrap();
        let result = super::super::agent::exec_input_until(
            &lost,
            "cat",
            &[],
            Some("check"),
            Instant::now() + Duration::from_secs(5),
        );
        assert!(matches!(result, Err(ExecFailure::Unconfirmed(_))));
        server.join().unwrap();
        std::fs::remove_dir_all(lost.parent().unwrap()).unwrap();

        let expired =
            super::super::agent::exec_input_until(&lost, "cat", &[], Some("check"), Instant::now());
        assert!(matches!(expired, Err(ExecFailure::BeforeStart(_))));
    }

    #[test]
    fn v2_exec_settled_until_distinguishes_all_outcomes() {
        // Missing socket => NotSent
        let missing = std::env::temp_dir().join(format!(
            "hack-av2-missing-{}-{}/agent.sock",
            std::process::id(),
            TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        assert_eq!(
            super::super::agent::exec_settled_until(
                &missing,
                "true",
                &[],
                Instant::now() + Duration::from_secs(2),
            ),
            SettledExec::NotSent
        );

        // Exit 0 => CompletedOk (routed via agent.protocol == "v2")
        let (sock_ok, srv_ok) = spawn_v2_shell_server();
        std::fs::write(sock_ok.parent().unwrap().join("agent.protocol"), "v2\n").unwrap();
        assert_eq!(
            super::super::agent::exec_settled_until(
                &sock_ok,
                "printf 'memory-return-reclaimed-v1\\n'",
                &[],
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::CompletedOk("memory-return-reclaimed-v1\n".to_owned())
        );
        srv_ok.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_ok.parent().unwrap());

        // Exit 86 => IdentityMismatch
        let (sock_id, srv_id) = spawn_v2_shell_server();
        std::fs::write(sock_id.parent().unwrap().join("agent.protocol"), "v2\n").unwrap();
        assert_eq!(
            super::super::agent::exec_settled_until(
                &sock_id,
                "exit 86",
                &[],
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::IdentityMismatch
        );
        srv_id.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_id.parent().unwrap());

        // Exit 4 => CompletedFailed(4)
        let (sock_fail, srv_fail) = spawn_v2_shell_server();
        std::fs::write(sock_fail.parent().unwrap().join("agent.protocol"), "v2\n").unwrap();
        assert_eq!(
            super::super::agent::exec_settled_until(
                &sock_fail,
                "exit 4",
                &[],
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::CompletedFailed(4)
        );
        srv_fail.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_fail.parent().unwrap());

        // Exit 124 (timeout) => Uncertain
        let (sock_to, srv_to) = spawn_v2_shell_server();
        std::fs::write(sock_to.parent().unwrap().join("agent.protocol"), "v2\n").unwrap();
        assert_eq!(
            super::super::agent::exec_settled_until(
                &sock_to,
                "exit 124",
                &[],
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::Uncertain
        );
        srv_to.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_to.parent().unwrap());

        // Signaled => Uncertain
        let (sock_sig, srv_sig) = spawn_v2_mock(MAX_FRAME, |req| match req {
            Request::Start { .. } => Some(Response::Signaled { signal: 9 }),
            Request::Release { .. } => Some(Response::Released {}),
            _ => Some(Response::Invalid {}),
        });
        std::fs::write(sock_sig.parent().unwrap().join("agent.protocol"), "v2\n").unwrap();
        assert_eq!(
            super::super::agent::exec_settled_until(
                &sock_sig,
                "true",
                &[],
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::Uncertain
        );
        srv_sig.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_sig.parent().unwrap());
    }

    #[test]
    fn v2_script_launcher_handles_short_pipe_reads_and_preserves_binary_stdin() {
        let script = "printf 'arg=%s;stdin=' \"$1\"; cat";
        let payload = b"lead\0mid\n  tail";
        let framed = format!("{}\n{}", script.len(), script);
        let mut child = Command::new("/bin/sh")
            .args(["-c", SCRIPT_LAUNCHER, "hack-local", "v1"])
            .env_clear()
            .env("PATH", GUEST_PATH)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let writer = thread::spawn(move || {
            // Trickle small chunks across sleeps to force multiple short read(2) returns.
            for chunk in framed.as_bytes().chunks(5) {
                stdin.write_all(chunk).unwrap();
                stdin.flush().unwrap();
                thread::sleep(Duration::from_millis(2));
            }
            stdin.write_all(payload).unwrap();
        });
        let output = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(output.status.success());
        let mut expected = b"arg=v1;stdin=".to_vec();
        expected.extend_from_slice(payload);
        assert_eq!(output.stdout, expected);

        // Truncated EOF before declared script size must exit non-zero.
        let mut trunc = Command::new("/bin/sh")
            .args(["-c", SCRIPT_LAUNCHER, "hack-local"])
            .env_clear()
            .env("PATH", GUEST_PATH)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        trunc.stdin.take().unwrap().write_all(b"20\nabc").unwrap();
        let trunc_out = trunc.wait_with_output().unwrap();
        assert!(!trunc_out.status.success());
    }

    #[test]
    fn v2_reclaim_settled_until_verifies_identity_and_classifies_outcomes() {
        let missing = std::env::temp_dir().join(format!(
            "hack-v2-reclaim-missing-{}.sock",
            std::process::id()
        ));
        assert_eq!(
            reclaim_settled_until(
                &missing,
                "owner-tok",
                TEST_BOOT,
                ReclaimMode::FULL_SYNC,
                "true",
                Instant::now() + Duration::from_secs(2),
            ),
            SettledExec::NotSent
        );

        // 1. Happy path: VerifyOwner + MemoryReclaim(sync_first=false, drop_caches=1, compact=true) -> CompletedOk.
        let saw_reclaim = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        let saw_reclaim_srv = std::sync::Arc::clone(&saw_reclaim);
        let (sock_ok, srv_ok) = spawn_v2_mock(MAX_FRAME, move |req| match req {
            Request::VerifyOwner { expected_token } if expected_token == "owner-tok" => {
                Some(Response::BootstrapOk {
                    detail: "verified".into(),
                })
            }
            Request::MemoryReclaim {
                sync_first: false,
                drop_caches,
                compact: true,
            } => {
                saw_reclaim_srv.store(drop_caches, std::sync::atomic::Ordering::SeqCst);
                Some(Response::MemoryReclaimed {
                    reclaimed_kib: 131_072,
                    available_after_kib: 5_500_000,
                })
            }
            _ => Some(Response::Invalid {}),
        });
        assert_eq!(
            reclaim_settled_until(
                &sock_ok,
                "owner-tok",
                TEST_BOOT,
                ReclaimMode::PAGE_CACHE_NO_SYNC,
                "false",
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::CompletedOk("memory-return-reclaimed-v1\n".to_owned())
        );
        assert_eq!(saw_reclaim.load(std::sync::atomic::Ordering::SeqCst), 1);
        srv_ok.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_ok.parent().unwrap());

        // 2. Wrong boot ID -> IdentityMismatch without sending MemoryReclaim.
        let (sock_boot, srv_boot) = spawn_v2_mock(MAX_FRAME, |_| {
            panic!("must not send requests after boot mismatch")
        });
        assert_eq!(
            reclaim_settled_until(
                &sock_boot,
                "owner-tok",
                "99999999-9999-9999-9999-999999999999",
                ReclaimMode::FULL_SYNC,
                "false",
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::IdentityMismatch
        );
        srv_boot.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_boot.parent().unwrap());

        // 3. VerifyOwner mismatch (Conflict) -> IdentityMismatch without sending MemoryReclaim.
        let (sock_owner, srv_owner) = spawn_v2_mock(MAX_FRAME, |req| match req {
            Request::VerifyOwner { .. } => Some(Response::Conflict {}),
            Request::MemoryReclaim { .. } => {
                panic!("must not send MemoryReclaim after VerifyOwner refusal")
            }
            _ => Some(Response::Invalid {}),
        });
        assert_eq!(
            reclaim_settled_until(
                &sock_owner,
                "wrong-owner",
                TEST_BOOT,
                ReclaimMode::FULL_SYNC,
                "false",
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::IdentityMismatch
        );
        srv_owner.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_owner.parent().unwrap());

        // 4. MemoryReclaim returning Unknown (unwritable kernel knob) -> CompletedFailed(4).
        let (sock_fail, srv_fail) = spawn_v2_mock(MAX_FRAME, |req| match req {
            Request::VerifyOwner { .. } => Some(Response::BootstrapOk {
                detail: "verified".into(),
            }),
            Request::MemoryReclaim { .. } => Some(Response::Unknown {}),
            _ => Some(Response::Invalid {}),
        });
        assert_eq!(
            reclaim_settled_until(
                &sock_fail,
                "owner-tok",
                TEST_BOOT,
                ReclaimMode::FULL_SYNC,
                "false",
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::CompletedFailed(4)
        );
        srv_fail.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_fail.parent().unwrap());

        // 5. Disconnect after MemoryReclaim is sent -> Uncertain (keeps dispatch fence).
        let (sock_drop, srv_drop) = spawn_v2_mock(MAX_FRAME, |req| match req {
            Request::VerifyOwner { .. } => Some(Response::BootstrapOk {
                detail: "verified".into(),
            }),
            Request::MemoryReclaim { .. } => None,
            _ => Some(Response::Invalid {}),
        });
        assert_eq!(
            reclaim_settled_until(
                &sock_drop,
                "owner-tok",
                TEST_BOOT,
                ReclaimMode::FULL_SYNC,
                "false",
                Instant::now() + Duration::from_secs(5),
            ),
            SettledExec::Uncertain
        );
        srv_drop.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_drop.parent().unwrap());
    }

    #[test]
    fn v2_verified_memory_stats_until_requires_boot_and_owner_verification() {
        let (sock_ok, srv_ok) = spawn_v2_mock(MAX_FRAME, |req| match req {
            Request::VerifyOwner { expected_token } if expected_token == "owner-tok" => {
                Some(Response::BootstrapOk {
                    detail: "verified".into(),
                })
            }
            Request::MemoryStats {} => Some(Response::MemoryStats {
                total_kib: 6_000_000,
                available_kib: 5_500_000,
                free_kib: 5_100_000,
                buffers_kib: 12_000,
                cached_kib: 350_000,
                reclaimable_kib: 6_000,
                psi_some_avg10_x100: 0,
                psi_full_avg10_x100: 0,
            }),
            _ => Some(Response::Unknown {}),
        });
        let stats = verified_memory_stats_until(
            &sock_ok,
            "owner-tok",
            TEST_BOOT,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("verified memory stats");
        assert_eq!(stats.cached_kib, 350_000);
        assert_eq!(stats.psi_some_avg10_x100, 0);
        srv_ok.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_ok.parent().unwrap());

        let (sock_bad, srv_bad) = spawn_v2_mock(MAX_FRAME, |req| match req {
            Request::VerifyOwner { .. } => Some(Response::Unknown {}),
            Request::MemoryStats {} => panic!("must not query stats when owner mismatches"),
            _ => Some(Response::Invalid {}),
        });
        assert!(
            verified_memory_stats_until(
                &sock_bad,
                "wrong-owner",
                TEST_BOOT,
                Instant::now() + Duration::from_secs(5),
            )
            .is_none()
        );
        srv_bad.join().unwrap();
        let _ = std::fs::remove_dir_all(sock_bad.parent().unwrap());
    }
}
