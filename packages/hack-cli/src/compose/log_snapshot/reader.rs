//! Keep decoder state and pending groups separate for the two Docker pipes.
//! Process one burst at a time and wait for the consumer before reading more.
use super::{
    Format, Request,
    group::Groups,
    lifecycle::{Record, Tail},
    records::{self, Records},
};
use crate::{
    log_pipe,
    output::stream::Writer,
    process::{Kind, Task},
    settings,
};
use std::{
    io, os::unix::process::ExitStatusExt, process::ExitCode, sync::atomic::AtomicUsize, thread,
    time::Duration,
};

const UNREADABLE: &str = "configured logging driver does not support reading";
const DISABLED: &str = "Docker's logging driver cannot read these logs and Loki is disabled. Run `hack global up --logging`, then retry.";

#[derive(Default)]
pub(in crate::compose) struct Lines {
    pending: Vec<u8>,
    started: bool,
}

impl Lines {
    // Decode only when a whole line is available. This also handles a
    // split BOM, CRLF or code point without retaining the whole stream.
    pub(in crate::compose) fn feed(
        &mut self,
        bytes: Option<&[u8]>,
        mut line: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        let eof = bytes.is_none();
        for part in bytes
            .unwrap_or_default()
            .split_inclusive(|b| *b == b'\n')
            .chain(eof.then_some(&[][..]))
        {
            let end = part.ends_with(b"\n");
            self.pending
                .extend_from_slice(part.strip_suffix(b"\n").unwrap_or(part));
            if !end && !eof {
                continue;
            }
            let mut raw = self.pending.as_slice();
            if !self.started {
                raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
                self.started = true;
            }
            if end || !raw.is_empty() {
                line(&String::from_utf8_lossy(
                    raw.strip_suffix(b"\r").unwrap_or(raw),
                ))?;
            }
            self.pending.clear();
        }
        Ok(())
    }
}

struct Sink<'a> {
    out: Writer<'a>,
    err: Writer<'a>,
    format: Format,
    records: Records,
    // A diagnostic is only a fallback trigger once Docker exits nonzero.
    fallback: bool,
    diagnostic: Option<String>,
    groups: [Groups; 2],
}

struct Batch<'a, 'b> {
    writer: &'a Writer<'b>,
    bytes: Vec<u8>,
}
impl<'a, 'b> Batch<'a, 'b> {
    fn new(writer: &'a Writer<'b>) -> Self {
        Self {
            writer,
            bytes: Vec::new(),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        self.writer.write(std::mem::take(&mut self.bytes))
    }
    fn emit(
        &mut self,
        line: &str,
        stderr: bool,
        format: Format,
        records: &Records,
    ) -> io::Result<()> {
        match format {
            Format::Json if settings::trim(line).is_empty() => return Ok(()),
            Format::Json => serde_json::to_writer(&mut self.bytes, &records.log(line, stderr))?,
            Format::Pretty(color) => self
                .bytes
                .extend_from_slice(log_pipe::pretty(line, stderr, color).as_bytes()),
            Format::Plain => self.bytes.extend_from_slice(line.as_bytes()),
        }
        self.newline()
    }

    fn newline(&mut self) -> io::Result<()> {
        self.bytes.push(b'\n');
        if self.bytes.len() >= 64 * 1024 {
            self.flush()?;
        }
        Ok(())
    }
}

impl Sink<'_> {
    fn event(&self, event: serde_json::Value) -> io::Result<()> {
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        self.out.write(line)
    }

    fn consume(&mut self, stderr: bool, lines: &mut Lines, bytes: Option<&[u8]>) -> io::Result<()> {
        let json = self.format == Format::Json;
        let mut batch = Batch::new(if stderr && !json {
            &self.err
        } else {
            &self.out
        });
        let group = &mut self.groups[usize::from(stderr)];
        let mut emit = |line: &str| batch.emit(line, stderr, self.format, &self.records);
        lines.feed(bytes, |line| {
            if stderr
                && self.fallback
                && !line.contains('|')
                && line
                    .trim_end_matches(settings::space)
                    .to_ascii_lowercase()
                    .ends_with(UNREADABLE)
            {
                self.diagnostic = Some(line.into());
                return Ok(());
            }
            match self.format {
                Format::Plain => emit(line),
                Format::Pretty(_) => group.line(
                    &records::rewrite(line, Some(&self.records.project)),
                    &mut emit,
                ),
                Format::Json => group.line(line, &mut emit),
            }
        })?;
        if bytes.is_none() && json {
            group.flush(emit)?;
        }
        batch.flush()
    }

    fn companion(
        &mut self,
        tail: &mut Tail,
        project: &crate::project::Project,
        services: &[&str],
        live: bool,
    ) -> io::Result<bool> {
        let mut batches = [Batch::new(&self.out), Batch::new(&self.err)];
        let more = tail.poll(project, live, |line| {
            let Some(record) = Record::parse(line) else {
                return Ok(());
            };
            if (!services.is_empty() && !services.contains(&record.service))
                || !self.records.window.includes(record.timestamp)
            {
                return Ok(());
            }
            if self.format == Format::Json {
                let batch = &mut batches[0];
                serde_json::to_writer(&mut batch.bytes, &self.records.lifecycle(&record))?;
                return batch.newline();
            }
            let text = format!(
                "{}/{} | {}",
                self.records.project, record.service, record.message
            );
            let index = usize::from(record.stderr);
            let mut emit =
                |s: &str| batches[index].emit(s, record.stderr, self.format, &self.records);
            if self.format == Format::Plain {
                emit(&text)
            } else {
                self.groups[index].line(&text, emit)
            }
        })?;
        for mut batch in batches {
            batch.flush()?;
        }
        Ok(more)
    }

    fn finish(&mut self, mut code: u8) -> io::Result<ExitCode> {
        let json = self.format == Format::Json;
        if let Some(line) = self.diagnostic.take() {
            if code == 0 {
                // The diagnostic was delayed until exit. It is still a
                // complete line, even when Docker omitted the final newline.
                self.fallback = false;
                let mut lines = Lines {
                    started: true,
                    ..Default::default()
                };
                self.consume(true, &mut lines, Some(format!("{line}\n").as_bytes()))?;
            } else {
                self.err.write(format!("{DISABLED}\n").into_bytes())?;
                if json {
                    self.event(self.records.error(DISABLED))?;
                }
                code = 1;
            }
        }
        if let Format::Pretty(_) = self.format {
            for (index, group) in self.groups.iter_mut().enumerate() {
                let mut batch = Batch::new(if index == 0 { &self.out } else { &self.err });
                group.flush(|line| batch.emit(line, index == 1, self.format, &self.records))?;
                batch.flush()?;
            }
        }
        if json {
            self.event(self.records.end(code))?;
        }
        Ok(ExitCode::from(code))
    }
}

pub(super) fn run(request: Request<'_>, signal: &AtomicUsize) -> io::Result<ExitCode> {
    let Request {
        selection,
        mut docker,
        mut companion,
        services,
        format,
        records,
        fallback,
    } = request;
    let mut sink = Sink {
        out: Writer::stdout(signal)?,
        err: Writer::open(io::stderr(), signal)?,
        format,
        records,
        fallback,
        diagnostic: None,
        groups: Default::default(),
    };
    let mut lines: [Lines; 2] = Default::default();
    sink.out.check()?;
    let mut task = docker
        .as_mut()
        .map(|cmd| Task::start(cmd, Kind::Follow))
        .transpose()?;
    if format == Format::Json {
        sink.event(sink.records.start(&services))?;
    }
    let mut code = None;
    loop {
        sink.out.check()?;
        if let Some(client) = &mut task
            && let Some(status) = client.poll_stream(|stderr, bytes| {
                sink.consume(stderr, &mut lines[usize::from(stderr)], bytes)
            })?
        {
            code = Some(
                status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)) as u8,
            );
            task = None;
        }
        if let Some(tail) = &mut companion {
            // A lifecycle-only follow has no Docker exit to end it.
            // After a real Docker exit drain the observed file extent once.
            let live = sink.records.follow && code.is_none();
            if sink.companion(tail, &selection.project, &services, live)? {
                continue;
            }
            if !live {
                companion = None;
            } else if task.is_none() {
                thread::sleep(Duration::from_millis(40));
            }
        }
        if task.is_none() && companion.is_none() {
            return sink.finish(code.unwrap_or(0));
        }
    }
}

// Authored generations use a private Compose file. They have neither a
// lifecycle tail nor a logging-driver fallback. Keep the common record writer
// so JSON framing, stdout/stderr separation and backpressure remain identical.
pub(in crate::compose) fn saved(
    docker: &mut std::process::Command,
    cmd: &crate::cli::Invocation,
    project: &str,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let follow = cmd.follows_logs();
    let window = super::Window::parse(cmd, follow)
        .and_then(Result::ok)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let records = Records {
        project: project.into(),
        branch: cmd.value("branch").map(String::from),
        max: None,
        follow,
        window,
    };
    let json = cmd.flag("json");
    let mut sink = Sink {
        out: Writer::stdout(signal)?,
        err: Writer::open(io::stderr(), signal)?,
        format: if json { Format::Json } else { Format::Plain },
        records,
        fallback: false,
        diagnostic: None,
        groups: Default::default(),
    };
    let mut lines: [Lines; 2] = Default::default();
    sink.out.check()?;
    let mut task = Task::start(docker, Kind::Follow)?;
    task.sweep_on_exit();
    if json {
        sink.event(
            sink.records
                .start(&cmd.value("@service").into_iter().collect::<Vec<_>>()),
        )?;
    }
    loop {
        let seen = signal.load(std::sync::atomic::Ordering::Relaxed);
        if seen != 0 {
            task.cancel_and_sweep(seen as i32);
            return Ok(ExitCode::from(128 + seen as u8));
        }
        sink.out.check()?;
        if !follow && task.elapsed() >= Duration::from_secs(15) {
            task.cancel_and_sweep(libc::SIGTERM);
            return sink.finish(124);
        }
        if let Some(status) = task.poll_stream(|stderr, bytes| {
            if json {
                return sink.consume(stderr, &mut lines[usize::from(stderr)], bytes);
            }
            if let Some(data) = bytes {
                let writer = if stderr { &sink.err } else { &sink.out };
                writer.write(data.to_vec())?;
            }
            Ok(())
        })? {
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or_default())
                as u8;
            return sink.finish(code);
        }
    }
}
