//! The layer writer preserves insertion order and quotes strings that a
//! YAML reader could interpret as numbers or booleans. Encryption and batch
//! operations require a byte-for-byte round trip. Single plaintext edits
//! also accept equivalent mappings after checking every field and type.
use super::{envelope, layers};
use indexmap::IndexMap;
use serde_yaml_ng::Value;
use std::fmt::Write;

#[derive(PartialEq, Eq)]
pub(super) enum Cell {
    Delete,
    Plain(String),
    Secure(String),
    Reference(String),
}
type Entries = IndexMap<String, Cell>;
pub(super) struct Document {
    environment: String,
    scopes: IndexMap<String, Entries>,
    id: Option<String>,
}

// Bun's YAML writer quotes number-like spellings, even incomplete
// exponents. A Rust float parse would also capture ordinary words like inf.
fn numeric(value: &str) -> bool {
    let bytes = value.as_bytes();
    match bytes.strip_prefix(b"+").unwrap_or(bytes) {
        [b'0', b'x' | b'X', rest @ ..] if !rest.is_empty() => {
            return rest.iter().all(u8::is_ascii_hexdigit);
        }
        [b'0', b'o' | b'O', rest @ ..] if !rest.is_empty() => {
            return rest.iter().all(u8::is_ascii_digit);
        }
        [b'0'..=b'9' | b'.' | b'+', ..] if value != "+" => (),
        _ => return false,
    }
    let (mut dot, mut exp, mut minus) = (false, false, false);
    for byte in bytes {
        match byte {
            b'0'..=b'9' | b'+' => (),
            b'.' if !dot => dot = true,
            b'e' | b'E' if !exp => exp = true,
            b'-' if !minus => minus = true,
            _ => return false,
        }
    }
    true
}

pub(super) fn scalar(value: &str) -> String {
    let quote = value.is_empty()
        || value.trim_matches(' ') != value
        || value.starts_with(['!', '%', '&', '*', '-', ':', '<', '>', '?', '@', '|'])
        || value.ends_with("...")
        || value.contains("... ")
        || value.ends_with("---")
        || value.contains("--- ")
        || value.ends_with(':')
        || value.contains(": ")
        || value.contains(['"', '#', '\'', ',', '[', ']', '`', '{', '}'])
        || value.chars().any(|c| {
            c.is_ascii_control() || matches!(c, '\u{85}' | '\u{a0}' | '\u{2028}' | '\u{2029}')
        })
        || matches!(
            value,
            "yes"
                | "Yes"
                | "YES"
                | "no"
                | "No"
                | "NO"
                | "on"
                | "On"
                | "ON"
                | "off"
                | "Off"
                | "OFF"
                | "y"
                | "Y"
                | "n"
                | "N"
                | "null"
                | "NULL"
                | "Null"
                | "~"
                | "true"
                | "TRUE"
                | "True"
                | "false"
                | "FALSE"
                | "False"
                | ".nan"
                | ".NaN"
                | ".NAN"
                | ".inf"
                | ".Inf"
                | ".INF"
                | "+.inf"
                | "+.Inf"
                | "+.INF"
        )
        || numeric(value);
    if !quote {
        return value.to_owned();
    }
    let mut encoded = String::with_capacity(value.len() + 2);
    encoded.push('"');
    for c in value.chars() {
        match c {
            '"' => encoded.push_str("\\\""),
            '\\' => encoded.push_str("\\\\"),
            '\0' => encoded.push_str("\\0"),
            '\n' => encoded.push_str("\\n"),
            '\r' => encoded.push_str("\\r"),
            '\t' => encoded.push_str("\\t"),
            '\u{85}' => encoded.push_str("\\N"),
            '\u{2028}' => encoded.push_str("\\L"),
            '\u{2029}' => encoded.push_str("\\P"),
            '\u{7}' => encoded.push_str("\\a"),
            '\u{8}' => encoded.push_str("\\b"),
            '\u{b}' => encoded.push_str("\\v"),
            '\u{c}' => encoded.push_str("\\f"),
            '\u{1b}' => encoded.push_str("\\e"),
            '\u{a0}' => encoded.push_str("\\_"),
            c if c.is_ascii_control() => {
                write!(encoded, "\\x{:02x}", u32::from(c)).expect("string")
            }
            _ => encoded.push(c),
        }
    }
    encoded.push('"');
    encoded
}

/// Bun preserves literal C1 controls other than NEXT LINE in text.
/// The metadata reader only accepts printable characters. Substitute a
/// non-syntax character in that pass only. The independent scalar reader
/// must confirm each value before its original spelling can be delivered.
pub(crate) fn metadata_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains(literal_control) {
        text.replace(literal_control, "\u{e101}").into()
    } else {
        text.into()
    }
}
pub(crate) fn literal_control(c: char) -> bool {
    matches!(c,'\u{80}'..='\u{84}'|'\u{86}'..='\u{9f}')
}

pub(crate) fn metadata(text: &str) -> Option<Value> {
    serde_yaml_ng::from_str::<Value>(&metadata_text(text)).ok()
}

/// The style scanner rejects U+FEFF anywhere inside a document. Bun writes
/// this valid string character literally. Substitute only in the style pass,
/// and always compare and return the independently decoded original scalar.
pub(super) fn style_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\u{feff}') {
        text.replace('\u{feff}', "\u{e000}").into()
    } else {
        text.into()
    }
}

/// Compare the complete input, including scalar types, against what the
/// writer would publish before the edit. Only the environment inferred
/// from the file name may be absent. The scalar reader already rejected
/// aliases and tags. Keep comments and unfamiliar headers with their owner.
fn equivalent_plain_mapping(text: &str, block: &str, environment: &str) -> bool {
    if text.contains('#') || text.lines().any(|line| line.starts_with('%')) {
        return false;
    }
    let (Some(mut original), Some(encoded)) = (metadata(text), metadata(block)) else {
        return false;
    };
    if original.get("environment").is_none() {
        original["environment"] = Value::String(environment.to_owned());
    }
    original == encoded
}

impl Document {
    fn decode(text: &str) -> Option<IndexMap<String, Entries>> {
        use saphyr_parser::{Event, Parser};
        // Exclude aliases and tags before deserialization. Punctuation
        // inside ordinary strings (URLs, for example) is still plain text.
        let mut depth = 0;
        let styles = style_text(text);
        for event in Parser::new_from_str(&styles) {
            match event.ok()?.0 {
                Event::StreamStart
                | Event::StreamEnd
                | Event::DocumentStart(_)
                | Event::DocumentEnd
                | Event::Scalar(_, _, 0, None) => (),
                Event::MappingStart(0, None) if depth < 4 => depth += 1,
                Event::MappingEnd if depth > 0 => depth -= 1,
                _ => return None,
            }
        }
        let doc = metadata(text)?;
        let mut scopes = IndexMap::new();
        let mut keys = Vec::new();
        for (scope, entries) in doc.get("values")?.as_mapping()? {
            let scope = scope.as_str()?;
            if !layers::scope_name(scope) {
                return None;
            }
            let mut values = Entries::new();
            for (key, val) in entries.as_mapping()? {
                let key = key.as_str()?;
                if !layers::variable(key) {
                    return None;
                }
                let cell = match val {
                    Value::Null => Cell::Delete,
                    Value::Mapping(m) if m.len() == 1 => {
                        if let Some(v) = val.get("secure") {
                            Cell::Secure(v.as_str()?.to_owned())
                        } else {
                            Cell::Reference(val.get("ref")?.as_str()?.to_owned())
                        }
                    }
                    Value::String(_) | Value::Number(_) | Value::Bool(_) => {
                        keys.push((scope, key));
                        Cell::Delete
                    }
                    _ => return None,
                };
                values.insert(key.to_owned(), cell);
            }
            scopes.insert(scope.to_owned(), values);
        }
        // Read the same values exec and run would deliver. In particular
        // a bare 0b11 is text to Bun even though YAML metadata says 3.
        super::show::visit_scalars(text, &keys, |scope, key, value| {
            *scopes.get_mut(scope)?.get_mut(key)? = Cell::Plain(value);
            Some(())
        })?;
        Some(scopes)
    }

    pub(super) fn read(environment: &str, text: Option<&str>) -> Option<Self> {
        let mut scopes = match text {
            Some(text) => Self::decode(text)?,
            None => IndexMap::new(),
        };
        if !scopes.contains_key("global") {
            scopes.insert("global".to_owned(), Entries::new());
        }
        let id = match text {
            Some(text) => {
                let doc = metadata(text)?;
                match doc.get("version")?.as_u64()? {
                    1 => None,
                    2 => Some(
                        doc.get("id")?
                            .as_str()
                            .filter(|s| envelope::valid_id(s))?
                            .to_owned(),
                    ),
                    _ => return None,
                }
            }
            None => None,
        };
        let doc = Self {
            id,
            environment: environment.to_owned(),
            scopes,
        };
        if text.is_some_and(|prior| prior != doc.encode() && prior != doc.compact()) {
            return None;
        }
        Some(doc)
    }

    /// A set writes the standard layout even when the new value matches.
    /// Missing unsets and unchanged imports leave the original bytes untouched.
    /// Never normalize encrypted layers, references or legacy migrations.
    pub(super) fn read_plain_edit(environment: &str, text: Option<&str>) -> Option<Self> {
        if let Some(doc) = Self::read(environment, text) {
            return Some(doc);
        }
        let text = text?;
        let mut doc = Self {
            environment: environment.to_owned(),
            id: None,
            scopes: Self::decode(text)?,
        };
        if !doc
            .entries()
            .all(|(_, _, cell)| matches!(cell, Cell::Plain(_) | Cell::Delete))
        {
            return None;
        }
        let header = format!("environment: {}", scalar(environment));
        let mut block = doc.encode();
        if doc.scopes.is_empty() {
            block = block.replace("values:\n", "values: {}\n");
        }
        let implicit = block.replacen(&format!("{header}\n"), "", 1);
        if text != block
            && text != implicit
            && text != format!("{header}\n{implicit}")
            && text != doc.compact()
            && text != doc.compact().replacen(&format!("{header},"), "", 1)
            && !equivalent_plain_mapping(text, &block, environment)
        {
            return None;
        }
        doc.scopes.entry("global".to_owned()).or_default();
        Some(doc)
    }

    pub(super) fn label(&self, local: bool) -> String {
        if local {
            format!("{}.local", self.environment)
        } else {
            self.environment.clone()
        }
    }
    pub(super) fn has_secrets(&self) -> bool {
        self.scopes.values().any(|values| {
            values
                .values()
                .any(|value| matches!(value, Cell::Secure(_)))
        })
    }

    // A single set may repair the replaced entry. A batch always checks
    // every ciphertext before accepting even a plain import.
    pub(super) fn opens(
        &self,
        key: Option<&str>,
        layer: &str,
        except: Option<(&str, &str)>,
    ) -> bool {
        self.scopes.iter().all(|(scope, entries)| {
            entries.iter().all(|(name, entry)| {
                let Cell::Secure(text) = entry else {
                    return true;
                };
                if Some((scope.as_str(), name.as_str())) == except {
                    return true;
                }
                let context = envelope::Context {
                    id: self.id.as_deref(),
                    layer,
                    scope,
                    name,
                };
                key.is_some_and(|k| envelope::open(k, text, &context).is_some())
            })
        })
    }

    pub(super) fn encrypted(
        &mut self,
        key: &str,
        layer: &str,
        scope: &str,
        name: &str,
        value: &str,
    ) -> Option<Cell> {
        if self.id.is_none() && envelope::modern(key) {
            self.id = Some(envelope::new_id()?);
        }
        let context = envelope::Context {
            id: self.id.as_deref(),
            layer,
            scope,
            name,
        };
        if let Some(Cell::Secure(existing)) = self.previous(scope, name)
            && envelope::open(key, existing, &context)
                .is_some_and(|data| data.as_slice() == value.as_bytes())
        {
            return Some(Cell::Secure(existing.clone()));
        }
        let sealed = envelope::seal(key, value, &context)?;
        Some(Cell::Secure(sealed))
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&str, &str, &Cell)> {
        self.scopes.iter().flat_map(|(scope, values)| {
            values
                .iter()
                .map(move |(key, cell)| (scope.as_str(), key.as_str(), cell))
        })
    }
    pub(super) fn previous(&self, scope: &str, key: &str) -> Option<&Cell> {
        self.scopes.get(scope)?.get(key)
    }

    pub(super) fn change(&mut self, scope: &str, key: &str, value: Option<Cell>, inherited: bool) {
        if value.is_some() || inherited {
            self.scopes
                .entry(scope.to_owned())
                .or_default()
                .insert(key.to_owned(), value.unwrap_or(Cell::Delete));
        } else if let Some(entries) = self.scopes.get_mut(scope)
            && entries.shift_remove(key).is_some()
            && entries.is_empty()
            && scope != "global"
        {
            self.scopes.shift_remove(scope);
        }
    }

    /// Verify the exact mapping before publication. In particular a plain
    /// string must never silently turn into a boolean, number or deletion.
    pub(super) fn matches(&self, text: &str) -> bool {
        Self::decode(text).as_ref() == Some(&self.scopes)
    }

    /// The older writer also emits compact flow mappings. Accept only a
    /// byte-for-byte match, then use the normal block form for future edits.
    fn compact(&self) -> String {
        let version = if self.id.is_some() { 2 } else { 1 };
        let mut text = format!(
            "{{version: {version},environment: {},secretsprovider: project_key,",
            scalar(&self.environment)
        );
        if let Some(id) = &self.id {
            write!(text, "id: {},", scalar(id)).expect("string");
        }
        text.push_str("values: {");
        for (i, (scope, entries)) in self.scopes.iter().enumerate() {
            if i > 0 {
                text.push(',');
            }
            write!(text, "{}: {{", scalar(scope)).expect("string");
            for (j, (key, value)) in entries.iter().enumerate() {
                if j > 0 {
                    text.push(',');
                }
                write!(text, "{}: ", scalar(key)).expect("string");
                match value {
                    Cell::Delete => text.push_str("null"),
                    Cell::Plain(v) => text.push_str(&scalar(v)),
                    Cell::Secure(v) => write!(text, "{{secure: {}}}", scalar(v)).expect("string"),
                    Cell::Reference(v) => write!(text, "{{ref: {}}}", scalar(v)).expect("string"),
                }
            }
            text.push('}');
        }
        text.push_str("}}");
        text
    }

    pub(super) fn encode(&self) -> String {
        let name = scalar(&self.environment);
        let version = if self.id.is_some() { 2 } else { 1 };
        let mut text =
            format!("version: {version}\nenvironment: {name}\nsecretsprovider: project_key\n");
        if let Some(id) = &self.id {
            writeln!(text, "id: {}", scalar(id)).expect("string");
        }
        text.push_str("values:\n");
        for (scope, entries) in &self.scopes {
            write!(text, "  {}:", scalar(scope)).expect("string");
            if entries.is_empty() {
                text.push_str(" {}\n");
            } else {
                text.push('\n');
                for (key, value) in entries {
                    write!(text, "    {}:", scalar(key)).expect("string");
                    match value {
                        Cell::Delete => text.push_str(" null\n"),
                        Cell::Plain(v) => writeln!(text, " {}", scalar(v)).expect("string"),
                        Cell::Secure(v) => {
                            writeln!(text, "\n      secure: {}", scalar(v)).expect("string")
                        }
                        Cell::Reference(v) => {
                            writeln!(text, "\n      ref: {}", scalar(v)).expect("string")
                        }
                    }
                }
            }
        }
        text
    }
}
