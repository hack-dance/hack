//! Authored exec and one-off run share the saved selection. A terminal exec
//! uses one child in the foreground group. Finite commands link the owner
//! client directly. Selection can decline before dispatch. A dispatched request cannot
//! fall through to a second engine, even on timeout, cancellation, or EOF.
mod interactive;
use super::*;
use hack_runtime_core::provider::graph::interactive_exec;
use std::sync::{Arc, atomic::AtomicUsize};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Exec,
    Run,
}

impl Kind {
    fn operation(self) -> &'static str {
        match self {
            Self::Exec => "exec",
            Self::Run => "run",
        }
    }

    fn unknown(self) -> &'static str {
        match self {
            Self::Exec => {
                "Native authored exec completion is unconfirmed; command effects may have occurred. Values omitted. No request was replayed."
            }
            Self::Run => {
                "Native authored run completion is unconfirmed; command effects may have occurred and its one-off container may remain until down. Values omitted. No request was replayed."
            }
        }
    }

    fn failure(self, error: &CandidateError) -> String {
        let cause = match (error.code, error.cause_code.as_deref()) {
            ("provider_busy", None) => "provider_busy",
            ("native_graph_foreground", Some(cause)) if cause != "provider_busy" => cause,
            _ => return self.unknown().into(),
        };
        self.before_start(cause, interactive_exec::lease_refusal_holder(error))
            .unwrap_or_else(|| self.unknown().into())
    }

    /// Only a confirmed pre-effect refusal can promise that nothing ran.
    fn before_start(self, cause: &str, holder: Option<&str>) -> Option<String> {
        let op = self.operation();
        Some(match (self, cause) {
            (_, "graph_authored_command_not_started") => format!(
                "hack {op} did not start: the project's owner stopped or changed before the command was sent or started ({cause}); nothing ran.\nCheck hack ps, then retry hack {op} once the project is up."
            ),
            (Self::Run, "graph_authored_run_mounts_unsupported") => format!(
                "hack run cannot start a one-off for this service: it mounts persistent storage, or the project has a live source ({cause}); nothing ran.\nRun the command in the service's own container instead: hack exec <service> -- <command>."
            ),
            (Self::Exec, "graph_authored_exec_environment_unsupported") => format!(
                "hack exec did not start: the project's owner could not take this service's env values; it was started by an earlier hack, or it stopped or changed ({cause}); nothing ran.\nRun hack down, then hack up, then retry hack exec."
            ),
            (Self::Exec, "graph_service_exec_launcher") => format!(
                "hack exec did not start: the service's container does not mount this hack's env launcher ({cause}); nothing ran.\nRun hack down, then hack up, to restart the service with it."
            ),
            (Self::Exec, "graph_service_exec_environment_changed") => ENV_CHANGED.into(),
            (Self::Run, "graph_authored_run_environment_unsupported") => format!(
                "hack run did not start: the service's env values cannot be passed to a one-off; the project or its owner was started by an earlier hack, or the service also mounts env files ({cause}); nothing ran.\nRun hack down, then hack up, then retry hack run. For a service with env files, run the command in its own container: hack exec <service> -- <command>."
            ),
            (Self::Run, "graph_service_exec_environment_changed") => format!(
                "hack run did not start: the service has env values that this run did not start with, for example after hack env set ({cause}); nothing ran.\nRun hack down, then hack up, to start with them."
            ),
            (_, "provider_busy")
            | (Self::Run, "graph_authored_run_lease_busy")
            | (Self::Exec, "graph_authored_exec_lease_busy") => {
                let holder = holder
                    .filter(|v| {
                        matches!(
                            *v,
                            "project-stop"
                                | "start"
                                | "cleanup"
                                | "recovery"
                                | "inspection"
                                | "retained-startup-check"
                                | "image-acquisition"
                                | "project-share-update"
                                | "native-operation"
                        )
                    })
                    .map(|s| s.replace('-', " "));
                let name = holder.as_deref().unwrap_or("unavailable");
                let next = holder
                    .as_deref()
                    .map_or_else(|| "the holder".to_string(), |s| format!("that {s}"));
                format!(
                    "hack {op} could not acquire the native runtime lock (provider_busy); nothing ran.\nHolder: {name}.\nRetry hack {op} once {next} finishes."
                )
            }
            _ => return None,
        })
    }
}

const ENV_CHANGED: &str = "Native exec refused (graph_service_exec_environment_changed): the service has env values that this run did not start with, for example after hack env set. Run hack down, then hack up, to start with them. No command was started.";

fn progress(token: &str) -> String {
    let holder = match token {
        "cleanup" => "a cleanup",
        "project-stop" => "a project stop",
        "recovery" => "a recovery",
        "start" => "another start",
        "inspection" => "an inspection",
        "retained-startup-check" => "another start's retained startup check",
        "image-acquisition" => "an image acquisition",
        "project-share-update" => "a project share update",
        _ => "another native runtime operation",
    };
    format!(
        "Waiting for the native runtime lock, held by {holder}. This command continues once it is released (up to 35 s)."
    )
}

/// The authored command controller treats a requested termination as
/// cancellation. This convention is specific to exec and one-off run.
fn cancellation(signal: &AtomicUsize) -> Option<ExitCode> {
    match signal.load(Ordering::Relaxed) as i32 {
        0 => None,
        libc::SIGINT | libc::SIGTERM => Some(ExitCode::from(130)),
        n => Some(ExitCode::from((128 + n) as u8)),
    }
}

struct Completion {
    exit_code: u8,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    truncated: bool,
    stdout_dropped: u64,
    stderr_dropped: u64,
}

impl Completion {
    fn notice(&self, kind: Kind) -> String {
        let mut dropped = vec![];
        if self.stdout_dropped != 0 {
            dropped.push(format!("{} bytes of stdout", self.stdout_dropped));
        }
        if self.stderr_dropped != 0 {
            dropped.push(format!("{} bytes of stderr", self.stderr_dropped));
        }
        let suffix = if dropped.is_empty() {
            "at most the first 1 MiB of each stream was written and the rest was dropped".to_owned()
        } else {
            format!(
                "only the first 1 MiB of each stream was written and {} were dropped",
                dropped.join(" and ")
            )
        };
        format!(
            "hack {} output is incomplete: {suffix}.\n",
            kind.operation()
        )
    }

    fn deliver(
        &self,
        kind: Kind,
        signal: &AtomicUsize,
        mut out: impl Write,
        mut err: impl Write,
    ) -> io::Result<ExitCode> {
        let interrupted = || signal.load(Ordering::Relaxed) != 0;
        if !interrupted() && !self.stdout.is_empty() {
            out.write_all(&self.stdout)?;
            out.flush()?;
        }
        if !interrupted() && !self.stderr.is_empty() {
            err.write_all(&self.stderr)?;
        }
        if !interrupted() && self.truncated {
            err.write_all(self.notice(kind).as_bytes())?;
        }
        err.flush()?;
        Ok(cancellation(signal).unwrap_or_else(|| ExitCode::from(self.exit_code)))
    }
}

#[derive(Debug)]
pub(super) struct ServiceCommand {
    kind: Kind,
    service: String,
    argv: Vec<String>,
    workdir: Option<String>,
    interactive: bool,
}

impl ServiceCommand {
    pub(super) fn parse(cmd: &Invocation, terminal: bool) -> Option<Self> {
        let kind = match cmd.path.as_str() {
            "exec" => Kind::Exec,
            "run" => Kind::Run,
            _ => return None,
        };
        if !cmd.only(&[
            "path",
            "project",
            "branch",
            "no-interactive",
            "workdir",
            "@service",
            "@cmd",
        ]) {
            return None;
        }
        let crate::native::Arguments {
            service,
            argv,
            workdir,
        } = crate::native::Arguments::parse(cmd)?;
        Some(Self {
            kind,
            service: service.to_owned(),
            argv: argv.into_iter().map(str::to_owned).collect(),
            workdir: workdir.map(str::to_owned),
            interactive: kind == Kind::Exec && terminal && !cmd.flag("no-interactive"),
        })
    }

    pub(super) fn unavailable(&self) -> io::Result<ExitCode> {
        output::failure(false, "E_LIFECYCLE_FAILED", self.kind.unknown())
    }

    /// Only the held saved selection can prove that no Ready generation
    /// exists. This path never resolves service values or sends a request.
    pub(super) fn unstarted(&self, pending: bool) -> io::Result<ExitCode> {
        let verb = match self.kind {
            Kind::Exec => "executed",
            Kind::Run => "run",
        };
        let message = if pending {
            format!(
                "Native project startup is pending and has not reached Ready; nothing was {verb}. Check `hack ps` before retrying."
            )
        } else {
            format!(
                "Native project has not been started; nothing was {verb}. Start it with `hack up`, then run this command again."
            )
        };
        output::failure(false, "E_LIFECYCLE_FAILED", &message)
    }

    pub(super) fn start(
        self,
        mut session: Session,
        branch: Option<&str>,
    ) -> Option<io::Result<ExitCode>> {
        let signals = QuitSignals::listen().ok()?;
        let attempt = self.prepare(&mut session, branch, &signals);
        if let Some(code) = cancellation(&signals.status) {
            return Some(Ok(code));
        }
        let inputs = match attempt? {
            environment::Admission::Ready(inputs) => inputs,
            environment::Admission::External(message) => {
                return Some(output::failure(false, "E_ENV_SOURCE_UNAVAILABLE", &message));
            }
            environment::Admission::Unrecorded => {
                let stable = environment::Inputs::still_unrecorded(&session, &signals.status);
                if let Some(code) = cancellation(&signals.status) {
                    return Some(Ok(code));
                }
                stable?;
                return Some(output::failure(
                    false,
                    "E_LIFECYCLE_FAILED",
                    &format!(
                        "hack {} cannot resolve the service's env values: the env selection this run started with is not recorded; nothing ran.\nIf the project has just started, retry in a moment. Otherwise run hack restart, then retry.",
                        self.kind.operation()
                    ),
                ));
            }
        };
        let session = Arc::new(session);
        if self.interactive {
            let result = interactive::start(&self, &session, inputs, branch, &signals);
            return result.or_else(|| cancellation(&signals.status).map(Ok));
        }
        Some(self.run(session, inputs, branch, signals))
    }

    fn prepare(
        &self,
        session: &mut Session,
        branch: Option<&str>,
        signals: &QuitSignals,
    ) -> Option<environment::Admission> {
        let admission =
            environment::Inputs::acquire(session, branch, &self.service, &signals.status)?;
        let environment::Admission::Ready(inputs) = &admission else {
            return Some(admission);
        };
        session
            .saved
            .receipt
            .as_ref()?
            .resources()
            .get(&format!("container:{}", self.service))?;
        inputs.check(&session.project, &signals.status)?;
        session.check()?;
        Some(admission)
    }

    fn run(
        self,
        session: Arc<Session>,
        inputs: environment::Inputs,
        branch: Option<&str>,
        signals: QuitSignals,
    ) -> io::Result<ExitCode> {
        let requester = Arc::clone(&session);
        let service = self.service.clone();
        let signal = signals.status.clone();
        let kind = self.kind;
        let fail = |message: &str| output::failure(false, "E_LIFECYCLE_FAILED", message);
        let deadline = Instant::now() + Duration::from_secs(85);
        let (send, receive) = mpsc::sync_channel(1);
        let _ = interactive_exec::report_lease_waits_to(Box::new(|line| {
            if let Some(token) = line.strip_prefix("hack.lease-wait:begin ") {
                output::diagnostic(&progress(token));
            }
        }));
        // The owner runs independently. On timeout or interruption the
        // frontend exits; no late worker can emit child output or retry.
        thread::Builder::new()
            .name("native-command".into())
            .spawn(move || {
                let session = requester;
                let fresh = || {
                    inputs.check(&session.project, &signal).is_some()
                        && session.check().is_some()
                        && signal.load(Ordering::Relaxed) == 0
                        && Instant::now() < deadline
                };
                let outcome = self.invoke(&session, &inputs, &fresh);
                // A command may legitimately edit its own env. Only the
                // original owner and confirmed receipt qualify completion.
                let _ = send.send(session.completed().map(|()| outcome));
            })?;
        loop {
            if let Some(code) = cancellation(&signals.status) {
                return Ok(code);
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return fail(kind.unknown());
            };
            let result = receive.recv_timeout(remaining.min(Duration::from_millis(40)));
            if let Some(code) = cancellation(&signals.status) {
                return Ok(code);
            }
            match result {
                Ok(Some(Ok(result))) => {
                    if kind == Kind::Exec
                        && let Some(warning) =
                            environment::warning(&session, branch, &service, &signals)
                    {
                        output::diagnostic(&warning);
                    }
                    return result.deliver(
                        kind,
                        &signals.status,
                        io::stdout().lock(),
                        io::stderr().lock(),
                    );
                }
                Ok(Some(Err(error))) => return fail(&kind.failure(&error)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => return fail(kind.unknown()),
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn invoke(
        &self,
        session: &Session,
        inputs: &environment::Inputs,
        fresh: &dyn Fn() -> bool,
    ) -> Result<Completion, CandidateError> {
        use hack_runtime_core::provider::graph::native::foreground::client;
        let saved = session
            .saved
            .receipt
            .as_ref()
            .ok_or_else(|| CandidateError::new("missing_selection", self.kind.unknown()))?;
        let result = client::execute(
            &session.candidate,
            client::Command {
                saved,
                kind: match self.kind {
                    Kind::Exec => client::Kind::Exec,
                    Kind::Run => client::Kind::OneOff,
                },
                service: &self.service,
                argv: &self.argv,
                workdir: self.workdir.as_deref(),
                environment: inputs.private.as_ref(),
                fresh,
            },
        )?;
        Ok(Completion {
            exit_code: result.exit_code,
            stdout: result.stdout,
            stderr: result.stderr,
            truncated: result.truncated,
            stdout_dropped: result.stdout_dropped,
            stderr_dropped: result.stderr_dropped,
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn invoke(
        &self,
        _: &Session,
        _: &environment::Inputs,
        _: &dyn Fn() -> bool,
    ) -> Result<Completion, CandidateError> {
        let _ = (&self.argv, &self.workdir);
        Err(CandidateError::new(
            "unsupported_platform",
            "Native graph control requires macOS.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::CLI;

    fn parse(args: &[&str]) -> Option<ServiceCommand> {
        let cmd = CLI.parse(&args.iter().map(Into::into).collect::<Vec<_>>())?;
        ServiceCommand::parse(&cmd, false)
    }

    #[test]
    fn only_exec_with_terminal_input_and_output_can_attach() {
        for (args, terminal, attaches) in [
            (&["exec", "web", "sh"][..], true, true),
            (&["exec", "web", "sh"], false, false),
            (&["run", "web", "sh"], true, false),
            (&["--no-interactive", "exec", "web", "sh"], true, false),
            (&["exec", "web", "--", "sh", "--no-interactive"], true, true),
        ] {
            let cmd = CLI
                .parse(&args.iter().map(Into::into).collect::<Vec<_>>())
                .unwrap();
            assert_eq!(
                ServiceCommand::parse(&cmd, terminal).unwrap().interactive,
                attaches
            );
        }
    }

    #[test]
    fn literal_child_arguments_and_transport_bounds() {
        for op in ["exec", "run"] {
            let finite = parse(&[
                op,
                "--workdir",
                "/work",
                "web",
                "--",
                "--",
                "",
                "--profile",
                "--json",
                "-v",
            ])
            .unwrap();
            assert_eq!(finite.workdir.as_deref(), Some("/work"));
            assert_eq!(finite.argv, ["--", "", "--profile", "--json", "-v"]);
            assert_eq!(finite.kind.operation(), op);
            assert_eq!(finite.service, "web");
            for refused in [
                &[op, "web", "--", ""][..],
                &[op, "web", "--env", "prod", "id"],
                &[op, "--profile", "tests", "web", "id"],
                &[op, "--workdir", "relative", "web", "id"],
                &[op, "web/other", "id"],
                &[op, "web", "--json", "id"],
                &[op, "web", "id", &"é".repeat(8193)],
                &[
                    op,
                    "web",
                    &"x".repeat(16384),
                    &"x".repeat(16384),
                    &"x".repeat(16384),
                    &"x".repeat(16384),
                    "x",
                ],
            ] {
                assert!(parse(refused).is_none(), "{op}");
            }
            let mut many = vec![op, "web"];
            many.extend(std::iter::repeat_n("a", 256));
            assert_eq!(parse(&many).unwrap().argv.len(), 256);
            many.push("extra");
            assert!(parse(&many).is_none());
        }
    }

    #[test]
    fn raw_bytes_and_exit_status_survive_boundary_and_truncation() {
        let signal = AtomicUsize::new(0);
        let mut completion = Completion {
            exit_code: 37,
            stdout: vec![0, 255, 0x1b],
            stderr: vec![0xfe, 0],
            truncated: true,
            stdout_dropped: 9,
            stderr_dropped: 17,
        };
        let mut out = b"prior".to_vec();
        let mut err = Vec::new();
        assert_eq!(
            completion
                .deliver(Kind::Run, &signal, &mut out, &mut err)
                .unwrap(),
            ExitCode::from(37)
        );
        assert_eq!(out, b"prior\0\xff\x1b");
        assert_eq!(err, b"\xfe\0hack run output is incomplete: only the first 1 MiB of each stream was written and 9 bytes of stdout and 17 bytes of stderr were dropped.\n");
        completion.stdout_dropped = 0;
        completion.stderr_dropped = 0;
        assert!(completion.notice(Kind::Exec).contains("at most"));
        err.clear();
        for (sig, code) in [
            (libc::SIGINT, 130),
            (libc::SIGTERM, 130),
            (libc::SIGHUP, 129),
            (libc::SIGQUIT, 131),
        ] {
            signal.store(sig as usize, Ordering::Relaxed);
            assert_eq!(
                completion
                    .deliver(Kind::Exec, &signal, &mut out, &mut err)
                    .unwrap(),
                ExitCode::from(code)
            );
        }
        assert_eq!(out, b"prior\0\xff\x1b");
        assert!(err.is_empty());
    }

    #[test]
    fn only_closed_pre_effect_evidence_says_nothing_ran() {
        let mut error = CandidateError::new("native_graph_foreground", "private marker");
        for cause in [
            None,
            Some("provider_busy"),
            Some("graph_authored_run_lease_busy"),
            Some("private marker"),
        ] {
            error.cause_code = cause.map(Into::into);
            assert_eq!(Kind::Exec.failure(&error), Kind::Exec.unknown());
        }
        error.cause_code = Some("graph_authored_command_not_started".into());
        let message = Kind::Exec.failure(&error);
        assert!(message.contains("nothing ran"));
        assert!(!message.contains("private marker"));
        assert!(progress("project-stop").contains("held by a project stop"));
        assert!(!progress("private marker").contains("private marker"));
    }
}
