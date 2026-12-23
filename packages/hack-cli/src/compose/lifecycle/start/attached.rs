//! Release admission after the only attached dispatch. A long-lived Compose
//! client must not own the lock needed by stop or restart.
use super::*;
use crate::compose::log_snapshot::{Groups, Lines};
use std::{os::unix::process::ExitStatusExt, sync::atomic::Ordering};

pub(in crate::compose::lifecycle) struct Attached {
    task: Task,
    launch: Launch,
}

struct Launch {
    revision: mutation::Revision,
    receipts: Option<receipts::Capture>,
    engine: launch::Evidence,
    start: Start,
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
        let (task, revision, receipts) = self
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
                let mut command = compose_program(scope, files, &plan.paths, &args)?.into_session();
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
                Ok::<_, Error>((task, revision, receipts))
            })
            .ok_or_else(conflict)??;
        Ok(Box::new(Attached {
            task,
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
    // The CLI owns the terminal. Take each pending signal once so another
    // Ctrl-C can reach Compose while it is waiting for services to stop.
    fn forward(&self, signal: &AtomicUsize, first: &mut Option<usize>) {
        let seen = signal.swap(0, Ordering::SeqCst);
        if seen != 0 {
            let notify = first.is_none();
            first.get_or_insert(seen);
            self.task.signal_leader(if seen as i32 == libc::SIGINT {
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
                self.task.signal_leader(libc::SIGTERM);
            }
            while let Ok(None) = self.task.poll_stream(|_, _| Ok(())) {
                self.forward(request.signal, &mut first);
            }
        }
        self.forward(request.signal, &mut first);
        // Restore terminal settings before waiting on a lock or running hooks.
        drop(self.task);
        let failed = first.is_some() || !matches!(result, Ok(0));
        let settled = self.launch.settle(request, locks, failed);
        if let Some(seen) = first {
            // Let the final ownership checks observe a stopped stack before
            // restoring the original signal for the caller's cleanup.
            request.signal.store(seen, Ordering::SeqCst);
            return Ok(Ok(ExitCode::from(128 + seen as u8)));
        }
        match result {
            Err(error) => Ok(Err(error)),
            Ok(0) => settled.map(|()| Ok(ExitCode::SUCCESS)),
            Ok(exit) => Err(self.launch.start.budgets.failure(request, false, exit, &[])),
        }
    }
}

impl Launch {
    fn settle(&mut self, request: &Scope, locks: &locks::Locks, failed: bool) -> Result<(), Error> {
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
                if failed {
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
