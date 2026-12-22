//! Check every known opener, even when the active shell overrides the
//! key. An inaccessible *active* provider is never evidence of a lost key.
use super::{
    Error, Result,
    location::{Location, Readers},
    refuse,
};
use crate::{
    secrets::{
        keychain::{self, Operation, Reply},
        store::{KEY_ENV, KEY_LIMIT, cipher, document::Snapshot},
    },
    settings, worktree,
};
use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicUsize},
};
use zeroize::Zeroizing;

#[derive(PartialEq)]
struct Key {
    path: PathBuf,
    data: Snapshot,
}
impl Key {
    fn read(configured: &Path) -> Option<Self> {
        let path = match configured.parent()?.canonicalize() {
            Ok(dir) => dir.join(configured.file_name()?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => configured.to_owned(),
            _ => return None,
        };
        let data = Snapshot::read(&path, KEY_LIMIT)?;
        Some(Self { path, data })
    }
}

fn chain(signal: &Arc<AtomicUsize>) -> Option<Zeroizing<String>> {
    match keychain::access(
        "hack-secrets-backend",
        "encrypted-file-key",
        Operation::Get,
        signal,
    ) {
        Ok(Reply::Value(bytes)) => Some(Zeroizing::new(
            settings::trim(std::str::from_utf8(&bytes).ok()?).to_owned(),
        )),
        Ok(Reply::Missing) | Err(keychain::Failure::Disabled) => {
            Some(Zeroizing::new(String::new()))
        }
        _ => None,
    }
}

fn list(names: BTreeSet<String>) -> String {
    names.into_iter().collect::<Vec<_>>().join(", ")
}

// Retain only the identity and digest of each key across the prompt.
// A registry with many distinct keys must not pin all key material.
#[derive(PartialEq)]
struct Stamp {
    path: PathBuf,
    identity: Option<super::super::document::Identity>,
    digest: Zeroizing<[u8; 32]>,
}
impl Key {
    fn stamp(self) -> Stamp {
        use sha2::{Digest, Sha256};
        Stamp {
            path: self.path,
            identity: self.data.identity(),
            digest: Zeroizing::new(Sha256::digest(&self.data.bytes).into()),
        }
    }
}

#[derive(PartialEq)]
pub(super) struct Keys(Vec<(PathBuf, Option<Stamp>)>);
impl Keys {
    pub fn unchanged(&self) -> bool {
        self.0
            .iter()
            .all(|(path, value)| Key::read(path).map(Key::stamp) == *value)
    }
}

struct Evidence<'a> {
    file: &'a Location,
    text: &'a str,
    signal: &'a Arc<AtomicUsize>,
    explicit: bool,
    openers: BTreeSet<String>,
    fallback: BTreeSet<String>,
    needs_fallback: bool,
    active_fallback: bool,
    unknown: usize,
    names: BTreeSet<String>,
}
impl Evidence<'_> {
    fn active_error(&self, reason: &str) -> Error {
        refuse(format!(
            "The encrypted secret store at {} is not retired: it is not a missing or wrong key ({reason}). Run hack doctor for what to fix; nothing was moved.",
            self.file.canonical.display()
        ))
    }
    fn opens(&self) -> Error {
        refuse(format!(
            "The encrypted secret store at {} opens with the key in use, so there is nothing to retire; nothing was moved.",
            self.file.canonical.display()
        ))
    }
    fn observe(&mut self, path: &Path, names: &BTreeSet<String>, key: Option<&Key>) -> Result<()> {
        let active = !self.explicit && path == self.file.key;
        let Some(source) = key else {
            if active {
                return Err(self.active_error("key unreadable or key refused"));
            }
            self.unknown += 1;
            return Ok(());
        };
        let value = settings::trim(source.data.text()?);
        self.names.extend(names.iter().cloned());
        if value.is_empty() {
            self.needs_fallback = true;
            self.active_fallback |= active;
            self.fallback.extend(names.iter().cloned());
            return Ok(());
        }
        if active
            && (source.data.mode() & 0o077 != 0
                || worktree::untracked(
                    source.path.parent().ok_or(Error::Changed)?,
                    &source.path,
                    self.signal,
                )
                .is_none())
        {
            return Err(self.active_error("key refused"));
        }
        if cipher::opens(self.text, value) {
            if active {
                return Err(self.opens());
            }
            if names.is_empty() {
                self.openers
                    .insert(format!("its key file {}", path.display()));
            }
            self.openers.extend(names.iter().cloned());
        }
        Ok(())
    }
    fn provider(&mut self) -> Result<()> {
        if !self.needs_fallback {
            return Ok(());
        }
        let Some(value) = chain(self.signal) else {
            if self.active_fallback {
                return Err(self.active_error("key access failed"));
            }
            self.unknown += 1;
            return Ok(());
        };
        if !value.is_empty() && cipher::opens(self.text, &value) {
            if self.active_fallback {
                return Err(self.opens());
            }
            if self.fallback.is_empty() {
                self.openers.insert("the OS keychain".to_owned());
            }
            self.openers.extend(
                self.fallback
                    .iter()
                    .map(|name| format!("{name}, through the OS keychain")),
            );
        }
        Ok(())
    }
    fn finish(mut self, readers: &Readers, allow: bool) -> Result<()> {
        let path = self.file.canonical.display();
        if !self.openers.is_empty() {
            return Err(refuse(format!(
                "The encrypted secret store at {path} still opens with a configured key file ({}), so it is not retired; nothing was moved. Check HACK_SECRETS_FILE_KEY and this project's key configuration instead.",
                list(self.openers)
            )));
        }
        if allow {
            return Ok(());
        }
        if readers.invalid {
            return Err(refuse(format!(
                "The projects registry could not be read or is not valid, so whether another project still opens {path} is unknown; nothing was moved. Fix the registry, or pass --allow-unchecked to retire it anyway."
            )));
        }
        if self.unknown > 0 {
            return Err(refuse(format!(
                "{} configured key(s) for {path} (a key file, or the OS keychain) could not be read, so whether one still opens it is unknown; nothing was moved. Fix their permissions and run hack doctor, or pass --allow-unchecked to retire it anyway.",
                self.unknown
            )));
        }
        if self.names.is_empty() {
            self.names.insert("this project".to_owned());
        }
        Err(refuse(format!(
            "No configured key file or keychain entry opens {path}, but HACK_SECRETS_FILE_KEY overrides both, and {} may still open it with that variable set in another shell, which cannot be checked from here; nothing was moved. If you have confirmed none does, pass --allow-unchecked to retire it.",
            list(self.names)
        )))
    }
}

pub(super) fn check(
    file: &Location,
    readers: &Readers,
    text: &str,
    signal: &Arc<AtomicUsize>,
    allow: bool,
) -> Result<Keys> {
    let secret = match env::var(KEY_ENV) {
        Ok(value) => Zeroizing::new(value),
        Err(env::VarError::NotPresent) => Zeroizing::new(String::new()),
        Err(_) => return Err(Error::Changed),
    };
    let value = settings::trim(&secret);
    let mut evidence = Evidence {
        file,
        text,
        signal,
        explicit: !value.is_empty(),
        openers: BTreeSet::new(),
        fallback: BTreeSet::new(),
        needs_fallback: false,
        active_fallback: false,
        unknown: 0,
        names: BTreeSet::new(),
    };
    if evidence.explicit && cipher::opens(text, value) {
        return Err(evidence.opens());
    }
    let mut keys = Keys(Vec::new());
    for (path, names) in &readers.keys {
        if crate::process::interrupted_exit(signal).is_some() {
            return Err(Error::Changed);
        }
        let key = Key::read(path);
        evidence.observe(path, names, key.as_ref())?;
        keys.0.push((path.clone(), key.map(Key::stamp)));
    }
    evidence.provider()?;
    evidence.finish(readers, allow)?;
    Ok(keys)
}
