//! Keep unrelated TOML byte-for-byte. Candidate edits must reparse into
//! exactly the intended document, including neighbouring and nested tables.
use super::{Action, Change, Outcome};
use ::toml::{Table, Value};

const INVALID: &str = "Invalid Codex MCP configuration";
const LAYOUT: &str = "Cannot safely remove this Codex MCP layout";
const MANUAL: &str = "Existing Codex entry kept unchanged. To raise its tool limit, add tool_timeout_sec = 660 under [mcp_servers.hack] manually.";

fn parse(text: &str) -> Result<Table, &'static str> {
    let root: Table = ::toml::from_str(text).map_err(|_| "Invalid Codex configuration TOML")?;
    if root.get("mcp_servers").is_some_and(|v| !v.is_table()) {
        return Err("Invalid Codex MCP server table");
    }
    Ok(root)
}

fn hack(root: &Table) -> Option<&Value> {
    root.get("mcp_servers")?.as_table()?.get("hack")
}

fn header(line: &str) -> bool {
    line.trim_start().starts_with('[')
        && line.rsplit_once(']').is_some_and(|(_, rest)| {
            let tail = rest.trim_start();
            tail.is_empty() || tail.starts_with('#')
        })
}

fn without(text: &str) -> Result<String, &'static str> {
    let mut kept = vec![];
    let mut trivia = vec![];
    let mut discard = false;
    for line in text.split('\n') {
        if header(line) {
            let section = parse(line.trim_end_matches('\r'))
                .map_err(|_| "Cannot safely locate Codex MCP tables")?;
            let next = hack(&section).is_some();
            if discard && !next {
                kept.append(&mut trivia);
            }
            trivia.clear();
            discard = next;
        }
        if !discard {
            kept.push(line);
        } else if line.trim().is_empty() || line.trim_start().starts_with('#') {
            trivia.push(line);
        } else {
            trivia.clear();
        }
    }
    kept.append(&mut trivia);
    Ok(kept.join("\n"))
}

fn timeout(text: &str, expected: &Table, setting: &str) -> Option<String> {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut offset = 0;
    let mut found = false;
    for line in text.split_inclusive('\n').chain(std::iter::once("")) {
        if header(line) || line.is_empty() {
            if found {
                let (before, after) = text.split_at(offset);
                let join = if before.ends_with('\n') { "" } else { newline };
                let next = format!("{before}{join}{setting}{newline}{after}");
                if parse(&next).as_ref() == Ok(expected) {
                    return Some(next);
                }
            }
            found = parse(line)
                .ok()
                .and_then(|root| hack(&root)?.as_table().map(Table::is_empty))
                == Some(true);
        }
        offset += line.len();
    }
    None
}

pub(super) fn edit(text: &str, action: Action, template: &str, bundle: bool) -> Change {
    let mut expected =
        parse(text).map_err(|e| if action == Action::Remove { e } else { INVALID })?;
    let present = hack(&expected).is_some();
    match action {
        Action::Check => return Ok(Outcome::Check(present)),
        Action::Remove if !present => return Ok(Outcome::Same(None)),
        Action::Remove => {
            expected
                .get_mut("mcp_servers")
                .and_then(Value::as_table_mut)
                .ok_or(INVALID)?
                .remove("hack");
            let next = without(text)?;
            let mut actual = parse(&next).map_err(|_| LAYOUT)?;
            actual
                .entry("mcp_servers")
                .or_insert_with(|| Value::Table(Table::new()));
            return if expected == actual {
                Ok(Outcome::Write(next))
            } else {
                Err(LAYOUT)
            };
        }
        Action::Install => (),
    }
    let default = parse(template)?;
    let entry = hack(&default).ok_or(INVALID)?;
    if bundle {
        return replace(text, expected, entry);
    }
    let servers = expected
        .entry("mcp_servers")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .ok_or(INVALID)?;
    if let Some(current) = servers.get_mut("hack") {
        let Some(table) = current.as_table_mut() else {
            return Ok(Outcome::Same(None));
        };
        if table.contains_key("tool_timeout_sec") {
            return Ok(Outcome::Same(None));
        }
        let value = entry
            .get("tool_timeout_sec")
            .and_then(Value::as_integer)
            .ok_or(INVALID)?;
        table.insert("tool_timeout_sec".into(), Value::Integer(value));
        return Ok(
            match timeout(text, &expected, &format!("tool_timeout_sec = {value}")) {
                Some(next) => Outcome::Write(next),
                None => Outcome::Same(Some(MANUAL)),
            },
        );
    }
    servers.insert("hack".into(), entry.clone());
    let prefix = text.trim_end();
    let gap = if prefix.is_empty() { "" } else { "\n\n" };
    let next = format!("{prefix}{gap}{template}\n");
    if parse(&next).as_ref() != Ok(&expected) {
        return Err("Cannot safely update this Codex MCP layout");
    }
    Ok(Outcome::Write(next))
}

const UPDATE: &str = "Cannot safely update this Codex MCP layout";

fn quoted(text: &str) -> Result<String, &'static str> {
    serde_json::to_string(text).map_err(|_| INVALID)
}

fn value(item: &Value) -> Result<String, &'static str> {
    Ok(match item {
        Value::String(text) => quoted(text)?,
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(value)
                .collect::<Result<Vec<_>, _>>()?
                .join(", ")
        ),
        Value::Table(items) => format!(
            "{{ {} }}",
            items
                .iter()
                .map(|(k, v)| Ok(format!("{} = {}", quoted(k)?, value(v)?)))
                .collect::<Result<Vec<_>, &str>>()?
                .join(", ")
        ),
        Value::Boolean(v) => v.to_string(),
        Value::Integer(v) => v.to_string(),
        Value::Float(v) if v.is_finite() => format!("{v:?}"),
        Value::Datetime(v) => v.to_string(),
        _ => return Err(UPDATE),
    })
}

fn render(entry: &Table) -> Result<String, &'static str> {
    let mut out = String::from("[mcp_servers.hack]");
    let standard = ["command", "args", "env", "tool_timeout_sec"];
    for key in standard.into_iter().chain(
        entry
            .keys()
            .map(String::as_str)
            .filter(|key| !standard.contains(key)),
    ) {
        if let Some(item) = entry.get(key) {
            out.push_str(&format!("\n{} = {}", quoted(key)?, value(item)?));
        }
    }
    Ok(out)
}

pub(super) fn snippet(
    launch: &super::bundle::Launch,
    template: &str,
) -> Result<String, &'static str> {
    let mut root = parse(template)?;
    let entry = root
        .get_mut("mcp_servers")
        .and_then(|v| v.get_mut("hack"))
        .and_then(Value::as_table_mut)
        .ok_or(INVALID)?;
    entry.insert("command".into(), Value::String(launch.command.clone()));
    entry.insert(
        "args".into(),
        Value::Array(launch.args.iter().cloned().map(Value::String).collect()),
    );
    entry.insert(
        "env".into(),
        Value::Table(
            launch
                .env
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        ),
    );
    render(entry)
}

fn replace(text: &str, mut expected: Table, desired: &Value) -> Change {
    let invalid = "Cannot replace a non-stdio Hack MCP configuration";
    let mut entry = match hack(&expected) {
        None => Table::new(),
        Some(Value::Table(old)) if !old.contains_key("url") => old.clone(),
        _ => return Err(invalid),
    };
    for (name, value) in desired.as_table().ok_or(INVALID)? {
        if name == "env" {
            let env = entry
                .entry("env")
                .or_insert_with(|| Value::Table(Table::new()))
                .as_table_mut()
                .ok_or("Invalid Hack MCP environment table")?;
            env.extend(value.as_table().ok_or(INVALID)?.clone());
        } else if name != "tool_timeout_sec" || !entry.contains_key(name) {
            entry.insert(name.clone(), value.clone());
        }
    }
    if hack(&expected).and_then(Value::as_table) == Some(&entry) {
        return Ok(Outcome::Same(None));
    }
    let kept = without(text)?;
    let prefix = kept.trim_end();
    let gap = if prefix.is_empty() { "" } else { "\n\n" };
    let next = format!("{prefix}{gap}{}\n", render(&entry)?);
    expected
        .entry("mcp_servers")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .ok_or(INVALID)?
        .insert("hack".into(), Value::Table(entry));
    if parse(&next).as_ref() != Ok(&expected) {
        return Err(UPDATE);
    }
    Ok(Outcome::Write(next))
}
