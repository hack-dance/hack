//! The on-disk schema is shared with host-command-observation.ts. Project
//! only its public fields. Even a well-formed record cannot supply arguments
//! or environment values, or authorise a signal.
use super::processes::{Row, Snapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Lifetime {
    Command,
    Persistent,
    Bounded,
}
#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Running,
    Exited,
    Cancelled,
    TimedOut,
    Interrupted,
    #[serde(skip_deserializing)]
    Unknown,
    #[serde(skip_deserializing)]
    Orphaned,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Identity {
    pub pid: u32,
    pub birth: Option<String>,
}
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    pub version: u8,
    pub id: String,
    pub project: String,
    pub project_root: String,
    pub executable: String,
    pub wrapper: Identity,
    pub child: Identity,
    pub owns_process_group: bool,
    pub process_group_id: Option<u32>,
    pub lifetime: Lifetime,
    pub timeout_ms: Option<Number>,
    pub started_at: String,
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interrupted_at: Option<String>,
    pub status: Status,
    pub exit_code: Option<i64>,
    pub cpu_time_ms: Option<Number>,
    pub max_rss_bytes: Option<Number>,
}

pub(super) fn timestamp(s: &str) -> Option<i64> {
    if !s.ends_with('Z') {
        return None;
    }
    let t = OffsetDateTime::parse(s, &Rfc3339).ok()?;
    Some((t.unix_timestamp_nanos().div_euclid(1_000_000)) as i64)
}

pub(super) fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(c)
            }
        })
        && ((matches!(b[14], b'1'..=b'8') && b"89ab".contains(&b[19]))
            || matches!(
                id,
                "00000000-0000-0000-0000-000000000000" | "ffffffff-ffff-ffff-ffff-ffffffffffff"
            ))
}

impl Identity {
    fn live<'a>(&self, snapshot: Option<&'a Snapshot>) -> Option<&'a Row> {
        let birth = self.birth.as_deref().filter(|s| !s.is_empty())?;
        snapshot?.get(self.pid).filter(|row| row.birth == birth)
    }
    fn gone(&self, snapshot: &Snapshot, elapsed_ms: i64) -> bool {
        let Some(row) = snapshot.get(self.pid) else {
            return !snapshot.unavailable(self.pid);
        };
        // ps formats birth in the caller's time zone. A plausible start
        // since the recorded launch is ambiguous even on a string mismatch.
        self.birth.as_ref().is_some_and(|birth| {
            *birth != row.birth && (elapsed_ms as f64 - row.elapsed_ms).abs() > 60000.
        })
    }
}

impl Record {
    pub fn parse(id: &str, data: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(data).ok()?;
        // All nullable fields except interruptedAt are required.
        for name in [
            "processGroupId",
            "timeoutMs",
            "finishedAt",
            "exitCode",
            "cpuTimeMs",
            "maxRssBytes",
        ] {
            value.get(name)?;
        }
        for name in ["wrapper", "child"] {
            value[name].get("birth")?;
        }
        let record: Self = serde_json::from_value(value).ok()?;
        if record.version != 1
            || record.id != id
            || !valid_id(id)
            || record.wrapper.pid == 0
            || record.child.pid == 0
            || record.process_group_id == Some(0)
            || record
                .timeout_ms
                .as_ref()
                .is_some_and(|n| n.as_f64().is_none_or(|v| v <= 0.))
            || [&record.cpu_time_ms, &record.max_rss_bytes]
                .into_iter()
                .flatten()
                .any(|n| n.as_f64().is_none_or(|v| v < 0.))
            || record
                .exit_code
                .is_some_and(|c| c.unsigned_abs() > 9_007_199_254_740_991)
        {
            return None;
        }
        timestamp(&record.started_at)?;
        for end in [&record.finished_at, &record.interrupted_at]
            .into_iter()
            .flatten()
        {
            timestamp(end)?;
        }
        Some(record)
    }

    pub fn stale(&self, snapshot: &Snapshot, now: i64) -> bool {
        let Some(start) = timestamp(&self.started_at) else {
            return false;
        };
        self.status == Status::Running
            && self.wrapper.gone(snapshot, now - start)
            && self.child.gone(snapshot, now - start)
    }
    pub fn end(&self) -> Option<i64> {
        self.finished_at
            .as_deref()
            .or(self.interrupted_at.as_deref())
            .and_then(timestamp)
    }

    pub fn observe(mut self, snapshot: Option<&Snapshot>, now: i64) -> Observed {
        let child = self.child.live(snapshot);
        let mut members = vec![];
        let mut unverified = vec![];
        let mut cpu_ms = 0.;
        let mut rss = 0u64;
        if let Some(s) = snapshot {
            if let Some(row) = child {
                for p in s.members(row, self.owns_process_group) {
                    members.push(p.pid);
                    cpu_ms += p.cpu_ms;
                    rss = rss.saturating_add(p.rss_bytes);
                }
            } else if self.owns_process_group
                && let Some(group) = self.process_group_id
            {
                unverified = s.group(group);
            }
        }
        if self.status == Status::Running {
            self.status = if snapshot.is_none_or(|s| s.unavailable(self.wrapper.pid))
                || self.wrapper.birth.as_ref().is_none_or(|s| s.is_empty())
            {
                Status::Unknown
            } else if self.wrapper.live(snapshot).is_some() {
                Status::Running
            } else if child.is_some() {
                Status::Orphaned
            } else if snapshot.is_some_and(|s| s.unavailable(self.child.pid)) {
                Status::Unknown
            } else {
                Status::Interrupted
            };
        }
        let attention = if !unverified.is_empty() {
            Some("group_members_require_review")
        } else {
            match self.status {
                Status::Orphaned if self.lifetime == Lifetime::Persistent => {
                    Some("persistent_wrapper_lost")
                }
                Status::Orphaned => Some("wrapper_lost"),
                Status::Interrupted => Some("completion_unknown"),
                _ => None,
            }
        };
        Observed {
            interrupted_at: self.interrupted_at.is_none().then_some(()),
            elapsed_ms: (self.end().unwrap_or(now) - timestamp(&self.started_at).unwrap_or(now))
                .max(0),
            observed_pids: members,
            unverified_group_pids: unverified,
            live_cpu_time_ms: child.and_then(|_| number(cpu_ms)),
            live_rss_bytes: child.map(|_| rss),
            cpu_accounting: if self.finished_at.is_some() {
                "reaped_child"
            } else {
                "live_tree_snapshot"
            },
            ownership: if child.is_some() {
                "pid_and_start_time"
            } else {
                "unverified"
            },
            attention,
            record: self,
        }
    }
}

pub(super) fn number(value: f64) -> Option<Number> {
    if value.fract() == 0. && (0.0..=9_007_199_254_740_991.).contains(&value) {
        Some(Number::from(value as u64))
    } else {
        Number::from_f64(value)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Observed {
    #[serde(flatten)]
    pub record: Record,
    // Older records did not have this field. The public projection always
    // includes it, immediately after the saved fields if it was absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    interrupted_at: Option<()>,
    pub elapsed_ms: i64,
    pub(super) observed_pids: Vec<u32>,
    unverified_group_pids: Vec<u32>,
    pub live_cpu_time_ms: Option<Number>,
    live_rss_bytes: Option<u64>,
    cpu_accounting: &'static str,
    ownership: &'static str,
    attention: Option<&'static str>,
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    pub const ID: &str = "11111111-1111-4111-8111-111111111111";
    pub fn example() -> Record {
        Record::parse(ID,&serde_json::to_vec(&serde_json::json!({
            "version":1,"id":ID,"project":"demo","projectRoot":"/demo","executable":"task",
            "wrapper":{"pid":100,"birth":"wrapper"},"child":{"pid":101,"birth":"child"},
            "ownsProcessGroup":true,"processGroupId":101,"lifetime":"persistent","timeoutMs":null,
            "startedAt":"2026-01-01T00:00:00.000Z","finishedAt":null,"status":"running",
            "exitCode":null,"cpuTimeMs":null,"maxRssBytes":null,"argv":["NOT_PROJECTED"]
        })).unwrap()).unwrap()
    }
    #[test]
    fn observe_uses_birth_and_never_treats_a_group_alone_as_ownership() {
        let now = timestamp(&example().started_at).unwrap() + 150000;
        let observe = |snapshot| serde_json::to_value(example().observe(snapshot, now)).unwrap();
        let lost=Snapshot::parse("101 1 101 02:30 00:02 8 child\n102 101 102 02:20 00:01 9 nested\n103 1 101 02:00 00:04 3 sibling\n").unwrap();
        let orphan = observe(Some(&lost));
        assert_eq!(orphan["status"], "orphaned");
        assert_eq!(orphan["attention"], "persistent_wrapper_lost");
        assert_eq!(orphan["observedPids"], serde_json::json!([101, 102, 103]));
        assert_eq!(orphan["liveCpuTimeMs"], 7000);
        assert_eq!(orphan["liveRssBytes"], 20 * 1024);
        assert!(!orphan.to_string().contains("NOT_PROJECTED"));
        let reused = Snapshot::parse("101 1 101 00:05 00:01 9 reused\n").unwrap();
        let r = observe(Some(&reused));
        assert_eq!(r["ownership"], "unverified");
        assert_eq!(r["attention"], "group_members_require_review");
        assert_eq!(r["unverifiedGroupPids"], serde_json::json!([101]));
        assert!(r["liveCpuTimeMs"].is_null());
        assert_eq!(observe(None)["status"], "unknown");
        assert!(example().stale(&reused, now));
        assert!(!example().stale(&lost, now));
        let mut unknown = example();
        unknown.child.birth = None;
        assert!(!unknown.stale(&reused, now));
        assert!(!example().stale(&reused, now - 85000));
    }
}
