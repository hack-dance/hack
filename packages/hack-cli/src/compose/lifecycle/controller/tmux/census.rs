//! A live process identity is a PID plus its UTC start time. A
//! disappeared wrapper is insufficient while its private group survives.
use crate::{host::processes::system_ps, process::Task};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

pub(super) struct Census {
    pub live: BTreeMap<u32, (u32, String)>,
    groups: BTreeSet<u32>,
}

impl Census {
    pub fn read(signal: &AtomicUsize) -> Option<Self> {
        let mut cmd = Command::new(system_ps()?);
        cmd.env_clear()
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .env("PATH", "/usr/bin:/bin")
            .args(["-A", "-o", "pid=,pgid=,stat=,lstart="]);
        let out = Task::inspect(&mut cmd, signal, Duration::from_secs(2))?;
        let result = Self::parse(std::str::from_utf8(&out).ok()?)?;
        result
            .live
            .contains_key(&std::process::id())
            .then_some(result)
    }
    fn parse(raw: &str) -> Option<Self> {
        let mut live = BTreeMap::new();
        let mut groups = BTreeSet::new();
        for line in raw.lines().filter(|s| !s.trim().is_empty()) {
            let mut words = line.split_ascii_whitespace();
            let pid = words.next()?.parse::<u32>().ok()?;
            let pgid = words.next()?.parse::<u32>().ok()?;
            let status = words.next()?;
            let birth = words.collect::<Vec<_>>().join(" ");
            if status.starts_with('Z') {
                continue;
            }
            if birth.is_empty() || live.insert(pid, (pgid, birth)).is_some() {
                return None;
            }
            groups.insert(pgid);
        }
        Some(Self { live, groups })
    }
    pub fn retired(&self, row: &Value) -> Option<bool> {
        for process in row["processes"].as_array()? {
            if let Some(pid) = number(&process["panePid"])?
                && let Some((_, birth)) = self.live.get(&pid)
                && process["paneBirth"]
                    .as_str()
                    .is_none_or(|seen| seen == birth)
            {
                return Some(false);
            }
            if let Some(group) = number(&process["processGroupId"])?
                && self.groups.contains(&group)
            {
                // A reused group with a different live leader is someone else's.
                let reused = self.live.get(&group).is_some_and(|(_, birth)| {
                    process["processGroupBirth"]
                        .as_str()
                        .is_some_and(|seen| seen != birth)
                });
                if !reused {
                    return Some(false);
                }
            }
        }
        Some(true)
    }
}
pub(super) fn number(value: &Value) -> Option<Option<u32>> {
    if value.is_null() {
        return Some(None);
    }
    let pid = u32::try_from(value.as_u64()?).ok()?;
    (pid > 1 && pid <= i32::MAX as u32).then_some(Some(pid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn retention_excludes_zombies_and_reused_leaders_but_includes_a_live_orphan() {
        let source = |s: &str| Census::parse(s).unwrap();
        let row = json!({"processes":[{"panePid":9,"paneBirth":"then","processGroupId":10,"processGroupBirth":"then"}]});
        assert_eq!(source("9 9 S then\n").retired(&row), Some(false));
        assert_eq!(
            source("9 9 S new\n10 10 Z then\n").retired(&row),
            Some(true)
        );
        assert_eq!(source("10 10 S new\n").retired(&row), Some(true));
        assert_eq!(
            source("10 10 Z then\n11 10 S another\n").retired(&row),
            Some(false)
        );
        assert!(Census::parse("10 - S then\n").is_none());
        assert!(Census::parse("10 10 S\n").is_none());
        assert!(
            source("10 10 S then\n")
                .retired(&json!({"processes":[{"panePid":0}]}))
                .is_none()
        );
    }
}
