//! Guest agent library implementing v1 job supervision and the full v2 control plane
//! (`CAP_BOOTSTRAP`, `CAP_DAEMON`, `CAP_SOCKETS`, `CAP_MEMORY`, `CAP_POWER`, `CAP_FS_NOTIFY`, `CAP_CONTAINER`).
pub mod bootstrap;
pub mod container;
pub mod daemon;
pub mod fs_notify;
pub mod jobs;
pub mod memory;
pub mod port_forward;
pub mod power;
pub mod sockets;
pub mod system;

use bootstrap::{BootstrapOps, OsBootstrap};
use container::{
    ContainerExecInput, ContainerOps, ContainerRunInput, ContainerStartInput, OsContainerRuntime,
};
use daemon::{DaemonManager, DaemonOps, OsDaemonOps};
use fs_notify::{FsNotifyOps, OsFsNotify};
use hack_vm_protocol::{
    ALL_CAPABILITIES, Frame, Handle, MAX_FRAME, MAX_JOBS, Request, Response, negotiate, read_frame,
    write_frame,
};
use jobs::Job;
use port_forward::{OsPortForwardOps, PortForwardManager, PortForwardOps};
use sockets::{OsSocketOps, SocketManager, SocketOps};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            fs::MetadataExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use system::{OsSystem, SystemOps};

/// Capabilities advertised by this guest agent when protocol version >= 2 is negotiated.
pub const AGENT_CAPABILITIES: u64 = ALL_CAPABILITIES;

/// Default guest `AF_VSOCK` listening port used when running as PID 1 / `--init`.
pub const DEFAULT_VSOCK_PORT: u32 = 5000;

/// Maximum bytes returned by `--read-file` helper mode (matches `hack-vm-protocol` `Bytes` bound).
const MAX_READ_FILE_BYTES: u64 = 32 * 1024;

#[derive(Default)]
struct Registry {
    closed: bool,
    admitted: Option<u128>,
    live: HashMap<String, Option<Job>>,
}

#[derive(Default)]
struct AdmissionState {
    closed: bool,
    in_flight: usize,
    shutdown_in_flight: bool,
    shutdown_completed: bool,
}

struct ShutdownFlightGuard<'a> {
    agent: &'a Agent,
}

impl Drop for ShutdownFlightGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .agent
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.shutdown_in_flight = false;
    }
}

struct AdmissionGuard<'a> {
    agent: &'a Agent,
}

impl Drop for AdmissionGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .agent
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.in_flight = state.in_flight.saturating_sub(1);
        if state.in_flight == 0 {
            self.agent.admission_cv.notify_all();
        }
    }
}

/// Nonblocking CLOEXEC self-pipe used to wake idle accept loops immediately on shutdown
/// without periodic `poll(2)` timer wakeups.
struct ShutdownWakeup {
    read: OwnedFd,
    write: OwnedFd,
}

impl ShutdownWakeup {
    fn new() -> Option<Self> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array for `pipe(2)`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: Both descriptors are fresh valid fds owned exclusively here.
        let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        // SAFETY: Both descriptors are fresh valid fds owned exclusively here.
        let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [read.as_raw_fd(), write.as_raw_fd()] {
            // SAFETY: `fd` is a live pipe descriptor owned here.
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }
        Some(Self { read, write })
    }

    fn read_fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }

    fn signal(&self) {
        let byte: u8 = 1;
        // SAFETY: `self.write` is a live nonblocking pipe descriptor.
        unsafe {
            let _ = libc::write(self.write.as_raw_fd(), (&byte as *const u8).cast(), 1);
        }
    }
}

/// Stateful guest agent handling command executions and v2 native system capabilities.
pub struct Agent {
    boot: String,
    incarnation: String,
    kernel: String,
    jobs: Mutex<Registry>,
    work: Condvar,
    admission: Mutex<AdmissionState>,
    admission_cv: Condvar,
    admission_closed: AtomicBool,
    cleanup_done: Mutex<bool>,
    shutdown: AtomicBool,
    shutdown_wake: Option<ShutdownWakeup>,
    system: Arc<dyn SystemOps>,
    bootstrap: Arc<dyn BootstrapOps>,
    containers: Arc<dyn ContainerOps>,
    daemons: DaemonManager,
    sockets: SocketManager,
    port_forwards: PortForwardManager,
    fs_notify: Arc<dyn FsNotifyOps>,
    mounts: Mutex<HashMap<String, PathBuf>>,
}

impl Agent {
    /// Construct an agent with explicit guest identity and injectable [`SystemOps`].
    ///
    /// Other v2 capability boundaries default to their production OS implementations and can
    /// be overridden with [`Self::with_bootstrap`], [`Self::with_containers`], [`Self::with_daemons`],
    /// [`Self::with_sockets`], [`Self::with_port_forwards`], and [`Self::with_fs_notify`].
    pub fn new(
        boot: String,
        incarnation: String,
        kernel: String,
        system: Arc<dyn SystemOps>,
    ) -> Self {
        let proc_root = system.proc_root().to_path_buf();
        Self {
            boot,
            incarnation,
            kernel,
            jobs: Mutex::default(),
            work: Condvar::new(),
            admission: Mutex::default(),
            admission_cv: Condvar::new(),
            admission_closed: AtomicBool::new(false),
            cleanup_done: Mutex::new(false),
            shutdown: AtomicBool::new(false),
            shutdown_wake: ShutdownWakeup::new(),
            system,
            bootstrap: Arc::new(OsBootstrap),
            containers: Arc::new(OsContainerRuntime::default()),
            daemons: DaemonManager::new(Arc::new(OsDaemonOps)),
            sockets: SocketManager::new(Arc::new(OsSocketOps)),
            port_forwards: PortForwardManager::new(Arc::new(OsPortForwardOps)),
            fs_notify: Arc::new(OsFsNotify::new(proc_root)),
            mounts: Mutex::default(),
        }
    }

    /// Override the [`BootstrapOps`] boundary (for tests or custom guest layouts).
    pub fn with_bootstrap(mut self, bootstrap: Arc<dyn BootstrapOps>) -> Self {
        self.bootstrap = bootstrap;
        self
    }

    /// Override the [`ContainerOps`] boundary (for tests or non-Linux hosts).
    pub fn with_containers(mut self, containers: Arc<dyn ContainerOps>) -> Self {
        self.containers = containers;
        self
    }

    /// Override the [`DaemonOps`] boundary (for tests or custom daemon supervision).
    pub fn with_daemons(mut self, daemons: Arc<dyn DaemonOps>) -> Self {
        self.daemons = DaemonManager::new(daemons);
        self
    }

    /// Override the [`SocketOps`] boundary (for tests or non-Linux hosts).
    pub fn with_sockets(mut self, sockets: Arc<dyn SocketOps>) -> Self {
        self.sockets = SocketManager::new(sockets);
        self
    }

    /// Override the [`PortForwardOps`] boundary (for tests or non-Linux hosts).
    pub fn with_port_forwards(mut self, port_forwards: Arc<dyn PortForwardOps>) -> Self {
        self.port_forwards = PortForwardManager::new(port_forwards);
        self
    }

    /// Override the [`FsNotifyOps`] boundary (for tests or custom mount resolution).
    pub fn with_fs_notify(mut self, fs_notify: Arc<dyn FsNotifyOps>) -> Self {
        self.fs_notify = fs_notify;
        self
    }

    /// Construct an agent by reading Linux boot UUID, fresh incarnation UUID, and kernel release
    /// from `system.proc_root()`.
    pub fn from_proc(system: Arc<dyn SystemOps>) -> io::Result<Self> {
        let root = system.proc_root();
        let boot = fs::read_to_string(root.join("sys/kernel/random/boot_id"))?
            .trim()
            .to_owned();
        let incarnation = fs::read_to_string(root.join("sys/kernel/random/uuid"))?
            .trim()
            .to_owned();
        let kernel = fs::read_to_string(root.join("sys/kernel/osrelease"))?
            .trim()
            .to_owned();
        Ok(Self::new(boot, incarnation, kernel, system))
    }

    /// Returns true once graceful shutdown has been triggered.
    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    /// Returns true once request admission has been atomically closed for shutdown.
    pub fn is_admission_closed(&self) -> bool {
        self.admission_closed.load(Ordering::Acquire)
    }

    fn try_enter_admission(&self) -> Option<AdmissionGuard<'_>> {
        let mut state = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.closed {
            return None;
        }
        state.in_flight = state.in_flight.saturating_add(1);
        Some(AdmissionGuard { agent: self })
    }

    fn close_subregistry_admission(&self) {
        {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            jobs.closed = true;
        }
        self.work.notify_all();
        self.port_forwards.close_admission();
        self.containers.close_admission();
        self.sockets.close_admission();
        self.daemons.close_admission();
    }

    fn close_admission_and_settle(&self) -> bool {
        {
            let mut state = self
                .admission
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            self.admission_closed.store(true, Ordering::Release);
        }
        self.close_subregistry_admission();

        // Wait (bounded) for concurrent non-shutdown dispatches to finish before sweeping.
        let mut state = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let settle_deadline = Instant::now() + Duration::from_millis(500);
        while state.in_flight > 0 {
            let Some(remaining) = settle_deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let (guard, wait_res) = self
                .admission_cv
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if wait_res.timed_out() {
                return state.in_flight == 0;
            }
        }
        true
    }

    fn stop_all_jobs(&self, grace: Duration) {
        let mut drained: Vec<Job> = {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            jobs.closed = true;
            self.work.notify_all();

            // Wait (bounded) for any in-flight Job::start reservations to observe `closed` and
            // roll back cleanly before we finish shutdown.
            let start_deadline = Instant::now() + Duration::from_secs(2);
            while jobs.live.values().any(Option::is_none) {
                let Some(rem) = start_deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if rem.is_zero() {
                    break;
                }
                let (guard, wait_res) = self
                    .work
                    .wait_timeout(jobs, rem)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                jobs = guard;
                if wait_res.timed_out() {
                    break;
                }
            }

            let mut out = Vec::new();
            let keys: Vec<String> = jobs.live.keys().cloned().collect();
            for key in keys {
                if jobs.live.get(&key).is_some_and(Option::is_some)
                    && let Some(Some(job)) = jobs.live.remove(&key)
                {
                    out.push(job);
                }
            }
            out
        };

        if drained.is_empty() {
            return;
        }

        // Send SIGTERM to all unfinished jobs first, wait bounded grace, then SIGKILL + reap all.
        for job in &mut drained {
            job.refresh();
            if !job.finished() {
                let _ = job.signal(hack_vm_protocol::Signal::Terminate);
            }
        }
        let deadline = Instant::now() + grace;
        loop {
            for job in &mut drained {
                job.refresh();
            }
            if drained.iter().all(Job::finished) {
                break;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
        for job in &mut drained {
            let _ = job.release();
        }
    }

    fn run_shutdown_cleanup_once(&self, notify_system_shutdown: bool) -> bool {
        let mut done = self
            .cleanup_done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *done {
            return true;
        }
        let admission_settled = self.close_admission_and_settle();
        self.stop_all_jobs(Duration::from_millis(500));
        self.port_forwards.stop_all();
        let containers_settled = self.containers.stop_all_containers();
        self.sockets.stop_all();
        self.daemons.stop_all();
        if notify_system_shutdown {
            self.system.on_shutdown();
        }
        let settled = admission_settled && containers_settled;
        if settled {
            *done = true;
        }
        settled
    }

    /// Close request admission atomically, settle in-flight starts, terminate and reap all owned
    /// jobs, port forwarders, persistent containers, socket bridges, and managed daemons, invoke
    /// `SystemOps::on_shutdown`, and signal the accept loop and job supervisor to exit.
    pub fn trigger_shutdown(&self) {
        let _ = self.run_shutdown_cleanup_once(true);
        {
            let _guard = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.shutdown.store(true, Ordering::Release);
        }
        self.work.notify_all();
        if let Some(wake) = &self.shutdown_wake {
            wake.signal();
        }
    }

    /// Execute one already capability-checked request.
    pub fn dispatch(&self, req: Request) -> Response {
        use Request::*;
        if let Shutdown { sync_first } = req {
            let admitted_shutdown = {
                let mut state = self
                    .admission
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.shutdown_completed || state.shutdown_in_flight {
                    false
                } else {
                    state.closed = true;
                    state.shutdown_in_flight = true;
                    self.admission_closed.store(true, Ordering::Release);
                    true
                }
            };
            if !admitted_shutdown {
                return Response::Conflict {};
            }
            let _flight_guard = ShutdownFlightGuard { agent: self };
            // Close sub-registry admission immediately and settle all in-flight workloads
            // before syncing and reporting `ShuttingDown`. If cleanup cannot settle within
            // budget, fail closed with `Unknown` while keeping workload admission closed so
            // the host can retry `Shutdown` once lingering workloads finish.
            self.close_subregistry_admission();
            if !self.run_shutdown_cleanup_once(false) {
                return Response::Unknown {};
            }
            {
                let mut state = self
                    .admission
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.shutdown_completed = true;
            }
            let reply = power::prepare_shutdown(self.system.as_ref(), sync_first);
            self.system.on_shutdown();
            return reply;
        }

        let Some(_admission_guard) = self.try_enter_admission() else {
            return Response::Conflict {};
        };

        let handle = match &req {
            List {} => {
                let jobs = self.jobs.lock().unwrap();
                let mut handles: Vec<_> = jobs
                    .live
                    .keys()
                    .map(|id| Handle {
                        boot: self.boot.clone(),
                        incarnation: self.incarnation.clone(),
                        id: id.clone(),
                    })
                    .collect();
                handles.sort_unstable_by(|a, b| a.id.cmp(&b.id));
                return Response::Handles { handles };
            }
            Facts {} => {
                let Ok(elapsed) =
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                else {
                    return Response::Unknown {};
                };

                return Response::Facts {
                    unix_ms: elapsed.as_millis() as u64,
                    kernel: self.kernel.clone(),
                    agent_version: env!("CARGO_PKG_VERSION").into(),
                    arch: std::env::consts::ARCH.into(),
                    boot: self.boot.clone(),
                    incarnation: self.incarnation.clone(),
                };
            }
            MemoryStats {} => return memory::read_memory_stats(self.system.proc_root()),
            MemoryReclaim {
                sync_first,
                drop_caches,
                compact,
            } => {
                return memory::reclaim_memory(
                    self.system.as_ref(),
                    *sync_first,
                    *drop_caches,
                    *compact,
                );
            }
            MemoryTrim {
                drop_caches,
                compact_memory,
            } => {
                return memory::trim_memory(self.system.as_ref(), *drop_caches, *compact_memory);
            }
            Shutdown { .. } => unreachable!(),
            SyncClock { host_unix_ns } => {
                return power::sync_clock(self.system.as_ref(), *host_unix_ns);
            }
            ConfigureMount {
                tag,
                guest_path,
                readonly,
            } => {
                return bootstrap::configure_mount(
                    self.bootstrap.as_ref(),
                    &self.mounts,
                    tag,
                    guest_path,
                    *readonly,
                );
            }
            MountDisk {
                device,
                guest_path,
                fstype,
                readonly,
            } => {
                return bootstrap::mount_disk(
                    self.bootstrap.as_ref(),
                    &self.mounts,
                    device,
                    guest_path,
                    fstype,
                    *readonly,
                );
            }
            ConfigureNetwork {
                mtu,
                nameservers,
                search_domains,
            } => {
                return bootstrap::configure_network(
                    self.bootstrap.as_ref(),
                    *mtu,
                    nameservers,
                    search_domains,
                );
            }
            EnableRosetta { binfmt_path } => {
                return bootstrap::enable_rosetta(self.bootstrap.as_ref(), binfmt_path);
            }
            VerifyOwner { expected_token } => {
                return bootstrap::verify_owner(self.bootstrap.as_ref(), expected_token);
            }
            DaemonStart {
                kind,
                socket_path,
                data_root,
                args,
            } => {
                return self.daemons.start(*kind, socket_path, data_root, args);
            }
            DaemonStatus { kind } => return self.daemons.status(*kind),
            DaemonQuiesce { kind, timeout_ms } => return self.daemons.quiesce(*kind, *timeout_ms),
            ExposeUnixSocket {
                guest_path,
                vsock_port,
                mode,
            } => return self.sockets.expose(guest_path, *vsock_port, *mode),
            MountUnixSocket {
                guest_path,
                vsock_port,
                mode,
            } => return self.sockets.mount(guest_path, *vsock_port, *mode),
            RemoveSocket { guest_path } => return self.sockets.remove(guest_path),
            InvalidatePaths { mount_tag, paths } => {
                return fs_notify::invalidate_paths(
                    self.fs_notify.as_ref(),
                    &self.mounts,
                    mount_tag,
                    paths,
                );
            }
            ContainerRun { .. } => {
                let Request::ContainerRun {
                    id,
                    erofs_devices,
                    argv,
                    env,
                    workdir,
                    memory_max_bytes,
                    timeout_ms,
                    max_output_bytes,
                } = req
                else {
                    unreachable!()
                };
                return container::handle_container_run(
                    self.containers.as_ref(),
                    ContainerRunInput {
                        id,
                        erofs_devices,
                        argv,
                        env,
                        workdir,
                        memory_max_bytes,
                        timeout_ms,
                        max_output_bytes,
                    },
                );
            }
            ContainerStart { .. } => {
                let Request::ContainerStart {
                    id,
                    erofs_devices,
                    argv,
                    env,
                    workdir,
                    memory_max_mib,
                } = req
                else {
                    unreachable!()
                };
                return container::handle_container_start(
                    self.containers.as_ref(),
                    ContainerStartInput {
                        id,
                        erofs_devices,
                        argv,
                        env,
                        workdir,
                        memory_max_mib,
                    },
                );
            }
            ContainerExec { .. } => {
                let Request::ContainerExec {
                    id,
                    argv,
                    env,
                    workdir,
                    timeout_ms,
                    max_output_bytes,
                } = req
                else {
                    unreachable!()
                };
                return container::handle_container_exec(
                    self.containers.as_ref(),
                    ContainerExecInput {
                        id,
                        argv,
                        env,
                        workdir,
                        timeout_ms,
                        max_output_bytes,
                    },
                );
            }
            ContainerPs {} => return container::handle_container_ps(self.containers.as_ref()),
            ContainerFreeze { .. } => {
                let Request::ContainerFreeze { id } = req else {
                    unreachable!()
                };
                return container::handle_container_freeze(self.containers.as_ref(), id);
            }
            ContainerThaw { .. } => {
                let Request::ContainerThaw { id } = req else {
                    unreachable!()
                };
                return container::handle_container_thaw(self.containers.as_ref(), id);
            }
            ContainerStop { .. } => {
                let Request::ContainerStop { id, grace_ms } = req else {
                    unreachable!()
                };
                return container::handle_container_stop(self.containers.as_ref(), id, grace_ms);
            }
            TcpForwardStart {
                vsock_port,
                guest_port,
            } => return self.port_forwards.start(*vsock_port, *guest_port),
            TcpForwardStop { vsock_port } => return self.port_forwards.stop(*vsock_port),
            Hello { .. } => return Response::Invalid {},
            Start { handle, .. }
            | Inspect { handle }
            | Signal { handle, .. }
            | Output { handle, .. }
            | Release { handle } => handle,
        };
        if self.boot != handle.boot || self.incarnation != handle.incarnation {
            return Response::Unknown {};
        }
        let Ok(counter) = u128::from_str_radix(&handle.id, 16) else {
            return Response::Invalid {};
        };
        let mut jobs = self.jobs.lock().unwrap();
        let retired_or_live = jobs.admitted.is_some_and(|last| counter <= last);
        if let Start {
            handle,
            argv,
            env,
            cwd,
            stdin,
        } = req
        {
            if jobs.closed || retired_or_live {
                return Response::Conflict {};
            }
            if jobs.live.len() >= usize::from(MAX_JOBS) {
                return Response::Full {};
            }
            jobs.admitted = Some(counter);
            jobs.live.insert(handle.id.clone(), None);
            drop(jobs);
            let mut job = Job::start(argv, env, cwd, stdin);
            let status = job.inspect();
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if jobs.closed {
                jobs.live.remove(&handle.id);
                self.work.notify_all();
                drop(jobs);
                job.terminate_and_reap(Duration::from_millis(200));
                return Response::Conflict {};
            }
            jobs.live.insert(handle.id, Some(job));
            self.work.notify_one();
            return status;
        }
        let Some(entry) = jobs.live.get_mut(&handle.id) else {
            return if retired_or_live {
                Response::Released {}
            } else {
                Response::Absent {}
            };
        };
        let Some(job) = entry else {
            return if matches!(req, Inspect { .. }) {
                Response::Unknown {}
            } else {
                Response::Conflict {}
            };
        };
        job.refresh();
        match req {
            Inspect { .. } => job.inspect(),
            Signal { signal, .. } => job.signal(signal),
            Output { stream, offset, .. } => job.output(stream, offset),
            Release { .. } if job.finished() => {
                if job.release().is_err() {
                    return Response::Unknown {};
                }
                jobs.live.remove(&handle.id);
                Response::Released {}
            }
            Release { .. } => Response::Conflict {},
            _ => unreachable!(),
        }
    }
}

/// Poll-based deadline-bounded stream I/O adapter working over any connected
/// stream socket descriptor (`AF_UNIX` or Linux `AF_VSOCK`).
struct FdExchange<'a> {
    fd: BorrowedFd<'a>,
    deadline: Instant,
    shutdown: Option<&'a AtomicBool>,
}

impl FdExchange<'_> {
    fn transfer(&self, events: i16, op: impl Fn() -> isize) -> io::Result<usize> {
        loop {
            if self
                .shutdown
                .is_some_and(|flag| flag.load(Ordering::Acquire))
            {
                return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
            }
            let remaining = self
                .deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(io::ErrorKind::TimedOut)?;
            let mut pfd = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events,
                revents: 0,
            };
            let max_slice_ms = if self.shutdown.is_some() {
                50u128
            } else {
                i32::MAX as u128
            };
            let ms = remaining.as_nanos().div_ceil(1_000_000).min(max_slice_ms) as i32;
            // SAFETY: `self.fd` is a live borrowed socket fd and `pfd` is a valid single-element array.
            let ready = unsafe { libc::poll(&mut pfd, 1, ms) };
            if ready == 0 {
                continue;
            }
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let n = op();
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if !matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                return Err(err);
            }
        }
    }
}

impl Read for FdExchange<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let ptr = buf.as_mut_ptr();
        // SAFETY: `buf` remains exclusively borrowed for the duration of `recv`.
        self.transfer(libc::POLLIN, || unsafe {
            libc::recv(
                self.fd.as_raw_fd(),
                ptr.cast(),
                buf.len(),
                libc::MSG_DONTWAIT,
            )
        })
    }
}

impl Write for FdExchange<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        #[cfg(target_vendor = "apple")]
        let buf = {
            let mut low: libc::c_int = 0;
            let mut len = std::mem::size_of_val(&low) as libc::socklen_t;
            // SAFETY: `self.fd` is live and `low`/`len` are valid writable out-parameters.
            let status = unsafe {
                libc::getsockopt(
                    self.fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDLOWAT,
                    (&mut low as *mut libc::c_int).cast(),
                    &mut len,
                )
            };
            let limit = if status == 0 { low.max(1) as usize } else { 1 };
            &buf[..buf.len().min(limit)]
        };
        // SAFETY: `buf` is valid readable memory and `self.fd` stays live across `send`.
        self.transfer(libc::POLLOUT, || unsafe {
            libc::send(
                self.fd.as_raw_fd(),
                buf.as_ptr().cast(),
                buf.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Serve a single accepted client socket descriptor (`AF_UNIX` or `AF_VSOCK`)
/// until peer disconnect, protocol violation, or shutdown.
pub fn serve_fd(fd: BorrowedFd<'_>, agent: &Agent) {
    if agent.is_shutting_down() {
        return;
    }
    let mut io = FdExchange {
        fd,
        deadline: Instant::now() + Duration::from_secs(10),
        shutdown: Some(&agent.shutdown),
    };
    let Ok(Frame {
        channel: 0,
        end: true,
        message:
            Request::Hello {
                min,
                max,
                capabilities: offered,
            },
    }) = read_frame(&mut io)
    else {
        return;
    };
    if agent.is_shutting_down() {
        return;
    }
    io.deadline = Instant::now() + Duration::from_secs(10);
    io.shutdown = None;
    let Some(version) = negotiate(min, max) else {
        let _ = write_frame(&mut io, 0, true, &Response::Invalid {});
        return;
    };
    let capabilities = if version >= 2 {
        offered & AGENT_CAPABILITIES
    } else {
        0
    };
    if write_frame(
        &mut io,
        0,
        true,
        &Response::Welcome {
            capabilities,
            max_frame: MAX_FRAME as u32,
            max_jobs: MAX_JOBS,
            output_retention: jobs::CAP as u32,
            version,
            boot: agent.boot.clone(),
            incarnation: agent.incarnation.clone(),
        },
    )
    .is_err()
    {
        return;
    }
    let mut last = 0;
    loop {
        if agent.is_shutting_down() {
            return;
        }
        io.deadline = Instant::now() + Duration::from_secs(10);
        io.shutdown = Some(&agent.shutdown);
        let Ok(Frame {
            channel,
            end: true,
            message,
        }) = read_frame::<Request>(&mut io)
        else {
            return;
        };
        if channel <= last {
            return;
        }
        last = channel;
        let required = message.required_capability();
        let reply = if required != 0 && (version < 2 || capabilities & required != required) {
            Response::Invalid {}
        } else {
            agent.dispatch(message)
        };
        let shutting_down = matches!(reply, Response::ShuttingDown {});
        io.deadline = Instant::now() + Duration::from_secs(10);
        io.shutdown = None;
        if write_frame(&mut io, channel, true, &reply).is_err() {
            if shutting_down {
                agent.trigger_shutdown();
            }
            return;
        }
        if shutting_down {
            // Trigger shutdown only after the ShuttingDown frame has been written to the socket.
            agent.trigger_shutdown();
            return;
        }
    }
}

/// Serve a single accepted client stream until peer disconnect, protocol violation, or shutdown.
pub fn serve_connection(stream: UnixStream, agent: &Agent) {
    serve_fd(stream.as_fd(), agent);
}

fn spawn_job_supervisor(agent: Arc<Agent>) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().spawn(move || {
        loop {
            let guard = agent
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut jobs = agent
                .work
                .wait_while(guard, |registry| {
                    !agent.is_shutting_down()
                        && !registry.live.values().flatten().any(Job::needs_refresh)
                })
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if agent.is_shutting_down() {
                break;
            }
            for job in jobs.live.values_mut().flatten() {
                job.refresh();
            }
            drop(jobs);
            thread::sleep(Duration::from_millis(5));
        }
    })
}

fn wait_for_peers_drain(peers: &AtomicUsize, budget: Duration) {
    let deadline = Instant::now() + budget;
    while peers.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(2));
    }
}

fn poll_listener_or_shutdown(listener_fd: RawFd, agent: &Agent) -> libc::c_int {
    if let Some(wake) = &agent.shutdown_wake {
        let mut pfds = [
            libc::pollfd {
                fd: listener_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.read_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `listener_fd` is owned by the caller and `wake` is owned by `agent`.
        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if ready > 0
            && (pfds[1].revents & libc::POLLIN) != 0
            && (pfds[0].revents & libc::POLLIN) == 0
        {
            return 0;
        }
        ready
    } else {
        let mut pfd = libc::pollfd {
            fd: listener_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `listener_fd` is owned by the caller across `poll`.
        unsafe { libc::poll(&mut pfd, 1, 250) }
    }
}

/// Run the supervisor thread and accept loop for `listener` until `Shutdown` is triggered.
pub fn serve_listener(listener: UnixListener, agent: Arc<Agent>) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let supervisor_handle = spawn_job_supervisor(agent.clone())?;
    let peers = Arc::new(AtomicUsize::new(0));
    while !agent.is_shutting_down() {
        let ready = poll_listener_or_shutdown(listener.as_raw_fd(), &agent);
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        if ready == 0 {
            continue;
        }
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        if agent.is_shutting_down() {
            continue;
        }
        if peers.load(Ordering::Relaxed) >= 16 {
            continue;
        }
        peers.fetch_add(1, Ordering::AcqRel);
        let active = peers.clone();
        let agent = agent.clone();
        if thread::Builder::new()
            .spawn(move || {
                serve_connection(stream, &agent);
                active.fetch_sub(1, Ordering::AcqRel);
            })
            .is_err()
        {
            peers.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _ = agent.run_shutdown_cleanup_once(true);
    agent.work.notify_all();
    let _ = supervisor_handle.join();
    wait_for_peers_drain(&peers, Duration::from_millis(250));
    Ok(())
}

/// Bind a Linux `AF_VSOCK` stream listener on `(VMADDR_CID_ANY, port)` and serve
/// `hack-vm-protocol` v2 connections until `Shutdown` is triggered.
#[cfg(target_os = "linux")]
pub fn serve_vsock_port(port: u32, agent: Arc<Agent>) -> io::Result<()> {
    if port == 0 || port == u32::MAX {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    // SAFETY: `socket(2)` creates a fresh nonblocking cloexec AF_VSOCK stream socket.
    let raw = unsafe {
        libc::socket(
            libc::AF_VSOCK,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a newly created valid fd owned exclusively by `listener`.
    let listener = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `libc::sockaddr_vm` is a C POD struct valid when zero-initialized.
    let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    addr.svm_cid = libc::VMADDR_CID_ANY;
    addr.svm_port = port;
    // SAFETY: `listener` is live and `addr` has size `size_of::<sockaddr_vm>()`.
    if unsafe {
        libc::bind(
            listener.as_raw_fd(),
            (&addr as *const libc::sockaddr_vm).cast(),
            std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `listener` is a bound stream socket.
    if unsafe { libc::listen(listener.as_raw_fd(), 16) } != 0 {
        return Err(io::Error::last_os_error());
    }

    let supervisor_handle = spawn_job_supervisor(agent.clone())?;
    let peers = Arc::new(AtomicUsize::new(0));
    while !agent.is_shutting_down() {
        let ready = poll_listener_or_shutdown(listener.as_raw_fd(), &agent);
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        if ready == 0 {
            continue;
        }
        // SAFETY: `listener` is a valid listening AF_VSOCK socket; null peer address is allowed.
        let conn_raw = unsafe {
            libc::accept4(
                listener.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        if conn_raw < 0 {
            let err = io::Error::last_os_error();
            if !matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) {
                thread::sleep(Duration::from_millis(50));
            }
            continue;
        }
        // SAFETY: `conn_raw` is a newly accepted valid fd owned exclusively by `conn_fd`.
        let conn_fd = unsafe { OwnedFd::from_raw_fd(conn_raw) };
        if agent.is_shutting_down() {
            continue;
        }
        if peers.load(Ordering::Relaxed) >= 16 {
            continue;
        }
        peers.fetch_add(1, Ordering::AcqRel);
        let active = peers.clone();
        let agent = agent.clone();
        if thread::Builder::new()
            .spawn(move || {
                serve_fd(conn_fd.as_fd(), &agent);
                active.fetch_sub(1, Ordering::AcqRel);
            })
            .is_err()
        {
            peers.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _ = agent.run_shutdown_cleanup_once(true);
    agent.work.notify_all();
    let _ = supervisor_handle.join();
    wait_for_peers_drain(&peers, Duration::from_millis(250));
    Ok(())
}

/// Bind a Linux `AF_VSOCK` stream listener (unsupported on non-Linux hosts).
#[cfg(not(target_os = "linux"))]
pub fn serve_vsock_port(_port: u32, _agent: Arc<Agent>) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Parsed runtime startup mode for the `hack-vm-agent` binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentMode {
    /// Listen on Linux `AF_VSOCK` port (e.g. PID 1 `/init` or `--vsock-port <port>`).
    Vsock {
        /// Guest vsock port to bind on `VMADDR_CID_ANY`.
        port: u32,
        /// Mount minimal `/proc`, `/sys`, `/dev`, `/run`, `/tmp` best-effort before listening.
        init_mounts: bool,
    },
    /// Listen on a Unix domain socket in an owner-only `0o700` directory.
    UnixSocket {
        /// Unix socket filesystem path to bind.
        path: PathBuf,
        /// Mount minimal guest pseudo-filesystems best-effort before listening.
        init_mounts: bool,
    },
    /// Bounded read-only file helper (`hack-vm-agent --read-file <abs_path>`) for
    /// verifying mounted EROFS/virtiofs files inside minimal rootfs images without BusyBox.
    ReadFile {
        /// Absolute path to read (up to 32 KiB).
        path: PathBuf,
    },
}

fn parse_vsock_port(raw: &str) -> io::Result<u32> {
    let port: u32 = raw
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid vsock port"))?;
    if port == 0 || port == u32::MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "vsock port must be in 1..=u32::MAX-1",
        ));
    }
    Ok(port)
}

/// Resolve [`AgentMode`] from CLI arguments (excluding `argv[0]`), optional
/// `HACK_AGENT_VSOCK_PORT` / `HACK_AGENT_INIT` environment values, and current PID.
pub fn parse_agent_mode(
    args: &[OsString],
    vsock_env: Option<&str>,
    init_env: Option<&str>,
    pid: u32,
) -> io::Result<AgentMode> {
    let mut init_mounts = pid == 1
        || init_env.is_some_and(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        });
    let mut vsock_port: Option<u32> = match vsock_env {
        Some(v) if !v.trim().is_empty() => Some(parse_vsock_port(v)?),
        _ => None,
    };
    let mut unix_socket: Option<PathBuf> = None;

    let mut idx = 0usize;
    while idx < args.len() {
        let arg = &args[idx];
        if arg == "--read-file" {
            let Some(path_arg) = args.get(idx + 1) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "missing path after --read-file",
                ));
            };
            return Ok(AgentMode::ReadFile {
                path: PathBuf::from(path_arg),
            });
        } else if arg == "--init" {
            init_mounts = true;
            idx += 1;
        } else if arg == "--vsock-port" {
            let Some(port_arg) = args.get(idx + 1) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "missing port after --vsock-port",
                ));
            };
            let port_str = port_arg
                .to_str()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "non-UTF8 port"))?;
            vsock_port = Some(parse_vsock_port(port_str)?);
            idx += 2;
        } else if let Some(raw_str) = arg.to_str()
            && let Some(rest) = raw_str.strip_prefix("--vsock-port=")
        {
            vsock_port = Some(parse_vsock_port(rest)?);
            idx += 1;
        } else if unix_socket.is_none() {
            unix_socket = Some(PathBuf::from(arg));
            idx += 1;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected extra argument",
            ));
        }
    }

    if let Some(path) = unix_socket {
        return Ok(AgentMode::UnixSocket { path, init_mounts });
    }
    if let Some(port) = vsock_port {
        return Ok(AgentMode::Vsock { port, init_mounts });
    }
    if init_mounts {
        return Ok(AgentMode::Vsock {
            port: DEFAULT_VSOCK_PORT,
            init_mounts: true,
        });
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "expected Unix socket path, --vsock-port <port>, or --init",
    ))
}

/// Read up to 32 KiB from an absolute guest path (rejecting `..` traversal) and
/// return its raw bytes.
pub fn read_bounded_guest_file(path: &Path) -> io::Result<Vec<u8>> {
    let raw_str = path
        .to_str()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    if !raw_str.starts_with('/') || raw_str.split('/').any(|seg| seg == "..") {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let file = File::open(path)?;
    let mut out = Vec::new();
    file.take(MAX_READ_FILE_BYTES).read_to_end(&mut out)?;
    Ok(out)
}

/// Best-effort bring-up of the Linux loopback interface (`lo`) with `IFF_UP | IFF_RUNNING`.
///
/// Setting `IFF_UP` on `lo` causes the Linux kernel (`inetdev_event`) to automatically
/// configure `127.0.0.1/8`, enabling containers sharing the guest network namespace and
/// `AF_VSOCK`-to-loopback TCP forwarders to communicate over `127.0.0.1`.
#[cfg(target_os = "linux")]
fn bring_up_loopback() {
    use std::os::fd::{FromRawFd, OwnedFd};

    // SAFETY: `socket(2)` creates a fresh AF_INET datagram socket for ioctl configuration.
    let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if raw < 0 {
        return;
    }
    // SAFETY: `raw` is a valid newly created fd owned exclusively by `sock`.
    let sock = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `libc::ifreq` is a C POD struct valid when zero-initialized.
    let mut ifr: libc::ifreq = unsafe { std::mem::zeroed() };
    ifr.ifr_name[0] = b'l' as libc::c_char;
    ifr.ifr_name[1] = b'o' as libc::c_char;

    // SAFETY: `sock` is a valid AF_INET socket and `ifr` is a valid `libc::ifreq` buffer.
    if unsafe { libc::ioctl(sock.as_raw_fd(), libc::SIOCGIFFLAGS as _, &mut ifr) } == 0 {
        // SAFETY: `ifr_ifru.ifru_flags` is active after `SIOCGIFFLAGS` succeeds.
        unsafe {
            ifr.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
            let _ = libc::ioctl(sock.as_raw_fd(), libc::SIOCSIFFLAGS as _, &ifr);
        }
    }
}

/// Best-effort early mount of `/proc`, `/sys`, `/sys/fs/cgroup`, `/dev`, `/run`, and `/tmp`,
/// plus bringing up the loopback interface `lo`, when running as PID 1 (`/init`) inside a
/// minimal Linux microVM rootfs.
#[cfg(target_os = "linux")]
pub fn mount_pid1_filesystems() {
    use std::ffi::CStr;

    let specs: [(&CStr, &CStr, &CStr, libc::c_ulong); 8] = [
        (
            c"proc",
            c"/proc",
            c"proc",
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
        ),
        (
            c"sysfs",
            c"/sys",
            c"sysfs",
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
        ),
        (
            c"cgroup2",
            c"/sys/fs/cgroup",
            c"cgroup2",
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
        ),
        (c"devtmpfs", c"/dev", c"devtmpfs", libc::MS_NOSUID),
        (
            c"devpts",
            c"/dev/pts",
            c"devpts",
            libc::MS_NOSUID | libc::MS_NOEXEC,
        ),
        (
            c"tmpfs",
            c"/dev/shm",
            c"tmpfs",
            libc::MS_NOSUID | libc::MS_NODEV,
        ),
        (
            c"tmpfs",
            c"/run",
            c"tmpfs",
            libc::MS_NOSUID | libc::MS_NODEV,
        ),
        (
            c"tmpfs",
            c"/tmp",
            c"tmpfs",
            libc::MS_NOSUID | libc::MS_NODEV,
        ),
    ];

    for (src, dst, fstype, flags) in specs {
        if let Ok(dst_str) = dst.to_str() {
            let _ = fs::create_dir_all(dst_str);
        }
        // SAFETY: `src`, `dst`, and `fstype` are static NUL-terminated C strings;
        // `data` is null. Failures (e.g. EBUSY when already mounted by kernel or
        // init.krun) are intentionally ignored because these mounts are best-effort.
        unsafe {
            let _ = libc::mount(
                src.as_ptr(),
                dst.as_ptr(),
                fstype.as_ptr(),
                flags,
                std::ptr::null(),
            );
        }
    }
    let _ = fs::create_dir_all("/mnt");
    let _ = fs::create_dir_all("/etc");
    bring_up_loopback();
}

/// No-op on non-Linux hosts.
#[cfg(not(target_os = "linux"))]
pub fn mount_pid1_filesystems() {}

/// Flush buffers and power off a Linux microVM cleanly when exiting as PID 1 so
/// the kernel does not panic with `Attempted to kill init`.
#[cfg(target_os = "linux")]
fn poweroff_if_pid1() {
    if std::process::id() == 1 {
        // Give the vsock transport a brief moment to deliver the ShuttingDown FIN
        // before PSCI SYSTEM_OFF tears down the vCPUs.
        thread::sleep(Duration::from_millis(15));
        // SAFETY: `sync(2)` and `reboot(LINUX_REBOOT_CMD_POWER_OFF)` take no
        // pointer arguments and cleanly power off the guest when running as PID 1.
        unsafe {
            libc::sync();
            let _ = libc::reboot(libc::LINUX_REBOOT_CMD_POWER_OFF);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn poweroff_if_pid1() {}

/// Entrypoint for the production guest agent binary.
pub fn run() -> io::Result<()> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let vsock_env = std::env::var("HACK_AGENT_VSOCK_PORT").ok();
    let init_env = std::env::var("HACK_AGENT_INIT").ok();
    let mode = parse_agent_mode(
        &args,
        vsock_env.as_deref(),
        init_env.as_deref(),
        std::process::id(),
    )?;

    match mode {
        AgentMode::ReadFile { path } => {
            let bytes = read_bounded_guest_file(&path)?;
            let mut stdout = io::stdout().lock();
            stdout.write_all(&bytes)?;
            stdout.flush()
        }
        AgentMode::Vsock { port, init_mounts } => {
            if init_mounts {
                mount_pid1_filesystems();
            }
            let agent = Arc::new(Agent::from_proc(Arc::new(OsSystem))?);
            // Single-threaded startup. An inherited SIG_IGN would auto-reap children.
            // SAFETY: Setting SIGCHLD disposition to SIG_DFL is async-signal-safe at startup.
            if unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) } == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            let res = serve_vsock_port(port, agent.clone());
            if agent.is_shutting_down() {
                poweroff_if_pid1();
            }
            res
        }
        AgentMode::UnixSocket { path, init_mounts } => {
            if init_mounts {
                mount_pid1_filesystems();
            }
            let agent = Arc::new(Agent::from_proc(Arc::new(OsSystem))?);
            let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            let meta = fs::symlink_metadata(parent)?;
            // SAFETY: `geteuid(2)` takes no arguments and cannot fail.
            if !meta.is_dir()
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o777 != 0o700
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            // Single-threaded startup. An inherited SIG_IGN would auto-reap children.
            // SAFETY: Setting SIGCHLD disposition to SIG_DFL is async-signal-safe at startup.
            if unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) } == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: Single-threaded startup; restore previous umask immediately after bind.
            let previous = unsafe { libc::umask(0o177) };
            let bound = UnixListener::bind(&path);
            unsafe { libc::umask(previous) };
            let listener = bound?;
            let res = serve_listener(listener, agent.clone());
            if agent.is_shutting_down() {
                poweroff_if_pid1();
            }
            res
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_agent_mode_supports_pid1_vsock_env_unix_socket_and_read_file() {
        // PID 1 with no args defaults to vsock port 5000 + init mounts.
        assert_eq!(
            parse_agent_mode(&[], None, None, 1).unwrap(),
            AgentMode::Vsock {
                port: DEFAULT_VSOCK_PORT,
                init_mounts: true,
            }
        );
        // Non-PID-1 with --init defaults to vsock port 5000 + init mounts.
        assert_eq!(
            parse_agent_mode(&os_args(&["--init"]), None, None, 42).unwrap(),
            AgentMode::Vsock {
                port: DEFAULT_VSOCK_PORT,
                init_mounts: true,
            }
        );
        // Env HACK_AGENT_VSOCK_PORT + HACK_AGENT_INIT=1.
        assert_eq!(
            parse_agent_mode(&[], Some("5123"), Some("1"), 42).unwrap(),
            AgentMode::Vsock {
                port: 5123,
                init_mounts: true,
            }
        );
        // Explicit --vsock-port flag overrides env.
        assert_eq!(
            parse_agent_mode(&os_args(&["--vsock-port", "6000"]), Some("5000"), None, 42).unwrap(),
            AgentMode::Vsock {
                port: 6000,
                init_mounts: false,
            }
        );
        // Backward-compatible positional Unix socket path.
        assert_eq!(
            parse_agent_mode(&os_args(&["/run/hack/agent.sock"]), None, None, 42).unwrap(),
            AgentMode::UnixSocket {
                path: PathBuf::from("/run/hack/agent.sock"),
                init_mounts: false,
            }
        );
        // --read-file helper mode.
        assert_eq!(
            parse_agent_mode(
                &os_args(&["--read-file", "/mnt/erofs/hello.txt"]),
                None,
                None,
                42
            )
            .unwrap(),
            AgentMode::ReadFile {
                path: PathBuf::from("/mnt/erofs/hello.txt"),
            }
        );
        // Reject invalid ports and missing args.
        assert!(parse_agent_mode(&[], None, None, 42).is_err());
        assert!(parse_agent_mode(&os_args(&["--vsock-port", "0"]), None, None, 42).is_err());
        assert!(parse_agent_mode(&os_args(&["--read-file"]), None, None, 42).is_err());
    }

    #[test]
    fn read_bounded_guest_file_reads_valid_file_and_rejects_traversal() {
        let dir =
            std::env::temp_dir().join(format!("hack-vm-agent-readfile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("probe.txt");
        fs::write(&file, b"hello-erofs-probe").unwrap();

        let bytes = read_bounded_guest_file(&file).unwrap();
        assert_eq!(bytes, b"hello-erofs-probe");
        assert!(read_bounded_guest_file(Path::new("relative/path")).is_err());
        assert!(read_bounded_guest_file(Path::new("/tmp/../etc/passwd")).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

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

    struct SettlingContainerOps {
        remaining_failures: AtomicUsize,
    }

    impl SettlingContainerOps {
        fn new(failures_before_settle: usize) -> Self {
            Self {
                remaining_failures: AtomicUsize::new(failures_before_settle),
            }
        }
    }

    impl ContainerOps for SettlingContainerOps {
        fn run_container(
            &self,
            _input: &ContainerRunInput,
        ) -> io::Result<container::ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }

        fn stop_all_containers(&self) -> bool {
            let mut cur = self.remaining_failures.load(Ordering::Acquire);
            while cur > 0 {
                match self.remaining_failures.compare_exchange_weak(
                    cur,
                    cur - 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return false,
                    Err(next) => cur = next,
                }
            }
            true
        }
    }

    #[test]
    fn shutdown_returns_unknown_when_container_cleanup_does_not_settle() {
        let system = Arc::new(TestSystemOps {
            proc_root: PathBuf::from("/proc"),
        });

        let stuck_agent = Agent::new(
            "boot-1".into(),
            "inc-1".into(),
            "6.12.0".into(),
            system.clone(),
        )
        .with_containers(Arc::new(SettlingContainerOps::new(1)));
        assert_eq!(
            stuck_agent.dispatch(Request::Shutdown { sync_first: false }),
            Response::Unknown {}
        );
        // Workload admission remains closed while retryable Shutdown succeeds once settled.
        assert_eq!(
            stuck_agent.dispatch(Request::List {}),
            Response::Conflict {}
        );
        assert_eq!(
            stuck_agent.dispatch(Request::Shutdown { sync_first: false }),
            Response::ShuttingDown {}
        );
        // Subsequent Shutdown after completion is rejected cleanly.
        assert_eq!(
            stuck_agent.dispatch(Request::Shutdown { sync_first: false }),
            Response::Conflict {}
        );

        let clean_agent = Agent::new("boot-1".into(), "inc-2".into(), "6.12.0".into(), system)
            .with_containers(Arc::new(SettlingContainerOps::new(0)));
        assert_eq!(
            clean_agent.dispatch(Request::Shutdown { sync_first: false }),
            Response::ShuttingDown {}
        );
    }

    #[test]
    fn shutdown_retry_over_listener_succeeds_after_initial_unsettled_cleanup() {
        let sock_dir = PathBuf::from(format!("/tmp/hva-rs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&sock_dir);
        fs::create_dir_all(&sock_dir).unwrap();
        let sock_path = sock_dir.join("a.sock");

        let system = Arc::new(TestSystemOps {
            proc_root: PathBuf::from("/proc"),
        });
        let agent = Arc::new(
            Agent::new(
                "12345678-0000-4000-a000-000000000011".into(),
                "12345678-0000-4000-a000-000000000012".into(),
                "6.12.0".into(),
                system,
            )
            .with_containers(Arc::new(SettlingContainerOps::new(1))),
        );
        let listener = UnixListener::bind(&sock_path).unwrap();
        let server_agent = agent.clone();
        let server = thread::spawn(move || serve_listener(listener, server_agent));

        let call_over_new_conn = |requests: &[Request]| -> Vec<Response> {
            let stream = UnixStream::connect(&sock_path).unwrap();
            let mut io = FdExchange {
                fd: stream.as_fd(),
                deadline: Instant::now() + Duration::from_secs(2),
                shutdown: None,
            };
            write_frame(
                &mut io,
                0,
                true,
                &Request::Hello {
                    min: 1,
                    max: 2,
                    capabilities: AGENT_CAPABILITIES,
                },
            )
            .unwrap();
            let welcome: Frame<Response> = read_frame(&mut io).unwrap();
            assert!(matches!(welcome.message, Response::Welcome { .. }));
            let mut replies = Vec::with_capacity(requests.len());
            for (idx, req) in requests.iter().enumerate() {
                let ch = u32::try_from(idx + 1).unwrap();
                write_frame(&mut io, ch, true, req).unwrap();
                let resp: Frame<Response> = read_frame(&mut io).unwrap();
                replies.push(resp.message);
            }
            replies
        };

        // 1. First Shutdown fails to settle -> returns Unknown, listener stays alive.
        assert_eq!(
            call_over_new_conn(&[Request::Shutdown { sync_first: false }]),
            vec![Response::Unknown {}]
        );

        // 2. A fresh client connection is accepted; workload requests stay closed (Conflict),
        //    while retrying Shutdown settles cleanly and shuts down the listener.
        assert_eq!(
            call_over_new_conn(&[Request::List {}, Request::Shutdown { sync_first: false }]),
            vec![Response::Conflict {}, Response::ShuttingDown {}]
        );

        server.join().unwrap().unwrap();
        assert!(agent.is_shutting_down());
        let _ = fs::remove_dir_all(&sock_dir);
    }
}
