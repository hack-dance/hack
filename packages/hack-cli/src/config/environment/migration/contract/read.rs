//! A declined migration reads the contract in place. Keep its input identities
//! through child admission and never put the resolved values in the journal.
use super::*;
use crate::config::environment::Selection;
use journal::FileState;

// A declared Compose environment can exceed the ordinary document limit.
// Read only the base dotenv and selected overlay with enough headroom to
// diagnose even the largest Linux ARG_MAX. Migration writes stay unchanged.
const COMPOSE_DOTENV_BYTES: usize = 8 * 1024 * 1024;

pub(in crate::config::environment) struct Legacy {
    sources: BTreeMap<PathBuf, FileState>,
    rows: Vec<(Entry, Option<Zeroizing<String>>)>,
}

impl Legacy {
    /// Pin all migration sources before a possibly slow tmux listing. Never
    /// query a legacy secret store or supply unmigrated values to the pane.
    pub(in crate::config::environment) fn workspace(dir: &Path) -> Option<Self> {
        let mut plan = Plan::default();
        let raw = plan.read(&dir.join("hack.env.json")).ok()??;
        let entries = parse(&raw)?;
        if entries.iter().any(|entry| entry.secret) {
            return None;
        }
        for file in ["hack.config.json", "docker-compose.yml", ".env"] {
            plan.read(&dir.join(file)).ok()?;
        }
        for overlay in overlays(dir, None).ok()? {
            plan.read(&dir.join(format!(".env.{overlay}"))).ok()?;
        }
        let source = Self {
            sources: plan.sources,
            rows: Vec::new(),
        };
        source.check()?;
        Some(source)
    }

    pub(in crate::config::environment) fn same_workspace(&self, dir: &Path) -> bool {
        Self::workspace(dir).is_some_and(|other| other.sources == self.sources)
    }

    pub(in crate::config::environment) fn read(
        selected: &Selection,
        overlay: Option<&str>,
        signal: &AtomicUsize,
        only: Option<&str>,
    ) -> Option<Self> {
        let project = &selected.project;
        if selected.authored
            || selected.primary.is_some()
            || project.dir != project.root.join(".hack")
        {
            return None;
        }
        Self::load(
            project,
            &selected.home,
            overlay,
            signal,
            only,
            hack_config_compiler::MAX_INPUT_BYTES,
        )
    }
    fn load(
        project: &Project,
        home: &Path,
        overlay: Option<&str>,
        signal: &AtomicUsize,
        only: Option<&str>,
        dotenv_limit: usize,
    ) -> Option<Self> {
        let ctx = Context {
            selected: project,
            project: Identity::discover(project)?,
            journal_path: journal::path(home, &project.root)?,
            home: home.into(),
            signal,
        };
        let mut plan = Plan::default();
        let dir = &project.dir;
        let raw = plan.read(&dir.join("hack.env.json")).ok()?;
        let mut entries = match raw {
            None => Vec::new(),
            Some(raw) => parse(&raw)?,
        };
        if let Some(key) = only {
            entries.retain(|v| v.key == key)
        }
        if entries
            .iter()
            .any(|v| crate::process::KEY_MATERIAL.contains(&v.key.as_str()))
        {
            return None;
        }
        if !settings::var("HACK_GLOBAL_CONFIG_PATH")?.is_empty() {
            return None;
        }
        if let Some(global) = plan.read(&ctx.home.join("hack.config.json")).ok()?
            && serde_json::from_str::<Value>(&global)
                .ok()?
                .pointer("/controlPlane/secrets")
                .is_some()
        {
            return None;
        }
        plan.read(&dir.join("hack.toml")).ok()?;
        plan.read(&dir.join("hack.config.json")).ok()?;
        let config = legacy::read(dir)?.ok()?;
        let mut names = overlay.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let files = read_dotenv(dir, &entries, &names, |path| {
            plan.read_with_limit(path, dotenv_limit)
        })
        .ok()?;
        let store =
            store::Entries::prepare(&ctx, &mut plan, &config, &entries, &mut names, false).ok()?;
        let rows = entries
            .into_iter()
            .map(|e| {
                let value = store.lookup(&files, overlay, &e, only.is_some());
                (e, value)
            })
            .collect();
        let current = Self {
            sources: plan.sources,
            rows,
        };
        current.check()?;
        Some(current)
    }

    pub(in crate::config::environment) fn check(&self) -> Option<()> {
        for source in self.sources.values() {
            if &FileState::load_with_limit(&source.path, source.size)
                .ok()?
                .0
                != source
            {
                return None;
            }
        }
        Some(())
    }

    pub(in crate::config::environment) fn one(&self, scope: &str) -> Option<&str> {
        self.rows
            .iter()
            .find(|(entry, _)| entry.scopes.iter().any(|s| s == "global" || s == scope))?
            .1
            .as_deref()
            .map(String::as_str)
    }

    pub(in crate::config::environment) fn values(&self, scope: &str) -> BTreeMap<String, String> {
        self.rows
            .iter()
            .filter_map(|(entry, value)| {
                if !entry.scopes.iter().any(|s| s == "global" || s == scope) {
                    return None;
                }
                Some((entry.key.clone(), value.as_ref()?.to_string()))
            })
            .collect()
    }

    pub(in crate::config::environment) fn declared(&self, dir: &Path) -> bool {
        self.sources
            .get(&dir.join("hack.env.json"))
            .is_some_and(|source| source.sha256.is_some())
    }

    /// Read-only selection mirrors resolveHackEnv on a missing or malformed
    /// legacy declaration. A non-object cannot bind variables. Retain the
    /// exact file identities without provisioning a key or migrating files.
    pub(in crate::config::environment) fn observe(
        project: &Project,
        home: &Path,
        overlay: Option<&str>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let dir = &project.dir;
        let mut plan = Plan::default();
        if let Some(raw) = plan.read(&dir.join("hack.env.json")).ok()?
            && raw.trim_start_matches(settings::space).starts_with('{')
        {
            return Self::compose(project, home, overlay, signal);
        }
        for name in
            std::iter::once(".env".to_string()).chain(overlay.map(|label| format!(".env.{label}")))
        {
            if let Some(raw) = plan.read(&dir.join(name)).ok()?
                && ["DOCKER_", "COMPOSE_", "HACK_"]
                    .iter()
                    .any(|key| raw.contains(key))
            {
                return None;
            }
        }
        let source = Self {
            sources: plan.sources,
            rows: Vec::new(),
        };
        source.check()?;
        Some(source)
    }
    pub(in crate::config::environment) fn compose(
        project: &Project,
        home: &Path,
        overlay: Option<&str>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let read = Self::load(project, home, overlay, signal, None, COMPOSE_DOTENV_BYTES)?;
        let mut seen = BTreeSet::new();
        if read.rows.iter().any(|(v, value)| {
            v.required && value.is_none()
                || !seen.insert(&v.key)
                || v.key.starts_with("DOCKER_")
                || v.key.starts_with("COMPOSE_")
        }) {
            return None;
        }
        // Compose also reads the base dotenv for its own CLI settings. Leave
        // project-name, profile and engine overrides to the full resolver.
        let path = project.dir.join(".env");
        if let Some(text) = inputs::document_with_limit(&path, COMPOSE_DOTENV_BYTES)? {
            let text = Zeroizing::new(text);
            // A Compose dotenv can use "export NAME=" or "NAME: value".
            // Neither spelling may retarget our probes between selection and launch.
            for line in text.lines() {
                let line = line.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
                let key = line
                    .strip_prefix("export")
                    .filter(|tail| tail.starts_with(char::is_whitespace))
                    .unwrap_or(line)
                    .trim_start()
                    .split(['=', ':', ' ', '\t'])
                    .next()?;
                if key.starts_with("COMPOSE_")
                    || key.starts_with("DOCKER_")
                    || crate::process::KEY_MATERIAL.contains(&key)
                {
                    return None;
                }
            }
        }
        read.check()?;
        Some(read)
    }

    pub(in crate::config::environment) fn interpolation(&self) -> BTreeMap<String, String> {
        self.rows
            .iter()
            .filter_map(|(entry, value)| Some((entry.key.clone(), value.as_ref()?.to_string())))
            .collect()
    }

    pub(in crate::config::environment) fn delivery(
        &self,
        services: &[String],
        mut layout: impl FnMut(&str, &str, bool) -> Option<()>,
        mut visit: impl FnMut(&str, &str, &str, bool) -> Option<()>,
    ) -> Option<bool> {
        let mut remaining = 65_536usize;
        for service in services {
            remaining = remaining.checked_sub(self.rows.len().max(1))?;
            for (entry, value) in &self.rows {
                if let Some(value) = value
                    && entry.scopes.iter().any(|s| s == "global" || s == service)
                {
                    layout(service, &entry.key, true)?;
                    visit(service, &entry.key, value, true)?;
                }
            }
        }
        Some(!self.rows.is_empty())
    }
}
