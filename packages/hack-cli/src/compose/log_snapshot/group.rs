//! Compose can interleave a multiline object with another service's output.
//! Hold a separate queue per prefix. A completed group releases its original
//! lines individually, in order, without inventing a combined JSON record.
use crate::{log_pipe, settings};
use indexmap::IndexMap;
use std::io;

const MAX_LINES: usize = 200;
const MAX_CHARS: usize = 64_000;

#[derive(Default)]
struct Pending {
    raw: Vec<String>,
    joined: String,
    units: usize,
}

impl Pending {
    fn append(&mut self, line: &str, payload: &str) -> bool {
        if !self.raw.is_empty() {
            self.joined.push('\n');
        }
        self.raw.push(line.into());
        self.joined.push_str(payload);
        self.units += payload.encode_utf16().count();
        self.raw.len() >= MAX_LINES
            || (self.raw.len() > 1 && self.units >= MAX_CHARS)
            || serde_json::from_str::<serde_json::Value>(settings::trim(&self.joined)).is_ok()
    }
}

#[derive(Default)]
pub(in crate::compose) struct Groups(IndexMap<String, Pending>);

fn body(payload: &str) -> &str {
    if let (Some(stamp), _) = log_pipe::stamp_prefix(payload) {
        let rest = &payload[stamp.len()..];
        let unpadded = rest.trim_start_matches(settings::space);
        if unpadded.len() != rest.len() {
            return unpadded;
        }
    }
    payload
}

impl Groups {
    pub fn line(
        &mut self,
        line: &str,
        mut emit: impl FnMut(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if line.is_empty() {
            return Ok(());
        }
        let Some((service, payload)) = super::records::split(line).filter(|(s, _)| !s.is_empty())
        else {
            return emit(line);
        };
        let payload = body(payload);
        let trimmed = settings::trim(payload);
        if let Some(group) = self.0.get_mut(service) {
            let continuation =
                trimmed.is_empty() || trimmed.starts_with(['{', '}', '[', ']', '"', ',']);
            if continuation && !group.append(line, payload) {
                return Ok(());
            }
            for raw in self.0.shift_remove(service).unwrap().raw {
                emit(&raw)?;
            }
            if continuation {
                return Ok(());
            }
        }
        if trimmed.starts_with(['{', '[']) {
            let mut group = Pending::default();
            if !group.append(line, payload) {
                self.0.insert(service.into(), group);
                return Ok(());
            }
        }
        emit(line)
    }

    pub fn flush(&mut self, mut emit: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
        for (_, group) in self.0.drain(..) {
            for line in group.raw {
                emit(&line)?;
            }
        }
        Ok(())
    }
}
