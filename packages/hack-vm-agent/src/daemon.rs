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
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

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
    process: Box<dyn DaemonProcess>,
    socket_path: PathBuf,
    quiescing: bool,
}

enum DaemonSlot {
    Launching,
    Active(ManagedDaemon),
}

/// Thread-safe supervisor for guest container runtime daemons.
pub struct DaemonManager {
    ops: Arc<dyn DaemonOps>,
    slots: Mutex<HashMap<DaemonKind, DaemonSlot>>,
}

impl DaemonManager {
    /// Construct a new manager backed by `ops`.
    pub fn new(ops: Arc<dyn DaemonOps>) -> Self {
        Self {
            ops,
            slots: Mutex::default(),
        }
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
            let mut slots = self.slots.lock().unwrap();
            if let Some(slot) = slots.get_mut(&kind) {
                match slot {
                    DaemonSlot::Launching => return Response::Conflict {},
                    DaemonSlot::Active(daemon) => match daemon.process.try_wait() {
                        Ok(true) => {
                            slots.remove(&kind);
                        }
                        Ok(false) | Err(_) => return Response::Conflict {},
                    },
                }
            }
            slots.insert(kind, DaemonSlot::Launching);
        }

        let spawned = self.ops.spawn_daemon(kind, &sock, &root, args);
        let mut slots = self.slots.lock().unwrap();
        match spawned {
            Ok(process) => {
                let pid = process.pid();
                let state = if self.ops.socket_ready(&sock) {
                    DaemonLifecycle::Running
                } else {
                    DaemonLifecycle::Starting
                };
                slots.insert(
                    kind,
                    DaemonSlot::Active(ManagedDaemon {
                        process,
                        socket_path: sock,
                        quiescing: false,
                    }),
                );
                Response::DaemonState { state, pid }
            }
            Err(err) => {
                slots.remove(&kind);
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
        let mut slots = self.slots.lock().unwrap();
        let Some(slot) = slots.get_mut(&kind) else {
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
                    slots.remove(&kind);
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
    pub fn quiesce(&self, kind: DaemonKind, timeout_ms: u32) -> Response {
        let pid = {
            let mut slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(&kind) else {
                return Response::DaemonState {
                    state: DaemonLifecycle::Stopped,
                    pid: 0,
                };
            };
            match slot {
                DaemonSlot::Launching => return Response::Conflict {},
                DaemonSlot::Active(daemon) => {
                    if matches!(daemon.process.try_wait(), Ok(true)) {
                        slots.remove(&kind);
                        drop(slots);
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
                            slots.remove(&kind);
                            drop(slots);
                            self.ops.sync();
                            return Response::DaemonState {
                                state: DaemonLifecycle::Stopped,
                                pid: 0,
                            };
                        }
                        return Response::Unknown {};
                    }
                    daemon.process.pid()
                }
            }
        };

        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            {
                let mut slots = self.slots.lock().unwrap();
                match slots.get_mut(&kind) {
                    None => {
                        drop(slots);
                        self.ops.sync();
                        return Response::DaemonState {
                            state: DaemonLifecycle::Stopped,
                            pid: 0,
                        };
                    }
                    Some(DaemonSlot::Active(daemon)) => {
                        if matches!(daemon.process.try_wait(), Ok(true)) {
                            slots.remove(&kind);
                            drop(slots);
                            self.ops.sync();
                            return Response::DaemonState {
                                state: DaemonLifecycle::Stopped,
                                pid: 0,
                            };
                        }
                    }
                    Some(DaemonSlot::Launching) => return Response::Conflict {},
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

    /// Best-effort graceful termination of any active supervised daemons during agent shutdown.
    pub fn stop_all(&self) {
        let mut slots = self.slots.lock().unwrap();
        for slot in slots.values_mut() {
            if let DaemonSlot::Active(daemon) = slot {
                daemon.quiescing = true;
                let _ = daemon.process.send_term();
            }
        }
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
}
