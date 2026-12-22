//! Finite hooks borrow stdin. Forward bytes immediately and only extract
//! an explicit hint from a bounded tail of the hook's own stderr.
use super::Failure;
use crate::{
    compose::{lifecycle::hooks::failure::Tail, log_snapshot::Lines},
    host::Program,
    output::stream::Writer,
    process::{Kind, Task},
    terminal::Restore,
};
use std::{
    io,
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

fn gone(id: i32) -> bool {
    for _ in 0..20 {
        // Observation only. The group may outlive its leader. Once we
        // have reaped that leader, never send it another signal.
        if unsafe { libc::kill(-id, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

pub(super) fn run(
    command: Command,
    json: bool,
    end: Instant,
    signal: &AtomicUsize,
    borrow: bool,
) -> io::Result<(u8, Option<String>)> {
    let mut child = Program::prepare(&command)
        .ok_or(io::ErrorKind::NotFound)?
        .into_command();
    let mut terminal = if borrow { Restore::stdin()? } else { None };
    let out = Writer::stdout(signal)?;
    let err = Writer::open(io::stderr(), signal)?;
    let mut lines = Lines::default();
    let mut tail = Tail::default();
    let mut stopping = None;
    let mut expired = false;
    let stdin = if borrow {
        Stdio::inherit()
    } else {
        Stdio::null()
    };
    let mut task = Task::with_input(&mut child, Kind::Follow, stdin)?;
    let id = i32::try_from(task.id())
        .ok()
        .filter(|&pid| pid > 1)
        .ok_or(io::ErrorKind::InvalidData)?;
    if let Some(tty) = &mut terminal
        && tty.lend(id)?
    {
        task.resume_terminal_stop()?;
    }
    loop {
        let seen = signal.load(Ordering::Relaxed) as i32;
        if stopping.is_none() && (seen != 0 || Instant::now() >= end) {
            expired = seen == 0;
            task.signal_owned_group(if expired { libc::SIGTERM } else { seen });
            stopping = Some(Instant::now());
        }
        if stopping.is_some_and(|at: Instant| at.elapsed() >= Duration::from_secs(3)) {
            task.signal_owned_group(libc::SIGKILL);
        }
        let status = task.poll_stream(|stderr, chunk| {
            if seen != 0 {
                return Ok(());
            }
            if stderr {
                lines.feed(chunk, |line| {
                    tail.push(line);
                    Ok(())
                })?;
            }
            if let Some(bytes) = chunk {
                let route = if stderr || json { &err } else { &out };
                route.write(bytes.to_vec())?;
            }
            Ok(())
        })?;
        if let Some(status) = status {
            if let Some(tty) = &mut terminal {
                tty.reclaim()?;
            }
            if !gone(id) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let code = if expired {
                124
            } else {
                status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)) as u8
            };
            return Ok((code, if code == 80 { tail.explicit() } else { None }));
        }
    }
}

pub(in crate::compose::authored) fn execute(
    commands: Vec<Command>,
    json: bool,
    end: Instant,
    signal: &AtomicUsize,
    check: impl Fn() -> bool,
) -> Result<(), Failure> {
    for command in commands {
        if !check() || signal.load(Ordering::Relaxed) != 0 {
            return Err(Failure::Uncertain);
        }
        if Instant::now() >= end {
            return Err(Failure::Exited {
                code: 124,
                hint: None,
            });
        }
        let (code, hint) = run(command, json, end, signal, true).map_err(|_| Failure::Uncertain)?;
        if code != 0 {
            return Err(Failure::Exited { code, hint });
        }
    }
    Ok(())
}
