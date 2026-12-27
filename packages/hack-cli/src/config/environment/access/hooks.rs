//! A detached Direct VM owner has no caller environment. A project
//! whose only key source is the launching process may still owe shutdown
//! hooks. Hand it only sealed winners for the global host target, opened
//! by the launcher. Local files, plaintext and trust settings are re-read.
#[cfg(direct_authored)]
mod authored;
use super::{Access, Credential, Layers, keys};
use crate::process::KEY_MATERIAL;
use hack_config_compiler::MAX_INPUT_BYTES;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicUsize};
use zeroize::{Zeroize, Zeroizing};

/// Ephemeral private frame only. Never part of the launch record.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HookBatch {
    binding: [u8; 32],
    values: BTreeMap<String, String>,
}

impl Drop for HookBatch {
    fn drop(&mut self) {
        for value in self.values.values_mut() {
            value.zeroize();
        }
    }
}

impl Layers {
    pub(in crate::config::environment) fn hook_batch(
        &self,
        settings: &serde_json::Value,
        dedicated_host: bool,
        signal: &AtomicUsize,
    ) -> Option<Option<HookBatch>> {
        let Some(access) = &self.access else {
            return Some(None);
        };
        match &access.credential {
            Credential::Local {
                source: keys::Source::File(..),
                ..
            } => return Some(None),
            Credential::Local {
                source: keys::Source::Variable(keys::Origin::Default, _),
                ..
            } => (),
            _ => return None,
        }
        self.recheck(signal)?;
        let mut batch = HookBatch {
            binding: self.hook_binding(settings, dedicated_host)?,
            values: BTreeMap::new(),
        };
        for (name, winner) in self.winning("global", dedicated_host)? {
            if winner.secret && winner.reference.is_none() {
                if KEY_MATERIAL.contains(&name) {
                    return None;
                }
                batch.values.insert(name.into(), access.get(winner, name)?);
            }
        }
        (!batch.values.is_empty()).then_some(Some(batch))
    }

    pub(in crate::config::environment) fn accept_hooks(
        &mut self,
        root: &Path,
        settings: &serde_json::Value,
        dedicated_host: bool,
        batch: &HookBatch,
        signal: &AtomicUsize,
    ) -> Option<()> {
        if batch.values.is_empty()
            || batch.binding != self.hook_binding(settings, dedicated_host)?
        {
            return None;
        }
        let mut access = Access {
            root: root.to_owned(),
            credential: Credential::Launcher(keys::Request::SelectedCheckout),
            entries: BTreeMap::new(),
        };
        let mut budget = MAX_INPUT_BYTES;
        let mut count = 0;
        for (name, winner) in self.winning("global", dedicated_host)? {
            if !winner.secret || winner.reference.is_some() {
                continue;
            }
            if KEY_MATERIAL.contains(&name) {
                return None;
            }
            let value = batch.values.get(name)?;
            budget = budget.checked_sub(value.len())?;
            access
                .entries
                .entry(winner.path.into())
                .or_default()
                .entry(winner.scope.into())
                .or_default()
                .insert(name.into(), Zeroizing::new(value.as_bytes().to_vec()));
            count += 1;
        }
        if count != batch.values.len() {
            return None;
        }
        self.access = Some(access);
        self.recheck(signal)
    }
}

#[cfg(test)]
mod tests;
