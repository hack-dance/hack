//! Cursor reads bound both the raw bytes and the JSON projected for clients.
//! A long follow drains one bounded batch at a time, even after a stall.
use super::{
    Journal,
    format::{Event, FRAME, MAX_SAFE, state},
};
use crate::{
    cli::{Invocation, finite_number},
    output, process,
};
use serde::Serialize;
use serde_json::Value;
use std::{
    io::{self, Write},
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

fn number(cmd: &Invocation, key: &str, min: u64, max: u64, default: u64) -> Result<u64, String> {
    let Some(raw) = cmd.value(key) else {
        return Ok(default);
    };
    if let Some(value) = finite_number(raw)
        && value.fract() == 0.
        && (min as f64..=max as f64).contains(&value)
    {
        return Ok(value as u64);
    }
    Err(format!("--{key} must be an integer from {min} to {max}."))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct End<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    reason: &'static str,
    command_id: &'a str,
    state: &'static str,
    next_cursor: String,
    gap: bool,
    timed_out: bool,
    ended: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<&'a Value>,
}

fn human(event: &Event) -> io::Result<()> {
    let text = |key| event.field(key).as_str().unwrap_or("undefined");
    let mut err = io::stderr().lock();
    match event.kind.as_str() {
        "command.output" => {
            let stream = text("stream");
            if let Some(data) = event.field("text").as_str() {
                if stream == "stderr" {
                    err.write_all(data.as_bytes())?
                } else {
                    let mut out = io::stdout().lock();
                    out.write_all(data.as_bytes())?;
                    out.flush()?
                }
            } else {
                writeln!(
                    err,
                    "[hack: {} bytes of {stream} withheld: {}]",
                    event.field("length"),
                    text("withheld")
                )?
            }
        }
        "command.stalled" => writeln!(
            err,
            "[hack: no output for {}s; still running (advisory)]",
            (event.field("idleMs").as_f64().unwrap_or(f64::NAN) / 1000.).round()
        )?,
        "command.output_truncated" => writeln!(
            err,
            "[hack: capture limit reached; the command continues but further output is not stored]"
        )?,
        "command.ended" => {
            let code = event.field("exitCode");
            let exit = if code.is_number() {
                format!(" (exit {code})")
            } else {
                String::new()
            };
            let reason = event
                .field("reason")
                .as_str()
                .map_or_else(String::new, |s| format!(", {s}"));
            writeln!(err, "[hack: ended: {}{exit}{reason}]", text("outcome"))?
        }
        "gap" => writeln!(
            err,
            "[hack: cursor expired; earliest available cursor {}]",
            text("earliestCursor")
        )?,
        _ => {}
    }
    Ok(())
}

struct Batch {
    count: usize,
    used: u64,
    size: usize,
    after: u64,
}

impl Batch {
    fn emit(
        &mut self,
        journal: &Journal,
        events: &[Event],
        machine: bool,
        budget: u64,
    ) -> io::Result<Option<&'static str>> {
        for event in events {
            if event.seq <= self.after {
                continue;
            }
            let mut projected = event.clone();
            let bytes = journal.project(&mut projected);
            let line = serde_json::to_string(&projected)?;
            // The TypeScript budget counts JavaScript UTF-16 code units.
            let size = line.encode_utf16().count();
            if self.count > 0
                && (self.used + bytes > budget
                    || self.size + size > budget as usize * 4
                    || self.count >= 1000)
            {
                return Ok(Some("budget"));
            }
            if machine {
                output::text(&line)?
            } else {
                human(&projected)?
            }
            self.count += 1;
            self.used += bytes;
            self.size += size;
            self.after = event.seq;
            match event.kind.as_str() {
                "command.ended" => return Ok(Some("ended")),
                "command.stalled" => return Ok(Some("stalled")),
                _ => {}
            }
        }
        Ok(events
            .iter()
            .any(|e| e.ended() && self.after >= e.seq)
            .then_some("ended"))
    }
}

pub(super) fn run(
    cmd: &Invocation,
    journal: &Journal,
    mut events: Vec<Event>,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let machine = cmd.flag("json");
    let follow = cmd.flag("follow");
    let usage = |message: &str| output::failure(machine, "E_USAGE", message);
    let budget = match number(cmd, "max-bytes", FRAME as u64, 256 * 1024, 32 * 1024) {
        Ok(n) => n,
        Err(message) => return usage(&message),
    };
    let wait = match number(
        cmd,
        "wait-ms",
        0,
        if follow { MAX_SAFE } else { 30000 },
        if follow { MAX_SAFE } else { 0 },
    ) {
        Ok(n) => Duration::from_millis(n),
        Err(message) => return usage(&message),
    };
    let meta = &journal.meta;
    let Some((mut after, stale)) = meta.after(cmd.value("after")) else {
        return usage("The cursor is malformed or belongs to another command.");
    };
    let mut last_observation = Instant::now();
    if !events.iter().any(Event::ended) {
        events = journal.refresh(signal)?.0;
    }
    let started = Instant::now();
    loop {
        let mut batch = Batch {
            count: 0,
            used: 0,
            size: 0,
            after,
        };
        let chunk = Instant::now();
        let reason = loop {
            if let Some(exit) = process::interrupted_exit(signal) {
                return Ok(exit);
            }
            if stale || batch.after > events.last().map_or(0, |e| e.seq) {
                let gap = meta.envelope(
                    0,
                    "gap",
                    [
                        ("reason".into(), "E_CURSOR_EXPIRED".into()),
                        ("earliestCursor".into(), meta.cursor(0).into()),
                    ]
                    .into(),
                );
                if machine {
                    output::text(&serde_json::to_string(&gap)?)?
                } else {
                    human(&gap)?
                }
                batch.after = 0;
                break "gap";
            }
            if let Some(stop) = batch.emit(journal, &events, machine, budget)? {
                break stop;
            }
            let left = wait
                .saturating_sub(started.elapsed())
                .min(Duration::from_secs(30).saturating_sub(chunk.elapsed()));
            if left.is_zero() {
                break "wait_elapsed";
            }
            std::thread::sleep(left.min(Duration::from_millis(200)));
            events = if last_observation.elapsed() >= Duration::from_secs(2) {
                last_observation = Instant::now();
                journal.refresh(signal)?.0
            } else {
                journal.events()?
            };
        };
        after = batch.after;
        let gap = reason == "gap";
        let ended = reason == "ended";
        let timed_out = reason == "wait_elapsed";
        if !follow || ended || gap || (timed_out && started.elapsed() >= wait) {
            let last = events.iter().find(|e| ended && e.ended());
            let result = End {
                kind: "read.end",
                reason,
                command_id: &meta.command_id,
                state: state(&events, if gap { u64::MAX } else { after }),
                next_cursor: meta.cursor(after),
                gap,
                timed_out,
                ended,
                outcome: last.and_then(|e| e.field("outcome").as_str()),
                exit_code: last
                    .and_then(|e| e.payload.get("exitCode"))
                    .filter(|code| code.is_number() || code.is_null()),
            };
            if machine {
                output::text(&serde_json::to_string(&result)?)?
            } else if !ended {
                output::diagnostic(&format!(
                    "[hack: {reason}; continue with --after {}]",
                    result.next_cursor
                ))
            }
            return Ok(ExitCode::SUCCESS);
        }
    }
}
