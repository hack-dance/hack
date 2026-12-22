//! Project form edits preserve untouched bytes. Replacing an existing
//! scalar only changes its token, including in compact and CRLF documents.
use super::*;
use serde_json::value::RawValue;

const TOGGLES: &[&str] = &[
    "internal.dns",
    "internal.tls",
    "oauth.enabled",
    "worktree.auto_branch",
    "worktree.inherit_local",
    "logs.clear_on_down",
];
const STRINGS: &[&str] = &[
    "name",
    "dev_host",
    "oauth.tld",
    "open.prefer",
    "logs.follow_backend",
    "logs.snapshot_backend",
    "logs.retention_period",
    "env.defaultOverlay",
];

pub(super) fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn host(s: &str) -> bool {
    s.len() <= 253
        && s.split('.').all(|p| {
            !p.is_empty()
                && p.len() <= 63
                && !p.starts_with('-')
                && !p.ends_with('-')
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn problem(path: &str, value: &Value) -> Option<&'static str> {
    if TOGGLES.contains(&path) {
        return (!value.is_boolean()).then_some("Choose on or off.");
    }
    let Some(s) = value.as_str().filter(|_| STRINGS.contains(&path)) else {
        return Some("This field is edited in Source.");
    };
    match path {
        "name" if !identifier(s) => Some("Use letters, digits, dots, underscores and dashes."),
        "oauth.tld" if !host(s) || s.contains('.') => Some("Use a single DNS label, such as gy."),
        "dev_host" if !host(s) || !s.contains('.') => {
            Some("Use letters, digits, dots and dashes, such as storefront.hack.")
        }
        "env.defaultOverlay"
            if !matches!(s, "base" | "default" | "none")
                && resolve::overlay(s).flatten().as_deref() != Some(s) =>
        {
            Some(
                "Use up to 128 lowercase letters, digits and dashes, or enter default for base layers.",
            )
        }
        "open.prefer" if !matches!(s, "auto" | "dev" | "alias") => {
            Some("Choose auto, dev or alias.")
        }
        "logs.follow_backend" | "logs.snapshot_backend" if !matches!(s, "compose" | "loki") => {
            Some("Choose compose or loki.")
        }
        _ => None,
    }
}

fn at<'a>(text: &'a str, path: &[&str]) -> Option<&'a str> {
    let mut token = text;
    for &part in path {
        let map = serde_json::from_str::<IndexMap<String, &RawValue>>(token).ok()?;
        token = map.get(part)?.get();
    }
    Some(token)
}
fn offset(text: &str, part: &str) -> Option<usize> {
    let start = (part.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
    (text.get(start..start + part.len())? == part).then_some(start)
}
fn line(text: &str, part: &str) -> Option<usize> {
    Some(
        1 + text[..offset(text, part)?]
            .bytes()
            .filter(|&c| c == b'\n')
            .count(),
    )
}
pub(super) fn validate(text: &str, issues: &mut Vec<Value>) {
    if syntax::issue(text).is_some() {
        return;
    }
    for &key in TOGGLES.iter().chain(STRINGS) {
        let path = key.split('.').collect::<Vec<_>>();
        if let Some(part) = at(text, &path)
            && let Ok(value) = serde_json::from_str(part)
            && let Some(message) = problem(key, &value)
        {
            issues.push(patch::invalid("1", &path, line(text, part), message));
        }
    }
    if let Ok(value) = serde_json::from_str(text)
        && legacy::validate(&value).is_err()
    {
        issues.push(patch::invalid(
            "1",
            &[],
            Some(1),
            "Check the project settings and their types.",
        ));
    }
}

pub(super) fn change(text: &str, key: &str, value: &Value) -> Result<String, Value> {
    let path = key.split('.').collect::<Vec<_>>();
    let old = at(text, &path);
    let invalid =
        |message| patch::invalid("1", &path, old.and_then(|token| line(text, token)), message);
    if let Some(message) = problem(key, value) {
        return Err(invalid(message));
    }
    if syntax::issue(text).is_some() {
        return Err(invalid("Fix the JSON in Source first."));
    }
    let result = if let Some(old) = old {
        offset(text, old).map(|start| {
            let mut next = text.to_owned();
            next.replace_range(start..start + old.len(), &value.to_string());
            next
        })
    } else {
        insert(text, &path, value)
    };
    result.ok_or_else(|| invalid("The parent field must be an object."))
}

fn insert(text: &str, path: &[&str], value: &Value) -> Option<String> {
    let mut parent = serde_json::from_str::<&RawValue>(text).ok()?.get();
    let mut parts = path;
    while parts.len() > 1 {
        if let Some(child) = at(parent, &parts[..1]) {
            parent = child;
            parts = &parts[1..];
        } else {
            break;
        }
    }
    let map = serde_json::from_str::<IndexMap<String, &RawValue>>(parent).ok()?;
    let mut item = value.clone();
    for &name in parts[1..].iter().rev() {
        item = json!({(name):item});
    }
    let at = if let Some((_, last)) = map.last() {
        offset(text, last.get())? + last.get().len()
    } else {
        offset(text, parent)? + 1
    };
    let mut next = text.to_owned();
    next.insert_str(
        at,
        &format!(
            "{}{}:{}",
            if map.is_empty() { "" } else { "," },
            json!(parts[0]),
            item
        ),
    );
    let start = text[..at].rfind('\n').map_or(0, |p| p + 1);
    let end = next[at..].find(['\n', '\r']).map_or(next.len(), |p| at + p);
    let raw = &next[start..end];
    let spaces = raw.len() - raw.trim_start_matches([' ', '\t']).len();
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let formatted = format_line(raw.trim(), spaces, eol)?;
    next.replace_range(start..end, &formatted);
    syntax::issue(&next).is_none().then_some(next)
}

/// Insertions reindent the affected line, retaining other string escapes,
/// numeric spellings and the document's original newline convention.
fn format_line(raw: &str, spaces: usize, eol: &str) -> Option<String> {
    let mut out = " ".repeat(spaces);
    let mut depth = spaces;
    let mut quoted = false;
    let mut escaped = false;
    let mut previous = None;
    let mut iter = raw.chars().peekable();
    while let Some(c) = iter.next() {
        if out.len() > 512 * 1024 {
            return None;
        }
        if quoted {
            if !escaped && c == '"' {
                quoted = false;
            }
            escaped = !escaped && c == '\\';
            out.push(c);
            previous = Some(c);
            continue;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                out.push(c);
            }
            '{' | '[' => {
                out.push(c);
                while iter.peek().is_some_and(char::is_ascii_whitespace) {
                    iter.next();
                }
                if !matches!(iter.peek(), Some('}' | ']')) {
                    depth += 2;
                    out.push_str(eol);
                    out.push_str(&" ".repeat(depth));
                }
            }
            '}' | ']' => {
                if previous.is_some() && !matches!(previous, Some('{' | '[')) {
                    depth = depth.saturating_sub(2);
                    out.push_str(eol);
                    out.push_str(&" ".repeat(depth));
                }
                out.push(c);
            }
            ':' => out.push_str(": "),
            ',' => {
                out.push(',');
                if iter.clone().any(|c| !c.is_ascii_whitespace()) {
                    out.push_str(eol);
                    out.push_str(&" ".repeat(depth));
                }
            }
            _ => out.push(c),
        }
        previous = Some(c);
    }
    (!quoted).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adding_after_a_multiline_object_keeps_the_parent_indentation() {
        let first = change("{}", "internal.tls", &json!(true)).unwrap();
        let second = change(&first, "name", &json!("site")).unwrap();
        assert_eq!(
            second,
            "{\n  \"internal\": {\n    \"tls\": true\n  },\n  \"name\": \"site\"\n}"
        );
    }
}
