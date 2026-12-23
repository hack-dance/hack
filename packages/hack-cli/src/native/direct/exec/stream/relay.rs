use crate::{output::stream::Writer, terminal::Device};
use hack_vmm::stack_runner::attach::{AttachOutput, Connection, Stream};
use std::{
    io::{self, IsTerminal},
    os::fd::{AsFd, AsRawFd},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

fn cancelled() -> io::Error {
    io::ErrorKind::Interrupted.into()
}
fn window() -> io::Result<(u16, u16)> {
    // Query the same descriptor whose termios we changed, even when a
    // different controlling terminal is present.
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    if unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCGWINSZ, &mut size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((size.ws_col.max(1), size.ws_row.max(1)))
}

struct Screen {
    tty: Device,
    saved: libc::termios,
    active: bool,
    size: (u16, u16),
}
impl Screen {
    fn open() -> io::Result<Self> {
        let tty = Device::input()?;
        if !tty.ours() && !tty.detached_console() {
            return Err(cancelled());
        }
        let saved = tty.attributes()?;
        Ok(Self {
            tty,
            saved,
            active: false,
            size: window()?,
        })
    }
    fn activate(&mut self) -> bool {
        if !self.tty.ours() && !self.tty.detached_console() {
            return false;
        }
        let mut raw = self.saved;
        // SAFETY: raw is a private copy of initialized input attributes.
        unsafe { libc::cfmakeraw(&mut raw) }
        self.active = true;
        self.tty.restore(&raw).is_ok()
    }
    fn restore(&mut self) -> bool {
        if self.active {
            self.active = self.tty.restore(&self.saved).is_err()
        }
        !self.active
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        self.restore();
    }
}

pub(super) struct Console<'a> {
    screen: Option<Screen>,
    stdout: Writer<'a>,
    stderr: Writer<'a>,
}
impl<'a> Console<'a> {
    pub(super) fn prepare(terminal: bool, signal: &'a AtomicUsize) -> io::Result<Self> {
        let screen = terminal.then(Screen::open).transpose()?;
        Ok(Self {
            screen,
            stdout: Writer::stdout(signal)?,
            stderr: Writer::open(io::stderr(), signal)?,
        })
    }
    pub(super) fn size(&self) -> Option<(u16, u16)> {
        self.screen.as_ref().map(|s| s.size)
    }
    pub(super) fn activate(&mut self) -> bool {
        self.stdout.check().is_ok()
            && self.stderr.check().is_ok()
            && self.screen.as_mut().is_none_or(Screen::activate)
    }
    pub(super) fn restore(&mut self) -> bool {
        self.screen.as_mut().is_none_or(Screen::restore)
    }

    pub(super) fn relay(&mut self, mut link: Connection) -> io::Result<ExitCode> {
        let mut eof = false;
        if self.screen.is_none() && io::stdin().is_terminal() {
            link.eof().map_err(|_| cancelled())?;
            eof = true;
        }
        loop {
            self.stdout.check()?;
            self.stderr.check()?;
            if let Some(tty) = &mut self.screen {
                if !tty.tty.ours() && !tty.tty.detached_console() {
                    return Err(cancelled());
                }
                if !link.pending() {
                    let (cols, rows) = window()?;
                    if (cols, rows) != tty.size {
                        link.resize(cols, rows).map_err(|_| cancelled())?;
                        tty.size = (cols, rows);
                    }
                }
            }
            let mut fds = [
                libc::pollfd {
                    fd: link.as_fd().as_raw_fd(),
                    events: libc::POLLIN | if link.pending() { libc::POLLOUT } else { 0 },
                    revents: 0,
                },
                libc::pollfd {
                    fd: if eof || link.pending() {
                        -1
                    } else {
                        libc::STDIN_FILENO
                    },
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: both descriptors remain borrowed across this bounded poll.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, 40) } < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            let events = fds[0].revents;
            if events & libc::POLLNVAL != 0 {
                return Err(cancelled());
            }
            if events & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                if let Some(frame) = link.receive().map_err(|_| cancelled())? {
                    match frame {
                        AttachOutput::Data {
                            stream: Stream::Stdout,
                            bytes,
                        } => self.stdout.write(bytes)?,
                        AttachOutput::Data {
                            stream: Stream::Stderr,
                            bytes,
                        } => self.stderr.write(bytes)?,
                        AttachOutput::Exit { exit_code } if (-127..=255).contains(&exit_code) => {
                            let code = if exit_code < 0 {
                                128 - exit_code
                            } else {
                                exit_code
                            };
                            return Ok(ExitCode::from(code as u8));
                        }
                        _ => return Err(cancelled()),
                    }
                }
                // Drain bytes preceding a hangup before considering input.
                if events & (libc::POLLHUP | libc::POLLERR) != 0 {
                    continue;
                }
            }
            if events & libc::POLLOUT != 0 {
                link.flush().map_err(|_| cancelled())?
            }
            if fds[1].revents != 0 {
                let mut buf = [0; 16384];
                // SAFETY: stdin is exclusively consumed by this command.
                let n =
                    unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    let error = io::Error::last_os_error();
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) {
                        continue;
                    }
                    return Err(error);
                }
                if n == 0 {
                    eof = true;
                    link.eof().map_err(|_| cancelled())?;
                } else {
                    link.input(&buf[..n as usize]).map_err(|_| cancelled())?;
                }
            }
        }
    }
}
