//! Zero-shell container runtime daemon supervision (`CAP_DAEMON`).
//!
//! Launches, observes, and gracefully quiesces `dockerd`, `containerd`, and `buildkitd`
//! directly via `execve` without `/bin/sh -c`, retaining owned child handles so PIDs are
//! never recycled before reaping.
use hack_vm_protocol::{DaemonKind, DaemonLifecycle, Response};
use std::{
    collections::HashMap,
    fs, io,
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Maximum allowed server-side `DaemonQuiesce` wait budget in milliseconds (`0..=60_000`).
///
/// Prevents a single request from occupying one of the agent's connection worker threads
/// indefinitely with an arbitrarily large `u32` timeout.
pub const MAX_DAEMON_QUIESCE_TIMEOUT_MS: u32 = 60_000;

/// Default grace period between `SIGTERM` and `SIGKILL` during `DaemonManager::stop_all`.
pub const DEFAULT_STOP_ALL_GRACE: Duration = Duration::from_millis(500);

/// Handle to one supervised guest daemon process.
///
/// Implementations retain child ownership until `try_wait` observes exit or `send_kill` reaps,
/// preventing signals from ever targeting a recycled PID.
pub trait DaemonProcess: Send {
    /// Positive OS process identifier of the daemon leader.
    fn pid(&self) -> u32;

    /// Non-blocking check returning `Ok(true)` once the daemon has exited and been reaped.
    fn try_wait(&mut self) -> io::Result<bool>;

    /// Deliver `SIGTERM` to the daemon process group.
    fn send_term(&mut self) -> io::Result<()>;

    /// Deliver `SIGKILL` to the daemon process group and reap the leader.
    fn send_kill(&mut self) -> io::Result<()>;
}

/// Operating-system boundary for spawning and probing container runtime daemons.
pub trait DaemonOps: Send + Sync {
    /// Spawn `kind` directly without a shell using `socket_path`, `data_root`, and `args`.
    fn spawn_daemon(
        &self,
        kind: DaemonKind,
        socket_path: &Path,
        data_root: &Path,
        args: &[String],
    ) -> io::Result<Box<dyn DaemonProcess>>;

    /// Probe whether the daemon's control socket at `socket_path` is accepting connections.
    fn socket_ready(&self, socket_path: &Path) -> bool;

    /// Flush dirty filesystem buffers after a daemon finishes quiescing.
    fn sync(&self);
}

/// Candidate binary search paths for each supported daemon kind.
pub fn candidate_binaries(kind: DaemonKind) -> &'static [&'static str] {
    match kind {
        DaemonKind::Dockerd => &[
            "/opt/hack-engine/dockerd",
            "/usr/local/bin/dockerd",
            "/usr/bin/dockerd",
        ],
        DaemonKind::Containerd => &[
            "/opt/hack-engine/containerd",
            "/usr/local/bin/containerd",
            "/usr/bin/containerd",
        ],
        DaemonKind::Buildkitd => &[
            "/opt/hack-engine/buildkitd",
            "/usr/local/bin/buildkitd",
            "/usr/bin/buildkitd",
        ],
    }
}

fn has_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|arg| {
        flags.iter().any(|flag| {
            arg == flag
                || arg
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('='))
        })
    })
}

/// Construct discrete command-line arguments for `kind` without any shell interpolation.
pub fn build_daemon_args(
    kind: DaemonKind,
    socket_path: &Path,
    data_root: &Path,
    extra_args: &[String],
) -> Vec<String> {
    let sock = socket_path.to_string_lossy();
    let root = data_root.to_string_lossy();
    let mut out = Vec::with_capacity(extra_args.len() + 2);
    match kind {
        DaemonKind::Dockerd => {
            if !has_flag(extra_args, &["--host", "-H"]) {
                out.push(format!("--host=unix://{sock}"));
            }
            if !has_flag(extra_args, &["--data-root"]) {
                out.push(format!("--data-root={root}"));
            }
        }
        DaemonKind::Containerd => {
            if !has_flag(extra_args, &["--address", "-a"]) {
                out.push(format!("--address={sock}"));
            }
            if !has_flag(extra_args, &["--root"]) {
                out.push(format!("--root={root}"));
            }
        }
        DaemonKind::Buildkitd => {
            if !has_flag(extra_args, &["--addr"]) {
                out.push(format!("--addr=unix://{sock}"));
            }
            if !has_flag(extra_args, &["--root"]) {
                out.push(format!("--root={root}"));
            }
        }
    }
    out.extend(extra_args.iter().cloned());
    out
}

struct ManagedDaemon {
    generation: u64,
    process: Box<dyn DaemonProcess>,
    socket_path: PathBuf,
    quiescing: bool,
}

enum DaemonSlot {
    Launching,
    Active(ManagedDaemon),
}

#[derive(Default)]
struct DaemonRegistry {
    closed: bool,
    next_generation: u64,
    slots: HashMap<DaemonKind, DaemonSlot>,
}

/// Thread-safe supervisor for guest container runtime daemons.
pub struct DaemonManager {
    ops: Arc<dyn DaemonOps>,
    registry: Mutex<DaemonRegistry>,
    state_changed: Condvar,
}

impl DaemonManager {
    /// Construct a new manager backed by `ops`.
    pub fn new(ops: Arc<dyn DaemonOps>) -> Self {
        Self {
            ops,
            registry: Mutex::default(),
            state_changed: Condvar::new(),
        }
    }

    /// Close daemon admission immediately so no new daemons can be started or published.
    pub fn close_admission(&self) {
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reg.closed = true;
        self.state_changed.notify_all();
    }

    /// Handle `Request::DaemonStart`.
    pub fn start(
        &self,
        kind: DaemonKind,
        socket_path: &str,
        data_root: &str,
        args: &[String],
    ) -> Response {
        if !socket_path.starts_with('/') || !data_root.starts_with('/') {
            return Response::Invalid {};
        }
        let sock = PathBuf::from(socket_path);
        let root = PathBuf::from(data_root);

        {
            let mut reg = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if reg.closed {
                return Response::Conflict {};
            }
            if let Some(slot) = reg.slots.get_mut(&kind) {
                match slot {
                    DaemonSlot::Launching => return Response::Conflict {},
                    DaemonSlot::Active(daemon) => match daemon.process.try_wait() {
                        Ok(true) => {
                            reg.slots.remove(&kind);
                        }
                        Ok(false) | Err(_) => return Response::Conflict {},
                    },
                }
            }
            reg.slots.insert(kind, DaemonSlot::Launching);
        }

        let spawned = self.ops.spawn_daemon(kind, &sock, &root, args);
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match spawned {
            Ok(mut process) => {
                if reg.closed {
                    // Shutdown closed admission while spawn was in flight: roll back and reap.
                    if matches!(reg.slots.get(&kind), Some(DaemonSlot::Launching)) {
                        reg.slots.remove(&kind);
                    }
                    self.state_changed.notify_all();
                    drop(reg);
                    let _ = process.send_kill();
                    return Response::Conflict {};
                }
                reg.next_generation = reg.next_generation.saturating_add(1);
                let generation = reg.next_generation;
                let pid = process.pid();
                let state = if self.ops.socket_ready(&sock) {
                    DaemonLifecycle::Running
                } else {
                    DaemonLifecycle::Starting
                };
                reg.slots.insert(
                    kind,
                    DaemonSlot::Active(ManagedDaemon {
                        generation,
                        process,
                        socket_path: sock,
                        quiescing: false,
                    }),
                );
                self.state_changed.notify_all();
                Response::DaemonState { state, pid }
            }
            Err(err) => {
                if matches!(reg.slots.get(&kind), Some(DaemonSlot::Launching)) {
                    reg.slots.remove(&kind);
                }
                self.state_changed.notify_all();
                if err.kind() == io::ErrorKind::InvalidInput {
                    Response::Invalid {}
                } else {
                    Response::Unknown {}
                }
            }
        }
    }

    /// Handle `Request::DaemonStatus`.
    pub fn status(&self, kind: DaemonKind) -> Response {
        let mut reg = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(slot) = reg.slots.get_mut(&kind) else {
            return Response::DaemonState {
                state: DaemonLifecycle::Stopped,
                pid: 0,
            };
        };
        match slot {
            DaemonSlot::Launching => Response::DaemonState {
                state: DaemonLifecycle::Starting,
                pid: 0,
            },
            DaemonSlot::Active(daemon) => {
                if matches!(daemon.process.try_wait(), Ok(true)) {
                    reg.slots.remove(&kind);
                    return Response::DaemonState {
                        state: DaemonLifecycle::Stopped,
                        pid: 0,
                    };
                }
                let pid = daemon.process.pid();
                let state = if daemon.quiescing {
                    DaemonLifecycle::Quiescing
                } else if self.ops.socket_ready(&daemon.socket_path) {
                    DaemonLifecycle::Running
                } else {
                    DaemonLifecycle::Starting
                };
                Response::DaemonState { state, pid }
            }
        }
    }

    /// Handle `Request::DaemonQuiesce`.
    ///
    /// Rejects `timeout_ms > MAX_DAEMON_QUIESCE_TIMEOUT_MS` with `Response::Invalid` and pins
    /// polling to the original daemon's generation and PID so a concurrently started replacement
    /// daemon cannot be confused with the quiescing instance.
    pub fn quiesce(&self, kind: DaemonKind, timeout_ms: u32) -> Response {
        if timeout_ms > MAX_DAEMON_QUIESCE_TIMEOUT_MS {
            return Response::Invalid {};
        }

        let (target_generation, pid) = {
            let mut reg = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(slot) = reg.slots.get_mut(&kind) else {
                return Response::DaemonState {
                    state: DaemonLifecycle::Stopped,
                    pid: 0,
                };
            };
            match slot {
                DaemonSlot::Launching => return Response::Conflict {},
                DaemonSlot::Active(daemon) => {
                    if matches!(daemon.process.try_wait(), Ok(true)) {
                        reg.slots.remove(&kind);
                        drop(reg);
                        self.ops.sync();
                        return Response::DaemonState {
                            state: DaemonLifecycle::Stopped,
                            pid: 0,
                        };
                    }
                    daemon.quiescing = true;
                    if daemon.process.send_term().is_err() {
                        // Re-check exit in case the process terminated concurrently.
                        if matches!(daemon.process.try_wait(), Ok(true)) {
                            reg.slots.remove(&kind);
                            drop(reg);
                            self.ops.sync();
                            return Response::DaemonState {
                                state: DaemonLifecycle::Stopped,
                                pid: 0,
                            };
                        }
                        return Response::Unknown {};
                    }
                    (daemon.generation, daemon.process.pid())
                }
            }
        };

        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            {
                let mut reg = self
                    .registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match reg.slots.get_mut(&kind) {
                    None | Some(DaemonSlot::Launching) => {
                        // The original generation has already exited and been cleared (or a new
                        // generation is launching). Do not disturb any replacement.
                        drop(reg);
                        self.ops.sync();
                        return Response::DaemonState {
                            state: DaemonLifecycle::Stopped,
                            pid: 0,
                        };
                    }
                    Some(DaemonSlot::Active(daemon)) => {
                        if daemon.generation != target_generation || daemon.process.pid() != pid {
                            // A newer daemon generation replaced the one we signaled.
                            drop(reg);
                            self.ops.sync();
                            return Response::DaemonState {
                                state: DaemonLifecycle::Stopped,
                                pid: 0,
                            };
                        }
                        if matches!(daemon.process.try_wait(), Ok(true)) {
                            reg.slots.remove(&kind);
                            drop(reg);
                            self.ops.sync();
                            return Response::DaemonState {
                                state: DaemonLifecycle::Stopped,
                                pid: 0,
                            };
                        }
                    }
                }
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }

        Response::DaemonState {
            state: DaemonLifecycle::Quiescing,
            pid,
        }
    }

    /// Close daemon admission, settle in-flight launches, send `SIGTERM`, escalate to `SIGKILL`
    /// after [`DEFAULT_STOP_ALL_GRACE`], and explicitly reap all owned daemons.
    pub fn stop_all(&self) {
        self.stop_all_with_grace(DEFAULT_STOP_ALL_GRACE);
    }

    /// Shutdown sweep with a caller-specified `SIGTERM` -> `SIGKILL` grace duration.
    pub fn stop_all_with_grace(&self, grace: Duration) {
        let mut active: Vec<ManagedDaemon> = {
            let mut reg = self
                .registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            reg.closed = true;
            self.state_changed.notify_all();

            // Wait (bounded) for any in-flight `DaemonSlot::Launching` to observe `closed` and
            // roll back cleanly before we report shutdown complete.
            let launch_deadline = Instant::now() + Duration::from_secs(2);
            while reg
                .slots
                .values()
                .any(|slot| matches!(slot, DaemonSlot::Launching))
            {
                let Some(rem) = launch_deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                if rem.is_zero() {
                    break;
                }
                let (guard, wait_res) = self
                    .state_changed
                    .wait_timeout(reg, rem)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                reg = guard;
                if wait_res.timed_out() {
                    break;
                }
            }

            let mut drained = Vec::new();
            let keys: Vec<DaemonKind> = reg.slots.keys().copied().collect();
            for kind in keys {
                if matches!(reg.slots.get(&kind), Some(DaemonSlot::Active(_)))
                    && let Some(DaemonSlot::Active(daemon)) = reg.slots.remove(&kind)
                {
                    drained.push(daemon);
                }
            }
            drained
        };

        if active.is_empty() {
            return;
        }

        for daemon in &mut active {
            daemon.quiescing = true;
            let _ = daemon.process.send_term();
        }

        let deadline = Instant::now() + grace;
        loop {
            active.retain_mut(|daemon| !matches!(daemon.process.try_wait(), Ok(true)));
            if active.is_empty() {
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

        // Escalate any daemon that ignored SIGTERM (or did not exit within grace) to SIGKILL
        // and explicitly reap it before returning.
        for daemon in &mut active {
            let _ = daemon.process.send_kill();
        }
        self.ops.sync();
    }
}

/// Production child-process handle owning a directly spawned daemon.
pub struct OsDaemonProcess {
    child: Child,
    reaped: bool,
}

impl OsDaemonProcess {
    /// Wrap an already spawned `Child` process whose PGID equals its PID.
    pub fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    fn signal_group(&self, sig: libc::c_int) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        let pid = self.child.id() as libc::pid_t;
        // SAFETY: `self.child` has not been reaped, so its PID/PGID cannot have been recycled.
        let rc = unsafe { libc::kill(-pid, sig) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        Err(err)
    }
}

impl DaemonProcess for OsDaemonProcess {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn try_wait(&mut self) -> io::Result<bool> {
        if self.reaped {
            return Ok(true);
        }
        match self.child.try_wait() {
            Ok(Some(_)) => {
                self.reaped = true;
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(err) if err.raw_os_error() == Some(libc::ECHILD) => {
                self.reaped = true;
                Ok(true)
            }
            Err(err) => Err(err),
        }
    }

    fn send_term(&mut self) -> io::Result<()> {
        self.signal_group(libc::SIGTERM)
    }

    fn send_kill(&mut self) -> io::Result<()> {
        self.signal_group(libc::SIGKILL)?;
        if !self.reaped {
            match self.child.wait() {
                Ok(_) => self.reaped = true,
                Err(err) if err.raw_os_error() == Some(libc::ECHILD) => self.reaped = true,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }
}

impl Drop for OsDaemonProcess {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.send_term();
        }
    }
}

/// Production OS implementation of [`DaemonOps`] (direct `execve`, zero shell).
#[derive(Debug, Default)]
pub struct OsDaemonOps;

impl DaemonOps for OsDaemonOps {
    fn spawn_daemon(
        &self,
        kind: DaemonKind,
        socket_path: &Path,
        data_root: &Path,
        args: &[String],
    ) -> io::Result<Box<dyn DaemonProcess>> {
        let binary = candidate_binaries(kind)
            .iter()
            .map(Path::new)
            .find(|p| p.is_file())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "daemon binary not found"))?;
        fs::create_dir_all(data_root)?;
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let argv = build_daemon_args(kind, socket_path, data_root, args);
        let child = Command::new(binary)
            .args(&argv)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Box::new(OsDaemonProcess::new(child)))
    }

    fn socket_ready(&self, socket_path: &Path) -> bool {
        UnixStream::connect(socket_path).is_ok()
    }

    fn sync(&self) {
        // SAFETY: `sync(2)` takes no pointers and is always safe to invoke.
        unsafe {
            libc::sync();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

    struct FakeProc {
        pid: u32,
        exited: Arc<AtomicBool>,
        term_count: Arc<AtomicUsize>,
        exit_on_term: bool,
    }

    impl DaemonProcess for FakeProc {
        fn pid(&self) -> u32 {
            self.pid
        }
        fn try_wait(&mut self) -> io::Result<bool> {
            Ok(self.exited.load(Ordering::SeqCst))
        }
        fn send_term(&mut self) -> io::Result<()> {
            self.term_count.fetch_add(1, Ordering::SeqCst);
            if self.exit_on_term {
                self.exited.store(true, Ordering::SeqCst);
            }
            Ok(())
        }
        fn send_kill(&mut self) -> io::Result<()> {
            self.exited.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    struct FakeDaemonOps {
        next_pid: AtomicU32,
        ready: AtomicBool,
        exit_on_term: AtomicBool,
        syncs: AtomicUsize,
        term_count: Arc<AtomicUsize>,
    }

    impl FakeDaemonOps {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                next_pid: AtomicU32::new(1000),
                ready: AtomicBool::new(false),
                exit_on_term: AtomicBool::new(true),
                syncs: AtomicUsize::new(0),
                term_count: Arc::new(AtomicUsize::new(0)),
            })
        }
    }

    impl DaemonOps for FakeDaemonOps {
        fn spawn_daemon(
            &self,
            _kind: DaemonKind,
            _socket_path: &Path,
            _data_root: &Path,
            _args: &[String],
        ) -> io::Result<Box<dyn DaemonProcess>> {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeProc {
                pid,
                exited: Arc::new(AtomicBool::new(false)),
                term_count: self.term_count.clone(),
                exit_on_term: self.exit_on_term.load(Ordering::SeqCst),
            }))
        }

        fn socket_ready(&self, _socket_path: &Path) -> bool {
            self.ready.load(Ordering::SeqCst)
        }

        fn sync(&self) {
            self.syncs.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn builds_daemon_args_without_duplicates_or_shell() {
        assert_eq!(
            build_daemon_args(
                DaemonKind::Dockerd,
                Path::new("/run/hack/docker.sock"),
                Path::new("/var/lib/docker"),
                &["--bridge=none".into()],
            ),
            vec![
                "--host=unix:///run/hack/docker.sock",
                "--data-root=/var/lib/docker",
                "--bridge=none",
            ]
        );
        assert_eq!(
            build_daemon_args(
                DaemonKind::Dockerd,
                Path::new("/run/hack/docker.sock"),
                Path::new("/var/lib/docker"),
                &["--host=unix:///custom.sock".into()],
            ),
            vec!["--data-root=/var/lib/docker", "--host=unix:///custom.sock",]
        );
        assert_eq!(
            build_daemon_args(
                DaemonKind::Containerd,
                Path::new("/run/containerd.sock"),
                Path::new("/var/lib/containerd"),
                &[],
            ),
            vec![
                "--address=/run/containerd.sock",
                "--root=/var/lib/containerd",
            ]
        );
        assert_eq!(
            build_daemon_args(
                DaemonKind::Buildkitd,
                Path::new("/run/buildkitd.sock"),
                Path::new("/var/lib/buildkit"),
                &[],
            ),
            vec![
                "--addr=unix:///run/buildkitd.sock",
                "--root=/var/lib/buildkit",
            ]
        );
    }

    #[test]
    fn lifecycle_transitions_from_stopped_to_starting_running_quiescing_stopped() {
        let ops = FakeDaemonOps::new();
        let mgr = DaemonManager::new(ops.clone());

        assert_eq!(
            mgr.status(DaemonKind::Dockerd),
            Response::DaemonState {
                state: DaemonLifecycle::Stopped,
                pid: 0,
            }
        );

        assert_eq!(
            mgr.start(
                DaemonKind::Dockerd,
                "/run/docker.sock",
                "/var/lib/docker",
                &[]
            ),
            Response::DaemonState {
                state: DaemonLifecycle::Starting,
                pid: 1000,
            }
        );

        // Duplicate start while running conflicts.
        assert_eq!(
            mgr.start(
                DaemonKind::Dockerd,
                "/run/docker.sock",
                "/var/lib/docker",
                &[]
            ),
            Response::Conflict {}
        );

        // Once socket becomes ready, status transitions to Running.
        ops.ready.store(true, Ordering::SeqCst);
        assert_eq!(
            mgr.status(DaemonKind::Dockerd),
            Response::DaemonState {
                state: DaemonLifecycle::Running,
                pid: 1000,
            }
        );

        // Quiesce sends SIGTERM, observes exit, syncs, and returns Stopped.
        assert_eq!(
            mgr.quiesce(DaemonKind::Dockerd, 500),
            Response::DaemonState {
                state: DaemonLifecycle::Stopped,
                pid: 0,
            }
        );
        assert_eq!(ops.term_count.load(Ordering::SeqCst), 1);
        assert_eq!(ops.syncs.load(Ordering::SeqCst), 1);

        // Slow daemon stays in Quiescing when timeout expires.
        ops.exit_on_term.store(false, Ordering::SeqCst);
        assert_eq!(
            mgr.start(
                DaemonKind::Containerd,
                "/run/containerd.sock",
                "/var/lib/containerd",
                &[]
            ),
            Response::DaemonState {
                state: DaemonLifecycle::Running,
                pid: 1001,
            }
        );
        assert_eq!(
            mgr.quiesce(DaemonKind::Containerd, 15),
            Response::DaemonState {
                state: DaemonLifecycle::Quiescing,
                pid: 1001,
            }
        );
        assert_eq!(
            mgr.status(DaemonKind::Containerd),
            Response::DaemonState {
                state: DaemonLifecycle::Quiescing,
                pid: 1001,
            }
        );
    }

    #[test]
    fn quiesce_rejects_excessive_timeout_and_isolates_replacement_generation() {
        let ops = FakeDaemonOps::new();
        ops.ready.store(true, Ordering::SeqCst);
        ops.exit_on_term.store(false, Ordering::SeqCst);
        let mgr = Arc::new(DaemonManager::new(ops.clone()));

        // Start generation 1 (pid 1000).
        assert_eq!(
            mgr.start(
                DaemonKind::Dockerd,
                "/run/docker.sock",
                "/var/lib/docker",
                &[]
            ),
            Response::DaemonState {
                state: DaemonLifecycle::Running,
                pid: 1000,
            }
        );

        // Huge or out-of-range quiesce timeouts are immediately rejected with Invalid.
        assert_eq!(
            mgr.quiesce(DaemonKind::Dockerd, MAX_DAEMON_QUIESCE_TIMEOUT_MS + 1),
            Response::Invalid {}
        );
        assert_eq!(
            mgr.quiesce(DaemonKind::Dockerd, u32::MAX),
            Response::Invalid {}
        );
        assert_eq!(ops.term_count.load(Ordering::SeqCst), 0);

        // Start quiesce on generation 1 in a background thread; while it is polling, replace the
        // slot with generation 2 (pid 1001). Quiesce must observe the generation change and return
        // Stopped without signaling or removing generation 2.
        let mgr_bg = mgr.clone();
        let quiesce_thread = thread::spawn(move || mgr_bg.quiesce(DaemonKind::Dockerd, 500));

        // Wait until generation 1 has received SIGTERM.
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while ops.term_count.load(Ordering::SeqCst) == 0 && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(ops.term_count.load(Ordering::SeqCst), 1);

        // Simulate generation 1 exiting and generation 2 immediately taking the slot.
        {
            let mut reg = mgr.registry.lock().unwrap();
            reg.slots.remove(&DaemonKind::Dockerd);
        }
        assert_eq!(
            mgr.start(
                DaemonKind::Dockerd,
                "/run/docker.sock",
                "/var/lib/docker",
                &[]
            ),
            Response::DaemonState {
                state: DaemonLifecycle::Running,
                pid: 1001,
            }
        );

        assert_eq!(
            quiesce_thread.join().unwrap(),
            Response::DaemonState {
                state: DaemonLifecycle::Stopped,
                pid: 0,
            }
        );
        // Generation 2 remains Running and untouched.
        assert_eq!(
            mgr.status(DaemonKind::Dockerd),
            Response::DaemonState {
                state: DaemonLifecycle::Running,
                pid: 1001,
            }
        );
    }

    #[test]
    fn stop_all_escalates_sigterm_ignoring_real_daemon_to_sigkill_and_reaps_and_closes_admission() {
        struct TrapTermDaemonOps;
        impl DaemonOps for TrapTermDaemonOps {
            fn spawn_daemon(
                &self,
                _kind: DaemonKind,
                _socket_path: &Path,
                _data_root: &Path,
                _args: &[String],
            ) -> io::Result<Box<dyn DaemonProcess>> {
                // Real process that explicitly traps and ignores SIGTERM.
                let child = Command::new("/bin/sh")
                    .args(["-c", "trap '' TERM; while true; do sleep 1; done"])
                    .process_group(0)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                Ok(Box::new(OsDaemonProcess::new(child)))
            }
            fn socket_ready(&self, _socket_path: &Path) -> bool {
                true
            }
            fn sync(&self) {}
        }

        let mgr = DaemonManager::new(Arc::new(TrapTermDaemonOps));
        let Response::DaemonState {
            state: DaemonLifecycle::Running,
            pid,
        } = mgr.start(
            DaemonKind::Dockerd,
            "/run/docker.sock",
            "/var/lib/docker",
            &[],
        )
        else {
            panic!("expected Running daemon");
        };
        assert!(pid > 0);
        // Give the shell a brief moment to install the SIGTERM trap.
        thread::sleep(Duration::from_millis(50));

        let started = Instant::now();
        mgr.stop_all_with_grace(Duration::from_millis(80));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "stop_all must escalate to SIGKILL promptly"
        );

        // Process must be dead AND already reaped (kill(pid, 0) returns ESRCH, not a zombie).
        // SAFETY: signal 0 only checks process existence.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        assert_eq!(rc, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));

        // Post-shutdown admission must be refused.
        assert_eq!(
            mgr.start(
                DaemonKind::Dockerd,
                "/run/docker.sock",
                "/var/lib/docker",
                &[],
            ),
            Response::Conflict {}
        );
    }

    #[test]
    fn stop_all_rolls_back_in_flight_daemon_launch_without_publishing() {
        use std::sync::Barrier;

        struct SlowLaunchOps {
            entered_spawn: Arc<Barrier>,
            allow_finish: Arc<Barrier>,
            killed: Arc<AtomicBool>,
        }
        struct TrackedProc {
            killed: Arc<AtomicBool>,
        }
        impl DaemonProcess for TrackedProc {
            fn pid(&self) -> u32 {
                4242
            }
            fn try_wait(&mut self) -> io::Result<bool> {
                Ok(self.killed.load(Ordering::SeqCst))
            }
            fn send_term(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn send_kill(&mut self) -> io::Result<()> {
                self.killed.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
        impl DaemonOps for SlowLaunchOps {
            fn spawn_daemon(
                &self,
                _kind: DaemonKind,
                _socket_path: &Path,
                _data_root: &Path,
                _args: &[String],
            ) -> io::Result<Box<dyn DaemonProcess>> {
                self.entered_spawn.wait();
                self.allow_finish.wait();
                Ok(Box::new(TrackedProc {
                    killed: self.killed.clone(),
                }))
            }
            fn socket_ready(&self, _socket_path: &Path) -> bool {
                true
            }
            fn sync(&self) {}
        }

        let entered = Arc::new(Barrier::new(2));
        let allow_finish = Arc::new(Barrier::new(2));
        let killed = Arc::new(AtomicBool::new(false));
        let mgr = Arc::new(DaemonManager::new(Arc::new(SlowLaunchOps {
            entered_spawn: entered.clone(),
            allow_finish: allow_finish.clone(),
            killed: killed.clone(),
        })));

        let mgr_start = mgr.clone();
        let start_thread = thread::spawn(move || {
            mgr_start.start(
                DaemonKind::Containerd,
                "/run/containerd.sock",
                "/var/lib/containerd",
                &[],
            )
        });

        // Wait until spawn_daemon is in flight, then begin stop_all.
        entered.wait();
        let mgr_stop = mgr.clone();
        let stop_thread =
            thread::spawn(move || mgr_stop.stop_all_with_grace(Duration::from_millis(50)));

        // Give stop_all a moment to close admission and block waiting for Launching to settle.
        thread::sleep(Duration::from_millis(20));
        allow_finish.wait();

        assert_eq!(start_thread.join().unwrap(), Response::Conflict {});
        stop_thread.join().unwrap();
        assert!(
            killed.load(Ordering::SeqCst),
            "in-flight daemon spawned during shutdown must be killed and reaped"
        );
        assert_eq!(
            mgr.status(DaemonKind::Containerd),
            Response::DaemonState {
                state: DaemonLifecycle::Stopped,
                pid: 0,
            }
        );
    }
}
