//! A strict JSON parser that remembers the byte range of every key, value and
//! array item, so the edit model can patch the text in place.
//!
//! Strict means what the CLI accepts: `hack.config.json` is read with a plain
//! `JSON.parse`, so comments, trailing commas and other JSON5 extras are
//! syntax errors here too. Hack never writes them and never strips them for
//! the user. A key that appears twice in one object is also an error, because
//! a patch could not tell which copy the form is bound to.

use std::{collections::HashSet, fmt, ops::Range};

use serde_json::Value;

/// One step in a path through a document.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Segment {
    Key(String),
    Index(usize),
}

/// A path from the document root, shown as a JSON pointer
/// (`/lifecycle/up/before/1/command`).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JsonPath(pub Vec<Segment>);

impl JsonPath {
    pub fn root() -> Self {
        Self(Vec::new())
    }

    /// Parse a JSON pointer. A numeric segment is an array index.
    pub fn parse(pointer: &str) -> Self {
        Self(
            pointer
                .split('/')
                .skip(1)
                .map(|raw| {
                    let segment = raw.replace("~1", "/").replace("~0", "~");
                    // Only a canonical number is an index; "001" or "+1"
                    // is a key.
                    match segment.parse::<usize>() {
                        Ok(index) if index.to_string() == segment => Segment::Index(index),
                        _ => Segment::Key(segment),
                    }
                })
                .collect(),
        )
    }

    pub fn key(&self, key: impl Into<String>) -> Self {
        let mut next = self.clone();
        next.0.push(Segment::Key(key.into()));
        next
    }

    pub fn index(&self, index: usize) -> Self {
        let mut next = self.clone();
        next.0.push(Segment::Index(index));
        next
    }

    pub fn parent(&self) -> Option<(Self, &Segment)> {
        let (last, rest) = self.0.split_last()?;
        Some((Self(rest.to_vec()), last))
    }

    pub fn starts_with(&self, prefix: &Self) -> bool {
        self.0.starts_with(&prefix.0)
    }
}

impl fmt::Display for JsonPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str("/");
        }
        for segment in &self.0 {
            match segment {
                Segment::Key(key) => write!(f, "/{}", key.replace('~', "~0").replace('/', "~1"))?,
                Segment::Index(index) => write!(f, "/{index}")?,
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    /// Byte range of the whole value, from its first to its last character.
    pub span: Range<usize>,
    pub kind: Kind,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Null,
    Bool(bool),
    /// The number exactly as written.
    Number(String),
    String(String),
    Array(Vec<Node>),
    Object(Vec<Member>),
}

#[derive(Clone, Debug)]
pub struct Member {
    pub key: String,
    /// Byte range of the quoted key.
    pub key_span: Range<usize>,
    pub value: Node,
}

impl Member {
    /// The member's full range, from its key to the end of its value.
    pub fn span(&self) -> Range<usize> {
        self.key_span.start..self.value.span.end
    }
}

impl Node {
    pub fn get(&self, path: &JsonPath) -> Option<&Node> {
        path.0
            .iter()
            .try_fold(self, |node, segment| node.child(segment))
    }

    pub fn child(&self, segment: &Segment) -> Option<&Node> {
        match (&self.kind, segment) {
            (Kind::Object(members), Segment::Key(key)) => members
                .iter()
                .find(|member| &member.key == key)
                .map(|member| &member.value),
            (Kind::Array(items), Segment::Index(index)) => items.get(*index),
            // A pointer can't tell `/ports/3000` the key from index 3000; the
            // container decides.
            (Kind::Object(members), Segment::Index(index)) => {
                let key = index.to_string();
                members
                    .iter()
                    .find(|member| member.key == key)
                    .map(|member| &member.value)
            }
            _ => None,
        }
    }

    pub fn members(&self) -> &[Member] {
        match &self.kind {
            Kind::Object(members) => members,
            _ => &[],
        }
    }

    pub fn items(&self) -> &[Node] {
        match &self.kind {
            Kind::Array(items) => items,
            _ => &[],
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match &self.kind {
            Kind::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn is_container(&self) -> bool {
        matches!(self.kind, Kind::Array(_) | Kind::Object(_))
    }

    /// The equivalent `serde_json` value.
    pub fn to_value(&self) -> Value {
        match &self.kind {
            Kind::Null => Value::Null,
            Kind::Bool(value) => Value::Bool(*value),
            Kind::Number(raw) => serde_json::from_str(raw).unwrap_or(Value::Null),
            Kind::String(value) => Value::String(value.clone()),
            Kind::Array(items) => Value::Array(items.iter().map(Self::to_value).collect()),
            Kind::Object(members) => Value::Object(
                members
                    .iter()
                    .map(|member| (member.key.clone(), member.value.to_value()))
                    .collect(),
            ),
        }
    }

    /// The deepest path whose node contains `offset`, for mapping a Source
    /// cursor to its section.
    pub fn path_at(&self, offset: usize) -> JsonPath {
        let mut path = JsonPath::root();
        let mut node = self;
        'descend: loop {
            match &node.kind {
                Kind::Object(members) => {
                    for member in members {
                        if member.span().contains(&offset) {
                            path.0.push(Segment::Key(member.key.clone()));
                            node = &member.value;
                            continue 'descend;
                        }
                    }
                }
                Kind::Array(items) => {
                    for (index, item) in items.iter().enumerate() {
                        if item.span.contains(&offset) {
                            path.0.push(Segment::Index(index));
                            node = item;
                            continue 'descend;
                        }
                    }
                }
                _ => {}
            }
            return path;
        }
    }
}

/// A calm, one-sentence syntax error that names its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub offset: usize,
    /// 1-based.
    pub line: usize,
    /// 1-based, in characters.
    pub column: usize,
    pub message: String,
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Line {}: {}", self.line, self.message)
    }
}

/// 1-based line and column of a byte offset.
pub fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let before = &text[..floor_char(text, offset)];
    let line = before.matches('\n').count() + 1;
    let column = before
        .rfind('\n')
        .map_or(before, |newline| &before[newline + 1..])
        .chars()
        .count()
        + 1;
    (line, column)
}

/// Line starts of a text, so many lookups cost O(log lines) each instead
/// of a scan from the start of the text.
pub struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Self {
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        Self { text, starts }
    }

    /// 1-based line of a byte offset, as [`line_col`] counts it.
    pub fn line(&self, offset: usize) -> usize {
        let offset = floor_char(self.text, offset.min(self.text.len()));
        self.starts.partition_point(|&start| start <= offset)
    }
}

/// Byte offset where 1-based `line` starts, or the text length.
pub fn line_start(text: &str, line: usize) -> usize {
    if line <= 1 {
        return 0;
    }
    text.match_indices('\n')
        .nth(line - 2)
        .map_or(text.len(), |(index, _)| index + 1)
}

fn floor_char(text: &str, mut offset: usize) -> usize {
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

pub fn parse(text: &str) -> Result<Node, SyntaxError> {
    let mut parser = Parser {
        text,
        bytes: text.as_bytes(),
        at: 0,
    };
    // A UTF-8 byte order mark is not JSON either; JSON.parse refuses it.
    parser.skip_ws()?;
    if parser.at == parser.bytes.len() {
        return Err(parser.error(parser.at, "the file is empty. Hack config starts with {."));
    }
    let node = parser.value(0)?;
    parser.skip_ws()?;
    if parser.at < parser.bytes.len() {
        return Err(parser.error(
            parser.at,
            "there is more text after the closing brace. Remove it.",
        ));
    }
    Ok(node)
}

/// Deep enough for any real config, shallow enough that a pathological file
/// cannot exhaust the stack.
const MAX_DEPTH: usize = 512;

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn error(&self, offset: usize, message: &str) -> SyntaxError {
        let (line, column) = line_col(self.text, offset);
        SyntaxError {
            offset,
            line,
            column,
            message: message.to_owned(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn skip_ws(&mut self) -> Result<(), SyntaxError> {
        while let Some(byte) = self.peek() {
            match byte {
                b' ' | b'\t' | b'\n' | b'\r' => self.at += 1,
                b'/' if matches!(self.bytes.get(self.at + 1), Some(b'/' | b'*')) => {
                    return Err(self.error(
                        self.at,
                        "comments aren't allowed in hack.config.json. Remove this comment.",
                    ));
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn value(&mut self, depth: usize) -> Result<Node, SyntaxError> {
        if depth > MAX_DEPTH {
            return Err(self.error(self.at, "the file nests too deeply to read."));
        }
        let start = self.at;
        let kind = match self.peek() {
            Some(b'{') => self.object(depth)?,
            Some(b'[') => self.array(depth)?,
            Some(b'"') => Kind::String(self.string()?),
            Some(b't') => self.word("true", Kind::Bool(true))?,
            Some(b'f') => self.word("false", Kind::Bool(false))?,
            Some(b'n') => self.word("null", Kind::Null)?,
            Some(b'-' | b'0'..=b'9') => Kind::Number(self.number()?),
            Some(b'\'') => {
                return Err(self.error(start, "use double quotes. JSON strings start with \"."));
            }
            None => return Err(self.error(start, "the file ends early. Add the missing value.")),
            Some(_) => return Err(self.error(start, "expected a value here.")),
        };
        Ok(Node {
            span: start..self.at,
            kind,
        })
    }

    fn word(&mut self, word: &str, kind: Kind) -> Result<Kind, SyntaxError> {
        if self.bytes[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            Ok(kind)
        } else {
            Err(self.error(self.at, "expected a value here."))
        }
    }

    fn number(&mut self) -> Result<String, SyntaxError> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => self.digits(),
            _ => return Err(self.error(start, "this number isn't valid JSON.")),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error(start, "this number isn't valid JSON."));
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.error(start, "this number isn't valid JSON."));
            }
            self.digits();
        }
        if matches!(self.peek(), Some(b'0'..=b'9')) {
            return Err(self.error(start, "numbers can't start with 0."));
        }
        Ok(self.text[start..self.at].to_owned())
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
    }

    fn string(&mut self) -> Result<String, SyntaxError> {
        let start = self.at;
        self.at += 1;
        let mut out = String::new();
        let mut run = self.at;
        loop {
            match self.peek() {
                None => {
                    return Err(self.error(start, "this string never ends. Add the closing \"."));
                }
                Some(b'"') => {
                    out.push_str(&self.text[run..self.at]);
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    out.push_str(&self.text[run..self.at]);
                    let escape = self.at;
                    self.at += 1;
                    let ch = match self.peek() {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            self.at += 1;
                            let high = self.hex4(escape)?;
                            let low = (0xD800..0xDC00)
                                .contains(&high)
                                .then(|| self.low_surrogate())
                                .flatten();
                            let code = low.map_or(high, |low| {
                                0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
                            });
                            // JSON.parse keeps a lone surrogate; Rust strings
                            // can't, so it reads as the replacement character.
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                            run = self.at;
                            continue;
                        }
                        _ => return Err(self.error(escape, "this escape isn't valid JSON.")),
                    };
                    out.push(ch);
                    self.at += 1;
                    run = self.at;
                }
                Some(byte) if byte < 0x20 => {
                    return Err(self.error(
                        self.at,
                        "strings can't contain a line break. Use \\n instead.",
                    ));
                }
                Some(_) => self.at += 1,
            }
        }
    }

    /// A `\\uDC00`-`\\uDFFF` escape right here, consumed only when it pairs.
    /// Otherwise the high surrogate stands alone, as JSON.parse allows.
    fn low_surrogate(&mut self) -> Option<u32> {
        let digits = self.text.get(self.at + 2..self.at + 6)?;
        if !self.bytes[self.at..].starts_with(b"\\u")
            || !digits.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
        let low = u32::from_str_radix(digits, 16).ok()?;
        (0xDC00..0xE000).contains(&low).then(|| {
            self.at += 6;
            low
        })
    }

    fn hex4(&mut self, escape: usize) -> Result<u32, SyntaxError> {
        let digits = self
            .text
            .get(self.at..self.at + 4)
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| self.error(escape, "this \\u escape isn't valid."))?;
        self.at += 4;
        u32::from_str_radix(digits, 16)
            .map_err(|_| self.error(escape, "this \\u escape isn't valid."))
    }

    fn object(&mut self, depth: usize) -> Result<Kind, SyntaxError> {
        let open = self.at;
        self.at += 1;
        let mut members: Vec<Member> = Vec::new();
        // Keys seen so far: a linear check, even for a huge object.
        let mut keys: HashSet<String> = HashSet::new();
        self.skip_ws()?;
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Kind::Object(members));
        }
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some(b'"') => {}
                Some(b'}') if !members.is_empty() => {
                    return Err(self.error(self.at, "remove the comma before the closing brace."));
                }
                None => {
                    return Err(self.error(open, "this object never closes. Add the closing }."));
                }
                _ => return Err(self.error(self.at, "expected a key in double quotes.")),
            }
            let key_start = self.at;
            let key = self.string()?;
            let key_span = key_start..self.at;
            if !keys.insert(key.clone()) {
                return Err(self.error(
                    key_start,
                    &format!("\"{key}\" appears twice in this object. Keep one."),
                ));
            }
            self.skip_ws()?;
            if self.peek() != Some(b':') {
                return Err(self.error(self.at, "expected a colon after the key."));
            }
            self.at += 1;
            self.skip_ws()?;
            let value = self.value(depth + 1)?;
            members.push(Member {
                key,
                key_span,
                value,
            });
            let after = self.at;
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Kind::Object(members));
                }
                Some(b'"') => {
                    return Err(self.error(
                        after,
                        &format!(
                            "add a comma at the end of line {}.",
                            line_col(self.text, after).0
                        ),
                    ));
                }
                None => {
                    return Err(self.error(open, "this object never closes. Add the closing }."));
                }
                _ => return Err(self.error(self.at, "expected a comma or a closing brace.")),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Kind, SyntaxError> {
        let open = self.at;
        self.at += 1;
        let mut items = Vec::new();
        self.skip_ws()?;
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Kind::Array(items));
        }
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some(b']') if !items.is_empty() => {
                    return Err(self.error(self.at, "remove the comma before the closing bracket."));
                }
                None => {
                    return Err(self.error(open, "this list never closes. Add the closing ]."));
                }
                _ => {}
            }
            items.push(self.value(depth + 1)?);
            let after = self.at;
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(Kind::Array(items));
                }
                None => {
                    return Err(self.error(open, "this list never closes. Add the closing ]."));
                }
                Some(b'{' | b'[' | b'"') => {
                    return Err(self.error(
                        after,
                        &format!(
                            "add a comma at the end of line {}.",
                            line_col(self.text, after).0
                        ),
                    ));
                }
                _ => return Err(self.error(self.at, "expected a comma or a closing bracket.")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_lines_match_line_col() {
        let text = "{\n  \"a\": \"é\",\n\n  \"b\": 1\n}";
        let lines = Lines::new(text);
        for offset in 0..=text.len() + 2 {
            assert_eq!(lines.line(offset), line_col(text, offset).0, "{offset}");
        }
    }

    #[test]
    fn duplicate_keys_are_found_in_linear_time() {
        // Many unique keys (as a capped file can hold) parse quickly; a
        // pairwise scan would take seconds here.
        let body: Vec<String> = (0..150_000).map(|i| format!("\"k{i}\": {i}")).collect();
        let text = format!("{{{}}}", body.join(","));
        let started = std::time::Instant::now();
        assert_eq!(parse(&text).unwrap().members().len(), 150_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        let twice = format!("{{{}, \"k7\": 0}}", body[..10].join(","));
        let error = parse(&twice).unwrap_err();
        assert!(error.message.contains("\"k7\" appears twice"), "{error:?}");
    }

    #[test]
    fn spans_point_at_the_exact_text() {
        let text = "{\n  \"name\": \"acme-web\",\n  \"ports\": [3000, 4010]\n}\n";
        let root = parse(text).unwrap();
        let name = root.get(&JsonPath::parse("/name")).unwrap();
        assert_eq!(&text[name.span.clone()], "\"acme-web\"");
        let port = root.get(&JsonPath::parse("/ports/1")).unwrap();
        assert_eq!(&text[port.span.clone()], "4010");
        assert_eq!(root.to_value()["ports"][0], 3000);
    }

    #[test]
    fn errors_name_the_line_in_plain_words() {
        let missing_comma = "{\n  \"a\": 1\n  \"b\": 2\n}";
        let error = parse(missing_comma).unwrap_err();
        assert_eq!(error.line, 2);
        assert_eq!(error.message, "add a comma at the end of line 2.");

        let comment = "{\n  // local\n  \"a\": 1\n}";
        let error = parse(comment).unwrap_err();
        assert_eq!(error.line, 2);
        assert!(error.message.starts_with("comments aren't allowed"));

        let trailing = "{\"a\": [1, 2,]}";
        assert!(
            parse(trailing)
                .unwrap_err()
                .message
                .contains("closing bracket")
        );
        let trailing = "{\"a\": 1,}";
        assert!(
            parse(trailing)
                .unwrap_err()
                .message
                .contains("closing brace")
        );
        assert!(
            parse("{\"a\": 1, \"a\": 2}")
                .unwrap_err()
                .message
                .contains("twice")
        );
        assert!(parse("").is_err());
        assert!(parse("{} {}").is_err());
        assert!(parse("{\"a\": 01}").is_err());
    }

    #[test]
    fn strings_decode_escapes_and_unicode() {
        let root = parse(r#"{"k": "a\"b\\cé😀 ñ"}"#).unwrap();
        assert_eq!(
            root.get(&JsonPath::parse("/k")).unwrap().as_str(),
            Some("a\"b\\cé😀 ñ")
        );
    }

    #[test]
    fn a_lone_high_surrogate_reads_like_json_parse() {
        let root = parse(r#"{"k": "\ud800\u0041"}"#).unwrap();
        assert_eq!(
            root.get(&JsonPath::parse("/k")).unwrap().as_str(),
            Some("\u{FFFD}A")
        );
    }

    #[test]
    fn numeric_object_keys_resolve_against_the_container() {
        let root = parse(r#"{"ports": {"3000": "api"}, "list": ["a"]}"#).unwrap();
        assert_eq!(
            root.get(&JsonPath::parse("/ports/3000")).unwrap().as_str(),
            Some("api")
        );
        assert_eq!(
            root.get(&JsonPath::parse("/list/0")).unwrap().as_str(),
            Some("a")
        );
    }

    #[test]
    fn path_at_maps_an_offset_to_its_deepest_value() {
        let text = r#"{"host": {"up": {"before": [{"name": "a"}]}}}"#;
        let root = parse(text).unwrap();
        let offset = text.find("\"a\"").unwrap();
        assert_eq!(root.path_at(offset).to_string(), "/host/up/before/0/name");
    }

    #[test]
    fn pointers_round_trip_and_escape() {
        let path = JsonPath::parse("/routes/http/a~1b/0");
        assert_eq!(path.0[2], Segment::Key("a/b".into()));
        assert_eq!(path.0[3], Segment::Index(0));
        assert_eq!(path.to_string(), "/routes/http/a~1b/0");
    }
}
