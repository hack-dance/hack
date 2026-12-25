//! Read env documents without retaining values. The plan and the CLI use
//! the same parser, layer selection, deletion semantics and checkout checks.
use crate::{inputs, worktree};
use hack_config_compiler::environment::ManagedBindingMetadata;
use indexmap::IndexMap;
use serde_yaml_ng::Value as Yaml;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

enum Kind {
    Plain,
    Sealed,
    Reference(String),
}
type Scope = IndexMap<String, Option<Kind>>;
type Bindings = BTreeMap<String, ManagedBindingMetadata>;

struct Layer {
    local_overlay: bool,
    scopes: BTreeMap<String, Scope>,
}

pub(in crate::config) fn scope_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && b"._-".contains(&b))
        })
}

pub(crate) fn variable(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_uppercase() || b == b'_' || (i > 0 && b.is_ascii_digit()))
}

fn classify(item: &Yaml) -> Option<Option<Kind>> {
    Some(match item {
        Yaml::Null => None,
        Yaml::Bool(_) | Yaml::Number(_) | Yaml::String(_) => Some(Kind::Plain),
        Yaml::Mapping(fields) if fields.len() == 1 => {
            if let Some(value) = fields.get("ref") {
                let text = value.as_str()?;
                super::reference::provider(text)?;
                Some(Kind::Reference(text.to_owned()))
            } else {
                if fields.get("secure")?.as_str()?.is_empty() {
                    return None;
                }
                Some(Kind::Sealed)
            }
        }
        _ => return None,
    })
}

// Only malformed input gets a diagnostic. Features owned by a different
// reader must transfer before touching a key, stdin or a migration journal.
pub(super) enum ReadError {
    Transfer,
    Invalid(String),
}

impl ReadError {
    fn invalid(reason: &str) -> Self {
        Self::Invalid(reason.to_owned())
    }

    pub(super) fn at(self, path: &Path) -> Self {
        match self {
            Self::Invalid(message) => {
                Self::Invalid(format!("Failed to parse {}: {message}", path.display()))
            }
            Self::Transfer => Self::Transfer,
        }
    }

    pub(super) fn message(self) -> Option<String> {
        match self {
            Self::Invalid(message) => Some(message),
            Self::Transfer => None,
        }
    }
}

pub(super) fn validate(text: &str) -> Result<(), ReadError> {
    Layer::parse(text).map(|_| ())
}

/// The editor accepts ordinary YAML aliases but does not open any secrets.
pub(in crate::config) fn valid_document(doc: &Yaml) -> bool {
    Layer::from_yaml(doc).is_ok()
}

pub(super) fn contains_ciphertext(text: &str) -> Option<bool> {
    let layer = Layer::parse(text).ok()?;
    Some(layer.has_secrets())
}

impl Layer {
    fn has_secrets(&self) -> bool {
        self.scopes
            .values()
            .any(|s| s.values().any(|v| matches!(v, Some(Kind::Sealed))))
    }

    fn parse(text: &str) -> Result<Self, ReadError> {
        // YAML anchors, tags and aliases have their own expansion and
        // validation rules. Resolve them only in the full YAML reader.
        if !inputs::ordinary_yaml(text) {
            return Err(ReadError::Transfer);
        }
        let doc = serde_yaml_ng::from_str(&super::yaml::metadata_text(text)).map_err(|error| {
            // A parser's full error may quote private content. Expose only
            // the position, with columns measured in UTF-16 code units.
            let Some(location) = error.location() else {
                return ReadError::Transfer;
            };
            let Some(prefix) = text.get(..location.index()) else {
                return ReadError::Transfer;
            };
            let column = prefix
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .encode_utf16()
                .count()
                + 1;
            let line = prefix.bytes().filter(|b| *b == b'\n').count() + 1;
            ReadError::Invalid(format!(
                "Invalid YAML syntax at line {line}, column {column}"
            ))
        })?;
        Self::from_yaml(&doc)
    }

    fn from_yaml(doc: &Yaml) -> Result<Self, ReadError> {
        use ReadError::{Invalid, Transfer};
        let root = doc
            .as_mapping()
            .ok_or_else(|| ReadError::invalid("Env config root must be an object."))?;
        match root.get("version").and_then(Yaml::as_u64) {
            Some(1) => {}
            Some(2) => {
                if !root
                    .get("id")
                    .and_then(Yaml::as_str)
                    .is_some_and(super::envelope::valid_id)
                {
                    return Err(ReadError::invalid(
                        "Env config version 2 needs a valid \"id\" (22 base64url characters).",
                    ));
                }
            }
            _ => return Err(ReadError::invalid("Env config version must be 1 or 2.")),
        }
        if root.get("secretsprovider").and_then(Yaml::as_str) != Some("project_key") {
            return Err(ReadError::invalid(
                "Env config secretsprovider must be \"project_key\".",
            ));
        }
        let mut scopes = BTreeMap::new();
        let raw = root
            .get("values")
            .and_then(Yaml::as_mapping)
            .ok_or_else(|| ReadError::invalid("Env config \"values\" must be an object."))?;
        for (key, values) in raw {
            let name = key.as_str().ok_or(Transfer)?;
            if !scope_name(name) {
                return Err(ReadError::invalid(
                    r#"Invalid env scope name; scopes must be "global" or match ^[a-z0-9][a-z0-9._-]*$."#,
                ));
            }
            let mut fields = Scope::new();
            for (k, v) in values
                .as_mapping()
                .ok_or_else(|| Invalid(format!("Env scope \"{name}\" must be an object.")))?
            {
                let key = k.as_str().ok_or(Transfer)?;
                if !variable(key) {
                    return Err(Invalid(format!(
                        "Invalid env key in scope \"{name}\"; keys must match ^[A-Z_][A-Z0-9_]*$."
                    )));
                }
                fields.insert(key.to_owned(), classify(v).ok_or(Transfer)?);
            }
            scopes.insert(name.to_owned(), fields);
        }
        Ok(Self {
            local_overlay: root.get("environment").and_then(Yaml::as_str) == Some("local"),
            scopes,
        })
    }
}

#[derive(Default)]
pub(in crate::config) struct Layers {
    pub(super) external: super::external::Values,
    pub(super) access: Option<super::access::Access>,
    files: Vec<PathBuf>,
    layers: Vec<Layer>,
    // A selection can span a worktree, a second root and git subprocesses.
    // Remember absence as well as content, without retaining managed values.
    documents: Vec<(PathBuf, Option<[u8; 32]>)>,
    // A Git index change can turn the same bytes into the tracked "local"
    // overlay. Its role is part of the selected input.
    local_roles: Vec<(PathBuf, Option<bool>)>,
    // Compose-format projects use the enclosing index on both engines.
    // Authored projects and workspace sessions require an exact root.
    enclosing: Option<Box<worktree::LocalRole>>,
}

impl Layers {
    pub(in crate::config) fn load(
        root: &Path,
        primary: Option<&Path>,
        overlay: Option<&str>,
        signal: &AtomicUsize,
    ) -> Option<(Self, bool)> {
        let (layers, exists) = Self::inspect(root, primary, overlay, signal)?;
        // Provider execution is owned separately. Never substitute an
        // external reference for plaintext or treat it as ciphertext.
        if layers.has_references() {
            return None;
        }
        Some((layers, exists))
    }

    /// Public compiler metadata admits only a scope and secret bit. A winning
    /// external reference also carries provider metadata in the project env
    /// protocol. Do not silently downgrade that entry to a managed secret.
    pub(in crate::config) fn admits_metadata(
        &self,
        metadata: &hack_config_compiler::environment::EnvMetadata,
    ) -> bool {
        if !self.has_references() {
            return true;
        }
        let host = metadata
            .host
            .iter()
            .flat_map(|h| h.default.iter().chain(h.workloads.values()));
        metadata.workloads.values().chain(host).all(|values| {
            values.iter().all(|(key, entry)| {
                // The winning scope already accounts for deletions and overrides.
                let winner = self
                    .layers
                    .iter()
                    .rev()
                    .find_map(|layer| layer.scopes.get(&entry.scope)?.get(key));
                matches!(winner, Some(Some(Kind::Plain | Kind::Sealed)))
            })
        })
    }

    /// Native resolves one env acquisition for the whole declaration, including
    /// unselected workloads and any declared host views. A reference overridden
    /// or removed in a later layer no longer contributes to the refusal.
    pub(in crate::config) fn external_issue(
        &self,
        metadata: &hack_config_compiler::environment::EnvMetadata,
    ) -> Option<Option<String>> {
        let services = metadata.workloads.keys().map(|s| (s.as_str(), false));
        let shared = !metadata.workloads.contains_key("host");
        let host = metadata.host.iter().flat_map(|target| {
            target
                .default
                .iter()
                .map(|_| ("global", shared))
                .chain(target.workloads.keys().map(|name| (name.as_str(), shared)))
        });
        self.reference_issue(services.chain(host))
    }

    // Session injection asks for the full Compose environment, including
    // host views and scopes declared only in the selected layers.
    pub(super) fn workspace_issue(&self, services: &[String]) -> Option<Option<String>> {
        if !self.has_references() {
            return Some(None);
        }
        let shared = !services.iter().any(|s| s == "host");
        let scopes = services
            .iter()
            .chain(self.scopes())
            .map(String::as_str)
            .filter(|s| *s != "global")
            .collect::<indexmap::IndexSet<_>>();
        let host = shared.then_some(("global", true));
        let targets = scopes.into_iter().flat_map(|s| {
            std::iter::once((s, false)).chain((shared && s != "host").then_some((s, true)))
        });
        self.reference_issue(host.into_iter().chain(targets))
    }

    fn reference_issue<'a>(
        &self,
        targets: impl IntoIterator<Item = (&'a str, bool)>,
    ) -> Option<Option<String>> {
        if !self.has_references() {
            return Some(None);
        }
        let mut names = indexmap::IndexSet::new();
        let mut remaining = 65_536;
        let mut collect = |scope: &str, host: bool| -> Option<()> {
            for (key, entry) in self.winning_bounded(scope, host, &mut remaining)? {
                if let Some(reference) = entry.reference {
                    names.insert((
                        key.to_owned(),
                        super::reference::provider(reference)?.to_owned(),
                    ));
                }
            }
            Some(())
        };
        collect("global", false)?;
        for (scope, host) in targets {
            collect(scope, host)?;
        }
        if names.is_empty() {
            return Some(None);
        }
        names.sort_by(|(a, _), (b, _)| crate::output::locale_cmp(a, b));
        let (what, how) = if names.len() == 1 {
            ("this env value", "It is an external secret reference")
        } else {
            ("these env values", "They are external secret references")
        };
        let names = names
            .into_iter()
            .map(|(key, provider)| format!("{key} ({provider})"))
            .collect::<Vec<_>>()
            .join(", ");
        Some(Some(format!(
            "Cannot supply {what}: {names}. {how}, and this command does not resolve them yet. In this version `hack env get <KEY>`, `hack env exec`, `hack env shell`, `hack host exec`, `hack host shell`, and `hack up`, `hack restart` and `hack run` on the Compose engine do. To run now, override each with a local value: hack env set --local <KEY> <value>. Hack read no key and handed no value to any process."
        )))
    }

    pub(super) fn winning_reference(&self) -> Option<bool> {
        if self.has_references() {
            let mut remaining = 65_536;
            for scope in std::iter::once("global").chain(self.scopes().map(String::as_str)) {
                if self
                    .winning_bounded(scope, false, &mut remaining)?
                    .values()
                    .any(|entry| entry.reference.is_some())
                {
                    return Some(true);
                }
            }
        }
        Some(false)
    }
    pub(super) fn has_references(&self) -> bool {
        self.layers.iter().any(|l| {
            l.scopes
                .values()
                .any(|s| s.values().any(|v| matches!(v, Some(Kind::Reference(_)))))
        })
    }

    pub(in crate::config) fn inspect(
        root: &Path,
        primary: Option<&Path>,
        overlay: Option<&str>,
        signal: &AtomicUsize,
    ) -> Option<(Self, bool)> {
        Self::inspect_checked(root, primary, overlay, signal).ok()
    }

    pub(super) fn inspect_checked(
        root: &Path,
        primary: Option<&Path>,
        overlay: Option<&str>,
        signal: &AtomicUsize,
    ) -> Result<(Self, bool), ReadError> {
        Self::default().read_layers(root, primary, overlay, signal, false)
    }

    pub(super) fn inspect_compose(
        root: &Path,
        primary: Option<&Path>,
        overlay: Option<&str>,
        signal: &AtomicUsize,
    ) -> Option<(Self, bool)> {
        Self::inspect_compose_checked(root, primary, overlay, signal).ok()
    }

    pub(super) fn inspect_compose_checked(
        root: &Path,
        primary: Option<&Path>,
        overlay: Option<&str>,
        signal: &AtomicUsize,
    ) -> Result<(Self, bool), ReadError> {
        let nested = inputs::absent(&root.join(".git"));
        if nested && primary.is_some() {
            return Err(ReadError::Transfer);
        }
        Self::default().read_layers(root, primary, overlay, signal, nested)
    }

    fn read_layers(
        mut self,
        root: &Path,
        primary: Option<&Path>,
        overlay: Option<&str>,
        signal: &AtomicUsize,
        nested: bool,
    ) -> Result<(Self, bool), ReadError> {
        self.layer(root, "hack.env.default.yaml")?;
        let exists = match overlay {
            Some(label) => self.layer(root, &format!("hack.env.{label}.yaml"))?,
            None => false,
        };
        if let Some(primary) = primary {
            self.local(primary, overlay, signal, false)?;
        }
        self.local(root, overlay, signal, nested)?;
        Ok((self, exists))
    }

    pub(in crate::config) fn scopes(&self) -> impl Iterator<Item = &String> {
        self.layers.iter().flat_map(|l| l.scopes.keys())
    }

    /// The same filename may name a tracked overlay or a checkout-local base.
    /// The authenticated label must follow the role selected at load time.
    pub(super) fn local_base(&self, path: &Path, doc: &Yaml) -> Option<bool> {
        let root = path.parent()?.parent()?;
        let tracked = self.local_roles.iter().find(|(p, _)| p == root)?.1;
        Some(
            !tracked
                .unwrap_or_else(|| doc.get("environment").and_then(Yaml::as_str) == Some("local")),
        )
    }

    /// A named overlay may have been absent at launch. Its saved binding
    /// then selects only base layers. Compare the ordered files that did
    /// contribute and their tracked/local roles across that transition.
    pub(super) fn hook_binding(
        &self,
        settings: &serde_json::Value,
        dedicated_host: bool,
    ) -> Option<[u8; 32]> {
        let present = self
            .documents
            .iter()
            .filter(|(_, hash)| hash.is_some())
            .collect::<Vec<_>>();
        let encoded = zeroize::Zeroizing::new(
            serde_json::to_vec(&(
                settings,
                dedicated_host,
                &self.files,
                present,
                &self.local_roles,
            ))
            .ok()?,
        );
        Some(Sha256::digest(encoded.as_slice()).into())
    }
    pub(super) fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// Reopen only on explicit disclosure. A layer can be replaced between
    /// metadata selection and this read, even if it changes back later.
    pub(super) fn verified(&self, path: &Path) -> Option<String> {
        let (_, prior) = self.documents.iter().find(|(p, _)| p == path)?;
        let text = inputs::document(path)??;
        let current = <[u8; 32]>::from(Sha256::digest(text.as_bytes()));
        (Some(current) == *prior).then_some(text)
    }

    pub(in crate::config) fn has_secrets(&self) -> bool {
        self.layers.iter().any(Layer::has_secrets)
    }

    fn read(&mut self, path: PathBuf) -> Option<Option<String>> {
        let text = inputs::document(&path)?;
        let digest = text.as_deref().map(|s| Sha256::digest(s.as_bytes()).into());
        self.documents.push((path, digest));
        Some(text)
    }

    pub(in crate::config) fn recheck(&self, signal: &AtomicUsize) -> Option<()> {
        if let Some(access) = &self.access {
            access.check(signal)?;
        }
        for (root, prior) in &self.local_roles {
            if let Some(role) = self.enclosing.as_deref() {
                if worktree::project_local_role(root, signal)? != *role {
                    return None;
                }
            } else if worktree::tracked_local(root, signal)? != *prior {
                return None;
            }
        }
        for (path, prior) in &self.documents {
            let current =
                inputs::document(path)?.map(|s| <[u8; 32]>::from(Sha256::digest(s.as_bytes())));
            if current != *prior {
                return None;
            }
        }
        Some(())
    }

    fn layer(&mut self, root: &Path, name: &str) -> Result<bool, ReadError> {
        let path = root.join(".hack").join(name);
        let Some(text) = self.read(path.clone()).ok_or(ReadError::Transfer)? else {
            return Ok(false);
        };
        self.layers
            .push(Layer::parse(&text).map_err(|e| e.at(&path))?);
        self.files.push(path);
        Ok(true)
    }

    fn local(
        &mut self,
        root: &Path,
        overlay: Option<&str>,
        signal: &AtomicUsize,
        nested: bool,
    ) -> Result<(), ReadError> {
        let path = root.join(".hack/hack.env.local.yaml");
        if let Some(text) = self.read(path.clone()).ok_or(ReadError::Transfer)? {
            let tracked = if nested {
                // No Git lookup is needed unless the ambiguous file exists.
                let role = worktree::project_local_role(root, signal).ok_or(ReadError::Transfer)?;
                let tracked = role.tracked;
                self.enclosing = Some(Box::new(role));
                tracked
            } else {
                worktree::tracked_local(root, signal).ok_or(ReadError::Transfer)?
            };
            self.local_roles.push((root.to_owned(), tracked));
            let layer = if tracked == Some(true) {
                None
            } else {
                Some(Layer::parse(&text).map_err(|e| e.at(&path))?)
            };
            if let Some(layer) = layer
                && (tracked == Some(false) || !layer.local_overlay)
            {
                self.files.push(path);
                self.layers.push(layer);
            } else {
                self.layer(root, "hack.env.default.local.yaml")?;
            }
        }
        if let Some(label) = overlay {
            self.layer(root, &format!("hack.env.{label}.local.yaml"))?;
        }
        Ok(())
    }

    // Apply each selected scope in layer order. Resolving one target never
    // expands other services' bindings. Null deletes even a global winner.
    fn visit<'a>(
        &'a self,
        service: Option<&'a str>,
        host: bool,
        mut apply: impl FnMut(&'a str, &'a str, Option<&'a Kind>, &'a Path) -> Option<()>,
    ) -> Option<()> {
        let selected = [
            Some("global"),
            service.filter(|s| *s != "global"),
            host.then_some("host"),
        ];
        for (layer, path) in self.layers.iter().zip(&self.files) {
            for name in selected.into_iter().flatten() {
                if let Some(scope) = layer.scopes.get(name) {
                    for (key, entry) in scope {
                        apply(key, name, entry.as_ref(), path)?;
                    }
                }
            }
        }
        Some(())
    }

    pub(super) fn winning<'a>(
        &'a self,
        service: &'a str,
        host: bool,
    ) -> Option<IndexMap<&'a str, Winner<'a>>> {
        let mut remaining = usize::MAX;
        self.winning_bounded(service, host, &mut remaining)
    }

    pub(super) fn winning_bounded<'a>(
        &'a self,
        service: &'a str,
        host: bool,
        remaining: &mut usize,
    ) -> Option<IndexMap<&'a str, Winner<'a>>> {
        // JS objects retain the position of updates. A deletion followed by
        // reinsertion appends to the end. Mark a slot vacant rather than
        // shifting the entire suffix for each deletion in a large overlay.
        let mut positions = std::collections::HashMap::new();
        let mut entries = Vec::new();
        self.visit(Some(service), host, |key, scope, entry, path| {
            // Count overwritten and deleted bindings before expanding a
            // global scope for each service.
            *remaining = remaining.checked_sub(1)?;
            if let Some(kind) = entry {
                let index = *positions.entry(key).or_insert_with(|| {
                    entries.push(None);
                    entries.len() - 1
                });
                entries[index] = Some((
                    key,
                    Winner {
                        scope,
                        secret: !matches!(kind, Kind::Plain),
                        reference: match kind {
                            Kind::Reference(text) => Some(text.as_str()),
                            _ => None,
                        },
                        path,
                    },
                ));
            } else if let Some(index) = positions.remove(key) {
                entries[index] = None;
            }
            Some(())
        })?;
        Some(entries.into_iter().flatten().collect())
    }

    pub(in crate::config) fn bindings(
        &self,
        service: Option<&str>,
        host: bool,
        remaining: &mut usize,
    ) -> Option<Bindings> {
        let mut result = Bindings::new();
        *remaining = remaining.checked_sub(service.unwrap_or("default").len() + 8)?;
        self.visit(service, host, |key, name, entry, _| {
            // Charge before allocating expanded global bindings.
            *remaining = remaining.checked_sub(key.len() + name.len() + 40)?;
            if let Some(kind) = entry {
                result.insert(
                    key.to_owned(),
                    ManagedBindingMetadata {
                        scope: name.to_owned(),
                        secret: !matches!(kind, Kind::Plain),
                    },
                );
            } else {
                result.remove(key);
            }
            Some(())
        })?;
        Some(result)
    }
}

impl Layers {
    /// Read only the compiler-selected service's managed source keys.
    /// Verify the selected scope even if another layer has equal values.
    pub(in crate::config) fn service_values(
        &self,
        service: &str,
        bindings: &BTreeMap<String, (String, String, bool)>,
    ) -> Option<BTreeMap<String, String>> {
        self.selected_values(service, false, bindings)
    }
    pub(in crate::config) fn selected_values(
        &self,
        service: &str,
        host: bool,
        bindings: &BTreeMap<String, (String, String, bool)>,
    ) -> Option<BTreeMap<String, String>> {
        let winners = self.winning(service, host)?;
        let mut selected = BTreeMap::new();
        for (key, scope, secret) in bindings.values() {
            let source = *winners.get(key.as_str())?;
            if source.secret != *secret || source.scope != scope {
                return None;
            }
            selected.insert(key.as_str(), source);
        }
        let mut values = BTreeMap::new();
        let count = selected.len();
        self.visit_values(selected, |_, key, value| {
            values.insert(key.to_owned(), value).is_none().then_some(())
        })?;
        (values.len() == count).then_some(values)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Winner<'a> {
    pub scope: &'a str,
    pub secret: bool,
    pub reference: Option<&'a str>,
    pub path: &'a Path,
}

/// Project metadata needs the declaration order within each scope. Do not
/// resolve a provider, open the key store, or serialize a reference here.
pub(crate) fn project_env_metadata(
    project: &crate::project::Project,
    config: &serde_json::Value,
    signal: &AtomicUsize,
) -> Option<serde_json::Value> {
    use serde_json::json;
    let overlay = super::legacy_default(config);
    let primary = super::compose_primary(project, config, signal)?;
    let (layers, _) = Layers::inspect_compose(
        &project.root,
        primary.as_deref(),
        overlay.as_deref(),
        signal,
    )?;
    if layers.files.is_empty() {
        let path = project.dir.join("hack.env.json");
        if !inputs::absent(&path) {
            return None;
        }
        return Some(
            json!({"contractPath":path,"contractExists":false,"contractParseError":null,"vars":[],"missingRequired":[]}),
        );
    }
    let mut scoped: BTreeMap<&str, IndexMap<&str, bool>> = BTreeMap::new();
    for layer in &layers.layers {
        for (scope, values) in &layer.scopes {
            let entries = scoped.entry(scope).or_default();
            for (key, value) in values {
                if let Some(kind) = value {
                    entries.insert(key, !matches!(kind, Kind::Plain));
                } else {
                    entries.shift_remove(key.as_str());
                }
            }
        }
    }
    let mut vars = Vec::new();
    let global = scoped.remove("global").map(|entries| ("global", entries));
    for (scope, entries) in global.into_iter().chain(scoped) {
        for (key, secret) in entries {
            let services = (scope != "global").then_some([scope]);
            vars.push(json!({"key":key,"required":false,"source":if secret{"keychain"}else{"plain_env"},"services":services,"resolvedFrom":"portable_backend","hasValue":true}));
        }
    }
    layers.recheck(signal)?;
    Some(
        json!({"contractPath":project.dir.join("hack.env.default.yaml"),"contractExists":true,"contractParseError":null,"vars":vars,"missingRequired":[]}),
    )
}

pub(crate) struct PreflightEnvironment {
    pub keys: BTreeMap<String, std::collections::BTreeSet<String>>,
    // Unknown external values are sufficient for notice counts only.
    pub binding: Option<[u8; 32]>,
}

/// Compose preflight only needs to know which service keys are managed.
/// Reuse the delivery ordering, deletions and worktree inheritance. A
/// protected winner needs the full resolver to decide if it can open.
pub(crate) fn preflight_env_names<'a>(
    project: &crate::project::Project,
    primary: Option<&Path>,
    config: &serde_json::Value,
    services: impl Iterator<Item = &'a str>,
) -> Option<PreflightEnvironment> {
    let signal = AtomicUsize::new(0);
    let overlay = super::legacy_default(config);
    let (layers, _) = Layers::inspect_compose(&project.root, primary, overlay.as_deref(), &signal)?;
    let mut remaining = 65_536;
    let mut names = BTreeMap::new();
    if !layers.files().is_empty() {
        if layers.has_secrets() {
            return None;
        }
        for service in services {
            let keys = layers.winning_bounded(service, false, &mut remaining)?;
            if keys.contains_key("COMPOSE_PROFILES") {
                return None;
            }
            if !keys.is_empty() {
                names.insert(
                    service.to_owned(),
                    keys.keys().map(|k| (*k).to_owned()).collect(),
                );
            }
        }
        layers.recheck(&signal)?;
    }
    let binding = if layers.has_references() {
        None
    } else {
        Some(layers.hook_binding(config, false)?)
    };
    Some(PreflightEnvironment {
        keys: names,
        binding,
    })
}
