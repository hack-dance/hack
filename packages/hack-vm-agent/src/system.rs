//! Injectable OS boundary for procfs/sysctl I/O, filesystem sync, wall clock, and shutdown.
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

/// Operating-system operations needed by v2 guest-agent capabilities.
///
/// Production uses [`OsSystem`] backed by `/proc` and Linux syscalls; unit and
/// integration tests can inject a mock implementation with a temporary procfs root.
pub trait SystemOps: Send + Sync {
    /// Root directory of procfs (usually `/proc`).
    fn proc_root(&self) -> &Path;

    /// Flush dirty kernel filesystem buffers (`sync(2)`).
    fn sync(&self);

    /// Write a sysctl knob relative to `proc_root()` (e.g. `sys/vm/drop_caches`).
    fn write_sysctl(&self, rel_path: &str, value: &str) -> io::Result<()> {
        let path = self.proc_root().join(rel_path);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)?;
        file.write_all(value.as_bytes())
    }

    /// Set `CLOCK_REALTIME` to `host_unix_ns` and return the resulting guest wall clock
    /// in Unix nanoseconds.
    fn set_realtime_clock(&self, host_unix_ns: u64) -> io::Result<u64>;

    /// Notification invoked after the agent flushes `Response::ShuttingDown` and begins exiting.
    fn on_shutdown(&self) {}
}

/// Production OS implementation backed by `/proc` and direct libc syscalls (zero fork).
#[derive(Debug, Default)]
pub struct OsSystem;

impl SystemOps for OsSystem {
    fn proc_root(&self) -> &Path {
        Path::new("/proc")
    }

    fn sync(&self) {
        // SAFETY: `sync(2)` takes no pointers and is always safe to invoke.
        unsafe {
            libc::sync();
        }
    }

    #[cfg(target_os = "linux")]
    fn set_realtime_clock(&self, host_unix_ns: u64) -> io::Result<u64> {
        let secs = host_unix_ns / 1_000_000_000;
        let nsecs = host_unix_ns % 1_000_000_000;
        let ts = libc::timespec {
            tv_sec: secs
                .try_into()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
            tv_nsec: nsecs as libc::c_long,
        };
        // SAFETY: `ts` is a valid initialized `timespec` for the duration of the syscall.
        if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a valid writable `timespec` for the duration of the syscall.
        if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut now) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if now.tv_sec < 0 || now.tv_nsec < 0 {
            return Err(io::Error::other("negative clock reading"));
        }
        Ok((now.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(now.tv_nsec as u64))
    }

    #[cfg(not(target_os = "linux"))]
    fn set_realtime_clock(&self, _host_unix_ns: u64) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}
