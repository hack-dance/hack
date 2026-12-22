//! Read legacy files as data. Report only counts for malformed entries.
use super::*;
use indexmap::IndexMap;

pub(super) type Values = IndexMap<String, Zeroizing<String>>;
pub(super) type Files = BTreeMap<String, Values>;

pub(crate) fn excluded(name: &str) -> bool {
    matches!(
        name,
        "state.json"
            | "example"
            | "sample"
            | "template"
            | "dist"
            | "bak"
            | "backup"
            | "old"
            | "orig"
    )
}

pub(super) fn filenames(dir: &Path) -> Outcome<(BTreeSet<String>, Vec<String>)> {
    let mut names = BTreeSet::new();
    let mut overlays = vec![];
    for entry in fs::read_dir(dir).map_err(|_| refuse())? {
        let entry = entry.map_err(|_| refuse())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| Failure::Transfer)?;
        if name == ".env"
            || name.starts_with(".env.")
            || name.starts_with("hack.env.") && name.ends_with(".yaml")
        {
            if let Some(s) = name.strip_prefix(".env.")
                && !excluded(s)
            {
                if !s.is_ascii() || s.chars().any(char::is_control) {
                    return Err(Failure::Transfer);
                }
                overlays.push(s.to_owned())
            }
            names.insert(name);
        }
    }
    overlays.sort_by(|a, b| output::locale_cmp(a, b));
    Ok((names, overlays))
}

pub(super) fn validate(dir: &Path, overlays: &[String]) -> Outcome<()> {
    let mut bad = vec![];
    let mut reserved = vec![];
    for name in overlays {
        let label = serde_json::to_string(&format!(".env.{name}")).map_err(|_| refuse())?;
        if name == "default" || name == "local" || name.ends_with(".local") {
            reserved.push(label)
        } else if resolve::overlay(name).flatten().as_deref() != Some(name) {
            if name == "base" || name == "none" {
                return Err(Failure::Transfer);
            }
            bad.push(label)
        }
    }
    if !bad.is_empty() {
        let (verb, pronoun) = if bad.len() == 1 {
            ("is", "it")
        } else {
            ("are", "them")
        };
        return Err(invalid(format!(
            "{} in {} {verb} not named like an overlay (lowercase letters, digits and single dashes). Rename {pronoun} (and select the overlay by its new name with --env) or remove {pronoun}, then retry.",
            bad.join(", "),
            dir.display()
        )));
    }
    if !reserved.is_empty() {
        return Err(invalid(format!(
            "{} would become the default or a machine-local env layer rather than an overlay. Rename it to another overlay name or remove it, then retry.",
            reserved.join(", ")
        )));
    }
    Ok(())
}

// Compose expands unquoted dollars and parses comments and escapes differently.
// Count an entire quoted block once even when it spans several lines.
pub(in crate::config::environment) fn different(text: &str) -> usize {
    let mut lines = text.split('\n');
    let mut count = 0;
    while let Some(line) = lines.next() {
        if settings::trim(line).is_empty() || settings::trim(line).starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            count += 1;
            continue;
        };
        if key.is_empty() {
            count += 1;
            continue;
        }
        let value = value.trim_start();
        let Some(quote @ ('\'' | '"')) = value.chars().next() else {
            if value.contains('$')
                || value
                    .split('#')
                    .take(value.matches('#').count())
                    .any(|s| s.ends_with(char::is_whitespace))
            {
                count += 1
            }
            continue;
        };
        let mut segment = &value[1..];
        let mut differs = false;
        'quoted: loop {
            let mut chars = segment.chars();
            while let Some(c) = chars.next() {
                if c == quote {
                    let suffix = settings::trim(chars.as_str());
                    differs |= !suffix.is_empty() && !suffix.starts_with('#');
                    break 'quoted;
                }
                if c == '\\' {
                    differs = true;
                    chars.next();
                }
                if c == '$' && quote == '"' {
                    differs = true
                }
            }
            let Some(next) = lines.next() else { break };
            segment = next
        }
        count += usize::from(differs)
    }
    count
}

fn label(count: usize, noun: &str, file: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural} in {file}")
}

pub(super) fn parse(files: &BTreeMap<String, Zeroizing<String>>) -> Outcome<Files> {
    let mut values = Files::new();
    let mut malformed = vec![];
    let mut syntax = vec![];
    for (name, text) in files {
        let entries = crate::legacy_env::parse(text).ok_or(Failure::Transfer)?;
        let invalid = entries.keys().filter(|key| !layers::variable(key)).count();
        if invalid > 0 {
            malformed.push(label(invalid, "key", name))
        }
        let different = different(text);
        if different > 0 {
            syntax.push(label(different, "line", name))
        }
        values.insert(name.to_owned(), entries);
    }
    if !malformed.is_empty() {
        return Err(invalid(format!(
            r#"env keys must match ^[A-Z_][A-Z0-9_]*$, but {} do not (for example a lowercase name or an "export " prefix). The keys are not shown because a malformed line may contain a value. Rename or remove them, then retry."#,
            malformed.join(", ")
        )));
    }
    if !syntax.is_empty() {
        return Err(invalid(format!(
            r#"Compose reads {} differently from Hack, so the migrated value would change or be lost: an unquoted " #" starts a comment, "$" outside single quotes is expanded, "\" in a quoted value is read differently, text after a closing quote is another entry, and a line without "=" still sets a key. Write each one on its own as KEY='the value Compose uses' with real line breaks and no backslashes, or remove it, then retry. The lines are not shown because they may contain values."#,
            syntax.join(", ")
        )));
    }
    Ok(values)
}

pub(super) fn changed<'a>(
    files: &'a Files,
    name: &'a str,
) -> impl Iterator<Item = (&'a String, &'a Zeroizing<String>)> {
    files.get(name).into_iter().flatten().filter(move |(k, v)| {
        name == ".env" || files.get(".env").and_then(|m| m.get(*k)) != Some(*v)
    })
}
