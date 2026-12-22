//! Match the existing package ranking and service planning without invoking
//! a package manager. The caller repeats the read before publication.
mod backing;
pub(crate) mod packages;
pub(super) mod service;
use sha2::{Digest, Sha256};
#[derive(Clone, PartialEq)]
pub(super) struct Choice {
    pub title: String,
    pub selected: bool,
    pub draft: Draft,
    pub base: String,
    pub next: bool,
    pub warning: Option<String>,
    pub inferred: Option<u16>,
    revision: [u8; 32],
}
impl Choice {
    fn new(candidate: Candidate<'_>, selected: &[Candidate<'_>], root: &Path) -> Option<Self> {
        let mut warnings = vec![];
        let name = candidate.name();
        let port = candidate.http().then(|| candidate.port(&name));
        let draft = candidate.draft(root, name, port, &mut warnings)?;
        let label = candidate
            .pkg
            .name
            .as_deref()
            .unwrap_or(candidate.pkg.dir.to_str()?);
        let title = format!(
            "{label} → {} ({})",
            candidate.script,
            candidate.pkg.dir.display()
        );
        if title.chars().any(char::is_control) {
            return None;
        }
        let selected = selected
            .iter()
            .any(|entry| entry.pkg.dir == candidate.pkg.dir && entry.script == candidate.script);
        let command = candidate.command.to_ascii_lowercase();
        Some(Self {
            title,
            selected,
            draft,
            base: candidate.suggested(None),
            next: command.contains("next") && command.contains("dev"),
            warning: warnings.pop(),
            inferred: service::infer(candidate.command),
            revision: Sha256::digest(candidate.command.as_bytes()).into(),
        })
    }
}
use super::{Draft, inputs, project};
use indexmap::IndexMap;
use packages::Package;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Clone, Copy)]
pub(crate) struct Candidate<'a> {
    pub(crate) pkg: &'a Package,
    pub(crate) script: &'a str,
    pub(crate) command: &'a str,
    rank: u8,
}
impl Candidate<'_> {
    fn suffix(&self) -> &str {
        self.script.split_once(':').map_or("", |(_, suffix)| suffix)
    }
    fn target(&self) -> String {
        ["--filter", "--cwd", "--project", "--prefix"]
            .iter()
            .find_map(|option| service::flag(self.command, option))
            .unwrap_or_else(|| self.suffix())
            .to_lowercase()
    }
    fn shadowed_by<'a>(&self, targets: &BTreeMap<String, &'a str>) -> Option<&'a str> {
        if self.pkg.dir != Path::new(".") {
            return None;
        }
        let key = self.target();
        let file = Path::new(&key);
        let base = file.file_name()?.to_str()?;
        if let Some(script) = targets.get(&key).or_else(|| targets.get(base)) {
            return Some(script);
        }
        if file
            .extension()
            .is_some_and(|ext| ext.as_encoded_bytes().iter().all(u8::is_ascii_alphabetic))
        {
            return targets.get(file.parent()?.file_name()?.to_str()?).copied();
        }
        None
    }
    fn dropped(&self, kept: &str) -> String {
        format!(
            "{}: dropped duplicate/aggregator script \"{}\" — kept \"{kept}\"",
            self.pkg.dir.display(),
            self.script
        )
    }
}

fn select<'a>(all: Vec<Candidate<'a>>, notes: &mut Vec<String>) -> Option<Vec<Candidate<'a>>> {
    let mut targets = BTreeMap::new();
    for candidate in &all {
        let pkg = candidate.pkg;
        if pkg.dir == Path::new(".") {
            continue;
        }
        targets
            .entry(pkg.dir.file_name()?.to_str()?.to_lowercase())
            .or_insert(candidate.script);
        if let Some(name) = &pkg.name {
            targets
                .entry(name.to_lowercase())
                .or_insert(candidate.script);
        }
    }
    let mut groups = IndexMap::<_, Vec<_>>::new();
    for candidate in &all {
        if let Some(kept) = candidate.shadowed_by(&targets) {
            notes.push(candidate.dropped(kept));
            continue;
        }
        groups
            .entry((&candidate.pkg.dir, candidate.suffix()))
            .or_default()
            .push(*candidate);
    }
    let mut selected = vec![];
    for group in groups.into_values() {
        let (kept, others) = group.split_first()?;
        selected.push(*kept);
        notes.extend(others.iter().map(|other| other.dropped(kept.script)));
    }
    Some(selected)
}
fn automatic(selected: &mut Vec<Candidate<'_>>) {
    let dev = |candidate: &Candidate<'_>| {
        candidate.script == "dev" || candidate.script.starts_with("dev:")
    };
    if selected.iter().any(dev) {
        selected.retain(dev)
    }
}

#[derive(Default, PartialEq, Clone)]
pub(super) struct Discovery {
    pub services: Vec<Draft>,
    pub choices: Vec<Choice>,
    pub header: Vec<String>,
    pub info: Vec<String>,
    pub warnings: Vec<String>,
}

impl Discovery {
    pub fn read(root: &Path, native: bool, skip: bool, interactive: bool) -> Option<Self> {
        let mut report = Self::default();
        if skip {
            return Some(report);
        }
        let (packages, _) = packages::workspace(root)?;
        let candidates = packages::candidates(&packages)?;
        if candidates.is_empty() {
            return Some(report);
        }
        let mut selected = select(candidates.clone(), &mut report.info)?;
        if interactive {
            for candidate in candidates {
                report
                    .choices
                    .push(Choice::new(candidate, &selected, root)?);
            }
            backing::collect(root, &packages, native, &mut report)?;
            return Some(report);
        }
        automatic(&mut selected);
        if selected.is_empty() {
            return None;
        }
        let mut names = BTreeSet::new();
        let mut ports = BTreeSet::new();
        let mut changes = vec![];
        for candidate in selected {
            let base = candidate.name();
            let name = service::unique(
                if matches!(base.as_str(), "db" | "redis") {
                    "app"
                } else {
                    &base
                },
                &mut names,
            );
            let mut port = None;
            if candidate.http() {
                let requested = candidate.port(&name);
                let mut assigned = requested;
                while !ports.insert(assigned) {
                    assigned = assigned.checked_add(1)?;
                }
                if assigned != requested {
                    changes.push(format!(
                        "{name}: port {requested} was already taken — reassigned to {assigned}"
                    ))
                }
                port = Some(assigned);
            }
            report
                .services
                .push(candidate.draft(root, name, port, &mut report.warnings)?);
        }
        service::assign(&mut report.services);
        report.warnings.extend(changes);
        backing::collect(root, &packages, native, &mut report)?;
        Some(report)
    }
}
