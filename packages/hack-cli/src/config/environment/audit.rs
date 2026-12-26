//! Inspect each layer once and expose counts only. The reader's key
//! discovery, layer labels and authenticated context remain authoritative.
mod diagnose;
use super::{envelope, keys, layers, yaml};
use crate::settings;
pub(crate) use diagnose::layer_problems;
use std::{path::Path, sync::atomic::AtomicUsize};
use zeroize::Zeroizing;

#[derive(Default)]
pub(crate) struct LayerAudit {
    pub missing: usize,
    pub mismatched: usize,
    pub failures: usize,
    pub total: usize,
}

struct Counts {
    secrets: usize,
    open: usize,
    unopened: Vec<(String, String)>,
}

fn inspect(path: &Path, key: Option<&keys::Key>, signal: &AtomicUsize) -> Option<Counts> {
    let bytes =
        Zeroizing::new(settings::read_regular(path, hack_config_compiler::MAX_INPUT_BYTES).ok()?);
    let text = std::str::from_utf8(&bytes).ok()?;
    let doc = yaml::metadata(text)?;
    if !layers::valid_document(&doc) {
        return None;
    }
    let name = path
        .file_name()?
        .to_str()?
        .strip_prefix("hack.env.")?
        .strip_suffix(".yaml")?;
    let layer = if name == "local"
        && !super::local_tracking(path.parent()?.parent()?, signal)?
            .unwrap_or_else(|| doc.get("environment").and_then(|v| v.as_str()) == Some("local"))
    {
        "default.local"
    } else {
        name
    };
    let id = if doc.get("version")?.as_u64()? == 2 {
        Some(doc.get("id")?.as_str()?)
    } else {
        None
    };
    let mut counts = Counts {
        secrets: 0,
        open: 0,
        unopened: Vec::new(),
    };
    for (scope, vars) in doc.get("values")?.as_mapping()? {
        for (var, value) in vars.as_mapping()? {
            let Some(sealed) = value.get("secure").and_then(|v| v.as_str()) else {
                continue;
            };
            counts.secrets += 1;
            let context = envelope::Context {
                id,
                layer,
                scope: scope.as_str()?,
                name: var.as_str()?,
            };
            if key.is_some_and(|k| envelope::open(k.text(), sealed, &context).is_some()) {
                counts.open += 1
            } else if key.is_some() && counts.unopened.len() < 10 {
                counts
                    .unopened
                    .push((context.scope.into(), context.name.into()));
            }
        }
    }
    Some(counts)
}

pub(crate) fn audit_layers(
    root: &Path,
    dir: &Path,
    names: &[String],
    signal: &AtomicUsize,
) -> LayerAudit {
    let mut out = LayerAudit::default();
    let key = std::cell::OnceCell::new();
    for name in names {
        if !name.starts_with("hack.env.") || !name.ends_with(".yaml") {
            continue;
        }
        let key = key.get_or_init(|| {
            keys::Request::SelectedCheckout
                .resolve(root, signal)
                .flatten()
        });
        match inspect(&dir.join(name), key.as_ref(), signal) {
            None => out.failures += 1,
            Some(c) => {
                out.total += c.secrets;
                if key.is_none() {
                    out.missing += c.secrets
                } else if c.open < c.secrets {
                    out.mismatched += 1
                }
            }
        }
    }
    out
}
