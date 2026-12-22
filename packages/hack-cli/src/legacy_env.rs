//! Legacy project .env grammar. Never evaluate shell expressions or expand
//! variables. Consume quoted blocks even for keys the caller does not need.
use crate::settings;
use indexmap::IndexMap;
use zeroize::Zeroizing;

pub(crate) fn parse(text: &str) -> Option<IndexMap<String, Zeroizing<String>>> {
    let mut values = IndexMap::new();
    let mut lines = text.split('\n');
    while let Some(line) = lines.next() {
        let line = line.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, raw)) = line.split_once('=') else {
            continue;
        };
        let key = settings::trim(key);
        if key.is_empty() {
            continue;
        }
        let raw = raw.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        let value = if let Some(quote @ ('"' | '\'')) = raw.chars().next() {
            let mut value = Zeroizing::new(String::new());
            let mut segment = &raw[1..];
            'quoted: loop {
                let mut chars = segment.chars();
                while let Some(ch) = chars.next() {
                    if ch == quote {
                        break 'quoted;
                    }
                    if ch == '\\'
                        && let Some(next) = chars.next()
                    {
                        if next != quote && next != '\\' {
                            value.push('\\');
                        }
                        value.push(next);
                    } else {
                        value.push(ch);
                    }
                }
                // An unterminated quote must not turn the rest of a private
                // file into a public DEV_HOST, or expose its continuation.
                segment = lines.next()?;
                value.push('\n');
            }
            value
        } else {
            Zeroizing::new(settings::trim(raw).to_owned())
        };
        values.insert(key.to_owned(), value);
    }
    Some(values)
}
