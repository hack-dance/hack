//! Snapshot each service between two observations. No bytes are printed until
//! the second observation confirms the boot and each sampled process.
#[path = "follow/mod.rs"]
mod follow;
use super::{Client, Details, status::container_id};
use crate::saved::direct::{Phase, Run, Store};
pub(super) use follow::follow;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

#[derive(Deserialize)]
struct Reply {
    services: Vec<Buffers>,
}
#[derive(Deserialize)]
struct Buffers {
    service: String,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    stdout_dropped_bytes: u64,
    stderr_dropped_bytes: u64,
}
#[derive(Serialize)]
struct Line<'a> {
    stream: &'static str,
    text: &'a str,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    service: &'a str,
    container: &'a str,
    stdout: &'a str,
    stderr: &'a str,
    truncated: bool,
    lines: Vec<Line<'a>>,
    bytes_dropped: u64,
}

impl Buffers {
    fn entry<'a>(&'a self, container: &'a str) -> Entry<'a> {
        let mut lines = vec![];
        if !self.stdout.is_empty() {
            lines.push(Line {
                stream: "stdout",
                text: &self.stdout,
            });
        }
        if !self.stderr.is_empty() {
            lines.push(Line {
                stream: "stderr",
                text: &self.stderr,
            });
        }
        Entry {
            service: &self.service,
            container,
            stdout: &self.stdout,
            stderr: &self.stderr,
            truncated: self.stdout_truncated || self.stderr_truncated,
            lines,
            bytes_dropped: self.stdout_dropped_bytes + self.stderr_dropped_bytes,
        }
    }
}

pub(super) struct Snapshot {
    run: String,
    single: bool,
    exited: bool,
    services: Vec<(Buffers, String)>,
    skipped: Vec<String>,
}
#[derive(Serialize)]
struct Document<'a, T> {
    backend: &'static str,
    run: &'a str,
    #[serde(flatten)]
    data: T,
}
#[derive(Serialize)]
struct All<'a> {
    services: Vec<Entry<'a>>,
    skipped: &'a [String],
}

impl Snapshot {
    pub fn read(
        client: &Client<'_>,
        store: &Store,
        run: &Run,
        service: Option<&str>,
        tail: u16,
    ) -> Option<Self> {
        if run.direct.phase != Phase::Running {
            return None;
        }
        let before = client.status(store, run)?;
        if before.phase != "running" || !before.running {
            return None;
        }
        let mut names = service.map_or_else(|| before.services.clone(), |s| vec![s.into()]);
        names.sort();
        let mut services = Vec::new();
        let mut skipped = Vec::new();
        for name in names {
            let Some(pid) = before.pid(&name) else {
                if service.is_some() {
                    return None;
                }
                skipped.push(name);
                continue;
            };
            let reply: Reply = client.request(
                store,
                run,
                "logs",
                Details {
                    service: Some(&name),
                    tail: Some(tail),
                },
            )?;
            let [row]: [Buffers; 1] = reply.services.try_into().ok()?;
            if row.service != name
                || row.stdout.len() > 3 * 61_440
                || row.stderr.len() > 3 * 61_440
                || row
                    .stdout_dropped_bytes
                    .checked_add(row.stderr_dropped_bytes)?
                    > 9_007_199_254_740_991
            {
                return None;
            }
            services.push((row, container_id(run, &name, pid)?));
        }
        let after = client.status(store, run)?;
        if after.phase != "running"
            || !after.running
            || before.services != after.services
            || services
                .iter()
                .any(|(row, _)| before.pid(&row.service) != after.pid(&row.service))
            || skipped.iter().any(|id| after.pid(id).is_some())
        {
            return None;
        }
        Some(Self {
            run: run.run.clone(),
            single: service.is_some(),
            exited: !services.is_empty()
                && services
                    .iter()
                    .all(|(row, _)| before.exited(&row.service) && after.exited(&row.service)),
            services,
            skipped,
        })
    }

    pub fn render(&self, json: bool, out: &mut Vec<u8>, err: &mut Vec<u8>) -> io::Result<()> {
        let entries: Vec<_> = self
            .services
            .iter()
            .map(|(row, id)| row.entry(id))
            .collect();
        if json {
            if self.single {
                serde_json::to_writer(
                    &mut *out,
                    &Document {
                        backend: "native",
                        run: &self.run,
                        data: &entries[0],
                    },
                )
            } else {
                serde_json::to_writer(
                    &mut *out,
                    &Document {
                        backend: "native",
                        run: &self.run,
                        data: All {
                            services: entries,
                            skipped: &self.skipped,
                        },
                    },
                )
            }
            .map_err(io::Error::other)?;
            return writeln!(out);
        }
        let width = entries
            .iter()
            .map(|entry| entry.service.len())
            .max()
            .unwrap_or(0);
        if self.single {
            writeln!(
                err,
                "Native logs: {}{}",
                entries[0].service,
                if entries[0].truncated {
                    " (truncated; older lines omitted)"
                } else {
                    ""
                }
            )?;
        } else {
            let truncated = entries
                .iter()
                .filter(|entry| entry.truncated)
                .map(|entry| entry.service)
                .collect::<Vec<_>>();
            let note = if truncated.is_empty() {
                String::new()
            } else {
                format!(
                    " (truncated; older lines omitted for {})",
                    truncated.join(", ")
                )
            };
            writeln!(err, "Native logs: all services{note}")?;
        }
        for row in entries {
            for line in row.lines {
                let sink: &mut dyn Write = if line.stream == "stdout" { out } else { err };
                if self.single {
                    sink.write_all(line.text.as_bytes())?;
                } else {
                    for part in line.text.split_terminator('\n') {
                        writeln!(sink, "{:<width$} | {part}", row.service)?;
                    }
                }
            }
        }
        if !self.skipped.is_empty() {
            writeln!(
                err,
                "No container to read for: {}.",
                self.skipped.join(", ")
            )?;
        }
        Ok(())
    }
}
