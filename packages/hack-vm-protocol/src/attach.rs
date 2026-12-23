//! Backpressure for a single dedicated guest connection. At most one
//! frame in either direction is buffered. No partial write can be replayed.
use super::{Error, Frame, MAX_FRAME, Message, read_frame, write_frame};
use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
};

/// Incremental length-prefixed reader and writer. Callers multiplex their
/// local pipes or terminal with the socket and keep ownership of all fds.
#[derive(Default)]
pub struct Wire {
    input: Vec<u8>,
    output: Vec<u8>,
    sent: usize,
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.input.fill(0);
        self.output.fill(0);
    }
}

fn progress(n: isize) -> Result<usize, Error> {
    match n {
        0 => Err(Error::Closed),
        -1 => match io::Error::last_os_error().kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(0),
            _ => Err(Error::Io),
        },
        _ => Ok(n as usize),
    }
}

impl Wire {
    /// True until every byte of the pending frame has been sent.
    pub fn pending(&self) -> bool {
        !self.output.is_empty()
    }

    /// Stage a complete frame before writing its first byte.
    pub fn queue(&mut self, message: &impl Message) -> Result<(), Error> {
        if self.pending() {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::new();
        write_frame(&mut bytes, 0, true, message)?;
        self.output = bytes;
        Ok(())
    }

    /// Make one nonblocking write. On Darwin the caller must mark its
    /// dedicated socket nonblocking before using the duplex transport.
    pub fn send(&mut self, peer: BorrowedFd<'_>) -> Result<(), Error> {
        if !self.pending() {
            return Ok(());
        }
        let bytes = &self.output[self.sent..];
        // SAFETY: peer remains borrowed and bytes is live for the entire call.
        let n = unsafe {
            libc::send(
                peer.as_raw_fd(),
                bytes.as_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        };
        let count = progress(n)?;
        self.output[self.sent..self.sent + count].fill(0);
        self.sent += count;
        if self.sent == self.output.len() {
            self.output.clear();
            self.sent = 0;
        }
        Ok(())
    }

    /// Read at most one frame, without waiting for a prefix or payload
    /// fragment. A closed peer is cancellation even on a frame boundary.
    pub fn receive<T: Message>(&mut self, peer: BorrowedFd<'_>) -> Result<Option<T>, Error> {
        let target = if self.input.len() < 4 {
            4
        } else {
            let size = u32::from_be_bytes(self.input[..4].try_into().unwrap()) as usize;
            if !(7..=MAX_FRAME).contains(&size) {
                return Err(Error::Size);
            }
            4 + size
        };
        let have = self.input.len();
        self.input.resize(target, 0);
        let free = &mut self.input[have..];
        // SAFETY: the mutable slice spans exactly the available bytes.
        let n = unsafe {
            libc::recv(
                peer.as_raw_fd(),
                free.as_mut_ptr().cast(),
                free.len(),
                libc::MSG_DONTWAIT,
            )
        };
        self.input.truncate(have + progress(n)?);
        if target == 4 || self.input.len() != target {
            return Ok(None);
        }
        let Frame {
            channel: 0,
            end: true,
            message,
        } = read_frame::<T>(&self.input[..])?
        else {
            return Err(Error::Invalid);
        };
        self.input.fill(0);
        self.input.clear();
        Ok(Some(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AttachInput;
    use std::{
        io::Write,
        os::{fd::AsFd, unix::net::UnixStream},
    };

    #[test]
    fn fragmented_and_adjacent_frames_remain_distinct() {
        let (mut a, b) = UnixStream::pair().unwrap();
        let mut wire = Wire::default();
        let m = AttachInput::Data {
            bytes: vec![0, 255, 8, 3],
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, 0, true, &m).unwrap();
        for i in 0..bytes.len() - 1 {
            a.write_all(&bytes[i..=i]).unwrap();
            assert!(wire.receive::<AttachInput>(b.as_fd()).unwrap().is_none());
        }
        a.write_all(&bytes[bytes.len() - 1..]).unwrap();
        a.write_all(&bytes).unwrap();
        assert_eq!(wire.receive(b.as_fd()).unwrap(), Some(m.clone()));
        assert_eq!(wire.receive::<AttachInput>(b.as_fd()).unwrap(), None);
        assert_eq!(wire.receive(b.as_fd()).unwrap(), Some(m));
        drop(a);
        assert!(matches!(
            wire.receive::<AttachInput>(b.as_fd()),
            Err(Error::Closed)
        ));
    }

    #[test]
    fn pending_input_cannot_be_overwritten_and_bad_channels_are_rejected() {
        let (mut a, b) = UnixStream::pair().unwrap();
        let mut wire = Wire::default();
        wire.queue(&AttachInput::Eof {}).unwrap();
        assert!(wire.queue(&AttachInput::Cancel {}).is_err());
        wire.send(b.as_fd()).unwrap();
        assert_eq!(
            read_frame::<AttachInput>(&a).unwrap().message,
            AttachInput::Eof {}
        );
        write_frame(&mut a, 1, true, &AttachInput::Cancel {}).unwrap();
        assert!(wire.receive::<AttachInput>(b.as_fd()).unwrap().is_none());
        assert!(matches!(
            wire.receive::<AttachInput>(b.as_fd()),
            Err(Error::Invalid)
        ));
    }
}
