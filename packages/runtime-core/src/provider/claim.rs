//! The project lock of a CLI command, shared with the commands that work for it.
//!
//! The CLI shares its lock descriptor with the project runtime, which passes it
//! to each `hack-vmm stack` command. They can still change the project VM after
//! their caller exits. Image helpers use separate storage and do not inherit the
//! lock. Neither do VM workers or port proxies, which outlive the command.
//! `hack_vmm::claim` is the receiving side in the VMM command.

use std::{io, mem, os::unix::process::CommandExt, process::Command, sync::OnceLock};

pub const DESCRIPTOR: &str = "HACK_NATIVE_OPERATION_FD";
static HELD: OnceLock<libc::c_int> = OnceLock::new();

/// Let `command` keep the lock behind `fd`. The descriptor must stay open until the
/// command has started.
pub fn share(command: &mut Command, fd: libc::c_int) {
    command.env(DESCRIPTOR, fd.to_string());
    // SAFETY: fcntl is async-signal-safe and changes only the child's descriptor.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Keep an inherited lock until this process exits, and stop every child from
/// inheriting it by default. Call this before any child can start.
pub fn adopt() -> io::Result<()> {
    match std::env::var(DESCRIPTOR) {
        Err(std::env::VarError::NotPresent) => Ok(()),
        value => {
            let fd = value.ok().and_then(|fd| fd.parse().ok());
            let fd = keep(fd)?;
            HELD.set(fd).map_err(|_| refused())
        }
    }
}

/// Pass an adopted lock on to a transient command.
pub fn pass_on(command: &mut Command) {
    if let Some(fd) = HELD.get() {
        share(command, *fd);
    }
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "the project lock is not valid")
}

fn keep(fd: Option<libc::c_int>) -> io::Result<libc::c_int> {
    let fd = fd.filter(|fd| *fd > 2).ok_or_else(refused)?;
    let mut stat = mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` writes only the given buffer, which is read after success. An
    // unknown descriptor is refused, and only its close-on-exec flag is changed.
    unsafe {
        if libc::fstat(fd, stat.as_mut_ptr()) != 0
            || stat.assume_init().st_mode & libc::S_IFMT != libc::S_IFDIR
            || libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0
        {
            return Err(refused());
        }
    }
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{
        direct_vmm::{DirectVmmRuntime, ImageStoreCli},
        vm_backend::HackVmmBackend,
    };
    use std::{fs::File, os::fd::AsRawFd, path::Path, process::Stdio};

    fn locked(dir: &File) -> bool {
        // SAFETY: the file owns this descriptor.
        unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    }

    /// Another test can fork while a descriptor is open, and share its lock until exec.
    fn eventually_locked(dir: &File) -> bool {
        (0..400).any(|_| {
            locked(dir) || {
                std::thread::sleep(std::time::Duration::from_millis(5));
                false
            }
        })
    }

    /// Whether a running command keeps the lock after its parent lets go of it.
    fn survives(root: &Path, start: impl FnOnce(&File) -> Command) -> bool {
        let dir = File::open(root).unwrap();
        assert!(eventually_locked(&dir));
        let mut child = start(&dir).stdin(Stdio::piped()).spawn().unwrap();
        drop(dir);
        let next = File::open(root).unwrap();
        let mut free = locked(&next);
        for _ in 0..100 {
            if free {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            free = locked(&next);
        }
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert!(eventually_locked(&next));
        !free
    }

    #[test]
    fn the_vmm_command_reads_the_same_variable() {
        assert_eq!(DESCRIPTOR, hack_vmm::claim::DESCRIPTOR);
    }

    #[test]
    fn only_a_shared_command_keeps_the_lock() {
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let root = crate::private_test_root(&temp, "claim");
        assert!(!survives(&root, |_| Command::new("/bin/cat")));
        assert!(survives(&root, |dir| {
            let mut command = Command::new("/bin/cat");
            share(&mut command, dir.as_raw_fd());
            command
        }));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_lock_is_adopted_only_from_a_directory() {
        let dir = File::open(std::env::temp_dir()).unwrap();
        let file = File::open(std::env::current_exe().unwrap()).unwrap();
        let fd = dir.as_raw_fd();
        // SAFETY: both calls act on a descriptor that this test owns.
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
        assert_eq!(keep(Some(fd)).unwrap(), fd);
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, libc::FD_CLOEXEC);
        for bad in [
            None,
            Some(-1),
            Some(0),
            Some(2),
            Some(i32::MAX),
            Some(file.as_raw_fd()),
        ] {
            assert!(keep(bad).is_err(), "{bad:?}");
        }
    }

    /// Start, restart, stop and every other stack command come from one constructor.
    #[test]
    fn a_stack_command_keeps_the_lock_that_its_runtime_adopted() {
        const CHILD: &str = "HACK_TEST_ADOPTED_CLAIM";
        const NAME: &str =
            "provider::claim::tests::a_stack_command_keeps_the_lock_that_its_runtime_adopted";
        let runtime = || {
            // Some systems install cat as a symlink. The backend requires a regular file.
            let cat = Path::new("/bin/cat").canonicalize().unwrap();
            DirectVmmRuntime::from_parts(
                HackVmmBackend::from_paths(cat, None).unwrap(),
                ImageStoreCli::from_binary(Path::new("/bin/false").to_owned()),
            )
        };
        if std::env::var_os(CHILD).is_some() {
            // This process stands for the runtime. It ends before its command does.
            adopt().unwrap();
            runtime()
                .stack_command()
                // A multicall executable selects the applet from argv[0].
                .arg0("cat")
                .stdin(Stdio::inherit())
                .spawn()
                .map(std::mem::forget)
                .unwrap();
            return;
        }
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let root = crate::private_test_root(&temp, "claim-stack");
        let (reader, writer) = io::pipe().unwrap();
        let dir = File::open(&root).unwrap();
        assert!(locked(&dir));
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD, "1")
            .stdin(reader)
            .stdout(Stdio::null());
        share(&mut command, dir.as_raw_fd());
        assert!(command.status().unwrap().success());
        drop((command, dir));
        let next = File::open(&root).unwrap();
        for _ in 0..20 {
            assert!(!locked(&next), "the command outlived its runtime");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Without a lock to adopt, the same command changes nothing for its caller.
        assert!(
            runtime()
                .stack_command()
                .get_envs()
                .all(|(key, _)| key != DESCRIPTOR)
        );
        drop(writer);
        assert!(eventually_locked(&next));
        std::fs::remove_dir_all(root).unwrap();
    }
}
