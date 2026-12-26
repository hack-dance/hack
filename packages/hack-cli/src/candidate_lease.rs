//! The installed CLI replaces its manager. Keep the channel's shared lifetime
//! lock through the last CLI dispatch, never in a service or a detached daemon.
use std::{
    env, fs, io,
    mem::MaybeUninit,
    os::unix::{fs::MetadataExt, io::RawFd, process::CommandExt},
    path::Path,
    process::{Command, ExitCode},
    sync::OnceLock,
};

const KEY: &str = "HACK_CANDIDATE_LEASE_FD";
static LEASE: OnceLock<RawFd> = OnceLock::new();

fn matches_lock(fd: RawFd, exe: &Path) -> Option<()> {
    let launcher = crate::launcher::channel_launcher(exe.parent()?)?;
    let root = launcher.parent()?.parent()?;
    let lock = fs::symlink_metadata(root.join(".manager.lock")).ok()?;
    if fd < 3
        || !lock.is_file()
        || lock.mode() & 0o7777 != 0o600
        || lock.nlink() != 1
        || lock.uid() != unsafe { libc::getuid() }
    {
        return None;
    }
    let mut info = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat validates the untrusted number before we use the result.
    if unsafe { libc::fstat(fd, info.as_mut_ptr()) } != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    #[cfg(target_os = "macos")]
    let device = u64::from(info.st_dev as u32);
    #[cfg(not(target_os = "macos"))]
    let device = info.st_dev;
    (device == lock.dev() && info.st_ino == lock.ino()).then_some(())
}

/// # Safety
/// Called once on entry, before any threads can observe the environment.
pub(crate) unsafe fn initialize() -> Option<()> {
    let Some(value) = env::var_os(KEY) else {
        return Some(());
    };
    // SAFETY: the launcher variable is private to this single-threaded entry.
    unsafe { env::remove_var(KEY) };
    let fd = value.to_str()?.parse::<RawFd>().ok()?;
    let exe = env::current_exe().ok()?.canonicalize().ok()?;
    matches_lock(fd, &exe)?;
    // SAFETY: this descriptor refers to this installation's lock. The kernel
    // releases it on process exit. No ordinary spawn may retain a copy.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return None;
    }
    // Bun ignores the file-size limit signal. Unlike spawn, POSIX exec
    // preserves ignored dispositions. Restore the CLI's normal child policy.
    if unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_DFL) } == libc::SIG_ERR {
        return None;
    }
    LEASE.set(fd).ok()
}

/// A foreground tool (tmux or the installer) must not inherit the lease.
/// Keep it in this process until the tool exits. Outside the channel, keep
/// the direct exec and its original signal and exit status semantics.
pub(crate) fn external(command: &mut Command) -> io::Result<ExitCode> {
    if LEASE.get().is_none() {
        return Err(command.exec());
    }
    let waiter = crate::process::Inherited::listen()?;
    waiter.wait(command.spawn()?).map(ExitCode::from)
}

/// Only a replacement CLI image understands the lease. Do not use for tools
/// launched by the command, including copies of Hack started in the background.
pub(crate) fn replace(command: &mut Command) -> io::Error {
    let Some(&fd) = LEASE.get() else {
        return command.exec();
    };
    command.env(KEY, fd.to_string());
    // SAFETY: fcntl is async-signal-safe. Clear CLOEXEC only at the final
    // handoff, and restore it if exec fails and this process survives.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let error = command.exec();
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    error
}
