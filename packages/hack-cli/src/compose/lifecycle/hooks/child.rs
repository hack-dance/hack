use super::{failure::Tail, journal::Journal, *};
use crate::{background::mask::Buffer, compose::log_snapshot::Lines};
use std::{os::unix::process::ExitStatusExt, sync::atomic::Ordering};

pub(super) fn protected(mask: &Matcher, text: &str) -> String {
    let mut buffer = Buffer::default();
    buffer.push(mask, text.as_bytes());
    String::from_utf8_lossy(buffer.ready(mask, true)).into_owned()
}

#[derive(Default)]
struct Channel {
    buffer: Buffer,
    lines: Lines,
}
impl Channel {
    fn consume(
        &mut self,
        chunk: Option<&[u8]>,
        mask: &Matcher,
        mut send: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(bytes) = chunk {
            self.buffer.push(mask, bytes)
        }
        let bytes = self.buffer.ready(mask, chunk.is_none());
        self.lines.feed(Some(bytes), &mut send)?;
        self.buffer.consume(bytes.len());
        if chunk.is_none() {
            self.lines.feed(None, send)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Output {
    Separate,
    Stderr,
    Journal,
}

pub(super) enum Stop {
    Forward,
    Persistent,
}

pub(super) fn command(
    root: &Path,
    step: &CommandSpec,
    env: &Values,
    engine: crate::config::Engine,
) -> Option<Command> {
    let cwd = root.join(step.cwd.as_deref().unwrap_or(""));
    let mut command = process::tool("sh");
    if engine == crate::config::Engine::Native {
        crate::native::lifecycle_child(&mut command)?;
    }
    command.current_dir(cwd).args(["-c", &step.text]).envs(env);
    for key in process::KEY_MATERIAL {
        command.env_remove(key);
    }
    Some(Program::prepare(&command)?.into_session())
}

pub(super) fn pump(
    task: &mut Task,
    signal: &AtomicUsize,
    stop: Stop,
    output: Output,
    journal: &mut Journal,
    tail: &mut Tail,
    mask: &Matcher,
) -> io::Result<i32> {
    let out = matches!(output, Output::Separate)
        .then(|| stream::Writer::stdout(signal))
        .transpose()?;
    let err = (!matches!(output, Output::Journal))
        .then(|| stream::Writer::open(io::stderr(), signal))
        .transpose()?;
    let mut channels = [Channel::default(), Channel::default()];
    let mut stopping = None;
    loop {
        let seen = signal.load(Ordering::Relaxed) as i32;
        if seen != 0 && stopping.is_none() {
            match stop {
                Stop::Forward => task.signal_owned_group(seen),
                Stop::Persistent => task.terminate_group(Duration::from_secs(3)),
            }
            stopping = Some(Instant::now());
        }
        if stopping.is_some_and(|at: Instant| at.elapsed() >= Duration::from_secs(3)) {
            task.signal_owned_group(libc::SIGKILL);
        }
        let status = task.poll_stream(|stderr, chunk| {
            if interrupted_exit(signal).is_some() {
                return Ok(());
            }
            let route = stderr || matches!(output, Output::Stderr);
            channels[usize::from(stderr)].consume(chunk, mask, |line| {
                if stderr {
                    tail.push(line);
                }
                journal.append(if route { "stderr" } else { "stdout" }, line);
                let dst = if route { &err } else { &out };
                if let Some(dst) = dst
                    && let Err(error) = dst.write(format!("{line}\n").into_bytes())
                    && interrupted_exit(signal).is_none()
                {
                    return Err(error);
                }
                Ok(())
            })
        })?;
        if let Some(status) = status {
            return Ok(status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)));
        }
    }
}

pub(super) fn run(
    scope: &Scope,
    phase: Phase,
    index: usize,
    step: &CommandSpec,
    env: &Values,
    mask: &Matcher,
) -> Result<(), Error> {
    let title = phase.title(scope.cmd.path == "restart");
    let name = protected(
        mask,
        &step
            .name
            .clone()
            .unwrap_or_else(|| format!("hook-{}", index + 1)),
    );
    let label = protected(mask, &step.text);
    let label = if step.name.is_some() {
        format!("{name}: {label}")
    } else {
        label
    };
    let mut command = command(
        &scope.selection.project.root,
        step,
        env,
        crate::config::Engine::Compose,
    )
    .ok_or_else(|| {
        Error::Reported(
            "E_LIFECYCLE_FAILED",
            "Could not prepare the lifecycle shell.".into(),
        )
    })?;
    let mut journal = Journal::open(scope, &name);
    let progress = scope.cmd.path == "up" && !scope.cmd.flag("json");
    if !progress {
        output::diagnostic(&format!("STEP: {title}: {label}"));
    }
    journal.append("meta", &format!("[start] {title}: {label}"));
    if interrupted_exit(scope.signal).is_some() {
        return Err(conflict());
    }
    let start = Instant::now();
    let mut tail = Tail::default();
    let mut task = Task::start(&mut command, Kind::Attached).map_err(|_| {
        Error::Reported(
            "E_LIFECYCLE_FAILED",
            format!("{title} could not start {name}."),
        )
    })?;
    let exit = pump(
        &mut task,
        scope.signal,
        Stop::Forward,
        if scope.cmd.flag("json") {
            Output::Stderr
        } else {
            Output::Separate
        },
        &mut journal,
        &mut tail,
        mask,
    )
    .map_err(|_| {
        Error::Closed(
            "E_LIFECYCLE_FAILED",
            "Could not read lifecycle hook output.",
        )
    })?;
    drop(task);
    journal.append("meta", &format!("[end] {title}: exit {exit}"));
    if interrupted_exit(scope.signal).is_some() {
        return Err(conflict());
    }
    if exit != 0 {
        return Err(tail.error(scope.cmd, phase, &name, &label, exit));
    }
    if progress {
        let line = format!(
            "✓ {:8}  {name}    done · {}",
            phase.timing(),
            output::duration(start.elapsed().as_secs_f64())
        );
        stream::line(io::stdout(), &line, scope.signal).map_err(|_| conflict())?;
    }
    Ok(())
}
