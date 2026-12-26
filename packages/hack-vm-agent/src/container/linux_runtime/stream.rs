//! Dedicated interactive command I/O. All allocation happens before the
//! fork or in the agent. The child only installs descriptors and its tty.
use super::*;
use hack_vm_protocol::{AttachInput, AttachOutput, Stream, attach::Wire};
use std::{fs::File, io::Write, os::fd::BorrowedFd};

pub(super) struct Link<'a> {
    peer: BorrowedFd<'a>,
    input: OwnedFd,
    controller: OwnedFd,
    service: OwnedFd,
    tty: bool,
}

fn window(fd: RawFd, cols: u16, rows: u16) -> io::Result<()> {
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: fd is a live PTY and size has the kernel winsize layout.
    if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn fd(result: RawFd) -> io::Result<OwnedFd> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both callers transfer a freshly opened descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(result) })
}

impl<'a> Link<'a> {
    pub(super) fn new(
        peer: BorrowedFd<'a>,
        size: Option<(u16, u16)>,
        service: OwnedFd,
    ) -> io::Result<Self> {
        let (input, controller) = if let Some((cols, rows)) = size {
            let flags = libc::O_RDWR | libc::O_CLOEXEC | libc::O_NOCTTY;
            // SAFETY: both fds are independent of other forks. TIOCGPTPEER
            // opens exactly the peer of this PTY, without following a path.
            let (slave, master) = unsafe {
                let master = fd(libc::posix_openpt(flags))?;
                let raw = master.as_raw_fd();
                if libc::grantpt(raw) < 0 || libc::unlockpt(raw) < 0 {
                    return Err(io::Error::last_os_error());
                }
                let slave = fd(libc::ioctl(raw, libc::TIOCGPTPEER, flags))?;
                (slave, master)
            };
            window(master.as_raw_fd(), cols, rows)?;
            (slave, master)
        } else {
            create_cloexec_pipe()?
        };
        if input.as_raw_fd() < 3 || controller.as_raw_fd() < 3 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        set_nonblocking(controller.as_raw_fd())?;
        Ok(Self {
            peer,
            service,
            input,
            controller,
            tty: size.is_some(),
        })
    }

    /// Called in the workload between fork and exec.
    pub(super) unsafe fn child(&self, out: RawFd, err: RawFd, report: RawFd) {
        let input = self.input.as_raw_fd();
        let fds = if self.tty {
            [input; 3]
        } else {
            [input, out, err]
        };
        // SAFETY: only async-signal-safe descriptor/session operations.
        unsafe {
            if self.tty && (libc::setsid() < 0 || libc::ioctl(input, libc::TIOCSCTTY, 0) < 0) {
                report_err_and_exit(report, STAGE_INIT_SETUP);
            }
            for (target, source) in fds.into_iter().enumerate() {
                if source < 3 || libc::dup2(source, target as RawFd) < 0 {
                    report_err_and_exit(report, STAGE_INIT_SETUP);
                }
            }
            let _ = libc::close(input);
            let _ = libc::close(self.controller.as_raw_fd());
            let _ = libc::close(out);
            let _ = libc::close(err);
        }
    }
}

fn abort() -> io::Error {
    io::ErrorKind::ConnectionAborted.into()
}
fn pollfd(fd: RawFd, events: i16) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

struct Input {
    sink: Option<File>,
    bytes: Vec<u8>,
    offset: usize,
    tty: bool,
    closed: bool,
}

impl Input {
    fn writable_fd(&self) -> RawFd {
        self.sink.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }
    fn receive(&mut self, message: AttachInput) -> io::Result<()> {
        match message {
            AttachInput::Data { bytes } if !self.closed && !bytes.is_empty() => {
                if self.sink.is_some() {
                    self.bytes = bytes
                }
            }
            AttachInput::Eof {} if !self.closed => {
                self.closed = true;
                if self.tty && self.sink.is_some() {
                    self.bytes = vec![4]
                } else {
                    self.sink = None
                }
            }
            AttachInput::Resize { cols, rows } if self.tty && cols > 0 && rows > 0 => {
                window(self.writable_fd(), cols, rows)?;
            }
            // A second launch, malformed resize, duplicate EOF or explicit
            // cancellation cannot be reinterpreted as an ordinary keystroke.
            _ => return Err(abort()),
        }
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        let Some(sink) = &mut self.sink else {
            return Ok(());
        };
        match sink.write(&self.bytes[self.offset..]) {
            Ok(0) => return Err(abort()),
            Ok(size) => self.offset += size,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                return Ok(());
            }
            Err(err)
                if err.kind() == io::ErrorKind::BrokenPipe
                    || err.raw_os_error() == Some(libc::EIO) =>
            {
                self.sink = None;
                self.offset = self.bytes.len();
            }
            Err(err) => return Err(err),
        }
        if self.offset == self.bytes.len() {
            self.bytes.clear();
            self.offset = 0
        }
        Ok(())
    }
}

fn read_chunk(file: &mut File, buffer: &mut [u8], tty: bool) -> io::Result<Option<usize>> {
    match file.read(buffer) {
        Ok(count) => Ok(Some(count)),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) =>
        {
            Ok(None)
        }
        Err(err) if tty && err.raw_os_error() == Some(libc::EIO) => Ok(Some(0)),
        Err(err) => Err(err),
    }
}

fn output(file: &mut Option<File>, stream: Stream, tty: bool, wire: &mut Wire) -> io::Result<()> {
    let Some(source) = file else { return Ok(()) };
    let mut chunk = [0; 16384];
    match read_chunk(source, &mut chunk, tty)? {
        Some(0) => *file = None,
        Some(size) => wire
            .queue(&AttachOutput::Data {
                stream,
                bytes: chunk[..size].to_vec(),
            })
            .map_err(|_| abort())?,
        None => (),
    }
    Ok(())
}

/// The child reports an unusable working directory or a failed `execve` on a private pipe.
/// Both prove that the command never ran, so its own output is empty. Any other report,
/// or an incomplete one, leaves the launch unconfirmed.
fn start_failure(report: &[u8]) -> Option<(i32, String)> {
    let [stage @ (STAGE_WORKDIR | STAGE_EXEC), a, b, c, d] = report else {
        return None;
    };
    Some(launch_failure(*stage, i32::from_be_bytes([*a, *b, *c, *d])))
}

/// Explain the failure where the command's own error text would appear. A terminal has
/// one output stream, and its line discipline ends a line with CR LF.
fn explain(message: String, tty: bool) -> AttachOutput {
    let (stream, text) = if tty {
        (Stream::Stdout, message.replace('\n', "\r\n"))
    } else {
        (Stream::Stderr, message)
    };
    AttachOutput::Data {
        stream,
        bytes: text.into_bytes(),
    }
}

fn result(pid: libc::pid_t, guard: &mut ChildReapGuard, report: &[u8]) -> io::Result<i32> {
    let mut status = 0;
    loop {
        // SAFETY: the guard owns this specific, still unreaped monitor.
        if unsafe { libc::waitpid(pid, &mut status, 0) } == pid {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            if err.raw_os_error() == Some(libc::ECHILD) {
                guard.disarm()
            }
            return Err(err);
        }
    }
    guard.disarm();
    if report.is_empty() {
        return Ok(decode_wait_status(status));
    }
    start_failure(report)
        .map(|(exit_code, _)| exit_code)
        .ok_or_else(|| io::ErrorKind::Other.into())
}

pub(super) fn collect(
    pid: libc::pid_t,
    pipes: ChildPipes,
    opts: ChildCollectOptions<'_>,
    link: Option<Link<'_>>,
) -> io::Result<ChildCollectResult> {
    let Some(Link {
        input,
        controller,
        tty,
        service,
        peer,
    }) = link
    else {
        return collect_child_io_and_wait(pid, pipes, opts);
    };
    // Any error, including a disappearing peer under backpressure, kills
    // the owned cgroup and waits for its monitor before dropping its mounts.
    let mut guard = ChildReapGuard::new(pid, opts.cgroup_dir.map(Path::to_path_buf));
    drop(input);
    let mut stdin = Input {
        sink: Some(File::from(controller)),
        bytes: Vec::new(),
        offset: 0,
        tty,
        closed: false,
    };
    let ChildPipes {
        stdout_r,
        stderr_r,
        err_r,
    } = pipes;
    let mut outputs = if tty {
        [Some(stdin.sink.as_ref().unwrap().try_clone()?), None]
    } else {
        [Some(File::from(stdout_r)), Some(File::from(stderr_r))]
    };
    for output in outputs.iter().flatten() {
        set_nonblocking(output.as_raw_fd())?
    }
    set_nonblocking(err_r.as_raw_fd())?;
    let mut report = File::from(err_r);
    let mut failure = Vec::new();
    let mut report_open = true;
    let mut wire = Wire::default();
    let mut first = 0;
    let mut exited = None;
    let mut explained = false;
    loop {
        if opts.cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(abort());
        }
        if exited.is_none() && child_exited_without_reap(pid) {
            exited = Some(Instant::now());
            // Descendants cannot keep the terminal alive after their command exits.
            if let Some(cg) = opts.cgroup_dir {
                let _ = fs::write(cg.join("cgroup.kill"), b"1\n");
            }
        }
        if exited.is_some()
            && outputs.iter().all(Option::is_none)
            && !report_open
            && !wire.pending()
        {
            // Send this like other output, so that a lost peer still cancels.
            if !explained && let Some((_, message)) = start_failure(&failure) {
                explained = true;
                wire.queue(&explain(message, tty)).map_err(|_| abort())?;
                continue;
            }
            break;
        }
        let peer_events = libc::POLLRDHUP
            | if stdin.bytes.is_empty() {
                libc::POLLIN
            } else {
                0
            }
            | if wire.pending() { libc::POLLOUT } else { 0 };
        let from_child = |i: usize| {
            pollfd(
                if wire.pending() {
                    -1
                } else {
                    outputs[i].as_ref().map_or(-1, AsRawFd::as_raw_fd)
                },
                libc::POLLIN,
            )
        };
        let mut poll = [
            pollfd(peer.as_raw_fd(), peer_events),
            pollfd(
                if stdin.bytes.is_empty() {
                    -1
                } else {
                    stdin.writable_fd()
                },
                libc::POLLOUT,
            ),
            from_child(0),
            from_child(1),
            pollfd(
                if report_open { report.as_raw_fd() } else { -1 },
                libc::POLLIN,
            ),
            pollfd(service.as_raw_fd(), libc::POLLIN),
        ];
        // SAFETY: all poll entries borrow live descriptors for this call.
        let n = unsafe { libc::poll(poll.as_mut_ptr(), poll.len() as libc::nfds_t, 50) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            if !wire.pending() && exited.is_some_and(|at| at.elapsed() > Duration::from_secs(2)) {
                return Err(abort());
            }
            continue;
        }
        // A one-off has its own PID namespace. The original service can
        // stop while this peer stays connected, even under backpressure.
        if poll[5].revents != 0 {
            return Err(abort());
        }
        if poll[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLRDHUP | libc::POLLNVAL) != 0
        {
            return Err(abort());
        }
        if poll[0].revents & libc::POLLOUT != 0 {
            wire.send(peer).map_err(|_| abort())?
        }
        if poll[0].revents & libc::POLLIN != 0
            && let Some(frame) = wire.receive(peer).map_err(|_| abort())?
        {
            stdin.receive(frame)?;
        }
        if poll[1].revents != 0 {
            stdin.flush()?
        }
        for i in [first, 1 - first] {
            if poll[2 + i].revents != 0 && !wire.pending() {
                let stream = if i == 0 {
                    Stream::Stdout
                } else {
                    Stream::Stderr
                };
                output(&mut outputs[i], stream, tty, &mut wire)?;
                first = 1 - i;
            }
        }
        if poll[4].revents != 0 {
            let mut bytes = [0; 6];
            match read_chunk(&mut report, &mut bytes, false)? {
                Some(0) => report_open = false,
                Some(n) if failure.len() + n <= 5 => failure.extend_from_slice(&bytes[..n]),
                Some(_) => return Err(abort()),
                None => (),
            }
        }
    }
    let exit_code = result(pid, &mut guard, &failure)?;
    Ok(ChildCollectResult {
        exit_code,
        timed_out: false,
        stdout: Vec::new(),
        stderr: Vec::new(),
        exec_us: opts
            .exec_start
            .elapsed()
            .as_micros()
            .min(u128::from(u64::MAX)) as u64,
    })
}

/// Retain only the structural launch data needed for a fresh layer. Never
/// request block devices, uid/gid, mounts or mount identities from the client.
#[derive(Clone, Debug)]
pub(super) struct Template {
    devices: Vec<String>,
    pub(super) mounts: Vec<ContainerBindMountInput>,
    pub(super) hosts: Vec<String>,
    pub(super) policy: WorkloadPrivilegePolicy,
    memory: Option<u64>,
    pub(super) init: bool,
}
impl Template {
    pub(super) fn from_service(
        input: &ContainerStartInput,
        policy: WorkloadPrivilegePolicy,
    ) -> Self {
        Self {
            devices: input.erofs_devices.clone(),
            mounts: input.mounts.clone(),
            hosts: input.hosts.clone(),
            policy,
            memory: (input.memory_max_mib > 0)
                .then(|| u64::from(input.memory_max_mib) * 1024 * 1024),
            init: input.init,
        }
    }
}

fn live<'a>(
    state: &'a mut ContainerRegistryState,
    id: &str,
) -> io::Result<&'a mut PersistentContainer> {
    if state.admission_closed {
        return Err(abort());
    }
    let Some(ContainerSlot::Active(ctr)) = state.slots.get_mut(id) else {
        return Err(abort());
    };
    ctr.refresh_exit_status();
    if ctr.frozen || !ctr.exit_state.is_running() {
        return Err(abort());
    }
    pidfd_send_signal(ctr.container_pidfd.as_ref().ok_or_else(abort)?, 0)?;
    Ok(ctr)
}

pub(super) fn admit(os: &OsContainerRuntime, id: &str, pid: u32, one_off: bool) -> io::Result<u64> {
    let mut state = os.state.lock().unwrap_or_else(|e| e.into_inner());
    let ctr = live(&mut state, id)?;
    if ctr.container_pid as u32 != pid || (one_off && ctr.template.is_none()) {
        return Err(abort());
    }
    Ok(ctr.generation)
}

pub(super) fn launch(
    os: &OsContainerRuntime,
    request: &AttachedCommand,
    peer: BorrowedFd<'_>,
) -> io::Result<i32> {
    let command = &request.command;
    let service = {
        let mut state = os.state.lock().unwrap_or_else(|e| e.into_inner());
        let ctr = live(&mut state, &command.id)?;
        if ctr.generation != request.generation {
            return Err(abort());
        }
        ctr.container_pidfd
            .as_ref()
            .ok_or_else(abort)?
            .try_clone()?
    };
    let link = Link::new(peer, request.terminal, service)?;
    if !request.one_off {
        return os
            .exec_container_inner(command, Some(request.generation), None, Some(link))
            .map(|(out, _)| out.exit_code);
    }
    let (template, input) = {
        let mut state = os.state.lock().unwrap_or_else(|e| e.into_inner());
        let ctr = live(&mut state, &command.id)?;
        if ctr.generation != request.generation {
            return Err(abort());
        }
        let service = ctr.template.as_ref().ok_or_else(abort)?;
        let input = ContainerRunInput {
            id: command.id.clone(),
            erofs_devices: service.devices.clone(),
            argv: command.argv.clone(),
            env: merge_container_exec_env(&ctr.env, &command.env),
            workdir: resolve_container_exec_workdir(&ctr.workdir, &command.workdir).to_owned(),
            memory_max_bytes: service.memory,
            timeout_ms: command.timeout_ms,
            max_output_bytes: 0,
        };
        ctr.active_execs += 1;
        (service.clone(), input)
    };
    let _guard = ExecAdmissionGuard {
        generation: request.generation,
        state: &os.state,
        changed: &os.changed,
        id: command.id.clone(),
    };
    os.run_container_inner(&input, Some(&template), Some(link))
        .map(|out| out.exit_code)
}

#[cfg(test)]
mod tests;
