//! A single, payload-free process snapshot for host-command diagnostics.
//! Host diagnostics use the caller's timezone. Command journals use UTC.
use crate::process::Task;
use std::{
    collections::{HashMap, HashSet},
    env,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

pub(crate) struct Row {
    pub pid: u32,
    parent: u32,
    pub group: u32,
    pub elapsed_ms: f64,
    pub cpu_ms: f64,
    pub rss_bytes: u64,
    pub birth: String,
}

fn duration(raw: &str) -> Option<f64> {
    let (days, clock) = raw.split_once('-').unwrap_or(("0", raw));
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, "0"));
    let mut fields = clock.split(':');
    let count = fields.clone().count();
    if !(2..=3).contains(&count)
        || fraction.is_empty()
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let seconds = fields.try_fold(0u64, |acc, s| {
        acc.checked_mul(60)?.checked_add(s.parse().ok()?)
    })?;
    let total = days
        .parse::<u64>()
        .ok()?
        .checked_mul(86400)?
        .checked_add(seconds)?;
    Some((total as f64 + format!("0.{fraction}").parse::<f64>().ok()?) * 1000.)
}

impl Row {
    // A process exiting during ps can have one or more "-" columns.
    // Keep its PID as unavailable. A malformed or truncated row still
    // invalidates the entire census, as does any duplicate PID.
    fn parse(line: &str) -> Option<(u32, Option<Self>)> {
        let mut words = line.split_ascii_whitespace();
        let pid = words.next()?.parse().ok()?;
        let parent = words.next()?.parse().ok()?;
        let group = words.next()?.parse().ok()?;
        let elapsed = words.next()?;
        let cpu = words.next()?;
        let rss = words.next()?;
        let birth = words.collect::<Vec<_>>().join(" ");
        if birth.is_empty() {
            return None;
        }
        let measure = |s: &str| {
            if s == "-" {
                Some(None)
            } else {
                duration(s).map(Some)
            }
        };
        let elapsed_ms = measure(elapsed)?;
        let cpu_ms = measure(cpu)?;
        let rss_bytes = if rss == "-" {
            None
        } else {
            Some(rss.parse::<u64>().ok()?.checked_mul(1024)?)
        };
        let row = match (elapsed_ms, cpu_ms, rss_bytes) {
            (Some(elapsed_ms), Some(cpu_ms), Some(rss_bytes)) if birth != "-" => Some(Self {
                pid,
                parent,
                group,
                elapsed_ms,
                cpu_ms,
                rss_bytes,
                birth,
            }),
            _ => None,
        };
        Some((pid, row))
    }
}

pub(crate) struct Snapshot {
    rows: Vec<Row>,
    by_pid: HashMap<u32, Option<usize>>,
    children: HashMap<u32, Vec<u32>>,
}

// Fixed system locations, including Linux's /bin -> usr/bin. Reject
// replaceable ancestors. Never search a project's PATH for the observer.
pub(crate) fn system_ps() -> Option<PathBuf> {
    let trusted = |path: &Path| {
        path.ancestors().all(|p| {
            p.metadata()
                .is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0)
        })
    };
    ["/bin/ps", "/usr/bin/ps"]
        .into_iter()
        .filter(|p| cfg!(target_os = "linux") || *p == "/bin/ps")
        .find_map(|name| {
            let path = Path::new(name);
            let real = path.canonicalize().ok()?;
            (trusted(path) && trusted(&real) && real.is_file()).then_some(real)
        })
}

impl Snapshot {
    pub fn read(pair: Option<(u32, u32)>, signal: &AtomicUsize) -> Option<Self> {
        Self::read_table(
            pair.map(|(wrapper, child)| format!("{wrapper},{child}")),
            false,
            signal,
        )
    }
    pub(crate) fn commands(pids: Option<&[u32]>, signal: &AtomicUsize) -> Option<Self> {
        let list = pids.map(|pids| {
            let ids: std::collections::BTreeSet<_> =
                pids.iter().copied().chain([std::process::id()]).collect();
            ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
        });
        Self::read_table(list, true, signal)
    }

    fn read_table(pids: Option<String>, utc: bool, signal: &AtomicUsize) -> Option<Self> {
        let mut command = Command::new(system_ps()?);
        command
            .env_clear()
            .env("LC_ALL", "C")
            .env("PATH", "/usr/bin:/bin");
        if utc {
            command.env("TZ", "UTC0");
        } else if let Some(tz) = env::var_os("TZ") {
            command.env("TZ", tz);
        }
        match pids {
            Some(ids) => command.arg("-p").arg(ids),
            None => command.arg("-A"),
        };
        command.args(["-o", "pid=,ppid=,pgid=,etime=,time=,rss=,lstart="]);
        let data = Task::inspect(&mut command, signal, Duration::from_secs(2))?;
        let snapshot = Self::parse(std::str::from_utf8(&data).ok()?)?;
        // An empty or incomplete census must not retire a running receipt.
        snapshot.get(std::process::id())?;
        Some(snapshot)
    }
    pub fn parse(text: &str) -> Option<Self> {
        let mut by_pid = HashMap::new();
        let mut children = HashMap::<_, Vec<_>>::new();
        let mut rows = Vec::new();
        for line in text.lines().filter(|s| !s.trim().is_empty()) {
            let (pid, row) = Row::parse(line)?;
            if by_pid
                .insert(pid, row.as_ref().map(|_| rows.len()))
                .is_some()
            {
                return None;
            }
            if let Some(row) = row {
                children.entry(row.parent).or_default().push(row.pid);
                rows.push(row);
            }
        }
        Some(Self {
            rows,
            by_pid,
            children,
        })
    }
    pub fn get(&self, pid: u32) -> Option<&Row> {
        self.rows.get((*self.by_pid.get(&pid)?)?)
    }
    pub fn unavailable(&self, pid: u32) -> bool {
        matches!(self.by_pid.get(&pid), Some(None))
    }
    /// Mirror the persisted lifecycle view, including a surviving group whose leader
    /// and pane have both exited. These metrics never authorize sending a signal.
    pub(super) fn lifecycle_members(
        &self,
        processes: impl Iterator<Item = (Option<u32>, Option<u32>)>,
    ) -> (std::collections::BTreeSet<u32>, Vec<&Row>) {
        let mut stack = vec![];
        let mut leaderless = HashSet::new();
        for (pid, group) in processes {
            if let Some(pane) = pid.and_then(|p| self.get(p)) {
                stack.push(pane.pid);
            } else if let Some(group) = group.filter(|id| !self.by_pid.contains_key(id))
                && pid.is_none_or(|id| !self.by_pid.contains_key(&id))
            {
                leaderless.insert(group);
            }
        }
        stack.extend(
            self.rows
                .iter()
                .filter(|row| leaderless.contains(&row.group))
                .map(|row| row.pid),
        );
        let mut seen = HashSet::new();
        let mut groups = std::collections::BTreeSet::new();
        while let Some(pid) = stack.pop() {
            if seen.insert(pid)
                && let Some(row) = self.get(pid)
            {
                groups.insert(row.group);
                if let Some(children) = self.children.get(&pid) {
                    stack.extend(children);
                }
            }
        }
        let members = self
            .rows
            .iter()
            .filter(|row| groups.contains(&row.group))
            .collect();
        (groups, members)
    }
    pub fn group(&self, group: u32) -> Vec<u32> {
        self.rows
            .iter()
            .filter(|r| r.group == group)
            .map(|r| r.pid)
            .collect()
    }
    pub fn members(&self, child: &Row, owns_group: bool) -> impl Iterator<Item = &Row> {
        let mut visited = HashSet::new();
        let mut stack = vec![child.pid];
        while let Some(pid) = stack.pop() {
            if visited.insert(pid)
                && let Some(children) = self.children.get(&pid)
            {
                stack.extend(children);
            }
        }
        let group = child.group;
        self.rows
            .iter()
            .filter(move |r| visited.contains(&r.pid) || (owns_group && r.group == group))
    }
    pub(super) fn depth(&self, mut pid: u32) -> usize {
        let mut seen = HashSet::new();
        while pid != 0 && seen.insert(pid) {
            pid = self.get(pid).map_or(0, |row| row.parent);
        }
        seen.len()
    }
    pub fn len(&self) -> usize {
        self.by_pid.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unavailable_measurements_preserve_other_rows_and_do_not_prove_absence() {
        let live = "10 1 10 00:01 00:00 10 live\n";
        for tail in [
            "- 00:00 0 exiting",
            "00:01 - 0 exiting",
            "00:00 00:00 - exiting",
            "00:00 00:00 0 -",
            "- - - -",
        ] {
            let raw = format!("{live}101 1 101 {tail}\n");
            let rows = Snapshot::parse(&raw).unwrap();
            assert_eq!(rows.get(10).unwrap().birth, "live");
            assert!(rows.get(101).is_none());
            let receipt = super::super::record::tests::example();
            let now = super::super::record::timestamp(&receipt.started_at).unwrap() + 120_000;
            assert!(!receipt.stale(&rows, now));
            let doc = serde_json::to_value(receipt.observe(Some(&rows), now)).unwrap();
            assert_eq!(doc["status"], "unknown");
            assert!(Snapshot::parse(&format!("{raw}101 1 101 00:01 00:00 0 live\n")).is_none());
        }
        for truncated in [
            "101 1 101 - 00:00 0",
            "101 1 101 - bad 0 -",
            "bad 1 2 - - - -",
        ] {
            assert!(Snapshot::parse(&format!("{live}{truncated}")).is_none());
        }
    }

    #[test]
    fn parse_days_darwin_fractions_and_stable_birth_fields() {
        let text = "  10 1 10 3-05:01:03 0:00.56 55 Wed Dec  2 11:23:44 2026\n11 10 11 00:30 00:00:01 5 born\n12 1 10 00:13 00:00 5 elsewhere\n13 11 11 00:01 00:01 9 next\n";
        let rows = Snapshot::parse(text).unwrap();
        let root = rows.get(10).unwrap();
        assert_eq!(root.birth, "Wed Dec 2 11:23:44 2026");
        assert_eq!(root.elapsed_ms, 277263000.);
        assert_eq!(root.cpu_ms, 560.);
        assert_eq!(root.rss_bytes, 55 * 1024);
        assert_eq!(
            rows.members(root, true).map(|r| r.pid).collect::<Vec<_>>(),
            [10, 11, 12, 13]
        );
        assert_eq!(
            rows.members(root, false).map(|r| r.pid).collect::<Vec<_>>(),
            [10, 11, 13]
        );
        assert!(Snapshot::parse(&format!("{text}incomplete")).is_none());
        assert!(Snapshot::parse(&text.repeat(2)).is_none());
    }

    #[test]
    fn persisted_groups_include_descendants_but_exclude_reused_leaders() {
        let rows=Snapshot::parse("10 1 10 00:30 00:01 5 root\n11 10 11 00:30 00:01 5 child\n12 1 10 00:13 00:00 5 group\n13 1 15 00:01 00:01 9 orphan\n14 13 17 00:01 00:01 9 descendant\n").unwrap();
        let (groups, members) =
            rows.lifecycle_members([(Some(10), Some(10)), (Some(23), Some(15))].into_iter());
        assert_eq!(groups.into_iter().collect::<Vec<_>>(), [10, 11, 15, 17]);
        assert_eq!(members.len(), 5);
        assert!(
            rows.lifecycle_members([(Some(16), Some(10))].into_iter())
                .1
                .is_empty()
        );
    }
}
