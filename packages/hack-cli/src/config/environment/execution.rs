//! Resolve a workspace's managed inputs. Never drop a binding
//! just because it needs a different resolver. Defer the whole request
//! before tmux for a legacy migration, private provider or rejected layer.
mod references;
use super::{
    Compose, Project, clear_journal, compose_primary, inputs, layers::Layers, legacy_default,
    worktree,
};
use crate::{process::KEY_MATERIAL, settings};
use hack_config_compiler::MAX_INPUT_BYTES;
use references::References;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

enum Resolution<'a> {
    Local,
    Workspace,
    WithReferences,
    HostHook(Option<&'a super::HookBatch>),
}

enum LoadIssue {
    Inputs(&'static str),
    External(String),
}

fn inventory(
    result: Result<ExecutionEnv, LoadIssue>,
) -> Option<Result<ExecutionEnv, &'static str>> {
    match result {
        Ok(env) => Some(Ok(env)),
        Err(LoadIssue::Inputs(message)) => Some(Err(message)),
        Err(LoadIssue::External(_)) => None,
    }
}

enum Target<'a> {
    Compose,
    Workspace(&'a str),
    Lifecycle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Legacy {
    Reject,
    Workspace,
    Observe,
    Compose,
    // Direct VM dotenv is read by the scoped, private file resolver.
    // It is never a migration contract or a global environment layer.
    Native,
}

pub struct ExecutionEnv {
    legacy_mode: Legacy,
    home: PathBuf,
    project: Project,
    compose: Compose,
    primary: Option<PathBuf>,
    layers: Layers,
    references: References,
    migration: Option<super::migration::Run>,
    legacy: Option<super::migration::Legacy>,
    interactive: bool,
    pub(crate) overlay: Option<String>,
}

pub(in crate::config) fn no_legacy(dir: &Path) -> Option<()> {
    check_legacy(dir, Legacy::Reject)
}

fn check_legacy(dir: &Path, mode: Legacy) -> Option<()> {
    let mut legacy = !inputs::absent(&dir.join("hack.env.json"));
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_str()?;
        if mode != Legacy::Native && (name == ".env" || name.starts_with(".env.")) {
            legacy = true;
        }
        if name.starts_with("hack.env.")
            && name.ends_with(".yaml")
            && !entry.file_type().ok()?.is_file()
        {
            return None;
        }
    }
    if legacy {
        super::migration::retained(dir)?;
    }
    Some(())
}

/// Without a selected YAML layer, Compose falls back to resolveHackEnv.
/// Even an empty legacy contract can require a backend. Let its owner
/// merge the settings and resolve any provider before launching a child.
pub(super) fn no_legacy_backend(dir: &Path, layers: &Layers) -> Option<()> {
    check_backend(dir, layers, settings::activated_cli_home().ok()?.as_deref())
}

fn check_backend(dir: &Path, layers: &Layers, active: Option<&Path>) -> Option<()> {
    if !layers.files().is_empty() {
        return Some(());
    }
    let global = match active {
        Some(home) => home.join("hack.config.json"),
        None => settings::config_path()?,
    };
    let project = dir.join("hack.config.json");
    for path in [&global, &project] {
        if !inputs::absent(path) {
            let data = settings::read_regular(path, MAX_INPUT_BYTES).ok()?;
            let doc: Value = serde_json::from_slice(&data).ok()?;
            if let Some(value) = doc.pointer("/controlPlane/secrets/storePlaintextInBackend")
                && value.as_bool()?
            {
                return None;
            }
        }
        if project == global {
            break;
        }
    }
    Some(())
}

pub(super) fn trust(home: &Path, env: &mut BTreeMap<String, String>) -> Option<()> {
    let pki = home.join("caddy/pki");
    let cert = pki.join("caddy-local-authority.crt");
    if inputs::absent(&cert) {
        return Some(());
    }
    let insert = |env: &mut BTreeMap<String, String>, key: &str, path: &Path, force: bool| {
        if !path.is_file() {
            return None;
        }
        let value = path.to_str()?.to_owned();
        if force {
            env.insert(key.to_owned(), value);
        } else {
            env.entry(key.to_owned()).or_insert(value);
        }
        Some(())
    };
    insert(env, "HACK_LOCAL_CA_CERT", &cert, true)?;
    insert(env, "NODE_EXTRA_CA_CERTS", &cert, false)?;
    let bundle = pki.join("caddy-host-trust-bundle.pem");
    if !inputs::absent(&bundle) {
        insert(env, "HACK_HOST_TRUST_BUNDLE", &bundle, true)?;
        for key in [
            "SSL_CERT_FILE",
            "CURL_CA_BUNDLE",
            "REQUESTS_CA_BUNDLE",
            "GIT_SSL_CAINFO",
        ] {
            insert(env, key, &bundle, false)?;
        }
    }
    Some(())
}

impl ExecutionEnv {
    pub(crate) fn confirm(
        &self,
        cmd: &crate::cli::Invocation,
        signal: &AtomicUsize,
        run: impl FnOnce() -> Option<std::io::Result<std::process::ExitCode>>,
    ) -> Option<std::io::Result<std::process::ExitCode>> {
        let selected = super::Selection::read(cmd, signal)?;
        if selected.project != self.project
            || selected.home != self.home
            || super::mutate::modern(&selected)?
        {
            return None;
        }
        self.legacy.as_ref()?.check()?;
        // An automatic migration reads every overlay, even one the
        // command did not select. Its write plan has a smaller budget than
        // the read-only Compose check. Defer before consuming any input.
        for entry in fs::read_dir(&self.project.dir).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_str()?;
            if (name == ".env" || name.starts_with(".env."))
                && entry.file_type().ok()?.is_file()
                && entry.metadata().ok()?.len() > MAX_INPUT_BYTES as u64
            {
                return None;
            }
        }
        super::migration::automatic::run(
            cmd,
            signal,
            selected,
            || Ok(()),
            |_, changed| {
                if changed.is_none() {
                    self.legacy.as_ref()?.check()?;
                }
                run()
            },
        )
    }

    pub(crate) fn managed_files(&self) -> &[PathBuf] {
        self.layers.files()
    }
    pub(crate) fn retained_file_store(&self) -> bool {
        self.compose.retained_file_store()
    }
    pub(crate) fn legacy_inputs(&self) -> bool {
        self.legacy.is_some()
    }
    pub(crate) fn legacy_contract(&self) -> bool {
        self.legacy
            .as_ref()
            .is_some_and(|source| source.declared(&self.project.dir))
    }
    pub(crate) fn warn_permissions(&self) {
        if self.legacy_contract() && !self.interactive {
            crate::output::diagnostic(
                "WARN: Legacy env format detected. Run `hack doctor --migrate-env-config` to upgrade to the new env config files.",
            );
        }
        super::perms::warn(&self.home, &self.project.dir);
    }

    /// A requested workspace overlay is authoritative, including base only.
    /// Surface unsupported sources before key access or session creation.
    pub(crate) fn for_workspace(
        project: Project,
        home: PathBuf,
        saved: Option<Option<String>>,
        signal: &AtomicUsize,
    ) -> Option<Result<Self, String>> {
        match Self::load(
            project,
            home,
            saved,
            signal,
            Legacy::Workspace,
            Resolution::Workspace,
        )? {
            Ok(env) => Some(Ok(env)),
            Err(LoadIssue::External(message)) => Some(Err(message)),
            Err(LoadIssue::Inputs(_)) => None,
        }
    }

    /// The workspace owner supplies its original registry binding. A session
    /// may be launched from another project, including a different worktree.
    pub(crate) fn with_workspace(
        &self,
        cmd: &crate::cli::Invocation,
        signal: &AtomicUsize,
        current: impl Fn() -> bool,
        action: impl FnOnce(&Self) -> Option<std::io::Result<std::process::ExitCode>>,
    ) -> Option<std::io::Result<std::process::ExitCode>> {
        let Some(source) = &self.legacy else {
            return action(self);
        };
        let selected = super::Selection {
            project: self.project.clone(),
            home: self.home.clone(),
            name: crate::project::slug(&self.compose.name)?,
            primary: self.primary.clone(),
            overlay: legacy_default(&self.compose.settings),
            authored: false,
            services: self.compose.services.iter().cloned().collect(),
        };
        let valid = |selection: &super::Selection| {
            current()
                && selection.project.unchanged()
                && Compose::read(&selection.project, &selection.project.root).as_ref()
                    == Some(&self.compose)
                && compose_primary(&selection.project, &self.compose.settings, signal) == Some(None)
                && source.same_workspace(&selection.project.dir)
        };
        if !valid(&selected) || super::mutate::modern(&selected)? {
            return None;
        }
        super::migration::automatic::run_checked(
            cmd,
            signal,
            selected,
            valid,
            || Ok(()),
            |selected, migrated| {
                migrated?;
                let input = Self::for_workspace(
                    selected.project,
                    selected.home,
                    Some(self.overlay.clone()),
                    signal,
                )?
                .ok()?;
                if input.legacy.is_some() || input.managed_files().is_empty() {
                    return None;
                }
                action(&input)
            },
        )
    }

    pub(crate) fn native(
        project: Project,
        home: PathBuf,
        saved: Option<Option<String>>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        Self::load(
            project,
            home,
            saved,
            signal,
            Legacy::Native,
            Resolution::Local,
        )?
        .ok()
    }

    /// Direct VM hooks use the global host target, including any dedicated overrides.
    /// Once the engine is selected a service key is unnecessary here.
    pub(crate) fn native_hook(
        project: Project,
        home: PathBuf,
        overlay: Option<String>,
        handoff: Option<&super::HookBatch>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        Self::load(
            project,
            home,
            Some(overlay),
            signal,
            Legacy::Native,
            Resolution::HostHook(handoff),
        )?
        .ok()
    }

    pub(crate) fn shutdown_batch(&self, signal: &AtomicUsize) -> Option<Option<super::HookBatch>> {
        self.layers
            .hook_batch(&self.compose.settings, self.dedicated_host(), signal)
    }
    pub(crate) fn for_status(
        project: Project,
        home: PathBuf,
        saved: Option<Option<String>>,
        signal: &AtomicUsize,
        engine: crate::config::Engine,
    ) -> Option<Self> {
        let legacy = match engine {
            crate::config::Engine::Native => Legacy::Native,
            crate::config::Engine::Compose => Legacy::Reject,
        };
        Self::load(
            project,
            home,
            saved,
            signal,
            legacy,
            Resolution::WithReferences,
        )?
        .ok()
    }
    pub(crate) fn for_compose(
        cmd: &crate::cli::Invocation,
        project: Project,
        home: PathBuf,
        saved: Option<Option<String>>,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        Self::for_inventory(cmd, project, home, saved, signal, false)?.ok()
    }

    /// Preserve an inconclusive inventory when a recognized project-key
    /// environment cannot be opened. An unsupported file format can still be
    /// handled by the full resolver before any daemon probe.
    pub(crate) fn for_inventory(
        cmd: &crate::cli::Invocation,
        project: Project,
        home: PathBuf,
        saved: Option<Option<String>>,
        signal: &AtomicUsize,
        native_dotenv: bool,
    ) -> Option<Result<Self, &'static str>> {
        // A document with no supported version cannot be resolved by
        // either engine. Refuse before the first inventory probe. Leave
        // YAML expansions to the full reader, as in Layer::parse.
        if let Some(text) = inputs::document(&project.dir.join("hack.env.default.yaml"))?
            && inputs::ordinary_yaml(&text)
            && let Some(doc) = super::yaml::metadata(&text)
            && doc.is_mapping()
            && !matches!(
                doc.get("version").and_then(serde_yaml_ng::Value::as_u64),
                Some(1 | 2)
            )
        {
            return Some(Err("Invalid managed environment version."));
        }
        if native_dotenv {
            return Self::load(
                project,
                home,
                saved,
                signal,
                Legacy::Native,
                Resolution::Local,
            )
            .and_then(inventory);
        }
        let legacy = matches!(
            cmd.path.as_str(),
            "up" | "restart" | "run" | "exec" | "down" | "pull" | "use"
        );
        let observing = cmd.path == "ps" && saved.is_some();
        let mut env = Self::load(
            project,
            home,
            saved,
            signal,
            if observing {
                Legacy::Observe
            } else if legacy {
                Legacy::Compose
            } else {
                Legacy::Reject
            },
            if matches!(
                cmd.path.as_str(),
                "up" | "restart" | "run" | "exec" | "logs" | "down"
            ) {
                Resolution::WithReferences
            } else {
                Resolution::Local
            },
        )?;
        if let Ok(env) = &mut env {
            env.interactive = crate::prompt::available(cmd)?;
        }
        inventory(env)
    }

    fn load(
        project: Project,
        home: PathBuf,
        saved: Option<Option<String>>,
        signal: &AtomicUsize,
        legacy_mode: Legacy,
        resolution: Resolution<'_>,
    ) -> Option<Result<Self, LoadIssue>> {
        let root = &project.root;
        if let Some(parent) = worktree::enclosing(root)?
            && matches!(legacy_mode, Legacy::Native | Legacy::Workspace)
            && parent != root
            && (matches!(resolution, Resolution::Workspace)
                || worktree::selected_repository(root, signal)??.root != parent)
        {
            return None;
        }
        let migration = match super::migration::Run::capture(&home, &project, signal)? {
            Ok(migration) => migration,
            Err(reason) => return Some(Err(LoadIssue::Inputs(reason))),
        };
        let compose = Compose::read(&project, root)?;
        let primary = compose_primary(&project, &compose.settings, signal)?;
        if let Some(path) = primary.as_deref() {
            clear_journal(&home, path)?;
        }
        let overlay = saved.unwrap_or_else(|| legacy_default(&compose.settings));
        // Both engines resolve the same Compose-format project. Workspace
        // sessions retain their separate checkout and ownership checks.
        let inspect = if matches!(resolution, Resolution::Workspace) {
            Layers::inspect
        } else {
            Layers::inspect_compose
        };
        let (mut layers, _) = inspect(root, primary.as_deref(), overlay.as_deref(), signal)?;
        if matches!(resolution, Resolution::Workspace) {
            if let Some(reason) = layers.workspace_issue(&compose.services)? {
                layers.recheck(signal)?;
                return Some(Err(LoadIssue::External(reason)));
            }
        } else if !matches!(resolution, Resolution::WithReferences) && layers.has_references() {
            return None;
        }
        let references = References::read(&mut layers, &compose)?;
        let allow_legacy = matches!(
            legacy_mode,
            Legacy::Compose | Legacy::Observe | Legacy::Workspace
        );
        let legacy = if check_legacy(&project.dir, legacy_mode).is_some()
            || allow_legacy
                && !layers.files().is_empty()
                && super::migration::local_inputs(&project.dir).is_some()
        {
            None
        } else {
            if !allow_legacy
                || primary.is_some()
                || migration.is_some()
                || !layers.files().is_empty()
                || !legacy_inputs(&project.dir)?
            {
                return None;
            }
            if legacy_mode == Legacy::Workspace {
                Some(super::migration::Legacy::workspace(&project.dir)?)
            } else {
                let read = if legacy_mode == Legacy::Observe {
                    super::migration::Legacy::observe
                } else {
                    super::migration::Legacy::compose
                };
                Some(read(&project, &home, overlay.as_deref(), signal)?)
            }
        };
        let dedicated = !compose.services.iter().any(|s| s == "host");
        let request = if matches!(resolution, Resolution::Workspace) {
            super::keys::Request::default()
        } else {
            super::keys::Request::SelectedCheckout
        };
        match resolution {
            Resolution::HostHook(None) => {
                layers.unlock_targets(root, [("global", dedicated)], signal, &request)?
            }
            Resolution::HostHook(Some(batch)) => {
                layers.accept_hooks(root, &compose.settings, dedicated, batch, signal)?
            }
            Resolution::Local | Resolution::Workspace | Resolution::WithReferences => {
                if layers
                    .unlock_with(
                        root,
                        compose.services.iter().map(String::as_str),
                        dedicated,
                        signal,
                        &request,
                    )
                    .is_none()
                {
                    return Some(Err(LoadIssue::Inputs(
                        "Managed project values are unavailable.",
                    )));
                }
            }
        }
        Some(Ok(Self {
            home,
            project,
            compose,
            primary,
            legacy_mode,
            interactive: false,
            migration,
            legacy,
            layers,
            references,
            overlay,
        }))
    }

    /// Called only after the complete project has passed startup observation.
    pub(crate) fn record_migration(&self, signal: &AtomicUsize) -> Option<()> {
        if let Some(migration) = &self.migration {
            self.layers.recheck(signal)?;
            migration.record(&self.home, &self.project, signal)?;
        }
        Some(())
    }
    pub fn root(&self) -> &Path {
        &self.project.root
    }

    pub(crate) fn inherited_root(&self) -> Option<&Path> {
        self.primary.as_deref()
    }

    /// Materialize values only for the requested session. Revalidate the
    /// selection, including absent inputs, directly before a new session.
    pub(crate) fn valid_scope(name: &str) -> Result<(), &'static str> {
        super::layers::scope_name(name)
            .then_some(())
            .ok_or(super::mutate::SCOPE)
    }

    pub(crate) fn unknown_scope(&self, scope: &str) -> Option<String> {
        if scope == "global" || self.layers.files().is_empty() {
            return None;
        }
        let scopes: std::collections::BTreeSet<_> = self
            .compose
            .services
            .iter()
            .chain(self.layers.scopes())
            .cloned()
            .collect();
        if scopes.contains(scope) {
            return None;
        }
        Some(super::materialize::unknown(&scopes))
    }

    pub(crate) fn workspace(
        &self,
        signal: &AtomicUsize,
        scope: &str,
    ) -> Option<BTreeMap<String, String>> {
        if self.legacy_mode == Legacy::Workspace && self.legacy.is_some() {
            return None;
        }
        self.values(signal, Target::Workspace(scope))
    }

    // A service named host owns that scope. It must never leak into
    // callbacks, persistent commands or machine-wide shared helpers.
    fn dedicated_host(&self) -> bool {
        !self.compose.services.iter().any(|s| s == "host")
    }

    pub(crate) fn lifecycle_values(
        &self,
        signal: &AtomicUsize,
    ) -> Option<BTreeMap<String, String>> {
        self.values(signal, Target::Lifecycle)
    }

    pub(crate) fn hook_values(&self, env: &BTreeMap<String, String>) -> Option<Vec<String>> {
        let include_host = self.dedicated_host();
        let mut values = Vec::new();
        if let Some(source) = &self.legacy {
            values.extend(source.values("global").into_values());
        } else {
            for (key, entry) in self.layers.winning("global", include_host)? {
                if entry.secret && entry.reference.is_none() {
                    values.push(env.get(key)?.clone());
                }
            }
        }
        Some(values)
    }

    /// A profile list becomes both argv and durable launch metadata.
    pub(crate) fn private_profile_selection(&self) -> Option<bool> {
        Some(
            self.layers
                .winning("global", false)?
                .get("COMPOSE_PROFILES")
                .is_some_and(|entry| entry.secret),
        )
    }

    /// Compose consumes interpolation values without the trust settings of
    /// a host login shell. Helpers that only inspect Docker get a subset.
    pub fn compose_globals(&self, signal: &AtomicUsize) -> Option<BTreeMap<String, String>> {
        self.values(signal, Target::Compose)
    }

    /// Visit each effective Compose binding with its winning scope. A
    /// service can delete an inherited key, or lose its override to a later
    /// global layer. Never infer scope from equal values.
    pub(crate) fn compose_bindings(
        &self,
        globals: &BTreeMap<String, String>,
        visit: impl FnMut(&str, &str, &str, bool) -> Option<()>,
    ) -> Option<bool> {
        self.compose_delivery(globals, |_, _, _| Some(()), visit)
    }

    /// Reference files follow the effective declaration order. Values can
    /// arrive in a different order because each winning file is read once.
    /// The layout callback receives names and scopes only.
    pub(crate) fn compose_delivery(
        &self,
        globals: &BTreeMap<String, String>,
        layout: impl FnMut(&str, &str, bool) -> Option<()>,
        visit: impl FnMut(&str, &str, &str, bool) -> Option<()>,
    ) -> Option<bool> {
        if self.legacy.is_none() && !self.layers.files().is_empty() {
            let services: std::collections::HashSet<_> = self.compose.services.iter().collect();
            if self.layers.scopes().any(|scope| {
                !matches!(scope.as_str(), "global" | "host") && !services.contains(scope)
            }) {
                return None;
            }
        }
        self.deliver_services(globals, layout, visit)
    }

    /// Native resolves bindings for the current service names, just like
    /// normalizeManagedEnvironment. A removed service can leave an old scope
    /// behind. Never read its values or apply them to a different service.
    pub(crate) fn native_bindings(
        &self,
        globals: &BTreeMap<String, String>,
        visit: impl FnMut(&str, &str, &str, bool) -> Option<()>,
    ) -> Option<bool> {
        self.deliver_services(globals, |_, _, _| Some(()), visit)
    }

    fn deliver_services(
        &self,
        globals: &BTreeMap<String, String>,
        mut layout: impl FnMut(&str, &str, bool) -> Option<()>,
        mut visit: impl FnMut(&str, &str, &str, bool) -> Option<()>,
    ) -> Option<bool> {
        if let Some(source) = &self.legacy {
            return source.delivery(&self.compose.services, layout, visit);
        }
        if self.layers.files().is_empty() {
            return Some(false);
        }
        // readComposeServiceNames uses localeCompare before sending the
        // full graph to the override renderer. Keys within each scope keep
        // their original insertion order.
        let mut ordered: Vec<_> = self.compose.services.iter().collect();
        ordered.sort_by(|a, b| crate::output::locale_cmp(a, b));
        let mut remaining = 65_536usize;
        let mut local = Vec::new();
        for service in ordered {
            remaining = remaining.checked_sub(1)?;
            for (key, winner) in self
                .layers
                .winning_bounded(service, false, &mut remaining)?
            {
                if KEY_MATERIAL.contains(&key) {
                    return None;
                }
                layout(service, key, winner.scope == "global")?;
                if winner.scope == "global" {
                    visit(service, key, globals.get(key)?, true)?;
                } else {
                    local.push((key, winner));
                }
            }
        }
        self.layers.visit_values(local, |scope, key, value| {
            if value.contains('\0') {
                return None;
            }
            visit(scope, key, &value, false)
        })?;
        Some(true)
    }

    fn values(&self, signal: &AtomicUsize, target: Target<'_>) -> Option<BTreeMap<String, String>> {
        let (scope, include_host) = match target {
            Target::Compose => ("global", false),
            Target::Workspace(scope) => (scope, false),
            Target::Lifecycle => ("global", self.dedicated_host()),
        };
        let host = !matches!(target, Target::Compose);
        let mut values = match &self.legacy {
            Some(source) if host => source.values(scope),
            Some(source) => source.interpolation(),
            None => self.layers.values(scope, include_host)?,
        };
        self.references.blank(&mut values, host);
        values.retain(|key, _| !KEY_MATERIAL.contains(&key.as_str()));
        if values.values().any(|s| s.contains('\0')) {
            return None;
        }
        if host {
            trust(&self.home, &mut values)?;
        }
        let root = self.root();
        if let Some(path) = self.primary.as_deref() {
            clear_journal(&self.home, path)?;
        }
        if !self.project.unchanged()
            || Compose::read(&self.project, root)? != self.compose
            || compose_primary(&self.project, &self.compose.settings, signal)? != self.primary
        {
            return None;
        }
        if super::migration::Run::capture(&self.home, &self.project, signal)?.ok()?
            != self.migration
        {
            return None;
        }
        self.layers.recheck(signal)?;
        if let Some(source) = &self.legacy {
            legacy_inputs(&self.project.dir)?.then_some(())?;
            source.check()?;
            return Some(values);
        }
        check_legacy(&self.project.dir, self.legacy_mode)
            .or_else(|| super::migration::local_inputs(&self.project.dir))?;
        if host {
            no_legacy_backend(&self.project.dir, &self.layers)?;
        } else {
            check_backend(&self.project.dir, &self.layers, None)?;
        }
        Some(values)
    }
}

fn legacy_inputs(dir: &Path) -> Option<bool> {
    // Plain Compose dotenv files supply Compose interpolation directly.
    // Pin them just like a declared v1 contract without importing their
    // contents into the Docker process or starting a migration.
    inputs::present(&dir.join("hack.env.json"))?;
    if !inputs::absent(&dir.join(".env.state.json")) {
        return Some(false);
    }
    for file in fs::read_dir(dir).ok()? {
        let name = file
            .ok()?
            .file_name()
            .into_string()
            .ok()?
            .to_ascii_lowercase();
        if name.starts_with("hack.env.") && name.ends_with(".yaml") {
            return Some(false);
        }
    }
    Some(true)
}
