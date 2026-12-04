//! End-to-end integration test driving [`VmmLauncher`] + [`VmmSupervisor`] over a
//! real `UnixStream::pair()` against a live `hack_vm_agent` v2 server thread with
//! tempdir-backed fake OS ops (zero VMs spawned).

use hack_vm_agent::{
    Agent,
    bootstrap::{BootstrapOps, atomic_write_file},
    daemon::{DaemonOps, DaemonProcess},
    serve_connection,
    sockets::{SocketBridge, SocketOps, atomic_bind_unix_listener},
    system::SystemOps,
};
use hack_vm_protocol::{
    ALL_CAPABILITIES, CAP_BOOTSTRAP, DaemonKind, DaemonLifecycle, VERSION, client::Session,
};
use hack_vmm::{
    VmmError,
    config::{KernelSpec, VmConfig, VmmLauncher},
    krun::{KernelFormat, KrunApi, KrunCallRecord, MockKrunApi, default_live_resize_flags},
    memory_controller::HostMemoryPressure,
    power::{PowerControllerConfig, PowerState},
    supervisor::{BootstrapPlan, VmmSupervisor},
};
use std::{
    fs, io,
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

static NEXT_TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory located under `/tmp` (when available) so Unix socket
/// paths always fit comfortably inside macOS's 103-byte `sun_path` limit.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let base = if Path::new("/tmp").is_dir() {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let seq = NEXT_TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("{prefix}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&path).expect("create integration test tempdir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Tempdir-backed fake OS boundaries for hack-vm-agent
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct FakeMemState {
    total_kib: u64,
    available_kib: u64,
    free_kib: u64,
    buffers_kib: u64,
    cached_kib: u64,
    reclaimable_kib: u64,
}

struct FakeSystemOps {
    proc_root: PathBuf,
    mem: Mutex<FakeMemState>,
    sync_count: AtomicU64,
    sysctl_writes: Mutex<Vec<(String, String)>>,
    clock_history: Mutex<Vec<u64>>,
    shutdown_called: AtomicBool,
}

impl FakeSystemOps {
    fn new(root: &Path) -> Self {
        let proc_root = root.join("proc");
        fs::create_dir_all(proc_root.join("sys/vm")).expect("create fake /proc/sys/vm");
        fs::create_dir_all(proc_root.join("pressure")).expect("create fake /proc/pressure");
        fs::write(proc_root.join("sys/vm/drop_caches"), "0\n").expect("seed drop_caches");
        fs::write(proc_root.join("sys/vm/compact_memory"), "0\n").expect("seed compact_memory");
        fs::write(
            proc_root.join("pressure/memory"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .expect("seed psi memory");

        let initial_mem = FakeMemState {
            total_kib: 2_097_152,     // 2048 MiB
            available_kib: 1_048_576, // 1024 MiB
            free_kib: 262_144,        // 256 MiB
            buffers_kib: 65_536,      // 64 MiB
            cached_kib: 589_824,      // 576 MiB
            reclaimable_kib: 131_072, // 128 MiB
        };

        let ops = Self {
            proc_root,
            mem: Mutex::new(initial_mem),
            sync_count: AtomicU64::new(0),
            sysctl_writes: Mutex::new(Vec::new()),
            clock_history: Mutex::new(Vec::new()),
            shutdown_called: AtomicBool::new(false),
        };
        ops.flush_meminfo();
        ops
    }

    fn flush_meminfo(&self) {
        let state = self.mem.lock().unwrap().clone();
        let content = format!(
            "MemTotal:       {} kB\n\
             MemFree:        {} kB\n\
             MemAvailable:   {} kB\n\
             Buffers:        {} kB\n\
             Cached:         {} kB\n\
             SReclaimable:   {} kB\n",
            state.total_kib,
            state.free_kib,
            state.available_kib,
            state.buffers_kib,
            state.cached_kib,
            state.reclaimable_kib,
        );
        fs::write(self.proc_root.join("meminfo"), content).expect("write fake /proc/meminfo");
    }

    fn sync_count(&self) -> u64 {
        self.sync_count.load(Ordering::Acquire)
    }

    fn sysctl_writes(&self) -> Vec<(String, String)> {
        self.sysctl_writes.lock().unwrap().clone()
    }

    fn clock_history(&self) -> Vec<u64> {
        self.clock_history.lock().unwrap().clone()
    }

    fn shutdown_called(&self) -> bool {
        self.shutdown_called.load(Ordering::Acquire)
    }
}

impl SystemOps for FakeSystemOps {
    fn proc_root(&self) -> &Path {
        &self.proc_root
    }

    fn sync(&self) {
        self.sync_count.fetch_add(1, Ordering::AcqRel);
    }

    fn write_sysctl(&self, rel_path: &str, value: &str) -> io::Result<()> {
        let target = self.proc_root.join(rel_path);
        fs::write(&target, value.as_bytes())?;
        self.sysctl_writes
            .lock()
            .unwrap()
            .push((rel_path.to_owned(), value.to_owned()));

        if rel_path == "sys/vm/drop_caches" {
            let mut mem = self.mem.lock().unwrap();
            match value.trim() {
                "1" => {
                    let freed = mem.cached_kib.min(393_216); // reclaim 384 MiB page cache
                    mem.cached_kib -= freed;
                    mem.free_kib += freed;
                    mem.available_kib = (mem.available_kib + freed).min(mem.total_kib);
                }
                "3" => {
                    let freed_cache = mem.cached_kib.min(131_072);
                    let freed_slab = mem.reclaimable_kib.min(98_304);
                    let total_freed = freed_cache + freed_slab;
                    mem.cached_kib -= freed_cache;
                    mem.reclaimable_kib -= freed_slab;
                    mem.free_kib += total_freed;
                    mem.available_kib = (mem.available_kib + total_freed).min(mem.total_kib);
                }
                _ => {}
            }
            drop(mem);
            self.flush_meminfo();
        }
        Ok(())
    }

    fn set_realtime_clock(&self, host_unix_ns: u64) -> io::Result<u64> {
        self.clock_history.lock().unwrap().push(host_unix_ns);
        Ok(host_unix_ns)
    }

    fn on_shutdown(&self) {
        self.shutdown_called.store(true, Ordering::Release);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedMount {
    tag: String,
    guest_path: PathBuf,
    readonly: bool,
}

struct FakeBootstrapOps {
    etc_dir: PathBuf,
    owner_token_path: PathBuf,
    mounts: Mutex<Vec<RecordedMount>>,
    mtus: Mutex<Vec<u16>>,
    rosetta_paths: Mutex<Vec<PathBuf>>,
}

impl FakeBootstrapOps {
    fn new(root: &Path, owner_token: &str) -> Self {
        let etc_dir = root.join("etc");
        let storage_dir = root.join("storage");
        fs::create_dir_all(&etc_dir).expect("create fake /etc");
        fs::create_dir_all(&storage_dir).expect("create fake /storage");
        let owner_token_path = storage_dir.join(".hack-local-owner");
        fs::write(&owner_token_path, format!("{owner_token}\n")).expect("write owner token");

        Self {
            etc_dir,
            owner_token_path,
            mounts: Mutex::new(Vec::new()),
            mtus: Mutex::new(Vec::new()),
            rosetta_paths: Mutex::new(Vec::new()),
        }
    }

    fn mounts(&self) -> Vec<RecordedMount> {
        self.mounts.lock().unwrap().clone()
    }

    fn mtus(&self) -> Vec<u16> {
        self.mtus.lock().unwrap().clone()
    }

    fn rosetta_paths(&self) -> Vec<PathBuf> {
        self.rosetta_paths.lock().unwrap().clone()
    }

    fn resolv_conf_path(&self) -> PathBuf {
        self.etc_dir.join("resolv.conf")
    }
}

impl BootstrapOps for FakeBootstrapOps {
    fn mount_virtiofs(&self, tag: &str, guest_path: &Path, readonly: bool) -> io::Result<()> {
        fs::create_dir_all(guest_path)?;
        self.mounts.lock().unwrap().push(RecordedMount {
            tag: tag.to_owned(),
            guest_path: guest_path.to_path_buf(),
            readonly,
        });
        Ok(())
    }

    fn set_network_mtu(&self, mtu: u16) -> io::Result<()> {
        self.mtus.lock().unwrap().push(mtu);
        Ok(())
    }

    fn write_resolv_conf(&self, content: &str) -> io::Result<()> {
        atomic_write_file(&self.resolv_conf_path(), content.as_bytes(), 0o644)
    }

    fn register_rosetta(&self, binfmt_path: &Path) -> io::Result<()> {
        self.rosetta_paths
            .lock()
            .unwrap()
            .push(binfmt_path.to_path_buf());
        Ok(())
    }

    fn read_owner_token(&self) -> io::Result<String> {
        Ok(fs::read_to_string(&self.owner_token_path)?
            .trim()
            .to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedDaemonStart {
    kind: DaemonKind,
    socket_path: PathBuf,
    data_root: PathBuf,
    args: Vec<String>,
    pid: u32,
}

struct FakeDaemonState {
    exited: bool,
    term_signals: u32,
    kill_signals: u32,
}

struct FakeDaemonProcess {
    pid: u32,
    state: Arc<Mutex<FakeDaemonState>>,
}

impl DaemonProcess for FakeDaemonProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn try_wait(&mut self) -> io::Result<bool> {
        Ok(self.state.lock().unwrap().exited)
    }

    fn send_term(&mut self) -> io::Result<()> {
        let mut st = self.state.lock().unwrap();
        st.term_signals += 1;
        st.exited = true;
        Ok(())
    }

    fn send_kill(&mut self) -> io::Result<()> {
        let mut st = self.state.lock().unwrap();
        st.kill_signals += 1;
        st.exited = true;
        Ok(())
    }
}

struct FakeDaemonOps {
    next_pid: AtomicU32,
    started: Mutex<Vec<RecordedDaemonStart>>,
    processes: Mutex<Vec<Arc<Mutex<FakeDaemonState>>>>,
    sync_count: AtomicU64,
}

impl FakeDaemonOps {
    fn new() -> Self {
        Self {
            next_pid: AtomicU32::new(4100),
            started: Mutex::new(Vec::new()),
            processes: Mutex::new(Vec::new()),
            sync_count: AtomicU64::new(0),
        }
    }

    fn started(&self) -> Vec<RecordedDaemonStart> {
        self.started.lock().unwrap().clone()
    }

    fn total_term_signals(&self) -> u32 {
        self.processes
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.lock().unwrap().term_signals)
            .sum()
    }

    fn all_exited(&self) -> bool {
        self.processes
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.lock().unwrap().exited)
    }

    fn sync_count(&self) -> u64 {
        self.sync_count.load(Ordering::Acquire)
    }
}

impl DaemonOps for FakeDaemonOps {
    fn spawn_daemon(
        &self,
        kind: DaemonKind,
        socket_path: &Path,
        data_root: &Path,
        args: &[String],
    ) -> io::Result<Box<dyn DaemonProcess>> {
        fs::create_dir_all(data_root)?;
        let pid = self.next_pid.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new(Mutex::new(FakeDaemonState {
            exited: false,
            term_signals: 0,
            kill_signals: 0,
        }));
        self.started.lock().unwrap().push(RecordedDaemonStart {
            kind,
            socket_path: socket_path.to_path_buf(),
            data_root: data_root.to_path_buf(),
            args: args.to_vec(),
            pid,
        });
        self.processes.lock().unwrap().push(state.clone());
        Ok(Box::new(FakeDaemonProcess { pid, state }))
    }

    fn socket_ready(&self, socket_path: &Path) -> bool {
        fs::symlink_metadata(socket_path)
            .map(|m| m.file_type().is_socket())
            .unwrap_or(false)
    }

    fn sync(&self) {
        self.sync_count.fetch_add(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedSocketBridge {
    direction: &'static str,
    guest_path: PathBuf,
    vsock_port: u32,
    mode: u32,
}

struct FakeSocketBridge {
    _listener: UnixListener,
    stopped: Arc<AtomicBool>,
}

impl SocketBridge for FakeSocketBridge {
    fn stop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

struct FakeSocketOps {
    recorded: Mutex<Vec<RecordedSocketBridge>>,
    stop_flags: Mutex<Vec<Arc<AtomicBool>>>,
}

impl FakeSocketOps {
    fn new() -> Self {
        Self {
            recorded: Mutex::new(Vec::new()),
            stop_flags: Mutex::new(Vec::new()),
        }
    }

    fn recorded(&self) -> Vec<RecordedSocketBridge> {
        self.recorded.lock().unwrap().clone()
    }

    fn all_stopped(&self) -> bool {
        self.stop_flags
            .lock()
            .unwrap()
            .iter()
            .all(|flag| flag.load(Ordering::Acquire))
    }
}

impl SocketOps for FakeSocketOps {
    fn expose_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        let listener = atomic_bind_unix_listener(guest_path, mode)?;
        let stopped = Arc::new(AtomicBool::new(false));
        self.recorded.lock().unwrap().push(RecordedSocketBridge {
            direction: "expose",
            guest_path: guest_path.to_path_buf(),
            vsock_port,
            mode,
        });
        self.stop_flags.lock().unwrap().push(stopped.clone());
        Ok(Box::new(FakeSocketBridge {
            _listener: listener,
            stopped,
        }))
    }

    fn mount_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        let listener = atomic_bind_unix_listener(guest_path, mode)?;
        let stopped = Arc::new(AtomicBool::new(false));
        self.recorded.lock().unwrap().push(RecordedSocketBridge {
            direction: "mount",
            guest_path: guest_path.to_path_buf(),
            vsock_port,
            mode,
        });
        self.stop_flags.lock().unwrap().push(stopped.clone());
        Ok(Box::new(FakeSocketBridge {
            _listener: listener,
            stopped,
        }))
    }
}

struct TestAgentHarness {
    _temp: TempDir,
    root: PathBuf,
    system: Arc<FakeSystemOps>,
    bootstrap: Arc<FakeBootstrapOps>,
    daemons: Arc<FakeDaemonOps>,
    sockets: Arc<FakeSocketOps>,
    agent: Arc<Agent>,
    client: UnixStream,
    server_thread: Option<thread::JoinHandle<()>>,
}

const TEST_BOOT_ID: &str = "11111111-2222-4333-8444-555555555555";
const TEST_INCARNATION_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

impl TestAgentHarness {
    fn start(owner_token: &str) -> Self {
        let temp = TempDir::new("hvmm-e2e");
        let root = temp.path().to_path_buf();
        let system = Arc::new(FakeSystemOps::new(&root));
        let bootstrap = Arc::new(FakeBootstrapOps::new(&root, owner_token));
        let daemons = Arc::new(FakeDaemonOps::new());
        let sockets = Arc::new(FakeSocketOps::new());

        let agent = Arc::new(
            Agent::new(
                TEST_BOOT_ID.to_owned(),
                TEST_INCARNATION_ID.to_owned(),
                "6.12.0-hack-e2e".to_owned(),
                system.clone(),
            )
            .with_bootstrap(bootstrap.clone())
            .with_daemons(daemons.clone())
            .with_sockets(sockets.clone()),
        );

        let (client, server) = UnixStream::pair().expect("create UnixStream::pair");
        let server_agent = agent.clone();
        let server_thread = thread::Builder::new()
            .name("hack-vm-agent-e2e".to_owned())
            .spawn(move || {
                serve_connection(server, &server_agent);
            })
            .expect("spawn hack-vm-agent server thread");

        Self {
            _temp: temp,
            root,
            system,
            bootstrap,
            daemons,
            sockets,
            agent,
            client,
            server_thread: Some(server_thread),
        }
    }

    fn join_server(&mut self) {
        if let Some(handle) = self.server_thread.take() {
            handle
                .join()
                .expect("hack-vm-agent server thread should exit cleanly without panic");
        }
    }
}

impl Drop for TestAgentHarness {
    fn drop(&mut self) {
        let _ = self.client.shutdown(std::net::Shutdown::Both);
        if let Some(handle) = self.server_thread.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// End-to-end integration tests
// ---------------------------------------------------------------------------

#[test]
fn end_to_end_vmm_supervisor_full_v2_lifecycle() {
    let mut harness = TestAgentHarness::start("owner-token-e2e-v51");
    let workspace_mount = harness.root.join("mnt/work");
    let engine_mount = harness.root.join("mnt/eng");
    let containerd_sock = harness.root.join("r/c.sock");
    let host_proxy_sock = harness.root.join("r/p.sock");
    let containerd_data = harness.root.join("d/cd");
    let control_socket = harness.root.join("ctl.sock");
    let snapshot_dir = harness.root.join("snap");

    // -----------------------------------------------------------------------
    // Step 1: VmmLauncher::configure with MockKrunApi (control_socket +
    //         live_resize + snapshot_dir + get_guest_ram_mib pre/post boot)
    // -----------------------------------------------------------------------
    let vm_config = VmConfig::builder()
        .initial_vcpus(2)
        .max_vcpus(4)
        .initial_memory_mib(2048)
        .max_memory_mib(6144)
        .kernel(KernelSpec {
            path: PathBuf::from("/opt/hack/vmlinuz"),
            format: KernelFormat::ImageGz,
            initramfs: Some(PathBuf::from("/opt/hack/initramfs.cpio.gz")),
            cmdline: None,
        })
        .add_share("workspace", &workspace_mount)
        .control_socket(&control_socket)
        .live_resize(true)
        .snapshot_dir(&snapshot_dir)
        .build()
        .expect("build valid VmConfig");

    let mock_krun = MockKrunApi::new();
    let ctx_id = VmmLauncher::new()
        .configure(&mock_krun, &vm_config)
        .expect("configure mock libkrun context");

    assert_eq!(ctx_id, 1);
    assert!(
        mock_krun.calls().contains(&KrunCallRecord::SetLiveResize {
            ctx_id,
            enabled: true,
            flags: default_live_resize_flags(),
        }),
        "expected krun_set_live_resize to be recorded"
    );
    assert!(
        mock_krun
            .calls()
            .contains(&KrunCallRecord::SetControlSocket {
                ctx_id,
                socket_path: control_socket.clone(),
            }),
        "expected krun_set_control_socket to be recorded"
    );
    assert!(
        mock_krun.calls().contains(&KrunCallRecord::SetSnapshot {
            ctx_id,
            snapshot_dir: snapshot_dir.clone(),
        }),
        "expected krun_set_snapshot to be recorded"
    );
    // Before krun_start_enter, guest RAM regions are not yet mapped (-ENOENT -> None).
    assert_eq!(mock_krun.get_guest_ram_mib(ctx_id).unwrap(), None);
    mock_krun.krun_start_enter(ctx_id).unwrap();
    // After krun_start_enter, live guest RAM matches initial_memory_mib.
    assert_eq!(mock_krun.get_guest_ram_mib(ctx_id).unwrap(), Some(2048));

    // -----------------------------------------------------------------------
    // Step 2: Negotiate hack-vm-protocol v2 Session over UnixStream::pair()
    // -----------------------------------------------------------------------
    let mut session = Session::ready(&harness.client, Duration::from_secs(5))
        .expect("v2 Hello/Welcome handshake");

    assert_eq!(session.version, 2);
    assert_eq!(session.capabilities, ALL_CAPABILITIES);
    assert_eq!(session.boot, TEST_BOOT_ID);
    assert_eq!(session.incarnation, TEST_INCARNATION_ID);

    // -----------------------------------------------------------------------
    // Steps 3, 4, 5: VmmSupervisor::boot_and_bootstrap
    //   - CAP_BOOTSTRAP: VerifyOwner, ConfigureMount (share + readonly EROFS),
    //                    ConfigureNetwork, EnableRosetta
    //   - CAP_SOCKETS: ExposeUnixSocket + MountUnixSocket verified at 0o600
    //   - CAP_DAEMON: DaemonStart(Containerd) + DaemonStatus -> Running
    // -----------------------------------------------------------------------
    let mut supervisor =
        VmmSupervisor::from_vm_config(&vm_config, PowerControllerConfig::default());

    let plan = BootstrapPlan::new()
        .with_owner_token("owner-token-e2e-v51")
        .add_mount("workspace", workspace_mount.to_string_lossy(), false)
        .add_mount("engine-erofs", engine_mount.to_string_lossy(), true)
        .with_network(
            1500,
            vec!["1.1.1.1".to_owned(), "8.8.8.8".to_owned()],
            vec!["hack.internal".to_owned()],
        )
        .with_rosetta("/mnt/rosetta/rosetta")
        .expose_socket(containerd_sock.to_string_lossy(), 5001, 0o600)
        .mount_socket(host_proxy_sock.to_string_lossy(), 5002, 0o600)
        .with_daemon(
            DaemonKind::Containerd,
            containerd_sock.to_string_lossy(),
            containerd_data.to_string_lossy(),
            vec!["--log-level=info".to_owned()],
        );

    let report = supervisor
        .boot_and_bootstrap(&mut session, &plan)
        .expect("boot_and_bootstrap across all v2 capabilities");

    assert!(supervisor.is_bootstrapped());
    assert_eq!(report.protocol_version, 2);
    assert_eq!(report.negotiated_capabilities, ALL_CAPABILITIES);
    assert!(report.owner_detail.is_some());
    assert_eq!(report.mount_details.len(), 2);
    assert_eq!(report.mount_details[0].0, "workspace");
    assert_eq!(report.mount_details[1].0, "engine-erofs");

    // Verify CAP_BOOTSTRAP side effects on fake OS boundaries.
    let recorded_mounts = harness.bootstrap.mounts();
    assert_eq!(
        recorded_mounts,
        vec![
            RecordedMount {
                tag: "workspace".to_owned(),
                guest_path: workspace_mount.clone(),
                readonly: false,
            },
            RecordedMount {
                tag: "engine-erofs".to_owned(),
                guest_path: engine_mount.clone(),
                readonly: true,
            },
        ]
    );
    assert_eq!(harness.bootstrap.mtus(), vec![1500]);
    let resolv = fs::read_to_string(harness.bootstrap.resolv_conf_path())
        .expect("read published resolv.conf");
    assert!(resolv.contains("search hack.internal\n"));
    assert!(resolv.contains("nameserver 1.1.1.1\n"));
    assert!(resolv.contains("nameserver 8.8.8.8\n"));
    assert_eq!(
        harness.bootstrap.rosetta_paths(),
        vec![PathBuf::from("/mnt/rosetta/rosetta")]
    );

    // Verify CAP_SOCKETS side effects and on-disk 0o600 mode (no world bits).
    assert_eq!(report.sockets_ready.len(), 2);
    for (ready, sock_path) in report
        .sockets_ready
        .iter()
        .zip([&containerd_sock, &host_proxy_sock])
    {
        assert_eq!(ready.mode, 0o600);
        let meta = fs::symlink_metadata(sock_path).expect("stat bridged Unix socket");
        assert!(meta.file_type().is_socket(), "expected Unix socket inode");
        assert_eq!(meta.mode() & 0o777, 0o600, "socket must be 0o600 on disk");
    }
    assert_eq!(harness.sockets.recorded().len(), 2);

    // Verify CAP_DAEMON side effects and Running lifecycle state.
    let start_state = report.daemon_start_state.expect("daemon_start_state");
    let status_state = report.daemon_status_state.expect("daemon_status_state");
    assert!(start_state.pid >= 4100);
    assert_eq!(status_state.pid, start_state.pid);
    assert_eq!(status_state.state, DaemonLifecycle::Running);
    assert_eq!(harness.daemons.started().len(), 1);
    assert_eq!(harness.daemons.started()[0].kind, DaemonKind::Containerd);

    // -----------------------------------------------------------------------
    // Step 6: CAP_MEMORY — active workload -> down -> 14s still hot ->
    //         16s triggers drop_caches=1 & compact=true -> Warn host pressure
    //         escalates to drop_caches=3 & sync_first=true
    // -----------------------------------------------------------------------
    let active_tick = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 1, 1_000)
        .expect("active memory tick");
    assert!(active_tick.reclaim_executed.is_none());
    assert!(harness.system.sysctl_writes().is_empty());

    // Workload stops at t=10_000 -> starts 15s quiet grace.
    let idle_start = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 0, 10_000)
        .expect("idle start tick");
    assert!(idle_start.reclaim_executed.is_none());

    // At t=24_000 (+14s): still inside 15s quiet grace -> hot page cache untouched.
    let grace_tick = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 0, 24_000)
        .expect("14s quiet-grace tick");
    assert!(grace_tick.reclaim_executed.is_none());
    assert!(harness.system.sysctl_writes().is_empty());

    // At t=26_000 (+16s): quiet grace expired -> page-cache reclaim (drop_caches=1, compact=true).
    let quiet_reclaim_tick = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 0, 26_000)
        .expect("16s post-grace reclaim tick");
    let reclaim1 = quiet_reclaim_tick
        .reclaim_executed
        .expect("expected drop_caches=1 reclaim after 15s quiet grace");
    assert!(!reclaim1.sync_first);
    assert_eq!(reclaim1.drop_caches, 1);
    assert!(reclaim1.compact);
    assert!(reclaim1.reclaimed_kib > 0);
    assert!(quiet_reclaim_tick.balloon_target_mib.is_some());

    // At t=27_000 under Warn host pressure: escalates immediately to drop_caches=3 + sync_first.
    let warn_tick = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Warn, 0, 27_000)
        .expect("warn pressure escalation tick");
    let reclaim3 = warn_tick
        .reclaim_executed
        .expect("expected drop_caches=3 escalation under Warn pressure");
    assert!(reclaim3.sync_first);
    assert_eq!(reclaim3.drop_caches, 3);
    assert!(reclaim3.compact);
    assert!(reclaim3.reclaimed_kib > 0);

    let writes = harness.system.sysctl_writes();
    assert!(writes.contains(&("sys/vm/drop_caches".to_owned(), "1\n".to_owned())));
    assert!(writes.contains(&("sys/vm/compact_memory".to_owned(), "1\n".to_owned())));
    assert!(writes.contains(&("sys/vm/drop_caches".to_owned(), "3\n".to_owned())));
    assert!(harness.system.sync_count() >= 1);

    // -----------------------------------------------------------------------
    // Step 7: CAP_FS_NOTIFY — invalidate real + deleted paths under mounted tag
    // -----------------------------------------------------------------------
    fs::create_dir_all(workspace_mount.join("src")).expect("create workspace/src");
    fs::write(workspace_mount.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    fs::write(
        workspace_mount.join("Cargo.toml"),
        "[package]\nname = \"app\"\n",
    )
    .expect("write Cargo.toml");

    let invalidated = supervisor
        .notify_host_paths(
            &mut session,
            "workspace",
            &[
                "src/main.rs".to_owned(),
                "Cargo.toml".to_owned(),
                "src/deleted.rs".to_owned(),
            ],
        )
        .expect("invalidate guest paths");
    assert_eq!(invalidated, 3);

    // -----------------------------------------------------------------------
    // Step 8: CAP_POWER — idle 60s -> Frozen -> wake_on_activity -> SyncClock
    // -----------------------------------------------------------------------
    assert_eq!(
        supervisor.tick_power(&mut session, 1, 100_000).unwrap(),
        PowerState::Running
    );
    assert_eq!(
        supervisor.tick_power(&mut session, 0, 101_000).unwrap(),
        PowerState::Running
    );
    // 59.999s idle: still running.
    assert_eq!(
        supervisor.tick_power(&mut session, 0, 160_999).unwrap(),
        PowerState::Running
    );
    assert!(!supervisor.is_vcpus_frozen());

    let syncs_before_freeze = harness.system.sync_count();
    // 60.000s idle: flushes dirty buffers, freezes vCPUs -> Frozen.
    assert_eq!(
        supervisor.tick_power(&mut session, 0, 161_000).unwrap(),
        PowerState::Frozen
    );
    assert!(supervisor.is_vcpus_frozen());
    assert_eq!(supervisor.freeze_count(), 1);
    assert!(
        harness.system.sync_count() > syncs_before_freeze,
        "quiesce before freeze must flush guest buffers via sync"
    );

    // Incoming activity wakes VM, thaws vCPUs, and synchronizes guest wall clock.
    let target_host_ns = 1_750_000_000_123_456_789_u64;
    let synced_ns = supervisor
        .wake_on_activity(&mut session, target_host_ns, 165_000)
        .expect("wake_on_activity thaw + SyncClock");
    assert_eq!(synced_ns, target_host_ns);
    assert_eq!(supervisor.power_state(), PowerState::Running);
    assert!(!supervisor.is_vcpus_frozen());
    assert_eq!(supervisor.thaw_count(), 1);
    assert_eq!(supervisor.last_activity_ms(), Some(165_000));
    assert_eq!(supervisor.last_synced_guest_unix_ns(), Some(target_host_ns));
    assert_eq!(harness.system.clock_history(), vec![target_host_ns]);

    // -----------------------------------------------------------------------
    // Step 9: graceful_shutdown — daemon_quiesce -> Shutdown(sync_first: true)
    //         -> agent thread exits cleanly
    // -----------------------------------------------------------------------
    supervisor
        .graceful_shutdown(&mut session, DaemonKind::Containerd, 5_000)
        .expect("graceful_shutdown");

    assert!(!supervisor.is_bootstrapped());
    let quiesce_state = supervisor
        .last_quiesce_state()
        .expect("recorded daemon quiesce state");
    assert_eq!(quiesce_state.state, DaemonLifecycle::Stopped);

    // Server thread must exit cleanly after sending ShuttingDown and running trigger_shutdown().
    harness.join_server();

    assert!(harness.agent.is_shutting_down());
    assert!(harness.system.shutdown_called());
    assert!(harness.daemons.total_term_signals() >= 1);
    assert!(harness.daemons.all_exited());
    assert!(harness.daemons.sync_count() >= 1);
    assert!(harness.sockets.all_stopped());
}

#[test]
fn boot_and_bootstrap_rejects_session_missing_required_capabilities() {
    let harness = TestAgentHarness::start("owner-token-subset");
    // Offer only CAP_BOOTSTRAP during Hello; plan requires ALL_CAPABILITIES by default.
    let mut session = Session::offer(
        &harness.client,
        Duration::from_secs(5),
        (1, VERSION),
        CAP_BOOTSTRAP,
    )
    .expect("subset capability handshake");

    let mut supervisor = VmmSupervisor::default();
    let plan = BootstrapPlan::new().with_owner_token("owner-token-subset");
    let err = supervisor
        .boot_and_bootstrap(&mut session, &plan)
        .expect_err("must reject session missing required v2 capabilities");

    assert!(matches!(
        err,
        VmmError::MissingCapability {
            required: ALL_CAPABILITIES,
            negotiated: CAP_BOOTSTRAP,
        }
    ));
    assert!(!supervisor.is_bootstrapped());
}

#[test]
fn boot_and_bootstrap_fails_closed_on_owner_token_mismatch() {
    let harness = TestAgentHarness::start("expected-owner-token");
    let mut session =
        Session::ready(&harness.client, Duration::from_secs(5)).expect("v2 handshake");

    let mount_path = harness.root.join("mnt/should-not-mount");
    let mut supervisor = VmmSupervisor::default();
    let plan = BootstrapPlan::new()
        .with_owner_token("wrong-owner-token")
        .add_mount("workspace", mount_path.to_string_lossy(), false);

    let err = supervisor
        .boot_and_bootstrap(&mut session, &plan)
        .expect_err("wrong owner token must fail closed");

    assert!(matches!(
        err,
        VmmError::Protocol {
            context: "verifying guest owner token",
            ..
        }
    ));
    assert!(!supervisor.is_bootstrapped());
    assert!(
        harness.bootstrap.mounts().is_empty(),
        "mounts must not execute after owner verification fails"
    );
}

#[test]
fn warm_restart_before_quiet_grace_preserves_hot_page_cache_over_live_agent() {
    let harness = TestAgentHarness::start("owner-token-warm");
    let mut session =
        Session::ready(&harness.client, Duration::from_secs(5)).expect("v2 handshake");

    let mut supervisor = VmmSupervisor::default();

    // Idle starts at t=10_000, warm restart arrives at t=22_000 (+12s < 15s grace).
    let t1 = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 0, 10_000)
        .unwrap();
    assert!(t1.reclaim_executed.is_none());

    let t2 = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 1, 22_000)
        .unwrap();
    assert!(t2.reclaim_executed.is_none());

    // Even at t=30_000, active workload keeps hot page cache untouched.
    let t3 = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 1, 30_000)
        .unwrap();
    assert!(t3.reclaim_executed.is_none());
    assert!(harness.system.sysctl_writes().is_empty());
}

#[test]
fn supervisor_dispatches_live_control_socket_on_scale_up_reclaim_freeze_and_thaw() {
    use hack_vmm::control_client::{ControlCallRecord, MockControlClient};

    let harness = TestAgentHarness::start("owner-token-control");
    let mut session =
        Session::ready(&harness.client, Duration::from_secs(5)).expect("v2 handshake");

    let vm_cfg = VmConfig::builder()
        .initial_vcpus(2)
        .max_vcpus(4)
        .initial_memory_mib(2048)
        .max_memory_mib(6144)
        .build()
        .unwrap();
    let power_cfg = PowerControllerConfig {
        idle_freeze_delay_ms: 10_000,
        quiesce_timeout_ms: 2_000,
    };
    let mut supervisor = VmmSupervisor::from_vm_config(&vm_cfg, power_cfg);
    let control = MockControlClient::new(2048, 2);

    // 1. Force guest low available memory while a workload is active -> scale up RAM + vCPUs.
    {
        let mut mem = harness.system.mem.lock().unwrap();
        mem.available_kib = 128 * 1024; // 128 MiB < 256 MiB low-available watermark
    }
    harness.system.flush_meminfo();

    let scale_up = supervisor
        .tick_memory_with_control(
            &mut session,
            Some(&control),
            HostMemoryPressure::Normal,
            1,
            1_000,
        )
        .expect("scale-up tick");
    assert_eq!(scale_up.active_memory_mib, 2560);
    assert_eq!(scale_up.online_vcpus, 4);
    assert_eq!(
        scale_up
            .control_memory_reply
            .as_ref()
            .and_then(|r| r.memory_mib),
        Some(2560)
    );
    assert_eq!(
        scale_up.control_vcpu_reply.as_ref().and_then(|r| r.vcpus),
        Some(4)
    );
    assert_eq!(control.current_memory_mib(), 2560);
    assert_eq!(control.current_vcpus(), 4);

    // 2. Restore plenty of available memory + idle past quiet grace -> reclaim + shrink RAM + vCPUs.
    {
        let mut mem = harness.system.mem.lock().unwrap();
        mem.available_kib = 1_536 * 1024;
        mem.cached_kib = 512 * 1024;
    }
    harness.system.flush_meminfo();

    let _grace_start = supervisor
        .tick_memory_with_control(
            &mut session,
            Some(&control),
            HostMemoryPressure::Normal,
            0,
            2_000,
        )
        .expect("grace start tick");
    let reclaim = supervisor
        .tick_memory_with_control(
            &mut session,
            Some(&control),
            HostMemoryPressure::Normal,
            0,
            17_000,
        )
        .expect("post-grace reclaim tick");
    assert!(reclaim.reclaim_executed.is_some());
    assert!(reclaim.active_memory_mib < 2560);
    assert_eq!(reclaim.online_vcpus, 2);
    assert_eq!(
        control.current_memory_mib(),
        u64::from(reclaim.active_memory_mib)
    );
    assert_eq!(control.current_vcpus(), 2);

    // 3. Idle freeze dispatches control-socket pause().
    assert_eq!(
        supervisor
            .tick_power_with_control(&mut session, Some(&control), 0, 20_000)
            .unwrap(),
        PowerState::Running
    );
    assert!(!control.is_paused());
    assert_eq!(
        supervisor
            .tick_power_with_control(&mut session, Some(&control), 0, 30_000)
            .unwrap(),
        PowerState::Frozen
    );
    assert!(control.is_paused());
    assert!(supervisor.is_vcpus_frozen());

    // 4. Wake on activity dispatches control-socket resume() + CAP_POWER SyncClock.
    let wake_ns = 1_765_000_001_000_000_000u64;
    let synced = supervisor
        .wake_on_activity_with_control(&mut session, Some(&control), wake_ns, 35_000)
        .unwrap();
    assert_eq!(synced, wake_ns);
    assert!(!control.is_paused());
    assert_eq!(supervisor.power_state(), PowerState::Running);

    // 5. Snapshot flushes guest buffers and calls control.snapshot(dir).
    let snap_dir = harness.root.join("snap-live");
    let snap_reply = supervisor
        .snapshot_vm(&mut session, Some(&control), &snap_dir)
        .expect("snapshot_vm");
    assert!(snap_reply.ok);
    assert_eq!(control.snapshots(), vec![snap_dir.clone()]);

    let calls = control.calls();
    assert!(calls.contains(&ControlCallRecord::ResizeMemoryMib { target_mib: 2560 }));
    assert!(calls.contains(&ControlCallRecord::ResizeVcpus { target_vcpus: 4 }));
    assert!(calls.contains(&ControlCallRecord::ResizeVcpus { target_vcpus: 2 }));
    assert!(calls.contains(&ControlCallRecord::Pause));
    assert!(calls.contains(&ControlCallRecord::Resume));
    assert!(calls.contains(&ControlCallRecord::Snapshot { dir: snap_dir }));
}

#[test]
fn supervisor_dispatches_over_real_unix_control_socket_listener() {
    use hack_vmm::control_client::{ControlCommand, ControlReply, ControlSocketClient};
    use std::io::{BufRead, BufReader, Write};

    let harness = TestAgentHarness::start("owner-token-real-ctl");
    let mut session =
        Session::ready(&harness.client, Duration::from_secs(5)).expect("v2 handshake");

    let ctl_path = harness.root.join("live-ctl.sock");
    let listener = UnixListener::bind(&ctl_path).expect("bind live control socket");
    let observed = Arc::new(Mutex::new(Vec::<ControlCommand>::new()));
    let srv_observed = Arc::clone(&observed);

    // Expect 4 live control commands: ResizeMemory, ResizeVcpus, Pause, Resume.
    let ctl_server = thread::spawn(move || {
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().expect("accept control connection");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).expect("read control json");
            let cmd: ControlCommand = serde_json::from_str(&line).expect("parse control json");
            srv_observed.lock().unwrap().push(cmd.clone());

            let reply = match cmd {
                ControlCommand::ResizeMemory { target_mib } => {
                    ControlReply::ok("resized").with_memory_mib(u64::from(target_mib))
                }
                ControlCommand::ResizeVcpus { target_vcpus } => {
                    ControlReply::ok("resized").with_vcpus(target_vcpus)
                }
                ControlCommand::Pause => ControlReply::ok("paused"),
                ControlCommand::Resume => ControlReply::ok("resumed"),
                _ => ControlReply::ok("ok"),
            };
            let mut bytes = serde_json::to_vec(&reply).unwrap();
            bytes.push(b'\n');
            stream.write_all(&bytes).expect("write control reply");
        }
    });

    let client = Arc::new(
        ControlSocketClient::new(&ctl_path)
            .expect("valid control socket path")
            .with_timeout(Duration::from_secs(2))
            .unwrap(),
    );

    let vm_cfg = VmConfig::builder()
        .initial_vcpus(2)
        .max_vcpus(4)
        .initial_memory_mib(2048)
        .max_memory_mib(6144)
        .build()
        .unwrap();
    let power_cfg = PowerControllerConfig {
        idle_freeze_delay_ms: 5_000,
        quiesce_timeout_ms: 1_000,
    };
    let mut supervisor =
        VmmSupervisor::from_vm_config(&vm_cfg, power_cfg).with_control_transport(client);
    assert!(supervisor.has_control_transport());

    // Trigger scale-up (ResizeMemory + ResizeVcpus) via attached control transport.
    {
        let mut mem = harness.system.mem.lock().unwrap();
        mem.available_kib = 64 * 1024;
    }
    harness.system.flush_meminfo();
    let up = supervisor
        .tick_memory(&mut session, HostMemoryPressure::Normal, 1, 1_000)
        .expect("live unix scale-up");
    assert_eq!(up.active_memory_mib, 2560);
    assert_eq!(up.online_vcpus, 4);

    // Trigger idle freeze (Pause) and activity wake (Resume).
    supervisor
        .tick_power(&mut session, 0, 10_000)
        .expect("idle start");
    assert_eq!(
        supervisor
            .tick_power(&mut session, 0, 15_000)
            .expect("idle freeze"),
        PowerState::Frozen
    );
    let wake_ns = 1_765_000_002_000_000_000u64;
    assert_eq!(
        supervisor
            .wake_on_activity(&mut session, wake_ns, 16_000)
            .expect("wake"),
        wake_ns
    );

    ctl_server.join().expect("control server finished");
    assert_eq!(
        *observed.lock().unwrap(),
        vec![
            ControlCommand::ResizeMemory { target_mib: 2560 },
            ControlCommand::ResizeVcpus { target_vcpus: 4 },
            ControlCommand::Pause,
            ControlCommand::Resume,
        ]
    );
}
