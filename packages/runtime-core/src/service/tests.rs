use super::*;
use std::io::BufRead;
use std::os::fd::FromRawFd;
use std::sync::Barrier;

/// A fresh private state root short enough for a socket path on every platform.
struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        let mut parent = std::env::temp_dir().canonicalize().unwrap();
        if parent.as_os_str().len() > 40 {
            parent = Path::new("/tmp").canonicalize().unwrap();
        }
        Self(crate::private_test_root(&parent, "hrs"))
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pipe() -> (File, File) {
    let mut fds = [0; 2];
    // SAFETY: a writable two-element array; both descriptors are owned below.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: fresh descriptors from pipe(2), each wrapped exactly once.
    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
}

/// Start `serve` on a thread and wait for its ready line.
fn spawn(
    root: &Path,
    idle: Duration,
) -> (
    std::thread::JoinHandle<Result<Outcome, CandidateError>>,
    Value,
) {
    let options = Options {
        idle,
        drain: DEFAULT_DRAIN,
        signals: false,
        hold_idle: None,
        release_wait: None,
        retrying: None,
    };
    spawn_with(root, options)
}

/// `spawn` for a start right after an owner let go. The test thread has
/// released the locks, but a child another test thread forked may still share
/// them until it runs `exec` (the release gap in the module docs), so this
/// starter keeps retrying until the locks are really free: a wait for the
/// release itself, with only a give-up bound.
fn spawn_after_release(
    root: &Path,
) -> (
    std::thread::JoinHandle<Result<Outcome, CandidateError>>,
    Value,
) {
    let options = Options {
        idle: Duration::from_secs(30),
        drain: DEFAULT_DRAIN,
        signals: false,
        hold_idle: None,
        release_wait: Some(Duration::from_secs(20)),
        retrying: None,
    };
    spawn_with(root, options)
}

/// `spawn` with options of the test's own.
fn spawn_with(
    root: &Path,
    options: Options,
) -> (
    std::thread::JoinHandle<Result<Outcome, CandidateError>>,
    Value,
) {
    let (reader, writer) = pipe();
    let root = root.to_path_buf();
    let handle = std::thread::spawn(move || serve(&root, options, Some(writer)));
    let mut line = String::new();
    std::io::BufReader::new(reader)
        .read_line(&mut line)
        .unwrap();
    (handle, serde_json::from_str(&line).unwrap())
}

fn connect(root: &Path) -> UnixStream {
    UnixStream::connect(paths(root).socket).unwrap()
}

fn ask(stream: &mut UnixStream, request: Value) -> Value {
    frame::write(
        stream,
        &serde_json::to_vec(&request).unwrap(),
        CONTROL_FRAME_LIMIT,
    )
    .unwrap();
    let body = frame::read(stream, Duration::from_secs(5), CONTROL_FRAME_LIMIT).unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn hello(stream: &mut UnixStream) -> Value {
    ask(
        stream,
        json!({"v": 1, "id": "h", "op": "hello", "args": {"client": {"kind": "cli"}}}),
    )
}

fn code(reply: &Value) -> &str {
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["admitted"], false, "{reply}");
    reply["error"]["code"].as_str().unwrap()
}

/// Only a hang can break this bound; the tests prove their properties from
/// results, never from how long a loaded machine took.
const HANG_GUARD: Duration = Duration::from_secs(30);

/// Run `f` on its own thread and fail if it has not returned within `HANG_GUARD`.
fn within<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, received) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = sender.send(f());
    });
    match received.recv_timeout(HANG_GUARD) {
        Ok(value) => value,
        // The call panicked: report its own failure, not a hang.
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            std::panic::resume_unwind(worker.join().unwrap_err())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("the call did not return within {HANG_GUARD:?}: it hung")
        }
    }
}

/// Whether `service.lock` becomes free within ten seconds. Another test thread
/// that forks (one test re-runs this binary) briefly shares every open file
/// description, the lock's included, until its child execs and O_CLOEXEC closes
/// it, so a free lock can look held for that moment.
fn lock_frees(path: &Path) -> bool {
    let started = Instant::now();
    loop {
        if try_lock(path).unwrap().is_some() {
            return true;
        }
        // A bound for the retry only, generous for a loaded machine.
        if started.elapsed() > Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn hello_and_status_name_this_build_and_process() {
    within(move || {
        let root = Root::new();
        let (handle, ready) = spawn(&root.0, Duration::from_secs(30));
        let service = &ready["listening"];
        assert_eq!(service["build_id"], env!("HACK_RUNTIME_BUILD_ID"));
        assert_eq!(service["pid"], std::process::id());
        assert_eq!(service["epoch"].as_str().unwrap().len(), 32);
        let mut stream = connect(&root.0);
        let greeting = hello(&mut stream);
        assert_eq!(greeting["result"]["service"], *service);
        assert_eq!(greeting["result"]["ops"][1]["name"], "service.status");
        let status = call(&root.0, "service.status", json!({})).unwrap();
        assert_eq!(status["service"]["epoch"], service["epoch"]);
        assert_eq!(status["sessions"], 2);
        let record: Value =
            serde_json::from_slice(&std::fs::read(paths(&root.0).record).unwrap()).unwrap();
        assert_eq!(record["epoch"], service["epoch"]);
        let mode = paths(&root.0).socket.symlink_metadata().unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
        call(&root.0, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
        assert!(!paths(&root.0).socket.exists());
        assert!(!paths(&root.0).record.exists());
    });
}

#[test]
fn requests_are_refused_before_admission_for_every_protocol_error() {
    within(move || {
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        let mut stream = connect(&root.0);
        let status = json!({"v": 1, "id": "1", "op": "service.status"});
        assert_eq!(code(&ask(&mut stream, status.clone())), "E_HELLO_REQUIRED");
        assert_eq!(
            code(&ask(&mut stream, json!({"v": 1, "id": "1", "op": "hello"}))),
            "E_BAD_REQUEST"
        );
        hello(&mut stream);
        for (request, expected) in [
            (
                json!({"v": 2, "id": "1", "op": "service.status"}),
                "E_FRAME_VERSION",
            ),
            (
                json!({"v": 1, "id": "1", "op": "graph.unknown"}),
                "E_UNKNOWN_OP",
            ),
            (
                json!({"v": 1, "id": "1", "op": "service.status@2"}),
                "E_OP_VERSION",
            ),
            (
                json!({"v": 1, "id": "1", "op": "service.status", "private": {"values": {}}}),
                "E_PRIVATE_REFUSED",
            ),
            (
                json!({"v": 1, "id": "1", "op": "service.status", "intent": "ab"}),
                "E_BAD_FRAME",
            ),
            (
                json!({"v": 1, "id": "", "op": "service.status"}),
                "E_BAD_FRAME",
            ),
            // Presence is what counts: an explicit null is refused too.
            (
                json!({"v": 1, "id": "1", "op": "service.status", "private": null}),
                "E_PRIVATE_REFUSED",
            ),
            (
                json!({"v": 1, "id": "1", "op": "service.status", "intent": null}),
                "E_BAD_FRAME",
            ),
        ] {
            assert_eq!(code(&ask(&mut stream, request)), expected);
        }
        assert_eq!(ask(&mut stream, status)["ok"], true);
        // An unknown field closes the session after one refusal.
        let refused = ask(
            &mut stream,
            json!({"v": 1, "id": "1", "op": "hello", "extra": 1}),
        );
        assert_eq!(code(&refused), "E_BAD_FRAME");
        assert_eq!(
            frame::read(&mut stream, Duration::from_secs(2), CONTROL_FRAME_LIMIT),
            Err(frame::FrameError::Closed)
        );
        // An oversized length is refused without reading the body.
        let mut stream = connect(&root.0);
        stream
            .write_all(&((CONTROL_FRAME_LIMIT + 1) as u32).to_be_bytes())
            .unwrap();
        let body = frame::read(&mut stream, Duration::from_secs(2), CONTROL_FRAME_LIMIT).unwrap();
        assert_eq!(
            code(&serde_json::from_slice(&body).unwrap()),
            "E_FRAME_TOO_LARGE"
        );
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn concurrent_starts_leave_exactly_one_serving_process() {
    within(move || {
        // The winner cannot go idle until the test releases the hold, so a starter
        // however late still finds it serving: the count does not depend on timing.
        let root = Root::new();
        let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let barrier = Arc::new(Barrier::new(6));
        let (sender, outcomes) = std::sync::mpsc::channel();
        for late in 0..6 {
            let (root, barrier, hold) = (root.0.clone(), Arc::clone(&barrier), Arc::clone(&hold));
            let sender = sender.clone();
            std::thread::spawn(move || {
                barrier.wait();
                // One starter arrives long after the winner's 1 ms idle would
                // have run out: only the hold keeps it a loser.
                if late == 5 {
                    std::thread::sleep(Duration::from_millis(50));
                }
                let options = Options {
                    idle: Duration::from_millis(1),
                    drain: DEFAULT_DRAIN,
                    signals: false,
                    hold_idle: Some(hold),
                    release_wait: None,
                    retrying: None,
                };
                let _ = sender.send(serve(&root, options, None).unwrap());
            });
        }
        let mut seen = Vec::new();
        for _ in 0..5 {
            seen.push(outcomes.recv().unwrap());
        }
        assert_eq!(
            seen,
            vec![Outcome::Lost; 5],
            "only losers can finish while held"
        );
        hold.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(outcomes.recv().unwrap(), Outcome::Idle);
    });
}

#[test]
fn a_loser_announces_lost_and_never_touches_the_winners_socket() {
    within(move || {
        let root = Root::new();
        let (handle, ready) = spawn(&root.0, Duration::from_secs(30));
        let (_second, lost) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(lost, json!({"lost": true}));
        let status = call(&root.0, "service.status", json!({})).unwrap();
        assert_eq!(status["service"]["epoch"], ready["listening"]["epoch"]);
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn a_stale_socket_is_replaced_and_a_planted_file_is_refused() {
    within(move || {
        let root = Root::new();
        let socket = paths(&root.0).socket;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(paths(&root.0).dir)
            .unwrap();
        drop(UnixListener::bind(&socket).unwrap());
        assert!(socket.symlink_metadata().unwrap().file_type().is_socket());
        let (handle, ready) = spawn(&root.0, Duration::from_secs(30));
        assert!(ready["listening"].is_object(), "{ready}");
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();

        std::fs::write(&socket, b"not a socket").unwrap();
        let (handle, refused) = spawn_after_release(&root.0);
        assert_eq!(
            refused,
            json!({"refused": {"code": "service_socket_path_refused"}})
        );
        assert_eq!(
            handle.join().unwrap().unwrap_err().code,
            "service_socket_path_refused"
        );
        assert_eq!(std::fs::read(&socket).unwrap(), b"not a socket");
    });
}

#[test]
fn a_socket_path_over_the_limit_is_refused_before_the_lock() {
    within(move || {
        let root = Root::new();
        let deep = root.0.join("x".repeat(SOCKET_PATH_LIMIT));
        let (handle, refused) = spawn(&deep, Duration::from_secs(30));
        assert_eq!(
            refused,
            json!({"refused": {"code": "service_socket_path_too_long"}})
        );
        assert!(handle.join().unwrap().is_err());
        assert!(!paths(&deep).lock.exists());
    });
}

#[test]
fn idle_exit_stops_listening_and_frees_the_lock() {
    within(move || {
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_millis(200));
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Idle);
        assert!(!paths(&root.0).socket.exists());
        assert_eq!(
            call(&root.0, "service.status", json!({})).unwrap_err().code,
            "service_absent"
        );
        assert!(
            lock_frees(&paths(&root.0).lock),
            "the lock is free after exit"
        );
    });
}

#[test]
fn an_open_session_keeps_the_service_until_it_closes() {
    within(move || {
        // A 1 ms idle that cannot fire until the session is open: once released,
        // the service must still answer, and go idle only after the session closes.
        let root = Root::new();
        let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let options = Options {
            idle: Duration::from_millis(1),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: Some(Arc::clone(&hold)),
            release_wait: None,
            retrying: None,
        };
        let (handle, ready) = spawn_with(&root.0, options);
        // A client that stalls far past the 1 ms idle before it connects.
        std::thread::sleep(Duration::from_millis(50));
        let mut stream = connect(&root.0);
        hello(&mut stream);
        hold.store(false, std::sync::atomic::Ordering::SeqCst);
        let status = call(&root.0, "service.status", json!({})).unwrap();
        assert_eq!(status["service"]["epoch"], ready["listening"]["epoch"]);
        assert!(status["sessions"].as_u64().unwrap() >= 1, "{status}");
        assert_eq!(hello(&mut stream)["ok"], true);
        drop(stream);
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Idle);
    });
}

#[test]
fn retire_ends_every_session_before_the_lock_is_released() {
    within(move || {
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        // One session keeps sending requests as fast as it can.
        let mut busy = connect(&root.0);
        hello(&mut busy);
        let hammer = std::thread::spawn(move || {
            let mut refused = 0;
            loop {
                let request = json!({"v": 1, "id": "9", "op": "service.status"});
                let bytes = serde_json::to_vec(&request).unwrap();
                if frame::write(&mut busy, &bytes, CONTROL_FRAME_LIMIT).is_err() {
                    return refused;
                }
                match frame::read(&mut busy, Duration::from_secs(5), CONTROL_FRAME_LIMIT) {
                    Ok(body) => {
                        let reply: Value = serde_json::from_slice(&body).unwrap();
                        if reply["ok"] == false {
                            assert_eq!(code(&reply), "E_SERVICE_DRAINING");
                            refused += 1;
                        }
                    }
                    Err(_) => return refused,
                }
            }
        });
        // Another holds its session open without sending anything.
        let mut quiet = connect(&root.0);
        hello(&mut quiet);
        call(&root.0, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
        // serve has returned: no session thread is left to answer anyone.
        hammer.join().unwrap();
        assert_eq!(
            frame::read(&mut quiet, Duration::from_secs(2), CONTROL_FRAME_LIMIT),
            Err(frame::FrameError::Closed)
        );
        assert!(lock_frees(&paths(&root.0).lock));
        // The next start takes the freed lock and binds a fresh socket.
        let (handle, ready) = spawn(&root.0, Duration::from_secs(30));
        assert!(ready["listening"].is_object());
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn connections_queued_at_shutdown_are_refused_and_cannot_hold_it_open() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, lock, id) = start(&paths).unwrap().unwrap();
        let (shared, _wake) = prepare(
            &paths,
            Options {
                idle: Duration::from_secs(30),
                drain: DEFAULT_DRAIN,
                signals: false,
                hold_idle: None,
                release_wait: None,
                retrying: None,
            },
            id,
        )
        .unwrap();
        // Two clients connect, the service decides to stop before accepting them,
        // and one of them asks it to retire.
        let mut queued: Vec<_> = (0..2).map(|_| connect(&root.0)).collect();
        // A budget and a per-connection wait no scheduling delay can exhaust:
        // refusal must happen.
        shared.state().queued_wait = HANG_GUARD;
        shared.stop_until(Outcome::Idle, Instant::now() + HANG_GUARD);
        let retire = json!({"v": 1, "id": "r", "op": "service.retire"});
        for stream in &mut queued {
            let bytes = serde_json::to_vec(&retire).unwrap();
            frame::write(stream, &bytes, CONTROL_FRAME_LIMIT).unwrap();
        }
        let stopping = Arc::clone(&shared);
        assert_eq!(
            within(move || shut_down(&stopping, listener)),
            (Outcome::Idle, true)
        );
        for stream in &mut queued {
            let body = frame::read(stream, Duration::from_secs(2), CONTROL_FRAME_LIMIT).unwrap();
            assert_eq!(
                code(&serde_json::from_slice(&body).unwrap()),
                "E_SERVICE_DRAINING"
            );
            assert_eq!(
                frame::read(stream, Duration::from_secs(2), CONTROL_FRAME_LIMIT),
                Err(frame::FrameError::Closed)
            );
        }
        assert_eq!(shared.state().refused, 2);
        assert!(!paths.socket.exists());
        drop(lock);
    });
}

#[test]
fn a_failure_after_bind_is_refused_and_leaves_no_socket() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&paths.record)
            .unwrap();
        let (handle, refused) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(refused, json!({"refused": {"code": "service_io"}}));
        assert!(handle.join().unwrap().is_err());
        assert!(paths.socket.symlink_metadata().is_err());
        assert!(lock_frees(&paths.lock));
    });
}

#[test]
fn a_lock_file_that_is_not_private_or_is_a_symlink_is_refused() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&paths.dir)
            .unwrap();
        std::fs::write(&paths.lock, b"").unwrap();
        std::fs::set_permissions(&paths.lock, std::fs::Permissions::from_mode(0o644)).unwrap();
        let (handle, refused) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(
            refused,
            json!({"refused": {"code": "service_lock_refused"}})
        );
        assert!(handle.join().unwrap().is_err());
        std::fs::remove_file(&paths.lock).unwrap();
        let target = root.0.join("elsewhere.lock");
        std::fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, &paths.lock).unwrap();
        let (handle, refused) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(
            refused,
            json!({"refused": {"code": "service_lock_refused"}})
        );
        assert!(handle.join().unwrap().is_err());
        assert!(!paths.socket.exists());
    });
}

#[test]
fn a_client_never_reaches_another_homes_service_through_a_symlink() {
    within(move || {
        let (a, b) = (Root::new(), Root::new());
        let (handle, ready) = spawn(&b.0, Duration::from_secs(30));
        // Home A's service directory is a symlink to home B's.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(a.0.join("run"))
            .unwrap();
        std::os::unix::fs::symlink(paths(&b.0).dir, paths(&a.0).dir).unwrap();
        assert_eq!(
            call(&a.0, "service.retire", json!({})).unwrap_err().code,
            "aliased_state"
        );
        let status = call(&b.0, "service.status", json!({})).unwrap();
        assert_eq!(status["service"]["epoch"], ready["listening"]["epoch"]);
        call(&b.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn a_client_gives_up_on_a_full_backlog_within_its_deadline() {
    within(move || {
        use std::os::fd::FromRawFd;
        let root = Root::new();
        let paths = paths(&root.0);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&paths.dir)
            .unwrap();
        let listener = UnixListener::bind(&paths.socket).unwrap();
        // A backlog of one (Linux lets listen shrink it), then fill it with
        // non-blocking connections nobody accepts.
        // SAFETY: re-listening on our own bound socket.
        assert_eq!(
            unsafe { libc::listen(std::os::fd::AsRawFd::as_raw_fd(&listener), 1) },
            0
        );
        let mut pending = Vec::new();
        for _ in 0..64 {
            // SAFETY: plain socket creation, owned below.
            let fd =
                unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK, 0) };
            assert!(fd >= 0);
            // SAFETY: a fresh descriptor, wrapped once.
            let stream = unsafe { UnixStream::from_raw_fd(fd) };
            // SAFETY: an all-zero sockaddr_un is valid; the path fits (checked above).
            let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
            address.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (slot, byte) in address
                .sun_path
                .iter_mut()
                .zip(paths.socket.as_os_str().as_encoded_bytes())
            {
                *slot = *byte as libc::c_char;
            }
            let length = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
            // SAFETY: a valid address and length.
            if unsafe { libc::connect(fd, (&address as *const libc::sockaddr_un).cast(), length) }
                != 0
            {
                break;
            }
            pending.push(stream);
        }
        // A connect without its own deadline would block forever on the full
        // backlog: the hang guard is the proof.
        let home = root.0.clone();
        let refused = within(move || {
            super::client::call_within(
                &home,
                "service.status",
                json!({}),
                Duration::from_millis(300),
            )
        });
        assert_eq!(refused.unwrap_err().code, "service_busy");
        drop(listener);
    });
}

#[test]
fn a_duplicate_field_is_refused_and_never_acted_on() {
    within(move || {
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        let mut stream = connect(&root.0);
        hello(&mut stream);
        let raw = br#"{"v":1,"id":"1","op":"service.status","op":"service.retire"}"#;
        frame::write(&mut stream, raw, CONTROL_FRAME_LIMIT).unwrap();
        let body = frame::read(&mut stream, Duration::from_secs(2), CONTROL_FRAME_LIMIT).unwrap();
        assert_eq!(code(&serde_json::from_slice(&body).unwrap()), "E_BAD_FRAME");
        // Still serving: nothing retired it.
        assert!(call(&root.0, "service.status", json!({})).is_ok());
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn the_session_limit_reaches_the_client_as_a_refusal() {
    within(move || {
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        let open: Vec<_> = (0..MAX_SESSIONS)
            .map(|_| {
                let mut stream = connect(&root.0);
                hello(&mut stream);
                stream
            })
            .collect();
        let refused = call(&root.0, "service.status", json!({})).unwrap_err();
        assert_eq!(refused.code, "service_refused");
        assert!(
            refused.message.contains("E_SESSION_LIMIT"),
            "{}",
            refused.message
        );
        drop(open);
        // Sessions end asynchronously; the slots free up shortly.
        let started = Instant::now();
        while call(&root.0, "service.status", json!({})).is_err() {
            assert!(
                started.elapsed() < HANG_GUARD,
                "the session slots never freed"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn a_request_queued_before_idle_expiry_gets_a_refusal_not_silence() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, lock, id) = start(&paths).unwrap().unwrap();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let (shared, _wake) = prepare(&paths, options, id).unwrap();
        let mut queued = connect(&root.0);
        let hello = json!({"v": 1, "id": "h", "op": "hello", "args": {"client": {"kind": "cli"}}});
        let bytes = serde_json::to_vec(&hello).unwrap();
        frame::write(&mut queued, &bytes, CONTROL_FRAME_LIMIT).unwrap();
        shared.state().queued_wait = HANG_GUARD;
        shared.stop_until(Outcome::Idle, Instant::now() + HANG_GUARD);
        let stopping = Arc::clone(&shared);
        assert_eq!(
            within(move || shut_down(&stopping, listener)),
            (Outcome::Idle, true)
        );
        let body = frame::read(&mut queued, Duration::from_secs(2), CONTROL_FRAME_LIMIT).unwrap();
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["id"], "h");
        assert_eq!(code(&reply), "E_SERVICE_DRAINING");
        drop(lock);
    });
}

#[test]
fn a_positional_array_or_a_null_session_is_refused_and_never_acted_on() {
    within(move || {
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        for raw in [
            &br#"[1,"r","service.retire"]"#[..],
            br#"{"v":1,"id":"1","op":"service.retire","session":null}"#,
            br#"{"v":1,"id":"1","op":"service.retire","session":7}"#,
        ] {
            let mut stream = connect(&root.0);
            hello(&mut stream);
            frame::write(&mut stream, raw, CONTROL_FRAME_LIMIT).unwrap();
            let body =
                frame::read(&mut stream, Duration::from_secs(2), CONTROL_FRAME_LIMIT).unwrap();
            assert_eq!(code(&serde_json::from_slice(&body).unwrap()), "E_BAD_FRAME");
            assert!(call(&root.0, "service.status", json!({})).is_ok());
        }
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn partial_requests_queued_at_shutdown_cannot_hold_the_lock() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, lock, id) = start(&paths).unwrap().unwrap();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let (shared, _wake) = prepare(&paths, options, id).unwrap();
        // Each queued peer sends one header byte and then nothing, keeping its end open.
        let stalled: Vec<_> = (0..24)
            .map(|_| {
                let mut stream = connect(&root.0);
                stream.write_all(&[0]).unwrap();
                stream
            })
            .collect();
        // The budget has already run out when stopping begins. Both paths that
        // refuse queued connections must draw on this one instant, so neither may
        // wait on any peer: a path that started a budget of its own would wait on
        // some of the 24 and fail here, whatever the machine's load.
        shared.stop_until(Outcome::Idle, Instant::now());
        let accepting = Arc::clone(&shared);
        let listener = within(move || {
            accept_queued(&accepting, &listener).unwrap();
            listener
        });
        let stopping = Arc::clone(&shared);
        assert_eq!(
            within(move || shut_down(&stopping, listener)),
            (Outcome::Idle, true)
        );
        assert_eq!(
            shared.state().refused,
            0,
            "a queued peer was waited on after the budget"
        );
        drop(stalled);
        drop(lock);
    });
}

#[test]
fn a_connection_accepted_after_stop_is_refused_not_handed_to_a_worker() {
    within(move || {
        // The interleaving where a retire wakes the accept loop while a client is
        // queued: stopping is already set when accept_queued takes the connection.
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, lock, id) = start(&paths).unwrap().unwrap();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let (shared, _wake) = prepare(&paths, options, id).unwrap();
        let mut queued = connect(&root.0);
        let hello = json!({"v": 1, "id": "q", "op": "hello", "args": {"client": {"kind": "cli"}}});
        let bytes = serde_json::to_vec(&hello).unwrap();
        frame::write(&mut queued, &bytes, CONTROL_FRAME_LIMIT).unwrap();
        shared.state().queued_wait = HANG_GUARD;
        shared.stop_until(Outcome::Retired, Instant::now() + HANG_GUARD);
        accept_queued(&shared, &listener).unwrap();
        assert_eq!(shared.state().sessions, 0, "no worker was started");
        let body = frame::read(&mut queued, Duration::from_secs(2), CONTROL_FRAME_LIMIT).unwrap();
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["id"], "q");
        assert_eq!(code(&reply), "E_SERVICE_DRAINING");
        assert_eq!(shut_down(&shared, listener), (Outcome::Retired, true));
        drop(lock);
    });
}

#[test]
fn a_replaced_lock_file_never_lets_a_second_service_start_beside_a_live_one() {
    within(move || {
        // The lock file of a serving process is removed. A second starter
        // finds the directory still locked and loses; the first still serves.
        let root = Root::new();
        let (handle, ready) = spawn(&root.0, Duration::from_secs(30));
        std::fs::remove_file(paths(&root.0).lock).unwrap();
        let (second, lost) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(lost, json!({"lost": true}));
        assert_eq!(second.join().unwrap().unwrap(), Outcome::Lost);
        let status = call(&root.0, "service.status", json!({})).unwrap();
        assert_eq!(status["service"]["epoch"], ready["listening"]["epoch"]);
        call(&root.0, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
    });
}

#[test]
fn a_socket_something_listens_on_is_never_unlinked() {
    within(move || {
        // Holding both locks does not prove a socket stale: a listener at the
        // path (one that escaped the locks) must be refused, not replaced.
        let root = Root::new();
        let paths = paths(&root.0);
        private_directory(&paths.dir).unwrap();
        let listening = UnixListener::bind(&paths.socket).unwrap();
        let (handle, refused) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(refused, json!({"refused": {"code": "service_socket_live"}}));
        assert_eq!(
            handle.join().unwrap().unwrap_err().code,
            "service_socket_live"
        );
        assert!(
            paths
                .socket
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_socket()
        );
        drop(listening);
    });
}

#[test]
fn a_panicking_session_or_request_still_gives_back_its_count() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        let (_listener, lock, id) = start(&paths).unwrap().unwrap();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let (shared, _wake) = prepare(&paths, options, id).unwrap();
        {
            let mut state = shared.state();
            state.sessions = 1;
            state.busy = 1;
        }
        let panicking = Arc::clone(&shared);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _slot = SessionSlot {
                shared: &panicking,
                id: 0,
            };
            let _busy = Busy(&panicking);
            panic!("a handler failed");
        }));
        assert!(result.is_err());
        let state = shared.state();
        assert_eq!((state.sessions, state.busy), (0, 0));
        drop(state);
        drop(lock);
    });
}

#[test]
fn a_drain_that_runs_out_of_time_says_so_and_keeps_the_lock() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, lock, id) = start(&paths).unwrap().unwrap();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let (shared, _wake) = prepare(&paths, options, id).unwrap();
        // A request that never finishes, and a bound that has already run out.
        {
            let mut state = shared.state();
            state.busy = 1;
            state.shutdown_wait = Duration::ZERO;
        }
        shared.stop_until(Outcome::Retired, Instant::now());
        assert_eq!(shut_down(&shared, listener), (Outcome::Retired, false));
        assert_eq!(
            settle(lock, false).unwrap_err().code,
            "service_drain_timeout"
        );
        // Ownership is still held: no successor can start beside the worker.
        assert!(try_lock(&paths.lock).unwrap().is_none());
        assert!(lock_directory(&paths.dir).unwrap().is_none());
    });
}

#[test]
fn a_starter_never_runs_while_another_holds_the_directory() {
    within(move || {
        let root = Root::new();
        let paths = paths(&root.0);
        private_directory(&paths.dir).unwrap();
        let starting = lock_directory(&paths.dir).unwrap().unwrap();
        let (handle, lost) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(lost, json!({"lost": true}));
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Lost);
        assert!(!paths.socket.exists());
        drop(starting);
        let (handle, ready) = spawn_after_release(&root.0);
        assert!(ready["listening"].is_object(), "{ready}");
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn a_socket_the_probe_cannot_reach_is_kept_and_reported_unverified() {
    within(move || {
        // Permission bits do not stop root, whose probe would reach the socket.
        if euid() == 0 {
            return;
        }
        let root = Root::new();
        let paths = paths(&root.0);
        private_directory(&paths.dir).unwrap();
        drop(UnixListener::bind(&paths.socket).unwrap());
        std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o000)).unwrap();
        let (handle, refused) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(
            refused,
            json!({"refused": {"code": "service_socket_unverified"}})
        );
        assert!(handle.join().unwrap().is_err());
        assert!(
            paths
                .socket
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_socket()
        );
    });
}

#[test]
fn a_replaced_lock_file_during_a_drain_still_leaves_one_owner() {
    within(move || {
        // A drains: its socket is already unlinked and a request may still run.
        // Someone removes `service.lock`. A new starter must still lose.
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, ownership, id) = start(&paths).unwrap().unwrap();
        unlink_if(&paths.socket, id);
        std::fs::remove_file(&paths.lock).unwrap();
        let (handle, lost) = spawn(&root.0, Duration::from_secs(30));
        assert_eq!(lost, json!({"lost": true}));
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Lost);
        assert!(!paths.socket.exists(), "the loser bound nothing");
        drop((listener, ownership));
        let (handle, ready) = spawn_after_release(&root.0);
        assert!(ready["listening"].is_object(), "{ready}");
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn a_starter_that_loses_in_the_release_gap_serves_once_the_owner_lets_go() {
    within(move || {
        // The owner drains (socket unlinked) and keeps both locks. A starter
        // loses, sees no socket answer and enters its retry window; only then
        // does the owner let go. The starter must serve, not report "lost".
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, ownership, id) = start(&paths).unwrap().unwrap();
        unlink_if(&paths.socket, id);
        let (retrying, entered) = std::sync::mpsc::channel();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: Some(Duration::from_secs(20)),
            retrying: Some(retrying),
        };
        let (reader, writer) = pipe();
        let starter_root = root.0.clone();
        let handle = std::thread::spawn(move || serve(&starter_root, options, Some(writer)));
        entered.recv().unwrap();
        drop((listener, ownership));
        let mut line = String::new();
        std::io::BufReader::new(reader)
            .read_line(&mut line)
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert!(ready["listening"].is_object(), "{ready}");
        call(&root.0, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
    });
}

#[test]
fn a_starter_that_loses_to_an_answering_owner_reports_lost_at_once() {
    within(move || {
        // A live owner's socket answers: the loss is final, with no retry
        // window, however long that window would be.
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        let (retrying, entered) = std::sync::mpsc::channel();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: Some(HANG_GUARD * 2),
            retrying: Some(retrying),
        };
        let (second, lost) = spawn_with(&root.0, options);
        assert_eq!(lost, json!({"lost": true}));
        assert_eq!(second.join().unwrap().unwrap(), Outcome::Lost);
        assert!(entered.try_recv().is_err(), "no retry window was entered");
        call(&root.0, "service.retire", json!({})).unwrap();
        handle.join().unwrap().unwrap();
    });
}

#[test]
fn no_attempt_begins_after_the_release_window() {
    within(move || {
        // A zero window: the starter loses, finds no socket and enters the
        // window, which has already ended. It must report "lost" having made
        // no second attempt; the attempts are counted, not raced.
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, ownership, id) = start(&paths).unwrap().unwrap();
        unlink_if(&paths.socket, id);
        let (retrying, attempts) = std::sync::mpsc::channel();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: Some(Duration::ZERO),
            retrying: Some(retrying),
        };
        assert_eq!(serve(&root.0, options, None).unwrap(), Outcome::Lost);
        assert_eq!(attempts.try_iter().collect::<Vec<_>>(), vec!["window"]);
        drop((listener, ownership));
    });
}

#[test]
fn the_retry_probe_never_follows_a_symlinked_socket_path() {
    within(move || {
        // Both locks are held and the socket path is a symlink to nothing. The
        // checked probe refuses the path, so the starter loses at once; a probe
        // that followed the link would read "absent" and enter the window.
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, ownership, id) = start(&paths).unwrap().unwrap();
        unlink_if(&paths.socket, id);
        std::os::unix::fs::symlink(root.0.join("nowhere.sock"), &paths.socket).unwrap();
        let (retrying, attempts) = std::sync::mpsc::channel();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: Some(HANG_GUARD * 2),
            retrying: Some(retrying),
        };
        assert_eq!(serve(&root.0, options, None).unwrap(), Outcome::Lost);
        assert!(attempts.try_recv().is_err(), "no retry window was entered");
        drop((listener, ownership));
    });
}

#[test]
fn a_listening_line_nobody_takes_ends_the_service_with_everything_released() {
    within(move || {
        let root = Root::new();
        let (reader, writer) = pipe();
        // SAFETY: scalar fcntl and write calls on this test's own descriptor.
        unsafe {
            let fd = writer.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            let byte = [0u8; 1];
            while libc::write(fd, byte.as_ptr().cast(), 1) > 0 {}
            libc::fcntl(fd, libc::F_SETFL, flags);
        }
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let error = serve(&root.0, options, Some(writer)).unwrap_err();
        assert_eq!(error.code, "service_notify_failed");
        assert!(!paths(&root.0).socket.exists());
        assert!(!paths(&root.0).record.exists());
        assert!(lock_frees(&paths(&root.0).lock));
        drop(reader);
    });
}

/// A fake service at `root`'s socket path: it accepts one connection, reads
/// the hello frame, then runs `then` on the stream.
fn fake_service(
    root: &Path,
    then: impl FnOnce(UnixStream) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let paths = paths(root);
    private_directory(&paths.dir).unwrap();
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        frame::read(&mut stream, Duration::from_secs(5), CONTROL_FRAME_LIMIT).unwrap();
        then(stream);
    })
}

#[test]
fn a_connection_that_closes_without_a_reply_is_service_closed() {
    within(move || {
        let root = Root::new();
        let server = fake_service(&root.0, drop);
        assert_eq!(
            call(&root.0, "service.retire", json!({})).unwrap_err().code,
            "service_closed"
        );
        server.join().unwrap();
    });
}

#[test]
fn a_malformed_reply_stays_a_protocol_error() {
    within(move || {
        let root = Root::new();
        let server = fake_service(&root.0, |mut stream| {
            let reply = json!({"v": 1, "id": "not-the-request", "ok": true, "result": {}});
            frame::write(
                &mut stream,
                &serde_json::to_vec(&reply).unwrap(),
                CONTROL_FRAME_LIMIT,
            )
            .unwrap();
        });
        assert_eq!(
            call(&root.0, "service.retire", json!({})).unwrap_err().code,
            "service_protocol"
        );
        server.join().unwrap();
    });
}

#[test]
fn a_partial_reply_from_a_peer_that_stays_connected_is_not_service_closed() {
    within(move || {
        let root = Root::new();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let server = fake_service(&root.0, move |mut stream| {
            stream.write_all(&[0, 0]).unwrap();
            // Keep the connection open until the client has given up.
            let _ = released.recv();
            drop(stream);
        });
        let error = super::client::call_within(
            &root.0,
            "service.retire",
            json!({}),
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert_eq!(error.code, "service_io", "{}", error.message);
        release.send(()).unwrap();
        server.join().unwrap();
    });
}

#[test]
fn no_refusal_starts_after_shutdown_closed_the_sessions() {
    within(move || {
        // Shutdown has marked the sessions closing. An unreadable request then
        // gets no reply at all: the client sees a clean close, not a frame
        // that shutdown could cut.
        let root = Root::new();
        let paths = paths(&root.0);
        let (listener, lock, id) = start(&paths).unwrap().unwrap();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let (shared, _wake) = prepare(&paths, options, id).unwrap();
        let mut stream = connect(&root.0);
        accept_queued(&shared, &listener).unwrap();
        assert_eq!(hello(&mut stream)["ok"], true);
        shared.state().closing = true;
        frame::write(&mut stream, b"not json", CONTROL_FRAME_LIMIT).unwrap();
        assert_eq!(
            frame::read(&mut stream, Duration::from_secs(5), CONTROL_FRAME_LIMIT).unwrap_err(),
            frame::FrameError::Closed
        );
        drop(stream);
        drop((listener, lock));
    });
}

#[test]
fn runtime_admit_images_rpc_evaluates_batches_and_bounds() {
    within(move || {
        let root = Root::new();
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        let admitted = call(
            &root.0,
            "runtime.admit_images",
            json!({
                "references": ["alpine:3.20", "nginx:1.27"],
                "policy_flags": []
            }),
        )
        .unwrap();
        assert_eq!(admitted["ok"], true);
        let items = admitted["value"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["reference"], "docker.io/library/alpine:3.20");
        assert_eq!(items[0]["kind"], "docker_hub");
        assert_eq!(items[1]["reference"], "docker.io/library/nginx:1.27");
        assert_eq!(items[1]["kind"], "docker_hub");

        // Local registry without allowlist returns structured CandidateError envelope.
        let refused = call(
            &root.0,
            "runtime.admit_images",
            json!({
                "references": ["localhost:5000/private-canary:latest"],
                "policy_flags": []
            }),
        )
        .unwrap();
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"]["code"], "registry_image");
        assert!(!refused.to_string().contains("canary"));

        // Local registry succeeds when allowed via policy_flags.
        let allowed = call(
            &root.0,
            "runtime.admit_images",
            json!({
                "references": ["localhost:5000/app:latest"],
                "policy_flags": ["--allow-local-registry", "http://localhost:5000"]
            }),
        )
        .unwrap();
        assert_eq!(allowed["ok"], true);
        assert_eq!(allowed["value"][0]["kind"], "registry");

        // Oversized batch is refused at the protocol boundary.
        let mut stream = connect(&root.0);
        hello(&mut stream);
        let too_many: Vec<String> = (0..65).map(|i| format!("alpine:{i}")).collect();
        let over = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "over",
                "op": "runtime.admit_images",
                "args": {"references": too_many}
            }),
        );
        assert_eq!(code(&over), "E_BAD_REQUEST");
        // Candidate-dependent ops validate run_id first and refuse without candidate context.
        let bad_run = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "bad-run",
                "op": "graph.status",
                "args": {"run_id": "not-a-run-id"}
            }),
        );
        assert_eq!(code(&bad_run), "E_BAD_REQUEST");
        let missing_candidate = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "no-cand",
                "op": "graph.status",
                "args": {"run_id": "a".repeat(32)}
            }),
        );
        assert_eq!(code(&missing_candidate), "E_SERVICE_UNAVAILABLE");

        drop(stream);
        call(&root.0, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
    });
}

#[test]
fn retire_best_effort_retires_live_service_and_is_noop_when_absent() {
    within(move || {
        let root = Root::new();
        // Absent service: no-op and creates no directory.
        retire_best_effort(&root.0, Duration::from_millis(200));
        assert!(!paths(&root.0).dir.exists());

        // Live service: cleanly retired and socket removed.
        let (handle, _) = spawn(&root.0, Duration::from_secs(30));
        assert!(paths(&root.0).socket.exists());
        retire_best_effort(&root.0, Duration::from_millis(500));
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
        assert!(!paths(&root.0).socket.exists());
    });
}

#[test]
fn expanded_read_only_control_plane_ops_execute_with_candidate_and_enforce_bounds() {
    within(move || {
        let home = Root::new();
        let project = Root::new();
        let compose_dir = project.0.join(".hack");
        std::fs::create_dir_all(&compose_dir).unwrap();
        let compose_body = "services:\n  web:\n    image: alpine:3.20\n";
        std::fs::write(compose_dir.join("docker-compose.yml"), compose_body).unwrap();

        let candidate = crate::Candidate::discover(&home.0).unwrap();
        let state_root = candidate.state_root.clone();
        let (reader, writer) = pipe();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let handle = std::thread::spawn(move || serve_candidate(candidate, options, Some(writer)));
        let mut line = String::new();
        std::io::BufReader::new(reader)
            .read_line(&mut line)
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert!(ready.get("listening").is_some(), "{ready}");

        // 1. runtime.setup_inspect
        let setup = call(&state_root, "runtime.setup_inspect", json!({})).unwrap();
        assert_eq!(setup["ok"], true, "{setup}");
        assert!(setup["value"]["installation_state"].is_string());

        // 2. runtime.managed_hostname_authority (uninitialized home reports provider_state)
        let authority = call(&state_root, "runtime.managed_hostname_authority", json!({})).unwrap();
        assert_eq!(authority["ok"], false, "{authority}");
        assert_eq!(authority["error"]["code"], "provider_state", "{authority}");

        // 3. runtime.check_project_share
        let share = call(
            &state_root,
            "runtime.check_project_share",
            json!({
                "project_share": project.0.to_str().unwrap(),
                "unfiltered_source": true,
            }),
        )
        .unwrap();
        assert_eq!(share["ok"], true, "{share}");

        // 4. project.source_size
        let size = call(
            &state_root,
            "project.source_size",
            json!({
                "project": project.0.to_str().unwrap(),
            }),
        )
        .unwrap();
        assert_eq!(size["ok"], true, "{size}");
        assert!(size["value"]["total_bytes"].as_u64().is_some());

        // 5. project.plan (plain and normalized)
        let planned = call(
            &state_root,
            "project.plan",
            json!({
                "project": project.0.to_str().unwrap(),
                "file": ".hack/docker-compose.yml",
            }),
        )
        .unwrap();
        assert_eq!(planned["ok"], true, "{planned}");
        let original_sha = planned["value"]["plan"]["compose_sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        let namespace = planned["value"]["plan"]["namespace"]
            .as_str()
            .unwrap()
            .to_owned();

        let normalized_path = project.0.join("normalized.json");
        std::fs::write(&normalized_path, compose_body).unwrap();
        let planned_norm = call(
            &state_root,
            "project.plan",
            json!({
                "project": project.0.to_str().unwrap(),
                "file": ".hack/docker-compose.yml",
                "normalized_file": normalized_path.to_str().unwrap(),
                "expect_original": original_sha,
                "expect_namespace": namespace,
            }),
        )
        .unwrap();
        assert_eq!(planned_norm["ok"], true, "{planned_norm}");
        assert_eq!(
            planned_norm["value"]["plan"]["namespace"],
            planned["value"]["plan"]["namespace"]
        );

        // 6. graph.inspect (with optional startup_wait/report_lease_wait),
        //    graph.retained_preflight, graph.restore_selection, graph.source_compatibility,
        //    and graph.foreground_owner on an unreserved run id.
        let run_id = "a".repeat(32);
        let inspected = call(&state_root, "graph.inspect", json!({ "run_id": run_id })).unwrap();
        assert!(inspected["ok"].is_boolean(), "{inspected}");
        let inspected_startup = call(
            &state_root,
            "graph.inspect",
            json!({ "run_id": run_id, "startup_wait": true, "report_lease_wait": true }),
        )
        .unwrap();
        assert!(inspected_startup["ok"].is_boolean(), "{inspected_startup}");
        #[cfg(target_os = "macos")]
        {
            let preflight = call(
                &state_root,
                "graph.retained_preflight",
                json!({ "run_id": run_id, "report_lease_wait": true }),
            )
            .unwrap();
            assert!(preflight["ok"].is_boolean(), "{preflight}");
            let selection = call(
                &state_root,
                "graph.restore_selection",
                json!({ "run_id": run_id, "report_lease_wait": true }),
            )
            .unwrap();
            assert!(selection["ok"].is_boolean(), "{selection}");
        }
        #[cfg(not(target_os = "macos"))]
        {
            for op in ["graph.retained_preflight", "graph.restore_selection"] {
                let err = call(
                    &state_root,
                    op,
                    json!({ "run_id": run_id, "report_lease_wait": true }),
                )
                .unwrap_err();
                assert_eq!(err.code, "service_refused");
                assert!(err.message.contains("E_UNSUPPORTED_HOST"), "{err:?}");
            }
        }
        let expect_plan = planned_norm["value"]["plan_id"].as_str().unwrap();
        let compat = call(
            &state_root,
            "graph.source_compatibility",
            json!({
                "run_id": run_id,
                "project": project.0.to_str().unwrap(),
                "file": ".hack/docker-compose.yml",
                "normalized_file": normalized_path.to_str().unwrap(),
                "expect_original": original_sha,
                "expect_namespace": namespace,
                "expect_plan": expect_plan,
                "report_lease_wait": true,
            }),
        )
        .unwrap();
        assert!(compat["ok"].is_boolean(), "{compat}");
        #[cfg(target_os = "macos")]
        {
            let owner = call(
                &state_root,
                "graph.foreground_owner",
                json!({ "run_id": run_id }),
            )
            .unwrap();
            assert!(owner["ok"].is_boolean(), "{owner}");
            let cleanup = call(&state_root, "graph.cleanup", json!({ "run_id": run_id })).unwrap();
            assert!(cleanup["ok"].is_boolean(), "{cleanup}");
        }
        #[cfg(not(target_os = "macos"))]
        {
            let err = call(
                &state_root,
                "graph.foreground_owner",
                json!({ "run_id": run_id }),
            )
            .unwrap_err();
            assert_eq!(err.code, "service_refused");
            assert!(err.message.contains("E_UNSUPPORTED_HOST"), "{err:?}");
        }

        // Reuse a single session across multiple calls and verify strict protocol bounds.
        let mut stream = connect(&state_root);
        let greeting = hello(&mut stream);
        let op_names: Vec<&str> = greeting["result"]["ops"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        for expected in [
            "runtime.setup_inspect",
            "runtime.check_project_share",
            "runtime.managed_hostname_authority",
            "graph.inspect",
            "graph.retained_preflight",
            "graph.restore_selection",
            "graph.source_compatibility",
            "graph.foreground_owner",
            "graph.sleep",
            "graph.wake",
            "graph.cleanup",
            "project.plan",
            "project.source_size",
        ] {
            assert!(op_names.contains(&expected), "missing op {expected}");
        }
        for (op, args) in [
            ("runtime.setup_inspect", json!({ "quiescence": true })),
            ("runtime.setup_inspect", json!({ "unknown": true })),
            (
                "runtime.check_project_share",
                json!({ "project_share": "relative/path", "unfiltered_source": true }),
            ),
            (
                "runtime.check_project_share",
                json!({ "project_share": project.0.to_str().unwrap(), "unfiltered_source": false }),
            ),
            ("runtime.managed_hostname_authority", json!({ "extra": 1 })),
            (
                "project.plan",
                json!({ "project": "relative/path", "file": "docker-compose.yml" }),
            ),
            (
                "project.plan",
                json!({
                    "project": project.0.to_str().unwrap(),
                    "file": ".hack/docker-compose.yml",
                    "normalized_file": normalized_path.to_str().unwrap()
                }),
            ),
            ("project.source_size", json!({ "project": "relative/path" })),
            ("graph.inspect", json!({ "run_id": "invalid" })),
            (
                "graph.inspect",
                json!({ "run_id": run_id, "startup_wait": "yes" }),
            ),
            ("graph.retained_preflight", json!({ "run_id": "invalid" })),
            (
                "graph.retained_preflight",
                json!({ "run_id": run_id, "extra": 1 }),
            ),
            ("graph.restore_selection", json!({ "run_id": "invalid" })),
            (
                "graph.source_compatibility",
                json!({
                    "run_id": run_id,
                    "project": "relative/path",
                    "file": ".hack/docker-compose.yml",
                    "normalized_file": normalized_path.to_str().unwrap(),
                    "expect_original": original_sha,
                    "expect_namespace": namespace,
                    "expect_plan": expect_plan,
                }),
            ),
            (
                "graph.source_compatibility",
                json!({
                    "run_id": run_id,
                    "project": project.0.to_str().unwrap(),
                    "file": ".hack/docker-compose.yml",
                    "normalized_file": normalized_path.to_str().unwrap(),
                    "expect_original": original_sha,
                    "expect_namespace": namespace,
                    "expect_plan": "not-a-hash",
                }),
            ),
            ("graph.foreground_owner", json!({ "run_id": "invalid" })),
            ("graph.sleep", json!({ "run_id": "invalid" })),
            ("graph.wake", json!({ "run_id": "invalid" })),
            (
                "graph.wake",
                json!({ "run_id": run_id, "expected_containers": {} }),
            ),
            (
                "graph.wake",
                json!({ "run_id": run_id, "expected_containers": { "web": "not-64-hex" } }),
            ),
            (
                "graph.wake",
                json!({ "run_id": run_id, "expected_containers": { "bad/service": "a".repeat(64) } }),
            ),
            ("graph.cleanup", json!({ "run_id": "invalid" })),
            (
                "graph.cleanup",
                json!({ "run_id": run_id, "remove_data": true }),
            ),
        ] {
            let reply = ask(
                &mut stream,
                json!({ "v": 1, "id": "bound", "op": op, "args": args }),
            );
            assert_eq!(code(&reply), "E_BAD_REQUEST", "{op} with {args}: {reply}");
        }

        // Holding the provider lease causes report_lease_wait reads to refuse with
        // E_LEASE_WAIT_FALLBACK without closing the session.
        let test_candidate = crate::Candidate::discover(&home.0).unwrap();
        #[cfg(not(target_os = "macos"))]
        let _alias_dir = crate::provider::state::LinuxTestAliasDir::new();
        #[cfg(target_os = "macos")]
        let mut owner = crate::provider::state::Owner::create(
            &test_candidate,
            crate::provider::Profile::Research,
            None,
            crate::provider::NetworkIntent::Isolated,
        )
        .unwrap();
        #[cfg(not(target_os = "macos"))]
        let mut owner = crate::provider::state::Owner::create_in_alias_dir_for_test(
            &test_candidate,
            crate::provider::Profile::Research,
            None,
            crate::provider::NetworkIntent::Isolated,
            None,
            None,
            &_alias_dir,
        )
        .unwrap();
        owner.phase = "running".into();
        owner.guest_boot_id = Some("00000000-0000-4000-8000-000000000001".into());
        owner.save(&test_candidate).unwrap();
        let pool_dir = state_root.join("run/smolvm");
        let reserved_run_dir = state_root.join("run/graphs").join(&run_id);
        crate::provider::state::private_directory(&reserved_run_dir).unwrap();
        let _held_lease = crate::provider::state::Lock::acquire(&pool_dir).unwrap();
        let contended = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "lw",
                "op": "graph.inspect",
                "args": { "run_id": run_id, "startup_wait": true, "report_lease_wait": true }
            }),
        );
        assert_eq!(code(&contended), "E_LEASE_WAIT_FALLBACK", "{contended}");
        // Session stays open and usable after E_LEASE_WAIT_FALLBACK.
        let status_after = ask(
            &mut stream,
            json!({ "v": 1, "id": "st", "op": "service.status" }),
        );
        assert_eq!(status_after["ok"], true, "{status_after}");
        drop(_held_lease);
        let _ = std::fs::remove_file(&owner.short_home);

        drop(stream);
        call(&state_root, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
    });
}

#[test]
fn warm_up_and_image_ensure_warm_ops_advertise_validate_and_fallback_cleanly() {
    within(move || {
        let home = Root::new();
        let candidate = crate::Candidate::discover(&home.0).unwrap();
        let state_root = candidate.state_root.clone();
        let (reader, writer) = pipe();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let handle = std::thread::spawn(move || serve_candidate(candidate, options, Some(writer)));
        let mut line = String::new();
        std::io::BufReader::new(reader)
            .read_line(&mut line)
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert!(ready.get("listening").is_some(), "{ready}");

        let mut stream = connect(&state_root);
        let greeting = hello(&mut stream);
        let op_names: Vec<&str> = greeting["result"]["ops"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        assert!(op_names.contains(&"runtime.up_warm"));
        assert!(op_names.contains(&"image.ensure_warm"));

        // Uninitialized pool -> E_NEEDS_FULL_UP, keeping session alive.
        let cold_up = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "cold-up",
                "op": "runtime.up_warm",
                "args": {
                    "profile": "development",
                    "internet": true,
                    "report_lease_wait": true
                }
            }),
        );
        assert_eq!(code(&cold_up), "E_NEEDS_FULL_UP", "{cold_up}");

        // Empty batch succeeds immediately on image.ensure_warm.
        let empty_images = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "empty-img",
                "op": "image.ensure_warm",
                "args": { "jobs": [], "policy_flags": [] }
            }),
        );
        assert_eq!(empty_images["ok"], true, "{empty_images}");
        assert_eq!(empty_images["result"]["ok"], true, "{empty_images}");
        assert_eq!(empty_images["result"]["value"], json!([]));

        // Unloaded image (batch & single) and refresh mode -> E_NEEDS_FULL_IMAGE_ENSURE,
        // without creating run/image-builds on an uninitialized state root.
        let batch_miss = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "batch-miss",
                "op": "image.ensure_warm",
                "args": {
                    "jobs": [["alpine:3.20", "native"]],
                    "policy_flags": []
                }
            }),
        );
        assert_eq!(
            code(&batch_miss),
            "E_NEEDS_FULL_IMAGE_ENSURE",
            "{batch_miss}"
        );
        assert!(!state_root.join("run/image-builds").exists());

        let single_miss = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "single-miss",
                "op": "image.ensure_warm",
                "args": {
                    "jobs": [["alpine:3.20", "native"]],
                    "policy_flags": [],
                    "single": true
                }
            }),
        );
        assert_eq!(
            code(&single_miss),
            "E_NEEDS_FULL_IMAGE_ENSURE",
            "{single_miss}"
        );

        let refresh_miss = ask(
            &mut stream,
            json!({
                "v": 1,
                "id": "refresh-miss",
                "op": "image.ensure_warm",
                "args": {
                    "jobs": [["alpine:3.20", "native"]],
                    "policy_flags": ["--image-tag-mode", "refresh"]
                }
            }),
        );
        assert_eq!(
            code(&refresh_miss),
            "E_NEEDS_FULL_IMAGE_ENSURE",
            "{refresh_miss}"
        );

        // Strict argument validation -> E_BAD_REQUEST.
        let too_many: Vec<Value> = (0..65)
            .map(|i| json!([format!("alpine:{i}"), "native"]))
            .collect();
        for (op, args) in [
            ("runtime.up_warm", json!({ "profile": "invalid" })),
            (
                "runtime.up_warm",
                json!({ "profile": "development", "bridges": 1, "minimum_bridges": 1 }),
            ),
            (
                "runtime.up_warm",
                json!({ "profile": "development", "internet": true, "allow_hosts": ["example.com"] }),
            ),
            (
                "runtime.up_warm",
                json!({ "profile": "development", "project_share": "/tmp/p" }),
            ),
            (
                "runtime.up_warm",
                json!({ "profile": "development", "project_share": "relative", "unfiltered_source": true }),
            ),
            (
                "runtime.up_warm",
                json!({ "profile": "development", "prepared_base": "off" }),
            ),
            (
                "runtime.up_warm",
                json!({ "profile": "development", "retained_run": "a".repeat(32) }),
            ),
            (
                "runtime.up_warm",
                json!({ "profile": "development", "unknown": 1 }),
            ),
            ("image.ensure_warm", json!({ "jobs": [], "single": true })),
            (
                "image.ensure_warm",
                json!({ "jobs": [["alpine:3.20", "native"], ["nginx:1.27", "native"]], "single": true }),
            ),
            ("image.ensure_warm", json!({ "jobs": too_many })),
            ("image.ensure_warm", json!({ "jobs": [["", "native"]] })),
            ("image.ensure_warm", json!({ "jobs": [], "unknown": true })),
        ] {
            let reply = ask(
                &mut stream,
                json!({ "v": 1, "id": "bad", "op": op, "args": args }),
            );
            assert_eq!(code(&reply), "E_BAD_REQUEST", "{op} with {args}: {reply}");
        }

        // Session stays open after all fallback and bad-request replies.
        let status = ask(
            &mut stream,
            json!({ "v": 1, "id": "st", "op": "service.status" }),
        );
        assert_eq!(status["ok"], true, "{status}");

        drop(stream);
        call(&state_root, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
    });
}

#[test]
fn exec_and_probe_service_ops_validate_and_frame_large_exec_replies() {
    within(move || {
        let home = Root::new();
        let candidate = crate::Candidate::discover(&home.0).unwrap();
        let state_root = candidate.state_root.clone();
        let (reader, writer) = pipe();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: DEFAULT_DRAIN,
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let handle = std::thread::spawn(move || serve_candidate(candidate, options, Some(writer)));
        let mut line = String::new();
        std::io::BufReader::new(reader)
            .read_line(&mut line)
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert!(ready.get("listening").is_some(), "{ready}");

        let mut stream = connect(&state_root);
        let greeting = hello(&mut stream);
        let op_names: Vec<&str> = greeting["result"]["ops"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect();
        for expected in [
            "runtime.probe",
            "graph.refresh_dependencies",
            "graph.run_selection",
            "graph.logs",
            "graph.exec",
        ] {
            assert!(
                op_names.contains(&expected),
                "missing {expected} in {op_names:?}"
            );
        }

        for bad_refresh_args in [
            json!({}),
            json!({ "run_id": "not-hex" }),
            json!({ "run_id": "a".repeat(32), "extra": true }),
        ] {
            let refresh_reply = ask(
                &mut stream,
                json!({
                    "v": 1,
                    "id": "refresh-bad",
                    "op": "graph.refresh_dependencies",
                    "args": bad_refresh_args,
                }),
            );
            assert_eq!(code(&refresh_reply), "E_BAD_REQUEST", "{refresh_reply}");
        }

        // runtime.probe works with default and explicit profiles.
        for args in [
            json!({}),
            json!({ "profile": "development" }),
            json!({ "profile": "research" }),
        ] {
            let reply = ask(
                &mut stream,
                json!({ "v": 1, "id": "probe", "op": "runtime.probe", "args": args }),
            );
            assert_eq!(reply["ok"], true, "{reply}");
            assert!(reply["result"]["ok"].is_boolean(), "{reply}");
        }

        // A valid finite log read reaches the same runtime checks as the CLI.
        // This candidate has no VM, so there can be no successful snapshot.
        let run_id = "a".repeat(32);
        for tail in [1, 1000] {
            let reply = ask(
                &mut stream,
                json!({"v":1, "id":"logs", "op":"graph.logs@1",
                       "args":{"run_id":run_id, "service":"web", "tail":tail}}),
            );
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(reply["result"]["ok"], false, "{reply}");
            assert!(reply["result"]["error"]["code"].is_string(), "{reply}");
        }
        // Strict validation rejects malformed selections before provider access.
        let hex64 = "b".repeat(64);
        for (op, args) in [
            ("runtime.probe", json!({ "profile": "invalid" })),
            ("runtime.probe", json!({ "unknown": true })),
            ("graph.logs", json!([run_id, "web", 50])),
            (
                "graph.logs",
                json!({"run_id":"invalid","service":"web","tail":1}),
            ),
            (
                "graph.logs",
                json!({"run_id":run_id,"service":"../web","tail":1}),
            ),
            (
                "graph.logs",
                json!({"run_id":run_id,"service":"web","tail":0}),
            ),
            (
                "graph.logs",
                json!({"run_id":run_id,"service":"web","tail":1001}),
            ),
            (
                "graph.logs",
                json!({"run_id":run_id,"service":"web","tail":"5"}),
            ),
            ("graph.logs", json!({"run_id":run_id,"service":"web"})),
            (
                "graph.logs",
                json!({"run_id":run_id,"service":"web","tail":1,"follow":true}),
            ),
            (
                "graph.run_selection",
                json!({ "run_id": "bad", "service": "api" }),
            ),
            (
                "graph.run_selection",
                json!({ "run_id": run_id, "service": "../api" }),
            ),
            (
                "graph.run_selection",
                json!({ "run_id": run_id, "service": "api", "extra": 1 }),
            ),
            ("graph.exec", json!(["non-object-positional-args"])),
            (
                "graph.exec",
                json!({
                    "run_id": run_id,
                    "service": "api",
                    "expect_plan": "short",
                    "expect_container": hex64,
                    "expect_generation": hex64,
                    "argv": ["true"],
                }),
            ),
            (
                "graph.exec",
                json!({
                    "run_id": run_id,
                    "service": "api",
                    "expect_plan": hex64,
                    "expect_container": hex64,
                    "expect_generation": hex64,
                    "argv": [],
                }),
            ),
            (
                "graph.exec",
                json!({
                    "run_id": run_id,
                    "service": "api",
                    "expect_plan": hex64,
                    "expect_container": hex64,
                    "expect_generation": hex64,
                    "argv": ["echo", "bad\0arg"],
                }),
            ),
            (
                "graph.exec",
                json!({
                    "run_id": run_id,
                    "service": "api",
                    "expect_plan": hex64,
                    "expect_container": hex64,
                    "expect_generation": hex64,
                    "argv": ["a".repeat(16 * 1024 + 1)],
                }),
            ),
            (
                "graph.exec",
                json!({
                    "run_id": run_id,
                    "service": "api",
                    "expect_plan": hex64,
                    "expect_container": hex64,
                    "expect_generation": hex64,
                    "argv": ["true"],
                    "timeout_seconds": 121,
                }),
            ),
            (
                "graph.exec",
                json!({
                    "run_id": run_id,
                    "service": "api",
                    "expect_plan": hex64,
                    "expect_container": hex64,
                    "expect_generation": hex64,
                    "argv": ["true"],
                    "workdir": "relative/path",
                }),
            ),
        ] {
            let reply = ask(
                &mut stream,
                json!({ "v": 1, "id": "bad", "op": op, "args": args }),
            );
            assert_eq!(code(&reply), "E_BAD_REQUEST", "{op} with {args}: {reply}");
        }

        // Duplicate JSON keys inside raw wire service args must fail closed
        // with E_BAD_REQUEST (never silently last-key-wins through serde_json::Value).
        let other_hex64 = "c".repeat(64);
        for raw_request in [
            format!(
                r#"{{"v":1,"id":"dup-service","op":"graph.logs","args":{{"run_id":"{run_id}","service":"api","service":"db","tail":50}}}}"#
            ),
            format!(
                r#"{{"v":1,"id":"dup-plan","op":"graph.exec","args":{{"run_id":"{run_id}","service":"api","expect_plan":"{hex64}","expect_plan":"{other_hex64}","expect_container":"{hex64}","expect_generation":"{hex64}","argv":["true"]}}}}"#
            ),
            format!(
                r#"{{"v":1,"id":"dup-argv","op":"graph.exec","args":{{"run_id":"{run_id}","service":"api","expect_plan":"{hex64}","expect_container":"{hex64}","expect_generation":"{hex64}","argv":["true"],"argv":["false"]}}}}"#
            ),
        ] {
            frame::write(&mut stream, raw_request.as_bytes(), CONTROL_FRAME_LIMIT).unwrap();
            let raw_reply = frame::read(
                &mut stream,
                Duration::from_secs(2),
                frame::EXEC_RESPONSE_FRAME_LIMIT,
            )
            .unwrap();
            let reply: Value = serde_json::from_slice(&raw_reply).unwrap();
            assert_eq!(code(&reply), "E_BAD_REQUEST", "raw={raw_request}: {reply}");
        }

        // Response frame limit is raised only for graph.exec.
        assert_eq!(
            response_frame_limit("graph.exec"),
            frame::EXEC_RESPONSE_FRAME_LIMIT
        );
        assert_eq!(
            response_frame_limit("graph.exec@1"),
            frame::EXEC_RESPONSE_FRAME_LIMIT
        );
        assert_eq!(response_frame_limit("graph.status"), CONTROL_FRAME_LIMIT);
        assert_eq!(response_frame_limit("graph.logs@1"), CONTROL_FRAME_LIMIT);
        assert_eq!(response_frame_limit("runtime.probe"), CONTROL_FRAME_LIMIT);

        // Large (>128 KiB) exec reply round-trips under EXEC_RESPONSE_FRAME_LIMIT
        // while staying refused under CONTROL_FRAME_LIMIT.
        let payload = vec![b'x'; CONTROL_FRAME_LIMIT + 32 * 1024];
        let (mut tx, mut rx) = UnixStream::pair().unwrap();
        let writer_payload = payload.clone();
        let writer_thread = std::thread::spawn(move || {
            frame::write(&mut tx, &writer_payload, frame::EXEC_RESPONSE_FRAME_LIMIT).unwrap();
        });
        let received = frame::read(
            &mut rx,
            Duration::from_secs(2),
            frame::EXEC_RESPONSE_FRAME_LIMIT,
        )
        .unwrap();
        writer_thread.join().unwrap();
        assert_eq!(received.len(), payload.len());

        let (mut tx2, mut rx2) = UnixStream::pair().unwrap();
        let writer_thread2 = std::thread::spawn(move || {
            let _ = frame::write(&mut tx2, &payload, frame::EXEC_RESPONSE_FRAME_LIMIT);
        });
        assert!(matches!(
            frame::read(&mut rx2, Duration::from_secs(2), CONTROL_FRAME_LIMIT),
            Err(frame::FrameError::TooLarge(_))
        ));
        let _ = writer_thread2.join();

        drop(stream);
        call(&state_root, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
    });
}

#[test]
fn graph_exec_cancels_on_client_disconnect_while_provider_lease_is_held() {
    within(move || {
        // Direct liveness probe check on a UnixStream pair.
        let (client_pair, server_pair) = UnixStream::pair().unwrap();
        assert!(!peer_disconnected(&server_pair));
        drop(client_pair);
        assert!(peer_disconnected(&server_pair));

        let home = Root::new();
        let candidate = crate::Candidate::discover(&home.0).unwrap();
        #[cfg(not(target_os = "macos"))]
        let _alias_dir = crate::provider::state::LinuxTestAliasDir::new();
        #[cfg(not(target_os = "macos"))]
        let mut owner = crate::provider::state::Owner::create_in_alias_dir_for_test(
            &candidate,
            crate::provider::Profile::Development,
            None,
            Default::default(),
            None,
            None,
            &_alias_dir,
        )
        .unwrap();
        #[cfg(target_os = "macos")]
        let mut owner = crate::provider::state::Owner::create(
            &candidate,
            crate::provider::Profile::Development,
            None,
            Default::default(),
        )
        .unwrap();
        struct AliasCleanup(std::path::PathBuf, std::path::PathBuf);
        impl Drop for AliasCleanup {
            fn drop(&mut self) {
                if std::fs::read_link(&self.0).is_ok_and(|target| target == self.1) {
                    let _ = std::fs::remove_file(&self.0);
                }
            }
        }
        let _alias_cleanup = AliasCleanup(
            owner.short_home.clone(),
            candidate.state_root.join("run/smolvm/home"),
        );
        owner.phase = "running".into();
        owner.guest_boot_id = Some("a1234567-1234-4123-8123-a12345678901".into());
        owner.save(&candidate).unwrap();

        // Hold the provider lease so graph.exec enters wait_for_acquisition.
        let held_lease =
            crate::provider::state::Lock::acquire(&candidate.state_root.join("run/smolvm"))
                .unwrap();

        let state_root = candidate.state_root.clone();
        let (reader, writer) = pipe();
        let options = Options {
            idle: Duration::from_secs(30),
            drain: Duration::from_secs(10),
            signals: false,
            hold_idle: None,
            release_wait: None,
            retrying: None,
        };
        let handle = std::thread::spawn(move || serve_candidate(candidate, options, Some(writer)));
        let mut line = String::new();
        std::io::BufReader::new(reader)
            .read_line(&mut line)
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert!(ready.get("listening").is_some(), "{ready}");

        // Send a valid graph.exec request and immediately disconnect while the
        // provider lease is held.
        let mut stream = connect(&state_root);
        let _ = hello(&mut stream);
        let req = serde_json::to_vec(&json!({
            "v": 1,
            "id": "exec-cancel",
            "op": "graph.exec",
            "args": {
                "run_id": "a".repeat(32),
                "service": "api",
                "expect_plan": "b".repeat(64),
                "expect_container": "c".repeat(64),
                "expect_generation": "d".repeat(64),
                "argv": ["true"],
                "timeout_seconds": 30,
            }
        }))
        .unwrap();
        frame::write(&mut stream, &req, CONTROL_FRAME_LIMIT).unwrap();
        // Give the service thread a brief moment to read the frame and enter
        // provider lease wait, then close the client socket while the lease is
        // still held.
        std::thread::sleep(Duration::from_millis(60));
        drop(stream);

        // Retire the service WHILE the provider lease is still held: because
        // graph.exec cancels on peer disconnect inside the lease wait loop,
        // drain completes promptly rather than waiting for COMMAND_REQUEST_LEASE_WAIT.
        let retire_started = Instant::now();
        call(&state_root, "service.retire", json!({})).unwrap();
        assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
        assert!(
            retire_started.elapsed() < Duration::from_secs(3),
            "disconnected graph.exec must cancel during lease wait, took {:?}",
            retire_started.elapsed()
        );
        drop(held_lease);
    });
}

#[test]
fn graph_status_with_owner_and_exec_private_validate_protocol_and_private_bounds() {
    let dir = Root::new();
    let (handle, _) = spawn(&dir.0, Duration::from_secs(30));
    let mut stream = connect(&dir.0);
    let reply = hello(&mut stream);
    let ops: Vec<&str> = reply["result"]["ops"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    assert!(ops.contains(&"graph.status_with_owner"));
    assert!(ops.contains(&"graph.exec_private"));

    // Plain graph.exec still rejects private input with E_PRIVATE_REFUSED.
    let base_args = json!({
        "run_id": "a".repeat(32),
        "service": "web",
        "expect_plan": "b".repeat(64),
        "expect_container": "c".repeat(64),
        "expect_generation": "d".repeat(64),
        "argv": ["true"],
        "timeout_seconds": 30,
    });
    let refused_plain = ask(
        &mut stream,
        json!({
            "v": 1,
            "id": "p1",
            "op": "graph.exec",
            "args": base_args,
            "private": {"environment_stdin_base64": "e30="},
        }),
    );
    assert_eq!(code(&refused_plain), "E_PRIVATE_REFUSED");

    // graph.exec_private rejects missing private payload, unknown fields, and invalid base64.
    for (id, frame) in [
        (
            "p2",
            json!({"v": 1, "id": "p2", "op": "graph.exec_private", "args": base_args}),
        ),
        (
            "p3",
            json!({
                "v": 1,
                "id": "p3",
                "op": "graph.exec_private",
                "args": base_args,
                "private": {"environment_stdin_base64": "e30=", "extra": 1},
            }),
        ),
        (
            "p4",
            json!({
                "v": 1,
                "id": "p4",
                "op": "graph.exec_private",
                "args": base_args,
                "private": {"environment_stdin_base64": "not-valid-base64!!!"},
            }),
        ),
    ] {
        let res = ask(&mut stream, frame);
        assert_eq!(res["id"], id);
        assert_eq!(code(&res), "E_BAD_REQUEST");
    }

    // graph.status_with_owner rejects invalid run_id cleanly.
    let bad_status = ask(
        &mut stream,
        json!({"v": 1, "id": "s1", "op": "graph.status_with_owner", "args": {"run_id": "bad"}}),
    );
    assert_eq!(code(&bad_status), "E_BAD_REQUEST");

    // Response frame limit matches graph.exec for graph.exec_private.
    assert_eq!(
        response_frame_limit("graph.exec_private"),
        frame::EXEC_RESPONSE_FRAME_LIMIT
    );
    assert_eq!(
        response_frame_limit("graph.status_with_owner"),
        CONTROL_FRAME_LIMIT
    );

    drop(stream);
    call(&dir.0, "service.retire", json!({})).unwrap();
    assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
}

#[test]
fn service_timings_captures_request_spans_only_when_requested() {
    let dir = Root::new();
    let (handle, _) = spawn(&dir.0, Duration::from_secs(30));
    let mut stream = connect(&dir.0);
    let greeting = hello(&mut stream);
    assert_eq!(greeting["ok"], true);
    assert_eq!(greeting["result"]["timings"], true);

    let plain = ask(
        &mut stream,
        json!({"v": 1, "id": "p1", "op": "service.status", "args": {}}),
    );
    assert_eq!(plain["ok"], true);
    assert!(plain.get("timings").is_none());

    let trace = "53995c3f42cd8ad84bf92f3577b34da6";
    let parent = "0123456789abcdef";
    let timed = ask(
        &mut stream,
        json!({
            "v": 1,
            "id": "t1",
            "op": "service.status",
            "args": {},
            "timings": {"trace": trace, "parent": parent},
        }),
    );
    assert_eq!(timed["ok"], true);
    let lines = timed["timings"].as_array().expect("timings array");
    assert_eq!(lines.len(), 1);
    let record = crate::timings::Record::parse_line(lines[0].as_str().unwrap()).unwrap();
    assert_eq!(record.trace, trace);
    assert_eq!(record.parent.as_deref(), Some(parent));
    assert_eq!(record.step, "service.request");
    assert_eq!(record.outcome, crate::timings::Outcome::Ok);

    // Explicit `timings: null` is rejected at frame parse time.
    let raw = serde_json::to_vec(&json!({
        "v": 1,
        "id": "bad1",
        "op": "service.status",
        "args": {},
        "timings": null,
    }))
    .unwrap();
    frame::write(&mut stream, &raw, CONTROL_FRAME_LIMIT).unwrap();
    let bad_body = frame::read(&mut stream, Duration::from_secs(2), CONTROL_FRAME_LIMIT).unwrap();
    let bad: Value = serde_json::from_slice(&bad_body).unwrap();
    assert_eq!(code(&bad), "E_BAD_FRAME");

    drop(stream);
    call(&dir.0, "service.retire", json!({})).unwrap();
    assert_eq!(handle.join().unwrap().unwrap(), Outcome::Retired);
}
