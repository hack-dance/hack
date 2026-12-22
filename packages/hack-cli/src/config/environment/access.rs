//! Open the winning encrypted entries once. A shared value used in many
//! service maps is authenticated in its source scope. Do not retain the
//! opening key or publish its verifier in a receipt or fingerprint.
mod hooks;
use super::{
    bundle, envelope, keys,
    layers::{Layers, Winner},
    show,
};
use hack_config_compiler::MAX_INPUT_BYTES;
pub(crate) use hooks::HookBatch;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};
use zeroize::Zeroizing;

type Scopes = BTreeMap<String, BTreeMap<String, Zeroizing<Vec<u8>>>>;
pub(super) struct Access {
    root: PathBuf,
    credential: Credential,
    entries: BTreeMap<PathBuf, Scopes>,
}

enum Credential {
    Local {
        source: keys::Source,
        request: keys::Request,
        verifier: Zeroizing<[u8; 32]>,
    },
    // The default key came from the parent process. The detached owner
    // never receives it. A new on-disk source invalidates this snapshot.
    Launcher,
}

impl Access {
    pub(super) fn check(&self, signal: &AtomicUsize) -> Option<()> {
        match &self.credential {
            Credential::Local {
                source,
                request,
                verifier,
            } => {
                let key = request.resolve(&self.root, signal)??;
                let now = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(key.text())));
                (*source == key.source && now == *verifier).then_some(())
            }
            Credential::Launcher => keys::Request::default()
                .resolve(&self.root, signal)?
                .is_none()
                .then_some(()),
        }
    }
    fn get(&self, entry: Winner<'_>, name: &str) -> Option<String> {
        let bytes = self.entries.get(entry.path)?.get(entry.scope)?.get(name)?;
        Some(std::str::from_utf8(bytes).ok()?.to_owned())
    }
}

impl Layers {
    /// Select effective entries from the requested maps, including global
    /// interpolation. No key lookup occurs for a metadata-only operation or
    /// when later overlays have replaced all encrypted values.
    pub(in crate::config) fn unlock_for_hooks<'a>(
        &mut self,
        root: &Path,
        targets: impl IntoIterator<Item = (&'a str, bool)>,
        signal: &AtomicUsize,
    ) -> Option<()> {
        self.unlock_targets(root, targets, signal, &keys::Request::default())
    }

    pub(in crate::config) fn unlock<'a>(
        &mut self,
        root: &Path,
        services: impl Iterator<Item = &'a str>,
        host: bool,
        signal: &AtomicUsize,
    ) -> Option<()> {
        self.unlock_with(root, services, host, signal, &keys::Request::default())
    }

    pub(super) fn unlock_with<'a>(
        &mut self,
        root: &Path,
        services: impl Iterator<Item = &'a str>,
        host: bool,
        signal: &AtomicUsize,
        request: &keys::Request,
    ) -> Option<()> {
        let targets = std::iter::once("global")
            .chain(services)
            .flat_map(|service| {
                [false, true]
                    .into_iter()
                    .filter(move |on| !*on || host)
                    .map(move |on| (service, on))
            });
        self.unlock_targets(root, targets, signal, request)
    }
    pub(super) fn unlock_targets<'a>(
        &mut self,
        root: &Path,
        targets: impl IntoIterator<Item = (&'a str, bool)>,
        signal: &AtomicUsize,
        request: &keys::Request,
    ) -> Option<()> {
        if !self.has_secrets() {
            return Some(());
        }
        let mut remaining = 65_536;
        let mut by_path = BTreeMap::<&Path, std::collections::BTreeSet<(&str, &str)>>::new();
        for (service, is_host) in targets {
            for (key, entry) in self.winning_bounded(service, is_host, &mut remaining)? {
                if entry.secret && entry.reference.is_none() {
                    by_path
                        .entry(entry.path)
                        .or_default()
                        .insert((entry.scope, key));
                }
            }
        }
        if by_path.is_empty() {
            return Some(());
        }
        let key = request.resolve(root, signal)??;
        let mut entries = BTreeMap::new();
        let mut budget = MAX_INPUT_BYTES;
        for (path, winners) in by_path {
            let doc = envelope::Document::read(self, path)?;
            let mut scopes = BTreeMap::new();
            for (scope, name) in winners {
                if bundle::interrupted(signal).is_some() {
                    return None;
                }
                let bytes = doc.open(scope, name, &key)?;
                budget = budget.checked_sub(bytes.len())?;
                scopes
                    .entry(scope.to_owned())
                    .or_insert_with(BTreeMap::new)
                    .insert(name.to_owned(), bytes);
            }
            entries.insert(path.to_owned(), scopes);
        }
        let verifier = Zeroizing::new(Sha256::digest(key.text()).into());
        self.access = Some(Access {
            root: root.to_owned(),
            credential: Credential::Local {
                source: key.source,
                request: request.clone(),
                verifier,
            },
            entries,
        });
        self.recheck(signal)
    }

    pub(in crate::config) fn forget_values(&mut self) {
        if let Some(access) = &mut self.access {
            access.entries.clear()
        }
    }

    pub(super) fn visit_values<'a>(
        &self,
        entries: impl IntoIterator<Item = (&'a str, Winner<'a>)>,
        mut emit: impl FnMut(&str, &str, String) -> Option<()>,
    ) -> Option<()> {
        let mut plain = Vec::new();
        for (name, entry) in entries {
            if let Some(reference) = entry.reference {
                emit(entry.scope, name, self.external.get(reference)?.to_string())?;
            } else if entry.secret {
                emit(entry.scope, name, self.access.as_ref()?.get(entry, name)?)?;
            } else {
                plain.push((name, entry));
            }
        }
        show::visit_plain(self, plain, emit)
    }

    pub(super) fn values(&self, scope: &str, host: bool) -> Option<BTreeMap<String, String>> {
        let entries = self.winning(scope, host)?;
        let count = entries.len();
        let mut values = BTreeMap::new();
        self.visit_values(entries, |_, name, value| {
            values
                .insert(name.to_owned(), value)
                .is_none()
                .then_some(())
        })?;
        (values.len() == count).then_some(values)
    }
}
