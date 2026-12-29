//! A prerequisite can start agents even when the foreground probe exits.
//! Pin its session leader through the final group signal. After reaping,
//! inspect only. Never send a signal to an ID rediscovered in a census.
use super::{Task, exit_ready};
use std::{
    io,
    process::{Child, Command, ExitStatus, Stdio},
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

fn group_live(group: i32, end: Instant) -> Option<bool> {
    // SAFETY: signal zero only queries whether the group exists.
    if unsafe { libc::kill(-group, 0) } < 0
        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        return Some(false);
    }
    let mut command = Command::new(crate::host::processes::system_ps()?);
    command
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin")
        .args(["-A", "-o", "pgid=,stat="]);
    let remaining = end.checked_duration_since(Instant::now())?;
    let data = Task::inspect(&mut command, &AtomicUsize::default(), remaining)?;
    live(&data, group)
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

fn stop_group(leader: &Child) {
    // SAFETY: this is our private group. The only waiter still owns
    // the leader's PID at every call, including after its exit.
    unsafe {
        libc::kill(-(leader.id() as i32), libc::SIGKILL);
    }
}

fn finish(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    finish_with(child, limit, stop_group, group_live)
}

fn finish_with(
    child: &mut Child,
    limit: Duration,
    mut stop: impl FnMut(&Child),
    mut observe: impl FnMut(i32, Instant) -> Option<bool>,
) -> Option<ExitStatus> {
    let group = i32::try_from(child.id()).ok()?;
    if group <= 1 {
        return None;
    }
    let deadline = Instant::now() + limit;
    let mut retried_census = false;
    // A helper can fork during the first signal. Wait without reaping,
    // then sweep again while the leader still pins this group number.
    loop {
        let exited = exit_ready(child).ok()?;
        stop(child);
        if exited {
            // Reserve time for the final observation even if ps stalls.
            let remaining = deadline.saturating_duration_since(Instant::now());
            match observe(group, deadline - remaining / 2) {
                Some(true) => {}
                // Retry a transient failure once. A missing ps must not
                // make every successful check wait out the deadline.
                None if !retried_census => retried_census = true,
                Some(false) | None => break,
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // Only observe after reaping. The kernel can now reuse the number.
    let status = child.try_wait().ok()??;
    while observe(group, deadline) != Some(false) {
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
    Some(status)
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
    use std::os::unix::process::CommandExt;

    fn late_descendant(mut miss_census: bool) {
        let mut leader = Command::new("/bin/sh")
            .args(["-c", "trap '' HUP; (sleep 15 & wait) & exit 37"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let limit = Duration::from_secs(5);
        let deadline = Instant::now() + limit;
        while !exit_ready(&leader).unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let mut sweeps = 0;
        let status = finish_with(
            &mut leader,
            limit,
            |child| {
                assert!(exit_ready(child).unwrap());
                sweeps += 1;
                // Model a fork escaping the first signal. The descendant
                // and every later signal are real.
                if sweeps > 1 {
                    stop_group(child);
                }
            },
            |group, end| {
                if std::mem::take(&mut miss_census) {
                    None
                } else {
                    group_live(group, end)
                }
            },
        );
        assert!(sweeps >= 2);
        assert_eq!(status.unwrap().code(), Some(37));
        assert_eq!(
            exit_ready(&leader).unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn a_late_descendant_is_stopped_before_reaping_the_leader() {
        late_descendant(false);
    }

    #[test]
    fn a_failed_first_census_does_not_abandon_a_late_descendant() {
        late_descendant(true);
    }

    #[test]
    fn an_unconfirmed_stop_still_reaps_the_leader() {
        let mut leader = Command::new("/bin/sleep")
            .arg("15")
            .process_group(0)
            .spawn()
            .unwrap();
        let result = finish_with(
            &mut leader,
            Duration::from_millis(500),
            stop_group,
            |_, _| None,
        );
        assert!(result.is_none());
        assert_eq!(
            exit_ready(&leader).unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn a_missing_or_partial_census_is_inconclusive() {
        assert_eq!(live(b"", 123), None);
        assert_eq!(live(b"100 S\n123\n", 123), None);
        assert_eq!(live(b"  100 S\n 123 Z+\n", 123), Some(false));
        assert_eq!(live(b"123 I+\n", 123), Some(true));
    }
}
