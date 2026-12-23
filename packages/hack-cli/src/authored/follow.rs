//! A follower owns no lifecycle lease. The original receipt pins every read
//! to one container. Only a fresh Ready receipt for the same checkout,
//! namespace and service may replace that selection after a confirmed stop.
pub(super) mod lines;
mod output;
use super::{CandidateError, ExitCode, Invocation, QuitSignals, Selection, Session};
use hack_runtime_core::provider::graph::{self, LogFollowOptions, LogFragment};
use lines::Lines;
use output::Output;
use std::{
    io,
    sync::{Arc, atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};
use time::OffsetDateTime;

#[derive(Debug)]
pub(super) struct Follow {
    service: String,
    branch: Option<String>,
    tail: u16,
    since: Option<u64>,
    since_text: Option<String>,
    timestamps: bool,
    json: bool,
}

fn since(raw: &str, now: u64) -> Option<u64> {
    let bound = crate::log_pipe::clock::Bound::parse(raw, i128::from(now) * 1000)?;
    bound.millis.div_euclid(1000).try_into().ok()
}

impl Follow {
    pub(super) fn parse(cmd: &Invocation, terminal: bool) -> Option<Self> {
        if cmd.path != "logs"
            || !cmd.only(&[
                "@service",
                "branch",
                "path",
                "project",
                "json",
                "follow",
                "timestamps",
                "tail",
                "since",
                "no-interactive",
            ])
            || !(cmd.flag("follow") || (terminal && !cmd.flag("no-interactive")))
        {
            return None;
        }
        let service = cmd.value("@service")?;
        if !crate::native::service_name(service) {
            return None;
        }
        let tail = cmd.native_tail(true)?;
        let since_text = cmd.value("since").map(str::to_string);
        let since = match &since_text {
            Some(text) => Some(since(
                text,
                OffsetDateTime::now_utc().unix_timestamp().try_into().ok()?,
            )?),
            None => None,
        };
        Some(Self {
            service: service.to_owned(),
            branch: cmd.value("branch").map(str::to_owned),
            tail,
            since,
            since_text,
            timestamps: cmd.flag("timestamps"),
            json: cmd.flag("json"),
        })
    }

    pub(super) fn unstarted(self, signals: &QuitSignals) -> io::Result<ExitCode> {
        let output = Output::new(self, signals.status.clone())?;
        output.start()?;
        output.failure(&CandidateError::new(
            "native_log_failed",
            "No running container was selected.",
        ))
    }

    pub(super) fn start(self, session: Session) -> Option<io::Result<ExitCode>> {
        let identity = Identity::select(&session, &self)?;
        session.check()?;
        Some(self.run(session, identity))
    }

    fn run(self, session: Session, identity: Identity) -> io::Result<ExitCode> {
        let signals = QuitSignals::listen()?;
        let output = Arc::new(Output::new(self, signals.status.clone())?);
        let (send, receive) = mpsc::sync_channel(1);
        let worker = Arc::clone(&output);
        // This is the final handler in a dedicated CLI process. A read-only
        // observer cannot hold up process exit behind Engine I/O or a pager.
        thread::Builder::new()
            .name("native-follow".into())
            .spawn(move || {
                let _ = send.send(read(session, identity, &worker));
            })?;
        loop {
            let signal = signals.status.load(Ordering::Relaxed);
            if signal != 0 {
                return Ok(output.interrupt(signal));
            }
            if output.closed() {
                return Ok(ExitCode::SUCCESS);
            }
            match receive.recv_timeout(Duration::from_millis(50)) {
                Ok(code) => {
                    let signal = signals.status.load(Ordering::Relaxed);
                    return if signal == 0 {
                        code
                    } else {
                        Ok(output.interrupt(signal))
                    };
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(ExitCode::FAILURE),
            }
        }
    }
}

struct Identity {
    namespace: String,
    container: String,
}
impl Identity {
    fn select(session: &Session, opts: &Follow) -> Option<Self> {
        Self::from_store(session, &session.saved, opts)
    }

    fn from_store(session: &Session, saved: &Selection, opts: &Follow) -> Option<Self> {
        let receipt = saved.receipt.as_ref()?;
        let namespace = session
            .candidate
            .plan_with_branch(&session.project.root, opts.branch.as_deref())
            .ok()?
            .namespace;
        let container = receipt
            .resources()
            .get(&format!("container:{}", opts.service))?
            .id
            .clone()?;
        if Some(receipt.ready_run(&namespace).ok()?) != saved.run.as_deref()
            || container.len() != 64
            || !container
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return None;
        }
        Some(Self {
            namespace,
            container,
        })
    }

    fn replaces(&self, prior: &Self) -> bool {
        self.namespace == prior.namespace && self.container != prior.container
    }

    fn options<'a>(
        &'a self,
        session: &'a Session,
        opts: &'a Follow,
        renewed: bool,
    ) -> Option<LogFollowOptions<'a>> {
        let receipt = session.saved.receipt.as_ref()?;
        let request = LogFollowOptions {
            run: session.saved.run.as_deref()?,
            service: &opts.service,
            owner: receipt.owner(),
            plan: receipt.review().review_id(),
            namespace: &self.namespace,
            tail: if renewed { 1000 } else { opts.tail },
            since: if renewed { None } else { opts.since },
            timestamps: opts.timestamps,
            from_start: renewed,
            native: true,
            selection_only: false,
            no_follow: false,
            expected_container: Some(&self.container),
        };
        request.validate().ok()?;
        session.check()?;
        Some(request)
    }
}

fn fresh(session: &Session, opts: &Follow, previous: &Identity) -> Option<(Selection, Identity)> {
    session.saved.log_roots_unchanged()?;
    session.binary.check(&session.candidate.executable)?;
    let next = Selection::read(
        &session.project,
        &session.candidate.checkout,
        opts.branch.as_deref(),
        &session.candidate,
    )?;
    let identity = Identity::from_store(session, &next, opts)?;
    session.saved.log_roots_unchanged()?;
    next.check()?;
    (session.project.unchanged() && identity.replaces(previous)).then_some((next, identity))
}

fn resume(
    session: &Session,
    opts: &Follow,
    previous: &Identity,
) -> Result<Option<(Selection, Identity)>, CandidateError> {
    let deadline = Instant::now() + Duration::from_secs(30);
    if let Some(replacement) = fresh(session, opts, previous) {
        return Ok(Some(replacement));
    }
    let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
    if !crate::saved::log_restart_pending(
        &session.candidate.checkout,
        &session.project.root,
        opts.branch.as_deref(),
        now as i64,
    ) {
        return Ok(None);
    }
    while Instant::now() < deadline {
        thread::sleep(
            Duration::from_secs(1).min(deadline.saturating_duration_since(Instant::now())),
        );
        if let Some(replacement) = fresh(session, opts, previous) {
            return Ok(Some(replacement));
        }
    }
    Err(CandidateError::new(
        "native_log_restart_unavailable",
        "The new log selection is unavailable.",
    ))
}

fn read(mut session: Session, mut identity: Identity, output: &Output) -> io::Result<ExitCode> {
    output.start()?;
    let mut renewed = false;
    loop {
        let mut attached = false;
        let mut streams = [Lines::default(), Lines::default()];
        let Some(options) = identity.options(&session, &output.opts, renewed) else {
            return output.failure(&CandidateError::new(
                "native_log_selection_changed",
                "The selected container changed.",
            ));
        };
        let mut write_error = None;
        let result = graph::follow_native_logs(&session.candidate, &options, |frame| {
            let written = match frame {
                LogFragment::Attached => {
                    attached = true;
                    if renewed { output.restarted() } else { Ok(()) }
                }
                LogFragment::Chunk {
                    stderr,
                    timestamp,
                    bytes,
                } => {
                    let stream = if stderr { "stderr" } else { "stdout" };
                    streams[usize::from(stderr)]
                        .append(bytes, timestamp, |line| output.line(stream, line))
                }
            };
            written.inspect_err(|err| write_error = Some(err.kind()))
        });
        if let Some(error) = write_error {
            return Err(error.into());
        }
        for (lines, stream) in streams.iter_mut().zip(["stdout", "stderr"]) {
            if let Some(line) = lines.finish() {
                output.line(stream, line)?;
            }
        }
        if let Err(error) = result {
            return output.failure(&error);
        }
        if !attached {
            return output.failure(&CandidateError::new(
                "native_log_selection_changed",
                "No container was attached.",
            ));
        }
        match resume(&session, &output.opts, &identity) {
            Ok(Some((saved, next))) => {
                session.saved = saved;
                identity = next;
                renewed = true;
            }
            Ok(None) => return output.stopped(),
            Err(e) => return output.failure(&e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::CLI;
    #[test]
    fn follow_is_selected_only_for_supported_single_service_streams() {
        let run = |args: &[&str], tty| {
            let cmd = CLI
                .parse(&args.iter().map(Into::into).collect::<Vec<_>>())
                .unwrap();
            Follow::parse(&cmd, tty)
        };
        let valid = run(
            &[
                "--no-interactive",
                "logs",
                "--follow",
                "--json",
                "--tail",
                "0",
                "web",
            ],
            false,
        )
        .unwrap();
        assert!(valid.json);
        assert_eq!(valid.tail, 0);
        assert_eq!(valid.service, "web");
        assert!(run(&["logs", "web"], true).is_some());
        assert_eq!(
            run(&["logs", "--tail", "0x10", "web"], true).unwrap().tail,
            16
        );
        for args in [
            &["logs", "--no-follow", "web"][..],
            &["logs", "--follow"],
            &["logs", "--since", "bad", "web"],
            &["logs", "--tail", "1001", "web"],
            &["logs", "--tail", "1.5", "web"],
            &["logs", "--follow", "--no-follow", "web"],
            &["logs", "--no-interactive", "web"],
        ] {
            assert!(run(args, true).is_none(), "{args:?}");
        }
    }
    #[test]
    fn a_restart_may_not_switch_projects_or_reattach_to_the_original_container() {
        let selection = |ns: &str, id: &str| Identity {
            namespace: ns.into(),
            container: id.into(),
        };
        let first = selection("same", "a");
        assert!(!first.replaces(&first));
        assert!(!selection("other", "b").replaces(&first));
        assert!(selection("same", "b").replaces(&first));
    }
    #[test]
    fn since_understands_absolute_and_relative_times_without_overflow() {
        assert_eq!(since("3 m", 200), Some(20));
        assert_eq!(since("1w", 604800), Some(0));
        assert_eq!(since("2025-03-05T00:00:00.123Z", 0), Some(1741132800));
        assert_eq!(since("1969-12-31T23:59:59Z", 0), None);
        assert_eq!(since("18446744073709551615w", 0), None);
        assert_eq!(since("0s", 100), None);
    }
}
