//! Read-only legacy reports share contract parsing and value precedence with
//! child delivery. Do not run migration planning or provision a store key.
use super::*;
use crate::config::environment::{Selection, backend};
use std::{collections::HashMap, sync::Arc};

pub(in crate::config::environment) struct Row {
    pub key: String,
    pub secret: bool,
    pub services: Option<Vec<String>>,
    pub required: bool,
    pub resolved: Option<&'static str>,
    pub value: Option<Zeroizing<String>>,
    pub overlay: bool,
}

pub(in crate::config::environment) struct Report {
    pub backend: String,
    pub portable: bool,
    pub location: String,
    pub env_exists: bool,
    pub overlay_path: Option<PathBuf>,
    pub overlay_exists: bool,
    pub rows: Vec<Row>,
    pub warnings: Vec<Value>,
}

const CHANGED: &str = "The legacy environment changed while reading it. Run the command again.";
type Values = HashMap<String, Zeroizing<String>>;

struct Snapshot<'a> {
    project: &'a Selection,
    plan: Plan,
    entries: Vec<Entry>,
    services: Vec<Option<Vec<String>>>,
    files: dotenv::Files,
    overlay: Option<&'a str>,
    backend: String,
    location: String,
    portable: bool,
    encrypted: Option<Values>,
}

impl<'a> Snapshot<'a> {
    fn prepare(
        selected: &'a Selection,
        overlay: Option<&'a str>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let dir = &selected.project.dir;
        let mut plan = Plan::default();
        let global = if settings::pending_candidate() {
            selected.home.join("hack.config.json")
        } else {
            settings::config_path()?
        };
        let global = plan.read(&settings::absolute(&global)?).ok()?;
        let local = plan.read(&dir.join("hack.config.json")).ok()?;
        let config = backend::legacy_settings(
            global.as_deref().map(String::as_str),
            local.as_deref().map(String::as_str),
        )?;
        let backend = config["backend"].as_str()?.to_owned();
        let portable = config["storePlaintextInBackend"].as_bool()?;
        let (entries, services) = if let Some(raw) = plan.read(&dir.join("hack.env.json")).ok()? {
            let entries = parse(&raw)?;
            if entries.iter().any(|e| {
                crate::process::KEY_MATERIAL.contains(&e.key.as_str())
                    || !e
                        .key
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            }) {
                return None;
            }
            let doc: Value = serde_json::from_str(&raw).ok()?;
            let services = doc["vars"]
                .as_array()?
                .iter()
                .map(|v| serde_json::from_value(v["services"].clone()).ok())
                .collect::<Option<Vec<Option<Vec<String>>>>>()?;
            (entries, services)
        } else {
            (Vec::new(), Vec::new())
        };
        let names = overlay.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let files = dotenv(&mut plan, dir, &entries, &names).ok()?;
        let (location, encrypted) = match backend.as_str() {
            "keychain" => (format!("hack-{}", selected.name), None),
            "encrypted_file" => {
                let ctx = Context {
                    selected: &selected.project,
                    project: Identity::discover(&selected.project)?,
                    journal_path: journal::path(&selected.home, &selected.project.root)?,
                    home: selected.home.clone(),
                    signal,
                };
                let store = store::paths(&ctx, &config).ok()?;
                let values = if portable || entries.iter().any(|e| e.secret) {
                    plan.read(&store.path).ok()?;
                    plan.read(&store.key_path).ok()?;
                    crate::secrets::store::project_entries(
                        &store.path,
                        &store.key_path,
                        &selected.name,
                    )?
                } else {
                    HashMap::new()
                };
                (store.path.to_str()?.to_owned(), Some(values))
            }
            _ => return None,
        };
        Some(Self {
            project: selected,
            plan,
            entries,
            services,
            files,
            overlay,
            backend,
            location,
            portable,
            encrypted,
        })
    }

    fn unchanged(&self) -> bool {
        self.project.unchanged().is_some()
            && self
                .plan
                .sources
                .values()
                .all(|source| journal::FileState::read(&source.path).as_ref().ok() == Some(source))
    }
    fn overlay_entry(&self, key: &str) -> Option<&str> {
        self.files
            .get(&format!(".env.{}", self.overlay?))?
            .get(key)
            .map(|s| s.as_str())
    }
    fn keyring(&self, signal: &Arc<AtomicUsize>) -> Result<Values, &'static str> {
        let mut values = HashMap::new();
        let mut seen = BTreeSet::new();
        for entry in self.entries.iter().filter(|e| e.secret || self.portable) {
            if !seen.insert((&entry.key, entry.secret)) {
                continue;
            }
            if let Some(env) = self.overlay {
                let name = format!("env.{env}.{}", entry.key);
                if let Some(v) =
                    crate::secrets::lookup(&self.location, &name, signal)?.filter(|s| !s.is_empty())
                {
                    values.insert(name, v);
                    continue;
                }
                if !entry.secret
                    && self
                        .overlay_entry(&entry.key)
                        .is_some_and(|s| !s.is_empty())
                {
                    continue;
                }
            }
            if let Some(v) = crate::secrets::lookup(&self.location, &entry.key, signal)? {
                values.insert(entry.key.clone(), v);
            }
        }
        Ok(values)
    }

    fn report(mut self, signal: &Arc<AtomicUsize>) -> Result<Report, &'static str> {
        if !self.unchanged() {
            return Err(CHANGED);
        }
        let values = match self.encrypted.take() {
            Some(map) => map,
            None => self.keyring(signal)?,
        };
        let store = store::Entries::from_values(values, self.portable);
        let dir = &self.project.project.dir;
        let overlay_path = self.overlay.map(|s| dir.join(format!(".env.{s}")));
        let mut rows = Vec::new();
        let mut warnings = BTreeMap::new();
        for (entry, services) in self.entries.iter().zip(&self.services) {
            let key = &entry.key;
            let overlay = self.overlay_entry(key).is_some();
            if overlay
                && entry.secret
                && let Some(path) = overlay_path.as_ref()
            {
                let message = format!(
                    "Selected overlay {} contains plaintext {key}, but {key} is declared as source \"keychain\" in .hack/hack.env.json. That plaintext overlay value is ignored. Use \"hack env set --env {} --secret {key}=…\" instead.",
                    path.display(),
                    self.overlay.unwrap()
                );
                warnings.insert(key,serde_json::json!({"kind":"overlay_plaintext_ignored_for_secret_contract","key":key,"overlay_path":path,"services":services,"message":message}));
            }
            let (resolved, value) = store
                .resolved(&self.files, self.overlay, entry, false)
                .unzip();
            rows.push(Row {
                key: key.clone(),
                secret: entry.secret,
                required: entry.required,
                services: services.clone(),
                resolved,
                value,
                overlay,
            });
        }
        if !self.unchanged() {
            return Err(CHANGED);
        }
        let present = |p: &Path| self.plan.sources.get(p).is_some_and(|s| s.sha256.is_some());
        Ok(Report {
            backend: self.backend,
            location: self.location,
            portable: self.portable,
            env_exists: present(&dir.join(".env")),
            overlay_exists: overlay_path.as_deref().is_some_and(present),
            overlay_path,
            rows,
            warnings: warnings.into_values().collect(),
        })
    }
}

impl Report {
    pub(in crate::config::environment) fn read(
        selected: &Selection,
        overlay: Option<&str>,
        signal: &Arc<AtomicUsize>,
    ) -> Option<Result<Self, &'static str>> {
        let snapshot = Snapshot::prepare(selected, overlay, signal)?;
        Some(snapshot.report(signal))
    }
}
