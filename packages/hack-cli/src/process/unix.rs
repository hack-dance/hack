//! Deadline-bound Unix connections and authenticated local peers.
pub(crate) mod reply;
use std::{
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
    time::{Duration, Instant},
};

pub(crate) fn connect(path: &Path, deadline: Instant) -> Option<UnixStream> {
    use socket2::{Domain, SockAddr, Socket, Type};
    let fd = Socket::new(Domain::UNIX, Type::STREAM, None).ok()?;
    let address = SockAddr::unix(path).ok()?;
    fd.connect_timeout(
        &address,
        deadline
            .checked_duration_since(Instant::now())?
            .min(Duration::from_secs(1)),
    )
    .ok()?;
    fd.set_nonblocking(false).ok()?;
    Some(fd.into())
}

#[cfg(target_os = "linux")]
pub(crate) fn own_peer(stream: &UnixStream) -> bool {
    let mut id = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            id.as_mut_ptr().cast(),
            &mut len,
        ) == 0
            && len as usize == std::mem::size_of::<libc::ucred>()
            && id.assume_init().uid == libc::getuid()
    }
}
#[cfg(not(target_os = "linux"))]
pub(crate) fn own_peer(stream: &UnixStream) -> bool {
    let mut uid = 0;
    let mut gid = 0;
    unsafe {
        libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == libc::getuid()
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut id = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let mut len = size;
    // SAFETY: The kernel initializes this fixed-size record on success.
    unsafe {
        if libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            id.as_mut_ptr().cast(),
            &mut len,
        ) != 0
            || len != size
        {
            return None;
        }
        let id = id.assume_init();
        (id.uid == libc::getuid()).then_some(id.pid as u32)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    let mut uid = 0;
    let mut gid = 0;
    let size = std::mem::size_of_val(&pid) as libc::socklen_t;
    let mut len = size;
    // SAFETY: The peer identity outputs have the native types and sizes.
    unsafe {
        if libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) != 0
            || uid != libc::getuid()
            || libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&raw mut pid).cast(),
                &mut len,
            ) != 0
            || len != size
        {
            return None;
        }
    }
    u32::try_from(pid).ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn peer_pid(_: &UnixStream) -> Option<u32> {
    None
}
