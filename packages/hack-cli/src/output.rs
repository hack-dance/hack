//! Machine output owns stdout. Diagnostics and progress never share its stream.
mod diagnostics;
pub use diagnostics::Diagnostics;
pub mod display;
mod ordered;
pub mod stream;
mod timings;
pub use ordered::Item;
use serde::Serialize;
use std::{
    io::{self, Write},
    process::ExitCode,
};
pub(crate) use timings::Timings;

/// Match localeCompare for human-facing name lists without probing the
/// host locale or loading a second CLI. Keep wire and digest sorting separate.
pub fn locale_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    static COLLATOR: std::sync::LazyLock<icu_collator::CollatorBorrowed<'static>> =
        std::sync::LazyLock::new(|| {
            icu_collator::Collator::try_new(Default::default(), Default::default())
                .expect("compiled Unicode collation data")
        });
    COLLATOR.compare(a, b)
}

/// UTC millisecond timestamps for the public event streams.
pub fn now() -> String {
    timestamp(time::OffsetDateTime::now_utc())
}

pub(crate) fn timestamp(t: time::OffsetDateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

/// Match toFixed(1) for nonnegative values. Rust rounds a tie to even
/// at an exact quarter. The existing formatter rounds that tie up.
pub(crate) fn tenths(value: f64) -> String {
    let value = if value.fract() == 0.25 {
        value.next_up()
    } else {
        value
    };
    format!("{value:.1}")
}

pub fn duration(seconds: f64) -> String {
    format!("{}s", tenths(seconds))
}

/// JavaScript enumerates canonical array indices first (except 2^32 - 1),
/// then the remaining object keys in their original insertion order.
pub(crate) fn object_order<T>(map: &mut indexmap::IndexMap<String, T>) {
    map.sort_by_cached_key(|key, _| {
        key.parse::<u32>()
            .ok()
            .filter(|n| n.to_string() == *key)
            .unwrap_or(u32::MAX)
    });
}

/// Keep the documented transport of each operation. A command with a legacy
/// document or a stream is never wrapped a second time.
pub fn json(data: impl Serialize) -> io::Result<()> {
    write_json(io::stdout().lock(), data)
}

fn write_json(mut out: impl Write, data: impl Serialize) -> io::Result<()> {
    serde_json::to_writer_pretty(&mut out, &data)
        .map_err(|e| io::Error::new(e.io_error_kind().unwrap_or(io::ErrorKind::InvalidData), e))?;
    out.write_all(b"\n")?;
    out.flush()
}

pub fn text(value: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(value.as_bytes())?;
    if !value.ends_with('\n') {
        out.write_all(b"\n")?;
    }
    out.flush()
}

#[derive(Serialize)]
struct Envelope<T> {
    ok: bool,
    data: T,
}

pub(crate) fn success_document<T: Serialize>(data: T) -> impl Serialize {
    Envelope { ok: true, data }
}

pub fn result(data: impl Serialize) -> io::Result<()> {
    json(success_document(data))
}

pub fn diagnostic(message: &str) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

/// Emit just the Rust call site for a closed or coded error. A stack
/// capture can include host paths. The error and its inputs never form
/// part of the debug frame, even when a backend returns arbitrary bytes.
#[track_caller]
fn debug_location() {
    if crate::settings::debug() != Some(true) {
        return;
    }
    let site = std::panic::Location::caller();
    let filename = site.file().rsplit(['/', '\\']).next().unwrap_or("cli");
    diagnostic(&format!(
        "DEBUG: {filename}:{}:{}",
        site.line(),
        site.column()
    ));
}

/// Public errors use closed messages. Never echo a backend diagnostic, an
/// invalid option value, or configuration contents into a public error.
#[track_caller]
pub fn with_detail(
    machine: bool,
    code: &'static str,
    message: &str,
    detail: impl Serialize,
) -> io::Result<ExitCode> {
    refusal(machine, code, message, Some(detail))
}

/// A closed user diagnostic has no distinct machine error code.
#[track_caller]
pub fn closed(machine: bool, message: &str) -> io::Result<ExitCode> {
    if machine {
        failure(true, "E_UNEXPECTED", message)
    } else {
        diagnostic(&format!("ERROR: {message}"));
        debug_location();
        Ok(ExitCode::FAILURE)
    }
}

#[track_caller]
pub fn failure(machine: bool, code: &'static str, message: &str) -> io::Result<ExitCode> {
    refusal(machine, code, message, None::<()>)
}

#[track_caller]
fn refusal<D: Serialize>(
    machine: bool,
    code: &'static str,
    message: &str,
    detail: Option<D>,
) -> io::Result<ExitCode> {
    if !machine {
        diagnostic(&format!("ERROR: {code}: {message}"));
        debug_location();
        return Ok(ExitCode::FAILURE);
    }
    json(error_document(code, message, detail))?;
    Ok(ExitCode::FAILURE)
}

pub(crate) fn error_document<D: Serialize>(
    code: &'static str,
    message: &str,
    detail: Option<D>,
) -> impl Serialize {
    #[derive(Serialize)]
    struct Error<'a, D> {
        code: &'a str,
        message: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<D>,
    }
    #[derive(Serialize)]
    struct Refusal<'a, D> {
        ok: bool,
        error: Error<'a, D>,
    }
    Refusal {
        ok: false,
        error: Error {
            code,
            message,
            detail,
        },
    }
}

/// Before opening a followed log stream, reserve stdout for records.
pub(crate) fn stream_error(code: &'static str, message: &str) -> io::Result<ExitCode> {
    let data = error_document(code, message, None::<()>);
    writeln!(io::stderr().lock(), "{}", serde_json::to_string(&data)?)?;
    Ok(ExitCode::FAILURE)
}

/// Usage errors include the exact command's help path in terminal mode.
/// Pre-handler option errors print the complete command help, unlike a
/// command's own usage diagnostic.
pub fn argument(
    cmd: &crate::cli::Invocation,
    exe: &std::path::Path,
    message: &str,
) -> Option<io::Result<ExitCode>> {
    argument_mode(cmd, exe, cmd.flag("json"), message)
}

pub(crate) fn argument_mode(
    cmd: &crate::cli::Invocation,
    exe: &std::path::Path,
    json: bool,
    message: &str,
) -> Option<io::Result<ExitCode>> {
    if let Some(refusal) = &cmd.selection.sensitive_error {
        diagnostic(refusal);
        return Some(Ok(ExitCode::FAILURE));
    }
    if json {
        if cmd.follows_logs()
            && crate::settings::var("HACK_RUNTIME_BACKEND").as_deref() == Some("native")
        {
            return Some(stream_error("E_USAGE", message));
        }
        return Some(failure(true, "E_USAGE", message));
    }
    let help = crate::cli::CLI.help(cmd, &crate::launcher::display_name(exe)?)?;
    diagnostic(&format!("ERROR: {message}"));
    Some(text(&help).map(|()| ExitCode::FAILURE))
}

pub fn usage(machine: bool, command: &str, message: &str) -> io::Result<ExitCode> {
    if machine {
        return failure(true, "E_USAGE", message);
    }
    diagnostic(&format!(
        "ERROR: {message}\nSee `hack {command} --help` for usage."
    ));
    Ok(ExitCode::FAILURE)
}

/// Aligned ASCII rows for service names, runtime identifiers and status codes.
/// The final column is left unpadded so piped output has no trailing spaces.
pub fn table(rows: &[Vec<String>], summary: &str) -> io::Result<()> {
    table_to(&mut io::stdout().lock(), rows, summary)
}
pub(crate) fn table_to(out: &mut dyn Write, rows: &[Vec<String>], summary: &str) -> io::Result<()> {
    let count = rows.first().map_or(0, Vec::len);
    if rows.iter().any(|row| row.len() != count) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let widths = (0..count)
        .map(|n| {
            rows.iter()
                .map(|row| row[n].len())
                .max()
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    for row in rows {
        for (n, value) in row.iter().enumerate() {
            if n + 1 == count {
                write!(out, "{value}")?;
            } else {
                write!(out, "{value:<width$}  ", width = widths[n])?;
            }
        }
        writeln!(out)?;
    }
    writeln!(out, "\n{summary}")?;
    out.flush()
}

/// Make user-provided names inert in diagnostics and prompts.
pub(crate) fn label(path: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for c in path.chars() {
        if c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
            let _ = write!(out, "\\u{{{:x}}}", c as u32);
        } else {
            out.push(c);
        }
    }
    out
}
