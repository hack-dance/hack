//! Read only the selected managed documents. Source bytes never reach the
//! compiler, a process argument, a diagnostic or a serialized metadata type.
//! Unknown syntax and active migrations stay with the
//! existing managed input owner. Never consult a key or a decrypted cache.
use super::*;
use crate::config::environment::{clear_journal, layers::Layers};
use crate::inputs::Authored;
use hack_config_compiler::environment::{EnvMetadata, HostMetadata};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::Ordering,
};

pub(super) fn acquire(
    selected: &resolve::Selection,
    signal: &AtomicUsize,
) -> Option<(EnvMetadata, Layers)> {
    let ResolveResult::Success {
        declared_workloads,
        local_resolution,
        host_env_targets,
        ..
    } = &selected.result
    else {
        return None;
    };
    let root = selected.root.as_path();
    let overlay = local_resolution.overlay.as_deref();
    if let Some(label) = overlay
        && !label.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    {
        return None;
    }
    let home = selected.active_home.clone().or_else(settings::home)?;
    let mut sources = Vec::new();
    for path in std::iter::once(root).chain(selected.primary.as_deref()) {
        clear_journal(&home, path)?;
        sources.push(Authored::from_root(path)?);
    }
    let (layers, overlay_exists) =
        Layers::inspect(root, selected.primary.as_deref(), overlay, signal)?;
    if signal.load(Ordering::Relaxed) != 0 {
        return None;
    }
    layers.recheck(signal)?;
    let request = selected.request.as_ref()?;
    for (index, source) in sources.iter().enumerate() {
        let local = if index == 0 {
            &request.checkout_local
        } else {
            &request.primary_local
        };
        if !source.unchanged() || &source.local()? != local {
            return None;
        }
        clear_journal(&home, &source.root)?;
    }
    if sources.first()?.text != request.project {
        return None;
    }

    // The compatibility reader bounds the projection before filtering out
    // inactive scopes. Their global fan-out is part of the same budget.
    let mut remaining = MAX_INPUT_BYTES.checked_sub(256 + overlay.map_or(0, str::len))?;
    layers.bindings(None, false, &mut remaining)?;
    let mut workloads = BTreeMap::new();
    for name in declared_workloads.keys() {
        workloads.insert(
            name.clone(),
            layers.bindings(Some(name), false, &mut remaining)?,
        );
    }
    let inactive = layers
        .scopes()
        .filter(|k| k.as_str() != "global" && !declared_workloads.contains_key(*k))
        .collect::<BTreeSet<_>>();
    for name in &inactive {
        layers.bindings(Some(name), false, &mut remaining)?;
        remaining = remaining.checked_sub(name.len() + 3)?;
    }
    let host = if let Some(targets) = host_env_targets {
        let shared = !declared_workloads.contains_key("host");
        let default = if targets.include_default {
            Some(layers.bindings(None, shared, &mut remaining)?)
        } else {
            None
        };
        let mut workloads = BTreeMap::new();
        for name in &targets.workloads {
            workloads.insert(
                name.clone(),
                layers.bindings(Some(name), shared, &mut remaining)?,
            );
        }
        Some(HostMetadata { default, workloads })
    } else {
        None
    };
    let metadata = EnvMetadata {
        metadata_version: 1,
        overlay: local_resolution.overlay.clone(),
        overlay_exists,
        workloads,
        inactive_scopes: inactive
            .into_iter()
            .filter(|s| s.as_str() != "host")
            .cloned()
            .collect(),
        host,
        runtime: None,
    };
    (serde_json::to_vec(&metadata).ok()?.len() <= MAX_INPUT_BYTES).then_some((metadata, layers))
}
