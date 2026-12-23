//! Wait for a host command without periodic wakeups. Only this invocation
//! owns the process group. Never take a signal target from a receipt or ps.
use super::{
    events::Events,
    foreground::{Event, Foreground},
    observe::Completion,
    record::Status,
};
use crate::{output, process::exit_ready};
use signal_hook::consts::signal::{SIGCHLD, SIGKILL, SIGTERM, SIGTSTP};
use std::{
    io,
    mem::MaybeUninit,
    os::unix::process::ExitStatusExt,
    process::{Child, ExitStatus},
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Cancellation {
    timeout: Option<Instant>,
    escalation: Option<Instant>,
    interrupted: Option<u8>,
    timed_out: bool,
}

impl Cancellation {
    fn code(&self) -> Option<u8> {
        self.interrupted.or(self.timed_out.then_some(124))
    }

    fn status(&self) -> Status {
        if self.timed_out {
            Status::TimedOut
        } else if self.interrupted.is_some() {
            Status::Cancelled
        } else {
            Status::Exited
        }
    }

    fn next(&self) -> Option<Instant> {
        self.timeout.into_iter().chain(self.escalation).min()
    }

    fn forward(&mut self, signal: i32) -> i32 {
        if self.interrupted.is_some() {
            self.escalation = None;
            return SIGKILL;
        }
        self.interrupted = Some((128 + signal) as u8);
        self.escalation
            .get_or_insert_with(|| Instant::now() + GRACE);
        signal
    }

    fn advance(&mut self, now: Instant) -> Option<i32> {
        if self.escalation.is_some_and(|d| d <= now) {
            self.escalation = None;
            self.timeout = None;
            return Some(SIGKILL);
        }
        if self.timeout.is_some_and(|d| d <= now) {
            self.timeout = None;
            self.timed_out = true;
            self.escalation.get_or_insert(now + GRACE);
            return Some(SIGTERM);
        }
        None
    }
}

fn account(pid: i32, cancel: &Cancellation) -> io::Result<Completion> {
    let mut status = 0;
    let mut usage = MaybeUninit::<libc::rusage>::uninit();
    loop {
        // SAFETY: this is the single waiter for the direct child, and both
        // out parameters refer to writable buffers of the required type.
        let rc = unsafe { libc::wait4(pid, &mut status, 0, usage.as_mut_ptr()) };
        if rc == pid {
            break;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    // SAFETY: wait4 returned this child's PID and initialized rusage.
    let usage = unsafe { usage.assume_init() };
    let us = |value: libc::timeval| value.tv_sec as f64 * 1_000_000. + value.tv_usec as f64;
    let scale = if cfg!(target_os = "linux") { 1024 } else { 1 };
    let status = ExitStatus::from_raw(status);
    let code = status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1) as u8;
    Ok(Completion {
        finished_at: output::now(),
        code: cancel.code().unwrap_or(code),
        status: cancel.status(),
        cpu_ms: Some((us(usage.ru_utime) + us(usage.ru_stime)) / 1000.),
        max_rss_bytes: u64::try_from(usage.ru_maxrss)
            .ok()
            .and_then(|n| n.checked_mul(scale)),
    })
}

pub(super) struct Job {
    child: Child,
    terminal: Option<Foreground>,
    events: Events,
    cancel: Cancellation,
}

impl Job {
    pub fn new(
        child: Child,
        terminal: Option<Foreground>,
        events: Events,
        timeout_ms: Option<f64>,
    ) -> Self {
        let timeout =
            timeout_ms.map(|ms| Instant::now() + Duration::from_millis((ms as u64).max(1)));
        Self {
            child,
            terminal,
            events,
            cancel: Cancellation {
                timeout,
                ..Default::default()
            },
        }
    }

    fn send(&mut self, signal: i32) {
        if let Some(tty) = &self.terminal {
            tty.send(signal);
            // The program can create a new session after launch. Its
            // original group still needs the sweep, and we must also
            // reap the direct child. Never follow it to another group.
            if signal == SIGKILL && matches!(exit_ready(&self.child), Ok(false)) {
                let _ = self.child.kill();
            }
            return;
        }
        let pid = self.child.id() as i32;
        if pid > 1 {
            // SAFETY: setsid or setpgid created this group at spawn. This method is
            // called only while the group leader is an unreaped child.
            unsafe {
                libc::kill(-pid, signal);
            }
        }
    }

    fn wrapper_signals(&mut self) -> io::Result<()> {
        for signal in self.events.pending() {
            match signal {
                SIGCHLD => (),
                SIGTSTP if self.cancel.code().is_none() => {
                    if let Some(group) = &self.terminal {
                        group.suspend()?;
                    }
                }
                SIGTSTP => (),
                _ => {
                    // In the terminal protocol the first cause wins, including
                    // expiry. A signal forwarded by the wrapper is echoed by
                    // the leader and must not count as a second request.
                    let next = if self.terminal.is_some() && self.cancel.code().is_some() {
                        SIGKILL
                    } else {
                        self.cancel.forward(signal)
                    };
                    self.send(next);
                }
            }
        }
        Ok(())
    }

    fn monitor(&mut self) -> io::Result<()> {
        loop {
            self.wrapper_signals()?;
            if let Some(tty) = &mut self.terminal
                && self.cancel.code().is_none()
            {
                while let Some(event) = tty.next()? {
                    match event {
                        Event::Signal(signal) => {
                            // The terminal has already delivered this event
                            // to every foreground member.
                            self.cancel.forward(signal);
                            break;
                        }
                        Event::Suspend => tty.suspend()?,
                        Event::Complete => return Ok(()),
                    }
                }
            }
            if exit_ready(&self.child)? {
                if self.cancel.code().is_some() {
                    // A descendant may still hold the caller's pipes.
                    self.send(SIGKILL);
                    return Ok(());
                }
                if let Some(tty) = &mut self.terminal {
                    // Disarm the deadline immediately. A keyboard interrupt
                    // relayed by the leader still wins over this exit.
                    self.cancel.timeout = None;
                    tty.done()?;
                } else {
                    return Ok(());
                }
            }
            if let Some(signal) = self.cancel.advance(Instant::now()) {
                self.send(signal);
            }
            if let Some(tty) = &self.terminal
                && self.cancel.code().is_none()
            {
                tty.wait(&self.events, self.cancel.next())?;
            } else {
                self.events.wait(self.cancel.next(), None)?;
            }
        }
    }

    pub fn finish(mut self) -> Completion {
        let mut confirmed = self.monitor().is_ok();
        if !confirmed && exit_ready(&self.child).is_ok() {
            self.send(SIGKILL);
            let _ = self.child.kill();
        }
        if let Some(tty) = &mut self.terminal {
            confirmed &= tty
                .settle(confirmed && self.cancel.code().is_none())
                .is_ok();
        }
        let result = account(self.child.id() as i32, &self.cancel);
        if confirmed && let Ok(completed) = result {
            return completed;
        }
        Completion {
            finished_at: output::now(),
            code: self.cancel.code().unwrap_or(1),
            status: Status::Interrupted,
            cpu_ms: None,
            max_rss_bytes: None,
        }
    }
}
