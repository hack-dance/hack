//! A check may authenticate an existing file using its configured source.
//! It cannot provision a key, access the OS keychain or expose key bytes.
use super::{KEY_ENV, KEY_LIMIT, cipher};
use crate::{inputs, launcher, settings, worktree};
use std::{os::unix::fs::MetadataExt, path::Path, sync::atomic::AtomicUsize};
use zeroize::Zeroizing;

#[derive(Clone)]
pub(crate) enum KeyState {
    Absent,
    Unreadable,
    Uninspected,
    Opens { env: bool },
    Wrong { env: bool },
    Missing,
    Refused(String),
}

pub(crate) fn uses(global: &Path, dir: &Path) -> bool {
    let read = |p: &Path| {
        settings::read_regular(p, 1024 * 1024)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    };
    let portable = |v: &serde_json::Value| {
        v.pointer("/controlPlane/secrets/storePlaintextInBackend")
            .and_then(|p| p.as_bool())
    };
    if read(&dir.join("hack.config.json"))
        .as_ref()
        .and_then(portable)
        .or_else(|| read(global).as_ref().and_then(portable))
        == Some(true)
    {
        return true;
    }
    let file = dir.join("hack.env.json");
    if crate::inputs::absent(&file) {
        return false;
    }
    let Some(doc) = read(&file) else { return true };
    doc["version"] != 1
        || doc["vars"].as_array().is_none_or(|vars| {
            vars.iter().any(|v| {
                v["source"] == "keychain"
                    || v["key"]
                        .as_str()
                        .is_none_or(|k| !crate::config::env_variable(k))
            })
        })
}

/// Examine only regular retired stores, including the original flat format.
/// A restored archive can leave its empty directory behind.
pub(crate) fn retired(store: &Path) -> Vec<std::path::PathBuf> {
    let Some(name) = store.file_name().and_then(|s| s.to_str()) else {
        return vec![];
    };
    let prefix = format!("{name}.retired-");
    let mut files = vec![];
    for entry in store
        .parent()
        .and_then(|p| std::fs::read_dir(p).ok())
        .into_iter()
        .flatten()
        .flatten()
    {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with(&prefix))
        {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = if kind.is_dir() {
            entry.path().join(name)
        } else {
            entry.path()
        };
        if path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            files.push(path);
        }
    }
    files.sort_by(|a, b| crate::output::locale_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    files
}

pub(crate) fn refused_store(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| !m.is_file() || m.len() > cipher::LIMIT as u64)
}

pub(crate) fn envelope_present(path: &Path) -> bool {
    settings::read_regular(path, cipher::LIMIT)
        .map(Zeroizing::new)
        .is_ok_and(|data| {
            std::str::from_utf8(&data)
                .map(settings::trim)
                .is_ok_and(cipher::valid_envelope)
        })
}

#[cfg(test)]
mod tests;

fn missing() -> KeyState {
    if settings::var("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK")
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    {
        KeyState::Missing
    } else {
        KeyState::Uninspected
    }
}

fn tracked(path: &Path, signal: &AtomicUsize) -> Option<bool> {
    let parent = path.parent()?.canonicalize().ok()?;
    if !parent.ancestors().any(|p| !inputs::absent(&p.join(".git"))) {
        return Some(false);
    }
    let name = path.file_name()?.to_str()?;
    Some(
        !worktree::git(
            &parent,
            &["--literal-pathspecs", "ls-files", "-z", "--", name],
            signal,
        )?
        .is_empty(),
    )
}

pub(crate) fn inspect(store: &Path, key: &Path, signal: &AtomicUsize) -> KeyState {
    if inputs::absent(store) {
        return KeyState::Absent;
    }
    let Ok(data) = settings::read_regular(store, cipher::LIMIT).map(Zeroizing::new) else {
        return KeyState::Unreadable;
    };
    let Ok(text) = std::str::from_utf8(&data).map(settings::trim) else {
        return KeyState::Unreadable;
    };
    if text.is_empty() {
        return KeyState::Absent;
    }
    let check = |value: &str, env: bool| {
        if cipher::authenticate(text, value).is_some() {
            KeyState::Opens { env }
        } else {
            KeyState::Wrong { env }
        }
    };
    let Some(value) = settings::var(KEY_ENV).map(Zeroizing::new) else {
        return KeyState::Unreadable;
    };
    if !value.is_empty() {
        return check(&value, true);
    }
    if inputs::absent(key) {
        return missing();
    }
    let path = key.display();
    let refusal = || {
        KeyState::Refused(format!(
            "Refused the encrypted secret key at {path}: it is a symlink or not a regular file (values omitted). Replace it with a regular file this user owns (mode 0600), then retry."
        ))
    };
    let Ok(meta) = key.symlink_metadata() else {
        return refusal();
    };
    // SAFETY: getuid takes no arguments.
    if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } || meta.nlink() != 1 {
        return refusal();
    }
    let Ok(bytes) = settings::read_regular(key, KEY_LIMIT).map(Zeroizing::new) else {
        return refusal();
    };
    let Ok(secret) = std::str::from_utf8(&bytes).map(settings::trim) else {
        return refusal();
    };
    if secret.is_empty() {
        return missing();
    }
    let mode = meta.mode() & 0o777;
    if mode & 0o077 != 0 {
        let quoted = launcher::quote(&key.to_string_lossy());
        return KeyState::Refused(format!(
            "Refused the encrypted secret key at {path}: other users can read or write it (mode {mode:o}; values omitted). Run: chmod 600 {quoted}"
        ));
    }
    match tracked(key, signal) {
        Some(true) => {
            return KeyState::Refused(format!(
                "Refused the encrypted secret key at {path}: git tracks it, so it would be shared with the encrypted values (values omitted). Remove it from the repository (git rm --cached), rotate the key, then retry."
            ));
        }
        None => {
            return KeyState::Refused(format!(
                "Refused the encrypted secret key at {path}: it is inside a git work tree, but git could not report whether it tracks it (git failed, is missing, or took longer than 5 s; values omitted). Make git status work there, or move the key outside the repository and update keyPath, then retry."
            ));
        }
        Some(false) => (),
    }
    if !key
        .symlink_metadata()
        .is_ok_and(|m| inputs::identity(&m) == inputs::identity(&meta))
    {
        return refusal();
    }
    check(secret, false)
}
