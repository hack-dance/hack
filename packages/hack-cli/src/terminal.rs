//! A controlling terminal can be different from every standard descriptor.
//! Keep its foreground group and attributes independent of stdio redirection.
use std::{
    fs::{File, OpenOptions},
    io::{self, IsTerminal},
    mem::MaybeUninit,
    os::unix::{
        fs::OpenOptionsExt,
        io::{AsFd, AsRawFd},
    },
};

pub struct Device(File);

impl Device {
    /// Hold the exact terminal that supplies keystrokes, including when
    /// another device is the controlling terminal.
    #[cfg(direct_stream)]
    pub(crate) fn input() -> io::Result<Self> {
        Ok(Self(File::from(io::stdin().as_fd().try_clone_to_owned()?)))
    }
    /// Only ENXIO with nonterminal stdin proves an ordinary detached job.
    /// If the caller still has terminal stdin, check that descriptor too.
    pub fn open() -> io::Result<Option<Self>> {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open("/dev/tty")
        {
            Ok(file) => Ok(Some(Self(file))),
            Err(_) if io::stdin().is_terminal() => Ok(Some(Self(File::from(
                io::stdin().as_fd().try_clone_to_owned()?,
            )))),
            Err(err) if err.raw_os_error() == Some(libc::ENXIO) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn attributes(&self) -> io::Result<libc::termios> {
        let mut value = MaybeUninit::uninit();
        loop {
            // SAFETY: tty remains open and tcgetattr initializes value on success.
            if unsafe { libc::tcgetattr(self.0.as_raw_fd(), value.as_mut_ptr()) } == 0 {
                // SAFETY: initialized by the successful call above.
                return Ok(unsafe { value.assume_init() });
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    pub fn foreground(&self) -> io::Result<i32> {
        // SAFETY: a borrowed, live file descriptor, no pointers.
        let group = unsafe { libc::tcgetpgrp(self.0.as_raw_fd()) };
        if group < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(group)
        }
    }

    /// An init console or standalone PTY can be a terminal without being
    /// our controlling terminal. Never try to foreground a group there.
    pub(crate) fn detached_console(&self) -> bool {
        io::stdin().is_terminal()
            && match self.foreground() {
                Ok(group) => group == 0,
                Err(err) => err.raw_os_error() == Some(libc::ENOTTY),
            }
            && OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOCTTY)
                .open("/dev/tty")
                .is_err_and(|e| e.raw_os_error() == Some(libc::ENXIO))
    }

    pub fn ours(&self) -> bool {
        // SAFETY: getpgrp has no preconditions.
        self.foreground()
            .is_ok_and(|group| group == unsafe { libc::getpgrp() })
    }

    pub fn set_foreground(&self, group: i32) -> io::Result<()> {
        // SAFETY: the descriptor is held throughout the call.
        without_stop(|| unsafe { libc::tcsetpgrp(self.0.as_raw_fd(), group) })
    }

    pub fn restore(&self, mode: &libc::termios) -> io::Result<()> {
        // SAFETY: this terminal and the saved attributes stay live.
        without_stop(|| unsafe { libc::tcsetattr(self.0.as_raw_fd(), libc::TCSANOW, mode) })
    }
}

fn without_stop(mut operation: impl FnMut() -> i32) -> io::Result<()> {
    // A shell can move the foreground group while a child exits. Block
    // SIGTTOU on this thread only and restore the caller's signal mask.
    let mut set = MaybeUninit::<libc::sigset_t>::uninit();
    let mut old = MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes set, pthread_sigmask initializes old
    // on success. Only tcsetattr and tcsetpgrp run with the changed mask.
    unsafe {
        if libc::sigemptyset(set.as_mut_ptr()) != 0
            || libc::sigaddset(set.as_mut_ptr(), libc::SIGTTOU) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let code = libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), old.as_mut_ptr());
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
    }
    let result = loop {
        if operation() == 0 {
            break Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            break Err(err);
        }
    };
    // SAFETY: the previous mask came from the same thread just above.
    let code =
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, old.as_ptr(), std::ptr::null_mut()) };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code));
    }
    result
}

/// Preserve the foreground terminal when an attached client inherits
/// stdin but cannot take responsibility for restoring it on interruption.
pub(crate) struct Restore {
    device: Device,
    initial: libc::termios,
    detached: bool,
    borrower: Option<i32>,
}
impl Restore {
    /// Give a finite hook access to its inherited terminal. Only the
    /// group that owned it before spawn may grant or regain foreground.
    pub(crate) fn lend(&mut self, group: i32) -> io::Result<bool> {
        if self.detached {
            return Ok(false);
        }
        if !self.device.ours() || group <= 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.device.set_foreground(group)?;
        self.borrower = Some(group);
        Ok(true)
    }

    pub(crate) fn reclaim(&mut self) -> io::Result<()> {
        if let Some(group) = self.borrower {
            if self.device.foreground()? == group {
                // SAFETY: getpgrp has no preconditions. set_foreground
                // blocks SIGTTOU for just the terminal operation.
                self.device.set_foreground(unsafe { libc::getpgrp() })?;
            }
            if !self.device.ours() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.borrower = None;
        }
        Ok(())
    }

    pub fn stdin() -> io::Result<Option<Self>> {
        if !io::stdin().is_terminal() {
            return Ok(None);
        }
        let device = Device(File::from(io::stdin().as_fd().try_clone_to_owned()?));
        if device.detached_console() {
            return Self::console(device).map(Some);
        }
        if !device.ours() {
            return Ok(None);
        }
        let initial = device.attributes()?;
        Ok(Some(Self {
            device,
            initial,
            detached: false,
            borrower: None,
        }))
    }

    pub(crate) fn console(device: Device) -> io::Result<Self> {
        let initial = device.attributes()?;
        Ok(Self {
            device,
            initial,
            detached: true,
            borrower: None,
        })
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        let _ = self.reclaim();
        let valid = if self.detached {
            self.device.detached_console()
        } else {
            self.device.ours()
        };
        if valid {
            let _ = self.device.restore(&self.initial);
        }
    }
}
