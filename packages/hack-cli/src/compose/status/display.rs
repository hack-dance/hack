use super::{Item, Row, Waiting, field, io};
use std::{collections::HashMap, io::Write};
use unicode_width::UnicodeWidthStr;

/// Only render plain, single-line values from an external engine. Neither
/// terminal escape sequences nor control strings are table contents.
pub(super) fn plain(input: &str) -> String {
    #[derive(Default)]
    struct Text {
        value: String,
        br: bool,
    }
    impl vte::Perform for Text {
        fn print(&mut self, c: char) {
            match c {
                '\r' | '\n' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                    if !self.br {
                        self.value.push(' ');
                    }
                    self.br = true;
                }
                '\t' => {
                    self.value.push(' ');
                    self.br = false;
                }
                c if c.is_control()
                    || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') => {}
                _ => {
                    self.br = false;
                    self.value.push(c);
                }
            }
        }
        fn execute(&mut self, byte: u8) {
            self.print(char::from(byte));
        }
    }
    if input.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return input.into();
    }
    let mut text = Text::default();
    vte::Parser::new().advance(&mut text, input.as_bytes());
    text.value
}

fn exit_code(row: &Row) -> Option<String> {
    let value = match row.get("ExitCode")? {
        Item::Number(n) => n.as_i64()?,
        Item::Text(s) => {
            let s = crate::settings::trim(s);
            let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
            let digits = &digits[..digits.bytes().take_while(u8::is_ascii_digit).count()];
            let v = digits.parse::<i64>().ok()?;
            if s.starts_with('-') { -v } else { v }
        }
        _ => return None,
    };
    Some(value.to_string())
}

type Addresses = std::collections::BTreeMap<String, Vec<String>>;
fn address(addresses: Option<&Addresses>, name: &str, wide: bool) -> String {
    match addresses.and_then(|a| a.get(name)).map(Vec::as_slice) {
        Some([first, rest @ ..]) if !wide && !rest.is_empty() => format!("{first} +{}", rest.len()),
        None | Some([]) => "no address".into(),
        Some(origins) => origins.join(", "),
    }
}
fn cells(
    items: &[Row],
    waiting: &Waiting,
    wide: bool,
    remotes: &[crate::compose::remotes::Report],
    addresses: Option<&Addresses>,
) -> (Vec<Vec<String>>, usize) {
    let mut head = if remotes.is_empty() {
        vec!["SERVICE", "ADDRESS", "STATE"]
    } else {
        vec!["SERVICE", "KIND", "USE", "POINTS AT", "VIA", "STATE"]
    };
    if wide {
        head.extend(["CONTAINER", "EXIT CODE", "PORTS"]);
    }
    let mut rows = vec![head.into_iter().map(str::to_owned).collect()];
    let service = |row: &Row| field(row, "Service").unwrap_or("-").to_owned();
    let mut totals = HashMap::new();
    for row in items {
        totals.entry(service(row)).or_insert((0, 0)).0 += 1;
    }
    for row in items {
        let name = service(row);
        let (count, n) = totals.get_mut(&name).expect("counted service");
        *n += 1;
        let mut label = plain(&name);
        if *count > 1 {
            label = format!("{label} ({n}/{count})");
        }
        let state = field(row, "State").unwrap_or_default().to_lowercase();
        let code = (state == "exited").then(|| exit_code(row)).flatten();
        let health = field(row, "Health").unwrap_or_default().to_lowercase();
        let state = match state.as_str() {
            "" => "unknown".to_owned(),
            "exited" if code.is_some() => {
                format!("exited ({})", code.as_deref().unwrap_or_default())
            }
            "running" if !health.is_empty() && health != "none" => health,
            "created" if waiting.contains_key(&name) => {
                format!("created (waiting for {})", waiting[&name].join(", "))
            }
            _ => state,
        };
        let mut cells = if remotes.is_empty() {
            vec![label, address(addresses, &name, wide), plain(&state)]
        } else {
            vec![
                label,
                "local".into(),
                "-".into(),
                if wide { String::new() } else { "-".into() },
                "-".into(),
                plain(&state),
            ]
        };
        if wide {
            cells.extend([
                plain(field(row, "Name").unwrap_or("-")),
                code.unwrap_or_else(|| "-".into()),
                plain(field(row, "Ports").unwrap_or("-")),
            ]);
        }
        rows.push(cells);
    }
    for item in remotes {
        let mut row = vec![
            item.service.clone(),
            "remote".into(),
            item.target().into(),
            item.address(),
            item.via().unwrap_or("-").into(),
            item.state().into(),
        ];
        if wide {
            row.extend(["-".into(), "-".into(), "-".into()])
        }
        rows.push(row);
    }
    (rows, totals.len() + remotes.len())
}

pub(super) fn table(
    out: &mut dyn Write,
    status: &super::Status,
    wide: bool,
    color: bool,
) -> io::Result<()> {
    let (rows, count) = cells(&status.items, &status.waiting, wide, &status.remotes, None);
    print(
        out,
        rows,
        count,
        color,
        status.remotes.is_empty(),
        status.env.as_ref(),
    )
}

/// An adopted service has no recreated Compose project or published-port
/// listing. Use the same service labels, widths and terminal sanitation.
pub(crate) fn retained<'a>(
    out: &mut dyn Write,
    wide: bool,
    color: bool,
    addresses: Option<&Addresses>,
    values: impl Iterator<Item = (&'a str, &'a str, &'a str, Option<i64>)>,
) -> io::Result<()> {
    let items = values
        .map(|(name, state, container, code)| {
            let mut row = Row::new();
            for (k, v) in [("Service", name), ("State", state), ("Name", container)] {
                row.insert(k.into(), Item::Text(v.into()));
            }
            if let Some(code) = code {
                row.insert("ExitCode".into(), Item::Number(code.into()));
            }
            row
        })
        .collect::<Vec<_>>();
    let (rows, count) = cells(&items, &Waiting::new(), wide, &[], addresses);
    print(out, rows, count, color, true, None)
}
fn print(
    out: &mut dyn Write,
    rows: Vec<Vec<String>>,
    count: usize,
    color: bool,
    local: bool,
    env: Option<&super::Report>,
) -> io::Result<()> {
    let widths = (0..rows[0].len())
        .map(|col| {
            rows.iter()
                .map(|row| row[col].width())
                .max()
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    let (dim, reset) = if color {
        ("\x1b[2;90m", "\x1b[0m")
    } else {
        ("", "")
    };
    for (r, row) in rows.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            if (r == 0 || (local && c == 1)) && !value.is_empty() {
                write!(out, "{dim}{value}{reset}")?;
            } else {
                write!(out, "{value}")?;
            }
            if c + 1 < widths.len() {
                write!(out, "{:width$}", "", width = 2 + widths[c] - value.width())?;
            }
        }
        writeln!(out)?;
    }
    let noun = if count == 1 { "service" } else { "services" };
    writeln!(out, "\n{dim}{count} {noun}{reset}")?;
    if count == 0 {
        writeln!(out, "{dim}nothing running. try: hack up{reset}")?;
    }
    if let Some(env) = env
        && let Some(command) = &env.apply_command
    {
        let changed = if env.stale_services.is_empty() {
            format!(
                "env sources changed since this instance started ({})",
                env.modified_sources.join(", ")
            )
        } else {
            format!(
                "env changed since this instance started ({})",
                env.stale_services.join(", ")
            )
        };
        writeln!(
            out,
            "{dim}{}. apply with: {command}{reset}",
            changed.to_lowercase()
        )?;
    }
    out.flush()
}

#[test]
fn controls_are_never_table_markup() {
    assert_eq!(
        plain("ab\x1b[31mc\x1b[0m\r\n\u{202e}ok\x1b]52;x;data\x07"),
        "abc ok"
    );
}
