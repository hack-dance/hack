use super::*;
use std::os::unix::{
    fs::{DirBuilderExt, MetadataExt, symlink},
    net::UnixListener,
};

fn home(bytes: usize) -> PathBuf {
    let prefix = format!(
        "/tmp/hks-{}-{}-",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let home = PathBuf::from(format!("{prefix}{}", "x".repeat(bytes - prefix.len())));
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    home
}

fn stack(home: &Path) -> PathBuf {
    home.join(".hack-local/run/hack-vmm/stacks/d0123456789abcdef")
}

fn create(state: &Path) -> PathBuf {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(state)
        .unwrap();
    sockets::prepare(state).unwrap()
}

#[test]
fn managed_home_keeps_state_in_place_and_binds_every_address() {
    for size in [40, 41, 90] {
        let home = home(size);
        let state = stack(&home);
        let manifest = sample_manifest();
        manifest.validate(&state).unwrap();
        assert!(!state.exists(), "admission must not create state");
        let dir = create(&state);
        assert_eq!(dir == state, size == 40);
        assert_eq!(dir.symlink_metadata().unwrap().mode() & 0o777, 0o700);
        let (config, forwards) =
            build_stack_vm_config(&manifest, &state, Path::new("/tmp/rootfs")).unwrap();
        assert_eq!(config.console_log, Some(state.join("console.log")));
        assert_eq!(config.control_socket, Some(dir.join("control.sock")));
        assert_eq!(
            config.vsock_bridges[0].host_socket_path,
            dir.join("agent.sock")
        );
        assert_eq!(forwards, manifest.resolve_forwards(&state).unwrap());
        let paths: Vec<_> = forwards
            .iter()
            .map(|f| f.host_socket_path.clone())
            .collect();
        for (bridge, path) in config.vsock_bridges[1..].iter().zip(&paths) {
            assert_eq!(*path, dir.join(format!("f{}.sock", bridge.port)));
            assert_eq!(bridge.host_socket_path, *path);
        }
        for path in config
            .vsock_bridges
            .iter()
            .map(|bridge| &bridge.host_socket_path)
            .chain(config.control_socket.iter())
        {
            assert!(path.as_os_str().len() <= 103);
            let claim = crate::live_boot::claim_unix_socket(path).unwrap();
            let listener = UnixListener::bind(path).unwrap();
            let _stream = UnixStream::connect(path).unwrap();
            let _peer = listener.accept().unwrap();
            drop(claim);
        }
        sockets::clean(&state, &paths, true).unwrap();
        assert!(state.is_dir());
        assert_eq!(dir.exists(), size == 40);
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn two_homes_with_the_same_project_cannot_claim_or_clean_each_others_sockets() {
    let a = home(70);
    let b = home(70);
    let left = stack(&a);
    let right = stack(&b);
    let ours = create(&left);
    let theirs = create(&right);
    assert_ne!(ours, theirs);
    let foreign = theirs.join("f6000.sock");
    let listener = UnixListener::bind(&foreign).unwrap();
    let mut record = unbound_record(&ours, (std::process::id(), 1), None);
    record["forwards"] = serde_json::json!([{
        "service_id":"api", "host_port":8080, "guest_port":8080,
        "vsock_port":6000, "host_socket_path": foreign,
    }]);
    write_atomic_json_file(&left.join("stack-state.json"), &record, 0o600).unwrap();
    assert!(stack_ps(&left).is_err());
    assert!(down(&left).is_err());
    assert!(left.join("stack-state.json").is_file());
    assert!(UnixStream::connect(&foreign).is_ok());
    sockets::clean(&left, &[], true).unwrap();
    assert!(theirs.is_dir());
    drop(listener);
    sockets::clean(&right, &[foreign], true).unwrap();
    fs::remove_dir_all(a).unwrap();
    fs::remove_dir_all(b).unwrap();
}

#[test]
fn long_stack_refuses_links_and_permissive_directories_without_repair() {
    let home = home(61);
    let state = stack(&home);
    let dir = create(&state);
    let other = home.join("other");
    fs::rename(&dir, &other).unwrap();
    let listener = UnixListener::bind(other.join("agent.sock")).unwrap();
    symlink(&other, &dir).unwrap();
    assert!(sockets::prepare(&state).is_err());
    assert!(sockets::clean(&state, &[], true).is_err());
    assert!(dir.is_symlink());
    assert!(UnixStream::connect(other.join("agent.sock")).is_ok());
    drop(listener);
    fs::remove_file(&dir).unwrap();
    fs::rename(other, &dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(sockets::prepare(&state).is_err());
    assert!(sockets::directory(&state).is_err());
    assert_eq!(dir.symlink_metadata().unwrap().mode() & 0o777, 0o755);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    sockets::clean(&state, &[], true).unwrap();
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn missing_socket_directory_does_not_strand_a_verified_worker() {
    let home = home(63);
    let state = stack(&home);
    let dir = create(&state);
    let mut worker = Command::new("/bin/sleep").arg("10").spawn().unwrap();
    let pid = worker.id();
    let token = process_start_token(pid).unwrap();
    let mut record = unbound_record(&dir, (pid, token), None);
    record["host_boot_id"] = serde_json::json!(host_boot_id().unwrap());
    let path = state.join("stack-state.json");
    write_atomic_json_file(&path, &record, 0o600).unwrap();
    fs::remove_dir(&dir).unwrap();

    let report = stack_ps(&state).unwrap();
    assert!(report.running && !report.agent_ready);
    assert!(!dir.exists());
    let stopped = down(&state).unwrap();
    assert_eq!(stopped.worker_pid, Some(pid));
    assert!(stopped.stopped && !stopped.graceful);
    let _ = worker.wait();
    assert!(!path.exists());
    assert!(!dir.exists());

    // A second recovery with an already-exited worker must allow a new start.
    write_atomic_json_file(&path, &record, 0o600).unwrap();
    assert!(!stack_ps(&state).unwrap().running);
    assert!(!down(&state).unwrap().was_running);
    assert_eq!(sockets::prepare(&state).unwrap(), dir);
    assert!(down(&state).unwrap().stopped);
    assert!(!dir.exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn unrecorded_forward_cleanup_respects_locks_and_unknown_files() {
    let home = home(65);
    let state = stack(&home);
    let dir = create(&state);
    let path = dir.join("f6050.sock");
    let claim = crate::live_boot::claim_unix_socket(&path).unwrap();
    drop(UnixListener::bind(&path).unwrap());
    let sentinel = dir.join(".f99999.sock.lock");
    fs::write(&sentinel, []).unwrap();
    assert!(down(&state).is_err());
    assert!(path.exists() && claim.lock_path().exists());

    drop(claim);
    assert!(down(&state).unwrap().stopped);
    assert!(!path.exists());
    assert!(sentinel.exists());
    fs::remove_file(sentinel).unwrap();
    let unknown = dir.join("agent.sock");
    fs::write(&unknown, "not a socket").unwrap();
    assert!(down(&state).is_err());
    assert_eq!(fs::read_to_string(&unknown).unwrap(), "not a socket");
    fs::remove_file(unknown).unwrap();
    assert!(down(&state).unwrap().stopped);
    assert!(!dir.exists());
    fs::remove_dir_all(home).unwrap();
}
