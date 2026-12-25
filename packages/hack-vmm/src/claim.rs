//! The project lock of the CLI command that this process works for.
//!
//! The CLI holds a kernel lock on its lock directory and shares the descriptor with the
//! transient commands under it. The lock is free only after the last of them exits. A
//! VM worker or port proxy must not inherit it, because they outlive the command.

use std::{io, mem};

/// The runtime sets this only for a command that inherits the descriptor.
pub const DESCRIPTOR: &str = "HACK_NATIVE_OPERATION_FD";

/// Keep an inherited lock until this process exits, and never give it to a child. Call
/// this before any child can start.
pub fn adopt() -> io::Result<()> {
    match std::env::var(DESCRIPTOR) {
        Err(std::env::VarError::NotPresent) => Ok(()),
        value => keep(value.ok().and_then(|fd| fd.parse().ok())).map(drop),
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
    use std::{fs::File, os::fd::AsRawFd};

    #[test]
    fn an_adopted_lock_is_never_inherited() {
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
}
