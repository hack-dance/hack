//! End-to-end UnixStream socketpair integration tests for the full v2 control plane
//! (`CAP_BOOTSTRAP`, `CAP_DAEMON`, `CAP_SOCKETS`, `CAP_MEMORY`, `CAP_POWER`, `CAP_FS_NOTIFY`, `CAP_CONTAINER`).
use hack_vm_agent::{
    AGENT_CAPABILITIES, Agent,
    bootstrap::{BootstrapOps, atomic_write_file, format_rosetta_registration},
    container::{
        ContainerExecInput, ContainerExecOutcome, ContainerFreezeOutcome, ContainerOps,
        ContainerRunInput, ContainerRunOutcome, ContainerStartGenOutcome, ContainerStartInput,
        ContainerStartOutcome, ContainerStopOutcome, ContainerWaitOutcome,
    },
    daemon::{DaemonOps, DaemonProcess, OsDaemonProcess},
    fs_notify::OsFsNotify,
    port_forward::{PortForwardHandle, PortForwardOps},
    serve_connection, serve_listener,
    sockets::{SocketBridge, SocketOps, atomic_bind_unix_listener, remove_unix_socket_file},
    system::SystemOps,
};
use hack_vm_protocol::{
    ALL_CAPABILITIES, CAP_BOOTSTRAP, CAP_CONTAINER, CAP_CONTAINER_CONFIG,
    CAP_CONTAINER_HEALTH_TIMING, CAP_CONTAINER_INIT, CAP_CONTAINER_LOGS, CAP_CONTAINER_MOUNTS,
    CAP_CONTAINER_PERSIST, CAP_CONTAINER_STOP_SIGNAL, CAP_CONTAINER_WAIT, CAP_CONTAINER_WAIT_READY,
    CAP_DAEMON, CAP_FS_NOTIFY, CAP_MEMORY, CAP_POWER, CAP_SOCKETS, ContainerBindMount,
    ContainerStopSignal, ContainerSummary, DaemonKind, DaemonLifecycle, Error, Request, Response,
    client::{
        ContainerExecSpec, ContainerRunSpec, ContainerStartSpec,
        ContainerWaitOutcome as ClientContainerWaitOutcome, DaemonState, GuestClient, Session,
        SocketReady,
    },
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
            Request::ContainerStart {
                id: "denied-web".into(),
                erofs_devices: vec!["/dev/vda".into()],
                argv: vec!["/bin/sh".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 64,
            },
            Request::ContainerExec {
                id: "denied-web".into(),
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                timeout_ms: 1_000,
                max_output_bytes: 1_024,
            },
            Request::ContainerPs {},
            Request::ContainerFreeze {
                id: "denied-web".into(),
            },
            Request::ContainerThaw {
                id: "denied-web".into(),
            },
            Request::ContainerStop {
                id: "denied-web".into(),
                grace_ms: 1_000,
            },
            Request::ContainerStopKeepState {
                id: "denied-web".into(),
                grace_ms: 1_000,
            },
            Request::ContainerStartGen {
                id: "denied-web".into(),
                erofs_devices: vec!["/dev/vda".into()],
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 64,
            },
            Request::ContainerWait {
                id: "denied-web".into(),
                generation: 1,
                timeout_ms: 100,
            },
            Request::ContainerStopWithSignal {
                id: "denied-web".into(),
                grace_ms: 1_000,
                signal: ContainerStopSignal::Int,
            },
            Request::ContainerStopReport {
                id: "denied-web".into(),
                grace_ms: 1_000,
                signal: ContainerStopSignal::Int,
            },
            Request::ContainerStopKeepStateWithSignal {
                id: "denied-web".into(),
                grace_ms: 1_000,
                signal: ContainerStopSignal::Int,
            },
            Request::ContainerWaitReady {
                id: "denied-web".into(),
                generation: 1,
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                timeout_ms: 100,
                interval_ms: 20,
                probe_timeout_ms: 50,
            },
            Request::ContainerStartV2 {
                id: "denied-web".into(),
                erofs_devices: vec!["/dev/vda".into()],
                argv: vec!["/bin/true".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 64,
                init: false,
                mounts: vec![],
                user: "postgres".into(),
                hosts: vec!["db".into()],
            },
            Request::ContainerLogs {
                id: "denied-web".into(),
                tail_lines: 10,
                max_bytes: 1024,
            },
            Request::TcpForwardStart {
                vsock_port: 5100,
                guest_port: 8080,
            },
            Request::TcpForwardStop { vsock_port: 5100 },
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
            | CAP_CONTAINER
            | CAP_CONTAINER_PERSIST
            | CAP_CONTAINER_WAIT
            | CAP_CONTAINER_STOP_SIGNAL
            | CAP_CONTAINER_WAIT_READY
            | CAP_CONTAINER_INIT
            | CAP_CONTAINER_MOUNTS
            | CAP_CONTAINER_LOGS
            | CAP_CONTAINER_CONFIG
            | CAP_CONTAINER_HEALTH_TIMING
            | hack_vm_protocol::CAP_CONTAINER_ATTACH
            | hack_vm_protocol::CAP_CONTAINER_STOP_REPORT,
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
fn negotiated_stop_forwards_exactly_one_signal_and_the_guest_measurement() {
    #[derive(Default)]
    struct StopProbe(Mutex<Vec<(String, u32, ContainerStopSignal)>>);

    impl ContainerOps for StopProbe {
        fn run_container(&self, _: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            unreachable!()
        }
        fn stop_container_report(
            &self,
            id: &str,
            grace_ms: u32,
            signal: ContainerStopSignal,
        ) -> io::Result<(ContainerStopOutcome, Option<u64>)> {
            self.0
                .lock()
                .unwrap()
                .push((id.to_owned(), grace_ms, signal));
            Ok((
                ContainerStopOutcome {
                    exit_code: 137,
                    stop_us: 502_000,
                },
                Some(452),
            ))
        }
    }
    let runtime = Arc::new(StopProbe::default());
    let agent = Agent::from_proc(TestEnv::new("stop-report"))
        .unwrap()
        .with_containers(runtime.clone());
    let (host, guest) = UnixStream::pair().unwrap();
    let server = thread::spawn(move || serve_connection(guest, &agent));
    let mut session = Session::negotiate(&host, Duration::from_secs(2)).unwrap();
    let receipt = session
        .container_stop_report("db", 450, ContainerStopSignal::Int)
        .unwrap();
    assert_eq!(receipt.stopped.id, "db");
    assert_eq!(receipt.stopped.exit_code, 137);
    assert_eq!(receipt.stopped.stop_us, 502_000);
    assert_eq!(receipt.kill_timeout_ms, Some(452));
    drop(session);
    drop(host);
    server.join().unwrap();
    assert_eq!(
        *runtime.0.lock().unwrap(),
        [("db".to_owned(), 450, ContainerStopSignal::Int)]
    );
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
                stdout: format!("ran {} in {}\n", input.argv.join(" "), input.workdir).into_bytes(),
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

#[test]
fn persistent_containers_and_tcp_forward_end_to_end() {
    use std::collections::BTreeMap;

    #[derive(Clone)]
    struct FakeSlot {
        pid: u32,
        generation: u64,
        frozen: bool,
        memory_bytes: u64,
    }

    struct StatefulContainerRuntime {
        slots: Mutex<BTreeMap<String, FakeSlot>>,
        next_pid: AtomicUsize,
        next_generation: AtomicUsize,
        stop_all_calls: AtomicUsize,
    }

    impl StatefulContainerRuntime {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                slots: Mutex::new(BTreeMap::new()),
                next_pid: AtomicUsize::new(100),
                next_generation: AtomicUsize::new(1),
                stop_all_calls: AtomicUsize::new(0),
            })
        }
    }

    impl ContainerOps for StatefulContainerRuntime {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        fn start_container(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartOutcome> {
            let started = self.start_container_gen(input)?;
            Ok(ContainerStartOutcome {
                pid: started.pid,
                erofs_mount_us: started.erofs_mount_us,
                overlay_mount_us: started.overlay_mount_us,
                start_us: started.start_us,
            })
        }

        fn start_container_gen(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartGenOutcome> {
            let mut slots = self.slots.lock().unwrap();
            if slots.contains_key(&input.id) {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst) as u32;
            let generation = self.next_generation.fetch_add(1, Ordering::SeqCst) as u64;
            slots.insert(
                input.id.clone(),
                FakeSlot {
                    pid,
                    generation,
                    frozen: false,
                    memory_bytes: 4 * 1024 * 1024,
                },
            );
            Ok(ContainerStartGenOutcome {
                pid,
                generation,
                erofs_mount_us: 310,
                overlay_mount_us: 140,
                start_us: 1_050,
            })
        }

        fn wait_container(
            &self,
            id: &str,
            generation: u64,
            _timeout_ms: u32,
        ) -> io::Result<ContainerWaitOutcome> {
            let slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get(id) else {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            if slot.generation != generation {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            Ok(ContainerWaitOutcome {
                exited: true,
                exit_code: 0,
                wait_us: 45,
            })
        }

        fn exec_container(&self, input: &ContainerExecInput) -> io::Result<ContainerExecOutcome> {
            let slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get(&input.id) else {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            if slot.frozen {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            Ok(ContainerExecOutcome {
                exit_code: 0,
                stdout: format!("exec:{}:{}", input.id, input.argv.join(" ")).into_bytes(),
                stderr: Vec::new(),
                exec_us: 275,
            })
        }

        fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
            let slots = self.slots.lock().unwrap();
            Ok(slots
                .iter()
                .map(|(id, slot)| ContainerSummary {
                    id: id.clone(),
                    pid: slot.pid,
                    state: if slot.frozen { "frozen" } else { "running" }.into(),
                    exit_code: 0,
                    memory_current_bytes: slot.memory_bytes,
                })
                .collect())
        }

        fn freeze_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            let mut slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(id) else {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            slot.frozen = true;
            Ok(ContainerFreezeOutcome {
                frozen: true,
                elapsed_us: 55,
            })
        }

        fn thaw_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            let mut slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(id) else {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            slot.frozen = false;
            Ok(ContainerFreezeOutcome {
                frozen: false,
                elapsed_us: 40,
            })
        }

        fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
            let mut slots = self.slots.lock().unwrap();
            if slots.remove(id).is_none() {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            Ok(ContainerStopOutcome {
                exit_code: 0,
                stop_us: 780,
            })
        }

        fn stop_container_keep_state(
            &self,
            id: &str,
            _grace_ms: u32,
        ) -> io::Result<ContainerStopOutcome> {
            let mut slots = self.slots.lock().unwrap();
            if slots.remove(id).is_none() {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            Ok(ContainerStopOutcome {
                exit_code: 0,
                stop_us: 420,
            })
        }

        fn stop_all_containers(&self) -> bool {
            self.stop_all_calls.fetch_add(1, Ordering::SeqCst);
            self.slots.lock().unwrap().clear();
            true
        }
    }

    struct RecordingForwardHandle {
        stops: Arc<AtomicUsize>,
    }
    impl PortForwardHandle for RecordingForwardHandle {
        fn stop(&mut self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
    }
    struct RecordingForwardOps {
        started: Mutex<Vec<(u32, u16)>>,
        stops: Arc<AtomicUsize>,
    }
    impl RecordingForwardOps {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                started: Mutex::new(Vec::new()),
                stops: Arc::new(AtomicUsize::new(0)),
            })
        }
    }
    impl PortForwardOps for RecordingForwardOps {
        fn start_forward(
            &self,
            vsock_port: u32,
            guest_port: u16,
        ) -> io::Result<Box<dyn PortForwardHandle>> {
            self.started.lock().unwrap().push((vsock_port, guest_port));
            Ok(Box::new(RecordingForwardHandle {
                stops: self.stops.clone(),
            }))
        }
    }

    let env = TestEnv::new("persistent-stack");
    let runtime = StatefulContainerRuntime::new();
    let forwards = RecordingForwardOps::new();
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_containers(runtime.clone())
            .with_port_forwards(forwards.clone()),
    );

    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::ready(&client_stream, Duration::from_secs(5)).unwrap();

    // Start two persistent containers: web + worker.
    let web = session
        .container_start(ContainerStartSpec {
            id: "web".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/httpd".into(), "-f".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 64,
        })
        .unwrap();
    assert_eq!(web.id, "web");
    assert!(web.pid >= 100);

    let worker = session
        .container_start(ContainerStartSpec {
            id: "worker".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 60".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 64,
        })
        .unwrap();
    assert_eq!(worker.id, "worker");

    // Duplicate ID conflicts.
    assert_eq!(
        session.execute(&Request::ContainerStart {
            id: "web".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/true".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 0,
        }),
        Ok(Response::Conflict {})
    );

    // Ps lists both containers running with memory accounting.
    let ps = session.container_ps().unwrap();
    assert_eq!(ps.len(), 2);
    assert_eq!(ps[0].id, "web");
    assert_eq!(ps[0].state, "running");
    assert!(ps[0].memory_current_bytes > 0);
    assert_eq!(ps[1].id, "worker");
    assert_eq!(ps[1].state, "running");

    // Exec inside running container returns raw stdout bytes.
    let exec_res = session
        .container_exec(ContainerExecSpec {
            id: "web".into(),
            argv: vec!["/bin/echo".into(), "hello".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 2_000,
            max_output_bytes: 8_192,
        })
        .unwrap();
    assert_eq!(exec_res.exit_code, 0);
    assert_eq!(exec_res.stdout, b"exec:web:/bin/echo hello");

    // Freeze worker, verify ps reports frozen and exec conflicts while frozen, then thaw.
    let frozen = session.container_freeze("worker").unwrap();
    assert!(frozen.frozen);
    let ps_frozen = session.container_ps().unwrap();
    assert_eq!(ps_frozen[1].state, "frozen");
    assert_eq!(
        session.execute(&Request::ContainerExec {
            id: "worker".into(),
            argv: vec!["/bin/true".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1_000,
            max_output_bytes: 1_024,
        }),
        Ok(Response::Conflict {})
    );
    let thawed = session.container_thaw("worker").unwrap();
    assert!(!thawed.frozen);
    assert_eq!(session.container_ps().unwrap()[1].state, "running");

    // Stop worker with keep-state, verify Absent on repeat, restart it, then stop normally.
    let kept = session.container_stop_keep_state("worker", 500).unwrap();
    assert_eq!(
        kept,
        hack_vm_protocol::client::ContainerStopKeepStateOutcome::Stopped(
            hack_vm_protocol::client::ContainerStopped {
                id: "worker".into(),
                exit_code: 0,
                stop_us: match kept {
                    hack_vm_protocol::client::ContainerStopKeepStateOutcome::Stopped(ref s) => {
                        s.stop_us
                    }
                    _ => unreachable!(),
                },
            }
        )
    );
    assert_eq!(
        session.container_stop_keep_state("worker", 0),
        Ok(hack_vm_protocol::client::ContainerStopKeepStateOutcome::Absent)
    );
    let restarted_worker = session
        .container_start(ContainerStartSpec {
            id: "worker".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into(), "-c".into(), "sleep 60".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 64,
        })
        .unwrap();
    assert_eq!(restarted_worker.id, "worker");

    // Stop worker explicitly; stopping missing returns Absent.
    let stopped = session.container_stop("worker", 1_000).unwrap();
    assert_eq!(stopped.id, "worker");
    assert_eq!(stopped.exit_code, 0);
    assert_eq!(
        session.execute(&Request::ContainerStop {
            id: "worker".into(),
            grace_ms: 0,
        }),
        Ok(Response::Absent {})
    );

    // TCP forwarding start / duplicate conflict / stop / idempotent stop.
    let fwd = session.tcp_forward_start(5100, 8080).unwrap();
    assert_eq!(fwd.vsock_port, 5100);
    assert_eq!(fwd.guest_port, 8080);
    assert!(fwd.active);
    assert_eq!(
        session.execute(&Request::TcpForwardStart {
            vsock_port: 5100,
            guest_port: 8080,
        }),
        Ok(Response::Conflict {})
    );
    assert_eq!(session.tcp_forward_start(5000, 8080), Err(Error::Invalid));
    assert!(session.tcp_forward_stop(5100).unwrap().stopped);
    assert!(!session.tcp_forward_stop(5100).unwrap().stopped);

    // Start an init container with generation-bound ContainerStartGen + ContainerWait.
    let init_job = session
        .container_start_gen(ContainerStartSpec {
            id: "migrate".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/true".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 64,
        })
        .unwrap();
    assert_eq!(init_job.id, "migrate");
    assert!(init_job.generation >= 1);
    assert_eq!(
        session
            .container_wait("migrate", init_job.generation, 1_000)
            .unwrap(),
        ClientContainerWaitOutcome::Exited {
            id: "migrate".into(),
            generation: init_job.generation,
            exit_code: 0,
            wait_us: 45,
        }
    );
    assert_eq!(
        session
            .container_wait("migrate", init_job.generation + 1, 1_000)
            .unwrap(),
        ClientContainerWaitOutcome::Conflict
    );
    assert_eq!(
        session.container_wait("missing", 1, 1_000).unwrap(),
        ClientContainerWaitOutcome::Absent
    );
    let _ = session.container_stop("migrate", 500).unwrap();

    // Start another forwarder and leave both `web` and forwarder 5101 active across shutdown.
    assert!(session.tcp_forward_start(5101, 8081).unwrap().active);
    session.shutdown(false).unwrap();
    drop(client_stream);
    server_thread.join().unwrap();

    // Verify shutdown cleaned up remaining persistent containers and port forwarders.
    assert_eq!(runtime.stop_all_calls.load(Ordering::SeqCst), 1);
    assert!(runtime.slots.lock().unwrap().is_empty());
    assert_eq!(forwards.stops.load(Ordering::SeqCst), 2);
}

#[test]
fn serve_listener_eight_parked_waiters_cap_ninth_and_keep_ps_stop_shutdown_responsive() {
    use std::sync::Condvar;

    struct CappedWaitRuntime {
        state: Mutex<(usize, bool, bool)>, // (active_waiters, stopped, closed)
        cv: Condvar,
    }
    impl CappedWaitRuntime {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new((0, false, false)),
                cv: Condvar::new(),
            })
        }
        fn wait_until_parked(&self, target: usize, timeout: Duration) -> bool {
            let deadline = std::time::Instant::now() + timeout;
            let mut g = self.state.lock().unwrap();
            while g.0 < target {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    return false;
                }
                let (next, _) = self.cv.wait_timeout(g, rem).unwrap();
                g = next;
            }
            true
        }
    }
    impl ContainerOps for CappedWaitRuntime {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn start_container_gen(
            &self,
            _input: &ContainerStartInput,
        ) -> io::Result<ContainerStartGenOutcome> {
            Ok(ContainerStartGenOutcome {
                pid: 400,
                generation: 1,
                erofs_mount_us: 10,
                overlay_mount_us: 10,
                start_us: 20,
            })
        }
        fn wait_container(
            &self,
            _id: &str,
            generation: u64,
            timeout_ms: u32,
        ) -> io::Result<ContainerWaitOutcome> {
            if generation != 1 {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            let mut g = self.state.lock().unwrap();
            if g.2 {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            if g.1 {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            if g.0 >= 8 {
                return Err(io::Error::from(io::ErrorKind::OutOfMemory));
            }
            g.0 += 1;
            self.cv.notify_all();
            let deadline = std::time::Instant::now() + Duration::from_millis(u64::from(timeout_ms));
            let res = loop {
                if g.2 {
                    break Err(io::Error::from(io::ErrorKind::BrokenPipe));
                }
                if g.1 {
                    break Err(io::Error::from(io::ErrorKind::NotFound));
                }
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    break Ok(ContainerWaitOutcome {
                        exited: false,
                        exit_code: 0,
                        wait_us: 10,
                    });
                }
                let (next, _) = self.cv.wait_timeout(g, rem).unwrap();
                g = next;
            };
            g.0 = g.0.saturating_sub(1);
            self.cv.notify_all();
            res
        }
        fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
            let g = self.state.lock().unwrap();
            if g.1 {
                return Ok(Vec::new());
            }
            Ok(vec![ContainerSummary {
                id: "init-job".into(),
                pid: 400,
                state: "running".into(),
                exit_code: 0,
                memory_current_bytes: 1024,
            }])
        }
        fn stop_container(&self, _id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
            let mut g = self.state.lock().unwrap();
            g.1 = true;
            self.cv.notify_all();
            Ok(ContainerStopOutcome {
                exit_code: 0,
                stop_us: 15,
            })
        }
        fn close_admission(&self) {
            let mut g = self.state.lock().unwrap();
            g.2 = true;
            self.cv.notify_all();
        }
        fn stop_all_containers(&self) -> bool {
            self.close_admission();
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut g = self.state.lock().unwrap();
            while g.0 > 0 {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    return false;
                }
                let (next, _) = self.cv.wait_timeout(g, rem).unwrap();
                g = next;
            }
            true
        }
    }

    let env = TestEnv::new("wcap");
    let sock = PathBuf::from(format!("/tmp/hva-wcap-{}.sock", std::process::id()));
    let _ = fs::remove_file(&sock);
    let runtime = CappedWaitRuntime::new();
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_containers(runtime.clone()),
    );
    let listener = UnixListener::bind(&sock).unwrap();
    let server = thread::spawn(move || serve_listener(listener, agent));

    // Park 8 concurrent blocking ContainerWait sessions over real serve_listener connections.
    let mut parked = Vec::with_capacity(8);
    for _ in 0..8 {
        let sock_clone = sock.clone();
        parked.push(thread::spawn(move || {
            let stream = UnixStream::connect(&sock_clone).unwrap();
            let mut sess = Session::ready(&stream, Duration::from_secs(5)).unwrap();
            sess.container_wait("init-job", 1, 10_000).unwrap()
        }));
    }
    assert!(
        runtime.wait_until_parked(8, Duration::from_secs(3)),
        "all 8 waiter sessions must park inside serve_listener"
    );

    // 9th ContainerWait on a fresh connection receives Full immediately.
    {
        let s9 = UnixStream::connect(&sock).unwrap();
        let mut sess9 = Session::ready(&s9, Duration::from_secs(2)).unwrap();
        assert_eq!(
            sess9.container_wait("init-job", 1, 5_000).unwrap(),
            ClientContainerWaitOutcome::Full
        );
    }

    // Fresh control connections for `ps`, `stop`, and `shutdown` all remain responsive.
    {
        let s_ps = UnixStream::connect(&sock).unwrap();
        let mut sess_ps = Session::ready(&s_ps, Duration::from_secs(2)).unwrap();
        let ps = sess_ps.container_ps().unwrap();
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].id, "init-job");
    }
    {
        let s_stop = UnixStream::connect(&sock).unwrap();
        let mut sess_stop = Session::ready(&s_stop, Duration::from_secs(2)).unwrap();
        let stopped = sess_stop.container_stop("init-job", 100).unwrap();
        assert_eq!(stopped.id, "init-job");
    }

    for handle in parked {
        assert_eq!(handle.join().unwrap(), ClientContainerWaitOutcome::Absent);
    }

    {
        let s_shut = UnixStream::connect(&sock).unwrap();
        let mut sess_shut = Session::ready(&s_shut, Duration::from_secs(2)).unwrap();
        sess_shut.shutdown(false).unwrap();
    }
    server.join().unwrap().unwrap();
    let _ = fs::remove_file(&sock);
}

#[test]
fn container_start_init_dispatches_init_flag_over_v2_session() {
    struct CaptureInitRuntime {
        seen: Mutex<Vec<(String, bool)>>,
    }
    impl ContainerOps for CaptureInitRuntime {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn start_container_gen(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartGenOutcome> {
            let mut seen = self.seen.lock().unwrap();
            seen.push((input.id.clone(), input.init));
            Ok(ContainerStartGenOutcome {
                pid: 77,
                generation: seen.len() as u64,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            })
        }
    }

    let env = TestEnv::new("init-flag");
    let runtime = Arc::new(CaptureInitRuntime {
        seen: Mutex::new(Vec::new()),
    });
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_containers(runtime.clone()),
    );
    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::negotiate(&client_stream, Duration::from_secs(2)).unwrap();
    assert!(session.has_capability(CAP_CONTAINER_INIT));

    let gen1 = session
        .container_start_init(
            ContainerStartSpec {
                id: "web".into(),
                erofs_devices: vec!["/dev/vda".into()],
                argv: vec!["/usr/local/bin/bun".into(), "server.ts".into()],
                env: vec![],
                workdir: "/".into(),
                memory_max_mib: 256,
            },
            true,
        )
        .unwrap();
    assert_eq!(gen1.id, "web");
    assert_eq!(gen1.pid, 77);
    assert_eq!(gen1.generation, 1);

    let gen2 = session
        .container_start_gen(ContainerStartSpec {
            id: "db".into(),
            erofs_devices: vec!["/dev/vdb".into()],
            argv: vec!["postgres".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 256,
        })
        .unwrap();
    assert_eq!(gen2.generation, 2);

    drop(session);
    drop(client_stream);
    server_thread.join().unwrap();

    assert_eq!(
        *runtime.seen.lock().unwrap(),
        vec![("web".to_owned(), true), ("db".to_owned(), false)]
    );
}

#[test]
fn container_start_with_mounts_authorizes_registered_shares_and_enforces_readonly() {
    use hack_vm_agent::container::ContainerBindMountInput;

    struct CaptureMountsRuntime {
        seen: Mutex<Vec<(String, bool, Vec<ContainerBindMountInput>)>>,
    }
    impl ContainerOps for CaptureMountsRuntime {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn start_container_gen(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartGenOutcome> {
            let mut seen = self.seen.lock().unwrap();
            seen.push((input.id.clone(), input.init, input.mounts.clone()));
            Ok(ContainerStartGenOutcome {
                pid: 88,
                generation: seen.len() as u64,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            })
        }
    }

    let env = TestEnv::new("bind-mounts");
    let runtime = Arc::new(CaptureMountsRuntime {
        seen: Mutex::new(Vec::new()),
    });
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_bootstrap(env.clone())
            .with_containers(runtime.clone()),
    );
    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::negotiate(&client_stream, Duration::from_secs(2)).unwrap();
    assert!(session.has_capability(CAP_CONTAINER_MOUNTS));

    let app_mount = env.root.join("shares/app");
    let data_mount = env.root.join("shares/data");
    let app_mount_str = app_mount.to_str().unwrap().to_owned();
    let data_mount_str = data_mount.to_str().unwrap().to_owned();

    session
        .configure_mount("app", &app_mount_str, true)
        .unwrap();
    session
        .configure_mount("data", &data_mount_str, false)
        .unwrap();

    let spec = |id: &str| ContainerStartSpec {
        id: id.into(),
        erofs_devices: vec!["/dev/vda".into()],
        argv: vec!["/bin/sh".into()],
        env: vec![],
        workdir: "/".into(),
        memory_max_mib: 128,
    };

    // 1. Unregistered source path fails closed (Invalid).
    assert_eq!(
        session.container_start_with_mounts(
            spec("bad-src"),
            false,
            vec![ContainerBindMount {
                source: "/etc".into(),
                target: "/host-etc".into(),
                readonly: true,
            }],
        ),
        Err(Error::Invalid)
    );

    // 2. RW mount referencing a RO guest share fails closed (Invalid).
    assert_eq!(
        session.container_start_with_mounts(
            spec("bad-rw"),
            false,
            vec![ContainerBindMount {
                source: format!("{app_mount_str}/sub"),
                target: "/app".into(),
                readonly: false,
            }],
        ),
        Err(Error::Invalid)
    );

    // 3. FsNotify discovery (InvalidatePaths on a mount present in /proc/mounts) must NOT
    //    populate the dedicated container bind-mount authorization registry.
    let discovered_dir = env.root.join("discovered-share");
    fs::create_dir_all(&discovered_dir).unwrap();
    fs::write(
        env.proc_root.join("mounts"),
        format!(
            "discovered-tag {} virtiofs rw,relatime 0 0\n",
            discovered_dir.display()
        ),
    )
    .unwrap();
    let _ = session
        .invalidate_paths("discovered-tag", vec!["hello.txt".into()])
        .unwrap();
    assert_eq!(
        session.container_start_with_mounts(
            spec("bad-fsnotify"),
            false,
            vec![ContainerBindMount {
                source: discovered_dir.to_str().unwrap().to_owned(),
                target: "/discovered".into(),
                readonly: true,
            }],
        ),
        Err(Error::Invalid)
    );

    // 4. Re-registering an existing tag over a symlink fails identity capture (never BootstrapOk)
    //    and invalidates the previously authorized container bind-mount entry for that tag.
    let stale_tag_dir = env.root.join("shares/rebind-ok");
    let stale_tag_str = stale_tag_dir.to_str().unwrap().to_owned();
    session
        .configure_mount("rebind", &stale_tag_str, true)
        .unwrap();
    let sym_target = env.root.join("shares/rebind-sym");
    std::os::unix::fs::symlink(&stale_tag_dir, &sym_target).unwrap();
    let sym_target_str = sym_target.to_str().unwrap().to_owned();
    assert_eq!(
        session.configure_mount("rebind", &sym_target_str, true),
        Err(Error::Invalid)
    );
    // Stale authorization for the old path must have been invalidated!
    assert_eq!(
        session.container_start_with_mounts(
            spec("stale-rebind"),
            false,
            vec![ContainerBindMount {
                source: stale_tag_str,
                target: "/stale".into(),
                readonly: true,
            }],
        ),
        Err(Error::Invalid)
    );

    // 5. Valid RO share + RW data subpath with init=true dispatches with resolved allowed_roots
    //    and captured root (st_dev, st_ino) identities.
    let pg_sub = format!("{data_mount_str}/pg");
    let started = session
        .container_start_with_mounts(
            spec("web"),
            true,
            vec![
                ContainerBindMount {
                    source: app_mount_str.clone(),
                    target: "/app".into(),
                    readonly: true,
                },
                ContainerBindMount {
                    source: pg_sub.clone(),
                    target: "/var/lib/postgresql/data".into(),
                    readonly: false,
                },
            ],
        )
        .unwrap();
    assert_eq!(started.id, "web");
    assert_eq!(started.generation, 1);

    drop(session);
    drop(client_stream);
    server_thread.join().unwrap();

    let seen = runtime.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "web");
    assert!(seen[0].1);
    assert_eq!(seen[0].2.len(), 2);
    assert_eq!(seen[0].2[0].allowed_root, app_mount);
    assert_eq!(seen[0].2[0].source, app_mount_str);
    assert_eq!(seen[0].2[0].target, "/app");
    assert!(seen[0].2[0].readonly);
    assert!(
        seen[0].2[0].expected_root_dev_ino.is_some(),
        "real mounted share must capture (st_dev, st_ino) identity"
    );
    assert_eq!(seen[0].2[1].allowed_root, data_mount);
    assert_eq!(seen[0].2[1].source, pg_sub);
    assert_eq!(seen[0].2[1].target, "/var/lib/postgresql/data");
    assert!(!seen[0].2[1].readonly);
    assert!(seen[0].2[1].expected_root_dev_ino.is_some());
}

#[test]
fn container_start_v2_and_logs_round_trip_over_protocol() {
    use hack_vm_agent::container::ContainerLogsOutcome;
    use hack_vm_protocol::{CAP_CONTAINER_CONFIG, CAP_CONTAINER_LOGS};

    struct CaptureV2Runtime {
        starts: Mutex<Vec<ContainerStartInput>>,
    }
    impl ContainerOps for CaptureV2Runtime {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn start_container_gen(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartGenOutcome> {
            let mut starts = self.starts.lock().unwrap();
            starts.push(input.clone());
            Ok(ContainerStartGenOutcome {
                pid: 99,
                generation: starts.len() as u64,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            })
        }
        fn logs_container(
            &self,
            id: &str,
            _tail_lines: u32,
            _max_bytes: u32,
        ) -> io::Result<ContainerLogsOutcome> {
            if id == "absent" {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            Ok(ContainerLogsOutcome {
                stdout: b"ready on :5432\n".to_vec(),
                stderr: b"notice: init\n".to_vec(),
                stdout_truncated: false,
                stderr_truncated: true,
                stdout_dropped_bytes: 0,
                stderr_dropped_bytes: 128,
            })
        }
    }

    let env = TestEnv::new("v2-config-logs");
    let runtime = Arc::new(CaptureV2Runtime {
        starts: Mutex::new(Vec::new()),
    });
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_bootstrap(env.clone())
            .with_containers(runtime.clone()),
    );
    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::negotiate(&client_stream, Duration::from_secs(2)).unwrap();
    assert!(session.has_capability(CAP_CONTAINER_CONFIG));
    assert!(session.has_capability(CAP_CONTAINER_LOGS));

    let data_mount = env.root.join("shares/data");
    let data_mount_str = data_mount.to_str().unwrap().to_owned();
    session
        .configure_mount("data", &data_mount_str, false)
        .unwrap();

    let started = session
        .container_start_v2(
            ContainerStartSpec {
                id: "db".into(),
                erofs_devices: vec!["/dev/vda".into()],
                argv: vec!["postgres".into()],
                env: vec!["POSTGRES_PASSWORD=secret".into()],
                workdir: "/".into(),
                memory_max_mib: 256,
            },
            true,
            vec![ContainerBindMount {
                source: data_mount_str.clone(),
                target: "/var/lib/postgresql/data".into(),
                readonly: false,
            }],
            Some("postgres".into()),
            vec!["db".into(), "cache".into(), "web".into()],
        )
        .unwrap();
    assert_eq!(started.id, "db");
    assert_eq!(started.generation, 1);

    let logs = session.container_logs("db", 50, 4096).unwrap().unwrap();
    assert_eq!(logs.id, "db");
    assert_eq!(logs.stdout, b"ready on :5432\n");
    assert_eq!(logs.stderr, b"notice: init\n");
    assert!(!logs.stdout_truncated);
    assert!(logs.stderr_truncated);
    assert_eq!(logs.stdout_dropped_bytes, 0);
    assert_eq!(logs.stderr_dropped_bytes, 128);

    assert_eq!(session.container_logs("absent", 50, 4096).unwrap(), None);

    drop(session);
    drop(client_stream);
    server_thread.join().unwrap();

    let starts = runtime.starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].user.as_deref(), Some("postgres"));
    assert_eq!(
        starts[0].hosts,
        vec!["db".to_owned(), "cache".to_owned(), "web".to_owned()]
    );
    assert!(starts[0].init);
    assert_eq!(starts[0].mounts.len(), 1);
}

#[test]
fn container_health_probe_round_trip_and_peer_disconnect_cancellation() {
    use hack_vm_agent::container::{ContainerHealthProbeInput, ContainerHealthProbeOutcome};
    use hack_vm_protocol::client::{
        ContainerHealthProbeOutcome as ClientProbeOutcome, ContainerHealthProbeSpec,
    };
    use std::net::Shutdown;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    struct ProbeTestRuntime {
        probe_started: Arc<AtomicBool>,
        peer_cancelled: Arc<AtomicBool>,
    }
    impl ContainerOps for ProbeTestRuntime {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn health_probe_container_cancellable(
            &self,
            input: &ContainerHealthProbeInput,
            cancel_peer_fd: Option<libc::c_int>,
        ) -> io::Result<ContainerHealthProbeOutcome> {
            if input.generation != 2 {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            if input.argv.first().map(String::as_str) == Some("exit124") {
                return Ok(ContainerHealthProbeOutcome {
                    exit_code: 124,
                    timed_out: false,
                    container_exited: false,
                    exec_us: 250,
                });
            }
            if input.argv.first().map(String::as_str) == Some("block-until-disconnect") {
                let peer_fd = cancel_peer_fd.expect("serve_fd must pass peer_fd");
                self.probe_started.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    let mut pfd = libc::pollfd {
                        fd: peer_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: live borrowed peer socket fd for the active request.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 20) };
                    if rc > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLIN)) != 0
                    {
                        self.peer_cancelled.store(true, Ordering::Release);
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "cancelled by peer disconnect",
                        ));
                    }
                }
                return Ok(ContainerHealthProbeOutcome {
                    exit_code: 124,
                    timed_out: true,
                    container_exited: false,
                    exec_us: 5_000_000,
                });
            }
            Ok(ContainerHealthProbeOutcome {
                exit_code: 0,
                timed_out: false,
                container_exited: false,
                exec_us: 100,
            })
        }
    }

    let env = TestEnv::new("v2-health-probe");
    let probe_started = Arc::new(AtomicBool::new(false));
    let peer_cancelled = Arc::new(AtomicBool::new(false));
    let runtime = Arc::new(ProbeTestRuntime {
        probe_started: probe_started.clone(),
        peer_cancelled: peer_cancelled.clone(),
    });
    let agent = Arc::new(
        Agent::from_proc(env.clone())
            .unwrap()
            .with_containers(runtime),
    );
    let (client_stream, server_stream) = UnixStream::pair().unwrap();
    let server_agent = agent.clone();
    let server_thread = thread::spawn(move || serve_connection(server_stream, &server_agent));

    let mut session = Session::negotiate(&client_stream, Duration::from_secs(2)).unwrap();
    assert!(session.has_capability(CAP_CONTAINER_HEALTH_TIMING));

    // Wrong generation returns Conflict before running probe.
    assert_eq!(
        session
            .container_health_probe(ContainerHealthProbeSpec {
                id: "db".into(),
                generation: 1,
                argv: vec!["pg_isready".into()],
                env: vec![],
                workdir: "/".into(),
                timeout_ms: 5_000,
            })
            .unwrap(),
        ClientProbeOutcome::Conflict
    );

    // Explicit app exit 124 reports timed_out=false.
    assert_eq!(
        session
            .container_health_probe(ContainerHealthProbeSpec {
                id: "db".into(),
                generation: 2,
                argv: vec!["exit124".into()],
                env: vec![],
                workdir: String::new(),
                timeout_ms: 5_000,
            })
            .unwrap(),
        ClientProbeOutcome::Completed {
            exit_code: 124,
            timed_out: false,
            exec_us: 250,
        }
    );

    // Peer socket shutdown cancels an in-flight long probe promptly.
    let cancel_stream = session.try_clone_stream().unwrap();
    let started_ref = probe_started.clone();
    let killer = thread::spawn(move || {
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while !started_ref.load(Ordering::Acquire) && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = cancel_stream.shutdown(Shutdown::Both);
    });
    let start = Instant::now();
    let err = session
        .container_health_probe(ContainerHealthProbeSpec {
            id: "db".into(),
            generation: 2,
            argv: vec!["block-until-disconnect".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 600_000,
        })
        .expect_err("peer disconnect must unblock in-flight health probe");
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "cancellation must unblock promptly, elapsed={:?}, err={err:?}",
        start.elapsed()
    );
    killer.join().unwrap();
    drop(session);
    drop(client_stream);
    server_thread.join().unwrap();
    assert!(
        peer_cancelled.load(Ordering::Acquire),
        "agent handler must observe peer disconnect and cancel probe"
    );
}
