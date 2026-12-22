//! Find insertion points in block mappings without reserializing the YAML.
//! A candidate splice must also pass the full document check in plan.
use super::{Error, Result, Splice, Value};

pub(super) struct Document<'a> {
    text: &'a str,
    protect_end: bool,
    indent: usize,
    end: usize,
    pub eol: &'static str,
}
struct Line<'a> {
    start: usize,
    end: usize,
    indent: usize,
    content: &'a str,
}
impl Line<'_> {
    fn comment(&self) -> bool {
        self.content.starts_with('#')
    }
    fn value(&self) -> bool {
        !self.content.is_empty() && !self.comment()
    }
}
fn lines(text: &str) -> impl Iterator<Item = Line<'_>> {
    let mut offset = 0;
    text.split_inclusive('\n').map(move |raw| {
        let start = offset;
        offset += raw.len();
        let content = raw.trim_start_matches(' ');
        Line {
            start,
            end: offset,
            indent: raw.len() - content.len(),
            content: content.trim_end(),
        }
    })
}

// An implicit null ends immediately after the colon and spaces.
// A trailing comment belongs to the last mapping when it is indented
// with its children. Comments at the parent margin start a new section.
fn mapping_end(text: &str, line: &Line<'_>, margin: usize) -> usize {
    let empty = line.content.ends_with(':');
    let inline_null = line
        .content
        .split_once('#')
        .is_some_and(|(s, _)| s.trim_end().ends_with(':'));
    let mut end = if empty {
        text[..line.end].trim_end_matches(['\n', '\r']).len()
    } else {
        line.end
    };
    let mut attached = inline_null;
    for tail in lines(&text[line.end..]) {
        if tail.value() {
            break;
        }
        if tail.comment() && (empty || tail.indent >= margin) {
            attached = true;
        }
        if attached {
            end = line.end + tail.end;
        }
    }
    end
}

// A final YAML literal or folded scalar can consume an appended newline.
// Keep the original EOF by inserting before the block in that case.
fn final_block(text: &str) -> bool {
    if text.ends_with('\n') {
        return false;
    }
    let mut block = None;
    for line in lines(text).filter(|l| !l.content.is_empty()) {
        if block.is_some_and(|margin| line.indent > margin) {
            continue;
        }
        block = None;
        if !line.value() {
            continue;
        }
        let header = line
            .content
            .split_once('#')
            .map_or(line.content, |(before, _)| before);
        if let Some(marker) = header.split_whitespace().next_back()
            && marker.starts_with(['|', '>'])
            && marker.len() <= 3
            && marker
                .bytes()
                .skip(1)
                .all(|b| matches!(b, b'1'..=b'9' | b'-' | b'+'))
        {
            block = Some(line.indent);
        }
    }
    block.is_some()
}
impl<'a> Document<'a> {
    pub fn read(text: &'a str) -> Result<Self> {
        let mut iter = lines(text).filter(|l| l.value() && l.content != "---");
        let first = iter.next().ok_or_else(Error::unsupported)?;
        if first
            .content
            .starts_with(['{', '[', '&', '!', '%', '?', '\u{feff}'])
            || first.indent > 4096
        {
            return Err(Error::unsupported());
        }
        let mut last = None;
        let mut margin = None;
        for line in iter.filter(|l| l.content != "...") {
            if line.indent <= first.indent {
                margin = None;
            } else {
                margin.get_or_insert(line.indent);
            }
            last = Some(line);
        }
        let end = mapping_end(
            text,
            last.as_ref().unwrap_or(&first),
            if first.indent > 0 {
                first.indent
            } else {
                margin.unwrap_or(1)
            },
        );
        let protect_end = final_block(text);
        let end = if protect_end {
            first.start
        } else if end < text.len()
            && !text[..end].ends_with('\n')
            && text[end..].starts_with("\r\n")
        {
            end + 2
        } else if end < text.len() && !text[..end].ends_with('\n') && text[end..].starts_with('\n')
        {
            end + 1
        } else {
            end
        };
        Ok(Self {
            text,
            protect_end,
            indent: first.indent,
            end,
            eol: if text.contains("\r\n") { "\r\n" } else { "\n" },
        })
    }
    fn key(&self, key: &str) -> Result<(Line<'_>, usize)> {
        for line in lines(self.text).filter(|l| l.indent == self.indent && l.value()) {
            let Some((raw, rest)) = line.content.split_once(':') else {
                continue;
            };
            if raw.trim_end().trim_matches(['\'', '"']) != key {
                continue;
            }
            let offset =
                line.start + line.indent + raw.len() + 1 + rest.len() - rest.trim_start().len();
            return Ok((line, offset));
        }
        Err(Error::unsupported())
    }
    fn position(&self, key: &str, node: Option<&Value>) -> Result<(Splice, usize)> {
        let eol = self.eol;
        let normal = self.indent + 2;
        let Some(value) = node else {
            let insert = format!("{}{key}:{eol}", " ".repeat(self.indent));
            return Ok((
                Splice {
                    start: self.end,
                    end: self.end,
                    insert,
                },
                normal,
            ));
        };
        let (line, at) = self.key(key)?;
        let rest = &self.text[at..line.end];
        let plain = rest.trim().is_empty() || rest.starts_with('#');
        let after = |at| Splice {
            start: at,
            end: at,
            insert: String::new(),
        };
        if value.is_null() && plain {
            return Ok((after(line.end), normal));
        }
        let map = value.as_mapping().ok_or_else(Error::unsupported)?;
        if map.contains_key("<<") {
            return Err(Error::unsupported());
        }
        if map.is_empty() {
            if !rest.starts_with('{') {
                return Err(Error::unsupported());
            }
            let Some((inside, suffix)) = rest[1..].split_once('}') else {
                return Err(Error::unsupported());
            };
            if !inside.trim().is_empty() {
                return Err(Error::unsupported());
            }
            let end = mapping_end(self.text, &line, self.indent + 1);
            let mut insert = suffix.to_string();
            insert.push_str(&self.text[line.end..end]);
            if !insert.ends_with('\n') {
                insert.push_str(eol);
            }
            return Ok((
                Splice {
                    start: at,
                    end,
                    insert,
                },
                normal,
            ));
        }
        if !plain {
            return Err(Error::unsupported());
        }
        let mut last = None;
        let mut first = None;
        let mut indent = None;
        for child in lines(&self.text[line.end..]) {
            if child.value() {
                if child.indent <= self.indent {
                    break;
                }
                if indent.is_none() && child.content.starts_with(['{', '[', '&', '!', '*', '?']) {
                    return Err(Error::unsupported());
                }
                first.get_or_insert(line.end + child.start);
                indent.get_or_insert(child.indent);
                last = Some(child);
            }
        }
        let indent = indent
            .filter(|&i| i <= 4096)
            .ok_or_else(Error::unsupported)?;
        let end = line.end
            + mapping_end(
                &self.text[line.end..],
                &last.ok_or_else(Error::unsupported)?,
                indent,
            );
        let at = if self.protect_end && end == self.text.len() {
            first.ok_or_else(Error::unsupported)?
        } else {
            end
        };
        Ok((after(at), indent))
    }
    pub fn insert(&self, key: &str, node: Option<&Value>, body: &[String]) -> Result<Splice> {
        let (mut edit, indent) = self.position(key, node)?;
        let margin = " ".repeat(indent);
        for line in body {
            edit.insert.push_str(&margin);
            edit.insert.push_str(line);
            edit.insert.push_str(self.eol);
        }
        Ok(edit)
    }
}
