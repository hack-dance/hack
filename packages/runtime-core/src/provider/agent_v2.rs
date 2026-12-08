//! Native `hack-vm-protocol` v2 guest-agent transport for `hack-vmm`.
//!
//! Replaces SmolVM's legacy length-prefixed JSON protocol (`vm_exec` / `Ping`)
//! with Hack's typed binary framed RPC over `AF_VSOCK` (`agent.sock`).
//! Every operation enforces a strict caller deadline and bounded output reads,
//! never auto-starting a VM on connect failure.

use super::agent::{
    GUEST_EXEC_TIMED_OUT, GUEST_IDENTITY_REFUSED, GUEST_PATH, SettledExec, connect_until,
};
use crate::CandidateError;
use hack_vm_protocol::client::{GuestClient, MemoryStats, Session};
use hack_vm_protocol::{CAP_BOOTSTRAP, CAP_MEMORY, CAP_POWER, Handle, Request, Response, Stream};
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
/// Reserve 6 slots for wrapper argv elements (`/bin/sh -c <wrapper> hack-local <s?> <i?>`).
const MAX_DIRECT_ARGS: usize = 128 - 6;
const MAX_STDIN_BYTES: usize = 32_768;
const MAX_DIRECT_PAYLOAD_BYTES: usize = 56 * 1024;
const STAGE_CHUNK_BYTES: usize = 24 * 1024;
const POLL_INITIAL: Duration = Duration::from_millis(2);
const POLL_MAX: Duration = Duration::from_millis(25);
const ADMIT_LOCK_FILE: &str = ".agent-v2-admit.lock";
const INITIAL_HANDLE_ID: u128 = 0x100;
const FULL_RETRY_INITIAL: Duration = Duration::from_millis(10);
const FULL_RETRY_MAX: Duration = Duration::from_millis(50);

const STDIN_SCRIPT_WRAPPER: &str = r#"umask 077
f=$(mktemp /tmp/hack-script.XXXXXX) || exit 1
trap 'rm -f "$f"' INT TERM
cat > "$f" || { rm -f "$f"; exit 1; }
rc=0
/bin/sh "$f" "$@" </dev/null || rc=$?
rm -f "$f"
exit "$rc""#;

const STAGED_SCRIPT_WRAPPER: &str = r#"s=$1
shift
trap 'rm -f "$s"' INT TERM
rc=0
/bin/sh "$s" "$@" || rc=$?
rm -f "$s"
exit "$rc""#;

const STAGED_SCRIPT_AND_INPUT_WRAPPER: &str = r#"s=$1
i=$2
shift 2
trap 'rm -f "$s" "$i"' INT TERM
rc=0
/bin/sh "$s" "$@" < "$i" || rc=$?
rm -f "$s" "$i"
exit "$rc""#;

const STAGED_INPUT_WRAPPER: &str = r#"c=$1
i=$2
shift 2
trap 'rm -f "$i"' INT TERM
rc=0
/bin/sh -c "$c" hack-local "$@" < "$i" || rc=$?
rm -f "$i"
exit "$rc""#;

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
///
/// Scripts and arguments up to 4 KiB per element (<= 122 args) and inputs up to 32 KiB execute
/// directly in one `Start` RPC. Oversized or high-count arguments (such as `relay-batch.sh` passing
/// `relay.sh` as `$1`) are POSIX-quoted into a `set -- ...` preamble on the script body so every
/// wire `argv` element stays strictly within `List<Text<4096>, 128>`. Scripts between 4 KiB and
/// 32 KiB with no stdin are streamed over `Start.stdin` in one RPC; larger scripts or inputs are
/// staged in bounded 24 KiB chunks into private `/tmp` files on the same session and cleaned up.
pub(super) fn exec_input_until(
    path: &Path,
    script: &str,
    arguments: &[&str],
    background: bool,
    input: Option<&str>,
    deadline: Instant,
) -> Result<String, CandidateError> {
    if script.contains('\0') || arguments.iter().any(|a| a.contains('\0')) {
        return Err(protocol_uncertain(
            "Guest command script or argument contains NUL byte.",
        ));
    }

    let stream = connect_until(path, deadline)?;
    let rem = remaining_until(deadline, "Guest exec handshake deadline exceeded.")?;
    let mut session = Session::ready(&stream, rem).map_err(|err| {
        protocol_uncertain(format!("hack-vm-agent session handshake failed: {err:?}"))
    })?;

    let embed_args = arguments.len() > MAX_DIRECT_ARGS
        || arguments.iter().any(|a| a.len() > MAX_ARGV_ELEMENT_BYTES);
    let embedded_storage;
    let (script, arguments): (&str, &[&str]) = if embed_args {
        embedded_storage = embed_args_in_script(script, arguments);
        (&embedded_storage, &[])
    } else {
        (script, arguments)
    };

    let stdin_bytes = input.map(|s| s.as_bytes()).unwrap_or(&[]);
    let args_bytes: usize = arguments.iter().map(|a| a.len()).sum();

    let script_fits_argv = script.len() <= MAX_ARGV_ELEMENT_BYTES;
    let stdin_fits_frame = stdin_bytes.len() <= MAX_STDIN_BYTES;
    let direct_fits = script_fits_argv
        && stdin_fits_frame
        && script
            .len()
            .saturating_add(stdin_bytes.len())
            .saturating_add(args_bytes)
            <= MAX_DIRECT_PAYLOAD_BYTES;

    if direct_fits {
        let mut argv = Vec::with_capacity(4 + arguments.len());
        argv.push("/bin/sh".to_owned());
        argv.push("-c".to_owned());
        argv.push(script.to_owned());
        argv.push("hack-local".to_owned());
        for arg in arguments {
            argv.push((*arg).to_owned());
        }
        return start_and_wait(
            path,
            &mut session,
            argv,
            stdin_bytes.to_vec(),
            background,
            deadline,
        );
    }

    // Single-RPC fast path for scripts 4 KiB..32 KiB with no caller stdin
    // (e.g. guest-memory-return.sh, guest-memory-peak.sh, relay-batch.sh stop/remove).
    if input.is_none()
        && script.len() <= MAX_STDIN_BYTES
        && script
            .len()
            .saturating_add(STDIN_SCRIPT_WRAPPER.len())
            .saturating_add(args_bytes)
            <= MAX_DIRECT_PAYLOAD_BYTES
    {
        let mut argv = Vec::with_capacity(4 + arguments.len());
        argv.push("/bin/sh".to_owned());
        argv.push("-c".to_owned());
        argv.push(STDIN_SCRIPT_WRAPPER.to_owned());
        argv.push("hack-local".to_owned());
        for arg in arguments {
            argv.push((*arg).to_owned());
        }
        return start_and_wait(
            path,
            &mut session,
            argv,
            script.as_bytes().to_vec(),
            background,
            deadline,
        );
    }

    // General staged path for >32 KiB scripts, >32 KiB stdin, or >4 KiB scripts combined with stdin.
    let need_stage_script = !script_fits_argv
        || script
            .len()
            .saturating_add(args_bytes)
            .saturating_add(STAGED_INPUT_WRAPPER.len())
            > MAX_DIRECT_PAYLOAD_BYTES;
    let need_stage_input = !stdin_fits_frame
        || (input.is_some()
            && stdin_bytes
                .len()
                .saturating_add(args_bytes)
                .saturating_add(STAGED_SCRIPT_WRAPPER.len())
                > MAX_DIRECT_PAYLOAD_BYTES);

    let staged_script = if need_stage_script {
        Some(stage_temp_file(
            path,
            &mut session,
            "hack-script",
            script.as_bytes(),
            deadline,
        )?)
    } else {
        None
    };

    let staged_input = if need_stage_input {
        match stage_temp_file(path, &mut session, "hack-stdin", stdin_bytes, deadline) {
            Ok(path) => Some(path),
            Err(err) => {
                if let Some(script_path) = staged_script.as_deref() {
                    cleanup_temp_files(path, &mut session, &[script_path], deadline);
                }
                return Err(err);
            }
        }
    } else {
        None
    };

    let (argv, final_stdin) = match (staged_script.as_deref(), staged_input.as_deref()) {
        (Some(script_path), Some(input_path)) => {
            let mut argv = Vec::with_capacity(6 + arguments.len());
            argv.push("/bin/sh".to_owned());
            argv.push("-c".to_owned());
            argv.push(STAGED_SCRIPT_AND_INPUT_WRAPPER.to_owned());
            argv.push("hack-local".to_owned());
            argv.push(script_path.to_owned());
            argv.push(input_path.to_owned());
            for arg in arguments {
                argv.push((*arg).to_owned());
            }
            (argv, Vec::new())
        }
        (Some(script_path), None) => {
            let mut argv = Vec::with_capacity(5 + arguments.len());
            argv.push("/bin/sh".to_owned());
            argv.push("-c".to_owned());
            argv.push(STAGED_SCRIPT_WRAPPER.to_owned());
            argv.push("hack-local".to_owned());
            argv.push(script_path.to_owned());
            for arg in arguments {
                argv.push((*arg).to_owned());
            }
            (argv, stdin_bytes.to_vec())
        }
        (None, Some(input_path)) => {
            let mut argv = Vec::with_capacity(6 + arguments.len());
            argv.push("/bin/sh".to_owned());
            argv.push("-c".to_owned());
            argv.push(STAGED_INPUT_WRAPPER.to_owned());
            argv.push("hack-local".to_owned());
            argv.push(script.to_owned());
            argv.push(input_path.to_owned());
            for arg in arguments {
                argv.push((*arg).to_owned());
            }
            (argv, Vec::new())
        }
        (None, None) => unreachable!("direct_fits handled both small script and small stdin"),
    };

    let result = start_and_wait(path, &mut session, argv, final_stdin, background, deadline);
    if result.is_err() {
        let mut to_clean = Vec::new();
        if let Some(p) = staged_script.as_deref() {
            to_clean.push(p);
        }
        if let Some(p) = staged_input.as_deref() {
            to_clean.push(p);
        }
        if !to_clean.is_empty() {
            cleanup_temp_files(path, &mut session, &to_clean, deadline);
        }
    }
    result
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

    let embed_args = arguments.len() > MAX_DIRECT_ARGS
        || arguments.iter().any(|a| a.len() > MAX_ARGV_ELEMENT_BYTES);
    let embedded_storage;
    let (script, arguments): (&str, &[&str]) = if embed_args {
        embedded_storage = embed_args_in_script(script, arguments);
        (&embedded_storage, &[])
    } else {
        (script, arguments)
    };

    let args_bytes: usize = arguments.iter().map(|a| a.len()).sum();
    let (argv, stdin_bytes) = if script.len() <= MAX_ARGV_ELEMENT_BYTES
        && script.len().saturating_add(args_bytes) <= MAX_DIRECT_PAYLOAD_BYTES
    {
        let mut argv = Vec::with_capacity(4 + arguments.len());
        argv.push("/bin/sh".to_owned());
        argv.push("-c".to_owned());
        argv.push(script.to_owned());
        argv.push("hack-local".to_owned());
        for arg in arguments {
            argv.push((*arg).to_owned());
        }
        (argv, Vec::new())
    } else if script.len() <= MAX_STDIN_BYTES
        && script
            .len()
            .saturating_add(STDIN_SCRIPT_WRAPPER.len())
            .saturating_add(args_bytes)
            <= MAX_DIRECT_PAYLOAD_BYTES
    {
        let mut argv = Vec::with_capacity(4 + arguments.len());
        argv.push("/bin/sh".to_owned());
        argv.push("-c".to_owned());
        argv.push(STDIN_SCRIPT_WRAPPER.to_owned());
        argv.push("hack-local".to_owned());
        for arg in arguments {
            argv.push((*arg).to_owned());
        }
        (argv, script.as_bytes().to_vec())
    } else {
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

    let stdout_result = read_stream_bounded(&mut session, &handle, Stream::Stdout, deadline);
    let _ = session.execute(&Request::Release { handle });
    if Instant::now() >= deadline {
        return SettledExec::Uncertain;
    }
    let exit_code = i64::from(code);
    if exit_code == GUEST_IDENTITY_REFUSED {
        return SettledExec::IdentityMismatch;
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

fn stage_temp_file(
    socket_path: &Path,
    session: &mut Session<'_>,
    prefix: &str,
    data: &[u8],
    deadline: Instant,
) -> Result<String, CandidateError> {
    let created = start_and_wait(
        socket_path,
        session,
        vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            r#"umask 077; mktemp "/tmp/${1}.XXXXXX""#.to_owned(),
            "hack-local".to_owned(),
            prefix.to_owned(),
        ],
        Vec::new(),
        false,
        deadline,
    )?;
    let path = created.trim().to_owned();
    if !path.starts_with("/tmp/") || path.contains('\n') || path.contains('\0') {
        return Err(protocol_uncertain(
            "Guest agent returned unexpected staged temp file path.",
        ));
    }
    for chunk in data.chunks(STAGE_CHUNK_BYTES) {
        if let Err(err) = start_and_wait(
            socket_path,
            session,
            vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                r#"test ! -L "$1"; test -f "$1"; cat >> "$1""#.to_owned(),
                "hack-local".to_owned(),
                path.clone(),
            ],
            chunk.to_vec(),
            false,
            deadline,
        ) {
            cleanup_temp_files(socket_path, session, &[&path], deadline);
            return Err(err);
        }
    }
    Ok(path)
}

fn cleanup_temp_files(
    socket_path: &Path,
    session: &mut Session<'_>,
    paths: &[&str],
    deadline: Instant,
) {
    let mut argv = Vec::with_capacity(4 + paths.len());
    argv.push("/bin/sh".to_owned());
    argv.push("-c".to_owned());
    argv.push(r#"rm -f -- "$@""#.to_owned());
    argv.push("hack-local".to_owned());
    for p in paths {
        argv.push((*p).to_owned());
    }
    let _ = start_and_wait(socket_path, session, argv, Vec::new(), false, deadline);
}

fn start_and_wait(
    socket_path: &Path,
    session: &mut Session<'_>,
    argv: Vec<String>,
    stdin_bytes: Vec<u8>,
    background: bool,
    deadline: Instant,
) -> Result<String, CandidateError> {
    let (handle, start_reply) = match admit_start(socket_path, session, argv, stdin_bytes, deadline)
    {
        AdmitStartOutcome::Reply(handle, reply) => (handle, reply),
        AdmitStartOutcome::PreSendErr(err) | AdmitStartOutcome::SendErr(err) => {
            return Err(err);
        }
    };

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

    let stdout_bytes = read_stream_bounded(session, &handle, Stream::Stdout, deadline)?;
    let _ = session.execute(&Request::Release { handle });

    match outcome {
        Ok(0) => String::from_utf8(stdout_bytes)
            .map_err(|_| protocol_uncertain("Guest command returned non-UTF-8 stdout.")),
        Ok(code) if i64::from(code) == GUEST_IDENTITY_REFUSED => Err(CandidateError::new(
            "guest_identity_mismatch",
            "Guest owner, boot or engine identity does not match the receipt; phase retained. Guest output omitted.",
        )),
        Ok(code) => Err(CandidateError::new(
            "guest_command_failed",
            format!("Guest command exited with status {code}."),
        )),
        Err(signal) => Err(protocol_uncertain(format!(
            "Guest command terminated by signal {signal}."
        ))),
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
    use hack_vm_protocol::{ALL_CAPABILITIES, Frame, VERSION, read_frame, write_frame};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    const TEST_BOOT: &str = "11111111-2222-3333-4444-555555555555";
    const TEST_INCARNATION: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    fn spawn_v2_mock<F>(handler: F) -> (std::path::PathBuf, thread::JoinHandle<()>)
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
                        max_frame: 65536,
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

    #[test]
    fn v2_ping_and_exec_roundtrip_with_stdin() {
        let (sock, server) = spawn_v2_mock(|req| match req {
            Request::Start { stdin, .. } => {
                assert_eq!(stdin, b"secret-input");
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
            Some("secret-input"),
            Instant::now() + Duration::from_secs(5),
        )
        .expect("v2 exec should succeed");
        assert_eq!(out, "hello-from-v2\n");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    #[test]
    fn v2_release_guest_cache_uses_native_memory_reclaim() {
        let (sock, server) = spawn_v2_mock(|req| match req {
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
        let (sock, server) = spawn_v2_mock(|_| Some(Response::Invalid {}));
        let err = release_guest_cache(&sock, "owner-tok", "99999999-9999-9999-9999-999999999999")
            .expect_err("mismatched boot id must fail");
        assert_eq!(err.code, "agent_protocol_uncertain");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());
    }

    /// Spawn a real `hack-vm-protocol` wire server that executes `Request::Start` with
    /// `/bin/sh` locally, enforcing the real 4096-byte argv and 32 KiB stdin wire bounds.
    fn spawn_v2_shell_server() -> (std::path::PathBuf, thread::JoinHandle<()>) {
        use std::collections::HashMap;
        use std::io::Write;
        use std::process::{Command, Stdio};
        use std::sync::Mutex;

        let outputs: std::sync::Arc<Mutex<HashMap<String, Vec<u8>>>> =
            std::sync::Arc::new(Mutex::new(HashMap::new()));
        let outputs_clone = std::sync::Arc::clone(&outputs);

        spawn_v2_mock(move |req| match req {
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
    fn v2_exec_handles_scripts_over_4096_bytes_with_arguments_and_exit_codes() {
        let padding = "# ".to_owned() + &"a".repeat(5000) + "\n";
        let script = format!("{padding}printf 'args=%s:%s\\n' \"$1\" \"$2\"\n");
        assert!(script.len() > MAX_ARGV_ELEMENT_BYTES);

        let (sock, server) = spawn_v2_shell_server();
        let out = exec_input_until(
            &sock,
            &script,
            &["first-arg", "second-arg"],
            false,
            None,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("script >4096 bytes should succeed via stdin delivery");
        assert_eq!(out, "args=first-arg:second-arg\n");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());

        let failing_script = format!("{padding}exit 42\n");
        let (sock2, server2) = spawn_v2_shell_server();
        let err = exec_input_until(
            &sock2,
            &failing_script,
            &[],
            false,
            None,
            Instant::now() + Duration::from_secs(10),
        )
        .expect_err("nonzero exit code must propagate");
        assert_eq!(err.code, "guest_command_failed");
        assert!(
            err.message.as_str().contains("42"),
            "expected exit code 42 in message, got {}",
            err.message.as_str()
        );
        server2.join().unwrap();
        let _ = std::fs::remove_dir_all(sock2.parent().unwrap());
    }

    #[test]
    fn v2_exec_handles_large_script_with_stdin_and_stdin_over_32kib() {
        let padding = "# ".to_owned() + &"b".repeat(5000) + "\n";
        let script = format!("{padding}printf '%s:' \"$1\"; wc -c | tr -d ' '\n");
        let large_input = "x".repeat(42_000);
        assert!(script.len() > MAX_ARGV_ELEMENT_BYTES);
        assert!(large_input.len() > MAX_STDIN_BYTES);

        let (sock, server) = spawn_v2_shell_server();
        let out = exec_input_until(
            &sock,
            &script,
            &["tag"],
            false,
            Some(&large_input),
            Instant::now() + Duration::from_secs(15),
        )
        .expect("oversized script + >32 KiB stdin should succeed via chunked staging");
        assert_eq!(out.trim(), "tag:42000");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());

        let huge_script = format!(
            "{}printf 'huge=%s\\n' \"$1\"\n",
            "# ".to_owned() + &"c".repeat(36_000) + "\n"
        );
        assert!(huge_script.len() > MAX_STDIN_BYTES);
        let (sock2, server2) = spawn_v2_shell_server();
        let out2 = exec_input_until(
            &sock2,
            &huge_script,
            &["ok"],
            false,
            None,
            Instant::now() + Duration::from_secs(15),
        )
        .expect(">32 KiB script should succeed via chunked staging");
        assert_eq!(out2, "huge=ok\n");
        server2.join().unwrap();
        let _ = std::fs::remove_dir_all(sock2.parent().unwrap());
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
        .expect("oversized >4096-byte arg with stdin should succeed via staged script");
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
                                max_frame: 65536,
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
                                    // Simulate short work after admission without holding the server watermark lock.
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
    fn v2_exec_maps_exit_86_to_guest_identity_mismatch_and_retries_full() {
        let (sock, server) = spawn_v2_shell_server();
        let err = exec_input_until(
            &sock,
            "exit 86",
            &[],
            false,
            None,
            Instant::now() + Duration::from_secs(5),
        )
        .expect_err("exit 86 must map to guest_identity_mismatch");
        assert_eq!(err.code, "guest_identity_mismatch");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(sock.parent().unwrap());

        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_clone = std::sync::Arc::clone(&attempts);
        let (sock2, server2) = spawn_v2_mock(move |req| match req {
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
            &sock2,
            "true",
            &[],
            false,
            None,
            Instant::now() + Duration::from_secs(5),
        )
        .expect("transient Response::Full should be retried until a slot frees");
        assert_eq!(out, "after-full\n");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server2.join().unwrap();
        let _ = std::fs::remove_dir_all(sock2.parent().unwrap());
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
        let (sock_sig, srv_sig) = spawn_v2_mock(|req| match req {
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
}
