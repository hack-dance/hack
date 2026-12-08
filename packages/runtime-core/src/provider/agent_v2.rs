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
const POLL_INITIAL: Duration = Duration::from_millis(2);
const POLL_MAX: Duration = Duration::from_millis(25);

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

    let mut argv = Vec::with_capacity(4 + arguments.len());
    argv.push("/bin/sh".to_owned());
    argv.push("-c".to_owned());
    argv.push(script.to_owned());
    argv.push("hack-local".to_owned());
    for arg in arguments {
        argv.push((*arg).to_owned());
    }

    let handle = next_handle(&session.boot, &session.incarnation);
    let stdin_bytes = input.map(|s| s.as_bytes().to_vec()).unwrap_or_default();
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
}
