use super::{Status, value};
use crate::output::{display, label};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
};

fn section(out: &mut impl Write, title: &str, color: bool) -> io::Result<()> {
    if color {
        writeln!(out, "\n\x1b[1m\x1b[35m{title}\x1b[0m")
    } else {
        writeln!(out, "\n{title}")
    }
}

fn panel_line(out: &mut impl Write, text: &str, width: usize) -> io::Result<()> {
    let text = label(text);
    if text.encode_utf16().count() <= width.saturating_sub(2).clamp(40, 100) - 2 {
        writeln!(out, "  {text}")
    } else {
        display::wrapped(out, &text, width)
    }
}

fn table(out: &mut impl Write, group: &Value, fields: [&str; 4], color: bool) -> io::Result<()> {
    let rows: Vec<_> = group
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| fields.map(|key| label(value(row, key))))
        .collect();
    let header = fields.map(str::to_ascii_uppercase);
    let cells: Vec<_> = rows
        .iter()
        .map(|row| row.each_ref().map(String::as_str))
        .collect();
    display::write_table(out, header.each_ref().map(String::as_str), &cells, color)
}

fn services(out: &mut impl Write, group: &Value, color: bool) -> io::Result<()> {
    if group["enabled"] == false {
        return writeln!(
            out,
            "{} Turn it on with: hack global up --logging",
            label(group["error"].as_str().unwrap_or("Off (opt-in)."))
        );
    }
    if let Some(message) = group["error"].as_str() {
        return writeln!(out, "{}", label(message));
    }
    table(
        out,
        &group["services"],
        ["service", "name", "status", "ports"],
        color,
    )
}

pub(super) fn render(
    mut out: &mut dyn Write,
    status: &Status,
    config: &Path,
    color: bool,
) -> io::Result<()> {
    let width = display::columns(&io::stdout());
    section(&mut out, "Caddy", color)?;
    services(&mut out, &status.caddy, color)?;
    if let Some(issues) = status.proxy["issues"]
        .as_array()
        .filter(|rows| !rows.is_empty())
    {
        writeln!(out, "\nProxy network")?;
        for issue in issues {
            panel_line(&mut out, value(issue, "message"), width)?;
        }
        panel_line(
            &mut out,
            "Fix: hack global up (recreates the proxy stack)",
            width,
        )?;
    }
    section(&mut out, "Logging", color)?;
    services(&mut out, &status.logging, color)?;
    section(&mut out, "Networks", color)?;
    if let Some(networks) = &status.networks {
        table(
            &mut out,
            &networks["networks"],
            ["name", "id", "driver", "scope"],
            color,
        )?;
    } else {
        writeln!(out, "Failed to list docker networks")?;
    }
    section(&mut out, "Gateway", color)?;
    let fields = super::inactive(config).map(|(key, value)| {
        (
            key,
            value
                .as_str()
                .map(label)
                .unwrap_or_else(|| value.to_string()),
        )
    });
    display::write_kv(
        &mut out,
        "",
        &fields.each_ref().map(|(key, s)| (*key, s.as_str())),
    )?;
    writeln!(out, "\nGateway tokens")?;
    panel_line(&mut out, "List: hack x gateway token-list", width)?;
    panel_line(
        &mut out,
        "Revoke: hack x gateway token-revoke <token-id>",
        width,
    )?;

    if let Some(dns) = &status.dns {
        section(&mut out, "Host DNS", color)?;
        writeln!(out, "\nLinux DNS ({})", label(value(dns, "resolver")))?;
        let mut message = value(dns, "message").to_owned();
        if let Some(code) = dns["code"].as_str() {
            message.push_str(&format!(" (code={code})"));
        }
        panel_line(&mut out, &message, width)?;
        for fix in dns["fix"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            panel_line(&mut out, &format!("fix: {fix}"), width)?;
        }
    }
    out.flush()
}
