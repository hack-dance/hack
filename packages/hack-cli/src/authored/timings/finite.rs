//! Status and stop have opt-in timelines even for a machine result.
//! Merely preparing a destination never claims a command. A refused live
//! stop connection must still be able to transfer without creating a file.
use super::{Destination, Outcome, Timeline, Timings};
use crate::{
    cli::Invocation,
    output,
    process::{QuitSignals, interrupted_exit},
};
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize};

pub(crate) struct Finite(Option<(Timings, Destination)>);

impl Finite {
    pub(crate) fn prepare(cmd: &Invocation, home: &Path) -> Option<Self> {
        let file = cmd.value("timings-file");
        let print = cmd.flag("timings");
        if file.is_none() && !print {
            return Some(Self(None));
        }
        let kind = match cmd.path.as_str() {
            "ps" => Timeline::Status,
            "down" => Timeline::Stop,
            _ => return None,
        };
        let output = Destination::prepare(file, print.then_some(kind), home)?;
        Some(Self(Some((Timings::start()?, output))))
    }

    pub(crate) fn observe<T>(&mut self, run: impl FnOnce() -> Option<T>) -> Option<T> {
        match &mut self.0 {
            Some((trace, _)) => trace.observe("runtime.request", run),
            None => run(),
        }
    }

    /// Timing failures cannot suppress an operation or retry it. A failed
    /// observation may still produce a useful command result, e.g. a stopped pool.
    pub(in crate::authored) fn request<T, E>(
        &mut self,
        run: impl FnOnce() -> Option<Result<T, E>>,
    ) -> Option<Result<T, E>> {
        let Some((trace, _)) = &mut self.0 else {
            return run();
        };
        let start = trace.clock.sample();
        let result = run();
        if let Some((_, start)) = start {
            let outcome = if matches!(result, Some(Ok(_))) {
                Outcome::Ok
            } else {
                Outcome::Error
            };
            let _ = trace.child("runtime.request", start, outcome);
        }
        result
    }

    pub(crate) fn finish(
        self,
        signal: Option<&AtomicUsize>,
        refused: bool,
        render: impl FnOnce() -> io::Result<ExitCode>,
    ) -> io::Result<ExitCode> {
        let Some((trace, destination)) = self.0 else {
            return render();
        };
        let Some(records) = trace.complete(refused) else {
            return render();
        };
        let listener;
        let signal = match signal {
            Some(signal) => signal,
            None => {
                let Ok(quit) = QuitSignals::listen() else {
                    return render();
                };
                listener = quit;
                &listener.status
            }
        };
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        let published = destination.publish(records, signal);
        let timeline = || {
            if let Some(line) = &published.timeline {
                // A failed diagnostic write must not change the command result.
                let _ = output::stream::line(io::stderr(), line, signal);
            }
        };
        // Usage errors are thrown out of the timing scope before the
        // outer CLI prints them. Normal output precedes the final timeline.
        if refused {
            timeline();
        }
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        let result = render()?;
        if !refused && result == ExitCode::SUCCESS {
            timeline();
        }
        Ok(interrupted_exit(signal).unwrap_or(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authored::{
        tests::{Store, parse},
        timings::Record,
    };
    use std::fs;

    #[test]
    fn disabled_collection_and_live_stop_transfer_never_open_a_file() {
        let fixture = Store::new();
        let project = fixture.dir.parent().unwrap();
        let home = project.join("runtime");
        let file = project.join("trace");
        let mut plain = Finite::prepare(&parse(&["ps", "--json"]), &home).unwrap();
        assert!(plain.0.is_none());
        assert_eq!(plain.request(|| Some(Ok::<_, ()>(42))), Some(Ok(42)));
        let command = parse(&[
            "down",
            "--timings",
            "--timings-file",
            file.to_str().unwrap(),
        ]);
        let mut transfer = Finite::prepare(&command, &home).unwrap();
        // The read-only pool probe succeeded but no owner request was sent.
        assert_eq!(transfer.request(|| Some(Ok::<_, ()>(true))), Some(Ok(true)));
        drop(transfer);
        assert!(!file.exists());

        let cancelled = AtomicUsize::new(libc::SIGINT as usize);
        let exit = Finite::prepare(&command, &home)
            .unwrap()
            .finish(Some(&cancelled), false, || {
                panic!("printed after interruption")
            })
            .unwrap();
        assert_eq!(exit, ExitCode::from(130));
        assert!(!file.exists());
    }

    #[test]
    fn the_provider_result_and_command_outcome_are_independent() {
        let fixture = Store::new();
        let project = fixture.dir.parent().unwrap();
        let signal = AtomicUsize::new(0);
        for (name, result, refused, child) in [
            ("stopped", Some(Err(())), false, Outcome::Error),
            ("drift", Some(Ok(())), true, Outcome::Ok),
            ("timeout", None, true, Outcome::Error),
        ] {
            let file = project.join(name);
            let command = parse(&["ps", "--timings-file", file.to_str().unwrap()]);
            let mut timed = Finite::prepare(&command, &project.join("runtime")).unwrap();
            assert_eq!(timed.request(|| result), result);
            assert!(!file.exists());
            let expected = if refused {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
            assert_eq!(
                timed
                    .finish(Some(&signal), refused, || Ok(expected))
                    .unwrap(),
                expected
            );
            let text = fs::read_to_string(file).unwrap();
            let records: Vec<_> = text
                .lines()
                .map(|s| Record::parse_line(s).unwrap())
                .collect();
            let [request, root] = records.as_slice() else {
                panic!("expected one request and one root")
            };
            assert_eq!(request.step, "runtime.request");
            assert_eq!(request.outcome, child);
            assert_eq!(request.parent.as_ref(), Some(&root.span));
            assert_eq!(request.trace, root.trace);
            assert_eq!(root.step, "command.total");
            assert!(root.parent.is_none());
            assert_eq!(
                root.outcome,
                if refused { Outcome::Error } else { Outcome::Ok }
            );
            assert!(request.start_us + request.dur_us <= root.dur_us);
        }
    }
}
