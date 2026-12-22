//! A signal and the optional terminal leader wake the same foreground
//! waiter. No periodic polling is needed for an idle host command.
use signal_hook::iterator::{Pending, backend::SignalDelivery, exfiltrator::SignalOnly};
use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::Instant,
};

pub(super) struct Events(SignalDelivery<UnixStream, SignalOnly>);
impl Events {
    pub fn listen(signals: &[i32]) -> io::Result<Self> {
        let (read, write) = UnixStream::pair()?;
        SignalDelivery::with_pipe(read, write, SignalOnly, signals).map(Self)
    }

    pub fn pending(&mut self) -> Pending<SignalOnly> {
        self.0.pending()
    }

    pub fn wait(&self, deadline: Option<Instant>, peer: Option<&UnixStream>) -> io::Result<()> {
        let slot = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut slots = [
            slot(self.0.get_read().as_raw_fd()),
            slot(peer.map_or(-1, AsRawFd::as_raw_fd)),
        ];
        let timeout = deadline.map_or(-1, |d| {
            let remaining = d.saturating_duration_since(Instant::now());
            remaining
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128) as i32
        });
        // SAFETY: both descriptors are borrowed for the call. The caller
        // handles data and closure together on the terminal channel.
        if unsafe {
            libc::poll(
                slots.as_mut_ptr(),
                if peer.is_some() { 2 } else { 1 },
                timeout,
            )
        } < 0
        {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        if slots[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
            || slots[1].revents & libc::POLLNVAL != 0
        {
            return Err(io::Error::other("job listener closed"));
        }
        Ok(())
    }
}
