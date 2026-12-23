//! Preserve the original streams for plain logs. Pretty logs share the
//! bounded line decoder and grouping rules with project Compose logs.
use super::*;
use crate::{
    cli::finite_number,
    compose::log_snapshot::{Groups, Lines},
    log_pipe,
    output::stream::Writer,
    process::Kind,
};
use std::os::unix::process::ExitStatusExt;

pub(super) struct Options {
    service: String,
    follow: bool,
    tail: String,
    pretty: Option<bool>,
}

impl Options {
    pub fn parse(cmd: &Invocation) -> Option<Self> {
        if !cmd.only(&[
            "@service",
            "follow",
            "no-follow",
            "tail",
            "pretty",
            "no-interactive",
        ]) {
            return None;
        }
        let service = cmd.value("@service").unwrap_or("caddy").to_lowercase();
        if service.starts_with('-') || service.chars().any(char::is_control) {
            return None;
        }
        let count = cmd.value("tail").and_then(finite_number).unwrap_or(200.);
        let tail = ryu_js::Buffer::new().format(count).to_owned();
        let pretty = if cmd.flag("pretty") {
            Some(settings::color()?)
        } else {
            None
        };
        Some(Self {
            service,
            tail,
            follow: !cmd.flag("no-follow"),
            pretty,
        })
    }
    pub fn run(self, stack: &Stack, signal: &AtomicUsize) -> io::Result<ExitCode> {
        let caddy = self.service == "caddy";
        let mut docker = stack.compose(if caddy { "caddy" } else { "logging" });
        docker.arg("logs");
        if self.follow {
            docker.arg("-f");
        }
        docker.args(["--tail", &self.tail]);
        if self.pretty.is_some() {
            docker.args(["--timestamps", "--no-color"]);
        }
        if !caddy {
            docker.arg(self.service);
        }
        let out = Writer::stdout(signal)?;
        let err = Writer::open(io::stderr(), signal)?;
        let mut pipes: [(Lines, Groups); 2] = Default::default();
        out.check()?;
        let mut task = Task::start(&mut docker, Kind::Follow)?;
        loop {
            out.check()?;
            let status = task.poll_stream(|stderr, bytes| {
                let writer = if stderr { &err } else { &out };
                let Some(color) = self.pretty else {
                    return bytes.map_or(Ok(()), |b| writer.write(b.to_owned()));
                };
                let (lines, groups) = &mut pipes[usize::from(stderr)];
                let mut batch = Vec::new();
                let mut emit = |line: &str| {
                    batch.extend_from_slice(log_pipe::pretty(line, stderr, color).as_bytes());
                    batch.push(b'\n');
                    Ok(())
                };
                lines.feed(bytes, |line| {
                    groups.line(
                        &crate::compose::log_snapshot::rewrite(line, None),
                        &mut emit,
                    )
                })?;
                if bytes.is_none() {
                    groups.flush(emit)?;
                }
                if !batch.is_empty() {
                    writer.write(batch)?;
                }
                Ok(())
            })?;
            if let Some(status) = status {
                let code = status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
                return Ok(ExitCode::from(code as u8));
            }
        }
    }
}
