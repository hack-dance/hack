//! Integration tests verifying the event-driven job supervisor parks with near-zero wakeups
//! while silent background jobs are running and immediately captures pipe I/O and child exits.

use hack_vm_agent::{Agent, serve_listener, system::SystemOps};
use hack_vm_protocol::{Handle, Request, Response, Stream};
use std::{
    fs, io,
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

struct TestSystemOps {
    proc_root: PathBuf,
}

impl SystemOps for TestSystemOps {
    fn proc_root(&self) -> &Path {
        &self.proc_root
    }

    fn sync(&self) {}

    fn set_realtime_clock(&self, host_unix_ns: u64) -> io::Result<u64> {
        Ok(host_unix_ns)
    }
}

#[test]
fn job_supervisor_parks_silently_for_idle_background_job_and_captures_output_and_exit() {
    let sock_dir = PathBuf::from(format!("/tmp/hva-idle-{}", std::process::id()));
    let _ = fs::remove_dir_all(&sock_dir);
    fs::create_dir_all(&sock_dir).unwrap();
    let sock_path = sock_dir.join("a.sock");

    let boot = "12345678-0000-4000-a000-000000000021".to_owned();
    let incarnation = "12345678-0000-4000-a000-000000000022".to_owned();
    let system = Arc::new(TestSystemOps {
        proc_root: PathBuf::from("/proc"),
    });
    let agent = Arc::new(Agent::new(
        boot.clone(),
        incarnation.clone(),
        "6.12.0".into(),
        system,
    ));
    let listener = UnixListener::bind(&sock_path).unwrap();
    let server_agent = agent.clone();
    let server = thread::spawn(move || serve_listener(listener, server_agent));

    let handle = Handle {
        boot,
        incarnation,
        id: format!("{:032x}", 1u128),
    };
    assert_eq!(
        agent.dispatch(Request::Start {
            handle: handle.clone(),
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "sleep 1; printf 'after-idle-out\\n'; printf 'after-idle-err\\n' >&2; exit 42"
                    .into(),
            ],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: "/".into(),
            stdin: vec![],
        }),
        Response::Running {}
    );

    // Allow the supervisor to process the Start wakeup and park inside blocking `poll(2)`.
    thread::sleep(Duration::from_millis(150));
    let wakeups_before = agent.supervisor_wakeups();
    thread::sleep(Duration::from_millis(600));
    let wakeups_after = agent.supervisor_wakeups();
    let idle_wakeups = wakeups_after.saturating_sub(wakeups_before);
    assert!(
        idle_wakeups <= 2,
        "supervisor must stay parked during a silent background job (observed {idle_wakeups} wakeups in 600ms)"
    );

    // Wait for the background job to print and exit; supervisor must capture both promptly.
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let status = agent.dispatch(Request::Inspect {
            handle: handle.clone(),
        });
        if status == (Response::Exited { code: 42 }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for exited status, last={status:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Verify stdout and stderr bytes and EOF are captured cleanly.
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    for (stream, target, expected) in [
        (Stream::Stdout, &mut stdout, b"after-idle-out\n".as_slice()),
        (Stream::Stderr, &mut stderr, b"after-idle-err\n".as_slice()),
    ] {
        let mut offset = 0u64;
        loop {
            match agent.dispatch(Request::Output {
                handle: handle.clone(),
                stream,
                offset,
            }) {
                Response::Output {
                    start_offset,
                    bytes,
                    eof,
                    truncated,
                } => {
                    assert!(!truncated);
                    assert_eq!(start_offset, offset);
                    target.extend_from_slice(&bytes);
                    offset += bytes.len() as u64;
                    if eof {
                        break;
                    }
                }
                other => panic!("unexpected Output response: {other:?}"),
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for stream EOF"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(target.as_slice(), expected);
    }

    assert_eq!(
        agent.dispatch(Request::Release { handle }),
        Response::Released {}
    );
    agent.trigger_shutdown();
    server.join().unwrap().unwrap();
    let _ = fs::remove_dir_all(&sock_dir);
}

#[test]
fn job_supervisor_streams_large_stdin_and_handles_exit_before_pipe_eof() {
    let sock_dir = PathBuf::from(format!("/tmp/hva-edge-{}", std::process::id()));
    let _ = fs::remove_dir_all(&sock_dir);
    fs::create_dir_all(&sock_dir).unwrap();
    let sock_path = sock_dir.join("a.sock");

    let boot = "12345678-0000-4000-a000-000000000031".to_owned();
    let incarnation = "12345678-0000-4000-a000-000000000032".to_owned();
    let system = Arc::new(TestSystemOps {
        proc_root: PathBuf::from("/proc"),
    });
    let agent = Arc::new(Agent::new(
        boot.clone(),
        incarnation.clone(),
        "6.12.0".into(),
        system,
    ));
    let listener = UnixListener::bind(&sock_path).unwrap();
    let server_agent = agent.clone();
    let server = thread::spawn(move || serve_listener(listener, server_agent));

    // 1. Large stdin (>64 KiB pipe buffer) exercises POLLOUT wakeups.
    let payload = vec![b'x'; 128 * 1024];
    let h1 = Handle {
        boot: boot.clone(),
        incarnation: incarnation.clone(),
        id: format!("{:032x}", 1u128),
    };
    assert_eq!(
        agent.dispatch(Request::Start {
            handle: h1.clone(),
            argv: vec!["/bin/sh".into(), "-c".into(), "wc -c".into()],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: "/".into(),
            stdin: payload.clone(),
        }),
        Response::Running {}
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while agent.dispatch(Request::Inspect { handle: h1.clone() }) != (Response::Exited { code: 0 })
    {
        assert!(Instant::now() < deadline, "timed out on large stdin job");
        thread::sleep(Duration::from_millis(15));
    }
    let mut out1 = Vec::new();
    let mut off = 0;
    loop {
        let Response::Output { bytes, eof, .. } = agent.dispatch(Request::Output {
            handle: h1.clone(),
            stream: Stream::Stdout,
            offset: off,
        }) else {
            panic!("expected output");
        };
        out1.extend_from_slice(&bytes);
        off += bytes.len() as u64;
        if eof {
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        String::from_utf8(out1).unwrap().trim(),
        payload.len().to_string()
    );
    assert_eq!(
        agent.dispatch(Request::Release { handle: h1 }),
        Response::Released {}
    );

    // 2. Leader exits while a background grandchild still holds stdout open briefly.
    let h2 = Handle {
        boot,
        incarnation,
        id: format!("{:032x}", 2u128),
    };
    assert_eq!(
        agent.dispatch(Request::Start {
            handle: h2.clone(),
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "(sleep 0.2; printf 'from-grandchild\\n') & exit 7".into(),
            ],
            env: vec![("PATH".into(), "/usr/bin:/bin".into())],
            cwd: "/".into(),
            stdin: vec![],
        }),
        Response::Running {}
    );
    while agent.dispatch(Request::Inspect { handle: h2.clone() }) != (Response::Exited { code: 7 })
    {
        assert!(Instant::now() < deadline, "timed out on leader exit");
        thread::sleep(Duration::from_millis(10));
    }
    let mut out2 = Vec::new();
    let mut off2 = 0;
    loop {
        let Response::Output { bytes, eof, .. } = agent.dispatch(Request::Output {
            handle: h2.clone(),
            stream: Stream::Stdout,
            offset: off2,
        }) else {
            panic!("expected output");
        };
        out2.extend_from_slice(&bytes);
        off2 += bytes.len() as u64;
        if eof {
            break;
        }
        assert!(Instant::now() < deadline, "timed out on grandchild EOF");
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(out2, b"from-grandchild\n");
    assert_eq!(
        agent.dispatch(Request::Release { handle: h2 }),
        Response::Released {}
    );

    agent.trigger_shutdown();
    server.join().unwrap().unwrap();
    let _ = fs::remove_dir_all(&sock_dir);
}
