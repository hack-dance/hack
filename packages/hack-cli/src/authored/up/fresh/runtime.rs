//! The supervising frontend never forwards child stderr, arguments from a
//! control frame, or unvalidated stdout. It retains the direct Child handle
//! until terminal evidence has been read, even if the launcher disappears.
use super::*;
use crate::{process::exit_ready, saved::StopOwner};
use std::{
    io::Read,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Stdio},
};

pub(super) use crate::process::{session, terminate};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    version: u8,
    kind: String,
    run: String,
    review: String,
    receipt: Receipt,
}
fn decode(
    bytes: &[u8],
    run: &str,
    expected: &hack_runtime_core::provider::native_input::Review,
) -> Option<Receipt> {
    if bytes.len() > MAX_READY || !bytes.ends_with(b"\n") || bytes.contains(&b'\r') {
        return None;
    }
    let got: Ready = serde_json::from_slice(bytes).ok()?;
    let wire: Value = serde_json::from_slice(bytes).ok()?;
    (got.version == 2
        && got.kind == "native-graph-foreground-ready"
        && got.run == run
        && got.review == expected.review_id()
        && got.receipt.review() == expected
        && serde_json::to_value(&got.receipt).ok()? == wire["receipt"])
        .then_some(got.receipt)
}

use hack_runtime_core::provider::native_input::Review;
const MAX_READY: usize = 65536;
const MAX_TERMINAL: usize = 256 * 1024;

/// The two documents share one stream. Cancellation can occur anywhere,
/// including before the first read, or halfway through a Ready envelope.
#[derive(Default)]
struct Responses {
    pending: Vec<u8>,
    ready: Option<Receipt>,
}
impl Responses {
    fn append(&mut self, bytes: &[u8]) -> Option<()> {
        let allowance = if self.ready.is_some() { 0 } else { MAX_READY };
        if self.pending.len().checked_add(bytes.len())? > MAX_TERMINAL + allowance {
            return None;
        }
        self.pending.extend_from_slice(bytes);
        Some(())
    }

    fn consume_ready(&mut self, run: &str, expected: &Review) -> Option<()> {
        if self.ready.is_some() {
            return None;
        }
        let end = self.pending.iter().position(|b| *b == b'\n')? + 1;
        self.ready = Some(decode(&self.pending[..end], run, expected)?);
        self.pending.drain(..end);
        Some(())
    }

    fn terminal(&mut self, run: &str, expected: &Review) -> Option<Receipt> {
        // A clean pre-handoff cancellation can have a Ready line followed
        // by the final document, or the final document alone. Never skip
        // a malformed prefix or accept a second Ready.
        if self.ready.is_none() {
            let _ = self.consume_ready(run, expected);
        }
        if self.pending.len() > MAX_TERMINAL {
            return None;
        }
        let receipt: Receipt = serde_json::from_slice(&self.pending).ok()?;
        let wire: Value = serde_json::from_slice(&self.pending).ok()?;
        (receipt.review() == expected && serde_json::to_value(&receipt).ok()? == wire)
            .then_some(receipt)
    }
}

pub(super) struct Runtime {
    responses: Responses,
    handed_off: bool,
    child: Child,
    reader: UnixStream,
    sent: bool,
    reaped: bool,
    stop: Option<StopOwner>,
}

impl Runtime {
    pub(super) fn spawn(
        candidate: &Candidate,
        launch: &environment::Launch,
        source: &Path,
        deadline: Instant,
        private: Option<UnixStream>,
        check: impl Fn() -> Option<()>,
    ) -> Option<Self> {
        let mut cmd = native::runtime_command(
            &candidate.executable,
            &candidate.checkout,
            &["graph", "native", "serve", "--source-file"],
        )
        .ok()?;
        let (reader, output) = UnixStream::pair().ok()?;
        reader
            .set_read_timeout(Some(Duration::from_millis(40)))
            .ok()?;
        let timeout = deadline
            .checked_duration_since(Instant::now())?
            .as_millis()
            .div_ceil(1000);
        if !(1..=300).contains(&timeout) {
            return None;
        }
        cmd.current_dir(launch.root()).arg(source).args([
            "--expect-review",
            launch.review().review_id(),
            "--timeout-seconds",
            &timeout.to_string(),
        ]);
        launch.storage_args(&mut cmd);
        if let Some(read) = private {
            cmd.arg("--environment-stdin")
                .stdin(Stdio::from(OwnedFd::from(read)));
        } else {
            cmd.stdin(Stdio::null());
        }
        session(&mut cmd);
        cmd.arg("--json")
            .stdout(Stdio::from(OwnedFd::from(output)))
            .stderr(Stdio::null());
        check()?;
        let child = cmd.spawn().ok()?;
        drop(cmd);
        Some(Self {
            child,
            responses: Responses::default(),
            handed_off: false,
            reader,
            sent: false,
            reaped: false,
            stop: None,
        })
    }

    /// Everything after spawn keeps a handle to this child even if
    /// provenance, private delivery or readiness later fails.
    pub(super) fn connect(
        &mut self,
        candidate: &Candidate,
        launch: &environment::Launch,
        signal: &AtomicUsize,
        check: impl FnOnce() -> Option<()>,
    ) -> Option<()> {
        self.stop = Some(StopOwner::capture(
            &mut self.child,
            &candidate.executable,
            launch.run(),
            signal,
        )?);
        check()?;
        self.running()?;
        Some(())
    }

    pub(super) fn cancel(&mut self) {
        self.signal();
    }

    pub(super) fn running(&self) -> Option<()> {
        (!self.reaped && !exit_ready(&self.child).ok()?).then_some(())
    }

    pub(super) fn stop(&self) -> Option<&StopOwner> {
        self.stop.as_ref()
    }

    pub(super) fn ready(
        &mut self,
        launch: &environment::Launch,
        mut active: impl FnMut() -> bool,
    ) -> Option<Receipt> {
        let mut buf = [0; 8192];
        while active() {
            match self.reader.read(&mut buf) {
                Ok(0) => return None,
                Ok(n) => {
                    self.responses.append(&buf[..n])?;
                    if buf[..n].contains(&b'\n') {
                        self.responses
                            .consume_ready(launch.run(), launch.review())?;
                        // Trailing data means the child is already terminating.
                        // Keep it for terminal verification, never report Ready.
                        if !self.responses.pending.is_empty() {
                            return None;
                        }
                        self.running()?;
                        return self.responses.ready.clone();
                    }
                    if self.responses.pending.len() >= MAX_READY {
                        return None;
                    }
                }
                Err(err) if temporary(&err) => (),
                Err(_) => return None,
            }
        }
        None
    }
    pub(super) fn handed_off(&mut self) {
        self.handed_off = true;
    }

    pub(super) fn observed(&self) -> Option<&Receipt> {
        self.responses.ready.as_ref()
    }

    fn signal(&mut self) {
        if !self.sent && !self.reaped {
            self.sent = true;
            terminate(&self.child);
        }
    }
    /// Polling is bounded per turn. A requested stop is idempotent while
    /// the original owner drains and publishes its final receipt.
    pub(super) fn supervise(
        &mut self,
        signal: &AtomicUsize,
        mut launcher: Option<&UnixStream>,
        run: &str,
        review: &Review,
        route_lost: impl Fn() -> bool,
        check: impl Fn() -> Option<()>,
    ) -> Option<Receipt> {
        let mut buf = [0; 8192];
        loop {
            if !self.sent {
                let stop = self.stop.as_mut()?;
                let requested = stop.requested()?;
                let lost = attachment::disconnected(&mut launcher) || route_lost();
                if signal.swap(0, Ordering::Relaxed) != 0 || requested || lost {
                    if check().is_some() {
                        self.signal();
                    } else {
                        // The graph watches this frontend for death. Keep
                        // supervising it. Require a new request after repair.
                        stop.reply(false);
                    }
                }
            }
            match self.reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.responses.append(&buf[..n])?,
                Err(err) if temporary(&err) => (),
                _ => return None,
            }
        }
        // The stock runtime pretty-prints its terminal receipt. Require
        // exactly one complete JSON value, EOF and a successful child exit.
        let status = self.child.wait().ok()?;
        self.reaped = true;
        if !status.success() {
            return None;
        }
        self.responses.terminal(run, review)
    }
    pub(super) fn answer(&mut self, removed: bool) {
        if let Some(stop) = self.stop.take() {
            stop.finish(removed);
        }
    }
}
fn temporary(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.answer(false);
        if self.handed_off && !self.sent {
            // Never authorize a signal from Drop. An actual supervisor
            // failure leaves the admission and publication for recovery.
            if !self.reaped {
                let _ = self.child.try_wait();
            }
            return;
        }
        if !self.reaped {
            self.signal();
            let _ = self.reader.shutdown(std::net::Shutdown::Read);
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authored::tests::Store;
    use serde_json::json;
    #[test]
    fn ready_line_requires_exact_identity_schema_and_termination() {
        let f = Store::new();
        let receipt = &f.wire["record"]["receipt"];
        let ready: Receipt = serde_json::from_value(receipt.clone()).unwrap();
        let run = "a".repeat(32);
        let line = json!({"version":2,"kind":"native-graph-foreground-ready","run":run,
            "review":ready.review().review_id(),"receipt":receipt});
        let accept = |s: &str| decode(s.as_bytes(), &run, ready.review()).is_some();
        assert!(accept(&format!("{line}\n")));
        assert!(!accept(&line.to_string()));
        assert!(!accept(&format!("{line}\n{line}\n")));
        assert!(!accept(&format!("{line}{}\n", " ".repeat(65536))));
        for key in ["review", "run", "kind", "unknown"] {
            let mut changed = line.clone();
            changed[key] = json!("wrong");
            assert!(!accept(&format!("{changed}\n")));
        }
    }

    #[test]
    fn cancellation_can_split_the_ready_and_terminal_frames() {
        let f = Store::new();
        let mut document = f.wire["record"]["receipt"].clone();
        let ready: Receipt = serde_json::from_value(document.clone()).unwrap();
        let run = "a".repeat(32);
        let expected = ready.review();
        let line = format!(
            "{}\n",
            json!({"version":2,"kind":"native-graph-foreground-ready",
             "run":run,"review":expected.review_id(),"receipt":document})
        );
        document["phase"] = json!("removed");
        for resource in document["resources"].as_object_mut().unwrap().values_mut() {
            resource["phase"] = json!("removed");
        }
        let end = serde_json::to_string_pretty(&document).unwrap();
        let wire = format!("{line}{end}\n");
        for split in [
            0,
            1,
            line.len() / 2,
            line.len() - 1,
            line.len(),
            line.len() + 3,
            wire.len(),
        ] {
            let mut response = Responses::default();
            response.append(&wire.as_bytes()[..split]).unwrap();
            if split >= line.len() {
                response.consume_ready(&run, expected).unwrap();
            }
            response.append(&wire.as_bytes()[split..]).unwrap();
            let receipt = response.terminal(&run, expected).unwrap();
            assert!(response.ready.is_some());
            assert_eq!(serde_json::to_value(receipt).unwrap(), document);
        }
        let parse = |data: &str| {
            let mut response = Responses::default();
            response.append(data.as_bytes())?;
            response.terminal(&run, expected)
        };
        assert!(parse(&end).is_some());
        assert!(parse(&format!("{line}{wire}")).is_none());
        assert!(parse(&format!("{{}}\n{end}")).is_none());
        assert!(parse(&format!("{wire}{end}")).is_none());
        assert!(parse(&wire[1..]).is_none());
        assert!(parse(&wire.replace("native-graph-foreground-ready", "other")).is_none());
        assert!(parse(&" ".repeat(MAX_READY + MAX_TERMINAL + 1)).is_none());
    }

    #[test]
    fn a_stale_stop_does_not_signal_or_abandon_the_running_child() {
        use std::cell::Cell;
        let f = Store::new();
        let ready: Receipt = serde_json::from_value(f.wire["record"]["receipt"].clone()).unwrap();
        let run = "a".repeat(32);
        let binary = Path::new("/bin/sleep");
        let mut cmd = std::process::Command::new(binary);
        session(&mut cmd);
        let (reader, writer) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_millis(40)))
            .unwrap();
        cmd.env_clear()
            .arg("10")
            .stdin(Stdio::null())
            .stdout(Stdio::from(OwnedFd::from(writer)))
            .stderr(Stdio::null());
        let child = cmd.spawn().unwrap();
        drop(cmd);
        let mut owner = Runtime {
            child,
            reader,
            responses: Responses::default(),
            handed_off: false,
            sent: false,
            reaped: false,
            stop: None,
        };
        let signal = AtomicUsize::new(0);
        owner.stop = Some(StopOwner::capture(&mut owner.child, binary, &run, &signal).unwrap());
        owner.handed_off();
        let checks = Cell::new(0);
        signal.store(libc::SIGTERM as usize, Ordering::Relaxed);
        let result = owner.supervise(
            &signal,
            None,
            &run,
            ready.review(),
            || false,
            || {
                checks.set(checks.get() + 1);
                if checks.get() == 1 {
                    // A separate request will be authorized only after the
                    // original ownership check has refused the first one.
                    signal.store(libc::SIGTERM as usize, Ordering::Relaxed);
                    None
                } else {
                    Some(())
                }
            },
        );
        assert!(result.is_none());
        assert_eq!(checks.get(), 2);
        assert!(owner.sent && owner.reaped);
    }
}
