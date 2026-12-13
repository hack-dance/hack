//! End-to-end Unix-socket integration tests for v2 `CAP_MEMORY` and `CAP_POWER`
//! capabilities using mock procfs/sysfs fixtures and injectable clock/sync hooks.
use hack_vm_agent::{AGENT_CAPABILITIES, Agent, serve_listener, system::SystemOps};
use hack_vm_protocol::{
    CAP_MEMORY, CAP_POWER, Error, Request, Response,
    client::{GuestClient, MemoryReclaimed, MemoryStats, Session},
    read_frame, write_frame,
};
use std::{
    fs,
    io::{self, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

const BOOT_UUID: &str = "12345678-0000-4000-a000-000000000001";
const INCARNATION_UUID: &str = "12345678-0000-4000-a000-000000000002";

const INITIAL_MEMINFO: &str = "\
MemTotal:       16384000 kB
MemFree:         4096000 kB
MemAvailable:   10240000 kB
Buffers:          512000 kB
Cached:          5120000 kB
SReclaimable:     384000 kB
";

const AFTER_RECLAIM_MEMINFO: &str = "\
MemTotal:       16384000 kB
MemFree:         7168000 kB
MemAvailable:   13312000 kB
Buffers:          128000 kB
Cached:          2048000 kB
SReclaimable:     128000 kB
";

const INITIAL_PSI: &str = "\
some avg10=4.25 avg60=1.50 avg300=0.75 total=42000
full avg10=0.10 avg60=0.05 avg300=0.01 total=1000
";

struct MockSystem {
    dir: PathBuf,
    proc_root: PathBuf,
    events: Mutex<Vec<String>>,
    sync_calls: AtomicUsize,
    clock_ns: AtomicU64,
    clock_err: Mutex<Option<io::ErrorKind>>,
    reclaim_meminfo: Mutex<Option<String>>,
    shutdown_called: AtomicBool,
}

static NEXT_DIR_ID: AtomicUsize = AtomicUsize::new(0);

impl MockSystem {
    fn new(label: &str) -> Arc<Self> {
        let seq = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("hva-{label}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let proc_root = dir.join("proc");
        fs::create_dir_all(proc_root.join("pressure")).unwrap();
        fs::create_dir_all(proc_root.join("sys/vm")).unwrap();
        fs::create_dir_all(proc_root.join("sys/kernel/random")).unwrap();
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
        fs::write(proc_root.join("meminfo"), INITIAL_MEMINFO).unwrap();
        fs::write(proc_root.join("pressure/memory"), INITIAL_PSI).unwrap();
        fs::write(proc_root.join("sys/vm/drop_caches"), "").unwrap();
        fs::write(proc_root.join("sys/vm/compact_memory"), "").unwrap();
        Arc::new(Self {
            dir,
            proc_root,
            events: Mutex::new(Vec::new()),
            sync_calls: AtomicUsize::new(0),
            clock_ns: AtomicU64::new(0),
            clock_err: Mutex::new(None),
            reclaim_meminfo: Mutex::new(Some(AFTER_RECLAIM_MEMINFO.to_owned())),
            shutdown_called: AtomicBool::new(false),
        })
    }

    fn socket_path(&self) -> PathBuf {
        self.dir.join("a.sock")
    }
}

impl Drop for MockSystem {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl SystemOps for MockSystem {
    fn proc_root(&self) -> &Path {
        &self.proc_root
    }

    fn sync(&self) {
        self.sync_calls.fetch_add(1, Ordering::SeqCst);
        self.events.lock().unwrap().push("sync".into());
    }

    fn write_sysctl(&self, rel_path: &str, value: &str) -> io::Result<()> {
        let path = self.proc_root.join(rel_path);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)?;
        file.write_all(value.as_bytes())?;
        self.events
            .lock()
            .unwrap()
            .push(format!("{rel_path}={}", value.trim()));
        if rel_path == "sys/vm/drop_caches"
            && let Some(updated) = self.reclaim_meminfo.lock().unwrap().take()
        {
            fs::write(self.proc_root.join("meminfo"), updated)?;
        }
        Ok(())
    }

    fn set_realtime_clock(&self, host_unix_ns: u64) -> io::Result<u64> {
        if let Some(kind) = *self.clock_err.lock().unwrap() {
            return Err(io::Error::from(kind));
        }
        self.clock_ns.store(host_unix_ns, Ordering::SeqCst);
        self.events
            .lock()
            .unwrap()
            .push(format!("clock={host_unix_ns}"));
        Ok(host_unix_ns.saturating_add(42))
    }

    fn on_shutdown(&self) {
        self.shutdown_called.store(true, Ordering::SeqCst);
        self.events.lock().unwrap().push("shutdown".into());
    }
}

fn spawn_agent(
    system: Arc<MockSystem>,
) -> (PathBuf, Arc<Agent>, thread::JoinHandle<io::Result<()>>) {
    let sock = system.socket_path();
    let listener = UnixListener::bind(&sock).unwrap();
    let agent = Arc::new(Agent::from_proc(system).unwrap());
    let server_agent = agent.clone();
    let handle = thread::spawn(move || serve_listener(listener, server_agent));
    (sock, agent, handle)
}

#[test]
fn v2_end_to_end_memory_reclaim_sync_clock_and_graceful_shutdown() {
    let system = MockSystem::new("e2e");
    let (sock, agent, server) = spawn_agent(system.clone());

    let stream = UnixStream::connect(&sock).unwrap();
    let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
    assert_eq!(session.version, 2);
    assert_eq!(session.capabilities, AGENT_CAPABILITIES);
    assert_eq!(session.boot, BOOT_UUID);
    assert_eq!(session.incarnation, INCARNATION_UUID);
    assert!(session.has_capability(CAP_MEMORY));
    assert!(session.has_capability(CAP_POWER));

    // 1. Native zero-fork MemoryStats from mock /proc/meminfo + /proc/pressure/memory.
    let stats = session.memory_stats().unwrap();
    assert_eq!(
        stats,
        MemoryStats {
            total_kib: 16_384_000,
            available_kib: 10_240_000,
            free_kib: 4_096_000,
            buffers_kib: 512_000,
            cached_kib: 5_120_000,
            reclaimable_kib: 384_000,
            psi_some_avg10_x100: 425,
            psi_full_avg10_x100: 10,
        }
    );

    // 2. Native zero-fork MemoryReclaim writes sysctls, syncs first, and reports reclaimed delta.
    let reclaimed = session.memory_reclaim(true, 3, true).unwrap();
    assert_eq!(
        reclaimed,
        MemoryReclaimed {
            reclaimed_kib: 3_072_000,
            available_after_kib: 13_312_000,
        }
    );
    assert_eq!(
        fs::read_to_string(system.proc_root.join("sys/vm/drop_caches")).unwrap(),
        "3\n"
    );
    assert_eq!(
        fs::read_to_string(system.proc_root.join("sys/vm/compact_memory")).unwrap(),
        "1\n"
    );

    // 3. Post-Thaw SyncClock sets CLOCK_REALTIME via injectable hook.
    let host_ns = 1_765_432_109_876_543_210u64;
    let guest_ns = session.sync_clock(host_ns).unwrap();
    assert_eq!(guest_ns, host_ns + 42);
    assert_eq!(system.clock_ns.load(Ordering::SeqCst), host_ns);

    // 4. Clean Shutdown syncs, replies ShuttingDown, triggers hook, and exits listener loop.
    session.shutdown(true).unwrap();
    drop(stream);

    server.join().unwrap().unwrap();
    assert!(agent.is_shutting_down());
    assert!(system.shutdown_called.load(Ordering::SeqCst));
    assert_eq!(system.sync_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        *system.events.lock().unwrap(),
        vec![
            "sync",
            "sys/vm/drop_caches=3",
            "sys/vm/compact_memory=1",
            "clock=1765432109876543210",
            "sync",
            "shutdown",
        ]
    );
}

#[test]
fn v1_and_unnegotiated_clients_cannot_invoke_v2_rpcs() {
    let system = MockSystem::new("gating");
    let (sock, agent, server) = spawn_agent(system.clone());

    // 1. v1 client negotiates version 1, capabilities 0, and client refuses v2 RPCs locally.
    {
        let stream = UnixStream::connect(&sock).unwrap();
        let mut session = Session::offer(&stream, Duration::from_secs(2), (1, 1), 0).unwrap();
        assert_eq!(session.version, 1);
        assert_eq!(session.capabilities, 0);
        assert_eq!(session.memory_stats(), Err(Error::Invalid));
        assert_eq!(session.shutdown(false), Err(Error::Invalid));
        assert_eq!(
            session.execute(&Request::List {}),
            Ok(Response::Handles { handles: vec![] })
        );
    }

    // 2. Raw v1 peer sending v2 opcodes anyway is refused by the server with Response::Invalid.
    {
        let mut raw = UnixStream::connect(&sock).unwrap();
        write_frame(
            &mut raw,
            0,
            true,
            &Request::Hello {
                min: 1,
                max: 1,
                capabilities: CAP_MEMORY | CAP_POWER,
            },
        )
        .unwrap();
        let welcome = read_frame::<Response>(&mut raw).unwrap().message;
        assert!(matches!(
            welcome,
            Response::Welcome {
                version: 1,
                capabilities: 0,
                ..
            }
        ));
        write_frame(&mut raw, 1, true, &Request::MemoryStats {}).unwrap();
        assert_eq!(
            read_frame::<Response>(&mut raw).unwrap().message,
            Response::Invalid {}
        );
        write_frame(&mut raw, 2, true, &Request::Shutdown { sync_first: true }).unwrap();
        assert_eq!(
            read_frame::<Response>(&mut raw).unwrap().message,
            Response::Invalid {}
        );
        assert!(!agent.is_shutting_down());
    }

    // 3. v2 client offering 0 capabilities gets 0 selected and server refuses raw v2 requests.
    {
        let mut raw = UnixStream::connect(&sock).unwrap();
        write_frame(
            &mut raw,
            0,
            true,
            &Request::Hello {
                min: 1,
                max: 2,
                capabilities: 0,
            },
        )
        .unwrap();
        let welcome = read_frame::<Response>(&mut raw).unwrap().message;
        assert!(matches!(
            welcome,
            Response::Welcome {
                version: 2,
                capabilities: 0,
                ..
            }
        ));
        write_frame(&mut raw, 1, true, &Request::MemoryStats {}).unwrap();
        assert_eq!(
            read_frame::<Response>(&mut raw).unwrap().message,
            Response::Invalid {}
        );
    }

    // 4. v2 client offering unknown future bits gets only supported bits intersected cleanly.
    {
        let stream = UnixStream::connect(&sock).unwrap();
        let mut session = Session::offer(
            &stream,
            Duration::from_secs(2),
            (1, 2),
            CAP_MEMORY | CAP_POWER | (1 << 63),
        )
        .unwrap();
        assert_eq!(session.version, 2);
        assert_eq!(session.capabilities, CAP_MEMORY | CAP_POWER);
        session.shutdown(false).unwrap();
    }

    server.join().unwrap().unwrap();
}

#[test]
fn clock_sync_and_reclaim_errors_return_bounded_protocol_replies() {
    let system = MockSystem::new("errors");
    let (sock, _agent, server) = spawn_agent(system.clone());

    let stream = UnixStream::connect(&sock).unwrap();
    let mut session = Session::negotiate(&stream, Duration::from_secs(2)).unwrap();

    // EPERM from clock_settime -> Response::Unknown (not a crash or leaked errno string).
    *system.clock_err.lock().unwrap() = Some(io::ErrorKind::PermissionDenied);
    assert_eq!(
        session.execute(&Request::SyncClock { host_unix_ns: 100 }),
        Ok(Response::Unknown {})
    );

    // EINVAL from clock_settime -> Response::Invalid.
    *system.clock_err.lock().unwrap() = Some(io::ErrorKind::InvalidInput);
    assert_eq!(
        session.execute(&Request::SyncClock { host_unix_ns: 100 }),
        Ok(Response::Invalid {})
    );

    // Missing drop_caches sysctl -> Response::Unknown.
    fs::remove_file(system.proc_root.join("sys/vm/drop_caches")).unwrap();
    assert_eq!(
        session.execute(&Request::MemoryReclaim {
            sync_first: false,
            drop_caches: 1,
            compact: false,
        }),
        Ok(Response::Unknown {})
    );

    session.shutdown(false).unwrap();
    drop(stream);
    server.join().unwrap().unwrap();
}
