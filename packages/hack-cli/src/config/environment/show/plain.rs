//! Single-value reads are raw bytes, without decorations or an added newline.
//! Keep disclosure separate from config planning, explanations and ordinary
//! listings. Even the plaintext list has no field for a secret's contents.
use super::super::{envelope, external, keys};
use super::{
    Invocation, Selection, bundle,
    layers::{self, Layers, Winner},
    output,
};
use indexmap::IndexMap;
use serde_yaml_ng::Value as Yaml;
use std::{
    collections::HashMap,
    io::{self, Write},
    path::Path,
    process::ExitCode,
    sync::atomic::AtomicUsize,
};

#[derive(Clone, Copy)]
pub(super) enum Disclosure<'a> {
    None,
    List,
    Terminal,
    One(&'a str),
}
impl<'a> Disclosure<'a> {
    pub(super) fn parse(cmd: &'a Invocation) -> Option<Self> {
        if cmd.path == "env get" {
            let key = cmd.value("@key")?;
            return layers::variable(key).then_some(Self::One(key));
        }
        if cmd.flag("show-values") || cmd.flag("show-secrets") {
            return (cmd.path == "env list").then_some(Self::Terminal);
        }
        if cmd.flag("plaintext-values") {
            return (cmd.path == "env list").then_some(Self::List);
        }
        Some(Self::None)
    }
}

pub(in crate::config::environment) type Values = HashMap<String, zeroize::Zeroizing<String>>;

mod scalar;
pub(in crate::config::environment) use scalar::visit as visit_scalars;

pub(in crate::config::environment) fn read(
    layers: &Layers,
    winners: &IndexMap<&str, Winner<'_>>,
) -> Option<Values> {
    let mut values = Values::new();
    visit_plain(
        layers,
        winners.iter().map(|(&key, &winner)| (key, winner)),
        |_, key, value| {
            values
                .insert(key.to_owned(), zeroize::Zeroizing::new(value))
                .is_none()
                .then_some(())
        },
    )?;
    Some(values)
}

/// A single verified parse serves all selected scopes, including services
/// which bind the same name to different values in the same file.
pub(super) fn reveal(layers: &Layers, winners: &IndexMap<&str, Winner<'_>>) -> Option<Values> {
    let mut values = Values::new();
    layers.visit_values(
        winners
            .iter()
            .filter(|(_, w)| w.reference.is_none())
            .map(|(&key, &winner)| (key, winner)),
        |_, key, value| {
            values
                .insert(key.to_owned(), zeroize::Zeroizing::new(value))
                .is_none()
                .then_some(())
        },
    )?;
    Some(values)
}

pub(in crate::config::environment) fn visit_plain<'a>(
    layers: &Layers,
    winners: impl IntoIterator<Item = (&'a str, Winner<'a>)>,
    mut emit: impl FnMut(&str, &str, String) -> Option<()>,
) -> Option<()> {
    let mut by_file: HashMap<&Path, Vec<(&str, &str)>> = HashMap::new();
    for (key, entry) in winners {
        if !entry.secret {
            by_file
                .entry(entry.path)
                .or_default()
                .push((entry.scope, key));
        }
    }
    for (path, keys) in by_file {
        let text = layers.verified(path)?;
        scalar::visit(&text, &keys, &mut emit)?;
    }
    Some(())
}

pub(super) fn refused() -> io::Result<ExitCode> {
    output::diagnostic(
        "Unable to read env value. Check the key, arguments, project env configuration, and key/backend access. Use hack env get --help for usage.",
    );
    Ok(ExitCode::FAILURE)
}

pub(super) fn get(
    key: &str,
    scope: &str,
    selected: &Selection,
    layers: &Layers,
    exe: &Path,
    signal: &AtomicUsize,
    source: &keys::Request,
) -> Option<io::Result<ExitCode>> {
    if !selected.authored && layers.files().is_empty() {
        return None;
    }
    if scope != "global"
        && !selected.services.contains(scope)
        && !layers.scopes().any(|s| s == scope)
    {
        return Some(refused());
    }
    let mut winners = layers.winning(scope, false)?;
    winners.retain(|name, _| *name == key);
    if selected.authored
        && let Some(failure) = bundle::check_with(exe, signal, |_, _| refused())
    {
        return Some(failure);
    }
    if let Some(entry) = winners.get(key).filter(|entry| entry.secret) {
        if let Some(reference) = entry.reference {
            layers.recheck(signal)?;
            selected.unchanged()?;
            let result = external::resolve(&selected.project.root, [(key, reference)], signal);
            if bundle::interrupted(signal).is_some() {
                drop(result);
                return Some(Ok(external::cancelled(signal).unwrap_or(ExitCode::FAILURE)));
            }
            if layers.recheck(signal).is_none() || selected.unchanged().is_none() {
                return Some(refused());
            }
            return Some(match result {
                Err(message) => {
                    output::diagnostic(&format!("E_ENV_SOURCE_UNAVAILABLE: {message}"));
                    Ok(ExitCode::FAILURE)
                }
                Ok(values) => match values.get(reference) {
                    Some(value) => {
                        output::stream::write(signal, |out| out.write_all(value.as_bytes()))
                    }
                    None => refused(),
                },
            });
        }
        return Some(secret(selected, layers, entry, key, source, signal));
    }
    let values = read(layers, &winners)?;
    layers.recheck(signal)?;
    selected.unchanged()?;
    if let Some(code) = bundle::interrupted(signal) {
        return Some(Ok(code));
    }
    Some(single(values.get(key).map(|v| v.as_str())))
}
pub(super) fn single(value: Option<&str>) -> io::Result<ExitCode> {
    match value {
        None => {
            output::diagnostic("Env value is not set in the selected scope and overlay.");
            Ok(ExitCode::FAILURE)
        }
        Some(value) => emit(value.as_bytes()),
    }
}

fn secret(
    selected: &Selection,
    layers: &Layers,
    winner: &Winner<'_>,
    name: &str,
    request: &keys::Request,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let read = || {
        let key = request.resolve(&selected.project.root, signal)??;
        let value =
            envelope::Document::read(layers, winner.path)?.open(winner.scope, name, &key)?;
        layers.recheck(signal)?;
        selected.unchanged()?;
        // Re-select as well as re-reading. A new checkout-local key takes
        // priority over a previously selected environment or shared key.
        if request.resolve(&selected.project.root, signal)?? != key {
            return None;
        }
        Some(value)
    };
    let value = read();
    if let Some(code) = bundle::interrupted(signal) {
        return Ok(code);
    }
    let Some(bytes) = value else { return refused() };
    emit(&bytes)
}

fn emit(bytes: &[u8]) -> io::Result<ExitCode> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)
        .and_then(|()| out.flush())
        .map(|()| ExitCode::SUCCESS)
}
