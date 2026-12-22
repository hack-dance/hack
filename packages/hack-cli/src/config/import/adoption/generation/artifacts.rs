//! Private snapshots are meaningful only alongside the held checkout,
//! the manifest inode, the admitted candidate and the Docker observations.
use super::*;
use wire::{Files, Manifest, Pair, Source};

pub(super) struct Saved {
    pub base: PathBuf,
    pub held: Directory,
    pub original: Directory,
    manifest: Record,
    pub meta: Manifest,
    pub config: Record,
    pub compose: Record,
    pub candidate: Record,
}
fn sources(dir: &Path) -> Option<Pair<Record>> {
    Some(Pair {
        config: Record::registry(&dir.join("hack.config.json"), LIMIT)?,
        compose: Record::registry(&dir.join("docker-compose.yml"), LIMIT)?,
    })
}
pub(super) struct Original(Pair<Record>);
impl Original {
    pub fn existing(root: &Path) -> Option<(Plan, Self)> {
        layout::no_overrides(root, true)?;
        if !absent(&root.join(".hack/hack.project.json")) {
            return None;
        }
        let src = sources(&root.join(".hack"))?;
        let plan = Plan::map(
            root,
            std::str::from_utf8(src.config.contents()).ok()?,
            std::str::from_utf8(src.compose.contents()).ok()?,
        )
        .ok()??;
        Some((plan, Self(src)))
    }
    pub fn pin(s: &Selection) -> Option<Self> {
        let pair = sources(&s.plan.root.join(".hack"))?;
        if pair.config.contents() != s.inputs.config.text.as_bytes()
            || pair.compose.contents() != s.inputs.compose.text.as_bytes()
        {
            return None;
        }
        s.fresh()?;
        Some(Self(pair))
    }
    pub fn check(&self) -> Option<()> {
        self.0.config.registry_unchanged()?;
        self.0.compose.registry_unchanged()
    }
}
fn artifact(dir: &Directory, name: &CStr, data: &[u8]) -> Option<Artifact> {
    Artifact::new(&Record::create(dir, name, data, LIMIT)?)
}
impl Saved {
    pub fn create(
        store: &Store,
        plan: &Plan,
        source: &Original,
        bytes: &[u8],
        binding: &proof::Proof,
    ) -> Option<Anchor> {
        store.check()?;
        source.check()?;
        let id = crate::process::uuid().ok()?.replace('-', "");
        let base = state_root(store.root).join("generations").join(&id);
        let name = CString::new(id.as_str()).ok()?;
        store.generations.create_child(&name).ok()?;
        let held = Directory::hold(&base, true)?;
        let files = Files {
            config: artifact(&held, c"legacy-config.json", source.0.config.contents())?,
            compose: artifact(&held, c"legacy-compose.yml", source.0.compose.contents())?,
            candidate: artifact(&held, c"candidate.json", bytes)?,
        };
        held.create_child(c"originals").ok()?;
        Directory::hold(&base.join("originals"), true)?
            .sync()
            .ok()?;
        let sources = Pair {
            config: Source::new(&source.0.config)?,
            compose: Source::new(&source.0.compose)?,
        };
        let hashes = runtime::hashes_at(
            plan,
            binding,
            store.signal,
            &base.join("legacy-compose.yml"),
        )?;
        source.check()?;
        store.check()?;
        let meta = Manifest {
            adoption_generation_version: version(plan),
            kind: wire::KIND.into(),
            root: plan.root.clone(),
            id: id.clone(),
            binding: wire::binding(plan, binding)?,
            runtime: wire::runtime(binding, &hashes)?,
            sources,
            files,
        };
        let text = serde_json::to_vec(&meta).ok()?;
        let manifest = Artifact::new(&Record::create(&held, c"manifest.json", &text, STATE)?)?;
        held.sync().ok()?;
        store.generations.sync().ok()?;
        Some(Anchor { id, manifest })
    }
    pub fn load(store: &Store, anchor: &Anchor) -> Option<Self> {
        store.check()?;
        let loaded = Self::read(store.root, anchor)?;
        store.check()?;
        Some(loaded)
    }
    pub fn read(root: &Path, anchor: &Anchor) -> Option<Self> {
        let id = anchor.id.clone();
        if id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return None;
        }
        let base = state_root(root).join("generations").join(&id);
        let held = Directory::hold(&base, true)?;
        let original = Directory::hold(&base.join("originals"), true)?;
        let manifest = Record::read(&base.join("manifest.json"), STATE)?;
        if !anchor.manifest.matches(&manifest) {
            return None;
        }
        let meta: Manifest = serde_json::from_slice(manifest.contents()).ok()?;
        if meta.id != id
            || meta.kind != wire::KIND
            || meta.root != root
            || !matches!(meta.adoption_generation_version, 1 | 6)
        {
            return None;
        }
        let file = |name: &str, artifact: &Artifact| {
            let record = Record::read(&base.join(name), LIMIT)?;
            artifact.matches(&record).then_some(record)
        };
        let config = file("legacy-config.json", &meta.files.config)?;
        let compose = file("legacy-compose.yml", &meta.files.compose)?;
        let candidate = file("candidate.json", &meta.files.candidate)?;
        let result = Self {
            base,
            held,
            original,
            manifest,
            meta,
            config,
            compose,
            candidate,
        };
        result.check()?;
        Some(result)
    }
    pub fn plan(&self) -> Option<Plan> {
        let plan = Plan::map(
            &self.meta.root,
            std::str::from_utf8(self.config.contents()).ok()?,
            std::str::from_utf8(self.compose.contents()).ok()?,
        )
        .ok()??;
        if version(&plan) != self.meta.adoption_generation_version
            || canonical::candidate(&plan)? != self.candidate.contents()
        {
            return None;
        }
        Some(plan)
    }
    pub fn check(&self) -> Option<()> {
        self.held.check()?;
        self.original.check()?;
        for file in [&self.manifest, &self.config, &self.compose, &self.candidate] {
            file.unchanged()?;
        }
        Some(())
    }
    pub fn observe(&self, store: &Store, plan: &Plan) -> Option<proof::Proof> {
        store.check()?;
        self.check()?;
        let proof = proof::observe(plan, store.signal)?;
        if wire::binding(plan, &proof)?.get() != self.meta.binding.get() {
            return None;
        }
        let hashes = runtime::hashes_at(
            plan,
            &proof,
            store.signal,
            &self.base.join("legacy-compose.yml"),
        )?;
        if wire::runtime(&proof, &hashes)?.get() != self.meta.runtime.get() {
            return None;
        }
        self.check()?;
        store.check()?;
        Some(proof)
    }
}
