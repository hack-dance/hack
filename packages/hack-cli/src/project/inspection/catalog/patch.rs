//! The preview and its revision are a wire format shared with service add.
//! Emit one hunk per edited region without including unrelated YAML.
use super::plan::{Error, Result};
use sha2::{Digest, Sha256};
use std::fmt::Write;

pub(super) struct Splice {
    pub start: usize,
    pub end: usize,
    pub insert: String,
}
pub(super) struct Patch {
    pub diff: String,
    pub revision: String,
    pub updated: String,
}

fn hunk(diff: &mut String, before: &str, after: &str, old_lines: usize, new_lines: usize) {
    let a = before.split_inclusive('\n').collect::<Vec<_>>();
    let b = after.split_inclusive('\n').collect::<Vec<_>>();
    let first = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let common = a[first..]
        .iter()
        .rev()
        .zip(b[first..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let removed = &a[first..a.len() - common];
    let added = &b[first..b.len() - common];
    let _ = writeln!(
        diff,
        "@@ -{},{} +{},{} @@",
        old_lines + first + usize::from(!removed.is_empty()),
        removed.len(),
        new_lines + first + 1,
        added.len()
    );
    for (prefix, lines) in [('-', removed), ('+', added)] {
        for line in lines {
            diff.push(prefix);
            diff.push_str(line);
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
}
pub(super) fn build(text: &str, file: &str, mut edits: Vec<Splice>, eol: &str) -> Result<Patch> {
    edits.sort_by_key(|edit| edit.start);
    let mut diff = format!("--- a/{file}\n+++ b/{file}\n");
    let mut updated = String::new();
    let mut offset = 0;
    let mut old = 0;
    let mut new = 0;
    let mut segment = String::new();
    let mut previous = None;
    let mut start = 0;
    let mut finish = |start: usize, end: usize, segment: &str| {
        let before = &text[start..end];
        hunk(&mut diff, before, segment, old, new);
        updated.push_str(segment);
        old += before.matches('\n').count();
        new += segment.matches('\n').count();
    };
    for edit in edits {
        let prior = text.get(..edit.start).ok_or_else(Error::unsupported)?;
        let line = prior.rfind('\n').map_or(0, |i| i + 1);
        if offset <= line && previous.is_some_and(|s| s < line) {
            segment.push_str(&text[offset..line]);
            finish(start, line, &segment);
            start = line;
            offset = line;
            segment.clear();
        }
        let needs_eol = edit.start > 0
            && edit.start == edit.end
            && !prior.ends_with('\n')
            && !segment.ends_with('\n');
        segment.push_str(
            text.get(offset..edit.start)
                .ok_or_else(Error::unsupported)?,
        );
        if needs_eol {
            segment.push_str(eol);
        }
        segment.push_str(&edit.insert);
        offset = edit.end;
        previous = Some(edit.start);
    }
    segment.push_str(text.get(offset..).ok_or_else(Error::unsupported)?);
    finish(start, text.len(), &segment);
    if updated.len() > hack_config_compiler::MAX_INPUT_BYTES {
        return Err(Error::unsupported());
    }
    let payload = serde_json::to_vec(&[file, text, &updated]).map_err(|_| Error::unsupported())?;
    let revision = format!("{:x}", hack_runtime_core::Hex(Sha256::digest(payload)));
    Ok(Patch {
        diff,
        revision,
        updated,
    })
}
