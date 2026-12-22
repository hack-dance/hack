//! Bounded, interruptible wait for the same cooperative owner as the
//! TypeScript writers. Never use age or a failed permission check to
//! infer that a PID has exited.
use super::*;
use std::{
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub(crate) enum Error {
    Changed,
    Timeout { recovery_busy: bool },
}

fn dead(dir: &Directory, name: &CStr) -> Option<(File, String)> {
    let mut file = dir.file(name, libc::O_RDONLY).ok()?;
    let mut bytes = String::new();
    Read::by_ref(&mut file)
        .take(129)
        .read_to_string(&mut bytes)
        .ok()?;
    if bytes.len() > 128 {
        return None;
    }
    let pid = pid(&bytes)?;
    // SAFETY: the parsed PID is positive and signal 0 only checks existence.
    if unsafe { libc::kill(pid, 0) } != -1
        || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    {
        return None;
    }
    dir.names(name, &file.metadata().ok()?)
        .then_some((file, bytes))
}

fn recover(dir: &Directory, name: &CStr, recovery: &str) -> Option<bool> {
    let Some((observed, receipt)) = dead(dir, name) else {
        return Some(false);
    };
    let Some(guard) = dir.claim_child(recovery)? else {
        return Some(true);
    };
    // The pre-lock observation cannot by itself authorize release.
    if let Some((file, bytes)) = dead(dir, name)
        && bytes == receipt
        && observed
            .metadata()
            .is_ok_and(|a| file.metadata().is_ok_and(|b| same(&a, &b)))
        && guard.check().is_some()
        && dir.check().is_some()
    {
        drop(Claim {
            dir,
            name,
            file,
            bytes,
        });
    }
    dir.retire_child(&guard)?;
    Some(false)
}

pub(crate) fn acquire<'a>(
    dir: &'a Directory,
    name: &'a CStr,
    signal: &AtomicUsize,
    timeout: Duration,
) -> Result<Claim<'a>, Error> {
    let guard = format!("{}.recovery", name.to_str().map_err(|_| Error::Changed)?);
    let start = Instant::now();
    loop {
        if crate::process::interrupted_exit(signal).is_some() || dir.check().is_none() {
            return Err(Error::Changed);
        }
        match try_claim(dir, name) {
            Ok(guard) => return Ok(guard),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            _ => return Err(Error::Changed),
        }
        let busy = recover(dir, name, &guard).ok_or(Error::Changed)?;
        let Some(left) = timeout.checked_sub(start.elapsed()) else {
            return Err(Error::Timeout {
                recovery_busy: busy,
            });
        };
        std::thread::sleep(left.min(Duration::from_millis(
            25 + u64::from(std::process::id() % 75),
        )));
    }
}
