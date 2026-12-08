//! Native `hack-vm-protocol` v2 guest-agent transport for `hack-vmm`.
//!
//! Replaces SmolVM's legacy length-prefixed JSON protocol (`vm_exec` / `Ping`)
//! with Hack's typed binary framed RPC over `AF_VSOCK` (`agent.sock`).
//! Every operation enforces a strict caller deadline and bounded output reads,
//! never auto-starting a VM on connect failure.

use super::agent::{GUEST_PATH, connect_until};
use crate::CandidateError;
use hack_vm_protocol::client::{GuestClient, MemoryStats, Session};
use hack_vm_protocol::{CAP_BOOTSTRAP, CAP_MEMORY, CAP_POWER, Handle, Request, Response, Stream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_CAPTURED_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_ARGV_ELEMENT_BYTES: usize = 4096;
const MAX_STDIN_BYTES: usize = 32_768;
const MAX_DIRECT_PAYLOAD_BYTES: usize = 56 * 1024;
const STAGE_CHUNK_BYTES: usize = 24 * 1024;
const POLL_INITIAL: Duration = Duration::from_millis(2);
const POLL_MAX: Duration = Duration::from_millis(25);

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

static HANDLE_SEQ: AtomicU64 = AtomicU64::new(1);

fn protocol_uncertain(message: impl Into<crate::ErrorMessage>) -> CandidateError {
    CandidateError::new("agent_protocol_uncertain", message)
}

fn next_handle(boot: &str, incarnation: &str) -> Handle {
    let seq = HANDLE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Handle {
        boot: boot.to_owned(),
        incarnation: incarnation.to_owned(),
        id: format!("{nanos:016x}{seq:016x}"),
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
/// Scripts up to 4 KiB and inputs up to 32 KiB execute directly in one `Start` RPC.
/// Scripts between 4 KiB and 32 KiB with no stdin are streamed over `Start.stdin` in one RPC
/// (`mktemp` + `cat` + `/bin/sh "$f" "$@" </dev/null`). Larger scripts or inputs are staged
/// in bounded 24 KiB chunks into private `/tmp` files on the same session and cleaned up on exit.
pub(super) fn exec_input_until(
    path: &Path,
    script: &str,
    arguments: &[&str],
    background: bool,
    input: Option<&str>,
    deadline: Instant,
) -> Result<String, CandidateError> {
    let stream = connect_until(path, deadline)?;
    let rem = remaining_until(deadline, "Guest exec handshake deadline exceeded.")?;
    let mut session = Session::ready(&stream, rem).map_err(|err| {
        protocol_uncertain(format!("hack-vm-agent session handshake failed: {err:?}"))
    })?;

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
            &mut session,
            argv,
            stdin_bytes.to_vec(),
            background,
            deadline,
        );
    }

    // Single-RPC fast path for scripts 4 KiB..32 KiB with no caller stdin
    // (e.g. guest-memory-return.sh, guest-memory-peak.sh).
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
            &mut session,
            "hack-script",
            script.as_bytes(),
            deadline,
        )?)
    } else {
        None
    };

    let staged_input = if need_stage_input {
        match stage_temp_file(&mut session, "hack-stdin", stdin_bytes, deadline) {
            Ok(path) => Some(path),
            Err(err) => {
                if let Some(script_path) = staged_script.as_deref() {
                    cleanup_temp_files(&mut session, &[script_path], deadline);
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

    let result = start_and_wait(&mut session, argv, final_stdin, background, deadline);
    if result.is_err() {
        let mut to_clean = Vec::new();
        if let Some(p) = staged_script.as_deref() {
            to_clean.push(p);
        }
        if let Some(p) = staged_input.as_deref() {
            to_clean.push(p);
        }
        if !to_clean.is_empty() {
            cleanup_temp_files(&mut session, &to_clean, deadline);
        }
    }
    result
}

fn stage_temp_file(
    session: &mut Session<'_>,
    prefix: &str,
    data: &[u8],
    deadline: Instant,
) -> Result<String, CandidateError> {
    let created = start_and_wait(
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
            cleanup_temp_files(session, &[&path], deadline);
            return Err(err);
        }
    }
    Ok(path)
}

fn cleanup_temp_files(session: &mut Session<'_>, paths: &[&str], deadline: Instant) {
    let mut argv = Vec::with_capacity(4 + paths.len());
    argv.push("/bin/sh".to_owned());
    argv.push("-c".to_owned());
    argv.push(r#"rm -f -- "$@""#.to_owned());
    argv.push("hack-local".to_owned());
    for p in paths {
        argv.push((*p).to_owned());
    }
    let _ = start_and_wait(session, argv, Vec::new(), false, deadline);
}

fn start_and_wait(
    session: &mut Session<'_>,
    argv: Vec<String>,
    stdin_bytes: Vec<u8>,
    background: bool,
    deadline: Instant,
) -> Result<String, CandidateError> {
    let handle = next_handle(&session.boot, &session.incarnation);
    let start_req = Request::Start {
        handle: handle.clone(),
        argv,
        env: vec![("PATH".to_owned(), GUEST_PATH.to_owned())],
        cwd: "/".to_owned(),
        stdin: stdin_bytes,
    };
    let start_reply = session.execute(&start_req).map_err(|err| {
        protocol_uncertain(format!("hack-vm-agent failed to start command: {err:?}"))
    })?;

    if background {
        return match start_reply {
            Response::Running {} | Response::Exited { code: 0 } => Ok(String::new()),
            Response::SpawnFailed {} => Err(CandidateError::new(
                "guest_command_failed",
                "Guest background command failed to spawn.",
            )),
            other => Err(protocol_uncertain(format!(
                "Unexpected hack-vm-agent response for background command: {other:?}"
            ))),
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
    use std::time::Duration;

    const TEST_BOOT: &str = "11111111-2222-3333-4444-555555555555";
    const TEST_INCARNATION: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    fn spawn_v2_mock<F>(handler: F) -> (std::path::PathBuf, thread::JoinHandle<()>)
    where
        F: Fn(Request) -> Option<Response> + Send + 'static,
    {
        let dir = std::env::temp_dir().join(format!(
            "hack-av2-{}-{}",
            std::process::id(),
            HANDLE_SEQ.fetch_add(1, Ordering::Relaxed)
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
}
