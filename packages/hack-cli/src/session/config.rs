//! Session discovery uses the current directory. A registry association is
//! for display only and never grants permission to select a different server.
use crate::{
    inputs::{Format, absent, format_at, present},
    settings,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Tmux,
    Disabled,
    Removed,
    Native,
    Conflict,
}

fn mode(value: &str) -> Option<Mode> {
    match settings::trim(value).to_ascii_lowercase().as_str() {
        "tmux" | "auto" => Some(Mode::Tmux),
        "none" => Some(Mode::Disabled),
        "zellij" => Some(Mode::Removed),
        _ => None,
    }
}

fn config(path: &Path) -> Option<Value> {
    if absent(path) {
        return Some(Value::Null);
    }
    let bytes = settings::read_regular(path, 1024 * 1024).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn configured(value: &Value) -> Option<Mode> {
    mode(value["sessions"]["mux"].as_str()?)
}

/// Global installation never consults the project. Preserve the distinction
/// between an explicit tmux selection and auto for the installation hint.
pub(crate) fn global_mux() -> Option<(Mode, bool)> {
    let selected = settings::var("HACK_SESSIONS_MUX")?;
    if let Some(mux) = mode(&selected) {
        return Some((mux, settings::trim(&selected).eq_ignore_ascii_case("tmux")));
    }
    let document = config(&settings::config_path()?)?;
    let raw = document["sessions"]["mux"].as_str().unwrap_or_default();
    Some((
        mode(raw).unwrap_or(Mode::Tmux),
        settings::trim(raw).eq_ignore_ascii_case("tmux"),
    ))
}

/// Authored documents own their session settings. Legacy discovery
/// deliberately stops at a native marker, even with an override.
#[cfg(direct_authored)]
pub(crate) fn authored_tmux(doc: &Value, global: &Path) -> Option<()> {
    let selected = mode(&settings::var("HACK_SESSIONS_MUX")?).or_else(|| configured(doc));
    let mode = match selected {
        Some(value) => value,
        None => configured(&config(global)?).unwrap_or(Mode::Tmux),
    };
    (mode == Mode::Tmux).then_some(())
}

fn project_mode(dir: &Path, value: &Value, env_mode: Option<Mode>) -> Option<Option<Mode>> {
    if env_mode.is_none()
        && absent(&dir.join("hack.config.json"))
        && !absent(&dir.join("hack.toml"))
    {
        // The legacy TOML reader owns this selection.
        return None;
    }
    Some(env_mode.or_else(|| configured(value)))
}

/// Match discoverProjectInputs: .hack wins over an earlier .dev, and
/// discovery cannot cross a native marker even with an env override.
pub fn select(start: &Path, global: &Path) -> Option<Mode> {
    let env_mode = mode(&settings::var("HACK_SESSIONS_MUX")?);
    let mut legacy: Option<PathBuf> = None;
    let fallback = || {
        if let Some(m) = env_mode {
            return Some(m);
        }
        Some(configured(&config(global)?).unwrap_or(Mode::Tmux))
    };
    for root in start.ancestors() {
        let dir = root.join(".hack");
        let old = root.join(".dev");
        if !absent(&dir.join(".internal/legacy-compose-adoption-v1")) {
            return None;
        }
        let config_path = dir.join("hack.config.json");
        let value = config(&config_path)?;
        let marked = value.get("schema_version").is_some();
        let format = format_at(root, marked)?;
        if format != Format::Legacy {
            if legacy.is_some() {
                break;
            }
            return Some(if format == Format::Conflict {
                Mode::Conflict
            } else {
                Mode::Native
            });
        }
        if present(&dir.join("docker-compose.yml"))? {
            return project_mode(&dir, &value, env_mode)?.or_else(fallback);
        }
        if legacy.is_none() && present(&old.join("docker-compose.yml"))? {
            legacy = Some(old);
        }
    }
    if let Some(dir) = legacy {
        let value = config(&dir.join("hack.config.json"))?;
        return project_mode(&dir, &value, env_mode)?.or_else(fallback);
    }
    fallback()
}
