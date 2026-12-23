//! A slow pager must not prevent the CLI from honoring an interrupt.
//! The writer owns only a duplicate of the output. No child handle, stdio
//! lock or shared descriptor flag can be left behind when the CLI exits.
use std::{
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::FileTypeExt,
    },
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub fn closed(file: &File) -> bool {
    let mut fd = libc::pollfd {
        fd: file.as_raw_fd(),
        // Darwin installs no write filter for an empty event mask. Ignore
        // ordinary readiness and never write a probe byte.
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: the file lives through the call and fd is one valid poll slot.
    let n = unsafe { libc::poll(&mut fd, 1, 0) };
    n > 0 && fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
}

/// Emit one document in bounded batches. A signal must also interrupt the
/// last write, even when no further source events can wake the foreground.
pub fn result(
    data: impl serde::Serialize,
    signal: &AtomicUsize,
) -> io::Result<std::process::ExitCode> {
    json(super::Envelope { ok: true, data }, signal)
}

/// Write a refusal through the same cancellable pipe as a successful result.
pub fn failure(
    code: &'static str,
    message: &str,
    detail: Option<impl serde::Serialize>,
    signal: &AtomicUsize,
) -> io::Result<std::process::ExitCode> {
    use std::process::ExitCode;
    let status = json(super::error_document(code, message, detail), signal)?;
    Ok(if status == ExitCode::SUCCESS {
        ExitCode::FAILURE
    } else {
        status
    })
}

/// Preserve a legacy document that has its own top-level fields.
pub fn json(
    data: impl serde::Serialize,
    signal: &AtomicUsize,
) -> io::Result<std::process::ExitCode> {
    write(signal, |out| super::write_json(out, data))
}

/// Route an entire human report to its own descriptor without blocking a
/// cancellation behind a full stderr pipe or a flow-controlled terminal.
pub fn line(
    dst: impl AsFd,
    line: &str,
    signal: &AtomicUsize,
) -> io::Result<std::process::ExitCode> {
    let result = Writer::open(dst, signal)?.write(format!("{line}\n").into_bytes());
    match crate::process::interrupted_exit(signal) {
        Some(code) => Ok(code),
        None => result.map(|()| std::process::ExitCode::SUCCESS),
    }
}

pub fn write(
    signal: &AtomicUsize,
    emit: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<std::process::ExitCode> {
    struct Sink<'a>(Writer<'a>);
    impl Write for Sink<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            // write_all retries Interrupted. Stop this batch and let the
            // foreground convert the recorded signal to its actual status.
            self.0.write(buf.to_vec()).map_err(|err| {
                if err.kind() == io::ErrorKind::Interrupted {
                    io::Error::from(io::ErrorKind::BrokenPipe)
                } else {
                    err
                }
            })?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut out = io::BufWriter::with_capacity(64 * 1024, Sink(Writer::stdout(signal)?));
    let result = emit(&mut out).and_then(|()| out.flush());
    // Never let Drop repeat a partial or interrupted flush.
    let _ = out.into_parts();
    match signal.load(Ordering::Relaxed) {
        0 => result.map(|()| std::process::ExitCode::SUCCESS),
        sig => Ok(std::process::ExitCode::from(128 + sig as u8)),
    }
}

pub struct Writer<'a> {
    signal: &'a AtomicUsize,
    consumer: Option<File>,
    send: mpsc::SyncSender<Vec<u8>>,
    done: mpsc::Receiver<io::Result<()>>,
}

impl<'a> Writer<'a> {
    pub fn stdout(signal: &'a AtomicUsize) -> io::Result<Self> {
        Self::open(io::stdout(), signal)
    }

    pub(crate) fn open(dst: impl AsFd, signal: &'a AtomicUsize) -> io::Result<Self> {
        let mut file = File::from(dst.as_fd().try_clone_to_owned()?);
        let kind = file.metadata()?.file_type();
        let consumer = (kind.is_fifo() || kind.is_socket())
            .then(|| file.try_clone())
            .transpose()?;
        let (send, data) = mpsc::sync_channel::<Vec<u8>>(1);
        let (ack, done) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("hack-output".into())
            .spawn(move || {
                for bytes in data {
                    let result = file.write_all(&bytes);
                    if ack.send(result).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            signal,
            consumer,
            send,
            done,
        })
    }

    pub fn check(&self) -> io::Result<()> {
        if self.signal.load(Ordering::Relaxed) != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.consumer.as_ref().is_some_and(closed) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }

    // Only one batch can be in flight. Wait for it to finish before the
    // next tmux read, even when the pipe is full.
    pub fn write(&self, bytes: Vec<u8>) -> io::Result<()> {
        self.write_until(bytes, None)
    }
    pub(crate) fn write_until(&self, bytes: Vec<u8>, end: Option<Instant>) -> io::Result<()> {
        self.write_tracked(bytes, end, || {})
    }

    /// A canceled batch never reaches the writer. After enqueueing we can
    /// no longer safely append another record until the write is confirmed.
    pub(crate) fn write_tracked(
        &self,
        bytes: Vec<u8>,
        end: Option<Instant>,
        submitted: impl FnOnce(),
    ) -> io::Result<()> {
        self.check()?;
        self.send
            .send(bytes)
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        submitted();
        loop {
            if end.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.done.recv_timeout(Duration::from_millis(20)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => self.check()?,
            }
        }
    }
}
