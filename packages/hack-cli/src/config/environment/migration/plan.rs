//! Collect the legacy inputs and both public and private outputs without
//! creating any directories. Re-read the inputs before exposing a plan.
use super::{
    journal::{FileState, Kind},
    *,
};

#[derive(PartialEq, Eq)]
pub(super) struct Write {
    pub before: FileState,
    pub kind: Kind,
    pub keys: Vec<String>,
    pub mode: u32,
    pub text: Zeroizing<String>,
}

type Originals = BTreeMap<PathBuf, (FileState, Option<Zeroizing<String>>)>;

#[derive(Default, PartialEq, Eq)]
pub(super) struct Plan {
    originals: Option<Originals>,
    pub sealed: BTreeMap<PathBuf, Zeroizing<String>>,
    pub extra_edits: Vec<PathBuf>,
    pub sources: BTreeMap<PathBuf, FileState>,
    pub writes: Vec<Write>,
    pub overlay_names: Vec<String>,
    pub removable: Vec<PathBuf>,
    pub retained: Vec<String>,
    pub deferred: bool,
    pub store: Option<journal::Store>,
}

impl Plan {
    pub(super) fn read(&mut self, path: &Path) -> Outcome<Option<Zeroizing<String>>> {
        self.read_with_limit(path, hack_config_compiler::MAX_INPUT_BYTES)
    }
    pub(super) fn read_with_limit(
        &mut self,
        path: &Path,
        limit: usize,
    ) -> Outcome<Option<Zeroizing<String>>> {
        let (state, text) = match &self.originals {
            Some(data) => data.get(path).ok_or_else(refuse)?.clone(),
            None => FileState::load_with_limit(path, limit)?,
        };
        if self.sources.get(path).is_some_and(|s| s != &state) {
            return Err(refuse());
        }
        self.sources.insert(path.into(), state);
        Ok(text)
    }
    pub(super) fn add(
        &mut self,
        path: &Path,
        kind: Kind,
        keys: Vec<String>,
        text: String,
    ) -> Outcome<()> {
        let previous = self.read(path)?;
        let before = self.sources[path].clone();
        if previous.is_some() && inputs::Prior::read(path).is_none() {
            return Err(refuse());
        }
        let mode = match kind {
            Kind::Key | Kind::LocalLayer | Kind::StagingGuard => 0o600,
            _ => before.mode.unwrap_or(0o644),
        };
        if previous.as_deref() == Some(&text) && before.mode == Some(mode) {
            return Ok(());
        }
        if before.mode.is_some_and(|m| m & 0o222 == 0) {
            return Err(Failure::Transfer);
        }
        self.writes.push(Write {
            before,
            kind,
            keys,
            mode,
            text: Zeroizing::new(text),
        });
        Ok(())
    }
    pub(super) fn staging(&mut self, dir: &Path) -> Outcome<()> {
        if self.writes.is_empty() {
            return Ok(());
        }
        let parent = dir.join(".hack-staging");
        if !inputs::absent(&parent) && Directory::hold(&parent, true).is_none() {
            return Err(Failure::Closed(
                "Cannot prepare env migration: staging directory is unsafe or not private; values omitted.",
            ));
        }
        let path = parent.join(".gitignore");
        match self.read(&path)? {
            Some(s) if s.as_str() == "*\n" => Ok(()),
            Some(_) => Err(Failure::Closed(
                "Cannot prepare env migration: staging ignore file differs from the required guard; values omitted.",
            )),
            None => self.add(&path, Kind::StagingGuard, vec![], "*\n".into()),
        }
    }
    /// A migration preview still resolves the base metadata when there
    /// are no dotenv values to import. Retain those inputs for recheck
    /// and recovery. A named overlay is not part of that selection.
    pub(super) fn read_layer(&mut self, ctx: &Context, path: &Path) -> Outcome<()> {
        let Some(text) = self.read(path)? else {
            return Ok(());
        };
        let malformed = || {
            Failure::Closed(
                "Cannot prepare env migration: an input is unreadable, malformed or unsafe; values omitted.",
            )
        };
        let local = path.file_name().is_some_and(|v| v == "hack.env.local.yaml");
        let tracked = if local {
            worktree::tracked_local(&ctx.project.project_root, ctx.signal)
                .ok_or(Failure::Transfer)?
        } else {
            None
        };
        // A tracked "local" overlay has a different machine-local path.
        // Its extra source is owned by the full migration reader.
        if local && tracked == Some(true) {
            return Err(Failure::Transfer);
        }
        let doc = yaml::metadata(&text).ok_or_else(malformed)?;
        if local
            && tracked.is_none()
            && doc
                .get("environment")
                .and_then(serde_yaml_ng::Value::as_str)
                == Some("local")
        {
            return Err(Failure::Transfer);
        }
        if !layers::valid_document(&doc) {
            return match layers::validate(&text) {
                Err(layers::ReadError::Invalid(_)) => Err(malformed()),
                _ => Err(Failure::Transfer),
            };
        }
        Ok(())
    }

    fn layers(&mut self, ctx: &Context, files: &dotenv::Files) -> Outcome<()> {
        let dir = &ctx.project.project_dir;
        for filename in files.keys() {
            let overlay = filename.strip_prefix(".env.");
            let name = overlay.unwrap_or("default");
            let mut private = yaml::Document::read(name, None).ok_or_else(refuse)?;
            let mut keys = vec![];
            for (key, value) in dotenv::changed(files, filename) {
                keys.push(key.clone());
                private.change(
                    "global",
                    key,
                    Some(yaml::Cell::Plain(value.to_string())),
                    false,
                );
            }
            if keys.is_empty() && overlay.is_some() {
                continue;
            }
            if !keys.is_empty() {
                let path = dir.join(overlay.map_or_else(
                    || "hack.env.local.yaml".to_owned(),
                    |s| format!("hack.env.{s}.local.yaml"),
                ));
                if ctx.tracked(&path) {
                    return Err(Failure::Transfer);
                }
                keys.sort();
                let text = private.encode();
                if !private.matches(&text) {
                    return Err(Failure::Transfer);
                }
                self.add(&path, Kind::LocalLayer, keys, text)?;
            }
            let path = dir.join(format!("hack.env.{name}.yaml"));
            let public = yaml::Document::read(name, None).ok_or_else(refuse)?;
            self.add(&path, Kind::Layer, vec![], public.encode())?;
        }
        if self.writes.iter().any(|w| w.kind == Kind::LocalLayer) {
            let path = dir.join(".gitignore");
            let previous = self.read(&path)?;
            let ignore =
                write::merged(previous.as_ref().map(|s| s.as_str())).ok_or(Failure::Transfer)?;
            self.add(&path, Kind::Ignore, vec![], ignore)?;
        }
        Ok(())
    }
    fn collect(ctx: &Context, repair: bool, originals: Option<Originals>) -> Outcome<Self> {
        let mut plan = Self {
            originals,
            ..Self::default()
        };
        let root = &ctx.project.project_root;
        let dir = &ctx.project.project_dir;
        if worktree::enclosing(root) != Some(None)
            || !inputs::absent(&dir.join("hack.toml"))
            || !inputs::absent(&dir.join(".env.state.json"))
            || !settings::var("HACK_GLOBAL_CONFIG_PATH").is_some_and(|v| v.is_empty())
        {
            return Err(Failure::Transfer);
        }
        if plan.read(&dir.join("hack.env.json"))?.is_some() {
            return Err(Failure::Transfer);
        }
        let config = plan.read(&dir.join("hack.config.json"))?;
        let config = serde_json::from_str::<serde_json::Value>(
            config.as_deref().map_or("{}", String::as_str),
        )
        .map_err(|_| Failure::Transfer)?;
        let compose = dir.join("docker-compose.yml");
        let text = plan.read(&compose)?.ok_or_else(refuse)?;
        plan.read(&dir.join(".gitignore"))?;
        plan.read(&ctx.home.join("hack.config.json"))?;
        let (names, overlays) = dotenv::filenames(dir)?;
        let layers = names.iter().any(|s| {
            s.starts_with("hack.env.")
                && plan.originals.as_ref().is_none_or(|m| {
                    m.get(&dir.join(s))
                        .is_none_or(|(state, _)| state.sha256.is_some())
                })
        });
        let mut sources = BTreeMap::new();
        for file in
            std::iter::once(".env".to_owned()).chain(overlays.iter().map(|s| format!(".env.{s}")))
        {
            let source = plan.read(&dir.join(&file))?.unwrap_or_default();
            sources.insert(file, source);
        }
        if layers && sources.values().any(|s| !s.is_empty()) {
            return Err(Failure::Transfer);
        }
        if layers {
            plan.read_layer(ctx, &dir.join("hack.env.default.yaml"))?;
            if names.contains("hack.env.local.yaml") {
                plan.read_layer(ctx, &dir.join("hack.env.local.yaml"))?;
            }
        } else {
            dotenv::validate(dir, &overlays)?
        }
        let values = dotenv::parse(&sources)?;
        let prepared = compose::prepare(&text, &values, legacy_default(&config))?;
        if !layers {
            plan.layers(ctx, &values)?;
            plan.overlay_names = overlays;
        }
        if let Some(text) = prepared.text {
            if repair {
                plan.add(&compose, Kind::Compose, vec![], text)?
            } else {
                plan.deferred = true
            }
        }
        for name in sources.keys() {
            let path = dir.join(name);
            if names.contains(name)
                && (repair || !prepared.references.contains(name))
                && !ctx.tracked(&path)
            {
                plan.removable.push(path)
            }
        }
        plan.staging(dir)?;
        plan.sort();
        Ok(plan)
    }
    pub(super) fn sort(&mut self) {
        self.writes.sort_by(|a, b| {
            a.kind.cmp(&b.kind).then_with(|| {
                output::locale_cmp(
                    &a.before.path.to_string_lossy(),
                    &b.before.path.to_string_lossy(),
                )
            })
        });
    }
    // Reconstruct the complete plan from the snapshot, not from partially
    // installed layers. A path or payload in a journal is never sufficient
    // authority to publish arbitrary bytes into the checkout.
    pub(super) fn recover(
        lock: &storage::Lock,
        j: &journal::Journal,
        snapshot: &snapshot::Snapshot,
    ) -> Outcome<()> {
        let mut originals = BTreeMap::new();
        for source in &j.sources {
            let text = snapshot
                .original(source)?
                .map(|bytes| {
                    std::str::from_utf8(&bytes)
                        .map(|s| Zeroizing::new(s.to_owned()))
                        .map_err(|_| refuse())
                })
                .transpose()?;
            originals.insert(source.path.clone(), (source.clone(), text));
        }

        let ctx = lock.ctx;
        let repair = j.compose_repair.as_deref() != Some("deferred");
        let plan = if j.declared() {
            let mut seed = Self {
                originals: Some(originals),
                ..Self::default()
            };
            // Reuse the candidate ciphertext only where it authenticates as
            // precisely the original variable, value, layer and service.
            for w in j
                .writes
                .iter()
                .filter(|w| w.kind == Kind::Key || w.kind == Kind::Layer && !w.keys.is_empty())
            {
                let path = &w.after.path;
                let (state, current) = FileState::load(path)?;
                let text = if state == w.after {
                    current.ok_or_else(refuse)?
                } else {
                    let bytes = payloads::read(lock, w)?;
                    Zeroizing::new(
                        std::str::from_utf8(&bytes)
                            .map_err(|_| refuse())?
                            .to_owned(),
                    )
                };
                seed.sealed.insert(path.clone(), text);
            }
            let local = j
                .writes
                .iter()
                .any(|w| w.before.path == ctx.project.project_dir.join(".gitignore"));
            let existing = j.sources.iter().any(|s| {
                s.sha256.is_some()
                    && s.path.parent() == Some(ctx.project.project_dir.as_path())
                    && s.path.extension().is_some_and(|ext| ext == "yaml")
                    && journal::edit_path(&ctx.project.project_dir, &s.path)
            });
            let local = local && !existing;
            let plan = contract::populate(
                ctx,
                local,
                contract::Mode::Explicit { repair, existing },
                seed,
            )?;
            plan.staged(ctx)?
        } else {
            Self::collect(ctx, repair, Some(originals))?
        };
        if (!j.declared() && plan.sources.len() != j.sources.len())
            || plan.store != j.store
            || plan.writes.len() != j.writes.len()
            || plan.overlay_names != j.overlay_names
            || plan.removable != j.removable
        {
            return Err(refuse());
        }
        for (expected, actual) in plan.writes.iter().zip(&j.writes) {
            let state = FileState::from_text(&expected.before.path, &expected.text, expected.mode);
            if actual.before != expected.before
                || actual.after != state
                || actual.kind != expected.kind
                || actual.keys != expected.keys
            {
                return Err(refuse());
            }
        }
        Ok(())
    }

    fn explicit(ctx: &Context, repair: bool) -> Outcome<Self> {
        let dir = &ctx.project.project_dir;
        if inputs::absent(&dir.join("hack.env.json")) {
            return Self::collect(ctx, repair, None);
        }
        if worktree::enclosing(&ctx.project.project_root) != Some(None) {
            return Err(Failure::Transfer);
        }
        let existing = super::super::editor::modern(dir, None).ok_or_else(refuse)?;
        contract::prepare(ctx, false, contract::Mode::Explicit { repair, existing })?.staged(ctx)
    }
    fn staged(mut self, ctx: &Context) -> Outcome<Self> {
        self.staging(&ctx.project.project_dir)?;
        let root = &ctx.project.project_root;
        if self
            .writes
            .iter()
            .any(|w| w.before.path.parent() == Some(root))
        {
            self.staging(root)?;
        }
        self.sort();
        Ok(self)
    }

    // Encryption generates fresh nonces, and a new key is never reused across
    // plans. Bind those outputs to their complete set of inputs and targets.
    pub(super) fn recheck(&self, ctx: &Context, repair: bool) -> Outcome<()> {
        let next = Self::explicit(ctx, repair)?;
        if self.sources != next.sources
            || self.store != next.store
            || self.overlay_names != next.overlay_names
            || self.removable != next.removable
            || self.retained != next.retained
            || self.deferred != next.deferred
            || self.writes.len() != next.writes.len()
            || self.writes.iter().zip(&next.writes).any(|(a, b)| {
                a.before != b.before
                    || a.keys != b.keys
                    || a.mode != b.mode
                    || a.kind != b.kind
                    || (a.kind != Kind::Key
                        && !(a.kind == Kind::Layer && !a.keys.is_empty())
                        && a.text != b.text)
            })
            || Identity::discover(ctx.selected).as_ref() != Some(&ctx.project)
        {
            return Err(refuse());
        }
        for source in self.sources.values() {
            if &FileState::read(&source.path)? != source {
                return Err(refuse());
            }
        }
        Ok(())
    }

    pub(super) fn prepare(ctx: &Context, repair: bool) -> Outcome<Self> {
        let first = Self::explicit(ctx, repair)?;
        first.recheck(ctx, repair)?;
        Ok(first)
    }
}
