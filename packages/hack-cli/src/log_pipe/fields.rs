//! Pretty logs accept a flat JSON record, logfmt, or a leading severity.
//! Unrecognized input passes through verbatim. The logfmt scanner has a
//! bounded key count and visits quoted values only once.
use super::Level;
use crate::settings;
use serde_json::Value;
use std::{borrow::Cow, collections::BTreeMap};

const LEVEL_KEYS: [&str; 3] = ["level", "lvl", "severity"];
const MESSAGE_KEYS: [&str; 2] = ["msg", "message"];

pub(super) struct Record<'a> {
    pub level: Option<Level>,
    pub message: Cow<'a, str>,
    pub fields: Vec<(String, String)>,
}

fn omit(key: &str) -> bool {
    LEVEL_KEYS.contains(&key)
        || MESSAGE_KEYS.contains(&key)
        || matches!(key, "ts" | "time" | "timestamp" | "__proto__")
}

fn number(n: f64) -> String {
    if n == 0. {
        return "0".to_owned();
    }
    if (1e-6..1e21).contains(&n.abs()) {
        return n.to_string();
    }
    let raw = format!("{n:e}");
    if n.abs() >= 1e21 {
        raw.replace('e', "e+")
    } else {
        raw
    }
}

fn json(body: &str) -> Option<Record<'_>> {
    let trimmed = settings::trim(body);
    if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
        return None;
    }
    let Value::Object(mut doc) = serde_json::from_str(trimmed).ok()? else {
        return None;
    };
    let level = LEVEL_KEYS.into_iter().find_map(|key| match doc.get(key)? {
        Value::String(s) => Some(Level::parse(s)),
        Value::Number(n) => Some(match n.as_f64()? {
            n if n >= 50. => Level::Error,
            n if n >= 40. => Level::Warn,
            n if n >= 30. => Level::Info,
            _ => Level::Debug,
        }),
        _ => None,
    });
    let message = MESSAGE_KEYS
        .into_iter()
        .find_map(|key| match doc.remove(key)? {
            Value::String(s) => Some(Cow::Owned(s)),
            _ => None,
        })
        .unwrap_or(Cow::Borrowed(body));
    let mut fields: Vec<_> = doc
        .into_iter()
        .filter(|(k, _)| !omit(k))
        .filter_map(|(key, v)| {
            Some((
                key,
                match v {
                    Value::String(s) => s,
                    Value::Bool(b) => b.to_string(),
                    Value::Number(n) => number(n.as_f64()?),
                    _ => return None,
                },
            ))
        })
        .collect();
    fields.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    Some(Record {
        level,
        message,
        fields,
    })
}

fn plain(body: &str) -> Record<'_> {
    let unchanged = Record {
        level: None,
        message: body.into(),
        fields: Vec::new(),
    };
    let (label, tail) = if let Some(rest) = body.strip_prefix('[') {
        let Some((label, tail)) = rest.split_once(']') else {
            return unchanged;
        };
        (label, tail)
    } else {
        let Some(at) = body
            .find(|c: char| c == ':' || c == '\u{feff}' || (c != '\u{85}' && c.is_whitespace()))
        else {
            return unchanged;
        };
        body.split_at(at)
    };
    if label.len() > 8
        || !matches!(
            label.to_ascii_lowercase().as_str(),
            "trace"
                | "debug"
                | "info"
                | "notice"
                | "warn"
                | "warning"
                | "error"
                | "err"
                | "fatal"
                | "crit"
                | "critical"
                | "panic"
        )
    {
        return unchanged;
    }
    let whitespace = |c| c == '\u{feff}' || (c != '\u{85}' && char::is_whitespace(c));
    let mut msg = tail
        .strip_prefix(':')
        .unwrap_or(tail)
        .trim_start_matches(whitespace);
    if let Some(rest) = msg.strip_prefix('-')
        && rest.starts_with(whitespace)
    {
        msg = rest.trim_start_matches(whitespace);
    }
    Record {
        level: Some(Level::parse(label)),
        message: msg.into(),
        fields: Vec::new(),
    }
}

struct Pair<'a> {
    raw: &'a str,
    start: usize,
    end: usize,
}
impl Pair<'_> {
    fn value(&self) -> String {
        let Some(inner) = self.raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
            return self.raw.into();
        };
        let mut value = String::new();
        let mut chars = inner.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' && matches!(chars.peek(), Some('"' | '\\')) {
                if let Some(escaped) = chars.next() {
                    value.push(escaped);
                }
            } else {
                value.push(ch);
            }
        }
        value
    }
}

fn pairs(body: &str) -> BTreeMap<&str, Pair<'_>> {
    let mut map = BTreeMap::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    let space = |c| matches!(c, b' ' | b'\t');
    while i < bytes.len() && map.len() < 64 {
        if space(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !space(bytes[i]) && bytes[i] != b'=' {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        let key = &body[start..i];
        i += 1;
        let begin = i;
        if bytes.get(i) == Some(&b'"') {
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => {
                        i += 1;
                        break;
                    }
                    b'\\' => i = (i + 2).min(bytes.len()),
                    _ => i += 1,
                }
            }
        } else {
            while i < bytes.len() && !space(bytes[i]) {
                i += 1;
            }
        }
        // The scanner stops only at ASCII delimiters or end of input.
        if key
            .as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
            && key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        {
            map.entry(key).or_insert(Pair {
                raw: &body[begin..i],
                start,
                end: i,
            });
        }
        while i < bytes.len() && !space(bytes[i]) {
            i += 1;
        }
    }
    map
}

fn logfmt(body: &str) -> Option<Record<'_>> {
    if !body.contains('=') || body.encode_utf16().take(16385).count() > 16384 {
        return None;
    }
    let pairs = pairs(body);
    let pair = LEVEL_KEYS.into_iter().find_map(|key| pairs.get(key))?;
    let level = pair.value();
    if level.is_empty() {
        return None;
    }
    let level = Some(Level::parse(&level));
    let Some(message) = MESSAGE_KEYS.into_iter().find_map(|key| pairs.get(key)) else {
        // A line without a message field keeps the remaining text and order.
        let mut text = format!("{}{}", &body[..pair.start], &body[pair.end..]);
        let mut space = false;
        text.retain(|ch| {
            let drop = space && ch == ' ';
            space = ch == ' ';
            !drop
        });
        return Some(Record {
            level,
            message: settings::trim(&text).to_owned().into(),
            fields: Vec::new(),
        });
    };
    let message = message.value().into();
    let fields = pairs
        .into_iter()
        .filter(|(key, _)| !omit(key))
        .map(|(key, pair)| (key.to_owned(), pair.value()))
        .collect();
    Some(Record {
        level,
        message,
        fields,
    })
}

pub(super) fn read(body: &str) -> Record<'_> {
    json(body)
        .or_else(|| logfmt(body))
        .unwrap_or_else(|| plain(body))
}
