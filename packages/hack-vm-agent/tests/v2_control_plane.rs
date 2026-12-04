//! End-to-end UnixStream socketpair integration tests for the full v2 control plane
//! (`CAP_BOOTSTRAP`, `CAP_DAEMON`, `CAP_SOCKETS`, `CAP_MEMORY`, `CAP_POWER`, `CAP_FS_NOTIFY`, `CAP_CONTAINER`).
use hack_vm_agent::{
    AGENT_CAPABILITIES, Agent,
    bootstrap::{BootstrapOps, atomic_write_file, format_rosetta_registration},
    container::{ContainerOps, ContainerRunInput, ContainerRunOutcome},
    daemon::{DaemonOps, DaemonProcess, OsDaemonProcess},
    fs_notify::OsFsNotify,
    serve_connection, serve_listener,
    sockets::{SocketBridge, SocketOps, atomic_bind_unix_listener, remove_unix_socket_file},
    system::SystemOps,
};
use hack_vm_protocol::{
    ALL_CAPABILITIES, CAP_BOOTSTRAP, CAP_CONTAINER, CAP_DAEMON, CAP_FS_NOTIFY, CAP_MEMORY,
    CAP_POWER, CAP_SOCKETS, DaemonKind, DaemonLifecycle, Error, Request, Response,
    client::{ContainerRunSpec, DaemonState, GuestClient, Session, SocketReady},
    read_frame, write_frame,
};
use std::{
    fs, io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

const BOOT_UUID: &str = "12345678-0000-4000-a000-000000000011";
const INCARNATION_UUID: &str = "12345678-0000-4000-a000-000000000012";

const SAMPLE_MEMINFO: &str = "\
MemTotal:       8388608 kB
MemFree:        2097152 kB
MemAvailable:   6291456 kB
Buffers:         262144 kB
Cached:         3145728 kB
SReclaimable:    131072 kB
";

static NEXT_FIXTURE_ID: AtomicUsize = AtomicUsize::new(0);

struct TestEnv {
    root: PathBuf,
    proc_root: PathBuf,
    resolv_path: PathBuf,
    rosetta_reg_path: PathBuf,
    owner_path: PathBuf,
    mtu: AtomicU16,
    mounted: Mutex<Vec<(String, PathBuf, bool)>>,
    syncs: AtomicUsize,
}

impl TestEnv {
    fn new(label: &str) -> Arc<Self> {
        let seq = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("hva-cp-{label}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let proc_root = root.join("proc");
        fs::create_dir_all(proc_root.join("sys/kernel/random")).unwrap();
        fs::create_dir_all(proc_root.join("sys/vm")).unwrap();
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::create_dir_all(root.join("storage")).unwrap();
        fs::write(
            proc_root.join("sys/kernel/random/boot_id"),
            format!("{BOOT_UUID}\n"),
        )
        .unwrap();
        fs::write(
            proc_root.join("sys/kernel/random/uuid"),
            format!("{INCARNATION_UUID}\n"),
        )
        .unwrap();
        fs::write(proc_root.join("sys/kernel/osrelease"), "6.12.0-hack\n").unwrap();
        fs::write(proc_root.join("meminfo"), SAMPLE_MEMINFO).unwrap();
        fs::write(proc_root.join("mounts"), "").unwrap();

        let owner_path = root.join("storage/.hack-local-owner");
        fs::write(&owner_path, "pool-owner-token-v2\n").unwrap();

        Arc::new(Self {
            resolv_path: root.join("etc/resolv.conf"),
            rosetta_reg_path: root.join("rosetta-register.txt"),
            owner_path,
            proc_root,
            root,
            mtu: AtomicU16::new(0),
            mounted: Mutex::new(Vec::new()),
            syncs: AtomicUsize::new(0),
        })
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl SystemOps for TestEnv {
    fn proc_root(&self) -> &Path {
        &self.proc_root
    }

    fn sync(&self) {
        self.syncs.fetch_add(1, Ordering::SeqCst);
    }

    fn set_realtime_clock(&self, host_unix_ns: u64) -> io::Result<u64> {
        Ok(host_unix_ns)
    }
}

impl BootstrapOps for TestEnv {
    fn mount_virtiofs(&self, tag: &str, guest_path: &Path, readonly: bool) -> io::Result<()> {
        fs::create_dir_all(guest_path)?;
        self.mounted
            .lock()
            .unwrap()
            .push((tag.to_owned(), guest_path.to_path_buf(), readonly));
        Ok(())
    }

    fn set_network_mtu(&self, mtu: u16) -> io::Result<()> {
        self.mtu.store(mtu, Ordering::SeqCst);
        Ok(())
    }

    fn write_resolv_conf(&self, content: &str) -> io::Result<()> {
        atomic_write_file(&self.resolv_path, content.as_bytes(), 0o644)
    }

    fn register_rosetta(&self, binfmt_path: &Path) -> io::Result<()> {
        let path_str = binfmt_path
            .to_str()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let reg = format_rosetta_registration(path_str);
        fs::write(&self.rosetta_reg_path, reg.as_bytes())
    }

    fn read_owner_token(&self) -> io::Result<String> {
        Ok(fs::read_to_string(&self.owner_path)?.trim().to_owned())
    }
}

struct SleepDaemonOps {
    ready: AtomicBool,
    syncs: AtomicUsize,
}

impl SleepDaemonOps {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ready: AtomicBool::new(false),
            syncs: AtomicUsize::new(0),
        })
    }
}

impl DaemonOps for SleepDaemonOps {
    fn spawn_daemon(
        &self,
        _kind: DaemonKind,
        _socket_path: &Path,
        data_root: &Path,
        _args: &[String],
    ) -> io::Result<Box<dyn DaemonProcess>> {
        fs::create_dir_all(data_root)?;
        let sleep_bin = if Path::new("/bin/sleep").exists() {
            "/bin/sleep"
        } else {
            "/usr/bin/sleep"
        };
        let child = Command::new(sleep_bin)
            .arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Box::new(OsDaemonProcess::new(child)))
    }

    fn socket_ready(&self, _socket_path: &Path) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    fn sync(&self) {
        self.syncs.fetch_add(1, Ordering::SeqCst);
    }
}

struct TempSocketBridge {
    _listener: Option<UnixListener>,
    stopped: Arc<AtomicBool>,
}

impl SocketBridge for TempSocketBridge {
    fn stop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        self._listener = None;
    }
}

struct TempSocketOps {
    exposed: Mutex<Vec<(PathBuf, u32, u32)>>,
    mounted: Mutex<Vec<(PathBuf, u32, u32)>>,
    stops: AtomicUsize,
}

impl TempSocketOps {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            exposed: Mutex::new(Vec::new()),
            mounted: Mutex::new(Vec::new()),
            stops: AtomicUsize::new(0),
        })
    }
}

impl SocketOps for TempSocketOps {
    fn expose_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        self.exposed
            .lock()
            .unwrap()
            .push((guest_path.to_path_buf(), vsock_port, mode));
        let stopped = Arc::new(AtomicBool::new(false));
        Ok(Box::new(TempSocketBridge {
            _listener: None,
            stopped,
        }))
    }

    fn mount_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        // Exercises the real race-free 0o700 staging + chmod + rename socket creation!
        let listener = atomic_bind_unix_listener(guest_path, mode)?;
        self.mounted
            .lock()
            .unwrap()
            .push((guest_path.to_path_buf(), vsock_port, mode));
        let stopped = Arc::new(AtomicBool::new(false));
        Ok(Box::new(TempSocketBridge {
            _listener: Some(listener),
            stopped,
        }))
    }

    fn remove_socket_file(&self, guest_path: &Path) -> io::Result<()> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        remove_unix_socket_file(guest_path)
    }
}

#[test]
fn full_v2_control_plane_over_unix_socketpair() {
    let env = TestEnv::new("full");
    let daemons = SleepDaemonOps::new();
    let sockets = TempSocketOps::new();
    let fs_notify = Arc::new(OsFsNotify::new(env.proc_root.clone()));

    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_bootstrap(env.clone())
            .with_daemons(daemons.clone())
            .with_sockets(sockets.clone())
            .with_fs_notify(fs_notify),
    );

    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::ready(&client_stream, Duration::from_secs(5)).unwrap();
    assert_eq!(session.version, 2);
    assert_eq!(session.capabilities, ALL_CAPABILITIES);
    assert_eq!(AGENT_CAPABILITIES, ALL_CAPABILITIES);

    // 1. CAP_BOOTSTRAP: ConfigureMount, ConfigureNetwork, EnableRosetta, VerifyOwner.
    let ws_dir = env.root.join("mnt/workspace");
    assert_eq!(
        session
            .configure_mount("workspace", ws_dir.to_str().unwrap(), false)
            .unwrap(),
        "mounted"
    );
    assert!(ws_dir.is_dir());
    assert_eq!(
        env.mounted.lock().unwrap().as_slice(),
        &[("workspace".to_owned(), ws_dir.clone(), false)]
    );

    assert_eq!(
        session
            .configure_network(
                1480,
                vec!["1.1.1.1".into(), "8.8.8.8".into()],
                vec!["hack.internal".into()],
            )
            .unwrap(),
        "network-configured"
    );
    assert_eq!(env.mtu.load(Ordering::SeqCst), 1480);
    assert_eq!(
        fs::read_to_string(&env.resolv_path).unwrap(),
        "# Generated by hack-vm-agent\nsearch hack.internal\nnameserver 1.1.1.1\nnameserver 8.8.8.8\n"
    );

    assert_eq!(
        session.enable_rosetta("/mnt/rosetta/rosetta").unwrap(),
        "rosetta-enabled"
    );
    let reg = fs::read_to_string(&env.rosetta_reg_path).unwrap();
    assert!(reg.contains(":/mnt/rosetta/rosetta:OCF"));

    assert_eq!(
        session.verify_owner("pool-owner-token-v2").unwrap(),
        "owner-verified"
    );
    assert_eq!(
        session.execute(&Request::VerifyOwner {
            expected_token: "wrong-token".into(),
        }),
        Ok(Response::Conflict {})
    );

    // 2. CAP_DAEMON: real child process spawn (no shell), status transitions, and quiesce.
    let daemon_sock = env.root.join("run/docker.sock");
    let daemon_root = env.root.join("var/lib/docker");
    assert_eq!(
        session.daemon_status(DaemonKind::Dockerd).unwrap(),
        DaemonState {
            state: DaemonLifecycle::Stopped,
            pid: 0,
        }
    );
    let started = session
        .daemon_start(
            DaemonKind::Dockerd,
            daemon_sock.to_str().unwrap(),
            daemon_root.to_str().unwrap(),
            vec!["--bridge=none".into()],
        )
        .unwrap();
    assert_eq!(started.state, DaemonLifecycle::Starting);
    assert!(started.pid > 0);

    // Duplicate start while alive conflicts.
    assert_eq!(
        session.execute(&Request::DaemonStart {
            kind: DaemonKind::Dockerd,
            socket_path: daemon_sock.to_str().unwrap().into(),
            data_root: daemon_root.to_str().unwrap().into(),
            args: vec![],
        }),
        Ok(Response::Conflict {})
    );

    // Once socket reports ready, DaemonStatus observes Running.
    daemons.ready.store(true, Ordering::SeqCst);
    assert_eq!(
        session.daemon_status(DaemonKind::Dockerd).unwrap(),
        DaemonState {
            state: DaemonLifecycle::Running,
            pid: started.pid,
        }
    );

    // Quiesce sends SIGTERM to real /bin/sleep child, reaps it, syncs, and reports Stopped.
    assert_eq!(
        session.daemon_quiesce(DaemonKind::Dockerd, 3000).unwrap(),
        DaemonState {
            state: DaemonLifecycle::Stopped,
            pid: 0,
        }
    );
    assert_eq!(daemons.syncs.load(Ordering::SeqCst), 1);

    // 3. CAP_SOCKETS: MountUnixSocket creates race-free exact-mode socket; RemoveSocket cleans up.
    let mounted_sock = env.root.join("run/host.sock");
    let ready = session
        .mount_unix_socket(mounted_sock.to_str().unwrap(), 5000, 0o660)
        .unwrap();
    assert_eq!(
        ready,
        SocketReady {
            guest_path: mounted_sock.to_str().unwrap().into(),
            mode: 0o660,
        }
    );
    let sock_meta = fs::symlink_metadata(&mounted_sock).unwrap();
    assert!(sock_meta.file_type().is_socket());
    assert_eq!(sock_meta.mode() & 0o777, 0o660);
    assert_eq!(sock_meta.mode() & 0o007, 0);

    // Duplicate mount conflicts.
    assert_eq!(
        session.execute(&Request::MountUnixSocket {
            guest_path: mounted_sock.to_str().unwrap().into(),
            vsock_port: 5001,
            mode: 0o600,
        }),
        Ok(Response::Conflict {})
    );

    session
        .remove_socket(mounted_sock.to_str().unwrap())
        .unwrap();
    assert!(!mounted_sock.exists());

    // ExposeUnixSocket + RemoveSocket does not unlink an external socket file.
    let exposed_sock = env.root.join("run/exposed.sock");
    let _external_listener = atomic_bind_unix_listener(&exposed_sock, 0o600).unwrap();
    assert_eq!(
        session
            .expose_unix_socket(exposed_sock.to_str().unwrap(), 2375, 0o600)
            .unwrap(),
        SocketReady {
            guest_path: exposed_sock.to_str().unwrap().into(),
            mode: 0o600,
        }
    );
    session
        .remove_socket(exposed_sock.to_str().unwrap())
        .unwrap();
    assert!(exposed_sock.exists());

    // RemoveSocket refuses to delete a non-socket regular file.
    let regular_file = env.root.join("run/keep.txt");
    fs::write(&regular_file, b"important").unwrap();
    assert_eq!(
        session.execute(&Request::RemoveSocket {
            guest_path: regular_file.to_str().unwrap().into(),
        }),
        Ok(Response::Conflict {})
    );
    assert!(regular_file.exists());

    // 4. CAP_FS_NOTIFY: InvalidatePaths uses the mount recorded by ConfigureMount!
    fs::create_dir_all(ws_dir.join("src")).unwrap();
    fs::write(ws_dir.join("src/app.ts"), b"export const x = 1;").unwrap();
    assert_eq!(
        session
            .invalidate_paths(
                "workspace",
                vec!["src/app.ts".into(), "src/removed.ts".into(), ".".into()],
            )
            .unwrap(),
        3
    );
    // Unknown mount tag returns Response::Unknown.
    assert_eq!(
        session.execute(&Request::InvalidatePaths {
            mount_tag: "unmounted".into(),
            paths: vec!["a".into()],
        }),
        Ok(Response::Unknown {})
    );

    // 5. CAP_POWER: Clean shutdown closes the connection gracefully.
    session.shutdown(true).unwrap();
    drop(client_stream);
    server_thread.join().unwrap();
    assert!(agent.is_shutting_down());
}

#[test]
fn server_enforces_capability_gating_for_all_new_v2_capabilities() {
    let env = TestEnv::new("cap-gate");
    let sock = env.root.join("agent.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_bootstrap(env.clone()),
    );
    let server_agent = agent.clone();
    let server = thread::spawn(move || serve_listener(listener, server_agent));

    // Negotiate ONLY CAP_MEMORY | CAP_POWER; raw requests for the other 4 caps must return Invalid.
    {
        let mut raw = UnixStream::connect(&sock).unwrap();
        write_frame(
            &mut raw,
            0,
            true,
            &Request::Hello {
                min: 1,
                max: 2,
                capabilities: CAP_MEMORY | CAP_POWER,
            },
        )
        .unwrap();
        let welcome = read_frame::<Response>(&mut raw).unwrap().message;
        assert!(matches!(
            welcome,
            Response::Welcome {
                version: 2,
                capabilities,
                ..
            } if capabilities == (CAP_MEMORY | CAP_POWER)
        ));

        let forbidden = [
            Request::ConfigureMount {
                tag: "engine".into(),
                guest_path: "/opt/hack-engine".into(),
                readonly: true,
            },
            Request::DaemonStatus {
                kind: DaemonKind::Dockerd,
            },
            Request::RemoveSocket {
                guest_path: "/run/test.sock".into(),
            },
            Request::InvalidatePaths {
                mount_tag: "ws".into(),
                paths: vec!["a".into()],
            },
            Request::ContainerRun {
                id: "denied-ctr".into(),
                erofs_devices: vec!["/dev/vda".into()],
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_bytes: None,
                timeout_ms: 1_000,
                max_output_bytes: 1_024,
            },
        ];
        for (idx, req) in forbidden.iter().enumerate() {
            let chan = (idx as u32) + 1;
            write_frame(&mut raw, chan, true, req).unwrap();
            assert_eq!(
                read_frame::<Response>(&mut raw).unwrap().message,
                Response::Invalid {}
            );
        }

        // Shutdown (CAP_POWER) IS allowed and terminates the listener cleanly.
        write_frame(&mut raw, 99, true, &Request::Shutdown { sync_first: false }).unwrap();
        assert_eq!(
            read_frame::<Response>(&mut raw).unwrap().message,
            Response::ShuttingDown {}
        );
    }

    // Confirm no stray capability bit constants were mis-matched.
    assert_eq!(
        CAP_BOOTSTRAP
            | CAP_DAEMON
            | CAP_SOCKETS
            | CAP_MEMORY
            | CAP_POWER
            | CAP_FS_NOTIFY
            | CAP_CONTAINER,
        ALL_CAPABILITIES
    );

    server.join().unwrap().unwrap();
}

#[test]
fn local_invalid_socket_mode_and_traversal_rejected_before_reaching_agent() {
    let env = TestEnv::new("reject-local");
    let agent = Arc::new(Agent::from_proc(env.clone()).unwrap());
    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::negotiate(&client_stream, Duration::from_secs(2)).unwrap();
    assert_eq!(
        session.mount_unix_socket("/run/world.sock", 5000, 0o777),
        Err(Error::Invalid)
    );
    assert_eq!(
        session.expose_unix_socket("/run/world.sock", 2375, 0o666),
        Err(Error::Invalid)
    );
    assert_eq!(
        session.invalidate_paths("ws", vec!["../../etc/shadow".into()]),
        Err(Error::Invalid)
    );
    assert_eq!(
        session.configure_network(575, vec!["1.1.1.1".into()], vec![]),
        Err(Error::Invalid)
    );

    // Session remained healthy after local rejections.
    session.shutdown(false).unwrap();
    drop(client_stream);
    server_thread.join().unwrap();
}

#[test]
fn container_run_and_memory_trim_end_to_end() {
    struct MockContainerRuntime {
        runs: Mutex<Vec<ContainerRunInput>>,
    }
    impl ContainerOps for MockContainerRuntime {
        fn run_container(&self, input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            self.runs.lock().unwrap().push(input.clone());
            Ok(ContainerRunOutcome {
                exit_code: 0,
                stdout: format!("ran {} in {}\n", input.argv.join(" "), input.workdir)
                    .into_bytes(),
                stderr: Vec::new(),
                erofs_mount_us: 450,
                overlay_mount_us: 210,
                exec_us: 900,
                total_us: 1_700,
            })
        }
    }

    let env = TestEnv::new("container-trim");
    fs::create_dir_all(env.proc_root.join("sys/vm")).unwrap();
    fs::write(env.proc_root.join("sys/vm/drop_caches"), "").unwrap();
    fs::write(env.proc_root.join("sys/vm/compact_memory"), "").unwrap();
    let runtime = Arc::new(MockContainerRuntime {
        runs: Mutex::new(Vec::new()),
    });
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_containers(runtime.clone()),
    );

    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::ready(&client_stream, Duration::from_secs(2)).unwrap();
    assert!(session.has_capability(CAP_CONTAINER));
    assert!(session.has_capability(CAP_MEMORY));

    let res = session
        .container_run(ContainerRunSpec {
            id: "ctr-0".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/echo".into(), "hello".into()],
            env: vec!["FOO=bar".into()],
            workdir: "/app".into(),
            memory_max_bytes: Some(128 * 1024 * 1024),
            timeout_ms: 5_000,
            max_output_bytes: 16_384,
        })
        .unwrap();
    assert_eq!(res.id, "ctr-0");
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.stdout, "ran /bin/echo hello in /app\n");
    assert_eq!(res.erofs_mount_us, 450);
    assert_eq!(res.overlay_mount_us, 210);
    assert_eq!(res.exec_us, 900);
    assert_eq!(res.total_us, 1_700);

    let trim = session.memory_trim(true, true).unwrap();
    assert_eq!(trim.before_available_kb, trim.after_available_kb);
    assert_eq!(
        fs::read_to_string(env.proc_root.join("sys/vm/drop_caches")).unwrap(),
        "1\n"
    );
    assert_eq!(
        fs::read_to_string(env.proc_root.join("sys/vm/compact_memory")).unwrap(),
        "1\n"
    );

    session.shutdown(false).unwrap();
    drop(client_stream);
    server_thread.join().unwrap();
    assert_eq!(runtime.runs.lock().unwrap().len(), 1);
}
