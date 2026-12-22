//! A selected consumer cannot rely on Compose to start its dependencies.
//! Initialize only the caches it mounts. These runs have their own timeout
//! and must settle before any existing consumer is replaced or stopped.
use super::{Error, Program};
use crate::{
    output::stream,
    process::{Kind, Task},
};
use serde_json::{Value, json};
use std::{
    io,
    os::unix::process::ExitStatusExt,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

const FOREGROUND: Duration = Duration::from_secs(600);
const INTERRUPTED: Error = Error::Closed(
    "E_COMPOSE_FAILED",
    "Dependency cache initialization interrupted; consumers were not changed",
);
pub(in crate::compose) const DETACHED: Error = Error::Closed(
    "E_USAGE",
    "run --detach is not supported for a service whose shared dependency cache has an installer that runs before it: the installer would run before the request is accepted and deduplicated. Run the command in the foreground, or use exec --detach against the running service.",
);

#[derive(Default)]
pub(in crate::compose) struct Bootstrap(Vec<(String, Program)>);

impl Bootstrap {
    pub fn prepare(
        services: &[String],
        mut prepare: impl FnMut(&[&str]) -> Option<Program>,
    ) -> Option<Self> {
        let mut runs = Vec::new();
        for name in services {
            let program = prepare(&["run", "--rm", "--no-deps", name])?;
            runs.push((name.clone(), program));
        }
        Some(Self(runs))
    }
    pub fn execute(
        self,
        signal: &AtomicUsize,
        timeout: Option<Duration>,
        before: impl Fn() -> Result<(), Error>,
    ) -> Result<i32, Error> {
        for (name, program) in self.0 {
            stream::line(
                io::stderr(),
                &format!("Initializing dependency cache with {name}"),
                signal,
            )
            .map_err(|_| INTERRUPTED)?;
            before()?;
            let exit = initialize(program, signal, timeout.unwrap_or(FOREGROUND))
                .map_err(|_| INTERRUPTED)?;
            if exit != 0 {
                stream::line(io::stderr(),&format!("Dependency cache initialization failed for {name} (exit {exit}); consumers were not changed"),signal).map_err(|_| INTERRUPTED)?;
                return Ok(exit);
            }
        }
        Ok(0)
    }
}

fn initialize(program: Program, signal: &AtomicUsize, timeout: Duration) -> io::Result<i32> {
    let writer = stream::Writer::open(io::stderr(), signal)?;
    let mut command = program.into_session();
    writer.check()?;
    let end = Instant::now() + timeout;
    let mut task = Task::start(&mut command, Kind::Attached)?;
    loop {
        let seen = signal.load(Ordering::Relaxed);
        if seen != 0 {
            task.cancel_and_sweep(seen as i32);
            return Err(io::ErrorKind::Interrupted.into());
        }
        if Instant::now() >= end {
            task.cancel_and_sweep(libc::SIGTERM);
            return Ok(124);
        }
        match task.poll_stream(|_, data| match data {
            Some(bytes) => writer.write_until(bytes.to_vec(), Some(end)),
            None => Ok(()),
        }) {
            Ok(Some(status)) => {
                return Ok(status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
            }
            Ok(None) => {}
            Err(error) => {
                let seen = signal.load(Ordering::Relaxed);
                task.cancel_and_sweep(if seen == 0 {
                    libc::SIGTERM
                } else {
                    seen as i32
                });
                if error.kind() == io::ErrorKind::TimedOut {
                    return Ok(124);
                }
                return Err(error);
            }
        }
    }
}

pub(in crate::compose) fn failure(
    exit: i32,
    timeout: Option<Duration>,
    restart: Option<&[&str]>,
) -> Error {
    let (code, message) = if exit == 124 {
        let message = match timeout {
            None => format!(
                "Dependency cache initialization exceeded its startup budget of {} ms (phase: dependency cache initialization; fixed for foreground and consumer runs); consumers were not changed",
                FOREGROUND.as_millis()
            ),
            Some(limit) => format!(
                "Dependency cache initialization exceeded its startup budget of {} ms (phase: dependency cache initialization, including any installer image pull; raise HACK_COMPOSE_STARTUP_TIMEOUT_MS=<ms> on the host invocation); consumers were not changed",
                limit.as_millis()
            ),
        };
        ("E_STARTUP_TIMEOUT", message)
    } else {
        (
            "E_DEPENDENCY_BOOTSTRAP_FAILED",
            "Dependency cache initialization failed; consumers were not changed".to_owned(),
        )
    };
    Error::Lifecycle {
        code,
        message,
        detail: restart.map_or(Value::Null, |names| json!({"services":names})),
        exit,
    }
}
