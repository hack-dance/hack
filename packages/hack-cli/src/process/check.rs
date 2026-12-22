//! A prerequisite can start agents even when the foreground probe exits.
//! Pin its session leader through the final group signal. After reaping,
//! inspect only. Never send a signal to an ID rediscovered in a census.
use super::{Task, exit_ready};
use std::{
    io,
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub(crate) enum Failure {
    Spawn,
    Timeout,
    Interrupted(i32, bool),
    Pending,
}

fn live(data: &[u8], group: i32) -> Option<bool> {
    let mut any = false;
    for line in std::str::from_utf8(data).ok()?.lines() {
        let mut row = line.split_ascii_whitespace();
        let pgid = row.next()?.parse::<i32>().ok()?;
        let state = row.next()?;
        if row.next().is_some() {
            return None;
        }
        any = true;
        if pgid == group && !state.starts_with('Z') {
            return Some(true);
        }
    }
    any.then_some(false)
}

fn settled(group: i32, end: Instant) -> bool {
    let cancel = AtomicUsize::default();
    loop {
        // SAFETY: signal zero only queries whether the group exists.
        if unsafe { libc::kill(-group, 0) } < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return true;
        }
        let Some(remaining) = end.checked_duration_since(Instant::now()) else {
            return false;
        };
        if let Some(path) = crate::host::processes::system_ps() {
            let mut command = Command::new(path);
            command
                .env_clear()
                .env("LC_ALL", "C")
                .env("PATH", "/usr/bin:/bin")
                .args(["-A", "-o", "pgid=,stat="]);
            if Task::inspect(&mut command, &cancel, remaining).and_then(|data| live(&data, group))
                == Some(false)
            {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn quiet(
    cmd: &Command,
    signal: &AtomicUsize,
    limit: Duration,
) -> Result<ExitStatus, Failure> {
    let cancelled = || signal.load(Ordering::Relaxed) as i32;
    let mut cmd = crate::host::Program::prepare(cmd)
        .ok_or(Failure::Spawn)?
        .into_session();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let s = cancelled();
    if s != 0 {
        return Err(Failure::Interrupted(s, true));
    }
    let mut child = cmd.spawn().map_err(|_| Failure::Spawn)?;
    let start = Instant::now();
    let reason = loop {
        if cancelled() != 0 {
            break None;
        }
        match exit_ready(&child) {
            Ok(true) => break None,
            Err(_) => break Some(Failure::Pending),
            _ => (),
        }
        if start.elapsed() >= limit {
            break Some(Failure::Timeout);
        }
        thread::sleep(Duration::from_millis(10));
    };
    let result = finish(&mut child, Duration::from_secs(5));
    let sig = cancelled();
    if sig != 0 {
        return Err(Failure::Interrupted(sig, result.is_some()));
    }
    if result.is_none() {
        return Err(Failure::Pending);
    }
    if let Some(f) = reason {
        return Err(f);
    }
    result.ok_or(Failure::Pending)
}

fn finish(child: &mut std::process::Child, limit: Duration) -> Option<ExitStatus> {
    let group = child.id() as i32;
    // SAFETY: setsid succeeded before exec. This is the only waiter and
    // WNOWAIT above prevents this PID from being reused before the kill.
    if group > 1 && exit_ready(child).is_ok() {
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    let deadline = Instant::now() + limit;
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => break None,
        }
    };
    let stopped = result.is_some() && group > 1 && settled(group, deadline);

    if stopped { result } else { None }
}

/// Start an isolated reader with no controlling terminal. Drain only stdout.
/// Keep the group leader waitable until all descendants have been signalled,
/// including when they closed stdout before the reader returned.
pub(crate) fn read_private(
    cmd: &Command,
    signal: &AtomicUsize,
    deadline: Instant,
    limit: usize,
) -> io::Result<zeroize::Zeroizing<Vec<u8>>> {
    use io::ErrorKind;
    use std::io::Read;
    let mut cmd = crate::host::Program::prepare(cmd)
        .ok_or(ErrorKind::NotFound)?
        .into_session();
    let (mut reader, writer) = io::pipe()?;
    super::nonblocking(&reader)?;
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(writer);
    if signal.load(Ordering::Relaxed) != 0 {
        return Err(ErrorKind::Interrupted.into());
    }
    if Instant::now() >= deadline {
        return Err(ErrorKind::TimedOut.into());
    }
    let mut child = cmd.spawn()?;
    drop(cmd);
    let mut output = zeroize::Zeroizing::new(Vec::with_capacity(limit));
    let mut buf = zeroize::Zeroizing::new([0u8; 8192]);
    let mut exited = None;
    let mut eof = false;
    let reply = loop {
        if signal.load(Ordering::Relaxed) != 0 {
            break Err(ErrorKind::Interrupted);
        }
        if Instant::now() >= deadline {
            break Err(ErrorKind::TimedOut);
        }
        if !eof {
            match reader.read(&mut buf[..]) {
                Ok(0) => eof = true,
                Ok(n) if n <= limit - output.len() => {
                    output.extend_from_slice(&buf[..n]);
                    continue;
                }
                Ok(_) => break Err(ErrorKind::FileTooLarge),
                Err(err)
                    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(err) => break Err(err.kind()),
            }
        }
        match exit_ready(&child) {
            Ok(false) => (),
            Ok(true) if eof => break Ok(()),
            Ok(true) => {
                if exited.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(250) {
                    break Err(ErrorKind::UnexpectedEof);
                }
            }
            Err(e) => break Err(e.kind()),
        }
        thread::sleep(Duration::from_millis(5));
    };
    let group = child.id() as i32;
    if reply.is_err() && group > 1 && matches!(exit_ready(&child), Ok(false)) {
        // SAFETY: child is our unreaped setsid leader.
        unsafe {
            libc::kill(-group, libc::SIGTERM);
        }
        let grace = Instant::now() + Duration::from_millis(500);
        while Instant::now() < grace && matches!(exit_ready(&child), Ok(false)) {
            thread::sleep(Duration::from_millis(10));
        }
    }
    let status = finish(&mut child, Duration::from_secs(2));
    reply?;
    if !status.is_some_and(|s| s.success()) {
        return Err(io::Error::other("Reader did not settle successfully"));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_or_partial_census_is_inconclusive() {
        assert_eq!(live(b"", 123), None);
        assert_eq!(live(b"100 S\n123\n", 123), None);
        assert_eq!(live(b"  100 S\n 123 Z+\n", 123), Some(false));
        assert_eq!(live(b"123 I+\n", 123), Some(true));
    }
}
