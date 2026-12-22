//! Account for descendants of managed host commands before grouping background
//! tools. The same process may be visible to a project and one of its children.
use super::{
    processes::{Snapshot, system_ps},
    record::{Record, Status, timestamp},
    store::Store,
};
use crate::{output, process::Task, settings};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

#[derive(Default)]
pub(crate) struct Usage {
    pub rows: Vec<Value>,
    pub total: Value,
}

pub(crate) struct Sources {
    home: PathBuf,
    records: Vec<Record>,
    store: Option<Store>,
}
type Owners = HashMap<u32, Option<String>>;

fn pid(path: &Path) -> Option<u32> {
    let data = settings::read_regular(path, 64).ok()?;
    std::str::from_utf8(&data).ok()?.trim().parse().ok()
}

impl Sources {
    pub fn open() -> Option<Self> {
        let home = settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?;
        let store = Store::open(&home)?;
        let records = match &store {
            Some(s) => s.records()?,
            None => vec![],
        };
        Some(Self {
            home,
            records,
            store,
        })
    }

    pub fn sample(mut self, signal: &AtomicUsize, included: impl Fn(&str) -> bool) -> Usage {
        let mut owners = Owners::new();
        for (file, name) in [
            ("daemon/hackd.pid", "hackd"),
            ("cloudflare/cloudflared.pid", "cloudflared"),
        ] {
            if let Some(id) = pid(&self.home.join(file)) {
                owners.insert(id, Some(name.to_owned()));
            }
        }
        if !self.records.is_empty()
            && let Some(snapshot) = Snapshot::read(None, signal)
        {
            let stamp = output::now();
            if let Some(s) = self.store {
                s.reconcile(&mut self.records, &snapshot, &stamp)
            }
            if let Some(now) = timestamp(&stamp) {
                owners.extend(tracked(self.records, &snapshot, now, included));
            }
        }
        let Some(ps) = system_ps() else {
            return Usage::default();
        };
        let mut command = Command::new(ps);
        command
            .env_clear()
            .env("LC_ALL", "C")
            .env("PATH", "/usr/bin:/bin")
            .args(["-axo", "pid=,pcpu=,rss=,command="]);
        let data = Task::inspect(&mut command, signal, Duration::from_secs(2)).unwrap_or_default();
        group(&String::from_utf8_lossy(&data), &owners)
    }
}

fn tracked(
    mut records: Vec<Record>,
    snapshot: &Snapshot,
    now: i64,
    included: impl Fn(&str) -> bool,
) -> Owners {
    records.retain(|r| r.status == Status::Running);
    records.sort_by_cached_key(|r| std::cmp::Reverse(snapshot.depth(r.child.pid)));
    let mut owners = Owners::new();
    for record in records {
        let name = included(&record.project)
            .then(|| format!("host:{}:{}", record.project, record.executable));
        for pid in record.observe(Some(snapshot), now).observed_pids {
            owners.entry(pid).or_insert_with(|| name.clone());
        }
    }
    owners
}

fn kind<'a>(words: impl Iterator<Item = &'a str>) -> Option<&'static str> {
    let cmd = words.collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    [
        ("cloudflared", "cloudflared"),
        ("tailscaled", "tailscaled"),
        (" hack tui", "hack tui"),
        (" hack remote", "hack remote"),
        (" hack logs", "log-stream"),
        (" log-pipe", "log-stream"),
    ]
    .into_iter()
    .find_map(|(needle, name)| cmd.contains(needle).then_some(name))
}

#[derive(Default)]
struct Group {
    cpu: Option<f64>,
    mem: Option<u64>,
    pids: Vec<u32>,
}
impl Group {
    fn add(&mut self, cpu: Option<f64>, mem: Option<u64>) {
        if let Some(n) = cpu {
            self.cpu = Some(self.cpu.unwrap_or_default() + n);
        }
        if let Some(n) = mem {
            self.mem = Some(self.mem.unwrap_or_default().saturating_add(n));
        }
    }
    fn row(&self, name: &str) -> Value {
        let cpu = self.cpu.map(|c| {
            if c.fract() == 0.0 {
                json!(c as u64)
            } else {
                json!(c)
            }
        });
        json!({"name":name,"cpuPercent":cpu,"memBytes":self.mem,"processes":self.pids.len(),"pids":self.pids})
    }
}

fn group(table: &str, owners: &Owners) -> Usage {
    let mut groups = HashMap::<&str, Group>::new();
    for line in table.lines() {
        let mut fields = line.split_whitespace();
        let Some(id) = fields.next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Some(cpu) = fields
            .next()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        else {
            continue;
        };
        let Some(rss) = fields.next().and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let Some(exe) = fields.next() else { continue };
        let name = match owners.get(&id) {
            Some(name) => name.as_deref(),
            None => kind(std::iter::once(exe).chain(fields)),
        };
        let Some(name) = name else { continue };
        let bucket = groups.entry(name).or_default();
        bucket.pids.push(id);
        bucket.add(
            cpu.parse::<f64>().ok().filter(|n| n.is_finite()),
            rss.checked_mul(1024),
        );
    }
    let mut entries: Vec<_> = groups.into_iter().collect();
    entries.sort_by(|a, b| output::locale_cmp(a.0, b.0));
    let mut total = Group::default();
    let mut rows = Vec::new();
    for (name, mut row) in entries {
        rows.push(row.row(name));
        total.add(row.cpu, row.mem);
        total.pids.append(&mut row.pids);
    }
    Usage {
        total: if rows.is_empty() {
            Value::Null
        } else {
            total.row("host")
        },
        rows,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filtered_owners_still_claim_children_and_argv_never_reaches_rows() {
        let owners = Owners::from([(5, None), (3, Some("host:demo:web".into()))]);
        let report = group(
            "  3 1.2 10 /bin/cloudflared marker\n4 5.0 7 /tool   hack logs marker\n  5 3.5 3 /bin/tailscaled\n6 1 1 /bin/log log-pipe\n7 2 8 unrelated",
            &owners,
        );
        assert_eq!(report.rows.len(), 2);
        assert_eq!(report.rows[0]["name"], "host:demo:web");
        assert_eq!(report.rows[1]["name"], "log-stream");
        assert_eq!(
            report.total,
            json!({"name":"host","cpuPercent":7.2,"memBytes":18432,"processes":3,"pids":[3,4,6]})
        );
        assert!(!json!(report.rows).to_string().contains("marker"));
    }

    #[test]
    fn nested_owner_wins_even_when_filtered_out() {
        let parent = super::super::record::tests::example();
        let now = timestamp(&parent.started_at).unwrap() + 150_000;
        let mut nested = parent.clone();
        nested.project = "other".into();
        nested.child.pid = 102;
        nested.child.birth = Some("nested".into());
        nested.process_group_id = Some(102);
        let s=Snapshot::parse("101 1 101 02:30 00:02 8 child\n102 101 102 02:20 00:01 9 nested\n103 102 102 02:00 00:04 3 worker\n").unwrap();
        let claimed = tracked(vec![parent, nested], &s, now, |name| name == "demo");
        assert_eq!(claimed[&101].as_deref(), Some("host:demo:task"));
        assert_eq!(claimed[&102], None);
        assert_eq!(claimed[&103], None);
    }
}
