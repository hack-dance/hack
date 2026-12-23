//! Doctor observes an owner without touching its cleanup epoch. Repair uses
//! exactly the controller lock, ownership checks and retirement path of down.
use super::*;
use crate::compose::{Compose, launch as runtime, mux};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

struct Orphan {
    row: Value,
    launch: runtime::State,
    daemon: String,
    session: Option<mux::Session>,
}

#[derive(Default)]
pub(crate) struct Hygiene {
    orphans: Vec<Orphan>,
    stale: usize,
    unknown: usize,
}

enum Finding {
    Live,
    Stale,
    Orphan(Box<Orphan>),
}

fn eligible(
    row: &Value,
    project: &Project,
    compose: &Compose,
    signal: &AtomicUsize,
) -> Option<Finding> {
    let name = row["composeProject"].as_str()?;
    let branch = match &row["branch"] {
        Value::Null => None,
        Value::String(s) if target::valid(s) => Some(s.as_str()),
        _ => return None,
    };
    let base = &compose.name;
    let expected = branch.map_or_else(|| base.clone(), |b| format!("{base}--{b}"));
    let legacy = branch.map_or_else(
        || format!("{base}--lifecycle"),
        |b| format!("{base}--lifecycle-{b}"),
    );
    if !target::valid(name)
        || name != expected
        || row["projectName"] != *base
        || (row["sessionName"] != format!("{name}--lifecycle") && row["sessionName"] != legacy)
    {
        return None;
    }
    let token = row["ownershipToken"].as_str()?;
    if token.trim().is_empty() {
        return None;
    }
    let session = match row["backend"].as_str()? {
        "tmux" => {
            let Some(session) = mux::lookup(row["sessionName"].as_str()?, signal)? else {
                return Some(Finding::Stale);
            };
            if session.token(signal)?.as_deref() != Some(token) {
                return None;
            }
            Some(session)
        }
        "supervisor" => {
            let receipt = supervisor::observe(&project.dir, row, signal)?;
            if !receipt.unknown_process_names.is_empty() {
                return None;
            }
            if receipt.live_process_names.is_empty() {
                return Some(Finding::Stale);
            }
            None
        }
        _ => return None,
    };
    let start = OffsetDateTime::parse(row["updatedAt"].as_str()?, &Rfc3339).ok()?;
    let launch = runtime::State::read(&project.dir, branch, Some(name))?;
    let client = Client {
        cwd: &project.dir,
        globals: &Values::new(),
        signal,
    };
    let daemon = runtime::identity(&client).ok()?;
    launch.verify(&client).ok()?;
    if !super::super::helpers::remaining_clients(&client, name)?.is_empty() {
        return Some(Finding::Live);
    }
    if (OffsetDateTime::now_utc() - start).whole_seconds() < 300
        || runtime::identity(&client).ok()? != daemon
    {
        return None;
    }
    launch.recheck(&project.dir)?;
    (current(&project.dir, name)?.as_ref() == Some(row)).then(|| {
        Finding::Orphan(Box::new(Orphan {
            row: row.clone(),
            launch,
            daemon,
            session,
        }))
    })
}

impl Orphan {
    fn repair(&self, project: &Project, compose: &Compose, signal: &AtomicUsize) -> Option<()> {
        let name = self.row["composeProject"].as_str()?;
        let controller = Controller {
            entry: RefCell::new(Some(self.row.clone())),
            ..Default::default()
        };
        let verify = || {
            if !project.unchanged() || &Compose::read(project, &project.root)? != compose {
                return None;
            }
            let client = Client {
                cwd: &project.dir,
                globals: &Values::new(),
                signal,
            };
            self.launch.recheck(&project.dir)?;
            self.launch.verify(&client).ok()?;
            if runtime::identity(&client).ok()? != self.daemon
                || !super::super::helpers::remaining_clients(&client, name)?.is_empty()
                || runtime::identity(&client).ok()? != self.daemon
            {
                return None;
            }
            self.launch.recheck(&project.dir)
        };
        controller
            .with_lease(
                &project.dir,
                name,
                signal,
                &|| verify().ok_or_else(conflict),
                |lease| {
                    if let Some(initial) = &self.session {
                        let name = self.row["sessionName"].as_str().ok_or_else(conflict)?;
                        let active = mux::lookup(name, signal).flatten().ok_or_else(conflict)?;
                        if !active.same(initial) {
                            return Err(conflict());
                        }
                    } else {
                        let receipt = supervisor::observe(&project.dir, &self.row, signal)
                            .ok_or_else(conflict)?;
                        if !receipt.unknown_process_names.is_empty()
                            || receipt.live_process_names.is_empty()
                        {
                            return Err(conflict());
                        }
                    }
                    lease.stop()
                },
            )
            .ok()
    }
}

impl Hygiene {
    pub(crate) fn inspect(
        project: &Project,
        compose: &Compose,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let mut result = Self::default();
        for row in lifecycle_records(&project.dir)? {
            match eligible(&row, project, compose, signal) {
                Some(Finding::Live) => (),
                Some(Finding::Stale) => result.stale += 1,
                Some(Finding::Orphan(entry)) => result.orphans.push(*entry),
                None => result.unknown += 1,
            }
        }
        Some(result)
    }

    pub(crate) fn report(&self) -> (bool, String) {
        let mut issues = Vec::new();
        if self.stale > 0 {
            issues.push(format!(
                "{} stale lifecycle entries (run hack down)",
                self.stale
            ));
        }
        if self.unknown > 0 {
            issues.push(format!(
                "{} lifecycle sessions with unverified ownership or runtime status",
                self.unknown
            ));
        }
        if !self.orphans.is_empty() {
            issues.push(format!(
                "{} owned lifecycle session{} without a running instance (run hack doctor --fix)",
                self.orphans.len(),
                if self.orphans.len() == 1 { "" } else { "s" }
            ));
        }
        if issues.is_empty() {
            (
                true,
                "No stale lifecycle entries or orphaned sessions".into(),
            )
        } else {
            (false, issues.join(", "))
        }
    }
    pub(crate) fn repair(
        &self,
        project: &Project,
        compose: &Compose,
        signal: &AtomicUsize,
    ) -> Option<(usize, usize)> {
        if self.orphans.is_empty() {
            return None;
        }
        let done = self
            .orphans
            .iter()
            .filter(|item| item.repair(project, compose, signal).is_some())
            .count();
        Some((done, self.orphans.len()))
    }
}
