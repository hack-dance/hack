//! Sequential Compose dotenv assignments. The parser reports no input text,
//! including words from a failed required expansion.
use super::{LIMIT, Values, readable, syntax};
use crate::settings::{space, trim};

fn unescape(text: &str) -> Option<String> {
    let mut chars = text.chars().peekable();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c != '\\' || chars.peek().is_none() {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            '\\' => out.push('\\'),
            '$' => out.push_str("$$"),
            '0' => {
                let mut digits = String::new();
                while digits.len() < 3 && chars.peek().is_some_and(char::is_ascii_digit) {
                    digits.push(chars.next()?);
                }
                if digits.len() == 3
                    && let Ok(code) = u32::from_str_radix(&digits, 8)
                {
                    out.push(char::from_u32(code)?);
                } else {
                    out.push('\\');
                    out.push_str(&digits);
                }
            }
            c => {
                out.push('\\');
                out.push(c);
            }
        }
    }
    Some(out)
}

fn quoted<'a>(text: &'a str, lines: &mut impl Iterator<Item = &'a str>) -> Option<String> {
    let quote = text.chars().next()?;
    let mut rest = &text[1..];
    let mut out = String::new();
    loop {
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            if c == quote {
                let tail = trim(chars.as_str());
                if !tail.is_empty() && !tail.starts_with('#') {
                    return None;
                }
                return if quote == '"' {
                    unescape(&out)
                } else {
                    Some(out)
                };
            }
            if c == '\\'
                && let Some(next) = chars.next()
            {
                if next != quote {
                    out.push('\\');
                }
                out.push(next);
            } else {
                out.push(c);
            }
        }
        rest = lines.next()?;
        out.push('\n');
    }
}

fn entry(line: &str) -> Option<(&str, Option<(char, &str)>)> {
    let line = line
        .strip_prefix("export")
        .filter(|s| s.starts_with([' ', '\t']))
        .map_or(line, |s| s.trim_start_matches([' ', '\t']));
    let (key, rest) = line.split_at(syntax::identifier(line));
    if !syntax::key(key) {
        return None;
    }
    let rest = rest.trim_start_matches([' ', '\t']);
    if rest.is_empty() {
        return Some((key, None));
    }
    let op = rest.chars().next()?;
    if !matches!(op, '=' | ':') || rest.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some((key, Some((op, &rest[1..]))))
}

/// An external binding wins over a previous file assignment. A bare name
/// with no external binding leaves a prior assignment intact.
pub(super) fn parse(
    values: &mut Values,
    text: &str,
    raw: bool,
    automatic: bool,
    mut external: impl FnMut(&str) -> Option<Option<String>>,
) -> Option<()> {
    if text.len() > LIMIT || text.contains('\0') {
        return None;
    }
    let text = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n");
    let mut lines = text.split_terminator('\n');
    if lines.clone().take(4097).count() > 4096 {
        return None;
    }
    let mut remaining = 1024 * 1024usize;
    while let Some(line) = lines.next() {
        let line = line.trim_start_matches(space);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, assignment) = entry(line)?;
        if key.starts_with("HACK_") || (automatic && key.starts_with("COMPOSE_")) {
            return None;
        }
        let value = if let Some((op, rhs)) = assignment {
            if raw {
                if op != '=' {
                    return None;
                }
                rhs.to_owned()
            } else {
                let rhs = rhs.trim_start_matches([' ', '\t']);
                let mut expand = |v: &str| {
                    syntax::expand(v, |name, _| {
                        let found = external(name)?.or_else(|| values.get(name).cloned());
                        (found.is_some() || readable(name)).then_some(found)
                    })
                };
                if rhs.starts_with('\'') {
                    quoted(rhs, &mut lines)?
                } else if rhs.starts_with('"') {
                    expand(&quoted(rhs, &mut lines)?)?
                } else {
                    let v = rhs.split_once(" #").map_or(rhs, |(v, _)| v);
                    expand(v.trim_end_matches(space))?
                }
            }
        } else if let Some(v) = external(key)? {
            v
        } else if values.contains_key(key) || readable(key) {
            continue;
        } else {
            return None;
        };
        if value.contains('\0') {
            return None;
        }
        remaining = remaining.checked_sub(value.len())?;
        values.insert(key.to_owned(), value);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lookup(key: &str) -> Option<Option<String>> {
        match key {
            "EXT" => Some(Some("selected".into())),
            "HACK_PRIVATE" => None,
            _ => Some(None),
        }
    }

    #[test]
    fn ordered_entries_local_cloud_assignments_and_raw_values() {
        let mut v = Values::new();
        parse(&mut v, "\u{feff}export A=one # note\r\nB:$A\t# part\nC='a\\'b\n$A'\nD=\"\\0041\\t\\$A-$EXT\"\nAWS_REGION=test\nE=$AWS_REGION\n", false,false,lookup).unwrap();
        parse(&mut v, "A\nEXT\nF=  '$A' # part  ", true, false, lookup).unwrap();
        assert_eq!(v["A"], "one");
        assert_eq!(v["B"], "one\t# part");
        assert_eq!(v["C"], "a'b\n$A");
        assert_eq!(v["D"], "!\t$A-selected");
        assert_eq!(v["E"], "test");
        assert_eq!(v["EXT"], "selected");
        assert_eq!(v["F"], "  '$A' # part  ");
    }

    #[test]
    fn control_names_required_words_and_invalid_text_never_become_values() {
        for text in [
            "HACK_PRIVATE=value",
            "COMPOSE_PROFILES=dev",
            "Z=$HACK_PRIVATE",
            "Z=$AWS_REGION",
            "Z=${MISSING:?private}",
            "Z=\"\\0000\"",
            "Z='unterminated",
            "A=\"x\"junk",
            "X=ok\0",
            "A=B\r",
        ] {
            assert!(parse(&mut Values::new(), text, false, true, lookup).is_none());
        }
        assert!(parse(&mut Values::new(), "A: abc", true, false, lookup).is_none());
        assert!(parse(&mut Values::new(), &"\n".repeat(4097), false, false, lookup).is_none());
    }
}
