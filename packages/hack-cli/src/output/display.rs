//! Text tables use the same UTF-16 padding, including the final column,
//! as the public display helper. Keep service summaries on their own format.
use std::io::{self, IsTerminal, Write};

fn width(value: &str) -> usize {
    value.encode_utf16().count()
}

/// The project and task inspectors share a simple two-column layout.
/// Empty values retain their padding. A cell can never add another row.
pub fn kv(title: &str, entries: &[(&str, &str)]) -> io::Result<()> {
    write_kv(io::stdout().lock(), title, entries)
}
pub(crate) fn write_kv(
    mut out: impl Write,
    title: &str,
    entries: &[(&str, &str)],
) -> io::Result<()> {
    let max = entries.iter().map(|(key, _)| width(key)).max().unwrap_or(0);
    writeln!(out)?;
    if !title.is_empty() {
        writeln!(out, "{title}")?;
    }
    for (key, value) in entries {
        writeln!(
            out,
            "{key}{:gap$}  {}",
            "",
            value.replace(['\t', '\n'], " "),
            gap = max - width(key)
        )?;
    }
    out.flush()
}

/// Keep each command on its own wrapped line, including on a narrow tty.
pub fn commands(title: &str, lines: &[&str]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let width = columns(&out);
    writeln!(out, "\n{title}")?;
    for line in lines {
        wrapped(&mut out, line, width)?;
    }
    out.flush()
}

pub(crate) fn columns(out: &impl IsTerminal) -> usize {
    out.is_terminal()
        .then(crossterm::terminal::size)
        .and_then(Result::ok)
        .map(|(cols, _)| usize::from(cols))
        .filter(|w| *w > 0)
        .unwrap_or(80)
}

pub(crate) fn panel(
    out: &mut (impl Write + ?Sized),
    title: &str,
    message: &str,
    columns: usize,
) -> io::Result<()> {
    writeln!(out, "\n{title}")?;
    wrapped(out, message, columns)
}

pub(crate) fn wrapped(
    out: &mut (impl Write + ?Sized),
    message: &str,
    columns: usize,
) -> io::Result<()> {
    indented(out, message, columns, "  ")
}

pub(crate) fn indented(
    out: &mut (impl Write + ?Sized),
    message: &str,
    columns: usize,
    indent: &str,
) -> io::Result<()> {
    let limit = columns
        .saturating_sub(2)
        .clamp(40, 100)
        .saturating_sub(width(indent))
        .max(20);
    let mut used = 0;
    for word in message.split_whitespace() {
        let count = width(word);
        if used != 0 && used + 1 + count > limit {
            writeln!(out)?;
            used = 0;
        }
        let gap = if used == 0 { indent } else { " " };
        write!(out, "{gap}{word}")?;
        used += usize::from(used != 0) + count;
    }
    writeln!(out)
}

pub fn table<const N: usize>(
    header: [&str; N],
    rows: &[[&str; N]],
    notice: Option<(&str, &str)>,
    color: bool,
) -> io::Result<()> {
    let mut out = io::stdout().lock();
    if let Some((title, message)) = notice {
        let columns = columns(&out);
        panel(&mut out, title, message, columns)?;
    }
    write_table(&mut out, header, rows, color)
}

pub fn write_table<const N: usize>(
    mut out: impl Write,
    header: [&str; N],
    rows: &[[&str; N]],
    color: bool,
) -> io::Result<()> {
    let mut widths = header.map(width);
    for cells in rows {
        for (max, cell) in widths.iter_mut().zip(cells) {
            *max = (*max).max(width(cell));
        }
    }
    let row = |out: &mut dyn Write, cells: &[&str; N]| -> io::Result<()> {
        for (index, cell) in cells.iter().enumerate() {
            if index != 0 {
                out.write_all(b"  ")?;
            }
            write!(out, "{cell}{:n$}", "", n = widths[index] - width(cell))?;
        }
        Ok(())
    };
    if color {
        out.write_all(b"\x1b[1m")?;
    }
    row(&mut out, &header)?;
    if color {
        out.write_all(b"\x1b[0m")?;
    }
    writeln!(out)?;
    writeln!(out, "{}", widths.map(|w| "-".repeat(w.max(1))).join("  "))?;
    for cells in rows {
        row(&mut out, cells)?;
        writeln!(out)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    #[test]
    fn narrow_notice_wraps_with_the_panel_indent() {
        let mut out = Vec::new();
        super::panel(
            &mut out,
            "Always-on",
            "Always-on is paused for all projects. Resume with: hack autostart resume",
            40,
        )
        .unwrap();
        assert_eq!(out,b"\nAlways-on\n  Always-on is paused for all projects.\n  Resume with: hack autostart resume\n");
    }
}
