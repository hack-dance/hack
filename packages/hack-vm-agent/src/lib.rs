//! Guest agent library implementing v1 job supervision and the full v2 control plane
//! (`CAP_BOOTSTRAP`, `CAP_DAEMON`, `CAP_SOCKETS`, `CAP_MEMORY`, `CAP_POWER`, `CAP_FS_NOTIFY`).
pub mod bootstrap;
pub mod daemon;
pub mod fs_notify;
pub mod jobs;
pub mod memory;
pub mod power;
pub mod sockets;
pub mod system;

use bootstrap::{BootstrapOps, OsBootstrap};
use daemon::{DaemonManager, DaemonOps, OsDaemonOps};
use fs_notify::{FsNotifyOps, OsFsNotify};
use hack_vm_protocol::{
    ALL_CAPABILITIES, Frame, Handle, MAX_FRAME, MAX_JOBS, Request, Response, client::Exchange,
    negotiate, read_frame, write_frame,
};
use jobs::Job;
use sockets::{OsSocketOps, SocketManager, SocketOps};
use std::{
    collections::HashMap,
    fs, io,
    os::{
        fd::AsRawFd,
        unix::{
            fs::MetadataExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::PathBuf,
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

#[derive(Default)]
struct Registry {
    admitted: Option<u128>,
    live: HashMap<String, Option<Job>>,
}

/// Stateful guest agent handling command executions and v2 native system capabilities.
pub struct Agent {
    boot: String,
    incarnation: String,
    kernel: String,
    jobs: Mutex<Registry>,
    work: Condvar,
    shutdown: AtomicBool,
    system: Arc<dyn SystemOps>,
    bootstrap: Arc<dyn BootstrapOps>,
    daemons: DaemonManager,
    sockets: SocketManager,
    fs_notify: Arc<dyn FsNotifyOps>,
    mounts: Mutex<HashMap<String, PathBuf>>,
}

impl Agent {
    /// Construct an agent with explicit guest identity and injectable [`SystemOps`].
    ///
    /// Other v2 capability boundaries default to their production OS implementations and can
    /// be overridden with [`Self::with_bootstrap`], [`Self::with_daemons`],
    /// [`Self::with_sockets`], and [`Self::with_fs_notify`].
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
            shutdown: AtomicBool::new(false),
            system,
            bootstrap: Arc::new(OsBootstrap),
            daemons: DaemonManager::new(Arc::new(OsDaemonOps)),
            sockets: SocketManager::new(Arc::new(OsSocketOps)),
            fs_notify: Arc::new(OsFsNotify::new(proc_root)),
            mounts: Mutex::default(),
        }
    }

    /// Override the [`BootstrapOps`] boundary (for tests or custom guest layouts).
    pub fn with_bootstrap(mut self, bootstrap: Arc<dyn BootstrapOps>) -> Self {
        self.bootstrap = bootstrap;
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

    /// Mark the agent as shutting down, wake the job supervisor, tear down active socket
    /// bridges and managed daemons, and invoke `SystemOps::on_shutdown`.
    pub fn trigger_shutdown(&self) {
        let already = {
            let _guard = self.jobs.lock().unwrap();
            self.shutdown.swap(true, Ordering::AcqRel)
        };
        self.work.notify_all();
        if !already {
            self.sockets.stop_all();
            self.daemons.stop_all();
            self.system.on_shutdown();
        }
    }

    /// Execute one already capability-checked request.
    pub fn dispatch(&self, req: Request) -> Response {
        use Request::*;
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
            Shutdown { sync_first } => {
                return power::prepare_shutdown(self.system.as_ref(), *sync_first);
            }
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
            if retired_or_live {
                return Response::Conflict {};
            }
            if jobs.live.len() >= usize::from(MAX_JOBS) {
                return Response::Full {};
            }
            jobs.admitted = Some(counter);
            jobs.live.insert(handle.id.clone(), None);
            drop(jobs);
            let job = Job::start(argv, env, cwd, stdin);
            let status = job.inspect();
            self.jobs.lock().unwrap().live.insert(handle.id, Some(job));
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

/// Serve a single accepted client stream until peer disconnect, protocol violation, or shutdown.
pub fn serve_connection(stream: UnixStream, agent: &Agent) {
    let mut io = Exchange {
        stream: &stream,
        deadline: Instant::now() + Duration::from_secs(10),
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
    io.deadline = Instant::now() + Duration::from_secs(10);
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
        io.deadline = Instant::now() + Duration::from_secs(10);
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

/// Run the supervisor thread and accept loop for `listener` until `Shutdown` is triggered.
pub fn serve_listener(listener: UnixListener, agent: Arc<Agent>) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let supervisor = agent.clone();
    let supervisor_handle = thread::Builder::new().spawn(move || {
        loop {
            let mut jobs = supervisor
                .work
                .wait_while(supervisor.jobs.lock().unwrap(), |registry| {
                    !supervisor.is_shutting_down()
                        && !registry.live.values().flatten().any(Job::needs_refresh)
                })
                .unwrap();
            if supervisor.is_shutting_down() {
                break;
            }
            for job in jobs.live.values_mut().flatten() {
                job.refresh();
            }
            drop(jobs);
            thread::sleep(Duration::from_millis(5));
        }
    })?;
    let peers = Arc::new(AtomicUsize::new(0));
    while !agent.is_shutting_down() {
        let mut pfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `listener` owns `pfd.fd` and `pfd` is a valid single-element array.
        let ready = unsafe { libc::poll(&mut pfd, 1, 50) };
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
        if peers.load(Ordering::Relaxed) >= 16 {
            continue;
        }
        peers.fetch_add(1, Ordering::Relaxed);
        let active = peers.clone();
        let agent = agent.clone();
        if thread::Builder::new()
            .spawn(move || {
                serve_connection(stream, &agent);
                active.fetch_sub(1, Ordering::Relaxed);
            })
            .is_err()
        {
            peers.fetch_sub(1, Ordering::Relaxed);
        }
    }
    agent.work.notify_all();
    let _ = supervisor_handle.join();
    Ok(())
}

/// Entrypoint for the production guest agent binary.
pub fn run() -> io::Result<()> {
    let socket = std::env::args_os()
        .nth(1)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let agent = Arc::new(Agent::from_proc(Arc::new(OsSystem))?);
    let parent = std::path::Path::new(&socket)
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?;
    let meta = fs::symlink_metadata(parent)?;
    // SAFETY: `geteuid(2)` takes no arguments and cannot fail.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Single-threaded startup. An inherited SIG_IGN would auto-reap children.
    // SAFETY: Setting SIGCHLD disposition to SIG_DFL is async-signal-safe at startup.
    if unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) } == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Single-threaded startup; restore previous umask immediately after bind.
    let previous = unsafe { libc::umask(0o177) };
    let bound = UnixListener::bind(&socket);
    unsafe { libc::umask(previous) };
    let listener = bound?;
    serve_listener(listener, agent)
}
