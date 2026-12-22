//! Observe both pipes continuously, including after reaching the budget.
//! Only masked bytes reach a private file. Each announcement follows the
//! corresponding append and describes one bounded, UTF-8-safe range.
use super::{
    Journal, files,
    format::FRAME,
    mask::{Buffer, Matcher},
    recovery::{CAPTURE, RANGES, utf8_boundary},
    writer::{Payload, Writer, full},
};
use crate::output;
use std::{
    fs::File,
    io::{self, Write},
    time::{Duration, Instant},
};

struct Stream {
    name: &'static str,
    file: Option<File>,
    data: Buffer,
    offset: u64,
    last: Option<Instant>,
    closed: bool,
}
impl Stream {
    fn open(journal: &Journal, name: &'static str, enabled: bool) -> io::Result<Self> {
        let file = if enabled {
            Some(files::open(
                &journal.dir,
                name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_APPEND,
            )?)
        } else {
            None
        };
        Ok(Self {
            name,
            file,
            data: Buffer::default(),
            offset: 0,
            last: None,
            closed: false,
        })
    }
    fn emit(
        &mut self,
        matcher: &Matcher,
        writer: &mut Writer<'_>,
        budget: &mut Budget,
        now: Instant,
    ) -> io::Result<()> {
        let ready = self.data.ready(matcher, self.closed);
        if ready.is_empty()
            || (!self.closed
                && ready.len() < FRAME
                && self
                    .last
                    .is_some_and(|at| now.duration_since(at) < Duration::from_millis(500)))
        {
            return Ok(());
        }
        let Some(file) = &mut self.file else {
            return Ok(());
        };
        let mut used = 0;
        while used < ready.len() {
            let remaining = &ready[used..];
            let max = FRAME.min(CAPTURE.saturating_sub(budget.bytes) as usize);
            let len = if remaining.len() > max {
                utf8_boundary(&remaining[..max])
            } else {
                remaining.len()
            };
            if len == 0 || budget.events >= RANGES {
                budget.cut = true;
                writer.write(
                    "command.output_truncated",
                    [
                        ("capturedBytes".into(), budget.bytes.into()),
                        ("limitBytes".into(), CAPTURE.into()),
                    ]
                    .into(),
                )?;
                return Ok(());
            }
            if file.metadata()?.len() != self.offset {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if let Err(e) = file.write_all(&remaining[..len]).and_then(|()| {
                writer
                    .write(
                        "command.output",
                        [
                            ("stream".into(), self.name.into()),
                            ("offset".into(), self.offset.into()),
                            ("length".into(), len.into()),
                        ]
                        .into(),
                    )
                    .map(|_| ())
            }) {
                file.set_len(self.offset)?;
                return Err(e);
            }
            self.offset += len as u64;
            budget.bytes += len as u64;
            budget.events += 1;
            used += len;
        }
        self.data.consume(used);
        self.last = Some(now);
        Ok(())
    }
}
#[derive(Default)]
struct Budget {
    bytes: u64,
    events: usize,
    cut: bool,
    no_space: bool,
}

pub(super) struct Capture {
    streams: [Stream; 2],
    matcher: Matcher,
    budget: Budget,
    stall: Duration,
    last: Instant,
    wall: Option<String>,
    stalled: bool,
    periods: u32,
    active: bool,
}
impl Capture {
    pub fn open(journal: &Journal, values: &[String]) -> io::Result<Self> {
        let enabled = journal.meta.capture == "full";
        let streams = [
            Stream::open(journal, "stdout", enabled)?,
            Stream::open(journal, "stderr", enabled)?,
        ];
        Ok(Self {
            streams,
            matcher: Matcher::new(values),
            budget: Budget::default(),
            stall: Duration::from_millis(
                if enabled && journal.meta.stall_detection == "available" {
                    journal.meta.stall_after_ms as u64
                } else {
                    0
                },
            ),
            last: Instant::now(),
            wall: None,
            stalled: false,
            periods: 0,
            active: false,
        })
    }
    pub fn take(&mut self, err: bool, bytes: Option<&[u8]>) {
        let stream = &mut self.streams[usize::from(err)];
        if stream.file.is_none() {
            return;
        }
        match bytes {
            None => stream.closed = true,
            Some(data) => {
                self.active = true;
                if !self.budget.cut {
                    stream.data.push(&self.matcher, data)
                }
            }
        }
    }
    fn check_space(&mut self, result: io::Result<()>) -> io::Result<()> {
        if let Err(e) = result {
            if !full(&e) {
                return Err(e);
            }
            self.budget.no_space = true;
            self.budget.cut = true;
        }
        Ok(())
    }
    pub fn record(
        &mut self,
        writer: &mut Writer<'_>,
        kind: &str,
        payload: Payload,
    ) -> io::Result<()> {
        if self.budget.no_space {
            return Ok(());
        }
        self.check_space(writer.write(kind, payload).map(|_| ()))
    }
    pub fn poll(&mut self, writer: &mut Writer<'_>, running: bool) -> io::Result<()> {
        let now = Instant::now();
        let idle = now.duration_since(self.last);
        if std::mem::take(&mut self.active) {
            if self.stalled {
                self.stalled = false;
                self.record(
                    writer,
                    "command.resumed",
                    [("idleMs".into(), (idle.as_millis() as u64).into())].into(),
                )?;
            }
            self.last = now;
            self.wall = Some(output::now());
        } else if running
            && !self.stalled
            && !self.stall.is_zero()
            && idle >= self.stall
            && self.periods < 500
        {
            self.stalled = true;
            self.periods += 1;
            self.record(
                writer,
                "command.stalled",
                [
                    ("idleMs".into(), (idle.as_millis() as u64).into()),
                    ("lastOutputAt".into(), self.wall.clone().into()),
                ]
                .into(),
            )?;
        }
        for i in 0..2 {
            if self.budget.cut {
                break;
            }
            if self.streams[i].data.is_empty() {
                continue;
            }
            let result = self.streams[i].emit(&self.matcher, writer, &mut self.budget, now);
            self.check_space(result)?
        }
        Ok(())
    }
    pub fn finish(&self, payload: &mut Payload) {
        payload.insert("truncated".into(), self.budget.cut.into());
        if self.budget.no_space {
            payload.insert("captureStopped".into(), "no_space".into());
        }
    }
}
