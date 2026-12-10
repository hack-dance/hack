//! Native Unix socket ↔ vsock bridging with race-free permissions (`CAP_SOCKETS`).
//!
//! Creates mounted Unix domain sockets inside an owner-only (`0o700`) staging directory,
//! applies the validated permission mode (`0o600..=0o770`, never world-accessible), and
//! atomically renames the socket into place so no `0777` window ever exists.
use hack_vm_protocol::Response;
use std::{
    collections::HashMap,
    fs::{self, DirBuilder, Permissions},
    io,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns true iff `mode` is in `0o600..=0o770`, grants owner `rw`, and has no world/special bits.
pub const fn is_valid_socket_mode(mode: u32) -> bool {
    (mode & 0o600) == 0o600 && (mode & !0o770) == 0
}

/// Atomically bind a Unix domain socket at `guest_path` with exact validated `mode`.
///
/// Binds inside an owner-only (`0o700`) sibling staging directory, calls `chmod` to `mode`,
/// verifies the resulting mode, and atomically renames into place so no other user can ever
/// observe an overly permissive (`0777` / umask-dependent) socket inode.
pub fn atomic_bind_unix_listener(guest_path: &Path, mode: u32) -> io::Result<UnixListener> {
    if !is_valid_socket_mode(mode) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    match fs::symlink_metadata(guest_path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "target exists and is not a Unix socket",
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let parent = guest_path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    if !parent.as_os_str().is_empty() && !parent.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }

    let seq = NEXT_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = parent.join(format!(".hs-{}-{seq}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&stage_dir)?;
    let stage_sock = stage_dir.join("s");

    let bound = (|| -> io::Result<UnixListener> {
        let listener = UnixListener::bind(&stage_sock)?;
        fs::set_permissions(&stage_sock, Permissions::from_mode(mode))?;
        let actual = fs::symlink_metadata(&stage_sock)?.mode() & 0o777;
        if actual != mode {
            return Err(io::Error::other("socket mode verification failed"));
        }
        fs::rename(&stage_sock, guest_path)?;
        Ok(listener)
    })();

    if bound.is_err() {
        let _ = fs::remove_file(&stage_sock);
    }
    let _ = fs::remove_dir(&stage_dir);
    bound
}

/// Remove a Unix domain socket at `guest_path`, refusing to unlink non-socket files.
pub fn remove_unix_socket_file(guest_path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(guest_path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "target exists and is not a Unix socket",
                ));
            }
            fs::remove_file(guest_path)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Active socket bridge handle that cleanly terminates its background worker on `stop`/drop.
pub trait SocketBridge: Send {
    /// Signal the bridge listener loop to exit and join its worker thread.
    fn stop(&mut self);
}

/// Operating-system boundary for `CAP_SOCKETS` vsock ↔ Unix socket bridging.
pub trait SocketOps: Send + Sync {
    /// Expose a guest Unix socket at `guest_path` to the host over `vsock_port`.
    fn expose_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>>;

    /// Mount a host service on `vsock_port` as a guest Unix socket at `guest_path` with `mode`.
    fn mount_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>>;

    /// Remove a Unix socket path safely (refusing non-sockets).
    fn remove_socket_file(&self, guest_path: &Path) -> io::Result<()> {
        remove_unix_socket_file(guest_path)
    }
}

struct ManagedBridge {
    bridge: Box<dyn SocketBridge>,
    owns_socket_file: bool,
}

#[derive(Default)]
struct SocketRegistry {
    closed: bool,
    bridges: HashMap<PathBuf, ManagedBridge>,
}

/// Thread-safe registry of active guest socket bridges.
pub struct SocketManager {
    ops: Arc<dyn SocketOps>,
    registry: Mutex<SocketRegistry>,
}

impl SocketManager {
    /// Construct a new socket manager backed by `ops`.
    pub fn new(ops: Arc<dyn SocketOps>) -> Self {
        Self {
            ops,
            registry: Mutex::default(),
        }
    }

    /// Close socket bridge admission immediately so no new bridges can be registered.
    pub fn close_admission(&self) {
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reg.closed = true;
    }

    /// Handle `Request::ExposeUnixSocket`.
    pub fn expose(&self, guest_path: &str, vsock_port: u32, mode: u32) -> Response {
        if !guest_path.starts_with('/')
            || vsock_port == 0
            || vsock_port == u32::MAX
            || !is_valid_socket_mode(mode)
        {
            return Response::Invalid {};
        }
        let path = PathBuf::from(guest_path);
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if reg.closed || reg.bridges.contains_key(&path) {
            return Response::Conflict {};
        }
        match self.ops.expose_unix_socket(&path, vsock_port, mode) {
            Ok(bridge) => {
                reg.bridges.insert(
                    path,
                    ManagedBridge {
                        bridge,
                        owns_socket_file: false,
                    },
                );
                Response::SocketReady {
                    guest_path: guest_path.to_owned(),
                    mode,
                }
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Response::Invalid {},
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Response::Conflict {},
            Err(_) => Response::Unknown {},
        }
    }

    /// Handle `Request::MountUnixSocket`.
    pub fn mount(&self, guest_path: &str, vsock_port: u32, mode: u32) -> Response {
        if !guest_path.starts_with('/')
            || vsock_port == 0
            || vsock_port == u32::MAX
            || !is_valid_socket_mode(mode)
        {
            return Response::Invalid {};
        }
        let path = PathBuf::from(guest_path);
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if reg.closed || reg.bridges.contains_key(&path) {
            return Response::Conflict {};
        }
        match self.ops.mount_unix_socket(&path, vsock_port, mode) {
            Ok(bridge) => {
                reg.bridges.insert(
                    path,
                    ManagedBridge {
                        bridge,
                        owns_socket_file: true,
                    },
                );
                Response::SocketReady {
                    guest_path: guest_path.to_owned(),
                    mode,
                }
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Response::Invalid {},
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Response::Conflict {},
            Err(_) => Response::Unknown {},
        }
    }

    /// Handle `Request::RemoveSocket`.
    pub fn remove(&self, guest_path: &str) -> Response {
        if !guest_path.starts_with('/') {
            return Response::Invalid {};
        }
        let path = PathBuf::from(guest_path);
        let removed = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bridges
            .remove(&path);
        if let Some(mut managed) = removed {
            managed.bridge.stop();
            if managed.owns_socket_file {
                return match self.ops.remove_socket_file(&path) {
                    Ok(()) => Response::Ack {},
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Response::Conflict {},
                    Err(_) => Response::Unknown {},
                };
            }
            return Response::Ack {};
        }
        match self.ops.remove_socket_file(&path) {
            Ok(()) => Response::Ack {},
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Response::Conflict {},
            Err(_) => Response::Unknown {},
        }
    }

    /// Stop all active socket bridges and clean up agent-owned mounted socket files on shutdown.
    pub fn stop_all(&self) {
        let mut drained: Vec<(PathBuf, ManagedBridge)> = {
            let mut reg = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            reg.closed = true;
            reg.bridges.drain().collect()
        };
        for (path, mut managed) in drained.drain(..) {
            managed.bridge.stop();
            if managed.owns_socket_file {
                let _ = self.ops.remove_socket_file(&path);
            }
        }
    }
}

/// Production OS implementation of [`SocketOps`] using Linux `AF_VSOCK` + `AF_UNIX`.
#[derive(Debug, Default)]
pub struct OsSocketOps;

#[cfg(any(target_os = "linux", test))]
const RELAY_BUF_SIZE: usize = 65_536;

/// Returns true iff poll readiness warrants driving the `src -> dst` relay direction:
/// either `src` is readable/hung up/errored, or `dst` is writable/errored while bytes are buffered.
#[cfg(any(target_os = "linux", test))]
const fn should_step_direction(
    src_revents: libc::c_short,
    dst_revents: libc::c_short,
    has_buffered: bool,
) -> bool {
    let src_ready =
        (src_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0;
    let dst_ready = has_buffered
        && (dst_revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0;
    src_ready || dst_ready
}

#[cfg(target_os = "linux")]
mod linux_vsock {
    use super::*;
    use std::{
        os::{
            fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
            unix::net::UnixStream,
        },
        sync::atomic::{AtomicBool, AtomicUsize},
        thread::{self, JoinHandle},
    };

    const MAX_BRIDGE_PEERS: usize = 256;

    /// Nonblocking Linux `eventfd` used to wake idle `poll(2)` loops immediately on stop
    /// instead of waking every 50–100ms while idle.
    struct WakeFd(OwnedFd);

    impl WakeFd {
        fn new() -> io::Result<Self> {
            // SAFETY: `eventfd(2)` creates a fresh nonblocking cloexec descriptor.
            let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `raw` is a newly created valid fd owned exclusively here.
            Ok(Self(unsafe { OwnedFd::from_raw_fd(raw) }))
        }

        fn as_raw_fd(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        fn signal(&self) {
            let val: u64 = 1;
            // SAFETY: `self.0` is a live eventfd and `val` is an 8-byte u64.
            unsafe {
                let _ = libc::write(
                    self.0.as_raw_fd(),
                    (&val as *const u64).cast(),
                    std::mem::size_of::<u64>(),
                );
            }
        }
    }

    pub struct ThreadBridge {
        stop: Arc<AtomicBool>,
        wake: Arc<WakeFd>,
        handle: Option<JoinHandle<()>>,
    }

    impl SocketBridge for ThreadBridge {
        fn stop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.wake.signal();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for ThreadBridge {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn set_nonblocking(fd: RawFd) -> io::Result<()> {
        // SAFETY: `fd` is a live file descriptor owned by the caller.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a live file descriptor and O_NONBLOCK is a valid status flag.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn connect_vsock_host(port: u32) -> io::Result<OwnedFd> {
        // SAFETY: `socket(2)` creates a fresh AF_VSOCK stream socket.
        let raw =
            unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a valid newly created fd exclusively owned here.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `sockaddr_vm` is a C POD struct valid when zero-initialized.
        let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        addr.svm_port = port;
        addr.svm_cid = libc::VMADDR_CID_HOST;
        // SAFETY: `fd` is live and `addr` has size `size_of::<sockaddr_vm>()`.
        let rc = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_vm).cast(),
                std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        set_nonblocking(fd.as_raw_fd())?;
        Ok(fd)
    }

    fn bind_vsock_listener(port: u32) -> io::Result<OwnedFd> {
        // SAFETY: `socket(2)` creates a fresh AF_VSOCK stream socket.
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
        // SAFETY: `raw` is a newly created fd owned exclusively by `fd`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `sockaddr_vm` is a C POD struct valid when zero-initialized.
        let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        addr.svm_port = port;
        addr.svm_cid = libc::VMADDR_CID_ANY;
        // SAFETY: `fd` is live and `addr` is initialized with matching length.
        if unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_vm).cast(),
                std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a bound stream socket.
        if unsafe { libc::listen(fd.as_raw_fd(), 128) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }

    /// Bidirectional nonblocking relay between `a` and `b`.
    /// Callers provide descriptors already marked `O_NONBLOCK` (e.g. via `accept4(SOCK_NONBLOCK)`).
    fn relay_fds(a: OwnedFd, b: OwnedFd, stop: &AtomicBool, wake: &WakeFd) {
        struct Half {
            buf: Box<[u8]>,
            start: usize,
            end: usize,
            eof: bool,
            shut: bool,
        }
        impl Half {
            fn new() -> Self {
                Self {
                    buf: vec![0u8; RELAY_BUF_SIZE].into_boxed_slice(),
                    start: 0,
                    end: 0,
                    eof: false,
                    shut: false,
                }
            }
            fn has_data(&self) -> bool {
                self.start < self.end
            }
        }

        let mut a_to_b = Half::new();
        let mut b_to_a = Half::new();

        while !stop.load(Ordering::Acquire) && !(a_to_b.shut && b_to_a.shut) {
            let a_events = (if !a_to_b.eof && !a_to_b.has_data() {
                libc::POLLIN
            } else {
                0
            }) | (if b_to_a.has_data() { libc::POLLOUT } else { 0 });
            let b_events = (if !b_to_a.eof && !b_to_a.has_data() {
                libc::POLLIN
            } else {
                0
            }) | (if a_to_b.has_data() { libc::POLLOUT } else { 0 });

            let mut pfds = [
                libc::pollfd {
                    fd: if a_events == 0 { -1 } else { a.as_raw_fd() },
                    events: a_events,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if b_events == 0 { -1 } else { b.as_raw_fd() },
                    events: b_events,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: All live descriptors are owned by `a`, `b`, and `wake` across `poll`.
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 3, -1) };
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if rc == 0 || (pfds[2].revents & libc::POLLIN) != 0 {
                continue;
            }

            let step = |src: RawFd, dst: RawFd, h: &mut Half| -> bool {
                if !h.eof && !h.has_data() {
                    // SAFETY: `h.buf` is a valid writable buffer; `src` is a live socket fd.
                    let n = unsafe {
                        libc::recv(
                            src,
                            h.buf.as_mut_ptr().cast(),
                            h.buf.len(),
                            libc::MSG_DONTWAIT,
                        )
                    };
                    if n > 0 {
                        h.start = 0;
                        h.end = n as usize;
                    } else if n == 0 {
                        h.eof = true;
                    } else {
                        let kind = io::Error::last_os_error().kind();
                        if !matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) {
                            return false;
                        }
                    }
                }
                if h.has_data() {
                    let slice = &h.buf[h.start..h.end];
                    // SAFETY: `slice` is valid readable memory; `dst` is a live socket fd.
                    let n = unsafe {
                        libc::send(
                            dst,
                            slice.as_ptr().cast(),
                            slice.len(),
                            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                        )
                    };
                    if n > 0 {
                        h.start += n as usize;
                        if h.start == h.end {
                            h.start = 0;
                            h.end = 0;
                        }
                    } else if n < 0 {
                        let kind = io::Error::last_os_error().kind();
                        if !matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) {
                            return false;
                        }
                    }
                }
                if h.eof && !h.has_data() && !h.shut {
                    // SAFETY: `dst` is a live socket fd.
                    unsafe {
                        libc::shutdown(dst, libc::SHUT_WR);
                    }
                    h.shut = true;
                }
                true
            };

            let step_a_to_b =
                should_step_direction(pfds[0].revents, pfds[1].revents, a_to_b.has_data());
            let step_b_to_a =
                should_step_direction(pfds[1].revents, pfds[0].revents, b_to_a.has_data());

            if (step_a_to_b && !step(a.as_raw_fd(), b.as_raw_fd(), &mut a_to_b))
                || (step_b_to_a && !step(b.as_raw_fd(), a.as_raw_fd(), &mut b_to_a))
            {
                break;
            }
        }
    }

    pub fn spawn_mount_bridge(
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        let listener = atomic_bind_unix_listener(guest_path, mode)?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = stop.clone();
        let wake = Arc::new(WakeFd::new()?);
        let wake_loop = wake.clone();
        let active = Arc::new(AtomicUsize::new(0));
        let handle = thread::Builder::new().spawn(move || {
            while !stop_loop.load(Ordering::Acquire) {
                let mut pfds = [
                    libc::pollfd {
                        fd: listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_loop.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `listener` and `wake_loop` own their fds across the poll call.
                let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                if ready <= 0 || (pfds[1].revents & libc::POLLIN) != 0 {
                    continue;
                }
                while !stop_loop.load(Ordering::Acquire) {
                    // SAFETY: `listener` is a live nonblocking listening socket; null peer addr is valid.
                    let raw = unsafe {
                        libc::accept4(
                            listener.as_raw_fd(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                        )
                    };
                    if raw < 0 {
                        let kind = io::Error::last_os_error().kind();
                        if kind == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    // SAFETY: `raw` is a newly accepted valid fd owned exclusively here.
                    let client_fd = unsafe { OwnedFd::from_raw_fd(raw) };
                    if active.load(Ordering::Relaxed) >= MAX_BRIDGE_PEERS {
                        continue;
                    }
                    active.fetch_add(1, Ordering::Relaxed);
                    let peers = active.clone();
                    let worker_stop = stop_loop.clone();
                    let worker_wake = wake_loop.clone();
                    if thread::Builder::new()
                        .spawn(move || {
                            if let Ok(upstream) = connect_vsock_host(vsock_port) {
                                relay_fds(client_fd, upstream, &worker_stop, &worker_wake);
                            }
                            peers.fetch_sub(1, Ordering::Relaxed);
                        })
                        .is_err()
                    {
                        active.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        })?;
        Ok(Box::new(ThreadBridge {
            stop,
            wake,
            handle: Some(handle),
        }))
    }

    pub fn spawn_expose_bridge(
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        match fs::symlink_metadata(guest_path) {
            Ok(meta) => {
                if !meta.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "target exists and is not a Unix socket",
                    ));
                }
                fs::set_permissions(guest_path, Permissions::from_mode(mode))?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let listener = bind_vsock_listener(vsock_port)?;
        let target = Arc::new(guest_path.to_path_buf());
        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = stop.clone();
        let wake = Arc::new(WakeFd::new()?);
        let wake_loop = wake.clone();
        let active = Arc::new(AtomicUsize::new(0));
        let handle = thread::Builder::new().spawn(move || {
            while !stop_loop.load(Ordering::Acquire) {
                let mut pfds = [
                    libc::pollfd {
                        fd: listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_loop.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `listener` and `wake_loop` own their fds across the poll call.
                let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                if ready <= 0 || (pfds[1].revents & libc::POLLIN) != 0 {
                    continue;
                }
                while !stop_loop.load(Ordering::Acquire) {
                    // SAFETY: `listener` is a live nonblocking listening socket; null addr is valid.
                    let raw = unsafe {
                        libc::accept4(
                            listener.as_raw_fd(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                        )
                    };
                    if raw < 0 {
                        let kind = io::Error::last_os_error().kind();
                        if kind == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    // SAFETY: `raw` is a newly accepted valid fd owned exclusively here.
                    let vsock_fd = unsafe { OwnedFd::from_raw_fd(raw) };
                    if active.load(Ordering::Relaxed) >= MAX_BRIDGE_PEERS {
                        continue;
                    }
                    active.fetch_add(1, Ordering::Relaxed);
                    let peers = active.clone();
                    let worker_stop = stop_loop.clone();
                    let worker_wake = wake_loop.clone();
                    let worker_target = Arc::clone(&target);
                    if thread::Builder::new()
                        .spawn(move || {
                            if let Ok(unix_stream) = UnixStream::connect(worker_target.as_path())
                                && unix_stream.set_nonblocking(true).is_ok()
                            {
                                // SAFETY: `into_raw_fd` transfers exclusive ownership to `OwnedFd`.
                                let unix_fd =
                                    unsafe { OwnedFd::from_raw_fd(unix_stream.into_raw_fd()) };
                                relay_fds(vsock_fd, unix_fd, &worker_stop, &worker_wake);
                            }
                            peers.fetch_sub(1, Ordering::Relaxed);
                        })
                        .is_err()
                    {
                        active.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        })?;
        Ok(Box::new(ThreadBridge {
            stop,
            wake,
            handle: Some(handle),
        }))
    }
}

impl SocketOps for OsSocketOps {
    #[cfg(target_os = "linux")]
    fn expose_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        linux_vsock::spawn_expose_bridge(guest_path, vsock_port, mode)
    }

    #[cfg(not(target_os = "linux"))]
    fn expose_unix_socket(
        &self,
        _guest_path: &Path,
        _vsock_port: u32,
        _mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    #[cfg(target_os = "linux")]
    fn mount_unix_socket(
        &self,
        guest_path: &Path,
        vsock_port: u32,
        mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        linux_vsock::spawn_mount_bridge(guest_path, vsock_port, mode)
    }

    #[cfg(not(target_os = "linux"))]
    fn mount_unix_socket(
        &self,
        _guest_path: &Path,
        _vsock_port: u32,
        _mode: u32,
    ) -> io::Result<Box<dyn SocketBridge>> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn atomic_bind_enforces_exact_mode_and_refuses_non_sockets_and_world_modes() {
        let dir = std::env::temp_dir().join(format!("hva-sock-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Reject world-writable / world-readable / under-privileged modes.
        for bad in [0o000, 0o400, 0o602, 0o644, 0o666, 0o755, 0o777, 0o4600] {
            assert!(!is_valid_socket_mode(bad));
            let err = atomic_bind_unix_listener(&dir.join("bad.sock"), bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        // Bind with 0o600 and 0o660 and confirm exact permissions + connectability.
        for (name, mode) in [("a.sock", 0o600u32), ("b.sock", 0o660u32)] {
            let path = dir.join(name);
            let listener = atomic_bind_unix_listener(&path, mode).unwrap();
            let meta = fs::symlink_metadata(&path).unwrap();
            assert!(meta.file_type().is_socket());
            assert_eq!(meta.mode() & 0o777, mode);
            assert_eq!(meta.mode() & 0o007, 0);
            let _client = UnixStream::connect(&path).unwrap();
            drop(listener);
            remove_unix_socket_file(&path).unwrap();
            assert!(!path.exists());
        }

        // Never overwrite or remove a regular file.
        let regular = dir.join("not-a-socket");
        fs::write(&regular, b"keep").unwrap();
        assert_eq!(
            atomic_bind_unix_listener(&regular, 0o600)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            remove_unix_socket_file(&regular).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(&regular).unwrap(), "keep");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relay_direction_predicate_skips_idle_direction() {
        assert_eq!(RELAY_BUF_SIZE, 65_536);
        // Idle direction with no revents is skipped (avoids failing MSG_DONTWAIT recv).
        assert!(!should_step_direction(0, 0, false));
        // Writable destination alone does not trigger a step unless bytes are buffered.
        assert!(!should_step_direction(0, libc::POLLOUT, false));
        assert!(should_step_direction(0, libc::POLLOUT, true));
        // Readable/hangup/error source always triggers a step.
        assert!(should_step_direction(libc::POLLIN, 0, false));
        assert!(should_step_direction(libc::POLLHUP, 0, false));
        assert!(should_step_direction(libc::POLLERR, 0, false));
        // Destination error triggers flush/teardown when buffered bytes are pending.
        assert!(should_step_direction(0, libc::POLLERR, true));
        assert!(!should_step_direction(0, libc::POLLERR, false));
    }
}
