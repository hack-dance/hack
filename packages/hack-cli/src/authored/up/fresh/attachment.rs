//! The foreground launcher stays on the controlling terminal. Only the
//! separately supervised owner may signal its direct graph child. Closing
//! the launch socket (including on SIGHUP or parent death) asks it to stop.
use super::*;
use std::{net::Shutdown, process::Child, thread};

pub(in crate::authored::up) struct Attachment {
    peer: UnixStream,
    owner: Child,
    stopped: bool,
}

impl Attachment {
    pub(super) fn new(peer: UnixStream, owner: Child) -> Self {
        Self {
            peer,
            owner,
            stopped: false,
        }
    }

    fn request_stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            let _ = self.peer.shutdown(Shutdown::Write);
        }
    }

    pub(in crate::authored::up) fn wait(mut self, signal: &AtomicUsize) -> io::Result<ExitCode> {
        let mut deadline = None;
        loop {
            if let Some(status) = self.owner.try_wait()? {
                if let Some(code) = interrupted_exit(signal) {
                    return Ok(code);
                }
                if status.success() {
                    return Ok(ExitCode::SUCCESS);
                }
                let written = output::stream::line(
                    io::stderr(),
                    "Native owner exited without confirming shutdown. Inspect the selected project with hack ps before retrying.",
                    signal,
                )?;
                return Ok(if written == ExitCode::SUCCESS {
                    ExitCode::FAILURE
                } else {
                    written
                });
            }
            if let Some(code) = interrupted_exit(signal) {
                self.request_stop();
                let end = deadline.get_or_insert_with(|| {
                    Instant::now()
                        + startup_budget(
                            std::env::var_os("HACK_COMPOSE_STARTUP_TIMEOUT_MS").as_deref(),
                        )
                        .unwrap_or(Duration::from_secs(90))
                });
                if Instant::now() >= *end {
                    return Ok(code);
                }
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        // Covers a lost output stream or interrupt between Ready and wait.
        self.request_stop();
    }
}

/// Consume a lost launcher once. A stale generation must never receive
/// an automatic second signal just because the socket remains closed.
pub(super) fn disconnected(launcher: &mut Option<&UnixStream>) -> bool {
    if launcher.is_some_and(|s| !waiting(s)) {
        *launcher = None;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::sync::Arc;

    fn attached() -> Attachment {
        let (parent, worker) = UnixStream::pair().unwrap();
        let mut command = Command::new("/bin/sh");
        runtime::session(&mut command);
        let child = command
            .env_clear()
            .args(["-c", "if read line; then exit 91; fi"])
            .stdin(Stdio::from(OwnedFd::from(worker)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Attachment::new(parent, child)
    }

    #[test]
    fn interruption_closes_only_the_launcher_channel_and_waits_for_its_owner() {
        for sig in [libc::SIGINT, libc::SIGHUP, libc::SIGTERM] {
            let mut owner = attached();
            assert!(owner.owner.try_wait().unwrap().is_none());
            let signal = Arc::new(AtomicUsize::new(0));
            let sender = Arc::clone(&signal);
            let delayed = thread::spawn(move || {
                thread::sleep(Duration::from_millis(60));
                sender.store(sig as usize, Ordering::Relaxed);
            });
            let result = owner.wait(&signal).unwrap();
            delayed.join().unwrap();
            assert_eq!(result, ExitCode::from(128 + sig as u8));
        }
    }
    #[test]
    fn attachment_receives_an_external_stop_and_does_not_require_an_interrupt() {
        let (parent, _worker) = UnixStream::pair().unwrap();
        let mut command = Command::new("/bin/sh");
        runtime::session(&mut command);
        let child = command.env_clear().args(["-c", "exit 0"]).spawn().unwrap();
        let owner = Attachment::new(parent, child);
        assert_eq!(owner.wait(&AtomicUsize::new(0)).unwrap(), ExitCode::SUCCESS);
    }
    #[test]
    fn an_unprinted_ready_result_also_requests_a_single_retaining_stop() {
        let mut owner = attached();
        owner.request_stop();
        owner.request_stop();
        let exit = owner.owner.wait().unwrap();
        assert_eq!(exit.signal(), None);
        assert!(exit.success());

        // Observe Drop from the owner side. Another thread may briefly
        // inherit a descriptor across fork. Retain one deliberately so
        // only SHUT_WR, not the last close, can notify the owner here.
        let (parent, worker) = UnixStream::pair().unwrap();
        let _alias = parent.try_clone().unwrap();
        let mut launch = Some(&worker);
        assert!(!disconnected(&mut launch));
        let mut command = Command::new("/bin/sh");
        runtime::session(&mut command);
        let child = command.env_clear().args(["-c", "exit 0"]).spawn().unwrap();
        let mut attached = Attachment::new(parent, child);
        assert!(attached.owner.wait().unwrap().success());
        assert!(!disconnected(&mut launch));
        drop(attached);
        assert!(disconnected(&mut launch));
        assert!(!disconnected(&mut launch));
        let mut detached = None;
        assert!(!disconnected(&mut detached));
    }
}
