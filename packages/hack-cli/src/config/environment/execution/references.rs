//! A Compose plan holds names and locations only. Never load provider
//! answers into the project environment, the host view, or fingerprints.
use super::{Compose, ExecutionEnv, Layers};
use crate::config::environment::external;
use std::{collections::BTreeMap, sync::atomic::AtomicUsize};
use zeroize::Zeroizing;

type Entries = BTreeMap<String, String>;
#[derive(Default)]
pub(super) struct References {
    scopes: BTreeMap<String, Entries>,
    host: Entries,
    dedicated_host: bool,
}

impl References {
    pub(super) fn read(layers: &mut Layers, compose: &Compose) -> Option<Self> {
        let mut refs = Self::default();
        if !layers.has_references() {
            return Some(refs);
        }
        let mut remaining = 65_536;
        let mut budget = hack_config_compiler::MAX_INPUT_BYTES;
        let mut winners = |scope: &str, host: bool| -> Option<Entries> {
            let mut vars = Entries::new();
            for (key, winner) in layers.winning_bounded(scope, host, &mut remaining)? {
                if let Some(location) = winner.reference {
                    budget = budget.checked_sub(key.len() + location.len())?;
                    vars.insert(key.to_owned(), location.to_owned());
                }
            }
            Some(vars)
        };
        let separate = !compose.services.iter().any(|name| name == "host");
        refs.dedicated_host = separate;
        refs.host = winners("global", separate)?;
        for name in std::iter::once("global")
            .chain(compose.services.iter().map(String::as_str))
            .chain(layers.scopes().map(String::as_str))
        {
            if refs.scopes.contains_key(name) {
                continue;
            }
            let vars = winners(name, false)?;
            refs.scopes.insert(name.to_owned(), vars);
        }
        // Empty placeholders shadow inherited values. Only the generated
        // service variables are filled, immediately before Docker runs.
        for location in refs
            .scopes
            .values()
            .flat_map(Entries::values)
            .chain(refs.host.values())
        {
            layers.external.entry(location.clone()).or_default();
        }
        refs.scopes.retain(|_, entries| !entries.is_empty());
        Some(refs)
    }
    pub(super) fn blank(&self, values: &mut Entries, host: bool) {
        if host {
            for key in self.host.keys() {
                values.insert(key.clone(), String::new());
            }
        } else {
            for name in self
                .scopes
                .iter()
                .filter(|(scope, _)| !self.dedicated_host || scope.as_str() != "host")
                .flat_map(|(_, entries)| entries.keys())
            {
                values.entry(name.clone()).or_default();
            }
        }
    }
}

impl ExecutionEnv {
    pub(crate) fn references(&self, scope: &str) -> Option<&Entries> {
        self.references.scopes.get(scope)
    }
    pub(crate) fn reference_scopes(&self) -> impl Iterator<Item = &str> {
        self.references.scopes.keys().map(String::as_str)
    }
    pub(crate) fn host_references(&self) -> impl Iterator<Item = &str> {
        self.references.host.keys().map(String::as_str)
    }
    pub(crate) fn resolve_references<'a>(
        &self,
        entries: impl IntoIterator<Item = (&'a str, &'a str)>,
        signal: &AtomicUsize,
    ) -> Result<BTreeMap<String, Zeroizing<String>>, String> {
        external::resolve(self.root(), entries, signal)
    }
}
