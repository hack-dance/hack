//! Guest `AF_VSOCK` to loopback TCP (`127.0.0.1:<guest_port>`) forwarding (`CAP_SOCKETS`).
//!
//! Enables host-side proxies to reach TCP services running inside guest containers
//! (which share the guest loopback network namespace) over dedicated `AF_VSOCK` ports
//! without TAP/slirp/gvproxy overhead.
use hack_vm_protocol::Response;
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

/// Minimum allowed `AF_VSOCK` port for TCP forwarding (unprivileged range).
pub const MIN_FORWARD_VSOCK_PORT: u32 = 1024;
/// Maximum allowed `AF_VSOCK` port for TCP forwarding.
pub const MAX_FORWARD_VSOCK_PORT: u32 = 65_535;
/// Reserved guest agent control-plane `AF_VSOCK` port (cannot be used for TCP forwarding).
pub const CONTROL_VSOCK_PORT: u32 = 5000;
/// Maximum concurrent active TCP forwarders managed by the agent.
pub const MAX_PORT_FORWARDS: usize = 32;

/// Returns true iff `vsock_port` is within `1024..=65535` and not the reserved control port `5000`.
pub const fn is_valid_forward_vsock_port(vsock_port: u32) -> bool {
    vsock_port >= MIN_FORWARD_VSOCK_PORT
        && vsock_port <= MAX_FORWARD_VSOCK_PORT
        && vsock_port != CONTROL_VSOCK_PORT
}

/// Returns true iff `guest_port` is a valid non-zero TCP port.
pub const fn is_valid_guest_port(guest_port: u16) -> bool {
    guest_port > 0
}

/// Active TCP forwarder handle that stops its accept loop and joins its worker thread on `stop`/drop.
pub trait PortForwardHandle: Send {
    /// Signal the forwarder loop to terminate and wait for clean shutdown.
    fn stop(&mut self);
}

/// Operating-system boundary for `AF_VSOCK` -> `127.0.0.1:<guest_port>` TCP forwarding.
pub trait PortForwardOps: Send + Sync {
    /// Bind a listener on `vsock_port` and forward accepted connections to `127.0.0.1:<guest_port>`.
    fn start_forward(
        &self,
        vsock_port: u32,
        guest_port: u16,
    ) -> io::Result<Box<dyn PortForwardHandle>>;
}

struct ManagedForward {
    handle: Box<dyn PortForwardHandle>,
}

#[derive(Default)]
struct PortForwardRegistry {
    closed: bool,
    forwards: HashMap<u32, ManagedForward>,
}

/// Thread-safe registry of active guest `AF_VSOCK` -> loopback TCP forwarders.
pub struct PortForwardManager {
    ops: Arc<dyn PortForwardOps>,
    registry: Mutex<PortForwardRegistry>,
}

impl PortForwardManager {
    /// Construct a new port-forward manager backed by `ops`.
    pub fn new(ops: Arc<dyn PortForwardOps>) -> Self {
        Self {
            ops,
            registry: Mutex::default(),
        }
    }

    /// Close TCP forwarder admission immediately so no new forwarders can be registered.
    pub fn close_admission(&self) {
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reg.closed = true;
    }

    /// Handle `Request::TcpForwardStart`.
    pub fn start(&self, vsock_port: u32, guest_port: u16) -> Response {
        if !is_valid_forward_vsock_port(vsock_port) || !is_valid_guest_port(guest_port) {
            return Response::Invalid {};
        }
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if reg.closed || reg.forwards.contains_key(&vsock_port) {
            return Response::Conflict {};
        }
        if reg.forwards.len() >= MAX_PORT_FORWARDS {
            return Response::Full {};
        }
        match self.ops.start_forward(vsock_port, guest_port) {
            Ok(handle) => {
                reg.forwards.insert(vsock_port, ManagedForward { handle });
                Response::TcpForwardStarted {
                    vsock_port,
                    guest_port,
                    active: true,
                }
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Response::Invalid {},
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::AddrInUse
                ) =>
            {
                Response::Conflict {}
            }
            Err(_) => Response::Unknown {},
        }
    }

    /// Handle `Request::TcpForwardStop`.
    pub fn stop(&self, vsock_port: u32) -> Response {
        if !is_valid_forward_vsock_port(vsock_port) {
            return Response::Invalid {};
        }
        let removed = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .forwards
            .remove(&vsock_port);
        if let Some(mut managed) = removed {
            managed.handle.stop();
            Response::TcpForwardStopped {
                vsock_port,
                stopped: true,
            }
        } else {
            Response::TcpForwardStopped {
                vsock_port,
                stopped: false,
            }
        }
    }

    /// Stop all active TCP forwarders on agent shutdown.
    pub fn stop_all(&self) {
        let mut drained: Vec<(u32, ManagedForward)> = {
            let mut reg = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            reg.closed = true;
            reg.forwards.drain().collect()
        };
        for (_, mut managed) in drained.drain(..) {
            managed.handle.stop();
        }
    }
}

/// Production OS implementation of [`PortForwardOps`] using Linux `AF_VSOCK` + `127.0.0.1` TCP.
#[derive(Debug, Default)]
pub struct OsPortForwardOps;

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
mod linux_forward {
    use super::*;
    use std::{
        net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
        os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        thread::{self, JoinHandle},
        time::Duration,
    };

    const MAX_FORWARD_PEERS: usize = 64;
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

    /// Nonblocking Linux `eventfd` used to wake idle `poll(2)` loops immediately on stop
    /// instead of waking every 25–50ms while idle.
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

    pub struct ThreadForwardHandle {
        stop: Arc<AtomicBool>,
        wake: Arc<WakeFd>,
        handle: Option<JoinHandle<()>>,
    }

    impl PortForwardHandle for ThreadForwardHandle {
        fn stop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.wake.signal();
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for ThreadForwardHandle {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn bind_vsock_listener(port: u32) -> io::Result<OwnedFd> {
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
        // SAFETY: `raw` is a newly created valid fd owned exclusively by `fd`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: `sockaddr_vm` is a C POD struct valid when zero-initialized.
        let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        addr.svm_port = port;
        addr.svm_cid = libc::VMADDR_CID_ANY;
        // SAFETY: `fd` is live and `addr` has matching byte size.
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
        // SAFETY: `fd` is a bound listening socket.
        if unsafe { libc::listen(fd.as_raw_fd(), 64) } != 0 {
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
            // SAFETY: All three live descriptors remain owned by `a`, `b`, and `wake` across `poll`.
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
                    // SAFETY: `h.buf` is valid writable memory and `src` is a live socket fd.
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
                    // SAFETY: `slice` is valid readable memory and `dst` is a live socket fd.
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
                        let _ = libc::shutdown(dst, libc::SHUT_WR);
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

    pub fn spawn_tcp_forwarder(
        vsock_port: u32,
        guest_port: u16,
    ) -> io::Result<Box<dyn PortForwardHandle>> {
        let listener = bind_vsock_listener(vsock_port)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = stop.clone();
        let wake = Arc::new(WakeFd::new()?);
        let wake_loop = wake.clone();
        let active = Arc::new(AtomicUsize::new(0));
        let target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, guest_port));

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
                // SAFETY: `listener` and `wake_loop` own their fds across `poll`.
                let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                if ready <= 0 || (pfds[1].revents & libc::POLLIN) != 0 {
                    continue;
                }
                while !stop_loop.load(Ordering::Acquire) {
                    // SAFETY: `listener` is a live listening AF_VSOCK socket; null peer addr is valid.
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
                    // SAFETY: `raw` is a newly accepted valid fd owned exclusively by `vsock_fd`.
                    let vsock_fd = unsafe { OwnedFd::from_raw_fd(raw) };
                    if active.load(Ordering::Relaxed) >= MAX_FORWARD_PEERS {
                        continue;
                    }
                    active.fetch_add(1, Ordering::AcqRel);
                    let peers = active.clone();
                    let worker_stop = stop_loop.clone();
                    let worker_wake = wake_loop.clone();
                    if thread::Builder::new()
                        .spawn(move || {
                            if let Ok(tcp) = TcpStream::connect_timeout(&target, CONNECT_TIMEOUT) {
                                let _ = tcp.set_nodelay(true);
                                if tcp.set_nonblocking(true).is_ok() {
                                    // SAFETY: `into_raw_fd` transfers exclusive ownership to `OwnedFd`.
                                    let tcp_fd = unsafe { OwnedFd::from_raw_fd(tcp.into_raw_fd()) };
                                    relay_fds(vsock_fd, tcp_fd, &worker_stop, &worker_wake);
                                }
                            }
                            peers.fetch_sub(1, Ordering::AcqRel);
                        })
                        .is_err()
                    {
                        active.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            }
        })?;

        Ok(Box::new(ThreadForwardHandle {
            stop,
            wake,
            handle: Some(handle),
        }))
    }
}

impl PortForwardOps for OsPortForwardOps {
    #[cfg(target_os = "linux")]
    fn start_forward(
        &self,
        vsock_port: u32,
        guest_port: u16,
    ) -> io::Result<Box<dyn PortForwardHandle>> {
        linux_forward::spawn_tcp_forwarder(vsock_port, guest_port)
    }

    #[cfg(not(target_os = "linux"))]
    fn start_forward(
        &self,
        _vsock_port: u32,
        _guest_port: u16,
    ) -> io::Result<Box<dyn PortForwardHandle>> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockForwardHandle {
        stops: Arc<AtomicUsize>,
    }

    impl PortForwardHandle for MockForwardHandle {
        fn stop(&mut self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct MockPortForwardOps {
        started: Mutex<Vec<(u32, u16)>>,
        stops: Arc<AtomicUsize>,
    }

    impl MockPortForwardOps {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                started: Mutex::new(Vec::new()),
                stops: Arc::new(AtomicUsize::new(0)),
            })
        }
    }

    impl PortForwardOps for MockPortForwardOps {
        fn start_forward(
            &self,
            vsock_port: u32,
            guest_port: u16,
        ) -> io::Result<Box<dyn PortForwardHandle>> {
            self.started.lock().unwrap().push((vsock_port, guest_port));
            Ok(Box::new(MockForwardHandle {
                stops: self.stops.clone(),
            }))
        }
    }

    #[test]
    fn validates_forward_ports_and_manages_lifecycle() {
        assert!(!is_valid_forward_vsock_port(0));
        assert!(!is_valid_forward_vsock_port(1023));
        assert!(!is_valid_forward_vsock_port(5000));
        assert!(!is_valid_forward_vsock_port(65_536));
        assert!(is_valid_forward_vsock_port(1024));
        assert!(is_valid_forward_vsock_port(5001));
        assert!(is_valid_forward_vsock_port(8080));
        assert!(is_valid_forward_vsock_port(65_535));
        assert!(!is_valid_guest_port(0));
        assert!(is_valid_guest_port(80));

        let ops = MockPortForwardOps::new();
        let mgr = PortForwardManager::new(ops.clone());

        assert_eq!(mgr.start(5000, 8080), Response::Invalid {});
        assert_eq!(mgr.start(8080, 0), Response::Invalid {});
        assert_eq!(mgr.stop(5000), Response::Invalid {});

        assert_eq!(
            mgr.start(5100, 8080),
            Response::TcpForwardStarted {
                vsock_port: 5100,
                guest_port: 8080,
                active: true,
            }
        );
        // Duplicate start on same vsock port conflicts.
        assert_eq!(mgr.start(5100, 8081), Response::Conflict {});

        // Stopping an active forwarder returns stopped=true and invokes handle.stop().
        assert_eq!(
            mgr.stop(5100),
            Response::TcpForwardStopped {
                vsock_port: 5100,
                stopped: true,
            }
        );
        assert_eq!(ops.stops.load(Ordering::SeqCst), 1);

        // Idempotent second stop returns stopped=false.
        assert_eq!(
            mgr.stop(5100),
            Response::TcpForwardStopped {
                vsock_port: 5100,
                stopped: false,
            }
        );

        // Starting up to capacity and calling stop_all cleans up every handle.
        for idx in 0..MAX_PORT_FORWARDS {
            let port = 6000 + idx as u32;
            assert!(matches!(
                mgr.start(port, 8080),
                Response::TcpForwardStarted { active: true, .. }
            ));
        }
        assert_eq!(mgr.start(7000, 8080), Response::Full {});

        mgr.stop_all();
        assert_eq!(ops.stops.load(Ordering::SeqCst), 1 + MAX_PORT_FORWARDS);
    }

    #[test]
    fn relay_direction_predicate_skips_idle_direction() {
        assert_eq!(RELAY_BUF_SIZE, 65_536);
        assert!(!should_step_direction(0, 0, false));
        assert!(!should_step_direction(0, libc::POLLOUT, false));
        assert!(should_step_direction(0, libc::POLLOUT, true));
        assert!(should_step_direction(libc::POLLIN, 0, false));
        assert!(should_step_direction(libc::POLLHUP, 0, false));
        assert!(should_step_direction(libc::POLLERR, 0, false));
        assert!(should_step_direction(0, libc::POLLERR, true));
        assert!(!should_step_direction(0, libc::POLLERR, false));
    }
}
