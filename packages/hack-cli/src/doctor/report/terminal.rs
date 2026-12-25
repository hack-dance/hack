//! The human report for a machine on Compose. Match the reference client's
//! rows, wrapping, notes and colors. A status row never spans two lines.
mod progress;
use super::*;
use crate::{compose::plain_line, crash::recovery::Guidance, output::display};
pub(in crate::doctor) use progress::Progress;
use std::{env, io::IsTerminal};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const DIM: &str = "\x1b[2m";
const FAINT: &str = "\x1b[2;90m";
const ATTENTION: &str = "\x1b[33m";
const IDENTITY: &str = "\x1b[36m";
const SLOW_MS: u64 = 500;

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn field<'a>(row: &'a Value, name: &str) -> &'a str {
    row[name].as_str().unwrap_or_default()
}

/// Keep a fitting line's spacing. Only a longer line is split into words.
fn wrap(text: &str, width: usize) -> Vec<String> {
    if units(text) <= width {
        return vec![text.to_owned()];
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(settings::space).filter(|w| !w.is_empty()) {
        if !line.is_empty() && units(&line) + units(word) + 1 > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Notes break a word that is wider than the frame. The space before a
/// moved word stays on its line, or starts the next one if the line is full.
fn note_lines(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for (n, word) in text.split(' ').enumerate() {
        if n != 0 {
            if used >= width {
                rows.push(String::new());
                used = 0;
            }
            rows.last_mut().expect("a row").push(' ');
            used += 1;
        }
        let size = word.width();
        if size > width {
            let here = (size + used - 1) / width;
            if (size - 1) / width < here {
                rows.push(String::new());
                used = 0;
            }
            for c in word.chars() {
                let size = c.width().unwrap_or(0);
                if used + size > width {
                    rows.push(String::new());
                    used = 0;
                }
                rows.last_mut().expect("a row").push(c);
                used += size;
            }
            continue;
        }
        if used > 0 && size > 0 && used + size > width {
            rows.push(String::new());
            used = 0;
        }
        rows.last_mut().expect("a row").push_str(word);
        used += size;
    }
    rows
}

/// Continuation lines align with the text after a list marker.
fn panel_lines(line: &str, width: usize) -> Vec<String> {
    if units(line) <= width {
        return vec![line.to_owned()];
    }
    let body = line.trim_start_matches(settings::space);
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    let marker = if body.starts_with(['-', '*']) {
        1
    } else if digits > 0 && body[digits..].starts_with('.') {
        digits + 1
    } else {
        0
    };
    let content = body[marker..].trim_start_matches(settings::space);
    let bullet = if marker > 0 && content.len() < body.len() - marker {
        body.len() - content.len()
    } else {
        0
    };
    let prefix = &line[..line.len() - body.len() + bullet];
    let indent = units(prefix);
    wrap(&body[bullet..], width.saturating_sub(indent).max(20))
        .into_iter()
        .enumerate()
        .map(|(n, part)| {
            if n == 0 {
                format!("{prefix}{part}")
            } else {
                format!("{:indent$}{part}", "")
            }
        })
        .collect()
}

struct Item<'a> {
    label: &'a str,
    status: &'a str,
    meta: Option<String>,
    detail: Option<String>,
}

/// These findings carry their own instruction and follow the groups.
fn standalone(row: &Value) -> bool {
    let id = field(row, "id");
    id.starts_with("install-") || id == "host ca bundle"
}

fn issue(row: &Value) -> bool {
    let detail = field(row, "detail");
    field(row, "status") != "ok"
        && detail != "Not found (optional)"
        && !(field(row, "id") == "gateway tokens" && detail.contains("No active tokens"))
}

fn describe(issues: &[&Value]) -> String {
    let mut text = issues
        .iter()
        .take(2)
        .map(|r| format!("{}: {}", field(r, "id"), field(r, "detail")))
        .collect::<Vec<_>>()
        .join("; ");
    if issues.len() > 2 {
        text.push_str(&format!("; +{} more", issues.len() - 2));
    }
    text
}

fn group<'a>(title: &'a str, members: &[&Value]) -> Item<'a> {
    let issues = members
        .iter()
        .copied()
        .filter(|row| issue(row))
        .collect::<Vec<_>>();
    let errors = issues
        .iter()
        .filter(|r| field(r, "status") == "error")
        .count();
    let warnings = issues.len() - errors;
    let counts = [(errors, "error"), (warnings, "warning")]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, noun)| format!("{count} {noun}{}", if count == 1 { "" } else { "s" }))
        .collect::<Vec<_>>();
    Item {
        label: title,
        status: match (errors, warnings) {
            (0, 0) => "ok",
            (0, _) => "warn",
            _ => "error",
        },
        meta: Some(if counts.is_empty() {
            format!("{} checks", members.len())
        } else {
            counts.join(", ")
        }),
        detail: (!issues.is_empty()).then(|| describe(&issues)),
    }
}

struct Style {
    columns: usize,
    color: bool,
    /// Notes and progress also accept FORCE_COLOR and CI for a pipe.
    accent: bool,
    ascii: bool,
}

impl Style {
    fn read(out: &impl IsTerminal) -> Self {
        let set = |name| env::var_os(name).is_some_and(|v| !v.is_empty());
        let term = env::var_os("TERM").unwrap_or_default();
        Self {
            columns: display::columns(out),
            color: out.is_terminal() && settings::color_allowed().unwrap_or(false),
            accent: !set("NO_COLOR")
                && (set("FORCE_COLOR") || set("CI") || (out.is_terminal() && term != "dumb")),
            ascii: term == "linux",
        }
    }

    fn reading(&self) -> usize {
        self.columns.saturating_sub(2).clamp(40, 100)
    }

    fn paint(&self, text: &str, style: &str) -> String {
        if self.color && !text.is_empty() && !style.is_empty() {
            format!("{style}{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn accent(&self, text: &str, open: u8, close: u8) -> String {
        if self.accent {
            format!("\x1b[{open}m{text}\x1b[{close}m")
        } else {
            text.to_owned()
        }
    }

    fn symbol(&self, unicode: &'static str, ascii: &'static str) -> &'static str {
        if self.ascii { ascii } else { unicode }
    }

    fn done(&self) -> String {
        self.accent(self.symbol("◇", "o"), 32, 39)
    }

    fn statuses(&self, out: &mut impl Write, title: &str, items: &[Item<'_>]) -> io::Result<()> {
        writeln!(out, "\n{title}")?;
        let labels = items
            .iter()
            .map(|item| plain_line(item.label))
            .collect::<Vec<_>>();
        let max = labels.iter().map(|s| s.width()).max().unwrap_or(0);
        for (item, label) in items.iter().zip(&labels) {
            let (mark, role) = match item.status {
                "ok" => ("✓", IDENTITY),
                "warn" => ("!", ATTENTION),
                "error" => ("×", ATTENTION),
                _ => ("•", ""),
            };
            write!(out, "{}  {label}", self.paint(mark, role))?;
            if let Some(meta) = &item.meta {
                let gap = max - label.width() + 2;
                write!(out, "{:gap$}{}", "", self.paint(meta, FAINT))?;
            }
            writeln!(out)?;
            for paragraph in item.detail.iter().flat_map(|text| text.split('\n')) {
                for line in wrap(paragraph, self.reading() - 3) {
                    let line = plain_line(&format!("   {line}"));
                    writeln!(out, "{}", self.paint(&line, DIM))?;
                }
            }
        }
        Ok(())
    }

    fn panel(&self, out: &mut impl Write, title: &str, lines: &[String]) -> io::Result<()> {
        writeln!(out, "\n{title}")?;
        for line in lines
            .iter()
            .flat_map(|line| panel_lines(line, self.reading() - 2))
        {
            writeln!(out, "  {line}")?;
        }
        Ok(())
    }

    fn note(&self, out: &mut impl Write, title: &str, text: &str) -> io::Result<()> {
        let gray = |s: &str| self.accent(s, 90, 39);
        let bar = gray(self.symbol("│", "|"));
        let rule = self.symbol("─", "-");
        let lines = text
            .split('\n')
            .flat_map(|line| note_lines(line, self.columns.saturating_sub(6).max(1)))
            .collect::<Vec<_>>();
        let inner = lines
            .iter()
            .map(|s| s.width())
            .chain([title.width()])
            .max()
            .unwrap_or(0)
            + 2;
        let top = rule.repeat((inner - title.width() - 1).max(1));
        writeln!(
            out,
            "{bar}\n{}  {} {}",
            self.done(),
            self.accent(title, 0, 0),
            gray(&format!("{top}{}", self.symbol("╮", "+")))
        )?;
        writeln!(out, "{bar}  {:inner$}{bar}", "")?;
        for line in &lines {
            let gap = inner - line.width();
            writeln!(out, "{bar}  {}{:gap$}{bar}", self.accent(line, 2, 22), "")?;
        }
        writeln!(out, "{bar}  {:inner$}{bar}", "")?;
        let bottom = format!(
            "{}{}{}",
            self.symbol("├", "+"),
            rule.repeat(inner + 2),
            self.symbol("╯", "+")
        );
        writeln!(out, "{}", gray(&bottom))
    }
}

impl Audit {
    fn items(&self) -> Vec<Item<'_>> {
        let grouped = |title: &str| {
            self.rows
                .iter()
                .filter(|row| !standalone(row) && category(field(row, "id")) == title)
                .collect::<Vec<_>>()
        };
        let own = self.rows.iter().filter(|r| standalone(r)).map(|row| Item {
            label: field(row, "detail"),
            status: match field(row, "status") {
                "ok" => "info",
                status => status,
            },
            meta: None,
            detail: None,
        });
        GROUPS
            .into_iter()
            .map(|title| (title, grouped(title)))
            .filter(|(_, members)| !members.is_empty())
            .map(|(title, members)| group(title, &members))
            .chain(own)
            .collect()
    }

    fn terminal(&self, out: &mut impl Write, style: &Style) -> io::Result<()> {
        style.statuses(out, "Doctor summary", &self.items())?;
        let slow = self
            .rows
            .iter()
            .filter_map(|row| {
                let ms = row["durationMs"].as_u64().filter(|ms| *ms >= SLOW_MS)?;
                Some(format!("{} ({ms}ms)", field(row, "id")))
            })
            .collect::<Vec<_>>();
        if !slow.is_empty() {
            style.note(out, "Slow checks", &slow.join("\n"))?;
        }
        let mut guidance = Guidance::new();
        for row in self.rows.iter().filter(|r| field(r, "status") != "ok") {
            guidance.finding(field(row, "id"), field(row, "detail"));
        }
        if let Some(lines) = guidance.after_doctor() {
            style.panel(out, "Recovery workflow", &lines)?;
        }
        if self.errors > 0 {
            style.note(
                out,
                "doctor",
                "Fix the errors above, then rerun: hack doctor",
            )?;
        }
        out.flush()
    }

    /// Finish the audit of a Compose machine with no selected project.
    pub(in crate::doctor) fn outside(
        self,
        source: &str,
        reason: Option<&str>,
        json: bool,
        progress: Progress,
    ) -> io::Result<ExitCode> {
        if json {
            let mut report = json!({"engine":"compose","engine_source":source,"schema":1,
                "checks":self.rows,"summary":self.groups(true),
                "counts":{"ok":self.success,"warn":self.warnings,"error":self.errors}});
            if let Some(reason) = reason {
                report["engine_reason"] = json!(reason);
            }
            output::result(report)?;
        } else {
            progress.finish(&format!(
                "Doctor checks complete ({} checks)",
                self.rows.len()
            ))?;
            let mut out = io::stdout().lock();
            let style = Style::read(&out);
            self.terminal(&mut out, &style)?;
        }
        Ok(if self.errors > 0 {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(columns: usize) -> Style {
        Style {
            columns,
            color: false,
            accent: false,
            ascii: false,
        }
    }

    #[test]
    fn wrapped_details_keep_list_indentation_and_short_lines_keep_spacing() {
        assert_eq!(wrap("  server=/hack/a", 40), ["  server=/hack/a"]);
        assert_eq!(wrap(" one  two\nthree", 8), ["one two", "three"]);
        assert_eq!(
            panel_lines("   - alpha beta gamma delta epsilon", 24),
            ["   - alpha beta gamma", "     delta epsilon"]
        );
        assert_eq!(
            panel_lines("12. alpha beta gamma delta", 24),
            ["12. alpha beta gamma", "    delta"]
        );
        assert_eq!(
            panel_lines("-alpha beta gamma delta", 20),
            ["-alpha beta gamma", "delta"]
        );
    }

    #[test]
    fn a_wrapped_note_keeps_the_space_before_the_moved_word() {
        assert_eq!(note_lines("fix the errors", 9), ["fix the ", "errors"]);
        assert_eq!(note_lines("fix the errors", 7), ["fix the", " errors"]);
        assert_eq!(note_lines("a longest b", 4), ["a ", "long", "est ", "b"]);
        assert_eq!(note_lines("fits here", 9), ["fits here"]);
    }

    #[test]
    fn note_frame_covers_the_longest_line_and_the_title() {
        let mut out = Vec::new();
        plain(80)
            .note(&mut out, "doctor", "one\nlonger line")
            .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "│\n◇  doctor ──────╮\n│               │\n│  one          │\n│  longer line  │\n│               │\n├───────────────╯\n"
        );
    }

    #[test]
    fn group_counts_separate_optional_tools_from_failures() {
        let mut audit = Audit::default();
        let now = Instant::now();
        audit.installation("install-path", true, "Two installs.");
        audit.record("bun", now, "warn", "Not found (optional)");
        audit.record("docker", now, "error", "Not found in PATH");
        audit.record("gateway config", now, "ok", "Disabled");
        audit.record("DEV_HOST", now, "warn", "Skipped (no .hack/ found)");
        let mut out = Vec::new();
        audit.terminal(&mut out, &plain(80)).unwrap();
        let text = String::from_utf8(out).unwrap();
        for line in [
            "×  Dependencies             1 error\n   docker: Not found in PATH\n",
            "✓  Global runtime & agents  1 checks\n",
            "!  Resolver & DNS           1 warning\n",
            "!  Two installs.\n",
            "Recovery workflow\n  1. Investigate:\n     - install-path: Two installs.\n     - docker: Not found in PATH\n  2. Verify:\n     - `hack doctor`\n",
            "Fix the errors above, then rerun: hack doctor",
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
        assert!(!text.contains("bun") && !text.contains("- DEV_HOST"));
    }
}
