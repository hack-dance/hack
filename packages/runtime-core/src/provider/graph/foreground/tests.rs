use super::transport::{Pin, Publication};
use super::*;
mod extend_commit;
mod restart_in_place;
use crate::owned_tmp_root::OwnedTmpRoot;
use std::{
    fs,
    io::Write,
    net::Shutdown,
    os::unix::{fs::MetadataExt, net::UnixStream},
    time::Instant,
};
fn fixture() -> (super::super::tests::Fixture, Candidate, String) {
    let fixture = super::super::tests::Fixture::new();
    let candidate = Candidate::discover(&fixture.0).unwrap();
    let mut bytes = [0; 16];
    use std::io::Read;
    fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut bytes)
        .unwrap();
    let run = bytes.iter().map(|b| format!("{b:02x}")).collect();
    (fixture, candidate, run)
}
/// This run's foreground owner root, derived independently of the transport and
/// removed when the returned guard drops. Take it before anything can create the root.
fn owned_root(candidate: &Candidate, run: &str) -> OwnedTmpRoot {
    use sha2::{Digest, Sha256};
    let bytes =
        serde_json::to_vec(&("hack-graph-foreground-v1", &candidate.state_root, run)).unwrap();
    OwnedTmpRoot::new(format!(
        "/private/tmp/hkgf-{}",
        &format!("{:x}", crate::Hex(Sha256::digest(bytes)))[..24]
    ))
}
#[test]
fn fresh_restore_publication_requires_prior_retirement_and_exclusive_lock() {
    let (_fixture, candidate, run) = fixture();
    let path = owned_root(&candidate, &run);
    assert!(Publication::bind_retired(&candidate, &run).is_err());
    assert!(!path.exists());
    let mut first = Publication::bind(&candidate, &run).unwrap();
    assert!(Publication::bind_retired(&candidate, &run).is_err());
    first.finish().unwrap();
    // Removed endpoint names do not authorize taking a still-held old owner lock.
    assert!(Publication::bind_retired(&candidate, &run).is_err());
    drop(first);
    let mut second = Publication::bind_retired(&candidate, &run).unwrap();
    assert!(Publication::bind_retired(&candidate, &run).is_err());
    second.finish().unwrap();
    drop(second);
}
#[cfg(target_os = "macos")]
#[test]
fn retired_publication_refuses_incomplete_source_device_witness_before_binding() {
    let (_fixture, candidate, run) = fixture();
    let publisher = owned_root(&candidate, &run);
    let mut first = Publication::bind(&candidate, &run).unwrap();
    first.finish().unwrap();
    drop(first);
    let graph_root = super::super::directory(&candidate, &run).unwrap();
    crate::provider::state::private_directory(&graph_root).unwrap();
    let pending = graph_root.join("source-device-rebind.pending");
    fs::write(&pending, b"foreign incomplete witness").unwrap();

    assert!(Publication::bind_retired(&candidate, &run).is_err());
    assert!(!publisher.join("control.sock").exists());
    assert!(!publisher.join("owner.json").exists());
    assert_eq!(fs::read(&pending).unwrap(), b"foreign incomplete witness");
}
#[test]
fn publication_serializes_and_pins_exact_server_socket() {
    let (_fixture, candidate, run) = fixture();
    let _root = owned_root(&candidate, &run);
    let mut published = Publication::bind(&candidate, &run).unwrap();
    assert!(Publication::bind(&candidate, &run).is_err());
    let pin = Pin::load(&candidate, &run).unwrap();
    let mut client = pin.connect().unwrap();
    let mut server = published.accept().unwrap().unwrap();
    transport::write(&mut client, &json!({"test":true}), Duration::from_secs(1)).unwrap();
    let value: Value = transport::read(&mut server, Duration::from_secs(1), 1024).unwrap();
    assert_eq!(value, json!({"test":true}));
    published.finish().unwrap();
    drop(published);
}
#[test]
fn replaced_socket_refuses_and_is_never_unlinked() {
    let (_fixture, candidate, run) = fixture();
    let path = owned_root(&candidate, &run);
    let mut published = Publication::bind(&candidate, &run).unwrap();
    let pin = Pin::load(&candidate, &run).unwrap();
    fs::remove_file(path.join("control.sock")).unwrap();
    let replacement = std::os::unix::net::UnixListener::bind(path.join("control.sock")).unwrap();
    let inode = fs::symlink_metadata(path.join("control.sock"))
        .unwrap()
        .ino();
    assert!(pin.connect().is_err());
    assert!(published.finish().is_err());
    drop(published);
    assert_eq!(
        fs::symlink_metadata(path.join("control.sock"))
            .unwrap()
            .ino(),
        inode
    );
    drop(replacement);
}
#[test]
fn frames_require_exact_length_eof_and_bounded_wait() {
    for bytes in [
        u32::MAX.to_be_bytes().to_vec(),
        vec![0, 0, 0, 2, b'{', b'}', b'x'],
    ] {
        let (mut read, mut write) = UnixStream::pair().unwrap();
        write.write_all(&bytes).unwrap();
        write.shutdown(Shutdown::Write).unwrap();
        assert!(transport::read::<Value>(&mut read, Duration::from_millis(100), 1024).is_err());
    }
    let (mut read, _write) = UnixStream::pair().unwrap();
    let started = Instant::now();
    assert!(transport::read::<Value>(&mut read, Duration::from_millis(50), 1024).is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
}
#[test]
fn missing_owner_requires_explicit_recovery_without_creating_state() {
    let (_fixture, candidate, run) = fixture();
    let path = owned_root(&candidate, &run);
    assert_eq!(
        request(&candidate, &run, None).unwrap_err().code,
        "graph_owner_recovery"
    );
    assert!(!path.exists());
}

#[test]
fn append_only_stop_is_held_during_append_and_refused_during_cold_start() {
    for appending in [false, true] {
        let (_fixture, candidate, run) = fixture();
        let _publisher_root = owned_root(&candidate, &run);
        let mut publication = Publication::bind(&candidate, &run).unwrap();
        let (_append_client, append_server) = UnixStream::pair().unwrap();
        let stop = std::rc::Rc::new(std::cell::RefCell::new(None));
        let mut server = StartupServer {
            listener: publication.startup_listener().unwrap(),
            root: super::super::directory(&candidate, &run).unwrap(),
            run: run.clone(),
            owner: "a".repeat(32),
            stop: std::rc::Rc::clone(&stop),
            client: appending.then(|| transport::AppendClientWatch::new(&append_server).unwrap()),
            ports: Vec::new(),
        };
        let budget = Duration::from_secs(1);
        let mut client = Pin::load(&candidate, &run).unwrap().connect().unwrap();
        transport::write(
            &mut client,
            &json!({"version":1,"run":run,"remove_data":false,"cancel_append":true}),
            budget,
        )
        .unwrap();
        assert_eq!(startup::StartupRequests::serve(&mut server), appending);
        if appending {
            let held = stop.borrow_mut().take().expect("append cleanup request");
            reply_stop(Some(held), Err("test_cleanup"), &run);
        } else {
            assert!(stop.borrow().is_none());
        }
        let reply: Value = transport::read(&mut client, budget, 1024).unwrap();
        assert_eq!(
            reply["code"],
            if appending {
                "test_cleanup"
            } else {
                "graph_starting"
            }
        );
        publication.finish().unwrap();
    }
}
#[test]
fn owner_cleanup_refusal_exposes_only_bounded_code() {
    let run = "a".repeat(32);
    for response in [
        json!({"ok":false,"code":"graph_relay_identity"}),
        json!({"ok":false,"run":run,"code":"graph_relay_identity"}),
    ] {
        let error = validate_owner_response(response, &run).unwrap_err();
        assert_eq!(error.code, "graph_owner_recovery");
        assert_eq!(error.cause_code.as_deref(), Some("graph_relay_identity"));
    }
    for response in [
        json!({"ok":false,"run":"b".repeat(32),"code":"graph_relay_identity"}),
        json!({"ok":false,"code":"secret value"}),
        json!({"ok":true,"run":"b".repeat(32),"code":"graph_relay_identity"}),
    ] {
        assert!(
            validate_owner_response(response, &run)
                .unwrap_err()
                .cause_code
                .is_none()
        );
    }
}

#[test]
fn owner_stop_detail_requires_exact_run_closed_stages_and_bounded_services() {
    let run = "a".repeat(32);
    let admitted = BTreeSet::from(["web".to_owned()]);
    let valid = json!({"ok":false,"run":run,"code":"engine_protocol","stop_failures":{"version":1,"failures":[{"service":"web","stage":"timeout"}]}});
    let error =
        validate_owner_response_with_services(valid.clone(), &run, Some(&admitted)).unwrap_err();
    assert_eq!(error.cause_code.as_deref(), Some("engine_protocol"));
    assert_eq!(error.stop_failures.unwrap().failures[0].service, "web");
    for changed in [
        json!({"ok":false,"code":"engine_protocol","stop_failures":valid["stop_failures"]}),
        json!({"ok":false,"run":run,"code":"graph_relay_identity","stop_failures":valid["stop_failures"]}),
        json!({"ok":false,"run":run,"code":"engine_protocol","stop_failures":{"version":1,"failures":[{"service":"web","stage":"private_path"}]}}),
        json!({"ok":false,"run":run,"code":"engine_protocol","stop_failures":{"version":1,"failures":[{"service":"web/private","stage":"timeout"}]}}),
        json!({"ok":false,"run":run,"code":"engine_protocol","stop_failures":{"version":1,"failures":[{"service":"web","stage":"timeout","secret":"value"}]}}),
        json!({"ok":false,"run":run,"code":"engine_protocol","stop_failures":{"version":1,"failures":[{"service":"foreign","stage":"timeout"}]}}),
        json!({"ok":true,"run":run,"stop_failures":valid["stop_failures"]}),
    ] {
        let error =
            validate_owner_response_with_services(changed, &run, Some(&admitted)).unwrap_err();
        assert!(error.stop_failures.is_none());
        assert!(error.cause_code.is_none());
    }
}

#[test]
fn stop_detail_membership_comes_from_private_exact_run_receipt() {
    use std::os::unix::fs::DirBuilderExt;
    let (_fixture, candidate, run) = fixture();
    let root = super::super::directory(&candidate, &run).unwrap();
    super::super::state::private_directory(root.parent().unwrap()).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let receipt = json!({
        "version":1,"run":run,"owner":"a".repeat(32),"namespace":"b".repeat(64),
        "plan_id":"c".repeat(64),"phase":"cleanup-intent",
        "readiness":{"web":"started"},
        "resources":{"container:web":{"kind":"container","key":"web","name":format!("hkg-{run}-container-1"),"id":"e".repeat(64),"image":format!("sha256:{}", "d".repeat(64)),"phase":"started"}}
    });
    super::super::state::write(&root.join("state.json"), &receipt).unwrap();
    let admitted = admitted_services(&candidate, &run).unwrap();
    let (loaded, _) = super::super::load_at(root.clone(), &run, &"a".repeat(32)).unwrap();
    assert_eq!(admitted.services, loaded.readiness.into_keys().collect());
    for (field, value) in [
        ("key", json!("foreign")),
        ("name", json!("foreign-container-name")),
        ("id", json!("mutable-container-id")),
        ("image", json!("mutable-image-tag")),
        ("phase", json!("unknown-phase")),
    ] {
        let mut changed = receipt.clone();
        changed["resources"]["container:web"][field] = value;
        super::super::state::write(&root.join("state.json"), &changed).unwrap();
        assert!(admitted_services(&candidate, &run).is_none());
    }
    let mut changed = receipt.clone();
    changed["phase"] = json!("unknown-phase");
    super::super::state::write(&root.join("state.json"), &changed).unwrap();
    assert!(admitted_services(&candidate, &run).is_none());

    for (field, value) in [
        ("name", json!(format!("hkg-{run}-container-2"))),
        ("id", json!("f".repeat(64))),
        ("id", Value::Null),
        ("image", json!(format!("sha256:{}", "f".repeat(64)))),
    ] {
        let mut changed = receipt.clone();
        changed["resources"]["container:web"][field] = value;
        super::super::state::write(&root.join("state.json"), &changed).unwrap();
        assert!(admitted_services(&candidate, &run).is_some_and(|current| current != admitted));
    }
    let mut changed = receipt.clone();
    changed["readiness"] = json!({"other":"started"});
    let mut resource = changed["resources"]["container:web"].clone();
    resource["key"] = json!("other");
    changed["resources"] = json!({"container:other":resource});
    super::super::state::write(&root.join("state.json"), &changed).unwrap();
    assert!(admitted_services(&candidate, &run).is_some_and(|current| current != admitted));

    for (phase, resource_phase) in [
        ("cleanup-intent", "started"),
        ("cleanup-intent", "absent"),
        ("stopped-data-retained", "absent"),
    ] {
        let mut changed = receipt.clone();
        changed["phase"] = json!(phase);
        changed["resources"]["container:web"]["phase"] = json!(resource_phase);
        super::super::state::write(&root.join("state.json"), &changed).unwrap();
        assert!(admitted_services(&candidate, &run).is_some_and(|current| current == admitted));
    }
}
#[test]
fn abandoned_client_does_not_stop_owner() {
    const CHILD_PATH: &str = "HACK_FOREGROUND_TEST_ABANDONED";
    if let Some(path) = std::env::var_os(CHILD_PATH) {
        let _socket = UnixStream::connect(path).unwrap();
        return;
    }
    let (_fixture, candidate, run) = fixture();
    let path = owned_root(&candidate, &run);
    let mut published = Publication::bind(&candidate, &run).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "provider::graph::foreground::tests::abandoned_client_does_not_stop_owner",
        ])
        .env(CHILD_PATH, path.join("control.sock"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("owned test child timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(published.accept().unwrap().is_none());
    published.verify().unwrap();
    published.finish().unwrap();
    drop(published);
}

#[test]
fn cross_process_status_waits_for_request_after_accept() {
    use std::{
        io::Read,
        os::fd::AsRawFd,
        process::{Child, Command, Stdio},
    };
    const CHILD_ROOT: &str = "HACK_FOREGROUND_STATUS_TEST_ROOT";
    const CHILD_RUN: &str = "HACK_FOREGROUND_STATUS_TEST_RUN";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let candidate = Candidate::discover(std::path::Path::new(&root)).unwrap();
        let run = std::env::var(CHILD_RUN).unwrap();
        let mut stream = Pin::load(&candidate, &run).unwrap().connect().unwrap();
        std::io::stdout().write_all(b"R").unwrap();
        std::io::stdout().flush().unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        transport::write(
            &mut stream,
            &transport::WireRequest {
                cancel_append: false,
                version: 1,
                extend: None,
                refresh_dependencies: None,
                run: run.clone(),
                remove_data: None,
                restore: None,
                job: None,
                timings: None,
            },
            Duration::from_secs(2),
        )
        .unwrap();
        let reply: Value = transport::read(&mut stream, Duration::from_secs(2), 1024).unwrap();
        assert_eq!(reply, json!({"ok":true,"run":run,"phase":"ready"}));
        return;
    }
    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let (_fixture, candidate, run) = fixture();
    let _root = owned_root(&candidate, &run);
    let mut published = Publication::bind(&candidate, &run).unwrap();
    let mut child = OwnedChild(Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "provider::graph::foreground::tests::cross_process_status_waits_for_request_after_accept", "--nocapture", "--quiet"])
        .env(CHILD_ROOT, &candidate.checkout).env(CHILD_RUN, &run)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap());
    let mut output = child.0.stdout.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    // The test harness can write its own prefix; the child marker proves connect
    // completed, while its stdin barrier prevents a request from being prewritten.
    loop {
        let mut poll = libc::pollfd {
            fd: output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let remaining = deadline.checked_duration_since(Instant::now()).unwrap();
        // SAFETY: poll receives one initialized entry backed by a live owned pipe.
        assert!(unsafe { libc::poll(&mut poll, 1, remaining.as_millis().min(5000) as i32) } > 0);
        let mut byte = [0];
        output.read_exact(&mut byte).unwrap();
        if byte[0] == b'R' {
            break;
        }
    }
    let mut server = published.accept().unwrap().unwrap();
    // SAFETY: F_GETFL only observes the live accepted stream descriptor.
    let flags = unsafe { libc::fcntl(server.as_raw_fd(), libc::F_GETFL) };
    assert!(flags >= 0);
    assert_eq!(
        flags & libc::O_NONBLOCK,
        0,
        "accepted request stream must honor bounded blocking reads"
    );
    child.0.stdin.take().unwrap().write_all(b"G").unwrap();
    let request: transport::WireRequest =
        transport::read(&mut server, Duration::from_secs(2), 1024).unwrap();
    assert_eq!(request.version, 1);
    assert_eq!(request.run, run);
    assert_eq!(request.remove_data, None);
    transport::write(
        &mut server,
        &json!({"ok":true,"run":run,"phase":"ready"}),
        Duration::from_secs(2),
    )
    .unwrap();
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "owned status client exceeded deadline"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    published.finish().unwrap();
    drop(published);
}

#[test]
fn buffered_reply_survives_both_write_halves_closed() {
    let (mut client, mut server) = UnixStream::pair().unwrap();
    transport::write(&mut client, &json!({"status":true}), Duration::from_secs(1)).unwrap();
    let request: Value = transport::read(&mut server, Duration::from_secs(1), 1024).unwrap();
    assert_eq!(request, json!({"status":true}));
    transport::write(&mut server, &json!({"ok":true}), Duration::from_secs(1)).unwrap();
    // Both SHUT_WR calls have completed before reading the buffered reply. On
    // macOS SO_RCVTIMEO can no longer be changed here, but the data remains valid.
    let response: Value = transport::read(&mut client, Duration::from_secs(1), 1024).unwrap();
    assert_eq!(response, json!({"ok":true}));
}

#[test]
fn never_admitted_publication_finishes_only_without_graph_state() {
    for (admitted, graph_exists) in [(false, false), (true, false), (false, true)] {
        let (_fixture, candidate, run) = fixture();
        let control = owned_root(&candidate, &run);
        let mut publication = Publication::bind(&candidate, &run).unwrap();
        if graph_exists {
            fs::create_dir_all(super::super::directory(&candidate, &run).unwrap()).unwrap();
        }
        let finished =
            finish_before_admission(&mut publication, &candidate, &run, admitted).unwrap();
        assert_eq!(finished, !admitted && !graph_exists);
        assert_eq!(control.join("owner.json").exists(), !finished);
        assert_eq!(control.join("control.sock").exists(), !finished);
        if !finished {
            publication.finish().unwrap();
        }
        drop(publication);
    }
}

#[test]
fn retained_publisher_exit_wakes_owner_and_retired_watch_does_not() {
    let (_fixture, candidate, run) = fixture();
    let _root = owned_root(&candidate, &run);
    let mut publication = Publication::bind(&candidate, &run).unwrap();
    let events = signals::Events::new(&publication).unwrap();
    let spawn = || {
        std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut first = spawn();
    events.watch_child(&first).unwrap();
    first.kill().unwrap();
    assert_eq!(
        events.wait_until(None).unwrap(),
        signals::Wake::PublisherExit
    );
    events.unwatch_child(&first).unwrap();
    first.wait().unwrap();
    let mut retired = spawn();
    events.watch_child(&retired).unwrap();
    events.unwatch_child(&retired).unwrap();
    retired.kill().unwrap();
    retired.wait().unwrap();
    // A retained dependency notification wakes this same queue without a timer
    // or being mistaken for a cleanup signal.
    let (mut sender, mut receiver) = UnixStream::pair().unwrap();
    use std::os::fd::AsFd;
    events.watch_read(receiver.as_fd()).unwrap();
    sender.write_all(b"D").unwrap();
    assert!(!events.wait().unwrap());
    let mut notice = [0];
    std::io::Read::read_exact(&mut receiver, &mut notice).unwrap();
    assert_eq!(notice, [b'D']);
    // A watched dependency listener's exit wakes the owner as a stale notice,
    // not as a publisher failure, and a bounded retry deadline times out.
    let mut listener = spawn();
    let identity = crate::provider::identity::observe(listener.id() as i32).unwrap();
    assert!(events.watch_listener_exit(&identity).unwrap());
    assert_eq!(
        events
            .wait_until(Some(Instant::now() + Duration::from_millis(20)))
            .unwrap(),
        signals::Wake::Timeout
    );
    listener.kill().unwrap();
    assert_eq!(
        events
            .wait_until(Some(Instant::now() + Duration::from_secs(10)))
            .unwrap(),
        signals::Wake::ListenerExit
    );
    listener.wait().unwrap();
    // An exited or reused identity is already stale and leaves no watch.
    assert!(!events.watch_listener_exit(&identity).unwrap());
    events.unwatch_listener_exit(identity.pid).unwrap();
    let _client = Pin::load(&candidate, &run).unwrap().connect().unwrap();
    assert!(!events.wait().unwrap());
    drop(events);
    publication.finish().unwrap();
    drop(publication);
}

#[test]
fn retired_cleanup_guard_excludes_active_and_stale_publication() {
    let (_fixture, candidate, run) = fixture();
    let path = owned_root(&candidate, &run);
    let mut publication = Publication::bind(&candidate, &run).unwrap();
    assert!(
        transport::Retired::acquire(&candidate, &run)
            .unwrap()
            .is_none()
    );
    publication.finish().unwrap();
    // File absence while the real owner still holds its lock is not retirement.
    assert!(transport::Retired::acquire(&candidate, &run).is_err());
    drop(publication);
    let retired = transport::Retired::acquire(&candidate, &run)
        .unwrap()
        .unwrap();
    assert!(Publication::bind(&candidate, &run).is_err());
    retired.verify().unwrap();
    drop(retired);
    fs::write(path.join("owner.json"), b"stale").unwrap();
    assert!(
        transport::Retired::acquire(&candidate, &run)
            .unwrap()
            .is_none()
    );
    fs::remove_file(path.join("owner.json")).unwrap();
}

#[test]
fn dead_owner_selection_holds_lock_and_rejects_live_or_changed_records() {
    let (_fixture, candidate, run) = fixture();
    let path = owned_root(&candidate, &run);
    let published = Publication::bind(&candidate, &run).unwrap();
    assert!(super::DeadOwner::acquire(&candidate, &run).is_err());
    drop(published);
    assert!(super::DeadOwner::acquire(&candidate, &run).is_err());
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("0.1")
        .spawn()
        .unwrap();
    let identity = crate::provider::identity::observe(child.id() as i32).unwrap();
    child.wait().unwrap();
    let mut record: Value = crate::provider::state::read(&path.join("owner.json")).unwrap();
    record["process"] = serde_json::to_value(identity).unwrap();
    crate::provider::state::write(&path.join("owner.json"), &record).unwrap();
    let guard = super::DeadOwner::acquire(&candidate, &run).unwrap();
    assert!(super::DeadOwner::acquire(&candidate, &run).is_err());
    assert_eq!(guard.fingerprint().len(), 64);
    record["run"] = json!("f".repeat(32));
    crate::provider::state::write(&path.join("owner.json"), &record).unwrap();
    assert!(guard.verify().is_err());
    drop(guard);
}
#[test]
fn stopped_only_removal_never_requests_an_owner_restored_after_inspection() {
    let (_fixture, candidate, run) = fixture();
    let _root = owned_root(&candidate, &run);
    // The confirmed stopped run's owner retired; a restore then published a live owner.
    let mut first = Publication::bind(&candidate, &run).unwrap();
    first.finish().unwrap();
    drop(first);
    let mut restored = Publication::bind_retired(&candidate, &run).unwrap();
    assert_eq!(
        remove_retained_data(&candidate, &run).unwrap_err().code,
        "graph_cleanup_not_retained"
    );
    // No request reached the restored owner, so it stopped nothing and deleted nothing.
    assert!(restored.accept().unwrap().is_none());
    // Control: the general cleanup request does fall back to that live owner.
    std::thread::scope(|scope| {
        let sender = scope.spawn(|| cleanup_request(&candidate, &run, true));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut server = loop {
            if let Some(server) = restored.accept().unwrap() {
                break server;
            }
            assert!(Instant::now() < deadline, "cleanup request never arrived");
            std::thread::sleep(Duration::from_millis(5));
        };
        let request: WireRequest =
            transport::read(&mut server, Duration::from_secs(5), 64 * 1024).unwrap();
        assert_eq!(request.remove_data, Some(true));
        drop(server);
        assert!(sender.join().unwrap().is_err());
    });
    restored.finish().unwrap();
    drop(restored);
}
#[test]
fn inspect_names_only_an_absent_unpublished_attempt_as_unreserved() {
    // HACK-1915: a foreground start refused before admission reserved nothing and
    // must be distinguishable from retained or damaged graph state.
    let (_fixture, candidate, run) = fixture();
    let _root = owned_root(&candidate, &run);
    let code = |candidate: &Candidate| match super::super::inspect(candidate, &run) {
        Ok(_) => "inspected",
        Err(error) => error.code,
    };
    assert_eq!(code(&candidate), "graph_unreserved");

    // A published foreground owner is evidence, never "unreserved".
    let mut publication = Publication::bind(&candidate, &run).unwrap();
    assert_ne!(code(&candidate), "graph_unreserved");
    publication.finish().unwrap();
    drop(publication);
    assert_eq!(code(&candidate), "graph_unreserved");

    // Any journal (active, archived or consumed) keeps ordinary receipt validation.
    for path in [
        super::super::directory(&candidate, &run).unwrap(),
        super::super::archive::path(&candidate, &run).unwrap(),
        super::super::retention::consumed(&candidate, &run).unwrap(),
    ] {
        crate::provider::state::private_directory(&path).unwrap();
        assert_ne!(code(&candidate), "graph_unreserved", "{}", path.display());
        fs::remove_dir(&path).unwrap();
    }
    assert_eq!(code(&candidate), "graph_unreserved");
}

/// The start loop's transport: status answered from the on-disk receipt, other
/// requests refused as `graph_starting`, a data-retaining stop held until cleanup
/// answers it.
#[test]
fn the_start_loop_answers_status_and_holds_a_stop() {
    use startup::StartupRequests as _;
    let (_fixture, candidate, run) = fixture();
    let _root = owned_root(&candidate, &run);
    let mut published = Publication::bind(&candidate, &run).unwrap();
    let pin = Pin::load(&candidate, &run).unwrap();
    let receipts = super::super::tests::Fixture::new();
    let owner = "b".repeat(32);
    // A receipt the start loop could have written: `load_at` refuses one with no
    // resources (`graph_receipt`), and a real start always records its resources
    // before the owner serves requests.
    let receipt: Receipt = serde_json::from_value(json!({"version":1,"run":run,"owner":owner,
        "namespace":"c".repeat(64),"plan_id":"d".repeat(64),"phase":"preparing",
        "readiness":{"web":"started"},
        "resources":{"container:web":{"key":"web","kind":"container",
            "name":format!("hkg-{run}-container-0"),"id":"e".repeat(64),"phase":"started",
            "image":format!("sha256:{}", "f".repeat(64))}}}))
    .unwrap();
    super::super::state::write(&receipts.0.join("state.json"), &receipt).unwrap();
    let stop = std::rc::Rc::new(std::cell::RefCell::new(None));
    let mut server = StartupServer {
        listener: published.startup_listener().unwrap(),
        root: receipts.0.clone(),
        run: run.clone(),
        owner,
        stop: std::rc::Rc::clone(&stop),
        client: None,
        ports: Vec::new(),
    };
    let request = |remove_data: Value| {
        let mut stream = pin.connect().unwrap();
        let value = json!({"version":1,"run":run,"remove_data":remove_data});
        transport::write(&mut stream, &value, Duration::from_secs(1)).unwrap();
        stream
    };
    let read = |stream: &mut UnixStream| -> Value {
        transport::read(stream, Duration::from_secs(2), 64 * 1024).unwrap()
    };
    // Nothing pending: the check returns at once without a stop.
    assert!(!server.serve());
    let mut status = request(Value::Null);
    assert!(!server.serve());
    let status = read(&mut status);
    assert_eq!(status["ok"], true);
    assert_eq!(status["phase"], "preparing");
    assert_eq!(status["runtime_verified"], false);
    assert_eq!(status["runtime_error"], "graph_starting");
    let mut removal = request(json!(true));
    assert!(!server.serve());
    assert_eq!(read(&mut removal)["code"], "graph_starting");
    let mut down = request(json!(false));
    assert!(server.serve());
    // Later checks keep reporting the held stop.
    assert!(server.serve());
    reply_stop(stop.borrow_mut().take(), Ok(&receipt), &run);
    let reply = read(&mut down);
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["phase"], "preparing");
    published.finish().unwrap();
}
