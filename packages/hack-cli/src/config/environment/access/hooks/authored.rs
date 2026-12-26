//! An authored job may target a workload or the shared host. The owner
//! reopens its own files. Only selected sealed source keys whose opening
//! key lives in the parent environment cross the private socket.
use super::*;
use crate::config::environment::layers::Winner;

type Targets = BTreeMap<String, BTreeMap<String, String>>;

impl Layers {
    fn selected_secrets<'a>(
        &'a self,
        targets: &'a Targets,
        host: bool,
    ) -> Option<Vec<(&'a str, Winner<'a>)>> {
        let mut result = BTreeMap::new();
        let mut remaining = 65_536;
        for (target, keys) in targets {
            let winners = self.winning_bounded(target, host, &mut remaining)?;
            for (name, scope) in keys {
                let source = *winners.get(name.as_str())?;
                if !source.secret
                    || source.scope != scope
                    || source.reference.is_some()
                    || KEY_MATERIAL.contains(&name.as_str())
                {
                    return None;
                }
                // Deduplicate two destinations or targets that refer to
                // the same source. Equal names in different layers differ.
                let slot = (source.path, source.scope, name);
                result.insert(slot, (name.as_str(), source));
            }
        }
        // The binding covers these files and the target-to-source map.
        // Send only ordinal slots, never file paths or variable names.
        Some(result.into_values().collect())
    }

    pub(in crate::config) fn authored_batch(
        &self,
        plan: &str,
        targets: &Targets,
        host: bool,
        signal: &AtomicUsize,
    ) -> Option<HookBatch> {
        self.recheck(signal)?;
        let mut batch = HookBatch {
            binding: self.hook_binding(&serde_json::json!(["authored", plan, targets]), host)?,
            values: BTreeMap::new(),
        };
        if targets.is_empty() {
            return Some(batch);
        }
        let access = self.access.as_ref()?;
        match &access.credential {
            Credential::Local {
                source: keys::Source::File(..),
                ..
            } => (),
            Credential::Local {
                source: keys::Source::Variable(keys::Origin::Default, _),
                ..
            } => {
                for (slot, (name, source)) in self
                    .selected_secrets(targets, host)?
                    .into_iter()
                    .enumerate()
                {
                    batch
                        .values
                        .insert(slot.to_string(), access.get(source, name)?);
                }
            }
            _ => return None,
        }
        Some(batch)
    }

    pub(in crate::config) fn accept_authored(
        &mut self,
        root: &Path,
        plan: &str,
        targets: &Targets,
        host: bool,
        batch: &HookBatch,
        signal: &AtomicUsize,
    ) -> Option<()> {
        if batch.binding
            != self.hook_binding(&serde_json::json!(["authored", plan, targets]), host)?
        {
            return None;
        }
        if batch.values.is_empty() {
            self.unlock_for_hooks(root, targets.keys().map(|s| (s.as_str(), host)), signal)?;
            if !targets.is_empty()
                && !matches!(
                    self.access.as_ref()?.credential,
                    Credential::Local {
                        source: keys::Source::File(..),
                        ..
                    }
                )
            {
                return None;
            }
            return self.recheck(signal);
        }
        let expected = self.selected_secrets(targets, host)?;
        if expected.len() != batch.values.len() {
            return None;
        }
        let mut access = Access {
            root: root.to_owned(),
            credential: Credential::Launcher(keys::Request::default()),
            entries: BTreeMap::new(),
        };
        let mut budget = MAX_INPUT_BYTES;
        for (slot, (name, source)) in expected.into_iter().enumerate() {
            let value = batch.values.get(&slot.to_string())?;
            budget = budget.checked_sub(value.len())?;
            access
                .entries
                .entry(source.path.into())
                .or_default()
                .entry(source.scope.into())
                .or_default()
                .insert(name.into(), Zeroizing::new(value.as_bytes().to_vec()));
        }
        self.access = Some(access);
        self.recheck(signal)
    }
}
