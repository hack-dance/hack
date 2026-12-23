//! Bounded, read-only identity probes. Only immutable container IDs can
//! select an inspect. Join by ID even if Docker reorders a batch.
use super::*;
use crate::process::Task;
use std::time::{Duration, Instant};

const MAX_OUTPUT: usize = 8 * 1024 * 1024;
pub(super) struct Probe<'a> {
    deadline: Instant,
    remaining: usize,
    signal: &'a AtomicUsize,
}
pub(super) fn id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
pub(super) fn exact(row: &Value, keys: &[&str]) -> Option<()> {
    (row.as_object()?.len() == keys.len() && keys.iter().all(|key| row.get(*key).is_some()))
        .then_some(())
}
pub(super) fn timestamp(value: &str) -> bool {
    value.as_bytes().get(10) == Some(&b'T')
        && !value.ends_with('z')
        && time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
            .is_ok()
}
fn rows(raw: &str) -> Option<Vec<Value>> {
    raw.trim()
        .lines()
        .map(|line| serde_json::from_str(line).ok())
        .collect()
}
impl<'a> Probe<'a> {
    pub fn new(signal: &'a AtomicUsize) -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(15),
            remaining: MAX_OUTPUT,
            signal,
        }
    }
    pub fn until(mut self, end: Option<Instant>) -> Self {
        if let Some(end) = end {
            self.deadline = self.deadline.min(end);
        }
        self
    }
    pub fn read(&mut self, args: &[&str]) -> Option<String> {
        let mut cmd = crate::process::tool("docker");
        cmd.args(args);
        let bytes = Task::docker_observation(
            &mut cmd,
            self.signal,
            self.deadline.checked_duration_since(Instant::now())?,
            self.remaining,
        )
        .ok()?;
        self.remaining = self.remaining.checked_sub(bytes.len())?;
        String::from_utf8(bytes).ok()
    }
    pub fn list(&mut self, args: &[&str]) -> Option<Vec<Value>> {
        rows(&self.read(args)?)
    }
    pub fn one(&mut self, args: &[&str]) -> Option<Value> {
        let mut result = self.list(args)?;
        if result.len() != 1 {
            return None;
        }
        result.pop()
    }
    pub fn inspect(&mut self, format: &str, ids: &[&str]) -> Option<BTreeMap<String, Value>> {
        if !ids.iter().all(|s| id(s)) || ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
            return None;
        }
        let mut result = BTreeMap::new();
        for batch in ids.chunks(64) {
            let mut args = vec!["container", "inspect", "--format", format];
            args.extend_from_slice(batch);
            let mut remaining: BTreeSet<_> = batch.iter().copied().collect();
            for row in self.list(&args)? {
                let id = row["id"].as_str()?;
                if !remaining.remove(id) {
                    return None;
                }
                result.insert(id.to_owned(), row);
            }
            if !remaining.is_empty() {
                return None;
            }
        }
        Some(result)
    }
}
