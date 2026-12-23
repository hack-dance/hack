//! Both clients use a private version-one journal beside the manifest.
//! Hold the shared apply lock across every journal and manifest update.
use super::{Fix, Request, Selection, State, Target, Work, agent, output, process, settings};
use crate::{
    registry_lock::{Claim, wait},
    saved::Directory,
    upgrade::{
        manifest::{Image, LIMIT},
        snapshot::{self, Snapshot},
        targets::{self, Gap},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::Metadata,
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::Duration,
};

const KIND: &str = "hack-upgrade-apply";
const JOURNAL: &str = "journal.json";
const PURPOSE: &str = "hack upgrade apply";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Progress {
    Applying,
    Applied,
    Failed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Coverage {
    pub snapshot_id: String,
    pub manifest_path: PathBuf,
    pub files: usize,
    pub complete: bool,
    pub gaps: Vec<Gap>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    kind: String,
    started_at: String,
    updated_at: String,
    state: Progress,
    cli_version: String,
    filters: Selection,
    snapshot: Coverage,
    targets: Vec<Target>,
    notes: Vec<String>,
}

pub(super) struct Recovery {
    snapshot: Snapshot,
    previous: Option<Metadata>,
    journal: Journal,
}

fn absolute(path: &Path) -> bool {
    path.is_absolute()
        && settings::absolute(path).is_some_and(|p| p.as_os_str() == path.as_os_str())
}

impl Recovery {
    pub(super) fn load(path: &Path) -> Option<Self> {
        let snapshot = Snapshot::load(path)?;
        if snapshot.manifest.purpose != PURPOSE {
            return None;
        }
        let (meta, data) =
            snapshot::read(&snapshot.dir.path().join(JOURNAL), LIMIT, true).ok()??;
        let journal: Journal = serde_json::from_slice(&data).ok()?;
        let c = &journal.snapshot;
        if journal.version != 1
            || journal.kind != KIND
            || c.snapshot_id != snapshot.manifest.id
            || c.manifest_path != snapshot.path
            || c.files != snapshot.manifest.entries.len()
            || journal.filters.only.iter().any(|s| Fix::parse(s).is_none())
        {
            return None;
        }
        let mut seen = HashSet::new();
        for t in &journal.targets {
            if !absolute(&t.root)
                || !seen.insert((t.fix, &t.root))
                || t.paths().iter().any(|p| !absolute(p))
                || t.backup_manifest.as_ref().is_some_and(|p| p != path)
                || (!journal.filters.only.is_empty()
                    && !journal
                        .filters
                        .only
                        .iter()
                        .any(|s| Fix::parse(s) == Some(t.fix)))
                || journal
                    .filters
                    .project
                    .as_ref()
                    .is_some_and(|p| t.project.as_ref() != Some(p))
                || (t.project.is_none() && t.fix != Fix::AgentIntegrations)
            {
                return None;
            }
        }
        snapshot.current()?;
        Some(Self {
            snapshot,
            previous: Some(meta),
            journal,
        })
    }

    pub(super) fn selection(&self) -> Selection {
        self.journal.filters.clone()
    }
    pub(super) fn work(&self) -> Work {
        Work {
            targets: self.journal.targets.clone(),
            notes: self.journal.notes.clone(),
        }
    }
    pub(super) fn manifest_path(&self) -> &Path {
        &self.snapshot.path
    }
    pub(super) fn directory(&self) -> &Path {
        self.snapshot.dir.path()
    }

    pub(super) fn create(
        req: &Request<'_>,
        filters: Selection,
        work: &Work,
    ) -> Result<Self, String> {
        let mut coverage = targets::collect(req.signal)
            .ok_or("The snapshot inputs could not be read; nothing was changed.")?;
        for target in work.targets.iter().filter(|t| t.status != State::Skipped) {
            match target.fix {
                Fix::IgnoreRules => {
                    if let Some(dir) = &target.dir {
                        coverage.add(
                            dir.join(".gitignore"),
                            format!("project {}: .hack/.gitignore", target.scope),
                        )
                    }
                }
                Fix::EnvKeyPermissions => {
                    for path in target.paths() {
                        coverage.add(
                            path.clone(),
                            format!("project {}: env key permissions", target.scope),
                        )
                    }
                }
                Fix::AgentIntegrations => {
                    for entry in
                        agent::upgrade_files(&target.root, req.home, target.project.is_none())
                    {
                        if !entry.blocked && target.paths().contains(&entry.path) {
                            coverage.add(
                                entry.path,
                                format!("agent {}: {}", target.root.display(), entry.target),
                            )
                        }
                    }
                }
            }
        }
        if process::interrupted_exit(req.signal).is_some() {
            return Err("Upgrade interrupted.".into());
        }
        let snapshot = snapshot::create(req.root, PURPOSE, coverage.targets)
            .map_err(|problem| super::snapshot_error(req.root, &problem))?;
        let now = output::now();
        let journal = Journal {
            version: 1,
            kind: KIND.into(),
            started_at: now.clone(),
            updated_at: now,
            state: Progress::Applying,
            cli_version: crate::cli::VERSION.into(),
            filters,
            snapshot: Coverage {
                snapshot_id: snapshot.manifest.id.clone(),
                manifest_path: snapshot.path.clone(),
                files: snapshot.manifest.entries.len(),
                complete: coverage.gaps.is_empty(),
                gaps: coverage.gaps,
            },
            targets: vec![],
            notes: work.notes.clone(),
        };
        Ok(Self {
            snapshot,
            previous: None,
            journal,
        })
    }
}

fn invalid() -> io::Error {
    io::Error::other("Upgrade recovery state changed")
}

pub(super) struct Session<'a> {
    pub snapshot: Snapshot,
    claim: Claim<'a>,
    pub signal: &'a AtomicUsize,
    previous: Option<Metadata>,
}

impl Session<'_> {
    pub(super) fn valid(&self) -> Option<()> {
        if process::interrupted_exit(self.signal).is_some() {
            return None;
        }
        self.claim.owns()?;
        self.snapshot.current()?;
        let path = self.snapshot.dir.path().join(JOURNAL);
        match (&self.previous, path.symlink_metadata()) {
            (Some(meta), Ok(named)) if snapshot::same(meta, &named) => Some(()),
            (None, Err(e)) if e.kind() == io::ErrorKind::NotFound => Some(()),
            _ => None,
        }
    }

    fn save(&mut self, journal: &mut Journal) -> Option<()> {
        self.valid()?;
        journal.updated_at = output::now();
        let data = serde_json::to_vec_pretty(journal).ok()?;
        if data.len() > LIMIT {
            return None;
        }
        self.snapshot
            .dir
            .publish_secret(c"journal.json", &data, self.previous.is_none(), || {
                self.valid().ok_or_else(invalid)
            })
            .ok()?;
        self.snapshot.dir.sync().ok()?;
        let (meta, actual) =
            snapshot::read(&self.snapshot.dir.path().join(JOURNAL), LIMIT, true).ok()??;
        if *actual != data {
            return None;
        }
        self.previous = Some(meta);
        self.valid()
    }

    /// Record only bytes and mode we independently computed. Never turn
    /// a concurrent edit into this run's trusted rollback input.
    pub(super) fn record(&mut self, outputs: &[(PathBuf, Image)]) -> Option<()> {
        self.valid()?;
        if outputs.is_empty() {
            return Some(());
        }
        let mut manifest = self.snapshot.manifest.clone();
        for (path, expected) in outputs {
            let entry = manifest.entries.iter_mut().find(|e| e.path == *path)?;
            if entry.before != Image::Absent {
                self.snapshot.blob(&entry.before)?;
            }
            entry.after = Some(expected.clone());
        }
        manifest.updated_at = output::now();
        let bytes = serde_json::to_vec_pretty(&manifest).ok()?;
        if bytes.len() > LIMIT {
            return None;
        }
        self.snapshot
            .dir
            .publish_secret(c"manifest.json", &bytes, false, || {
                self.valid().ok_or_else(invalid)?;
                for (path, expected) in outputs {
                    if snapshot::inspect(path).map_err(|_| invalid())?.0 != *expected {
                        return Err(invalid());
                    }
                }
                self.valid().ok_or_else(invalid)
            })
            .ok()?;
        self.snapshot.dir.sync().ok()?;
        let updated = Snapshot::load(&self.snapshot.path)?;
        if updated.manifest != manifest {
            return None;
        }
        self.snapshot = updated;
        self.valid()
    }
}

pub(super) fn execute(
    req: &Request<'_>,
    recovery: Recovery,
    mut work: Work,
) -> Option<(Coverage, Work, bool)> {
    let Recovery {
        snapshot,
        previous,
        mut journal,
    } = recovery;
    let dir = Directory::hold(snapshot.dir.path(), true)?;
    let claim = wait::acquire(&dir, c"apply.lock", req.signal, Duration::from_secs(1)).ok()?;
    let mut session = Session {
        snapshot,
        claim,
        signal: req.signal,
        previous,
    };
    let resume = session.previous.is_some();
    // Skipped scopes appear first in the results. Preserve the last
    // durable status of each pending target on every recovery checkpoint.
    work.targets.sort_by_key(|t| t.status != State::Skipped);
    journal.targets = work.targets;
    journal.state = Progress::Applying;
    session.save(&mut journal)?;
    for index in 0..journal.targets.len() {
        let prior = journal.targets[index].clone();
        if prior.status == State::Skipped {
            continue;
        }
        if !prior.status.finished() {
            let target = &mut journal.targets[index];
            target.outcome(State::Started, None);
            if target.fix == Fix::AgentIntegrations {
                target.backup_manifest = Some(session.snapshot.path.clone())
            }
        }
        session.save(&mut journal)?;
        let outcome = super::write::apply(req, &mut session, prior, resume);
        journal.targets[index] = outcome;
        session.save(&mut journal)?;
    }
    let done = journal.targets.iter().all(|t| t.status.finished());
    journal.state = if done {
        Progress::Applied
    } else {
        Progress::Failed
    };
    session.save(&mut journal)?;
    Some((
        journal.snapshot,
        Work {
            targets: journal.targets,
            notes: journal.notes,
        },
        done,
    ))
}
