//! Match the public editor view. Private data stays in the snapshot. Numbered
//! slots are bound to their original document and are never input values.
use super::*;
use regex_automata::{meta::Regex, util::syntax};
use serde_json::value::RawValue;
use std::{ops::Range, sync::LazyLock};

fn compile(pattern: &str) -> Regex {
    Regex::builder()
        .syntax(syntax::Config::new().unicode(false).utf8(false))
        .build(pattern)
        .expect("static editor pattern")
}
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"(?i)access[_-]?key|auth(?:orization)?|credential|pass(?:word|phrase|wd)?\b|secret|secure|token|private[_-]?key|api[_-]?key|(?:^|[_-])pat(?:$|[_-])|(?:^|[^a-z])pwd(?:$|[^a-z])|cookie|session_?(?:id|key)",
    )
});
// Keep the text recognition rules aligned with src/lib/credential-patterns.ts
// and config-editor-source.ts. The boundary before a URL is part of this match.
static TEXT: LazyLock<Regex> = LazyLock::new(|| {
    compile(concat!(
        r"(?i:(?:^|[^a-z\d+.-])[a-z][a-z\d+.-]*://[^\s/?#@]+@|[?&](?:token|key|secret|password|signature)=|-----BEGIN [^-]+PRIVATE KEY-----|\bauthorization(?:\s*:\s*|\s+)(?:bearer|basic)\s+\S)",
        r"|\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{16,}|sk_(?:test|live)_[A-Za-z0-9]{16,}|xox[abprs]-[A-Za-z0-9-]{10,}|(?:AKIA|ASIA)[0-9A-Z]{16}|glpat-[A-Za-z0-9_-]{16,}|npm_[A-Za-z0-9]{30,}|AGE-SECRET-KEY-[A-Z0-9]{20,})\b",
        r"|\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{8,}"
    ))
});
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    compile(r"(?i)^caddy(?:[._].*)?[._](?:header_up|header_down|header|request_header)(?:[._]|$)")
});
static COMMENT: LazyLock<Regex> = LazyLock::new(|| {
    compile(r"(?i)(?:authorization|credential|password|secret|token|api[_-]?key)\s*[:=]")
});
pub(in crate::config) fn private(value: &str) -> bool {
    TEXT.is_match(value)
        || value.chars().any(|c| !c.is_ascii() && c.is_whitespace())
            && TEXT.is_match(&value.replace(char::is_whitespace, " "))
}
pub(super) fn sensitive(key: &str) -> bool {
    SECRET.is_match(key)
}
fn property(key: &str, oauth: bool) -> bool {
    !matches!(key, "secretsprovider" | "secretsProvider")
        && !(key == "oauth" && oauth)
        && sensitive(key)
}
pub(super) fn file(path: &Path) -> Option<String> {
    Some(
        path.to_str()?
            .split('/')
            .map(|part| if private(part) { "[redacted]" } else { part })
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[derive(Default)]
pub(super) struct Slots {
    pub hidden: bool,
    pub spans: Vec<Range<usize>>,
    derived: BTreeSet<String>,
}
impl Slots {
    pub(super) fn scrub(&self, text: &str) -> Option<String> {
        let mut out = String::new();
        let mut end = 0;
        for (i, span) in self.spans.iter().enumerate() {
            out.push_str(text.get(end..span.start)?);
            out.push_str(&format!("\"[redacted:{}]\"", i + 1));
            for line in text.get(span.clone())?.split_inclusive('\n') {
                if line.ends_with("\r\n") {
                    out.push_str("\r\n");
                } else if line.ends_with('\n') {
                    out.push('\n');
                }
            }
            end = span.end;
        }
        out.push_str(text.get(end..)?);
        Some(out)
    }
    fn protected(&self, value: &str) -> bool {
        private(value) || slug(value).is_some_and(|s| self.derived.contains(&s))
    }
    fn mark(&mut self, text: &str, raw: &str) -> Option<()> {
        let start = (raw.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
        let end = start.checked_add(raw.len())?;
        (text.get(start..end)? == raw).then_some(())?;
        self.spans.push(start..end);
        Some(())
    }

    fn project(
        &mut self,
        text: &str,
        node: &RawValue,
        depth: usize,
        command: bool,
        lifecycle: bool,
    ) -> Option<()> {
        if depth > 96 {
            return None;
        }
        let raw = node.get();
        match raw.as_bytes().first()? {
            b'{' => {
                let map: IndexMap<String, &RawValue> = serde_json::from_str(raw).ok()?;
                for (key, value) in map {
                    if private(&key) {
                        self.hidden = true;
                        continue;
                    }
                    if property(&key, depth == 0 && value.get().starts_with('{')) {
                        self.mark(text, value.get())?;
                    } else {
                        let cmd = command
                            || depth == 0 && key == "startup"
                            || lifecycle && key != "runner";
                        self.project(
                            text,
                            value,
                            depth + 1,
                            cmd,
                            depth == 0 && key == "lifecycle",
                        )?;
                    }
                }
            }
            b'[' => {
                for value in serde_json::from_str::<Vec<&RawValue>>(raw).ok()? {
                    self.project(text, value, depth + 1, command || lifecycle, false)?;
                }
            }
            b'"' if command || self.protected(&serde_json::from_str::<String>(raw).ok()?) => {
                self.mark(text, raw)?
            }
            _ => {}
        }
        Some(())
    }
}

fn remove_private_keys(value: &mut Value) {
    match value {
        Value::Object(map) => map.retain(|k, v| {
            remove_private_keys(v);
            !private(k)
        }),
        Value::Array(list) => list.iter_mut().for_each(remove_private_keys),
        _ => {}
    }
}
pub(super) fn json(text: &str) -> Option<(Value, Slots)> {
    // Duplicates, including equivalent escaped spellings, cannot safely
    // share a field. Check before deserializing the ordered raw object.
    if super::syntax::issue(text).is_some() {
        return None;
    }
    let node = serde_json::from_str::<&RawValue>(text).ok()?;
    let mut slots = Slots {
        derived: protected_overlays(&serde_json::from_str(text).ok()?),
        ..Slots::default()
    };
    slots.project(text, node, 0, false, false)?;
    let mut value: Value = serde_json::from_str(&slots.scrub(text)?).ok()?;
    value.as_object()?;
    remove_private_keys(&mut value);
    Some((value, slots))
}
pub(super) fn legacy(value: &mut Value) -> Option<()> {
    value.as_object_mut()?.retain(|key, cell| {
        if private(key) || cell.is_array() {
            return false;
        }
        if matches!(key.as_str(), "startup" | "lifecycle")
            || sensitive(key) && !(key == "oauth" && cell.is_object())
            || cell.as_str().is_some_and(private)
        {
            *cell = json!("[redacted]");
        } else if cell.is_object() {
            let _ = legacy(cell);
        }
        true
    });
    Some(())
}

// Scalar spans can include the next line's indentation or an inline
// comment. Retain only the source token, in UTF-8 bytes.
pub(super) fn scalar_end(
    text: &str,
    start: usize,
    end: usize,
    style: saphyr_parser::ScalarStyle,
) -> Option<usize> {
    use saphyr_parser::ScalarStyle;
    let raw = text.get(start..end)?;
    match style {
        ScalarStyle::Literal | ScalarStyle::Folded => {
            Some(start + raw.trim_end_matches([' ', '\t']).len())
        }
        ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
            let quote = if style == ScalarStyle::SingleQuoted {
                b'\''
            } else {
                b'"'
            };
            let bytes = raw.as_bytes();
            let mut at = bytes.iter().position(|&b| b == quote)? + 1;
            while at < bytes.len() {
                if bytes[at] == quote {
                    if quote == b'\'' && bytes.get(at + 1) == Some(&quote) {
                        at += 2;
                        continue;
                    }
                    return Some(start + at + 1);
                }
                if quote == b'"' && bytes[at] == b'\\' {
                    at += 1;
                }
                at += 1;
            }
            None
        }
        _ => Some(end),
    }
}

pub(super) fn yaml(text: &str, compose: bool, keys: &BTreeSet<String>) -> Option<Slots> {
    use saphyr_parser::{Event, Parser, ScalarStyle};
    let offsets: Vec<_> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    let mut slots = Slots::default();
    if text
        .lines()
        .filter_map(|line| line.split_once('#'))
        .any(|(_, s)| private(s) || COMMENT.is_match(s))
    {
        slots.hidden = true;
        return Some(slots);
    }
    let mut linked = text.lines().any(|l| l.starts_with("%TAG"));
    let mut stack: Vec<Option<bool>> = vec![];
    let mut redact = false;
    let mut group = None;
    let mut started = false;
    let mut last = 0;
    for item in Parser::new_from_str(text) {
        let (event, span) = item.ok()?;
        let start = *offsets.get(span.start.index())?;
        let end = *offsets.get(span.end.index())?;
        let key = matches!(stack.last(), Some(Some(true)));
        match event {
            Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => continue,
            Event::DocumentStart(_) if !started => {
                started = true;
                continue;
            }
            Event::MappingEnd | Event::SequenceEnd => {
                if stack.pop()?.is_some_and(|expect_key| !expect_key) {
                    return None;
                }
                if let Some((depth, begin)) = group
                    && depth == stack.len()
                {
                    let end = if start == end { last } else { end };
                    if end <= begin {
                        return None;
                    }
                    slots.spans.push(begin..end);
                    group = None;
                }
                if start < end {
                    last = end;
                }
                continue;
            }
            Event::MappingStart(id, ref tag) | Event::SequenceStart(id, ref tag)
                if !key && stack.len() < 96 =>
            {
                linked |= id != 0 || tag.is_some();
                if redact && group.is_none() {
                    group = Some((stack.len(), start));
                }
                redact = false;
                if let Some(Some(state)) = stack.last_mut() {
                    *state = true;
                }
                stack.push(matches!(event, Event::MappingStart(..)).then_some(true));
                continue;
            }
            Event::Alias(_) if !key => {
                linked = true;
                slots.hidden |= redact;
                redact = false;
                last = end;
                if let Some(Some(state)) = stack.last_mut() {
                    *state = true;
                }
            }
            Event::Scalar(ref raw, style, id, ref tag) => {
                linked |= id != 0 || tag.is_some();
                let end = scalar_end(text, start, end, style)?;
                if key {
                    if private(raw) {
                        slots.hidden = true;
                    }
                    redact = keys.contains(raw.as_ref())
                        || property(raw, false)
                        || compose
                            && (HEADER.is_match(raw.as_ref())
                                || matches!(
                                    raw.as_ref(),
                                    "command" | "entrypoint" | "args" | "secrets" | "test"
                                ));
                } else {
                    let assigned = raw
                        .split_once('=')
                        .is_some_and(|(k, _)| property(k, false) || compose && HEADER.is_match(k));
                    if group.is_none() && (redact || assigned || private(raw)) && start < end {
                        let spelling = text.get(start..end)?;
                        if style == ScalarStyle::Plain {
                            if spelling != raw.as_ref() {
                                return None;
                            }
                        } else if serde_yaml_ng::from_str::<String>(spelling).ok()?.as_str()
                            != raw.as_ref()
                        {
                            return None;
                        }
                        slots.spans.push(start..end);
                    }
                    redact = false;
                }
                last = end;
                if let Some(Some(state)) = stack.last_mut() {
                    *state = !*state;
                }
            }
            _ => return None,
        }
    }
    // Tokens outside a scalar's range can carry a credential. Aliases also
    // let one value have multiple paths, so do not offer a partial source edit.
    slots.hidden |= linked && (private(text) || !slots.spans.is_empty());
    (started && stack.is_empty() && group.is_none()).then_some(slots)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_properties_and_multibyte_offsets_cannot_bypass_slots() {
        assert!(json(r#"{"token":"one","\u0074oken":"two"}"#).is_none());
        let src = r#"{"name":"café","token":"sample","startup":["one","two"],"lifecycle":{"runner":"host","up":"test"}}"#;
        let (doc, slots) = json(src).unwrap();
        assert_eq!(slots.spans.len(), 4);
        assert_eq!(doc["lifecycle"]["runner"], "host");
        assert_eq!(doc["lifecycle"]["up"], "[redacted:4]");
        assert!(!slots.scrub(src).unwrap().contains("sample"));
    }
}
