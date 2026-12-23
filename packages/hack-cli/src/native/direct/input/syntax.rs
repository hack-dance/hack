//! Compose interpolation with a caller-owned lookup. Only the chosen operator
//! word is evaluated. Names in an unused default must not acquire a value.
const LIMIT: usize = 256 * 1024;

pub(super) fn identifier(text: &str) -> usize {
    text.bytes()
        .enumerate()
        .take_while(|(i, b)| {
            b.is_ascii_alphabetic() || *b == b'_' || (*i > 0 && b.is_ascii_digit())
        })
        .count()
}
pub(super) fn key(text: &str) -> bool {
    !text.is_empty() && identifier(text) == text.len()
}

/// Include names in unselected words without acquiring those sources.
pub(super) fn references(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        loop {
            let (_, tail) = text.split_once('$')?;
            if let Some(rest) = tail.strip_prefix('$') {
                text = rest;
                continue;
            }
            text = tail.strip_prefix('{').unwrap_or(tail);
            let size = identifier(text);
            if size != 0 {
                return Some(&text[..size]);
            }
        }
    })
}

fn closing(text: &str, depth: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut count = 1;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"$$") {
            i += 2;
            continue;
        }
        if bytes[i..].starts_with(b"${") {
            count += 1;
            if depth + count > 4 {
                return None;
            }
            i += 2;
            continue;
        }
        if bytes[i] == b'}' {
            count -= 1;
            if count == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

pub(super) fn expand(
    text: &str,
    mut lookup: impl FnMut(&str, bool) -> Option<Option<String>>,
) -> Option<String> {
    let mut remaining = LIMIT;
    evaluate(text, 0, &mut remaining, &mut lookup)
}

fn evaluate(
    mut text: &str,
    depth: usize,
    remaining: &mut usize,
    lookup: &mut impl FnMut(&str, bool) -> Option<Option<String>>,
) -> Option<String> {
    if depth > 4 || text.len() > LIMIT || text.contains('\0') {
        return None;
    }
    let mut out = String::new();
    while let Some((head, tail)) = text.split_once('$') {
        *remaining = remaining.checked_sub(head.len())?;
        out.push_str(head);
        text = tail;
        let value = if let Some(after) = tail.strip_prefix('$') {
            text = after;
            "$".into()
        } else if let Some(body) = tail.strip_prefix('{') {
            if depth >= 4 {
                return None;
            }
            let end = closing(body, depth)?;
            text = &body[end + 1..];
            let body = &body[..end];
            let (key, suffix) = body.split_at(identifier(body));
            if key.is_empty() {
                return None;
            }
            let value = lookup(key, suffix.is_empty())?;
            if suffix.is_empty() {
                value.unwrap_or_default()
            } else {
                let op = suffix.trim_start_matches(':');
                if suffix.len() - op.len() > 1 {
                    return None;
                }
                let kind = *op.as_bytes().first()?;
                let present = value
                    .as_ref()
                    .is_some_and(|s| suffix == op || !s.is_empty());
                match (kind, present) {
                    (b'?', false) => return None,
                    (b'-', false) | (b'+', true) => {
                        evaluate(&op[1..], depth + 1, remaining, lookup)?
                    }
                    (b'+', false) => String::new(),
                    (b'-' | b'?', true) => value?,
                    _ => return None,
                }
            }
        } else {
            let n = identifier(tail);
            if n == 0 {
                "$".into()
            } else {
                let (name, after) = tail.split_at(n);
                text = after;
                lookup(name, true)?.unwrap_or_default()
            }
        };
        if value.contains('\0') {
            return None;
        }
        *remaining = remaining.checked_sub(value.len())?;
        out.push_str(&value);
    }
    *remaining = remaining.checked_sub(text.len())?;
    out.push_str(text);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_operators_distinguish_empty_absent_and_unread_branches() {
        let lookup = |s: &str, _| {
            Some(match s {
                "A" => Some(String::new()),
                "B" => Some("é".into()),
                "C" => None,
                _ => panic!("unused lookup"),
            })
        };
        let text = r"${A-no}:${A:-yes}:${B:+$B}:${C+${NEVER}}:${C-${B?}}:$$B";
        assert_eq!(expand(text, lookup).unwrap(), ":yes:é::é:$B");
        assert!(expand("${A:?required}", lookup).is_none());
        assert!(expand("${A?required}", lookup).is_some());
        assert!(expand("${C-${C-${C-${C-${C}}}}}", lookup).is_none());
        assert!(expand("${A::?}", lookup).is_none());
        assert!(expand("$B", |_, _| Some(Some("x".repeat(LIMIT + 1)))).is_none());
        assert!(expand("$B", |_, _| Some(Some("abc\0".into()))).is_none());
    }
}
