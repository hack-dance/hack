//! Render one line at a time. Once we consume stdin, no other handler can
//! retry the stream. The service prefix and timestamp are display metadata.
pub(crate) mod clock;
pub(crate) mod entry;
mod fields;

use crate::{cli::Invocation, output, settings};
use std::{
    io::{self, BufRead, IsTerminal, Write},
    process::ExitCode,
};

pub fn stamp_prefix(line: &str) -> (Option<&str>, &str) {
    // Match the timestamp prefix in the existing log stream. It is metadata,
    // never a reason to remove a payload that merely resembles a date.
    let pattern = b"0000-00-00T00:00:00";
    let Some(base) = line.as_bytes().get(..pattern.len()) else {
        return (None, line);
    };
    if !base.iter().zip(pattern).all(|(v, p)| {
        if *p == b'0' {
            v.is_ascii_digit()
        } else {
            v == p
        }
    }) {
        return (None, line);
    }
    let mut i = pattern.len();
    let bytes = line.as_bytes();
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return (None, line);
        }
    }
    if bytes.get(i) != Some(&b'Z') {
        return (None, line);
    }
    let (stamp, payload) = line.split_at(i + 1);
    (Some(stamp), payload.strip_prefix(' ').unwrap_or(payload))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn parse(raw: &str) -> Self {
        match settings::trim(raw).to_ascii_lowercase().as_str() {
            "debug" | "trace" => Self::Debug,
            "warn" | "warning" => Self::Warn,
            "error" | "err" | "fatal" | "panic" | "crit" | "critical" => Self::Error,
            _ => Self::Info,
        }
    }
    fn style(self) -> (&'static str, u8) {
        match self {
            Self::Debug => ("DEBUG", 2),
            Self::Info => ("INFO", 36),
            Self::Warn => ("WARN", 33),
            Self::Error => ("ERROR", 31),
        }
    }
}

struct Format {
    plain: bool,
    error: bool,
    color: bool,
}

fn paint(out: &mut String, text: &str, code: u8) {
    use std::fmt::Write;
    let _ = write!(out, "\x1b[{code}m{text}\x1b[0m");
}

pub(crate) fn pretty(line: &str, error: bool, color: bool) -> String {
    Format {
        plain: false,
        error,
        color,
    }
    .render(line)
}

impl Format {
    fn parse(cmd: &Invocation, color: bool) -> Result<Self, String> {
        let plain = match cmd.value("format").map(settings::trim) {
            None | Some("auto" | "docker-compose") => false,
            Some("plain") => true,
            Some(value) => return Err(format!("Invalid --format: {}", output::label(value))),
        };
        let error = match cmd.value("stream").map(settings::trim) {
            None | Some("stdout") => false,
            Some("stderr") => true,
            Some(value) => return Err(format!("Invalid --stream: {}", output::label(value))),
        };
        Ok(Self {
            plain,
            error,
            color,
        })
    }

    fn label(&self, out: &mut String, text: &str, code: u8) {
        if self.color {
            paint(out, "[", 2);
            paint(out, text, code);
            paint(out, "]", 2);
        } else {
            out.push('[');
            out.push_str(text);
            out.push(']');
        }
        out.push(' ');
    }

    fn service(&self, out: &mut String, service: &str) {
        use std::fmt::Write;
        if !self.color {
            self.label(out, service, 2);
            return;
        }
        let (base, instance) = service
            .rsplit_once('#')
            .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .map_or((service, ""), |(base, _)| {
                (
                    if base.is_empty() { service } else { base },
                    &service[base.len()..],
                )
            });
        const PALETTE: [u8; 20] = [
            33, 39, 45, 69, 75, 81, 87, 93, 99, 105, 111, 141, 147, 153, 159, 165, 171, 177, 183,
            189,
        ];
        let hash = base.encode_utf16().fold(0x811c9dc5u32, |v, ch| {
            (v ^ u32::from(ch)).wrapping_mul(0x01000193)
        });
        let code = PALETTE[hash as usize % PALETTE.len()];
        paint(out, "[", 2);
        let _ = write!(out, "\x1b[1m\x1b[38;5;{code}m{base}\x1b[0m");
        if !instance.is_empty() {
            paint(out, instance, 2);
        }
        paint(out, "]", 2);
        out.push(' ');
    }

    fn render(&self, line: &str) -> String {
        let (service, raw) = match line.split_once('|') {
            Some((left, right)) if !self.plain && !settings::trim(left).is_empty() => (
                Some(settings::trim(left)),
                right.strip_prefix(' ').unwrap_or(right),
            ),
            _ => (None, line),
        };
        let (timestamp, body) = stamp_prefix(raw);
        let mut out = String::with_capacity(line.len() + 32);
        if let Some(stamp) = timestamp {
            let mut clock = stamp[11..19].to_owned();
            if stamp.as_bytes()[19] == b'.' {
                let fraction = &stamp[20..stamp.len() - 1];
                clock.push('.');
                clock.push_str(&fraction[..fraction.len().min(3)]);
                for _ in fraction.len()..3 {
                    clock.push('0');
                }
            }
            self.label(&mut out, &clock, 2);
        }
        let record = fields::read(body);
        let level = if self.error {
            Some(Level::Error)
        } else {
            record.level
        };
        if let Some(level) = level {
            let (label, code) = level.style();
            self.label(&mut out, label, code);
        }
        if let Some(service) = service {
            self.service(&mut out, service);
        }
        if self.color
            && let Some(level @ (Level::Error | Level::Warn)) = level
            && !record.message.contains("\x1b[")
        {
            paint(&mut out, &record.message, level.style().1);
        } else {
            out.push_str(&record.message);
        }
        for (key, value) in record.fields {
            out.push(' ');
            if self.color {
                paint(&mut out, &key, 2);
            } else {
                out.push_str(&key);
            }
            out.push('=');
            out.push_str(&value);
        }
        out
    }

    fn stream(&self, mut source: impl BufRead, mut writer: impl Write) -> io::Result<ExitCode> {
        let mut buf = Vec::new();
        let mut first = true;
        loop {
            buf.clear();
            match source.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Err(_) => {
                    output::diagnostic("Could not read log input.");
                    return Ok(ExitCode::FAILURE);
                }
                Ok(_) => {}
            }
            let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let line = if first {
                line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line)
            } else {
                line
            };
            if first && line.is_empty() && buf == b"\xef\xbb\xbf" {
                break;
            }
            first = false;
            writeln!(writer, "{}", self.render(&String::from_utf8_lossy(line)))?;
            writer.flush()?;
        }
        Ok(ExitCode::SUCCESS)
    }
}

pub fn run(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["format", "stream", "no-interactive"]) {
        return None;
    }
    // An unreadable color preference cannot justify another stdin reader.
    let format = match Format::parse(cmd, settings::color().unwrap_or(false)) {
        Ok(format) => format,
        Err(message) => return Some(output::usage(false, &cmd.path, &message)),
    };
    if io::stdin().is_terminal() {
        output::diagnostic("No stdin detected. Pipe logs into this command.");
        return Some(Ok(ExitCode::FAILURE));
    }
    let input = io::stdin().lock();
    Some(if format.error {
        format.stream(input, io::stderr().lock())
    } else {
        format.stream(input, io::stdout().lock())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard() -> Format {
        Format {
            plain: false,
            error: false,
            color: false,
        }
    }

    #[test]
    fn compose_time_levels_and_sorted_fields() {
        let fmt = standard();
        assert_eq!(fmt.render(r#"api  | 2026-12-11T05:06:07.1Z {"level":40,"msg":"ready","z":1.5,"d":false,"a":1e-7,"skip":null,"time":5}"#),
            "[05:06:07.100] [WARN] [api] ready a=1e-7 d=false z=1.5");
        assert_eq!(
            fmt.render("db | 2024-01-02T03:04:05.123456Z   message"),
            "[03:04:05.123] [db]   message"
        );
        assert_eq!(
            fmt.render("db | 2024-01-02T03:04:05.Z hello"),
            "[db] 2024-01-02T03:04:05.Z hello"
        );
        assert_eq!(fmt.render("api | [warn] -42"), "[WARN] [api] -42");
        assert_eq!(fmt.render("error: --flag"), "[ERROR] --flag");
        assert_eq!(fmt.render("CRIT - ::1"), "[ERROR] ::1");
        assert_eq!(fmt.render("warningly slow"), "warningly slow");
    }

    #[test]
    fn logfmt_preserves_first_occurrence_and_caps_work() {
        let fmt = standard();
        assert_eq!(
            fmt.render(r#"severity=error lvl=warn msg="say \"hello\" \\ done" z=3 a=4 z=2"#),
            r#"[WARN] say "hello" \ done a=4 z=3"#
        );
        assert_eq!(
            fmt.render("one level=trace   two   three"),
            "[DEBUG] one two three"
        );
        assert_eq!(fmt.render("k=1 msg=hi"), "k=1 msg=hi");
        let many =
            (0..64).map(|i| format!("key{i}=1 ")).collect::<String>() + "level=error msg=late";
        assert_eq!(fmt.render(&many), many);
        let long = "x ".repeat(8192) + "level=warn msg=late";
        assert_eq!(fmt.render(&long), long);
        assert_eq!(
            fmt.render("key=🙂 level=INFO msg=\"escaped \\π"),
            "[INFO] \"escaped \\π key=🙂"
        );
    }

    #[test]
    fn terminal_color_preserves_an_existing_ansi_message() {
        let fmt = Format {
            color: true,
            ..standard()
        };
        let line = fmt.render("api#2 | [WARN] \x1b[36mhello\x1b[0m");
        assert!(line.contains("\x1b[33mWARN\x1b[0m"));
        assert!(line.contains("mapi\x1b[0m\x1b[2m#2\x1b[0m"));
        assert!(line.ends_with(" \x1b[36mhello\x1b[0m"));
        let mut bytes = Vec::new();
        fmt.stream(&b"\xef\xbb\xbf"[..], &mut bytes).unwrap();
        assert!(bytes.is_empty());
    }
}
