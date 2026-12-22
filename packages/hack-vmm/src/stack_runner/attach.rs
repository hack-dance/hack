//! A dedicated connection to a single existing guest. Negotiation carries
//! only service identity. A command can be submitted at most once.
use super::{
    GuestClient, Session, StackState, VmmError, connect_ready_agent, require_live_stack_state,
    validate_service_id,
};
use hack_vm_protocol::{AttachInput, Request, Response, attach::Wire};
pub use hack_vm_protocol::{AttachOutput, Stream};
use std::{
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const HANDSHAKE: Duration = Duration::from_secs(5);
fn changed() -> VmmError {
    VmmError::invalid_input(
        "attachment",
        "the guest could not confirm the selected service and boot",
    )
}

/// The guest has admitted a service, but it has received no argv or environment.
pub struct Ready {
    path: PathBuf,
    state: StackState,
    pid: u32,
    generation: u64,
    stream: UnixStream,
}

/// Private launch data. Deliberately does not implement Debug.
pub struct Launch {
    /// Command and arguments, preserving argument boundaries.
    pub argv: Vec<String>,
    /// Environment overrides as key=value entries.
    pub env: Vec<String>,
    /// Empty inherits the service workdir.
    pub workdir: String,
    /// Initial columns and rows, or ordinary pipes.
    pub terminal: Option<(u16, u16)>,
}

/// A submitted command. Drop closes the connection and cancels the guest.
pub struct Connection {
    stream: UnixStream,
    wire: Wire,
    finished: bool,
}
impl AsFd for Connection {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

/// Authenticate the selected guest and obtain its current service generation.
pub fn open(
    path: &Path,
    id: &str,
    boot: &str,
    service: &str,
    one_off: bool,
) -> Result<Ready, VmmError> {
    validate_service_id(service)?;
    let state = require_live_stack_state(path)?;
    if state.name != id || state.is_provisional() || state.boot_uuid != boot {
        return Err(changed());
    }
    let mut selected = state.services.iter().filter(|s| s.id == service);
    let server = selected.next().ok_or_else(changed)?;
    if server.completed_init || server.pid == 0 || selected.next().is_some() {
        return Err(changed());
    }
    let stream = connect_ready_agent(&state.agent_sock, HANDSHAKE)?;
    let generation = negotiate(
        &stream,
        &state.boot_uuid,
        &state.incarnation_uuid,
        service,
        server.pid,
        one_off,
    )?;
    stream.set_nonblocking(true).map_err(|_| changed())?;
    Ok(Ready {
        path: path.into(),
        pid: server.pid,
        state,
        generation,
        stream,
    })
}

fn negotiate(
    stream: &UnixStream,
    boot: &str,
    incarnation: &str,
    service: &str,
    expected_pid: u32,
    one_off: bool,
) -> Result<u64, VmmError> {
    let mut session = Session::ready(stream, HANDSHAKE).map_err(|_| changed())?;
    if session.boot != boot
        || session.incarnation != incarnation
        || session.max_frame < hack_vm_protocol::MAX_FRAME as u32
    {
        return Err(changed());
    }
    match session.execute(&Request::ContainerAttach {
        id: service.to_owned(),
        pid: expected_pid,
        one_off,
    }) {
        Ok(Response::ContainerAttached {
            id,
            pid,
            generation,
        }) if id == service && pid == expected_pid => Ok(generation),
        _ => Err(changed()),
    }
}

impl Ready {
    /// The service process confirmed by this connection's guest.
    pub fn service_pid(&self) -> u32 {
        self.pid
    }

    /// Serialize privately before the final recheck. Submission consumes
    /// this object even after partial delivery or an interrupted send.
    pub fn submit(
        self,
        command: Launch,
        confirm: impl FnOnce() -> bool,
        cancel: impl Fn() -> bool,
    ) -> Result<Connection, VmmError> {
        let (cols, rows) = command.terminal.unwrap_or((0, 0));
        if command.terminal.is_some() && (cols == 0 || rows == 0) {
            return Err(changed());
        }
        let mut wire = Wire::default();
        wire.queue(&AttachInput::Launch {
            generation: self.generation,
            argv: command.argv,
            env: command.env,
            workdir: command.workdir,
            cols,
            rows,
        })
        .map_err(|_| changed())?;
        if require_live_stack_state(&self.path)? != self.state || !confirm() {
            return Err(changed());
        }
        let mut connection = Connection {
            stream: self.stream,
            wire,
            finished: false,
        };
        let deadline = Instant::now() + HANDSHAKE;
        while connection.pending() {
            if cancel() || Instant::now() >= deadline {
                return Err(changed());
            }
            let mut poll = libc::pollfd {
                fd: connection.stream.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: this exclusive connection remains live during poll.
            let ready = unsafe { libc::poll(&mut poll, 1, 25) };
            if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if ready < 0 || poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err(changed());
            }
            if ready > 0 {
                if cancel() {
                    return Err(changed());
                }
                connection.flush()?
            }
        }
        Ok(connection)
    }
}

impl Connection {
    /// Pending input must be sent before staging another frame.
    pub fn pending(&self) -> bool {
        self.wire.pending()
    }
    fn queue(&mut self, message: AttachInput) -> Result<(), VmmError> {
        if self.finished {
            return Err(changed());
        }
        self.wire.queue(&message).map_err(|_| changed())
    }
    /// Stage one nonempty, bounded stdin chunk.
    pub fn input(&mut self, bytes: &[u8]) -> Result<(), VmmError> {
        if bytes.is_empty() || bytes.len() > 32768 {
            return Err(changed());
        }
        self.queue(AttachInput::Data {
            bytes: bytes.to_vec(),
        })
    }
    /// Closing stdin leaves the output path open.
    pub fn eof(&mut self) -> Result<(), VmmError> {
        self.queue(AttachInput::Eof {})
    }
    /// Stage a terminal resize.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), VmmError> {
        if cols == 0 || rows == 0 {
            return Err(changed());
        }
        self.queue(AttachInput::Resize { cols, rows })
    }
    /// Make one nonblocking write.
    pub fn flush(&mut self) -> Result<(), VmmError> {
        self.wire.send(self.stream.as_fd()).map_err(|_| changed())
    }
    /// Decode at most one output frame, preserving partial input across polls.
    pub fn receive(&mut self) -> Result<Option<AttachOutput>, VmmError> {
        if self.finished {
            return Err(changed());
        }
        let frame = self
            .wire
            .receive(self.stream.as_fd())
            .map_err(|_| changed())?;
        self.finished = matches!(
            frame,
            Some(AttachOutput::Exit { .. } | AttachOutput::Failed {})
        );
        Ok(frame)
    }
}

#[cfg(test)]
mod tests;
