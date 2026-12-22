//! A fixed limit bounds each input. Poll in short slices so cancellation
//! can wake a blocked pipe reader. Wipe raw bytes on all return paths.
use std::{
    io,
    os::fd::AsRawFd,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(in crate::config) enum Error {
    Read,
    Timeout,
    TooLarge,
}

// macOS poll can miss EOF on a named FIFO after the last writer closes.
// select distinguishes that event from a connected but idle writer. Do
// not change O_NONBLOCK on a descriptor shared with the invoking shell.
#[cfg(target_os = "macos")]
fn readable(fd: libc::c_int, millis: i32) -> io::Result<bool> {
    if fd < 0 || fd as usize >= libc::FD_SETSIZE {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut timeout = libc::timeval {
        tv_sec: 0,
        tv_usec: millis * 1000,
    };
    // SAFETY: the caller holds fd, which fits in the initialized set. The
    // single fd_set and timeout live for the duration of the call.
    let n = unsafe {
        let mut reads: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut reads);
        libc::FD_SET(fd, &mut reads);
        libc::select(
            fd + 1,
            &mut reads,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut timeout,
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n != 0)
    }
}

#[cfg(not(target_os = "macos"))]
fn readable(raw: libc::c_int, millis: i32) -> io::Result<bool> {
    let mut fd = libc::pollfd {
        fd: raw,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one initialized entry borrowing the open file for this call.
    let n = unsafe { libc::poll(&mut fd, 1, millis) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else if fd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
        Err(io::ErrorKind::InvalidInput.into())
    } else {
        Ok(n != 0)
    }
}

pub(in crate::config) fn bytes(
    source: &impl AsRawFd,
    limit: usize,
    end: Option<Instant>,
    signal: &AtomicUsize,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut data = Zeroizing::new(Vec::with_capacity(limit));
    let mut buf = Zeroizing::new([0u8; 4096]);
    loop {
        if signal.load(Ordering::Relaxed) != 0 {
            return Err(Error::Read);
        }
        let left = end.map_or(Duration::from_millis(50), |end| {
            end.saturating_duration_since(Instant::now())
        });
        if left.is_zero() {
            return Err(Error::Timeout);
        }
        match readable(source.as_raw_fd(), left.as_millis().clamp(1, 50) as i32) {
            Ok(false) => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(Error::Read),
            Ok(true) => {}
        }
        if signal.load(Ordering::Relaxed) != 0 {
            return Err(Error::Read);
        }
        // SAFETY: the descriptor is held and buf has exactly buf.len() writable bytes.
        let count = unsafe { libc::read(source.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if count < 0 {
            if matches!(
                io::Error::last_os_error().kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) {
                continue;
            }
            return Err(Error::Read);
        }
        if count == 0 {
            break;
        }
        let count = count as usize;
        if data.len() + count > limit {
            return Err(Error::TooLarge);
        }
        data.extend_from_slice(&buf[..count]);
    }
    Ok(data)
}
