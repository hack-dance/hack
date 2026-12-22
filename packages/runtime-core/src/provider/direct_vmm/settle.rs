//! A cancelled stack launch may still be unwinding after the project helper
//! exits. Synchronize with its existing stack lock before sampling state.
use super::project_stack_dir;
use crate::{Candidate, CandidateError, provider::state};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    time::{Duration, Instant},
};

fn busy() -> CandidateError {
    CandidateError::new(
        "direct_stack_transition",
        "The Direct VM is still changing state. Check the original project before stopping it.",
    )
}

/// Wait for the VMM to finish rolling back a provisional boot. This does not
/// authorize a stop. The project owner must check the run and boot afterwards.
/// Never create a lock for an attempt that did not reach the VMM.
pub fn wait_for_launch(
    candidate: &Candidate,
    owner: &str,
    wait: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<(), CandidateError> {
    if owner.len() != 32 || !owner.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(busy());
    }
    let root = project_stack_dir(candidate, &format!("d{}", &owner[..16]))?;
    crate::reject_aliased_state(&root)?;
    if !root.try_exists().map_err(state::io)? {
        return Ok(());
    }
    state::check_private_directory(&root)?;
    let path = root.join(".stack.lock");
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        result => result.map_err(state::io)?,
    };
    let pin = file.metadata().map_err(state::io)?;
    // SAFETY: geteuid takes no arguments.
    if !pin.is_file()
        || pin.uid() != unsafe { libc::geteuid() }
        || pin.nlink() != 1
        || pin.mode() & 0o077 != 0
    {
        return Err(busy());
    }
    let start = Instant::now();
    loop {
        if cancelled() {
            return Err(busy());
        }
        match state::flock(&file, libc::LOCK_SH | libc::LOCK_NB) {
            Ok(()) => break,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => (),
            Err(_) => return Err(busy()),
        }
        if start.elapsed() >= wait {
            return Err(busy());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    state::check_private_directory(&root)?;
    let current = path.symlink_metadata().map_err(state::io)?;
    if (current.dev(), current.ino(), current.nlink()) != (pin.dev(), pin.ino(), 1) {
        return Err(busy());
    }
    Ok(())
}
