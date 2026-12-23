//! Publish optional output only after the frontend owns the answer.
//! A forwarded command must still be able to create its own timing file.
use super::Record;
use crate::{output, saved::Directory, settings};
use std::{
    ffi::CString,
    fs::File,
    io::{self, Write},
    path::Path,
    sync::atomic::AtomicUsize,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Timeline {
    Startup,
    Restart,
    Status,
    Stop,
}

impl Timeline {
    /// Up embeds its startup report in JSON. The other lifecycle commands
    /// can also print a separate timeline alongside a JSON reply.
    pub(crate) fn lifecycle(cmd: &crate::cli::Invocation) -> Option<Self> {
        if !cmd.flag("timings") {
            return None;
        }
        match cmd.path.as_str() {
            "up" if !cmd.flag("json") => Some(Self::Startup),
            "restart" => Some(Self::Restart),
            "down" => Some(Self::Stop),
            _ => None,
        }
    }
}

struct Target {
    parent: Directory,
    name: CString,
}

pub(crate) struct Destination {
    file: Option<Target>,
    timeline: Option<Timeline>,
}

impl Destination {
    pub(crate) fn prepare(
        path: Option<&str>,
        timeline: Option<Timeline>,
        native: &Path,
    ) -> Option<Self> {
        let Some(raw) = path else {
            return Some(Self {
                file: None,
                timeline,
            });
        };
        // Creating a path used by discovery or the selected stores can
        // change the decision. Preserve the original open-before-start
        // order in the lifecycle handler for those destinations.
        let path = std::path::absolute(raw).ok()?;
        let home = settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?;
        let global = std::path::absolute(settings::config_path()?).ok()?;
        if raw.ends_with('/')
            || raw.rsplit('/').next()? == "."
            || path.starts_with(native)
            || path.starts_with(&home)
            || path == global
            || path == global.with_file_name("projects.json")
            || path.components().any(|p| {
                let name = p.as_os_str();
                name.eq_ignore_ascii_case(".hack") || name.eq_ignore_ascii_case(".dev")
            })
        {
            return None;
        }
        let parent = Directory::hold(path.parent()?, false)?;
        let name = CString::new(path.file_name()?.to_str()?).ok()?;
        Some(Self {
            file: Some(Target { parent, name }),
            timeline,
        })
    }

    // Do not truncate an earlier trace, follow a link, or create parents.
    fn create(&self) -> io::Result<Option<File>> {
        let Some(target) = &self.file else {
            return Ok(None);
        };
        target.parent.check().ok_or(io::ErrorKind::InvalidData)?;
        target
            .parent
            .file(&target.name, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)
            .map(Some)
    }

    pub(crate) fn publish(self, records: Vec<Record>, signal: &AtomicUsize) -> Published {
        match self.create() {
            Ok(Some(mut file)) => {
                // A write failure must leave the chosen command result and
                // the in-memory snapshot intact.
                let _ = write_records(&mut file, &records);
            }
            Ok(None) => (),
            Err(_) => {
                // A closed diagnostic pipe must not replace the command's
                // exit status or suppress its JSON response.
                let _ = output::stream::line(
                    io::stderr(),
                    "Could not create the timings file.",
                    signal,
                );
                return Published {
                    records: None,
                    timeline: None,
                };
            }
        }
        Published {
            timeline: self.timeline.map(|kind| timeline(kind, &records)),
            records: Some(records),
        }
    }
}

pub(crate) struct Published {
    pub(crate) records: Option<Vec<Record>>,
    pub(crate) timeline: Option<String>,
}

fn write_records(mut out: impl Write, records: &[Record]) -> io::Result<()> {
    for record in records {
        serde_json::to_writer(&mut out, record)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn ms(us: u64) -> String {
    format!("{} ms", output::tenths(us as f64 / 1000.0))
}

fn timeline(kind: Timeline, records: &[Record]) -> String {
    // These are serial CLI operations on the same clock and anchor. No
    // provider milestone was observed during setup or a status request.
    let Some((total, children)) = records.split_last() else {
        return String::new();
    };
    let title = match kind {
        Timeline::Startup => "Startup",
        Timeline::Restart => "Restart",
        Timeline::Status => "Status",
        Timeline::Stop => "Stop",
    };
    let mut lines = vec![format!("{title} timeline ({})", ms(total.dur_us))];
    if kind == Timeline::Startup {
        lines.push("  All containers started: not observed".into());
        lines.push("  All services ready: not observed".into());
    }
    for record in children {
        let outcome = match record.outcome {
            hack_runtime_core::timings::Outcome::Ok => "ok",
            hack_runtime_core::timings::Outcome::Error => "error",
            hack_runtime_core::timings::Outcome::Cancelled => "cancelled",
            hack_runtime_core::timings::Outcome::Incomplete => "incomplete",
            hack_runtime_core::timings::Outcome::Skipped => "skipped",
            hack_runtime_core::timings::Outcome::Unknown => "unknown",
        };
        lines.push(format!(
            "  +{}  {}  {}  {outcome}",
            ms(record.start_us),
            record.step,
            ms(record.dur_us)
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authored::{tests::Store, timings::Timings};
    use hack_runtime_core::timings::Outcome;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    #[test]
    fn lifecycle_timeline_respects_the_command_and_output_mode() {
        use crate::authored::tests::parse;
        for (args, expected) in [
            (&["up", "--timings"][..], Some(Timeline::Startup)),
            (&["up", "--timings", "--json"], None),
            (&["restart", "--timings", "--json"], Some(Timeline::Restart)),
            (&["restart", "--timings"], Some(Timeline::Restart)),
            (&["restart", "--json"], None),
            (&["down", "--timings", "--json"], Some(Timeline::Stop)),
        ] {
            assert!(Timeline::lifecycle(&parse(args)) == expected, "{args:?}");
        }
        let records = Timings::start().unwrap().complete(false).unwrap();
        let text = timeline(Timeline::Restart, &records);
        assert!(text.starts_with("Restart timeline ("));
        assert!(!text.contains("All containers started"));
    }

    #[test]
    fn the_timeline_and_jsonl_share_host_offsets_and_the_command_outcome() {
        let mut timings = Timings::start().unwrap();
        timings.measure("cli.autostart", || Some(())).unwrap();
        timings.measure("runtime.request", || Some(())).unwrap();
        let mut records = timings.complete(true).unwrap();
        records[0].start_us = 0;
        records[0].dur_us = 1250;
        records[1].start_us = 1750;
        records[1].dur_us = 1150;
        records[2].dur_us = 3100;
        let mut bytes = vec![];
        write_records(&mut bytes, &records).unwrap();
        assert!(bytes.ends_with(b"\n"));
        assert_eq!(
            std::str::from_utf8(&bytes)
                .unwrap()
                .lines()
                .map(|s| Record::parse_line(s).unwrap())
                .collect::<Vec<_>>(),
            records
        );
        assert_eq!(records[2].outcome, Outcome::Error);
        assert_eq!(
            timeline(Timeline::Startup, &records),
            concat!(
                "Startup timeline (3.1 ms)\n",
                "  All containers started: not observed\n  All services ready: not observed\n",
                "  +0.0 ms  cli.autostart  1.3 ms  ok\n  +1.8 ms  runtime.request  1.1 ms  ok"
            )
        );
    }

    #[test]
    fn output_stays_unopened_until_commit_and_cannot_replace_a_winner_or_a_parent() {
        let f = Store::new();
        let root = f.dir.parent().unwrap();
        let parent = root.join("output");
        let log = parent.join("trace.jsonl");
        let native = root.join("home");
        let select =
            |path: &Path| Destination::prepare(path.to_str(), Some(Timeline::Startup), &native);
        fs::create_dir(&parent).unwrap();
        assert!(select(&f.dir.join("trace")).is_none());
        assert!(select(&native).is_none());
        drop(select(&log).unwrap());
        assert!(!log.exists());
        let selected = select(&log).unwrap();
        let records = Timings::start().unwrap().complete(false).unwrap();
        let published = selected.publish(records.clone(), &AtomicUsize::new(0));
        assert_eq!(published.records.as_ref(), Some(&records));
        assert!(published.timeline.unwrap().starts_with("Startup timeline"));
        assert_eq!(
            fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let original = fs::read(&log).unwrap();
        assert!(select(&log).unwrap().create().is_err());
        let link = parent.join("other");
        symlink(&log, &link).unwrap();
        assert!(select(&link).unwrap().create().is_err());
        assert_eq!(fs::read(&log).unwrap(), original);
        let next = select(&parent.join("new")).unwrap();
        let old = root.join("before");
        fs::rename(&parent, &old).unwrap();
        fs::create_dir(&parent).unwrap();
        assert!(next.create().is_err());
        assert!(!parent.join("new").exists() && !old.join("new").exists());
    }
}
