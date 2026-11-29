//! Process-wide foreground-only signal ownership. Handler never accesses an FD.
use super::{CandidateError, refused, transport::Publication};
use std::{
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
/// Marks EVFILT_PROC registrations for host dependency listeners. Publisher
/// child watches keep a null tag; exit wakes the owner to reap and report it.
const LISTENER_EXIT: usize = 1;
const FRONTEND_EXIT: usize = 2;
/// One foreground wake. `Ready` covers every readable descriptor (control
/// listener and dependency notices); the caller re-reads them non-blockingly.
pub(in crate::provider::graph) use crate::provider::graph::owner_loop::Wake;
static OWNED: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicBool = AtomicBool::new(false);
static FRONTEND: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
extern "C" fn notified(_: libc::c_int) {
    PENDING.store(true, Ordering::Release);
}
/// The caller retains Events for the entire callback lifetime.
pub(in crate::provider::graph) fn startup_pending() -> bool {
    PENDING.load(Ordering::Acquire) || frontend_lost()
}
/// Whether the watched frontend has exited (HACK-2775): this owner was
/// reparented away from the frontend it recorded. Unset (no watch) is never lost.
pub(in crate::provider::graph) fn frontend_lost() -> bool {
    let frontend = FRONTEND.load(Ordering::Acquire);
    // SAFETY: getppid is a read-only kernel observation. A dead parent is
    // reparented, so its PID cannot be confused with a reused incarnation.
    frontend > 1 && unsafe { libc::getppid() } != frontend
}
pub(in crate::provider::graph) struct Events {
    queue: OwnedFd,
    previous: Vec<(i32, libc::sigaction)>,
}
impl Events {
    pub(super) fn new(publication: &Publication) -> Result<Self, CandidateError> {
        let events = Self::new_descriptor(publication.descriptor())?;
        events.watch_frontend()?;
        Ok(events)
    }
    pub(super) fn watch_frontend(&self) -> Result<(), CandidateError> {
        // SAFETY: read-only observation of this process's original supervisor.
        let pid = unsafe { libc::getppid() };
        let frontend = crate::provider::identity::observe(pid)?;
        FRONTEND.store(pid, Ordering::Release);
        if !self.watch_exit(&frontend, FRONTEND_EXIT)? {
            PENDING.store(true, Ordering::Release);
        }
        Ok(())
    }
    /// Watch the frontend a native owner recorded when it started (HACK-2775).
    /// The owner registers this only after its Ready line, so `frontend` is the
    /// parent it had at startup: a frontend already gone by then is reported as
    /// lost (the owner was reparented, so its parent no longer matches), never
    /// as a new frontend to watch.
    #[cfg(feature = "native-config-plan")]
    pub(in crate::provider::graph) fn watch_started_frontend(
        &self,
        frontend: i32,
    ) -> Result<(), CandidateError> {
        if frontend <= 1 {
            return Err(refused());
        }
        FRONTEND.store(frontend, Ordering::Release);
        // SAFETY: read-only observation of this process's current supervisor.
        if unsafe { libc::getppid() } != frontend {
            PENDING.store(true, Ordering::Release);
            return Ok(());
        }
        let watched = match crate::provider::identity::observe(frontend) {
            Ok(identity) => self.watch_exit(&identity, FRONTEND_EXIT)?,
            Err(_) => false,
        };
        // An exit between the parent check and the registration leaves a dead
        // PID that the one-shot watch can no longer report: the parent check
        // in `startup_pending` still sees it, but wake the loop now.
        if !watched {
            PENDING.store(true, Ordering::Release);
        }
        Ok(())
    }
    /// Caller retains the exact listener for the entire signal queue lifetime.
    pub(in crate::provider::graph) fn new_descriptor(
        listener: BorrowedFd<'_>,
    ) -> Result<Self, CandidateError> {
        if OWNED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(refused());
        }
        // SAFETY: kqueue has no pointer arguments and returns a fresh descriptor.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            OWNED.store(false, Ordering::Release);
            return Err(refused());
        }
        // SAFETY: adopt the fresh descriptor exactly once.
        let mut events = Self {
            queue: unsafe { OwnedFd::from_raw_fd(fd) },
            previous: Vec::new(),
        };
        // SAFETY: F_SETFD operates on our owned descriptor with a valid flag.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(refused());
        }
        let change = |ident, filter| libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD | libc::EV_ENABLE,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let changes = [
            change(listener.as_raw_fd() as usize, libc::EVFILT_READ),
            change(libc::SIGTERM as usize, libc::EVFILT_SIGNAL),
            change(libc::SIGINT as usize, libc::EVFILT_SIGNAL),
            change(libc::SIGHUP as usize, libc::EVFILT_SIGNAL),
        ];
        // Register signal filters BEFORE installing handlers. Every signal caught by
        // our handler therefore also wakes kevent; the atomic flag covers coalescing.
        // SAFETY: changes is live initialized storage; no event output is requested.
        if unsafe {
            libc::kevent(
                fd,
                changes.as_ptr(),
                changes.len() as i32,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
        {
            return Err(refused());
        }
        PENDING.store(false, Ordering::Release);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: sigaction is plain C storage; mask is initialized before use.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: initialized output storage for saved disposition.
            let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = notified as *const () as usize;
            // SAFETY: valid writable mask and action/previous pointers remain live.
            unsafe {
                libc::sigemptyset(&mut action.sa_mask);
            }
            // SAFETY: kernel copies action and fills previous before returning.
            if unsafe { libc::sigaction(signal, &action, &mut previous) } != 0 {
                return Err(refused());
            }
            events.previous.push((signal, previous));
        }
        Ok(events)
    }
    /// Register only a retained child handle; no process discovered by PID is adopted.
    pub fn watch_child(&self, child: &std::process::Child) -> Result<(), CandidateError> {
        self.child_filter(child, libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT)
    }
    /// Remove queued exit notifications before reaping or replacing a publisher.
    pub fn unwatch_child(&self, child: &std::process::Child) -> Result<(), CandidateError> {
        self.child_filter(child, libc::EV_DELETE)
    }
    fn child_filter(&self, child: &std::process::Child, flags: u16) -> Result<(), CandidateError> {
        let change = libc::kevent {
            ident: child.id() as usize,
            filter: libc::EVFILT_PROC,
            flags,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: owned queue and initialized change remain valid for this call.
        let result = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if result < 0 {
            let code = std::io::Error::last_os_error().raw_os_error();
            // A one-shot notification may already have been consumed.
            if flags == libc::EV_DELETE && matches!(code, Some(libc::ENOENT | libc::ESRCH)) {
                return Ok(());
            }
            return Err(refused());
        }
        Ok(())
    }
    pub fn pending(&self) -> bool {
        startup_pending()
    }
    /// Watch one admitted host dependency listener for exit, without adopting or
    /// signalling it. The identity is rechecked after registration, so a PID that
    /// already exited (or was reused) reports `false`: treat it as already stale.
    pub fn watch_listener_exit(
        &self,
        identity: &crate::provider::identity::ProcessIdentity,
    ) -> Result<bool, CandidateError> {
        self.watch_exit(identity, LISTENER_EXIT)
    }
    fn watch_exit(
        &self,
        identity: &crate::provider::identity::ProcessIdentity,
        tag: usize,
    ) -> Result<bool, CandidateError> {
        let change = libc::kevent {
            ident: usize::try_from(identity.pid).map_err(|_| refused())?,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: tag as *mut libc::c_void,
        };
        // SAFETY: owned queue and initialized change remain valid for this call.
        let result = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if result < 0 {
            return match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ESRCH) => Ok(false),
                _ => Err(refused()),
            };
        }
        let current = crate::provider::identity::observe(identity.pid);
        if current.as_ref().ok() != Some(identity) {
            // The PID is gone or reused: stale either way. The one-shot watch
            // can only fire for that PID, so a failed removal is harmless.
            let _ = self.unwatch_listener_exit(identity.pid);
            return Ok(false);
        }
        Ok(true)
    }
    /// Remove a listener watch that is no longer admitted. An already delivered
    /// one-shot watch or an exited process is not an error.
    pub fn unwatch_listener_exit(&self, pid: i32) -> Result<(), CandidateError> {
        let change = libc::kevent {
            ident: usize::try_from(pid).map_err(|_| refused())?,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_DELETE,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: owned queue and initialized change remain valid for this call.
        let result = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if result < 0
            && !matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ENOENT | libc::ESRCH)
            )
        {
            return Err(refused());
        }
        Ok(())
    }
    /// The runtime retains this notification descriptor for this queue's lifetime.
    pub fn watch_read(&self, descriptor: BorrowedFd<'_>) -> Result<(), CandidateError> {
        let change = libc::kevent {
            ident: descriptor.as_raw_fd() as usize,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD | libc::EV_ENABLE,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: owned queue, retained descriptor and initialized change are live.
        if unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
        {
            return Err(refused());
        }
        Ok(())
    }
    /// Untimed wait: `true` for a termination signal (tests). The foreground loops
    /// use [`Self::wait_until`]: Compose for its bounded refresh retries, the native
    /// owner to notice its pool boot ended (HACK-2715 review round 2).
    #[cfg(test)]
    pub fn wait(&self) -> Result<bool, CandidateError> {
        Ok(matches!(
            self.wait_until(None)?,
            Wake::Signal | Wake::FrontendExit
        ))
    }
    /// Wait for one event, or until `deadline` (a bounded retry time; never an
    /// idle poll). Publisher child exit remains an error; a watched dependency
    /// listener's exit is reported as `ListenerExit`.
    pub fn wait_until(&self, deadline: Option<Instant>) -> Result<Wake, CandidateError> {
        loop {
            if startup_pending() {
                return Ok(Wake::Signal);
            }
            let timeout = deadline.map(|deadline| {
                let remaining = deadline.saturating_duration_since(Instant::now());
                libc::timespec {
                    tv_sec: remaining.as_secs() as libc::time_t,
                    tv_nsec: remaining.subsec_nanos() as libc::c_long,
                }
            });
            // SAFETY: kevent is plain C output storage filled by the kernel.
            let mut event: libc::kevent = unsafe { std::mem::zeroed() };
            // SAFETY: queue, writable single event and optional timeout remain live.
            let count = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    &mut event,
                    1,
                    timeout
                        .as_ref()
                        .map_or(std::ptr::null(), |timeout| timeout as *const libc::timespec),
                )
            };
            if startup_pending() {
                return Ok(Wake::Signal);
            }
            if count < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(refused());
            }
            if count == 0 && deadline.is_some() {
                return Ok(Wake::Timeout);
            }
            if count != 1 || event.flags & libc::EV_ERROR != 0 {
                return Err(refused());
            }
            if event.filter == libc::EVFILT_PROC {
                if event.udata as usize == LISTENER_EXIT {
                    return Ok(Wake::ListenerExit);
                }
                if event.udata as usize == FRONTEND_EXIT {
                    return Ok(Wake::FrontendExit);
                }
                return Ok(Wake::PublisherExit);
            }
            return Ok(if event.filter == libc::EVFILT_SIGNAL {
                Wake::Signal
            } else {
                Wake::Ready
            });
        }
    }
}
impl Drop for Events {
    fn drop(&mut self) {
        for (signal, previous) in self.previous.iter().rev() {
            // SAFETY: restore the exact saved disposition. The handler touches only
            // static atomic storage, so an in-flight handler cannot use a closed FD.
            unsafe {
                libc::sigaction(*signal, previous, std::ptr::null_mut());
            }
        }
        OWNED.store(false, Ordering::Release);
        FRONTEND.store(0, Ordering::Release);
    }
}
