//! Use the existing event parser for source spans and duplicate detection.
//! No alias expansion, shell evaluation, or source excerpts in diagnostics.
use super::{COMPOSE, Field, Value, json, pointer};
use regex_automata::meta::Regex;
use saphyr_parser::{Event, Parser, ScalarStyle, Span};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::LazyLock,
};

pub(super) struct Document {
    pub value: Option<Value>,
    pub fields: Vec<Field>,
}
impl Document {
    fn failed(doc: &'static str, code: &'static str) -> Self {
        Self {
            value: None,
            fields: vec![Field::refusal(doc, "", code)],
        }
    }
}

// YAML 1.2 core parsed in compatibility mode refuses ambiguous YAML 1.1
// words, timestamps and non-core number spellings instead of guessing.
static AMBIGUOUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?:<<|y|Y|yes|Yes|YES|n|N|no|No|NO|on|On|ON|off|Off|OFF",
        r"|[-+]?0b[01_]+|0o[0-7]+",
        r"|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+(?:\.[0-9_]*)?",
        r"|[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}",
        r"(?:(?:[Tt]|[ \t]+)[0-9]{1,2}:[0-9]{1,2}:[0-9]{1,2}(?:\.[0-9]+)?",
        r"(?:[ \t]*(?:Z|[-+][012]?[0-9](?::[0-9]{2})?))?)?)$",
    ))
    .unwrap()
});
// The compatibility schema recognizes some additional integers and
// floats. A warning is fatal only when the core schema left them as text.
static LEGACY_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^[-+]?(?:0x[0-9a-fA-F_]+|[0-9][0-9_]*|",
        r"(?:[0-9][0-9_]*)?\.[0-9_]*|",
        r"(?:[0-9][0-9_]*)?(?:\.[0-9_]*)?[eE][-+]?[0-9]+)$"
    ))
    .unwrap()
});
static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[-+]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$").unwrap()
});

fn scalar(raw: &str, style: ScalarStyle) -> Result<Value, &'static str> {
    if style != ScalarStyle::Plain {
        return Ok(json!(raw));
    }
    if AMBIGUOUS.is_match(raw) {
        return Err("invalid_syntax");
    }
    Ok(match raw {
        "" | "null" | "Null" | "NULL" | "~" => Value::Null,
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" | "-.inf" | "-.Inf" | "-.INF"
        | ".nan" | ".NaN" | ".NAN" => return Err("invalid_scalar"),
        s if NUMBER.is_match(s) => {
            if let Ok(i) = s.parse::<i64>() {
                json!(i)
            } else {
                let f = s.parse::<f64>().map_err(|_| "invalid_scalar")?;
                if !f.is_finite() {
                    return Err("invalid_scalar");
                }
                json!(f)
            }
        }
        s if s.starts_with("0x")
            && s.len() > 2
            && s[2..].bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            json!(u64::from_str_radix(&s[2..], 16).map_err(|_| "invalid_scalar")?)
        }
        s if LEGACY_NUMBER.is_match(s) => return Err("invalid_syntax"),
        _ => json!(raw),
    })
}
struct Reader<'a> {
    doc: &'static str,
    events: VecDeque<(Event<'a>, Span)>,
    positions: Vec<(u32, u32)>,
    source: Vec<char>,
    fields: Vec<Field>,
    errors: Vec<Field>,
    safe: bool,
    remaining: usize,
    pointer_bytes: usize,
}
type Parsed<T> = Result<T, &'static str>;
impl Reader<'_> {
    fn field(&self, path: &str, at: usize, code: &'static str) -> Field {
        let (line, col) = self.positions.get(at).copied().unwrap_or((1, 1));
        Field {
            line: line as usize,
            column: col as usize,
            ..Field::refusal(self.doc, path, code)
        }
    }
    // Saphyr spans include any tag and anchor. A legacy location points
    // at the value token following those properties, including on a new line.
    fn content(&self, event: &Event<'_>, span: Span) -> usize {
        let mut at = span.start.index();
        let count = match event {
            Event::Scalar(_, _, id, tag)
            | Event::MappingStart(id, tag)
            | Event::SequenceStart(id, tag) => usize::from(*id != 0) + usize::from(tag.is_some()),
            _ => 0,
        };
        for _ in 0..count {
            while self
                .source
                .get(at)
                .is_some_and(|c| !c.is_whitespace() && !",[]{}".contains(*c))
            {
                at += 1;
            }
            loop {
                while self.source.get(at).is_some_and(|c| c.is_whitespace()) {
                    at += 1;
                }
                if self.source.get(at) != Some(&'#') {
                    break;
                }
                while self.source.get(at).is_some_and(|&c| c != '\n') {
                    at += 1;
                }
            }
        }
        at
    }
    // A refused collection is still subject to scalar syntax checks.
    // Keys have string semantics and never use the scalar schema.
    fn skip(&mut self, position: Option<bool>) -> Parsed<()> {
        let mut stack = vec![position];
        while let Some(parent) = stack.last_mut() {
            let (event, span) = self.events.pop_front().ok_or("invalid_syntax")?;
            let key = parent.unwrap_or(false);
            if let Some(is_key) = parent {
                *is_key = !*is_key;
            }
            match event {
                Event::SequenceStart(..) => stack.push(None),
                Event::MappingStart(..) => stack.push(Some(true)),
                Event::SequenceEnd | Event::MappingEnd => {
                    stack.pop();
                }
                Event::Scalar(raw, style, _, None)
                    if !key && scalar(&raw, style) == Err("invalid_syntax") =>
                {
                    self.errors
                        .push(self.field("", span.start.index(), "invalid_syntax"));
                }
                _ => (),
            }
        }
        Ok(())
    }
    fn read(&mut self, path: &str, depth: usize) -> Parsed<Value> {
        self.remaining = self.remaining.checked_sub(1).ok_or("input_budget")?;
        self.pointer_bytes = self
            .pointer_bytes
            .checked_sub(path.len())
            .ok_or("input_budget")?;
        if depth > 48 {
            return Err("input_budget");
        }
        let (event, span) = self.events.pop_front().ok_or("invalid_syntax")?;
        let at = self.content(&event, span);
        let unsafe_node = match &event {
            Event::Alias(_) => true,
            Event::Scalar(_, _, id, tag)
            | Event::MappingStart(id, tag)
            | Event::SequenceStart(id, tag) => *id != 0 || tag.is_some(),
            _ => false,
        };
        if unsafe_node {
            self.safe = false;
            self.fields
                .push(self.field(path, at, "unsupported_yaml_reference"));
            if matches!(event, Event::SequenceStart(..) | Event::MappingStart(..)) {
                self.skip(matches!(event, Event::MappingStart(..)).then_some(true))?;
            }
            return Ok(Value::Null);
        }
        match event {
            Event::Scalar(s, style, ..) => match scalar(&s, style) {
                Ok(v) => Ok(v),
                Err(code) => {
                    self.safe = false;
                    if code == "invalid_scalar" {
                        self.fields.push(self.field(path, at, code));
                    } else {
                        self.errors.push(self.field("", at, code));
                    }
                    Ok(Value::Null)
                }
            },
            Event::MappingStart(..) => {
                let mut object = json!({});
                let mut seen = BTreeSet::new();
                loop {
                    let (key, span) = self.events.pop_front().ok_or("invalid_syntax")?;
                    if matches!(key, Event::MappingEnd) {
                        break;
                    }
                    let Event::Scalar(key, _, 0, None) = key else {
                        self.safe = false;
                        if matches!(key, Event::SequenceStart(..) | Event::MappingStart(..)) {
                            self.errors
                                .push(self.field("", span.start.index(), "invalid_syntax"));
                            self.skip(matches!(key, Event::MappingStart(..)).then_some(true))?;
                        } else {
                            self.fields.push(self.field(path, at, "invalid_key"));
                        }
                        self.skip(Some(false))?;
                        return Ok(Value::Null);
                    };
                    let at = span.start.index();
                    if !seen.insert(key.to_string()) {
                        self.errors.push(self.field("", at, "duplicate_key"));
                    }
                    let child = pointer(path, &key);
                    self.fields
                        .push(self.field(&child, at, "unsupported_field"));
                    object[key.as_ref()] = self.read(&child, depth + 1)?;
                }
                Ok(object)
            }
            Event::SequenceStart(..) => {
                let mut values = Vec::new();
                loop {
                    let (event, span) = self.events.front().ok_or("invalid_syntax")?;
                    if matches!(event, Event::SequenceEnd) {
                        self.events.pop_front();
                        break;
                    }
                    let child = pointer(path, &values.len().to_string());
                    let at = self.content(event, *span);
                    self.fields
                        .push(self.field(&child, at, "unsupported_field"));
                    values.push(self.read(&child, depth + 1)?);
                }
                Ok(Value::Array(values))
            }
            _ => Err("invalid_syntax"),
        }
    }
}

pub(super) fn parse(doc: &'static str, text: &str) -> Document {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let fail = |code| Document::failed(doc, code);
    if text.len() > 1024 * 1024 {
        return fail("input_budget");
    }
    let json_doc = if doc == COMPOSE {
        None
    } else {
        match serde_json::from_str::<Value>(text) {
            Ok(v) => Some(v),
            Err(_) => {
                // The JSON check runs before the line counter observes any text.
                return Document {
                    value: None,
                    fields: vec![Field {
                        line: 0,
                        column: 0,
                        ..Field::refusal(doc, "", "invalid_syntax")
                    }],
                };
            }
        }
    };
    let mut positions = Vec::with_capacity(text.len() + 1);
    let (mut line, mut col) = (1, 1);
    for c in text.chars() {
        positions.push((line, col));
        if c == '\n' {
            line += 1;
            col = 1;
        } else {
            col += c.len_utf16() as u32;
        }
    }
    positions.push((line, col));
    let mut r = Reader {
        doc,
        events: VecDeque::new(),
        source: text.chars().collect(),
        positions,
        fields: Vec::new(),
        errors: Vec::new(),
        safe: true,
        remaining: 20_000,
        pointer_bytes: 16 * 1024 * 1024,
    };
    for (index, s) in text.lines().enumerate() {
        if s.starts_with('%') {
            r.errors.push(Field {
                line: index + 1,
                ..Field::refusal(doc, "", "unsupported_yaml_directive")
            });
        }
    }
    if !r.errors.is_empty() {
        return Document {
            value: None,
            fields: r.errors,
        };
    }
    let mut count = 0;
    for token in Parser::new_from_str(text) {
        let (event, span) = match token {
            Ok(token) => token,
            // The parser consumes an unresolved alias and pops its node state.
            // Preserve that location as a refused node. Never resolve an alias.
            Err(e) if e.info() == "while parsing node, found unknown anchor" => {
                (Event::Alias(0), Span::empty(*e.marker()))
            }
            Err(e) => {
                let n = e.marker().index();
                let at = if n + 1 >= r.positions.len() { 0 } else { n };
                return Document {
                    value: None,
                    fields: vec![r.field("", at, "invalid_syntax")],
                };
            }
        };
        if let Event::Scalar(_, _, _, Some(tag))
        | Event::MappingStart(_, Some(tag))
        | Event::SequenceStart(_, Some(tag)) = &event
            && (!tag.is_yaml_core_schema()
                || !matches!(
                    tag.suffix.as_str(),
                    "str"
                        | "map"
                        | "seq"
                        | "int"
                        | "float"
                        | "bool"
                        | "null"
                        | "binary"
                        | "timestamp"
                        | "set"
                        | "pairs"
                        | "omap"
                ))
        {
            r.errors
                .push(r.field("", span.start.index(), "invalid_syntax"));
        }
        match event {
            Event::DocumentStart(_) => count += 1,
            Event::DocumentEnd | Event::StreamStart | Event::StreamEnd => (),
            _ => r.events.push_back((event, span)),
        }
        if r.events.len() > 60_000 {
            return fail("input_budget");
        }
    }
    if count > 1 {
        return fail("invalid_document_count");
    }
    if r.events.is_empty() {
        return fail("invalid_root");
    }
    let value = match r.read("", 0) {
        Ok(v) => json_doc.unwrap_or(v),
        Err(code) => return fail(code),
    };
    if !r.errors.is_empty() {
        return Document {
            value: None,
            fields: r.errors,
        };
    }
    if r.safe && !value.is_object() {
        return fail("invalid_root");
    }
    Document {
        value: r.safe.then_some(value),
        fields: r.fields,
    }
}
