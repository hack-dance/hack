//! Resolve the Ready run's own selection. The compiler sees metadata only.
//! Service values cross the runtime boundary in one private envelope.
mod start;
use super::*;
use crate::{compose::service_digest, config::ServicePlan, saved::EnvRecord};
use hack_runtime_core::provider::managed_environment::ServiceInput;
pub(crate) use start::{Draft, Launch};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::AtomicUsize},
};

/// Absent means "follow the default". Explicit null means "base",
/// even when a local file or the project selects another overlay.
#[derive(Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Selectors {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    overlay: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    profiles: Option<Vec<String>>,
}

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl Selectors {
    fn valid(&self) -> bool {
        self.overlay
            .as_ref()
            .and_then(Option::as_ref)
            .is_none_or(|name| {
                name.len() <= 128
                    && name.split('-').all(|part| {
                        !part.is_empty()
                            && part
                                .bytes()
                                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
                    })
            })
            && self
                .profiles
                .as_ref()
                .is_none_or(|profiles| settings::valid_profiles(profiles).is_some())
    }

    fn plan(
        &self,
        project: &Project,
        branch: Option<&str>,
        service: &str,
        signal: &AtomicUsize,
    ) -> Option<ServicePlan> {
        ServicePlan::prepare(
            project,
            branch,
            self.profiles.as_deref().unwrap_or_default(),
            self.overlay.clone(),
            service,
            signal,
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Fingerprint {
    version: u8,
    salt: String,
    services: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u8,
    owner: String,
    run: String,
    selection: Selectors,
    fingerprint: Fingerprint,
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn valid_environment_record(bytes: &[u8]) -> bool {
    Entry::read(bytes).is_some()
}

impl Entry {
    fn read(bytes: &[u8]) -> Option<Self> {
        let entry = serde_json::from_slice::<Self>(bytes).ok()?;
        let record = &entry.fingerprint;
        (entry.version == 1
            && entry.owner == "authored"
            && lower_hex(&entry.run, 32)
            && entry.selection.valid()
            && record.version == 1
            && lower_hex(&record.salt, 32)
            && record.services.iter().all(|(service, digest)| {
                (1..=128).contains(&service.len())
                    && service.as_bytes()[0].is_ascii_alphanumeric()
                    && service
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                    && lower_hex(digest, 64)
            }))
        .then_some(entry)
    }
}

/// The launcher checks for any local env layer by filename when a Ready
/// run has no usable startup selection. This check must never follow a
/// symlink or open a FIFO, an encrypted layer or a provider reference.
fn layer_names(dir: &Path, primary: bool) -> Option<bool> {
    let mut found = false;
    for entry in fs::read_dir(dir).ok()? {
        let name = entry.ok()?.file_name();
        let name = name.to_str()?;
        let folded = name.to_ascii_lowercase();
        if folded.starts_with("hack.env.") && folded.ends_with(".yaml") {
            // Case-insensitive volumes may resolve a canonical local path
            // through a differently cased entry. Its presence is enough to
            // refuse an unrecorded selection without reading the file.
            let candidate = if primary { folded.as_str() } else { name };
            let middle = candidate.strip_prefix("hack.env.")?.strip_suffix(".yaml")?;
            if middle.is_empty() || middle.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
                return None;
            }
            found |= !primary || middle == "local" || middle.ends_with(".local");
        }
    }
    Some(found)
}

fn without_selection(project: &Project, signal: &AtomicUsize) -> Option<Admission> {
    use crate::worktree;

    if signal.load(Ordering::Relaxed) != 0 {
        return None;
    }
    if layer_names(&project.dir, false)? {
        return Some(Admission::Unrecorded);
    }
    let source = match worktree::enclosing(&project.root)? {
        // Only an authored project at the checkout root inherits primary-local
        // layers. Pin the enclosing checkout once, then recheck its identity
        // and the nested project's own layer names before each delivery.
        Some(root) if root != project.root => {
            let repo = worktree::GitFileCheckout::inspect(root, &project.root, signal)?;
            if layer_names(&project.dir, false)? {
                return Some(Admission::Unrecorded);
            }
            Source::Nested(Box::new(repo))
        }
        Some(root) if primary_layers(root, signal)? => return Some(Admission::Unrecorded),
        _ => Source::Empty,
    };
    Some(Admission::Ready(Inputs {
        source,
        private: None,
    }))
}

fn primary_layers(root: &Path, signal: &AtomicUsize) -> Option<bool> {
    use crate::worktree;
    use hack_config_compiler::{CompileResult, compile};

    if !worktree::enabled() {
        return Some(false);
    }
    let authored = Authored::from_root(root)?;
    let CompileResult::Success { plan, .. } = compile(authored.text.as_bytes(), &[]) else {
        return None;
    };
    if !plan.worktree.inherit_local {
        return authored.unchanged().then_some(false);
    }
    let link = worktree::linked(root, signal)??;
    let primary = Authored::from_root(&link.primary)?;
    let found = layer_names(&link.primary.join(".hack"), true)?;
    (primary.unchanged() && authored.unchanged() && link.unchanged(root, signal)).then_some(found)
}

pub(super) enum Admission {
    Unrecorded,
    External(String),
    Ready(Inputs),
}

enum Source {
    Recorded(Box<ServicePlan>),
    Empty,
    Nested(Box<crate::worktree::GitFileCheckout>),
}

pub(super) struct Inputs {
    source: Source,
    pub(super) private: Option<ServiceInput>,
}

impl Inputs {
    pub(super) fn acquire(
        session: &mut Session,
        branch: Option<&str>,
        service: &str,
        signal: &AtomicUsize,
    ) -> Option<Admission> {
        if signal.load(Ordering::Relaxed) != 0 {
            return None;
        }
        let project = &session.project;
        let selected = session
            .saved
            .fingerprint(&project.dir, branch)?
            .map(Entry::read);
        let entry = match selected {
            Some(None) => return None,
            Some(Some(entry)) if &entry.run == session.saved.run.as_ref()? => entry,
            _ => return without_selection(project, signal),
        };
        let plan = entry.selection.plan(project, branch, service, signal)?;
        if let Some(issue) = plan.external_issue() {
            plan.check(signal)?;
            session.check()?;
            return Some(Admission::External(issue.to_owned()));
        }
        let values = plan.destinations(&plan.source_values()?)?;
        let private = if values.is_empty() {
            None
        } else {
            let review = session.saved.receipt.as_ref()?.review().review_id();
            Some(ServiceInput::prepare(review, &entry.run, service, values).ok()?)
        };
        let inputs = Self {
            source: Source::Recorded(Box::new(plan)),
            private,
        };
        inputs.check(project, signal)?;
        Some(Admission::Ready(inputs))
    }

    /// Recheck both absence (or a foreign run) and the presence of a
    /// local or inherited layer. A concurrent publication gets a fresh selection.
    pub(super) fn still_unrecorded(session: &Session, signal: &AtomicUsize) -> Option<()> {
        if !matches!(
            without_selection(&session.project, signal)?,
            Admission::Unrecorded
        ) {
            return None;
        }
        session.check()
    }

    pub(super) fn check(&self, project: &Project, signal: &AtomicUsize) -> Option<()> {
        if signal.load(Ordering::Relaxed) != 0 {
            return None;
        }
        match &self.source {
            Source::Recorded(plan) => plan.check(signal),
            Source::Nested(repo) => {
                (!layer_names(&project.dir, false)? && repo.still_bound()).then_some(())
            }
            Source::Empty => matches!(
                without_selection(project, signal)?,
                Admission::Ready(Self {
                    source: Source::Empty,
                    ..
                })
            )
            .then_some(()),
        }
    }
}

/// Only after a confirmed exec. Re-read the record and layers because
/// the command itself may have changed either. Use the source names
/// startup digested, even when several destinations share a source.
/// Failure, timeout and cancellation all leave the answer untouched.
pub(super) fn warning(
    session: &Arc<Session>,
    branch: Option<&str>,
    service: &str,
    signals: &QuitSignals,
) -> Option<String> {
    let session = Arc::clone(session);
    let service = service.to_owned();
    let branch = branch.map(str::to_owned);
    let signal = signals.status.clone();
    bounded_read(&signals.status, Duration::from_secs(5), move || {
        changed(&session, branch.as_deref(), &service, &signal)
    })?
}

fn changed(
    session: &Session,
    branch: Option<&str>,
    service: &str,
    signal: &AtomicUsize,
) -> Option<String> {
    session.completed()?;
    let record = EnvRecord::read(&session.project.dir, branch)?;
    let entry = Entry::read(record.bytes()?)?;
    if &entry.run != session.saved.run.as_ref()? {
        return None;
    }
    let expected = entry.fingerprint.services.get(service)?;
    let salt = u128::from_str_radix(&entry.fingerprint.salt, 16)
        .ok()?
        .to_be_bytes();
    let plan = entry
        .selection
        .plan(&session.project, branch, service, signal)?;
    let actual = service_digest(&salt, &plan.source_values()?)?;
    if &actual == expected {
        return None;
    }
    plan.check(signal)?;
    record.check()?;
    session.completed()?;
    Some(format!(
        "WARNING: Env for service \"{service}\" changed since it started; the running service still uses the env it started with. Run `hack restart` to apply the current env."
    ))
}

/// Compare only selectors given on this invocation. Missing fields in an
/// older run do not mean the user explicitly chose base or no profiles.
#[derive(Default)]
pub(super) struct Requested {
    overlay: Option<Option<String>>,
    profiles: Option<BTreeSet<String>>,
}

impl Requested {
    pub fn parse(cmd: &Invocation) -> Option<Self> {
        let overlay = match cmd.value("env") {
            Some(raw) => Some(config::overlay(raw)?),
            None => None,
        };
        let profiles = match cmd.value("profile") {
            Some(raw) => {
                let names: BTreeSet<_> = raw
                    .split(',')
                    .map(settings::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned)
                    .collect();
                settings::valid_profiles(&names.iter().cloned().collect::<Vec<_>>())?;
                Some(names)
            }
            None => None,
        };
        Some(Self { overlay, profiles })
    }

    pub fn matches(&self, saved: &mut Selection, dir: &Path, branch: Option<&str>) -> Option<bool> {
        if self.overlay.is_none() && self.profiles.is_none() {
            return Some(true);
        }
        let Some(bytes) = saved.fingerprint(dir, branch)? else {
            return Some(false);
        };
        let entry = Entry::read(bytes)?;
        if Some(&entry.run) != saved.run.as_ref() {
            return Some(false);
        }
        let actual = entry.selection;
        let profiles = actual
            .profiles
            .map(|names| names.into_iter().collect::<BTreeSet<_>>());
        Some(
            (self.overlay.is_none() || actual.overlay == self.overlay)
                && (self.profiles.is_none() || profiles == self.profiles),
        )
    }
}
