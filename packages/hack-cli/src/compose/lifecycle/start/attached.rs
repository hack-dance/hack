//! Release admission after the only attached dispatch. A long-lived Compose
//! client must not own the lock needed by stop or restart.
use super::*;
use crate::compose::log_snapshot::{Groups, Lines};
use std::{os::unix::process::ExitStatusExt, sync::atomic::Ordering};

pub(in crate::compose::lifecycle) struct Attached {
    task: Task,
    launch: Launch,
    forced: bool,
    signal_group: bool,
}

struct Launch {
    revision: mutation::Revision,
    receipts: Option<receipts::Capture>,
    engine: launch::Evidence,
    start: Start,
}

enum Outcome<'a> {
    Success,
    Failure,
    Interrupted { force: &'a AtomicUsize },
}

// Docker CLI 29 relays a non-TTY interrupt by closing its plugin socket.
// Linux uses an abstract address. Darwin silently skips the relay if the
// pathname cannot fit in sun_path. Leave TMPDIR intact for interpolation.
fn needs_group_signal(command: &Command) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let tmp = command
        .get_envs()
        .find(|(key, _)| *key == "TMPDIR")
        .map(|(_, value)| value.map(ToOwned::to_owned))
        .unwrap_or_else(|| std::env::var_os("TMPDIR"));
    tmp.is_some_and(|dir| plugin_socket_too_long(std::path::Path::new(&dir)))
}

fn plugin_socket_too_long(dir: &std::path::Path) -> bool {
    use std::path::Component;
    // Match Go filepath.Join without resolving symlinks or a relative base.
    let mut path = PathBuf::new();
    for part in dir.components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir if path.file_name().is_some() => {
                path.pop();
            }
            Component::ParentDir if path.has_root() => (),
            _ => path.push(part),
        }
    }
    // docker_cli_ followed by 16 random bytes in hexadecimal, plus NUL.
    path.join("docker_cli_").as_os_str().len() + 32 > 103
}

impl Start {
    pub(super) fn attach(
        mut self,
        scope: &Scope,
        engine: launch::Evidence,
    ) -> Result<Box<Attached>, Error> {
        let valid = || {
            engine.check_settings(&scope.client()).ok()?;
            plain(scope.selection)?;
            scope.initial()
        };
        let (task, revision, receipts, signal_group) = self
            .files
            .with_references(scope.selection, scope.signal, valid, |files, lock| {
                let plan = Plan {
                    scope,
                    files,
                    engine: &engine,
                    lock,
                    completion: &self.completion,
                    budgets: &self.budgets,
                    paths: files.paths().ok_or_else(conflict)?,
                };
                let mut args = vec!["up"];
                if !scope.requested.is_empty() {
                    args.push("--no-deps");
                    args.extend_from_slice(scope.requested);
                } else {
                    args.extend(files.targets().iter().map(String::as_str));
                }
                let configured = configured_compose(scope, files, &plan.paths, &args)?;
                let signal_group = needs_group_signal(&configured);
                let mut command = Program::prepare(&configured)
                    .ok_or_else(conflict)?
                    .into_session();
                plan.warn_build()?;
                plan.owned()?;
                plan.bootstrap()?;
                plan.stop_inactive()?;
                let mut revision = if !scope.requested.is_empty() {
                    scope.begin()?
                } else {
                    mutation::Revision::launch(scope, &engine).ok_or_else(conflict)?
                };
                let receipts = receipts::Capture::begin(scope);
                plan.verify()?;
                let task = revision.spawn(&mut command, Kind::Attached, || plan.unchanged())?;
                scope.hooks.helpers.keep();
                Ok::<_, Error>((task, revision, receipts, signal_group))
            })
            .ok_or_else(conflict)??;
        Ok(Box::new(Attached {
            task,
            forced: false,
            signal_group,
            launch: Launch {
                revision,
                receipts,
                engine,
                start: self,
            },
        }))
    }
}

#[derive(Default)]
struct Output {
    lines: Lines,
    groups: Groups,
}
impl Output {
    fn write(&mut self, data: Option<&[u8]>, writer: &stream::Writer<'_>) -> io::Result<()> {
        let mut pending = Vec::new();
        let mut line = |line: &str| {
            pending.extend_from_slice(line.as_bytes());
            pending.push(b'\n');
            Ok(())
        };
        self.lines
            .feed(data, |raw| self.groups.line(raw, &mut line))?;
        if data.is_none() {
            self.groups.flush(&mut line)?;
        }
        if pending.is_empty() {
            Ok(())
        } else {
            writer.write(pending)
        }
    }
}

impl Launch {
    fn record(&self, scope: &Scope) -> Option<()> {
        self.receipts.as_ref()?.finish(scope, &self.engine, || {
            self.revision.check()?;
            scope.valid()?;
            self.start.files.valid(scope.selection, None)?;
            self.engine.check_settings(&scope.client()).ok()
        })
    }
}

impl Attached {
    fn signal_compose(&self, signal: i32) {
        // Choose exactly one route. Sending to both can force a graceful stop.
        if self.signal_group {
            self.task.signal_owned_group(signal);
        } else {
            self.task.signal_leader(signal);
        }
    }

    // The CLI owns the terminal. Take each pending signal once so another
    // Ctrl-C can reach Compose while it is waiting for services to stop.
    fn forward(&mut self, signal: &AtomicUsize, first: &mut Option<usize>) {
        let seen = signal.swap(0, Ordering::SeqCst);
        if seen != 0 {
            let notify = first.is_none();
            self.forced |= !notify;
            first.get_or_insert(seen);
            self.signal_compose(if seen as i32 == libc::SIGINT {
                libc::SIGINT
            } else {
                libc::SIGTERM
            });
            // A stalled log reader cannot hold up shutdown.
            if notify && let Ok(writer) = stream::Writer::stdout(signal) {
                let _ = writer.write_until(
                    b"Project startup interrupted.\n".to_vec(),
                    Some(Instant::now() + Duration::from_millis(50)),
                );
            }
        }
    }

    fn follow(
        &mut self,
        request: &Scope,
        locks: &locks::Locks,
        first: &mut Option<usize>,
    ) -> io::Result<i32> {
        let signal = request.signal;
        let writers = [
            stream::Writer::stdout(signal)?,
            stream::Writer::open(io::stderr(), signal)?,
        ];
        let mut output = [Output::default(), Output::default()];
        let mut delays = [250u64, 750, 2000, 5000, 10_000].into_iter();
        let mut next = self.launch.receipts.as_ref().and_then(|_| delays.next());
        loop {
            // Compose owns the project's stop grace periods. Keep draining
            // the client until it exits, including after the first Ctrl-C.
            self.forward(signal, first);
            let done = self.task.poll_stream(|stderr, data| {
                if first.is_some() || signal.load(Ordering::Relaxed) != 0 {
                    return Ok(());
                }
                let i = usize::from(stderr);
                output[i].write(data, &writers[i]).or_else(|e| {
                    if signal.load(Ordering::Relaxed) != 0 {
                        Ok(())
                    } else {
                        Err(e)
                    }
                })
            })?;
            if let Some(status) = done {
                return Ok(status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
            }
            if first.is_none()
                && next.is_some_and(|ms| self.task.elapsed() >= Duration::from_millis(ms))
            {
                let _ = request.locked(locks, |scope| self.launch.record(scope));
                next = delays
                    .next()
                    .map(|ms| self.task.elapsed().as_millis() as u64 + ms);
            }
        }
    }

    pub(in crate::compose::lifecycle) fn wait(
        mut self,
        request: &Scope,
        locks: &locks::Locks,
    ) -> Result<io::Result<ExitCode>, Error> {
        let mut first = None;
        let result = self.follow(request, locks, &mut first);
        if result.is_err() && self.task.exit_status().is_none() {
            // Losing our output reader must not abandon live containers.
            // Do not deliver a second stop if a terminal signal got here first.
            self.forward(request.signal, &mut first);
            if first.is_none() {
                self.signal_compose(libc::SIGTERM);
            }
            while let Ok(None) = self.task.poll_stream(|_, _| Ok(())) {
                self.forward(request.signal, &mut first);
            }
        }
        self.forward(request.signal, &mut first);
        // Restore terminal settings before waiting on a lock or running hooks.
        drop(self.task);
        if let Some(seen) = first {
            // Further interrupts escalate a stop, never cancel the ownership
            // checks or abandon cleanup between the client and the daemon.
            let cleanup = Scope {
                signal: &AtomicUsize::new(0),
                ..*request
            };
            if self.forced {
                request.signal.store(seen, Ordering::SeqCst);
            }
            if self
                .launch
                .settle(
                    &cleanup,
                    locks,
                    Outcome::Interrupted {
                        force: request.signal,
                    },
                )
                .is_err()
                && let Ok(writer) = stream::Writer::open(io::stderr(), cleanup.signal)
            {
                let _ = writer.write_until(
                    b"Could not confirm container shutdown. Check `hack ps` before running `hack down`.\n".to_vec(),
                    Some(Instant::now() + Duration::from_millis(50)),
                );
            }
            // Let the final ownership checks observe a stopped stack before
            // restoring the original signal for the caller's cleanup.
            request.signal.store(seen, Ordering::SeqCst);
            return Ok(Ok(ExitCode::from(128 + seen as u8)));
        }
        let outcome = if matches!(result, Ok(0)) {
            Outcome::Success
        } else {
            Outcome::Failure
        };
        let settled = self.launch.settle(request, locks, outcome);
        match result {
            Err(error) => Ok(Err(error)),
            Ok(0) => settled.map(|()| Ok(ExitCode::SUCCESS)),
            Ok(exit) => Err(self.launch.start.budgets.failure(request, false, exit, &[])),
        }
    }
}

impl Launch {
    fn settle(
        &mut self,
        request: &Scope,
        locks: &locks::Locks,
        outcome: Outcome<'_>,
    ) -> Result<(), Error> {
        // Avoid waiting behind an entire startup after a successor took over.
        self.revision.check().ok_or_else(conflict)?;
        request
            .locked(locks, |scope| {
                // Never publish receipts, success or cleanup for a newer launch.
                self.revision.check().ok_or_else(conflict)?;
                let plan = Plan {
                    scope,
                    files: &self.start.files,
                    engine: &self.engine,
                    lock: None,
                    completion: &self.start.completion,
                    budgets: &self.start.budgets,
                    paths: self.start.files.paths().ok_or_else(conflict)?,
                };
                plan.verify()?;
                let _ = self.record(scope);
                if !matches!(outcome, Outcome::Success) {
                    if let Outcome::Interrupted { force } = outcome {
                        plan.stop_survivors(&mut self.revision, force)?;
                    }
                    plan.release_if_absent(&self.revision);
                    let _ = plan.discard_absent(&mut self.revision);
                    return Ok(());
                }
                if !scope.requested.is_empty() {
                    self.revision
                        .applied(scope, &self.start.files.current)
                        .ok_or_else(conflict)?;
                }
                // Foreground Compose resolves when the client exits. Only a
                // successful exit authorizes the after hooks and observation.
                scope.hooks(Phase::UpAfter, None, || {
                    self.revision.check().ok_or_else(conflict)?;
                    plan.verify()
                })?;
                plan.observe(Instant::now() + plan.budgets.startup)
                    .inspect_err(|_| {
                        plan.discard_absent(&mut self.revision);
                    })?;
                self.revision.record_remotes(scope).ok_or_else(conflict)?;
                plan.record_start();
                Ok::<(), Error>(())
            })
            .map_err(|_| conflict())?
    }
}

impl Plan<'_> {
    // A project can retain containers from inactive profiles. Ask Compose
    // for the active model only when up had no explicit service arguments.
    fn attached_services(&self) -> Result<Vec<String>, Error> {
        if !self.scope.requested.is_empty() {
            return Ok(self.scope.requested.iter().map(|s| s.to_string()).collect());
        }
        if !self.files.targets().is_empty() {
            return Ok(self.files.targets().to_vec());
        }
        let mut cmd = self.compose(&self.paths, &["config", "--services"])?;
        let reply = crate::compose::docker::read(
            &mut cmd,
            self.scope.signal,
            Instant::now() + Duration::from_secs(15),
        )
        .map_err(|_| conflict())?;
        let names: Vec<_> = reply.stdout.lines().map(str::to_owned).collect();
        if reply.code != 0
            || names.is_empty()
            || names.iter().any(|s| !crate::compose::service_name(s))
        {
            return Err(conflict());
        }
        Ok(names)
    }

    fn survivors(&self, services: &[String]) -> Result<Vec<String>, Error> {
        let mut cmd = self.compose(
            &self.paths,
            &["ps", "--all", "--no-trunc", "--format", "json"],
        )?;
        self.verify()?;
        let listing = ownership::listing(&mut cmd, self.scope.signal, true)?;
        self.verify()?;
        let mut ids = Vec::new();
        for row in shutdown::Container::decode(&listing)? {
            if row.one_off || matches!(row.state.as_str(), "created" | "exited" | "dead") {
                continue;
            }
            // The down diagnostic falls back to the ID for an unnamed row.
            // Without a service name we cannot establish the interrupt scope.
            if row.name == row.id {
                return Err(conflict());
            }
            if !services.contains(&row.name) {
                continue;
            }
            if row.id.len() != 64 || !row.owned(self.scope) {
                return Err(conflict());
            }
            ids.push(row.id);
        }
        Ok(ids)
    }

    // Compose may exit successfully before its plugin has stopped services.
    // Keep the admission lock, address only full IDs and independently observe
    // the result. A second interrupt may arrive during the Docker stop itself.
    fn stop_survivors(
        &self,
        revision: &mut mutation::Revision,
        force: &AtomicUsize,
    ) -> Result<(), Error> {
        let services = self.attached_services()?;
        let mut ids = self.survivors(&services)?;
        if ids.is_empty() {
            return Ok(());
        }
        if force.load(Ordering::SeqCst) == 0 {
            let mut cmd = self.scope.docker(&["stop", "--"], &ids)?;
            let task = revision.spawn(&mut cmd, Kind::Capture, || self.unchanged())?;
            let _ = task.wait_capture(force, Duration::from_secs(600));
            let remaining = self.survivors(&services)?;
            if remaining.iter().any(|id| !ids.contains(id)) {
                return Err(conflict());
            }
            ids = remaining;
        }
        if !ids.is_empty() && force.load(Ordering::SeqCst) != 0 {
            let mut cmd = self.scope.docker(&["kill", "--"], &ids)?;
            let task = revision.spawn(&mut cmd, Kind::Capture, || self.unchanged())?;
            let _ = task.wait_capture(self.scope.signal, Duration::from_secs(15));
            ids = self.survivors(&services)?;
        }
        revision
            .check()
            .filter(|_| ids.is_empty())
            .ok_or_else(conflict)
    }
}

#[test]
fn docker_plugin_socket_limit_counts_cleaned_bytes() {
    use std::path::Path;
    for (size, overflow) in [(59, false), (60, true)] {
        let dir = format!("/{}é", "x".repeat(size - 3));
        for suffix in ["", "/", "//./", "/skip/.."] {
            assert_eq!(
                plugin_socket_too_long(Path::new(&format!("{dir}{suffix}"))),
                overflow
            );
        }
    }
    assert!(!plugin_socket_too_long(Path::new(&format!(
        "/{}/../tmp",
        "x".repeat(80)
    ))));
    assert!(plugin_socket_too_long(Path::new(&"../".repeat(22))));
}
