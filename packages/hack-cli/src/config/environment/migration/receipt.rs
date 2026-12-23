//! Couple cleanup to the layers observed before a successful whole-project
//! launch. A scoped, failed or superseded start never validates later data.
use super::{
    journal::{FileState, Journal, Kind},
    *,
};

#[derive(PartialEq, Eq)]
pub(in crate::config::environment) struct Run {
    journal: Journal,
    layers: Vec<FileState>,
}

fn read(home: &Path, root: &Path) -> Option<Option<Journal>> {
    let path = journal::path(home, root)?;
    journal::read(&path, root).ok()
}

pub(super) fn layer_states(j: &Journal) -> Outcome<Vec<FileState>> {
    let mut seen = BTreeSet::new();
    j.writes
        .iter()
        .filter(|w| matches!(w.kind, Kind::Layer | Kind::LocalLayer))
        .map(|w| &w.after.path)
        .chain(
            j.config_edits
                .iter()
                .flatten()
                .map(|e| &e.after.path)
                .filter(|path| path.extension().is_some_and(|ext| ext == "yaml")),
        )
        .filter(|p| seen.insert(*p))
        .map(|p| FileState::read(p))
        .collect()
}

fn eligible(j: &Journal, dir: &Path, local: bool) -> bool {
    j.state == State::Complete
        && j.project.project_dir == dir
        && (j.compose_repair.as_deref() == Some("complete")
            || local && j.declared() && j.compose_repair.as_deref() == Some("deferred"))
        && j.writes.iter().all(|w| w.done)
}

pub(in crate::config::environment) fn retained(dir: &Path) -> Option<()> {
    inputs_unchanged(dir, false)
}
pub(in crate::config::environment) fn local_inputs(dir: &Path) -> Option<()> {
    inputs_unchanged(dir, true)
}
fn inputs_unchanged(dir: &Path, local: bool) -> Option<()> {
    let home = settings::activated_cli_home()
        .ok()?
        .or_else(settings::home)?;
    let j = read(&home, dir.parent()?)??;
    if !eligible(&j, dir, local) {
        return None;
    }
    let (names, overlays) = dotenv::filenames(dir).ok()?;
    let contract = dir.join("hack.env.json");
    let source = j.sources.iter().find(|s| s.path == contract)?;
    if !rollback::matches(&FileState::read(&contract).ok()?, source) {
        return None;
    }
    let overlays = if j.declared() {
        let names = contract::overlays(dir, None).ok()?;
        if names.iter().any(|name| !j.overlay_names.contains(name)) {
            return None;
        }
        j.overlay_names.clone()
    } else {
        overlays
    };
    let generated = local && names.contains(".env.state.json") && {
        super::super::materialize::generated(&inputs::document(&dir.join(".env.state.json"))??)?;
        inputs::document(&dir.join(".env"))??.starts_with(super::super::materialize::HEADER)
    };
    if overlays != j.overlay_names || !generated && names.contains(".env.state.json") {
        return None;
    }
    for name in
        std::iter::once(".env".to_owned()).chain(overlays.iter().map(|v| format!(".env.{v}")))
    {
        if generated && name == ".env" {
            continue;
        }
        let path = dir.join(&name);
        let source = j.sources.iter().find(|s| s.path == path)?;
        let (state, text) = FileState::load(&path).ok()?;
        if !rollback::matches(&state, source) {
            return None;
        }
        // Docker may still read a retained .env for its own options.
        if let Some(text) = text
            && crate::legacy_env::parse(&text)?.keys().any(|s| {
                !layers::variable(s)
                    || s.starts_with("COMPOSE_")
                    || s.starts_with("DOCKER_")
                    || crate::process::KEY_MATERIAL.contains(&s.as_str())
            })
        {
            return None;
        }
    }
    let compose = dir.join("docker-compose.yml");
    let expected = match j.edit(&compose) {
        Some(e) if e.committed && j.compose_repair_sources.is_none() => &e.after,
        _ => j.revision(&compose)?,
    };
    if !rollback::matches(&FileState::read(&compose).ok()?, expected) {
        return None;
    }
    (inputs::present(&dir.join("hack.env.default.yaml"))?
        || j.declared() && inputs::present(&dir.join("hack.env.local.yaml"))?)
    .then_some(())
}

impl Run {
    pub(in crate::config::environment) fn capture(
        home: &Path,
        project: &Project,
        signal: &AtomicUsize,
    ) -> Option<Result<Option<Self>, &'static str>> {
        let path = journal::path(home, &project.root)?;
        let journal = match journal::read(&path, &project.root) {
            Ok(Some(journal)) => journal,
            Ok(None) => return Some(Ok(None)),
            // A recognized older plan can need the full reader. A failed
            // integrity check cannot authorize an inventory on another path.
            Err(Failure::Transfer) => return None,
            Err(_) => return Some(Err("Cannot verify the environment migration record.")),
        };
        if matches!(journal.state, State::Cleaned | State::RolledBack) {
            return Some(Ok(None));
        }
        if journal.declared() && journal.compose_repair.as_deref() == Some("deferred") {
            // Deferred Compose edits cannot establish cleanup eligibility.
            local_inputs(&project.dir)?;
            return Some(Ok(None));
        }
        if !eligible(&journal, &project.dir, false) {
            return None;
        }
        let ctx = Context {
            selected: project,
            project: journal.project.clone(),
            home: home.into(),
            journal_path: journal::path(home, &project.root)?,
            signal,
        };
        journal.scope(&ctx).ok()?;
        let layers = layer_states(&journal).ok()?;
        Some(Ok(Some(Self { journal, layers })))
    }
    pub(in crate::config::environment) fn record(
        &self,
        home: &Path,
        project: &Project,
        signal: &AtomicUsize,
    ) -> Option<()> {
        let ctx = Context {
            selected: project,
            project: self.journal.project.clone(),
            home: home.into(),
            journal_path: journal::path(home, &project.root)?,
            signal,
        };
        storage::locked(&ctx, |lock| {
            let mut current = self.journal.clone();
            current.current(lock)?;
            if self.layers != layer_states(&current)? {
                return Err(refuse());
            }
            current.save(lock, |j| j.validated = Some(self.layers.clone()))
        })
        .ok()
    }
}
