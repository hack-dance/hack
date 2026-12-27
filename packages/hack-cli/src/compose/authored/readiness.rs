//! Only the post-start poll can discard a stalled observation and reacquire both
//! inventories. Keep the allowance across polls, even when a scan was unready.
use super::{Error, Result};
use crate::output::stream::Writer;
use hack_runtime_core::Hex;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io,
    os::fd::AsFd,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Wait {
    retries: Vec<Timeout>,
}

#[derive(Clone, Copy)]
pub(super) struct Read {
    attempt: u8,
    deadline: Instant,
    reserve_inspect: bool,
}

#[derive(Serialize)]
pub(super) struct Timeout {
    read: String,
    attempt: u8,
    duration_ms: u128,
    remaining_ms: u128,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    targets: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_count: Option<usize>,
}

// A diagnostic is optional. Never hold the mutation lock or spend a
// readiness retry waiting for a consumer that stopped reading stderr.
pub(super) fn diagnostic(dst: impl AsFd, signal: &AtomicUsize, bytes: Vec<u8>) {
    if let Ok(writer) = Writer::open(dst, signal) {
        let end = Instant::now() + Duration::from_millis(100);
        let _ = writer.write_until(bytes, Some(end));
    }
}

impl Wait {
    pub(super) fn report(&self, signal: &AtomicUsize) {
        if !self.retries.is_empty() {
            let mut lines = String::new();
            for timeout in &self.retries {
                lines.push_str(&format!(
                    "Native Compose readiness retry: {}\n",
                    json!(timeout)
                ));
            }
            diagnostic(io::stderr(), signal, lines.into_bytes());
        }
    }

    pub(super) fn acquire<T>(
        &mut self,
        deadline: Instant,
        mut inspect: impl FnMut(Read) -> Result<T>,
    ) -> Result<T> {
        // The last reserve is local to one acquisition. A successful poll breaks
        // the chain, including one that only observed a restarting container.
        let mut reserve_inspect = false;
        loop {
            if Instant::now() >= deadline {
                return Err(Error::ReadTimeout(None));
            }
            let attempt = self.retries.len() as u8;
            let timeout = match inspect(Read {
                attempt,
                deadline,
                reserve_inspect,
            }) {
                Err(Error::ReadTimeout(Some(timeout))) => timeout,
                // A scan can exhaust its deadline between two reads. It
                // still needs recovery but has no stalled child to identify.
                Err(Error::ProbeTimeout) => return Err(Error::ReadTimeout(None)),
                result => return result,
            };
            let stalled_inspect = timeout.read == "container inspect";
            if Instant::now() >= deadline || !(attempt == 0 || (reserve_inspect && stalled_inspect))
            {
                return Err(Error::ReadTimeout(Some(timeout)));
            }
            reserve_inspect = attempt == 0 && stalled_inspect;
            self.retries.push(*timeout);
        }
    }
}

impl Read {
    pub(super) fn limit(self, args: &[&str], remaining: Duration) -> Duration {
        if self.attempt == 0 {
            (remaining - remaining / 2).min(Duration::from_secs(15))
        } else if self.reserve_inspect && args.starts_with(&["container", "inspect"]) {
            remaining - (remaining / 3).min(Duration::from_secs(2))
        } else {
            remaining
        }
    }

    // Only expose the action and short IDs or fingerprints. Volume
    // names can contain project data, even if they resemble full Docker IDs.
    pub(super) fn timeout(self, args: &[&str], started: Instant) -> Error {
        let [
            kind @ ("container" | "network" | "volume"),
            action @ ("ls" | "inspect"),
            ..,
        ] = args
        else {
            return Error::ProbeTimeout;
        };
        let ids = if *action == "inspect" {
            args.get(4..).unwrap_or_default()
        } else {
            &[]
        };
        let targets = ids
            .iter()
            .take(8)
            .map(|id| {
                if *kind != "volume" && super::inventory::digest(id) {
                    id[..12].to_owned()
                } else {
                    format!("{:x}", Hex(Sha256::digest(id.as_bytes())))[..12].to_owned()
                }
            })
            .collect();
        let now = Instant::now();
        Error::ReadTimeout(Some(Box::new(Timeout {
            read: format!("{kind} {action}"),
            attempt: self.attempt,
            duration_ms: now.duration_since(started).as_millis(),
            remaining_ms: self.deadline.saturating_duration_since(now).as_millis(),
            targets,
            target_count: (!ids.is_empty()).then_some(ids.len()),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &[&str] = &["container", "ls", "--all", "--format", "omitted"];
    const INSPECT: &[&str] = &["container", "inspect", "--format", "omitted", "name"];

    fn end() -> Instant {
        Instant::now() + Duration::from_secs(45)
    }

    #[test]
    fn only_consecutive_container_inspect_stalls_get_the_final_scan() {
        let mut wait = Wait::default();
        let mut calls = 0;
        let deadline = end();
        let result = wait.acquire(deadline, |read| {
            assert_eq!(read.deadline, deadline);
            assert_eq!(read.attempt, calls);
            let secs = Duration::from_secs;
            let (list, inspect) = [(15, 15), (32, 30), (32, 32)][calls as usize];
            assert_eq!(read.limit(LIST, secs(32)), secs(list));
            assert_eq!(read.limit(INSPECT, secs(32)), secs(inspect));
            let short = [3, 4, 6][calls as usize];
            assert_eq!(read.limit(INSPECT, secs(6)), secs(short));
            calls += 1;
            Err::<(), _>(read.timeout(INSPECT, Instant::now()))
        });
        assert!(matches!(result, Err(Error::ReadTimeout(Some(t))) if t.attempt == 2));
        assert_eq!(calls, 3);
    }

    #[test]
    fn no_reserve_after_a_different_stall_or_an_unready_poll() {
        for (first, second) in [(LIST, INSPECT), (INSPECT, LIST)] {
            let mut calls = 0;
            let result = Wait::default().acquire(end(), |read| {
                calls += 1;
                let args = if calls == 1 { first } else { second };
                Err::<(), _>(read.timeout(args, Instant::now()))
            });
            assert!(matches!(result, Err(Error::ReadTimeout(Some(t))) if t.attempt == 1));
            assert_eq!(calls, 2);
        }
        let mut wait = Wait::default();
        let deadline = end();
        let first = wait.acquire(deadline, |read| match read.attempt {
            0 => Err(read.timeout(INSPECT, Instant::now())),
            1 => Ok(false),
            _ => panic!("replayed acquisition"),
        });
        assert!(matches!(first, Ok(false)));
        let later = wait.acquire(deadline, |read| {
            assert!(!read.reserve_inspect);
            Err::<(), _>(read.timeout(INSPECT, Instant::now()))
        });
        assert!(matches!(later, Err(Error::ReadTimeout(Some(t))) if t.attempt == 1));
    }

    #[test]
    fn identity_failures_and_expired_deadlines_never_retry() {
        let mut wait = Wait::default();
        for fault in [
            Error::Ownership,
            Error::Budget,
            Error::State,
            Error::Probe,
            Error::Changed,
            Error::Unverified,
            Error::ProbeTimeout,
        ] {
            let mut error = Some(fault);
            let result = wait.acquire(end(), |_| Err::<(), _>(error.take().unwrap()));
            assert!(result.is_err());
        }
        let expired = wait.acquire::<()>(Instant::now(), |_| panic!("expired read"));
        assert!(matches!(expired, Err(Error::ReadTimeout(None))));
        let between = wait.acquire(end(), |_| Err::<(), _>(Error::ProbeTimeout));
        assert!(matches!(between, Err(Error::ReadTimeout(None))));
        assert!(wait.retries.is_empty());
    }

    #[test]
    fn stalled_diagnostic_cannot_block_or_replace_the_result() {
        // Keep the read side alive without draining. If write_until is lost,
        // drop it after the assertion so a regression cannot hang the suite.
        let (reader, writer) = io::pipe().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            diagnostic(writer, &AtomicUsize::new(0), vec![b'x'; 4 * 1024 * 1024]);
            let _ = tx.send(());
        });
        let sent = rx.recv_timeout(Duration::from_secs(3));
        drop(reader);
        handle.join().unwrap();
        assert!(sent.is_ok());
        let (mut reader, writer) = io::pipe().unwrap();
        diagnostic(
            writer,
            &AtomicUsize::new(libc::SIGTERM as usize),
            vec![b'x'],
        );
        assert_eq!(io::Read::read(&mut reader, &mut [0]).unwrap(), 0);
    }

    #[test]
    fn timeout_details_only_identify_the_bounded_public_targets() {
        let read = Read {
            deadline: end(),
            attempt: 0,
            reserve_inspect: false,
        };
        let facts = |args: &[&str]| {
            let Error::ReadTimeout(Some(timeout)) = read.timeout(args, Instant::now()) else {
                panic!()
            };
            json!(timeout)
        };
        assert!(facts(LIST).get("targets").is_none());
        assert!(facts(LIST).get("target_count").is_none());
        let id = "e".repeat(64);
        let mut args = vec!["container", "inspect", "--format", "hidden"];
        args.extend([id.as_str(); 10]);
        let containers = facts(&args);
        assert_eq!(containers["targets"].as_array().unwrap().len(), 8);
        assert_eq!(containers["targets"][0], "eeeeeeeeeeee");
        assert_eq!(containers["target_count"], 10);
        args[0] = "volume";
        args[5] = "abc";
        let volumes = facts(&args);
        assert_eq!(volumes["targets"][1], "ba7816bf8f01");
        assert!(!volumes.to_string().contains("eeeeeeeeeeee"));
        assert!(!volumes.to_string().contains("hidden"));
    }
}
