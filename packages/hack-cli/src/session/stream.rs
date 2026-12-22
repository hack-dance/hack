//! Pane snapshots and follow share a compact event schema. Tail takes its
//! first snapshot as a baseline and emits only the subsequent differences.
use super::mux::{Mux, PANES, TARGET};
use crate::{cli::Invocation, output, settings};
use serde::Serialize;
use std::{
    io,
    process::{ExitCode, Output},
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Pane<'a> {
    target: &'a str,
    active: bool,
    window_index: i32,
    window_name: &'a str,
    pane_index: i32,
    command: &'a str,
    path: Option<&'a str>,
}

fn index(field: &str) -> i32 {
    let s = settings::trim(field);
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    s[..s.len() - digits.len() + n].parse().unwrap_or_default()
}

fn panes(raw: &str) -> impl Iterator<Item = Pane<'_>> {
    raw.split_terminator('\n').filter_map(|line| {
        let mut fields = line.split('\t');
        Some(Pane {
            target: fields.next().filter(|s| !s.is_empty())?,
            active: fields.next() == Some("1"),
            window_index: index(fields.next().unwrap_or_default()),
            window_name: fields.next().unwrap_or_default(),
            pane_index: index(fields.next().unwrap_or_default()),
            command: fields.next().unwrap_or_default(),
            path: fields.next().filter(|s| !s.is_empty()),
        })
    })
}

fn list(mux: &Mux<'_>, name: &str) -> io::Result<Output> {
    mux.request(&["-u", "list-panes", "-t", &format!("={name}:"), "-F", PANES])
}

fn active(mux: &Mux<'_>, name: &str) -> io::Result<String> {
    // A pane target needs the colon. Without it tmux treats "=demo" as
    // a pane ID and can return the empty ":." even when demo is running.
    let result = mux.request(&[
        "-u",
        "display-message",
        "-p",
        "-t",
        &format!("={name}:"),
        TARGET,
    ])?;
    let text = String::from_utf8_lossy(&result.stdout);
    let target = settings::trim(&text);
    if result.status.success() && !target.is_empty() {
        return Ok(target.to_owned());
    }
    let result = list(mux, name)?;
    if result.status.success()
        && let Some(pane) = panes(&String::from_utf8_lossy(&result.stdout)).next()
    {
        return Ok(pane.target.to_owned());
    }
    Ok(format!("{name}:0.0"))
}

#[derive(Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct Tail {
    interval_ms: u32,
    max_ms: u32,
}

#[derive(Serialize)]
struct Capture<'a> {
    target: &'a str,
    lines: u32,
    follow: bool,
    #[serde(flatten)]
    tail: Option<Tail>,
}

#[derive(Serialize)]
struct Stream<'a> {
    #[serde(skip)]
    pretty: bool,
    #[serde(skip)]
    writer: output::stream::Writer<'a>,
    session: &'a str,
    #[serde(skip)]
    actual: &'a str,
    #[serde(flatten)]
    capture: Option<Capture<'a>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Detail<'a> {
    Line { line: &'a str },
    Pane { pane: Pane<'a> },
    Error { message: &'a str },
    End { reason: &'a str },
}

impl Stream<'_> {
    fn encode(&self, detail: Option<Detail<'_>>, batch: &mut Vec<u8>) -> io::Result<()> {
        if self.pretty {
            return Ok(());
        }
        #[derive(Serialize)]
        struct Event<'a> {
            #[serde(rename = "type")]
            kind: &'a str,
            ts: String,
            #[serde(flatten)]
            stream: &'a Stream<'a>,
            #[serde(flatten)]
            detail: Option<Detail<'a>>,
        }
        let event = Event {
            kind: match &detail {
                None => "start",
                Some(Detail::Line { .. } | Detail::Pane { .. }) => "log",
                Some(Detail::Error { .. }) => "error",
                Some(Detail::End { .. }) => "end",
            },
            ts: output::now(),
            stream: self,
            detail,
        };
        serde_json::to_writer(&mut *batch, &event)?;
        batch.push(b'\n');
        Ok(())
    }

    fn event(&self, detail: Option<Detail<'_>>) -> io::Result<()> {
        if self.pretty {
            return Ok(());
        }
        let mut record = Vec::new();
        self.encode(detail, &mut record)?;
        self.writer.write(record)
    }

    fn records<'a>(&self, details: impl Iterator<Item = Detail<'a>>) -> io::Result<()> {
        let mut batch = Vec::new();
        for detail in details {
            self.encode(Some(detail), &mut batch)?;
            if batch.len() >= 32 * 1024 {
                self.writer.write(std::mem::take(&mut batch))?;
            }
        }
        if !batch.is_empty() {
            self.writer.write(batch)?;
        }
        Ok(())
    }

    fn start(&self) -> io::Result<()> {
        self.event(None)
    }

    fn end(&self, reason: &str) -> io::Result<ExitCode> {
        self.event(Some(Detail::End { reason }))?;
        Ok(if reason == "error" {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }

    fn error(&self, message: &str) -> io::Result<ExitCode> {
        if self.pretty {
            output::diagnostic(message);
        } else {
            self.event(Some(Detail::Error { message }))?;
        }
        self.end("error")
    }

    fn emit(&self, text: &str) -> io::Result<()> {
        if self.pretty {
            return self.writer.write(text.as_bytes().to_vec());
        }
        self.records(
            text.split_terminator('\n')
                .map(|line| Detail::Line { line }),
        )
    }

    fn read(
        &self,
        mux: &Mux<'_>,
        args: Option<(&str, u32)>,
    ) -> io::Result<Result<String, ExitCode>> {
        let (result, verb) = if let Some((target, lines)) = args {
            let count = if lines > 0 { lines } else { 200 };
            (
                mux.request(&[
                    "-u",
                    "capture-pane",
                    "-p",
                    "-J",
                    "-t",
                    target,
                    "-S",
                    &format!("-{count}"),
                ]),
                "capture",
            )
        } else {
            (list(mux, self.actual), "list panes for")
        };
        let msg = match result {
            Ok(out) if out.status.success() => {
                return Ok(Ok(String::from_utf8_lossy(&out.stdout).into_owned()));
            }
            Ok(out) if !out.stderr.is_empty() => String::from_utf8_lossy(&out.stderr).into_owned(),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            _ => format!("Failed to {verb} {}", self.session),
        };
        Ok(Err(self.error(&msg)?))
    }
}

/// Find the first changed line unless a partial final line simply grew.
fn suffix<'a>(previous: &str, next: &'a str) -> &'a str {
    if let Some(tail) = next.strip_prefix(previous) {
        return tail;
    }
    let mut offset = 0;
    for (old, new) in previous.split('\n').zip(next.split('\n')) {
        if old != new {
            break;
        }
        offset += new.len() + 1;
    }
    next.get(offset..).unwrap_or_default()
}

pub struct Request<'a> {
    pretty: bool,
    target: Option<&'a str>,
    lines: Option<u32>,
    tail: Option<Tail>,
}

impl<'a> Request<'a> {
    pub fn parse(cmd: &'a Invocation) -> Option<Self> {
        let number = |name, default| match cmd.value(name) {
            None => Some(default),
            Some(s) => s.parse::<u32>().ok().filter(|n| *n <= i32::MAX as u32),
        };
        let tail = if cmd.path == "session tail" {
            Some(Tail {
                interval_ms: number("interval-ms", 500)?,
                max_ms: number("max-ms", 5000)?,
            })
        } else {
            None
        };
        let lines = if cmd.path == "session panes" {
            None
        } else {
            Some(number("lines", 200)?)
        };
        Some(Self {
            pretty: cmd.flag("pretty"),
            target: cmd.value("target"),
            lines,
            tail,
        })
    }

    pub fn run(
        &self,
        mux: &Mux<'_>,
        workspace: &super::Workspace,
        json: bool,
    ) -> io::Result<ExitCode> {
        let session = workspace.name.as_str();
        let physical = workspace.actual.as_str();
        let mut stream = Stream {
            actual: physical,
            pretty: self.pretty,
            writer: output::stream::Writer::stdout(mux.signal)?,
            session,
            capture: None,
        };
        let Some(lines) = self.lines else {
            stream.start()?;
            let text = match stream.read(mux, None)? {
                Ok(text) => text,
                Err(exit) => return Ok(exit),
            };
            if self.pretty {
                #[derive(Serialize)]
                struct Snapshot<'a> {
                    session: &'a str,
                    panes: Vec<Pane<'a>>,
                }
                let mut bytes = serde_json::to_vec_pretty(&Snapshot {
                    session,
                    panes: panes(&text).collect(),
                })?;
                bytes.push(b'\n');
                stream.writer.write(bytes)?;
            } else {
                stream.records(panes(&text).map(|pane| Detail::Pane { pane }))?;
            }
            return stream.end("snapshot");
        };

        let target = match self.target {
            Some(target) => target.to_owned(),
            None => active(mux, physical)?,
        };
        if json && self.pretty {
            return super::conflict();
        }
        // tmux can select a similarly named session if the original exits.
        // Only qualify auto-selected targets. Preserve explicit tmux syntax.
        let selected = if self.target.is_none() {
            if !target.strip_prefix(physical).is_some_and(|s| {
                s.starts_with(':')
                    && s[1..].split_once('.').is_some_and(|(w, p)| {
                        [w, p]
                            .iter()
                            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                    })
            }) {
                return super::error(json, "Invalid active tmux pane target.");
            }
            format!("={target}")
        } else {
            target.clone()
        };
        stream.capture = Some(Capture {
            target: &target,
            lines,
            follow: self.tail.is_some(),
            tail: self.tail,
        });
        stream.start()?;
        let read = || stream.read(mux, Some((&selected, lines)));
        let mut previous = match read()? {
            Ok(text) => text,
            Err(code) => return Ok(code),
        };
        let Some(tail) = self.tail else {
            stream.emit(&previous)?;
            return stream.end("snapshot");
        };
        let began = Instant::now();
        let max = Duration::from_millis(tail.max_ms.into());
        while began.elapsed() < max {
            let interval = Duration::from_millis(tail.interval_ms.max(1).into());
            let start = Instant::now();
            while let Some(left) = interval.checked_sub(start.elapsed()) {
                stream.writer.check()?;
                thread::sleep(left.min(Duration::from_millis(20)));
            }
            let next = match read()? {
                Ok(text) => text,
                Err(code) => return Ok(code),
            };
            stream.emit(suffix(&previous, &next))?;
            previous = next;
        }
        stream.end("timeout")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn appended_fragments_and_replaced_rows_follow_the_original_stream() {
        for (a, b, expected) in [
            ("", "x\n", "x\n"),
            ("a\nlast", "a\nlast plus\n", " plus\n"),
            ("a\nlast", "a\n\nb\n", "\nb\n"),
            ("a\nb\n", "a", ""),
            ("a\nb\n", "b\nc\n", "b\nc\n"),
            ("a\nb\n", "a\nb\n", ""),
        ] {
            assert_eq!(suffix(a, b), expected);
        }
    }
}
