//! Single-byte acknowledgements on private launch sockets.
use crate::process::interrupted_exit;
use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::atomic::AtomicUsize,
    time::Instant,
};

/// A peer can exit immediately after writing its final message. Darwin
/// can reject SO_RCVTIMEO on that socket while a complete reply is queued.
/// Use per-call nonblocking reads without changing the write side.
fn read_byte(peer: &UnixStream, flags: libc::c_int) -> io::Result<Option<u8>> {
    let mut byte = 0u8;
    // SAFETY: the descriptor and one-byte buffer are live through recv.
    match unsafe {
        libc::recv(
            peer.as_raw_fd(),
            (&mut byte as *mut u8).cast(),
            1,
            libc::MSG_DONTWAIT | flags,
        )
    } {
        0 => Ok(None),
        1 => Ok(Some(byte)),
        _ => Err(io::Error::last_os_error()),
    }
}
pub(crate) fn waiting(peer: &UnixStream) -> bool {
    read_byte(peer, libc::MSG_PEEK).is_err_and(|e| {
        matches!(
            e.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
        )
    })
}
pub(crate) fn receive(
    peer: &UnixStream,
    byte: u8,
    deadline: Instant,
    signal: &AtomicUsize,
) -> Option<()> {
    (next(peer, deadline, signal)? == byte).then_some(())
}
pub(crate) fn next(peer: &UnixStream, deadline: Instant, signal: &AtomicUsize) -> Option<u8> {
    let mut fd = libc::pollfd {
        fd: peer.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while interrupted_exit(signal).is_none() {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        match read_byte(peer, 0) {
            Ok(value) => return value,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            _ => return None,
        }
        let ms = remaining.as_millis().clamp(1, 40) as i32;
        // SAFETY: one initialized entry with a live borrowed descriptor.
        if unsafe { libc::poll(&mut fd, 1, ms) } < 0
            && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
        {
            return None;
        }
    }
    None
}

pub(crate) fn closed(peer: &UnixStream) -> bool {
    matches!(read_byte(peer, libc::MSG_PEEK), Ok(None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, time::Duration};

    #[test]
    fn closing_after_a_message_does_not_erase_buffered_acknowledgements() {
        let (reader, mut peer) = UnixStream::pair().unwrap();
        let by = Instant::now() + Duration::from_secs(1);
        peer.write_all(b"PA").unwrap();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        drop(peer);
        let signal = AtomicUsize::new(0);
        assert!(!closed(&reader));
        assert!(receive(&reader, b'P', by, &signal).is_some());
        assert!(!closed(&reader));
        assert!(receive(&reader, b'A', by, &signal).is_some());
        assert!(closed(&reader));
        assert!(receive(&reader, b'A', by, &signal).is_none());
    }
    #[test]
    fn cancellation_and_deadline_leave_the_reply_unread() {
        let (reader, mut peer) = UnixStream::pair().unwrap();
        let signal = AtomicUsize::new(0);
        let by = Instant::now() + Duration::from_secs(2);
        peer.write_all(b"A").unwrap();
        assert!(next(&reader, Instant::now(), &signal).is_none());
        assert!(next(&reader, by, &AtomicUsize::new(libc::SIGINT as usize)).is_none());
        assert!(receive(&reader, b'A', by, &signal).is_some());
        assert!(waiting(&reader));
    }
}
