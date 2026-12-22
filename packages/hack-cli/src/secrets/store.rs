//! Provision the shared encrypted_file key under the same lock as the
//! TypeScript writer. Never rotate a key or replace an unknown document.
mod cipher;
mod document;
pub(crate) mod inspection;
pub(super) mod retire;
use super::keychain::{self, Operation, Reply};
use crate::{launcher, output, settings, worktree};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use document::Snapshot;
pub(crate) use retire::configured_paths;
use serde::Serialize;
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use zeroize::Zeroizing;

const KEY_ENV: &str = "HACK_SECRETS_FILE_KEY";
const KEY_LIMIT: usize = 1024 * 1024;
#[derive(Serialize)]
pub(crate) struct Provision {
    #[serde(rename = "keyPath")]
    pub key_path: PathBuf,
    pub source: &'static str,
}

pub(crate) enum Error {
    Changed,
    Aliased,
    Busy(bool),
    Refused(String),
    Provider(keychain::Failure),
}
type Result<T> = std::result::Result<T, Error>;
impl Error {
    pub(crate) fn report(self, json: bool) -> io::Result<ExitCode> {
        match self {
            Self::Changed => output::failure(
                json,
                "E_PATH_CONFLICT",
                "Could not confirm the encrypted secret key and store inputs. Inspect the configured files before retrying.",
            ),
            Self::Aliased => output::closed(
                json,
                "The encrypted secret key needs its own regular file and lock, separate from the store and configuration.",
            ),
            Self::Busy(recovery) => output::closed(
                json,
                if recovery {
                    "Timed out waiting for encrypted secret key lock recovery."
                } else {
                    "Timed out waiting for encrypted secret key lock."
                },
            ),
            Self::Refused(message) => output::closed(json, &message),
            Self::Provider(problem) => problem.report("env backend use", json),
        }
    }
}

fn configured(path: &str) -> Option<PathBuf> {
    let home = PathBuf::from(settings::var("HOME")?);
    if !home.is_absolute() {
        return None;
    }
    let raw = settings::trim(path);
    let target = if raw == "~/.hack" {
        settings::home()?
    } else if let Some(tail) = raw.strip_prefix("~/.hack/") {
        settings::home()?.join(tail)
    } else if raw == "~" {
        home
    } else {
        home.join(raw.strip_prefix("~/").unwrap_or(raw))
    };
    settings::absolute(&target)
}

fn generate() -> Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes).map_err(|_| Error::Changed)?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
}

struct Paths {
    key: PathBuf,
    store: PathBuf,
}

impl Paths {
    fn new(key: &str, store: &str, config: &Path) -> Result<Self> {
        let key = configured(key).ok_or(Error::Aliased)?;
        let store = configured(store).ok_or(Error::Aliased)?;
        let mut paths = std::collections::HashSet::new();
        for path in [key.as_path(), store.as_path(), config] {
            let name = path.to_str().ok_or(Error::Aliased)?;
            if !paths.insert(name.to_owned()) || !paths.insert(format!("{name}.lock")) {
                return Err(Error::Aliased);
            }
        }
        Ok(Self { key, store })
    }

    fn keychain(&self, signal: &Arc<AtomicUsize>) -> Result<Zeroizing<String>> {
        let reply = keychain::access(
            "hack-secrets-backend",
            "encrypted-file-key",
            Operation::Get,
            signal,
        );
        let disabled = match reply {
            Ok(Reply::Value(bytes)) => {
                let text = settings::trim(std::str::from_utf8(&bytes).map_err(|_| Error::Changed)?);
                if !text.is_empty() {
                    return Ok(Zeroizing::new(text.to_owned()));
                }
                ""
            }
            Ok(Reply::Missing) => "",
            Err(keychain::Failure::Disabled) => {
                " Keychain fallback is disabled by HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK."
            }
            Err(err) => return Err(Error::Provider(err)),
            _ => return Err(Error::Changed),
        };
        Err(Error::Refused(format!(
            "Missing encrypted backend key for {}.{disabled} Provision {} or set {KEY_ENV}. Hack will not fall back to plaintext .hack/.env or ambient process env.",
            self.store.display(),
            self.key.display()
        )))
    }

    fn guard(&self, key: &Snapshot, explicit: bool, signal: &AtomicUsize) -> Result<()> {
        let key_path = self.key.display();
        if !explicit && key.mode() & 0o077 != 0 {
            return Err(Error::Refused(format!(
                "Refused the encrypted secret key at {key_path}: other users can read or write it (mode {:o}; values omitted). Run: chmod 600 {}",
                key.mode(),
                launcher::quote(self.key.to_str().ok_or(Error::Changed)?)
            )));
        }
        let parent = self.key.parent().ok_or(Error::Aliased)?;
        if worktree::untracked(parent, &self.key, signal).is_none() {
            return Err(Error::Refused(format!(
                "Refused the encrypted secret key at {key_path}: git tracks it, so it would be shared with the encrypted values (values omitted). Remove it from the repository (git rm --cached), rotate the key, then retry."
            )));
        }
        Ok(())
    }

    fn attempt(
        &self,
        input: &str,
        recovered: Option<&str>,
        signal: &AtomicUsize,
        validate: &impl Fn() -> Option<()>,
    ) -> Result<Option<&'static str>> {
        let key_path = self.key.display();
        let store_path = self.store.display();
        document::locked(&self.key, signal, |dir, owns| {
            validate().ok_or(Error::Changed)?;
            let key=Snapshot::read(&self.key,KEY_LIMIT).ok_or_else(||Error::Refused(format!("Refused the encrypted secret key at {key_path}: it is a symlink or not a regular file (values omitted). Replace it with a regular file this user owns (mode 0600), then retry.")))?;
            self.guard(&key, !input.is_empty(), signal)?;
            let previous = settings::trim(key.text()?);
            if !previous.is_empty() {
                if input.is_empty() {
                    key.unchanged(&self.key).ok_or(Error::Changed)?;
                    return Ok(Some("file"));
                }
                if input != previous {
                    return Err(Error::Refused(format!(
                        "Refused to replace the encrypted secret key at {key_path}: {KEY_ENV} holds a different key, and the existing key may be the only one that opens this or another store using that path (values omitted). Unset {KEY_ENV} to keep the current key. Changing a store's key is a rotation that re-encrypts it, which provisioning does not do. If you have confirmed that no store needs the current key, move the key file aside yourself (keep a copy) and retry."
                    )));
                }
            }
            // Only a new key can shadow an older source. Re-securing the
            // same key is permitted even if the store needs repair.
            let store = if previous.is_empty() {
                Some(Snapshot::read(&self.store, cipher::LIMIT).ok_or(Error::Changed)?)
            } else {
                None
            };
            let text = store
                .as_ref()
                .map(Snapshot::text)
                .transpose()?
                .unwrap_or("");
            let fresh;
            let (source, value) = if !input.is_empty() {
                ("env", input)
            } else if text.is_empty() {
                fresh = generate()?;
                ("generated", fresh.as_str())
            } else if let Some(key) = recovered {
                ("keychain", key)
            } else {
                return Ok(None);
            };
            if !text.is_empty() && cipher::authenticate(text, value).is_none() {
                if source == "keychain" {
                    return Err(Error::Refused(format!(
                        "The recovered key does not open the encrypted store at {store_path}. No key was written."
                    )));
                }
                return Err(Error::Refused(format!(
                    "Refused to write the encrypted secret key at {key_path}: {KEY_ENV} does not open the store at {store_path}, which has entries, and readers would use the key file instead of the key that does (values omitted). Unset {KEY_ENV}, or set it to the key that opens the store, and retry."
                )));
            }
            let mut bytes = Zeroizing::new(Vec::with_capacity(value.len() + 1));
            bytes.extend_from_slice(value.as_bytes());
            bytes.push(b'\n');
            document::publish(&self.key, dir, &key, &bytes, signal, || {
                self.guard(&key, true, signal).ok()?;
                if let Some(store) = &store {
                    store.unchanged(&self.store)?;
                }
                owns()?;
                validate()
            })?;
            Ok(Some(source))
        })
    }
}

pub(crate) fn provision(
    key: &str,
    store: &str,
    config: &Path,
    signal: &Arc<AtomicUsize>,
    current: impl Fn() -> Option<()>,
) -> Result<Provision> {
    let paths = Paths::new(key, store, config)?;
    let provided = Zeroizing::new(settings::var(KEY_ENV).ok_or(Error::Changed)?);
    let valid = || {
        current()?;
        (signal.load(Ordering::Acquire) == 0).then_some(())
    };
    valid().ok_or(Error::Changed)?;
    let source = match paths.attempt(&provided, None, signal, &valid)? {
        Some(source) => source,
        None => {
            // Don't hold a filesystem lock across interaction with the OS.
            valid().ok_or(Error::Changed)?;
            let recovered = paths.keychain(signal)?;
            paths
                .attempt(&provided, Some(&recovered), signal, &valid)?
                .ok_or(Error::Changed)?
        }
    };
    valid().ok_or(Error::Changed)?;
    Ok(Provision {
        key_path: paths.key,
        source,
    })
}

/// Read only existing files. Migration must not implicitly provision
/// legacy keys or open a different project's scope.
pub(crate) fn project_entries(
    store: &Path,
    key: &Path,
    scope: &str,
) -> Option<std::collections::HashMap<String, Zeroizing<String>>> {
    let data = document::Snapshot::read(store, cipher::LIMIT)?;
    if data.bytes.is_empty() {
        return Some(Default::default());
    }
    let source = document::Snapshot::read(key, KEY_LIMIT)?;
    if source.mode() != 0o600
        || data.mode() != 0o600
        || std::env::var_os(KEY_ENV).is_some_and(|v| !v.is_empty())
    {
        return None;
    }
    let key_text = settings::trim(source.text().ok()?);
    if key_text.is_empty() {
        return None;
    }
    let result = cipher::project_entries(data.text().ok()?, key_text, scope)?;
    data.unchanged(store)?;
    source.unchanged(key)?;
    Some(result)
}

/// Enumerate names for an upgrade snapshot without asking the OS keychain.
/// None means there is a store, but its key would require a prompt.
pub(crate) fn snapshot_fields(store: &Path, key: &Path, scope: &str) -> Option<Vec<String>> {
    let Some(data) = Snapshot::read(store, cipher::LIMIT).filter(|d| !d.bytes.is_empty()) else {
        return Some(vec![]);
    };
    let env = Zeroizing::new(settings::var(KEY_ENV)?);
    let fields = if env.is_empty() {
        if crate::inputs::absent(key)
            && !matches!(
                settings::var("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK")?
                    .to_ascii_lowercase()
                    .as_str(),
                "1" | "true" | "yes" | "on"
            )
        {
            return None;
        }
        project_entries(store, key, scope)
    } else {
        data.text()
            .ok()
            .and_then(|doc| cipher::project_entries(doc, &env, scope))
    };
    Some(fields.unwrap_or_default().into_keys().collect())
}
